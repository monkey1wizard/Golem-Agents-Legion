//! `gal pipeline-preflight` — pipeline-internal Step 1 prereq gate.
//!
//! Checks: `## Tasks` ≥1 well-formed T-NN, `## Test Plan` present, no root
//! BLOCKING OQ, `Workflow` ≠ DONE; reads resume cursor (`Current Task` /
//! open `Interrupted Phase`); wrong-plan guard against `.dev/state.md`.
//!
//! Path classification reuses `dispatch::resolve_pipeline_input` — no
//! reimplementation of the classification logic.
//!
//! Not a public `/gal` slash command (peer of `finalize-check`/`boundary-check`).

use super::dispatch::{resolve_pipeline_input, resolve_receipt_path, PipelineInput};
use super::finalize_check::{CheckOutcome, CheckState, Receipt};
use dispatch::host_session::{locate_claude_session, locate_codex, HostKind, HostSessionRef};
use dispatch::host_usage::HostRoots;
use gal_engine::ExitCode;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug)]
struct Args {
    prompt: PathBuf,
    receipt: PathBuf,
    terminal_reverify: bool,
    host: Option<String>,
    dispatch_mode: DispatchMode,
    host_session: Option<String>,
    prior_pin: Option<(PathBuf, u64)>,
    entry_operation: Option<String>,
    precondition_refusal: Option<PathBuf>,
}

/// Orchestrator binding that a preflight receipt records. A bound record names the host
/// session, the window start, and the run identity that `gal usage collect` reads. An
/// unavailable record names the reason no session is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OrchestratorRecord {
    Bound(OrchestratorBinding),
    Unavailable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrchestratorBinding {
    /// Host session reference such as `codex:<session>`.
    pub host_session: String,
    /// Window start as an epoch-second reference that the session verifier reads.
    pub window_started_at: String,
    pub canonical_worktree: String,
    pub plan_scope: String,
}

impl OrchestratorRecord {
    /// Trailing receipt section. It sits after the check table, so the pass or fail
    /// result above it never depends on the binding.
    fn render(&self) -> String {
        match self {
            Self::Bound(binding) => format!(
                "\n## Orchestrator\n\norchestrator: bound\norchestrator_session: {}\norchestrator_window_started_at: {}\norchestrator_worktree: {}\norchestrator_plan_scope: {}\n",
                binding.host_session,
                binding.window_started_at,
                binding.canonical_worktree,
                binding.plan_scope,
            ),
            Self::Unavailable { reason } => format!(
                "\n## Orchestrator\n\norchestrator: unavailable\norchestrator_reason: {}\n",
                reason.replace(['\r', '\n'], " "),
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchMode {
    Routed,
    HostSubagent,
}

impl DispatchMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Routed => "routed",
            Self::HostSubagent => "host-subagent",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreflightPin {
    pub host: Option<String>,
    pub dispatch_mode: DispatchMode,
    pub run_id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PinError {
    Missing,
    Unparseable,
}

pub(crate) fn read_pin(prompt: &Path) -> Result<PreflightPin, PinError> {
    let path = resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_err(|_| PinError::Unparseable)?;
    let text = std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            PinError::Missing
        } else {
            PinError::Unparseable
        }
    })?;
    parse_pin_text(&text)
}

/// The pin for a read that only verifies a run. A removed receipt is answered only by a verified
/// success handoff. A path that drives, writes or opens a run uses `read_pin`.
pub(crate) fn read_verification_pin(prompt: &Path) -> Result<PreflightPin, PinError> {
    let path = resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_err(|_| PinError::Unparseable)?;
    let bytes = super::report_capture::read_scope_file(&path)
        .map_err(|_| PinError::Unparseable)?
        .ok_or(PinError::Missing)?;
    parse_pin_text(std::str::from_utf8(&bytes).map_err(|_| PinError::Unparseable)?)
}

fn parse_pin_text(text: &str) -> Result<PreflightPin, PinError> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
    };
    let host = match field("host") {
        Some("none") => None,
        Some(v @ ("claude" | "codex")) => Some(v.to_string()),
        _ => return Err(PinError::Unparseable),
    };
    let dispatch_mode = match field("dispatch_mode") {
        Some("routed") => DispatchMode::Routed,
        Some("host-subagent") => DispatchMode::HostSubagent,
        _ => return Err(PinError::Unparseable),
    };
    let run_id = field("run_id")
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .ok_or(PinError::Unparseable)?
        .to_string();
    if dispatch_mode == DispatchMode::HostSubagent && host.is_none() {
        return Err(PinError::Unparseable);
    }
    Ok(PreflightPin {
        host,
        dispatch_mode,
        run_id,
    })
}

fn new_run_id() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{seconds}-{}", std::process::id())
}

fn unresolved_host_attempt(prompt: &Path) -> Result<Option<String>, String> {
    let scope = resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_err(|error| format!("receipt scope resolution: {error}"))?;
    let attempts = scope
        .parent()
        .unwrap_or(Path::new("."))
        .join("host-attempts");
    unresolved_host_attempt_in(&attempts)
}

fn unresolved_host_attempt_in(attempts: &Path) -> Result<Option<String>, String> {
    let entries = match std::fs::read_dir(&attempts) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read host attempts: {error}")),
    };
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read host attempt entry: {error}"))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&path)
                .map_err(|error| format!("cannot read host attempt manifest: {error}"))?,
        )
        .map_err(|error| format!("cannot parse host attempt manifest: {error}"))?;
        let attempt_id = manifest
            .get("attempt_id")
            .and_then(serde_json::Value::as_str)
            .or_else(|| path.file_stem().and_then(|stem| stem.to_str()))
            .unwrap_or("unknown");
        let log = manifest
            .get("log_path")
            .and_then(serde_json::Value::as_str)
            .map(|log| {
                let log = PathBuf::from(log);
                if log.is_absolute() {
                    log
                } else {
                    path.parent().unwrap_or(Path::new(".")).join(log)
                }
            })
            .unwrap_or_else(|| path.with_extension("log"));
        if std::fs::read_to_string(&log).is_ok_and(|text| {
            text.lines()
                .any(|line| line.trim() == "terminal_state:  started")
        }) {
            return Ok(Some(attempt_id.to_string()));
        }
    }
    Ok(None)
}

fn matching_resume_pin(prompt: &Path) -> Option<PreflightPin> {
    let pin = read_pin(prompt).ok()?;
    let receipt = resolve_receipt_path(Some(prompt), None, "preflight.receipt.md").ok()?;
    let coordinator = receipt.parent()?.join("coordinator.json");
    let coordinator: serde_json::Value =
        serde_json::from_slice(&std::fs::read(coordinator).ok()?).ok()?;
    (coordinator
        .get("run_id")
        .and_then(serde_json::Value::as_str)
        == Some(pin.run_id.as_str()))
    .then_some(pin)
}

fn default_receipt_path(prompt: &Path) -> Result<PathBuf, String> {
    resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_err(|error| format!("receipt scope resolution: {error}"))
}

fn terminal_reverify_receipt_path(prompt: &Path) -> Result<PathBuf, String> {
    resolve_receipt_path(Some(prompt), None, "terminal-reverify.receipt.md")
        .map_err(|error| format!("receipt scope resolution: {error}"))
}

/// Binds the named orchestrator session at preflight time. Only the session the caller names is
/// checked, so preflight never selects a conversation by itself. Every failure becomes an
/// unavailable record with its reason.
///
/// Preflight has no attempt yet, so this runs the session's record check: the record exists, its
/// working directory matches, and it is unambiguous. The attempt-token and tool-use checks wait
/// for the attempt that the orchestrator later launches.
pub(crate) fn bind_orchestrator(
    host: Option<&str>,
    host_session: Option<&str>,
    repo_root: &Path,
    plan_scope: &str,
    started_seconds: u64,
) -> OrchestratorRecord {
    let unavailable = |reason: String| OrchestratorRecord::Unavailable { reason };
    let Some(session) = host_session else {
        return unavailable("no --host-session was given".to_owned());
    };
    let Some(host) = host else {
        return unavailable(
            "no host is pinned, so the host session has no host to verify against".to_owned(),
        );
    };
    let reference = match HostSessionRef::parse(session) {
        Ok(reference) => reference,
        Err(error) => return unavailable(format!("host session `{session}` is invalid: {error}")),
    };
    if reference.host.as_str() != host {
        return unavailable(format!(
            "host session `{session}` is a {} session, but the pinned host is {host}",
            reference.host.as_str()
        ));
    }
    let Some(home) = dirs::home_dir() else {
        return unavailable("the home directory is unknown".to_owned());
    };
    let window_started_at = format!("epoch+{started_seconds}s");
    let located = match reference.host {
        HostKind::Claude => {
            locate_claude_session(&home, repo_root, &reference.reference).map(|_| ())
        }
        HostKind::Codex => locate_codex(
            &HostRoots::from_env(&home).codex_root,
            repo_root,
            &reference.reference,
            &window_started_at,
        )
        .map(|_| ()),
    };
    if let Err(error) = located {
        return unavailable(format!("host session `{session}` did not verify: {error}"));
    }
    OrchestratorRecord::Bound(OrchestratorBinding {
        host_session: session.to_owned(),
        window_started_at,
        canonical_worktree: std::fs::canonicalize(repo_root)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| repo_root.to_string_lossy().into_owned()),
        plan_scope: plan_scope.to_owned(),
    })
}

/// Plan scope of a prompt, matching the plan id that usage capture derives from the same path.
fn plan_scope_of(prompt: &Path) -> String {
    let name = prompt
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    name.strip_suffix(".prompt.md")
        .or_else(|| name.strip_suffix(".md"))
        .unwrap_or(name)
        .to_owned()
}

fn unix_seconds_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Debug, Clone)]
pub(crate) struct CriterionManifest {
    pub contract: super::test_plan_table::CriterionContract,
    pub membership_sha256: String,
    pub files: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    source_path: String,
    source_sha256: String,
}

pub(crate) fn read_criterion_manifest(
    repo: &Path,
    prompt: &Path,
    prompt_text: &str,
) -> Result<Option<CriterionManifest>, String> {
    let receipt = repo.join(default_receipt_path(prompt)?);
    let pin_text = match std::fs::read_to_string(&receipt) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if super::test_plan_table::has_criteria_column(prompt_text) {
                return Err(format!(
                    "{}: missing frozen criterion manifest",
                    receipt.display()
                ));
            }
            return Ok(None);
        }
        Err(error) => return Err(format!("{}: {error}", receipt.display())),
    };
    let Some(digest) = pin_text
        .lines()
        .find_map(|line| line.strip_prefix("criterion_manifest_sha256: "))
    else {
        if super::test_plan_table::has_criteria_column(prompt_text) {
            return Err(format!(
                "{}: missing frozen criterion manifest",
                receipt.display()
            ));
        }
        return Ok(None);
    };
    if digest.len() != 64 || !digest.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("invalid criterion manifest digest in preflight receipt".into());
    }
    let pin =
        read_pin(&repo.join(prompt)).map_err(|_| "criterion manifest run identity missing")?;
    let common = super::usage::git_common_dir_in(repo).map_err(|error| error.to_string())?;
    let store =
        pipeline::report::EvidenceStore::open(&common).map_err(|error| error.to_string())?;
    let record = store
        .read(&pin.run_id, &format!("criterion-manifest-{digest}"))
        .map_err(|error| error.to_string())?;
    if record.source_kind != "criterion-manifest"
        || pipeline::usage::digest_bytes(
            &serde_json::to_vec(&record.content).map_err(|error| error.to_string())?,
        ) != digest
    {
        return Err("criterion manifest digest or identity mismatch".into());
    }
    let value = record.content;
    let field = |key: &str| {
        value[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("criterion manifest missing {key}"))
    };
    let manifest = CriterionManifest {
        contract: super::test_plan_table::CriterionContract {
            schema_version: 1,
            criteria: serde_json::from_value(value["contract"]["criteria"].clone())
                .map_err(|error| error.to_string())?,
        },
        membership_sha256: field("membership_sha256")?,
        files: serde_json::from_value(value["files"].clone()).map_err(|error| error.to_string())?,
        source_path: field("source_path")?,
        source_sha256: field("source_sha256")?,
    };
    if value["schema_version"] != 1
        || value["contract"]["schema_version"] != 1
        || manifest.contract.digest()? != manifest.membership_sha256
    {
        return Err("criterion membership digest mismatch".into());
    }
    let contract = super::test_plan_table::parse_criterion_contract(prompt_text)?
        .ok_or("prompt is missing frozen Criteria declarations")?;
    if contract.digest()? != manifest.membership_sha256
        || contract.files(prompt_text)? != manifest.files
    {
        return Err(format!(
            "{}: frozen criterion spec, mapping, or **Files** drift",
            prompt.display()
        ));
    }
    Ok(Some(manifest))
}

/// The rows to add when criterion source parity failed. A Files error that the
/// parity summary already reports gets no second freeze row.
fn files_failure_rows<T>(parity: &CheckOutcome, files: &Result<T, String>) -> Vec<CheckOutcome> {
    match files {
        Err(error) if !parity.summary.contains(error.as_str()) => vec![CheckOutcome {
            name: "criterion-membership-freeze".into(),
            command: None,
            state: CheckState::Fail,
            summary: error.clone(),
        }],
        _ => Vec::new(),
    }
}

fn freeze_criterion_manifest(
    repo: &Path,
    prompt: &Path,
    text: &str,
    run: &str,
) -> Result<Option<String>, String> {
    let Some(contract) = super::test_plan_table::parse_criterion_contract(text)? else {
        return Ok(None);
    };
    let files = contract.files(text)?;
    for (task, paths) in &files {
        if paths.is_empty() {
            return Err(format!("{}: {task} has empty **Files**", prompt.display()));
        }
        if paths.iter().any(|path| {
            path.ends_with('/')
                || (path.starts_with(".dev/pipeline/") && path.ends_with(".receipt.md"))
        }) {
            return Err(format!(
                "{}: {task} **Files** contains a directory or acceptance receipt",
                prompt.display()
            ));
        }
        pipeline::report::artifact_snapshot(repo, paths)
            .map_err(|error| format!("{}: {task} **Files**: {error}", prompt.display()))?;
    }
    let source_path = prompt.with_file_name(
        prompt
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".prompt.md"))
            .ok_or("criterion freeze requires an execution prompt")?
            .to_owned()
            + ".md",
    );
    let source_bytes = std::fs::read(&source_path)
        .map_err(|error| format!("{}: {error}", source_path.display()))?;
    let manifest = CriterionManifest {
        membership_sha256: contract.digest()?,
        contract,
        files,
        source_path: source_path.to_string_lossy().into_owned(),
        source_sha256: pipeline::usage::digest_bytes(&source_bytes),
    };
    let content = serde_json::json!({"schema_version":1,"contract":manifest.contract.value(),"membership_sha256":manifest.membership_sha256,
        "files":manifest.files,"source_path":manifest.source_path,"source_sha256":manifest.source_sha256,
        "source_snapshot":std::str::from_utf8(&source_bytes).ok()});
    let digest = pipeline::usage::digest_bytes(
        &serde_json::to_vec(&content).map_err(|error| error.to_string())?,
    );
    if run.is_empty() {
        return Ok(None);
    }
    let common = super::usage::git_common_dir_in(repo).map_err(|error| error.to_string())?;
    let store =
        pipeline::report::EvidenceStore::open(&common).map_err(|error| error.to_string())?;
    store
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: format!("criterion-manifest-{digest}"),
            operation_id: run.into(),
            run_id: run.into(),
            plan_generation: Some(manifest.source_sha256),
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "preflight".into(),
            source_kind: "criterion-manifest".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 0,
            content_hash: digest.clone(),
            content,
        })
        .map_err(|error| error.to_string())?;
    Ok(Some(digest))
}

