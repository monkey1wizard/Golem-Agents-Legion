//! The `Current Task` cursor of the `## Status` section of an execution prompt. This module
//! reads text only.

/// The parsed value of the `## Status` `Current Task:` cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrentTaskValue {
    /// No `Current Task:` line was found.
    Missing,
    /// The cursor is explicitly cleared with an empty value or em dash.
    Cleared,
    /// The cursor names an active task.
    Active(String),
}

/// Parse the `Current Task:` cursor using the canonical convergence grammar.
pub fn current_task_value(prompt_text: &str) -> CurrentTaskValue {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_task_value_distinguishes_missing_cleared_and_active_cursor() {
        let task = format!("{}-{:02}", "T", 3);
        assert_eq!(
            current_task_value("## Status\n\nWorkflow: IMPLEMENT\n"),
            CurrentTaskValue::Missing
        );
        assert_eq!(
            current_task_value("## Status\n\nCurrent Task: —\n"),
            CurrentTaskValue::Cleared
        );
        assert_eq!(
            current_task_value(&format!("## Status\n\nCurrent Task: {task}\n")),
            CurrentTaskValue::Active(task)
        );
    }

    #[test]
    fn the_cursor_reads_as_missing_cleared_or_active() {
        assert_eq!(
            current_task_value("## Status\n\nWorkflow: IMPLEMENT\n"),
            CurrentTaskValue::Missing
        );
        for cleared in ["Current Task:", "  Current Task: —  "] {
            assert_eq!(current_task_value(cleared), CurrentTaskValue::Cleared);
        }
        assert_eq!(
            current_task_value("## Status\n\nCurrent Task: TASK-A\n"),
            CurrentTaskValue::Active("TASK-A".into())
        );
    }
}
