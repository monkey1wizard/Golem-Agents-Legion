//! Readers of the task impact declarations and the Verification Map of an execution prompt.
//! They take the prompt text and return what it declares, and read nothing else.

use pipeline::receipt::{CheckOutcome, CheckState};
use serde_json::Value;

/// Lines outside any fenced code block, so an anchor mentioned inside a fence or
/// as an inline `code span` can no longer spoof-pass.
pub(crate) fn non_fenced_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push(line);
        }
    }
    out
}

fn has_duplicate_impact_keys(json: &str) -> bool {
    let bytes = json.as_bytes();
    let mut index = 1;
    let mut keys = std::collections::HashSet::new();
    loop {
        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index += 1;
        }
        if bytes.get(index) == Some(&b'}') {
            return false;
        }
        if bytes.get(index) != Some(&b'"') {
            return false;
        }
        let start = index;
        index += 1;
        let mut escaped = false;
        while let Some(byte) = bytes.get(index) {
            index += 1;
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                break;
            }
        }
        let Ok(key) = serde_json::from_str::<String>(&json[start..index]) else {
            return false;
        };
        if !keys.insert(key) {
            return true;
        }
        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index += 1;
        }
        if bytes.get(index) != Some(&b':') {
            return false;
        }
        index += 1;
        let mut depth = 0usize;
        let mut in_string = false;
        escaped = false;
        while let Some(byte) = bytes.get(index) {
            if in_string {
                if escaped {
                    escaped = false;
                } else if *byte == b'\\' {
                    escaped = true;
                } else if *byte == b'"' {
                    in_string = false;
                }
            } else {
                match *byte {
                    b'"' => in_string = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' if depth > 0 => depth -= 1,
                    b',' if depth == 0 => break,
                    b'}' if depth == 0 => return false,
                    _ => {}
                }
            }
            index += 1;
        }
        if bytes.get(index) != Some(&b',') {
            return false;
        }
        index += 1;
    }
}

pub(crate) struct VerificationDeclarations<'a> {
    pub(crate) tasks: Vec<(String, Vec<&'a str>)>,
    pub(crate) map_rows: Vec<Vec<String>>,
}

/// Split one Verification Map row in a single left-to-right pass.
/// A pipe is escaped when an odd number of consecutive backslashes precedes it.
/// Cells keep their internal bytes and lose only outer whitespace.
fn split_map_row(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let mut cells = Vec::new();
    let mut start = 0;
    let mut backslashes = 0usize;
    for (index, ch) in row.char_indices() {
        match ch {
            '\\' => backslashes += 1,
            '|' => {
                if backslashes % 2 == 0 {
                    cells.push(row[start..index].trim().to_string());
                    start = index + 1;
                }
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
    }
    let last = row[start..].trim();
    if !last.is_empty() {
        cells.push(last.to_string());
    }
    cells
}

pub(crate) fn verification_declarations(prompt_text: &str) -> VerificationDeclarations<'_> {
    let lines = non_fenced_lines(prompt_text);
    let mut tasks = Vec::<(String, Vec<&str>)>::new();
    let mut current: Option<usize> = None;
    let mut in_tasks = false;
    let mut in_map = false;
    let mut map_rows = Vec::<Vec<String>>::new();
    for line in &lines {
        let trimmed = line.trim();
        if trimmed == "## Tasks" {
            in_tasks = true;
            in_map = false;
            continue;
        }
        if trimmed == "## Verification Map" {
            in_tasks = false;
            in_map = true;
            continue;
        }
        if trimmed.starts_with("## ") {
            in_tasks = false;
            in_map = false;
            current = None;
        }
        if in_tasks {
            if let Some(task) = pipeline::task_spec::parse_plan_task_bullet(line) {
                tasks.push((task.id.to_string(), Vec::new()));
                current = Some(tasks.len() - 1);
            } else if let Some(index) = current {
                tasks[index].1.push(line);
            }
        } else if in_map && trimmed.starts_with('|') {
            let cells = split_map_row(trimmed);
            if !cells.iter().all(|cell| {
                cell.chars()
                    .all(|ch| ch == '-' || ch == ':' || ch.is_whitespace())
            }) {
                map_rows.push(cells);
            }
        }
    }

    VerificationDeclarations { tasks, map_rows }
}

pub(crate) fn required_verification_layers(detail: &[&str]) -> Option<Vec<&'static str>> {
    let impacts: Vec<_> = detail
        .iter()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("- **Verification Impact**:")
                .map(str::trim)
        })
        .collect();
    if impacts.len() != 1 {
        return None;
    }
    let json = impacts[0].trim_matches('`').trim();
    let value: Value = serde_json::from_str(json).ok()?;
    let object = value.as_object()?;
    let fields = [
        ("contract_docs", "contract-doc"),
        ("code_logic", "unit"),
        ("cli_surface", "cli"),
        ("cross_boundary", "integration"),
    ];
    if has_duplicate_impact_keys(json)
        || object.len() != fields.len()
        || !fields
            .iter()
            .all(|(key, _)| object.get(*key).is_some_and(Value::is_boolean))
    {
        return None;
    }
    let required: Vec<_> = fields
        .iter()
        .filter_map(|(key, layer)| (object[*key] == Value::Bool(true)).then_some(*layer))
        .collect();
    (!required.is_empty()).then_some(required)
}