/// Reads the orchestrator record of the one preflight receipt that names `run_id`. The search
/// covers every plan scope under the pipeline root. A run with no receipt returns `None`.
pub(crate) fn read_orchestrator_record(run_id: &str) -> Result<Option<OrchestratorRecord>, String> {
    let root = Path::new(dispatch::dispatch::PIPELINE_ROOT);
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", root.display())),
    };
    let wanted = format!("run_id: {run_id}");
    let mut matching = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read pipeline entry: {error}"))?;
        let Ok(text) = std::fs::read_to_string(entry.path().join("preflight.receipt.md")) else {
            continue;
        };
        if text.lines().any(|line| line == wanted) {
            matching.push(text);
        }
    }
    match matching.as_slice() {
        [] => Ok(None),
        [text] => Ok(Some(parse_orchestrator_record(text))),
        _ => Err(format!("run `{run_id}` names several preflight receipts")),
    }
}

/// Parses the trailing orchestrator section of a receipt. A receipt written before binding
/// existed, or one with an incomplete section, reads as unavailable with its reason.
fn parse_orchestrator_record(text: &str) -> OrchestratorRecord {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
    };
    match field("orchestrator") {
        Some("bound") => match (
            field("orchestrator_session"),
            field("orchestrator_window_started_at"),
            field("orchestrator_worktree"),
            field("orchestrator_plan_scope"),
        ) {
            (Some(session), Some(started), Some(worktree), Some(scope)) => {
                OrchestratorRecord::Bound(OrchestratorBinding {
                    host_session: session.to_owned(),
                    window_started_at: started.to_owned(),
                    canonical_worktree: worktree.to_owned(),
                    plan_scope: scope.to_owned(),
                })
            }
            _ => OrchestratorRecord::Unavailable {
                reason: "the recorded orchestrator binding is incomplete".to_owned(),
            },
        },
        Some("unavailable") => OrchestratorRecord::Unavailable {
            reason: field("orchestrator_reason")
                .unwrap_or("the recorded reason is missing")
                .to_owned(),
        },
        _ => OrchestratorRecord::Unavailable {
            reason: "the preflight receipt predates orchestrator binding".to_owned(),
        },
    }
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut prompt: Option<PathBuf> = None;
    let mut receipt: Option<PathBuf> = None;
    let mut terminal_reverify = false;
    let mut host = None;
    let mut dispatch_mode = DispatchMode::Routed;
    let mut host_session: Option<String> = None;
    let mut prior_receipt = None;
    let mut effective_until = None;
    let mut entry_operation: Option<String> = None;
    let mut precondition_refusal: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--terminal-reverify" => {
                if terminal_reverify {
                    return Err("duplicate --terminal-reverify".to_string());
                }
                terminal_reverify = true;
            }
            "--receipt" => {
                let v = it.next().ok_or("--receipt requires a path")?;
                receipt = Some(PathBuf::from(v));
            }
            "--host" => {
                let v = it.next().ok_or("--host requires claude or codex")?;
                if !["claude", "codex"].contains(&v.as_str()) {
                    return Err("--host must be claude or codex".into());
                }
                host = Some(v.clone());
            }
            "--dispatch" => {
                let v = it
                    .next()
                    .ok_or("--dispatch requires routed or host-subagent")?;
                dispatch_mode = match v.as_str() {
                    "routed" => DispatchMode::Routed,
                    "host-subagent" => DispatchMode::HostSubagent,
                    _ => return Err("--dispatch must be routed or host-subagent".into()),
                };
            }
            "--host-session" => {
                let v = it
                    .next()
                    .ok_or("--host-session requires a host session reference")?;
                host_session = Some(v.clone());
            }
            "--entry-operation" => {
                if entry_operation.is_some() {
                    return Err("duplicate --entry-operation".into());
                }
                let value = it
                    .next()
                    .filter(|v| !v.starts_with("--"))
                    .ok_or("--entry-operation requires an operation id")?;
                entry_operation = Some(value.clone());
            }
            "--precondition-refusal" => {
                if precondition_refusal.is_some() {
                    return Err("duplicate --precondition-refusal".into());
                }
                let value = it
                    .next()
                    .filter(|v| !v.starts_with("--"))
                    .ok_or("--precondition-refusal requires an evidence path")?;
                precondition_refusal = Some(PathBuf::from(value));
            }
            "--record-prior-pin" => {
                if prior_receipt.is_some() {
                    return Err("duplicate --record-prior-pin".into());
                }
                let value = it
                    .next()
                    .filter(|v| !v.starts_with("--"))
                    .ok_or("--record-prior-pin requires a receipt path")?;
                prior_receipt = Some(PathBuf::from(value));
            }
            "--effective-until" => {
                if effective_until.is_some() {
                    return Err("duplicate --effective-until".into());
                }
                let value = it
                    .next()
                    .ok_or("--effective-until requires epoch seconds")?;
                effective_until = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| "--effective-until requires epoch seconds")?,
                );
            }
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            s => {
                if prompt.is_none() {
                    prompt = Some(PathBuf::from(s));
                } else {
                    return Err(format!("unexpected extra argument '{s}'"));
                }
            }
        }
    }
    let prompt = prompt.ok_or("pipeline-preflight requires a <prompt> path")?;
    let prompt_text = prompt.to_string_lossy();
    let prompt_text = prompt_text
        .strip_prefix("#file:")
        .or_else(|| prompt_text.strip_prefix('@'))
        .unwrap_or(&prompt_text);
    if prompt_text.is_empty() {
        return Err("pipeline-preflight requires a non-empty <prompt> path".to_string());
    }
    let prompt = PathBuf::from(prompt_text);
    let prior_pin = match (prior_receipt, effective_until) {
        (Some(path), Some(until)) => Some((path, until)),
        (None, None) => None,
        _ => return Err("--record-prior-pin and --effective-until are required together".into()),
    };
    if prior_pin.is_some()
        && (terminal_reverify
            || receipt.is_some()
            || host.is_some()
            || host_session.is_some()
            || entry_operation.is_some()
            || precondition_refusal.is_some()
            || dispatch_mode != DispatchMode::Routed)
    {
        return Err("--record-prior-pin cannot be combined with preflight options".into());
    }
    if terminal_reverify && (entry_operation.is_some() || precondition_refusal.is_some()) {
        return Err("--terminal-reverify does not accept entry chain options".into());
    }
    if precondition_refusal.is_some()
        && (receipt.is_some()
            || host.is_some()
            || host_session.is_some()
            || dispatch_mode != DispatchMode::Routed)
    {
        return Err("--precondition-refusal cannot be combined with preflight options".into());
    }
    if terminal_reverify && receipt.is_some() {
        return Err("--terminal-reverify is prompt-only and does not accept --receipt".to_string());
    }
    if terminal_reverify && host_session.is_some() {
        return Err("--host-session is not accepted with --terminal-reverify".to_string());
    }
    if dispatch_mode == DispatchMode::HostSubagent && host.is_none() {
        return Err("--dispatch host-subagent requires --host".into());
    }
    if host.is_some() && receipt.is_some() {
        return Err("host-pinned runs require the canonical preflight receipt path".into());
    }
    let receipt = match receipt {
        Some(path) => path,
        None if terminal_reverify => terminal_reverify_receipt_path(&prompt)?,
        None => default_receipt_path(&prompt)?,
    };
    Ok(Args {
        prompt,
        receipt,
        terminal_reverify,
        host,
        dispatch_mode,
        host_session,
        prior_pin,
        entry_operation,
        precondition_refusal,
    })
}

/// The `## Preconditions` rows of a prompt as ID, check command and expected result.
fn precondition_rows(prompt: &str) -> Result<Vec<[String; 3]>, String> {
    let mut lines = prompt
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "## Preconditions");
    lines
        .next()
        .ok_or("the prompt has no ## Preconditions section")?;
    let mut table = lines
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with('|'))
        .map(super::finalize_check::split_md_row);
    let header = table.next().ok_or("## Preconditions has no table")?;
    let mut columns = [0; 3];
    for (slot, name) in columns
        .iter_mut()
        .zip(["ID", "Check command", "Expected result"])
    {
        *slot = header
            .iter()
            .position(|cell| cell.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("## Preconditions has no `{name}` column"))?;
    }
    table
        .filter(|cells| {
            !cells
                .iter()
                .all(|cell| !cell.is_empty() && cell.chars().all(|c| c == '-' || c == ':'))
        })
        .map(|cells| {
            let cell = |index: usize| {
                cells
                    .get(index)
                    .cloned()
                    .ok_or_else(|| "## Preconditions has a short row".to_string())
            };
            Ok([cell(columns[0])?, cell(columns[1])?, cell(columns[2])?])
        })
        .collect()
}

/// Verifies precondition refusal evidence against the prompt, worktree and plan scope. It only
/// reads what the orchestrator observed and never runs a command.
fn refusal_evidence(
    bytes: &[u8],
    prompt: &[u8],
    worktree: &Path,
    plan_scope: &str,
) -> Result<serde_json::Value, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("evidence is not JSON: {e}"))?;
    if value["schema_version"] != 1 {
        return Err("evidence schema_version must be 1".into());
    }
    if value["prompt_sha256"].as_str() != Some(&pipeline::usage::digest_bytes(prompt)) {
        return Err("evidence prompt_sha256 does not match the prompt".into());
    }
    let same_worktree = value["worktree"]
        .as_str()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .zip(std::fs::canonicalize(worktree).ok())
        .is_some_and(|(named, current)| named == current);
    if !same_worktree {
        return Err("evidence worktree is not this worktree".into());
    }
    if value["plan_scope"].as_str() != Some(plan_scope) {
        return Err("evidence plan_scope does not match the prompt".into());
    }
    if !value["reason"]
        .as_str()
        .is_some_and(|reason| !reason.trim().is_empty())
    {
        return Err("evidence needs a refusal reason".into());
    }
    let text = std::str::from_utf8(prompt).map_err(|e| format!("prompt is not UTF-8: {e}"))?;
    let mut expected = precondition_rows(text)?;
    let rows = value["rows"].as_array().ok_or("evidence needs rows")?;
    let mut observed = 0;
    for row in rows {
        let index = expected
            .iter()
            .position(|[id, command, result]| {
                row["id"].as_str() == Some(id)
                    && row["command"].as_str() == Some(command)
                    && row["expected"].as_str() == Some(result)
            })
            .ok_or("an evidence row does not match one unused precondition of the prompt")?;
        let [id, ..] = expected.remove(index);
        let outputs = ["exit_status", "stdout", "stderr"];
        match row["status"].as_str() {
            Some("observed") => {
                let status = &row["exit_status"];
                if !(status.is_i64() || status.as_str().is_some_and(|text| !text.is_empty()))
                    || !row["stdout"].is_string()
                    || !row["stderr"].is_string()
                {
                    return Err(format!("{id} needs exit_status, stdout and stderr"));
                }
                observed += 1;
            }
            Some("not-run") => {
                if outputs.iter().any(|field| !row[*field].is_null()) {
                    return Err(format!("{id} was not run and cannot record output"));
                }
            }
            _ => return Err(format!("{id} status must be observed or not-run")),
        }
    }
    if let Some([id, ..]) = expected.first() {
        return Err(format!("evidence omits {id}"));
    }
    if observed == 0 {
        return Err("evidence needs at least one observed row".into());
    }
    Ok(value)
}

/// Ends the observation of one ordinary preflight and prints its entry operation id.
fn close_entry(
    observation: super::report_capture::PipelineObservation,
    exit: ExitCode,
    detail: serde_json::Value,
    note: super::report_capture::EntryNote,
) -> bool {
    match observation.finish_entry(exit, detail, note) {
        Ok(operation) => {
            println!("entry_operation_id: {operation}");
            true
        }
        Err(error) => {
            eprintln!("pipeline evidence capture failed: {error}");
            false
        }
    }
}

/// Return a prompt eligible for linked-worktree recovery. Receipt-pinned and
/// terminal reverify invocations keep their existing executable binding.
pub(crate) fn fresh_prompt_entry(args: &[String]) -> Option<PathBuf> {
    let parsed = parse_args(args.get(1..)?).ok()?;
    if parsed.prior_pin.is_some()
        || parsed.terminal_reverify
        || parsed.host.is_some()
        || parsed.host_session.is_some()
        || parsed.precondition_refusal.is_some()
        || preflight_pin_exists(&parsed.prompt)
    {
        return None;
    }
    (resolve_pipeline_input(&parsed.prompt) == PipelineInput::Prompt).then_some(parsed.prompt)
}

pub(crate) fn preflight_pin_exists(prompt: &Path) -> bool {
    read_pin(prompt).is_ok()
        || resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
            .map(|path| path.exists())
            .unwrap_or(true)
}

fn pin_switch_refusal(
    repo_root: &Path,
    prompt: &Path,
    _host: Option<&str>,
    _mode: DispatchMode,
    run_id: &str,
) -> Option<String> {
    let existing = read_pin(prompt).ok()?;
    if existing.run_id == run_id {
        return None;
    }
    use super::usage_capture as capture;
    let common = super::usage::git_common_dir_in(repo_root).ok()?;
    let store = pipeline::report::EvidenceStore::open(&common).ok()?;
    let canonical_prompt = std::fs::canonicalize(repo_root.join(prompt)).ok()?;
    let canonical_worktree = std::fs::canonicalize(repo_root).ok()?;
    let plan_scope = super::dispatch::resolve_scope(&canonical_prompt).ok()?;
    let worktree_text = capture::evidence_path_text(&canonical_worktree);
    let prompt_text = capture::evidence_path_text(&canonical_prompt);
    let fixed = capture::plan_evidence_run_id(&common, &canonical_worktree, &canonical_prompt);
    let refuse = |what: &str| {
        Some(format!(
            "pin-switch-refused: {what} (existing run {})",
            existing.run_id
        ))
    };
    match capture::read_pin_bindings(&store, &fixed, &worktree_text, &prompt_text, &plan_scope) {
        Ok(bound) if !bound.is_empty() => return refuse("a bound run chain exists"),
        Ok(_) => {}
        Err(_) => return refuse("the run binding is unreadable"),
    }
    for run in [&fixed, &existing.run_id] {
        match capture::read_plan_chains(&store, run, &worktree_text, &prompt_text, &plan_scope) {
            Ok(chains) if !chains.is_empty() => return refuse("required evidence exists"),
            Ok(_) => {}
            Err(_) => return refuse("the required evidence is unreadable"),
        }
    }
    None
}

