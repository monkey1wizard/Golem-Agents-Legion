//! The receipt that a full gate writes before its first step. A gate that is stopped from the
//! outside cannot write its result, so this receipt is what remains of it. The receipt of the
//! result replaces it when the gate ends.

use super::*;

/// Check id of the row that a stopped gate leaves in its receipt.
pub(crate) const FINALIZE_GATE_RUN_CHECK: &str = "gate-run";

/// The row of a gate that started and has no result yet. It blocks, because a gate without a
/// result must never read as a pass.
pub(crate) fn finalize_gate_receipt_started_row(started: &str, process: u32) -> CheckOutcome {
    CheckOutcome {
        name: FINALIZE_GATE_RUN_CHECK.to_string(),
        command: None,
        state: CheckState::NotRun,
        summary: format!(
            "BLOCKER finalize-gate-interrupted: the gate started at {started} as process {process} and wrote no result, so it was stopped before it ended; next=run gal finalize-check again. A round whose tests were stopped is not counted"
        ),
    }
}

/// Writes `body` as the receipt of a gate that has no result yet. An earlier receipt at the same
/// path is replaced, because it must not stand for this gate.
pub(crate) fn finalize_gate_receipt_started_write(
    receipt: &Path,
    body: &str,
) -> std::io::Result<()> {
    if let Some(parent) = receipt.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(receipt, body)
}

/// Removes the receipt of the started gate before the working tree check when git would list it
/// as an untracked file. The check must judge the tree as it was before the gate wrote into it.
/// A receipt that git ignores, or one outside the repository, stays in place.
pub(crate) fn finalize_gate_receipt_started_withdraw(repo_root: &Path, receipt: &Path) {
    let listed = std::process::Command::new("git")
        .current_dir(repo_root)
        .args(["check-ignore", "-q", "--"])
        .arg(receipt)
        .status()
        .is_ok_and(|status| status.code() == Some(1));
    if listed {
        let _ = std::fs::remove_file(receipt);
    }
}
