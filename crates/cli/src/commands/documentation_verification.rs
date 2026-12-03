use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use super::finalize_check::{CheckOutcome, CheckState};
use super::prompt_check::{
    required_verification_layers, verification_declarations, verification_map_checks,
};
use super::test_plan_table::{scan_test_plan_rows, strict_covered_task_ids};
use pipeline::coordinator::{CheckpointKind, CheckpointReceipt, CoordinatorState};
use pipeline::task_spec::claims_table::{check_claims, scan_claims, ClaimProof, ProofOutcome};
use serde_json::{json, Value};

fn digest(bytes: &[u8]) -> String {
    pipeline::usage::digest_bytes(bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocumentationSelection {
    run_id: String,
    task_id: String,
    contract_sha256: String,
    task_base: String,
    task_commit: String,
    head: String,
    policy_sha256: String,
    checks: Vec<String>,
    commands: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
struct DocumentationCheck {
    check_id: String,
    command: Vec<String>,
    exit_code: i32,
    output: String,
    output_sha256: String,
}

#[derive(Debug, Clone)]
struct DocumentationEvidence {
    selection: DocumentationSelection,
    checks: Vec<DocumentationCheck>,
}

impl DocumentationSelection {
    fn value(&self) -> Value {
        json!({"run_id":self.run_id,"task_id":self.task_id,"contract_sha256":self.contract_sha256,
            "task_base":self.task_base,"task_commit":self.task_commit,"head":self.head,
            "policy_sha256":self.policy_sha256,"checks":self.checks,"commands":self.commands})
    }

    fn parse(value: &Value) -> Result<Self, String> {
        let field = |key: &str| {
            value[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("documentation selection missing {key}"))
        };
        if value.as_object().is_none_or(|fields| fields.len() != 9) {
            return Err("documentation selection fields invalid".into());
        }
        Ok(Self {
            run_id: field("run_id")?,
            task_id: field("task_id")?,
            contract_sha256: field("contract_sha256")?,
            task_base: field("task_base")?,
            task_commit: field("task_commit")?,
            head: field("head")?,
            policy_sha256: field("policy_sha256")?,
            checks: serde_json::from_value(value["checks"].clone()).map_err(|e| e.to_string())?,
            commands: serde_json::from_value(value["commands"].clone())
                .map_err(|e| e.to_string())?,
        })
    }
}

impl DocumentationEvidence {
    fn value(&self) -> Value {
        json!({"selection":self.selection.value(),"checks":self.checks.iter().map(|check| json!({"check_id":check.check_id,"command":check.command,"exit_code":check.exit_code,"output":check.output,"output_sha256":check.output_sha256})).collect::<Vec<_>>()})
    }

    fn parse(value: &Value) -> Result<Self, String> {
        if value.as_object().is_none_or(|fields| fields.len() != 2) {
            return Err("documentation evidence fields invalid".into());
        }
        let mut checks = Vec::new();
        for check in value["checks"]
            .as_array()
            .ok_or("documentation checks missing")?
        {
            if check.as_object().is_none_or(|fields| fields.len() != 5) {
                return Err("documentation check fields invalid".into());
            }
            let field = |key: &str| {
                check[key]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("documentation check missing {key}"))
            };
            checks.push(DocumentationCheck {
                check_id: field("check_id")?,
                command: serde_json::from_value(check["command"].clone())
                    .map_err(|e| e.to_string())?,
                exit_code: check["exit_code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok())
                    .ok_or("documentation exit code missing")?,
                output: field("output")?,
                output_sha256: field("output_sha256")?,
            });
        }
        Ok(Self {
            selection: DocumentationSelection::parse(&value["selection"])?,
            checks,
        })
    }
}

fn store(repo: &Path) -> Result<pipeline::report::EvidenceStore, String> {
    let common = super::usage::git_common_dir_in(repo).map_err(|e| e.to_string())?;
    pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())
}

fn scope_root(repo: &Path, prompt: &Path) -> Option<std::path::PathBuf> {
    let scope = prompt.file_name()?.to_str()?.strip_suffix(".prompt.md")?;
    if scope.is_empty()
        || !scope
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
    {
        return None;
    }
    Some(repo.join(".dev/pipeline").join(scope))
}

fn status_commit(text: &str, field: &str) -> Option<String> {
    let status = text.split_once("## Status")?.1.split("\n## ").next()?;
    let values: Vec<_> = status
        .lines()
        .filter_map(|line| line.trim().strip_prefix(field).map(str::trim))
        .collect();
    (values.len() == 1).then(|| values[0].to_owned())
}

fn resolve_commit(repo: &Path, revision: &str) -> Option<String> {
    if revision.is_empty() || revision.starts_with('-') {
        return None;
    }
    let value = git_text(
        repo,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
    )?;
    let value = value.trim();
    (value.len() == 40 && value.bytes().all(|ch| ch.is_ascii_hexdigit())).then(|| value.to_owned())
}

fn resolve_tree(repo: &Path, revision: &str) -> Option<String> {
    if revision.is_empty() || revision.starts_with('-') {
        return None;
    }
    let value = git_text(
        repo,
        &["rev-parse", "--verify", &format!("{revision}^{{tree}}")],
    )?;
    let value = value.trim();
    (value.len() == 40 && value.bytes().all(|ch| ch.is_ascii_hexdigit())).then(|| value.to_owned())
}

fn documentation_task_checks(
    text: &str,
    task: &str,
    config: &DocumentationConfig,
    claims_path: Option<&str>,
) -> Option<Vec<String>> {
    let declarations = verification_declarations(text);
    let (_, detail) = declarations.tasks.iter().find(|(id, _)| id == task)?;
    if required_verification_layers(detail).as_deref() != Some(&["contract-doc"][..])
        || verification_map_checks(text)
            .iter()
            .any(|check| check.state != CheckState::Pass)
        || declared_commands(&task_field(detail, "Acceptance").join("\n"), true).as_ref()
            != Some(&config.commands)
    {
        return None;
    }
    let files = declared_paths(text, task, detail)?;
    if files.iter().any(|path| {
        claims_path != Some(path.as_str())
            && !config
                .paths
                .iter()
                .any(|scope| documentation_path_matches(scope, path))
    }) {
        return None;
    }
    let map: Vec<_> = declarations
        .map_rows
        .iter()
        .skip(1)
        .filter(|row| row.first().is_some_and(|id| id == task))
        .collect();
    if map.is_empty()
        || map.iter().any(|row| {
            row.get(1).map(String::as_str) != Some("contract-doc")
                || row
                    .get(2)
                    .and_then(|value| declared_commands(value, false))
                    .as_ref()
                    != Some(&config.commands)
        })
    {
        return None;
    }
    let mut checks = Vec::new();
    for row in scan_test_plan_rows(text) {
        let tasks = strict_covered_task_ids(&row.covers_cell).ok()?;
        if tasks.iter().any(|id| id == task) {
            if !matches!(row.type_cell.as_str(), "documentation" | "grep" | "manual")
                || row.id_cell.is_empty()
                || checks.contains(&row.id_cell)
            {
                return None;
            }
            checks.push(row.id_cell);
        }
    }
    (!checks.is_empty()).then_some(checks)
}

struct WorkflowScope<'a> {
    prompt_path: &'a str,
    source_path: &'a str,
    prompt_snapshot: &'a str,
    source_snapshot: &'a str,
    /// The claims table of the plan, when the route that reads this scope checks its claims.
    claims_path: Option<&'a str>,
}

fn workflow_change_is_safe(
    repo: &Path,
    base: &str,
    end: &str,
    path: &str,
    workflow: &WorkflowScope<'_>,
) -> bool {
    // The table changes with the documents of the plan, so it has no fixed content.
    if workflow.claims_path == Some(path) {
        return true;
    }
    let snapshot = if path == workflow.prompt_path {
        workflow.prompt_snapshot
    } else if path == workflow.source_path {
        workflow.source_snapshot
    } else {
        return false;
    };
    let Some(after) = git_text(repo, &["show", &format!("{end}:{path}")]) else {
        return false;
    };
    let before = git_text(repo, &["show", &format!("{base}:{path}")]);
    if before.is_none()
        && git_text(repo, &["ls-tree", "-z", base, "--", path]).is_none_or(|tree| !tree.is_empty())
    {
        return false;
    }
    let expected = pipeline::task_spec::immutable_task_digest(snapshot);
    pipeline::task_spec::immutable_task_digest(&after) == expected
        && before
            .as_ref()
            .is_none_or(|before| pipeline::task_spec::immutable_task_digest(before) == expected)
}

fn safe_diff(
    repo: &Path,
    base: &str,
    end: &str,
    config: &DocumentationConfig,
    workflow: &WorkflowScope<'_>,
) -> bool {
    if super::report_capture::verified_cleanup_diff(repo, base, end) {
        return true;
    }
    if committed_documentation_diff_is_safe(repo, base, end, config) {
        return true;
    }
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "-M",
            "-C",
            base,
            end,
            "--",
        ])
        .output();
    output.is_ok_and(|result| {
        result.status.success()
            && raw_diff_is_safe(&result.stdout, |path| {
                config
                    .paths
                    .iter()
                    .any(|scope| documentation_path_matches(scope, path))
                    || workflow_change_is_safe(repo, base, end, path, workflow)
            })
    })
}

fn safe_history(
    repo: &Path,
    base: &str,
    end: &str,
    config: &DocumentationConfig,
    workflow: &WorkflowScope<'_>,
) -> bool {
    if git_text(repo, &["merge-base", "--is-ancestor", base, end]).is_none() {
        return false;
    }
    let Some(commits) = git_text(repo, &["rev-list", "--reverse", &format!("{base}..{end}")])
    else {
        return false;
    };
    for commit in commits.lines() {
        let Some(parents) = git_text(repo, &["rev-list", "--parents", "-n", "1", commit]) else {
            return false;
        };
        for parent in parents.split_whitespace().skip(1) {
            if !safe_diff(repo, parent, commit, config, workflow) {
                return false;
            }
        }
    }
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "-M",
            "-C",
            base,
            end,
            "--",
        ])
        .output();
    output.is_ok_and(|result| result.status.success() && raw_diff_is_safe(&result.stdout, |_| true))
}

pub(crate) fn select_task(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> Option<DocumentationSelection> {
    select_task_at(repo, prompt, text, task, None, false)
}

fn select_task_at(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
    original: Option<&DocumentationSelection>,
    finalizing: bool,
) -> Option<DocumentationSelection> {
    // Only the finalize verification may read a removed run. Task selection drives a live one.
    let read = if finalizing {
        super::pipeline_preflight::read_verification_pin
    } else {
        super::pipeline_preflight::read_pin
    };
    let pin = read(prompt).ok()?;
    let record = store(repo).ok()?.read(&pin.run_id, "run").ok()?;
    if record.source_kind != "run"
        || record.content_hash != digest(&serde_json::to_vec(&record.content).ok()?)
    {
        return None;
    }
    let binding = &record.content["documentation_binding"];
    let bound = |key: &str| binding[key].as_str();
    let base = bound("common_base")?;
    let candidate = bound("candidate_head")?;
    let integration = bound("integration_head")?;
    let head = resolve_commit(repo, "HEAD")?;
    let current_integration = super::integration_branch::resolve(repo, text).ok()?.tip;
    let task_base = resolve_commit(
        repo,
        &original
            .map(|selection| selection.task_base.clone())
            .or_else(|| status_commit(text, "Task Base Commit:"))?,
    )?;
    let task_commit = resolve_commit(
        repo,
        &original
            .map(|selection| selection.task_commit.clone())
            .or_else(|| status_commit(text, "Task Final Commit:"))?,
    )?;
    if original.is_none() && task_commit != head {
        return None;
    }
    let config =
        parse_documentation_config(&std::fs::read_to_string(repo.join(".dev/project.md")).ok()?)?;
    let policy = json!({"paths":config.paths,"command":config.commands});
    let policy_sha256 = digest(&serde_json::to_vec(&policy).ok()?);
    if bound("policy_sha256")? != policy_sha256 {
        return None;
    }
    for revision in [
        base,
        candidate,
        integration,
        &current_integration,
        &task_base,
        &task_commit,
        &head,
    ] {
        let project = git_text(repo, &["show", &format!("{revision}:.dev/project.md")])?;
        if parse_documentation_config(&project).as_ref() != Some(&config) {
            return None;
        }
    }
    let snapshot = bound("prompt_snapshot")?;
    if pipeline::task_spec::immutable_task_digest(snapshot)
        != pipeline::task_spec::immutable_task_digest(text)
    {
        return None;
    }
    let scope = prompt.file_name()?.to_str()?.strip_suffix(".prompt.md")?;
    let prompt_path = format!(".dev/plans/{scope}.prompt.md");
    let source_path = format!(".dev/plans/{scope}.md");
    let claims_path = super::test_engine_selection::selection_claims_path(prompt);
    let workflow = WorkflowScope {
        prompt_path: &prompt_path,
        source_path: &source_path,
        prompt_snapshot: snapshot,
        source_snapshot: bound("source_snapshot")?,
        claims_path: Some(&claims_path),
    };
    let source = std::fs::read_to_string(repo.join(&source_path)).ok()?;
    if pipeline::task_spec::immutable_task_digest(&source)
        != pipeline::task_spec::immutable_task_digest(workflow.source_snapshot)
    {
        return None;
    }
    let checks = documentation_task_checks(text, task, &config, workflow.claims_path)?;
    for (start, end) in [
        (base, candidate),
        (base, integration),
        (base, current_integration.as_str()),
        (candidate, task_base.as_str()),
        (task_base.as_str(), task_commit.as_str()),
    ] {
        if !safe_history(repo, start, end, &config, &workflow) {
            return None;
        }
    }
    let declarations = verification_declarations(text);
    let (_, detail) = declarations.tasks.iter().find(|(id, _)| id == task)?;
    let task_config = DocumentationConfig {
        paths: declared_paths(text, task, detail)?,
        commands: config.commands.clone(),
    };
    if !safe_history(repo, &task_base, &task_commit, &task_config, &workflow) {
        return None;
    }
    let workflow_only = DocumentationConfig {
        paths: Vec::new(),
        commands: config.commands.clone(),
    };
    let tail_config = if finalizing { &config } else { &workflow_only };
    if !safe_history(repo, &task_commit, &head, tail_config, &workflow) {
        return None;
    }
    let dirty = git_text(repo, &["diff", "--name-only", "HEAD", "--"])?;
    if dirty
        .lines()
        .any(|path| path != prompt_path && path != source_path)
    {
        return None;
    }
    let status = git_text(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    if status
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            entry.len() < 4
                || !matches!(entry.as_bytes().get(..3), Some(b" M " | b"M  " | b"MM "))
                || ![prompt_path.as_str(), source_path.as_str()].contains(&&entry[3..])
        })
    {
        return None;
    }
    if [&prompt_path, &source_path].iter().any(|path| {
        !std::fs::symlink_metadata(repo.join(path))
            .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
    }) {
        return None;
    }
    let staged = git_text(
        repo,
        &[
            "diff",
            "--raw",
            "-z",
            "HEAD",
            "--",
            &prompt_path,
            &source_path,
        ],
    )?;
    if staged
        .split('\0')
        .any(|field| field.starts_with(':') && !field.starts_with(":100644 100644 "))
    {
        return None;
    }
    Some(DocumentationSelection {
        run_id: pin.run_id,
        task_id: task.into(),
        contract_sha256: pipeline::task_spec::immutable_task_digest(text),
        task_base,
        head: task_commit.clone(),
        task_commit,
        policy_sha256,
        checks,
        commands: config.commands,
    })
}

