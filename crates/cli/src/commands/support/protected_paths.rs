//! The Protected Paths of `.dev/project.md`: reading its section and matching a path against its entries.

use crate::commands::support::git::run_git;
use regex::Regex;
use std::path::Path;

/// True when `project_md` has a `## Protected Paths` heading.
pub(crate) fn has_protected_paths_heading(project_md: &str) -> bool {
    project_md
        .lines()
        .any(|line| line.trim_end() == "## Protected Paths")
}

/// Backticked entries under the `## Protected Paths` heading.
pub(crate) fn parse_protected_paths(project_md: &str) -> Vec<String> {
    let mut in_section = false;
    let mut section = String::new();
    for line in project_md.lines() {
        if line.starts_with("## ") {
            in_section = line.trim_end() == "## Protected Paths";
            continue;
        }
        if in_section {
            section.push_str(line);
            section.push('\n');
        }
    }
    let ticks = Regex::new(r"`([^`\r\n]+)`").expect("static regex");
    ticks
        .captures_iter(&section)
        .map(|capture| capture[1].trim().replace('\\', "/"))
        .map(|entry| entry.trim_start_matches("./").to_string())
        .filter(|entry| !entry.is_empty() && !entry.contains(char::is_whitespace))
        .collect()
}

pub(crate) fn is_under_protected_path(path: &str, entry: &str) -> bool {
    let entry = entry.trim_end_matches('/');
    path == entry || path.starts_with(&format!("{entry}/"))
}

/// Protected Paths entries from the `.dev/project.md` committed at `commit`.
/// Working-tree edits are ignored. Each failure names what went wrong.
pub(crate) fn protected_paths_at(repo: &Path, commit: &str) -> Result<Vec<String>, String> {
    let listing = run_git(
        repo,
        &["ls-tree", "--name-only", commit, "--", ".dev/project.md"],
    )
    .map_err(|error| format!("cannot read .dev/project.md at {commit}: {error}"))?;
    if listing.iter().all(u8::is_ascii_whitespace) {
        return Err(format!(".dev/project.md is missing at {commit}"));
    }
    let bytes = run_git(repo, &["show", &format!("{commit}:.dev/project.md")])
        .map_err(|error| format!("cannot read .dev/project.md at {commit}: {error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    if !has_protected_paths_heading(&text) {
        return Err(format!(
            ".dev/project.md at {commit} has no Protected Paths heading"
        ));
    }
    let entries = parse_protected_paths(&text);
    if entries.is_empty() {
        return Err(format!(
            ".dev/project.md at {commit} lists no path under Protected Paths"
        ));
    }
    Ok(entries)
}
