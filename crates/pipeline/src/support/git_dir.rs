//! The git common directory of a repository. It holds the stores that every worktree shares.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Resolves the Git common directory of the repository that contains `workdir`.
pub fn git_common_dir_in(workdir: &Path) -> Result<PathBuf, String> {
    let output = Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(workdir)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err("not inside a git repository".to_owned());
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if path.is_absolute() {
        return Ok(path);
    }
    Ok(workdir.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_common_dir_in_resolves_a_repository() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let status = Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
        let common = git_common_dir_in(&repo).unwrap();
        assert!(common.is_absolute(), "{}", common.display());
        assert!(common.ends_with(".git"), "{}", common.display());
    }
}
