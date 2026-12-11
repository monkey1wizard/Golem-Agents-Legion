use super::*;
use pipeline::fix_round::stable_fix_authority_fingerprint;
use test_engine::operation_record::operation_sha256;

/// Persist a fix authority fingerprint and report whether it is an exact replay.
/// Reading the previous file on every call makes the guard process-independent.
pub(super) fn persist_fix_fingerprint(path: &Path, fingerprint: &str) -> std::io::Result<bool> {
    if std::fs::read_to_string(path)
        .ok()
        .is_some_and(|previous| previous.trim() == fingerprint)
    {
        return Ok(true);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{fingerprint}\n"))?;
    Ok(false)
}

/// Report whether the saved fingerprint already equals `fingerprint`, without
/// changing the file.
pub(super) fn fix_fingerprint_recorded(path: &Path, fingerprint: &str) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .is_some_and(|previous| previous.trim() == fingerprint)
}

/// Bind one fix operation to the facts that exist before the provider starts.
/// The baseline covers the commit and the allowlisted file bytes.
pub(super) fn fix_operation_binding(
    workdir: &Path,
    source: &Path,
    task: &str,
    phase: &str,
    fingerprint: &str,
    affected: &[String],
) -> Result<serde_json::Value, String> {
    let body = std::fs::read(source).map_err(|e| e.to_string())?;
    let (run_id, execution) = regression_identity(workdir, source)?;
    let commit = host_head(workdir)?;
    let baseline = operation_sha256(
        format!(
            "fix-baseline:{commit}:{}",
            fingerprint_affected_files(workdir, affected)
        )
        .as_bytes(),
    );
    Ok(serde_json::json!({"schema_version":1,
        "canonical_worktree":std::fs::canonicalize(workdir).map_err(|e| e.to_string())?.to_string_lossy(),
        "canonical_prompt_path":std::fs::canonicalize(source).map_err(|e| e.to_string())?.to_string_lossy(),
        "plan_scope":resolve_scope(source)?,"run_id":run_id,"task_id":task,"phase":phase,"commit":commit,
        "prompt_sha256":operation_sha256(&body),"execution_binding_sha256":execution,
        "baseline_sha256":baseline,
        "authority":{"kind":"fix","fix_authority_sha256":fingerprint}}))
}

/// Rebuild the fix binding from the current prompt, contract, commit and
/// allowlisted files, for comparison with a predecessor claim.
pub(in crate::commands) fn recompute_fix_binding(
    workdir: &Path,
    source: &Path,
    task: &str,
    phase: &str,
) -> Result<serde_json::Value, String> {
    let contract = resolve_authoritative_contract(workdir, "implement")
        .map_err(|error| error.message().to_string())?;
    let (_, _, _, affected, authority) = build_spec_from_prompt(
        source,
        workdir,
        "implement",
        "recovery",
        Some(task),
        None,
        Some(&contract.body),
        true,
    )?;
    let authority = authority.ok_or("fix authority inputs are unavailable")?;
    fix_operation_binding(
        workdir,
        source,
        task,
        phase,
        &stable_fix_authority_fingerprint(&authority),
        &affected,
    )
}

/// Runs the task boundary check in this process for an `IMPLEMENT` repair that changed
/// allowlisted files. `Ok` holds the summary of a passed check, and the caller then accepts the
/// repair. A run without a plan prompt has no allowlist to check, so it is an error.
pub(super) fn fix_round_boundary_verify(
    workdir: &Path,
    prompt: Option<&Path>,
    task: &str,
) -> Result<String, String> {
    let prompt = prompt.ok_or("no plan prompt names the allowlist")?;
    let prompt_path = if prompt.is_absolute() {
        prompt.to_path_buf()
    } else {
        workdir.join(prompt)
    };
    let prompt_text = std::fs::read_to_string(&prompt_path)
        .map_err(|error| format!("cannot read {}: {error}", prompt_path.display()))?;
    crate::commands::boundary_check::boundary_repair_touched_scope_check(
        task,
        &prompt_text,
        workdir,
        &prompt_path,
    )
}

pub(super) fn fingerprint_affected_files(workdir: &Path, paths: &[String]) -> String {
    let mut hasher = Sha256::new();
    for path in paths {
        hasher.update(path.as_bytes());
        match std::fs::read(workdir.join(path)) {
            Ok(bytes) => {
                hasher.update([1]);
                hasher.update(bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => hasher.update([0]),
            Err(error) => {
                hasher.update([2]);
                hasher.update(error.to_string().as_bytes());
            }
        }
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}
