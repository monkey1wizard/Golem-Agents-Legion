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
//! phase (from `implement`/`test`/`audit` as the AUDIT decision of the task selects —
//! `verify` is orchestrator-only and never dispatched) is classified from its LATEST attempt (by the collision-safe,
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

use super::finalize_check::{check_three_surface, ReceiptExitCode};
#[cfg(test)]
use crate::commands::run_state::attempt_log::{attempt_log_origin_name, parse_log_header};
use crate::commands::run_state::attempt_log::{scan_plan_log_dir, ScanOutcome};
#[cfg(test)]
use crate::commands::run_state::audit_requirement::audit_requirement_for;
use crate::commands::run_state::audit_requirement::{
    audit_requirement_line, prompt_audit_requirement,
};
use crate::commands::run_state::log_dir::resolve_log_dir_override;
#[cfg(test)]
use crate::commands::run_state::prompt_status::committed_task_preconditions;
use crate::commands::run_state::prompt_status::{
    check_task_commit, consumer_final_commit, resolve_git_commit, status_value, task_final_commit,
};
use crate::commands::support::repo_read::read_validated_bytes;
use crate::commands::support::verification_map::{
    required_verification_layers, verification_declarations,
};
use gal_engine::ExitCode;
use pipeline::attempt_evidence::{is_provider_session, AttemptEvidence};
use pipeline::converge_phase::{
    attempt_log_integrity_check, audit_runs_from_patch, check_cursor_cleared, classify_phase,
    is_host_attempt, is_sha256, phase_check_outcome, recovered_verification_verdict,
    render_phase_outcome, PhaseOutcome, PhaseVerdict,
};
use pipeline::receipt::checked_task_ids;
use pipeline::receipt::{CheckOutcome, CheckState, Receipt};
use pipeline::support::receipt_path::resolve_receipt_path;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(in crate::commands) mod phase_writeback;

/// Dispatch phases a bound v2 receipt classifies, per contract shape.
///
/// Two phases are orchestrator-owned and never dispatched, so they carry no
/// attempt-log evidence and are absent from every row below: `verify` (the
/// orchestrator runs it in-process to keep verification independent) and `green-rerun`
/// (the exact green rerun, evidenced by a receipt rather than a log).
///
/// A task that needs AUDIT and has no documentation evidence requires implement,
/// test, and audit attempt evidence.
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
    let documented = repo.is_some_and(|repo| {
        matches!(
            super::documentation_verification::verified_task(repo, prompt_path, prompt_text, task),
            Some(Ok(_))
        )
    });
    let audited = prompt_audit_requirement(prompt_path, prompt_text, task).required;
    match (documented, audited) {
        (true, true) => &["implement", "audit"],
        (true, false) => &["implement"],
        (false, true) => &DISPATCH_PHASES_LEGACY,
        (false, false) => &["implement", "test"],
    }
}

/// The runs of consecutive changed lines of one document between two commits, as `path:start-end`.
/// The diff uses `SELECTION_DIFF_FLAGS`, so no git configuration changes its lines or its paths.
fn audit_document_runs(
    repo: &Path,
    base: &str,
    last: &str,
    path: &str,
) -> Result<Vec<String>, String> {
    let spec = format!(":(top,literal){path}");
    let mut args = vec!["diff", "-U0", "--text", "--inter-hunk-context=0"];
    args.extend(super::test_engine_selection::SELECTION_DIFF_FLAGS);
    args.extend([base, last, "--", spec.as_str()]);
    let patch = crate::commands::support::git::run_git(repo, &args)
        .map_err(|error| format!("cannot diff {path} between {base} and {last}: {error}"))?;
    audit_runs_from_patch(path, &String::from_utf8_lossy(&patch))
}

