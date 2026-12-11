//! The plan identity and the run that the required evidence of one attempt is recorded under.

use super::report_capture::read_archived_preflight_pin;
use super::run_state::custody::OperationCustody;
use super::run_state::git_fields::git_capture_in;
use super::run_state::plan_input::resolve_scope;
use super::run_state::preflight_pin::read_preflight_pin;
use pipeline::preflight_pin::PinError;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Chain key, run and facts of one required attempt.
pub(in crate::commands) struct RequiredScope {
    pub(in crate::commands) key: crate::commands::usage_capture::ChainKey,
    pub(in crate::commands) facts: crate::commands::usage_capture::ChainFacts,
    pub(in crate::commands) workdir: PathBuf,
}

/// Canonical identity of the plan an attempt belongs to, and the run its required
/// evidence is recorded under. An unpinned plan uses its fixed namespace. A readable pin
/// uses the pinned run after its binding is published. An unreadable pin, or no pin
/// beside existing custody, stops. The one exception is the finalize review of an ended
/// run: its pin may come from the verified success handoff of the run, and only when an
/// existing binding names that pinned run.
pub(in crate::commands) fn required_scope(
    custody: &OperationCustody,
    workdir: &Path,
    prompt: &Path,
    scope_kind: &str,
    scope_id: &str,
    phase: &str,
) -> Result<RequiredScope, String> {
    let canonical_workdir = std::fs::canonicalize(workdir).map_err(|error| error.to_string())?;
    let worktree = pipeline::support::worktree_root::resolve_worktree_root(&canonical_workdir);
    let prompt_path = if prompt.is_absolute() {
        prompt.to_path_buf()
    } else {
        worktree.join(prompt)
    };
    let prompt_path = std::fs::canonicalize(&prompt_path).map_err(|error| error.to_string())?;
    let plan_scope = resolve_scope(&prompt_path)?;
    let common_dir =
        pipeline::support::git_dir::git_common_dir_in(&worktree).map_err(|e| e.to_string())?;
    let worktree_text = crate::commands::usage_capture::evidence_path_text(&worktree);
    let prompt_text = crate::commands::usage_capture::evidence_path_text(&prompt_path);
    let mut key = crate::commands::usage_capture::ChainKey {
        common_dir,
        worktree: worktree_text,
        prompt: prompt_text,
        plan_scope: plan_scope.clone(),
        run_id: String::new(),
        scope_kind: scope_kind.into(),
        scope_id: scope_id.into(),
        phase: phase.into(),
    };
    let fixed = crate::commands::usage_capture::fixed_chain_run(&key);
    let coordinator = worktree
        .join(".dev/pipeline")
        .join(&plan_scope)
        .join("coordinator.json");
    let profile = std::fs::read(&coordinator)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("profile")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| "legacy".into());
    match read_preflight_pin(&worktree, &prompt_path) {
        Ok(pin) => {
            key.run_id = fixed.clone();
            crate::commands::usage_capture::publish_pin_binding(
                custody,
                &key,
                &worktree,
                &pin.run_id,
            )?;
            key.run_id = pin.run_id;
        }
        Err(PinError::Missing) => {
            let store = pipeline::report::EvidenceStore::open(&key.common_dir)
                .map_err(|error| error.to_string())?;
            let bound = crate::commands::usage_capture::read_pin_bindings(
                &store,
                &fixed,
                &key.worktree,
                &key.prompt,
                &key.plan_scope,
            )?;
            if bound.is_empty() {
                key.run_id = fixed;
            } else if scope_kind == "lifecycle"
                && phase == dispatch::stage::Phase::FinalizeReview.as_str()
            {
                let pin = read_archived_preflight_pin(&worktree, &prompt_path)?;
                if !bound.contains(&pin.run_id) {
                    return Err("archived preflight pin does not match the run binding".into());
                }
                key.run_id = pin.run_id;
            } else {
                return Err("preflight pin is absent beside an existing run binding".into());
            }
        }
        Err(PinError::Unparseable) => {
            return Err("preflight pin is unreadable".into());
        }
    }
    let prompt_bytes = std::fs::read(&prompt_path).map_err(|error| error.to_string())?;
    let commit = git_capture_in(&worktree, &["rev-parse", "HEAD"]);
    Ok(RequiredScope {
        key,
        facts: crate::commands::usage_capture::ChainFacts {
            prompt_sha256: format!("{:x}", Sha256::digest(&prompt_bytes)),
            commit,
            profile,
        },
        workdir: worktree,
    })
}
