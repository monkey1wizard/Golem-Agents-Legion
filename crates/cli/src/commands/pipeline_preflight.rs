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

use super::finalize_check::ReceiptExitCode;
use crate::commands::run_state::criterion_membership::{
    read_criterion_manifest, CriterionManifest,
};
use crate::commands::run_state::orchestrator::bind_orchestrator;
use crate::commands::run_state::plan_input::resolve_pipeline_input;
use crate::commands::run_state::plan_input::PipelineInput;
use crate::commands::run_state::preflight_pin::default_receipt_path;
use dispatch::host_session::HostKind;
use gal_engine::ExitCode;
use pipeline::receipt::{CheckOutcome, CheckState, Receipt};
use pipeline::support::receipt_path::resolve_receipt_path;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug)]
struct Args {
    prompt: PathBuf,
    receipt: PathBuf,
    terminal_reverify: bool,
    host: Option<String>,
    dispatch_mode: DispatchMode,
    host_mode_flag: Option<HostMode>,
    host_session: Option<String>,
    prior_pin: Option<(PathBuf, u64)>,
    entry_operation: Option<String>,
    precondition_refusal: Option<PathBuf>,
}

use super::run_state::preflight_pin::read_pin;
use pipeline::preflight_pin::{parse_pin_text, DispatchMode, PinError, PreflightPin};
use pipeline::prompt_checks::{
    check_no_root_blocking, check_retired_marker, check_retry_handoff_shape,
    check_tasks_well_formed, check_terminal_cursor_closed, check_terminal_tasks_checked,
    check_test_plan_present, check_workflow_done, check_workflow_not_done, precondition_rows,
    read_resume_cursor,
};

/// How a host-subagent run executes its tasks. `thin` lets the implement subagent self-check and
/// hands the test verdict to gal. `strict` keeps the default flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostMode {
    Thin,
    Strict,
}

impl HostMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Thin => "thin",
            Self::Strict => "strict",
        }
    }

    fn default_for_host(host: Option<&str>) -> Self {
        if host == Some("claude") {
            Self::Thin
        } else {
            Self::Strict
        }
    }
}

/// Reads the `host_mode` line of the preflight receipt for `prompt`. The receipt is read from the
/// worktree root of the current directory, so a command run in a subdirectory finds it. A missing
/// receipt, a missing line, or an unrecognized value reads as `strict`.
pub(crate) fn read_host_mode(prompt: &Path) -> HostMode {
    let Ok(root) = pipeline::support::worktree_root::current_worktree_root() else {
        return HostMode::Strict;
    };
    resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_or(HostMode::Strict, |relative| {
            read_receipt_host_mode(&root.join(relative))
        })
}

fn read_receipt_host_mode(receipt: &Path) -> HostMode {
    let Ok(text) = std::fs::read_to_string(receipt) else {
        return HostMode::Strict;
    };
    match text
        .lines()
        .find_map(|line| line.strip_prefix("host_mode: "))
    {
        Some("thin") => HostMode::Thin,
        _ => HostMode::Strict,
    }
}

