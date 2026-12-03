use super::converge_check::{
    current_task_value, read_validated_bytes, scan_plan_log_dir, AttemptEvidence, CurrentTaskValue,
};
use super::finalize_check::{commit_note_hash, parse_receipt_envelope, receipt_envelope};
use super::pipeline_execution::binding_path_text;
use super::pipeline_preflight::DispatchMode;
use super::report_capture::{resolve_run, RunAssociation};
use dispatch::dispatch::{
    acquire_prompt_writer_lease, CleanupDisposition, TerminalState, UsageCollection,
};
use gal_foundation::validated_repo_path::{ValidatedRepoPath, ValidatedRepoPathMode};
use pipeline::report::{EvidenceRecord, EvidenceStore};
use pipeline::task_spec::{extract_plan_task_goal, parse_plan_task_files};
use pipeline::usage::store::MAX_PAGE_LIMIT;
use pipeline::usage::{digest_bytes, StoreError};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const MODE: &str = "owner-adopted-current-content";
const LIMITATION: &str = "Historical authorship and original product bytes are unproven.";
const EVENT: &str = "implementation-recovery";
const CANDIDATE: &str = "implementation-recovery-candidate";
const PLACEMENT: &str = "implementation-recovery-placement";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Execution {
    executable_path: String,
    executable_sha256: String,
    execution_binding_sha256: String,
    preflight_sha256: String,
    preflight_event: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Attempt {
    id: String,
    log: String,
    log_sha256: String,
    started: u64,
    session: String,
    executor: String,
    route_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeltaEntry {
    path: String,
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sources {
    historical_run_id: String,
    current_run_id: String,
    run_sha256: String,
    historical_execution: Execution,
    issuer_execution: Execution,
    canonical_worktree: String,
    prompt_path: String,
    scope: String,
    task: String,
    contract_sha256: String,
    original_base: String,
    base_commit: String,
    final_commit: String,
    delta: Vec<DeltaEntry>,
    delta_sha256: String,
    original_attempt: Attempt,
    retry_attempt: Attempt,
    attempt_associations: BTreeMap<String, String>,
    receipt_sha256: String,
    authorization_path: String,
    authorization_sha256: String,
}

impl Execution {
    fn value(&self) -> Value {
        json!({
            "executable_path": self.executable_path, "executable_sha256": self.executable_sha256,
            "execution_binding_sha256": self.execution_binding_sha256,
            "preflight_sha256": self.preflight_sha256, "preflight_event": self.preflight_event,
        })
    }
}

impl Attempt {
    fn value(&self) -> Value {
        json!({
            "id": self.id, "log": self.log, "log_sha256": self.log_sha256,
            "started": self.started, "session": self.session, "executor": self.executor,
            "route_digest": self.route_digest,
        })
    }
}

impl DeltaEntry {
    fn value(&self) -> Value {
        json!({
            "path": self.path, "old_mode": self.old_mode, "new_mode": self.new_mode,
            "old_oid": self.old_oid, "new_oid": self.new_oid,
        })
    }
}

impl Sources {
    fn value(&self) -> Value {
        json!({
            "historical_run_id": self.historical_run_id, "current_run_id": self.current_run_id,
            "run_sha256": self.run_sha256,
            "historical_execution": self.historical_execution.value(), "issuer_execution": self.issuer_execution.value(),
            "canonical_worktree": self.canonical_worktree, "prompt_path": self.prompt_path,
            "scope": self.scope, "task": self.task, "contract_sha256": self.contract_sha256,
            "original_base": self.original_base, "base_commit": self.base_commit, "final_commit": self.final_commit,
            "delta": self.delta.iter().map(DeltaEntry::value).collect::<Vec<_>>(), "delta_sha256": self.delta_sha256,
            "original_attempt": self.original_attempt.value(), "retry_attempt": self.retry_attempt.value(),
            "attempt_associations": self.attempt_associations,
            "receipt_sha256": self.receipt_sha256, "authorization_path": self.authorization_path,
            "authorization_sha256": self.authorization_sha256,
        })
    }
}

pub(super) struct RecoveredImplementation {
    pub(super) retry_started: u64,
    pub(super) test_started: u64,
    pub(super) test_tier: Option<dispatch::model_tier::ModelTier>,
}

struct Location {
    repo: PathBuf,
    prompt: PathBuf,
    scope: String,
    task: String,
    task_dir: PathBuf,
    recovery_dir: PathBuf,
    store: EvidenceStore,
    record_key: String,
}

fn error(value: impl std::fmt::Display) -> String {
    value.to_string()
}

fn string<'a>(object: &'a Value, key: &str) -> Result<&'a str, String> {
    object[key]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("missing or empty {key}"))
}

fn field<'a>(text: &'a str, name: &str) -> Result<&'a str, String> {
    let mut values = text
        .lines()
        .filter_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .map(str::trim);
    match (values.next(), values.next()) {
        (Some(value), None) if !value.is_empty() => Ok(value),
        _ => Err(format!("missing or ambiguous {name}")),
    }
}

fn segment(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn path_text(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(|value| value.replace('\\', "/"))
        .ok_or_else(|| "path is not UTF-8".into())
}

fn valid_path(value: &str) -> bool {
    !value.contains(['\\', ':', '\n', '\r', '\t'])
        && value.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.ends_with(['.', ' '])
        })
}

fn hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .current_dir(repo)
        .args(args)
        .output()
        .map_err(error)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn git_text(repo: &Path, args: &[&str]) -> Result<String, String> {
    String::from_utf8(git(repo, args)?).map_err(error)
}

fn full_commit(repo: &Path, oid: &str) -> Result<(), String> {
    if !hex(oid, &[40, 64])
        || git_text(
            repo,
            &["rev-parse", "--verify", &format!("{oid}^{{commit}}")],
        )?
        .trim()
            != oid
    {
        return Err(format!("expected a full Git commit: {oid}"));
    }
    Ok(())
}

fn head(repo: &Path) -> Result<String, String> {
    Ok(git_text(repo, &["rev-parse", "--verify", "HEAD^{commit}"])?
        .trim()
        .to_owned())
}

fn read(repo: &Path, relative: &Path) -> Result<Vec<u8>, String> {
    read_validated_bytes(repo, relative)?.ok_or_else(|| format!("missing {}", relative.display()))
}

fn read_text(repo: &Path, relative: &Path) -> Result<String, String> {
    String::from_utf8(read(repo, relative)?).map_err(error)
}

fn file_binding(repo: &Path, relative: &Path) -> Result<ValidatedRepoPath, String> {
    ValidatedRepoPath::new(repo, relative, ValidatedRepoPathMode::RegularFileOrMissing)
        .map_err(error)
}

fn put(repo: &Path, relative: &Path, bytes: &[u8]) -> Result<(), String> {
    let binding = file_binding(repo, relative)?;
    if binding.exists() {
        return if read(repo, relative)? == bytes {
            Ok(())
        } else {
            Err(format!(
                "conflicting immutable evidence: {}",
                relative.display()
            ))
        };
    }
    let parent = binding
        .full_path()
        .parent()
        .ok_or("evidence parent missing")?;
    fs::create_dir_all(parent).map_err(error)?;
    let binding = file_binding(repo, relative)?;
    binding.recheck().map_err(error)?;
    let temporary = parent.join(format!(
        ".publish-{}.tmp",
        super::dispatch::new_attempt_token()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(error)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::hard_link(&temporary, binding.full_path()));
    let cleanup = fs::remove_file(&temporary);
    result.and(cleanup).map_err(error)
}

impl Location {
    fn new(repo: &Path, prompt: &Path, task: &str) -> Result<Self, String> {
        let root = repo.canonicalize().map_err(error)?;
        let prompt = if prompt.is_absolute() {
            prompt
                .strip_prefix(repo)
                .or_else(|_| prompt.strip_prefix(&root))
                .map_err(error)?
        } else {
            prompt
        };
        let prompt_text = path_text(prompt)?;
        let scope = prompt_text
            .strip_prefix(".dev/plans/")
            .and_then(|value| value.strip_suffix(".prompt.md"))
            .filter(|value| segment(value))
            .ok_or("recovery requires a canonical .dev/plans execution prompt")?;
        if !task
            .strip_prefix("T-")
            .is_some_and(|digits| digits.len() == 2 && digits.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("invalid recovery task".into());
        }
        let task_dir = PathBuf::from(format!(".dev/pipeline/{scope}/{task}"));
        let recovery_dir = task_dir.join(EVENT);
        let common = super::usage::git_common_dir_in(&root)?;
        let key =
            digest_bytes(format!("{}\n{prompt_text}\n{task}", binding_path_text(&root)).as_bytes());
        Ok(Self {
            repo: root,
            prompt: prompt.to_path_buf(),
            scope: scope.into(),
            task: task.into(),
            task_dir,
            recovery_dir,
            store: EvidenceStore::open(&common).map_err(error)?,
            record_key: format!("implementation-recovery-{}", &key[..32]),
        })
    }

    fn pin_path(&self) -> PathBuf {
        PathBuf::from(".dev/pipeline")
            .join(&self.scope)
            .join("preflight.receipt.md")
    }

    fn record(&self, kind: &str) -> Result<Option<Value>, String> {
        Ok(self.immutable_record(kind)?.map(|record| record.content))
    }

    fn immutable_record(&self, kind: &str) -> Result<Option<EvidenceRecord>, String> {
        let record = match self.store.read(&self.record_key, kind) {
            Ok(record) => record,
            Err(StoreError::NotFound(_)) => return Ok(None),
            Err(err) => return Err(error(err)),
        };
        if record.source_kind != kind
            || record.phase != "implement"
            || record.task_id.as_deref() != Some(&self.task)
            || record.content_hash
                != digest_bytes(&serde_json::to_vec(&record.content).map_err(error)?)
        {
            return Err("invalid immutable implementation recovery record".into());
        }
        Ok(Some(record))
    }

    fn publish(&self, kind: &str, sources: &Sources, record: &Value) -> Result<(), String> {
        let attempt = &sources.retry_attempt.id;
        self.store
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: kind.into(),
                operation_id: attempt.clone(),
                run_id: self.record_key.clone(),
                plan_generation: Some(sources.contract_sha256.clone()),
                task_id: Some(self.task.clone()),
                attempt_id: Some(attempt.clone()),
                parent_attempt_id: Some(sources.retry_attempt.id.clone()),
                phase: "implement".into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: super::usage_capture::unix_ms_now(),
                content_hash: digest_bytes(&serde_json::to_vec(record).map_err(error)?),
                content: record.clone(),
            })
            .map_err(error)?;
        Ok(())
    }
}

fn task_contract(prompt: &str, task: &str) -> Result<(String, HashSet<String>), String> {
    let block = extract_plan_task_goal(prompt, task).map_err(error)?;
    let (first, body) = block.split_once('\n').unwrap_or((&block, ""));
    let first = if let Some(commit) = commit_note_hash(first) {
        first.replace(&format!("*({commit})*"), "")
    } else {
        first.into()
    };
    let rows = super::test_plan_table::scan_test_plan_rows(prompt)
        .into_iter()
        .filter(|row| {
            super::test_plan_table::covered_task_ids(&row.covers_cell)
                .iter()
                .any(|id| id == task)
        })
        .map(|row| {
            (
                row.id_cell,
                row.type_cell,
                row.description_cell,
                row.covers_cell,
                row.criteria_cell,
            )
        })
        .collect::<Vec<_>>();
    let contract = format!(
        "{}\n{}\n{}",
        first.replacen("[x]", "[ ]", 1).trim_end(),
        body.trim_end(),
        serde_json::to_string(&rows).map_err(error)?
    );
    let paths: HashSet<_> = parse_plan_task_files(prompt, task)
        .map_err(|source| format!("recovery task has no affected-file allowlist: {source}"))?
        .into_iter()
        .collect();
    Ok((contract, paths))
}

fn verify_task_commit(
    location: &Location,
    adopted: &str,
    candidate: &str,
    allowlist: &HashSet<String>,
) -> Result<(), String> {
    git(
        &location.repo,
        &["merge-base", "--is-ancestor", adopted, candidate],
    )
    .map_err(|_| "Task Final Commit drift from recovered implementation")?;
    verify_unchanged_task_paths(location, adopted, candidate, allowlist)
}

fn verify_unchanged_task_paths(
    location: &Location,
    adopted: &str,
    candidate: &str,
    allowlist: &HashSet<String>,
) -> Result<(), String> {
    let paths = git_text(
        &location.repo,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            adopted,
            candidate,
            "--",
        ],
    )?;
    if paths
        .split('\0')
        .filter(|path| !path.is_empty())
        .any(|path| super::boundary_check::allowlist_contains(allowlist, path))
    {
        return Err("Task Final Commit drift touches recovered task files".into());
    }
    Ok(())
}

fn checked_commit(prompt: &str, task: &str) -> Result<String, String> {
    let block = extract_plan_task_goal(prompt, task).map_err(error)?;
    let first = block.lines().next().ok_or("task bullet missing")?;
    if !pipeline::task_spec::parse_plan_task_bullet(first).is_some_and(|bullet| bullet.checked) {
        return Err("recovered task is neither current nor checked".into());
    }
    commit_note_hash(first).ok_or_else(|| "recovered task commit note missing".into())
}

fn status_field<'a>(prompt: &'a str, name: &str) -> Result<&'a str, String> {
    let status = prompt
        .lines()
        .skip_while(|line| line.trim() != "## Status")
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .map(str::trim)
        .filter_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .map(str::trim)
        .collect::<Vec<_>>();
    match status.as_slice() {
        [value] if !value.is_empty() => Ok(value),
        _ => Err(format!("missing or ambiguous {name}")),
    }
}

fn is_workflow_path(location: &Location, path: &str) -> bool {
    path == ".dev/state.md" || Path::new(path) == location.prompt
}

fn working_status(location: &Location) -> Result<Vec<u8>, String> {
    let status = git(
        &location.repo,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=none",
        ],
    )?;
    for entry in status
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let path = entry
            .get(3..)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .ok_or("unreadable Git status path")?;
        if !is_workflow_path(location, path) {
            return Err(format!("recovery requires clean product files: {path}"));
        }
        file_binding(&location.repo, Path::new(path))?;
    }
    let index = git(&location.repo, &["ls-files", "-v", "-z"])?;
    if index
        .split(|byte| *byte == 0)
        .filter_map(|entry| entry.first())
        .any(|tag| *tag == b'S' || tag.is_ascii_lowercase())
    {
        return Err("Git index contains hidden worktree entries".into());
    }
    Ok(status)
}

