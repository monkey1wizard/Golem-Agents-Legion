//! Text edits of the task retry handoff inside an execution prompt. Every function takes the
//! prompt text and returns new text. Nothing here reads a file or starts a process.

/// Replace ASCII and full-width semicolons outside backtick code spans with
/// periods. Text inside a code span is returned unchanged.
pub fn clean_prompt_prose(text: &str) -> String {
    let mut in_code = false;
    text.chars()
        .map(|ch| match ch {
            '`' => {
                in_code = !in_code;
                ch
            }
            ';' | '\u{FF1B}' if !in_code => '.',
            _ => ch,
        })
        .collect()
}

pub fn split_lines(prompt: &str) -> Vec<String> {
    prompt.lines().map(str::to_string).collect()
}

/// Join lines with the prompt's own line ending so a CRLF file stays CRLF.
pub fn render_lines(lines: &[String], original: &str) -> String {
    let eol = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = lines.join(eol);
    if original.ends_with('\n') {
        out.push_str(eol);
    }
    out
}

pub fn retry_handoff_heading(task: &str, origin: &str) -> String {
    format!("#### Retry Handoff — {task} / {origin}")
}

/// Half-open line range of the `### Handoff Notes` body under `## Status`.
pub fn handoff_notes_range(lines: &[String]) -> Option<(usize, usize)> {
    let status = lines.iter().position(|line| line.trim() == "## Status")?;
    let status_end = (status + 1..lines.len())
        .find(|&i| lines[i].starts_with("## "))
        .unwrap_or(lines.len());
    let heading = (status + 1..status_end).find(|&i| lines[i].trim() == "### Handoff Notes")?;
    let start = heading + 1;
    let end = (start..status_end)
        .find(|&i| lines[i].starts_with("### ") || lines[i].starts_with("## "))
        .unwrap_or(status_end);
    Some((start, end))
}

