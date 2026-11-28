//! `gal pipeline-converge-check` — pipeline-internal 2g closeout receipt check.
//!
//! Three bookkeeping checks (v1), all must pass for exit 0:
//!   (a) Three-surface checkbox agreement + the nominated task is `[x]` in both.
//!   (b) The task line's recorded `*(hash)*` commit note resolves to a real commit.
//!   (c) `## Status` `Current Task:` is no longer set to this task (cursor cleared).
//!
//! Plus a versioned per-phase execution-evidence check, additive to the three above:
//! the plan/task-scoped directory (`.dev/pipeline/<scope>/<task>/`, the SAME
//! directory `gal pipeline` scopes dispatch logs under) is scanned for `.log` files
//! whose exact `task_id:` header matches the nominated task. V2 headers are also
//! checked against the current plan scope and prompt before classification. Each required
//! phase (`implement`/`test`/`audit` — `verify` is orchestrator-only and never
//! dispatched) is classified from its LATEST attempt (by the collision-safe,
//! fixed-width, chronologically-sortable filename token) into exactly one of three
//! outcome literals: no attempt at all → `in-conversation`; latest `terminal_state:
//! completed` → `dispatch-offload`; latest terminal but non-completed, when the
//! convergence checks above otherwise all pass → `recovered-in-conversation`. An
//! unterminated `started` marker, or any attempt log in the directory whose header
//! is missing/malformed, fails the receipt closed — evidence gaps are never silently
//! skipped. The directory is derived automatically from the prompt
//! path, reusing `dispatch::resolve_log_dir_override` (the same derivation `gal
//! pipeline` uses to scope dispatch logs).
//!
//! Receipt is the sole pass-basis; fail/not-run → non-zero.
//! Not a public `/gal` slash command (peer of `finalize-check`/`boundary-check`).

use super::dispatch::{resolve_log_dir_override, resolve_receipt_path};
use super::finalize_check::{
    check_three_surface, checked_task_ids, commit_note_hash, CheckOutcome, CheckState, Receipt,
};
use gal_engine::ExitCode;
use gal_foundation::validated_repo_path::{ValidatedRepoPath, ValidatedRepoPathMode};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Dispatch phases a bound v2 receipt classifies, per contract shape.
///
/// Two phases are orchestrator-owned and never dispatched, so they carry no
/// attempt-log evidence and are absent from every row below: `verify` (see
/// `docs/architecture.md`'s verify-independence policy) and `green-rerun`
/// (the exact green rerun, evidenced by a receipt rather than a log).
///
/// The legacy lane requires implement, test, and audit attempt evidence.
const DISPATCH_PHASES_LEGACY: [&str; 3] = ["implement", "test", "audit"];

/// Select the dispatch phases that carry attempt-log evidence for one task.
///
/// Every caller that iterates per-phase attempt logs goes through here, so the
/// converge gate, the finalize executor-log scan, and the handback dispatch
/// check cannot disagree about which phases a task owes.
pub(crate) fn dispatch_phases_for(
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
) -> &'static [&'static str] {
    let repo = prompt_path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent);
    if repo.is_some_and(|repo| {
        matches!(
            super::documentation_verification::verified_task(repo, prompt_path, prompt_text, task),
            Some(Ok(_))
        )
    }) {
        return &["implement", "audit"];
    }
    &DISPATCH_PHASES_LEGACY
}

pub(crate) fn test_without_dispatch(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> CheckOutcome {
    let result = super::documentation_verification::verified_task(repo, prompt, text, task)
        .unwrap_or_else(|| {
            let result = text
                .split_once("## Test Results")
                .map(|(_, after)| after.split("\n## ").next().unwrap_or_default())
                .unwrap_or_default();
            let heading = format!("### [{task}]");
            let subsection = result
                .lines()
                .skip_while(|line| !line.starts_with(&heading))
                .take_while(|line| !line.starts_with("### ") || line.starts_with(&heading))
                .collect::<Vec<_>>()
                .join("\n");
            pipeline::task_spec::test_verdict(&subsection).map_err(|_| {
                "TEST has no dispatch or verified documentation or interactive evidence".to_owned()
            })?;
            consumer_task_evidence(repo, prompt, text, task)
                .map(|()| "interactive TEST verdict backed by engine run evidence".to_owned())
                .map_err(|reason| consumer_not_run_summary(&reason))
        });
    CheckOutcome {
        name: "phase-test".into(),
        command: None,
        state: if result.is_ok() {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: result.unwrap_or_else(|error| error),
    }
}

pub(crate) fn task_test_evidence(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> CheckOutcome {
    match super::implementation_recovery::read_recovery(repo, prompt, text, task) {
        Ok(Some(_)) => {
            return render_phase_outcome(
                "test",
                &[],
                PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload),
            )
        }
        Err(error) => return render_phase_outcome("test", &[], PhaseVerdict::FailClosed(error)),
        Ok(None) => {}
    }
    if super::documentation_verification::verified_task(repo, prompt, text, task).is_some() {
        return test_without_dispatch(repo, prompt, text, task);
    }
    let Some(dir) = resolve_log_dir_override(repo, Some(prompt), Some(task))
        .ok()
        .flatten()
    else {
        return CheckOutcome {
            name: "phase-test".into(),
            command: None,
            state: CheckState::Fail,
            summary: "TEST evidence directory unavailable".into(),
        };
    };
    let mut scan = scan_plan_log_dir(&dir, task);
    bind_v2_attempts(
        &mut scan,
        prompt,
        text,
        task,
        task_final_commit(text, task).as_deref(),
    );
    if scan.directory_unreadable.is_some() || !scan.malformed_files.is_empty() {
        return CheckOutcome {
            name: "phase-test".into(),
            command: None,
            state: CheckState::Fail,
            summary: "TEST evidence directory is unreadable or malformed".into(),
        };
    }
    match scan
        .attempts_by_phase
        .get("test")
        .filter(|attempts| !attempts.is_empty())
    {
        Some(attempts) => consumer_gate_test_row(
            phase_check_outcome("test", attempts, false, false),
            repo,
            prompt,
            text,
            task,
        ),
        None => test_without_dispatch(repo, prompt, text, task),
    }
}

/// The commit whose tree decides the TEST evidence of a task: the commit note of its checked
/// bullet, or the `Task Final Commit` of the `Status` section while the task is still open.
pub(super) fn consumer_final_commit(text: &str, task: &str) -> Option<String> {
    task_final_commit(text, task).or_else(|| {
        text.lines()
            .skip_while(|line| line.trim_end() != "## Status")
            .skip(1)
            .take_while(|line| !line.starts_with("## "))
            .find_map(|line| line.trim().strip_prefix("Task Final Commit:"))
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

/// The engine evidence requirement that every consumer of a TEST result shares. A task with an
/// accepted documentation verification record is exempt. Every other task needs the task-level
/// evidence query to pass on the tree of its Task Final Commit. The error is the query reason.
pub(super) fn consumer_task_evidence(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> Result<(), String> {
    if matches!(
        super::documentation_verification::verified_task(repo, prompt, text, task),
        Some(Ok(_))
    ) {
        return Ok(());
    }
    let resolved = consumer_final_commit(text, task).and_then(|recorded| {
        super::test_engine_build::ebuild_git(
            repo,
            None,
            &["rev-parse", "--verify", &format!("{recorded}^{{commit}}")],
        )
        .ok()
    });
    super::test_evidence_query::query_task_evidence(
        &super::test_evidence_query::TaskQueryRequest {
            root: repo,
            prompt,
            task,
            commit: resolved.as_deref().unwrap_or_default(),
        },
    )
    .map_err(|miss| miss.task_miss_reason_text())?;
    // A TEST result belongs to the Task Final Commit, so a pass without one is never accepted.
    resolved
        .map(|_| ())
        .ok_or_else(|| "the Task Final Commit is missing or is not a commit".to_owned())
}

/// The wording that every consumer prints for a TEST result without engine evidence.
pub(super) fn consumer_not_run_summary(reason: &str) -> String {
    format!("TEST is NotRun: the task-level evidence query did not pass: {reason}")
}

/// Adds the engine evidence requirement to a `phase-test` row that the attempt logs passed.
fn consumer_gate_test_row(
    row: CheckOutcome,
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> CheckOutcome {
    if row.state != CheckState::Pass {
        return row;
    }
    match consumer_task_evidence(repo, prompt, text, task) {
        Ok(()) => row,
        Err(reason) => CheckOutcome {
            state: CheckState::Fail,
            summary: format!("{}; {}", row.summary, consumer_not_run_summary(&reason)),
            ..row
        },
    }
}

/// The three outcome literals a passing per-phase check may record. These are
/// the ONLY strings ever written as a phase outcome — no synonyms.
///
/// `pub(crate)`: reused by `finalize_check`'s check(g) so the per-task bound-evidence
/// classification is the SAME engine `gal pipeline-converge-check` uses, not a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhaseOutcome {
    /// No attempt log at all for this phase — it ran without any dispatch attempt.
    InConversation,
    /// The latest attempt's `terminal_state` is `completed`.
    DispatchOffload,
    /// The latest attempt is terminal but non-completed, and the v1 convergence
    /// checks otherwise all pass — a human/orchestrator recovered it.
    RecoveredInConversation,
}

impl PhaseOutcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PhaseOutcome::InConversation => "in-conversation",
            PhaseOutcome::DispatchOffload => "dispatch-offload",
            PhaseOutcome::RecoveredInConversation => "recovered-in-conversation",
        }
    }
}

/// One attempt log's binary-established evidence: parsed exclusively from the
/// log file's own header lines, never inferred from the filename or any
/// model-controlled field.
#[derive(Debug, Clone)]
pub(crate) struct AttemptEvidence {
    pub(super) file_name: String,
    terminal_state: String,
    timestamp_start: String,
    evidence_contract: String,
    evidence_incomplete: bool,
    pub(crate) headers: BTreeMap<String, String>,
}

/// The 4 required header fields a well-formed attempt log must carry.
struct LogHeaderFields {
    task_id: String,
    phase: String,
    terminal_state: String,
    timestamp_start: String,
    evidence_contract: Option<String>,
    evidence_incomplete: bool,
    headers: BTreeMap<String, String>,
}

/// Parse the `GAL-DISPATCH-LOG v1` header block (see `dispatch::dispatch`'s module
/// doc for the exact format). Returns `None` when the `GAL-DISPATCH-LOG` marker line
/// is absent or any of the 4 required fields is missing/empty — malformed evidence,
/// is never silently skipped by the caller.
fn parse_log_header(content: &str) -> Option<LogHeaderFields> {
    let mut task_id: Option<String> = None;
    let mut phase: Option<String> = None;
    let mut terminal_state: Option<String> = None;
    let mut timestamp_start: Option<String> = None;
    let mut headers = BTreeMap::<String, String>::new();
    let mut saw_marker = false;
    for line in content.lines() {
        if line.trim_start().starts_with("---STDOUT---") {
            break;
        }
        let trimmed = line.trim();
        if trimmed.starts_with("GAL-DISPATCH-LOG") {
            saw_marker = true;
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            if headers.insert(key.to_string(), value.to_string()).is_some() {
                return None;
            }
            // A duplicate key is never legitimate: the writer emits each header
            // field exactly once, so a second occurrence can only come from a
            // value that smuggled a line break into the header block. Fail closed
            // rather than pick an occurrence — either choice would let the forged
            // line decide (an early field like `executor` can inject *before* the
            // real `terminal_state`, a late one like `session_id` *after* it).
            // Defense in depth behind `dispatch`'s write-time header sanitizer,
            // and the only guard for logs this binary did not write.
            match key {
                "task_id" if task_id.is_some() => return None,
                "phase" if phase.is_some() => return None,
                "terminal_state" if terminal_state.is_some() => return None,
                "timestamp_start" if timestamp_start.is_some() => return None,
                "task_id" => task_id = Some(value.to_string()),
                "phase" => phase = Some(value.to_string()),
                "terminal_state" => terminal_state = Some(value.to_string()),
                "timestamp_start" => timestamp_start = Some(value.to_string()),
                _ => {}
            }
        }
    }
    if !saw_marker {
        return None;
    }
    let evidence_contract = headers.get("evidence_contract").cloned();
    let required_v2 = [
        "plan_scope",
        "task_id",
        "phase",
        "attempt_id",
        "receipt_sha256",
        "session_id",
        "prompt_sha256",
        "spec_sha256",
        "commit",
        "diff_sha256",
    ];
    let evidence_incomplete = match evidence_contract.as_deref() {
        Some("v2") => required_v2
            .iter()
            .any(|key| headers.get(*key).is_none_or(|value| value == "none")),
        Some("v1") | None => false,
        Some(_) => true,
    };
    Some(LogHeaderFields {
        task_id: task_id?,
        phase: phase?,
        terminal_state: terminal_state?,
        timestamp_start: timestamp_start?,
        evidence_contract,
        evidence_incomplete,
        headers,
    })
}

/// Outcome of scanning the plan-scoped log directory for the nominated task.
///
/// `pub(crate)`: `finalize_check`'s check(g) reads these fields directly to
/// aggregate per-task evidence across all checked tasks (reused, not duplicated).
#[derive(Debug, Default)]
pub(crate) struct ScanOutcome {
    /// Every retained attempt for this task, grouped by phase, in chronological
    /// (filename-sorted) order — the full history is kept, not just the latest.
    pub(crate) attempts_by_phase: BTreeMap<String, Vec<AttemptEvidence>>,
    /// File names of every `.log` file in the directory whose header could not be
    /// parsed. Fail-closed evidence — a malformed log's real `task_id` cannot
    /// be trusted, so it is never excluded on the assumption it belongs to some
    /// other task.
    pub(crate) malformed_files: Vec<String>,
    /// The directory exists but could not be read for a reason other than
    /// "not found" (e.g. permission denied) — a real evidence gap, not the
    /// legitimate "no dispatch ever ran" zero-evidence state. Fail closed
    /// rather than silently treating it as `in-conversation` for every phase.
    pub(crate) directory_unreadable: Option<String>,
}

/// Scan `dir` (the plan-scoped executor-log directory) for `.log` files whose
/// exact `task_id:` header equals `task`. A missing directory (no dispatch attempt
/// has ever run for this plan) is not an error — it yields an empty `ScanOutcome`,
/// which classifies every phase as `in-conversation`. Directory scoping alone is
/// what isolates a same-`task_id` foreign-plan log: this function only ever reads
/// the one directory it is given.
pub(crate) fn scan_plan_log_dir(dir: &Path, task: &str) -> ScanOutcome {
    let mut outcome = ScanOutcome::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return outcome; // no directory yet — legitimate zero-evidence state.
        }
        Err(e) => {
            // The directory exists but couldn't be read (permissions, etc.) — a
            // real evidence gap. Do not fold this into "no dispatch ever ran".
            outcome.directory_unreadable = Some(e.to_string());
            return outcome;
        }
    };
    let mut files: Vec<(PathBuf, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("log"))
        .map(|p| (dir.to_path_buf(), p))
        .collect();
    // Fixed-width, zero-padded filename prefixes (see `dispatch::dispatch::unique_attempt_token`)
    // make lexicographic sort equivalent to chronological order.
    files.sort();
    // Host attempt logs sit beside their manifests under `host-attempts/`. Their names
    // do not sort with routed log names, so phases holding them are ordered by start time.
    let host_dir = dir.join("host-attempts");
    match std::fs::read_dir(&host_dir) {
        Ok(host_entries) => {
            let mut host_files: Vec<(PathBuf, PathBuf)> = host_entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|f| f.to_str())
                        .is_some_and(|name| name.ends_with(".log.md"))
                })
                .map(|p| (host_dir.clone(), p))
                .collect();
            host_files.sort();
            files.extend(host_files);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            outcome.directory_unreadable = Some(e.to_string());
            return outcome;
        }
    }
    for (file_dir, path) in files {
        let file_name = path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("")
            .to_string();
        let scan_root = file_dir
            .canonicalize()
            .unwrap_or_else(|_| file_dir.to_path_buf());
        let rel_name = Path::new(&file_name);
        let Ok(binding) = ValidatedRepoPath::new(
            &scan_root,
            rel_name,
            ValidatedRepoPathMode::RegularFileOrMissing,
        ) else {
            outcome.malformed_files.push(file_name);
            continue;
        };
        if binding.recheck().is_err() {
            outcome.malformed_files.push(file_name);
            continue;
        }
        let Ok(content) = std::fs::read_to_string(binding.full_path()) else {
            outcome.malformed_files.push(file_name);
            continue;
        };
        match parse_log_header(&content) {
            None => outcome.malformed_files.push(file_name),
            Some(fields) => {
                let is_for_task =
                    fields.task_id == task || file_name.contains(&format!("-{task}-"));
                if is_for_task {
                    let phase = ["implement", "test", "audit", "scaffold"]
                        .into_iter()
                        .find(|p| file_name.contains(&format!("-{p}-")))
                        .unwrap_or(&fields.phase)
                        .to_string();
                    outcome
                        .attempts_by_phase
                        .entry(phase)
                        .or_default()
                        .push(AttemptEvidence {
                            file_name,
                            terminal_state: fields.terminal_state,
                            timestamp_start: fields.timestamp_start,
                            evidence_contract: fields
                                .evidence_contract
                                .unwrap_or_else(|| "v1".into()),
                            evidence_incomplete: fields.evidence_incomplete,
                            headers: fields.headers,
                        });
                }
            }
        }
    }
    for attempts in outcome.attempts_by_phase.values_mut() {
        if attempts
            .iter()
            .any(|a| a.headers.get("executor").map(String::as_str) == Some("host-subagent"))
        {
            // Stable sort keeps the filename order of attempts that start in the same second.
            attempts.sort_by_key(|a| {
                dispatch::host_session::epoch_seconds(&a.timestamp_start).unwrap_or(0)
            });
        }
    }
    outcome
}