fn publish(
    repo: &Path,
    selection: &DocumentationSelection,
    event_id: &str,
    kind: &str,
    content: Value,
) -> Result<(), String> {
    store(repo)?
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: event_id.into(),
            operation_id: event_id.into(),
            run_id: selection.run_id.clone(),
            plan_generation: Some(selection.contract_sha256.clone()),
            task_id: Some(selection.task_id.clone()),
            attempt_id: None,
            parent_attempt_id: None,
            phase: "documentation-verification".into(),
            source_kind: kind.into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 0,
            content_hash: digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
            content,
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn request_checkpoint(
    _custody: &super::pipeline_driver::OperationCustody,
    state: &mut CoordinatorState,
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> Result<bool, String> {
    let Some(selection) = select_task(repo, prompt, text, task) else {
        return Ok(false);
    };
    create_checkpoint(_custody, state, repo, prompt, task, selection)?;
    Ok(true)
}

fn create_checkpoint(
    _custody: &super::pipeline_driver::OperationCustody,
    state: &mut CoordinatorState,
    repo: &Path,
    prompt: &Path,
    task: &str,
    selection: DocumentationSelection,
) -> Result<(), String> {
    #[cfg(test)]
    checkpoint_barrier();
    state.task_id = task.into();
    state.phase = "test".into();
    state
        .checkpoint(
            format!("documentation-{}-{}", task, state.revision),
            CheckpointKind::DocumentationVerification,
            Some(selection.head.clone()),
        )
        .map_err(|e| e.to_string())?;
    let checkpoint = state
        .checkpoint
        .as_ref()
        .ok_or("documentation checkpoint missing")?;
    let action = json!({"action":"orchestrator-documentation-check", "checkpoint":checkpoint, "selection":selection.value()});
    let root = scope_root(repo, prompt).ok_or("invalid documentation scope")?;
    super::pipeline_driver::atomic_write(
        &root.join("documentation-action.json"),
        &serde_json::to_vec_pretty(&action).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    println!("DOCUMENTATION_ACTION: {action}");
    Ok(())
}

#[cfg(test)]
thread_local! {
    static CHECKPOINT_BARRIER: std::cell::RefCell<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn checkpoint_barrier() {
    CHECKPOINT_BARRIER.with(|control| {
        if let Some((reached, release)) = control.borrow_mut().take() {
            reached.send(()).unwrap();
            release.recv().unwrap();
        }
    });
}

fn validate_checks(evidence: &DocumentationEvidence) -> Result<(), String> {
    let expected = &evidence.selection;
    if evidence.checks.len() != expected.checks.len() * expected.commands.len() {
        return Err("documentation check coverage mismatch".into());
    }
    for check in &expected.checks {
        for command in &expected.commands {
            let matches: Vec<_> = evidence
                .checks
                .iter()
                .filter(|result| &result.check_id == check && &result.command == command)
                .collect();
            if matches.len() != 1
                || matches[0].exit_code != 0
                || matches[0].output.is_empty()
                || digest(matches[0].output.as_bytes()) != matches[0].output_sha256
            {
                return Err(
                    "documentation check missing, failed, duplicated, or output hash mismatch"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

/// Fails with every failed row when the claims table of the plan does not hold for the English
/// documents that the task changed. It runs no test, so a cited test holds only with a valid
/// earlier pass.
fn require_documentation_claims(
    repo: &Path,
    prompt: &Path,
    selection: &DocumentationSelection,
) -> Result<(), String> {
    let commit = selection.task_commit.as_str();
    let changed_lines = super::test_engine_selection::selection_claims_changed_lines(
        repo,
        &selection.task_base,
        commit,
    )?;
    if changed_lines.is_empty() {
        return Ok(());
    }
    let read = |path: &str| super::test_engine_selection::selection_claims_file(repo, commit, path);
    let table = read(&super::test_engine_selection::selection_claims_path(prompt))?;
    let scan = table.as_deref().map(scan_claims).unwrap_or_default();
    let mut documents = BTreeMap::new();
    let named = scan.rows.iter().map(|row| &row.document.path);
    for document in named.chain(changed_lines.keys()) {
        if let Some(text) = read(document)? {
            documents.insert(document.clone(), text);
        }
    }
    let cited: Vec<(String, String)> = scan
        .rows
        .iter()
        .filter_map(|row| match &row.proof {
            ClaimProof::Test { package, case } => Some((package.clone(), case.clone())),
            _ => None,
        })
        .collect();
    let reuse = super::test_evidence_query::query_case_reuse(repo, Some(prompt), commit, &cited);
    let reused: BTreeSet<(&str, &str)> = cited
        .iter()
        .zip(&reuse)
        .filter(|(_, reuse)| matches!(reuse, super::test_evidence_query::CaseReuse::Hit(_)))
        .map(|((package, case), _)| (package.as_str(), case.as_str()))
        .collect();
    let report = check_claims(&scan, &documents, &changed_lines, |package, case| {
        if reused.contains(&(package, case)) {
            ProofOutcome::Reused
        } else {
            ProofOutcome::Missing
        }
    });
    if report.failures.is_empty() {
        return Ok(());
    }
    Err(format!(
        "documentation claims check failed: {}",
        report.failures.join("; ")
    ))
}

/// Links accepted documentation evidence into the plan's required chain as a
/// non-model disposition. It invents no model attempt and satisfies no earlier
/// required obligation.
#[allow(clippy::too_many_arguments)]
fn publish_documentation_disposition(
    custody: &super::pipeline_driver::OperationCustody,
    repo: &Path,
    prompt: &Path,
    text: &str,
    state: &CoordinatorState,
    selection: &DocumentationSelection,
    accepted_id: &str,
    accepted_sha256: &str,
) -> Result<(), String> {
    let canonical_repo = std::fs::canonicalize(repo).map_err(|e| e.to_string())?;
    let worktree = super::pipeline_execution::resolve_worktree_root(&canonical_repo);
    let prompt = std::fs::canonicalize(prompt).map_err(|e| e.to_string())?;
    let common_dir = super::usage::git_common_dir_in(&worktree).map_err(|e| e.to_string())?;
    let mut key = super::usage_capture::ChainKey {
        common_dir,
        worktree: super::usage_capture::evidence_path_text(&worktree),
        prompt: super::usage_capture::evidence_path_text(&prompt),
        plan_scope: state.plan_scope.clone(),
        run_id: String::new(),
        scope_kind: "task".into(),
        scope_id: selection.task_id.clone(),
        phase: "test".into(),
    };
    super::usage_capture::publish_pin_binding(custody, &key, &worktree, &selection.run_id)?;
    key.run_id = selection.run_id.clone();
    let facts = super::usage_capture::ChainFacts {
        prompt_sha256: digest(text.as_bytes()),
        commit: selection.head.clone(),
        profile: "codex_stop_v1".into(),
    };
    super::usage_capture::publish_non_model_disposition(
        custody,
        &key,
        &facts,
        &worktree,
        &format!("documentation-{}-{}", selection.task_id, state.revision),
        &super::usage_capture::NonModelDisposition::Documentation {
            accepted_evidence_ref: json!({
                "run_id": selection.run_id, "event_id": accepted_id, "sha256": accepted_sha256
            }),
        },
    )
}

/// Consume a checkpoint receipt with the AUDIT decision of the checkpoint task,
/// so the original transition and its handback replay move the same way.
pub(crate) fn consume_audit_checkpoint(
    state: &mut CoordinatorState,
    repo: &Path,
    prompt_text: &str,
    receipt: CheckpointReceipt,
) -> Result<u64, pipeline::coordinator::CoordinatorError> {
    let decision = super::converge_check::audit_requirement_for(repo, prompt_text, &state.task_id);
    state.consume_checkpoint_receipt_with_audit(receipt, decision.required)
}

pub(crate) fn submit_checkpoint(
    _custody: &super::pipeline_driver::OperationCustody,
    state: &mut CoordinatorState,
    root: &Path,
    receipt: CheckpointReceipt,
    raw: &[u8],
    head: &str,
) -> Result<(), String> {
    let repo = root
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("documentation repository unavailable")?;
    let prompt = repo
        .join(".dev/plans")
        .join(format!("{}.prompt.md", state.plan_scope));
    let text = std::fs::read_to_string(&prompt).map_err(|e| e.to_string())?;
    let selection = select_task(repo, &prompt, &text, &state.task_id)
        .ok_or("documentation selection is no longer eligible")?;
    let value: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let evidence = DocumentationEvidence::parse(&value["documentation"])?;
    if evidence.selection != selection || receipt.commit.as_deref() != Some(head) {
        return Err("documentation evidence binding mismatch".into());
    }
    let checkpoint = state
        .checkpoint
        .clone()
        .ok_or("documentation checkpoint missing")?;
    let mut next = state.clone();
    consume_audit_checkpoint(&mut next, repo, &text, receipt.clone()).map_err(|e| e.to_string())?;
    let content =
        json!({"receipt":receipt,"checkpoint":checkpoint,"documentation":evidence.value()});
    let evidence_id = format!(
        "documentation-{}",
        digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?)
    );
    #[cfg(test)]
    checkpoint_barrier();
    publish(
        repo,
        &selection,
        &evidence_id,
        "orchestrator-check",
        content.clone(),
    )?;
    validate_checks(&evidence)?;
    if !receipt.accepted {
        return Err("documentation checks were not accepted".into());
    }
    require_documentation_claims(repo, &prompt, &selection)?;
    let accepted = json!({"evidence_id":evidence_id,"evidence_sha256":digest(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),"accepted_revision":next.revision,"receipt_id":receipt.receipt_id,"task_commit":selection.task_commit});
    let accepted_id = format!(
        "documentation-accepted-{}-{}",
        selection.task_id, checkpoint.revision
    );
    let accepted_sha256 = digest(&serde_json::to_vec(&accepted).map_err(|e| e.to_string())?);
    publish(
        repo,
        &selection,
        &accepted_id,
        "documentation-accepted",
        accepted,
    )?;
    publish_documentation_disposition(
        _custody,
        repo,
        &prompt,
        &text,
        state,
        &selection,
        &accepted_id,
        &accepted_sha256,
    )?;
    super::pipeline_driver::atomic_write(
        &root
            .join(&selection.task_id)
            .join("documentation-accepted.json"),
        &serde_json::to_vec(&json!({"run_id":selection.run_id,"event_id":accepted_id}))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    *state = next;
    Ok(())
}

pub(crate) fn verified_task(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> Option<Result<String, String>> {
    let root = scope_root(repo, prompt)?;
    let path = root.join(task).join("documentation-accepted.json");
    if !path.exists() {
        let action = std::fs::read(root.join("documentation-action.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        return action
            .filter(|action| action["selection"]["task_id"] == task)
            .map(|_| Err("documentation evidence is missing or failed".into()));
    }
    Some(verify_accepted(
        repo, prompt, text, task, &root, &path, false,
    ))
}

fn documentation_selection_matches(
    current: &DocumentationSelection,
    recorded: &DocumentationSelection,
) -> Result<(), String> {
    if current != recorded {
        return Err("documentation selection changed".into());
    }
    Ok(())
}

/// A file of an accepted task. Only the finalize verification reads it after the live scope is
/// gone.
fn read_acceptance_file(path: &Path, finalizing: bool) -> Result<Vec<u8>, String> {
    if !finalizing {
        return std::fs::read(path).map_err(|e| e.to_string());
    }
    super::report_capture::read_scope_file(path)?
        .ok_or_else(|| "documentation acceptance missing".into())
}

fn verify_accepted(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
    root: &Path,
    path: &Path,
    finalizing: bool,
) -> Result<String, String> {
    let pointer = read_acceptance_file(path, finalizing)?;
    let pointer: Value = serde_json::from_slice(&pointer).map_err(|e| e.to_string())?;
    let read = if finalizing {
        super::pipeline_preflight::read_verification_pin
    } else {
        super::pipeline_preflight::read_pin
    };
    let pin = read(prompt).map_err(|_| "documentation preflight identity unavailable")?;
    if pointer["run_id"] != pin.run_id {
        return Err("foreign documentation run".into());
    }
    let accepted_id = pointer["event_id"]
        .as_str()
        .ok_or("documentation acceptance missing")?;
    let store = store(repo)?;
    let accepted = store
        .read(&pin.run_id, accepted_id)
        .map_err(|e| e.to_string())?;
    if accepted.source_kind != "documentation-accepted"
        || accepted.task_id.as_deref() != Some(task)
        || digest(&serde_json::to_vec(&accepted.content).map_err(|e| e.to_string())?)
            != accepted.content_hash
    {
        return Err("documentation acceptance identity mismatch".into());
    }
    let evidence_id = accepted.content["evidence_id"]
        .as_str()
        .ok_or("documentation evidence id missing")?;
    let record = store
        .read(&pin.run_id, evidence_id)
        .map_err(|e| e.to_string())?;
    let content = &record.content;
    if record.source_kind != "orchestrator-check"
        || record.task_id.as_deref() != Some(task)
        || record.content_hash != digest(&serde_json::to_vec(content).map_err(|e| e.to_string())?)
        || accepted.content["evidence_sha256"] != record.content_hash
    {
        return Err("documentation evidence identity or hash mismatch".into());
    }
    let evidence = DocumentationEvidence::parse(&content["documentation"])?;
    let selection = select_task_at(
        repo,
        prompt,
        text,
        task,
        Some(&evidence.selection),
        finalizing,
    )
    .ok_or("documentation evidence is stale or scope is no longer eligible")?;
    documentation_selection_matches(&selection, &evidence.selection)?;
    if let Some(line) = text.lines().find(|line| {
        pipeline::task_spec::parse_plan_task_bullet(line)
            .is_some_and(|row| row.id == task && row.checked)
    }) {
        let task_commit = super::finalize_check::commit_note_hash(line)
            .and_then(|commit| resolve_commit(repo, &commit));
        if task_commit.as_deref() != Some(&selection.task_commit) {
            return Err("documentation task commit mismatch".into());
        }
    }
    validate_checks(&evidence)?;
    let receipt: CheckpointReceipt =
        serde_json::from_value(content["receipt"].clone()).map_err(|e| e.to_string())?;
    let checkpoint: pipeline::coordinator::SemanticCheckpoint =
        serde_json::from_value(content["checkpoint"].clone()).map_err(|e| e.to_string())?;
    let own_state = root.join("documentation-state.json");
    // The finalize verification asks the archive too, so absence is decided there.
    let state = if finalizing {
        super::report_capture::read_scope_file(&own_state)?
    } else if own_state.exists() {
        Some(std::fs::read(&own_state).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let state = match state {
        Some(bytes) => bytes,
        None => read_acceptance_file(&root.join("coordinator.json"), finalizing)?,
    };
    let state: CoordinatorState = serde_json::from_slice(&state).map_err(|e| e.to_string())?;
    let executable = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| e.to_string())?;
    let worktree = std::fs::canonicalize(repo).map_err(|e| e.to_string())?;
    let current_binding = super::pipeline_driver::coordinator_execution_binding(
        &state.plan_scope,
        &worktree,
        &executable,
    )?;
    if !receipt.accepted
        || checkpoint.kind != CheckpointKind::DocumentationVerification
        || checkpoint.task_id != task
        || checkpoint.phase != "test"
        || checkpoint.consumed_receipt_id.is_some()
        || receipt.checkpoint_id != checkpoint.checkpoint_id
        || receipt.revision != checkpoint.revision
        || receipt.prompt_sha256 != checkpoint.prompt_sha256
        || receipt.execution_binding_sha256 != checkpoint.execution_binding_sha256
        || receipt.commit != checkpoint.commit
        || receipt.commit.as_deref() != Some(&selection.task_commit)
        || state.execution_binding.as_ref() != Some(&current_binding)
        || current_binding.digest().map_err(|e| e.to_string())? != receipt.execution_binding_sha256
        || state
            .consumed_checkpoint_receipts
            .iter()
            .filter(|id| *id == &receipt.receipt_id)
            .count()
            != 1
        || accepted.content["receipt_id"] != receipt.receipt_id
        || accepted.content["task_commit"] != selection.task_commit
        || accepted.content["accepted_revision"].as_u64() != checkpoint.revision.checked_add(1)
        || state.revision
            < accepted.content["accepted_revision"]
                .as_u64()
                .unwrap_or(u64::MAX)
    {
        return Err("documentation consumption binding mismatch".into());
    }
    Ok(format!(
        "documentation-verified: {evidence_id}; receipt: {}; task commit: {}",
        receipt.receipt_id, selection.task_commit
    ))
}

pub(crate) fn direct_test_entry(
    custody: &super::pipeline_driver::OperationCustody,
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> Result<bool, String> {
    if let Some(result) = verified_task(repo, prompt, text, task) {
        if let Ok(evidence) = result {
            if scope_root(repo, prompt)
                .is_some_and(|root| root.join("orchestrator-receipt.json").exists())
            {
                return Err("documentation receipt was already consumed".into());
            }
            println!("{evidence}");
            return Ok(true);
        }
    }
    let Some(selection) = select_task(repo, prompt, text, task) else {
        return Ok(false);
    };
    let root = scope_root(repo, prompt).ok_or("invalid documentation scope")?;
    // Refuse a retired run before any state or action file of this scope changes.
    drop(
        super::report_capture::guard_run_state(
            &root.join("documentation-state.json"),
            Some(&selection.run_id),
        )
        .map_err(|e| e.to_string())?,
    );
    let _lock =
        super::pipeline_driver::EntryLock::acquire(root.join(".documentation-revision-lock"))
            .map_err(|e| e.to_string())?;
    let coordinator = root.join("coordinator.json");
    if coordinator.exists() {
        return Err("documentation TEST must resume through its coordinator checkpoint".into());
    }
    let state_path = root.join("documentation-state.json");
    let mut state = if state_path.exists() {
        serde_json::from_slice::<CoordinatorState>(
            &std::fs::read(&state_path).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?
    } else {
        let scope = root
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid documentation scope")?;
        let mut state = CoordinatorState::new_legacy(scope, digest(text.as_bytes()), task, "test");
        state.profile = pipeline::coordinator::ContinuationProfile::CodexStopV1;
        let executable = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|e| e.to_string())?;
        let worktree = std::fs::canonicalize(repo).map_err(|e| e.to_string())?;
        state
            .guarded_entry(super::pipeline_driver::coordinator_execution_binding(
                scope,
                &worktree,
                &executable,
            )?)
            .map_err(|e| e.to_string())?;
        state
    };
    // A checkpoint of an earlier commit cannot accept the repair, so it is requested again.
    if state.checkpoint.as_ref().is_none_or(|checkpoint| {
        checkpoint.task_id != task
            || checkpoint.consumed_receipt_id.is_some()
            || checkpoint.commit.as_deref() != Some(&selection.head)
    }) {
        request_checkpoint(custody, &mut state, repo, prompt, text, task)?;
        super::report_capture::write_documentation_state(
            &state_path,
            &serde_json::to_vec(&state).map_err(|e| e.to_string())?,
            &selection.run_id,
        )?;
        return Ok(true);
    }
    let receipt_path = root.join("orchestrator-receipt.json");
    let raw = match std::fs::read(&receipt_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            println!(
                "DOCUMENTATION_ACTION: {}",
                std::fs::read_to_string(root.join("documentation-action.json"))
                    .map_err(|e| e.to_string())?
            );
            return Ok(true);
        }
        Err(error) => return Err(error.to_string()),
    };
    let receipt = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    if raw.len() > 64 * 1024 {
        return Err("documentation receipt exceeds size bound".into());
    }
    submit_checkpoint(custody, &mut state, &root, receipt, &raw, &selection.head)?;
    super::report_capture::write_documentation_state(
        &state_path,
        &serde_json::to_vec(&state).map_err(|e| e.to_string())?,
        &selection.run_id,
    )?;
    std::fs::remove_file(receipt_path).map_err(|e| e.to_string())?;
    println!("DOCUMENTATION_VERIFIED: task={task} next={}", state.phase);
    Ok(true)
}

pub(crate) fn require_audit_evidence(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> Result<(), String> {
    match verified_task(repo, prompt, text, task) {
        Some(result) => result.map(|_| ()),
        None if select_task(repo, prompt, text, task).is_some() => {
            Err("documentation verification must pass before AUDIT".into())
        }
        None => Ok(()),
    }
}

/// The one refusal line that every AUDIT entry prints for refused documentation evidence.
pub(crate) fn documentation_audit_refusal_line(reason: &str) -> String {
    format!("gal pipeline: documentation evidence invalid: {reason}")
}

pub(crate) fn terminal_checks(repo: &Path, prompt: &Path, text: &str) -> Vec<CheckOutcome> {
    let declarations = verification_declarations(text);
    super::finalize_check::checked_task_ids(text)
        .into_iter()
        .filter_map(|task| {
            let result = verified_task(repo, prompt, text, &task).map(|result| CheckOutcome {
                name: format!("documentation-{task}"),
                command: None,
                state: if result.is_ok() {
                    CheckState::Pass
                } else {
                    CheckState::Fail
                },
                summary: result.unwrap_or_else(|error| error),
            });
            result.or_else(|| {
                declarations
                    .tasks
                    .iter()
                    .find(|(id, _)| id == &task)
                    .filter(|(_, detail)| {
                        required_verification_layers(detail).as_deref()
                            == Some(&["contract-doc"][..])
                    })
                    .map(|_| super::converge_check::task_test_evidence(repo, prompt, text, &task))
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FinalizeVerificationSelection {
    pub(crate) route: String,
    pub(crate) reason: String,
    /// The fixed common base with the integration branch.
    pub(crate) diff_base: Option<String>,
    /// The declared integration branch name. Its moving tip is not bound.
    pub(crate) integration_branch: String,
    pub(crate) head: Option<String>,
    /// The tree of HEAD.
    pub(crate) tree: Option<String>,
    /// Digest of the raw change list from the fixed base to HEAD, renames included.
    pub(crate) changes_sha256: Option<String>,
    pub(crate) contract_sha256: String,
    pub(crate) commands: Vec<String>,
    /// The entries of `commands` that the documentation config declared at selection time, in
    /// the same order. The review L1 rule cites exactly these.
    pub(crate) documentation_commands: Vec<String>,
    /// Why scoped test selection failed. Finalize then reports a blocker and
    /// never falls back to the declared whole-suite test command.
    pub(crate) test_blocker: Option<String>,
    /// Trigger of the one whole-suite run this selection requires, if any.
    pub(crate) full_suite: Option<String>,
    /// The test engine units of this selection, when it declares test commands.
    pub(crate) test_units: Option<super::finalize_scope::TestUnitDigest>,
    /// The number of the finalize round to run or to replay. None without a round.
    pub(crate) round: Option<u32>,
    /// The blocker of the round ledger that stops finalize before any test unit.
    pub(crate) test_stop: Option<String>,
}

impl FinalizeVerificationSelection {
    pub(crate) fn binding(&self) -> String {
        // The integration branch tip is deliberately absent. Other work may
        // land on that branch during the gate, and finalize checks the moved
        // tip when it merges the branch into the feature branch.
        let mut binding = json!({"route":self.route,"reason":self.reason,
            "integration_branch":self.integration_branch,"diff_base":self.diff_base,
            "head":self.head,"tree":self.tree,
            "contract_sha256":self.contract_sha256,"commands":self.commands,
            "documentation_commands":self.documentation_commands});
        if let Some(blocker) = &self.test_blocker {
            binding["test_blocker"] = blocker.clone().into();
        }
        if let Some(trigger) = &self.full_suite {
            binding["full_suite"] = trigger.clone().into();
        }
        if let Some(units) = &self.test_units {
            binding["test_units"] = json!({"count":units.count,"sha256":units.sha256});
        }
        if let Some(round) = self.round {
            binding["round"] = round.into();
        }
        if let Some(stop) = &self.test_stop {
            binding["test_stop"] = stop.clone().into();
        }
        if let Some(changes) = &self.changes_sha256 {
            binding["changes_sha256"] = changes.clone().into();
        }
        binding.to_string()
    }

    pub(crate) fn comparison_range(&self) -> Option<String> {
        Some(format!(
            "{}..{}",
            self.diff_base.as_ref()?,
            self.head.as_ref()?
        ))
    }
}

fn changes_digest(repo: &Path, base: &str, head: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--find-renames",
            base,
            head,
        ])
        .output()
        .ok()?;
    output.status.success().then(|| digest(&output.stdout))
}

pub(crate) fn select_finalize(
    repo: &Path,
    prompt: &Path,
    text: &str,
) -> Result<FinalizeVerificationSelection, String> {
    select_finalize_planned(repo, prompt, text, None).map(|(selection, _)| selection)
}

/// [`select_finalize`] that also returns the engine selection to run. `pinned` repeats what an
/// earlier selection of the same gate read before its tests ran.
pub(crate) fn select_finalize_planned(
    repo: &Path,
    prompt: &Path,
    text: &str,
    pinned: Option<&super::finalize_scope::PlanInputs>,
) -> Result<
    (
        FinalizeVerificationSelection,
        Option<super::finalize_scope::PlannedTests>,
    ),
    String,
> {
    let project =
        std::fs::read_to_string(repo.join(".dev/project.md")).map_err(|error| error.to_string())?;
    super::finalize_check::authoritative_review_command(&project)?;
    let head = resolve_commit(repo, "HEAD");
    let integration_branch = super::integration_branch::declared(text)?;
    // Broken custody of a removed run stops here. It never falls back to program verification.
    if let Some(root) = scope_root(repo, prompt) {
        let receipt = root.join("preflight.receipt.md");
        if !receipt.exists() {
            super::report_capture::archived_handoff_for(&receipt)
                .map_err(|error| format!("archived documentation custody refused: {error}"))?;
        }
    }
    let base = head.as_deref().and_then(|head| {
        super::integration_branch::common_base(repo, &integration_branch, head)
            .and_then(|revision| resolve_commit(repo, &revision))
    });
    let tree = resolve_tree(repo, "HEAD");
    let changes_sha256 = base
        .as_deref()
        .zip(head.as_deref())
        .and_then(|(base, head)| changes_digest(repo, base, head));
    let mut selection = FinalizeVerificationSelection {
        route: "program".into(),
        reason: "documentation eligibility is unproven".into(),
        diff_base: base,
        integration_branch,
        head,
        tree,
        changes_sha256,
        contract_sha256: pipeline::task_spec::immutable_task_digest(text),
        commands: super::finalize_check::locate_authoritative_commands(&project)
            .unwrap_or_default(),
        documentation_commands: Vec::new(),
        test_blocker: None,
        full_suite: None,
        test_units: None,
        round: None,
        test_stop: None,
    };
    match finalize_documentation_commands(repo, prompt, text, &selection) {
        Ok(commands) => {
            selection.route = "documentation".into();
            selection.reason = "full diff, two-sided history, contract, and every task's bound documentation evidence verified".into();
            selection.commands = commands;
        }
        Err(reason) => selection.reason = reason,
    }
    let planned = scope_finalize_tests(repo, prompt, text, &mut selection, pinned);
    let documented: Vec<String> = parse_documentation_config(&project)
        .map(|config| config.commands.iter().map(|c| c.join(" ")).collect())
        .unwrap_or_default();
    selection.documentation_commands = selection
        .commands
        .iter()
        .filter(|command| documented.contains(command))
        .cloned()
        .collect();
    Ok((selection, planned))
}

/// Replace the declared test commands with test engine units. The engine selects the whole suite
/// when `finalize_scope::full_suite_trigger` fires. A selection failure becomes a blocker, never a
/// whole-suite fallback.
fn scope_finalize_tests(
    repo: &Path,
    prompt: &Path,
    text: &str,
    selection: &mut FinalizeVerificationSelection,
    pinned: Option<&super::finalize_scope::PlanInputs>,
) -> Option<super::finalize_scope::PlannedTests> {
    use super::finalize_scope::{is_test_command, plan_tests};
    if !selection.commands.iter().any(|c| is_test_command(c)) {
        return None;
    }
    selection.commands.retain(|c| !is_test_command(c));
    match plan_tests(
        repo,
        prompt,
        text,
        selection.diff_base.as_deref(),
        selection.head.as_deref(),
        pinned,
    ) {
        Ok(planned) => {
            selection.reason = format!("{}; {}", selection.reason, planned.test_reason);
            selection.full_suite = planned.trigger.clone();
            selection.round = planned.round;
            selection.test_stop = planned.stop_message().map(str::to_owned);
            if selection.test_stop.is_none() {
                selection.test_units = Some(planned.test_units());
            }
            Some(planned)
        }
        Err(error) => {
            selection.test_blocker = Some(error);
            None
        }
    }
}

/// The integration side of the two-sided history check, run at the finalize
/// merge step. It proves that `base..tip` on the integration branch changed
/// only documentation in the trusted policy. On success it returns the
/// documentation commands. On failure it returns why program checks apply.
pub(crate) fn integration_history_commands(
    repo: &Path,
    prompt: &Path,
    text: &str,
    branch: &str,
    base: &str,
    tip: &str,
) -> Result<Vec<String>, String> {
    let config = trusted_documentation_config(repo, branch, true)
        .ok_or("documentation configuration is absent, changed, or untrusted")?;
    let pin = super::pipeline_preflight::read_verification_pin(prompt)
        .map_err(|_| "verified preflight unavailable")?;
    let record = store(repo)?
        .read(&pin.run_id, "run")
        .map_err(|error| error.to_string())?;
    if record.source_kind != "run"
        || record.content_hash
            != digest(&serde_json::to_vec(&record.content).map_err(|error| error.to_string())?)
    {
        return Err("preflight record identity mismatch".into());
    }
    let binding = &record.content["documentation_binding"];
    let bound = |key: &str| {
        binding[key]
            .as_str()
            .ok_or_else(|| format!("preflight {key} unavailable"))
    };
    let root = scope_root(repo, prompt).ok_or("invalid prompt scope")?;
    let scope = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid prompt scope")?;
    let prompt_path = format!(".dev/plans/{scope}.prompt.md");
    let source_path = format!(".dev/plans/{scope}.md");
    let workflow = WorkflowScope {
        prompt_path: &prompt_path,
        source_path: &source_path,
        prompt_snapshot: bound("prompt_snapshot")?,
        source_snapshot: bound("source_snapshot")?,
        claims_path: None,
    };
    if pipeline::task_spec::immutable_task_digest(text)
        != pipeline::task_spec::immutable_task_digest(workflow.prompt_snapshot)
    {
        return Err("plan contract differs from preflight".into());
    }
    if !safe_history(repo, base, tip, &config, &workflow) {
        return Err(format!(
            "integration history {base}..{tip} contains program changes"
        ));
    }
    Ok(config
        .commands
        .iter()
        .map(|command| command.join(" "))
        .collect())
}

fn finalize_documentation_commands(
    repo: &Path,
    prompt: &Path,
    text: &str,
    selection: &FinalizeVerificationSelection,
) -> Result<Vec<String>, String> {
    let base = selection
        .diff_base
        .as_deref()
        .ok_or("fixed diff base unavailable")?;
    let head = selection.head.as_deref().ok_or("HEAD unavailable")?;
    if !git_text(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .is_some_and(|status| status.is_empty())
    {
        return Err("uncommitted changes require full verification".into());
    }
    let config = trusted_documentation_config(repo, &selection.integration_branch, false)
        .ok_or("documentation configuration is absent, changed, or untrusted")?;
    let pin = super::pipeline_preflight::read_verification_pin(prompt)
        .map_err(|_| "verified preflight unavailable")?;
    let record = store(repo)?
        .read(&pin.run_id, "run")
        .map_err(|error| error.to_string())?;
    if record.source_kind != "run"
        || record.content_hash
            != digest(&serde_json::to_vec(&record.content).map_err(|error| error.to_string())?)
    {
        return Err("preflight record identity mismatch".into());
    }
    let binding = &record.content["documentation_binding"];
    let bound = |key: &str| {
        binding[key]
            .as_str()
            .ok_or_else(|| format!("preflight {key} unavailable"))
    };
    let root = scope_root(repo, prompt).ok_or("invalid prompt scope")?;
    let scope = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid prompt scope")?;
    let prompt_path = format!(".dev/plans/{scope}.prompt.md");
    let source_path = format!(".dev/plans/{scope}.md");
    let workflow = WorkflowScope {
        prompt_path: &prompt_path,
        source_path: &source_path,
        prompt_snapshot: bound("prompt_snapshot")?,
        source_snapshot: bound("source_snapshot")?,
        claims_path: None,
    };
    if pipeline::task_spec::immutable_task_digest(text)
        != pipeline::task_spec::immutable_task_digest(workflow.prompt_snapshot)
        || std::fs::read_to_string(repo.join(&source_path))
            .ok()
            .is_none_or(|source| {
                pipeline::task_spec::immutable_task_digest(&source)
                    != pipeline::task_spec::immutable_task_digest(workflow.source_snapshot)
            })
    {
        return Err("plan contract differs from preflight".into());
    }
    // The integration side of history is checked at the merge step, where
    // `integration_history_commands` covers whatever the branch received.
    for (start, end) in [
        (base, head),
        (bound("common_base")?, bound("candidate_head")?),
    ] {
        if !safe_history(repo, start, end, &config, &workflow) {
            return Err("full diff or two-sided history contains unproven changes".into());
        }
    }
    let tasks = verification_declarations(text).tasks;
    let checked = super::finalize_check::checked_task_ids(text);
    if tasks.is_empty() || tasks.len() != checked.len() {
        return Err("all tasks must be completed and documentation verified".into());
    }
    for (task, _) in tasks {
        if !checked.contains(&task)
            || documentation_task_checks(text, &task, &config, None).is_none()
        {
            return Err(format!(
                "{task}: behavior or incomplete documentation contract"
            ));
        }
        verify_accepted(
            repo,
            prompt,
            text,
            &task,
            &root,
            &root.join(&task).join("documentation-accepted.json"),
            true,
        )
        .map_err(|error| format!("{task}: {error}"))?;
    }
    Ok(config
        .commands
        .iter()
        .map(|command| command.join(" "))
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocumentationConfig {
    pub(crate) paths: Vec<String>,
    pub(crate) commands: Vec<Vec<String>>,
}

pub(crate) fn portable_command(command: &str) -> Option<Vec<String>> {
    let words: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
    if words.is_empty()
        || words[0].contains('=')
        || matches!(
            words[0].to_ascii_lowercase().as_str(),
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "while"
                | "until"
                | "do"
                | "done"
                | "case"
                | "esac"
                | "in"
                | "function"
                | "select"
                | "return"
                | "exit"
                | "break"
                | "continue"
                | "goto"
                | "call"
                | "rem"
                | "set"
                | "export"
                | "unset"
                | "cd"
                | "pushd"
                | "popd"
                | ":"
                | "."
                | "source"
                | "eval"
                | "exec"
        )
        || !command.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, ' ' | '\t')
                || matches!(ch, '-' | '_' | '.' | '/' | ':' | '=' | ',' | '+')
        })
    {
        return None;
    }
    Some(words)
}

/// Trusted documentation commands from the worktree policy, as argv. A code
/// span is trusted only when its full argv equals one of them.
pub(crate) fn trusted_proof_command_predicate(repo_root: &Path) -> impl Fn(&str) -> bool {
    let commands: Vec<Vec<String>> = std::fs::read_to_string(repo_root.join(".dev/project.md"))
        .ok()
        .and_then(|project| parse_documentation_config(&project))
        .map(|config| config.commands)
        .unwrap_or_default();
    move |raw: &str| portable_command(raw).is_some_and(|argv| commands.contains(&argv))
}

/// `text` with each same-line code span that a trusted proof command covers
/// replaced by its plain text. Plain text yields no backtick path, so the span
/// leaves every consumer set. Spans are scanned as `backtick_paths` scans them.
pub(crate) fn without_trusted_proof_spans(repo_root: &Path, text: &str) -> String {
    strip_trusted_code_spans(text, &trusted_proof_command_predicate(repo_root))
}

fn strip_trusted_code_spans(text: &str, trusted: &dyn Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let after_open = &rest[open + 1..];
        match after_open.find(['`', '\n', '\r']) {
            Some(rel) if after_open[rel..].starts_with('`') => {
                let raw = &after_open[..rel];
                out.push_str(&rest[..open]);
                if trusted(raw) {
                    out.push_str(raw);
                } else {
                    out.push_str(&rest[open..open + rel + 2]);
                }
                rest = &after_open[rel + 1..];
            }
            Some(rel) => {
                out.push_str(&rest[..open + 1 + rel]);
                rest = &after_open[rel..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

fn valid_path(path: &str) -> bool {
    let bare = path.strip_suffix('/').unwrap_or(path);
    !bare.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && !path
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '*' | '?' | '[' | ']'))
        && bare
            .split('/')
            .all(|part| !part.is_empty() && !part.ends_with(['.', ' ']) && part.trim() == part)
}

pub(crate) fn documentation_path_matches(scope: &str, path: &str) -> bool {
    if !valid_path(path) || path.ends_with('/') || !valid_path(scope) || protected_path(path) {
        return false;
    }
    match scope.strip_suffix('/') {
        Some(prefix) => path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/')),
        None => path == scope,
    }
}

fn documentation_diff_is_safe(raw: &[u8], config: &DocumentationConfig) -> bool {
    raw_diff_is_safe(raw, |path| {
        config
            .paths
            .iter()
            .any(|scope| documentation_path_matches(scope, path))
    })
}

pub(crate) fn raw_diff_is_safe(raw: &[u8], path_allowed: impl Fn(&str) -> bool) -> bool {
    if raw.is_empty() {
        return true;
    }
    if raw.last() != Some(&0) {
        return false;
    }
    let mut fields = raw[..raw.len() - 1].split(|byte| *byte == 0);
    while let Some(header) = fields.next() {
        let Ok(header) = std::str::from_utf8(header) else {
            return false;
        };
        let parts: Vec<_> = header.split_ascii_whitespace().collect();
        if parts.len() != 5 || !parts[0].starts_with(':') {
            return false;
        }
        let old_mode = &parts[0][1..];
        let new_mode = parts[1];
        let status = parts[4];
        let path_count = match status.as_bytes().first() {
            Some(b'A') if status == "A" && old_mode == "000000" && new_mode == "100644" => 1,
            Some(b'D') if status == "D" && old_mode == "100644" && new_mode == "000000" => 1,
            Some(b'M') if status == "M" && old_mode == "100644" && new_mode == "100644" => 1,
            Some(b'R' | b'C')
                if status.len() > 1
                    && status[1..].bytes().all(|byte| byte.is_ascii_digit())
                    && old_mode == "100644"
                    && new_mode == "100644" =>
            {
                2
            }
            _ => return false,
        };
        if parts[2].is_empty()
            || parts[3].is_empty()
            || !parts[2].bytes().all(|byte| byte.is_ascii_hexdigit())
            || !parts[3].bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return false;
        }
        for _ in 0..path_count {
            let Some(Ok(path)) = fields.next().map(std::str::from_utf8) else {
                return false;
            };
            if !path_allowed(path) {
                return false;
            }
        }
    }
    true
}

pub(crate) fn committed_documentation_diff_is_safe(
    repo: &Path,
    base: &str,
    end: &str,
    config: &DocumentationConfig,
) -> bool {
    if base.is_empty() || end.is_empty() || base.starts_with('-') || end.starts_with('-') {
        return false;
    }
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "-M",
            "-C",
            base,
            end,
            "--",
        ])
        .output();
    output.is_ok_and(|result| {
        result.status.success() && documentation_diff_is_safe(&result.stdout, config)
    })
}

fn protected_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    lower.split('/').any(|part| {
        part.starts_with('.')
            || matches!(
                part,
                "crates"
                    | "plugins"
                    | "tools"
                    | "scripts"
                    | "packaging"
                    | "src"
                    | "tests"
                    | "test"
                    | "bin"
                    | "node_modules"
                    | "com.github.copilot"
                    | "commands"
                    | "conventions"
                    | "workflows"
                    | "skills"
                    | "agents"
                    | "rules"
            )
    }) || lower.starts_with("docs/structure/")
        || lower == "docs/glossary.md"
        || matches!(
            file,
            "cargo.toml"
                | "cargo.lock"
                | "package.json"
                | "package-lock.json"
                | "agents.md"
                | "claude.md"
                | "gemini.md"
                | "copilot-instructions.md"
                | "skill.md"
                | "skill.template.md"
                | "config.json"
                | "makefile"
                | "dockerfile"
                | "cmakelists.txt"
                | "requirements.txt"
                | "go.mod"
                | "go.sum"
        )
        || [
            ".rs", ".toml", ".json", ".jsonl", ".ndjson", ".yaml", ".yml", ".js", ".mjs", ".ts",
            ".sh", ".ps1", ".exe", ".py", ".pyi", ".c", ".h", ".cpp", ".hpp", ".cs", ".csproj",
            ".sln", ".java", ".kt", ".go", ".rb", ".php", ".swift", ".dart", ".vue", ".svelte",
            ".jsx", ".tsx", ".cjs", ".mts", ".cts", ".bat", ".cmd", ".psm1", ".psd1", ".ini",
            ".cfg", ".conf", ".lock", ".sql", ".proto", ".wasm", ".dll", ".so",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

pub(crate) fn parse_documentation_config(project: &str) -> Option<DocumentationConfig> {
    let after = project.split_once("<!-- gal:authoritative-check -->")?.1;
    let json = after.split_once("```json")?.1.split_once("```")?.0;
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let scope = value.get("documentation")?.as_object()?;
    if scope.len() != 2 {
        return None;
    }
    let paths = scope.get("paths")?.as_array()?;
    let commands = scope.get("command")?.as_array()?;
    if paths.is_empty() || commands.is_empty() {
        return None;
    }
    let paths: Vec<String> = paths
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    if paths
        .iter()
        .any(|path| !valid_path(path) || (!path.ends_with('/') && protected_path(path)))
        || paths.iter().collect::<BTreeSet<_>>().len() != paths.len()
    {
        return None;
    }
    let commands: Vec<Vec<String>> = commands
        .iter()
        .map(|value| portable_command(value.as_str()?))
        .collect::<Option<_>>()?;
    if commands.iter().collect::<BTreeSet<_>>().len() != commands.len() {
        return None;
    }
    Some(DocumentationConfig { paths, commands })
}

fn git_text(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(repo_root)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    String::from_utf8(output.stdout).ok()
}

/// The documentation policy, trusted only when it is identical at the fixed
/// base, at HEAD, and in the worktree. `include_tip` also requires it at the
/// integration branch tip. Finalize passes `false` because that tip may move
/// during the gate. The merge step checks the incoming history instead.
pub(crate) fn trusted_documentation_config(
    repo_root: &Path,
    integration_branch: &str,
    include_tip: bool,
) -> Option<DocumentationConfig> {
    let current = std::fs::read_to_string(repo_root.join(".dev/project.md")).ok()?;
    let config = parse_documentation_config(&current)?;
    let head = resolve_commit(repo_root, "HEAD")?;
    let base = super::integration_branch::common_base(repo_root, integration_branch, &head)?;
    git_text(repo_root, &["merge-base", "--is-ancestor", &base, "HEAD"])?;
    let tip = if include_tip {
        Some(super::integration_branch::branch_tip(repo_root, integration_branch).ok()?)
    } else {
        None
    };
    for revision in [Some(base.as_str()), Some("HEAD"), tip.as_deref()]
        .into_iter()
        .flatten()
    {
        let project = git_text(repo_root, &["show", &format!("{revision}:.dev/project.md")])?;
        if parse_documentation_config(&project)? != config {
            return None;
        }
    }
    Some(config)
}

fn task_field(detail: &[&str], field: &str) -> Vec<String> {
    super::cargo_test_commands::task_commands(&detail.join("\n"), field)
}

fn inline_values(text: &str) -> Option<Vec<String>> {
    let parts: Vec<_> = text.split('`').collect();
    if parts.len().is_multiple_of(2) {
        return None;
    }
    Some(
        parts
            .iter()
            .skip(1)
            .step_by(2)
            .map(|part| (*part).to_owned())
            .collect(),
    )
}

fn declared_commands(text: &str, allow_prose: bool) -> Option<Vec<Vec<String>>> {
    let values = if text.contains('`') {
        let outside = text.split('`').step_by(2).collect::<Vec<_>>().join(" ");
        if outside
            .chars()
            .any(|ch| matches!(ch, '&' | '|' | ';' | '>' | '<' | '$' | '%' | '\\'))
            || (!allow_prose && !outside.chars().all(|ch| ch.is_whitespace() || ch == ','))
        {
            return None;
        }
        inline_values(text)?
    } else {
        vec![text.trim().to_string()]
    };
    if values.is_empty() {
        return None;
    }
    values.iter().map(|value| portable_command(value)).collect()
}

/// The task's canonical `**Files**` paths, for the documentation route only.
///
/// The route refuses more than the parser does: the field may hold nothing but
/// path spans, no path may repeat, no entry may use braces, and every span must
/// be exactly one parsed path.
fn declared_paths(plan: &str, task: &str, detail: &[&str]) -> Option<Vec<String>> {
    let paths = pipeline::task_spec::parse_plan_task_files(plan, task).ok()?;
    let text = task_field(detail, "Files").join("\n");
    if !text.split('`').step_by(2).all(|part| {
        part.chars()
            .all(|ch| ch.is_whitespace() || matches!(ch, ',' | '-'))
    }) {
        return None;
    }
    let spans = inline_values(&text)?;
    if spans.iter().collect::<BTreeSet<_>>().len() != spans.len()
        || spans.iter().any(|span| span.contains('{'))
        || spans != paths
    {
        return None;
    }
    Some(paths)
}

fn baseline_outcome(state: CheckState, summary: String) -> CheckOutcome {
    CheckOutcome {
        name: "baseline-verification".into(),
        command: None,
        state,
        summary,
    }
}

pub(crate) fn refining_baseline_checks(plan: &str, repo_root: &Path) -> Vec<CheckOutcome> {
    let program_route = |reason: String| {
        let mut checks = vec![baseline_outcome(
            CheckState::Pass,
            format!(
                "route: program; {reason}; select explicit Baseline fields only, without execution"
            ),
        )];
        let mut seen = BTreeSet::new();
        for (id, detail) in verification_declarations(plan).tasks {
            let lines = task_field(&detail, "Baseline");
            let parsed = match super::cargo_test_commands::parse_acceptance(&lines) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return vec![baseline_outcome(
                        CheckState::Fail,
                        format!("route: blocked; {id} Baseline: {error}"),
                    )]
                }
            };
            for command in parsed {
                let argv: Vec<_> = std::iter::once("cargo".to_owned())
                    .chain(command.argv)
                    .collect();
                if seen.insert(argv.clone()) {
                    checks.push(CheckOutcome {
                        name: format!("baseline-command-{}", seen.len()),
                        command: Some(argv.join(" ")),
                        state: CheckState::Pass,
                        summary: format!(
                            "selected {id} Baseline only; execution evidence required separately"
                        ),
                    });
                }
            }
            for line in lines {
                let candidates = if line.contains('`') {
                    match inline_values(&line) {
                        Some(values) => values,
                        None => {
                            return vec![baseline_outcome(
                                CheckState::Fail,
                                format!("route: blocked; {id} malformed Baseline command"),
                            )]
                        }
                    }
                } else if line.starts_with("cargo ")
                    || line.starts_with("rtk ")
                    || line.starts_with("node ")
                {
                    vec![line]
                } else {
                    Vec::new()
                };
                for candidate in candidates {
                    if candidate.starts_with("cargo test")
                        || candidate.starts_with("rtk cargo test")
                    {
                        continue;
                    }
                    let Some(argv) = portable_command(&candidate) else {
                        return vec![baseline_outcome(
                            CheckState::Fail,
                            format!("route: blocked; {id} Baseline has unsupported command syntax"),
                        )];
                    };
                    if !seen.insert(argv.clone()) {
                        continue;
                    }
                    checks.push(CheckOutcome {
                        name: format!("baseline-command-{}", seen.len()),
                        command: Some(argv.join(" ")),
                        state: CheckState::Pass,
                        summary: format!(
                            "selected {id} Baseline only; execution evidence required separately"
                        ),
                    });
                }
            }
        }
        checks
    };
    let Some(config) = super::integration_branch::declared(plan)
        .ok()
        .and_then(|branch| trusted_documentation_config(repo_root, &branch, true))
    else {
        return program_route(
            "documentation config is absent, invalid, changed, or untrusted".into(),
        );
    };
    let declarations = verification_declarations(plan);
    if declarations.tasks.is_empty() {
        return program_route("no task declarations".into());
    }
    let map_checks = verification_map_checks(plan);
    let test_rows = scan_test_plan_rows(plan);
    if let Some(row) = test_rows
        .iter()
        .find(|row| strict_covered_task_ids(&row.covers_cell).is_err())
    {
        return program_route(format!(
            "Test Plan Covers is missing or invalid at line {}",
            row.line
        ));
    }
    let mut reasons = Vec::new();
    let mut conflicts = Vec::new();
    for (id, detail) in &declarations.tasks {
        if required_verification_layers(detail).as_deref() != Some(&["contract-doc"][..]) {
            reasons.push(format!(
                "{id}: Verification Impact is missing, invalid, or declares behavior"
            ));
            continue;
        }
        let covering: Vec<_> = test_rows
            .iter()
            .filter(|row| {
                strict_covered_task_ids(&row.covers_cell).is_ok_and(|tasks| tasks.contains(id))
            })
            .collect();
        if covering.is_empty()
            || covering
                .iter()
                .any(|row| !matches!(row.type_cell.as_str(), "documentation" | "grep" | "manual"))
        {
            reasons.push(format!(
                "{id}: Test Plan coverage is missing or requires behavior verification"
            ));
            continue;
        }
        let files = declared_paths(plan, id, detail).unwrap_or_default();
        if files.is_empty()
            || files.iter().any(|path| {
                !config
                    .paths
                    .iter()
                    .any(|scope| documentation_path_matches(scope, path))
            })
        {
            reasons.push(format!(
                "{id}: Files are missing or outside trusted documentation scope"
            ));
            continue;
        }
        if map_checks
            .iter()
            .any(|check| check.state != CheckState::Pass)
        {
            reasons.push(format!("{id}: Verification Map is missing or invalid"));
            continue;
        }
        if declarations.map_rows.iter().skip(1).any(|row| {
            row.first() == Some(id) && row.get(1).is_some_and(|layer| layer != "contract-doc")
        }) {
            reasons.push(format!(
                "{id}: Verification Map declares behavior verification"
            ));
            continue;
        }
        let acceptance = task_field(detail, "Acceptance").join("\n");
        if acceptance.trim().is_empty() {
            reasons.push(format!("{id}: Acceptance commands are missing"));
            continue;
        }
        let acceptance_commands = declared_commands(&acceptance, true);
        if acceptance_commands.as_ref() != Some(&config.commands) {
            conflicts.push(format!("{id}: Acceptance commands must match documentation.command using portable arguments"));
        }
        for row in declarations.map_rows.iter().skip(1).filter(|row| {
            row.first() == Some(id) && row.get(1).is_some_and(|layer| layer == "contract-doc")
        }) {
            if declared_commands(&row[2], false).as_ref() != Some(&config.commands) {
                conflicts.push(format!("{id}: Verification Map Proof Command for contract-doc must match documentation.command using portable arguments"));
            }
        }
    }
    if !conflicts.is_empty() {
        return vec![baseline_outcome(
            CheckState::Fail,
            format!("route: blocked; {}", conflicts.join("; ")),
        )];
    }
    if !reasons.is_empty() {
        return program_route(reasons.join("; "));
    }
    let mut checks = vec![baseline_outcome(CheckState::Pass,
        "route: documentation; trusted config, Verification Impact, Files, Test Plan, Acceptance, and Verification Map agree; commands selected only, not executed".into())];
    checks.extend(config.commands.iter().enumerate().map(|(index, command)| {
        CheckOutcome {
            name: format!("baseline-command-{}", index + 1),
            command: Some(command.join(" ")),
            state: CheckState::Pass,
            summary:
                "selected documentation baseline command; execution evidence is required separately"
                    .into(),
        }
    }));
    checks
}

#[cfg(test)]
mod selection_changes_tests {
    use super::*;

    #[test]
    fn selection_binding_carries_the_digest_of_the_changes() {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(repo.path())
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.path().join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        git(&["tag", "base"]);
        std::fs::write(repo.path().join("a.txt"), "two\n").unwrap();
        git(&["commit", "-qam", "edit"]);
        let edited = changes_digest(repo.path(), "base", "HEAD").unwrap();
        git(&["mv", "a.txt", "b.txt"]);
        git(&["commit", "-qm", "rename"]);
        let renamed = changes_digest(repo.path(), "base", "HEAD").unwrap();
        assert_ne!(edited, renamed);
        assert!(changes_digest(repo.path(), "absent", "HEAD").is_none());

        let selection = FinalizeVerificationSelection {
            route: "program".into(),
            reason: String::new(),
            diff_base: None,
            integration_branch: "main".into(),
            head: None,
            tree: None,
            changes_sha256: Some(renamed.clone()),
            contract_sha256: String::new(),
            commands: Vec::new(),
            documentation_commands: Vec::new(),
            test_blocker: None,
            full_suite: None,
            test_units: None,
            round: None,
            test_stop: None,
        };
        let binding: Value = serde_json::from_str(&selection.binding()).unwrap();
        assert_eq!(binding["changes_sha256"], renamed.as_str());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAIMS_DOCS_PROMPT: &str = ".dev/plans/documentation.prompt.md";
    const CLAIMS_DOCS_TABLE: &str = ".dev/plans/documentation.claims.md";

    fn claims_docs_git(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args([
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "user.name=Fixture",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.hooksPath=no-hooks-here",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn claims_docs_write(repo: &Path, path: &str, text: &str) {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// An unversioned documentation plan with one open task that declares `files`. `base` holds
    /// the files of the base commit beside the plan.
    struct ClaimsDocs {
        dir: tempfile::TempDir,
        task: String,
        text: String,
        base: String,
    }

    impl ClaimsDocs {
        fn claims_docs_open(files: &[&str], base: &[(&str, &str)]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path();
            let task = trusted_proof_fixture::task_id(1);
            let probe = task.replacen('T', "TP", 1);
            let listed = files
                .iter()
                .map(|file| format!("`{file}`"))
                .collect::<Vec<_>>()
                .join(", ");
            let text = format!(
                "# Documentation fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide describes the feature.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: {listed}\n  - **Change**: Update the guide.\n  - **Acceptance**: `node --version`\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | `node --version` | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
            );
            claims_docs_git(repo, &["init", "-q", "-b", "main"]);
            claims_docs_write(repo, ".gitignore", ".dev/pipeline/\ntarget/\n");
            claims_docs_write(
                repo,
                ".dev/project.md",
                "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n",
            );
            claims_docs_write(repo, CLAIMS_DOCS_PROMPT, &text);
            claims_docs_write(repo, ".dev/plans/documentation.md", &text);
            for (path, content) in base {
                claims_docs_write(repo, path, content);
            }
            if repo.join("Cargo.toml").exists() {
                assert!(std::process::Command::new("cargo")
                    .current_dir(repo)
                    .args(["generate-lockfile", "--offline"])
                    .status()
                    .unwrap()
                    .success());
            }
            claims_docs_git(repo, &["add", "-A"]);
            claims_docs_git(repo, &["commit", "-q", "-m", "base"]);
            let base = claims_docs_git(repo, &["rev-parse", "HEAD"]);
            claims_docs_git(repo, &["checkout", "-q", "-b", "documentation"]);
            claims_docs_write(
                repo,
                ".dev/pipeline/documentation/preflight.receipt.md",
                "host: none\ndispatch_mode: routed\nrun_id: documentation-run\n",
            );
            let policy = json!({"paths":["docs/"],"command":[["node","--version"]]});
            let content = json!({"documentation_binding":{"candidate_head":base,"integration_head":base,"common_base":base,"policy_sha256":digest(&serde_json::to_vec(&policy).unwrap()),"prompt_snapshot":text,"source_snapshot":text}});
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            store(repo)
                .unwrap()
                .publish(&pipeline::report::EvidenceRecord {
                    schema_version: 1,
                    event_id: "run".into(),
                    operation_id: "fixture".into(),
                    run_id: "documentation-run".into(),
                    plan_generation: None,
                    task_id: None,
                    attempt_id: None,
                    parent_attempt_id: None,
                    phase: "pipeline".into(),
                    source_kind: "run".into(),
                    source_version: "1".into(),
                    recorded_at_unix_ms: 0,
                    content_hash: digest(&serde_json::to_vec(&content).unwrap()),
                    content,
                })
                .unwrap();
            Self {
                dir,
                task,
                text,
                base,
            }
        }

        fn claims_docs_root(&self) -> &Path {
            self.dir.path()
        }

        fn claims_docs_prompt(&self) -> std::path::PathBuf {
            self.claims_docs_root().join(CLAIMS_DOCS_PROMPT)
        }

        /// Commits `files` and names the new commit as the Task Final Commit.
        fn claims_docs_commit(&self, files: &[(&str, &str)]) -> String {
            for (path, text) in files {
                claims_docs_write(self.claims_docs_root(), path, text);
                claims_docs_git(self.claims_docs_root(), &["add", "--", path]);
            }
            claims_docs_git(self.claims_docs_root(), &["commit", "-q", "-m", "change"]);
            let head = claims_docs_git(self.claims_docs_root(), &["rev-parse", "HEAD"]);
            std::fs::write(self.claims_docs_prompt(), self.status_text(&head)).unwrap();
            head
        }

        fn status_text(&self, head: &str) -> String {
            self.text
                .replace(
                    "Task Base Commit: pending",
                    &format!("Task Base Commit: {}", self.base),
                )
                .replace(
                    "Task Final Commit: pending",
                    &format!("Task Final Commit: {head}"),
                )
        }

        fn current(&self) -> String {
            std::fs::read_to_string(self.claims_docs_prompt()).unwrap()
        }

        fn claims_docs_eligible(&self) -> bool {
            select_task(
                self.claims_docs_root(),
                &self.claims_docs_prompt(),
                &self.current(),
                &self.task,
            )
            .is_some()
        }

        fn claims_docs_enter(&self) -> Result<bool, String> {
            let custody = super::super::pipeline_driver::OperationCustody::acquire(
                self.claims_docs_root(),
                "documentation",
            )
            .unwrap();
            direct_test_entry(
                &custody,
                self.claims_docs_root(),
                &self.claims_docs_prompt(),
                &self.current(),
                &self.task,
            )
        }

        /// Requests the checkpoint, answers it with passing document checks and submits that.
        fn submit(&self) -> Result<bool, String> {
            assert_eq!(self.claims_docs_enter(), Ok(true));
            let root = self.claims_docs_root().join(".dev/pipeline/documentation");
            let action: Value = serde_json::from_slice(
                &std::fs::read(root.join("documentation-action.json")).unwrap(),
            )
            .unwrap();
            let checkpoint = &action["checkpoint"];
            let output = "documents checked";
            let receipt = json!({"receipt_id":format!("receipt-{}", checkpoint["revision"]),"checkpoint_id":checkpoint["checkpoint_id"],"revision":checkpoint["revision"],"prompt_sha256":checkpoint["prompt_sha256"],"execution_binding_sha256":checkpoint["execution_binding_sha256"],"commit":checkpoint["commit"],"accepted":true,
                "documentation":{"selection":action["selection"],"checks":[{"check_id":action["selection"]["checks"][0],"command":["node","--version"],"exit_code":0,"output":output,"output_sha256":digest(output.as_bytes())}]}});
            std::fs::write(
                root.join("orchestrator-receipt.json"),
                serde_json::to_vec(&receipt).unwrap(),
            )
            .unwrap();
            self.claims_docs_enter()
        }

        fn accepted(&self) -> bool {
            self.claims_docs_root()
                .join(".dev/pipeline/documentation")
                .join(&self.task)
                .join("documentation-accepted.json")
                .exists()
        }

        fn verified(&self) -> Option<Result<String, String>> {
            verified_task(
                self.claims_docs_root(),
                &self.claims_docs_prompt(),
                &self.current(),
                &self.task,
            )
        }
    }

    /// Runs `body` on a new fixture, inside its directory, and restores the process directory
    /// before the fixture is removed.
    fn claims_docs_case(files: &[&str], base: &[(&str, &str)], body: impl FnOnce(&ClaimsDocs)) {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let outside = std::env::current_dir().unwrap();
        let plan = ClaimsDocs::claims_docs_open(files, base);
        std::env::set_current_dir(plan.claims_docs_root()).unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&plan)));
        std::env::set_current_dir(outside).unwrap();
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
    fn claims_docs_table(rows: &[(&str, &str, &str, &str)]) -> String {
        let mut table =
            "| ID | Document | Claim | Code | Proof |\n|---|---|---|---|---|\n".to_owned();
        for (id, range, claim, proof) in rows {
            table.push_str(&format!(
                "| {id} | {range} | {claim} | src/lib.rs | {proof} |\n"
            ));
        }
        table
    }

    #[test]
    fn unified_claims_docs_checkpoint_refuses_every_failed_row_then_accepts_the_repair() {
        let files = ["docs/guide.md", CLAIMS_DOCS_TABLE];
        claims_docs_case(&files, &[("docs/guide.md", "# Guide\n")], |plan| {
            let guide = "# Guide\nIt works.\nIt is fast.\n";
            let table = claims_docs_table(&[(
                "C1",
                "docs/guide.md:2-2",
                "It works.",
                "test: claimed tests::passes",
            )]);
            plan.claims_docs_commit(&[("docs/guide.md", guide), (CLAIMS_DOCS_TABLE, &table)]);
            assert!(plan.claims_docs_eligible());

            assert_eq!(
                plan.submit(),
                Err("documentation claims check failed: \
                     C1: nonexistent test `claimed tests::passes`; \
                     docs/guide.md:3: changed line is not registered"
                    .to_owned())
            );
            assert!(!plan.accepted());
            assert!(matches!(plan.verified(), Some(Err(_))));

            let repaired = claims_docs_table(&[
                ("C1", "docs/guide.md:2-2", "It works.", "rationale: design"),
                (
                    "C2",
                    "docs/guide.md:3-3",
                    "It is fast.",
                    "rationale: design",
                ),
            ]);
            let head = plan.claims_docs_commit(&[(CLAIMS_DOCS_TABLE, &repaired)]);
            assert!(plan.claims_docs_eligible());
            assert_eq!(plan.submit(), Ok(true));
            assert!(plan.accepted());
            let verified = plan.verified().unwrap().unwrap();
            assert!(verified.ends_with(&head), "{verified}");
        });
    }

    #[test]
    fn unified_claims_docs_only_the_table_of_the_plan_keeps_the_checkpoint() {
        let base = [("docs/guide.md", "# Guide\n")];
        let document = [("docs/guide.md", "# Guide\n\n## More\n")];
        for other in [".dev/plans/other.claims.md", ".dev/notes.md"] {
            // The path changes in the history of the task.
            claims_docs_case(&["docs/guide.md"], &base, |plan| {
                plan.claims_docs_commit(&document);
                assert!(plan.claims_docs_eligible());
                plan.claims_docs_commit(&[(other, "changed\n")]);
                assert!(!plan.claims_docs_eligible(), "{other}");
            });
            // The task declares the path and changes only its document.
            claims_docs_case(&["docs/guide.md", other], &base, |plan| {
                plan.claims_docs_commit(&document);
                assert!(!plan.claims_docs_eligible(), "{other}");
            });
        }
    }

    #[test]
    fn unified_claims_docs_only_english_document_changes_are_checked() {
        // The claims step alone is called, because a submit hashes the test program each time.
        let check = |plan: &ClaimsDocs| {
            let (repo, prompt) = (plan.claims_docs_root(), plan.claims_docs_prompt());
            let selection = select_task(repo, &prompt, &plan.current(), &plan.task).unwrap();
            require_documentation_claims(repo, &prompt, &selection)
        };
        // A failing table does not stop a task that changes no English document.
        let table = claims_docs_table(&[("C1", "docs/guide.md:9-9", "Absent.", "rationale: x")]);
        let base = [("docs/guide.rst", "Guide\n"), (CLAIMS_DOCS_TABLE, &table)];
        claims_docs_case(&["docs/guide.rst"], &base, |plan| {
            plan.claims_docs_commit(&[("docs/guide.rst", "Updated guide\n")]);
            assert_eq!(check(plan), Ok(()));
        });

        // An English change without a table fails each changed line.
        let base = [("docs/guide.md", "# Guide\n")];
        claims_docs_case(&["docs/guide.md"], &base, |plan| {
            plan.claims_docs_commit(&[("docs/guide.md", "# Guide\nIt works.\n")]);
            assert_eq!(
                check(plan),
                Err("documentation claims check failed: \
                     docs/guide.md:2: changed line is not registered"
                    .to_owned())
            );
        });
    }
    #[test]
    fn unified_claims_docs_an_earlier_pass_holds_the_cited_row() {
        let lib = [
            "#[cfg(test)]\nmod tests {\n    #[test]\n    ",
            "fn",
            " passes() {}\n}\n",
        ]
        .concat();
        let base = [
            ("docs/guide.md", "# Guide\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"claimed\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            ("src/lib.rs", lib.as_str()),
        ];
        claims_docs_case(&["docs/guide.md", CLAIMS_DOCS_TABLE], &base, |plan| {
            let table = claims_docs_table(&[(
                "C1",
                "docs/guide.md:2-2",
                "It works.",
                "test: claimed tests::passes",
            )]);
            let head = plan.claims_docs_commit(&[
                ("docs/guide.md", "# Guide\nIt works.\n"),
                (CLAIMS_DOCS_TABLE, &table),
            ]);
            let prompt = Path::new(CLAIMS_DOCS_PROMPT);
            // A pass counts for a commit only when the run reads a clean worktree.
            let status = plan.current();
            std::fs::write(plan.claims_docs_prompt(), &plan.text).unwrap();
            let mut selected = super::super::test_engine_selection::Selection::default();
            super::super::test_engine_selection::selection_claims_extend(
                plan.claims_docs_root(),
                Some(prompt),
                &head,
                &mut selected,
            );
            let (_, run) = super::super::test_engine::run_selected(
                plan.claims_docs_root(),
                Some(prompt),
                super::super::test_engine::RunMode::Affected,
                Some(&plan.base),
                Some(&head),
                selected,
                &|_| {},
            )
            .unwrap();
            assert!(run.issues.is_empty(), "{:?}", run.issues);
            std::fs::write(plan.claims_docs_prompt(), status).unwrap();

            assert_eq!(plan.submit(), Ok(true));
            assert!(plan.accepted());
        });
    }
    #[test]
    fn custody_blocks_contender_during_checkpoint_transaction() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().to_path_buf();
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let owner_repo = repo.clone();
        let owner = std::thread::spawn(move || {
            let custody =
                super::super::pipeline_driver::OperationCustody::acquire(&owner_repo, "guide")
                    .unwrap();
            CHECKPOINT_BARRIER
                .with(|control| *control.borrow_mut() = Some((reached_tx, release_rx)));
            let mut state = CoordinatorState::new_legacy("guide", "prompt", "task", "test");
            state.activate_codex_stop_v1("activation".into()).unwrap();
            state
                .guarded_entry(pipeline::coordinator::ExecutionBinding {
                    version: pipeline::coordinator::ExecutionBinding::VERSION,
                    binding_scope: "task".into(),
                    worktree_root: "worktree".into(),
                    executable_path: "executable".into(),
                    executable_sha256: "digest".into(),
                })
                .unwrap();
            let selection = DocumentationSelection {
                run_id: "run".into(),
                task_id: "task".into(),
                contract_sha256: "contract".into(),
                task_base: "base".into(),
                task_commit: "head".into(),
                head: "head".into(),
                policy_sha256: "policy".into(),
                checks: vec![],
                commands: vec![],
            };
            create_checkpoint(
                &custody,
                &mut state,
                &owner_repo,
                &owner_repo.join("guide.prompt.md"),
                "task",
                selection,
            )
            .unwrap();
            state.checkpoint.unwrap()
        });
        reached_rx.recv().unwrap();
        assert!(super::super::pipeline_driver::OperationCustody::acquire(&repo, "guide").is_err());
        assert!(!repo
            .join(".dev/pipeline/guide/documentation-action.json")
            .exists());
        release_tx.send(()).unwrap();
        let checkpoint = owner.join().unwrap();
        assert!(checkpoint.consumed_receipt_id.is_none());
        assert!(repo
            .join(".dev/pipeline/guide/documentation-action.json")
            .is_file());
        assert!(super::super::pipeline_driver::OperationCustody::acquire(&repo, "guide").is_ok());
    }

    #[test]
    fn accepted_documentation_publishes_a_non_model_disposition_and_no_expected() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().to_path_buf();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "fixture@example.invalid"],
            vec!["config", "user.name", "Fixture"],
        ] {
            assert!(std::process::Command::new("git")
                .current_dir(&repo)
                .args(&args)
                .status()
                .unwrap()
                .success());
        }
        let task = format!("T-{:02}", 3);
        let text = format!("## Tasks\n- [ ] {task} — docs\n");
        let prompt = repo.join(".dev/plans/docs.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&prompt, &text).unwrap();
        let selection = DocumentationSelection {
            run_id: "docs-run".into(),
            task_id: task.clone(),
            contract_sha256: "contract".into(),
            task_base: "base".into(),
            task_commit: "head".into(),
            head: "head".into(),
            policy_sha256: "policy".into(),
            checks: vec![],
            commands: vec![],
        };
        publish(
            &repo,
            &selection,
            "documentation-accepted-fixture",
            "documentation-accepted",
            json!({"accepted": true}),
        )
        .unwrap();
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(&repo, "docs").unwrap();
        let state = CoordinatorState::new_legacy("docs", "prompt", &task, "test");
        publish_documentation_disposition(
            &custody,
            &repo,
            &prompt,
            &text,
            &state,
            &selection,
            "documentation-accepted-fixture",
            &digest(br#"{"accepted":true}"#),
        )
        .unwrap();
        drop(custody);
        let common = super::super::usage::git_common_dir_in(&repo).unwrap();
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        let worktree = super::super::usage_capture::evidence_path_text(
            &super::super::pipeline_execution::resolve_worktree_root(
                &std::fs::canonicalize(&repo).unwrap(),
            ),
        );
        let prompt_text = super::super::usage_capture::evidence_path_text(
            &std::fs::canonicalize(&prompt).unwrap(),
        );
        let chains = super::super::usage_capture::read_plan_chains(
            &store,
            "docs-run",
            &worktree,
            &prompt_text,
            &state.plan_scope,
        )
        .unwrap();
        let events = &chains[&(task.clone(), "test".to_string())];
        assert_eq!(events.len(), 1, "no TEST expected record is fabricated");
        assert_eq!(events[0].source_kind, "route-disposition");
        assert_eq!(events[0].content["kind"], "documentation_checkpoint");
        assert_eq!(events[0].content["required"], false);
        assert!(events[0].attempt_id.is_none());
        assert!(events[0].content["expected_event_id"].is_null());
        assert_eq!(
            events[0].content["accepted_evidence_ref"]["event_id"],
            "documentation-accepted-fixture"
        );
        assert!(
            super::super::usage_capture::latest_required(events).is_none(),
            "a documentation disposition is no required model attempt"
        );
    }

    #[test]
    fn legacy_projection_digest_is_judged_mismatched() {
        let task = format!("T-{:02}", 1);
        let text = format!("## Tasks\n- [ ] {task} — guide\n  - **Files**: `docs/guide.rst`\n");
        let current = pipeline::task_spec::immutable_task_digest(&text);
        assert!(current.starts_with("v1:"));
        let legacy = digest(text.as_bytes());
        let make = |contract_sha256: String| DocumentationSelection {
            run_id: "run".into(),
            task_id: "task".into(),
            contract_sha256,
            task_base: "base".into(),
            task_commit: "head".into(),
            head: "head".into(),
            policy_sha256: "policy".into(),
            checks: vec![],
            commands: vec![],
        };
        let err = documentation_selection_matches(&make(current.clone()), &make(legacy))
            .expect_err("an old-format digest is judged mismatched");
        assert_eq!(err, "documentation selection changed");
        assert!(documentation_selection_matches(&make(current.clone()), &make(current)).is_ok());
    }

    #[test]
    fn audit_evidence_reason_gives_the_same_line_for_the_same_reason() {
        let reason = "documentation verification must pass before AUDIT";
        let line = documentation_audit_refusal_line(reason);
        assert_eq!(
            line,
            "gal pipeline: documentation evidence invalid: documentation verification must pass before AUDIT"
        );
        assert_eq!(documentation_audit_refusal_line(reason), line);
    }

    #[test]
    fn raw_diff_requires_safe_modes_and_both_paths() {
        let config = DocumentationConfig {
            paths: vec!["docs/".into()],
            commands: vec![vec!["check".into()]],
        };
        for raw in [
            ":100644 100644 a b M\0docs/guide.rst\0",
            ":100644 100644 a b R100\0docs/old.rst\0docs/new.rst\0",
            ":100644 000000 a 0 D\0docs/old.rst\0",
        ] {
            assert!(documentation_diff_is_safe(raw.as_bytes(), &config));
        }
        for raw in [
            ":100644 100644 a b R100\0docs/old.rst\0src/new.rs\0",
            ":100644 120000 a b M\0docs/guide.rst\0",
            ":100644 100755 a b M\0docs/guide.rst\0",
            ":100644 100644 a b M\0docs/guide.rst",
            ":100644 100644 a b R100\0docs/old.rst\0",
            ":100644 100644 a b X\0docs/guide.rst\0",
        ] {
            assert!(!documentation_diff_is_safe(raw.as_bytes(), &config));
        }
    }

    #[test]
    fn raw_diff_rejects_deleted_paths_outside_documentation_scope() {
        let config = DocumentationConfig {
            paths: vec!["docs/".into()],
            commands: vec![vec!["check".into()]],
        };
        assert!(documentation_diff_is_safe(
            b":100644 000000 a 0 D\0docs/old.rst\0",
            &config
        ));
        assert!(!documentation_diff_is_safe(
            b":100644 000000 a 0 D\0src/reader.rs\0",
            &config
        ));
    }

    #[test]
    fn config_requires_nonempty_unique_portable_values() {
        let project =
            |json: &str| format!("<!-- gal:authoritative-check -->\n```json\n{json}\n```");
        assert!(parse_documentation_config(&project(
            r#"{"documentation":{"paths":["docs/"],"command":["node check.mjs --required"]}}"#
        ))
        .is_some());
        for json in [
            r#"{"documentation":{"paths":[],"command":["node check"]}}"#,
            r#"{"documentation":{"paths":["docs/../src"],"command":["node check"]}}"#,
            r#"{"documentation":{"paths":["docs/","docs/"],"command":["node check"]}}"#,
            r#"{"documentation":{"paths":["docs/"],"command":["node check; echo bad"]}}"#,
        ] {
            assert!(parse_documentation_config(&project(json)).is_none());
        }
    }

    #[test]
    fn paths_use_components_and_exclude_contracts() {
        assert!(documentation_path_matches("docs/", "docs/guide.rst"));
        assert!(!documentation_path_matches("docs/", "docs-other/guide.rst"));
        assert!(!documentation_path_matches(
            "docs/",
            "docs/structure/map.ndjson"
        ));
        assert!(!documentation_path_matches(
            "plugins/",
            "plugins/gal-core/commands/x/SKILL.md"
        ));
        assert!(!documentation_path_matches("README.md", "README.md/other"));
        assert!(documentation_path_matches("README.md", "README.md"));
        assert!(!documentation_path_matches(
            "docs/",
            "docs/README.md/../tool.rs"
        ));
        assert!(!documentation_path_matches("docs/", "docs/src/guide.rst"));
    }

    #[test]
    fn invalid_scope_and_command_arrays_cannot_supply_documentation_config() {
        for path in [
            "",
            "/docs/",
            "C:/docs/",
            "../docs/",
            "docs//",
            "docs/./",
            "docs/../",
            "docs\\guide.rst",
            "docs/ guide.rst",
            "docs/*.rst",
        ] {
            let project = format!(
                "<!-- gal:authoritative-check -->\n```json\n{}\n```",
                serde_json::json!({"documentation":{"paths":[path], "command":["check docs"]}})
            );
            assert!(parse_documentation_config(&project).is_none(), "{path}");
        }
        for commands in [
            serde_json::json!([]),
            serde_json::json!([""]),
            serde_json::json!(["check docs", "check\tdocs"]),
            serde_json::json!([7]),
        ] {
            let project = format!(
                "<!-- gal:authoritative-check -->\n```json\n{}\n```",
                serde_json::json!({"documentation":{"paths":["docs/"], "command":commands}})
            );
            assert!(parse_documentation_config(&project).is_none(), "{commands}");
        }
    }

    #[test]
    fn portable_commands_reject_shell_syntax_and_preserve_arguments() {
        assert_eq!(
            portable_command("node  check.mjs\t--required"),
            Some(vec!["node".into(), "check.mjs".into(), "--required".into()])
        );
        for command in [
            "",
            "node 'check.mjs'",
            "node \"check.mjs\"",
            "check > out",
            "check < in",
            "check | other",
            "check && other",
            "check; other",
            "check $HOME",
            "check %TEMP%",
            "check $(other)",
            "check `other`",
            "check docs\\guide",
            "check\nother",
            "check #comment",
            "check &",
            "CHECK_MODE=docs node check.mjs",
            "for item in docs",
            "exit 0",
            "return 0",
            "cd docs",
            ": docs",
            ". check.sh",
            "EXIT 0",
        ] {
            assert!(portable_command(command).is_none(), "{command}");
        }
        assert!(declared_commands("`check docs` > output", false).is_none());
        assert!(declared_commands("`check docs` && `check docs`", false).is_none());
        assert!(declared_commands("`check docs` trailing words", false).is_none());
    }

    const TRUSTED_PROOF_ARGV: &str = "node tools/writing/check.mjs --required";

    fn trusted_proof_repo(commands: &[&str]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".dev")).unwrap();
        let config = serde_json::json!({"documentation":{"paths":["docs/"], "command": commands}});
        let project = format!("<!-- gal:authoritative-check -->\n```json\n{config}\n```\n");
        std::fs::write(temp.path().join(".dev/project.md"), project).unwrap();
        temp
    }

    #[test]
    fn trusted_proof_command_span_is_stripped_and_plain_line_is_kept() {
        let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
        let predicate = trusted_proof_command_predicate(temp.path());
        assert!(predicate(TRUSTED_PROOF_ARGV));
        let spanned = format!("- Acceptance: `{TRUSTED_PROOF_ARGV}`");
        let plain = format!("- Acceptance: {TRUSTED_PROOF_ARGV}");
        assert_eq!(without_trusted_proof_spans(temp.path(), &spanned), plain);
        assert_eq!(without_trusted_proof_spans(temp.path(), &plain), plain);
        assert!(!without_trusted_proof_spans(temp.path(), &spanned).contains('`'));
    }

    #[test]
    fn trusted_proof_command_mixed_fixture_keeps_normal_and_spaced_paths() {
        let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
        let text = format!(
            "- Files: `crates/a/b.rs`, `docs/my guide.md`, `{TRUSTED_PROOF_ARGV}`\n\
             - Acceptance: `{TRUSTED_PROOF_ARGV}`\n"
        );
        let stripped = without_trusted_proof_spans(temp.path(), &text);
        assert!(stripped.contains("`crates/a/b.rs`"));
        assert!(stripped.contains("`docs/my guide.md`"));
        assert!(!stripped.contains(&format!("`{TRUSTED_PROOF_ARGV}`")));
        assert_eq!(stripped.matches(TRUSTED_PROOF_ARGV).count(), 2);
        assert_eq!(stripped.matches('`').count(), 4);
    }

    #[test]
    fn trusted_proof_command_rejects_untrusted_inputs() {
        let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
        let predicate = trusted_proof_command_predicate(temp.path());
        for untrusted in [
            "node tools/writing/check.mjs --required --extra",
            "node tools/writing/check.mjs --required && node other.mjs",
            "node tools/writing/other.mjs --required",
        ] {
            assert!(!predicate(untrusted), "{untrusted}");
        }
        let missing = tempfile::tempdir().unwrap();
        assert!(!trusted_proof_command_predicate(missing.path())(
            TRUSTED_PROOF_ARGV
        ));
    }

    #[test]
    fn trusted_proof_command_structure_map_stays_protected() {
        let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
        let path = "docs/structure/structure-map.ndjson";
        let text = format!("- Files: `{path}`");
        assert_eq!(without_trusted_proof_spans(temp.path(), &text), text);
        assert!(!documentation_path_matches("docs/", path));
    }

    #[test]
    fn trusted_proof_command_code_task_text_is_unchanged() {
        let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
        let text = "- Acceptance: `cargo test -p gal-cli --bin gal` and `cargo test -p gal-cli`\n";
        assert_eq!(without_trusted_proof_spans(temp.path(), text), text);
    }

    fn declared_from(field: &[&str]) -> Option<Vec<String>> {
        let task = format!("T-{:02}", 1);
        let plan = format!("## Tasks\n- [ ] {task} work\n  {}\n", field.join("\n  "));
        declared_paths(&plan, &task, field)
    }

    #[test]
    fn file_declarations_require_complete_unique_path_spans() {
        assert_eq!(
            declared_from(&["- **Files**:", "  - `docs/guide.rst`, `README.md`"]),
            Some(vec!["docs/guide.rst".into(), "README.md".into()])
        );
        for field in [
            "- **Files**: docs/guide.rst",
            "- **Files**: `docs/guide.rst`, src/main.rs",
            "- **Files**: `docs/guide.rst`, `docs/guide.rst`",
            "- **Files**: `docs/guide.rst",
        ] {
            assert!(declared_from(&[field]).is_none(), "{field}");
        }
    }

    #[test]
    fn canonical_gate_declared_paths_only_refuse_more_than_the_parser() {
        assert_eq!(
            declared_from(&["- **Files**: `docs/guide.rst`"]),
            Some(vec!["docs/guide.rst".into()])
        );
        for field in [
            "- **Files**: `docs/guide.rst`: the guide",
            "- **Files**: `docs/guide.rst`, `docs/guide.rst`",
            "- **Files**: `docs/guide.rst`, `Docs/Guide.rst`",
            "- **Files**: `docs/{guide,other}.rst`",
            "- **Files**: `docs/{guide}.rst`",
            "- **Files**: `docs/{.rst`",
            "- **Files**: ` docs/guide.rst `",
            "- Files: `docs/guide.rst`",
        ] {
            assert!(declared_from(&[field]).is_none(), "{field}");
        }
    }

    #[test]
    fn documentation_config_does_not_replace_legacy_authoritative_commands() {
        let project = "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test --workspace\",\"cargo clippy --workspace\"],\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"node check.mjs\"]}}\n```";
        assert_eq!(
            super::super::finalize_check::locate_authoritative_commands(project),
            Some(vec![
                "cargo test --workspace".into(),
                "cargo clippy --workspace".into()
            ])
        );
        assert_eq!(
            parse_documentation_config(project).unwrap().commands,
            vec![vec!["node".to_string(), "check.mjs".to_string()]]
        );
    }

    /// A guarded documentation run whose one task was accepted through the production checkpoint
    /// flow, then ended as a verified goal and archived.
    struct ArchivedDocsFixture {
        _repo: tempfile::TempDir,
        root: std::path::PathBuf,
        prompt: std::path::PathBuf,
        scope: std::path::PathBuf,
        text: String,
        base: String,
        task: String,
    }

    /// Runs a test body that changes the process directory, under the shared lock, and restores
    /// the directory even when the body panics.
    fn in_restored_directory(body: impl FnOnce()) {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
        std::env::set_current_dir(original).unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    fn archived_docs_git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    impl ArchivedDocsFixture {
        fn accepted_run(outcome: &str) -> Self {
            let repo = tempfile::tempdir().unwrap();
            let root = repo.path().canonicalize().unwrap();
            let root = std::path::PathBuf::from(
                super::super::pipeline_execution::binding_path_text(&root),
            );
            let git = |args: &[&str]| archived_docs_git(&root, args);
            git(&["init", "-q", "-b", "main"]);
            git(&["config", "core.autocrlf", "false"]);
            for directory in [".dev/plans", "docs"] {
                std::fs::create_dir_all(root.join(directory)).unwrap();
            }
            std::fs::write(root.join(".gitignore"), ".dev/pipeline/\n.dev/reports/\n").unwrap();
            std::fs::write(root.join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n").unwrap();
            std::fs::write(root.join("docs/guide.rst"), "Original guide\n").unwrap();
            let task = format!("T-{:02}", 1);
            let probe = task.replacen('T', "TP", 1);
            let text = format!(
                "# Documentation fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide describes the feature.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: `docs/guide.rst`\n  - **Change**: Update the guide.\n  - **Acceptance**: `node --version`\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | `node --version` | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
            );
            let prompt = root.join(".dev/plans/documentation.prompt.md");
            std::fs::write(&prompt, &text).unwrap();
            std::fs::write(prompt.with_file_name("documentation.md"), &text).unwrap();
            git(&["add", "."]);
            git(&["commit", "-q", "-m", "fixture base"]);
            let base = git(&["rev-parse", "HEAD"]);
            git(&["checkout", "-q", "-b", "documentation"]);
            std::fs::write(root.join("docs/guide.rst"), "Updated guide\n").unwrap();
            git(&["add", "docs/guide.rst"]);
            git(&["commit", "-q", "-m", "update guide"]);
            let head = git(&["rev-parse", "HEAD"]);
            let started = text
                .replace(
                    "Task Base Commit: pending",
                    &format!("Task Base Commit: {base}"),
                )
                .replace(
                    "Task Final Commit: pending",
                    &format!("Task Final Commit: {head}"),
                );
            std::fs::write(&prompt, &started).unwrap();
            let scope = root.join(".dev/pipeline/documentation");
            std::fs::create_dir_all(&scope).unwrap();
            let preflight = scope.join("preflight.receipt.md");
            std::fs::write(
                &preflight,
                "run_id: docs-run\nhost: none\ndispatch_mode: routed\n",
            )
            .unwrap();
            let policy = json!({"paths":["docs/"],"command":[["node","--version"]]});
            let content = json!({"git_base":base,"documentation_binding":{"candidate_head":base,
                "integration_head":base,"common_base":base,
                "policy_sha256":digest(&serde_json::to_vec(&policy).unwrap()),
                "prompt_snapshot":text,"source_snapshot":text}});
            store(&root)
                .unwrap()
                .publish(&pipeline::report::EvidenceRecord {
                    schema_version: 1,
                    event_id: "run".into(),
                    operation_id: "fixture".into(),
                    run_id: "docs-run".into(),
                    plan_generation: None,
                    task_id: None,
                    attempt_id: None,
                    parent_attempt_id: None,
                    phase: "pipeline".into(),
                    source_kind: "run".into(),
                    source_version: "1".into(),
                    recorded_at_unix_ms: 0,
                    content_hash: digest(&serde_json::to_vec(&content).unwrap()),
                    content,
                })
                .unwrap();
            std::env::set_current_dir(&root).unwrap();

            let executable = std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .unwrap();
            let binding = super::super::pipeline_driver::coordinator_execution_binding(
                "documentation",
                &std::fs::canonicalize(&root).unwrap(),
                &executable,
            )
            .unwrap();
            let mut state = CoordinatorState::new_legacy(
                "documentation",
                digest(started.as_bytes()),
                &task,
                "test",
            );
            state.activate_codex_stop_v1("activation".into()).unwrap();
            state.guarded_entry(binding.clone()).unwrap();
            let custody =
                super::super::pipeline_driver::OperationCustody::acquire(&root, "documentation")
                    .unwrap();
            assert!(
                request_checkpoint(&custody, &mut state, &root, &prompt, &started, &task).unwrap()
            );
            let checkpoint = state.checkpoint.clone().unwrap();
            let selection = select_task(&root, &prompt, &started, &task).unwrap();
            let checks = selection
                .checks
                .iter()
                .flat_map(|check| {
                    selection.commands.iter().map(|command| DocumentationCheck {
                        check_id: check.clone(),
                        command: command.clone(),
                        exit_code: 0,
                        output: "v1".into(),
                        output_sha256: digest(b"v1"),
                    })
                })
                .collect();
            let evidence = DocumentationEvidence { selection, checks };
            let receipt = CheckpointReceipt {
                receipt_id: "docs-receipt".into(),
                checkpoint_id: checkpoint.checkpoint_id.clone(),
                revision: checkpoint.revision,
                prompt_sha256: checkpoint.prompt_sha256.clone(),
                execution_binding_sha256: checkpoint.execution_binding_sha256.clone(),
                commit: checkpoint.commit.clone(),
                accepted: true,
            };
            let raw = serde_json::to_vec(&json!({"documentation":evidence.value()})).unwrap();
            submit_checkpoint(&custody, &mut state, &scope, receipt, &raw, &head).unwrap();
            drop(custody);
            std::fs::write(
                scope.join("coordinator.json"),
                serde_json::to_vec(&state).unwrap(),
            )
            .unwrap();

            let finished = started.replace(
                &format!("- [ ] {task} — Update the guide"),
                &format!("- [x] {task} — Update the guide *({})*", &head[..9]),
            );
            std::fs::write(&prompt, &finished).unwrap();
            git(&["add", ".dev/plans"]);
            git(&["commit", "-q", "-m", "record task"]);
            let verified = git(&["rev-parse", "HEAD"]);
            let coordinator = std::fs::canonicalize(scope.join("coordinator.json")).unwrap();
            let envelope = format!(
                "binding_scope: coordinator:documentation\nexecution_binding_sha256: {}\nexecutable_path: {}\nexecutable_sha256: {}\nplan_scope: documentation\ncoordinator_path: {}\n",
                binding.digest().unwrap(),
                binding.executable_path,
                binding.executable_sha256,
                coordinator.to_string_lossy().replace('\\', "/"),
            );
            std::fs::write(
                &preflight,
                format!("{envelope}run_id: docs-run\nhost: none\ndispatch_mode: routed\n"),
            )
            .unwrap();
            let commit = state
                .checkpoint
                .as_ref()
                .and_then(|checkpoint| checkpoint.commit.clone())
                .unwrap_or_else(|| "none".into());
            std::fs::write(
                scope.join("pipeline-handback-check.receipt.md"),
                format!(
                    "{envelope}decision: goal-verified\nvoluntary_response_authorized: true\nhead: {verified}\ncoordinator_revision: {}\ncoordinator_commit: {commit}\n",
                    state.revision
                ),
            )
            .unwrap();
            super::super::report_capture::associate_run(
                &root.join(".git"),
                &preflight,
                "docs-run",
                "op-docs",
            )
            .unwrap();
            super::super::report_capture::record_pipeline_terminal(
                &root, &prompt, "docs-run", outcome,
            )
            .unwrap();
            super::super::report_capture::assemble_run_archive(
                &root,
                &super::super::report_capture::ArchiveIdentity::Run("docs-run".into()),
            )
            .unwrap();
            Self {
                _repo: repo,
                root,
                prompt,
                scope,
                text: finished,
                base,
                task,
            }
        }

        /// Everything that a documentation consumer reads about the ended run.
        fn consumer_view(&self) -> Vec<String> {
            let pin = super::super::pipeline_preflight::read_verification_pin(&self.prompt);
            let selection = select_finalize(&self.root, &self.prompt, &self.text);
            let history = integration_history_commands(
                &self.root,
                &self.prompt,
                &self.text,
                "main",
                &self.base,
                &self.base,
            );
            vec![
                format!("{pin:?}"),
                format!("{selection:?}"),
                format!("{history:?}"),
            ]
        }

        fn envelope(&self) -> Result<super::super::finalize_check::ReceiptEnvelope, String> {
            super::super::finalize_check::receipt_envelope(Some("coordinator:documentation"), None)
        }

        fn terminal_record_files(&self) -> Vec<std::path::PathBuf> {
            let mut pending = vec![self.root.join(".git/gal/evidence/v1/docs-run")];
            let mut found = Vec::new();
            while let Some(directory) = pending.pop() {
                for entry in std::fs::read_dir(directory).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        pending.push(path);
                    } else if path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("pipeline-terminal."))
                    {
                        found.push(path);
                    }
                }
            }
            found.sort();
            found
        }

        fn assert_custody_refused(&self, reason: &str) {
            let error = self.envelope().expect_err(reason);
            assert!(error.contains(reason), "{reason}: {error}");
            let selection = select_finalize(&self.root, &self.prompt, &self.text);
            assert!(selection.is_err(), "{reason}: {selection:?}");
            assert_eq!(
                super::super::pipeline_preflight::read_verification_pin(&self.prompt),
                Err(super::super::pipeline_preflight::PinError::Unparseable),
                "{reason}"
            );
        }
    }

    #[test]
    fn report_reader_documentation_consumers_agree_after_scope_removal() {
        in_restored_directory(|| {
            let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
            let before = fixture.consumer_view();
            assert!(before[1].contains("route: \"documentation\""), "{before:?}");
            assert!(before[2].starts_with("Ok("), "{before:?}");
            let live = fixture.envelope().unwrap();
            let receipt =
                std::fs::read_to_string(fixture.scope.join("preflight.receipt.md")).unwrap();
            let identity = super::super::pipeline_handback_check::runtime_receipt_identity(
                &fixture.prompt,
                &fixture.root,
            )
            .unwrap();

            std::fs::remove_dir_all(&fixture.scope).unwrap();
            assert_eq!(fixture.consumer_view(), before);
            let archived = fixture.envelope().unwrap();
            let citation = archived.success_handoff.clone().unwrap();
            assert_eq!(live.success_handoff, None);
            assert_eq!(
                super::super::finalize_check::ReceiptEnvelope {
                    success_handoff: None,
                    ..archived.clone()
                },
                live
            );
            // The receipt from the live scope and a later bound receipt both verify.
            super::super::finalize_check::verify_receipt_envelope(&receipt, &archived).unwrap();
            let later = super::super::finalize_check::bind_receipt("later: gate".into(), &archived)
                .unwrap();
            assert!(later.contains(&format!("success_handoff_sha256: {citation}")));
            let forged = later.replace(&citation, &"0".repeat(64));
            assert!(
                super::super::finalize_check::verify_receipt_envelope(&forged, &archived).is_err()
            );
            assert_eq!(
                super::super::pipeline_handback_check::runtime_receipt_identity(
                    &fixture.prompt,
                    &fixture.root,
                )
                .unwrap(),
                format!("{identity}success_handoff_sha256: {citation}\n")
            );
            assert!(!fixture.scope.exists());
        });
    }

    #[test]
    fn report_reader_live_pin_refuses_what_verification_pin_still_reads() {
        use super::super::pipeline_preflight::{read_pin, read_verification_pin, PinError};
        in_restored_directory(|| {
            let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
            let live = read_pin(&fixture.prompt).unwrap();
            let accepted =
                || verified_task(&fixture.root, &fixture.prompt, &fixture.text, &fixture.task);
            assert!(matches!(accepted(), Some(Ok(_))));

            std::fs::remove_dir_all(&fixture.scope).unwrap();
            assert_eq!(read_pin(&fixture.prompt), Err(PinError::Missing));
            assert_eq!(read_verification_pin(&fixture.prompt), Ok(live));
            // The per-task reader drives AUDIT and TEST, so an ended run gives it nothing.
            assert!(accepted().is_none(), "{:?}", accepted());
            assert!(!fixture.scope.exists());
        });
    }

    #[test]
    fn report_reader_refuses_each_broken_custody_without_downgrade() {
        in_restored_directory(|| {
            use super::super::report_capture::read_archived_handoff;
            let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
            let read = |name: &str| std::fs::read_to_string(fixture.scope.join(name)).unwrap();
            let preflight = read("preflight.receipt.md");
            let handback = read("pipeline-handback-check.receipt.md");
            let coordinator = std::fs::read(fixture.scope.join("coordinator.json")).unwrap();
            std::fs::remove_dir_all(&fixture.scope).unwrap();
            let handoff = read_archived_handoff(&fixture.root, "documentation")
                .unwrap()
                .unwrap();
            let name = "pipeline-handback-check.receipt.md";
            handoff.check_receipt(name, &handback).unwrap();
            handoff
                .check_receipt("preflight.receipt.md", &preflight)
                .unwrap();
            for (field, value) in [
                ("head: ", "0000000"),
                ("coordinator_revision: ", "999"),
                ("coordinator_commit: ", "0000000"),
            ] {
                let altered: String = handback
                    .lines()
                    .map(|line| match line.strip_prefix(field) {
                        Some(_) => format!("{field}{value}\n"),
                        None => format!("{line}\n"),
                    })
                    .collect();
                assert!(handoff.check_receipt(name, &altered).is_err(), "{field}");
                assert!(
                    handoff.check_receipt("later.receipt.md", &altered).is_err(),
                    "{field}"
                );
            }
            let other_run = preflight.replace("run_id: docs-run", "run_id: other-run");
            assert!(handoff
                .check_receipt("later.receipt.md", &other_run)
                .is_err());
            // Another scope has no retired run, so nothing stands in for its files.
            assert!(read_archived_handoff(&fixture.root, "other")
                .unwrap()
                .is_none());

            let mut advanced: CoordinatorState = serde_json::from_slice(&coordinator).unwrap();
            advanced.revision += 1;
            std::fs::create_dir_all(&fixture.scope).unwrap();
            std::fs::write(
                fixture.scope.join("coordinator.json"),
                serde_json::to_vec(&advanced).unwrap(),
            )
            .unwrap();
            let error = read_archived_handoff(&fixture.root, "documentation")
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains("coordinator advanced"), "{error}");
            std::fs::remove_dir_all(&fixture.scope).unwrap();

            let branch = archived_docs_git(&fixture.root, &["rev-parse", "--abbrev-ref", "HEAD"]);
            archived_docs_git(&fixture.root, &["checkout", "-q", "main"]);
            let error = fixture.envelope().unwrap_err();
            assert!(error.contains("commit mismatch"), "{error}");
            archived_docs_git(&fixture.root, &["checkout", "-q", &branch]);

            let evidences = fixture.root.join(".dev/reports/evidences");
            let archive = std::fs::read_dir(&evidences)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let intact = std::fs::read(&archive).unwrap();
            std::fs::write(&archive, &intact[..intact.len() / 2]).unwrap();
            fixture.assert_custody_refused("ZIP read");
            std::fs::remove_file(&archive).unwrap();
            fixture.assert_custody_refused("archive unavailable");
            std::fs::write(&archive, &intact).unwrap();
            fixture.envelope().unwrap();

            let files = fixture.terminal_record_files();
            let stored: Vec<_> = files
                .iter()
                .map(|path| std::fs::read(path).unwrap())
                .collect();
            let record = files
                .iter()
                .position(|path| path.to_string_lossy().ends_with(".record.json"))
                .unwrap();
            let altered = String::from_utf8(stored[record].clone()).unwrap();
            std::fs::write(&files[record], altered.replacen("docs-run", "docs-ran", 3)).unwrap();
            assert!(fixture.envelope().is_err());
            assert!(select_finalize(&fixture.root, &fixture.prompt, &fixture.text).is_err());
            for path in &files {
                std::fs::remove_file(path).unwrap();
            }
            fixture.assert_custody_refused("success handoff is missing");
            for (path, bytes) in files.iter().zip(&stored) {
                std::fs::write(path, bytes).unwrap();
            }
            fixture.envelope().unwrap();

            // A preflight creates the scope directory before it associates its run.
            std::fs::create_dir_all(&fixture.scope).unwrap();
            super::super::report_capture::associate_run(
                &fixture.root.join(".git"),
                &fixture.scope.join("preflight.receipt.md"),
                "docs-run-two",
                "op-two",
            )
            .unwrap();
            fixture.assert_custody_refused("newer run generation");
            assert!(!fixture.scope.join("coordinator.json").exists());
        });
    }

    #[test]
    fn report_reader_never_accepts_a_failed_handoff() {
        in_restored_directory(|| {
            let fixture = ArchivedDocsFixture::accepted_run("design-defect");
            std::fs::remove_dir_all(&fixture.scope).unwrap();
            fixture.assert_custody_refused("no success handoff");
        });
    }
}

#[cfg(test)]
pub(crate) mod trusted_proof_fixture {
    use std::path::Path;

    pub(crate) const TRUSTED_ARGV: &str = "node tools/writing/check.mjs --required";

    pub(crate) fn task_id(number: u32) -> String {
        format!("T-{number:02}")
    }

    /// One task per entry: its number, its declared files and its Acceptance
    /// text. Every task gets one Test Plan row with its own criterion.
    pub(crate) fn plan(tasks: &[(u32, &[&str], &str)]) -> String {
        let mut text =
            String::from("## Requirements\n- [ ] R1 the fixture is checked\n\n## Tasks\n");
        for (number, files, acceptance) in tasks {
            text.push_str(&format!("- [ ] {} — fixture task\n", task_id(*number)));
            text.push_str("  - **Files**:\n");
            for file in *files {
                text.push_str(&format!("    - `{file}`\n"));
            }
            text.push_str(&format!("  - **Acceptance**: {acceptance}\n\n"));
        }
        text.push_str("## Test Plan\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n");
        for (number, _, _) in tasks {
            let criterion = format!("crit-{number:02}");
            let cell = format!(
                r#"[{{"criterion_id":"{criterion}","requirements":["R1"],"gate_id":"gate-{number:02}","pass_condition":"ok","source_kind":"test","target":null,"security":null}}]"#
            );
            text.push_str(&format!(
                "| TP-{number:02} | documentation | fixture | {} | {cell} |\n",
                task_id(*number)
            ));
        }
        text
    }

    /// Write the worktree policy file that trusts the given commands.
    pub(crate) fn write_policy(repo: &Path, commands: &[&str]) {
        let config =
            serde_json::json!({"documentation": {"paths": ["docs/"], "command": commands}});
        let project = format!("<!-- gal:authoritative-check -->\n```json\n{config}\n```\n");
        std::fs::create_dir_all(repo.join(".dev")).unwrap();
        std::fs::write(repo.join(".dev/project.md"), project).unwrap();
    }

    /// Write the plan as an execution prompt with its source plan beside it,
    /// and create each listed file so artifact snapshots can read it.
    pub(crate) fn write_repo(repo: &Path, text: &str, files: &[&str]) -> std::path::PathBuf {
        let plans = repo.join(".dev/plans");
        std::fs::create_dir_all(&plans).unwrap();
        std::fs::write(plans.join("fixture.md"), "source\n").unwrap();
        let prompt = plans.join("fixture.prompt.md");
        std::fs::write(&prompt, text).unwrap();
        for file in files {
            let path = repo.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "content\n").unwrap();
        }
        prompt
    }
}
