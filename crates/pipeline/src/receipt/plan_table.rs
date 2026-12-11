//! Readers of the plan surfaces a gate compares: the cells of a markdown table row and the task
//! checkboxes of the `## Tasks` section.

use std::collections::BTreeSet;

/// Ordered blocking task ids projected from the real `## Tasks` section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskCheckboxProjection {
    pub checked: Vec<String>,
    pub unchecked: Vec<String>,
}

/// Parse the blocking task checkbox surface without interpreting prose or
/// checkboxes in other sections. Malformed task lines are ignored.
pub fn task_checkbox_projection(plan_text: &str) -> TaskCheckboxProjection {
    let lines: Vec<&str> = plan_text.lines().collect();
    let Some(start) = lines.iter().position(|line| line.trim() == "## Tasks") else {
        return TaskCheckboxProjection::default();
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("## "))
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());

    let mut projection = TaskCheckboxProjection::default();
    let mut fence: Option<(char, usize)> = None;
    for line in &lines[start + 1..end] {
        let trimmed = line.trim_start();
        if let Some(ch) = trimmed.chars().next().filter(|ch| *ch == '`' || *ch == '~') {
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
        if fence.is_some() {
            continue;
        }
        let Some(task) = crate::task_spec::parse_plan_task_bullet(line) else {
            continue;
        };
        if task.checked {
            projection.checked.push(task.id.to_string());
        } else {
            projection.unchecked.push(task.id.to_string());
        }
    }
    projection
}

/// Split a markdown table row into trimmed cell strings, dropping the empty
/// leading/trailing cells produced by the outer `|` delimiters.
pub fn split_md_row(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    row.split('|').map(|c| c.trim().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Compose plan-task IDs at runtime — never hardcode `T-NN` literals in source
    // (naming-gate provenance rule: plan-task IDs belong only in .dev).
    fn tid(n: u32) -> String {
        format!("T-{n:02}")
    }

    #[test]
    fn task_checkbox_projection_preserves_checked_ids_and_orders_unchecked_ids() {
        let txt = format!(
            "## Notes\n- [x] {} — out of section\n\n## Tasks\n\n- [x] {} — done\n- [ ] {} — next\n- [x] malformed\n- [ ] **{}** — later\n- [ ] T-nope — malformed\n\n## Test Plan\n- [ ] {} — out of section\n",
            tid(9),
            tid(1),
            tid(2),
            tid(3),
            tid(8),
        );
        assert_eq!(
            task_checkbox_projection(&txt),
            TaskCheckboxProjection {
                checked: vec![tid(1)],
                unchecked: vec![tid(2), tid(3)],
            }
        );
    }

    #[test]
    fn task_checkbox_projection_requires_tasks_section() {
        let txt = format!("- [x] {} — prose\n- [ ] {} — prose\n", tid(1), tid(2));
        assert_eq!(
            task_checkbox_projection(&txt),
            TaskCheckboxProjection::default()
        );
    }
}

/// Set of `T-NN` ids that are checked (`[x]`) in the Tasks section.
pub fn checked_task_ids(plan_text: &str) -> BTreeSet<String> {
    task_checkbox_projection(plan_text)
        .checked
        .into_iter()
        .collect()
}