/// Bind parsed v2 headers to the current invocation before phase classification.
/// A mismatch is represented as incomplete evidence so it receives the typed
/// failure and cannot enter TEST/AUDIT semantic retry handling.
fn bind_v2_attempts(
    scan: &mut ScanOutcome,
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
    task_final_commit: Option<&str>,
) {
    use sha2::{Digest, Sha256};
    use std::process::Command;

    let plan_scope = prompt_path
        .canonicalize()
        .unwrap_or_else(|_| prompt_path.to_path_buf());
    let prompt_sha256 = format!("{:x}", Sha256::digest(prompt_text.as_bytes()));
    let repo_root = prompt_path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let current_commit = repo_root.as_ref().and_then(|root| {
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(root)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    });
    let current_diff_sha256 = repo_root.as_ref().and_then(|root| {
        Command::new("git")
            .args(["diff", "--binary", "HEAD"])
            .current_dir(root)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| format!("{:x}", Sha256::digest(output.stdout)))
    });
    for (phase, attempts) in &mut scan.attempts_by_phase {
        for attempt in attempts {
            if attempt.evidence_contract != "v2" {
                continue;
            }
            let headers = &attempt.headers;
            let filename_attempt_id = attempt
                .file_name
                .split('-')
                .take(3)
                .collect::<Vec<_>>()
                .join("-");
            let matches = headers.get("plan_scope").is_some_and(|value| {
                Path::new(value)
                    .canonicalize()
                    .unwrap_or_else(|_| PathBuf::from(value))
                    == plan_scope
            }) && headers.get("task_id").is_some_and(|value| value == task)
                && headers.get("phase").is_some_and(|value| value == phase)
                && headers.get("attempt_id") == Some(&filename_attempt_id)
                && headers
                    .get("session_id")
                    .is_some_and(|value| is_provider_session(value))
                && headers.get("prompt_sha256") == Some(&prompt_sha256)
                && spec_digest_matches(
                    headers,
                    prompt_path,
                    task,
                    phase,
                    attempt,
                    repo_root.as_deref(),
                )
                && commit_binding_matches(
                    headers,
                    current_commit.as_ref(),
                    task_final_commit,
                    phase,
                    repo_root.as_deref(),
                )
                && diff_binding_matches(headers, current_diff_sha256.as_ref())
                && receipt_digest_matches(prompt_path, task, phase, headers.get("receipt_sha256"));
            if !matches {
                attempt.evidence_incomplete = true;
            }
        }
    }
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn spec_digest_matches(
    headers: &BTreeMap<String, String>,
    prompt_path: &Path,
    task: &str,
    phase: &str,
    attempt: &AttemptEvidence,
    repo_root: Option<&Path>,
) -> bool {
    use sha2::{Digest, Sha256};

    let Some(observed) = headers.get("spec_sha256").filter(|value| is_sha256(value)) else {
        return false;
    };
    let Some(repo_root) = repo_root else {
        return false;
    };
    let Ok(prompt_text) = std::fs::read_to_string(prompt_path) else {
        return false;
    };
    let Ok(branch) = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(repo_root)
        .output()
    else {
        return false;
    };
    let branch = String::from_utf8_lossy(&branch.stdout).trim().to_string();
    let Some(commit) = headers.get("commit") else {
        return false;
    };
    let prompt_rel = prompt_path
        .strip_prefix(repo_root)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    let Some(prompt_rel) = prompt_rel else {
        return false;
    };
    let scope = prompt_rel
        .strip_prefix(".dev/plans/")
        .and_then(|value| value.strip_suffix(".prompt.md"));
    let Some(scope) = scope else {
        return false;
    };
    let receipt_path = format!(".dev/pipeline/{scope}/{task}/{task}-{phase}.receipt.md");
    let contract_body = headers.get("contract").and_then(|path| {
        let contract_path = Path::new(path);
        let resolved = if contract_path.is_absolute() {
            contract_path.to_path_buf()
        } else {
            repo_root.join(contract_path)
        };
        std::fs::read_to_string(resolved).ok()
    });
    let git_head = commit.get(..7).unwrap_or(commit);
    [false, true].into_iter().any(|fix_mode| {
        let input = pipeline::task_spec::TaskSpecInput {
            task_scope: task,
            phase,
            prompt_path: &prompt_rel,
            prompt_body: &prompt_text,
            generated: &attempt.timestamp_start,
            git_branch: &branch,
            git_head,
            convention_hints: None,
            receipt_path: Some(&receipt_path),
            agent_contract_body: contract_body.as_deref(),
            fix_mode,
        };
        pipeline::task_spec::assemble_plan_task_spec(&input)
            .ok()
            .is_some_and(|spec| {
                format!("{:x}", Sha256::digest(spec.markdown.as_bytes())) == *observed
            })
    })
}

