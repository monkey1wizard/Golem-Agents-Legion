//! Checks of the text of an execution prompt. Every check takes the prompt text and returns a
//! `CheckOutcome`. Nothing here reads a file, runs git or starts a process.

use crate::prompt_status::{current_task_value, CurrentTaskValue};
use crate::receipt::{CheckOutcome, CheckState};

/// The `## Preconditions` rows of a prompt as ID, check command and expected result.
pub fn precondition_rows(prompt: &str) -> Result<Vec<[String; 3]>, String> {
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
        .map(crate::receipt::split_md_row);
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

pub fn is_malformed_task_bullet(line: &str) -> bool {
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
            if crate::task_spec::parse_plan_task_bullet(line).is_some() {
                has_valid_task = true;
            } else if is_malformed_task_bullet(line) {
                malformed.push(trimmed.to_string());
            }
        }
    }
    (has_valid_task, malformed)
}

/// check: `## Tasks` section has ≥1 well-formed T-NN bullet.
pub fn check_tasks_well_formed(prompt_text: &str) -> CheckOutcome {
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
pub fn check_test_plan_present(prompt_text: &str) -> CheckOutcome {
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

pub fn check_retry_handoff_shape(prompt_text: &str) -> CheckOutcome {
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
    match crate::task_spec::extract_open_retry_handoff(prompt_text, &task) {
        Ok(_) => CheckOutcome {
            name: "retry-handoff-shape".into(),
            command: None,
            state: CheckState::Pass,
            summary: "active Retry Handoff authority has the required shape".into(),
        },
        Err(crate::task_spec::RetryHandoffError::NotFound { .. }) => CheckOutcome {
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
pub fn check_retired_marker(prompt_text: &str) -> CheckOutcome {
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
pub fn check_no_root_blocking(prompt_text: &str) -> CheckOutcome {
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
pub fn check_workflow_not_done(prompt_text: &str) -> CheckOutcome {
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

/// check: terminal recovery requires `Workflow: DONE`.
pub fn check_workflow_done(prompt_text: &str) -> CheckOutcome {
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
pub fn check_terminal_tasks_checked(prompt_text: &str) -> CheckOutcome {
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
        if let Some(task) = crate::task_spec::parse_plan_task_bullet(line) {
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
pub fn check_terminal_cursor_closed(prompt_text: &str) -> CheckOutcome {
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

/// Read the resume cursor from `## Status`: `Current Task:` and any open
/// `Interrupted Phase:` block.
pub fn read_resume_cursor(prompt_text: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