fn delta(location: &Location, base: &str, final_commit: &str) -> Result<Vec<DeltaEntry>, String> {
    full_commit(&location.repo, base)?;
    full_commit(&location.repo, final_commit)?;
    git(
        &location.repo,
        &["merge-base", "--is-ancestor", base, final_commit],
    )?;
    let raw = git(
        &location.repo,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--ignore-submodules=none",
            base,
            final_commit,
            "--",
        ],
    )?;
    let mut entries = raw
        .strip_suffix(&[0])
        .ok_or("empty Git delta")?
        .split(|byte| *byte == 0);
    let mut result = Vec::new();
    let mut paths = BTreeSet::new();
    while let Some(header) = entries.next() {
        let metadata: Vec<_> = std::str::from_utf8(header)
            .map_err(error)?
            .split_ascii_whitespace()
            .collect();
        let [old_mode, new_mode, old_oid, new_oid, status] = metadata.as_slice() else {
            return Err("malformed Git delta metadata".into());
        };
        let old_mode = old_mode.strip_prefix(':').ok_or("missing Git delta mode")?;
        let path =
            std::str::from_utf8(entries.next().ok_or("missing Git delta path")?).map_err(error)?;
        if !valid_path(path)
            || !paths.insert(path.to_ascii_lowercase())
            || !matches!(*status, "A" | "D" | "M")
            || ![old_mode, *new_mode]
                .iter()
                .all(|mode| matches!(*mode, "000000" | "100644" | "100755"))
            || !hex(old_oid, &[base.len()])
            || !hex(new_oid, &[base.len()])
        {
            return Err(format!("unsafe or ambiguous Git delta: {path}"));
        }
        if is_workflow_path(location, path) {
            continue;
        }
        result.push(DeltaEntry {
            path: path.into(),
            old_mode: old_mode.into(),
            new_mode: (*new_mode).into(),
            old_oid: (*old_oid).into(),
            new_oid: (*new_oid).into(),
        });
    }
    if result.is_empty() {
        return Err("empty Git product delta".into());
    }
    Ok(result)
}

fn check_product(location: &Location, delta: &[DeltaEntry]) -> Result<Vec<u8>, String> {
    let status = working_status(location)?;
    for entry in delta {
        let relative = Path::new(&entry.path);
        let binding = file_binding(&location.repo, relative)?;
        if entry.new_mode == "000000" {
            if binding.exists() {
                return Err(format!(
                    "deleted product path is still present: {}",
                    entry.path
                ));
            }
            continue;
        }
        binding.recheck().map_err(error)?;
        let oid = git_text(&location.repo, &["hash-object", "--", &entry.path])?;
        if !binding.exists() || oid.trim() != entry.new_oid {
            return Err(format!(
                "product bytes differ from final commit: {}",
                entry.path
            ));
        }
    }
    Ok(status)
}

fn directory_entries(repo: &Path, relative: &Path) -> Result<Vec<PathBuf>, String> {
    file_binding(repo, &relative.join(".recovery-path-check"))?;
    match fs::read_dir(repo.join(relative)) {
        Ok(entries) => entries
            .map(|entry| {
                entry
                    .map(|entry| relative.join(entry.file_name()))
                    .map_err(error)
            })
            .collect(),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(error(err)),
    }
}

fn dispatch_header(log: &str) -> Result<&str, String> {
    let (header, _) = log
        .split_once("---STDOUT---")
        .ok_or("dispatch output missing")?;
    if header.lines().next() != Some("GAL-DISPATCH-LOG v1") {
        return Err("invalid dispatch log header".into());
    }
    Ok(header)
}

fn session(value: &str) -> bool {
    super::converge_check::is_provider_session(value)
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn observed_session(executor: &str, stdout: &str, expected: &str) -> bool {
    session(expected)
        && dispatch::executors::get_adapter(executor)
            .and_then(|adapter| adapter.parse_session_evidence(stdout, None).ok().flatten())
            .is_some_and(|evidence| evidence.session_id == expected)
}

fn terminal_attempt(
    location: &Location,
    path: &Path,
    state: &str,
    exit_code: &str,
    original_base: &str,
    final_commit: &str,
) -> Result<(Attempt, BTreeSet<String>, u64), String> {
    let raw = read_text(&location.repo, path)?;
    let header = dispatch_header(&raw)?;
    let h = |name| field(header, name);
    let executor = h("executor")?;
    let attempt_id = h("attempt_id")?;
    let route = h("route_digest")?;
    let session_id = h("session_id")?;
    let short_head = h("git_head")?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid log filename")?;
    let suffix = format!("-{}-implement-{executor}.log", location.task);
    let token = name
        .strip_suffix(&suffix)
        .ok_or("log filename and executor differ")?;
    let token_parts: Vec<_> = token.split('-').collect();
    let output = raw
        .split_once("---STDOUT---")
        .ok_or("dispatch stdout missing")?
        .1
        .rsplit_once("---STDERR---")
        .ok_or("dispatch stderr missing")?;
    if executor == "host-subagent"
        || !segment(executor)
        || header
            .lines()
            .any(|line| line.trim_start().starts_with("host:"))
        || !segment(attempt_id)
        || token_parts.len() != 3
        || token_parts
            .iter()
            .zip([10, 9, 6])
            .any(|(part, length)| part.len() != length || !part.bytes().all(|b| b.is_ascii_digit()))
        || field(header, "task_id")? != location.task
        || h("phase")? != "implement"
        || h("terminal_state")? != state
        || h("exit_code")? != exit_code
        || !observed_session(executor, output.0, session_id)
        || !route
            .strip_prefix("sha256:")
            .is_some_and(|digest| hex(digest, &[64]))
        || !(7..=original_base.len()).contains(&short_head.len())
        || !hex(short_head, &[short_head.len()])
        || !original_base.starts_with(short_head)
        || git_text(
            &location.repo,
            &["rev-parse", "--verify", &format!("{short_head}^{{commit}}")],
        )?
        .trim()
            != original_base
        || output.1.contains("cleanup-unconfirmed")
        || output.1.contains("receipt-lease-cleanup-failed")
    {
        return Err(format!("invalid routed {state} attempt: {name}"));
    }
    let started = dispatch::host_session::epoch_seconds(h("timestamp_start")?).map_err(error)?;
    let ended = dispatch::host_session::epoch_seconds(h("timestamp_end")?).map_err(error)?;
    if ended < started {
        return Err("implementation attempt time is reversed".into());
    }
    let dirt: Vec<String> = serde_json::from_str(h("workdir_dirty_at_dispatch")?).map_err(error)?;
    let mut paths = BTreeSet::new();
    let mut unique = BTreeSet::new();
    for path in dirt {
        if !valid_path(&path) || !unique.insert(path.to_ascii_lowercase()) {
            return Err("ambiguous dirty paths in implementation attempt".into());
        }
        paths.insert(path);
    }
    if header.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(key, _)| key.trim() == "evidence_contract")
    }) {
        match h("evidence_contract")? {
            "v1" => {}
            "v2" => {
                let diff = if state == "completed" {
                    if paths.iter().any(|path| !is_workflow_path(location, path)) {
                        return Err(
                            "superseding implementation started with dirty product files".into(),
                        );
                    }
                    let paths = paths.iter().map(String::as_str).collect::<Vec<_>>();
                    let mut args = vec!["diff", "--binary", original_base, "--"];
                    args.extend(&paths);
                    if paths.is_empty() {
                        Vec::new()
                    } else {
                        git(&location.repo, &args)?
                    }
                } else {
                    let target = if state == "timeout-midrun" {
                        original_base
                    } else {
                        final_commit
                    };
                    git(&location.repo, &["diff", "--binary", original_base, target])?
                };
                verify_v2(location, header, original_base, &diff)?;
            }
            _ => return Err("unknown implementation evidence contract".into()),
        }
    }
    Ok((
        Attempt {
            id: attempt_id.into(),
            log: path_text(path)?,
            log_sha256: digest_bytes(raw.as_bytes()),
            started,
            session: session_id.into(),
            executor: executor.into(),
            route_digest: route.into(),
        },
        paths,
        ended,
    ))
}

fn verify_v2(
    location: &Location,
    header: &str,
    base: &str,
    dispatch_diff: &[u8],
) -> Result<(), String> {
    let h = |name| field(header, name);
    let prompt_path = path_text(&location.prompt)?;
    let backup = location
        .task_dir
        .join(format!("{}-implement.prompt.bak", location.task));
    let prompt_digest = h("prompt_sha256")?;
    let committed_prompt = git(&location.repo, &["show", &format!("{base}:{prompt_path}")])?;
    let prompt_bytes = if digest_bytes(&committed_prompt) == prompt_digest {
        committed_prompt
    } else {
        read(&location.repo, &backup)?
    };
    let receipt = location
        .task_dir
        .join(format!("{}-implement.receipt.md", location.task));
    if h("commit")? != base
        || !same_path(location, h("plan_scope")?, &location.prompt)
        || digest_bytes(&prompt_bytes) != prompt_digest
        || digest_bytes(&read(&location.repo, &receipt)?) != h("receipt_sha256")?
        || digest_bytes(dispatch_diff) != h("diff_sha256")?
    {
        return Err(
            "v2 implementation recovery has unavailable or conflicting historical bindings".into(),
        );
    }
    let contract = if header.lines().any(|line| line.starts_with("contract:")) {
        let path = Path::new(h("contract")?);
        let relative = path.strip_prefix(&location.repo).unwrap_or(path);
        Some(read_text(&location.repo, relative)?)
    } else {
        None
    };
    let prompt = std::str::from_utf8(&prompt_bytes).map_err(error)?;
    let receipt = path_text(&receipt)?;
    let hash = h("spec_sha256")?;
    let branch = h("git_branch")?;
    let started = h("timestamp_start")?;
    let matches = [false, true].into_iter().any(|fix_mode| {
        pipeline::task_spec::assemble_plan_task_spec(&pipeline::task_spec::TaskSpecInput {
            task_scope: &location.task,
            phase: "implement",
            prompt_path: &prompt_path,
            prompt_body: prompt,
            generated: started,
            git_branch: branch,
            git_head: &base[..7],
            convention_hints: None,
            receipt_path: Some(&receipt),
            agent_contract_body: contract.as_deref(),
            fix_mode,
        })
        .is_ok_and(|spec| digest_bytes(spec.markdown.as_bytes()) == hash)
    });
    if !matches {
        return Err("v2 implementation specification cannot be verified".into());
    }
    Ok(())
}

fn attempt_pair(
    location: &Location,
    final_commit: &str,
    allowlist: &HashSet<String>,
    delta: &[DeltaEntry],
    retained_retry: Option<&str>,
) -> Result<(String, Attempt, Attempt), String> {
    let mut attempts = implementation_history(location)?;
    if let Some(retained_retry) = retained_retry {
        let pos = attempts
            .iter()
            .position(|attempt| {
                location.task_dir.join(&attempt.file_name) == Path::new(retained_retry)
            })
            .ok_or("candidate retry is missing from implementation history")?;
        attempts.truncate(pos + 1);
    }
    let [.., original, retry] = attempts.as_slice() else {
        return Err("recovery requires adjacent timeout and no-writeback attempts".into());
    };
    let retry_path = location.task_dir.join(&retry.file_name);
    let original_base = attempt_start_commit(location, retry)?;
    let (original, dirty_before_timeout, original_end) = terminal_attempt(
        location,
        &location.task_dir.join(&original.file_name),
        "timeout-midrun",
        "none",
        &original_base,
        final_commit,
    )?;
    let (retry, dirty_before_retry, _) = terminal_attempt(
        location,
        &retry_path,
        "no-writeback",
        "0",
        &original_base,
        final_commit,
    )?;
    if retry.started <= original.started
        || retry.started < original_end
        || original.executor != retry.executor
        || original.route_digest != retry.route_digest
        || original.id == retry.id
        || original.session == retry.session
    {
        return Err("implementation attempts are not a matching consecutive pair".into());
    }
    let retained: BTreeSet<_> = dirty_before_retry
        .iter()
        .filter(|path| !is_workflow_path(location, path))
        .map(String::as_str)
        .collect();
    let changed: BTreeSet<_> = delta.iter().map(|entry| entry.path.as_str()).collect();
    if dirty_before_timeout.iter().any(|path| {
        !is_workflow_path(location, path)
            || super::boundary_check::allowlist_contains(allowlist, path)
    }) || retained.is_empty()
        || retained != changed
    {
        return Err("historical dirty paths do not identify the retained product delta".into());
    }
    Ok((original_base, original, retry))
}

fn implementation_history(location: &Location) -> Result<Vec<AttemptEvidence>, String> {
    directory_entries(&location.repo, &location.task_dir)?;
    directory_entries(&location.repo, &location.task_dir.join("host-attempts"))?;
    let mut scan = scan_plan_log_dir(&location.repo.join(&location.task_dir), &location.task);
    if scan.directory_unreadable.is_some() || !scan.malformed_files.is_empty() {
        return Err("unreadable or malformed task attempt evidence".into());
    }
    let history = scan
        .attempts_by_phase
        .remove("implement")
        .unwrap_or_default();
    if scan.attempts_by_phase.values().flatten().any(|entry| {
        entry
            .headers
            .get("phase")
            .is_some_and(|phase| phase == "implement")
    }) {
        return Err("implementation attempt phase conflicts with its filename".into());
    }
    Ok(history)
}

fn attempt_start_commit(location: &Location, attempt: &AttemptEvidence) -> Result<String, String> {
    let short_base = attempt
        .headers
        .get("git_head")
        .ok_or("implementation start commit missing")?;
    if !(7..=64).contains(&short_base.len()) || !hex(short_base, &[short_base.len()]) {
        return Err("historical attempt Git base is missing or unsafe".into());
    }
    let objects = git_text(
        &location.repo,
        &["rev-parse", &format!("--disambiguate={short_base}")],
    )?;
    let start = objects.trim();
    full_commit(&location.repo, start)?;
    Ok(start.to_owned())
}

fn members(store: &EvidenceStore, run: &str) -> Result<Vec<String>, String> {
    let mut after = None;
    let mut members = Vec::new();
    loop {
        let page = store
            .list_page(run, after.as_deref(), MAX_PAGE_LIMIT)
            .map_err(error)?;
        members.extend(page.entries.into_iter().map(|entry| entry.record_id));
        after = page.next_after;
        if after.is_none() {
            return Ok(members);
        }
    }
}

fn verify_attempt_association(
    location: &Location,
    run: &str,
    members: &[String],
    attempt: &Attempt,
) -> Result<BTreeMap<String, String>, String> {
    let expected = expected_implementation(location, run, &attempt.id)?;
    let prefix = format!("usage-{}-", attempt.id);
    let mut associations = BTreeMap::new();
    for id in members.iter().filter(|id| id.starts_with(&prefix)) {
        let record = location.store.read(run, id).map_err(error)?;
        if record.run_id != run
            || record.phase != "implement"
            || record.source_kind != "attempt-usage"
            || record.attempt_id.as_deref() != Some(&attempt.id)
            || record.task_id.as_deref() != Some(&location.task)
            || record.plan_generation.as_deref() != Some(&location.scope)
            || record.operation_id != attempt.id
        {
            return Err("implementation attempt usage association mismatch".into());
        }
        associations.insert(record.event_id, record.content_hash);
    }
    if associations.is_empty() {
        return Err("implementation attempt has no immutable usage association".into());
    }
    associations.insert(expected.event_id, expected.content_hash);
    Ok(associations)
}