fn post_recovery_checks(repo_root: &Path, prompt: &Path) -> Vec<CheckOutcome> {
    let canonical_root = std::fs::canonicalize(repo_root).ok();
    let status = std::process::Command::new("git")
        .current_dir(repo_root)
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output();
    let clean = status
        .as_ref()
        .is_ok_and(|output| output.status.success() && output.stdout.is_empty());
    let status_summary = match status {
        Ok(output) if output.status.success() && output.stdout.is_empty() => {
            "worktree clean".to_owned()
        }
        Ok(output) if output.status.success() => format!(
            "worktree has changes: {}",
            String::from_utf8_lossy(&output.stdout).trim()
        ),
        Ok(output) => format!(
            "git status failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => format!("git status unavailable: {error}"),
    };
    let canonical_prompt = std::fs::canonicalize(prompt).ok();
    let tracked = canonical_prompt
        .as_deref()
        .and_then(|path| {
            canonical_root
                .as_deref()
                .and_then(|root| path.strip_prefix(root).ok())
        })
        .is_some_and(|relative| {
            let spec = format!("HEAD:{}", relative.to_string_lossy().replace('\\', "/"));
            std::process::Command::new("git")
                .current_dir(canonical_root.as_deref().unwrap_or(repo_root))
                .args(["cat-file", "-e", &spec])
                .status()
                .is_ok_and(|status| status.success())
        });
    vec![
        CheckOutcome {
            name: "entry-recovery-worktree-clean".into(),
            command: Some("git status --porcelain --untracked-files=all".into()),
            state: if clean {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
            summary: status_summary,
        },
        CheckOutcome {
            name: "entry-recovery-prompt-tracked".into(),
            command: Some("git cat-file -e HEAD:<prompt>".into()),
            state: if tracked {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
            summary: if tracked {
                "prompt is tracked at post-recovery HEAD".into()
            } else {
                "prompt is absent from post-recovery HEAD or path binding failed".into()
            },
        },
    ]
}

fn render_route_line(
    table: &dispatch::routing::RoutingTable,
    host: Option<&str>,
    dispatch_mode: DispatchMode,
) -> String {
    let suffix = if host.is_some() || dispatch_mode == DispatchMode::HostSubagent {
        format!(
            "; host: {}; dispatch_mode: {}",
            host.unwrap_or("none"),
            dispatch_mode.as_str()
        )
    } else {
        String::new()
    };
    if table.entries.is_empty() {
        return format!("(no executorRouting configured){suffix}");
    }

    ["CODER", "TESTER", "AUDITOR"]
        .iter()
        .map(|role| {
            let label = role.to_ascii_lowercase();
            match table.get(role) {
                Some(entry) => {
                    let effort = entry
                        .effort
                        .as_deref()
                        .filter(|effort| !effort.is_empty())
                        .unwrap_or("(default)");
                    let remote = if entry.is_remote() {
                        entry
                            .ssh_target
                            .as_deref()
                            .map(|target| format!(" ssh:{target}"))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    format!(
                        "{label}: {}: {} {effort}{remote}",
                        entry.executor, entry.model
                    )
                }
                None => format!("{label}: (unrouted)"),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
        + &suffix
}

pub(crate) fn is_malformed_task_bullet(line: &str) -> bool {
    let trimmed = line.trim_start();
    ["- [ ] ", "- [x] ", "- [X] "].iter().any(|prefix| {
        trimmed
            .strip_prefix(prefix)
            .is_some_and(|task| task.starts_with("T-") || task.starts_with("**T-"))
    })
}

/// Return whether the `## Tasks` section contains a valid task and any malformed
/// task-looking bullets outside fenced blocks.
fn task_bullet_status(prompt_text: &str) -> (bool, Vec<String>) {
    let lines: Vec<_> = prompt_text.lines().collect();
    let Some(start) = lines.iter().position(|line| line.trim() == "## Tasks") else {
        return (false, Vec::new());
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("## "))
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());
    let mut fence: Option<(char, usize)> = None;
    let mut has_valid_task = false;
    let mut malformed = Vec::new();
    for line in &lines[start + 1..end] {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next();
        if let Some(ch) = marker.filter(|ch| *ch == '`' || *ch == '~') {
            let count = trimmed.chars().take_while(|current| current == &ch).count();
            if count >= 3 {
                match fence {
                    None => fence = Some((ch, count)),
                    Some((open, length)) if open == ch && count >= length => fence = None,
                    _ => {}
                }
                continue;
            }
        }
        if fence.is_none() {
            if pipeline::task_spec::parse_plan_task_bullet(line).is_some() {
                has_valid_task = true;
            } else if is_malformed_task_bullet(line) {
                malformed.push(trimmed.to_string());
            }
        }
    }
    (has_valid_task, malformed)
}

/// check: `## Tasks` section has ≥1 well-formed T-NN bullet.
pub(crate) fn check_tasks_well_formed(prompt_text: &str) -> CheckOutcome {
    let name = "tasks-well-formed".to_string();
    let (has_valid_task, malformed) = task_bullet_status(prompt_text);
    if !malformed.is_empty() {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: format!("malformed task bullets: [{}]", malformed.join(" | ")),
        }
    } else if has_valid_task {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: "## Tasks contains ≥1 well-formed T-NN bullet".to_string(),
        }
    } else {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: "## Tasks has no well-formed `- [ ] T-NN` / `- [x] T-NN` bullet".to_string(),
        }
    }
}

/// check: `## Test Plan` section is present.
fn check_test_plan_present(prompt_text: &str) -> CheckOutcome {
    let name = "test-plan-present".to_string();
    if prompt_text.contains("## Test Plan") {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: "## Test Plan section present".to_string(),
        }
    } else {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: "## Test Plan section missing".to_string(),
        }
    }
}

pub(crate) fn check_retry_handoff_shape(prompt_text: &str) -> CheckOutcome {
    use super::converge_check::{current_task_value, CurrentTaskValue};
    let task = match current_task_value(prompt_text) {
        CurrentTaskValue::Active(task) => task,
        _ => {
            return CheckOutcome {
                name: "retry-handoff-shape".into(),
                command: None,
                state: CheckState::Pass,
                summary: "no active task Retry Handoff authority to parse".into(),
            };
        }
    };
    match pipeline::task_spec::extract_open_retry_handoff(prompt_text, &task) {
        Ok(_) => CheckOutcome {
            name: "retry-handoff-shape".into(),
            command: None,
            state: CheckState::Pass,
            summary: "active Retry Handoff authority has the required shape".into(),
        },
        Err(pipeline::task_spec::RetryHandoffError::NotFound { .. }) => CheckOutcome {
            name: "retry-handoff-shape".into(),
            command: None,
            state: CheckState::Pass,
            summary: "no active Retry Handoff block".into(),
        },
        Err(error) => CheckOutcome {
            name: "retry-handoff-shape".into(),
            command: None,
            state: CheckState::Fail,
            summary: format!("Retry Handoff authority is malformed: {error}"),
        },
    }
}

/// check: prompt does not carry the retired test-first contract marker.
fn check_retired_marker(prompt_text: &str) -> CheckOutcome {
    let name = "retired-marker".to_string();
    if prompt_text
        .lines()
        .any(|line| line.trim() == "Pipeline Contract: test-first-v1")
    {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: "prompt carries a retired contract marker, regenerate with /plan-to-prompt"
                .to_string(),
        }
    } else {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: "prompt does not carry a retired contract marker".to_string(),
        }
    }
}

/// Returns whether `line` contains a non-negated `BLOCKING` marker.
///
/// Strips the contract-recognized negated forms (`no`/`not`/`zero`/`without`/
/// `non-`/`no-` immediately preceding `BLOCKING`, case-insensitive on the
/// negation word only — `BLOCKING` itself stays upper-case since it is the
/// marker token) before testing whether an upper-case `BLOCKING` token
/// survives. A bare `BLOCK` is never a trigger.
fn is_active_blocker(line: &str) -> bool {
    const NEGATIONS: &[&str] = &["no", "not", "zero", "without", "non-", "no-"];
    let mut residue = line.to_string();
    for neg in NEGATIONS {
        let pattern_upper = format!("{neg} BLOCKING");
        let pattern_hyphen = format!("{neg}BLOCKING");
        for pattern in [pattern_upper.as_str(), pattern_hyphen.as_str()] {
            while let Some(idx) = find_ascii_case_insensitive(&residue, pattern) {
                residue.replace_range(idx..idx + pattern.len(), "");
            }
        }
    }
    residue.contains("BLOCKING")
}

/// Byte offset of the first ASCII-case-insensitive match of `needle` in `haystack`.
///
/// Matching stays on `haystack`'s own byte indices instead of searching a
/// lowercased copy: `str::to_lowercase` can change a string's byte length
/// (`İ` U+0130 grows 2→3, `ẞ` U+1E9E shrinks 3→2), so an index taken from the
/// lowercased copy can miss the original's char boundaries. `needle` is ASCII,
/// and a multi-byte UTF-8 char has no ASCII byte in it, so every match found
/// here is char-boundary-aligned and safe to `replace_range`.
fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (0..=h.len() - n.len()).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// check: no root-level BLOCKING open question.
///
/// Scans for lines that contain a non-negated `BLOCKING` marker outside of
/// completed-task blocks, within `## Open Questions` or `## Review Results`
/// sections only (`pipeline_preflight.rs` doc comment above is the contract;
/// other sections such as `## Tasks` or `### Handoff Notes` are never
/// scanned).
fn check_no_root_blocking(prompt_text: &str) -> CheckOutcome {
    let name = "no-root-blocking".to_string();
    let mut in_scanned_section = false;
    let blocking_found = prompt_text.lines().any(|l| {
        let t = l.trim();
        if t.starts_with("## ") {
            in_scanned_section = t == "## Open Questions" || t == "## Review Results";
            return false;
        }
        if !in_scanned_section {
            return false;
        }
        // Skip completed-task lines (- [x])
        if t.starts_with("- [x]") {
            return false;
        }
        is_active_blocker(t)
    });
    if blocking_found {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: "prompt contains a root-level BLOCKING marker".to_string(),
        }
    } else {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: "no root-level BLOCKING marker found".to_string(),
        }
    }
}

/// check: `Workflow:` in `## Status` is not `DONE`.
fn check_workflow_not_done(prompt_text: &str) -> CheckOutcome {
    let name = "workflow-not-done".to_string();
    let workflow_line = prompt_text
        .lines()
        .find(|l| l.trim_start().starts_with("Workflow:"))
        .map(|l| l.trim_start()["Workflow:".len()..].trim().to_string());
    match workflow_line {
        None => CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: "no `Workflow:` line found in ## Status".to_string(),
        },
        Some(ref w) if w.eq_ignore_ascii_case("DONE") => CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: "Workflow: DONE — plan is already complete".to_string(),
        },
        Some(w) => CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: format!("Workflow: {w} (≠ DONE)"),
        },
    }
}

/// check: the declared `Integration Branch:` names an existing local branch.
/// A plan without the field lands on `main`. When that legacy default branch
/// is missing the check is advisory, and the documentation route stays off.
fn check_integration_branch(repo: &Path, prompt_text: &str) -> CheckOutcome {
    use super::integration_branch::{branch_tip, declared, DEFAULT_BRANCH, FIELD};
    let outcome = |state, summary| CheckOutcome {
        name: "integration-branch".to_string(),
        command: None,
        state,
        summary,
    };
    let branch = match declared(prompt_text) {
        Ok(branch) => branch,
        Err(error) => return outcome(CheckState::Fail, error),
    };
    let explicit = prompt_text
        .lines()
        .any(|line| line.trim().starts_with(FIELD));
    match branch_tip(repo, &branch) {
        Ok(tip) => outcome(
            CheckState::Pass,
            format!("integration branch {branch} at {tip}"),
        ),
        Err(error) if explicit || branch != DEFAULT_BRANCH => outcome(CheckState::Fail, error),
        Err(error) => outcome(
            CheckState::Advisory,
            format!("{error}; the documentation route is unavailable"),
        ),
    }
}

/// check: terminal recovery requires `Workflow: DONE`.
fn check_workflow_done(prompt_text: &str) -> CheckOutcome {
    let name = "workflow-done".to_string();
    let workflow_line = prompt_text
        .lines()
        .find(|line| line.trim_start().starts_with("Workflow:"))
        .map(|line| line.trim_start()["Workflow:".len()..].trim().to_string());
    match workflow_line {
        Some(workflow) if workflow.eq_ignore_ascii_case("DONE") => CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: "Workflow: DONE".to_string(),
        },
        Some(workflow) => CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: format!("Workflow: {workflow} — terminal-reverify requires DONE"),
        },
        None => CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: "Workflow: DONE line missing".to_string(),
        },
    }
}

/// check: terminal recovery requires DONE and every task checked.
fn check_terminal_tasks_checked(prompt_text: &str) -> CheckOutcome {
    let name = "terminal-tasks-checked".to_string();
    let mut in_tasks = false;
    let mut task_count = 0usize;
    let mut unchecked = 0usize;
    let mut fence: Option<(char, usize)> = None;
    let mut malformed = Vec::new();
    for line in prompt_text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            in_tasks = trimmed == "## Tasks";
            continue;
        }
        if !in_tasks || trimmed.starts_with("### ") {
            continue;
        }
        let fence_line = trimmed.trim_start();
        if let Some(ch) = fence_line
            .chars()
            .next()
            .filter(|ch| *ch == '`' || *ch == '~')
        {
            let count = fence_line
                .chars()
                .take_while(|current| current == &ch)
                .count();
            if count >= 3 {
                match fence {
                    None => fence = Some((ch, count)),
                    Some((open, length)) if open == ch && count >= length => fence = None,
                    _ => {}
                }
                continue;
            }
        }
        if fence.is_some() {
            continue;
        }
        if let Some(task) = pipeline::task_spec::parse_plan_task_bullet(line) {
            task_count += 1;
            if !task.checked {
                unchecked += 1;
            }
        } else if is_malformed_task_bullet(line) {
            malformed.push(trimmed.to_string());
        }
    }
    if !malformed.is_empty() {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: format!("malformed task bullets: [{}]", malformed.join(" | ")),
        }
    } else if task_count == 0 {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: "## Tasks has no well-formed task bullets".to_string(),
        }
    } else if unchecked > 0 {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: format!("{unchecked} task(s) remain unchecked"),
        }
    } else {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: format!("all {task_count} task(s) are checked"),
        }
    }
}

/// check: terminal recovery has no active cursor or open handoff/interruption.
fn check_terminal_cursor_closed(prompt_text: &str) -> CheckOutcome {
    let name = "terminal-cursor-closed".to_string();
    let current_task = prompt_text
        .lines()
        .find(|line| line.trim_start().starts_with("Current Task:"))
        .map(|line| line.trim_start()["Current Task:".len()..].trim());
    let current_open = current_task.is_some_and(|value| !value.is_empty() && value != "—");
    let interrupted = prompt_text.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("Interrupted Phase:")
            && !trimmed["Interrupted Phase:".len()..].trim().is_empty()
    });
    let open_handoff = prompt_text.lines().enumerate().any(|(index, line)| {
        let trimmed = line.trim();
        let heading = trimmed.starts_with("#### Retry Handoff —")
            || trimmed.starts_with("#### Human Handback —");
        heading
            && prompt_text
                .lines()
                .skip(index + 1)
                .take_while(|next| !next.trim_start().starts_with("#### "))
                .any(|next| {
                    next.trim().eq_ignore_ascii_case("Status: OPEN")
                        || next.trim().eq_ignore_ascii_case("- Status: OPEN")
                })
    });
    if current_open || interrupted || open_handoff {
        let mut reasons = Vec::new();
        if current_open {
            reasons.push("cursor is not cleared");
        }
        if interrupted {
            reasons.push("interrupted phase is open");
        }
        if open_handoff {
            reasons.push("retry or human handoff is open");
        }
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: reasons.join(", "),
        }
    } else {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: "cursor cleared and no open retry, interruption, or human handoff".to_string(),
        }
    }
}

/// check: terminal recovery is authorized only from a clean Git tree.
fn check_terminal_working_tree_clean(repo_root: &Path) -> CheckOutcome {
    // The read and its fail-closed ladder are shared with finalize so the two
    // cannot drift. Only the row name and summary wording stay local, because
    // both receipts are contract-visible text.
    let name = "terminal-working-tree-clean".to_string();
    let command = "git status --porcelain=v1 --untracked-files=all".to_string();
    match super::finalize_check::read_working_tree_status(repo_root) {
        super::finalize_check::WorkingTreeStatus::SpawnError(error) => CheckOutcome {
            name,
            command: Some(command),
            state: CheckState::Fail,
            summary: format!("spawn_error={error}; dirty_entries=unknown"),
        },
        super::finalize_check::WorkingTreeStatus::Undecodable { status, error } => CheckOutcome {
            name,
            command: Some(command),
            state: CheckState::Fail,
            summary: format!(
                "exit_status={status}; undecodable_stdout={error}; dirty_entries=unknown"
            ),
        },
        super::finalize_check::WorkingTreeStatus::Read {
            success,
            status,
            dirty_entries,
            ..
        } => CheckOutcome {
            name,
            command: Some(command),
            state: if success && dirty_entries == 0 {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
            summary: format!("exit_status={status}; dirty_entries={dirty_entries}"),
        },
    }
}

/// Read the resume cursor from `## Status`: `Current Task:` and any open
/// `Interrupted Phase:` block.
fn read_resume_cursor(prompt_text: &str) -> String {
    let current = prompt_text
        .lines()
        .find(|l| l.trim_start().starts_with("Current Task:"))
        .map(|l| l.trim_start()["Current Task:".len()..].trim().to_string());
    let interrupted = prompt_text
        .lines()
        .find(|l| l.trim_start().starts_with("Interrupted Phase:"))
        .map(|l| {
            l.trim_start()["Interrupted Phase:".len()..]
                .trim()
                .to_string()
        });
    match (current, interrupted) {
        (Some(c), Some(p)) if !c.is_empty() && c != "—" => {
            format!("resume at {c} (interrupted phase: {p})")
        }
        (Some(c), _) if !c.is_empty() && c != "—" => format!("resume at {c}"),
        (_, Some(p)) if !p.is_empty() => format!("interrupted phase: {p}"),
        _ => "—".to_string(),
    }
}

/// check: wrong-plan guard — the prompt path should match the active-plan row
/// in `.dev/state.md`. A mismatch → Fail; state.md missing → NotRun (non-fatal
/// for CI envs, but the warning is surfaced).
fn check_wrong_plan(prompt_path: &Path, repo_root: &Path) -> CheckOutcome {
    let name = "wrong-plan-guard".to_string();
    let state_path = repo_root.join(".dev").join("state.md");
    let state_text = match std::fs::read_to_string(&state_path) {
        Ok(t) => t,
        Err(_) => {
            return CheckOutcome {
                name,
                command: None,
                state: CheckState::NotRun,
                summary: ".dev/state.md not found — skipping wrong-plan guard".to_string(),
            };
        }
    };

    // Normalize the prompt path for comparison (forward slashes, relative)
    let prompt_norm = prompt_path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string();
    let prompt_stem = prompt_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");

    // Search state.md for a Session Continuity row that mentions this prompt.
    // Format: `| <plan-slug> | .dev/plans/<slug>.prompt.md | … |`
    let found = state_text.lines().any(|l| {
        let l = l.replace('\\', "/");
        l.contains(&prompt_norm) || (!prompt_stem.is_empty() && l.contains(prompt_stem))
    });

    if found {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: format!("state.md has an active-plan row for {}", prompt_stem),
        }
    } else {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: format!(
                "{} is not the active plan in .dev/state.md — wrong plan?",
                prompt_stem
            ),
        }
    }
}