fn commit_binding_matches(
    headers: &BTreeMap<String, String>,
    current_commit: Option<&String>,
    task_final_commit: Option<&str>,
    phase: &str,
    repo_root: Option<&Path>,
) -> bool {
    let Some(commit) = headers.get("commit").filter(|value| {
        matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) else {
        return false;
    };
    let Some(repo_root) = repo_root else {
        return false;
    };
    let Some(current) = current_commit.map(String::as_str) else {
        return false;
    };
    let Some(task_final_commit) = task_final_commit else {
        return false;
    };
    let resolve = |value: &str| {
        std::process::Command::new("git")
            .args(["rev-parse", value])
            .current_dir(repo_root)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let Some(observed_commit) = resolve(commit) else {
        return false;
    };
    let Some(final_commit) = resolve(task_final_commit) else {
        return false;
    };
    let Some(current_commit) = resolve(current) else {
        return false;
    };
    if phase != "implement" {
        return observed_commit == final_commit;
    }
    std::process::Command::new("git")
        .args([
            "merge-base",
            "--is-ancestor",
            &observed_commit,
            &final_commit,
        ])
        .current_dir(repo_root)
        .status()
        .is_ok_and(|status| status.success())
        && std::process::Command::new("git")
            .args([
                "merge-base",
                "--is-ancestor",
                &final_commit,
                &current_commit,
            ])
            .current_dir(repo_root)
            .status()
            .is_ok_and(|status| status.success())
}

fn diff_binding_matches(
    headers: &BTreeMap<String, String>,
    current_diff_sha256: Option<&String>,
) -> bool {
    let Some(observed) = headers.get("diff_sha256").filter(|value| is_sha256(value)) else {
        return false;
    };
    current_diff_sha256.is_some_and(|current| current == observed)
}

fn receipt_digest_matches(
    prompt_path: &Path,
    task: &str,
    phase: &str,
    observed: Option<&String>,
) -> bool {
    use sha2::{Digest, Sha256};

    let Some(observed) = observed.filter(|value| is_sha256(value)) else {
        return false;
    };
    let Ok(receipt_path) = resolve_receipt_path(
        Some(prompt_path),
        Some(task),
        format!("{task}-{phase}.receipt.md"),
    ) else {
        return false;
    };
    let Some(repo_root) = prompt_path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    else {
        return false;
    };
    let Ok(bytes) = std::fs::read(repo_root.join(receipt_path)) else {
        return false;
    };
    format!("{:x}", Sha256::digest(bytes)) == *observed
}

fn task_final_commit(prompt_text: &str, task: &str) -> Option<String> {
    prompt_text.lines().find_map(|line| {
        pipeline::task_spec::parse_plan_task_bullet(line)
            .filter(|parsed| parsed.checked && parsed.id == task)
            .and_then(|_| commit_note_hash(line))
    })
}

/// Classify one phase's evidence into a pass-with-outcome or a fail-closed reason.
pub(crate) enum PhaseVerdict {
    Outcome(PhaseOutcome),
    FailClosed(String),
}

/// Apply the single classification rule to one phase's retained attempts (latest wins).
/// Host attempts require completed evidence before any recovery exception.
/// `convergence_passed` gates only the routed non-completed/non-started branch. A phase with
/// no attempt remains `in-conversation` and does not depend on convergence state.
/// `accept_no_writeback` is reserved for a current, eligible evidence-only
/// implement task. Binding failures are checked before this flag is used.
/// A prior completed attempt remains the v1-compatible reason to accept a later
/// `no-writeback` attempt when the current task is not evidence-only.
pub(crate) fn classify_phase(
    attempts: &[AttemptEvidence],
    convergence_passed: bool,
    accept_no_writeback: bool,
) -> PhaseVerdict {
    let Some(latest) = attempts.last() else {
        return PhaseVerdict::Outcome(PhaseOutcome::InConversation);
    };
    if latest.evidence_incomplete {
        return PhaseVerdict::FailClosed(format!(
            "dispatch-evidence-incomplete: latest attempt '{}' has missing or ambiguous v2 bindings",
            latest.file_name
        ));
    }
    if latest.headers.get("executor").map(String::as_str) == Some("host-subagent")
        || latest.headers.contains_key("host")
    {
        let field = |key: &str| latest.headers.get(key).map(String::as_str).unwrap_or("");
        let valid = latest.terminal_state == "completed"
            && field("executor") == "host-subagent"
            && matches!(field("host"), "claude" | "codex")
            && is_provider_session(field("session_id"))
            && is_provider_session(field("actual_model"))
            && is_provider_session(field("attempt_id"))
            && matches!(field("tier"), "light" | "standard" | "deep")
            && is_provider_session(field("tier_source"))
            && matches!(field("model_tier_applied"), "yes" | "no")
            && !field("actual_effort").is_empty();
        return if valid {
            PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
        } else {
            PhaseVerdict::FailClosed(format!(
                "host-evidence-incomplete: latest attempt '{}' requires valid completed host evidence",
                latest.file_name
            ))
        };
    }
    match latest.terminal_state.as_str() {
        "started" => PhaseVerdict::FailClosed(format!(
            "latest attempt '{}' is an unterminated 'started' marker",
            latest.file_name
        )),
        "completed" => PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload),
        "no-writeback"
            if accept_no_writeback
                || attempts[..attempts.len() - 1]
                    .iter()
                    .any(|attempt| attempt.terminal_state == "completed") =>
        {
            PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
        }
        "no-writeback" => PhaseVerdict::FailClosed(format!(
            "latest attempt '{}' is 'no-writeback': phase exited cleanly but changed nothing in the assigned workdir",
            latest.file_name
        )),
        "workdir-changed" => PhaseVerdict::FailClosed(format!(
            "latest attempt '{}' is 'workdir-changed': test or audit changed the assigned workdir",
            latest.file_name
        )),
        other => {
            if convergence_passed {
                PhaseVerdict::Outcome(PhaseOutcome::RecoveredInConversation)
            } else {
                PhaseVerdict::FailClosed(format!(
                    "latest attempt '{}' terminal_state '{other}' is non-completed, and the \
                     three-surface/commit/cursor convergence checks did not all pass",
                    latest.file_name
                ))
            }
        }
    }
}

pub(super) fn recovered_verification_verdict(
    phase: &str,
    attempts: &[AttemptEvidence],
) -> PhaseVerdict {
    match classify_phase(attempts, false, false) {
        PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
            if attempts
                .last()
                .is_some_and(|attempt| attempt.terminal_state == "completed") =>
        {
            PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
        }
        PhaseVerdict::FailClosed(error) => PhaseVerdict::FailClosed(error),
        _ => PhaseVerdict::FailClosed(format!(
            "recovered implementation requires independent {phase} evidence"
        )),
    }
}

/// Return whether a current implement attempt belongs to the narrowly scoped
/// evidence-only lane that may report `no-writeback`.
///
/// Only the task's explicit `Targets:` field is authoritative here. Other
/// backtick-quoted paths in the task goal can describe commands, examples, or
/// evidence and must not widen the writeback target set.
fn accepts_current_no_writeback(
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
    phase: &str,
) -> bool {
    if phase != "implement" {
        return false;
    }

    let Some(scope) = prompt_path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
    else {
        return false;
    };
    let prefix = format!(".dev/pipeline/{scope}/").to_ascii_lowercase();
    let targets = declared_targets(prompt_text, task);
    if targets.is_empty()
        || targets.iter().any(|target| {
            let normalized = target.replace('\\', "/").to_ascii_lowercase();
            !normalized.starts_with(&prefix)
                || normalized[prefix.len()..].contains("../")
                || normalized.contains("/../")
        })
    {
        return false;
    }

    let heading = format!("### {task}");
    let mut in_task = false;
    let mut task_text = String::new();
    for line in prompt_text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("- [") {
            let is_task = trimmed
                .split_whitespace()
                .nth(2)
                .is_some_and(|id| id == task);
            if in_task && !is_task {
                in_task = false;
            }
            if is_task {
                in_task = true;
                task_text.clear();
            }
        }
        if line.trim_start().starts_with("### ") {
            in_task = line.trim_start().starts_with(&heading);
            if in_task {
                task_text.clear();
            }
            continue;
        }
        if in_task {
            task_text.push_str(line);
            task_text.push('\n');
        }
    }
    task_text
        .to_ascii_lowercase()
        .contains("no product writeback")
}

fn declared_targets(prompt_text: &str, task: &str) -> Vec<String> {
    let mut in_task = false;
    let mut targets = Vec::new();
    for line in prompt_text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("## ") {
            if in_task {
                break;
            }
            continue;
        }
        if trimmed.starts_with("- [") {
            let is_task = trimmed
                .split_once(']')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .is_some_and(|id| id.trim_matches('*') == task);
            if in_task && !is_task {
                break;
            }
            in_task = is_task;
            continue;
        }
        if !in_task {
            continue;
        }
        let Some(value) = trimmed
            .strip_prefix("- Targets:")
            .or_else(|| trimmed.strip_prefix("Targets:"))
        else {
            continue;
        };
        let mut rest = value;
        while let Some(open) = rest.find('`') {
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('`') else {
                break;
            };
            let candidate = after_open[..close].trim();
            if !candidate.is_empty() && !targets.iter().any(|target| target == candidate) {
                targets.push(candidate.to_string());
            }
            rest = &after_open[close + 1..];
        }
    }
    targets
}

/// Return whether a legacy implement attempt has the minimum provider-session
/// and receipt evidence needed for the evidence-only `no-writeback` exception.
/// This intentionally checks the current task-phase receipt as a regular,
/// non-empty file. A path or a stale receipt alone is not evidence.
fn has_legacy_no_writeback_evidence(
    prompt_path: &Path,
    task: &str,
    phase: &str,
    attempt: &AttemptEvidence,
) -> bool {
    if phase != "implement"
        || !attempt
            .headers
            .get("session_id")
            .is_some_and(|value| is_provider_session(value))
    {
        return false;
    }

    let Ok(receipt_path) = resolve_receipt_path(
        Some(prompt_path),
        Some(task),
        format!("{task}-{phase}.receipt.md"),
    ) else {
        return false;
    };
    let Some(repo_root) = prompt_path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    else {
        return false;
    };
    std::fs::metadata(repo_root.join(receipt_path))
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

pub(super) fn is_provider_session(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "none" | "unknown" | "null" | "n/a" | "na" | "placeholder" | "<none>"
        )
        && value != "00000000-0000-0000-0000-000000000000"
}

