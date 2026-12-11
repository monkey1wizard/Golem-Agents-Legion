//! The write-back of one phase receipt into the prompt, checked against the audit scope and
//! the task evidence that converge-check reads.

use std::path::Path;

/// The receipt format of this binary. Format 2 adds the AUDIT verdict tables.
pub(in crate::commands) const AUDIT_RECEIPT_FORMAT: u32 = 2;

/// Starts the error of an AUDIT receipt whose attempt was opened before the verdict tables.
pub(in crate::commands) const AUDIT_FORMAT_STALE: &str =
    "AUDIT receipt format predates the verdict tables";

/// Renders one phase write-back. A TEST receipt that reports PASS for a task without engine
/// evidence is a self-reported result, so it is placed as NotRun with the query reason. An AUDIT
/// receipt is checked against its fixed lists when `receipt_format` is at least
/// `AUDIT_RECEIPT_FORMAT`. An attempt that was opened with an older format, or with none, is not
/// placed, and its error starts with `AUDIT_FORMAT_STALE` so that no format repair starts.
pub(in crate::commands) fn testback_render_writeback(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt: &[u8],
    phase: &str,
    task: &str,
    receipt_format: Option<u32>,
) -> Result<Vec<u8>, String> {
    let render = pipeline::task_spec::render_phase_writeback(prompt_bytes, receipt, phase, task);
    let mut rendered = render.map_err(|e| e.to_string())?;
    let text = std::str::from_utf8(receipt).map_err(|e| e.to_string())?;
    // Only a receipt that is placed now is checked, so a receipt that an earlier version placed
    // stays valid when it is read again.
    if phase.eq_ignore_ascii_case("audit") {
        if receipt_format.is_none_or(|format| format < AUDIT_RECEIPT_FORMAT) {
            return Err(format!(
                "{AUDIT_FORMAT_STALE}: this attempt was opened with receipt format {}, and the current format is {AUDIT_RECEIPT_FORMAT}. The receipt is not placed and no format repair starts. Abandon the attempt and open a new AUDIT attempt",
                receipt_format.map_or("none".to_owned(), |format| format.to_string())
            ));
        }
        let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
        let scope = crate::commands::converge_check::audit_scope_for(root, prompt)?;
        pipeline::task_spec::check_audit_scope(text, &scope).map_err(|e| e.to_string())?;
    }
    if !phase.eq_ignore_ascii_case("test") || pipeline::task_spec::test_verdict(text).is_err() {
        return Ok(rendered);
    }
    let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
    let Err(reason) =
        crate::commands::converge_check::consumer_task_evidence(root, source, prompt, task)
    else {
        return Ok(rendered);
    };
    let mut downgraded = String::new();
    for line in text.split_inclusive('\n') {
        if pipeline::task_spec::receipt_field(line.trim_end(), "Verdict").is_none() {
            downgraded.push_str(line);
            continue;
        }
        let body = line.trim_end_matches(['\r', '\n']);
        let end = match &line[body.len()..] {
            "" => "\n",
            end => end,
        };
        downgraded.push_str(&format!("Verdict: NotRun{end}NotRun Reason: {reason}{end}"));
    }
    let start = rendered
        .windows(receipt.len())
        .rposition(|window| window == receipt)
        .ok_or("TEST write-back does not hold the receipt")?;
    rendered.splice(start..start + receipt.len(), downgraded.into_bytes());
    eprintln!(
        "gal pipeline: task {task}: {}",
        crate::commands::converge_check::consumer_not_run_summary(&reason)
    );
    Ok(rendered)
}
