//! The worktree root that a command works in.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Drops the Windows verbatim prefix from a path. Other paths stay as they are.
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let value = path.to_string_lossy();
        if let Some(stripped) = value.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

/// True when `dir` is the root of a GAL source checkout, identified by the
/// CLI package name in `crates/cli/Cargo.toml`.
pub fn is_gal_source_checkout(dir: &Path) -> bool {
    let manifest = dir.join("crates/cli/Cargo.toml");
    let Ok(contents) = fs::read_to_string(manifest) else {
        return false;
    };
    let mut in_package = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_package = line == "[package]";
        } else if in_package {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "name" {
                    return value.trim().trim_matches('"') == "gal-cli";
                }
            }
        }
    }
    false
}

/// Resolve the canonical worktree root for a starting directory: the nearest
/// ancestor that is a GAL source checkout, else the git top-level of `start`,
/// else `start` itself.
pub fn resolve_worktree_root(start: &Path) -> PathBuf {
    if let Some(root) = start.ancestors().find(|dir| is_gal_source_checkout(dir)) {
        return root.to_path_buf();
    }
    let toplevel = Command::new("git")
        .arg("-C")
        .arg(strip_windows_verbatim_prefix(start))
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    if let Some(toplevel) = toplevel {
        if let Ok(canonical) = fs::canonicalize(&toplevel) {
            return strip_windows_verbatim_prefix(&canonical);
        }
    }
    start.to_path_buf()
}

/// Worktree root for the current process directory.
pub fn current_worktree_root() -> std::io::Result<PathBuf> {
    std::env::current_dir().map(|cwd| resolve_worktree_root(&cwd))
}

/// The canonical worktree root as text, without the Windows verbatim prefix.
pub fn canonical_worktree_text(workdir: &Path) -> Result<String, std::io::Error> {
    let resolved = std::fs::canonicalize(workdir)?
        .to_string_lossy()
        .into_owned();
    Ok(resolved
        .strip_prefix(r"\\?\")
        .unwrap_or(&resolved)
        .to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_worktree_root_prefers_the_source_checkout_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("checkout");
        let nested = root.join("crates").join("cli").join("src");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            root.join("crates/cli/Cargo.toml"),
            "[package]\nname = \"gal-cli\"\n",
        )
        .unwrap();
        assert!(is_gal_source_checkout(&root));
        assert!(!is_gal_source_checkout(&nested));
        assert_eq!(resolve_worktree_root(&nested), root);
    }

    #[test]
    fn resolve_worktree_root_returns_the_start_outside_any_repository() {
        let temp = tempfile::tempdir().unwrap();
        let start = temp.path().join("plain");
        fs::create_dir_all(&start).unwrap();
        let resolved = resolve_worktree_root(&start);
        assert!(
            resolved == start || start.starts_with(&resolved),
            "{}",
            resolved.display()
        );
    }
}