/// Build the `phase-<phase>` `CheckOutcome`: Pass carrying the outcome literal
/// plus attempt-count/latest-evidence detail, or Fail carrying the fail-closed reason.
fn phase_check_outcome(
    phase: &str,
    attempts: &[AttemptEvidence],
    convergence_passed: bool,
    accept_no_writeback: bool,
) -> CheckOutcome {
    render_phase_outcome(
        phase,
        attempts,
        classify_phase(attempts, convergence_passed, accept_no_writeback),
    )
}

fn render_phase_outcome(
    phase: &str,
    attempts: &[AttemptEvidence],
    verdict: PhaseVerdict,
) -> CheckOutcome {
    let name = format!("phase-{phase}");
    let attempt_count = attempts.len();
    let latest_detail = attempts
        .last()
        .map(|a| format!(", latest: {} @ {}", a.terminal_state, a.timestamp_start))
        .unwrap_or_default();
    match verdict {
        PhaseVerdict::Outcome(outcome) => CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: format!(
                "{} ({} attempt(s){})",
                outcome.as_str(),
                attempt_count,
                latest_detail
            ),
        },
        PhaseVerdict::FailClosed(reason) => CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: reason,
        },
    }
}

/// Fail-closed integrity check: any malformed attempt log anywhere in the
/// plan-scoped directory fails the whole receipt, regardless of which task it
/// nominally claims to belong to (unparseable evidence is never trusted).
fn attempt_log_integrity_check(malformed_files: &[String]) -> CheckOutcome {
    CheckOutcome {
        name: "attempt-log-integrity".to_string(),
        command: None,
        state: if malformed_files.is_empty() {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: if malformed_files.is_empty() {
            "no malformed attempt logs in the plan-scoped directory".to_string()
        } else {
            format!(
                "malformed attempt log(s), header unparseable: {}",
                malformed_files.join(", ")
            )
        },
    }
}

pub(crate) fn read_validated_bytes(
    repo_root: &Path,
    rel_path: &Path,
) -> Result<Option<Vec<u8>>, String> {
    let binding = ValidatedRepoPath::new(
        repo_root,
        rel_path,
        ValidatedRepoPathMode::RegularFileOrMissing,
    )
    .map_err(|e| format!("{}: {e}", rel_path.display()))?;
    if !binding.exists() {
        return Ok(None);
    }
    binding
        .recheck()
        .map_err(|e| format!("{} identity changed: {e}", rel_path.display()))?;
    std::fs::read(binding.full_path())
        .map(Some)
        .map_err(|e| format!("cannot read {}: {e}", rel_path.display()))
}

struct Args {
    prompt: PathBuf,
    task: String,
    receipt: PathBuf,
    recovery: Option<(bool, PathBuf)>,
}

fn default_receipt_path(prompt: &Path, task: &str) -> Result<PathBuf, String> {
    resolve_receipt_path(
        Some(prompt),
        Some(task),
        format!("{task}-converge-check.receipt.md"),
    )
    .map_err(|error| format!("receipt scope resolution: {error}"))
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut prompt: Option<PathBuf> = None;
    let mut task: Option<String> = None;
    let mut receipt: Option<PathBuf> = None;
    let mut recovery = None;
    let mut authorization = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--task" => {
                let v = it.next().ok_or("--task requires a task id")?;
                task = Some(v.clone());
            }
            "--receipt" => {
                let v = it.next().ok_or("--receipt requires a path")?;
                super::dispatch::reject_tracked_receipt_path(
                    v,
                    &std::env::current_dir().map_err(|e| e.to_string())?,
                )?;
                receipt = Some(PathBuf::from(v));
            }
            "--recover-implementation" if recovery.is_none() => recovery = Some(false),
            "--prepare-implementation-recovery" if recovery.is_none() => recovery = Some(true),
            "--authorization" if authorization.is_none() => {
                authorization = Some(PathBuf::from(
                    it.next().ok_or("--authorization requires a path")?,
                ));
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
    let task = task.ok_or("--task <id> is required")?;
    let prompt = prompt.ok_or("pipeline-converge-check requires a <prompt> path")?;
    if recovery.is_some() != authorization.is_some() || (recovery.is_some() && receipt.is_some()) {
        return Err(
            "recovery actions require --authorization and use their own receipt paths".into(),
        );
    }
    let receipt = match receipt {
        Some(path) => path,
        None => default_receipt_path(&prompt, &task)?,
    };
    Ok(Args {
        prompt,
        task,
        receipt,
        recovery: recovery.zip(authorization),
    })
}

/// check(a): three-surface checkbox agreement AND the nominated task is `[x]` in
/// both the source plan and the execution prompt.
///
/// `pub(crate)`: reused by `finalize_check`'s check(g) to establish per-task
/// convergence, the same v1 bookkeeping gate `gal pipeline-converge-check` uses.
pub(crate) fn check_three_surface_and_task(
    task: &str,
    prompt_path: &Path,
    prompt_text: &str,
    repo_root: &Path,
) -> CheckOutcome {
    let surface_outcome = check_three_surface(prompt_path, prompt_text, repo_root);
    if surface_outcome.state != CheckState::Pass {
        return surface_outcome; // propagate: not-run or fail
    }

    let prompt_ids = checked_task_ids(prompt_text);
    let prompt_has = prompt_ids.contains(task);

    let slug = prompt_path
        .file_name()
        .and_then(|f| f.to_str())
        .and_then(|f| f.strip_suffix(".prompt.md"));
    let source_has = if let Some(slug) = slug {
        let source_plan = repo_root
            .join(".dev")
            .join("plans")
            .join(format!("{slug}.md"));
        std::fs::read_to_string(&source_plan)
            .map(|text| checked_task_ids(&text).contains(task))
            .unwrap_or(false)
    } else {
        false
    };

    if prompt_has && source_has {
        CheckOutcome {
            name: "three-surface-checkbox".to_string(),
            command: None,
            state: CheckState::Pass,
            summary: format!(
                "source plan and prompt agree; {} is [x] on both surfaces",
                task
            ),
        }
    } else {
        CheckOutcome {
            name: "three-surface-checkbox".to_string(),
            command: None,
            state: CheckState::Fail,
            summary: format!(
                "{} not [x] — prompt: {}, source: {}",
                task, prompt_has, source_has
            ),
        }
    }
}

/// check(b): the T-NN task line's `*(hash)*` commit note must resolve to a real commit.
///
/// `pub(crate)`: reused by `finalize_check`'s check(g) for per-task commit validation.
pub(crate) fn check_task_commit(task: &str, prompt_text: &str, repo_root: &Path) -> CheckOutcome {
    let name = "task-commit-existence".to_string();
    let task_line = prompt_text.lines().find(|line| {
        pipeline::task_spec::parse_plan_task_bullet(line)
            .is_some_and(|parsed| parsed.checked && parsed.id == task)
    });
    let Some(line) = task_line else {
        return CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: format!("{} has no [x] task line in this prompt", task),
        };
    };
    let Some(hash) = commit_note_hash(line) else {
        return CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: format!("{} task line carries no *(hash)* commit note", task),
        };
    };
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("cat-file")
        .arg("-e")
        .arg(format!("{hash}^{{commit}}"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    CheckOutcome {
        name,
        command: Some(format!("git cat-file -e {hash}")),
        state: if ok {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: if ok {
            format!("commit {hash} exists")
        } else {
            format!("commit {hash} not found")
        },
    }
}

/// The parsed value of the `## Status` `Current Task:` cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CurrentTaskValue {
    /// No `Current Task:` line was found.
    Missing,
    /// The cursor is explicitly cleared with an empty value or em dash.
    Cleared,
    /// The cursor names an active task.
    Active(String),
}

/// Parse the `Current Task:` cursor using the canonical convergence grammar.
pub(crate) fn current_task_value(prompt_text: &str) -> CurrentTaskValue {
    let Some(value) = prompt_text
        .lines()
        .find(|l| l.trim_start().starts_with("Current Task:"))
        .map(|l| l.trim_start()["Current Task:".len()..].trim())
    else {
        return CurrentTaskValue::Missing;
    };

    if value.is_empty() || value == "—" {
        CurrentTaskValue::Cleared
    } else {
        CurrentTaskValue::Active(value.to_string())
    }
}

/// check(c): `## Status` `Current Task:` must be cleared (not pointing at this task).
///
/// `pub(crate)`: reused by `finalize_check`'s check(g) for per-task convergence.
pub(crate) fn check_cursor_cleared(task: &str, prompt_text: &str) -> CheckOutcome {
    let name = "cursor-cleared".to_string();
    match current_task_value(prompt_text) {
        CurrentTaskValue::Missing => CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: "no 'Current Task:' line found in ## Status".to_string(),
        },
        CurrentTaskValue::Active(ct) if ct == task || ct == format!("T-{}", &task[2..]) => {
            CheckOutcome {
                name,
                command: None,
                state: CheckState::Fail,
                summary: format!("Current Task is still '{ct}' — cursor not cleared"),
            }
        }
        CurrentTaskValue::Cleared => CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: format!("Current Task: cleared (≠ {})", task),
        },
        CurrentTaskValue::Active(ct) => CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: format!("Current Task: '{ct}' (≠ {})", task),
        },
    }
}