/// Add `## Status > ### Handoff Notes` when the prompt does not have it.
pub fn create_handoff_notes(lines: &mut Vec<String>) {
    let Some(status) = lines.iter().position(|line| line.trim() == "## Status") else {
        if lines.last().is_some_and(|line| !line.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.extend(["## Status", "", "### Handoff Notes", ""].map(String::from));
        return;
    };
    let at = (status + 1..lines.len())
        .find(|&i| lines[i].starts_with("## "))
        .unwrap_or(lines.len());
    let mut insert = Vec::new();
    if at > 0 && !lines[at - 1].trim().is_empty() {
        insert.push(String::new());
    }
    insert.extend(["### Handoff Notes".to_string(), String::new()]);
    lines.splice(at..at, insert);
}

/// Line range of the OPEN block headed `heading` inside the notes range, as
/// (heading line, end-exclusive block end). Resolved history is skipped.
pub fn open_handoff_block(
    lines: &[String],
    notes: (usize, usize),
    heading: &str,
) -> Option<(usize, usize)> {
    let (start, end) = notes;
    (start..end)
        .filter(|&i| lines[i].trim() == heading)
        .map(|i| {
            let block_end = (i + 1..end)
                .find(|&j| lines[j].trim_start().starts_with("#### "))
                .unwrap_or(end);
            (i, block_end)
        })
        .find(|&(i, block_end)| {
            lines[i + 1..block_end]
                .iter()
                .any(|line| line.trim() == "- Status: OPEN")
        })
}

pub fn is_attempt_line(line: &str) -> bool {
    line.trim_start()
        .split_once(". ")
        .is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

pub fn attempt_lines(
    number: usize,
    date: &str,
    origin: &str,
    failure: &str,
    head: &str,
) -> Vec<String> {
    let failure = clean_prompt_prose(failure);
    vec![
        format!("  {number}. {date} — {origin} verdict failed ({failure})."),
        "     - Result: Failed verdict recorded at this commit. No fix commit yet.".into(),
        format!(
            "     - Validation: guarded {} phase verdict: fail",
            origin.to_ascii_lowercase()
        ),
        format!("     - Commit: {head}"),
    ]
}

/// Open a retry handoff for a failed `origin` verdict, or append an attempt to
/// the OPEN block of the same origin. Fields follow `handoff-notes.md`.
/// Returns the updated prompt text.
pub fn write_retry_handoff(
    prompt: &str,
    task: &str,
    origin: &str,
    failure: &str,
    date: &str,
    head: &str,
) -> String {
    let mut lines = split_lines(prompt);
    if handoff_notes_range(&lines).is_none() {
        create_handoff_notes(&mut lines);
    }
    if let Some((start, end)) = handoff_notes_range(&lines) {
        let placeholders: Vec<usize> = (start..end)
            .filter(|&i| lines[i].trim() == "None.")
            .collect();
        for index in placeholders.into_iter().rev() {
            lines.remove(index);
        }
    }
    let (start, end) = handoff_notes_range(&lines).expect("handoff notes exist after creation");
    let heading = retry_handoff_heading(task, origin);
    let problem = clean_prompt_prose(&format!("{origin} verdict failed ({failure})."));
    match open_handoff_block(&lines, (start, end), &heading) {
        Some((index, block_end)) => {
            if let Some(problem_line) =
                (index + 1..block_end).find(|&i| lines[i].trim_start().starts_with("- Problem:"))
            {
                lines[problem_line] = format!("- Problem: {problem}");
            }
            let number = (index + 1..block_end)
                .filter(|&i| is_attempt_line(&lines[i]))
                .count()
                + 1;
            let insert_at = (index + 1..block_end)
                .find(|&i| lines[i].trim_start().starts_with("- Next human step:"))
                .unwrap_or(block_end);
            lines.splice(
                insert_at..insert_at,
                attempt_lines(number, date, origin, failure, head),
            );
        }
        None => {
            let (test_evidence, review_evidence, evidence_section) = if origin == "TEST" {
                (
                    format!("`## Test Results` > `### [{task}]`"),
                    "not-applicable".to_string(),
                    "## Test Results",
                )
            } else {
                (
                    "not-applicable".to_string(),
                    format!("`## Review Results` > `### [{task}]`"),
                    "## Review Results",
                )
            };
            let mut block = Vec::new();
            if end > 0 && !lines[end - 1].trim().is_empty() {
                block.push(String::new());
            }
            block.push(heading);
            block.push(String::new());
            block.push("- Status: OPEN".into());
            block.push(format!("- Problem: {problem}"));
            block.push("- Evidence:".into());
            block.push(format!("  - Test Results: {test_evidence}"));
            block.push(format!("  - Review Results: {review_evidence}"));
            block.push("  - Security Review: not-applicable".into());
            block.push("- Attempts:".into());
            block.extend(attempt_lines(1, date, origin, failure, head));
            block.push(format!(
                "- Next human step: Fix executor: repair the failures recorded in `{evidence_section}` > `### [{task}]` and change only the files on the task allowlist."
            ));
            if end < lines.len() {
                block.push(String::new());
            }
            lines.splice(end..end, block);
        }
    }
    render_lines(&lines, prompt)
}

/// Mark the OPEN block for `task` and `origin` as RESOLVED and replace its next
/// human step with `confirmation`. Returns the prompt unchanged when no such
/// block is open.
pub fn resolve_retry_handoff(prompt: &str, task: &str, origin: &str, confirmation: &str) -> String {
    let mut lines = split_lines(prompt);
    let Some(notes) = handoff_notes_range(&lines) else {
        return prompt.to_string();
    };
    let heading = retry_handoff_heading(task, origin);
    let Some((index, block_end)) = open_handoff_block(&lines, notes, &heading) else {
        return prompt.to_string();
    };
    let confirmation = clean_prompt_prose(confirmation);
    for line in &mut lines[index + 1..block_end] {
        if line.trim() == "- Status: OPEN" {
            *line = "- Status: RESOLVED".into();
        } else if line.trim_start().starts_with("- Next human step:") {
            *line = format!("- Next human step: {confirmation}");
        }
    }
    render_lines(&lines, prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_spec::{extract_open_retry_handoff, RetryHandoffError};

    const DATE: &str = "2026-10-18";
    fn fixture_prompt() -> String {
        format!(
            "# Plan Prompt: Demo\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {t}\n\n## Test Results\n\n### [{t}]\n\nVerdict: FAIL\n\n## Review Results\n",
            t = tid(1)
        )
    }

    fn tid(n: u32) -> String {
        format!("T-{n:02}")
    }

    fn count(text: &str, needle: &str) -> usize {
        text.matches(needle).count()
    }

    fn semicolon_outside_code_span(line: &str) -> bool {
        let mut in_code = false;
        line.chars().any(|ch| match ch {
            '`' => {
                in_code = !in_code;
                false
            }
            ';' | '\u{FF1B}' => !in_code,
            _ => false,
        })
    }

    fn handoff_block_lines<'a>(text: &'a str, task: &str, origin: &str) -> Vec<&'a str> {
        let heading = retry_handoff_heading(task, origin);
        let lines: Vec<&str> = text.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.trim() == heading)
            .expect("retry handoff heading written");
        let end = lines[start + 1..]
            .iter()
            .position(|line| line.trim_start().starts_with("#### ") || line.starts_with("## "))
            .map_or(lines.len(), |offset| start + 1 + offset);
        lines[start..end].to_vec()
    }

    #[test]
    fn prompt_prose_semicolon_cleaner_replaces_only_outside_code_spans() {
        assert_eq!(
            clean_prompt_prose("a; b `c;d` e\u{FF1B} f"),
            "a. b `c;d` e. f"
        );
        assert_eq!(clean_prompt_prose("no marks"), "no marks");
    }

    #[test]
    fn prompt_prose_semicolon_open_and_append_write_no_prose_semicolon() {
        let task = format!("T-{:02}", 1);
        let first = write_retry_handoff(
            &fixture_prompt(),
            &task,
            "TEST",
            "lint; fmt `x;y`",
            DATE,
            "abc123",
        );
        let second = write_retry_handoff(
            &first,
            &task,
            "TEST",
            "second; attempt\u{FF1B} done",
            DATE,
            "def456",
        );

        let block = handoff_block_lines(&second, &task, "TEST");
        for line in &block {
            assert!(!semicolon_outside_code_span(line), "{line}");
        }
        assert!(block.iter().any(|line| line.contains(&format!(
            "  1. {DATE} — TEST verdict failed (lint. fmt `x;y`)."
        ))));
        assert!(block.iter().any(|line| line.contains(&format!(
            "  2. {DATE} — TEST verdict failed (second. attempt. done)."
        ))));
        assert!(block
            .iter()
            .any(|line| line.contains("     - Commit: def456")));

        let open = extract_open_retry_handoff(&second, &task).expect("one OPEN handoff");
        assert_eq!(open.origin_phase, "TEST");
        assert!(open
            .problem
            .contains("TEST verdict failed (second. attempt. done)."));
        assert_eq!(
            count(&second, &format!("#### Retry Handoff — {task} / TEST")),
            1
        );
    }

    #[test]
    fn prompt_prose_semicolon_resolve_writes_no_prose_semicolon() {
        let task = format!("T-{:02}", 1);
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &task,
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let resolved = resolve_retry_handoff(&opened, &task, "TEST", "pass; confirmed `a;b`");

        let block = handoff_block_lines(&resolved, &task, "TEST");
        for line in &block {
            assert!(!semicolon_outside_code_span(line), "{line}");
        }
        assert!(block.iter().any(|line| line.trim() == "- Status: RESOLVED"));
        assert!(block
            .iter()
            .any(|line| line.contains("- Next human step: pass. confirmed `a;b`")));
        assert!(extract_open_retry_handoff(&resolved, &task).is_err());
    }

    #[test]
    fn handoff_opens_status_notes_when_missing_and_points_at_test_results() {
        let text = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );

        let open = extract_open_retry_handoff(&text, &tid(1)).expect("one OPEN handoff");
        assert_eq!(open.origin_phase, "TEST");
        assert!(open
            .problem
            .contains("TEST verdict failed (test-verdict-failed)"));
        assert!(open
            .next_human_step
            .contains(&format!("`## Test Results` > `### [{}]`", tid(1))));
        assert!(open.next_human_step.contains("allowlist"));
        assert!(text.contains(&format!(
            "  - Test Results: `## Test Results` > `### [{}]`",
            tid(1)
        )));
        assert!(text.contains("  - Review Results: not-applicable"));
        assert!(text.contains("     - Commit: abc123"));
        assert_eq!(count(&text, "### Handoff Notes"), 1);
        let notes = text.find("### Handoff Notes").unwrap();
        let results = text.find("## Test Results").unwrap();
        assert!(notes < results, "handoff must sit under ## Status");
    }

    #[test]
    fn handoff_opens_under_existing_notes_and_drops_none_placeholder() {
        let prompt = &format!(
            "## Status\n\nWorkflow: IMPLEMENT\n\n### Handoff Notes\n\nNone.\n\n## Review Results\n\n### [{}]\n\nVerdict: REJECT\n",
            tid(1)
        );
        let text = write_retry_handoff(
            prompt,
            &tid(1),
            "AUDIT",
            "audit-verdict-failed",
            DATE,
            "def456",
        );

        assert!(!text.lines().any(|line| line.trim() == "None."));
        let open = extract_open_retry_handoff(&text, &tid(1)).expect("one OPEN handoff");
        assert_eq!(open.origin_phase, "AUDIT");
        assert!(open
            .next_human_step
            .contains(&format!("`## Review Results` > `### [{}]`", tid(1))));
        assert!(text.contains("  - Test Results: not-applicable"));
        assert!(text.contains(&format!(
            "  - Review Results: `## Review Results` > `### [{}]`",
            tid(1)
        )));
    }

    #[test]
    fn repeated_failure_of_same_origin_appends_attempt_without_new_block() {
        let first = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let second = write_retry_handoff(
            &first,
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "def456",
        );

        assert_eq!(
            count(&second, &format!("#### Retry Handoff — {} / TEST", tid(1))),
            1
        );
        assert!(second.contains("  1. 2026-10-18 — TEST verdict failed (test-verdict-failed)."));
        assert!(second.contains("  2. 2026-10-18 — TEST verdict failed (test-verdict-failed)."));
        assert!(second.contains("     - Commit: def456"));
        let open = extract_open_retry_handoff(&second, &tid(1)).expect("still one OPEN handoff");
        assert_eq!(open.origin_phase, "TEST");
        let next = second.find("- Next human step:").unwrap();
        let attempt_two = second.find("  2. 2026-10-18").unwrap();
        assert!(attempt_two < next, "attempt must precede Next human step");
    }

    #[test]
    fn passing_verdict_resolves_open_block_and_extraction_reports_not_found() {
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let resolved = resolve_retry_handoff(
            &opened,
            &tid(1),
            "TEST",
            "Cleared by a passing TEST verdict.",
        );

        assert_eq!(
            extract_open_retry_handoff(&resolved, &tid(1)),
            Err(RetryHandoffError::NotFound { task_id: tid(1) })
        );
        assert_eq!(count(&resolved, "- Status: RESOLVED"), 1);
        assert!(resolved.contains("- Next human step: Cleared by a passing TEST verdict."));
        assert_eq!(
            count(
                &resolved,
                &format!("#### Retry Handoff — {} / TEST", tid(1))
            ),
            1,
            "history is kept"
        );
    }

    #[test]
    fn resolve_leaves_other_origin_and_missing_block_unchanged() {
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        assert_eq!(
            resolve_retry_handoff(&opened, &tid(1), "AUDIT", "Cleared."),
            opened,
            "AUDIT resolve must not touch the TEST block"
        );
        assert_eq!(
            resolve_retry_handoff(&fixture_prompt(), &tid(1), "TEST", "Cleared."),
            fixture_prompt(),
            "resolve without a block is a no-op"
        );
    }

    #[test]
    fn failure_after_resolved_block_opens_a_fresh_open_block() {
        let opened = write_retry_handoff(
            &fixture_prompt(),
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );
        let resolved = resolve_retry_handoff(&opened, &tid(1), "TEST", "Cleared.");
        let reopened = write_retry_handoff(
            &resolved,
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "fed789",
        );

        assert_eq!(
            count(
                &reopened,
                &format!("#### Retry Handoff — {} / TEST", tid(1))
            ),
            2
        );
        assert_eq!(count(&reopened, "- Status: OPEN"), 1);
        assert_eq!(count(&reopened, "- Status: RESOLVED"), 1);
        assert!(extract_open_retry_handoff(&reopened, &tid(1)).is_ok());
    }

    #[test]
    fn crlf_prompt_keeps_crlf_line_endings() {
        let prompt = fixture_prompt().replace('\n', "\r\n");
        let text = write_retry_handoff(
            &prompt,
            &tid(1),
            "TEST",
            "test-verdict-failed",
            DATE,
            "abc123",
        );

        assert!(extract_open_retry_handoff(&text, &tid(1)).is_ok());
        assert!(
            !text.replace("\r\n", "").contains('\n'),
            "no bare LF may remain"
        );
    }
}
