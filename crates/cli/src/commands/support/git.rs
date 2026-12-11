//! How command handlers start `git` and read what it prints. The functions live in
//! `pipeline::support::git_command`, because the crates below this one start `git` the same
//! way. This module keeps the path that the command handlers already use.

use std::ffi::OsStr;
use std::path::Path;

pub(crate) use pipeline::support::git_command::*;

pub(crate) fn raw_diff_is_safe(raw: &[u8], path_allowed: impl Fn(&str) -> bool) -> bool {
    if raw.is_empty() {
        return true;
    }
    if raw.last() != Some(&0) {
        return false;
    }
    let mut fields = raw[..raw.len() - 1].split(|byte| *byte == 0);
    while let Some(header) = fields.next() {
        let Ok(header) = std::str::from_utf8(header) else {
            return false;
        };
        let parts: Vec<_> = header.split_ascii_whitespace().collect();
        if parts.len() != 5 || !parts[0].starts_with(':') {
            return false;
        }
        let old_mode = &parts[0][1..];
        let new_mode = parts[1];
        let status = parts[4];
        let path_count = match status.as_bytes().first() {
            Some(b'A') if status == "A" && old_mode == "000000" && new_mode == "100644" => 1,
            Some(b'D') if status == "D" && old_mode == "100644" && new_mode == "000000" => 1,
            Some(b'M') if status == "M" && old_mode == "100644" && new_mode == "100644" => 1,
            Some(b'R' | b'C')
                if status.len() > 1
                    && status[1..].bytes().all(|byte| byte.is_ascii_digit())
                    && old_mode == "100644"
                    && new_mode == "100644" =>
            {
                2
            }
            _ => return false,
        };
        if parts[2].is_empty()
            || parts[3].is_empty()
            || !parts[2].bytes().all(|byte| byte.is_ascii_hexdigit())
            || !parts[3].bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return false;
        }
        for _ in 0..path_count {
            let Some(Ok(path)) = fields.next().map(std::str::from_utf8) else {
                return false;
            };
            if !path_allowed(path) {
                return false;
            }
        }
    }
    true
}

pub(crate) fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn run_git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    run_git_env(repo, args, &[])
}

/// Run `git` in `repo` with extra environment variables.
pub(crate) fn run_git_env(
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &OsStr)],
) -> Result<Vec<u8>, String> {
    let mut command = crate::commands::support::git::build_git_in(repo);
    command.args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .output()
        .map_err(|error| format!("cannot run git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(crate::commands::support::git::describe_git_failure(
            args, &output,
        ));
    }
    Ok(output.stdout)
}
