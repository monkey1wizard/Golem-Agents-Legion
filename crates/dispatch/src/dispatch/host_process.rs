//! The process of the host session that started the current command.
//!
//! A command such as `gal usage begin` ends at once, but the operation that it opens lasts until
//! a later command closes it. The owner of such an operation is the host process above the
//! command, because that process lives as long as the session does.

use std::collections::HashSet;

/// The longest ancestor chain that is followed, so a malformed process table cannot loop.
const ANCESTOR_LIMIT: usize = 64;

/// The nearest ancestor of the current process whose image is named after `host`.
///
/// `None` means that no ancestor carries that name, for example when the host runs inside a
/// generic interpreter. The caller then records no owner, because a wrong owner that ends early
/// would mark a live operation as interrupted.
pub fn host_ancestor_pid(host: &str) -> Option<u32> {
    if host.is_empty() {
        return None;
    }
    let lookup = process_lookup();
    nearest_host_ancestor(std::process::id(), host, &|pid| lookup(pid))
}

/// Walks from the parent of `start` upward and returns the first process whose image name,
/// without directory and extension, equals `host` in any letter case.
fn nearest_host_ancestor(
    start: u32,
    host: &str,
    lookup: &dyn Fn(u32) -> Option<(u32, String)>,
) -> Option<u32> {
    let mut seen = HashSet::from([start]);
    let mut current = lookup(start)?.0;
    for _ in 0..ANCESTOR_LIMIT {
        if current == 0 || !seen.insert(current) {
            return None;
        }
        let (parent, image) = lookup(current)?;
        if image_stem(&image).eq_ignore_ascii_case(host) {
            return Some(current);
        }
        current = parent;
    }
    None
}

fn image_stem(image: &str) -> &str {
    let name = image.rsplit(['/', '\\']).next().unwrap_or(image);
    match name.rsplit_once('.') {
        Some((stem, extension)) if extension.eq_ignore_ascii_case("exe") => stem,
        _ => name,
    }
}

/// Returns a function that gives the parent and the image name of one process.
#[cfg(target_os = "windows")]
fn process_lookup() -> impl Fn(u32) -> Option<(u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut table = std::collections::HashMap::new();
    // SAFETY: the snapshot handle is checked before use and closed once. `entry` is a plain
    // structure whose size field is set as the API requires.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot != INVALID_HANDLE_VALUE {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let length = entry
                    .szExeFile
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(entry.szExeFile.len());
                table.insert(
                    entry.th32ProcessID,
                    (
                        entry.th32ParentProcessID,
                        String::from_utf16_lossy(&entry.szExeFile[..length]),
                    ),
                );
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
    }
    move |pid| table.get(&pid).cloned()
}

/// Returns a function that gives the parent and the image name of one process.
#[cfg(target_os = "linux")]
fn process_lookup() -> impl Fn(u32) -> Option<(u32, String)> {
    |pid| {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name is in parentheses and may itself hold spaces or parentheses.
        let (head, tail) = stat.rsplit_once(')')?;
        let image = head.split_once('(')?.1.to_owned();
        let parent = tail.split_whitespace().nth(1)?.parse().ok()?;
        Some((parent, image))
    }
}

/// Returns a function that gives the parent and the image name of one process.
#[cfg(all(unix, not(target_os = "linux")))]
fn process_lookup() -> impl Fn(u32) -> Option<(u32, String)> {
    |pid| {
        let output = std::process::Command::new("ps")
            .args(["-o", "ppid=,comm=", "-p", &pid.to_string()])
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let text = String::from_utf8_lossy(&output.stdout);
        let (parent, image) = text.trim().split_once(char::is_whitespace)?;
        Some((parent.trim().parse().ok()?, image.trim().to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table<'a>(rows: &'a [(u32, u32, &'a str)]) -> impl Fn(u32) -> Option<(u32, String)> + 'a {
        move |pid| {
            rows.iter()
                .find(|row| row.0 == pid)
                .map(|row| (row.1, row.2.to_owned()))
        }
    }

    #[test]
    fn host_ancestor_is_the_nearest_process_named_after_the_host() {
        let rows = [
            (50, 40, "gal.exe"),
            (40, 30, "bash.exe"),
            (30, 20, "C:\\Tools\\Claude.EXE"),
            (20, 10, "claude.exe"),
            (10, 0, "explorer.exe"),
        ];
        assert_eq!(nearest_host_ancestor(50, "claude", &table(&rows)), Some(30));
        assert_eq!(nearest_host_ancestor(50, "codex", &table(&rows)), None);
    }

    #[test]
    fn host_ancestor_ignores_the_command_itself_and_stops_on_a_cycle() {
        let own = [(5, 4, "claude"), (4, 0, "sh")];
        assert_eq!(nearest_host_ancestor(5, "claude", &table(&own)), None);
        let cycle = [(5, 4, "gal"), (4, 3, "sh"), (3, 4, "sh")];
        assert_eq!(nearest_host_ancestor(5, "claude", &table(&cycle)), None);
        let unix = [(5, 4, "gal"), (4, 0, "/usr/local/bin/codex")];
        assert_eq!(nearest_host_ancestor(5, "codex", &table(&unix)), Some(4));
    }

    #[test]
    fn host_ancestor_of_the_test_process_does_not_fail() {
        // The test runner has no host above it under a name that no host uses.
        assert_eq!(host_ancestor_pid("no-such-host-name"), None);
        assert_eq!(host_ancestor_pid(""), None);
    }
}