fn expected_implementation(
    location: &Location,
    run: &str,
    attempt: &str,
) -> Result<EvidenceRecord, String> {
    let expected = location
        .store
        .read(run, &format!("expected-{attempt}"))
        .map_err(error)?;
    if expected.run_id != run
        || expected.phase != "implement"
        || expected.source_kind != "attempt-expected"
        || expected.attempt_id.as_deref() != Some(attempt)
        || expected
            .task_id
            .as_deref()
            .is_some_and(|task| task != location.task)
        || expected.plan_generation.as_deref() != Some(&location.scope)
        || expected.operation_id != attempt
        || expected.content["status"] != "expected"
    {
        return Err("expected implementation attempt association mismatch".into());
    }
    Ok(expected)
}

fn same_path(location: &Location, value: &str, target: &Path) -> bool {
    let supplied = Path::new(value);
    let supplied = location.repo.join(supplied);
    let expected = location.repo.join(target);
    binding_path_text(&supplied).trim_end_matches('/')
        == binding_path_text(&expected).trim_end_matches('/')
}

fn receipt_execution(
    location: &Location,
    run: &str,
    text: &str,
    preflight_event: &str,
) -> Result<Execution, String> {
    let envelope = parse_receipt_envelope(text)?;
    if envelope.binding_scope != "standalone"
        || field(text, "run_id")? != run
        || field(text, "dispatch_mode")? != "routed"
        || field(text, "overall")? != "pass"
        || field(text, "prompt")?
            != location
                .prompt
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
        || !hex(field(text, "execution_digest")?, &[64])
    {
        return Err("invalid standalone routed preflight receipt".into());
    }
    let executable = Path::new(&envelope.executable_path);
    let canonical = executable.canonicalize().map_err(error)?;
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: "standalone".into(),
        worktree_root: binding_path_text(&location.repo),
        executable_path: envelope.executable_path.clone(),
        executable_sha256: envelope.executable_sha256.clone(),
    };
    if binding_path_text(&canonical) != envelope.executable_path
        || digest_bytes(&fs::read(&canonical).map_err(error)?) != envelope.executable_sha256
        || binding.digest().map_err(error)? != envelope.execution_binding_sha256
    {
        return Err("preflight executable identity mismatch".into());
    }
    Ok(Execution {
        executable_path: envelope.executable_path,
        executable_sha256: envelope.executable_sha256,
        execution_binding_sha256: envelope.execution_binding_sha256,
        preflight_sha256: digest_bytes(text.as_bytes()),
        preflight_event: preflight_event.into(),
    })
}

fn executions(
    location: &Location,
    run: &str,
    current_pin: &str,
    original: &EvidenceRecord,
    members: &[String],
) -> Result<(Execution, Execution), String> {
    let historical_path = original.content["executable_path"]
        .as_str()
        .ok_or("historical executable path missing")?;
    let historical_sha = original.content["executable_sha256"]
        .as_str()
        .ok_or("historical executable digest missing")?;
    let original_prompt = original.content["prompt_sha256"]
        .as_str()
        .filter(|value| hex(value, &[64]))
        .ok_or("historical prompt digest missing")?;
    let executable = Path::new(historical_path).canonicalize().map_err(error)?;
    let historical_path = binding_path_text(&executable);
    let mut historical = None;
    let mut issuer = None;
    for id in members.iter().filter(|id| id.ends_with("-transition")) {
        let entry = location.store.read(run, id).map_err(error)?;
        let Some(text) = preflight_evidence(location, run, &entry)? else {
            continue;
        };
        if text == current_pin && issuer.is_none() {
            issuer = Some(receipt_execution(location, run, text, id)?);
        }
        if field(text, "executable_path")? == historical_path
            && field(text, "executable_sha256")? == historical_sha
        {
            let mut input = Vec::new();
            for part in [
                "standalone",
                &historical_path,
                historical_sha,
                original_prompt,
            ] {
                input.extend_from_slice(&(part.len() as u64).to_be_bytes());
                input.extend_from_slice(part.as_bytes());
            }
            if field(text, "execution_digest")? == digest_bytes(&input) && historical.is_none() {
                historical = Some(receipt_execution(location, run, text, id)?);
            }
        }
    }
    Ok((
        historical.ok_or("no immutable preflight receipt matches the original run executable")?,
        issuer.ok_or("current preflight receipt is absent from the immutable run evidence")?,
    ))
}

fn preflight_evidence<'a>(
    location: &Location,
    run: &str,
    entry: &'a EvidenceRecord,
) -> Result<Option<&'a str>, String> {
    let request = &entry.content["request"];
    let detail = &entry.content["detail"];
    if entry.source_kind != "transition"
        || entry.run_id != run
        || request["command"] != "pipeline-preflight"
        || detail["outcome"] != "pass"
        || !request["prompt"]
            .as_str()
            .is_some_and(|p| same_path(location, p, &location.prompt))
        || !request["receipt"]
            .as_str()
            .is_some_and(|p| same_path(location, p, &location.pin_path()))
    {
        return Ok(None);
    }
    let text = string(detail, "receipt_text")?;
    if detail["receipt_sha256"] != digest_bytes(text.as_bytes()) {
        return Err("immutable preflight receipt digest mismatch".into());
    }
    Ok(Some(text))
}

fn authorization(
    location: &Location,
    path: &Path,
    run: &str,
    base: &str,
    final_commit: &str,
) -> Result<String, String> {
    let prefix = PathBuf::from(".dev/pipeline").join(&location.scope);
    if !path.starts_with(&prefix)
        || path.starts_with(&location.recovery_dir)
        || !valid_path(&path_text(path)?)
    {
        return Err("authorization must be a regular file inside the plan evidence scope".into());
    }
    let bytes = read(&location.repo, path)?;
    let auth = std::str::from_utf8(&bytes).map_err(error)?;
    let day = field(auth, "date")?.as_bytes();
    if field(auth, "version")? != "1"
        || field(auth, "scope")? != location.scope
        || field(auth, "task")? != location.task
        || field(auth, "run_id")? != run
        || field(auth, "base_commit")? != base
        || field(auth, "final_commit")? != final_commit
        || day.len() != 10
        || day.iter().enumerate().any(|(i, b)| {
            if i == 4 || i == 7 {
                *b != b'-'
            } else {
                !b.is_ascii_digit()
            }
        })
    {
        return Err("owner authorization is missing or does not bind this task and delta".into());
    }
    field(auth, "statement")?;
    field(auth, "source")?;
    Ok(digest_bytes(&bytes))
}