fn get_head_sha(repo_root: &Path) -> String {
    std::process::Command::new("git")
        .current_dir(repo_root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn documentation_run_binding(repo: &Path, prompt: &str) -> Option<serde_json::Value> {
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let value = String::from_utf8(output.stdout).ok()?;
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    let candidate = git(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let target = super::integration_branch::resolve(repo, prompt).ok()?;
    let integration = target.tip.clone();
    let base = super::integration_branch::common_base(repo, &target.branch, &candidate)?;
    for end in [&candidate, &integration] {
        if !std::process::Command::new("git")
            .current_dir(repo)
            .args(["merge-base", "--is-ancestor", &base, end])
            .status()
            .ok()?
            .success()
        {
            return None;
        }
    }
    let config = super::documentation_verification::trusted_documentation_config(
        repo,
        &target.branch,
        true,
    )?;
    if git(&["rev-parse", "--verify", "HEAD^{commit}"])? != candidate
        || super::integration_branch::branch_tip(repo, &target.branch).ok()? != integration
    {
        return None;
    }
    let policy = serde_json::json!({"paths": config.paths, "command": config.commands});
    let policy_digest = pipeline::usage::digest_bytes(&serde_json::to_vec(&policy).ok()?);
    Some(
        serde_json::json!({"candidate_head":candidate, "integration_branch":target.branch,
        "integration_head":integration, "common_base":base, "policy_sha256":policy_digest,
        "prompt_snapshot":prompt}),
    )
}

fn standalone_runtime_identity(prompt: &Path, _repo_root: &Path) -> Result<String, String> {
    let prompt_bytes = std::fs::read(prompt).map_err(|e| format!("prompt unreadable: {e}"))?;
    let prompt_sha256 = format!("{:x}", Sha256::digest(&prompt_bytes));
    let envelope = super::finalize_check::receipt_envelope(Some("standalone"), Some(prompt))?;
    let fields = [
        "standalone",
        envelope.executable_path.as_str(),
        envelope.executable_sha256.as_str(),
        prompt_sha256.as_str(),
    ];
    let mut digest_input = Vec::new();
    for field in fields {
        digest_input.extend_from_slice(&(field.len() as u64).to_be_bytes());
        digest_input.extend_from_slice(field.as_bytes());
    }
    let execution_digest = format!("{:x}", Sha256::digest(digest_input));
    let envelope_text = super::finalize_check::render_receipt_envelope(&envelope);
    let binding_scope = format!("binding_scope: {}\n", envelope.binding_scope);
    let envelope_fields = envelope_text
        .strip_prefix(&binding_scope)
        .ok_or("receipt envelope omitted binding scope")?;
    Ok(format!(
        "{binding_scope}execution_digest: {execution_digest}\n{envelope_fields}"
    ))
}

enum PreflightReceiptMode<'a> {
    Ordinary,
    TerminalReverify {
        repo_root: &'a Path,
        prompt_text: &'a str,
    },
}

fn render_receipt(
    receipt: &Receipt,
    prompt: &Path,
    cursor: &str,
    mode: PreflightReceiptMode<'_>,
    runtime_identity: &str,
    host: Option<&str>,
    dispatch_mode: DispatchMode,
    run_id: &str,
    raw: &[u8],
) -> String {
    let has_map_checks = receipt
        .checks
        .iter()
        .any(|check| check.name.starts_with("verification-"));
    let verification_map_passed = has_map_checks
        && receipt
            .checks
            .iter()
            .filter(|check| check.name.starts_with("verification-"))
            .all(|check| check.state == CheckState::Pass);
    let mut out = String::new();
    match &mode {
        PreflightReceiptMode::Ordinary => {
            let stem = prompt.file_name().and_then(|n| n.to_str()).unwrap_or("?");
            if verification_map_passed {
                out.push_str(&format!(
                    "# pipeline-preflight receipt\n\nprompt: {stem}\nresume-cursor: {cursor}\nrun_id: {run_id}\nhost: {}\ndispatch_mode: {}\n\n",
                    host.unwrap_or("none"), dispatch_mode.as_str()
                ));
            } else {
                out.push_str(&format!(
                    "# pipeline-preflight receipt\n\nprompt: {stem}\nresume-cursor: {cursor}\n\n"
                ));
            }
        }
        PreflightReceiptMode::TerminalReverify {
            repo_root,
            prompt_text,
        } => {
            let prompt_path_str = prompt.to_string_lossy().replace('\\', "/");
            let prompt_sha256 = format!("{:x}", Sha256::digest(prompt_text.as_bytes()));
            let head = get_head_sha(repo_root);
            out.push_str(&format!(
                "# pipeline-preflight terminal-reverify receipt\n\n\
                 prompt_path: {prompt_path_str}\n\
                 prompt_sha256: {prompt_sha256}\n\
                 head: {head}\n\
                 mode: terminal-reverify\n\
                 resume-cursor: {cursor}\n\n"
            ));
        }
    }
    out.push_str(runtime_identity);
    out.push_str(&format!(
        "overall: {}\n\n",
        if receipt.passed() { "pass" } else { "fail" }
    ));
    out.push_str("| check | state | command | summary |\n");
    out.push_str("| --- | --- | --- | --- |\n");
    for c in &receipt.checks {
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            c.name,
            c.state.as_str(),
            c.command.as_deref().unwrap_or("—"),
            c.summary,
        ));
    }
    // The gate name is shared with the repair helper. Terminal-reverify keeps
    // its own mode, which the catalog never nominates, so it stays read-only.
    let (gate_mode, active_run) = match &mode {
        PreflightReceiptMode::Ordinary => (
            super::format_repair::PREFLIGHT_ORDINARY_MODE,
            verification_map_passed.then_some(run_id),
        ),
        PreflightReceiptMode::TerminalReverify { .. } => ("terminal-reverify", None),
    };
    out.push_str(
        &super::finalize_check::render_repair_dispositions_for_target(
            &receipt.checks,
            super::format_repair::PREFLIGHT_GATE,
            gate_mode,
            prompt,
            raw,
            active_run,
        ),
    );
    out
}

fn record_pipeline_run(
    repo: &Path,
    prompt: &Path,
    raw: &[u8],
    run: &str,
    operation: &str,
) -> Result<(), String> {
    let common = super::usage::git_common_dir_in(repo)?;
    let store =
        pipeline::report::EvidenceStore::open(&common).map_err(|error| error.to_string())?;
    match store.read(run, "run") {
        Ok(_) => return Ok(()),
        Err(pipeline::usage::StoreError::NotFound(_)) => {}
        Err(error) => return Err(error.to_string()),
    }
    let roster =
        pipeline::report::read_design_roster_version(repo).map_err(|error| error.to_string())?;
    let source = prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
        .map(|stem| prompt.with_file_name(format!("{stem}.md")));
    let source_bytes = source.as_ref().and_then(|path| std::fs::read(path).ok());
    let source_sha256 = source_bytes
        .as_ref()
        .map(|bytes| pipeline::usage::digest_bytes(bytes));
    let source_snapshot = source_bytes
        .as_ref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok());
    let text = String::from_utf8_lossy(raw);
    let tasks = super::finalize_check::task_checkbox_projection(&text);
    let tasks: Vec<_> = tasks.checked.into_iter().chain(tasks.unchecked).collect();
    let criteria = super::test_plan_table::parse_criterion_contract(&text)
        .ok()
        .flatten()
        .map(|contract| contract.value());
    let executable = std::env::current_exe().ok();
    let executable_sha256 = executable
        .as_ref()
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| pipeline::usage::digest_bytes(&bytes));
    let content = serde_json::json!({"workload":"pipeline", "source_path":source,"source_sha256":source_sha256,
        "prompt_path":prompt,"prompt_sha256":pipeline::usage::digest_bytes(raw),"git_base":get_head_sha(repo),"git_head":get_head_sha(repo),
        "source_snapshot":source_snapshot,"prompt_snapshot":std::str::from_utf8(raw).ok(),
        "documentation_binding":documentation_run_binding(repo, &text).map(|mut binding| {
            binding["source_snapshot"] = serde_json::json!(source_snapshot);
            binding
        }),
        "gal_version":env!("CARGO_PKG_VERSION"),"executable_path":executable,"executable_sha256":executable_sha256,"worktree":repo,
        "design_roster_version":roster.design_roster_version,"design_roster_reason":roster.reason,"expected_tasks":tasks,"expected_criteria":criteria});
    store
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "run".into(),
            operation_id: operation.into(),
            run_id: run.into(),
            plan_generation: source_sha256,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "run".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: unix_seconds_now().saturating_mul(1000),
            content_hash: pipeline::usage::digest_bytes(
                &serde_json::to_vec(&content).map_err(|error| error.to_string())?,
            ),
            content,
        })
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Records the pin of a retained preflight receipt as one immutable history record of the
/// current run, ending at the given epoch second.
fn record_prior_pin(prompt: &Path, retained: &Path, until: u64) -> Result<(), String> {
    use super::usage_capture as capture;

    if until == 0 || until > unix_seconds_now() {
        return Err("--effective-until must be a past or current positive epoch second".into());
    }
    let current = read_pin(prompt)
        .map_err(|e| format!("current receipt is unavailable or invalid: {e:?}"))?;
    let bytes =
        std::fs::read(retained).map_err(|e| format!("cannot read retained receipt: {e}"))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| format!("invalid retained receipt: {e}"))?;
    let prior = parse_pin_text(text).map_err(|e| format!("invalid retained receipt: {e:?}"))?;
    if prior.run_id != current.run_id {
        return Err("retained receipt run_id does not match current receipt".into());
    }
    let repo = std::env::current_dir().map_err(|e| e.to_string())?;
    let common = super::usage::git_common_dir_in(&repo)?;
    let worktree = std::fs::canonicalize(&repo).map_err(|e| e.to_string())?;
    let prompt = std::fs::canonicalize(repo.join(prompt)).map_err(|e| e.to_string())?;
    let scope = super::dispatch::resolve_scope(&prompt)?;
    let worktree_text = capture::evidence_path_text(&worktree);
    let prompt_text = capture::evidence_path_text(&prompt);
    let fixed = capture::plan_evidence_run_id(&common, &worktree, &prompt);
    let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
    let history = capture::read_pin_history(
        &store,
        &fixed,
        &worktree_text,
        &prompt_text,
        &scope,
        &current.run_id,
    )?;
    let start = history.last().map_or(0, |entry| entry.effective_until_unix);
    if until <= start {
        return Err("--effective-until must follow the previous record".into());
    }
    capture::publish_pin_history(
        &common,
        &worktree,
        capture::PinHistory {
            canonical_worktree: worktree_text,
            canonical_prompt_path: prompt_text,
            plan_scope: scope,
            run_id: prior.run_id,
            host: prior.host.unwrap_or_else(|| "none".into()),
            dispatch_mode: prior.dispatch_mode.as_str().into(),
            effective_from_unix: start,
            effective_until_unix: until,
            source_receipt_sha256: Some(pipeline::usage::digest_bytes(&bytes)),
        },
    )?;
    Ok(())
}

/// Run `gal pipeline-preflight`. Parse args, classify input, run checks, write receipt.
pub(crate) fn cmd_pipeline_preflight(args: &[String]) -> ExitCode {
    cmd_pipeline_preflight_observed(args, None)
}

