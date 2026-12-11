//! Reads of repository files that refuse a path outside the repository.

use gal_foundation::validated_repo_path::{ValidatedRepoPath, ValidatedRepoPathMode};
use std::path::Path;

pub(crate) fn read_validated_bytes(
    repo_root: &Path,
    rel_path: &Path,
) -> Result<Option<Vec<u8>>, String> {
    let binding = ValidatedRepoPath::new(
        repo_root,
        rel_path,
        ValidatedRepoPathMode::RegularFileOrMissing,
    )
    .map_err(|e| format!("{}: {e}", rel_path.display()))?;
    if !binding.exists() {
        return Ok(None);
    }
    binding
        .recheck()
        .map_err(|e| format!("{} identity changed: {e}", rel_path.display()))?;
    std::fs::read(binding.full_path())
        .map(Some)
        .map_err(|e| format!("cannot read {}: {e}", rel_path.display()))
}