/// Run `gal pipeline-converge-check`. Parse args, run 3 checks, write receipt, exit.
pub(crate) fn cmd_pipeline_converge_check(args: &[String]) -> ExitCode {
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let parsed = match parse_args(&rest) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("gal pipeline-converge-check: {e}");
            return if e.starts_with("receipt scope resolution:") {
                ExitCode::Error
            } else {
                ExitCode::Usage
            };
        }
    };

    let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if let Some((prepare, authorization)) = &parsed.recovery {
        return match super::implementation_recovery::recover(
            &repo_root,
            &parsed.prompt,
            &parsed.task,
            authorization,
            *prepare,
        ) {
            Ok(receipt) => {
                let action = if *prepare {
                    "Prepared implementation recovery"
                } else {
                    "Recovered implementation"
                };
                println!("{action}: {}", receipt.display());
                ExitCode::Success
            }
            Err(error) => {
                eprintln!("gal pipeline-converge-check: implementation recovery refused: {error}");
                ExitCode::Error
            }
        };
    }
    let prompt_rel = parsed
        .prompt
        .strip_prefix(&repo_root)
        .unwrap_or(parsed.prompt.as_path());
    let prompt_bytes = match read_validated_bytes(&repo_root, prompt_rel) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            eprintln!(
                "gal pipeline-converge-check: prompt not found: {}",
                parsed.prompt.display()
            );
            return ExitCode::Usage;
        }
        Err(error) => {
            eprintln!("gal pipeline-converge-check: prompt validation failed: {error}");
            return ExitCode::Usage;
        }
    };
    let prompt_text = match String::from_utf8(prompt_bytes.clone()) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("gal pipeline-converge-check: prompt is not UTF-8: {error}");
            return ExitCode::Usage;
        }
    };
    let runtime_identity = match coordinator_identity(&parsed.prompt, &repo_root) {
        Ok(identity) => identity,
        Err(error) => {
            eprintln!("gal pipeline-converge-check: {error}");
            return ExitCode::Error;
        }
    };

    let mut checks = vec![
        check_three_surface_and_task(&parsed.task, &parsed.prompt, &prompt_text, &repo_root),
        check_task_commit(&parsed.task, &prompt_text, &repo_root),
        check_cursor_cleared(&parsed.task, &prompt_text),
    ];
    // All 3 bookkeeping checks above must pass before a non-completed latest
    // attempt is eligible to classify as recovered.
    let convergence_passed = checks.iter().all(|c| c.state == CheckState::Pass);

    // Bound per-phase execution evidence, scanned from the same plan-scoped
    // log directory `gal pipeline` scopes dispatch logs under for this prompt.
    match resolve_log_dir_override(
        &repo_root,
        Some(parsed.prompt.as_path()),
        Some(&parsed.task),
    ) {
        Ok(Some(log_dir)) => {
            let mut scan = scan_plan_log_dir(&log_dir, &parsed.task);
            let recovery = super::implementation_recovery::read_recovery(
                &repo_root,
                &parsed.prompt,
                &prompt_text,
                &parsed.task,
            );
            if !matches!(&recovery, Ok(Some(_))) {
                let final_commit = task_final_commit(&prompt_text, &parsed.task);
                bind_v2_attempts(
                    &mut scan,
                    &parsed.prompt,
                    &prompt_text,
                    &parsed.task,
                    final_commit.as_deref(),
                );
            }
            if let Some(reason) = &scan.directory_unreadable {
                checks.push(CheckOutcome {
                    name: "attempt-log-directory".to_string(),
                    command: None,
                    state: CheckState::Fail,
                    summary: format!(
                        "plan-scoped log directory exists but could not be read: {reason}"
                    ),
                });
            }
            checks.push(attempt_log_integrity_check(&scan.malformed_files));
            checks.extend(super::documentation_verification::terminal_checks(
                &repo_root,
                &parsed.prompt,
                &prompt_text,
            ));
            for phase in dispatch_phases_for(&parsed.prompt, &prompt_text, &parsed.task) {
                let phase = *phase;
                let attempts = scan
                    .attempts_by_phase
                    .get(phase)
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]);
                if phase == "implement" {
                    match &recovery {
                        Ok(Some(_)) => {
                            checks.push(render_phase_outcome(
                                phase,
                                attempts,
                                PhaseVerdict::Outcome(PhaseOutcome::RecoveredInConversation),
                            ));
                            continue;
                        }
                        Err(error) => {
                            checks.push(render_phase_outcome(
                                phase,
                                attempts,
                                PhaseVerdict::FailClosed(error.clone()),
                            ));
                            continue;
                        }
                        Ok(None) => {}
                    }
                }
                if phase == "test" && attempts.is_empty() {
                    checks.push(test_without_dispatch(
                        &repo_root,
                        &parsed.prompt,
                        &prompt_text,
                        &parsed.task,
                    ));
                    continue;
                }
                if matches!(phase, "test" | "audit") && matches!(&recovery, Ok(Some(_))) {
                    checks.push(render_phase_outcome(
                        phase,
                        attempts,
                        recovered_verification_verdict(phase, attempts),
                    ));
                    continue;
                }
                let accept_no_writeback =
                    accepts_current_no_writeback(&parsed.prompt, &prompt_text, &parsed.task, phase)
                        && attempts.last().is_some_and(|attempt| {
                            attempt.evidence_contract == "v2"
                                || (attempt.evidence_contract == "v1"
                                    && has_legacy_no_writeback_evidence(
                                        &parsed.prompt,
                                        &parsed.task,
                                        phase,
                                        attempt,
                                    ))
                        });
                let row =
                    phase_check_outcome(phase, attempts, convergence_passed, accept_no_writeback);
                checks.push(if phase == "test" {
                    consumer_gate_test_row(
                        row,
                        &repo_root,
                        &parsed.prompt,
                        &prompt_text,
                        &parsed.task,
                    )
                } else {
                    row
                });
            }
        }
        Err(error) => {
            eprintln!("gal pipeline-converge-check: {error}");
            return ExitCode::Error;
        }
        Ok(None) => {
            // Defensive: the prompt already exists (checked above), so this only
            // fires for a pathological filename with no derivable stem. Fail
            // closed rather than silently skipping per-phase evidence.
            checks.push(CheckOutcome {
                name: "attempt-log-directory".to_string(),
                command: None,
                state: CheckState::Fail,
                summary: "could not derive the R1 plan-scoped log directory from the prompt path"
                    .to_string(),
            });
        }
    }

    let receipt = Receipt { checks };

    let content = format!(
        "{}{}{}",
        render_receipt(&receipt, &parsed.task, &runtime_identity),
        super::finalize_check::render_repair_dispositions_for_target(
            &receipt.checks,
            "converge",
            "task",
            &parsed.prompt,
            &prompt_bytes,
            None
        ),
        super::pipeline_driver::criterion_observations(
            &repo_root,
            &parsed.prompt,
            Some(&parsed.task)
        )
    );
    if let Err(e) = super::report_capture::write_gate_receipt(
        "converge",
        "task",
        &parsed.receipt,
        &content,
        super::dispatch::resolve_scope(&parsed.prompt)
            .ok()
            .as_deref(),
        || {
            if let Some(parent) = parsed.receipt.parent() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    eprintln!(
                        "gal pipeline-converge-check: cannot create receipt dir {}: {e}",
                        parent.display()
                    );
                    return Err(e);
                }
            }
            std::fs::write(&parsed.receipt, &content)
        },
    ) {
        eprintln!(
            "gal pipeline-converge-check: cannot write receipt {}: {e}",
            parsed.receipt.display()
        );
        return ExitCode::Error;
    }

    println!(
        "gal pipeline-converge-check: {} ({} check(s)) → {}",
        if receipt.passed() { "pass" } else { "fail" },
        receipt.checks.len(),
        parsed.receipt.display()
    );
    receipt.exit_code()
}

fn coordinator_identity(prompt: &Path, repo: &Path) -> Result<String, String> {
    super::pipeline_handback_check::runtime_receipt_identity(prompt, repo)
}

