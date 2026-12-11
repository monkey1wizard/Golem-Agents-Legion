use super::*;

pub(crate) fn red_proof_scope(prompt: &Path) -> Option<&str> {
    prompt.file_name()?.to_str()?.strip_suffix(".prompt.md")
}

pub fn remove_red_proof_worktrees(
    workdir: &Path,
    plan_scope: &str,
    task: &str,
) -> Result<Vec<PathBuf>, String> {
    for component in [plan_scope, task] {
        let mut parts = Path::new(component).components();
        if !matches!(parts.next(), Some(std::path::Component::Normal(_))) || parts.next().is_some()
        {
            return Err(format!("{component}: invalid path component"));
        }
    }
    let root = workdir
        .join(".dev/pipeline")
        .join(plan_scope)
        .join(task)
        .join("red-proof");
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", root.display())),
    };
    let workdir_root = workdir
        .canonicalize()
        .map_err(|error| format!("{}: {error}", workdir.display()))?;
    if !root.starts_with(&workdir_root) {
        return Err(format!(
            "{}: red-proof directory escapes workdir",
            root.display()
        ));
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
        .map_err(|error| format!("{}: {error}", workdir.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{}: {}",
            workdir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut removed = Vec::new();
    for field in output.stdout.split(|byte| *byte == 0) {
        let Some(path) = field.strip_prefix(b"worktree ") else {
            continue;
        };
        let path =
            std::str::from_utf8(path).map_err(|error| format!("{}: {error}", workdir.display()))?;
        let path = PathBuf::from(path);
        let canonical = match path.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if canonical != root && canonical.starts_with(&root) {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(workdir)
                .args(["worktree", "remove", "--force"])
                .arg(&path)
                .output()
                .map_err(|error| format!("{}: {error}", path.display()))?;
            if !output.status.success() {
                let cause = String::from_utf8_lossy(&output.stderr);
                if !cause.contains("Filename too long") {
                    return Err(format!("{}: {}", path.display(), cause.trim()));
                }
                let retry = std::process::Command::new("git")
                    .arg("-C")
                    .arg(workdir)
                    .args(["-c", "core.longpaths=true", "worktree", "remove", "--force"])
                    .arg(&path)
                    .output()
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                if !retry.status.success() {
                    let cause = String::from_utf8_lossy(&retry.stderr);
                    if !cause.contains("Filename too long")
                        && !cause.contains("is not a working tree")
                    {
                        return Err(format!("{}: {}", path.display(), cause.trim()));
                    }
                    let removal = std::fs::remove_dir_all(&canonical);
                    let prune = std::process::Command::new("git")
                        .arg("-C")
                        .arg(workdir)
                        .args(["worktree", "prune"])
                        .output();
                    if let Err(error) = removal {
                        return Err(format!("{}: {error}", path.display()));
                    }
                    let prune = prune.map_err(|error| format!("{}: {error}", path.display()))?;
                    if !prune.status.success() {
                        return Err(format!(
                            "{}: {}",
                            path.display(),
                            String::from_utf8_lossy(&prune.stderr).trim()
                        ));
                    }
                }
            }
            removed.push(path);
        }
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["worktree", "prune"])
        .output()
        .map_err(|error| format!("{}: {error}", workdir.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{}: {}",
            workdir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(removed)
}

/// Print one dispatch banner/marker line to stdout, or to stderr when `quiet`
/// is set (so a caller capturing clean machine-readable stdout, e.g. a
/// `--json` smoke report, is never corrupted by dispatch's own banner text).
pub(super) fn emit_line(quiet: bool, line: &str) {
    if quiet {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

pub(super) fn host_attempt_marker(
    owner: &str,
    tier: &str,
    model: &str,
    effort: Option<&str>,
) -> String {
    format!(
        "HOST_SUBAGENT_ATTEMPT: {owner} tier={tier} model={model} effort={}",
        effort.unwrap_or("none")
    )
}

/// The stderr line an accepted host OPEN prints with the absolute working directory the host
/// subagent must start in. A session that starts elsewhere cannot close.
pub(super) fn host_workdir_line(owner: &str, workdir: &std::path::Path) -> String {
    format!("HOST_SUBAGENT_WORKDIR: {owner} {}", workdir.display())
}

pub(super) fn host_attempt_advisory(owner: &str) -> String {
    format!(
        "HOST_SUBAGENT_ADVISORY: {owner} prior accepted attempt failed at standard tier, tier unchanged. Rerun with --tier deep --tier-reason <reason> to raise it"
    )
}

/// The stderr warning OPEN prints when the configured entry for the selected host and tier
/// is invalid and the built-in default is used in its place.
pub(super) fn host_model_fallback_warning(
    host: &str,
    tier: &str,
    detail: &str,
    fallback: &crate::model_tier::ModelEffort,
) -> String {
    format!(
        "HOST_SUBAGENT_WARNING: hostSubagentModels.{host}.{tier} ignored: {detail}; using built-in default model={} effort={}",
        fallback.model,
        fallback.effort.as_deref().unwrap_or("none")
    )
}

/// The banner lines an accepted host OPEN prints, in emission order: the attempt marker,
/// then the prior-standard advisory only when the prior accepted attempt failed at standard
/// and the selected tier is still standard. A reasoned deep or light override prints no advisory.
pub(super) fn host_open_lines(
    owner: &str,
    tier: &str,
    model: &str,
    effort: Option<&str>,
    prior_standard_failure: bool,
) -> Vec<String> {
    let mut lines = vec![host_attempt_marker(owner, tier, model, effort)];
    if prior_standard_failure && tier == "standard" {
        lines.push(host_attempt_advisory(owner));
    }
    lines
}
