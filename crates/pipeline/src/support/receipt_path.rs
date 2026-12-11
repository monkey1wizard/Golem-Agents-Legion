//! Receipt paths beneath the shared pipeline root, the check of a task path component, and the
//! refusal of a receipt path inside a tracked plan directory.

use std::path::{Path, PathBuf};

/// Refuses a task id that cannot be one safe path component.
pub fn validate_task_component(task: &str) -> Result<(), String> {
    if task.is_empty() || task.chars().all(|c| c == '.') {
        return Err(format!("refused task component '{task}'"));
    }
    if !task
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!("refused task component '{task}'"));
    }
    Ok(())
}

/// Resolve a receipt path beneath the shared pipeline root.
/// Plan and prompt inputs share a sanitized scope key; raw/direct inputs (no plan
/// source) return `Err`, since a raw receipt path is built only by
/// `effective_receipt_path`, which has the date root a raw dispatch needs.
pub fn resolve_receipt_path(
    plan_source: Option<&Path>,
    task: Option<&str>,
    receipt_name: impl AsRef<Path>,
) -> Result<PathBuf, String> {
    let pipeline_root = PathBuf::from(dispatch::dispatch::PIPELINE_ROOT);
    let scoped_root = match plan_source {
        Some(source) => pipeline_root.join(dispatch::dispatch::plan_scope_from_prompt(source)?),
        None => {
            return Err("a raw receipt path is built only by effective_receipt_path".to_string());
        }
    };
    match task {
        Some(task) => {
            validate_task_component(task)?;
            Ok(scoped_root.join(task).join(receipt_name.as_ref()))
        }
        None => Ok(scoped_root.join(receipt_name.as_ref())),
    }
}

pub fn reject_tracked_receipt_path(raw: &str, cwd: &Path) -> Result<(), String> {
    use std::path::Component;
    let input = Path::new(raw);
    #[cfg(windows)]
    if matches!(input.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
        && !input.has_root()
    {
        return Err(format!(
            "--receipt rejected: {raw} is drive-relative. Use an absolute path or a path without a drive prefix."
        ));
    }
    let mut normalized = PathBuf::new();
    let combined = if input.is_absolute() {
        input.to_path_buf()
    } else {
        cwd.join(input)
    };
    for component in combined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let components: Vec<_> = normalized.components().collect();
    let matches_name = |component: Component<'_>, name: &str| {
        let text = component.as_os_str().to_string_lossy();
        if cfg!(windows) {
            text.eq_ignore_ascii_case(name)
        } else {
            text == name
        }
    };
    if components
        .windows(2)
        .any(|pair| matches_name(pair[0], ".dev") && matches_name(pair[1], "plans"))
    {
        return Err(format!(
            "--receipt rejected: {raw} is inside a tracked .dev/plans/ directory. Omit --receipt to write the receipt under .dev/pipeline/."
        ));
    }
    Ok(())
}

/// Resolve the effective receipt path for a (phase, task): an explicit `--receipt`
/// always wins; otherwise test/audit/implement get a deterministic per-(task,phase) default
/// beneath their plan scope so the executor writes a verifiable receipt and
/// `verify_receipt` confirms the phase ran (liveness signal).
/// For implement, this dispatch receipt records liveness, while the orchestrator's
/// 2f correctness gate receipt remains the authoritative correctness verdict.
/// Any other phase defaults to no receipt (`None`).
pub fn effective_receipt_path(
    phase: &str,
    task_id: &str,
    explicit: Option<&str>,
    plan_source: Option<&Path>,
    date: &str,
) -> Result<Option<String>, String> {
    if let Some(e) = explicit {
        return Ok(Some(e.to_string()));
    }
    let phase_lc = phase.to_lowercase();
    match phase_lc.as_str() {
        "test" | "audit" | "implement" => Ok(Some(
            match plan_source {
                Some(source) => resolve_receipt_path(
                    Some(source),
                    Some(task_id),
                    format!("{task_id}-{phase_lc}.receipt.md"),
                )?,
                None => PathBuf::from(dispatch::dispatch::PIPELINE_ROOT)
                    .join(date)
                    .join("test-direct")
                    .join(format!("{task_id}-{phase_lc}.receipt.md")),
            }
            .to_string_lossy()
            .replace('\\', "/"),
        )),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_task_component_accepts_an_id_and_refuses_a_path() {
        assert!(validate_task_component("task-1.a_b").is_ok());
        for refused in ["", "..", "a/b", "a\\b", "a b"] {
            assert!(validate_task_component(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn resolve_receipt_path_scopes_by_plan_and_task() {
        let prompt = Path::new(".dev/plans/sample.prompt.md");
        let scoped = resolve_receipt_path(Some(prompt), Some("task-1"), "x.receipt.md").unwrap();
        let text = scoped.to_string_lossy().replace('\\', "/");
        assert!(text.ends_with("sample/task-1/x.receipt.md"), "{text}");
        let whole = resolve_receipt_path(Some(prompt), None, "x.receipt.md").unwrap();
        let text = whole.to_string_lossy().replace('\\', "/");
        assert!(text.ends_with("sample/x.receipt.md"), "{text}");
        assert!(resolve_receipt_path(None, None, "x.receipt.md").is_err());
        assert!(resolve_receipt_path(Some(prompt), Some("../x"), "x.receipt.md").is_err());
    }

    #[test]
    fn tracked_receipt_path_normalization() {
        let cwd = std::env::current_dir()
            .unwrap()
            .join("receipt-guard-fixture");
        for raw in [
            ".dev/plans/x.md",
            "other/../.dev/plans/x.md",
            "other/.dev/plans/x.md",
        ] {
            assert_eq!(
                    reject_tracked_receipt_path(raw, &cwd).unwrap_err(),
                    format!(
                        "--receipt rejected: {raw} is inside a tracked .dev/plans/ directory. Omit --receipt to write the receipt under .dev/pipeline/."
                    )
                );
        }
        for raw in [
            ".dev/pipeline/s/x.md",
            "plans/x.md",
            ".devx/plans/x.md",
            ".dev/plansx/x.md",
            ".dev/plans/../pipeline/x.md",
        ] {
            assert!(reject_tracked_receipt_path(raw, &cwd).is_ok(), "{raw}");
        }
        let inside = cwd.join(".dev/plans/subdir");
        assert!(reject_tracked_receipt_path("../x.md", &inside).is_err());
        assert!(
            reject_tracked_receipt_path(&cwd.join(".dev/plans/x.md").to_string_lossy(), &cwd)
                .is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    fn tracked_receipt_path_windows_drive_and_case() {
        let cwd = Path::new(r"C:\work\sub");
        for raw in [r"C:dir\x.md", "C:", r"D:dir\x.md"] {
            assert_eq!(
                    reject_tracked_receipt_path(raw, cwd).unwrap_err(),
                    format!(
                        "--receipt rejected: {raw} is drive-relative. Use an absolute path or a path without a drive prefix."
                    )
                );
        }
        for raw in [r"C:\dir\x.md", r"\dir\x.md"] {
            assert!(reject_tracked_receipt_path(raw, cwd).is_ok());
        }
        for raw in [r"..\.DEV\Plans\x.md", r"\.DEV\Plans\x.md"] {
            assert_eq!(
                    reject_tracked_receipt_path(raw, cwd).unwrap_err(),
                    format!(
                        "--receipt rejected: {raw} is inside a tracked .dev/plans/ directory. Omit --receipt to write the receipt under .dev/pipeline/."
                    )
                );
        }
    }
}