pub(crate) fn cmd_pipeline_preflight_observed(
    args: &[String],
    entry_association: Option<super::report_capture::RunAssociation>,
) -> ExitCode {
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let parsed = match parse_args(&rest) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("gal pipeline-preflight: {e}");
            return if e.starts_with("receipt scope resolution:") {
                ExitCode::Error
            } else {
                ExitCode::Usage
            };
        }
    };

    if let Some((retained, until)) = &parsed.prior_pin {
        return match record_prior_pin(&parsed.prompt, retained, *until) {
            Ok(()) => ExitCode::Success,
            Err(error) => {
                eprintln!("gal pipeline-preflight: cannot record prior pin: {error}");
                ExitCode::Error
            }
        };
    }

    // Classify via the shared classifier (not reimplemented).
    let kind = resolve_pipeline_input(&parsed.prompt);
    match kind {
        PipelineInput::SourcePlan => {
            eprintln!(
                "gal pipeline-preflight: '{}' is a source plan (.dev/plans/). Run on the execution prompt (.dev/plans/*.prompt.md) instead.",
                parsed.prompt.display()
            );
            return ExitCode::Usage;
        }
        PipelineInput::RawSpec => {
            if parsed.terminal_reverify {
                eprintln!(
                    "gal pipeline-preflight: --terminal-reverify requires an execution prompt input, not a raw task spec"
                );
                return ExitCode::Usage;
            }
            // Allow raw specs — they may lack some sections; checks will NotRun appropriately.
        }
        PipelineInput::Prompt => {}
    }

    if !parsed.prompt.exists() {
        eprintln!(
            "gal pipeline-preflight: prompt not found: {}",
            parsed.prompt.display()
        );
        return ExitCode::Usage;
    }

    let resume_pin = matching_resume_pin(&parsed.prompt);

    let table = dispatch::routing::load_routing_default();
    println!(
        "{}",
        render_route_line(&table, parsed.host.as_deref(), parsed.dispatch_mode)
    );
    for w in &table.warnings {
        eprintln!("warning: {w}");
    }

    let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // An archived source stays unwritable, so a closed scope refuses before any write.
    if let (Ok(common), Ok(scope)) = (
        super::usage::git_common_dir_in(&repo_root),
        super::dispatch::resolve_scope(&parsed.prompt),
    ) {
        if let Err(error) =
            super::report_capture::refuse_closed_worktree(&common, &repo_root, Some(&scope), None)
        {
            eprintln!("gal pipeline-preflight: {error}");
            return ExitCode::Error;
        }
    }
    let entry_scope = super::dispatch::resolve_scope(&parsed.prompt).unwrap_or_default();
    // An invalid parent chain refuses before any write.
    if let Some(root) = &parsed.entry_operation {
        let checked = super::usage::git_common_dir_in(&repo_root)
            .map_err(super::report_capture::CaptureError)
            .and_then(|common| {
                super::report_capture::check_entry_parent(&common, &repo_root, &entry_scope, root)
            });
        if let Err(error) = checked {
            eprintln!("gal pipeline-preflight: {error}");
            return ExitCode::Usage;
        }
    }
    let prompt_sha256 = |bytes: &[u8]| pipeline::usage::digest_bytes(bytes);
    // A precondition refusal only records what was observed. It writes no receipt, run or pin.
    if let Some(path) = &parsed.precondition_refusal {
        let verified = std::fs::read(&parsed.prompt)
            .and_then(|prompt| Ok((prompt, std::fs::read(path)?)))
            .map_err(|error| error.to_string())
            .and_then(|(prompt, bytes)| {
                let evidence = refusal_evidence(&bytes, &prompt, &repo_root, &entry_scope)?;
                Ok((prompt_sha256(&prompt), evidence))
            });
        let (digest, evidence) = match verified {
            Ok(verified) => verified,
            Err(error) => {
                eprintln!("gal pipeline-preflight: precondition refusal rejected: {error}");
                return ExitCode::Usage;
            }
        };
        let request = serde_json::json!({"command":"pipeline-preflight", "prompt":parsed.prompt, "precondition_refusal":path});
        let recorded =
            super::report_capture::PipelineObservation::start(&repo_root, &parsed.prompt, request)
                .is_some_and(|observation| {
                    close_entry(
                        observation,
                        ExitCode::Error,
                        serde_json::json!({"outcome":"refused", "reason":"precondition-refusal"}),
                        super::report_capture::EntryNote {
                            kind: "precondition-refusal",
                            prompt_sha256: digest,
                            root: parsed.entry_operation.clone(),
                            evidence,
                        },
                    )
                });
        if !recorded {
            eprintln!("gal pipeline-preflight: precondition refusal was not recorded");
        }
        return ExitCode::Error;
    }
    let mut observation = (!parsed.terminal_reverify).then(|| {
        super::report_capture::PipelineObservation::start(&repo_root, &parsed.prompt,
            serde_json::json!({"command":"pipeline-preflight", "prompt":parsed.prompt, "receipt":parsed.receipt}))
    }).flatten();
    if let (Some(observation), Some(association)) = (observation.as_mut(), entry_association) {
        observation.run = association;
    }
    let raw = std::fs::read(&parsed.prompt).unwrap_or_default();
    let prompt_text = String::from_utf8(raw.clone()).unwrap_or_default();
    // A repair attempt that cannot be recorded must not authorize execution.
    if parsed.entry_operation.is_some() && observation.is_none() {
        eprintln!("gal pipeline-preflight: cannot record the entry chain attempt");
        return ExitCode::Error;
    }
    let entry_note = || super::report_capture::EntryNote {
        kind: "preflight",
        prompt_sha256: prompt_sha256(&raw),
        root: parsed.entry_operation.clone(),
        evidence: serde_json::Value::Null,
    };

    let retired_marker = check_retired_marker(&prompt_text);
    let cursor = read_resume_cursor(&prompt_text);

    let mut checks = if parsed.terminal_reverify {
        vec![
            retired_marker,
            check_workflow_done(&prompt_text),
            check_terminal_tasks_checked(&prompt_text),
            check_terminal_cursor_closed(&prompt_text),
            check_terminal_working_tree_clean(&repo_root),
            check_wrong_plan(&parsed.prompt, &repo_root),
        ]
    } else {
        vec![
            retired_marker,
            check_tasks_well_formed(&prompt_text),
            check_test_plan_present(&prompt_text),
            check_retry_handoff_shape(&prompt_text),
            check_no_root_blocking(&prompt_text),
            check_workflow_not_done(&prompt_text),
            check_wrong_plan(&parsed.prompt, &repo_root),
            check_integration_branch(&repo_root, &prompt_text),
            super::prompt_check::prompt_size_check(
                raw.len(),
                super::prompt_check::PROMPT_RUNTIME_LIMIT,
            ),
        ]
    };

    if !parsed.terminal_reverify {
        // Reuse prompt-check's evaluator instead of maintaining another map parser.
        checks.extend(super::prompt_check::verification_map_checks(&prompt_text));
        if let Some(check) =
            super::prompt_check::criterion_source_parity(&prompt_text, &parsed.prompt)
        {
            checks.push(check);
        }
    } else {
        checks.extend(super::documentation_verification::terminal_checks(
            &repo_root,
            &parsed.prompt,
            &prompt_text,
        ));
        match read_criterion_manifest(&repo_root, &parsed.prompt, &prompt_text) {
            Ok(None) => {}
            result => checks.push(CheckOutcome {
                name: "criterion-terminal-reverify".into(),
                command: None,
                state: if result.is_ok() {
                    CheckState::Pass
                } else {
                    CheckState::Fail
                },
                summary: result
                    .map(|_| "frozen criterion manifest and prompt match".into())
                    .unwrap_or_else(|error| error),
            }),
        }
    }

    if kind == PipelineInput::Prompt
        && !parsed.terminal_reverify
        && parsed.host.is_none()
        && parsed.host_session.is_none()
        && !preflight_pin_exists(&parsed.prompt)
        && std::env::var("GAL_ENTRY_RECOVERY").as_deref() == Ok("merged")
    {
        checks.extend(post_recovery_checks(&repo_root, &parsed.prompt));
    }

    if let Some(parent) = parsed.receipt.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!(
                "gal pipeline-preflight: cannot create receipt dir {}: {e}",
                parent.display()
            );
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Error,
                    serde_json::json!({"outcome":"refused", "reason":"receipt-directory-unavailable","error":e.to_string()}),
                    entry_note(),
                );
            }
            return ExitCode::Error;
        }
    }

    let mode = if parsed.terminal_reverify {
        PreflightReceiptMode::TerminalReverify {
            repo_root: &repo_root,
            prompt_text: &prompt_text,
        }
    } else {
        PreflightReceiptMode::Ordinary
    };
    let runtime_identity = match standalone_runtime_identity(&parsed.prompt, &repo_root) {
        Ok(identity) => identity,
        Err(error) => {
            eprintln!("gal pipeline-preflight: {error}");
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Error,
                    serde_json::json!({"outcome":"refused", "reason":"runtime-identity-unavailable","error":error}),
                    entry_note(),
                );
            }
            return ExitCode::Error;
        }
    };
    let run_association = observation
        .as_ref()
        .map(|observation| observation.association())
        .or_else(|| {
            let common = super::usage::git_common_dir_in(&repo_root).ok()?;
            let canonical_receipt = repo_root.join(default_receipt_path(&parsed.prompt).ok()?);
            Some(super::report_capture::resolve_run(
                &common,
                &canonical_receipt,
            ))
        });
    let run_id = match &run_association {
        Some(super::report_capture::RunAssociation::Bound(run)) => run.clone(),
        Some(super::report_capture::RunAssociation::Unknown) => String::new(),
        // A retired run is never revived by its remaining pin.
        _ => resume_pin
            .map(|pin| pin.run_id)
            .filter(|run| {
                super::usage::git_common_dir_in(&repo_root).map_or(true, |common| {
                    super::report_capture::refuse_retired_run(&common, run).is_ok()
                })
            })
            .unwrap_or_else(new_run_id),
    };
    let prior_pin = (!parsed.terminal_reverify)
        .then(|| read_pin(&parsed.prompt).ok())
        .flatten();
    let pin_changed = prior_pin.as_ref().is_some_and(|pin| {
        pin.run_id == run_id
            && (pin.host != parsed.host || pin.dispatch_mode != parsed.dispatch_mode)
    });
    if !parsed.terminal_reverify && !run_id.is_empty() && kind == PipelineInput::Prompt {
        if let Some(reason) = pin_switch_refusal(
            &repo_root,
            &parsed.prompt,
            parsed.host.as_deref(),
            parsed.dispatch_mode,
            &run_id,
        ) {
            eprintln!("gal pipeline-preflight: {reason}");
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Usage,
                    serde_json::json!({"outcome":"refused", "reason":"pin-switch-refused"}),
                    entry_note(),
                );
            }
            return ExitCode::Usage;
        }
    }
    if !parsed.terminal_reverify && (parsed.host.is_some() || pin_changed) {
        match unresolved_host_attempt(&parsed.prompt) {
            Ok(Some(attempt_id)) => {
                eprintln!(
                    "gal pipeline-preflight: unresolved host attempt {attempt_id}; refusing to re-pin"
                );
                if let Some(mut observation) = observation.take() {
                    if let super::report_capture::RunAssociation::Bound(run) =
                        observation.association()
                    {
                        match observation.pipeline_operation(
                            &run,
                            &repo_root,
                            parsed.host.as_deref(),
                            parsed.host_session.as_deref(),
                        ) {
                            Ok(operation) => println!("operation_id: {operation}"),
                            Err(error) => eprintln!("pipeline evidence capture failed: {error}"),
                        }
                    }
                    close_entry(
                        observation,
                        ExitCode::Usage,
                        serde_json::json!({"outcome":"refused", "reason":"unresolved-host-attempt", "attempt_id":attempt_id}),
                        entry_note(),
                    );
                }
                return ExitCode::Usage;
            }
            Err(error) => {
                eprintln!("gal pipeline-preflight: {error}");
                if let Some(observation) = observation.take() {
                    close_entry(
                        observation,
                        ExitCode::Error,
                        serde_json::json!({"outcome":"refused", "reason":"host-attempt-unavailable", "error":error}),
                        entry_note(),
                    );
                }
                return ExitCode::Error;
            }
            Ok(None) => {}
        }
    }
    let mut manifest_digest = None;
    let failed_parity = checks.iter().find(|check| {
        check.name == "criterion-source-parity" && matches!(check.state, CheckState::Fail)
    });
    if let Some(parity) = failed_parity.filter(|_| !parsed.terminal_reverify) {
        if let Ok(Some(contract)) = super::test_plan_table::parse_criterion_contract(&prompt_text) {
            let rows = files_failure_rows(parity, &contract.files(&prompt_text));
            checks.extend(rows);
        }
    }
    if !parsed.terminal_reverify
        && checks
            .iter()
            .all(|check| matches!(check.state, CheckState::Pass | CheckState::Advisory))
    {
        match freeze_criterion_manifest(&repo_root, &parsed.prompt, &prompt_text, &run_id) {
            Ok(digest) => manifest_digest = digest,
            Err(error) => checks.push(CheckOutcome {
                name: "criterion-membership-freeze".into(),
                command: None,
                state: CheckState::Fail,
                summary: error,
            }),
        }
    }
    let receipt = Receipt { checks };
    let mut content = render_receipt(
        &receipt,
        &parsed.prompt,
        &cursor,
        mode,
        &runtime_identity,
        parsed.host.as_deref(),
        parsed.dispatch_mode,
        &run_id,
        &raw,
    );
    let bound = matches!(
        run_association,
        Some(super::report_capture::RunAssociation::Bound(_))
    );
    let mut pipeline_operation_id = None;
    if !parsed.terminal_reverify && !run_id.is_empty() && (receipt.passed() || bound) {
        if !content.lines().any(|line| line.starts_with("run_id: ")) {
            content.push_str(&format!("\nrun_id: {run_id}\n"));
        }
        if let Some(observation) = observation.as_mut() {
            match observation.pipeline_operation(
                &run_id,
                &repo_root,
                parsed.host.as_deref(),
                parsed.host_session.as_deref(),
            ) {
                Ok(operation) => {
                    content.push_str(&format!("\noperation_id: {operation}\n"));
                    if let Err(error) =
                        record_pipeline_run(&repo_root, &parsed.prompt, &raw, &run_id, &operation)
                    {
                        eprintln!("pipeline evidence capture failed: {error}");
                    }
                    pipeline_operation_id = Some(operation);
                }
                Err(error) => eprintln!("pipeline evidence capture failed: {error}"),
            }
        }
    } else if !parsed.terminal_reverify {
        content = content
            .lines()
            .filter(|line| {
                !["run_id: ", "host: ", "dispatch_mode: "]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        if matches!(
            run_association,
            Some(super::report_capture::RunAssociation::Unknown)
        ) {
            content.push_str("run_association: run-association-unknown\n");
        }
    }
    if let Some(digest) = manifest_digest {
        content.push_str(&format!("\ncriterion_manifest_sha256: {digest}\n"));
    } else if !parsed.terminal_reverify
        && !super::test_plan_table::has_criteria_column(&prompt_text)
    {
        content.push_str("\ncriterion_membership: legacy-unknown\n");
    }
    if !parsed.terminal_reverify {
        let orchestrator = bind_orchestrator(
            parsed.host.as_deref(),
            parsed.host_session.as_deref(),
            &repo_root,
            &plan_scope_of(&parsed.prompt),
            unix_seconds_now(),
        );
        content.push_str(&orchestrator.render());
    }
    if pin_changed
        && !run_id.is_empty()
        && (receipt.passed() || bound)
        && content.lines().any(|line| line.starts_with("host: "))
    {
        let result = (|| -> Result<(), String> {
            use super::usage_capture as capture;
            let common = super::usage::git_common_dir_in(&repo_root)?;
            let worktree = std::fs::canonicalize(&repo_root).map_err(|e| e.to_string())?;
            let prompt =
                std::fs::canonicalize(repo_root.join(&parsed.prompt)).map_err(|e| e.to_string())?;
            let scope = super::dispatch::resolve_scope(&prompt)?;
            let worktree_text = capture::evidence_path_text(&worktree);
            let prompt_text = capture::evidence_path_text(&prompt);
            let fixed = capture::plan_evidence_run_id(&common, &worktree, &prompt);
            let store =
                pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
            #[cfg(test)]
            tests::run_pin_history_test_hook();
            let history = capture::read_pin_history(
                &store,
                &fixed,
                &worktree_text,
                &prompt_text,
                &scope,
                &run_id,
            )?;
            let pin = prior_pin.as_ref().expect("changed pin exists");
            let host = pin.host.as_deref().unwrap_or("none");
            let mode = pin.dispatch_mode.as_str();
            let start = match history.last() {
                Some(last) if last.host == host && last.dispatch_mode == mode => {
                    last.effective_from_unix
                }
                Some(last) => last.effective_until_unix,
                None => 0,
            };
            capture::publish_pin_history(
                &common,
                &worktree,
                capture::PinHistory {
                    canonical_worktree: worktree_text,
                    canonical_prompt_path: prompt_text,
                    plan_scope: scope,
                    run_id: run_id.clone(),
                    host: host.into(),
                    dispatch_mode: mode.into(),
                    effective_from_unix: start,
                    effective_until_unix: unix_seconds_now(),
                    source_receipt_sha256: None,
                },
            )?;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("gal pipeline-preflight: cannot publish pin history: {error}");
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Error,
                    serde_json::json!({"outcome":"refused", "reason":"pin-history-unavailable", "error":error}),
                    entry_note(),
                );
            }
            return ExitCode::Error;
        }
    }
    // Record before the receipt write, and print the id after the summary lines.
    let mut entry_line = None;
    if let Some(observation) = observation {
        match observation.finish_entry(
            receipt.exit_code(),
            serde_json::json!({"outcome":if receipt.passed() { "pass" } else { "refused" }, "receipt_text":content, "receipt_sha256":pipeline::usage::digest_bytes(content.as_bytes())}),
            entry_note(),
        ) {
            Ok(operation) => entry_line = Some(format!("entry_operation_id: {operation}")),
            Err(error) => {
                eprintln!("pipeline evidence capture failed: {error}");
                if parsed.entry_operation.is_some() {
                    return ExitCode::Error;
                }
            }
        }
    }
    if let Err(e) = std::fs::write(&parsed.receipt, &content) {
        eprintln!(
            "gal pipeline-preflight: cannot write receipt {}: {e}",
            parsed.receipt.display()
        );
        if let Some(line) = entry_line {
            println!("{line}");
        }
        return ExitCode::Error;
    }

    println!(
        "gal pipeline-preflight: {} ({} check(s)) cursor={} → {}",
        if receipt.passed() { "pass" } else { "fail" },
        receipt.checks.len(),
        cursor,
        parsed.receipt.display()
    );
    if let Some(operation) = pipeline_operation_id {
        println!("operation_id: {operation}");
    }
    if let Some(line) = entry_line {
        println!("{line}");
    }
    receipt.exit_code()
}

