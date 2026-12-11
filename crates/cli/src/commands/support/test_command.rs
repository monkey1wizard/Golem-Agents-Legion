//! The classification of a recorded command line as a test run.

/// True for a `cargo test` or `rtk cargo test` command line.
pub(crate) fn is_test_command(command: &str) -> bool {
    let mut words = command.split_whitespace();
    let mut first = words.next();
    if first == Some("rtk") {
        first = words.next();
    }
    first == Some("cargo") && words.next() == Some("test")
}
