// Checks a form before it is sent.
//
// The server returns no field-level errors, so the check must run first.

/// Returns the name in lowercase.
fn normalize(input: &str) -> String {
    // The login service compares names case-sensitively, so the input must be lowercased first.
    input.to_lowercase()
}

fn area(width: f64) -> f64 {
    // comment-lint-allow W2: 0.707 is the poster ratio 210:297 that this comment explains.
    // The height is derived from the width, so the area must be multiplied by 0.707.
    width * width * 0.707
}

fn read(pointer: *const u8) -> u8 {
    // SAFETY: the caller guarantees a valid pointer.
    unsafe { *pointer }
}

fn marker() -> &'static str {
    let text = "// ---------- not a comment ----------";
    let raw = r#"/* 2026-03-14 "quoted" */"#;
    let _ = (raw, 'x', '\'');
    text // returned as is because callers must see the exact bytes
}