#[cfg(test)]
mod tests {
    #[test]
    fn report_entry_refusal_evidence_matches_every_precondition_row() {
        let dir = tempfile::TempDir::new().unwrap();
        let prompt = "## Preconditions\n\n| ID | Requirement | Check command | Expected result | How to satisfy |\n| --- | --- | --- | --- | --- |\n| PC-01 | Tool | `tool --version` | version | Install |\n| PC-02 | Token | `tool whoami` | name | Sign in |\n\n## Tasks\n";
        let evidence = serde_json::json!({
            "schema_version": 1,
            "prompt_sha256": pipeline::usage::digest_bytes(prompt.as_bytes()),
            "worktree": dir.path(),
            "plan_scope": "entry",
            "reason": "PC-01 is unmet",
            "rows": [
                {"id":"PC-01","command":"`tool --version`","expected":"version","status":"observed","exit_status":127,"stdout":"","stderr":"not found"},
                {"id":"PC-02","command":"`tool whoami`","expected":"name","status":"not-run"}
            ]
        });
        let check = |value: &serde_json::Value| {
            super::refusal_evidence(
                &serde_json::to_vec(value).unwrap(),
                prompt.as_bytes(),
                dir.path(),
                "entry",
            )
        };
        assert_eq!(check(&evidence).unwrap(), evidence);
        for (pointer, value) in [
            ("/schema_version", serde_json::json!(2)),
            ("/prompt_sha256", serde_json::json!("0")),
            ("/worktree", serde_json::json!(dir.path().join("other"))),
            ("/plan_scope", serde_json::json!("other")),
            ("/reason", serde_json::json!(" ")),
            ("/rows/0/command", serde_json::json!("`tool --help`")),
            ("/rows/0/expected", serde_json::json!("help")),
            ("/rows/0/exit_status", serde_json::Value::Null),
            ("/rows/0/stderr", serde_json::Value::Null),
            ("/rows/0/status", serde_json::json!("passed")),
            ("/rows/1/status", serde_json::json!("observed")),
        ] {
            let mut changed = evidence.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert!(check(&changed).is_err(), "{pointer}");
        }
        for rows in [
            serde_json::json!([evidence["rows"][0]]),
            serde_json::json!([evidence["rows"][0], evidence["rows"][0]]),
            serde_json::json!([
                {"id":"PC-01","command":"`tool --version`","expected":"version","status":"not-run"},
                evidence["rows"][1]
            ]),
        ] {
            let mut changed = evidence.clone();
            changed["rows"] = rows;
            assert!(check(&changed).is_err(), "{changed}");
        }
    }

    #[test]
    fn report_entry_options_refuse_conflicting_preflight_options() {
        let parse = |extra: &[&str]| {
            let mut args = vec!["plan.prompt.md".to_string()];
            args.extend(extra.iter().map(|arg| arg.to_string()));
            super::parse_args(&args)
        };
        let refusal = ["--precondition-refusal", "evidence.json"];
        let chain = ["--entry-operation", "op-0000000000000000"];
        assert!(parse(&[refusal, chain].concat()).is_ok());
        for extra in [
            [&chain[..], &chain[..]].concat(),
            [&refusal[..], &["--receipt", "r.md"]].concat(),
            [&refusal[..], &["--host", "claude"]].concat(),
            [&refusal[..], &["--terminal-reverify"]].concat(),
            [&chain[..], &["--terminal-reverify"]].concat(),
            [
                &chain[..],
                &["--record-prior-pin", "r.md", "--effective-until", "1"],
            ]
            .concat(),
            vec!["--entry-operation"],
        ] {
            assert!(parse(&extra).is_err(), "{extra:?}");
        }
    }

    /// Writes a source plan and its prompt, then returns the failed parity row
    /// and the freeze rows added for it, both from the production functions.
    fn dedup_rows(
        source_pass: &str,
        source_files: [&str; 2],
        prompt_files: [&str; 2],
    ) -> (super::CheckOutcome, Vec<super::CheckOutcome>) {
        let (first, second) = (format!("T-{:02}", 1), format!("T-{:02}", 2));
        let probe = format!("TP-{:02}", 1);
        let plan = |pass: &str, files: [&str; 2]| {
            let [one, two] = files;
            format!(
                "# Contract\n\n## Requirements\n\n- [ ] R1 behavior\n\n## Tasks\n\n- [ ] {first} behavior\n{one}- [ ] {second} behavior\n{two}\n## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {probe} | unit | Behavior | {first}, {second} | [{{\"criterion_id\":\"behavior\",\"requirements\":[\"R1\"],\"gate_id\":\"verification\",\"pass_condition\":\"{pass}\",\"source_kind\":\"test\",\"target\":null,\"security\":null}}] |\n"
            )
        };
        let dir = tempfile::TempDir::new().unwrap();
        let prompt_path = dir.path().join("contract.prompt.md");
        let prompt = plan("works", prompt_files);
        std::fs::write(
            dir.path().join("contract.md"),
            plan(source_pass, source_files),
        )
        .unwrap();
        std::fs::write(&prompt_path, &prompt).unwrap();
        let parity = crate::commands::prompt_check::criterion_source_parity(&prompt, &prompt_path)
            .expect("the plan has a Criteria column");
        assert_eq!(parity.state, super::CheckState::Fail, "{}", parity.summary);
        let contract = crate::commands::test_plan_table::parse_criterion_contract(&prompt)
            .unwrap()
            .unwrap();
        let rows = super::files_failure_rows(&parity, &contract.files(&prompt));
        (parity, rows)
    }

    const DEDUP_VALID: &str = "  - **Files**: `product.txt`\n";
    const DEDUP_BROKEN: &str = "  - **Files**: product.txt\n";

    #[test]
    fn canonical_preflight_dedup_same_files_error_adds_no_row() {
        let (parity, rows) = dedup_rows(
            "works",
            [DEDUP_BROKEN, DEDUP_VALID],
            [DEDUP_BROKEN, DEDUP_VALID],
        );
        assert!(
            parity.summary.contains("invalid Files field"),
            "{}",
            parity.summary
        );
        assert!(rows.is_empty(), "{rows:?}");
    }