enum RecoverySnapshot<'a> {
    Current,
    Sealed(&'a Value),
    Superseded(&'a Value),
}

fn collect_sources(
    location: &Location,
    prompt: &str,
    authorization_path: &Path,
    snapshot: RecoverySnapshot<'_>,
) -> Result<Sources, String> {
    let superseded = match snapshot {
        RecoverySnapshot::Superseded(recorded) => Some(recorded),
        _ => None,
    };
    let scope_dir = location
        .pin_path()
        .parent()
        .ok_or("missing preflight scope")?
        .to_path_buf();
    file_binding(&location.repo, &location.pin_path())?;
    match fs::symlink_metadata(
        location
            .repo
            .join(&scope_dir)
            .join(".coordinator-revision-lock"),
    ) {
        Ok(_) => {
            return Err("implementation recovery is blocked by a retained coordinator lock".into())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(error(err)),
    }
    for forbidden in ["coordinator.json", "projection-journal.json"] {
        if file_binding(&location.repo, &scope_dir.join(forbidden))?.exists() {
            return Err(format!("implementation recovery is blocked by {forbidden}"));
        }
    }
    let current = current_task_value(prompt) == CurrentTaskValue::Active(location.task.clone());
    if current && status_field(prompt, "Current Task")? != location.task {
        return Err("recovery task cursor is ambiguous".into());
    }
    let (contract, allowlist) = task_contract(prompt, &location.task)?;
    let current_head = head(&location.repo)?;
    let (base_commit, final_commit) = match (current, snapshot) {
        (true, RecoverySnapshot::Superseded(recorded)) => (
            string(recorded, "base_commit")?.to_owned(),
            string(recorded, "final_commit")?.to_owned(),
        ),
        (false, RecoverySnapshot::Superseded(_)) => {
            return Err("superseding implementation requires the current task".into());
        }
        (true, RecoverySnapshot::Current) => {
            let base = status_field(prompt, "Task Base Commit")?;
            let final_commit = status_field(prompt, "Task Final Commit")?;
            if current_head != final_commit {
                return Err("Task Final Commit drift from recovered implementation".into());
            }
            (base.to_owned(), final_commit.to_owned())
        }
        (true, RecoverySnapshot::Sealed(previous)) => {
            let base = string(previous, "base_commit")?;
            let final_commit = string(previous, "final_commit")?;
            let task_commit = status_field(prompt, "Task Final Commit")?;
            if status_field(prompt, "Task Base Commit")? != base {
                return Err("Task Base Commit differs from the recovered base".into());
            }
            full_commit(&location.repo, task_commit)?;
            verify_task_commit(location, final_commit, task_commit, &allowlist)?;
            verify_task_commit(location, task_commit, &current_head, &allowlist)?;
            (base.to_owned(), final_commit.to_owned())
        }
        (false, RecoverySnapshot::Sealed(previous)) => {
            let final_commit = string(previous, "final_commit")?;
            let note = checked_commit(prompt, &location.task)?;
            let complete = git_text(
                &location.repo,
                &["rev-parse", "--verify", &format!("{note}^{{commit}}")],
            )?;
            verify_task_commit(location, final_commit, complete.trim(), &allowlist)?;
            git(
                &location.repo,
                &[
                    "merge-base",
                    "--is-ancestor",
                    complete.trim(),
                    &current_head,
                ],
            )?;
            (
                string(previous, "base_commit")?.to_owned(),
                final_commit.to_owned(),
            )
        }
        (false, RecoverySnapshot::Current) => {
            return Err("implementation recovery requires the current task".into())
        }
    };
    git(
        &location.repo,
        &["merge-base", "--is-ancestor", &final_commit, &current_head],
    )?;
    let pin_path = location.pin_path();
    let pin_text = read_text(&location.repo, &pin_path)?;
    let pin = super::dispatch::read_preflight_pin(&location.repo, &location.prompt)
        .map_err(|err| format!("cannot read recovery preflight pin: {err:?}"))?;
    let run = &pin.run_id;
    let common = super::usage::git_common_dir_in(&location.repo)?;
    let association_probe = scope_dir.join(".implementation-recovery-run-association");
    if file_binding(&location.repo, &association_probe)?.exists()
        || pin.dispatch_mode != DispatchMode::Routed
        || resolve_run(&common, &location.repo.join(association_probe))
            != RunAssociation::Bound(run.clone())
        || field(&pin_text, "run_id")? != run
    {
        return Err("recovery requires a routed pin and its immutable run association".into());
    }
    let original = location.store.read(run, "run").map_err(error)?;
    if original.run_id != *run
        || original.source_kind != "run"
        || original.content["workload"] != "pipeline"
        || !original.content["worktree"]
            .as_str()
            .is_some_and(|value| same_path(location, value, Path::new("")))
        || !original.content["prompt_path"]
            .as_str()
            .is_some_and(|value| same_path(location, value, &location.prompt))
    {
        return Err("historical pipeline run identity mismatch".into());
    }
    let run_base = original.content["git_base"]
        .as_str()
        .ok_or("historical run Git base missing")?;
    full_commit(&location.repo, run_base)?;
    let delta = task_delta(location, &base_commit, &final_commit, &allowlist)?;
    let retained_retry = superseded
        .map(|record| string(&record["retry_attempt"], "log"))
        .transpose()?;
    let (original_base, original_attempt, retry_attempt) =
        attempt_pair(location, &final_commit, &allowlist, &delta, retained_retry)?;
    git(
        &location.repo,
        &["merge-base", "--is-ancestor", run_base, &original_base],
    )?;
    git(
        &location.repo,
        &["merge-base", "--is-ancestor", &original_base, &base_commit],
    )?;
    let original_prompt = git_text(
        &location.repo,
        &[
            "show",
            &format!("{original_base}:{}", path_text(&location.prompt)?),
        ],
    )?;
    let (_, original_allowlist) = task_contract(&original_prompt, &location.task)?;
    if original_allowlist != allowlist {
        return Err("task allowlist differs from the original Git base".into());
    }
    if current && superseded.is_none() {
        check_product(location, &delta)?;
    }
    let run_members = members(&location.store, run)?;
    let retained_pin = superseded
        .map(|record| {
            location
                .store
                .read(run, string(&record["issuer_execution"], "preflight_event")?)
                .map_err(error)
        })
        .transpose()?;
    let issuer_pin = if let Some(retained_pin) = &retained_pin {
        preflight_evidence(location, run, retained_pin)?
            .ok_or("candidate preflight transition is missing")?
    } else {
        &pin_text
    };
    let (historical_execution, issuer_execution) =
        executions(location, run, issuer_pin, &original, &run_members)?;
    let mut attempt_associations =
        verify_attempt_association(location, run, &run_members, &original_attempt)?;
    attempt_associations.extend(verify_attempt_association(
        location,
        run,
        &run_members,
        &retry_attempt,
    )?);
    let receipt = read(
        &location.repo,
        &location
            .task_dir
            .join(format!("{}-implement.receipt.md", location.task)),
    )?;
    if std::str::from_utf8(&receipt)
        .map_err(error)?
        .trim()
        .is_empty()
    {
        return Err("implementation receipt is empty".into());
    }
    let authorization_sha256 = authorization(
        location,
        authorization_path,
        run,
        &base_commit,
        &final_commit,
    )?;
    let mut paths: Vec<_> = allowlist.iter().collect();
    paths.sort_unstable();
    Ok(Sources {
        historical_run_id: original.run_id,
        current_run_id: run.clone(),
        run_sha256: original.content_hash,
        historical_execution,
        issuer_execution,
        canonical_worktree: binding_path_text(&location.repo),
        prompt_path: path_text(&location.prompt)?,
        scope: location.scope.clone(),
        task: location.task.clone(),
        contract_sha256: digest_bytes(&serde_json::to_vec(&(contract, paths)).map_err(error)?),
        original_base,
        base_commit,
        final_commit,
        delta_sha256: digest_bytes(
            &serde_json::to_vec(&delta.iter().map(DeltaEntry::value).collect::<Vec<_>>())
                .map_err(error)?,
        ),
        delta,
        original_attempt,
        retry_attempt,
        attempt_associations,
        receipt_sha256: digest_bytes(&receipt),
        authorization_path: path_text(authorization_path)?,
        authorization_sha256,
    })
}

fn task_delta(
    location: &Location,
    base: &str,
    final_commit: &str,
    allowlist: &HashSet<String>,
) -> Result<Vec<DeltaEntry>, String> {
    let delta = delta(location, base, final_commit)?;
    for entry in &delta {
        if entry.path.starts_with(".dev/pipeline/")
            || !super::boundary_check::allowlist_contains(allowlist, &entry.path)
        {
            return Err(format!(
                "ordinary boundary rejected product path: {}",
                entry.path
            ));
        }
    }
    Ok(delta)
}

fn quiescent(location: &Location) -> Result<(), String> {
    let scope = location
        .task_dir
        .parent()
        .ok_or("missing plan evidence scope")?;
    let locks = Path::new(dispatch::dispatch::LEASE_ROOT);
    if directory_entries(&location.repo, locks)?
        .iter()
        .any(|path| path.file_name().is_none_or(|name| name != "prompt-writers"))
        || directory_entries(&location.repo, &locks.join("prompt-writers"))?.len() != 1
    {
        return Err("an active or retained writer or receipt lease blocks recovery".into());
    }
    let mut dirs = vec![scope.to_path_buf()];
    for path in directory_entries(&location.repo, scope)? {
        let metadata = fs::symlink_metadata(location.repo.join(&path)).map_err(error)?;
        if metadata.is_dir() {
            dirs.push(path);
        }
    }
    for dir in dirs {
        for path in directory_entries(&location.repo, &dir)? {
            if path.extension().is_some_and(|ext| ext == "log") {
                let text = read_text(&location.repo, &path)?;
                if field(dispatch_header(&text)?, "terminal_state")? == "started" {
                    return Err("an unterminated routed attempt blocks recovery".into());
                }
            }
        }
        let host = dir.join("host-attempts");
        for path in directory_entries(&location.repo, &host)? {
            if path.extension().is_some_and(|ext| ext == "json") {
                let attempt = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .ok_or("invalid host attempt name")?;
                if !segment(attempt) {
                    return Err("unsafe host attempt name".into());
                }
                let state = dispatch::host_attempt_state::HostAttemptState::decode_immutable(
                    &read(&location.repo, &path)?,
                )
                .map_err(error)?;
                let log = host.join(format!("{attempt}.log.md"));
                if state.attempt_id != attempt
                    || !same_path(
                        location,
                        state.log_path.to_str().ok_or("invalid host log path")?,
                        &log,
                    )
                {
                    return Err("host attempt custody is ambiguous".into());
                }
                let text = read_text(&location.repo, &log)?;
                let header = text
                    .split("---STDOUT---")
                    .next()
                    .ok_or("missing host log header")?;
                if !matches!(field(header, "terminal_state")?, "completed" | "abandoned") {
                    return Err("an unresolved host attempt blocks recovery".into());
                }
            }
        }
    }
    Ok(())
}

fn value_digest(value: &Value) -> Result<String, String> {
    Ok(digest_bytes(&serde_json::to_vec(value).map_err(error)?))
}

/// The verification phases a recovery owes. TEST is always owed, and AUDIT only
/// when the AUDIT decision of the task requires it.
fn recovery_phases(location: &Location) -> Result<&'static [&'static str], String> {
    let prompt = read_text(&location.repo, &location.prompt)?;
    let decision =
        super::converge_check::audit_requirement_for(&location.repo, &prompt, &location.task);
    Ok(if decision.required {
        &["test", "audit"]
    } else {
        &["test"]
    })
}

fn verification_logs(location: &Location) -> Result<BTreeMap<String, String>, String> {
    file_binding(
        &location.repo,
        &location.task_dir.join("host-attempts/.recovery-path-check"),
    )?;
    let scan = scan_plan_log_dir(&location.repo.join(&location.task_dir), &location.task);
    if scan.directory_unreadable.is_some() || !scan.malformed_files.is_empty() {
        return Err("unreadable or malformed recovery verification logs".into());
    }
    let mut logs = BTreeMap::new();
    for phase in recovery_phases(location)? {
        for attempt in scan.attempts_by_phase.get(*phase).into_iter().flatten() {
            let prefix = if attempt.file_name.ends_with(".log.md") {
                location.task_dir.join("host-attempts")
            } else {
                location.task_dir.clone()
            };
            let relative = prefix.join(&attempt.file_name);
            logs.insert(
                path_text(&relative)?,
                digest_bytes(&read(&location.repo, &relative)?),
            );
        }
    }
    Ok(logs)
}

fn artifact_snapshot(location: &Location, delta: &[DeltaEntry]) -> Result<Value, String> {
    let paths = delta
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    for path in &paths {
        file_binding(&location.repo, Path::new(path))?;
    }
    serde_json::to_value(
        pipeline::report::artifact_snapshot(&location.repo, &paths).map_err(error)?,
    )
    .map_err(error)
}

fn verify_candidate(
    location: &Location,
    prompt: &str,
    candidate: &Value,
    sealed: bool,
) -> Result<Sources, String> {
    if candidate["version"] != 1 || candidate["mode"] != MODE {
        return Err("unknown implementation recovery candidate".into());
    }
    let recorded = &candidate["sources"];
    let authorization = Path::new(string(recorded, "authorization_path")?);
    let snapshot = if sealed {
        RecoverySnapshot::Sealed(recorded)
    } else {
        RecoverySnapshot::Current
    };
    let sources = collect_sources(location, prompt, authorization, snapshot)?;
    if sources.value() != *recorded {
        return Err("implementation recovery source evidence changed".into());
    }
    if !sealed && artifact_snapshot(location, &sources.delta)? != candidate["artifacts"] {
        return Err("candidate product artifacts changed".into());
    }
    Ok(sources)
}

fn phase_record(
    location: &Location,
    sources: &Sources,
    phase: &str,
    attempt: &str,
    prefix: &str,
) -> Result<EvidenceRecord, String> {
    let record = location
        .store
        .read(&sources.current_run_id, &format!("{prefix}-{attempt}"))
        .map_err(error)?;
    if record.schema_version != 1
        || record.source_kind != prefix
        || record.run_id != sources.current_run_id
        || record.attempt_id.as_deref() != Some(attempt)
        || record.operation_id != attempt
        || record.task_id.as_deref() != Some(&location.task)
        || record.phase != phase
        || record.content_hash != value_digest(&record.content)?
    {
        return Err(format!("invalid retained {prefix} evidence for {phase}"));
    }
    Ok(record)
}

fn adoption_binding(candidate: &Value, sources: &Sources) -> Result<String, String> {
    Ok(format!(
        "{} {} {} {} {}",
        value_digest(candidate)?,
        sources.base_commit,
        sources.final_commit,
        sources.contract_sha256,
        sources.delta_sha256
    ))
}

fn check_phase_verdict(phase: &str, raw: &str, binding: &str) -> Result<(), String> {
    let visible = super::dispatch::bounded_visible_lines(raw)?;
    if phase == "test" {
        return pipeline::task_spec::test_verdict(&visible).map_err(|error| error.to_string());
    }
    pipeline::task_spec::audit_verdict(&visible)?;
    let mut findings = visible
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Recovery Adoption"));
    if findings.next() != Some(&format!("APPROVE {binding}")) || findings.next().is_some() {
        return Err("AUDIT requires one matching Recovery Adoption APPROVE finding".into());
    }
    Ok(())
}

fn check_observation(content: &Value) -> Result<(), String> {
    let before = string(content, "before_paths_sha256")?;
    if content["native_terminal_state"] != "completed"
        || content["status"] != "unchanged"
        || content["after_paths_sha256"] != before
        || !hex(before, &[64])
        || !content
            .as_object()
            .is_some_and(|fields| fields.contains_key("changed_paths"))
        || !content["changed_paths"].is_null()
    {
        return Err("verification requires an unchanged workdir observation".into());
    }
    string(content, "sampled_before")?;
    string(content, "sampled_after")?;
    Ok(())
}

fn phase_evidence(
    location: &Location,
    sources: &Sources,
    candidate: &Value,
    path: &str,
    phase: &str,
    pending_placement: Option<&EvidenceRecord>,
) -> Result<Value, String> {
    let log = read_text(&location.repo, Path::new(path))?;
    let header = dispatch_header(&log)?;
    let h = |name| field(header, name);
    let attempt = h("attempt_id")?;
    let executor = h("executor")?;
    let session_id = h("session_id")?;
    let short_head = h("git_head")?;
    let (stdout, stderr) = log
        .split_once("---STDOUT---")
        .and_then(|(_, output)| output.rsplit_once("---STDERR---"))
        .ok_or("verification output missing")?;
    let started = dispatch::host_session::epoch_seconds(h("timestamp_start")?).map_err(error)?;
    let ended = dispatch::host_session::epoch_seconds(h("timestamp_end")?).map_err(error)?;
    let log_name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid verification log path")?;
    if executor == "host-subagent"
        || header.lines().any(|line| line.starts_with("host:"))
        || !segment(attempt)
        || !segment(executor)
        || location.task_dir.join(log_name) != Path::new(path)
        || !log_name.ends_with(&format!("-{}-{phase}-{executor}.log", location.task))
        || h("task_id")? != location.task
        || h("phase")? != phase
        || h("terminal_state")? != "completed"
        || h("exit_code")? != "0"
        || !observed_session(executor, stdout, session_id)
        || [
            sources.original_attempt.session.as_str(),
            sources.retry_attempt.session.as_str(),
        ]
        .contains(&session_id)
        || !(7..=sources.final_commit.len()).contains(&short_head.len())
        || !sources.final_commit.starts_with(short_head)
        || git_text(
            &location.repo,
            &["rev-parse", "--verify", &format!("{short_head}^{{commit}}")],
        )?
        .trim()
            != sources.final_commit
        || started < sources.retry_attempt.started
        || ended < started
    {
        return Err(format!("recovery {phase} requires a completed independent routed attempt at the candidate commit"));
    }

    let retained_placement;
    let placement = if let Some(placement) = pending_placement {
        if placement.attempt_id.as_deref() != Some(attempt) {
            return Err("recovery placement attempt differs from its dispatch log".into());
        }
        placement
    } else {
        retained_placement = phase_record(location, sources, phase, attempt, PLACEMENT)?;
        &retained_placement
    };
    let retained = phase_record(location, sources, phase, attempt, "phase")?;
    let phase_binding = phase_record(location, sources, phase, attempt, "phase-binding")?;
    let observation = phase_record(location, sources, phase, attempt, "workdir-observation")?;
    let link = &placement.content;
    let phase_inputs = &phase_binding.content;
    let prompt_sha = string(phase_inputs, "prompt_sha256")?;
    let spec_sha = string(link, "spec_sha256")?;
    let native_spec_sha = string(link, "native_spec_sha256")?;
    let diff_sha = string(link, "dispatch_diff_sha256")?;
    let raw: Vec<u8> =
        serde_json::from_value(retained.content["raw_bytes"].clone()).map_err(error)?;
    let receipt_sha = digest_bytes(&raw);
    let log_sha = digest_bytes(log.as_bytes());
    let adoption = adoption_binding(candidate, sources)?;
    if placement.source_version != "1"
        || link["version"] != 1
        || link["binding"] != adoption
        || placement.parent_attempt_id.as_deref() != Some(&sources.retry_attempt.id)
        || link["session"] != session_id
        || link["executor"] != executor
        || link["log_path"] != path
        || link["log_sha256"] != log_sha
        || link["stdout_sha256"] != digest_bytes(stdout.as_bytes())
        || link["stderr_sha256"] != digest_bytes(stderr.as_bytes())
        || link["phase_evidence_sha256"] != retained.content_hash
        || link["phase_binding_sha256"] != phase_binding.content_hash
        || link["observation_sha256"] != observation.content_hash
        || link["receipt_sha256"] != receipt_sha
        || link["artifacts"] != candidate["artifacts"]
        || link["prompt_sha256"] != prompt_sha
        || !hex(prompt_sha, &[64])
        || !hex(spec_sha, &[64])
        || !hex(native_spec_sha, &[64])
        || !hex(diff_sha, &[64])
        || !hex(string(link, "placed_prompt_sha256")?, &[64])
        || phase_inputs["expected_workdir_observation_version"] != 1
        || !phase_inputs["snapshots"].is_object()
        || !phase_inputs
            .as_object()
            .is_some_and(|fields| fields.contains_key("membership"))
        || phase_inputs["run_id"] != sources.current_run_id
        || phase_inputs["task"] != location.task
        || phase_inputs["phase"] != phase
        || phase_inputs["attempt"] != attempt
        || phase_inputs["head_sha"] != sources.final_commit
        || [placement, &retained, &phase_binding, &observation]
            .iter()
            .any(|record| record.plan_generation.as_deref() != Some(prompt_sha))
        || !retained
            .content
            .as_object()
            .is_some_and(|fields| fields.contains_key("validation_error"))
        || !retained.content["validation_error"].is_null()
        || retained.content["raw_content"] != std::str::from_utf8(&raw).map_err(error)?
        || observation.source_version != "1"
    {
        return Err(format!(
            "recovery {phase} placement or retained evidence is incomplete or mismatched"
        ));
    }
    check_observation(&observation.content)?;
    if header
        .lines()
        .any(|line| line.starts_with("evidence_contract:"))
    {
        match h("evidence_contract")? {
            "v1" => {}
            "v2" if h("commit")? == sources.final_commit
                && h("prompt_sha256")? == prompt_sha
                && h("receipt_sha256")? == receipt_sha
                && h("spec_sha256")? == native_spec_sha
                && same_path(location, h("plan_scope")?, &location.prompt)
                && h("diff_sha256")? == diff_sha => {}
            _ => return Err(format!("incomplete or mismatched v2 {phase} evidence")),
        }
    }
    check_phase_verdict(phase, std::str::from_utf8(&raw).map_err(error)?, &adoption)?;
    Ok(
        json!({"attempt": attempt, "session": session_id, "started": started, "ended": ended, "tier": h("tier").ok(),
        "log_sha256": log_sha, "placement_sha256": placement.content_hash, "placement": link}),
    )
}

fn verification(
    location: &Location,
    sources: &Sources,
    candidate: &Value,
) -> Result<(Option<Value>, Option<Value>), String> {
    let baseline: BTreeMap<String, String> =
        serde_json::from_value(candidate["prior_logs"].clone()).map_err(error)?;
    let mut logs = verification_logs(location)?;
    for (path, digest) in baseline {
        if logs.remove(&path).as_ref() != Some(&digest) {
            return Err("prior verification history changed".into());
        }
    }
    let scan = scan_plan_log_dir(&location.repo.join(&location.task_dir), &location.task);
    let mut phase = |name: &str| -> Result<Option<Value>, String> {
        let fresh = scan
            .attempts_by_phase
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|attempt| {
                let relative = if attempt.file_name.ends_with(".log.md") {
                    location.task_dir.join("host-attempts")
                } else {
                    location.task_dir.clone()
                }
                .join(&attempt.file_name);
                let path = path_text(&relative).ok()?;
                logs.remove(&path).map(|_| path)
            })
            .collect::<Vec<_>>();
        match fresh.as_slice() {
            [] => Ok(None),
            [path] => phase_evidence(location, sources, candidate, path, name, None).map(Some),
            _ => Err(format!("superseding recovery {name} attempt")),
        }
    };
    let test = phase("test")?;
    let audit = if recovery_phases(location)?.contains(&"audit") {
        phase("audit")?
    } else {
        None
    };
    if !logs.is_empty() {
        return Err("verification logs changed during recovery validation".into());
    }
    if let Some(audit) = &audit {
        let test = test
            .as_ref()
            .ok_or("recovery AUDIT lacks its preceding TEST")?;
        if test["session"] == audit["session"]
            || test["attempt"] == audit["attempt"]
            || test["ended"].as_u64() > audit["started"].as_u64()
        {
            return Err("recovery TEST and AUDIT are not independent ordered attempts".into());
        }
    }
    Ok((test, audit))
}