fn render_receipt(receipt: &Receipt, task: &str, identity: &str) -> String {
    let mut out = format!("# pipeline-converge-check receipt\n\ntask: {task}\n{identity}\n");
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
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn gate_scope_uses_resolved_target() {
        let captured =
            crate::commands::report_capture::probe_gate_scope("closed", |scope, receipt| {
                super::cmd_pipeline_converge_check(&[
                    "pipeline-converge-check".into(),
                    format!(".dev/plans/{scope}.prompt.md"),
                    "--task".into(),
                    format!("T-{:02}", 1),
                    "--receipt".into(),
                    receipt.into(),
                ]);
            });
        assert_eq!(captured, [false, true]);
    }

    use super::*;

    #[test]
    fn default_receipt_path_is_plan_scoped_and_explicit_override_wins() {
        let prompt = Path::new(".dev/plans/converge-scope.prompt.md");
        let task = format!("T-{:02}", 4usize);
        assert_eq!(
            default_receipt_path(prompt, &task).unwrap(),
            default_receipt_path(prompt, &task).unwrap(),
        );
        let parsed = parse_args(&[
            prompt.display().to_string(),
            "--task".to_string(),
            task,
            "--receipt".to_string(),
            "custom/receipt.md".to_string(),
        ])
        .unwrap();
        assert_eq!(parsed.receipt, PathBuf::from("custom/receipt.md"));
    }
    use std::fs;
    use tempfile::TempDir;

    fn host_attempt(terminal: &str) -> AttemptEvidence {
        let text = format!(
            "GAL-DISPATCH-LOG v1\ntask_id: {}\nphase: implement\n\
             timestamp_start: 2026-10-15T00:00:00Z\nterminal_state: {terminal}\n\
             executor: host-subagent\nhost: codex\nattempt_id: fixture-attempt\n\
             session_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\n\
             tier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n",
            tid(1)
        );
        let parsed = parse_log_header(&text).unwrap();
        assert!(!parsed.evidence_incomplete);
        AttemptEvidence {
            file_name: "fixture.log".into(),
            terminal_state: parsed.terminal_state,
            timestamp_start: parsed.timestamp_start,
            evidence_contract: parsed.evidence_contract.unwrap_or_else(|| "v1".into()),
            evidence_incomplete: parsed.evidence_incomplete,
            headers: parsed.headers,
        }
    }

    /// Runs in a child of this test binary whose working directory is a fixture
    /// repository, because the dispatch reads the branch and the abbreviated
    /// head from its working directory.
    #[test]
    fn canonical_execution_converge_digest_matches_the_dispatched_spec() {
        const CHILD: &str = "GAL_CONVERGE_PARITY_CHILD";
        let task = format!("T-{:02}", 1);
        let git = |root: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(root)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(["-c", "commit.gpgsign=false", "-c", "core.abbrev=7"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        if std::env::var_os(CHILD).is_none() {
            let repo = TempDir::new().unwrap();
            let root = repo.path();
            git(root, &["init", "-q", "-b", "main"]);
            git(root, &["config", "core.abbrev", "7"]);
            fs::create_dir_all(root.join(".dev/plans")).unwrap();
            fs::write(
                root.join(".dev/plans/parity.prompt.md"),
                format!(
                    "## Tasks\n\n- [ ] {task} — Parity.\n  - **Files**: `product.txt`\n  - **Change**: Mentions `src/narrative.rs`.\n"
                ),
            )
            .unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-q", "-m", "fixture"]);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(root)
                .env(CHILD, "1")
                .args([
                    "commands::converge_check::tests::canonical_execution_converge_digest_matches_the_dispatched_spec",
                    "--exact",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let root = std::env::current_dir().unwrap();
        let prompt = root.join(".dev/plans/parity.prompt.md");
        let dispatched = crate::commands::dispatch::build_spec_from_prompt(
            &prompt,
            &root,
            "implement",
            "parity-attempt",
            Some(&task),
            None,
            None,
            false,
        )
        .unwrap()
        .0;
        let generated = dispatched
            .lines()
            .find_map(|line| line.strip_prefix("Generated: "))
            .unwrap();
        let commit = git(&root, &["rev-parse", "HEAD"]);
        let attempt_for = |spec: &str| {
            let digest = format!(
                "{:x}",
                <sha2::Sha256 as sha2::Digest>::digest(spec.as_bytes())
            );
            let parsed = parse_log_header(&format!(
                "GAL-DISPATCH-LOG v1\ntask_id: {task}\nphase: implement\ntimestamp_start: {generated}\nterminal_state: completed\ncommit: {commit}\nspec_sha256: {digest}\n---STDOUT---\n"
            ))
            .unwrap();
            AttemptEvidence {
                file_name: "in-memory.log".into(),
                terminal_state: parsed.terminal_state,
                timestamp_start: parsed.timestamp_start,
                evidence_contract: "v2".into(),
                evidence_incomplete: false,
                headers: parsed.headers,
            }
        };
        let matches = |attempt: &AttemptEvidence| {
            spec_digest_matches(
                &attempt.headers,
                &prompt,
                &task,
                "implement",
                attempt,
                Some(&root),
            )
        };

        assert!(!dispatched.contains("- `src/narrative.rs`"), "{dispatched}");
        assert!(matches(&attempt_for(&dispatched)), "{dispatched}");

        // The generic assembly widens through the task block. The rebuild must
        // not reproduce its digest.
        let widened =
            pipeline::task_spec::assemble_task_spec(&pipeline::task_spec::TaskSpecInput {
                task_scope: &task,
                phase: "implement",
                prompt_path: ".dev/plans/parity.prompt.md",
                prompt_body: &fs::read_to_string(&prompt).unwrap(),
                generated,
                git_branch: "main",
                git_head: &commit[..7],
                convention_hints: None,
                receipt_path: Some(&format!(
                    ".dev/pipeline/parity/{task}/{task}-implement.receipt.md"
                )),
                agent_contract_body: None,
                fix_mode: false,
            })
            .unwrap()
            .markdown;
        assert!(widened.contains("- `src/narrative.rs`"), "{widened}");
        assert!(!matches(&attempt_for(&widened)));
    }

    #[test]
    fn scan_plan_log_dir_reads_host_attempt_logs_in_start_order() {
        let tmp = TempDir::new().unwrap();
        let task = tid(1);
        let host_dir = tmp.path().join("host-attempts");
        fs::create_dir_all(&host_dir).unwrap();
        let host_log = |start: &str, terminal: &str| {
            format!(
                "GAL-DISPATCH-LOG v1\ntimestamp_start: {start}\nattempt_id: a\n\
                 executor: host-subagent\nhost: claude\nphase: implement\ntask_id: {task}\n\
                 terminal_state: {terminal}\nsession_id: s\n---STDOUT---\n"
            )
        };
        // The later host attempt has the smaller file name, so only start-time ordering
        // makes it the latest attempt.
        fs::write(
            host_dir.join("host-1_b.log.md"),
            host_log("2026-10-15T00:00:00.000Z", "started"),
        )
        .unwrap();
        fs::write(
            host_dir.join("host-1_a.log.md"),
            host_log("2026-10-15T00:00:10.000Z", "completed"),
        )
        .unwrap();
        fs::write(host_dir.join("host-1_a.json"), "{}").unwrap();
        let scan = scan_plan_log_dir(tmp.path(), &task);
        assert!(
            scan.malformed_files.is_empty(),
            "{:?}",
            scan.malformed_files
        );
        let attempts = &scan.attempts_by_phase["implement"];
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].terminal_state, "started");
        assert_eq!(attempts[1].terminal_state, "completed");
    }

    #[test]
    fn handback_host_noncompleted_never_recovers_or_accepts_no_writeback() {
        for terminal in [
            "started",
            "host-session-invalid",
            "model-tier-mismatch",
            "no-writeback",
        ] {
            for convergence in [false, true] {
                for accept_no_writeback in [false, true] {
                    let attempts = [host_attempt("completed"), host_attempt(terminal)];
                    assert!(
                        matches!(
                            classify_phase(&attempts, convergence, accept_no_writeback),
                            PhaseVerdict::FailClosed(_)
                        ),
                        "{terminal}, convergence={convergence}"
                    );
                }
            }
        }
    }

    #[test]
    fn handback_host_completed_requires_session_model_and_identity_fields() {
        let valid = host_attempt("completed");
        for convergence in [false, true] {
            assert!(matches!(
                classify_phase(std::slice::from_ref(&valid), convergence, false),
                PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
            ));
            for field in [
                "executor",
                "host",
                "attempt_id",
                "session_id",
                "actual_model",
                "actual_effort",
                "tier",
                "tier_source",
                "model_tier_applied",
            ] {
                for replacement in [None, Some("")] {
                    let mut invalid = valid.clone();
                    if let Some(value) = replacement {
                        invalid.headers.insert(field.into(), value.into());
                    } else {
                        invalid.headers.remove(field);
                    }
                    assert!(
                        matches!(
                            classify_phase(&[invalid], convergence, true),
                            PhaseVerdict::FailClosed(_)
                        ),
                        "missing {field}"
                    );
                }
            }
            for (field, value) in [
                ("host", "unknown"),
                ("session_id", "none"),
                ("actual_model", "unknown"),
                ("tier", "unknown"),
                ("model_tier_applied", "unknown"),
            ] {
                let mut invalid = valid.clone();
                invalid.headers.insert(field.into(), value.into());
                assert!(matches!(
                    classify_phase(&[invalid], convergence, false),
                    PhaseVerdict::FailClosed(_)
                ));
            }
        }
    }

    #[test]
    fn handback_host_optional_header_preserves_legacy_v1_parsing() {
        let host = host_attempt("completed");
        assert_eq!(host.evidence_contract, "v1");
        assert!(!host.evidence_incomplete);
        let text = format!(
            "GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {}\nphase: test\nterminal_state: completed\ntimestamp_start: now\n---STDOUT---\n",
            tid(1)
        );
        let legacy = parse_log_header(&text).unwrap();
        assert!(!legacy.evidence_incomplete);
        assert!(!legacy.headers.contains_key("host"));
    }

    fn make_tmp_repo() -> TempDir {
        let tmp = TempDir::new().unwrap();
        std::process::Command::new("git")
            .arg("init")
            .arg(tmp.path())
            .output()
            .unwrap();
        tmp
    }

    #[test]
    fn cursor_cleared_fails_when_task_still_set() {
        let task = format!("T-{}", 99usize);
        let text =
            format!("## Status\n\nCurrent Task: {task}\n\n## Tasks\n\n- [x] {task} — done\n");
        let outcome = check_cursor_cleared(&task, &text);
        assert_eq!(outcome.state, CheckState::Fail);
    }

    #[test]
    fn cursor_cleared_passes_when_cleared() {
        let task = format!("T-{}", 99usize);
        let text = format!("## Status\n\nCurrent Task: —\n\n## Tasks\n\n- [x] {task} — done\n");
        let outcome = check_cursor_cleared(&task, &text);
        assert_eq!(outcome.state, CheckState::Pass);
    }

    #[test]
    fn current_task_value_distinguishes_missing_cleared_and_active_cursor() {
        assert_eq!(
            current_task_value("## Status\n\nWorkflow: IMPLEMENT\n"),
            CurrentTaskValue::Missing
        );
        assert_eq!(
            current_task_value("## Status\n\nCurrent Task: —\n"),
            CurrentTaskValue::Cleared
        );
        let task = tid(2);
        assert_eq!(
            current_task_value(&format!("## Status\n\nCurrent Task: {task}\n")),
            CurrentTaskValue::Active(task)
        );
    }

    // commit note absent → NotRun (never Fail)
    #[test]
    fn task_commit_not_run_when_no_hash() {
        let tmp = make_tmp_repo();
        let task = format!("T-{}", 99usize);
        let text = format!("## Tasks\n\n- [x] {task} — no commit note here\n");
        let outcome = check_task_commit(&task, &text, tmp.path());
        assert_eq!(outcome.state, CheckState::NotRun);
    }

    // bad hash → Fail
    #[test]
    fn task_commit_fails_for_nonexistent_hash() {
        let tmp = make_tmp_repo();
        let task = format!("T-{}", 99usize);
        let text = format!("## Tasks\n\n- [x] {task} — do stuff *(aaaaaaa)*\n");
        let outcome = check_task_commit(&task, &text, tmp.path());
        assert_eq!(outcome.state, CheckState::Fail);
    }

    // non-prompt file → three-surface check returns NotRun
    #[test]
    fn converge_check_non_prompt_file_is_not_run() {
        let tmp = make_tmp_repo();
        let not_prompt = tmp.path().join("not-a-prompt.txt");
        fs::write(&not_prompt, "some content").unwrap();
        let task = format!("T-{}", 99usize);
        let outcome = check_three_surface_and_task(&task, &not_prompt, "some content", tmp.path());
        assert_eq!(outcome.state, CheckState::NotRun);
    }

    // receipt written on clean stub call via cmd entry point (Usage on missing file)
    #[test]
    fn cmd_entry_returns_usage_for_missing_prompt() {
        let task = format!("T-{}", 99usize);
        let result = cmd_pipeline_converge_check(&[
            "pipeline-converge-check".to_string(),
            "nonexistent.prompt.md".to_string(),
            "--task".to_string(),
            task,
        ]);
        assert_eq!(result, ExitCode::Usage);
    }

    // Task ids are composed at runtime, never written as digit literals in source
    // (a stale `T-<digits>` literal is just dead data; the naming gate enforces this).
    fn tid(n: u32) -> String {
        format!("T-{:03}", n)
    }

    /// Write one well-formed `GAL-DISPATCH-LOG v1` attempt log, mirroring the exact
    /// header shape `dispatch::dispatch::write_log`/`write_started_marker` produce.
    fn write_attempt_log(
        dir: &Path,
        filename: &str,
        task_id: &str,
        phase: &str,
        terminal_state: &str,
        timestamp_start: &str,
    ) {
        fs::create_dir_all(dir).unwrap();
        let content = format!(
            "GAL-DISPATCH-LOG v1\n\
             timestamp_start: {timestamp_start}\n\
             timestamp_end:   {timestamp_start}\n\
             duration_ms:     1\n\
             executor:        claude\n\
             phase:           {phase}\n\
             task_id:         {task_id}\n\
             git_branch:      main\n\
             git_head:        abc1234\n\
             exit_code:       0\n\
             actual_model:    m\n\
             terminal_state:  {terminal_state}\n\
             session_id:      none\n\
             ---STDOUT---\n\
             \n\
             ---STDERR---\n\
             \n"
        );
        fs::write(dir.join(filename), content).unwrap();
    }

    /// Deterministic, chronologically-sortable filename mirroring
    /// `dispatch::dispatch::unique_attempt_token`'s fixed-width format, so tests can
    /// control attempt ordering explicitly.
    fn attempt_filename(secs: u64, seq: u32, task: &str, phase: &str) -> String {
        format!(
            "{:010}-000000001-{:06}-{}-{}-claude.log",
            secs, seq, task, phase
        )
    }

    // binding: classification reads from the same plan-scoped directory
    // `resolve_log_dir_override` derives for this prompt (not a hand-rolled path).
    #[test]
    fn tp_04_scan_uses_the_same_resolved_task_directory_as_dispatch() {
        let tmp = make_tmp_repo();
        let task = tid(1);
        let prompt = tmp
            .path()
            .join(".dev")
            .join("plans")
            .join("sample-plan.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        fs::write(&prompt, "## Tasks\n").unwrap();

        let log_dir = resolve_log_dir_override(tmp.path(), Some(prompt.as_path()), Some(&task))
            .unwrap()
            .unwrap();
        assert_eq!(
            log_dir,
            tmp.path()
                .join(".dev")
                .join("pipeline")
                .join("sample-plan")
                .join(&task)
        );

        write_attempt_log(
            &log_dir,
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:00:00Z",
        );

        let scan = scan_plan_log_dir(&log_dir, &task);
        assert_eq!(scan.attempts_by_phase.get("implement").unwrap().len(), 1);
        assert!(scan.malformed_files.is_empty());
    }

    // exact-header isolation: two plan-scoped directories each carry a log with the
    // identical task_id — scanning one directory never sees the other's attempt.
    #[test]
    fn exact_header_scan_isolates_same_task_id_foreign_plan_directory() {
        let task = tid(1);
        let dir_a = TempDir::new().unwrap();
        let dir_b = TempDir::new().unwrap();
        write_attempt_log(
            dir_a.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:00:00Z",
        );
        write_attempt_log(
            dir_b.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "timeout",
            "2026-07-16T00:00:00Z",
        );

        let scan_a = scan_plan_log_dir(dir_a.path(), &task);
        assert_eq!(
            scan_a.attempts_by_phase.get("implement").unwrap()[0].terminal_state,
            "completed"
        );
        // dir_a's scan must never surface dir_b's foreign attempt (or vice versa).
        assert_eq!(scan_a.attempts_by_phase.get("implement").unwrap().len(), 1);

        let scan_b = scan_plan_log_dir(dir_b.path(), &task);
        assert_eq!(
            scan_b.attempts_by_phase.get("implement").unwrap()[0].terminal_state,
            "timeout"
        );
    }

    // mixed phases: implement completed, test never attempted, audit unterminated
    // `started` — each phase classifies independently, and the unterminated audit
    // phase alone fails closed.
    #[test]
    fn mixed_phases_classify_independently_and_unterminated_audit_fails() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:00:00Z",
        );
        write_attempt_log(
            dir.path(),
            &attempt_filename(2, 0, &task, "audit"),
            &task,
            "audit",
            "started",
            "2026-07-16T00:05:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);

        let implement = phase_check_outcome(
            "implement",
            scan.attempts_by_phase.get("implement").unwrap(),
            true,
            false,
        );
        assert_eq!(implement.state, CheckState::Pass);
        assert!(implement.summary.contains("dispatch-offload"));

        let test = phase_check_outcome("test", &[], true, false);
        assert_eq!(test.state, CheckState::Pass);
        assert!(test.summary.contains("in-conversation"));

        let audit = phase_check_outcome(
            "audit",
            scan.attempts_by_phase.get("audit").unwrap(),
            true,
            false,
        );
        assert_eq!(audit.state, CheckState::Fail);
        assert!(audit.summary.contains("unterminated"));
    }

    // retry ordering: an older disconnected-partial attempt is superseded by a
    // newer completed attempt — the latest wins the classification, but the older
    // failed attempt remains retained/visible in the scan, not discarded.
    #[test]
    fn retry_ordering_latest_wins_but_older_attempt_is_retained() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "disconnected-partial",
            "2026-07-16T00:00:00Z",
        );
        write_attempt_log(
            dir.path(),
            &attempt_filename(2, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:05:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let attempts = scan.attempts_by_phase.get("implement").unwrap();
        assert_eq!(
            attempts.len(),
            2,
            "older attempt must be retained, not discarded"
        );
        assert_eq!(attempts[0].terminal_state, "disconnected-partial");
        assert_eq!(attempts[1].terminal_state, "completed");

        let outcome = phase_check_outcome("implement", attempts, true, false);
        assert_eq!(outcome.state, CheckState::Pass);
        assert!(outcome.summary.contains("dispatch-offload"));
        assert!(outcome.summary.contains("2 attempt"));
    }

    #[test]
    fn abandoned_attempt_is_noncompleted_and_later_completed_attempt_is_accepted() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "abandoned",
            "2026-07-16T00:00:00Z",
        );
        write_attempt_log(
            dir.path(),
            &attempt_filename(2, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:05:00Z",
        );

        let scan = scan_plan_log_dir(dir.path(), &task);
        let attempts = scan.attempts_by_phase.get("implement").unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].terminal_state, "abandoned");
        assert_ne!(attempts[0].terminal_state, "completed");
        assert_eq!(attempts[1].terminal_state, "completed");

        let outcome = phase_check_outcome("implement", attempts, true, false);
        assert_eq!(outcome.state, CheckState::Pass);
        assert!(outcome.summary.contains("dispatch-offload"));
    }

    // recovery: latest attempt terminal but non-completed, v1 convergence passes →
    // recovered-in-conversation, not a hard fail.
    #[test]
    fn recovered_in_conversation_when_convergence_passes() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "test"),
            &task,
            "test",
            "timeout-no-output",
            "2026-07-16T00:00:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let outcome = phase_check_outcome(
            "test",
            scan.attempts_by_phase.get("test").unwrap(),
            true,
            false,
        );
        assert_eq!(outcome.state, CheckState::Pass);
        assert!(outcome.summary.contains("recovered-in-conversation"));
    }

    // recovery denied: same non-completed latest attempt, but v1 convergence did
    // NOT all pass → fail closed instead of a silent recovered pass.
    #[test]
    fn non_completed_latest_without_passing_convergence_fails_closed() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "test"),
            &task,
            "test",
            "timeout-no-output",
            "2026-07-16T00:00:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let outcome = phase_check_outcome(
            "test",
            scan.attempts_by_phase.get("test").unwrap(),
            false,
            false,
        );
        assert_eq!(outcome.state, CheckState::Fail);
    }

    // malformed logs: a `.log` file missing the `task_id:` header line is treated as
    // fail-closed evidence — never silently ignored, never a panic.
    #[test]
    fn malformed_log_missing_task_id_header_fails_closed() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path()).unwrap();
        let garbled = "GAL-DISPATCH-LOG v1\nphase:           implement\nterminal_state:  completed\ntimestamp_start: 2026-07-16T00:00:00Z\n---STDOUT---\n\n---STDERR---\n";
        fs::write(dir.path().join("garbled.log"), garbled).unwrap();

        let scan = scan_plan_log_dir(dir.path(), &tid(1));
        assert_eq!(scan.malformed_files, vec!["garbled.log".to_string()]);
        assert!(scan.attempts_by_phase.is_empty());

        let integrity = attempt_log_integrity_check(&scan.malformed_files);
        assert_eq!(integrity.state, CheckState::Fail);
    }

    // malformed logs: content with no `GAL-DISPATCH-LOG` marker at all (garbled/
    // truncated) is also fail-closed, not silently skipped.
    #[test]
    fn malformed_log_without_dispatch_marker_fails_closed() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.path().join("truncated.log"), "not a real log at all").unwrap();

        let scan = scan_plan_log_dir(dir.path(), &tid(1));
        assert_eq!(scan.malformed_files, vec!["truncated.log".to_string()]);
    }

    // A log carrying a smuggled duplicate header line (the shape a `session_id`
    // line break would produce if it ever reached disk) is rejected as malformed
    // rather than letting the forged `completed` line win the classification.
    #[test]
    fn duplicate_terminal_state_header_fails_closed_instead_of_forging_completed() {
        let dir = TempDir::new().unwrap();
        let task = tid(1);
        let forged = format!(
            "GAL-DISPATCH-LOG v1\n\
             timestamp_start: epoch+1s\n\
             executor:        claude\n\
             phase:           implement\n\
             task_id:         {task}\n\
             terminal_state:  timeout-no-output\n\
             session_id:      abc\n\
             terminal_state:  completed\n\
             ---STDOUT---\n\
             \n\
             ---STDERR---\n\
             \n"
        );
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.path().join("forged.log"), forged).unwrap();

        let scan = scan_plan_log_dir(dir.path(), &task);
        assert_eq!(
            scan.malformed_files,
            vec!["forged.log".to_string()],
            "a duplicate terminal_state header must fail closed"
        );
        assert!(
            scan.attempts_by_phase.is_empty(),
            "a forged log must never become classifiable attempt evidence"
        );
    }

    // integrity check passes vacuously when the directory has no malformed logs.
    #[test]
    fn attempt_log_integrity_passes_with_no_malformed_files() {
        let outcome = attempt_log_integrity_check(&[]);
        assert_eq!(outcome.state, CheckState::Pass);
    }

    // no attempt log at all for a phase → in-conversation, Pass.
    #[test]
    fn phase_with_no_attempts_classifies_in_conversation() {
        let outcome = phase_check_outcome("implement", &[], true, false);
        assert_eq!(outcome.state, CheckState::Pass);
        assert!(outcome.summary.contains("in-conversation"));
        assert!(outcome.summary.contains("0 attempt"));
    }

    // a missing plan-scoped directory (no dispatch ever ran for this plan) is a
    // legitimate zero-evidence state, not an error — every phase reads as empty.
    #[test]
    fn scan_of_nonexistent_directory_yields_empty_scan() {
        let tmp = TempDir::new().unwrap();
        let missing_dir = tmp.path().join("never-created");
        let scan = scan_plan_log_dir(&missing_dir, &tid(1));
        assert!(scan.attempts_by_phase.is_empty());
        assert!(scan.malformed_files.is_empty());
        assert!(scan.directory_unreadable.is_none());
    }

    // A directory that exists but cannot be read (not "not found") must fail
    // closed, not silently fold into the legitimate "no dispatch ever ran" state.
    #[test]
    fn scan_of_unreadable_existing_path_fails_closed_not_silently_empty() {
        let tmp = TempDir::new().unwrap();
        // A plain FILE sitting where the scan expects a directory: read_dir on it
        // fails with a real (non-NotFound) I/O error, since the path exists.
        let not_a_dir = tmp.path().join("blocks-as-a-file");
        fs::write(&not_a_dir, "not a directory").unwrap();

        let scan = scan_plan_log_dir(&not_a_dir, &tid(1));
        assert!(
            scan.directory_unreadable.is_some(),
            "an existing-but-unreadable path must set directory_unreadable, not silently empty-scan"
        );
        assert!(scan.attempts_by_phase.is_empty());
    }

    // two DIFFERENT phases of the SAME task can carry two DIFFERENT non-trivial
    // outcomes simultaneously: implement's latest attempt completed
    // (dispatch-offload) while test's latest attempt is terminal-but-non-completed
    // under passing convergence (recovered-in-conversation). Each must surface its
    // own correct outcome — neither phase's classification may bleed into the other.
    #[test]
    fn dispatch_offload_and_recovered_in_conversation_coexist_across_phases() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:00:00Z",
        );
        write_attempt_log(
            dir.path(),
            &attempt_filename(2, 0, &task, "test"),
            &task,
            "test",
            "timeout-no-output",
            "2026-07-16T00:05:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);

        let implement = phase_check_outcome(
            "implement",
            scan.attempts_by_phase.get("implement").unwrap(),
            true,
            false,
        );
        assert_eq!(implement.state, CheckState::Pass);
        assert!(implement.summary.contains("dispatch-offload"));
        assert!(!implement.summary.contains("recovered-in-conversation"));

        let test = phase_check_outcome(
            "test",
            scan.attempts_by_phase.get("test").unwrap(),
            true,
            false,
        );
        assert_eq!(test.state, CheckState::Pass);
        assert!(test.summary.contains("recovered-in-conversation"));
        assert!(!test.summary.contains("dispatch-offload"));
    }

    // sort-order robustness: attempts written to disk in REVERSE chronological
    // order must still be retained and classified in chronological (oldest-first)
    // order by `scan_plan_log_dir`'s filename sort — directory-read order must not
    // leak into the retained attempt sequence or which attempt is "latest".
    #[test]
    fn scan_reorders_reverse_written_attempts_into_chronological_order() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        // Write the LATER attempt to disk first, then the EARLIER attempt.
        write_attempt_log(
            dir.path(),
            &attempt_filename(9, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:09:00Z",
        );
        write_attempt_log(
            dir.path(),
            &attempt_filename(3, 0, &task, "implement"),
            &task,
            "implement",
            "disconnected-partial",
            "2026-07-16T00:03:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let attempts = scan.attempts_by_phase.get("implement").unwrap();
        assert_eq!(attempts.len(), 2);
        // regardless of write/read order, the fixed-width filename sort must place
        // the secs=3 attempt before the secs=9 attempt.
        assert_eq!(attempts[0].terminal_state, "disconnected-partial");
        assert_eq!(attempts[1].terminal_state, "completed");

        // and the LATEST (secs=9, completed) attempt wins the classification.
        let outcome = phase_check_outcome("implement", attempts, true, false);
        assert!(outcome.summary.contains("dispatch-offload"));
    }

    #[test]
    fn no_writeback_fails_closed_when_convergence_fails() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "no-writeback",
            "2026-07-16T00:00:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let attempts = scan.attempts_by_phase.get("implement").unwrap();
        let verdict = classify_phase(attempts, false, false);
        assert!(
            matches!(verdict, PhaseVerdict::FailClosed(_)),
            "no-writeback must fail closed when convergence fails"
        );
    }

    #[test]
    fn no_writeback_fails_closed_even_when_convergence_passes() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "no-writeback",
            "2026-07-16T00:00:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let attempts = scan.attempts_by_phase.get("implement").unwrap();
        let verdict = classify_phase(attempts, true, false);
        assert!(
            matches!(verdict, PhaseVerdict::FailClosed(_)),
            "no-writeback must fail closed even when convergence passed"
        );
    }

    #[test]
    fn no_writeback_after_completed_attempt_preserves_dispatch_outcome() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "completed",
            "2026-07-16T00:00:00Z",
        );
        write_attempt_log(
            dir.path(),
            &attempt_filename(2, 0, &task, "implement"),
            &task,
            "implement",
            "no-writeback",
            "2026-07-16T00:00:01Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let attempts = scan.attempts_by_phase.get("implement").unwrap();
        assert!(matches!(
            classify_phase(attempts, true, false),
            PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
        ));
    }

    #[test]
    fn finalize_check_phase_classification_blocks_no_writeback_attempt() {
        let task = tid(1);
        let dir = TempDir::new().unwrap();
        write_attempt_log(
            dir.path(),
            &attempt_filename(1, 0, &task, "implement"),
            &task,
            "implement",
            "no-writeback",
            "2026-07-16T00:00:00Z",
        );
        let scan = scan_plan_log_dir(dir.path(), &task);
        let attempts = scan.attempts_by_phase.get("implement").unwrap();
        let outcome = phase_check_outcome("implement", attempts, true, false);
        assert_eq!(outcome.state, CheckState::Fail);
    }

    struct ConsumerUnitRepo {
        _dir: TempDir,
        root: PathBuf,
        prompt: PathBuf,
        task: String,
        commit: String,
    }

    fn consumer_unit_git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A repo with one commit and a prompt whose checked task records that commit and reports a
    /// passing TEST verdict. It has no engine run record yet.
    fn consumer_unit_repo() -> ConsumerUnitRepo {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        consumer_unit_git(&root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), ".dev/\n").unwrap();
        fs::write(root.join("data.txt"), "one\n").unwrap();
        consumer_unit_git(&root, &["add", "-A"]);
        consumer_unit_git(&root, &["commit", "-q", "-m", "base"]);
        let commit = consumer_unit_git(&root, &["rev-parse", "HEAD"]);
        let task = format!("T-{:02}", 1);
        let prompt = root.join(".dev/plans/consumer.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        let text = format!(
            "## Tasks\n\n- [x] {task} — consumer *({commit})*\n\n## Test Results\n\n### [{task}]\n\nVerdict: PASS\n"
        );
        fs::write(&prompt, text).unwrap();
        ConsumerUnitRepo {
            _dir: dir,
            root,
            prompt,
            task,
            commit,
        }
    }

    /// Publishes one unit bound to the whole tree of the commit and writes the run record that
    /// holds it, with the pointer to the record.
    fn consumer_unit_engine_record(repo: &ConsumerUnitRepo) {
        use crate::commands::test_evidence::{
            evidence_environment, evidence_identity, EvidenceInput, SCAN_RULE_VERSION,
        };
        use crate::commands::test_evidence_index::{index_dir, index_write, Origin};
        let tree = consumer_unit_git(&repo.root, &["rev-parse", "HEAD^{tree}"]);
        let toolchain = crate::commands::finalize_scope::read_toolchain_identity(&repo.root)
            .unwrap()
            .digest;
        let mut inputs = vec![EvidenceInput {
            kind: "whole-tree".to_owned(),
            path: String::new(),
            oid: tree.clone(),
        }];
        for (name, value) in evidence_environment(std::env::vars()) {
            inputs.push(EvidenceInput {
                kind: "env".to_owned(),
                path: name,
                oid: format!("set:{value}"),
            });
        }
        let key = "cd34".repeat(16);
        let listed: Vec<_> = inputs
            .iter()
            .map(|input| {
                serde_json::json!({"kind": input.kind, "path": input.path, "oid": input.oid})
            })
            .collect();
        let evidence = serde_json::json!({
            "identity": evidence_identity(&key, &inputs, None),
            "unit_key": {"package": "consumer"},
            "unit_key_digest": key,
            "inputs": listed,
            "exclusions": [],
            "input_coverage": "established",
            "commit_bound": false,
            "scan_rule_version": SCAN_RULE_VERSION,
            "tested_commit": repo.commit,
            "tested_tree": tree,
            "build_id": "build-one",
            "binary_hash": "binary-one",
            "toolchain_identity": toolchain,
        });
        let origin_record = repo.root.join("origin.json");
        let origin = Origin {
            run_record: &origin_record,
            unit_id: "u-1",
            record_time: "2026-01-01T00:00:00.000Z",
            stdout: "",
            stderr: "",
        };
        index_write(
            &index_dir(&repo.root).unwrap(),
            &evidence,
            "passed",
            &origin,
        )
        .unwrap();
        let text = fs::read_to_string(&repo.prompt).unwrap();
        let contract = pipeline::task_spec::immutable_task_digest(&text);
        let directory = repo.root.join(".dev/pipeline/consumer").join(&repo.task);
        fs::create_dir_all(&directory).unwrap();
        let record = directory.join("engine-run.json");
        let units =
            serde_json::json!([{"unit_id": "u-1", "status": "passed", "evidence": evidence}]);
        fs::write(
            &record,
            serde_json::json!({"contract_digest": contract, "issues": [], "units": units})
                .to_string(),
        )
        .unwrap();
        fs::write(
            directory.join("test-run.current.json"),
            serde_json::json!({"run": record}).to_string(),
        )
        .unwrap();
    }

    fn consumer_unit_attempt(repo: &ConsumerUnitRepo) {
        let task = &repo.task;
        let directory = repo.root.join(".dev/pipeline/consumer").join(task);
        fs::create_dir_all(&directory).unwrap();
        let name = format!("0000000001-000000001-000001-{task}-test-agy.log");
        let log = format!(
            "GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-01-01T00:00:00Z\nphase: test\ntask_id: {task}\nterminal_state: completed\n---STDOUT---\n"
        );
        fs::write(directory.join(name), log).unwrap();
    }

    /// The `phase-test` rows of the path without a TEST attempt and of the entry that reads the
    /// attempt logs.
    fn consumer_unit_rows(repo: &ConsumerUnitRepo, text: &str) -> [CheckOutcome; 2] {
        [
            test_without_dispatch(&repo.root, &repo.prompt, text, &repo.task),
            task_test_evidence(&repo.root, &repo.prompt, text, &repo.task),
        ]
    }

    #[test]
    fn evidence_consumer_verdict_text_without_an_attempt_or_record_fails() {
        let repo = consumer_unit_repo();
        let text = fs::read_to_string(&repo.prompt).unwrap();
        for row in consumer_unit_rows(&repo, &text) {
            assert_eq!(row.state, CheckState::Fail, "{}", row.summary);
            assert!(row.summary.contains("NotRun"), "{}", row.summary);
            assert!(row.summary.contains("no-run-record"), "{}", row.summary);
        }
    }

    #[test]
    fn evidence_consumer_completed_attempt_without_a_record_fails() {
        let repo = consumer_unit_repo();
        consumer_unit_attempt(&repo);
        let text = fs::read_to_string(&repo.prompt).unwrap();
        let row = task_test_evidence(&repo.root, &repo.prompt, &text, &repo.task);
        assert_eq!(row.state, CheckState::Fail, "{}", row.summary);
        assert!(row.summary.contains("dispatch-offload"), "{}", row.summary);
        assert!(row.summary.contains("no-run-record"), "{}", row.summary);
    }

    #[test]
    fn evidence_consumer_record_with_a_passing_query_passes_without_an_attempt() {
        let repo = consumer_unit_repo();
        consumer_unit_engine_record(&repo);
        let text = fs::read_to_string(&repo.prompt).unwrap();
        for row in consumer_unit_rows(&repo, &text) {
            assert_eq!(row.state, CheckState::Pass, "{}", row.summary);
        }
    }

    #[test]
    fn evidence_consumer_record_with_a_passing_query_passes_with_an_attempt() {
        let repo = consumer_unit_repo();
        consumer_unit_engine_record(&repo);
        consumer_unit_attempt(&repo);
        let text = fs::read_to_string(&repo.prompt).unwrap();
        let row = task_test_evidence(&repo.root, &repo.prompt, &text, &repo.task);
        assert_eq!(row.state, CheckState::Pass, "{}", row.summary);
        assert!(row.summary.contains("dispatch-offload"), "{}", row.summary);
    }

    #[test]
    fn evidence_consumer_later_input_change_keeps_the_earlier_task_passing() {
        let repo = consumer_unit_repo();
        consumer_unit_engine_record(&repo);
        fs::write(repo.root.join("data.txt"), "two\n").unwrap();
        consumer_unit_git(&repo.root, &["commit", "-q", "-a", "-m", "later task"]);
        let later = consumer_unit_git(&repo.root, &["rev-parse", "HEAD"]);
        let recorded = fs::read_to_string(&repo.prompt).unwrap();
        let text = format!("{recorded}\n## Status\n\nTask Final Commit: {later}\n");
        for row in consumer_unit_rows(&repo, &text) {
            assert_eq!(row.state, CheckState::Pass, "{}", row.summary);
        }
        // Without the commit note the later tree decides and misses, so the note decided above.
        let open = text.replace("- [x]", "- [ ]");
        let reason =
            consumer_task_evidence(&repo.root, &repo.prompt, &open, &repo.task).unwrap_err();
        assert!(reason.starts_with("unit-miss"), "{reason}");
    }
}
