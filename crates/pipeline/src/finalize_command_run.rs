//! The result of one non-test command that the finalize gate runs, and the bounded receipt summary
//! of it. The process itself runs in the caller.

use std::time::Duration;

pub const MAX_AUTHORITATIVE_STREAM_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedCommandStream {
    text: String,
    original_bytes: usize,
    truncated: bool,
}

/// Capture one command stream without allowing command output to make the receipt
/// unbounded. The byte count is taken before truncation and UTF-8 conversion.
pub fn capture_command_stream(bytes: &[u8]) -> BoundedCommandStream {
    let original_bytes = bytes.len();
    let truncated = original_bytes > MAX_AUTHORITATIVE_STREAM_BYTES;
    let limit = original_bytes.min(MAX_AUTHORITATIVE_STREAM_BYTES);
    let mut end = limit;
    while end > 0 && std::str::from_utf8(&bytes[..end]).is_err() {
        end -= 1;
    }
    let text = String::from_utf8_lossy(&bytes[..end])
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('"', "\\\"")
        .replace('\r', "\\r")
        .replace('\n', "\\n");
    BoundedCommandStream {
        text,
        original_bytes,
        truncated,
    }
}

pub fn format_command_stream(label: &str, stream: &BoundedCommandStream) -> String {
    format!(
        "{label}_bytes={}; {label}_truncated={}; {label}=\"{}\"",
        stream.original_bytes, stream.truncated, stream.text
    )
}

/// One non-test command run with its full output.
#[derive(Debug, Clone)]
pub struct CommandRun {
    pub command: String,
    pub passed: bool,
    /// The exit status, or why the command never started.
    pub status: Result<String, String>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub elapsed_ms: u64,
    /// `None` for a compile command, which has no time limit.
    pub deadline: Option<Duration>,
    pub timed_out: bool,
}

/// Time limit of a non-test command that does not compile.
pub const NON_TEST_COMMAND_LIMIT: Duration = Duration::from_secs(300);

/// `cargo clippy`, `cargo build` and `cargo check`, with or without the `rtk` prefix.
pub fn is_compile_command(command: &str) -> bool {
    let mut words = command.split_whitespace().peekable();
    words.next_if_eq(&"rtk");
    words.next() == Some("cargo") && matches!(words.next(), Some("clippy" | "build" | "check"))
}

pub fn command_deadline(command: &str) -> Option<Duration> {
    (!is_compile_command(command)).then_some(NON_TEST_COMMAND_LIMIT)
}

/// The bounded receipt summary of one command run.
pub fn command_run_summary(run: &CommandRun) -> String {
    let status = match (&run.status, run.deadline) {
        (_, Some(deadline)) if run.timed_out => format!(
            "timeout: the command exceeded its deadline of {} seconds and its process tree \
             was killed",
            deadline.as_secs()
        ),
        (Ok(status), Some(_)) => format!("exit_status={status}"),
        (Ok(status), None) => format!("exit_status={status}; duration_ms={}", run.elapsed_ms),
        (Err(error), _) => format!("spawn_error={error}"),
    };
    format!(
        "{status}; {}; {}",
        format_command_stream("stdout", &capture_command_stream(&run.stdout)),
        format_command_stream("stderr", &capture_command_stream(&run.stderr))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_commands_have_no_deadline_and_others_have_the_limit() {
        for command in [
            "cargo clippy --workspace",
            "rtk cargo build",
            "cargo check -p x",
        ] {
            assert!(is_compile_command(command), "{command}");
            assert_eq!(command_deadline(command), None, "{command}");
        }
        for command in ["cargo fmt --check", "node tools/check.mjs"] {
            assert!(!is_compile_command(command), "{command}");
            assert_eq!(command_deadline(command), Some(NON_TEST_COMMAND_LIMIT));
        }
    }

    #[test]
    fn a_stream_is_bounded_and_escaped_in_the_summary() {
        let long = vec![b'a'; MAX_AUTHORITATIVE_STREAM_BYTES + 10];
        let text = format_command_stream("stdout", &capture_command_stream(&long));
        assert!(
            text.contains(&format!("stdout_bytes={}", long.len())),
            "{text}"
        );
        assert!(text.contains("stdout_truncated=true"), "{text}");
        let escaped = format_command_stream("stderr", &capture_command_stream(b"a|b\n"));
        assert!(escaped.contains("stderr=\"a\\|b\\n\""), "{escaped}");
    }
}