fn validate_record(location: &Location, prompt: &str, record: &Value) -> Result<Sources, String> {
    if record["version"] != 1 || record["mode"] != MODE || record["limitation"] != LIMITATION {
        return Err("unknown implementation recovery record".into());
    }
    let candidate = location
        .record(CANDIDATE)?
        .ok_or("recovery candidate missing")?;
    let sources = verify_candidate(location, prompt, &candidate, true)?;
    let (test, audit) = verification(location, &sources, &candidate)?;
    if test.is_none() || (audit.is_none() && recovery_phases(location)?.contains(&"audit")) {
        return Err("implementation recovery requires normal TEST and AUDIT placement".into());
    }
    if record["candidate_sha256"] != value_digest(&candidate)?
        || record["sources"] != candidate["sources"]
        || record["test"] != json!(test)
        || record["audit"] != json!(audit)
    {
        return Err("implementation recovery record conflicts with validated verification".into());
    }
    Ok(sources)
}

fn recovery_receipt(kind: &str, record: &Value) -> Result<String, String> {
    let sources = &record["sources"];
    let issuer = &sources["issuer_execution"];
    let (mode, outcome) = if kind == CANDIDATE {
        ("implementation-recovery-candidate", "verification-pending")
    } else {
        (MODE, "recovered-in-conversation")
    };
    Ok(format!(
        "# Pipeline implementation recovery receipt\n\nmode: {mode}\ntask: {}\nrun_id: {}\nfinal_commit: {}\nrecord_sha256: {}\nexecutable_path: {}\nexecutable_sha256: {}\nexecution_binding_sha256: {}\nbinding_scope: standalone\noverall: pass\n\noutcome: {outcome}\n\n{LIMITATION}\n",
        string(sources, "task")?, string(sources, "current_run_id")?, string(sources, "final_commit")?,
        value_digest(record)?, string(issuer, "executable_path")?, string(issuer, "executable_sha256")?,
        string(issuer, "execution_binding_sha256")?,
    ))
}

fn read_publication(location: &Location, kind: &str) -> Result<Option<Value>, String> {
    Ok(read_published_record(location, kind)?.map(|record| record.content))
}

fn read_published_record(
    location: &Location,
    kind: &str,
) -> Result<Option<EvidenceRecord>, String> {
    let (mirror, receipt) = publication_paths(location, kind);
    let mirror = read_validated_bytes(&location.repo, &mirror)?;
    let receipt = read_validated_bytes(&location.repo, &receipt)?;
    let Some(record) = location.immutable_record(kind)? else {
        return if mirror.is_none() && receipt.is_none() {
            Ok(None)
        } else {
            Err("unpublished implementation recovery evidence".into())
        };
    };
    if mirror.as_deref() != Some(&serde_json::to_vec_pretty(&record.content).map_err(error)?)
        || receipt.as_deref() != Some(recovery_receipt(kind, &record.content)?.as_bytes())
    {
        return Err("implementation recovery publication is missing or conflicts".into());
    }
    Ok(Some(record))
}

fn publication_paths(location: &Location, kind: &str) -> (PathBuf, PathBuf) {
    let (name, receipt) = if kind == CANDIDATE {
        ("candidate.json", "candidate.receipt.md")
    } else {
        ("record.json", "recovery.receipt.md")
    };
    (
        location.recovery_dir.join(name),
        location.recovery_dir.join(receipt),
    )
}

fn optional_location(repo: &Path, prompt: &Path, task: &str) -> Result<Option<Location>, String> {
    let mut relative = prompt.strip_prefix(repo).unwrap_or(prompt);
    if relative.is_absolute() {
        let root = repo.canonicalize().map_err(error)?;
        let Ok(path) = prompt.strip_prefix(root) else {
            return Ok(None);
        };
        relative = path;
    }
    let name = path_text(relative)?;
    if name
        .strip_prefix(".dev/plans/")
        .and_then(|name| name.strip_suffix(".prompt.md"))
        .is_none_or(|scope| !segment(scope))
        || !task.strip_prefix("T-").is_some_and(|digits| {
            digits.len() == 2 && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return Ok(None);
    }
    let scope = name
        .strip_prefix(".dev/plans/")
        .and_then(|name| name.strip_suffix(".prompt.md"))
        .unwrap();
    let directory = PathBuf::from(".dev/pipeline")
        .join(scope)
        .join(task)
        .join(EVENT);
    file_binding(repo, &directory.join("candidate.json"))?;
    match fs::symlink_metadata(repo.join(directory)) {
        Ok(_) => Location::new(repo, relative, task).map(Some),
        Err(err) if err.kind() == ErrorKind::NotFound && !repo.join(".git").exists() => Ok(None),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            Location::new(repo, relative, task).map(Some)
        }
        Err(err) => Err(error(err)),
    }
}

pub(super) fn read_recovery(
    repo: &Path,
    prompt_path: &Path,
    prompt: &str,
    task: &str,
) -> Result<Option<RecoveredImplementation>, String> {
    let Some(location) = optional_location(repo, prompt_path, task)? else {
        return Ok(None);
    };
    let Some(record) = read_publication(&location, EVENT)? else {
        return Ok(None);
    };
    if read_text(&location.repo, &location.prompt)? != prompt
        || read_publication(&location, CANDIDATE)?.is_none()
    {
        return Err("execution prompt or candidate changed during recovery validation".into());
    }
    let before_head = head(&location.repo)?;
    let sources = validate_record(&location, prompt, &record)?;
    verify_issuer(&location, &sources.issuer_execution)?;
    if head(&location.repo)? != before_head
        || read_text(&location.repo, &location.prompt)? != prompt
    {
        return Err("worktree or prompt moved during recovery validation".into());
    }
    Ok(Some(RecoveredImplementation {
        retry_started: sources.retry_attempt.started,
        test_started: record["test"]["started"]
            .as_u64()
            .ok_or("recovery TEST start missing")?,
        test_tier: match record["test"]["tier"].as_str() {
            Some("light") => Some(dispatch::model_tier::ModelTier::Light),
            Some("standard") => Some(dispatch::model_tier::ModelTier::Standard),
            Some("deep") => Some(dispatch::model_tier::ModelTier::Deep),
            _ => None,
        },
    }))
}

fn verify_issuer(location: &Location, issuer: &Execution) -> Result<(), String> {
    let envelope = receipt_envelope(
        Some("standalone"),
        Some(&location.repo.join(&location.prompt)),
    )?;
    if issuer.execution_binding_sha256 != envelope.execution_binding_sha256
        || issuer.executable_path != envelope.executable_path
        || issuer.executable_sha256 != envelope.executable_sha256
    {
        return Err("current executable does not own the preflight issuer binding".into());
    }
    Ok(())
}

pub(super) enum VerificationAdmission {
    Ordinary,
    Reuse,
    Candidate(Box<CandidateVerification>),
}

pub(super) struct CandidateVerification {
    location: Location,
    candidate: Value,
    sources: Sources,
    phase: String,
    binding: String,
    dispatch_diff_sha256: String,
}

enum VerificationSelection {
    Ordinary,
    Sealed,
    Candidate(Location, Value, Box<Sources>),
}

fn select_verification(
    repo: &Path,
    prompt_path: &Path,
    prompt: &str,
    task: &str,
) -> Result<VerificationSelection, String> {
    let Some(location) = optional_location(repo, prompt_path, task)? else {
        return Ok(VerificationSelection::Ordinary);
    };
    if read_recovery(repo, prompt_path, prompt, task)?.is_some() {
        return Ok(VerificationSelection::Sealed);
    }
    let Some(publication) = read_published_record(&location, CANDIDATE)? else {
        return Ok(VerificationSelection::Ordinary);
    };
    let candidate = &publication.content;
    if candidate["version"] != 1 || candidate["mode"] != MODE {
        return Err("unknown implementation recovery candidate".into());
    }
    let recorded = &candidate["sources"];
    let history = implementation_history(&location)?;
    let retry_log = string(&recorded["retry_attempt"], "log")?;
    let retry = history
        .iter()
        .position(|attempt| location.task_dir.join(&attempt.file_name) == Path::new(retry_log))
        .ok_or("candidate retry is missing from implementation history")?;
    if retry + 1 == history.len() {
        let sources = verify_candidate(&location, prompt, candidate, false)?;
        return Ok(VerificationSelection::Candidate(
            location,
            publication.content,
            Box::new(sources),
        ));
    }

    quiescent(&location)?;
    let current_head = head(&location.repo)?;
    let sources = collect_sources(
        &location,
        prompt,
        Path::new(string(recorded, "authorization_path")?),
        RecoverySnapshot::Superseded(recorded),
    )?;
    if sources.value() != *recorded {
        return Err("implementation recovery source evidence changed".into());
    }
    let prior_logs = candidate["prior_logs"]
        .as_object()
        .ok_or("candidate verification log bindings missing")?;
    if !prior_logs.is_empty() {
        let observed = verification_logs(&location)?;
        if prior_logs.iter().any(|(path, sha)| {
            observed.get(path).map(String::as_str) != sha.as_str() || sha.as_str().is_none()
        }) {
            return Err("candidate verification logs changed".into());
        }
    }
    verify_completed_correction(
        &location,
        prompt,
        &publication,
        &sources,
        &history,
        retry,
        &current_head,
    )?;
    if head(&location.repo)? != current_head
        || read_text(&location.repo, &location.prompt)? != prompt
        || read_published_record(&location, CANDIDATE)?.as_ref() != Some(&publication)
    {
        return Err("superseding implementation inputs changed during verification".into());
    }
    quiescent(&location)?;
    Ok(VerificationSelection::Ordinary)
}

fn verify_completed_correction(
    location: &Location,
    prompt: &str,
    publication: &EvidenceRecord,
    sources: &Sources,
    history: &[AttemptEvidence],
    retry: usize,
    current_head: &str,
) -> Result<(), String> {
    let (latest, earlier) = history
        .split_last()
        .ok_or("implementation history is missing")?;
    let mut ids = HashSet::new();
    let mut previous_start = 0;
    for entry in history {
        let h = |name| entry.headers.get(name).map(String::as_str);
        let id = h("attempt_id")
            .filter(|id| segment(id))
            .ok_or("invalid implementation attempt identity")?;
        let start = dispatch::host_session::epoch_seconds(
            h("timestamp_start").ok_or("implementation start time missing")?,
        )
        .map_err(error)?;
        if !ids.insert(id)
            || h("task_id") != Some(&location.task)
            || h("phase") != Some("implement")
            || start < previous_start
        {
            return Err("ambiguous implementation history".into());
        }
        previous_start = start;
    }

    let final_commit = status_field(prompt, "Task Final Commit")?;
    let dispatch_commit = attempt_start_commit(location, latest)?;
    let (attempt, dirty, _) = terminal_attempt(
        location,
        &location.task_dir.join(&latest.file_name),
        "completed",
        "0",
        &dispatch_commit,
        final_commit,
    )?;
    let latest_token = latest
        .file_name
        .splitn(4, '-')
        .take(3)
        .collect::<Vec<_>>()
        .join("-");
    if earlier.iter().any(|entry| {
        entry.headers.get("session_id") == Some(&attempt.session)
            || entry.file_name.starts_with(&format!("{latest_token}-"))
    }) || dirty.iter().any(|path| !is_workflow_path(location, path))
        || attempt.executor != sources.retry_attempt.executor
        || attempt.route_digest != sources.retry_attempt.route_digest
    {
        return Err(
            "superseding implementation has conflicting session, route or worktree evidence".into(),
        );
    }
    for entry in &earlier[retry..] {
        let end = entry
            .headers
            .get("timestamp_end")
            .ok_or("earlier implementation end time missing")?;
        if dispatch::host_session::epoch_seconds(end).map_err(error)? > attempt.started {
            return Err("superseding implementation overlaps an earlier attempt".into());
        }
    }

    let run = &sources.current_run_id;
    let run_members = members(&location.store, run)?;
    let expected = expected_implementation(location, run, &attempt.id)?;
    if publication.recorded_at_unix_ms >= expected.recorded_at_unix_ms
        || expected.recorded_at_unix_ms / 1000 > attempt.started
    {
        return Err(
            "superseding implementation was not expected after the candidate and before dispatch"
                .into(),
        );
    }
    verify_attempt_association(location, run, &run_members, &attempt)?;
    for id in run_members.iter().filter(|id| id.starts_with("usage-")) {
        let record = location.store.read(run, id).map_err(error)?;
        if record.phase == "implement"
            && record.task_id.as_deref() == Some(&location.task)
            && record.recorded_at_unix_ms > publication.recorded_at_unix_ms
            && record
                .attempt_id
                .as_deref()
                .is_none_or(|id| !ids.contains(id))
        {
            return Err("implementation usage has no corresponding native log".into());
        }
    }

    let pin = read_text(&location.repo, &location.pin_path())?;
    let issuer = if digest_bytes(pin.as_bytes()) == sources.issuer_execution.preflight_sha256 {
        sources.issuer_execution.clone()
    } else {
        let original = location.store.read(run, "run").map_err(error)?;
        executions(location, run, &pin, &original, &run_members)?.1
    };
    verify_issuer(location, &issuer)?;

    let (_, allowlist) = task_contract(prompt, &location.task)?;
    let base = status_field(prompt, "Task Base Commit")?;
    full_commit(&location.repo, base)?;
    verify_unchanged_task_paths(location, &sources.base_commit, base, &allowlist)?;
    git(
        &location.repo,
        &[
            "merge-base",
            "--is-ancestor",
            &sources.final_commit,
            &dispatch_commit,
        ],
    )?;
    let correction = delta(location, &dispatch_commit, final_commit)?;
    if !correction
        .iter()
        .any(|entry| super::boundary_check::allowlist_contains(&allowlist, &entry.path))
    {
        return Err(
            "superseding implementation has no correction within the task allowlist".into(),
        );
    }
    let full_delta = task_delta(location, base, final_commit, &allowlist)?;
    verify_task_commit(location, final_commit, current_head, &allowlist)?;
    check_product(location, &full_delta)?;
    Ok(())
}