/// The fixed input of the AUDIT receipt of the task that the prompt `Status` names: the files of
/// `Task Base Commit..Task Final Commit` with `--no-renames`, so a renamed file has a row for its
/// old and its new path. With `PROSE_AUDIT: required`, it also holds the runs of changed lines of
/// every English Markdown document of that diff. A commit that cannot be resolved is an error, so a
/// receipt is never accepted against an unknown scope.
pub(crate) fn audit_scope_for(
    repo: &Path,
    prompt_text: &str,
) -> Result<pipeline::task_spec::AuditScope, String> {
    let commit = |field: &str| -> Result<String, String> {
        let value = status_value(prompt_text, field)
            .filter(|value| {
                (7..=64).contains(&value.len())
                    && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or_else(|| format!("Status has no readable {field}"))?;
        crate::commands::support::git::run_git(
            repo,
            &["rev-parse", "--verify", &format!("{value}^{{commit}}")],
        )
        .map(|resolved| String::from_utf8_lossy(&resolved).trim().to_owned())
        .map_err(|error| format!("cannot resolve {field} {value}: {error}"))
    };
    let base = commit("Task Base Commit:")?;
    let last = commit("Task Final Commit:")?;
    let mut list_args = vec!["diff", "--name-only", "-z"];
    list_args.extend(super::test_engine_selection::SELECTION_DIFF_FLAGS);
    list_args.extend([base.as_str(), last.as_str(), "--"]);
    let listed = crate::commands::support::git::run_git(repo, &list_args)
        .map_err(|error| format!("cannot list the files of {base}..{last}: {error}"))?;
    let mut files: Vec<String> = String::from_utf8_lossy(&listed)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    files.sort();
    let prose_ranges = if pipeline::task_spec::prose_audit_declared(prompt_text) {
        let mut ranges = Vec::new();
        for path in files
            .iter()
            .filter(|path| pipeline::task_spec::is_english_markdown_path(path))
        {
            ranges.extend(audit_document_runs(repo, &base, &last, path)?);
        }
        Some(ranges)
    } else {
        None
    };
    Ok(pipeline::task_spec::AuditScope {
        files,
        prose_ranges,
    })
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
            );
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

/// True when a host `no-writeback` attempt log records the same full `HEAD` commit at open and
/// at close. A log without both headers, such as one closed from a manifest opened before
/// `open_head` existed, fails this check.
#[cfg(test)]
pub(super) fn host_no_writeback_head_unmoved(attempt: &AttemptEvidence) -> bool {
    dispatch::host_attempt_state::attempt_head_unmoved(
        attempt
            .headers
            .get(dispatch::host_attempt_state::HOST_ATTEMPT_OPEN_HEAD_HEADER)
            .map(String::as_str),
        attempt
            .headers
            .get(dispatch::host_attempt_state::HOST_ATTEMPT_CLOSE_HEAD_HEADER)
            .map(String::as_str),
    )
}

/// True when the latest implement attempt in `scan` is a host `no-writeback` attempt that
/// holds the committed-task witness. Call it on the raw scan, before `bind_v2_attempts`.
pub(super) fn latest_host_implement_witness(
    repo: &Path,
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
    scan: &ScanOutcome,
) -> bool {
    scan.attempts_by_phase
        .get("implement")
        .and_then(|attempts| attempts.split_last())
        .is_some_and(|(latest, prior)| {
            is_host_attempt(latest)
                && latest.terminal_state == "no-writeback"
                && host_committed_no_writeback_witness(
                    repo,
                    prompt_path,
                    prompt_text,
                    task,
                    scan,
                    latest,
                    prior,
                    |_| true,
                )
        })
}

/// The converge-check decision for a host `implement` close that just published a
/// `no-writeback` log: reads the prompt and the plan log directory from disk and applies
/// [`latest_host_implement_witness`] only when no implementation recovery applies. A valid
/// sealed recovery (`Ok(Some)`) holds the witness, because the recovery passes over a later
/// no-change host attempt on the recovered commit and the log is already published. An
/// invalid recovery (`Err`) keeps the witness from holding, as converge-check fails closed on
/// it. Any read failure means the witness does not hold.
pub(super) fn host_close_committed_witness(repo: &Path, prompt_path: &Path, task: &str) -> bool {
    let Ok(prompt_text) = std::fs::read_to_string(prompt_path) else {
        return false;
    };
    let Ok(Some(log_dir)) = resolve_log_dir_override(repo, Some(prompt_path), Some(task)) else {
        return false;
    };
    let scan = scan_plan_log_dir(&log_dir, task);
    if scan.directory_unreadable.is_some() {
        return false;
    }
    match super::implementation_recovery::read_recovery(repo, prompt_path, &prompt_text, task) {
        // The close has published its log, so a sealed recovery that reads as valid here
        // already passed over that attempt: it is a no-change host attempt on the
        // recovered commit.
        Ok(Some(_)) => true,
        Ok(None) => latest_host_implement_witness(repo, prompt_path, &prompt_text, task, &scan),
        Err(_) => false,
    }
}

/// Witness check for a host `implement` `no-writeback` attempt on an already-committed task.
/// Must be called on raw `ScanOutcome` before `bind_v2_attempts` so post-check prompt edits
/// do not invalidate earlier v2 logs. `no_writeback_attempt` must have kept `HEAD` unmoved,
/// so an attempt that committed its own edits never counts as a no-change attempt.
#[allow(clippy::too_many_arguments)]
pub(super) fn host_committed_no_writeback_witness<F>(
    repo: &Path,
    prompt_path: &Path,
    prompt_text: &str,
    task: &str,
    scan: &ScanOutcome,
    no_writeback_attempt: &AttemptEvidence,
    prior_implement_attempts: &[AttemptEvidence],
    prior_implement_extra: F,
) -> bool
where
    F: Fn(&AttemptEvidence) -> bool,
{
    let header = |name: &str| no_writeback_attempt.headers.get(name).map(String::as_str);
    let Some((final_sha, head_sha)) =
        super::run_state::prompt_status::committed_no_writeback_witness(
            repo,
            prompt_path,
            prompt_text,
            task,
            header(dispatch::host_attempt_state::HOST_ATTEMPT_OPEN_HEAD_HEADER),
            header(dispatch::host_attempt_state::HOST_ATTEMPT_CLOSE_HEAD_HEADER),
        )
    else {
        return false;
    };
    let prior_implement_ok = prior_implement_attempts.iter().any(|candidate| {
        candidate.terminal_state == "completed"
            && matches!(
                classify_phase(std::slice::from_ref(candidate), true, false),
                PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
            )
            && (!candidate.headers.contains_key("commit")
                || commit_binding_matches(
                    &candidate.headers,
                    Some(&head_sha),
                    Some(&final_sha),
                    "implement",
                    Some(repo),
                ))
            && prior_implement_extra(candidate)
    });
    if prior_implement_ok {
        return true;
    }
    if consumer_task_evidence(repo, prompt_path, prompt_text, task).is_err() {
        return false;
    }
    let audit_req = prompt_audit_requirement(prompt_path, prompt_text, task);
    if !audit_req.required {
        return true;
    }
    let Some(latest_audit) = scan.attempts_by_phase.get("audit").and_then(|v| v.last()) else {
        return false;
    };
    if !matches!(
        classify_phase(std::slice::from_ref(latest_audit), true, false),
        PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
    ) {
        return false;
    }
    let Ok(rel_receipt) = pipeline::support::receipt_path::resolve_receipt_path(
        Some(prompt_path),
        Some(task),
        format!("{task}-audit.receipt.md"),
    ) else {
        return false;
    };
    let Ok(receipt_bytes) = std::fs::read(repo.join(rel_receipt)) else {
        return false;
    };
    let Ok(receipt_text) = std::str::from_utf8(&receipt_bytes) else {
        return false;
    };
    if pipeline::task_spec::audit_verdict(receipt_text).is_err() {
        return false;
    }
    if latest_audit.evidence_contract == "v2"
        || latest_audit.headers.contains_key("receipt_sha256")
        || latest_audit.headers.contains_key("commit")
    {
        use sha2::{Digest, Sha256};
        let digest_ok = latest_audit
            .headers
            .get("receipt_sha256")
            .filter(|value| is_sha256(value))
            .is_some_and(|observed| format!("{:x}", Sha256::digest(&receipt_bytes)) == *observed);
        digest_ok
            && commit_binding_matches(
                &latest_audit.headers,
                Some(&head_sha),
                Some(&final_sha),
                "audit",
                Some(repo),
            )
    } else {
        latest_audit
            .headers
            .get("git_head")
            .filter(|value| {
                (7..=64).contains(&value.len())
                    && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .and_then(|value| resolve_git_commit(repo, value))
            .is_some_and(|resolved| resolved == final_sha)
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
                pipeline::support::receipt_path::reject_tracked_receipt_path(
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
    let mut size = super::prompt_check::prompt_size_check(
        prompt_bytes.len(),
        super::prompt_check::PROMPT_RUNTIME_LIMIT,
    );
    if size.state == CheckState::Fail {
        // An oversized prompt stops the pipeline for a human.
        size.summary = format!(
            "human-required reason {}: {}",
            pipeline::stop_reason::PROMPT_SIZE_REASON,
            size.summary
        );
    }
    checks.push(size);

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
            let host_implement_witness = !matches!(&recovery, Ok(Some(_)))
                && latest_host_implement_witness(
                    &repo_root,
                    &parsed.prompt,
                    &prompt_text,
                    &parsed.task,
                    &scan,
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
            checks.push(attempt_log_integrity_check(
                &scan.malformed_files,
                &scan.skipped_files,
            ));
            checks.extend(crate::commands::converge_check::terminal_checks(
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
                let accept_no_writeback = (phase == "implement" && host_implement_witness)
                    || (!attempts.last().is_some_and(is_host_attempt)
                        && accepts_current_no_writeback(
                            &parsed.prompt,
                            &prompt_text,
                            &parsed.task,
                            phase,
                        )
                        && attempts.last().is_some_and(|attempt| {
                            attempt.evidence_contract == "v2"
                                || (attempt.evidence_contract == "v1"
                                    && has_legacy_no_writeback_evidence(
                                        &parsed.prompt,
                                        &parsed.task,
                                        phase,
                                        attempt,
                                    ))
                        }));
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

    let audit_line = audit_requirement_line(&prompt_audit_requirement(
        &parsed.prompt,
        &prompt_text,
        &parsed.task,
    ));
    let content = format!(
        "{}{}{}",
        render_receipt(
            &receipt,
            &parsed.task,
            &format!("{runtime_identity}{audit_line}")
        ),
        super::finalize_check::render_repair_dispositions_for_target(
            &receipt.checks,
            "converge",
            "task",
            &parsed.prompt,
            &prompt_bytes,
            None
        ),
        super::report_capture::criterion_observations(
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
        crate::commands::run_state::plan_input::resolve_scope(&parsed.prompt)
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
    super::report_capture::runtime_receipt_identity(prompt, repo)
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

pub(crate) fn terminal_checks(repo: &Path, prompt: &Path, text: &str) -> Vec<CheckOutcome> {
    let declarations = verification_declarations(text);
    pipeline::receipt::checked_task_ids(text)
        .into_iter()
        .filter_map(|task| {
            let result = super::documentation_verification::verified_task(
                repo, prompt, text, &task,
            )
            .map(|result| CheckOutcome {
                name: format!("documentation-{task}"),
                command: None,
                state: if result.is_ok() {
                    CheckState::Pass
                } else {
                    CheckState::Fail
                },
                summary: result.unwrap_or_else(|error| error),
            });
            result.or_else(|| {
                declarations
                    .tasks
                    .iter()
                    .find(|(id, _)| id == &task)
                    .filter(|(_, detail)| {
                        required_verification_layers(detail).as_deref()
                            == Some(&["contract-doc"][..])
                    })
                    .map(|_| task_test_evidence(repo, prompt, text, &task))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod audit_scope_cli_tests;

#[cfg(test)]
mod committed_witness_and_abandon_tests;
