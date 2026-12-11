use super::*;

/// The execution prompt as it stood immediately before `run_dispatch`: its
/// digest, plus the backup copy holding those exact bytes. A snapshot failure
/// must never block the dispatch it observes, so every fallible step degrades
/// to `None` rather than propagating.
pub(super) struct PromptSnapshot {
    pub(super) digest: String,
    pub(super) backup: PathBuf,
    pub(super) bytes: Vec<u8>,
}

/// Capture the prompt's pre-dispatch bytes under the gitignored
/// `.dev/pipeline/<slug>/<task>/` so a change made during the dispatch stays
/// recoverable. `None` when the prompt cannot be read or the copy cannot be
/// written — detection is best-effort and never fails the run.
pub(super) fn snapshot_prompt(
    workdir: &Path,
    prompt_path: &Path,
    task_id: &str,
    phase: &str,
) -> Option<PromptSnapshot> {
    let snapshot = capture_prompt_snapshot(workdir, prompt_path, task_id, phase)?;
    if let Some(parent) = snapshot.backup.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    std::fs::write(&snapshot.backup, &snapshot.bytes).ok()?;
    Some(snapshot)
}

pub(super) fn capture_prompt_snapshot(
    workdir: &Path,
    prompt_path: &Path,
    task_id: &str,
    phase: &str,
) -> Option<PromptSnapshot> {
    let bytes = std::fs::read(prompt_path).ok()?;
    let backup = workdir.join(
        resolve_receipt_path(
            Some(prompt_path),
            Some(task_id),
            format!("{task_id}-{phase}.prompt.bak"),
        )
        .ok()?,
    );
    Some(PromptSnapshot {
        digest: format!("{:x}", Sha256::digest(&bytes)),
        backup,
        bytes,
    })
}

pub(super) struct PipelinePromptLease(pub(super) Option<PromptWriterLease>);

impl Drop for PipelinePromptLease {
    fn drop(&mut self) {
        if let Some(lease) = self.0.as_mut() {
            if let Err(error) = lease.release_confirmed() {
                eprintln!("gal pipeline: prompt lease cleanup remains unconfirmed: {error}");
            }
        }
    }
}

/// Resolve the exact receipt bytes captured and integrity-checked by dispatch.
/// The path comparison is retained as an on-disk identity check, while the
/// returned payload always comes from the immutable attempt evidence.
pub(super) fn attempt_receipt_bytes<'a>(
    snapshot: &'a dispatch::dispatch::ReceiptSnapshot,
    resolved_path: &Path,
) -> Result<&'a [u8], String> {
    let paths_match = match (
        std::fs::canonicalize(&snapshot.path),
        std::fs::canonicalize(resolved_path),
    ) {
        (Ok(snapshot), Ok(resolved)) => snapshot == resolved,
        _ => false,
    };
    if !paths_match {
        return Err(format!(
            "dispatch receipt snapshot path '{}' does not match resolved receipt '{}'",
            snapshot.path.display(),
            resolved_path.display()
        ));
    }
    let on_disk = std::fs::read(resolved_path).map_err(|error| {
        format!(
            "dispatch receipt '{}' cannot be revalidated before writeback: {error}",
            resolved_path.display()
        )
    })?;
    let on_disk_sha256 = format!("{:x}", Sha256::digest(&on_disk));
    if on_disk != snapshot.bytes || on_disk_sha256 != snapshot.sha256 {
        return Err(format!(
            "dispatch receipt '{}' changed after attempt evidence was captured",
            resolved_path.display()
        ));
    }
    Ok(&snapshot.bytes)
}

/// `Some(msg)` when the prompt changed between the snapshot and `after_bytes`.
/// Pure, so the mutation case is testable without running a dispatch.
pub(super) fn prompt_mutation_msg(snap: &PromptSnapshot, after_bytes: &[u8]) -> Option<String> {
    let after = format!("{:x}", Sha256::digest(after_bytes));
    (after != snap.digest).then(|| {
        format!(
            "execution prompt changed during dispatch: {} -> {after}; pre-dispatch copy: {}",
            snap.digest,
            snap.backup.display()
        )
    })
}

pub(super) fn atomic_prompt_write(prompt_path: &Path, rendered: &[u8]) -> std::io::Result<()> {
    let mut temp_name = prompt_path.as_os_str().to_os_string();
    temp_name.push(".tmp");
    let temp_path = PathBuf::from(temp_name);

    if let Err(error) = std::fs::write(&temp_path, rendered) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }

    if let Err(error) = std::fs::rename(&temp_path, prompt_path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }

    Ok(())
}

