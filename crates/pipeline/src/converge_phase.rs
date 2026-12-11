//! The classification of the dispatch attempts of one pipeline phase for the converge check, and
//! the small judgments that read text only: the cleared cursor and the changed line runs of a
//! patch.

use crate::attempt_evidence::{is_provider_session, AttemptEvidence};
use crate::prompt_status::{current_task_value, CurrentTaskValue};
use crate::receipt::{CheckOutcome, CheckState};

/// The three outcome literals a passing per-phase check may record. These are
/// the ONLY strings ever written as a phase outcome — no synonyms.
///
/// `pub`: reused by `finalize_check`'s check(g) so the per-task bound-evidence
/// classification is the SAME engine `gal pipeline-converge-check` uses, not a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseOutcome {
    /// No attempt log at all for this phase — it ran without any dispatch attempt.
    InConversation,
    /// The latest attempt's `terminal_state` is `completed`.
    DispatchOffload,
    /// The latest attempt is terminal but non-completed, and the v1 convergence
    /// checks otherwise all pass — a human/orchestrator recovered it.
    RecoveredInConversation,
}

impl PhaseOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            PhaseOutcome::InConversation => "in-conversation",
            PhaseOutcome::DispatchOffload => "dispatch-offload",
            PhaseOutcome::RecoveredInConversation => "recovered-in-conversation",
        }
    }
}

/// Classify one phase's evidence into a pass-with-outcome or a fail-closed reason.
pub enum PhaseVerdict {
    Outcome(PhaseOutcome),
    FailClosed(String),
}

pub fn is_host_attempt(attempt: &AttemptEvidence) -> bool {
    attempt.headers.get("executor").map(String::as_str) == Some("host-subagent")
        || attempt.headers.contains_key("host")
}

