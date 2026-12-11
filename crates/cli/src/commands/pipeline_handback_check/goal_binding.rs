use super::*;

#[derive(Debug, Clone)]
pub(super) struct Args {
    pub(super) prompt: PathBuf,
    pub(super) stop_at: Option<String>,
    pub(super) receipt: PathBuf,
}

#[derive(Debug, Clone)]
pub(super) struct BindingIdentity {
    pub(super) prompt_hash: String,
    pub(super) head: String,
    pub(super) executable_path: String,
    pub(super) executable_sha256: String,
    pub(super) execution_digest: String,
    pub(super) execution_binding_sha256: String,
}

/// Answers the handback of a retired run whose live scope is gone. It writes the verified
/// archived receipt again and never computes a new binding. `false` means that live files or no
/// retired run decide.
pub(super) fn replay_archived_handback(
    repo: &Path,
    scope: &str,
    receipt: &Path,
) -> Result<bool, String> {
    let directory = repo.join(".dev/pipeline").join(scope);
    if ["coordinator.json", "preflight.receipt.md"]
        .iter()
        .any(|name| directory.join(name).exists())
    {
        return Ok(false);
    }
    // A design stop is replayed for display only: nothing is written and no authority follows.
    if let Some((bytes, archive)) =
        crate::commands::report_capture::read_archived_stop_receipt(repo, scope)
            .map_err(|error| error.to_string())?
    {
        println!("{}", String::from_utf8_lossy(&bytes));
        println!("evidence_zip: {}", archive.display());
        return Ok(true);
    }
    let Some(handoff) =
        crate::commands::report_capture::read_archived_handoff_for_finalize(repo, scope)
            .map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    let bytes = handoff
        .handback_receipt()
        .ok_or("the success handoff holds no handback receipt")?;
    if let Some(parent) = receipt.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(receipt, bytes).map_err(|error| error.to_string())?;
    println!("{}", String::from_utf8_lossy(bytes));
    println!("success_handoff_sha256: {}", handoff.sha256);
    let identity = crate::commands::report_capture::ArchiveIdentity::Run(handoff.run_id.clone());
    let archive = crate::commands::report_capture::verify_run_archive(repo, &identity)
        .map_err(|error| error.to_string())?;
    println!("evidence_zip: {}", archive.path.display());
    Ok(true)
}
