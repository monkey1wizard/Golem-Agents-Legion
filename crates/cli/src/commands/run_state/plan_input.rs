//! What a path argument of a pipeline command names: the kind of input it is, and the plan
//! scope it belongs to.

use std::path::Path;

/// The plan scope of a prompt path. The dispatch crate owns the rule, so every command
/// derives the same scope for the same prompt.
pub(crate) fn resolve_scope(path: &Path) -> Result<String, String> {
    dispatch::dispatch::plan_scope_from_prompt(path)
}

/// Classification of a `gal pipeline <path>` argument. Pure, no I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipelineInput {
    /// An execution prompt (`*.prompt.md`) — read its body, materialize the spec, dispatch.
    Prompt,
    /// A source plan (`.dev/plans/<slug>.md`) — switch to the paired execution prompt.
    SourcePlan,
    /// An already-materialized task spec (or any other/unknown input) — fed as-is.
    RawSpec,
}

/// Classify a `gal pipeline` path argument by its conventional location/suffix.
/// Deterministic and pure: `*.prompt.md` → Prompt; a `.dev/plans/…*.md` → SourcePlan;
/// a `.dev/generated/task-specs/…` path or any other/unknown input → RawSpec (the
/// back-compatible default, so a bare materialized spec keeps working unchanged).
pub(crate) fn resolve_pipeline_input(path: &Path) -> PipelineInput {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.ends_with(".prompt.md") {
        PipelineInput::Prompt
    } else if s.contains(".dev/plans/") && s.ends_with(".md") {
        PipelineInput::SourcePlan
    } else {
        PipelineInput::RawSpec
    }
}

/// Derive the plan slug from a Prompt/SourcePlan path: the filename with a
/// trailing `.prompt.md` or `.md` suffix stripped. Pure string transform, no I/O.
/// Returns `None` for a filename that has no usable stem (defensive; the caller
/// then leaves `log_dir_override` unset and dispatch falls back to the default
/// unscoped log location).
pub(in crate::commands) fn plan_slug_from_path(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name
        .strip_suffix(".prompt.md")
        .or_else(|| name.strip_suffix(".md"))?;
    if stem.is_empty() {
        None
    } else {
        Some(stem.to_string())
    }
}

pub(crate) fn safe_scope(prompt: &Path) -> Result<String, String> {
    let name = prompt
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid prompt filename")?;
    let scope = name
        .strip_suffix(".prompt.md")
        .ok_or("guarded mode requires an execution prompt")?;
    if scope.is_empty()
        || !scope
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid prompt scope".into());
    }
    Ok(scope.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_classified_by_its_suffix_and_location_on_either_separator() {
        for (path, expected) in [
            (".dev/plans/feat-x.prompt.md", PipelineInput::Prompt),
            (r".dev\plans\feat-x.md", PipelineInput::SourcePlan),
            (".dev/research/feat-x.md", PipelineInput::RawSpec),
            (".dev/generated/task-specs/spec.md", PipelineInput::RawSpec),
        ] {
            assert_eq!(resolve_pipeline_input(Path::new(path)), expected, "{path}");
        }
    }
}