pub(super) fn log_semantic_failure(
    workdir: &Path,
    task_id: &str,
    phase: &str,
    role: &str,
    err_msg: &str,
    log_ptr: Option<&PathBuf>,
) {
    let now = gal_foundation::time::now_timestamp();
    let event = pipeline::loop_log::LoopEvent {
        time: now,
        task: task_id.to_string(),
        phase: phase.to_string(),
        role: role.to_string(),
        kind: "failure".to_string(),
        level: pipeline::loop_log::LoopLevel::Error,
        msg: format!("phase-writeback semantic failure: {err_msg}"),
        log_ptr: log_ptr.map(|p| p.display().to_string()),
    };
    let dir = workdir
        .join(".dev")
        .join("pipeline")
        .join(gal_foundation::time::utc_date_compact());
    let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
}

/// `gal pipeline-log append --task <t> --phase <p> --kind <k> --level <l> --msg <m>`
/// — pipeline-internal: append one structured loop-log event. This is the
/// in-process append path the orchestrator uses for `gal pipeline` degraded
/// phases (the Rust dispatch path appends directly via `cmd_pipeline`). Writes to
/// `<cwd>/.dev/pipeline/<yyyymmdd>/loop-log.ndjson`. Not a public `/gal` command.
pub fn cmd_pipeline_log(args: &[String]) -> ExitCode {
    if args.get(1).map(String::as_str) != Some("append") {
        eprintln!(
            "gal pipeline-log: usage: gal pipeline-log append --task <t> --phase <p> --kind <k> --level <l> --msg <m>"
        );
        return ExitCode::Usage;
    }
    let mut task = String::new();
    let mut phase = String::new();
    let mut role = String::new();
    let mut kind = String::new();
    let mut level = String::from("error");
    let mut msg = String::new();
    let mut log_ptr: Option<String> = None;
    let mut i = 2usize;
    while i < args.len() {
        let val = args.get(i + 1).cloned();
        match args[i].as_str() {
            "--task" => task = val.unwrap_or_default(),
            "--phase" => phase = val.unwrap_or_default(),
            "--role" => role = val.unwrap_or_default(),
            "--kind" => kind = val.unwrap_or_default(),
            "--level" => level = val.unwrap_or_default(),
            "--msg" => msg = val.unwrap_or_default(),
            "--log-ptr" => log_ptr = val,
            other => {
                eprintln!("gal pipeline-log: unknown argument '{other}'");
                return ExitCode::Usage;
            }
        }
        i += 2;
    }
    let level = match level.to_ascii_lowercase().as_str() {
        "info" => pipeline::loop_log::LoopLevel::Info,
        "warning" | "warn" => pipeline::loop_log::LoopLevel::Warning,
        _ => pipeline::loop_log::LoopLevel::Error,
    };
    let now = gal_foundation::time::now_timestamp();
    let event = pipeline::loop_log::LoopEvent {
        time: now,
        task,
        phase,
        role,
        kind,
        level,
        msg,
        log_ptr,
    };
    let dir = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".dev")
        .join("pipeline")
        .join(gal_foundation::time::utc_date_compact());
    match pipeline::loop_log::append_event(&dir, "loop-log", &event) {
        Ok(_) => ExitCode::Success,
        Err(e) => {
            eprintln!("gal pipeline-log: append failed: {e}");
            ExitCode::Error
        }
    }
}

/// Derive the paired execution-prompt path for a `.dev/plans/<slug>.md` source plan:
/// strip `.md` suffix and append `.prompt.md`. Pure string transform so it works for
/// relative or absolute inputs and on both path separators.
pub(super) fn paired_prompt_path(source_plan: &Path) -> Option<PathBuf> {
    let s = source_plan.to_string_lossy().replace('\\', "/");
    let stem = s.strip_suffix(".md")?;
    Some(PathBuf::from(format!("{stem}.prompt.md")))
}

/// Sanitize a plan slug into a filesystem-safe directory component: alphanumerics,
/// `.`, `_`, `-` pass through; everything else becomes `-`. Mirrors the executor-log
/// filename sanitizer in `dispatch::dispatch` so a plan-scoped log directory can never
/// escape `.dev/pipeline/` via path separators or other unsafe characters.
#[cfg(test)]
pub(super) fn sanitize_plan_slug(slug: &str) -> String {
    dispatch::dispatch::sanitize_scope_component(slug)
}