    #[test]
    fn canonical_preflight_dedup_distinct_causes_keep_both_rows() {
        let (parity, rows) = dedup_rows("differs", [DEDUP_VALID; 2], [DEDUP_BROKEN, DEDUP_VALID]);
        assert!(
            !parity.summary.contains("invalid Files field"),
            "{}",
            parity.summary
        );
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].name, "criterion-membership-freeze");
        assert_eq!(rows[0].state, super::CheckState::Fail);
        assert!(
            rows[0].summary.contains("invalid Files field"),
            "{}",
            rows[0].summary
        );

        // Files errors in two different tasks are two causes.
        let (parity, rows) = dedup_rows(
            "works",
            [DEDUP_VALID, DEDUP_BROKEN],
            [DEDUP_BROKEN, DEDUP_VALID],
        );
        assert!(
            parity.summary.contains(&format!("T-{:02}", 2)),
            "{}",
            parity.summary
        );
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(
            rows[0].summary.contains(&format!("T-{:02}", 1)),
            "{}",
            rows[0].summary
        );
    }

    #[test]
    fn canonical_preflight_dedup_valid_files_adds_no_row() {
        let (_, rows) = dedup_rows("differs", [DEDUP_VALID; 2], [DEDUP_VALID; 2]);
        assert!(rows.is_empty(), "{rows:?}");
    }

    #[test]
    fn pin_history_rejects_incomplete_and_invalid_arguments() {
        for args in [
            vec!["p.prompt.md", "--record-prior-pin", "old"],
            vec!["p.prompt.md", "--effective-until", "10"],
            vec!["p.prompt.md", "--record-prior-pin"],
            vec![
                "p.prompt.md",
                "--record-prior-pin",
                "old",
                "--effective-until",
            ],
            vec![
                "p.prompt.md",
                "--record-prior-pin",
                "old",
                "--effective-until",
                "bad",
            ],
            vec![
                "p.prompt.md",
                "--record-prior-pin",
                "old",
                "--effective-until",
                "10",
                "--terminal-reverify",
            ],
        ] {
            assert!(
                super::parse_args(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).is_err(),
                "{args:?}"
            );
        }
    }
    use super::*;

    #[test]
    fn historical_source_versions() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        assert!(std::process::Command::new("git")
            .current_dir(repo)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        std::fs::create_dir_all(repo.join(".dev/plans")).unwrap();
        let source = repo.join(".dev/plans/versions.md");
        let prompt = repo.join(".dev/plans/versions.prompt.md");
        let source_text = "# Versions\nfirst source\n";
        let prompt_text = "# Versions\nfirst prompt\n";
        std::fs::write(&source, source_text).unwrap();
        std::fs::write(&prompt, prompt_text).unwrap();
        let common = repo.join(".git");
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        record_pipeline_run(
            repo,
            &prompt,
            prompt_text.as_bytes(),
            "versions-run",
            "op-0123456789abcdef",
        )
        .unwrap();
        let record = store.read("versions-run", "run").unwrap().content;
        assert!(record["documentation_binding"].is_null());
        for (kind, text) in [("source", source_text), ("prompt", prompt_text)] {
            assert_eq!(record[format!("{kind}_snapshot")], text);
            assert_eq!(
                record[format!("{kind}_sha256")],
                pipeline::usage::digest_bytes(text.as_bytes())
            );
        }

        let task = format!("T-{:02}", 1usize);
        let probe = format!("TP-{:02}", 1usize);
        let criteria = r#"[{"criterion_id":"probe","requirements":["R1"],"gate_id":"gate","pass_condition":"works","source_kind":"test","target":null,"security":null}]"#;
        let contract = format!(
            "## Requirements\n- [ ] R1 behavior\n## Tasks\n- [ ] {task} behavior\n  - **Files**: `product.txt`\n## Test Plan\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {probe} | unit | probe | {task} | {criteria} |\n"
        );
        std::fs::write(repo.join("product.txt"), "product\n").unwrap();
        let digest = freeze_criterion_manifest(repo, &prompt, &contract, "versions-run")
            .unwrap()
            .unwrap();
        let manifest = store
            .read("versions-run", &format!("criterion-manifest-{digest}"))
            .unwrap()
            .content;
        assert_eq!(manifest["source_snapshot"], source_text);
        assert_eq!(
            manifest["source_sha256"],
            pipeline::usage::digest_bytes(source_text.as_bytes())
        );
    }
    #[test]
    fn shared_verification_map_evaluator_accepts_complete_map_and_rejects_missing_layer() {
        let valid = minimal_prompt();
        assert!(super::super::prompt_check::verification_map_checks(&valid)
            .iter()
            .all(|check| check.state == CheckState::Pass));

        let undercovered = valid.replace("\"cli_surface\":false", "\"cli_surface\":true");
        let outcomes = super::super::prompt_check::verification_map_checks(&undercovered);
        assert!(outcomes
            .iter()
            .any(|check| check.name.starts_with("verification-map-")
                && check.state == CheckState::Fail));
    }

    #[test]
    fn failed_preflight_receipts_do_not_expose_a_usable_pin() {
        let task_id = format!("{}-{:02}", "T", 1usize);
        let failed = Receipt {
            checks: vec![CheckOutcome {
                name: format!("verification-map-{task_id}"),
                command: None,
                state: CheckState::Fail,
                summary: "Verification Map is malformed or missing required coverage".into(),
            }],
        };
        let text = render_receipt(
            &failed,
            Path::new(".dev/plans/example.prompt.md"),
            "—",
            PreflightReceiptMode::Ordinary,
            "",
            Some("codex"),
            DispatchMode::Routed,
            "run-id",
            b"prompt",
        );

        assert!(text.contains("overall: fail"));
        assert!(!text.lines().any(|line| line.starts_with("run_id: ")));
        assert!(!text.lines().any(|line| line.starts_with("host: ")));
        assert!(!text.lines().any(|line| line.starts_with("dispatch_mode: ")));
    }

    #[test]
    fn recovery_classifier_excludes_raw_and_terminal_preflight() {
        // The pin receipt path is relative to the current directory, which
        // other tests change. Hold the shared guard so the directory stays put.
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let prompt = temp
            .path()
            .join(format!(".dev/plans/entry-{}.prompt.md", std::process::id()));
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&prompt, "prompt\n").unwrap();
        let prompt_text = prompt.to_string_lossy().into_owned();
        assert_eq!(
            fresh_prompt_entry(&["pipeline-preflight".into(), prompt_text.clone()]),
            Some(prompt.clone())
        );
        assert!(
            fresh_prompt_entry(&["pipeline-preflight".into(), "task-spec.md".into()]).is_none()
        );
        assert!(fresh_prompt_entry(&[
            "pipeline-preflight".into(),
            prompt_text.clone(),
            "--terminal-reverify".into()
        ])
        .is_none());
        assert!(fresh_prompt_entry(&[
            "pipeline-preflight".into(),
            prompt_text.clone(),
            "--host".into(),
            "codex".into(),
        ])
        .is_none());

        // The receipt path is relative to the current directory, so remove the
        // per-process scope directory even when an assertion fails.
        struct RemoveDir(PathBuf);
        impl Drop for RemoveDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
                // `remove_dir` fails on a non-empty parent, so shared roots stay.
                for parent in self.0.ancestors().skip(1) {
                    if parent.as_os_str().is_empty() || std::fs::remove_dir(parent).is_err() {
                        break;
                    }
                }
            }
        }
        let pinned_receipt =
            resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap();
        let _cleanup = RemoveDir(pinned_receipt.parent().unwrap().to_path_buf());
        std::fs::create_dir_all(pinned_receipt.parent().unwrap()).unwrap();
        std::fs::write(&pinned_receipt, "run_id: pinned-run\n").unwrap();
        assert!(fresh_prompt_entry(&["pipeline-preflight".into(), prompt_text]).is_none());
    }

    #[test]
    fn host_pin_requires_host_for_subagent_dispatch() {
        let repo = tempfile::TempDir::new().unwrap();
        let parsed = parse_args(&[
            repo.path()
                .join("p.prompt.md")
                .to_string_lossy()
                .into_owned(),
            "--dispatch".into(),
            "host-subagent".into(),
        ]);
        assert!(parsed.unwrap_err().contains("requires --host"));
    }

    #[test]
    fn host_pin_rejects_custom_receipt_path() {
        let repo = tempfile::TempDir::new().unwrap();
        let parsed = parse_args(&[
            repo.path()
                .join("p.prompt.md")
                .to_string_lossy()
                .into_owned(),
            "--host".into(),
            "claude".into(),
            "--receipt".into(),
            "x".into(),
        ]);
        assert!(parsed
            .unwrap_err()
            .contains("canonical preflight receipt path"));
    }

    #[test]
    fn host_pin_reads_and_validates_canonical_receipt() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = dir.path().join(".dev/plans/plan.prompt.md");
        let receipt = dir
            .path()
            .join(resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap());
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, "# pipeline-preflight receipt\nrun_id: run-1\nhost: codex\ndispatch_mode: host-subagent\n").unwrap();
        assert_eq!(
            read_pin(&prompt).unwrap(),
            PreflightPin {
                host: Some("codex".into()),
                dispatch_mode: DispatchMode::HostSubagent,
                run_id: "run-1".into()
            }
        );
        std::fs::write(&receipt, "host: codex\ndispatch_mode: host-subagent\n").unwrap();
        assert_eq!(read_pin(&prompt), Err(PinError::Unparseable));
    }

    #[test]
    fn host_pin_run_ids_are_nonempty_and_unique() {
        let first = new_run_id();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let second = new_run_id();
        assert!(!first.is_empty());
        assert_ne!(first, second);
    }

    #[test]
    fn host_pin_empty_run_id_is_unparseable() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = dir.path().join(".dev/plans/plan.prompt.md");
        let receipt = dir
            .path()
            .join(resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap());
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, "run_id: \nhost: claude\ndispatch_mode: routed\n").unwrap();
        assert_eq!(read_pin(&prompt), Err(PinError::Unparseable));
    }

    #[test]
    fn host_pin_started_attempt_is_detected() {
        let dir = tempfile::TempDir::new().unwrap();
        let attempts = dir.path().join("host-attempts");
        std::fs::create_dir_all(&attempts).unwrap();
        let manifest = attempts.join("attempt-7.json");
        std::fs::write(
            &manifest,
            r#"{"attempt_id":"attempt-7","log_path":"attempt-7.log"}"#,
        )
        .unwrap();
        std::fs::write(attempts.join("attempt-7.log"), "terminal_state:  started\n").unwrap();
        assert_eq!(
            unresolved_host_attempt_in(&attempts).unwrap().as_deref(),
            Some("attempt-7")
        );
    }

    #[test]
    fn host_pin_matching_coordinator_preserves_pin() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = dir.path().join(".dev/plans/plan.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&prompt, "prompt").unwrap();
        let receipt = resolve_receipt_path(Some(&prompt), None, "preflight.receipt.md").unwrap();
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(
            &receipt,
            "run_id: 99-7\nhost: claude\ndispatch_mode: host-subagent\n",
        )
        .unwrap();
        std::fs::write(
            receipt.parent().unwrap().join("coordinator.json"),
            r#"{"run_id":"99-7"}"#,
        )
        .unwrap();
        assert_eq!(
            matching_resume_pin(&prompt).unwrap(),
            PreflightPin {
                host: Some("claude".into()),
                dispatch_mode: DispatchMode::HostSubagent,
                run_id: "99-7".into()
            }
        );
    }

    fn switch_fixture(dir: &Path, publish: bool) -> PathBuf {
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "fixture@example.invalid"],
            vec!["config", "user.name", "Fixture"],
        ] {
            assert!(std::process::Command::new("git")
                .current_dir(dir)
                .args(&args)
                .status()
                .unwrap()
                .success());
        }
        let prompt = PathBuf::from(".dev/plans/switch.prompt.md");
        std::fs::create_dir_all(dir.join(".dev/plans")).unwrap();
        let task = format!("T-{:02}", 1);
        std::fs::write(
            dir.join(&prompt),
            format!("## Tasks\n- [ ] {task} — first\n"),
        )
        .unwrap();
        let receipt = dir.join(".dev/pipeline/switch/preflight.receipt.md");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(
            &receipt,
            "host: none\ndispatch_mode: routed\nrun_id: pin-run-1\n",
        )
        .unwrap();
        if publish {
            use super::super::usage_capture as capture;
            let custody =
                super::super::pipeline_driver::OperationCustody::acquire(dir, "switch").unwrap();
            let scope = super::super::dispatch::required_scope(
                &custody,
                dir,
                &dir.join(&prompt),
                "task",
                &task,
                "implement",
            )
            .unwrap();
            capture::publish_provider_attempt(
                &custody,
                &scope.key,
                &scope.facts,
                &scope.workdir,
                "attempt-a",
                &capture::ProviderRoute {
                    resolved_mode: "routed".into(),
                    host_identity: None,
                    effective_route: None,
                    route_sha256: None,
                    reason: "configured-route".into(),
                },
            )
            .unwrap();
        }
        prompt
    }

    #[test]
    fn a_pin_switch_beside_a_bound_run_chain_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), true);
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        let refused = pin_switch_refusal(&repo, &prompt, None, DispatchMode::Routed, "pin-run-2")
            .expect("a new run beside a bound chain is refused");
        assert!(refused.contains("pin-switch-refused"), "{refused}");
        let host_switch = pin_switch_refusal(
            &repo,
            &prompt,
            Some("codex"),
            DispatchMode::HostSubagent,
            "pin-run-1",
        );
        assert!(
            host_switch.is_none(),
            "a host and mode switch within the run is accepted"
        );
        assert!(pin_switch_refusal(
            &repo,
            &prompt,
            Some("codex"),
            DispatchMode::Routed,
            "pin-run-1"
        )
        .is_none());
        assert!(
            pin_switch_refusal(&repo, &prompt, None, DispatchMode::Routed, "pin-run-1").is_none(),
            "an unchanged pin is not a switch"
        );
    }

    #[test]
    fn a_pin_switch_without_any_bound_chain_is_allowed() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), false);
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        assert!(
            pin_switch_refusal(&repo, &prompt, None, DispatchMode::Routed, "pin-run-2").is_none()
        );
    }

    fn history_for_switch(
        repo: &Path,
        prompt: &Path,
    ) -> Vec<super::super::usage_capture::PinHistory> {
        use super::super::usage_capture as capture;
        let common = super::super::usage::git_common_dir_in(repo).unwrap();
        let tree = std::fs::canonicalize(repo).unwrap();
        let path = std::fs::canonicalize(repo.join(prompt)).unwrap();
        let fixed = capture::plan_evidence_run_id(&common, &tree, &path);
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        capture::read_pin_history(
            &store,
            &fixed,
            &capture::evidence_path_text(&tree),
            &capture::evidence_path_text(&path),
            &super::super::dispatch::resolve_scope(&path).unwrap(),
            "pin-run-1",
        )
        .unwrap()
    }

    static PIN_HISTORY_TEST_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
        std::sync::Mutex::new(None);

    pub(super) fn run_pin_history_test_hook() {
        let hook = PIN_HISTORY_TEST_HOOK.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
    }

    #[test]
    fn pin_history_same_second_switch_is_refused_without_publishing() {
        use super::super::usage_capture as capture;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), false);
        std::fs::write(dir.path().join(&prompt), minimal_prompt()).unwrap();
        let receipt = dir.path().join(".dev/pipeline/switch/preflight.receipt.md");
        let original_receipt = std::fs::read(&receipt).unwrap();
        let common = super::super::usage::git_common_dir_in(dir.path()).unwrap();
        let tree = std::fs::canonicalize(dir.path()).unwrap();
        let path = std::fs::canonicalize(dir.path().join(&prompt)).unwrap();
        let record = capture::PinHistory {
            canonical_worktree: capture::evidence_path_text(&tree),
            canonical_prompt_path: capture::evidence_path_text(&path),
            plan_scope: super::super::dispatch::resolve_scope(&path).unwrap(),
            run_id: "pin-run-1".into(),
            host: "claude".into(),
            dispatch_mode: "routed".into(),
            effective_from_unix: 0,
            effective_until_unix: 0,
            source_receipt_sha256: None,
        };
        *PIN_HISTORY_TEST_HOOK.lock().unwrap() = Some(Box::new(move || {
            let mut record = record;
            loop {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
                if now.subsec_millis() < 50 {
                    record.effective_until_unix = now.as_secs();
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            capture::publish_pin_history(&common, &tree, record).unwrap();
        }));
        let args = vec![
            "pipeline-preflight".into(),
            prompt.to_string_lossy().into_owned(),
            "--host".into(),
            "codex".into(),
        ];
        let result = cmd_pipeline_preflight_observed(
            &args,
            Some(super::super::report_capture::RunAssociation::Bound(
                "pin-run-1".into(),
            )),
        );
        assert!(matches!(result, ExitCode::Error));
        let history = history_for_switch(dir.path(), &prompt);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].host, "claude");
        assert_eq!(history[0].effective_until_unix, unix_seconds_now());
        assert_eq!(std::fs::read(receipt).unwrap(), original_receipt);
    }

    #[test]
    fn pin_history_host_switch_publishes_one_record() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), false);
        std::fs::write(dir.path().join(&prompt), minimal_prompt()).unwrap();
        let args = vec![
            "pipeline-preflight".into(),
            prompt.to_string_lossy().into_owned(),
            "--host".into(),
            "codex".into(),
        ];
        cmd_pipeline_preflight_observed(
            &args,
            Some(super::super::report_capture::RunAssociation::Bound(
                "pin-run-1".into(),
            )),
        );
        let history = history_for_switch(dir.path(), &prompt);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].host, "none");
        assert_eq!(read_pin(&prompt).unwrap().host.as_deref(), Some("codex"));
    }

    #[test]
    fn pin_history_none_switch_with_unresolved_attempt_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), false);
        let receipt = dir.path().join(".dev/pipeline/switch/preflight.receipt.md");
        std::fs::write(
            &receipt,
            "host: codex\ndispatch_mode: routed\nrun_id: pin-run-1\n",
        )
        .unwrap();
        let attempts = receipt.parent().unwrap().join("host-attempts");
        std::fs::create_dir_all(&attempts).unwrap();
        std::fs::write(attempts.join("a.json"), "{}").unwrap();
        std::fs::write(attempts.join("a.log"), "terminal_state:  started\n").unwrap();
        let args = vec![
            "pipeline-preflight".into(),
            prompt.to_string_lossy().into_owned(),
        ];
        assert!(matches!(
            cmd_pipeline_preflight_observed(
                &args,
                Some(super::super::report_capture::RunAssociation::Bound(
                    "pin-run-1".into()
                ))
            ),
            ExitCode::Usage
        ));
        assert!(history_for_switch(dir.path(), &prompt).is_empty());
    }

    #[test]
    fn pin_history_run_switch_with_evidence_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), true);
        assert!(pin_switch_refusal(
            dir.path(),
            &prompt,
            Some("codex"),
            DispatchMode::Routed,
            "pin-run-2"
        )
        .is_some());
    }

    #[test]
    fn pin_history_terminal_reverify_publishes_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), false);
        let args = vec![
            "pipeline-preflight".into(),
            prompt.to_string_lossy().into_owned(),
            "--terminal-reverify".into(),
            "--host".into(),
            "codex".into(),
        ];
        cmd_pipeline_preflight_observed(&args, None);
        assert!(history_for_switch(dir.path(), &prompt).is_empty());
    }

    #[test]
    fn pin_history_retry_after_receipt_write_failure_reuses_record() {
        let dir = tempfile::TempDir::new().unwrap();
        let _cwd = TestCwd::enter(dir.path());
        let prompt = switch_fixture(dir.path(), false);
        std::fs::write(dir.path().join(&prompt), minimal_prompt()).unwrap();
        let receipt = dir.path().join(".dev/pipeline/switch/preflight.receipt.md");
        let mut permissions = std::fs::metadata(&receipt).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&receipt, permissions.clone()).unwrap();
        let args = vec![
            "pipeline-preflight".into(),
            prompt.to_string_lossy().into_owned(),
            "--host".into(),
            "codex".into(),
        ];
        let association = || {
            Some(super::super::report_capture::RunAssociation::Bound(
                "pin-run-1".into(),
            ))
        };
        let first = cmd_pipeline_preflight_observed(&args, association());
        permissions.set_readonly(false);
        std::fs::set_permissions(&receipt, permissions).unwrap();
        assert!(matches!(first, ExitCode::Error));
        let original = history_for_switch(dir.path(), &prompt);
        assert_eq!(original.len(), 1);
        cmd_pipeline_preflight_observed(&args, association());
        assert_eq!(history_for_switch(dir.path(), &prompt), original);
        assert_eq!(read_pin(&prompt).unwrap().host.as_deref(), Some("codex"));
    }

    struct TestCwd {
        old: PathBuf,
        _guard: std::sync::MutexGuard<'static, ()>,
    }
    impl TestCwd {
        fn enter(path: &Path) -> Self {
            let lock = crate::commands::ENV_GUARD
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let old = std::env::current_dir().unwrap();
            std::env::set_current_dir(path).unwrap();
            Self { old, _guard: lock }
        }
    }
    impl Drop for TestCwd {
        fn drop(&mut self) {
            std::env::set_current_dir(&self.old).unwrap();
        }
    }

    #[test]
    fn default_receipt_path_matches_shared_plan_scope() {
        let prompt = Path::new(".dev/plans/receipt-scope.prompt.md");
        assert_eq!(
            default_receipt_path(prompt).unwrap(),
            default_receipt_path(prompt).unwrap(),
        );
    }

    fn route_entry(effort: Option<&str>) -> dispatch::routing::RouteEntry {
        dispatch::routing::RouteEntry {
            executor: "claude".to_string(),
            model: "claude-sonnet-5".to_string(),
            ssh_target: None,
            remote_workdir: None,
            effort: effort.map(str::to_string),
            timeout_secs: None,
        }
    }

    #[test]
    fn render_route_line_tp_01_renders_every_pipeline_role_in_fixed_order() {
        let table = dispatch::routing::RoutingTable {
            entries: std::collections::HashMap::from([
                ("CODER".to_string(), route_entry(Some("medium"))),
                ("TESTER".to_string(), route_entry(Some("medium"))),
                ("AUDITOR".to_string(), route_entry(Some("medium"))),
            ]),
            combinations: std::collections::HashMap::new(),
            executor_defaults: std::collections::HashMap::new(),
            warnings: Vec::new(),
        };

        assert_eq!(
            render_route_line(&table, None, DispatchMode::Routed),
            "coder: claude: claude-sonnet-5 medium; tester: claude: claude-sonnet-5 medium; auditor: claude: claude-sonnet-5 medium",
            "render_route_line renders every pipeline role in fixed order"
        );
    }

    #[test]
    fn render_route_line_tp_02_renders_defaults_unrouted_and_remote_routes() {
        let mut auditor = route_entry(Some("medium"));
        auditor.ssh_target = Some("dev@box".to_string());
        auditor.remote_workdir = Some("/srv/worktree".to_string());
        let table = dispatch::routing::RoutingTable {
            entries: std::collections::HashMap::from([
                ("CODER".to_string(), route_entry(None)),
                ("AUDITOR".to_string(), auditor),
            ]),
            combinations: std::collections::HashMap::new(),
            executor_defaults: std::collections::HashMap::new(),
            warnings: Vec::new(),
        };

        assert_eq!(
            render_route_line(&table, None, DispatchMode::Routed),
            "coder: claude: claude-sonnet-5 (default); tester: (unrouted); auditor: claude: claude-sonnet-5 medium ssh:dev@box"
        );
    }

    #[test]
    fn render_route_line_tp_03_handles_empty_and_non_pipeline_roles() {
        assert_eq!(
            render_route_line(
                &dispatch::routing::RoutingTable::default(),
                None,
                DispatchMode::Routed
            ),
            "(no executorRouting configured)"
        );

        let table = dispatch::routing::RoutingTable {
            entries: std::collections::HashMap::from([
                ("RESEARCHER#1".to_string(), route_entry(Some("high"))),
                ("ARCHITECT".to_string(), route_entry(Some("high"))),
            ]),
            combinations: std::collections::HashMap::new(),
            executor_defaults: std::collections::HashMap::new(),
            warnings: Vec::new(),
        };

        assert_eq!(
            render_route_line(&table, None, DispatchMode::Routed),
            "coder: (unrouted); tester: (unrouted); auditor: (unrouted)"
        );
    }

    #[test]
    fn host_pin_route_line_includes_pin_fields() {
        let table = dispatch::routing::RoutingTable::default();
        assert_eq!(
            render_route_line(&table, Some("claude"), DispatchMode::HostSubagent),
            "(no executorRouting configured); host: claude; dispatch_mode: host-subagent"
        );
    }

    fn minimal_prompt() -> String {
        let task = format!("T-{:02}", 1usize);
        format!(
            "## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\n\n\
             ## Tasks\n\n- [ ] {task} — do something\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n\
             ## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | unit | cargo test | pass | TESTER | test output |\n\n\
             ## Test Plan\n\n| ID | desc |\n| --- | --- |\n| preflight-pass | basic |\n"
        )
    }

    // tasks-well-formed: good prompt → pass
    #[test]
    fn tasks_well_formed_passes_for_valid_task() {
        assert_eq!(
            check_tasks_well_formed(&minimal_prompt()).state,
            CheckState::Pass
        );
    }

    #[test]
    fn tasks_well_formed_uses_shared_identity_and_ignores_fenced_examples() {
        let id = format!("T-{:02}", 1);
        let three_digit = format!("T-{:03}", 1);
        assert_eq!(
            check_tasks_well_formed(&format!("## Tasks\n- [ ] {id}: colon task\n")).state,
            CheckState::Pass
        );
        for prompt in [
            format!("## Tasks\n```md\n- [ ] {id}: fenced example\n```\n"),
            format!("## Tasks\n- [ ] {three_digit}: three digits\n"),
            format!("## Tasks\n- [X] {id}: uppercase checkbox\n"),
        ] {
            assert_eq!(check_tasks_well_formed(&prompt).state, CheckState::Fail);
        }
    }

    // tasks-well-formed: no tasks → fail
    #[test]
    fn tasks_well_formed_fails_when_no_tasks() {
        let prompt = "## Tasks\n\n- [ ] X-01 — not a T-NN\n";
        assert_eq!(check_tasks_well_formed(prompt).state, CheckState::Fail);
    }

    // test-plan-present: present → pass
    #[test]
    fn test_plan_present_passes_when_section_present() {
        assert_eq!(
            check_test_plan_present(&minimal_prompt()).state,
            CheckState::Pass
        );
    }

    // test-plan-present: absent → fail
    #[test]
    fn test_plan_present_fails_when_section_absent() {
        let task = format!("T-{:02}", 1usize);
        let prompt = format!("## Tasks\n\n- [ ] {task} — do something\n");
        let prompt = &prompt;
        assert_eq!(check_test_plan_present(prompt).state, CheckState::Fail);
    }

    #[test]
    fn retry_handoff_shape_absent_block_passes_without_granting_authority() {
        let task = format!("T-{:02}", 6usize);
        let prompt = format!("## Status\n\nCurrent Task: {task}\n\n## Tasks\n");
        let outcome = check_retry_handoff_shape(&prompt);
        assert_eq!(outcome.name, "retry-handoff-shape");
        assert_eq!(outcome.state, CheckState::Pass);
        assert!(outcome.summary.contains("no active Retry Handoff"));
    }

    #[test]
    fn malformed_retry_handoff_shape_fails_and_remains_owner() {
        let task = format!("T-{:02}", 6usize);
        let prompt = format!(
            "## Status\n\nCurrent Task: {task}\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n\n## Tasks\n"
        );
        let outcome = check_retry_handoff_shape(&prompt);
        assert_eq!(outcome.state, CheckState::Fail);
        let rendered = super::super::finalize_check::render_repair_dispositions(&[outcome]);
        assert!(rendered.contains("retry-handoff-shape: owner"));
    }

    // workflow-not-done: DONE → fail
    #[test]
    fn workflow_done_fails() {
        let prompt = "## Status\n\nWorkflow: DONE\n\n## Tasks\n";
        assert_eq!(check_workflow_not_done(prompt).state, CheckState::Fail);
    }

    // workflow-not-done: IMPLEMENT → pass
    #[test]
    fn workflow_implement_passes() {
        assert_eq!(
            check_workflow_not_done(&minimal_prompt()).state,
            CheckState::Pass
        );
    }

    // no-root-blocking: blocking present → fail
    #[test]
    fn root_blocking_marker_fails() {
        let prompt = "## Open Questions\n\n- [ ] OQ-01 — something BLOCKING\n";
        assert_eq!(check_no_root_blocking(prompt).state, CheckState::Fail);
    }

    // no-root-blocking: BLOCKING only in completed task → pass
    #[test]
    fn blocking_in_completed_task_passes() {
        let task = format!("T-{:02}", 1usize);
        let prompt = format!("## Tasks\n\n- [x] {task} — was BLOCKING but resolved\n");
        assert_eq!(check_no_root_blocking(&prompt).state, CheckState::Pass);
    }

    // Class A: contract-mandated approval phrasing is not a blocker
    #[test]
    fn negated_approve_no_blocking_passes() {
        let prompt = "## Review Results\n\n**APPROVE (no BLOCKING).**\n";
        assert_eq!(check_no_root_blocking(prompt).state, CheckState::Pass);
    }

    // Class A: NON-BLOCKING nit is not a blocker
    #[test]
    fn negated_non_blocking_nit_passes() {
        let prompt = "## Review Results\n\na NON-BLOCKING nit: consider ...\n";
        assert_eq!(check_no_root_blocking(prompt).state, CheckState::Pass);
    }

    // A char whose lowercase changes byte length must not derail the strip.
    // `İ` U+0130 grows 2→3 bytes and `ẞ` U+1E9E shrinks 3→2 when lowercased.
    #[test]
    fn negation_strip_survives_length_changing_lowercase() {
        for lead in ["\u{0130}", "\u{1E9E}"] {
            let prompt = format!("## Review Results\n\n{lead} no BLOCKING\n");
            assert_eq!(check_no_root_blocking(&prompt).state, CheckState::Pass);
        }
        // The same lead char must not mask a genuine marker either.
        let prompt = "## Review Results\n\n\u{0130} BLOCKING: unresolved\n";
        assert_eq!(check_no_root_blocking(prompt).state, CheckState::Fail);
    }

    // Bare BLOCK (no BLOCKING token) must never trigger the check
    #[test]
    fn bare_block_without_blocking_fails_real_marker() {
        let prompt = "## Review Results\n\n**BLOCK** — BLOCKING: unsafe delete path\n";
        assert_eq!(check_no_root_blocking(prompt).state, CheckState::Fail);
    }

    // Class B: non-negated marker inside ## Tasks must not self-block
    #[test]
    fn marker_discussed_in_tasks_section_passes() {
        let task = format!("T-{:02}", 2usize);
        let prompt = format!(
            "## Tasks\n\n- [ ] {task} — treat non-negated upper-case BLOCKING tokens as blockers\n"
        );
        assert_eq!(check_no_root_blocking(&prompt).state, CheckState::Pass);
    }

    // An auditor ### subsection nested under ## Review Results still scans
    #[test]
    fn nested_h3_under_review_results_still_scanned() {
        let task = format!("T-{:02}", 3usize);
        let prompt =
            format!("## Review Results\n\n### [{task}] 2026-07-15\n\nBLOCKING: unresolved\n");
        assert_eq!(check_no_root_blocking(&prompt).state, CheckState::Fail);
    }

    // cmd entry: Usage for missing prompt
    #[test]
    fn cmd_entry_returns_usage_for_missing_prompt() {
        let result = cmd_pipeline_preflight(&[
            "pipeline-preflight".to_string(),
            "nonexistent.prompt.md".to_string(),
        ]);
        assert_eq!(result, ExitCode::Usage);
    }

    // wrong-plan-guard: prompt not mentioned in state.md → Fail
    #[test]
    fn wrong_plan_guard_fails_when_not_in_state_md() {
        let dir = tempfile::TempDir::new().unwrap();
        // state.md exists but mentions a *different* plan
        let state_path = dir.path().join(".dev").join("state.md");
        std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        std::fs::write(
            &state_path,
            "## Session Continuity\n\n| other-plan | .dev/plans/other-plan.prompt.md | ... |\n",
        )
        .unwrap();
        // Prompt path is NOT in that state.md
        let prompt_path = Path::new(".dev/plans/my-plan.prompt.md");
        let outcome = check_wrong_plan(prompt_path, dir.path());
        assert_eq!(
            outcome.state,
            CheckState::Fail,
            "prompt absent from state.md must be Fail"
        );
    }

    // wrong-plan-guard: state.md missing → NotRun (non-fatal, surfaced as warning)
    #[test]
    fn wrong_plan_guard_not_run_when_state_md_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        // No state.md written — the dir is empty
        let prompt_path = Path::new(".dev/plans/my-plan.prompt.md");
        let outcome = check_wrong_plan(prompt_path, dir.path());
        assert_eq!(
            outcome.state,
            CheckState::NotRun,
            "missing state.md must be NotRun, not Fail"
        );
    }

    // source-plan input → Usage (must not proceed to checks)
    #[test]
    fn source_plan_input_returns_usage() {
        // A path that looks like a source plan (.dev/plans/foo.md, no .prompt.md suffix)
        // resolve_pipeline_input classifies it SourcePlan → cmd returns Usage before exists().
        let source_plan_path = ".dev/plans/fix-gal-codex-workflow-obedience.md".to_string();
        let result = cmd_pipeline_preflight(&["pipeline-preflight".to_string(), source_plan_path]);
        assert_eq!(
            result,
            ExitCode::Usage,
            "source-plan input must return Usage, not proceed to checks"
        );
    }

    #[test]
    fn prompt_argument_normalizes_file_references_once() {
        let args = |prompt: &str| vec![prompt.to_string()];
        for input in ["p.prompt.md", "#file:p.prompt.md", "@p.prompt.md"] {
            let parsed = parse_args(&args(input)).expect("prompt path parses");
            assert_eq!(parsed.prompt, PathBuf::from("p.prompt.md"));
        }
        assert!(parse_args(&args("#file:")).is_err());
        assert!(parse_args(&args("@")).is_err());
        assert_eq!(
            parse_args(&args("#file:#file:p.prompt.md")).unwrap().prompt,
            PathBuf::from("#file:p.prompt.md")
        );
    }

    #[test]
    fn host_session_argument_parses_and_rejects_terminal_reverify() {
        let args = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
        let parsed = parse_args(&args(&[
            "p.prompt.md",
            "--host",
            "codex",
            "--host-session",
            "codex:sess-1",
        ]))
        .expect("host session parses");
        assert_eq!(parsed.host_session.as_deref(), Some("codex:sess-1"));
        assert!(parse_args(&args(&["p.prompt.md", "--host-session"])).is_err());
        assert!(parse_args(&args(&[
            "p.prompt.md",
            "--terminal-reverify",
            "--host-session",
            "codex:sess-1",
        ]))
        .is_err());
    }

    #[test]
    fn orchestrator_record_round_trips_bound_and_unavailable_sections() {
        let bound = OrchestratorRecord::Bound(OrchestratorBinding {
            host_session: "codex:sess-1".to_owned(),
            window_started_at: "epoch+1792526584s".to_owned(),
            canonical_worktree: "C:/repo".to_owned(),
            plan_scope: "plan-a".to_owned(),
        });
        let receipt = format!(
            "# receipt\n\nrun_id: run-1\nhost: codex\n{}",
            bound.render()
        );
        assert_eq!(parse_orchestrator_record(&receipt), bound);

        let unavailable = OrchestratorRecord::Unavailable {
            reason: "no --host-session was given".to_owned(),
        };
        let receipt = format!("run_id: run-2\n{}", unavailable.render());
        assert_eq!(parse_orchestrator_record(&receipt), unavailable);

        assert_eq!(
            parse_orchestrator_record("run_id: run-3\nhost: none\n"),
            OrchestratorRecord::Unavailable {
                reason: "the preflight receipt predates orchestrator binding".to_owned(),
            }
        );
    }

    #[test]
    fn unbound_orchestrator_names_its_reason_without_a_session() {
        let record = bind_orchestrator(Some("codex"), None, Path::new("."), "plan-a", 1);
        assert_eq!(
            record,
            OrchestratorRecord::Unavailable {
                reason: "no --host-session was given".to_owned(),
            }
        );
        let mismatch = bind_orchestrator(
            Some("claude"),
            Some("codex:sess-1"),
            Path::new("."),
            "plan-a",
            1,
        );
        assert!(matches!(
            mismatch,
            OrchestratorRecord::Unavailable { reason } if reason.contains("is a codex session")
        ));
    }

    #[test]
    fn preflight_receipt_gate_name_matches_the_repair_helper() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "probe@example.invalid"]);
        git(&["config", "user.name", "Probe"]);
        git(&["config", "commit.gpgsign", "false"]);
        let prompt = root.join(".dev/plans/gate-name.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        let short = format!("T-{}", 1);
        let text = format!(
            "## Status\n\nWorkflow: IMPLEMENT\n\n## Tasks\n\n- [ ] {short} probe task\n\n## Test Plan\n"
        );
        std::fs::write(&prompt, &text).unwrap();
        git(&["add", "--all"]);
        git(&["commit", "-qm", "fixture"]);
        let _cwd = TestCwd::enter(&root);

        let receipt = Receipt {
            checks: vec![check_tasks_well_formed(&text)],
        };
        assert_eq!(receipt.checks[0].state, CheckState::Fail);
        let ordinary = render_receipt(
            &receipt,
            &prompt,
            "none",
            PreflightReceiptMode::Ordinary,
            "",
            None,
            DispatchMode::Routed,
            "run-probe",
            text.as_bytes(),
        );
        let gate = super::super::format_repair::PREFLIGHT_GATE;
        let mode = super::super::format_repair::PREFLIGHT_ORDINARY_MODE;
        assert!(ordinary.lines().any(|line| line == format!("gate: {gate}")));
        assert!(ordinary.lines().any(|line| line == format!("mode: {mode}")));
        let target = ".dev/plans/gate-name.prompt.md";
        let declaration = super::super::format_repair::format_disposition_line(
            "tasks-well-formed",
            "bullet-shape",
            target,
        );
        assert!(
            ordinary.lines().any(|line| line == declaration),
            "{ordinary}"
        );
        let attempt = ordinary
            .lines()
            .find_map(|line| line.strip_prefix("gate_attempt_id: "))
            .unwrap();
        let repaired = super::super::format_repair::helper_accepts(
            &ordinary,
            "bullet-shape",
            gate,
            mode,
            attempt,
            target,
            text.as_bytes(),
            &root,
        )
        .unwrap();
        assert!(String::from_utf8(repaired)
            .unwrap()
            .contains(&format!("- [ ] T-{:02} probe task", 1)));

        let terminal = render_receipt(
            &receipt,
            &prompt,
            "none",
            PreflightReceiptMode::TerminalReverify {
                repo_root: &root,
                prompt_text: &text,
            },
            "",
            None,
            DispatchMode::Routed,
            "run-probe",
            text.as_bytes(),
        );
        assert!(terminal.lines().any(|line| line == format!("gate: {gate}")));
        assert!(terminal.contains("- tasks-well-formed: owner (repair_id: none)"));
    }
}