/// The host mode that run `run_id` already holds in the canonical receipt. A failed preflight of a
/// bound run can drop the pin lines, so a receipt that keeps `run_id` and `host_mode` also counts.
fn held_host_mode(prompt: &Path, run_id: &str) -> Option<HostMode> {
    let held = match read_pin(prompt) {
        Ok(pin) => pin.run_id == run_id && pin.dispatch_mode == DispatchMode::HostSubagent,
        Err(PinError::Missing) => false,
        Err(PinError::Unparseable) => {
            let path = resolve_receipt_path(Some(prompt), None, "preflight.receipt.md").ok()?;
            let text = std::fs::read_to_string(path).ok()?;
            let run_line = format!("run_id: {run_id}");
            text.lines().any(|line| line == run_line)
                && text.lines().any(|line| line.starts_with("host_mode: "))
        }
    };
    held.then(|| read_host_mode(prompt))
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

fn terminal_reverify_receipt_path(prompt: &Path) -> Result<PathBuf, String> {
    resolve_receipt_path(Some(prompt), None, "terminal-reverify.receipt.md")
        .map_err(|error| format!("receipt scope resolution: {error}"))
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
    crate::commands::support::clock::read_unix_seconds()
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
    let Some(contract) = pipeline::receipt::test_plan_table::parse_criterion_contract(text)? else {
        return Ok(None);
    };
    // `files` already rejects empty sets, directories, receipts and invalid
    // path shapes. The snapshot adds the file-system checks, such as links.
    let files = contract
        .files(text)
        .map_err(|error| format!("{}: {error}", prompt.display()))?;
    for (task, paths) in &files {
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
    let common =
        pipeline::support::git_dir::git_common_dir_in(repo).map_err(|error| error.to_string())?;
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

/// Whether `name` resolves to a file on `path_var`. Windows also tries the `.exe` suffix, which
/// is the only suffix the host subprocess launch resolves.
fn executable_on_path(name: &str, path_var: Option<&std::ffi::OsStr>) -> bool {
    let Some(path_var) = path_var else {
        return false;
    };
    std::env::split_paths(path_var)
        .any(|dir| dir.join(name).is_file() || dir.join(format!("{name}.exe")).is_file())
}

/// Preflight check that a host CLI is on `PATH`. Hosts whose binding needs no executable return
/// no check.
fn check_host_executable(
    host: Option<&str>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<CheckOutcome> {
    match HostKind::parse(host?)? {
        HostKind::OpenCode => {
            let name = HostKind::OpenCode.as_str();
            Some(host_executable_outcome(
                name,
                executable_on_path(name, path_var),
            ))
        }
        HostKind::Copilot => {
            let name = HostKind::Copilot.as_str();
            Some(host_executable_outcome(
                name,
                copilot_on_path(name, path_var),
            ))
        }
        HostKind::Agy => {
            let name = HostKind::Agy.as_str();
            Some(host_executable_outcome(
                name,
                executable_on_path(name, path_var),
            ))
        }
        HostKind::Claude | HostKind::Codex => None,
    }
}

/// R12: `--host agy` runs only under Antigravity CLI. `ANTIGRAVITY_LS_VERSION` must start with
/// `cli-` and name a version. An absent value and any other value fail, because only the CLI
/// signal was observed.
fn check_host_agy_signal(host: Option<&str>, signal: Option<&str>) -> Option<CheckOutcome> {
    if HostKind::parse(host?)? != HostKind::Agy {
        return None;
    }
    let accepted = signal.is_some_and(|value| {
        value
            .strip_prefix("cli-")
            .is_some_and(|version| !version.is_empty())
    });
    Some(CheckOutcome {
        name: "host-agy-signal".into(),
        command: None,
        state: if accepted {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: if accepted {
            "ANTIGRAVITY_LS_VERSION identifies Antigravity CLI".into()
        } else {
            "--host agy supports only Antigravity CLI, so ANTIGRAVITY_LS_VERSION must start with cli-"
                .into()
        },
    })
}

fn host_executable_outcome(name: &str, found: bool) -> CheckOutcome {
    CheckOutcome {
        name: "host-executable".into(),
        command: None,
        state: if found {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: if found {
            format!("`{name}` is on PATH")
        } else {
            format!("`{name}` is not on PATH, so --host {name} cannot run")
        },
    }
}

/// Whether `name` is on `path_var` as an installed command. Windows accepts the `.exe`, `.cmd`,
/// and `.ps1` forms, because an npm global install provides script shims. A bare file without an
/// executable extension does not count. Unix requires an execute-bit file.
fn copilot_on_path(name: &str, path_var: Option<&std::ffi::OsStr>) -> bool {
    let Some(path_var) = path_var else {
        return false;
    };
    std::env::split_paths(path_var).any(|dir| {
        if cfg!(windows) {
            [".exe", ".cmd", ".ps1"]
                .iter()
                .any(|suffix| dir.join(format!("{name}{suffix}")).is_file())
        } else {
            is_executable_file(&dir.join(name))
        }
    })
}

#[cfg(unix)]
fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &std::path::Path) -> bool {
    path.is_file()
}

fn host_names() -> String {
    HostKind::ALL
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(" or ")
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut prompt: Option<PathBuf> = None;
    let mut receipt: Option<PathBuf> = None;
    let mut terminal_reverify = false;
    let mut host = None;
    let mut dispatch_mode = DispatchMode::Routed;
    let mut host_mode_flag: Option<HostMode> = None;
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
                let v = it
                    .next()
                    .ok_or_else(|| format!("--host requires {}", host_names()))?;
                if HostKind::parse(v).is_none() {
                    return Err(format!("--host must be {}", host_names()));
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
            "--host-mode" => {
                if host_mode_flag.is_some() {
                    return Err("duplicate --host-mode".into());
                }
                let v = it.next().ok_or("--host-mode requires thin or strict")?;
                host_mode_flag = Some(match v.as_str() {
                    "thin" => HostMode::Thin,
                    "strict" => HostMode::Strict,
                    _ => return Err("--host-mode must be thin or strict".into()),
                });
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
    if host_mode_flag.is_some() && dispatch_mode != DispatchMode::HostSubagent {
        return Err("--host-mode requires --dispatch host-subagent".into());
    }
    if host_mode_flag == Some(HostMode::Thin) && host.as_deref() != Some("claude") {
        return Err("--host-mode thin is supported only for --host claude".into());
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
        host_mode_flag,
        host_session,
        prior_pin,
        entry_operation,
        precondition_refusal,
    })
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
    let common = pipeline::support::git_dir::git_common_dir_in(repo_root).ok()?;
    let store = pipeline::report::EvidenceStore::open(&common).ok()?;
    let canonical_prompt = std::fs::canonicalize(repo_root.join(prompt)).ok()?;
    let canonical_worktree = std::fs::canonicalize(repo_root).ok()?;
    let plan_scope =
        crate::commands::run_state::plan_input::resolve_scope(&canonical_prompt).ok()?;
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

/// check: the declared `Integration Branch:` names an existing local branch.
/// A plan without the field lands on `main`. When that legacy default branch
/// is missing the check is advisory, and the documentation route stays off.
fn check_integration_branch(repo: &Path, prompt_text: &str) -> CheckOutcome {
    use pipeline::support::integration_branch::{branch_tip, declared, DEFAULT_BRANCH, FIELD};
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

/// check: terminal recovery is authorized only from a clean Git tree.
fn check_terminal_working_tree_clean(repo_root: &Path) -> CheckOutcome {
    // The read and its fail-closed ladder are shared with finalize so the two
    // cannot drift. Only the row name and summary wording stay local, because
    // both receipts are contract-visible text.
    let name = "terminal-working-tree-clean".to_string();
    let command = "git status --porcelain=v1 --untracked-files=all".to_string();
    match super::finalize_check::read_working_tree_status(repo_root) {
        pipeline::working_tree_status::WorkingTreeStatus::SpawnError(error) => CheckOutcome {
            name,
            command: Some(command),
            state: CheckState::Fail,
            summary: format!("spawn_error={error}; dirty_entries=unknown"),
        },
        pipeline::working_tree_status::WorkingTreeStatus::Undecodable { status, error } => {
            CheckOutcome {
                name,
                command: Some(command),
                state: CheckState::Fail,
                summary: format!(
                    "exit_status={status}; undecodable_stdout={error}; dirty_entries=unknown"
                ),
            }
        }
        pipeline::working_tree_status::WorkingTreeStatus::Read {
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
    let target = pipeline::support::integration_branch::resolve(repo, prompt).ok()?;
    let integration = target.tip.clone();
    let base =
        pipeline::support::integration_branch::common_base(repo, &target.branch, &candidate)?;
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
    let config = pipeline::doc_config::trusted_documentation_config(repo, &target.branch, true)?;
    if git(&["rev-parse", "--verify", "HEAD^{commit}"])? != candidate
        || pipeline::support::integration_branch::branch_tip(repo, &target.branch).ok()?
            != integration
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
    let envelope = super::report_capture::receipt_envelope(Some("standalone"), Some(prompt))?;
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
    let envelope_text = pipeline::receipt::render_receipt_envelope(&envelope);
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
    host_mode: Option<HostMode>,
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
    let host_mode_line = host_mode
        .map(|mode| format!("host_mode: {}\n", mode.as_str()))
        .unwrap_or_default();
    let mut out = String::new();
    match &mode {
        PreflightReceiptMode::Ordinary => {
            let stem = prompt.file_name().and_then(|n| n.to_str()).unwrap_or("?");
            if verification_map_passed {
                out.push_str(&format!(
                    "# pipeline-preflight receipt\n\nprompt: {stem}\nresume-cursor: {cursor}\nrun_id: {run_id}\nhost: {}\ndispatch_mode: {}\n{host_mode_line}\n",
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
            pipeline::repair_catalog::PREFLIGHT_ORDINARY_MODE,
            verification_map_passed.then_some(run_id),
        ),
        PreflightReceiptMode::TerminalReverify { .. } => ("terminal-reverify", None),
    };
    out.push_str(
        &super::finalize_check::render_repair_dispositions_for_target_with(
            &receipt.checks,
            pipeline::repair_catalog::PREFLIGHT_GATE,
            gate_mode,
            prompt,
            raw,
            active_run,
            Some(&|check, bytes, _target| repair_check_passes(check, bytes)),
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
    let common = pipeline::support::git_dir::git_common_dir_in(repo)?;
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
    let tasks = pipeline::receipt::task_checkbox_projection(&text);
    let tasks: Vec<_> = tasks.checked.into_iter().chain(tasks.unchecked).collect();
    let criteria = pipeline::receipt::test_plan_table::parse_criterion_contract(&text)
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
    let common = pipeline::support::git_dir::git_common_dir_in(&repo)?;
    let worktree = std::fs::canonicalize(&repo).map_err(|e| e.to_string())?;
    let prompt = std::fs::canonicalize(repo.join(prompt)).map_err(|e| e.to_string())?;
    let scope = crate::commands::run_state::plan_input::resolve_scope(&prompt)?;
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
    entry_association: Option<super::run_state::run_binding::RunAssociation>,
) -> ExitCode {
    match run_preflight(args, entry_association) {
        Ok(code) | Err(code) => code,
    }
}

/// The steps of a preflight. An `Err` ends the run with that exit code.
fn run_preflight(
    args: &[String],
    entry_association: Option<super::run_state::run_binding::RunAssociation>,
) -> Result<ExitCode, ExitCode> {
    let parsed = parse_preflight_args(args)?;
    record_prior_pin_only(&parsed)?;
    let kind = classify_preflight_input(&parsed)?;
    let resume_pin = matching_resume_pin(&parsed.prompt);
    print_route_line(&parsed);
    let (repo_root, entry_scope) = check_entry_preconditions(&parsed)?;
    record_precondition_refusal(&parsed, &repo_root, &entry_scope)?;
    let mut observation = start_observation(&parsed, &repo_root, entry_association);
    let (raw, prompt_text) = read_prompt_for_entry(&parsed, &observation)?;
    let input = PreflightInput {
        parsed: &parsed,
        repo_root: &repo_root,
        raw: &raw,
        prompt_text: &prompt_text,
    };
    let cursor = read_resume_cursor(&prompt_text);
    let mut checks = collect_preflight_checks(&input, kind);
    ensure_receipt_dir(&input, &mut observation)?;
    let mode = if parsed.terminal_reverify {
        PreflightReceiptMode::TerminalReverify {
            repo_root: &repo_root,
            prompt_text: &prompt_text,
        }
    } else {
        PreflightReceiptMode::Ordinary
    };
    let runtime_identity = resolve_runtime_identity(&input, &mut observation)?;
    let run = resolve_run_identity(&input, &observation, resume_pin);
    let pins = resolve_pin_state(&input, &run.run_id, &mut observation)?;
    refuse_pin_switch(&input, kind, &run.run_id, &mut observation)?;
    refuse_unresolved_host_attempt(&input, &pins, &mut observation)?;
    let manifest_digest = freeze_manifest(&input, &run.run_id, &mut checks);
    let receipt = Receipt { checks };
    let mut content = render_receipt(
        &receipt,
        &parsed.prompt,
        &cursor,
        mode,
        &runtime_identity,
        parsed.host.as_deref(),
        parsed.dispatch_mode,
        pins.host_mode,
        &run.run_id,
        &raw,
    );
    let bound = matches!(
        run.run_association,
        Some(super::run_state::run_binding::RunAssociation::Bound(_))
    );
    let pipeline_operation_id = bind_run_to_receipt(
        &input,
        &receipt,
        &run,
        &pins,
        bound,
        &mut content,
        &mut observation,
    );
    append_manifest_lines(&input, manifest_digest, &mut content);
    publish_changed_pin_history(
        &input,
        &receipt,
        &run,
        &pins,
        bound,
        &content,
        &mut observation,
    )?;
    let entry_line = finish_entry_record(&input, &receipt, &content, &mut observation)?;
    Ok(write_receipt_and_report(
        &parsed,
        &receipt,
        &cursor,
        &content,
        entry_line,
        pipeline_operation_id,
    ))
}

/// Rerun the preflight gate's own check on candidate bytes for the format repair. `false` when the bytes are
/// not UTF-8 or the check is not one this gate repairs.
pub(crate) fn repair_check_passes(check: &str, bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let outcome = match check {
        "tasks-well-formed" => check_tasks_well_formed(text),
        "retry-handoff-shape" => check_retry_handoff_shape(text),
        _ => return false,
    };
    outcome.state == CheckState::Pass
}

mod observed;
use observed::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod trusted_proof_command_tests;