pub(super) fn admit_verification(
    repo: &Path,
    prompt_path: &Path,
    task: &str,
    phase: &str,
    routed_local: bool,
) -> Result<VerificationAdmission, String> {
    let Some(location) = optional_location(repo, prompt_path, task)? else {
        return Ok(VerificationAdmission::Ordinary);
    };
    let prompt = read_text(&location.repo, &location.prompt)?;
    let (location, candidate, sources) =
        match select_verification(repo, prompt_path, &prompt, task)? {
            VerificationSelection::Ordinary => return Ok(VerificationAdmission::Ordinary),
            VerificationSelection::Sealed if routed_local => {
                return Ok(VerificationAdmission::Reuse)
            }
            VerificationSelection::Sealed => return Ok(VerificationAdmission::Ordinary),
            VerificationSelection::Candidate(location, candidate, sources) => {
                (location, candidate, *sources)
            }
        };
    if !routed_local {
        return Err(
            "implementation recovery requires standalone local routed TEST and AUDIT".into(),
        );
    }
    quiescent(&location)?;
    verify_issuer(&location, &sources.issuer_execution)?;
    let (test, audit) = verification(&location, &sources, &candidate)?;
    match (phase, test.is_some(), audit.is_some()) {
        ("test", true, _) | ("audit", true, true) => return Ok(VerificationAdmission::Reuse),
        ("audit", false, _) => {
            return Err("implementation recovery requires normal TEST PASS before AUDIT".into())
        }
        _ => {}
    }
    let binding = adoption_binding(&candidate, &sources)?;
    let dispatch_diff_sha256 = digest_bytes(&git(&location.repo, &["diff", "--binary", "HEAD"])?);
    Ok(VerificationAdmission::Candidate(Box::new(
        CandidateVerification {
            location,
            candidate,
            sources,
            phase: phase.into(),
            binding,
            dispatch_diff_sha256,
        },
    )))
}

pub(super) fn guard_verification_commit(
    repo: &Path,
    prompt: &Path,
    text: &str,
    task: &str,
) -> Result<(), String> {
    select_verification(repo, prompt, text, task).map(|_| ())
}

impl CandidateVerification {
    pub(super) fn bind_spec(&self, spec: &mut String) {
        spec.push_str("\n## Implementation Recovery\n\n");
        spec.push_str(&format!(
            "Candidate SHA-256, base commit, final commit, contract SHA-256, delta SHA-256:\n{}\n",
            self.binding,
        ));
        if self.phase == "audit" {
            spec.push_str(&format!(
                "\nReview the exact committed delta with git diff {} {}. Determine whether the complete delta belongs to this task and is acceptable for adoption. Preserve the normal audit and its required checks.\n\nInclude one finding in the receipt:\nRecovery Adoption: APPROVE {}\n\nIf adoption is unacceptable, use REVISE in that finding and explain why.\n",
                self.sources.base_commit, self.sources.final_commit, self.binding,
            ));
        }
    }

    pub(super) fn prepare_placement(
        &self,
        attempt: &str,
        spec: &str,
        native_spec_sha: &str,
        input_prompt: &[u8],
        placed_prompt: &[u8],
        outcome: &dispatch::run::DispatchOutcome,
    ) -> Result<EvidenceRecord, String> {
        let receipt = outcome
            .evidence
            .receipt_snapshot
            .as_ref()
            .ok_or("recovery receipt snapshot missing")?;
        let session = outcome
            .evidence
            .provider_session
            .as_ref()
            .ok_or("recovery native session missing")?;
        let relative = outcome
            .log_path
            .as_deref()
            .ok_or("recovery verification log missing")?;
        let relative = binding_path_text(relative);
        let root = binding_path_text(&self.location.repo);
        let relative = relative
            .strip_prefix(&root)
            .and_then(|path| path.strip_prefix('/'))
            .unwrap_or(&relative);
        let relative = Path::new(relative);
        let log = read_text(&self.location.repo, relative)?;
        let (_, output) = log
            .split_once("---STDOUT---")
            .ok_or("recovery stdout missing")?;
        let (stdout, stderr) = output
            .rsplit_once("---STDERR---")
            .ok_or("recovery stderr missing")?;
        let spec_sha = digest_bytes(spec.as_bytes());
        let prompt_sha = digest_bytes(input_prompt);
        let prompt = std::str::from_utf8(input_prompt).map_err(error)?;
        let fresh = verify_candidate(&self.location, prompt, &self.candidate, false)?;
        if fresh != self.sources
            || read(&self.location.repo, &self.location.prompt)? != input_prompt
            || outcome.exit_code != 0
            || outcome.terminal_state != Some(TerminalState::Completed)
            || outcome.evidence.cleanup != CleanupDisposition::Confirmed
            || outcome.usage.collection != UsageCollection::Complete
            || outcome.evidence.attempt_id.as_deref() != Some(attempt)
            || outcome.evidence.spec_sha256.as_deref() != Some(native_spec_sha)
            || outcome.evidence.prompt_sha256.as_deref() != Some(&prompt_sha)
            || outcome.evidence.commit.as_deref() != Some(&self.sources.final_commit)
            || [&outcome.usage.stdout_source, &outcome.usage.stderr_source]
                .iter()
                .any(|stream| {
                    stream.as_ref().is_none_or(|stream| {
                        stream.dropped_range.is_some() || stream.read_error.is_some()
                    })
                })
            || outcome.session_id.as_deref() != Some(&session.session_id)
            || !observed_session(&session.provider, stdout, &session.session_id)
        {
            return Err("recovery verification dispatch evidence is incomplete or changed".into());
        }
        let retained = phase_record(&self.location, &self.sources, &self.phase, attempt, "phase")?;
        let inputs = phase_record(
            &self.location,
            &self.sources,
            &self.phase,
            attempt,
            "phase-binding",
        )?;
        let observation = phase_record(
            &self.location,
            &self.sources,
            &self.phase,
            attempt,
            "workdir-observation",
        )?;
        let content = json!({"version": 1, "binding": self.binding,
        "spec_sha256": spec_sha, "session": session.session_id, "executor": session.provider,
            "native_spec_sha256": native_spec_sha,
        "dispatch_diff_sha256": self.dispatch_diff_sha256,
        "log_path": path_text(relative)?, "log_sha256": digest_bytes(log.as_bytes()),
        "stdout_sha256": digest_bytes(stdout.as_bytes()), "stderr_sha256": digest_bytes(stderr.as_bytes()),
        "receipt_sha256": receipt.sha256, "phase_evidence_sha256": retained.content_hash,
        "phase_binding_sha256": inputs.content_hash, "observation_sha256": observation.content_hash,
        "prompt_sha256": prompt_sha, "placed_prompt_sha256": digest_bytes(placed_prompt),
        "artifacts": self.candidate["artifacts"],
        "evidence_refs": ([&retained, &inputs, &observation].map(|record| json!({
            "scope": record.run_id, "event_id": record.event_id,
        })))});
        let record = EvidenceRecord {
            schema_version: 1,
            event_id: format!("{PLACEMENT}-{attempt}"),
            operation_id: attempt.into(),
            run_id: self.sources.current_run_id.clone(),
            task_id: Some(self.location.task.clone()),
            attempt_id: Some(attempt.into()),
            parent_attempt_id: Some(self.sources.retry_attempt.id.clone()),
            plan_generation: Some(prompt_sha),
            phase: self.phase.clone(),
            source_kind: PLACEMENT.into(),
            source_version: "1".into(),
            recorded_at_unix_ms: super::usage_capture::unix_ms_now(),
            content_hash: value_digest(&content)?,
            content,
        };
        phase_evidence(
            &self.location,
            &self.sources,
            &self.candidate,
            string(&record.content, "log_path")?,
            &self.phase,
            Some(&record),
        )?;
        Ok(record)
    }

    pub(super) fn publish_placement(&self, record: &EvidenceRecord) -> Result<(), String> {
        let prompt = read_text(&self.location.repo, &self.location.prompt)?;
        if record.content["placed_prompt_sha256"] != digest_bytes(prompt.as_bytes())
            || verify_candidate(&self.location, &prompt, &self.candidate, false)? != self.sources
        {
            return Err("recovery inputs changed after receipt placement".into());
        }
        self.location.store.publish(record).map_err(error)?;
        Ok(())
    }
}

pub(super) fn recover(
    repo: &Path,
    prompt_path: &Path,
    task: &str,
    authorization: &Path,
    prepare: bool,
) -> Result<PathBuf, String> {
    let location = Location::new(repo, prompt_path, task)?;
    let authorization = if authorization.is_absolute() {
        authorization
            .strip_prefix(repo)
            .or_else(|_| authorization.strip_prefix(&location.repo))
            .map_err(error)?
    } else {
        authorization
    };
    file_binding(&location.repo, &location.pin_path())?;
    let _custody =
        super::pipeline_driver::OperationCustody::acquire(&location.repo, &location.scope)?;
    let token = super::dispatch::new_attempt_token();
    let mut lease = acquire_prompt_writer_lease(
        &location.repo,
        &location.repo.join(&location.prompt),
        None,
        &token,
    )
    .map_err(error)?;
    let result = publish_recovery(&location, authorization, prepare);
    match (result, lease.release_confirmed().map_err(error)) {
        (result, Ok(())) => result,
        (Ok(_), Err(cleanup)) => Err(cleanup),
        (Err(failure), Err(cleanup)) => {
            Err(format!("{failure}. Prompt lease cleanup failed: {cleanup}"))
        }
    }
}