#[cfg(test)]
mod trusted_proof_command_tests {
    use super::super::documentation_verification::{
        self,
        trusted_proof_fixture::{plan, task_id, write_policy, write_repo, TRUSTED_ARGV},
    };
    use super::*;

    const FOUR_FILES: [&str; 4] = [
        "docs/structure/structure-map.ndjson",
        "docs/workflows.md",
        "docs/configuration.md",
        "docs/setup.md",
    ];

    #[test]
    fn trusted_proof_command_four_file_fixture_passes_criterion_freeze() {
        let acceptance = format!("`{TRUSTED_ARGV}`");
        let text = plan(&[(2, &FOUR_FILES, &acceptance)]);
        let temp = tempfile::tempdir().unwrap();
        let prompt = write_repo(temp.path(), &text, &FOUR_FILES);
        write_policy(temp.path(), &[TRUSTED_ARGV]);
        assert!(freeze_criterion_manifest(temp.path(), &prompt, &text, "")
            .unwrap()
            .is_none());
        // The Acceptance proof command does not reach the parsed set.
        let parsed: std::collections::BTreeSet<String> =
            pipeline::task_spec::parse_plan_task_files(&text, &task_id(2))
                .unwrap()
                .into_iter()
                .collect();
        assert_eq!(
            parsed,
            FOUR_FILES.iter().map(|file| file.to_string()).collect()
        );
        assert!(!documentation_verification::documentation_path_matches(
            "docs/",
            "docs/structure/structure-map.ndjson"
        ));
    }

    #[test]
    fn trusted_proof_command_mixed_fixture_sets_agree_across_consumers() {
        let files = ["crates/a/b.rs", "docs/my guide.md"];
        let acceptance = format!("`{TRUSTED_ARGV}`");
        let text = plan(&[(3, &files, &acceptance)]);
        let temp = tempfile::tempdir().unwrap();
        let prompt = write_repo(temp.path(), &text, &files);
        write_policy(temp.path(), &[TRUSTED_ARGV]);
        let task = task_id(3);
        let expected: std::collections::BTreeSet<String> =
            files.iter().map(|file| file.to_string()).collect();
        let stripped = documentation_verification::without_trusted_proof_spans(temp.path(), &text);

        assert!(freeze_criterion_manifest(temp.path(), &prompt, &text, "")
            .unwrap()
            .is_none());
        // Plan consumers read the raw text. The proof command changes nothing.
        let parsed: std::collections::BTreeSet<String> =
            pipeline::task_spec::parse_plan_task_files(&text, &task)
                .unwrap()
                .into_iter()
                .collect();
        // A raw spec keeps the generic extraction over the stripped text.
        let raw_spec: std::collections::BTreeSet<String> =
            pipeline::task_spec::extract_affected_file_paths(&stripped, &task)
                .into_iter()
                .collect();
        assert_eq!(parsed, expected);
        assert_eq!(raw_spec, expected);
        assert!(!parsed.iter().any(|path| path.contains("check.mjs")));
    }
}
