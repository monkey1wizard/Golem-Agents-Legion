//! The directory beneath the pipeline root that holds the dispatch logs of a plan or of one
//! of its tasks.

use super::plan_input::resolve_scope;
use pipeline::support::receipt_path::validate_task_component;
use std::path::{Path, PathBuf};

/// Resolve the plan/task-scoped log directory for `gal pipeline`: `Some(dir)` when
/// the pipeline input has a plan source, under `<workdir>/.dev/pipeline/<scope>/<task>/`.
/// With no task, return the scope root for scope-level evidence. `None` for raw/direct dispatch
/// (`plan_log_source` is `None`), which leaves `DispatchArgs.log_dir_override` unset
/// so `dispatch::run` falls back to `SpawnConfig::default_log_dir` — raw/direct
/// dispatch location/interface stays unchanged.
///
/// The dispatch commands and `converge_check`'s v2 receipt both call this, so the
/// plan-scoped directory is derived in one place and the two cannot drift.
pub(in crate::commands) fn resolve_log_dir_override(
    workdir: &Path,
    plan_log_source: Option<&Path>,
    task: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let Some(source_path) = plan_log_source else {
        return Ok(None);
    };
    let scope_root = workdir
        .join(".dev")
        .join("pipeline")
        .join(resolve_scope(source_path)?);
    match task {
        Some(task) => {
            validate_task_component(task)?;
            Ok(Some(scope_root.join(task)))
        }
        None => Ok(Some(scope_root)),
    }
}
