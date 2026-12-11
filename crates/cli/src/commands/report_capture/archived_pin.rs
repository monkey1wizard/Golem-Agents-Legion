use super::*;
use crate::commands::run_state::preflight_pin::{bound_pinned_runs, read_preflight_pin};
use pipeline::preflight_pin::{parse_pin_text, PinError, PreflightPin};
use pipeline::support::receipt_path::resolve_receipt_path;

/// Preflight pin of an ended run whose live receipt was removed by archive cleanup. Only a
/// verified success handoff and its ZIP can answer, as for `read_verification_pin`. Callers
/// use it only for the finalize review of that run, never for a path that drives a task.
pub(in crate::commands) fn read_archived_preflight_pin(
    workdir: &Path,
    prompt_path: &Path,
) -> Result<PreflightPin, String> {
    let absent = "preflight pin is absent beside an existing run binding";
    let relative = resolve_receipt_path(Some(prompt_path), None, "preflight.receipt.md")
        .map_err(|error| format!("{absent}, and the archived preflight pin path: {error}"))?;
    let receipt = if relative.is_absolute() {
        relative
    } else {
        workdir.join(relative)
    };
    let bytes = read_scope_file(&receipt)
        .map_err(|error| {
            format!("{absent}, and the archived preflight pin is unreadable: {error}")
        })?
        .ok_or_else(|| {
            format!("{absent}, and no verified archive holds the archived preflight pin")
        })?;
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse_pin_text(text).ok())
        .ok_or_else(|| format!("{absent}, and the archived preflight pin is malformed"))
}

/// Pin that selects the finalize review route. A live pin wins. Without one, the pin of the
/// ended run comes only from its verified archive, and only when an existing run binding
/// names that pinned run. `required_scope` repeats the binding check before any launch.
pub(in crate::commands) fn finalize_review_pin(
    workdir: &Path,
    prompt_path: &Path,
) -> Option<PreflightPin> {
    match read_preflight_pin(workdir, prompt_path) {
        Ok(pin) => Some(pin),
        Err(PinError::Missing) => {
            let pin = read_archived_preflight_pin(workdir, prompt_path).ok()?;
            bound_pinned_runs(workdir, prompt_path)
                .ok()?
                .contains(&pin.run_id)
                .then_some(pin)
        }
        Err(PinError::Unparseable) => None,
    }
}

/// The pin for a read that only verifies a run. A removed receipt is answered only by a verified
/// success handoff. A path that drives, writes or opens a run uses `read_pin`.
pub(crate) fn read_verification_pin(prompt: &Path) -> Result<PreflightPin, PinError> {
    let path = resolve_receipt_path(Some(prompt), None, "preflight.receipt.md")
        .map_err(|_| PinError::Unparseable)?;
    let bytes = read_scope_file(&path)
        .map_err(|_| PinError::Unparseable)?
        .ok_or(PinError::Missing)?;
    parse_pin_text(std::str::from_utf8(&bytes).map_err(|_| PinError::Unparseable)?)
}
