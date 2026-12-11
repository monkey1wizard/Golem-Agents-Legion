//! Dispatch-family commands: dispatch / pipeline / dispatch-script.

use dispatch::dispatch::{AttemptContext, ContractProvenance, PromptWriterLease};
use gal_engine::ExitCode;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
#[cfg(test)]
use test_engine::operation_record::operation_sha256;

#[cfg(test)]
use crate::commands::converge_check::phase_writeback::AUDIT_FORMAT_STALE;
use crate::commands::converge_check::phase_writeback::{
    testback_render_writeback, AUDIT_RECEIPT_FORMAT,
};
use crate::commands::report_capture::finalize_review_pin;
use crate::commands::required_scope::{required_scope, RequiredScope};
use crate::commands::run_state::accepted_evidence::{
    accepted_pipeline_evidence_inner, AcceptedEvidence,
};
use crate::commands::run_state::attempt_token::new_attempt_token;
use crate::commands::run_state::attempt_usage::{
    capture_attempt_quota, capture_attempt_usage, STANDALONE_PLAN_SCOPE,
};
use crate::commands::run_state::git_fields::{git_capture_in, git_current_branch, git_head_short};
use crate::commands::run_state::log_dir::resolve_log_dir_override;
use crate::commands::run_state::plan_input::{
    plan_slug_from_path, resolve_pipeline_input, resolve_scope, PipelineInput,
};
use crate::commands::run_state::preflight_pin::{read_preflight_pin, workdir_preflight_receipt};
use crate::commands::run_state::prompt_spec::{
    build_spec_from_prompt, prompt_identity_relative_to_workdir,
};
use pipeline::support::receipt_path::{effective_receipt_path, resolve_receipt_path};
use pipeline::support::worktree_root::canonical_worktree_text;
use pipeline::task_spec::{bounded_visible_line_slices, bounded_visible_lines, first_task_id};

#[cfg(test)]
thread_local! {
    static PIPELINE_AFTER_DISPATCH_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

mod abandon;
mod attempt_usage;
mod bounded_receipt;
mod contract;
mod engine_bridge;
mod entry;
mod final_commit;
mod finalize_review;
mod fix_operation;
mod fix_round;
pub(in crate::commands) mod host_checkpoint;
mod legacy_host;
pub(in crate::commands) mod phase_evidence;
mod phase_exit;
mod phase_finish;
mod phase_flags;
mod phase_gates;
mod phase_host;
mod phase_prepare;
mod phase_run;
mod phase_spec;
mod pipeline_body;
mod prompt_lease;
mod receipt_paths;
mod regression_capacity;
mod regression_run;
mod route_freeze;
mod script;

use abandon::*;
pub(crate) use attempt_usage::*;
pub(crate) use bounded_receipt::*;
pub(crate) use contract::*;
pub(super) use engine_bridge::*;
pub(crate) use entry::*;
use final_commit::*;
use finalize_review::*;
pub(in crate::commands) use fix_operation::*;
pub(super) use fix_round::*;
pub(crate) use legacy_host::*;
use phase_evidence::*;
pub(super) use phase_exit::*;
use phase_finish::*;
use phase_flags::*;
use phase_gates::*;
use phase_host::*;
use phase_prepare::*;
use phase_run::*;
use phase_spec::*;
use pipeline_body::*;
pub(crate) use prompt_lease::*;
use receipt_paths::*;
pub(super) use regression_capacity::*;
pub(super) use regression_run::*;
use route_freeze::*;
pub(crate) use script::*;
#[cfg(test)]
use test_engine::operation_record::recovery_stage;
#[cfg(test)]
use test_engine::operation_record::{
    classify_recovery_terminal, parse_operation_claim, parse_operation_result,
    verify_recovery_binding,
};
use test_engine::operation_record::{
    operation_fields, operation_key, operation_parse_json, RecoverySuccessor,
};

#[cfg(test)]
pub(in crate::commands) mod operation_binding_tests;

#[cfg(test)]
pub(super) mod bounded_fill_fixture {
    use super::*;
    pub(crate) struct Fixture {
        pub temp: tempfile::TempDir,
        pub root: PathBuf,
        pub source: PathBuf,
        pub task: String,
        pub prompt: String,
        pub spec: String,
        pub receipt: String,
        pub result: String,
    }
    pub(crate) fn build() -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let source = root.join(".dev/plans/bounded.prompt.md");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        let task = format!("T-{:02}", 1);
        let commit = "b".repeat(40);
        let prompt = format!(
            "## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n\n## Test Results\n\n## Status\n\nTask Final Commit: {commit}\n"
        );
        std::fs::write(&source, &prompt).unwrap();
        let block = pipeline::task_spec::extract_plan_task_goal(&prompt, &task).unwrap();
        let argv = vec!["--version".to_owned()];
        let binding = bounded_binding(
            &root,
            &source,
            &task,
            &block,
            "unpinned",
            "unpinned",
            &commit,
            &argv,
            &serde_json::json!({}),
        )
        .unwrap();
        let locator = if cfg!(windows) { "where" } else { "which" };
        let output = std::process::Command::new(locator)
            .arg("git")
            .output()
            .unwrap();
        let located = String::from_utf8(output.stdout).unwrap();
        let program = std::fs::canonicalize(located.lines().next().unwrap()).unwrap();
        let hash = operation_sha256(&std::fs::read(&program).unwrap());
        let environment: Vec<_> = std::env::vars_os().collect();
        let path = execute_regression_operation(
            &root,
            &source,
            &task,
            binding.clone(),
            &root,
            &argv,
            Some((&program, &hash, &environment, true)),
            None,
            None,
            None,
        )
        .unwrap();
        let result_path = path.join("result.json");
        let result = result_path.to_string_lossy().into_owned();
        let id = operation_key(&binding).unwrap();
        let selection_binding = serde_json::json!({"version":1,"run_id":"unpinned","execution_binding_sha256":"unpinned","task_id":task,"commit":commit,"contract_sha256":operation_sha256(block.as_bytes())});
        let bytes = serde_json::to_vec(&serde_json::json!({"binding":selection_binding,"units":[{"id":id,"result":result,"result_sha256":operation_sha256(&std::fs::read(&result_path).unwrap()),"binding":binding}]})).unwrap();
        let digest = operation_sha256(&bytes);
        let name = format!("bounded-selection-{digest}.json");
        let directory = root.join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::write(directory.join(&name), &bytes).unwrap();
        let pointer =
            serde_json::json!({"binding":selection_binding,"manifest":name,"sha256":digest});
        let spec = format!("Bounded Selection: {pointer}\n");
        let evidence = serde_json::json!({"version":1,"mode":"final-only","selected":[id],"completed":[id],"failed":[],"results":[],"differential":null});
        let receipt = format!(
            "### [{task}] 2026-11-20\nVerdict: PASS\nEvidence: git --version passed\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n"
        );
        Fixture {
            temp,
            root,
            source,
            task,
            prompt,
            spec,
            receipt,
            result,
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod finalize_review_tests;

#[cfg(test)]
mod host_no_writeback_close_tests;
