//! The task spec of one task and phase, assembled from the execution prompt and the state of
//! its run.

use super::criterion_membership::load_criterion_membership;
use super::git_fields::{git_current_branch, git_head_full, git_head_short};
use pipeline::support::receipt_path::effective_receipt_path;
use pipeline::task_spec::first_task_id;
use sha2::{Digest, Sha256};
use std::path::Path;

/// Read an execution prompt and assemble the per-(task,phase) task spec, scoped to the
/// single task id (explicit `--task` wins, else the first `T-NN` task bullet in the
/// prompt). Returns `(spec_markdown, task_id)`. The spec is scoped to one task — the
/// goal block for `task_id` only, not the whole prompt.
pub(in crate::commands) type BuiltPromptSpec = (
    String,
    String,
    Option<String>,
    Vec<String>,
    Option<pipeline::task_spec::FixAuthorityInputs>,
);

pub(in crate::commands) fn build_spec_from_prompt(
    prompt_path: &Path,
    workdir: &Path,
    phase: &str,
    attempt_token: &str,
    task_override: Option<&str>,
    explicit_receipt: Option<&str>,
    agent_contract_body: Option<&str>,
    fix_mode: bool,
) -> Result<BuiltPromptSpec, String> {
    let prompt_body = std::fs::read_to_string(prompt_path)
        .map_err(|e| format!("failed to read prompt '{}': {e}", prompt_path.display()))?;
    let task_id = match task_override {
        Some(t) => t.to_string(),
        None => first_task_id(&prompt_body).ok_or_else(|| {
            format!(
                "no --task given and no task bullet found in '{}'",
                prompt_path.display()
            )
        })?,
    };
    let prompt_path_disp = prompt_identity_relative_to_workdir(prompt_path, workdir)?;
    let now = gal_foundation::time::now_timestamp();
    let branch = git_current_branch();
    let head = git_head_short();
    let receipt = effective_receipt_path(phase, &task_id, explicit_receipt, Some(prompt_path), "")?;
    let fix_authority = if fix_mode {
        let contract = agent_contract_body.ok_or_else(|| {
            format!(
                "fix-mode task-spec assembly for prompt '{}' has no resolved agent contract",
                prompt_path.display()
            )
        })?;
        Some(
            pipeline::task_spec::extract_fix_authority_inputs(
                &prompt_body,
                &task_id,
                phase,
                contract,
            )
            .map_err(|error| {
                format!(
                    "task-spec assembly failed for prompt '{}', task {task_id}: {error}",
                    prompt_path.display()
                )
            })?,
        )
    } else {
        None
    };
    let input = pipeline::task_spec::TaskSpecInput {
        task_scope: &task_id,
        phase,
        prompt_path: &prompt_path_disp,
        prompt_body: &prompt_body,
        generated: &now,
        git_branch: &branch,
        git_head: &head,
        convention_hints: None,
        receipt_path: receipt.as_deref(),
        agent_contract_body,
        fix_mode,
    };
    let evidence = if matches!(phase.to_ascii_lowercase().as_str(), "test" | "audit") {
        let membership = load_criterion_membership(workdir, prompt_path, &task_id)?;
        Some(pipeline::task_spec::EvidenceBinding::new_with_criteria(
            attempt_token.to_string(),
            format!("{:x}", Sha256::digest(prompt_body.as_bytes())),
            git_head_full(),
            0,
            None,
            membership.map(|value| value.bindings).unwrap_or_default(),
        ))
    } else {
        None
    };
    let assembly_error = |error: pipeline::PipelineError| {
        format!(
            "task-spec assembly failed for prompt '{}', task {task_id}: {error}",
            prompt_path.display()
        )
    };
    let spec = pipeline::task_spec::assemble_plan_task_spec_with_evidence(&input, evidence)
        .map_err(assembly_error)?;
    let affected = pipeline::task_spec::parse_plan_task_files(&prompt_body, &task_id)
        .map_err(assembly_error)?;
    Ok((spec.markdown, task_id, receipt, affected, fix_authority))
}

/// Return the executor-visible prompt identity relative to the dispatch workdir.
/// Control-node paths remain absolute at the call sites that read receipts and logs.
pub(in crate::commands) fn prompt_identity_relative_to_workdir(
    prompt_path: &Path,
    workdir: &Path,
) -> Result<String, String> {
    let workdir = std::fs::canonicalize(workdir).map_err(|e| {
        format!(
            "failed to resolve dispatch workdir '{}': {e}",
            workdir.display()
        )
    })?;
    let prompt = std::fs::canonicalize(prompt_path).map_err(|e| {
        format!(
            "failed to resolve authoritative prompt '{}': {e}",
            prompt_path.display()
        )
    })?;
    let relative = prompt.strip_prefix(&workdir).map_err(|_| {
        format!(
            "authoritative prompt '{}' is outside dispatch workdir '{}'",
            prompt_path.display(),
            workdir.display()
        )
    })?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}
