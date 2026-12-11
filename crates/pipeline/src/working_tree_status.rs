//! The reading of `git status --porcelain=v1` and how a finalize receipt words it.

use crate::receipt::{CheckOutcome, CheckState};

/// check(g): prove that the repository is clean using Git's machine-readable
/// status format. Any inability to obtain or decode the authoritative output
/// fails closed. Both finalize modes call this as their terminal evaluator.
/// Outcome of reading `git status --porcelain=v1 --untracked-files=all`.
/// Shared so the fail-closed ladder exists once. Callers format their own
/// summary, because the finalize and preflight receipts word theirs
/// differently and those strings are contract-visible.
pub enum WorkingTreeStatus {
    SpawnError(String),
    Undecodable {
        status: String,
        error: String,
    },
    Read {
        success: bool,
        status: String,
        dirty_entries: usize,
        output_bytes: usize,
    },
}

/// Formats the shared status reading into this receipt's row. The reading and
/// its fail-closed ladder live in `read_working_tree_status`; only the wording
/// is local, because the receipt text is contract-visible.
pub fn evaluate_working_tree_status(status: WorkingTreeStatus, command: String) -> CheckOutcome {
    let name = "working-tree-clean".to_string();
    match status {
        WorkingTreeStatus::SpawnError(error) => CheckOutcome {
            name,
            command: Some(command),
            state: CheckState::Fail,
            summary: format!("spawn_error={error}; dirty_entries=unknown"),
        },
        WorkingTreeStatus::Undecodable { status, error } => CheckOutcome {
            name,
            command: Some(command),
            state: CheckState::Fail,
            summary: format!(
                "exit_status={status}; undecodable_stdout={error}; dirty_entries=unknown"
            ),
        },
        WorkingTreeStatus::Read {
            success,
            status,
            dirty_entries,
            output_bytes,
        } => CheckOutcome {
            name,
            command: Some(command),
            state: if success && dirty_entries == 0 {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
            summary: format!(
                "exit_status={status}; dirty_entries={dirty_entries}; status_output_bytes={output_bytes}"
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_tree_status_with_undecodable_stdout_fails_closed() {
        let result = evaluate_working_tree_status(
            WorkingTreeStatus::Undecodable {
                status: "0".to_string(),
                error: "invalid utf-8 sequence".to_string(),
            },
            "git status --porcelain=v1 --untracked-files=all".to_string(),
        );

        assert_eq!(result.state, CheckState::Fail);
        assert!(result.summary.contains("undecodable_stdout="));
        assert!(result.summary.contains("dirty_entries=unknown"));
    }
}