fn publish_recovery(
    location: &Location,
    authorization: &Path,
    prepare: bool,
) -> Result<PathBuf, String> {
    quiescent(location)?;
    let prompt = read_text(&location.repo, &location.prompt)?;
    let workflow = status_field(&prompt, "Workflow")?;
    if current_task_value(&prompt) != CurrentTaskValue::Active(location.task.clone())
        || status_field(&prompt, "Current Task")? != location.task
        || !(workflow == "IMPLEMENT" || !prepare && matches!(workflow, "TEST" | "AUDIT" | "REVIEW"))
    {
        return Err("recovery requires the current standalone implementation task".into());
    }
    let sources = collect_sources(location, &prompt, authorization, RecoverySnapshot::Current)?;
    verify_issuer(location, &sources.issuer_execution)?;
    let kind = if prepare { CANDIDATE } else { EVENT };
    let record = match location.record(kind)? {
        Some(record) if record["sources"] == sources.value() => {
            if prepare {
                verify_candidate(location, &prompt, &record, false)?;
                verification(location, &sources, &record)?;
            } else {
                validate_record(location, &prompt, &record)?;
            }
            record
        }
        Some(_) => return Err("conflicting immutable implementation recovery evidence".into()),
        None => {
            let record = if prepare {
                json!({"version": 1, "mode": MODE, "sources": sources.value(),
                    "artifacts": artifact_snapshot(location, &sources.delta)?, "prior_logs": verification_logs(location)?})
            } else {
                let candidate = read_publication(location, CANDIDATE)?
                    .ok_or("prepare the recovery candidate before sealing")?;
                verify_candidate(location, &prompt, &candidate, false)?;
                let (test, audit) = verification(location, &sources, &candidate)?;
                if test.is_none()
                    || (audit.is_none() && recovery_phases(location)?.contains(&"audit"))
                {
                    return Err("implementation recovery requires normal TEST PASS and AUDIT adoption APPROVE".into());
                }
                json!({"version": 1, "mode": MODE, "limitation": LIMITATION, "sources": sources.value(),
                    "candidate_sha256": value_digest(&candidate)?, "test": test, "audit": audit})
            };
            let (mirror, receipt) = publication_paths(location, kind);
            if file_binding(&location.repo, &mirror)?.exists()
                || file_binding(&location.repo, &receipt)?.exists()
            {
                return Err("conflicting unbound recovery publication".into());
            }
            quiescent(location)?;
            if read_text(&location.repo, &location.prompt)? != prompt
                || collect_sources(location, &prompt, authorization, RecoverySnapshot::Current)?
                    != sources
            {
                return Err("recovery inputs changed during validation".into());
            }
            location.publish(kind, &sources, &record)?;
            record
        }
    };
    let (mirror, receipt) = publication_paths(location, kind);
    put(
        &location.repo,
        &mirror,
        &serde_json::to_vec_pretty(&record).map_err(error)?,
    )?;
    put(
        &location.repo,
        &receipt,
        recovery_receipt(kind, &record)?.as_bytes(),
    )?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_execution_recovery_allowlist_refuses_missing_or_empty_files() {
        let task = format!("T-{:02}", 1);
        let prompt = |files: &str| {
            format!("## Tasks\n\n- [ ] {task} — Touches `src/narrative.rs`.\n{files}")
        };
        let (_, paths) =
            task_contract(&prompt("  - **Files**: `src/declared.rs`\n"), &task).unwrap();
        assert_eq!(paths, HashSet::from(["src/declared.rs".to_string()]));
        for files in ["", "  - **Files**:\n"] {
            let error = task_contract(&prompt(files), &task)
                .map(|_| ())
                .unwrap_err();
            assert!(
                error.contains("no affected-file allowlist")
                    && error.contains(&format!("invalid Files field for {task}")),
                "{files:?}: {error}"
            );
        }
    }

    /// Runs in a child of this test binary whose working directory is a fixture
    /// repository, because the dispatch reads the branch and the abbreviated
    /// head from its working directory.
    #[test]
    fn canonical_execution_recovery_digest_matches_the_dispatched_spec() {
        const CHILD: &str = "GAL_RECOVERY_PARITY_CHILD";
        let task = format!("T-{:02}", 1);
        let git = |root: &Path, args: &[&str]| git_text(root, args).unwrap().trim().to_owned();
        let relative = ".dev/plans/parity.prompt.md";
        if std::env::var_os(CHILD).is_none() {
            let temp = tempfile::TempDir::new().unwrap();
            let repo = temp.path();
            git(repo, &["init", "-q", "-b", "main"]);
            git(repo, &["config", "core.abbrev", "7"]);
            git(repo, &["config", "user.name", "Fixture"]);
            git(repo, &["config", "user.email", "fixture@example.invalid"]);
            git(repo, &["config", "commit.gpgsign", "false"]);
            fs::create_dir_all(repo.join(".dev/plans")).unwrap();
            fs::write(repo.join(".gitignore"), ".dev/pipeline/\n").unwrap();
            fs::write(
                repo.join(relative),
                format!(
                    "## Tasks\n\n- [ ] {task} — Parity.\n  - **Files**: `product.txt`\n  - **Change**: Mentions `src/narrative.rs`.\n"
                ),
            )
            .unwrap();
            git(repo, &["add", "."]);
            git(repo, &["commit", "-q", "-m", "fixture"]);
            let output = Command::new(std::env::current_exe().unwrap())
                .current_dir(repo)
                .env(CHILD, "1")
                .args([
                    "commands::implementation_recovery::tests::canonical_execution_recovery_digest_matches_the_dispatched_spec",
                    "--exact",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let repo = std::env::current_dir().unwrap();
        let prompt = repo.join(relative);
        let task_dir = Path::new(".dev/pipeline/parity").join(&task);
        fs::create_dir_all(repo.join(&task_dir)).unwrap();
        let receipt = repo
            .join(&task_dir)
            .join(format!("{task}-implement.receipt.md"));
        fs::write(&receipt, "implement receipt\n").unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let dispatched = crate::commands::dispatch::build_spec_from_prompt(
            &prompt,
            &repo,
            "implement",
            "parity-attempt",
            Some(&task),
            None,
            None,
            false,
        )
        .unwrap()
        .0;
        let generated = dispatched
            .lines()
            .find_map(|line| line.strip_prefix("Generated: "))
            .unwrap();
        let location = Location {
            repo: repo.clone(),
            prompt: PathBuf::from(relative),
            scope: "parity".into(),
            task: task.clone(),
            task_dir,
            recovery_dir: repo.join(".dev/pipeline/parity/recovery"),
            store: EvidenceStore::open(&repo.join(".git")).unwrap(),
            record_key: "parity".into(),
        };
        let verify = |spec: &str| {
            let header = format!(
                "commit: {base}\nplan_scope: {relative}\nprompt_sha256: {}\nreceipt_sha256: {}\ndiff_sha256: {}\nspec_sha256: {}\ngit_branch: main\ntimestamp_start: {generated}\n",
                digest_bytes(&fs::read(&prompt).unwrap()),
                digest_bytes(&fs::read(&receipt).unwrap()),
                digest_bytes(&[]),
                digest_bytes(spec.as_bytes()),
            );
            verify_v2(&location, &header, &base, &[])
        };

        assert!(!dispatched.contains("- `src/narrative.rs`"), "{dispatched}");
        assert_eq!(verify(&dispatched), Ok(()), "{dispatched}");

        // The generic assembly widens through the task block. The rebuild must
        // not reproduce its digest.
        let widened =
            pipeline::task_spec::assemble_task_spec(&pipeline::task_spec::TaskSpecInput {
                task_scope: &task,
                phase: "implement",
                prompt_path: relative,
                prompt_body: &fs::read_to_string(&prompt).unwrap(),
                generated,
                git_branch: "main",
                git_head: &base[..7],
                convention_hints: None,
                receipt_path: Some(&format!(
                    ".dev/pipeline/parity/{task}/{task}-implement.receipt.md"
                )),
                agent_contract_body: None,
                fix_mode: false,
            })
            .unwrap()
            .markdown;
        assert!(widened.contains("- `src/narrative.rs`"), "{widened}");
        assert_eq!(
            verify(&widened),
            Err("v2 implementation specification cannot be verified".into())
        );
    }

    #[test]
    fn recovery_witness() {
        run_recovery_fixture("recovery_witness", false, false);
    }

    #[test]
    fn ordinary_supersession() {
        run_recovery_fixture("ordinary_supersession", true, false);
    }

    #[test]
    fn unified_audit_phases_recovery_requires_only_test_when_audit_is_not_required() {
        run_recovery_fixture(
            "unified_audit_phases_recovery_requires_only_test_when_audit_is_not_required",
            false,
            true,
        );
    }

    fn run_recovery_fixture(case: &str, supersession: bool, exempt: bool) {
        const CHILD: &str = "GAL_RECOVERY_WITNESS_CHILD";
        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let executable_sha = digest_bytes(&fs::read(&executable).unwrap());
        if std::env::var_os(CHILD).is_some() {
            let repo = std::env::current_dir().unwrap().canonicalize().unwrap();
            assert_eq!(
                executable.parent().unwrap(),
                repo.join("target/gal-pipeline/bin").join(&executable_sha)
            );
            assert!(repo.join(".git").is_dir());
            check_recovery_witness(repo, &executable, executable_sha, supersession, exempt);
            return;
        }

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        git_text(&repo, &["init", "-q"]).unwrap();
        let generation = repo.join("target/gal-pipeline/bin").join(executable_sha);
        fs::create_dir_all(&generation).unwrap();
        let private_executable = generation.join(format!("gal{}", std::env::consts::EXE_SUFFIX));
        fs::copy(executable, &private_executable).unwrap();
        let output = Command::new(private_executable)
            .current_dir(&repo)
            .env(CHILD, "1")
            .args([
                &format!("commands::implementation_recovery::tests::{case}"),
                "--exact",
                "--nocapture",
            ])
            .output()
            .unwrap();
        temp.close().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn check_recovery_witness(
        repo: PathBuf,
        executable: &Path,
        executable_sha: String,
        supersession: bool,
        exempt: bool,
    ) {
        let git = |args: &[&str]| git_text(&repo, args).unwrap().trim().to_owned();
        let product = if exempt {
            "src/product.txt"
        } else {
            "product.txt"
        };
        let risk = if exempt { "  - **Risk**: none\n" } else { "" };
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        let task = format!("T-{:02}", 1);
        let prompt_path = Path::new(".dev/plans/adoption.prompt.md");
        let task_block = format!("## Tasks\n\n- [ ] {task} — Fixture\n{risk}  - **Files**:\n    - `{product}`\n  - **Acceptance**: Verify fixture.\n");
        fs::create_dir_all(repo.join(".dev/plans")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join(".gitignore"), ".dev/pipeline/\n/target/\n").unwrap();
        fs::write(repo.join(prompt_path), &task_block).unwrap();
        fs::write(
            repo.join(".dev/project.md"),
            "## Protected Paths\n\n- `plugins/`\n",
        )
        .unwrap();
        fs::write(repo.join(product), "base\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        // The common base resolves: HEAD is the tip of main, so refs/gal/last-good decides.
        git(&["branch", "-M", "main"]);
        git(&["update-ref", "refs/gal/last-good", &base]);
        fs::write(repo.join(product), "retained\n").unwrap();
        git(&["add", product]);
        git(&["commit", "-qm", "retained"]);
        let final_commit = git(&["rev-parse", "HEAD"]);
        let prompt = format!("# Plan\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: {base}\nTask Final Commit: {final_commit}\n\n{task_block}");
        fs::write(repo.join(prompt_path), &prompt).unwrap();
        let location = Location::new(&repo, prompt_path, &task).unwrap();
        let run = "recovery-fixture";
        let common = repo.join(".git");
        let executable_path = binding_path_text(executable);
        let prompt_sha = digest_bytes(task_block.as_bytes());
        let binding = pipeline::coordinator::ExecutionBinding {
            version: pipeline::coordinator::ExecutionBinding::VERSION,
            binding_scope: "standalone".into(),
            worktree_root: binding_path_text(&repo),
            executable_path: executable_path.clone(),
            executable_sha256: executable_sha.clone(),
        }
        .digest()
        .unwrap();
        let mut execution_input = Vec::new();
        for part in ["standalone", &executable_path, &executable_sha, &prompt_sha] {
            execution_input.extend_from_slice(&(part.len() as u64).to_be_bytes());
            execution_input.extend_from_slice(part.as_bytes());
        }
        let preflight = format!("prompt: adoption.prompt.md\nrun_id: {run}\nhost: none\ndispatch_mode: routed\nbinding_scope: standalone\nexecution_digest: {}\nexecution_binding_sha256: {binding}\nexecutable_path: {executable_path}\nexecutable_sha256: {executable_sha}\noverall: pass\n", digest_bytes(&execution_input));
        let pin = location.pin_path();
        put(&repo, &pin, preflight.as_bytes()).unwrap();
        super::super::report_capture::associate_run(&common, &repo.join(&pin), run, "fixture-op")
            .unwrap();
        let publish = |id: &str, kind: &str, attempt: Option<&str>, content: Value| {
            location
                .store
                .publish(&EvidenceRecord {
                    schema_version: 1,
                    event_id: id.into(),
                    operation_id: attempt.unwrap_or("fixture-op").into(),
                    run_id: run.into(),
                    plan_generation: Some("adoption".into()),
                    task_id: Some(task.clone()),
                    attempt_id: attempt.map(str::to_owned),
                    parent_attempt_id: None,
                    phase: "implement".into(),
                    source_kind: kind.into(),
                    source_version: "1".into(),
                    recorded_at_unix_ms: 1,
                    content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
                    content,
                })
                .unwrap();
        };
        publish(
            "run",
            "run",
            None,
            json!({
                "workload": "pipeline", "worktree": binding_path_text(&repo), "prompt_path": prompt_path,
                "prompt_sha256": prompt_sha, "git_base": base, "executable_path": executable_path, "executable_sha256": executable_sha,
            }),
        );
        publish(
            "fixture-transition",
            "transition",
            None,
            json!({
                "request": {"command":"pipeline-preflight", "prompt":prompt_path, "receipt":pin},
                "detail": {"outcome":"pass", "receipt_text":preflight, "receipt_sha256":digest_bytes(preflight.as_bytes())},
            }),
        );
        let former = format!("0000000001-000000000-000000-{task}-implement-codex.log");
        let latest = format!("0000000003-000000000-000000-{task}-implement-codex.log");
        let dirty = format!("[\"{product}\"]");
        for (file, attempt, start, terminal, exit, dirt) in [
            (&former, "first", 1, "timeout-midrun", "none", "[]"),
            (&latest, "retry", 3, "no-writeback", "0", dirty.as_str()),
        ] {
            let stream = json!({"type":"thread.started", "thread_id":attempt});
            let log = format!("GAL-DISPATCH-LOG v1\nattempt_id: {attempt}\ntimestamp_start: epoch+{start}s\ntimestamp_end: epoch+{}s\nexecutor: codex\nphase: implement\ntask_id: {task}\ngit_head: {}\nexit_code: {exit}\nterminal_state: {terminal}\nsession_id: {attempt}\nroute_digest: sha256:{}\nworkdir_dirty_at_dispatch: {dirt}\n---STDOUT---\n{stream}\n---STDERR---\n", start + 1, &base[..8], "a".repeat(64));
            put(&repo, &location.task_dir.join(file), log.as_bytes()).unwrap();
            publish(
                &format!("expected-{attempt}"),
                "attempt-expected",
                Some(attempt),
                json!({"status": "expected"}),
            );
            publish(
                &format!("usage-{attempt}-fixture"),
                "attempt-usage",
                Some(attempt),
                json!({}),
            );
        }
        let implementation_receipt = location
            .task_dir
            .join(format!("{task}-implement.receipt.md"));
        put(&repo, &implementation_receipt, b"Implementation delivery\n").unwrap();
        let auth = location.task_dir.join("approval.md");
        put(&repo, &auth, format!("version: 1\nscope: adoption\ntask: {task}\nrun_id: {run}\nbase_commit: {base}\nfinal_commit: {final_commit}\nstatement: Adopt the retained fixture.\ndate: 2026-11-19\nsource: Fixture owner\n").as_bytes()).unwrap();
        let sources =
            collect_sources(&location, &prompt, &auth, RecoverySnapshot::Current).unwrap();
        let candidate = json!({"version": 1, "mode": MODE, "sources": sources.value(),
            "artifacts": artifact_snapshot(&location, &sources.delta).unwrap(), "prior_logs": {}});
        if supersession {
            assert!(matches!(
                select_verification(&repo, prompt_path, &prompt, &task).unwrap(),
                VerificationSelection::Ordinary
            ));
        }
        location.publish(CANDIDATE, &sources, &candidate).unwrap();
        if supersession {
            let (mirror, receipt) = publication_paths(&location, CANDIDATE);
            put(
                &repo,
                &mirror,
                &serde_json::to_vec_pretty(&candidate).unwrap(),
            )
            .unwrap();
            put(
                &repo,
                &receipt,
                recovery_receipt(CANDIDATE, &candidate).unwrap().as_bytes(),
            )
            .unwrap();
            check_completed_correction(&location, git, &prompt, &sources, &implementation_receipt);
        }
        let adoption = adoption_binding(&candidate, &sources).unwrap();
        let publish_phase = |attempt: &str, phase: &str, kind: &str, content: Value| {
            let record = EvidenceRecord {
                schema_version: 1,
                event_id: format!("{kind}-{attempt}"),
                operation_id: attempt.into(),
                run_id: run.into(),
                plan_generation: Some(prompt_sha.clone()),
                task_id: Some(task.clone()),
                attempt_id: Some(attempt.into()),
                parent_attempt_id: (kind == PLACEMENT).then(|| "retry".into()),
                phase: phase.into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: value_digest(&content).unwrap(),
                content,
            };
            location.store.publish(&record).unwrap();
            record.content_hash
        };
        assert_eq!(
            verification(&location, &sources, &candidate).unwrap(),
            (None, None)
        );
        let phases: &[(&str, u32)] = if exempt {
            &[("test", 5)]
        } else {
            &[("test", 5), ("audit", 7)]
        };
        for &(phase, start) in phases {
            if phase == "audit" && !supersession {
                let (mirror, receipt) = publication_paths(&location, CANDIDATE);
                put(
                    &repo,
                    &mirror,
                    &serde_json::to_vec_pretty(&candidate).unwrap(),
                )
                .unwrap();
                put(
                    &repo,
                    &receipt,
                    recovery_receipt(CANDIDATE, &candidate).unwrap().as_bytes(),
                )
                .unwrap();
                let refused = recover(&repo, prompt_path, &task, &auth, false).unwrap_err();
                assert!(refused.contains("AUDIT adoption APPROVE"), "{refused}");
            }
            let raw = if phase == "test" {
                "Verdict: PASS\nEvidence: Fixture passed.\n".to_owned()
            } else {
                format!("<!-- AUDIT_REVIEW: CLEAR -->\nRecovery Adoption: APPROVE {adoption}\n")
            };
            let input = publish_phase(
                phase,
                phase,
                "phase-binding",
                json!({
                    "run_id": run, "task": task, "phase": phase, "attempt": phase, "prompt_sha256": prompt_sha,
                    "head_sha": final_commit, "snapshots": {}, "membership": null,
                    "expected_workdir_observation_version": 1,
                }),
            );
            let raw_evidence = publish_phase(
                phase,
                phase,
                "phase",
                json!({
                    "raw_bytes": raw.as_bytes(), "raw_content": raw, "validation_error": null,
                }),
            );
            let observation = publish_phase(
                phase,
                phase,
                "workdir-observation",
                json!({
                    "native_terminal_state": "completed", "status": "unchanged", "changed_paths": null,
                    "sampled_before": "before", "sampled_after": "after",
                    "before_paths_sha256": "1".repeat(64), "after_paths_sha256": "1".repeat(64),
                }),
            );
            let stdout =
                format!("\n{{\"type\":\"thread.started\",\"thread_id\":\"{phase}-session\"}}\n");
            let stderr = "\n";
            let log = format!("GAL-DISPATCH-LOG v1\nattempt_id: {phase}\ntimestamp_start: epoch+{start}s\ntimestamp_end: epoch+{}s\nexecutor: codex\nphase: {phase}\ntask_id: {task}\ngit_head: {}\nexit_code: 0\nterminal_state: completed\nsession_id: {phase}-session\n---STDOUT---{stdout}---STDERR---{stderr}", start + 1, &final_commit[..8]);
            let log_path = location.task_dir.join(format!(
                "{start:010}-000000000-000000-{task}-{phase}-codex.log"
            ));
            put(&repo, &log_path, log.as_bytes()).unwrap();
            assert!(
                verification(&location, &sources, &candidate).is_err(),
                "raw evidence without placement"
            );
            publish_phase(
                phase,
                phase,
                PLACEMENT,
                json!({
                    "version": 1, "binding": adoption, "session": format!("{phase}-session"), "executor": "codex",
                    "log_path": path_text(&log_path).unwrap(), "log_sha256": digest_bytes(log.as_bytes()),
                    "stdout_sha256": digest_bytes(stdout.as_bytes()), "stderr_sha256": digest_bytes(stderr.as_bytes()),
                    "receipt_sha256": digest_bytes(raw.as_bytes()), "phase_evidence_sha256": raw_evidence,
                    "phase_binding_sha256": input, "observation_sha256": observation, "artifacts": candidate["artifacts"],
                    "prompt_sha256": prompt_sha, "spec_sha256": "2".repeat(64), "placed_prompt_sha256": "3".repeat(64),
                "dispatch_diff_sha256": "4".repeat(64), "native_spec_sha256": "2".repeat(64),
                }),
            );
        }
        let (test, audit) = verification(&location, &sources, &candidate).unwrap();
        if exempt {
            assert!(test.is_some() && audit.is_none());
            let (mirror, receipt) = publication_paths(&location, CANDIDATE);
            put(
                &repo,
                &mirror,
                &serde_json::to_vec_pretty(&candidate).unwrap(),
            )
            .unwrap();
            put(
                &repo,
                &receipt,
                recovery_receipt(CANDIDATE, &candidate).unwrap().as_bytes(),
            )
            .unwrap();
            recover(&repo, prompt_path, &task, &auth, false).unwrap();
            let sealed = location.record(EVENT).unwrap().unwrap();
            assert!(sealed["audit"].is_null());
            assert_eq!(
                validate_record(&location, &prompt, &sealed).unwrap(),
                sources
            );
            assert!(read_recovery(&repo, prompt_path, &prompt, &task)
                .unwrap()
                .is_some());
            assert_eq!(recovery_phases(&location).unwrap(), ["test"]);
            return;
        }
        assert_eq!(recovery_phases(&location).unwrap(), ["test", "audit"]);
        let record = json!({"version":1, "mode":MODE, "limitation":LIMITATION, "sources":sources.value(),
            "candidate_sha256": value_digest(&candidate).unwrap(), "test": test, "audit": audit});
        location.publish(EVENT, &sources, &record).unwrap();
        let durable = location.record(EVENT).unwrap().unwrap();
        assert_eq!(
            validate_record(&location, &prompt, &durable).unwrap(),
            sources
        );
        for (kind, value) in [(CANDIDATE, &candidate), (EVENT, &durable)] {
            let (mirror, receipt) = publication_paths(&location, kind);
            put(&repo, &mirror, &serde_json::to_vec_pretty(value).unwrap()).unwrap();
            put(
                &repo,
                &receipt,
                recovery_receipt(kind, value).unwrap().as_bytes(),
            )
            .unwrap();
        }
        let recovered = read_recovery(&repo, prompt_path, &prompt, &task)
            .unwrap()
            .unwrap();
        assert_eq!(recovered.retry_started, 3);
        assert_eq!(recovered.test_started, 5);
        assert!(recovered.test_tier.is_none());
        if supersession {
            assert!(matches!(
                select_verification(&repo, prompt_path, &prompt, &task).unwrap(),
                VerificationSelection::Sealed
            ));
            return;
        }
        for status in ["unavailable", "unsampled", "observed-change"] {
            assert!(check_observation(&json!({
                "native_terminal_state": "completed", "status": status,
                "sampled_before": "before", "sampled_after": "after", "changed_paths": null,
                "before_paths_sha256": "1".repeat(64), "after_paths_sha256": "1".repeat(64),
            }))
            .is_err());
        }
        for key in [
            "binding",
            "spec_sha256",
            "stdout_sha256",
            "observation_sha256",
            "receipt_sha256",
            "session",
            "artifacts",
        ] {
            let mut rejected = durable.clone();
            rejected["audit"]["placement"][key] = Value::Null;
            assert!(
                validate_record(&location, &prompt, &rejected).is_err(),
                "{key}"
            );
        }
        for finding in [
            "".into(),
            format!("Recovery Adoption: REVISE {adoption}"),
            "Recovery Adoption: APPROVE different".into(),
        ] {
            assert!(check_phase_verdict(
                "audit",
                &format!("<!-- AUDIT_REVIEW: CLEAR -->\n{finding}"),
                &adoption
            )
            .is_err());
        }
        for prefix in ["workdir-observation", "phase-binding", PLACEMENT, "phase"] {
            let file = common.join(format!(
                "gal/evidence/v1/{run}/evidence/{prefix}-audit.manifest.json"
            ));
            let bytes = fs::read(&file).unwrap();
            fs::remove_file(&file).unwrap();
            assert!(
                validate_record(&location, &prompt, &durable).is_err(),
                "{prefix}"
            );
            fs::write(file, bytes).unwrap();
        }
        assert!(
            validate_record(&location, &prompt.replace(&final_commit, &base), &durable).is_err()
        );
        fs::write(repo.join("product.txt"), "altered\n").unwrap();
        assert!(validate_record(&location, &prompt, &durable).is_err());
        fs::write(repo.join("product.txt"), "retained\n").unwrap();
        let log_path = repo.join(&location.task_dir).join(&latest);
        let retry = fs::read_to_string(&log_path).unwrap();
        fs::write(
            &log_path,
            retry.replace("terminal_state:", "evidence_contract: v2\nterminal_state:"),
        )
        .unwrap();
        assert!(validate_record(&location, &prompt, &durable).is_err());
        fs::write(&log_path, &retry).unwrap();
        let scan = scan_plan_log_dir(&repo.join(&location.task_dir), &task);
        assert!(matches!(
            super::super::converge_check::classify_phase(
                &scan.attempts_by_phase["implement"],
                true,
                false
            ),
            super::super::converge_check::PhaseVerdict::FailClosed(_)
        ));
        let newer = repo.join(&location.task_dir).join(format!(
            "0000000005-000000000-000000-{task}-implement-codex.log"
        ));
        fs::write(&newer, retry.replace("no-writeback", "completed")).unwrap();
        assert!(validate_record(&location, &prompt, &durable).is_err());
        fs::remove_file(newer).unwrap();
        let usage_manifest = common.join(format!(
            "gal/evidence/v1/{run}/evidence/usage-retry-fixture.manifest.json"
        ));
        fs::remove_file(usage_manifest).unwrap();
        assert!(validate_record(&location, &prompt, &durable).is_err());
    }

    fn check_completed_correction(
        location: &Location,
        git: impl Fn(&[&str]) -> String,
        original_prompt: &str,
        sources: &Sources,
        implementation_receipt: &Path,
    ) {
        let repo = &location.repo;
        let task = &location.task;
        let prompt_path = &location.prompt;
        let select = |prompt| select_verification(repo, prompt_path, prompt, task);
        assert!(matches!(
            select(original_prompt).unwrap(),
            VerificationSelection::Candidate(..)
        ));
        let lease =
            acquire_prompt_writer_lease(repo, &repo.join(prompt_path), None, "verify-fixture")
                .unwrap();
        let (mirror, receipt) = publication_paths(location, CANDIDATE);
        let retained = [read(repo, &mirror).unwrap(), read(repo, &receipt).unwrap()];
        let publication = read_published_record(location, CANDIDATE).unwrap().unwrap();
        fs::write(repo.join("product.txt"), "corrected\n").unwrap();
        git(&["add", "product.txt"]);
        git(&["commit", "-qm", "correction"]);
        let corrected = git(&["rev-parse", "HEAD"]);
        let prompt = original_prompt.replace(&sources.final_commit, &corrected);
        fs::write(repo.join(prompt_path), &prompt).unwrap();

        let epoch_ms = publication.recorded_at_unix_ms + 1;
        let start = epoch_ms / 1000;
        let attempt = "correction";
        let run = &sources.current_run_id;
        let expected = json!({"status": "expected"});
        for (id, kind, task, content) in [
            ("expected-correction", "attempt-expected", None, expected),
            (
                "usage-correction-fixture",
                "attempt-usage",
                Some(task.clone()),
                json!({}),
            ),
        ] {
            location
                .store
                .publish(&EvidenceRecord {
                    schema_version: 1,
                    event_id: id.into(),
                    operation_id: attempt.into(),
                    run_id: run.clone(),
                    plan_generation: Some(location.scope.clone()),
                    task_id: task,
                    attempt_id: Some(attempt.into()),
                    parent_attempt_id: None,
                    phase: "implement".into(),
                    source_kind: kind.into(),
                    source_version: "1".into(),
                    recorded_at_unix_ms: epoch_ms,
                    content_hash: value_digest(&content).unwrap(),
                    content,
                })
                .unwrap();
        }
        let native_log = location.task_dir.join(format!(
            "{start:010}-000000000-000000-{task}-implement-codex.log"
        ));
        let stream = json!({"type":"thread.started","thread_id":"correction-session"});
        let complete = format!("GAL-DISPATCH-LOG v1\nattempt_id: {attempt}\ntimestamp_start: epoch+{start}s\ntimestamp_end: epoch+{start}s\nexecutor: codex\nphase: implement\ntask_id: {task}\ngit_head: {}\nexit_code: 0\nterminal_state: completed\nsession_id: correction-session\nroute_digest: {}\nworkdir_dirty_at_dispatch: []\n---STDOUT---\n{stream}\n---STDERR---\n", &sources.final_commit[..8], sources.retry_attempt.route_digest);
        put(repo, &native_log, complete.as_bytes()).unwrap();
        assert!(matches!(
            select(&prompt).unwrap(),
            VerificationSelection::Ordinary
        ));
        for altered in [
            complete.replace("terminal_state: completed", "terminal_state: no-writeback"),
            complete.replace(
                "terminal_state: completed",
                "terminal_state: timeout-midrun",
            ),
            complete.replace("terminal_state: completed", "terminal_state: started"),
            complete.replace("task_id: ", "task_id: different-"),
            complete.replace("attempt_id: correction", "attempt_id: unbound-correction"),
            complete.replace(
                "session_id: correction-session",
                "session_id: other-session",
            ),
            complete.replace("[]", "[\"product.txt\"]"),
            complete.replace(
                &sources.retry_attempt.route_digest,
                &format!("sha256:{}", "b".repeat(64)),
            ),
            complete.replace("terminal_state:", "evidence_contract: v2\nterminal_state:"),
            complete.replace(&format!("epoch+{start}s"), "epoch+5s"),
        ] {
            fs::write(repo.join(&native_log), &altered).unwrap();
            assert!(select(&prompt).is_err(), "{altered}");
        }
        fs::write(repo.join(&native_log), &complete).unwrap();
        let candidate_receipt = repo.join(&receipt);
        fs::write(&candidate_receipt, "Changed candidate receipt.\n").unwrap();
        assert!(select(&prompt).err().unwrap().contains("publication"));
        fs::write(candidate_receipt, &retained[1]).unwrap();
        let newest = location.task_dir.join(format!(
            "{:010}-000000000-000000-{task}-implement-codex.log",
            start + 1
        ));
        put(
            repo,
            &newest,
            complete
                .replace("attempt_id: correction", "attempt_id: receipt-only")
                .replace(&format!("epoch+{start}s"), &format!("epoch+{}s", start + 1))
                .replace("terminal_state: completed", "terminal_state: no-writeback")
                .as_bytes(),
        )
        .unwrap();
        assert!(select(&prompt)
            .err()
            .unwrap()
            .contains("invalid routed completed attempt"));
        fs::remove_file(repo.join(newest)).unwrap();
        let pin = location.pin_path();
        let pin_bytes = read_text(repo, &pin).unwrap();
        fs::write(repo.join(&pin), pin_bytes.replace(run, "wrong-run")).unwrap();
        assert!(select(&prompt).is_err());
        fs::write(repo.join(pin), pin_bytes).unwrap();
        let implementation_bytes = read(repo, implementation_receipt).unwrap();
        fs::write(
            repo.join(implementation_receipt),
            "Changed historical receipt.\n",
        )
        .unwrap();
        assert!(select(&prompt).is_err());
        fs::write(repo.join(implementation_receipt), implementation_bytes).unwrap();
        fs::write(repo.join("outside.txt"), "Outside scope.\n").unwrap();
        assert!(select(&prompt).err().unwrap().contains("clean product"));
        git(&["add", "outside.txt"]);
        git(&["commit", "-qm", "out of scope"]);
        let out_of_scope = prompt.replace(&corrected, &git(&["rev-parse", "HEAD"]));
        fs::write(repo.join(prompt_path), &out_of_scope).unwrap();
        assert!(select(&out_of_scope)
            .err()
            .unwrap()
            .contains("boundary rejected product path"));
        assert_eq!(
            [read(repo, &mirror).unwrap(), read(repo, &receipt).unwrap()],
            retained
        );
        drop(lease);
        fs::remove_file(repo.join(native_log)).unwrap();
        git(&["reset", "--hard", &sources.final_commit]);
        fs::write(repo.join(prompt_path), original_prompt).unwrap();
    }
}
