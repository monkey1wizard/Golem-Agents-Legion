//! Progress lines of the finalize gate. They go to stderr, because stdout and the receipt keep
//! their format for the callers that parse them.

use std::time::{Duration, Instant};

/// Prefix of each progress line of the gate.
pub(crate) const FINALIZE_PROGRESS_PREFIX: &str = "FINALIZE_PROGRESS:";

/// Prefix of the line that names a failed unit while the tests still run.
pub(crate) const FINALIZE_UNIT_FAIL_PREFIX: &str = "FINALIZE_UNIT_FAIL:";

/// The line that says a gate step started.
pub(crate) fn finalize_gate_progress_start_line(name: &str) -> String {
    format!("{FINALIZE_PROGRESS_PREFIX} step={name} start")
}

/// The line that says a gate step ended and how long it took.
pub(crate) fn finalize_gate_progress_end_line(name: &str, elapsed: Duration) -> String {
    format!(
        "{FINALIZE_PROGRESS_PREFIX} step={name} elapsed_ms={}",
        elapsed.as_millis()
    )
}

/// Runs one named gate step. A line on stderr names the step before it starts, so a reader of a
/// long gate knows which step is running. A second line gives the duration after it ends.
pub(crate) fn finalize_gate_progress_step<T>(name: &str, work: impl FnOnce() -> T) -> T {
    eprintln!("{}", finalize_gate_progress_start_line(name));
    let started = Instant::now();
    let output = work();
    eprintln!(
        "{}",
        finalize_gate_progress_end_line(name, started.elapsed())
    );
    output
}

/// The gate line for one line of the test engine, when the engine line carries progress. The
/// progress line of the engine becomes `<done>/<total>`, and its failed unit line keeps the unit
/// id and the kind. Any other engine line gives no gate line.
pub(crate) fn finalize_gate_progress_engine_line(line: &str) -> Option<String> {
    if let Some(rest) = line.strip_prefix("TEST_RUN_PROGRESS: ") {
        let mut fields = rest.split_whitespace();
        let done = fields.next()?.strip_prefix("done=")?;
        let total = fields.next()?.strip_prefix("total=")?;
        return Some(format!("{FINALIZE_PROGRESS_PREFIX} tests {done}/{total}"));
    }
    let rest = line.strip_prefix("TEST_RUN_UNIT_FAIL: ")?;
    Some(format!("{FINALIZE_UNIT_FAIL_PREFIX} {rest}"))
}

/// Prints one engine line on stderr, followed by its gate line when it has one.
pub(crate) fn finalize_gate_progress_emit(line: &str) {
    eprintln!("{line}");
    if let Some(gate) = finalize_gate_progress_engine_line(line) {
        eprintln!("{gate}");
    }
}