/// Validate task impact declarations and static Verification Map coverage.
/// Proof commands are treated as opaque text and are never executed here.
pub(crate) fn verification_map_checks(prompt_text: &str) -> Vec<CheckOutcome> {
    let VerificationDeclarations { tasks, map_rows } = verification_declarations(prompt_text);
    let mut outcomes = Vec::new();
    if tasks.is_empty() {
        return vec![anchor_outcome(
            "verification-map",
            false,
            "no task was found in the `## Tasks` section",
        )];
    }
    let headers = [
        "Task",
        "Layer",
        "Proof Command",
        "Expected",
        "Producer",
        "Evidence",
    ];
    let table_valid = map_rows
        .first()
        .is_some_and(|row| row.iter().map(String::as_str).eq(headers));
    let rows = if table_valid { &map_rows[1..] } else { &[] };
    let mut seen = std::collections::HashSet::new();
    let mut malformed = !table_valid;
    let task_ids: std::collections::HashSet<_> = tasks.iter().map(|(id, _)| id.as_str()).collect();
    let mut coverage = std::collections::HashMap::<(String, String), usize>::new();
    for row in rows {
        if row.len() != 6 || row.iter().any(String::is_empty) || row[2].trim().is_empty() {
            malformed = true;
            continue;
        }
        if !task_ids.contains(row[0].as_str()) || !VERIFICATION_LAYERS.contains(&row[1].as_str()) {
            malformed = true;
            continue;
        }
        if !seen.insert((row[0].clone(), row[1].clone())) {
            malformed = true;
        }
        *coverage
            .entry((row[0].clone(), row[1].clone()))
            .or_default() += 1;
    }
    for (task_id, detail) in tasks {
        let required = required_verification_layers(&detail);
        let valid_impact = required.is_some();
        let required = required.unwrap_or_default();
        let covered = valid_impact
            && required.iter().all(|layer| {
                coverage
                    .get(&(task_id.clone(), (*layer).to_string()))
                    .copied()
                    == Some(1)
            });
        outcomes.push(anchor_outcome(
            &format!("verification-impact-{task_id}"),
            valid_impact,
            if valid_impact {
                "one valid Verification Impact object is present"
            } else {
                "requires exactly one JSON object with four Boolean flags and at least one true"
            },
        ));
        outcomes.push(anchor_outcome(
            &format!("verification-map-{task_id}"),
            covered && !malformed,
            if covered && !malformed {
                "all required layers have one valid map row"
            } else {
                "Verification Map is malformed, duplicated, or missing required task/layer coverage"
            },
        ));
    }
    outcomes
}

pub(crate) const VERIFICATION_LAYERS: [&str; 4] = ["contract-doc", "unit", "cli", "integration"];

pub(crate) fn anchor_outcome(name: &str, passed: bool, summary: &str) -> CheckOutcome {
    CheckOutcome {
        name: name.to_string(),
        command: None,
        state: if passed {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: summary.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_map_split_counts_preceding_backslashes() {
        for count in 0..=4usize {
            let slashes = "\\".repeat(count);
            let row = format!("| a{slashes}| b |");
            let cells = split_map_row(&row);
            if count % 2 == 0 {
                assert_eq!(
                    cells,
                    vec![format!("a{slashes}"), "b".to_string()],
                    "{count}"
                );
            } else {
                assert_eq!(cells, vec![format!("a{slashes}| b")], "{count}");
            }
        }
    }

    #[test]
    fn verification_map_split_handles_trailing_escape_and_borders() {
        assert_eq!(split_map_row(r"| a | b \|"), vec!["a", r"b \|"]);
        assert_eq!(split_map_row(r"| a | b \\|"), vec!["a", r"b \\"]);
        assert_eq!(split_map_row(r"| a | b \\\|"), vec!["a", r"b \\\|"]);
        assert_eq!(split_map_row("| a | b"), vec!["a", "b"]);
        assert_eq!(split_map_row("  | a | b |  "), vec!["a", "b"]);
        assert_eq!(split_map_row("| a ||"), vec!["a", ""]);
        assert_eq!(split_map_row("|"), Vec::<String>::new());
    }

    #[test]
    fn verification_map_split_handles_unicode_next_to_pipes() {
        assert_eq!(
            split_map_row("| 日|本 | 🦀|é |"),
            vec!["日", "本", "🦀", "é"]
        );
        assert_eq!(
            split_map_row(r"| 日\|本 | x\ü | 🦀\\|ü |"),
            vec![r"日\|本", r"x\ü", r"🦀\\", "ü"]
        );
    }

    #[test]
    fn verification_map_split_keeps_internal_bytes() {
        let cell = "  a  b\tc \\n \\u007c \\\\ \\x  ";
        let row = format!("|{cell}| next |");
        assert_eq!(
            split_map_row(&row),
            vec![cell.trim().to_string(), "next".to_string()]
        );
    }
}