/// Apply the single classification rule to one phase's retained attempts (latest wins).
/// Host attempts require completed evidence before any recovery exception.
/// `convergence_passed` gates only the routed non-completed/non-started branch. A phase with
/// no attempt remains `in-conversation` and does not depend on convergence state.
/// `accept_no_writeback` is reserved for a current, eligible evidence-only
/// implement task. Binding failures are checked before this flag is used.
/// A prior completed attempt remains the v1-compatible reason to accept a later
/// `no-writeback` attempt when the current task is not evidence-only.
pub fn classify_phase(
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
    if is_host_attempt(latest) {
        let field = |key: &str| latest.headers.get(key).map(String::as_str).unwrap_or("");
        let valid_fields = field("executor") == "host-subagent"
            && dispatch::host_session::HostKind::parse(field("host")).is_some()
            && is_provider_session(field("session_id"))
            && is_provider_session(field("actual_model"))
            && is_provider_session(field("attempt_id"))
            && matches!(field("tier"), "light" | "standard" | "deep")
            && is_provider_session(field("tier_source"))
            && matches!(field("model_tier_applied"), "yes" | "no")
            && !field("actual_effort").is_empty();
        if !valid_fields {
            return PhaseVerdict::FailClosed(format!(
                "host-evidence-incomplete: latest attempt '{}' requires valid completed host evidence",
                latest.file_name
            ));
        }
        return match latest.terminal_state.as_str() {
            "completed" => PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload),
            "no-writeback" if accept_no_writeback => {
                PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
            }
            "no-writeback" => PhaseVerdict::FailClosed(format!(
                "latest attempt '{}' is 'no-writeback': phase exited cleanly but changed nothing in the assigned workdir",
                latest.file_name
            )),
            _ => PhaseVerdict::FailClosed(format!(
                "host-evidence-incomplete: latest attempt '{}' requires valid completed host evidence",
                latest.file_name
            )),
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
        "abandoned" => PhaseVerdict::FailClosed(format!(
            "latest attempt '{}' was abandoned",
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

pub fn recovered_verification_verdict(phase: &str, attempts: &[AttemptEvidence]) -> PhaseVerdict {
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

/// Build the `phase-<phase>` `CheckOutcome`: Pass carrying the outcome literal
/// plus attempt-count/latest-evidence detail, or Fail carrying the fail-closed reason.
pub fn phase_check_outcome(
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

pub fn render_phase_outcome(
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
///
/// A `.log` file that `gal` did not write is not an attempt log. It does not fail the receipt,
/// and the check reports it as `Advisory` with its name.
pub fn attempt_log_integrity_check(
    malformed_files: &[String],
    skipped_files: &[String],
) -> CheckOutcome {
    let skipped = || {
        format!(
            "skipped {} .log file(s) that gal did not write: {}",
            skipped_files.len(),
            skipped_files.join(", ")
        )
    };
    let (state, summary) = match (malformed_files.is_empty(), skipped_files.is_empty()) {
        (true, true) => (
            CheckState::Pass,
            "no malformed attempt logs in the plan-scoped directory".to_string(),
        ),
        (true, false) => (CheckState::Advisory, skipped()),
        (false, none_skipped) => {
            let mut summary = format!(
                "malformed attempt log(s), header unparseable: {}",
                malformed_files.join(", ")
            );
            if !none_skipped {
                summary.push_str("; ");
                summary.push_str(&skipped());
            }
            (CheckState::Fail, summary)
        }
    };
    CheckOutcome {
        name: "attempt-log-integrity".to_string(),
        command: None,
        state,
        summary,
    }
}

/// check(c): `## Status` `Current Task:` must be cleared (not pointing at this task).
///
/// `pub`: reused by `finalize_check`'s check(g) for per-task convergence.
pub fn check_cursor_cleared(task: &str, prompt_text: &str) -> CheckOutcome {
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

/// The lines that a patch of one document holds on its new side, as runs `path:start-end`.
///
/// A patch that holds content but no hunk header is an error, because a diff that git changed by a
/// configuration would otherwise read as no change at all. A patch that only names metadata, such
/// as a mode change, holds no line.
pub fn audit_runs_from_patch(path: &str, patch: &str) -> Result<Vec<String>, String> {
    let metadata = [
        "diff --git ",
        "old mode ",
        "new mode ",
        "index ",
        "deleted file mode ",
        "new file mode ",
        "Binary files ",
    ];
    let mut lines = std::collections::BTreeSet::new();
    let mut headers = 0;
    for header in patch.lines().filter(|line| line.starts_with("@@ ")) {
        headers += 1;
        let added = header
            .split(' ')
            .nth(2)
            .and_then(|range| range.strip_prefix('+'))
            .and_then(|range| {
                let (start, count) = range.split_once(',').unwrap_or((range, "1"));
                Some((start.parse::<usize>().ok()?, count.parse::<usize>().ok()?))
            })
            .ok_or_else(|| format!("git diff gave an unknown hunk header for {path}: {header}"))?;
        // A hunk that only deletes has no line on the new side.
        lines.extend(added.0..added.0 + added.1);
    }
    let content = patch
        .lines()
        .any(|line| !line.is_empty() && !metadata.iter().any(|name| line.starts_with(name)));
    if headers == 0 && content {
        return Err(format!(
            "git diff of {path} holds content but no hunk header, so its changed lines are unknown"
        ));
    }
    let mut runs = Vec::new();
    let mut run: Option<(usize, usize)> = None;
    for line in lines {
        run = match run {
            Some((start, end)) if end + 1 == line => Some((start, line)),
            Some((start, end)) => {
                runs.push(format!("{path}:{start}-{end}"));
                Some((line, line))
            }
            None => Some((line, line)),
        };
    }
    if let Some((start, end)) = run {
        runs.push(format!("{path}:{start}-{end}"));
    }
    Ok(runs)
}

pub fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routed_attempt(file_name: &str, terminal_state: &str) -> AttemptEvidence {
        AttemptEvidence {
            file_name: file_name.into(),
            terminal_state: terminal_state.into(),
            timestamp_start: String::new(),
            evidence_contract: String::new(),
            evidence_incomplete: false,
            headers: std::collections::BTreeMap::from([(
                "executor".to_string(),
                "codex".to_string(),
            )]),
        }
    }

    #[test]
    fn a_routed_no_writeback_attempt_after_a_timeout_fails_with_the_row_text() {
        let name = format!("0000000003-000000000-000000-T-{:02}-implement-codex.log", 1);
        let attempts = [
            routed_attempt(
                "0000000001-000000000-000000-implement-codex.log",
                "timeout-midrun",
            ),
            routed_attempt(&name, "no-writeback"),
        ];
        for convergence in [false, true] {
            match classify_phase(&attempts, convergence, false) {
                PhaseVerdict::FailClosed(reason) => assert_eq!(
                    reason,
                    format!("latest attempt '{name}' is 'no-writeback': phase exited cleanly but changed nothing in the assigned workdir")
                ),
                PhaseVerdict::Outcome(outcome) => panic!("{}", outcome.as_str()),
            }
        }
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
    fn unified_audit_scope_a_patch_with_content_and_no_hunk_header_is_an_error() {
        let colored = "\u{1b}[1mdiff --git a/README.md b/README.md\u{1b}[m\n\u{1b}[36m@@ -1 +1 @@\u{1b}[m\n\u{1b}[31m-a\u{1b}[m\n\u{1b}[32m+b\u{1b}[m\n";
        let error = audit_runs_from_patch("README.md", colored).unwrap_err();
        assert!(error.contains("no hunk header"), "{error}");
        // A change of the mode only, a new empty file and no patch have no line and no error.
        let mode = "diff --git a/README.md b/README.md\nold mode 100644\nnew mode 100755\n";
        assert_eq!(audit_runs_from_patch("README.md", mode), Ok(Vec::new()));
        let empty = "diff --git a/E.md b/E.md\nnew file mode 100644\nindex 0000000..e69de29\n";
        assert_eq!(audit_runs_from_patch("E.md", empty), Ok(Vec::new()));
        assert_eq!(audit_runs_from_patch("E.md", ""), Ok(Vec::new()));
        // Two hunks that touch next to each other are one run, and a deletion adds no line.
        let hunks = "diff --git a/a.md b/a.md\n@@ -1,2 +1,2 @@\n-x\n+y\n@@ -3 +3,0 @@\n-z\n@@ -9 +4 @@\n-q\n+r\n";
        assert_eq!(
            audit_runs_from_patch("a.md", hunks),
            Ok(vec!["a.md:1-2".to_string(), "a.md:4-4".to_string()])
        );
    }
}
