//! `gal test-run`: the single test-engine entry. Parses the three modes,
//! times each stage with a heartbeat, and writes one `run.json` record plus
//! per-unit output files.

use crate::cargo_test_commands::SelectionUnit;
use pipeline::task_spec::claims_table::{
    check_claims, ClaimProof, ClaimResult, ClaimsReport, ProofOutcome,
};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How a `gal test-run` ended. The command line maps each value to its process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestRunExit {
    /// The run ended and recorded no issue.
    Success,
    /// The run recorded an issue, or it could not run.
    Error,
    /// The arguments were refused.
    Usage,
}

/// Reads the final commit of a task from the text of its prompt. The command line passes it in,
/// because the reading of a prompt status belongs to the pipeline run state.
pub type FinalCommitReader<'a> = &'a dyn Fn(&str, &str) -> Option<String>;

const SCHEMA_VERSION: u64 = 1;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const USAGE: &str =
    "usage: gal test-run --prompt <prompt> --mode task --task <T-NN> [--evidence-only] | \
gal test-run [--prompt <prompt>] --mode affected --base <rev> --head <rev> | \
gal test-run [--prompt <prompt>] --mode failures --previous <run.json> --base <rev> --head <rev>";
/// Inherited variables that change which repository git reads or what it prints.
const INHERITED_GIT_VARIABLES: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_DIFF_OPTS",
    "GIT_EXTERNAL_DIFF",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];
/// Name prefixes of the numbered variables that pass git config through the environment.
const INHERITED_GIT_VARIABLE_PREFIXES: [&str; 2] = ["GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Task,
    Affected,
    Failures,
}

impl RunMode {
    fn as_str(self) -> &'static str {
        match self {
            RunMode::Task => "task",
            RunMode::Affected => "affected",
            RunMode::Failures => "failures",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunArgs {
    pub mode: RunMode,
    pub prompt: Option<PathBuf>,
    pub task: Option<String>,
    pub base: Option<String>,
    pub head: Option<String>,
    pub previous: Option<PathBuf>,
}

/// Closed set of issue kinds a run can report.
#[cfg_attr(not(test), allow(dead_code))] // later engine stages construct most kinds
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    ScopeGap,
    UnclassifiedPath,
    BuildFailed,
    ListFailed,
    ZeroCases,
    UnsupportedHarness,
    CaseFailed,
    Timeout,
    CleanupFailed,
    RetryCarryUnavailable,
    /// A failure of the claims table check of the plan.
    ClaimsTable,
}

impl IssueKind {
    #[cfg_attr(not(test), allow(dead_code))] // read by the record writer once issues exist
    pub fn as_str(self) -> &'static str {
        match self {
            IssueKind::ScopeGap => "scope-gap",
            IssueKind::UnclassifiedPath => "unclassified-path",
            IssueKind::BuildFailed => "build-failed",
            IssueKind::ListFailed => "list-failed",
            IssueKind::ZeroCases => "zero-cases",
            IssueKind::UnsupportedHarness => "unsupported-harness",
            IssueKind::CaseFailed => "case-failed",
            IssueKind::Timeout => "timeout",
            IssueKind::CleanupFailed => "cleanup-failed",
            IssueKind::RetryCarryUnavailable => "retry-carry-unavailable",
            IssueKind::ClaimsTable => "claims-table",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Issue {
    pub kind: IssueKind,
    pub unit_id: Option<String>,
    pub path: Option<String>,
    pub symbol: Option<String>,
    pub detail: Option<String>,
}

/// Closed set of note kinds a run can record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKind {
    NoTests,
    /// A changed item sits under a cfg expression that cannot be proven on this host.
    CfgUnknown,
    /// An occurrence of a changed function name that cannot call the changed function, so the
    /// selection left it out. The detail says which and why.
    Narrowed,
    /// A rule that narrows a selection could not tell, so it kept what it would have left out.
    Fallback,
}

impl NoteKind {
    pub fn note_kind_label(self) -> &'static str {
        match self {
            NoteKind::NoTests => "no-tests",
            NoteKind::CfgUnknown => "cfg-unknown",
            NoteKind::Narrowed => "narrowed",
            NoteKind::Fallback => "fallback",
        }
    }
}

/// Something about a changed path that the reader of a run has to see, such as code that no test
/// covers. A note never changes the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub kind: NoteKind,
    pub path: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct StageRecord {
    pub name: String,
    pub start: String,
    pub end: String,
    pub elapsed_ms: u64,
    pub wait_ms: u64,
    /// Owner packages of each path that a build script input classified. Only the selection
    /// stage fills it, and it never blocks.
    pub build_input_owners: BTreeMap<String, BTreeSet<String>>,
    /// The processes whose output the stage keeps, such as the build and metadata commands.
    pub processes: Vec<StageProcess>,
}

/// One process of a stage with the raw bytes of both streams.
#[derive(Debug, Clone)]
pub struct StageProcess {
    /// The stage kind that the evidence view presents, such as `build` or `metadata`.
    pub kind: &'static str,
    pub command: String,
    /// `None` when the process did not start or ended without a code.
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

thread_local! {
    /// Captured processes of this thread that no stage has taken yet.
    static STAGE_PROCESSES: RefCell<Vec<StageProcess>> = const { RefCell::new(Vec::new()) };
}

/// Keeps the output of one process for the run record. A stage that runs on this thread takes it.
/// A process outside a stage stays until the run takes it.
pub fn testrun_capture_process(
    kind: &'static str,
    command: &str,
    result: &std::io::Result<std::process::Output>,
) {
    let (exit_code, stdout, stderr) = match result {
        Ok(output) => (
            output.status.code(),
            output.stdout.clone(),
            output.stderr.clone(),
        ),
        Err(error) => (None, Vec::new(), error.to_string().into_bytes()),
    };
    testrun_keep_process(StageProcess {
        kind,
        command: command.to_owned(),
        exit_code,
        stdout,
        stderr,
    });
}

/// Keeps one process whose streams the caller already holds.
pub fn testrun_keep_process(process: StageProcess) {
    STAGE_PROCESSES.with_borrow_mut(|kept| kept.push(process));
}

#[cfg_attr(not(test), allow(dead_code))] // later engine stages construct units
#[derive(Debug, Clone)]
pub struct UnitResult {
    pub unit_id: String,
    pub admission_seq: u64,
    pub start: String,
    pub end: String,
    pub status: String,
    pub elapsed_ms: u64,
    pub build_id: Option<String>,
    pub stdout: String,
    pub stderr: String,
}

/// Everything the record writer needs, with stage, unit and issue results
/// supplied by the caller.
pub struct RunInput {
    pub run_id: String,
    pub args: TestRunArgs,
    pub base: Option<String>,
    pub head: Option<String>,
    pub tree: Option<String>,
    pub stages: Vec<StageRecord>,
    pub selection: Vec<SelectionUnit>,
    pub units: Vec<UnitResult>,
    /// The exact case name each case unit ran, by unit id.
    pub cases: BTreeMap<String, String>,
    pub issues: Vec<Issue>,
    pub notes: Vec<Note>,
    /// The base that the diff of the selection starts at.
    pub selection_base: Option<String>,
    pub build: Option<crate::build::BuildSummary>,
    /// The evidence of each unit that ended, by unit id.
    pub evidence: BTreeMap<String, Value>,
    /// The citation of each unit that was served from the shared evidence index, by unit id.
    pub citations: BTreeMap<String, Value>,
    /// The named reason each queried unit missed the shared evidence index, by unit id.
    pub misses: BTreeMap<String, String>,
    /// The immutable contract digest of the prompt, in a run for a task.
    pub contract_digest: Option<String>,
    /// The contract digest of the task that ran, written together with the prompt digest.
    pub task_contract_digest: Option<String>,
    /// True when every unit was cited before the build, so no build ran.
    pub build_skipped: bool,
    /// What a retry run copies from the previous record of its task.
    pub carried: RetryCarry,
    /// Scope and reason of the capacity directory, when the run resolved one.
    pub capacity_scope: Option<(&'static str, &'static str)>,
}

/// The units of the previous record that a retry did not run again, with their selection
/// entries, both in the form that the record holds.
#[derive(Debug, Default)]
pub struct RetryCarry {
    pub units: Vec<Value>,
    pub selection: Vec<Value>,
}

pub fn parse_args(args: &[String]) -> Result<TestRunArgs, String> {
    let mut mode = None;
    let mut prompt = None;
    let mut task = None;
    let mut base = None;
    let mut head = None;
    let mut previous = None;
    let mut iter = args.iter().skip(1);
    while let Some(flag) = iter.next() {
        let slot = match flag.as_str() {
            "--mode" | "--prompt" | "--task" | "--base" | "--head" | "--previous" => iter
                .next()
                .filter(|value| !value.starts_with("--"))
                .ok_or_else(|| format!("{flag} requires a value"))?,
            other => return Err(format!("unknown argument '{other}'")),
        };
        let duplicate = || format!("{flag} given more than once");
        match flag.as_str() {
            "--mode" => {
                if mode.replace(slot.clone()).is_some() {
                    return Err(duplicate());
                }
            }
            "--prompt" => {
                if prompt.replace(PathBuf::from(slot)).is_some() {
                    return Err(duplicate());
                }
            }
            "--task" => {
                if task.replace(slot.clone()).is_some() {
                    return Err(duplicate());
                }
            }
            "--base" => {
                if base.replace(slot.clone()).is_some() {
                    return Err(duplicate());
                }
            }
            "--head" => {
                if head.replace(slot.clone()).is_some() {
                    return Err(duplicate());
                }
            }
            _ => {
                if previous.replace(PathBuf::from(slot)).is_some() {
                    return Err(duplicate());
                }
            }
        }
    }
    let mode = match mode.as_deref() {
        Some("task") => RunMode::Task,
        Some("affected") => RunMode::Affected,
        Some("failures") => RunMode::Failures,
        Some(other) => return Err(format!("unknown mode '{other}'")),
        None => return Err("--mode is required".to_string()),
    };
    let missing = |name: &str| format!("--{name} is required in {} mode", mode.as_str());
    let unexpected = |name: &str| format!("--{name} is not accepted in {} mode", mode.as_str());
    match mode {
        RunMode::Task => {
            if prompt.is_none() {
                return Err(missing("prompt"));
            }
            if task.is_none() {
                return Err(missing("task"));
            }
            if base.is_some() {
                return Err(unexpected("base"));
            }
            if head.is_some() {
                return Err(unexpected("head"));
            }
            if previous.is_some() {
                return Err(unexpected("previous"));
            }
        }
        RunMode::Affected | RunMode::Failures => {
            if base.is_none() {
                return Err(missing("base"));
            }
            if head.is_none() {
                return Err(missing("head"));
            }
            if task.is_some() {
                return Err(unexpected("task"));
            }
            if mode == RunMode::Affected && previous.is_some() {
                return Err(unexpected("previous"));
            }
            if mode == RunMode::Failures && previous.is_none() {
                return Err(missing("previous"));
            }
        }
    }
    Ok(TestRunArgs {
        mode,
        prompt,
        task,
        base,
        head,
        previous,
    })
}

/// Runs `work` as one named stage. While it runs, `emit` receives a
/// `TEST_RUN_HEARTBEAT: <stage> <elapsed_s>` line every `interval`. `work`
/// adds time spent waiting on locks or budget to the counter it is given.
pub fn run_stage<T>(
    name: &str,
    interval: Duration,
    emit: &(dyn Fn(&str) + Sync),
    work: impl FnOnce(&AtomicU64) -> T,
) -> (StageRecord, T) {
    let start = utc_rfc3339(SystemTime::now());
    let started = Instant::now();
    let wait = AtomicU64::new(0);
    let outside = STAGE_PROCESSES.take();
    let output = std::thread::scope(|scope| {
        let (done, signal) = mpsc::channel::<()>();
        scope.spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) = signal.recv_timeout(interval) {
                emit(&format!(
                    "TEST_RUN_HEARTBEAT: {name} {}",
                    started.elapsed().as_secs()
                ));
            }
        });
        let output = work(&wait);
        drop(done);
        output
    });
    let record = StageRecord {
        name: name.to_string(),
        start,
        end: utc_rfc3339(SystemTime::now()),
        elapsed_ms: started.elapsed().as_millis() as u64,
        wait_ms: wait.load(Ordering::Relaxed),
        build_input_owners: BTreeMap::new(),
        processes: STAGE_PROCESSES.replace(outside),
    };
    (record, output)
}

/// Name of the progress file in the run directory.
pub const PROGRESS_FILE: &str = "progress.json";

/// Progress of one run, kept in `progress.json` of the run directory while the run is alive. A
/// reader that finds a long run learns from it how much is left, without waiting for `run.json`.
pub struct RunProgress {
    path: PathBuf,
    run_id: String,
    selected: usize,
    total: AtomicU64,
    done: AtomicU64,
    capacity_wait_ms: AtomicU64,
    writer: std::sync::Mutex<()>,
}

impl RunProgress {
    /// Starts the progress of a run that selected `selected` units and writes the file. The
    /// total is the selection count until the units stage knows its jobs.
    pub fn test_run_progress_start(run_dir: &Path, run_id: &str, selected: usize) -> Self {
        let progress = Self {
            path: run_dir.join(PROGRESS_FILE),
            run_id: run_id.to_owned(),
            selected,
            total: AtomicU64::new(selected as u64),
            done: AtomicU64::new(0),
            capacity_wait_ms: AtomicU64::new(0),
            writer: std::sync::Mutex::new(()),
        };
        progress.test_run_progress_write();
        progress
    }

    /// Replaces the total with the number of jobs that the units stage found.
    pub fn test_run_progress_total(&self, total: usize) {
        self.total.store(total as u64, Ordering::Relaxed);
        self.test_run_progress_write();
    }

    /// Counts `count` more ended units and keeps the longest capacity wait seen so far.
    pub fn test_run_progress_done(&self, count: usize, capacity_wait_ms: u64) {
        self.done.fetch_add(count as u64, Ordering::Relaxed);
        self.capacity_wait_ms
            .fetch_max(capacity_wait_ms, Ordering::Relaxed);
        self.test_run_progress_write();
    }

    /// The `TEST_RUN_PROGRESS: done=<n> total=<m>` line of the current state.
    pub fn test_run_progress_line(&self) -> String {
        format!(
            "TEST_RUN_PROGRESS: done={} total={}",
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed)
        )
    }

    /// Writes the file through a temporary file, so a reader never sees half of it. A write
    /// failure is ignored, because the progress file must not fail the run.
    fn test_run_progress_write(&self) {
        let _guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = json!({
            "schema_version": 1,
            "run_id": self.run_id,
            "selected": self.selected,
            "total": self.total.load(Ordering::Relaxed),
            "done": self.done.load(Ordering::Relaxed),
            "capacity_wait_ms": self.capacity_wait_ms.load(Ordering::Relaxed),
            "updated": utc_rfc3339(SystemTime::now()),
        });
        let Some(directory) = self.path.parent() else {
            return;
        };
        let temporary = self.path.with_extension("json.tmp");
        let _ = std::fs::create_dir_all(directory)
            .and_then(|()| std::fs::write(&temporary, record.to_string()))
            .and_then(|()| std::fs::rename(&temporary, &self.path));
    }
}

/// Passes `line` to `emit`, and follows each heartbeat line with the progress line.
pub fn test_run_progress_emit(progress: &RunProgress, emit: &(dyn Fn(&str) + Sync), line: &str) {
    emit(line);
    if line.starts_with("TEST_RUN_HEARTBEAT:") {
        emit(&progress.test_run_progress_line());
    }
}

pub fn exit_code_for(issues: &[Issue]) -> TestRunExit {
    if issues.is_empty() {
        TestRunExit::Success
    } else {
        TestRunExit::Error
    }
}

fn optional(text: &Option<String>) -> Value {
    text.as_ref().map_or(Value::Null, |text| json!(text))
}

/// Writes `run.json` and the per-unit output files under `run_dir`.
pub fn write_run_record(run_dir: &Path, input: &RunInput) -> std::io::Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let mut units = Vec::new();
    for unit in &input.units {
        if !crate::selection::unit_id_is_path_safe(&unit.unit_id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unit id {:?} is not a safe path component", unit.unit_id),
            ));
        }
        let unit_dir = run_dir.join("units").join(&unit.unit_id);
        std::fs::create_dir_all(&unit_dir)?;
        std::fs::write(unit_dir.join("stdout.log"), &unit.stdout)?;
        std::fs::write(unit_dir.join("stderr.log"), &unit.stderr)?;
        let mut entry = json!({
            "unit_id": unit.unit_id,
            "admission_seq": unit.admission_seq,
            "start": unit.start,
            "end": unit.end,
            "status": unit.status,
            "elapsed_ms": unit.elapsed_ms,
            "build_id": optional(&unit.build_id),
            "stdout": format!("units/{}/stdout.log", unit.unit_id),
            "stderr": format!("units/{}/stderr.log", unit.unit_id),
            "stdout_sha256": format!("{:x}", Sha256::digest(unit.stdout.as_bytes())),
            "stderr_sha256": format!("{:x}", Sha256::digest(unit.stderr.as_bytes())),
        });
        if let Some(case) = input.cases.get(&unit.unit_id) {
            entry["case"] = json!(case);
        }
        if let Some(evidence) = input.evidence.get(&unit.unit_id) {
            entry["evidence"] = evidence.clone();
        }
        if let Some(citation) = input.citations.get(&unit.unit_id) {
            entry["citation"] = citation.clone();
        }
        if let Some(reason) = input.misses.get(&unit.unit_id) {
            entry["miss_reason"] = json!(reason);
        }
        units.push(entry);
    }
    units.extend(input.carried.units.iter().cloned());
    let mut stages = Vec::new();
    for (index, stage) in input.stages.iter().enumerate() {
        let mut processes = Vec::new();
        for (position, process) in stage.processes.iter().enumerate() {
            let folder = format!("stages/{index:02}-{position:02}-{}", process.kind);
            std::fs::create_dir_all(run_dir.join(&folder))?;
            let mut entry = json!({
                "kind": process.kind,
                "command": process.command,
                "exit_code": process.exit_code,
            });
            for (label, content) in [("stdout", &process.stdout), ("stderr", &process.stderr)] {
                let file = format!("{folder}/{label}.log");
                std::fs::write(run_dir.join(&file), content)?;
                entry[label] = json!(file);
                entry[format!("{label}_sha256")] = json!(format!("{:x}", Sha256::digest(content)));
            }
            processes.push(entry);
        }
        stages.push({
            let mut entry = json!({
                "name": stage.name,
                "start": stage.start,
                "end": stage.end,
                "elapsed_ms": stage.elapsed_ms,
                "wait_ms": stage.wait_ms,
            });
            if !stage.build_input_owners.is_empty() {
                entry["build_input_owners"] = json!(stage.build_input_owners);
            }
            if !processes.is_empty() {
                entry["processes"] = json!(processes);
            }
            entry
        });
    }
    let issues: Vec<Value> = input
        .issues
        .iter()
        .map(|issue| {
            json!({
                "kind": issue.kind.as_str(),
                "unit_id": optional(&issue.unit_id),
                "path": optional(&issue.path),
                "symbol": optional(&issue.symbol),
                "detail": optional(&issue.detail),
            })
        })
        .collect();
    let mut record = json!({
        "schema_version": SCHEMA_VERSION,
        "run_id": input.run_id,
        "mode": input.args.mode.as_str(),
        "prompt": input.args.prompt.as_ref().map(|path| path.display().to_string()),
        "task": input.args.task,
        "base": optional(&input.base),
        "head": optional(&input.head),
        "tree": optional(&input.tree),
        "target_triple": input.build.as_ref().map_or(Value::Null, |build| json!(build.target_triple)),
        "toolchain_identity": input.build.as_ref().map_or(Value::Null, |build| json!(build.toolchain_identity)),
        "build_id": input.build.as_ref().map_or(Value::Null, |build| optional(&build.build_id)),
        "build_key": input.build.as_ref().map_or(Value::Null, |build| json!(build.build_key)),
        "build_reused": input.build.as_ref().is_some_and(|build| build.build_reused),
        "build_skipped": input.build_skipped,
        "contract_digest": input.contract_digest.as_ref().map_or(Value::Null, |digest| json!(digest)),
        "task_contract_digest": input.task_contract_digest,
        "slot": input.build.as_ref().and_then(|build| build.slot).map_or(Value::Null, |slot| json!(slot)),
        "selection": input.selection.iter().map(SelectionUnit::selection_unit_json).chain(input.carried.selection.iter().cloned()).collect::<Vec<_>>(),
        "stages": stages,
        "units": units,
        "issues": issues,
    });
    if !input.notes.is_empty() {
        record["notes"] = input
            .notes
            .iter()
            .map(|note| {
                json!({
                    "kind": note.kind.note_kind_label(),
                    "path": note.path,
                    "detail": note.detail,
                })
            })
            .collect();
    }
    if let Some(base) = &input.selection_base {
        record["selection_base"] = json!(base);
    }
    if let Some((scope, reason)) = input.capacity_scope {
        record["capacity_scope"] = json!({ "scope": scope, "reason": reason });
    }
    std::fs::create_dir_all(run_dir)?;
    let path = run_dir.join("run.json");
    let text = serde_json::to_string_pretty(&record).map_err(std::io::Error::other)?;
    std::fs::write(&path, text)?;
    Ok(path)
}

pub fn plan_scope_key(prompt: &Path) -> String {
    let name = prompt
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.strip_suffix(".prompt.md")
        .or_else(|| name.strip_suffix(".md"))
        .unwrap_or(&name)
        .to_string()
}

pub fn run_dir_for(root: &Path, prompt: Option<&Path>, run_id: &str) -> PathBuf {
    let pipeline = root.join(".dev").join("pipeline");
    match prompt {
        Some(prompt) => pipeline
            .join(plan_scope_key(prompt))
            .join("test-runs")
            .join(run_id),
        None => pipeline.join("test-runs").join(run_id),
    }
}

fn new_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("run-{nanos}-{}", std::process::id())
}

/// Builds every git command of the test engine, so that a variable which the caller of `gal`
/// has set cannot change what git reads or prints.
pub fn testrun_git_command(root: &Path) -> Command {
    let mut command = pipeline::support::git_command::build_git_at(root);
    let numbered = std::env::vars_os().map(|(name, _)| name).filter(|name| {
        let name = name.to_string_lossy();
        // Windows matches the name of a variable without regard to case.
        let name = if cfg!(windows) {
            name.to_ascii_uppercase()
        } else {
            name.into_owned()
        };
        INHERITED_GIT_VARIABLE_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
    });
    for name in INHERITED_GIT_VARIABLES
        .iter()
        .map(OsString::from)
        .chain(numbered)
    {
        command.env_remove(name);
    }
    command
}

fn testrun_git_output(root: &Path, args: &[&str]) -> Option<String> {
    pipeline::support::git_command::read_nonempty_stdout(
        testrun_git_command(root).args(args).output(),
    )
}

/// The note printed when the resolved root is no git worktree. Outside a worktree the root is the
/// start directory and the run has no commit to bind to, but it still goes on.
fn testrun_no_worktree_note(root: &Path) -> String {
    format!(
        "gal test-run: {} is not inside a git worktree, so the run has no HEAD to bind to. Run it from the repository's worktree.",
        root.display()
    )
}

/// Formats `time` as `YYYY-MM-DDTHH:MM:SS.mmmZ` in UTC.
pub fn utc_rfc3339(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs() as i64;
    let millis = since.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

struct EngineContext<'a> {
    root: &'a Path,
    scope_dir: &'a Path,
    capacity: &'a crate::capacity::CapacityScope,
    progress: Option<&'a RunProgress>,
    run_id: &'a str,
    args: &'a TestRunArgs,
    head: Option<&'a str>,
}

fn issue_key(issue: &Issue) -> (&'static str, Option<&str>, Option<&str>, Option<&str>) {
    (
        issue.kind.as_str(),
        issue.unit_id.as_deref(),
        issue.path.as_deref(),
        issue.detail.as_deref(),
    )
}

/// True when a precheck found only unclassified paths in a workspace with build scripts, beside
/// at most the empty selection that such paths leave. The build stage may give those paths an
/// owner, so selection and build still run.
fn engine_precheck_defers(root: &Path, issues: &[Issue]) -> bool {
    let unclassified = |issue: &Issue| issue.kind == IssueKind::UnclassifiedPath;
    issues.iter().any(unclassified)
        && issues.iter().all(|issue| {
            unclassified(issue)
                || (issue.kind == IssueKind::ScopeGap
                    && issue.detail.as_deref()
                        == Some(crate::selection::SELECTION_EMPTY_AFTER_REMOVALS))
        })
        && crate::selection::selection_has_build_scripts(root)
}

/// The scope gap of an affected or failures run, which diffs up to its head while its build can
/// read the working copy. `named` is the object that the head option resolved to.
fn testrun_uncommitted_gap(root: &Path, args: &TestRunArgs, named: Option<&str>) -> Option<Issue> {
    if args.mode == RunMode::Task {
        return None;
    }
    let option = args.head.as_deref()?;
    let detail = match named {
        Some(head) => crate::build::ebuild_uncommitted_detail(root, head)?,
        None => format!(
            "uncommitted: the head option {option} names no object, so no compile tree can be \
             compared with the one of the working copy"
        ),
    };
    Some(testrun_unplaced_gap(detail))
}

/// A scope gap that names no unit, path or symbol.
fn testrun_unplaced_gap(detail: String) -> Issue {
    Issue {
        kind: IssueKind::ScopeGap,
        unit_id: None,
        path: None,
        symbol: None,
        detail: Some(detail),
    }
}

/// Runs `select`. After a precheck issue the selection reads a scope that is known to be wrong,
/// so a panic there becomes an issue and the run still writes its record.
fn testrun_select(
    request: &crate::selection::SelectionRequest,
    after_precheck_issue: bool,
    select: fn(&crate::selection::SelectionRequest) -> crate::selection::Selection,
) -> crate::selection::Selection {
    if !after_precheck_issue {
        return select(request);
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| select(request))).unwrap_or_else(
        |panic| {
            let reason = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no panic message");
            let mut stopped = crate::selection::selection_stopped(request);
            stopped.issues.push(testrun_unplaced_gap(format!(
                "selection stopped after a precheck issue, so it selected nothing: {reason}"
            )));
            stopped
        },
    )
}

/// Appends each precheck issue to the selection issues, unless a selection issue already says it:
/// one of the same kind with the same path, or without any path and with the same detail.
pub fn testrun_merge_precheck(precheck: Vec<Issue>, selection: &mut Vec<Issue>) {
    let selected = selection.len();
    for issue in precheck {
        let said = selection[..selected].iter().any(|found| {
            found.kind == issue.kind
                && found.path == issue.path
                && (issue.path.is_some() || found.detail == issue.detail)
        });
        if !said {
            selection.push(issue);
        }
    }
}

/// Builds and lists through the shared build stage, then runs the case and command units. The
/// selection is classified again after the build, before its units run. The returned map names
/// the exact case of each case unit.
/// Toolchain identity and target triple that evidence identities carry. A run of command units
/// alone has no build summary, so the platform then comes from the compiler.
fn testrun_platform(
    root: &Path,
    summary: Option<&crate::build::BuildSummary>,
) -> Option<(String, String)> {
    summary
        .map(|summary| {
            (
                summary.toolchain_identity.clone(),
                summary.target_triple.clone(),
            )
        })
        .or_else(|| {
            crate::toolchain::read_toolchain_identity(root)
                .ok()
                .map(|identity| (identity.digest, identity.host))
        })
}

fn run_build_and_units(
    context: &EngineContext,
    selected: &mut crate::selection::Selection,
    emit: &(dyn Fn(&str) + Sync),
) -> (
    crate::build::EngineOutcome,
    BTreeMap<String, String>,
    crate::units::ReuseReport,
) {
    use crate::units::{unitrun_build_selection, unitrun_run_stage, UnitsRequest};
    // The version is fixed before the build, because a build may rewrite files such as the lock.
    let version_mode = testrun_version_mode(context.args);
    let working_copy =
        version_mode != RunMode::Task && !crate::build::ebuild_worktree_is_clean(context.root);
    let priming = unitrun_build_selection(&selected.units);
    // A build may give an unclassified path a build script owner, so it runs for such a path even
    // when no unit needs it. An earlier issue without a unit also needs the head build.
    let build_head = selected.build_head
        || selected
            .issues
            .iter()
            .any(|issue| issue.kind == IssueKind::UnclassifiedPath)
            && crate::selection::selection_has_build_scripts(context.root);
    let mut outcome = crate::build::ebuild_run_engine(
        &crate::build::EngineRequest {
            root: context.root,
            scope_dir: context.scope_dir,
            capacity: context.capacity,
            mode: version_mode,
            head: context.head,
            selection: &priming,
            heartbeat: HEARTBEAT_INTERVAL,
            build_head,
        },
        emit,
    );
    crate::selection::selection_build_inputs_reclassify(
        context.root,
        context.args.mode,
        outcome.head_record.as_ref(),
        selected,
    );
    // No unit may stand for what the forced build found broken, so the run reports it here.
    if let Some(record) = outcome.head_record.as_ref().filter(|_| build_head) {
        let unreported = crate::build::ebuild_unreported_failures(record, &selected.units);
        outcome.issues.extend(unreported);
    }
    let listed = outcome.stages.iter().any(|stage| stage.name == "list");
    if !priming.is_empty() && !listed {
        return (outcome, BTreeMap::new(), Default::default());
    }
    // The build stage's own case run only primes the shared build, so only its listing results and
    // its build and list issues stay in the record.
    outcome.stages.retain(|stage| stage.name != "units");
    outcome
        .units
        .retain(|unit| unit.unit_id.starts_with("list-"));
    outcome.issues.retain(|issue| {
        let from_listing = issue
            .unit_id
            .as_deref()
            .is_some_and(|id| id.starts_with("list-"));
        from_listing || !matches!(issue.kind, IssueKind::CaseFailed | IssueKind::Timeout)
    });
    let toolchain = outcome
        .summary
        .as_ref()
        .map(|summary| summary.toolchain_identity.clone())
        .or_else(|| {
            crate::toolchain::read_toolchain_identity(context.root)
                .ok()
                .map(|identity| identity.digest)
        })
        .unwrap_or_default();
    let target_triple = outcome
        .summary
        .as_ref()
        .map(|summary| summary.target_triple.clone())
        .unwrap_or_default();
    let evidence_platform = testrun_platform(context.root, outcome.summary.as_ref());
    let ran = unitrun_run_stage(
        &UnitsRequest {
            root: context.root,
            scope_dir: context.scope_dir,
            capacity: context.capacity,
            progress: context.progress,
            run_id: context.run_id,
            task: context.args.task.as_deref(),
            prompt: context.args.prompt.as_deref(),
            head: context.head,
            base: selected.selection_base.as_deref(),
            selection: &selected.units,
            working_copy,
            target_triple: &target_triple,
            toolchain: &toolchain,
            admission_start: outcome.units.len() as u64,
            heartbeat: HEARTBEAT_INTERVAL,
            limits: crate::regression::RegressionLimits::regression_default_limits(),
            version_records: &outcome.version_records,
            evidence_platform: evidence_platform
                .as_ref()
                .map(|(toolchain, triple)| (toolchain.as_str(), triple.as_str())),
        },
        emit,
    );
    outcome.stages.extend(ran.stage);
    outcome.units.extend(ran.units);
    for issue in ran.issues {
        let known = outcome
            .issues
            .iter()
            .any(|existing| issue_key(existing) == issue_key(&issue));
        if !known {
            outcome.issues.push(issue);
        }
    }
    let reuse = crate::units::ReuseReport {
        evidence: ran.evidence,
        citations: ran.citations,
        misses: ran.misses,
    };
    (outcome, ran.cases, reuse)
}

/// Splits `--evidence-only` off the arguments of a test run. The flag is accepted once, and only
/// when the run is in task mode. The rest of the arguments are returned for the regular parsing.
fn testrun_split_evidence_only_flag(args: &[String]) -> Result<(Vec<String>, bool), String> {
    let mut rest: Vec<String> = args.iter().take(1).cloned().collect();
    let mut flagged = false;
    let mut mode: Option<&str> = None;
    let mut iter = args.iter().skip(1);
    while let Some(argument) = iter.next() {
        if argument == "--evidence-only" {
            if std::mem::replace(&mut flagged, true) {
                return Err(format!("{argument} given more than once"));
            }
            continue;
        }
        rest.push(argument.clone());
        if matches!(
            argument.as_str(),
            "--mode" | "--prompt" | "--task" | "--base" | "--head" | "--previous"
        ) {
            if let Some(value) = iter.next() {
                if argument == "--mode" {
                    mode = Some(value.as_str());
                }
                rest.push(value.clone());
            }
        }
    }
    if flagged && mode != Some("task") {
        return Err("--evidence-only is accepted only in task mode".to_string());
    }
    Ok((rest, flagged))
}

pub fn cmd_test_run(args: &[String], final_commit: FinalCommitReader) -> TestRunExit {
    let (mut args, evidence_only) = match testrun_split_evidence_only_flag(args) {
        Ok(split) => split,
        Err(message) => {
            eprintln!("gal test-run: {message}");
            eprintln!("{USAGE}");
            return TestRunExit::Usage;
        }
    };
    let query_head = args
        .iter()
        .position(|argument| argument == "--head")
        .filter(|&at| {
            evidence_only
                && args
                    .get(at + 1)
                    .is_some_and(|value| !value.starts_with("--"))
        })
        .and_then(|at| args.drain(at..=at + 1).next_back());
    match parse_args(&args) {
        Ok(parsed) => {
            let head = query_head.or_else(|| parsed.head.clone());
            testrun_execute(TestRunArgs { head, ..parsed }, evidence_only, final_commit)
        }
        Err(message) => {
            eprintln!("gal test-run: {message}");
            eprintln!("{USAGE}");
            TestRunExit::Usage
        }
    }
}

/// True when `id` names `unit_id` itself or a part of it, which is the unit id followed by one or
/// more suffixes of a hyphen and digits.
pub fn testrun_ledger_id_covers(id: &str, unit_id: &str) -> bool {
    let Some(rest) = id.strip_prefix(unit_id) else {
        return false;
    };
    rest.is_empty()
        || rest.strip_prefix('-').is_some_and(|suffixes| {
            suffixes.split('-').all(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
}

/// Appends the issues of the build, listing and unit stages to `issues`, then names every
/// selected unit that ended with neither a result nor an issue of those stages. It only adds.
///
/// Issues that `issues` already holds cover and excuse no unit: unit ids are final only after
/// the selection, so a unit id there names a unit of an earlier run.
fn testrun_ledger_units(
    selected: &[SelectionUnit],
    results: &[UnitResult],
    stage_issues: Vec<Issue>,
    issues: &mut Vec<Issue>,
) {
    let uncovered: Vec<&SelectionUnit> = selected
        .iter()
        .filter(|unit| {
            !results
                .iter()
                .map(|result| result.unit_id.as_str())
                .chain(
                    stage_issues
                        .iter()
                        .filter_map(|issue| issue.unit_id.as_deref()),
                )
                .any(|id| testrun_ledger_id_covers(id, &unit.id))
        })
        .collect();
    // An issue without a unit id says why a stage ran none of the units.
    let explained = stage_issues.iter().any(|issue| issue.unit_id.is_none());
    issues.extend(stage_issues);
    if uncovered.is_empty() {
        return;
    }
    let gap = |unit_id: Option<String>, detail: String| Issue {
        kind: IssueKind::ScopeGap,
        unit_id,
        path: None,
        symbol: None,
        detail: Some(detail),
    };
    if uncovered.len() < selected.len() {
        issues.extend(uncovered.into_iter().map(|unit| {
            gap(
                Some(unit.id.clone()),
                format!(
                    "ledger: selected unit {} has no result and no issue: {}",
                    unit.id, unit.command
                ),
            )
        }));
    } else if !explained {
        issues.push(gap(
            None,
            format!(
                "ledger: none of the {} selected units has a result or an issue, and no build or \
                 listing issue says why",
                selected.len()
            ),
        ));
    }
}

/// The failures run of a pipeline TEST retry for `task`. The command line takes no task in
/// failures mode, so the pipeline hands it over here.
pub fn testrun_retry_task(
    args: &[String],
    task: &str,
    final_commit: FinalCommitReader,
) -> TestRunExit {
    match parse_args(args) {
        Ok(parsed) => testrun_execute(
            TestRunArgs {
                task: Some(task.to_owned()),
                ..parsed
            },
            false,
            final_commit,
        ),
        Err(message) => {
            eprintln!("gal test-run: {message}");
            TestRunExit::Usage
        }
    }
}

/// The mode whose rules decide the worktree check and the built version. A run for a task tests
/// the Task Final Commit, also when it selects in failures mode.
fn testrun_version_mode(args: &TestRunArgs) -> RunMode {
    if args.task.is_some() {
        RunMode::Task
    } else {
        args.mode
    }
}

/// The immutable contract digest of the prompt of a run for a task, or none without a task or when
/// the prompt cannot be read.
fn testrun_contract_digest(root: &Path, args: &TestRunArgs) -> Option<String> {
    let prompt = args.prompt.as_deref().filter(|_| args.task.is_some())?;
    std::fs::read_to_string(root.join(prompt))
        .ok()
        .map(|text| pipeline::task_spec::immutable_task_digest(&text))
}

/// The contract digest of the task of a run for a task, under the condition of the prompt digest.
fn testrun_task_level_digest(root: &Path, args: &TestRunArgs) -> Option<String> {
    let prompt = args.prompt.as_deref()?;
    let task = args.task.as_deref()?;
    std::fs::read_to_string(root.join(prompt))
        .ok()
        .map(|text| pipeline::task_spec::task_contract_digest(&text, task))
}

/// True when both records describe the same contract. The task digest decides when both have it,
/// and the prompt digest otherwise.
fn testrun_carry_contract_matches(previous: &Value, input: &RunInput) -> bool {
    crate::contract_match::contract_digests_match(
        previous,
        input.task_contract_digest.as_deref(),
        input.contract_digest.as_deref(),
    )
}

/// Fills the carry of a retry run. A unit of the previous record whose key did not run this time
/// is copied under a new id. When nothing can be copied, the run reports it as an issue, so a
/// record that holds only the units that ran again never passes the task query.
fn testrun_retry_carry(root: &Path, input: &mut RunInput) {
    if input.args.mode != RunMode::Failures || input.args.task.is_none() {
        return;
    }
    let Some(previous) = input.args.previous.as_ref().map(|path| root.join(path)) else {
        return;
    };
    let record = std::fs::read(&previous)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|record| record["units"].is_array());
    let refused = match &record {
        None => Some("the previous run record cannot be read"),
        Some(record) if !testrun_carry_contract_matches(record, input) => {
            Some("the contract digest differs from the previous run record")
        }
        Some(_) => None,
    };
    if let Some(detail) = refused {
        input.issues.push(Issue {
            kind: IssueKind::RetryCarryUnavailable,
            unit_id: None,
            path: None,
            symbol: None,
            detail: Some(format!("{detail}: {}", previous.display())),
        });
        return;
    }
    let Some(record) = record else {
        return;
    };
    let ran: BTreeSet<&str> = input
        .evidence
        .values()
        .filter_map(|evidence| evidence["unit_key_digest"].as_str())
        .collect();
    let directory = previous.parent().unwrap_or(root);
    let entries = record["selection"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let mut carried = RetryCarry::default();
    for unit in record["units"].as_array().into_iter().flatten() {
        let kept = unit["evidence"]["unit_key_digest"]
            .as_str()
            .is_some_and(|key| !ran.contains(key));
        if !kept {
            continue;
        }
        let id = format!("carried-{:03}", carried.units.len() + 1);
        let old = unit["unit_id"].as_str().unwrap_or_default();
        let owner = entries
            .iter()
            .filter(|entry| {
                entry["id"]
                    .as_str()
                    .is_some_and(|owner| testrun_ledger_id_covers(old, owner))
            })
            .max_by_key(|entry| entry["id"].as_str().map_or(0, str::len));
        if let Some(owner) = owner {
            let mut entry = owner.clone();
            entry["id"] = json!(id);
            carried.selection.push(entry);
        }
        let mut copy = unit.clone();
        copy["unit_id"] = json!(id);
        copy["carried_from"] = json!(previous.display().to_string());
        // The output files stay with the run that wrote them.
        for stream in ["stdout", "stderr"] {
            if let Some(path) = unit[stream].as_str() {
                copy[stream] = json!(directory.join(path).display().to_string());
            }
        }
        carried.units.push(copy);
    }
    input.carried = carried;
}

/// What a query-only run needs after the entry stage.
struct QueryOnlyRun<'a> {
    root: &'a Path,
    run_dir: &'a Path,
    run_id: String,
    parsed: TestRunArgs,
    stage: StageRecord,
    head: Option<String>,
    tree: Option<String>,
    contract_digest: Option<String>,
    task_contract_digest: Option<String>,
    /// Why no commit to query could be named.
    refused: Option<String>,
}

/// The commit of a run. A named `--head` decides, and HEAD stands in otherwise. A query-only run
/// without `--head` takes the Task Final Commit of its task and never falls back to HEAD.
pub fn testrun_entry_commit(
    root: &Path,
    args: &TestRunArgs,
    evidence_only: bool,
    final_commit: FinalCommitReader,
) -> Result<Option<String>, String> {
    let task_commit = args
        .prompt
        .as_deref()
        .zip(args.task.as_deref())
        .filter(|_| evidence_only && args.head.is_none());
    let Some((prompt, task)) = task_commit else {
        let named = args
            .head
            .as_deref()
            .and_then(|rev| testrun_git_output(root, &["rev-parse", "--verify", rev]));
        return Ok(named.or_else(|| testrun_git_output(root, &["rev-parse", "HEAD"])));
    };
    std::fs::read_to_string(root.join(prompt))
        .ok()
        .and_then(|text| final_commit(&text, task))
        .and_then(|recorded| {
            let revision = format!("{recorded}^{{commit}}");
            testrun_git_output(root, &["rev-parse", "--verify", &revision])
        })
        .map(Some)
        .ok_or_else(|| format!("the Task Final Commit of {task} is missing or is not a commit"))
}

/// The `--evidence-only` run. It asks the task-level query about the tree of its commit and writes
/// the record. It never builds, launches or writes the shared index. A query that does not pass is
/// one scope gap that carries the reason.
fn testrun_query_only(run: QueryOnlyRun) -> TestRunExit {
    let queried = match (
        run.parsed.prompt.as_deref(),
        run.parsed.task.as_deref(),
        run.head.as_deref(),
    ) {
        (Some(prompt), Some(task), Some(commit)) => {
            crate::evidence_query::query_task_evidence(&crate::evidence_query::TaskQueryRequest {
                root: run.root,
                prompt,
                task,
                commit,
            })
            .map_err(|miss| miss.task_miss_reason_text())
        }
        _ => Err(run
            .refused
            .unwrap_or_else(|| "no-run-record: the commit of HEAD cannot be resolved".to_owned())),
    };
    let (cited, issues) = match queried {
        Ok(cited) => (crate::evidence_query::query_cited_run(cited), Vec::new()),
        Err(reason) => (Default::default(), vec![testrun_unplaced_gap(reason)]),
    };
    let input = RunInput {
        run_id: run.run_id,
        args: run.parsed,
        base: None,
        head: run.head,
        tree: run.tree,
        stages: vec![run.stage],
        selection: Vec::new(),
        units: cited.units,
        cases: cited.cases,
        issues,
        notes: Vec::new(),
        selection_base: None,
        build: None,
        evidence: cited.evidence,
        citations: cited.citations,
        misses: BTreeMap::new(),
        contract_digest: run.contract_digest,
        task_contract_digest: run.task_contract_digest,
        build_skipped: false,
        carried: RetryCarry::default(),
        capacity_scope: None,
    };
    match write_run_record(run.run_dir, &input) {
        Ok(path) => {
            println!("TEST_RUN: {}", path.display());
            exit_code_for(&input.issues)
        }
        Err(error) => {
            eprintln!("gal test-run: cannot write run record: {error}");
            TestRunExit::Error
        }
    }
}

/// What the entry stage reads: the base, the head, its tree, the uncommitted gap and why a
/// query-only run could not name a commit.
type EntryFacts = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Issue>,
    Option<String>,
);

fn testrun_resolve_entry(
    root: &Path,
    args: &TestRunArgs,
    evidence_only: bool,
    final_commit: FinalCommitReader,
) -> EntryFacts {
    let resolve = |rev: &Option<String>| {
        rev.as_deref()
            .and_then(|rev| testrun_git_output(root, &["rev-parse", "--verify", rev]))
    };
    let named = resolve(&args.head);
    // Compared before any later stage, because a build may rewrite files such as the lock.
    let uncommitted = testrun_uncommitted_gap(root, args, named.as_deref());
    let (head, refused) = match testrun_entry_commit(root, args, evidence_only, final_commit) {
        Ok(head) => (head, None),
        Err(reason) => (None, Some(reason)),
    };
    let tree = head
        .as_deref()
        .and_then(|head| testrun_git_output(root, &["rev-parse", &format!("{head}^{{tree}}")]));
    (resolve(&args.base), head, tree, uncommitted, refused)
}

/// Checks that a failures run starts at the head of its previous record. The run record has no
/// other start, since an earlier failure is only known for the diff that ended at that head. The
/// error text is the line that the refused run prints, and no run record is written for it.
fn testrun_failures_start(root: &Path, args: &TestRunArgs) -> Result<(), String> {
    let (Some(previous), Some(base)) = (args.previous.as_deref(), args.base.as_deref()) else {
        return Ok(());
    };
    let commit_of = |revision: &str| {
        testrun_git_output(
            root,
            &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
        )
    };
    let Some(requested) = commit_of(base) else {
        return Err(format!("--base {base} is no commit of this repository"));
    };
    let recorded = crate::selection::previous_record_head(
        root,
        previous,
        args.prompt.as_deref(),
    )
    .map_err(|error| match error {
        crate::selection::PreviousHeadError::Unreadable(reason) => {
            format!("the previous record cannot be used: {reason}")
        }
        crate::selection::PreviousHeadError::NoHead => {
            "the previous record has no head, so failures mode has no start".to_owned()
        }
        crate::selection::PreviousHeadError::Incomplete => {
            "the previous record is incomplete: its run stopped before its selection or left a change it could not place. Run task mode or affected mode instead"
                .to_owned()
        }
    })?;
    // A full id is compared as it is written. Any other text has to name a commit.
    let full = recorded.len() == 40 && recorded.bytes().all(|byte| byte.is_ascii_hexdigit());
    let head = if full {
        Some(recorded.clone())
    } else {
        commit_of(&recorded)
    };
    let Some(head) = head else {
        return Err(format!(
            "the previous record cannot be used: its head {recorded} is no commit of this repository"
        ));
    };
    if head.eq_ignore_ascii_case(&requested) {
        Ok(())
    } else {
        Err(format!(
            "--base {base} is not the head {head} of the previous record. In failures mode use --base {head}"
        ))
    }
}

fn testrun_execute(
    parsed: TestRunArgs,
    evidence_only: bool,
    final_commit: FinalCommitReader,
) -> TestRunExit {
    let root = match pipeline::support::worktree_root::current_worktree_root() {
        Ok(root) => root,
        Err(error) => {
            eprintln!("gal test-run: cannot resolve worktree: {error}");
            return TestRunExit::Error;
        }
    };
    let run_id = new_run_id();
    let run_dir = run_dir_for(&root, parsed.prompt.as_deref(), &run_id);
    let emit = |line: &str| {
        use std::io::Write;
        println!("{line}");
        let _ = std::io::stdout().flush();
    };
    let (stage, (base, head, tree, uncommitted, refused)) =
        run_stage("entry", HEARTBEAT_INTERVAL, &emit, |_wait| {
            testrun_resolve_entry(&root, &parsed, evidence_only, final_commit)
        });
    if head.is_none()
        && tree.is_none()
        && testrun_git_output(&root, &["rev-parse", "--is-inside-work-tree"]).is_none()
    {
        eprintln!("{}", testrun_no_worktree_note(&root));
    }
    if parsed.mode == RunMode::Failures {
        if let Err(message) = testrun_failures_start(&root, &parsed) {
            eprintln!("gal test-run: {message}");
            return TestRunExit::Usage;
        }
    }
    let contract_digest = testrun_contract_digest(&root, &parsed);
    let task_contract_digest = testrun_task_level_digest(&root, &parsed);
    if evidence_only {
        return testrun_query_only(QueryOnlyRun {
            root: &root,
            run_dir: &run_dir,
            run_id,
            parsed,
            stage,
            head,
            tree,
            contract_digest,
            task_contract_digest,
            refused,
        });
    }
    let (precheck_stage, (precheck, precheck_notes)) =
        run_stage("precheck", HEARTBEAT_INTERVAL, &emit, |_wait| {
            crate::precheck::run_precheck_noted(&crate::precheck::PrecheckRequest {
                root: &root,
                mode: testrun_version_mode(&parsed),
                prompt: parsed.prompt.as_deref(),
                base: base.as_deref(),
                head: head.as_deref(),
            })
        });
    let precheck_issues: Vec<Issue> = precheck
        .into_iter()
        .map(|issue| Issue {
            kind: issue.kind,
            unit_id: None,
            path: issue.path,
            symbol: None,
            detail: Some(issue.detail),
        })
        .collect();
    let request = crate::selection::SelectionRequest {
        root: &root,
        mode: parsed.mode,
        prompt: parsed.prompt.as_deref(),
        task: parsed.task.as_deref(),
        base: base.as_deref(),
        head: head.as_deref(),
        previous: parsed.previous.as_deref(),
    };
    let (selection_stage, mut selected) =
        run_stage("selection", HEARTBEAT_INTERVAL, &emit, |_wait| {
            testrun_select(
                &request,
                !precheck_issues.is_empty(),
                crate::selection::run_selection,
            )
        });
    // Drop each unclassified path that a path check covers, because the precheck cannot read the
    // declarations and the selection already runs a unit for that path.
    let precheck_issues: Vec<Issue> = precheck_issues
        .into_iter()
        .filter(|issue| {
            !(issue.kind == IssueKind::UnclassifiedPath
                && issue
                    .path
                    .as_ref()
                    .is_some_and(|path| selected.path_checked.contains(path)))
        })
        .collect();
    // The build waits for a clean precheck, because units built over an unclassified path would
    // test an incomplete scope. A deferring build stage can still classify the reported paths.
    let buildable = precheck_issues.is_empty() || engine_precheck_defers(&root, &precheck_issues);
    // The unclassified paths of the precheck are classified again with those of the selection.
    testrun_merge_precheck(precheck_issues, &mut selected.issues);
    if !precheck_notes.is_empty() {
        let paths: Vec<&str> = precheck_notes
            .iter()
            .map(|note| note.path.as_str())
            .collect();
        eprintln!(
            "gal test-run: uncommitted workflow files ignored, the run reads the committed versions: {}",
            paths.join(", ")
        );
        selected.notes.extend(precheck_notes);
    }
    let finished = testrun_finish_selected(
        PreparedRun {
            root: &root,
            run_id,
            args: parsed,
            stages: vec![stage, precheck_stage, selection_stage],
            base,
            head,
            tree,
            uncommitted,
            contract_digest,
            task_contract_digest,
            buildable,
            selected,
        },
        &emit,
    );
    match finished {
        Ok((path, input)) => {
            println!("TEST_RUN: {}", path.display());
            exit_code_for(&input.issues)
        }
        Err(error) => {
            eprintln!("gal test-run: cannot write run record: {error}");
            TestRunExit::Error
        }
    }
}

/// A run whose selection is computed. `stages` ends with the selection stage.
struct PreparedRun<'a> {
    root: &'a Path,
    run_id: String,
    args: TestRunArgs,
    stages: Vec<StageRecord>,
    base: Option<String>,
    head: Option<String>,
    tree: Option<String>,
    uncommitted: Option<Issue>,
    contract_digest: Option<String>,
    task_contract_digest: Option<String>,
    /// False when the precheck found a scope that must not be built.
    buildable: bool,
    selected: crate::selection::Selection,
}

/// Builds, classifies the selection again after the build, runs the units, writes the run record
/// and indexes its passed units. It prints no run record line.
fn testrun_finish_selected(
    prepared: PreparedRun,
    emit: &(dyn Fn(&str) + Sync),
) -> std::io::Result<(PathBuf, RunInput)> {
    let PreparedRun {
        root,
        run_id,
        args: parsed,
        mut stages,
        base,
        head,
        tree,
        uncommitted,
        contract_digest,
        task_contract_digest,
        buildable,
        mut selected,
    } = prepared;
    let run_dir = run_dir_for(root, parsed.prompt.as_deref(), &run_id);
    // Every mode comes through here, also a selection that the caller computed.
    crate::selection::selection_claims_extend(
        root,
        parsed.prompt.as_deref(),
        head.as_deref().unwrap_or("HEAD"),
        &mut selected,
    );
    let progress = RunProgress::test_run_progress_start(&run_dir, &run_id, selected.units.len());
    let progress = &progress;
    emit(&progress.test_run_progress_line());
    let plain_emit = emit;
    let emit: &(dyn Fn(&str) + Sync) =
        &|line: &str| test_run_progress_emit(progress, plain_emit, line);
    // Fixed before the build, because a build may rewrite files such as the lock.
    let evidence_working_copy = buildable
        && testrun_version_mode(&parsed) != RunMode::Task
        && !crate::build::ebuild_worktree_is_clean(root);
    // A task run whose unit list is known queries the shared index before the build. When every
    // unit hits, no build runs.
    let cited_before_build = if buildable && selected.issues.is_empty() && uncommitted.is_none() {
        match (
            parsed.prompt.as_deref(),
            parsed.task.as_deref(),
            head.as_deref(),
        ) {
            (Some(prompt), Some(task), Some(commit)) if parsed.mode == RunMode::Task => {
                crate::evidence_query::query_prebuild_reuse(
                    &crate::evidence_query::TaskQueryRequest {
                        root,
                        prompt,
                        task,
                        commit,
                    },
                    &selected.units,
                )
            }
            _ => None,
        }
    } else {
        None
    };
    let build_skipped = cited_before_build.is_some();
    let mut capacity_scope = None;
    let (engine, cases, reuse) = if let Some(cited) = cited_before_build {
        let run = crate::evidence_query::query_cited_run(cited);
        progress.test_run_progress_total(run.units.len());
        progress.test_run_progress_done(run.units.len(), 0);
        (
            crate::build::EngineOutcome {
                units: run.units,
                ..Default::default()
            },
            run.cases,
            crate::units::ReuseReport {
                evidence: run.evidence,
                citations: run.citations,
                misses: BTreeMap::new(),
            },
        )
    } else if buildable {
        match crate::build::ebuild_scope_root(root, parsed.prompt.as_deref()) {
            Ok(scope_dir) => {
                let capacity = crate::capacity::machine_capacity_scope(&scope_dir);
                capacity_scope = Some((capacity.scope, capacity.reason));
                run_build_and_units(
                    &EngineContext {
                        root,
                        scope_dir: &scope_dir,
                        capacity: &capacity,
                        progress: Some(progress),
                        run_id: &run_id,
                        args: &parsed,
                        head: head.as_deref(),
                    },
                    &mut selected,
                    emit,
                )
            }
            Err(error) => {
                crate::selection::selection_build_inputs_reclassify(
                    root,
                    parsed.mode,
                    None,
                    &mut selected,
                );
                let failed = crate::build::EngineOutcome {
                    issues: vec![Issue {
                        kind: IssueKind::BuildFailed,
                        unit_id: None,
                        path: None,
                        symbol: None,
                        detail: Some(format!("engine scope unavailable: {error}")),
                    }],
                    ..Default::default()
                };
                (failed, BTreeMap::new(), Default::default())
            }
        }
    } else {
        crate::selection::selection_build_inputs_reclassify(root, parsed.mode, None, &mut selected);
        (
            crate::build::EngineOutcome::default(),
            BTreeMap::new(),
            Default::default(),
        )
    };
    // The reclassification runs after the build, so its owners join the selection stage here. So
    // do the processes that ran outside a stage, such as those of a selection the caller computed.
    if let Some(stage) = stages.last_mut() {
        stage.build_input_owners = std::mem::take(&mut selected.build_input_owners);
        stage.processes.extend(STAGE_PROCESSES.take());
    }
    let platform = testrun_platform(root, engine.summary.as_ref());
    // Units that the unit stage already computed keep that evidence. Any other unit ended without
    // a job, so its evidence is computed here.
    let mut evidence = reuse.evidence;
    let remaining: Vec<UnitResult> = engine
        .units
        .iter()
        .filter(|unit| !evidence.contains_key(&unit.unit_id))
        .cloned()
        .collect();
    if let Some((toolchain, target_triple)) = platform.as_ref().filter(|_| !remaining.is_empty()) {
        evidence.extend(crate::evidence::evidence_for_units(
            &crate::evidence::EvidenceRequest {
                root,
                head: head.as_deref(),
                working_copy: evidence_working_copy,
                selection: &selected.units,
                results: &remaining,
                cases: &cases,
                version_records: &engine.version_records,
                toolchain,
                target_triple,
                environment: crate::evidence::evidence_environment(std::env::vars()),
            },
        ));
    }
    let mut issues: Vec<Issue> = uncommitted.into_iter().collect();
    issues.extend(selected.issues);
    if build_skipped {
        // Every selected unit was cited, so the ledger has nothing left to explain.
        issues.extend(engine.issues);
    } else {
        testrun_ledger_units(&selected.units, &engine.units, engine.issues, &mut issues);
    }
    // A run that the precheck blocked ran nothing, so it has no proof to check.
    let claims = buildable
        .then(|| {
            testrun_claims_check(&ClaimsRun {
                root,
                args: &parsed,
                base: base.as_deref(),
                head: head.as_deref().unwrap_or("HEAD"),
                selection: &selected.units,
                units: &engine.units,
                cases: &cases,
                citations: &reuse.citations,
            })
        })
        .flatten();
    let claim_results = claims.map(|checked| {
        issues.extend(checked.issues);
        checked.results
    });
    let mut input = RunInput {
        run_id,
        args: parsed,
        base,
        head,
        tree,
        stages: stages.into_iter().chain(engine.stages).collect(),
        selection: selected.units,
        units: engine.units,
        cases,
        issues,
        notes: selected.notes,
        selection_base: selected.selection_base,
        build: engine.summary,
        evidence,
        citations: reuse.citations,
        misses: reuse.misses,
        contract_digest,
        task_contract_digest,
        build_skipped,
        carried: RetryCarry::default(),
        capacity_scope,
    };
    testrun_retry_carry(root, &mut input);
    let path = write_run_record(&run_dir, &input)?;
    if let Some(results) = &claim_results {
        testrun_write_claims(&path, results)?;
    }
    if let Err(error) = crate::evidence_index::index_record_run(
        root,
        &path,
        &input.units,
        &input.evidence,
        &|unit_id| input.citations.contains_key(unit_id),
    ) {
        eprintln!("gal test-run: evidence index entries were not written: {error}");
    }
    Ok((path, input))
}

/// What the claims check reads from one run.
struct ClaimsRun<'a> {
    root: &'a Path,
    args: &'a TestRunArgs,
    base: Option<&'a str>,
    head: &'a str,
    selection: &'a [SelectionUnit],
    units: &'a [UnitResult],
    cases: &'a BTreeMap<String, String>,
    citations: &'a BTreeMap<String, Value>,
}

/// The issues of one claims check and the proof result of each row that cites a test.
struct ClaimsChecked {
    issues: Vec<Issue>,
    results: Vec<ClaimResult>,
}

/// Runs the claims check of the plan of this run over every claims table of the HEAD. It gives
/// nothing when the plan has no claims table and its diff changes no covered document. A check that cannot run is one issue.
fn testrun_claims_check(run: &ClaimsRun) -> Option<ClaimsChecked> {
    let prompt = run.args.prompt.as_deref()?;
    let path = crate::selection::selection_claims_path(prompt);
    let issue = |detail: String| Issue {
        kind: IssueKind::ClaimsTable,
        unit_id: None,
        path: Some(path.clone()),
        symbol: None,
        detail: Some(detail),
    };
    match testrun_claims_report(run, prompt) {
        Ok(report) => report.map(|report| ClaimsChecked {
            issues: report.failures.into_iter().map(issue).collect(),
            results: report.results,
        }),
        Err(error) => Some(ClaimsChecked {
            issues: vec![issue(format!("the claims check did not run: {error}"))],
            results: Vec::new(),
        }),
    }
}

fn testrun_claims_report(run: &ClaimsRun, prompt: &Path) -> Result<Option<ClaimsReport>, String> {
    let tables = crate::selection::selection_claims_tables(run.root, run.head, prompt)?;
    let base = match testrun_claims_base(run, prompt) {
        Ok(base) => base,
        // A plan with a table needs the diff of its own base.
        Err(error) if tables.own => return Err(error),
        // The selection of a task run already reports a base that it cannot use.
        Err(_) if run.args.mode == RunMode::Task => return Ok(None),
        // Without a table, the base of the run still shows which documents changed.
        Err(error) => run.base.map(str::to_owned).ok_or(error)?,
    };
    let changed_lines =
        crate::selection::selection_claims_changed_lines(run.root, &base, run.head)?;
    if !tables.own && changed_lines.values().all(BTreeSet::is_empty) {
        return Ok(None);
    }
    let scan = tables.scan;
    let mut documents = BTreeMap::new();
    let named = scan.rows.iter().map(|row| &row.document.path);
    for document in named.chain(changed_lines.keys()) {
        if documents.contains_key(document) {
            continue;
        }
        if let Some(text) = crate::selection::selection_claims_file(run.root, run.head, document)? {
            documents.insert(document.clone(), text);
        }
    }
    let mut outcomes = testrun_claims_outcomes(run);
    let unrun: Vec<(String, String)> = scan
        .rows
        .iter()
        .filter_map(|row| match &row.proof {
            ClaimProof::Test { package, case } => Some((package.clone(), case.clone())),
            _ => None,
        })
        .filter(|cited| !outcomes.contains_key(cited))
        .collect();
    let reused = crate::evidence_query::query_case_reuse(run.root, Some(prompt), run.head, &unrun);
    for (cited, reuse) in unrun.into_iter().zip(reused) {
        if matches!(reuse, crate::evidence_query::CaseReuse::Hit(_)) {
            outcomes.insert(cited, ProofOutcome::Reused);
        }
    }
    Ok(Some(check_claims(
        &scan,
        &documents,
        &changed_lines,
        |package, case| {
            outcomes
                .get(&(package.to_owned(), case.to_owned()))
                .copied()
                .unwrap_or(ProofOutcome::Missing)
        },
    )))
}

/// The base of the diff that the claims check covers: the Task Base Commit of a run for a task,
/// the common base of the integration branch in another failures run, else the base option.
fn testrun_claims_base(run: &ClaimsRun, prompt: &Path) -> Result<String, String> {
    if run.args.task.is_none() && run.args.mode != RunMode::Failures {
        return run
            .base
            .map(str::to_owned)
            .ok_or_else(|| "the run names no base".to_owned());
    }
    let body = std::fs::read_to_string(run.root.join(prompt))
        .map_err(|error| format!("prompt unreadable {}: {error}", prompt.display()))?;
    if run.args.task.is_some() {
        let base = crate::selection::selection_prompt_base(&body)
            .ok_or_else(|| "the prompt has no Task Base Commit".to_owned())?;
        let commit = format!("{base}^{{commit}}");
        return match testrun_git_output(run.root, &["rev-parse", "--verify", &commit]) {
            Some(_) => Ok(base),
            None => Err(format!("the Task Base Commit {base} is not a commit")),
        };
    }
    let branch = pipeline::support::integration_branch::declared(&body)?;
    pipeline::support::integration_branch::common_base(run.root, &branch, run.head)
        .ok_or_else(|| format!("no common base with the integration branch {branch}"))
}

/// What this run established for each package and case that it ran or cited. A failed result of a
/// case wins over a passed one, and a result of this run wins over a cited one.
fn testrun_claims_outcomes(run: &ClaimsRun) -> BTreeMap<(String, String), ProofOutcome> {
    let mut outcomes = BTreeMap::new();
    for unit in run.units {
        let Some(case) = run.cases.get(&unit.unit_id) else {
            continue;
        };
        let owner = crate::selection::selection_previous_owner(run.selection, &unit.unit_id);
        let package = run
            .selection
            .iter()
            .find(|entry| Some(entry.id.as_str()) == owner)
            .and_then(|entry| entry.package.clone());
        let Some(package) = package else {
            continue;
        };
        let outcome = match unit.status.as_str() {
            "passed" if run.citations.contains_key(&unit.unit_id) => ProofOutcome::Reused,
            "passed" => ProofOutcome::Ran,
            _ => ProofOutcome::Failed,
        };
        let known = outcomes.entry((package, case.clone())).or_insert(outcome);
        if outcome == ProofOutcome::Failed
            || (outcome == ProofOutcome::Ran && *known == ProofOutcome::Reused)
        {
            *known = outcome;
        }
    }
    outcomes
}

/// Adds the proof results to the written record. The record is replaced as a whole, so a failure
/// leaves the earlier valid record.
fn testrun_write_claims(path: &Path, results: &[ClaimResult]) -> std::io::Result<()> {
    let mut record: Value =
        serde_json::from_slice(&std::fs::read(path)?).map_err(std::io::Error::other)?;
    record["claims"] = results
        .iter()
        .map(|result| {
            let outcome = match result.outcome {
                ProofOutcome::Ran => "run-now",
                ProofOutcome::Reused => "reused",
                ProofOutcome::Failed => "failed",
                ProofOutcome::Missing => "missing",
            };
            json!({"id": result.id, "outcome": outcome})
        })
        .collect();
    let text = serde_json::to_string_pretty(&record).map_err(std::io::Error::other)?;
    // The record is `run.json`, which is not a coordinator state file, so this write needs no
    // operation lock.
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent"))?;
    std::fs::create_dir_all(parent)?;
    pipeline::support::atomic_write::write_atomic(path, text.as_bytes())
}

/// Runs a selection that the caller computed, through the same runner as `gal test-run`. The
/// caller owns the precheck and the selection. Progress text goes to `emit`, and no run record
/// line is printed. Returns the path of the run record and its content.
pub fn run_selected(
    root: &Path,
    prompt: Option<&Path>,
    mode: RunMode,
    base: Option<&str>,
    head: Option<&str>,
    selected: crate::selection::Selection,
    emit: &(dyn Fn(&str) + Sync),
) -> Result<(PathBuf, RunInput), String> {
    let args = TestRunArgs {
        mode,
        prompt: prompt.map(Path::to_path_buf),
        task: None,
        base: base.map(str::to_owned),
        head: head.map(str::to_owned),
        previous: None,
    };
    emit(&format!(
        "test engine: running {} selected unit(s)",
        selected.units.len()
    ));
    let (stage, (base, head, tree, uncommitted, _)) =
        run_stage("entry", HEARTBEAT_INTERVAL, emit, |_wait| {
            // No reader is passed, because only an evidence-only run reads the final commit.
            testrun_resolve_entry(root, &args, false, &|_, _| None)
        });
    // The caller selected already, so this stage only holds the owners that the build adds.
    let (selection_stage, ()) = run_stage("selection", HEARTBEAT_INTERVAL, emit, |_wait| ());
    let contract_digest = testrun_contract_digest(root, &args);
    let task_contract_digest = testrun_task_level_digest(root, &args);
    testrun_finish_selected(
        PreparedRun {
            root,
            run_id: new_run_id(),
            args,
            stages: vec![stage, selection_stage],
            base,
            head,
            tree,
            uncommitted,
            contract_digest,
            task_contract_digest,
            buildable: true,
            selected,
        },
        emit,
    )
    .map_err(|error| format!("cannot write run record: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cargo_test_commands::UnitKind;
    use std::sync::Mutex;
    use tempfile::TempDir;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn the_no_worktree_note_names_the_root_and_the_precondition() {
        let note = testrun_no_worktree_note(Path::new("C:/scratch/not-a-repo"));
        assert_eq!(
            note,
            "gal test-run: C:/scratch/not-a-repo is not inside a git worktree, so the run has no HEAD to bind to. Run it from the repository's worktree."
        );
    }

    fn sample_input(issues: Vec<Issue>) -> RunInput {
        RunInput {
            run_id: "run-1".to_string(),
            args: parse_args(&strings(&[
                "test-run",
                "--prompt",
                "p.prompt.md",
                "--mode",
                "task",
                "--task",
                "alpha",
            ]))
            .unwrap(),
            base: None,
            head: Some("abc".to_string()),
            tree: Some("def".to_string()),
            stages: vec![StageRecord {
                name: "entry".to_string(),
                start: "2026-01-01T00:00:00.000Z".to_string(),
                end: "2026-01-01T00:00:01.000Z".to_string(),
                elapsed_ms: 1000,
                wait_ms: 40,
                build_input_owners: BTreeMap::new(),
                processes: Vec::new(),
            }],
            units: vec![UnitResult {
                unit_id: "u0".to_string(),
                admission_seq: 0,
                start: "s".to_string(),
                end: "e".to_string(),
                status: "passed".to_string(),
                elapsed_ms: 5,
                build_id: Some("b1".to_string()),
                stdout: "out text".to_string(),
                stderr: "err text".to_string(),
            }],
            selection: Vec::new(),
            cases: BTreeMap::new(),
            issues,
            notes: Vec::new(),
            selection_base: None,
            build: None,
            evidence: BTreeMap::new(),
            citations: BTreeMap::new(),
            misses: BTreeMap::new(),
            contract_digest: None,
            task_contract_digest: None,
            build_skipped: false,
            carried: RetryCarry::default(),
            capacity_scope: None,
        }
    }

    #[test]
    fn record_ledger_notes_are_written_in_schema_one_and_omitted_when_empty() {
        let dir = TempDir::new().unwrap();
        let mut input = sample_input(Vec::new());
        let without = write_run_record(&dir.path().join("without"), &input).unwrap();
        assert!(read_record(&without).get("notes").is_none());
        input.notes = ["src/a.rs", "docs/b.md"]
            .map(|path| Note {
                kind: NoteKind::NoTests,
                path: path.to_string(),
                detail: format!("detail of {path}"),
            })
            .to_vec();
        let with = write_run_record(&dir.path().join("with"), &input).unwrap();
        let record = read_record(&with);
        assert_eq!(
            record["notes"],
            json!([
                {"kind": "no-tests", "path": "src/a.rs", "detail": "detail of src/a.rs"},
                {"kind": "no-tests", "path": "docs/b.md", "detail": "detail of docs/b.md"},
            ])
        );
        assert_eq!(record["schema_version"], 1);
        assert_eq!(record["issues"], json!([]));
        assert_eq!(exit_code_for(&input.issues), TestRunExit::Success);
    }

    #[test]
    fn record_fence_cfg_unknown_notes_are_written_and_keep_the_exit_code() {
        let dir = TempDir::new().unwrap();
        let mut input = sample_input(Vec::new());
        input.notes = [
            (NoteKind::CfgUnknown, "feature gate"),
            (NoteKind::NoTests, "disabled gate"),
        ]
        .map(|(kind, detail)| Note {
            kind,
            path: "src/a.rs".to_string(),
            detail: detail.to_string(),
        })
        .to_vec();
        let path = write_run_record(&dir.path().join("run"), &input).unwrap();
        let record = read_record(&path);
        assert_eq!(
            record["notes"],
            json!([
                {"kind": "cfg-unknown", "path": "src/a.rs", "detail": "feature gate"},
                {"kind": "no-tests", "path": "src/a.rs", "detail": "disabled gate"},
            ])
        );
        assert_eq!(record["schema_version"], 1);
        assert_eq!(record["issues"], json!([]));
        assert_eq!(exit_code_for(&input.issues), TestRunExit::Success);
    }

    fn read_record(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn retry_carry_unit(id: &str, key: Option<&str>, status: &str) -> Value {
        let mut unit = json!({
            "unit_id": id,
            "status": status,
            "stdout": format!("units/{id}/stdout.log"),
            "stderr": format!("units/{id}/stderr.log"),
        });
        if let Some(key) = key {
            unit["evidence"] = json!({"unit_key_digest": key});
        }
        unit
    }

    /// A previous record with these units and one selection entry per unit.
    fn retry_carry_previous(dir: &Path, name: &str, units: Vec<Value>) -> PathBuf {
        let selection: Vec<Value> = units
            .iter()
            .map(|unit| json!({"id": unit["unit_id"], "selector": unit["unit_id"]}))
            .collect();
        let run = dir.join(name);
        std::fs::create_dir_all(&run).unwrap();
        let record = json!({
            "contract_digest": "v1:same",
            "task_contract_digest": "v1-task:same",
            "selection": selection,
            "units": units,
        });
        let path = run.join("run.json");
        std::fs::write(&path, record.to_string()).unwrap();
        path
    }

    /// A retry run of one task that ran the unit with key `ran` again.
    fn retry_carry_input(previous: &Path) -> RunInput {
        let mut input = sample_input(Vec::new());
        input.args.mode = RunMode::Failures;
        input.args.previous = Some(previous.to_path_buf());
        input.contract_digest = Some("v1:other-prompt".to_string());
        input.task_contract_digest = Some("v1-task:same".to_string());
        input.evidence = BTreeMap::from([("u0".to_string(), json!({"unit_key_digest": "ran"}))]);
        input
    }

    #[test]
    fn retry_carry_copies_a_unit_that_did_not_run_again() {
        let dir = TempDir::new().unwrap();
        let previous = retry_carry_previous(
            dir.path(),
            "first",
            vec![
                retry_carry_unit("unit-001", Some("ran"), "failed"),
                retry_carry_unit("unit-002", Some("kept"), "passed"),
            ],
        );
        let mut input = retry_carry_input(&previous);
        testrun_retry_carry(dir.path(), &mut input);
        let record = read_record(&write_run_record(&dir.path().join("retry"), &input).unwrap());
        assert_eq!(record["issues"], json!([]));
        let units = record["units"].as_array().unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(units[1]["unit_id"], "carried-001");
        assert_eq!(units[1]["status"], "passed");
        assert_eq!(units[1]["evidence"]["unit_key_digest"], "kept");
        assert_eq!(units[1]["carried_from"], previous.display().to_string());
        assert_eq!(
            record["selection"],
            json!([{"id": "carried-001", "selector": "unit-002"}])
        );
        assert!(!dir.path().join("retry/units/carried-001").exists());
    }

    #[test]
    fn retry_carry_copies_a_carried_unit_again() {
        let dir = TempDir::new().unwrap();
        let first = retry_carry_previous(
            dir.path(),
            "first",
            vec![retry_carry_unit("unit-001", Some("kept"), "passed")],
        );
        let mut input = retry_carry_input(&first);
        testrun_retry_carry(dir.path(), &mut input);
        let second = write_run_record(&dir.path().join("second"), &input).unwrap();
        let mut again = retry_carry_input(&second);
        testrun_retry_carry(dir.path(), &mut again);
        let record = read_record(&write_run_record(&dir.path().join("third"), &again).unwrap());
        let units = record["units"].as_array().unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(units[1]["unit_id"], "carried-001");
        assert_eq!(units[1]["evidence"]["unit_key_digest"], "kept");
        assert_eq!(units[1]["carried_from"], second.display().to_string());
        assert_eq!(record["selection"][0]["id"], "carried-001");
        assert_eq!(record["selection"][0]["selector"], "unit-001");
    }

    #[test]
    fn retry_carry_unreadable_previous_record_reports_an_issue_without_a_unit() {
        let dir = TempDir::new().unwrap();
        let mut input = retry_carry_input(&dir.path().join("absent/run.json"));
        testrun_retry_carry(dir.path(), &mut input);
        let record = read_record(&write_run_record(&dir.path().join("retry"), &input).unwrap());
        assert_eq!(record["issues"].as_array().unwrap().len(), 1);
        assert_eq!(record["issues"][0]["kind"], "retry-carry-unavailable");
        assert_eq!(record["issues"][0]["unit_id"], Value::Null);
        assert_eq!(record["units"].as_array().unwrap().len(), 1);
    }

    /// A direct failures run over a record of another task contract carries nothing and reports
    /// why, so the record never passes the task query.
    #[test]
    fn retry_carry_of_another_task_contract_reports_an_issue_and_carries_nothing() {
        let dir = TempDir::new().unwrap();
        let previous = retry_carry_previous(
            dir.path(),
            "first",
            vec![
                retry_carry_unit("unit-001", Some("ran"), "failed"),
                retry_carry_unit("unit-002", Some("kept"), "passed"),
            ],
        );
        let mut input = retry_carry_input(&previous);
        input.task_contract_digest = Some("v1-task:changed".to_string());
        testrun_retry_carry(dir.path(), &mut input);
        let record = read_record(&write_run_record(&dir.path().join("retry"), &input).unwrap());
        let issues = record["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "{record}");
        assert_eq!(issues[0]["kind"], "retry-carry-unavailable");
        assert_eq!(issues[0]["unit_id"], Value::Null);
        assert!(
            issues[0]["detail"]
                .as_str()
                .unwrap()
                .starts_with("the contract digest differs from the previous run record"),
            "{record}"
        );
        assert!(record["units"]
            .as_array()
            .unwrap()
            .iter()
            .all(|unit| unit["carried_from"].is_null()));
    }

    #[test]
    fn retry_carry_leaves_a_listing_unit_behind() {
        let dir = TempDir::new().unwrap();
        let previous = retry_carry_previous(
            dir.path(),
            "first",
            vec![
                retry_carry_unit("list-000", None, "passed"),
                retry_carry_unit("unit-001", Some("kept"), "skipped"),
            ],
        );
        let mut input = retry_carry_input(&previous);
        testrun_retry_carry(dir.path(), &mut input);
        assert_eq!(input.carried.units.len(), 1);
        assert_eq!(
            input.carried.units[0]["evidence"]["unit_key_digest"],
            "kept"
        );
        assert_eq!(input.carried.selection.len(), 1);
        assert_eq!(input.carried.selection[0]["selector"], "unit-001");
    }

    #[test]
    fn record_writes_structure_and_unit_output_files() {
        let dir = TempDir::new().unwrap();
        let run_dir = dir.path().join("run-1");
        let path = write_run_record(&run_dir, &sample_input(Vec::new())).unwrap();
        assert_eq!(path, run_dir.join("run.json"));
        let record = read_record(&path);
        for key in [
            "schema_version",
            "run_id",
            "mode",
            "prompt",
            "task",
            "base",
            "head",
            "tree",
            "target_triple",
            "toolchain_identity",
            "build_id",
            "build_key",
            "build_reused",
            "slot",
            "selection",
            "stages",
            "units",
            "issues",
        ] {
            assert!(record.get(key).is_some(), "missing {key}");
        }
        assert_eq!(record["mode"], "task");
        assert_eq!(record["stages"][0]["elapsed_ms"], 1000);
        assert_eq!(record["stages"][0]["wait_ms"], 40);
        assert_eq!(record["units"][0]["admission_seq"], 0);
        assert_eq!(record["units"][0]["stdout"], "units/u0/stdout.log");
        assert_eq!(
            std::fs::read_to_string(run_dir.join("units/u0/stdout.log")).unwrap(),
            "out text"
        );
        assert_eq!(
            std::fs::read_to_string(run_dir.join("units/u0/stderr.log")).unwrap(),
            "err text"
        );
    }

    #[test]
    fn record_task_level_digest_is_written_only_for_a_task_run() {
        let dir = TempDir::new().unwrap();
        let text = "# Plan\n\n## Requirements\n\n- one\n";
        std::fs::write(dir.path().join("p.prompt.md"), text).unwrap();
        let mut input = sample_input(Vec::new());
        input.task_contract_digest = testrun_task_level_digest(dir.path(), &input.args);
        let path = write_run_record(&dir.path().join("run"), &input).unwrap();
        assert_eq!(
            read_record(&path)["task_contract_digest"],
            json!(pipeline::task_spec::task_contract_digest(text, "alpha"))
        );
        input.args.task = None;
        assert_eq!(testrun_task_level_digest(dir.path(), &input.args), None);
    }

    #[test]
    fn record_issue_kinds_are_the_closed_set_and_drive_exit_codes() {
        let kinds = [
            (IssueKind::ScopeGap, "scope-gap"),
            (IssueKind::UnclassifiedPath, "unclassified-path"),
            (IssueKind::BuildFailed, "build-failed"),
            (IssueKind::ListFailed, "list-failed"),
            (IssueKind::ZeroCases, "zero-cases"),
            (IssueKind::UnsupportedHarness, "unsupported-harness"),
            (IssueKind::CaseFailed, "case-failed"),
            (IssueKind::Timeout, "timeout"),
            (IssueKind::CleanupFailed, "cleanup-failed"),
            (IssueKind::RetryCarryUnavailable, "retry-carry-unavailable"),
            (IssueKind::ClaimsTable, "claims-table"),
        ];
        assert_eq!(exit_code_for(&[]), TestRunExit::Success);
        for (kind, name) in kinds {
            assert_eq!(kind.as_str(), name);
            let issue = Issue {
                kind,
                unit_id: Some("u0".to_string()),
                path: None,
                symbol: None,
                detail: Some("d".to_string()),
            };
            assert_eq!(
                exit_code_for(std::slice::from_ref(&issue)),
                TestRunExit::Error
            );
            let dir = TempDir::new().unwrap();
            let path = write_run_record(dir.path(), &sample_input(vec![issue])).unwrap();
            let record = read_record(&path);
            assert_eq!(record["issues"][0]["kind"], name);
            assert_eq!(record["issues"][0]["unit_id"], "u0");
            assert!(record["issues"][0]["path"].is_null());
            assert_eq!(record["issues"][0]["detail"], "d");
        }
    }

    #[test]
    fn record_locations_depend_on_prompt() {
        let root = Path::new("root");
        assert_eq!(
            run_dir_for(root, Some(Path::new(".dev/plans/feat-x.prompt.md")), "r1"),
            root.join(".dev/pipeline/feat-x/test-runs/r1")
        );
        assert_eq!(
            run_dir_for(root, None, "r1"),
            root.join(".dev/pipeline/test-runs/r1")
        );
    }

    #[test]
    fn record_case_unit_keeps_its_exact_case_name_in_schema_one() {
        let dir = TempDir::new().unwrap();
        let mut input = sample_input(Vec::new());
        let without = write_run_record(&dir.path().join("without"), &input).unwrap();
        assert!(read_record(&without)["units"][0].get("case").is_none());
        input
            .cases
            .insert("u0".to_string(), "a::tests::a_case".to_string());
        let with = write_run_record(&dir.path().join("with"), &input).unwrap();
        let record = read_record(&with);
        assert_eq!(record["units"][0]["case"], "a::tests::a_case");
        assert_eq!(record["schema_version"], 1);
    }

    #[test]
    fn record_write_failure_is_an_error() {
        let dir = TempDir::new().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "file").unwrap();
        assert!(write_run_record(&blocker.join("run"), &sample_input(Vec::new())).is_err());
    }

    #[test]
    fn record_arg_parsing_requires_prompt_only_in_task_mode() {
        assert!(parse_args(&strings(&["test-run", "--mode", "task", "--task", "alpha"])).is_err());
        assert!(parse_args(&strings(&[
            "test-run", "--mode", "affected", "--base", "a", "--head", "b"
        ]))
        .is_ok());
        assert!(parse_args(&strings(&[
            "test-run",
            "--mode",
            "failures",
            "--previous",
            "r.json",
            "--base",
            "a",
            "--head",
            "b"
        ]))
        .is_ok());
        assert!(parse_args(&strings(&[
            "test-run", "--mode", "failures", "--base", "a", "--head", "b"
        ]))
        .is_err());
        assert!(parse_args(&strings(&["test-run", "--mode", "other"])).is_err());
        assert!(parse_args(&strings(&["test-run", "--bogus"])).is_err());
        assert!(parse_args(&strings(&["test-run"])).is_err());
    }

    #[test]
    fn record_timestamp_formats_utc() {
        assert_eq!(utc_rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            utc_rfc3339(UNIX_EPOCH + Duration::from_millis(1_782_259_200_123)),
            "2026-06-24T00:00:00.123Z"
        );
    }

    #[test]
    fn record_redecide_selection_base_is_written_in_schema_one_when_known() {
        let dir = TempDir::new().unwrap();
        let mut input = sample_input(Vec::new());
        let without = write_run_record(&dir.path().join("without"), &input).unwrap();
        assert!(read_record(&without).get("selection_base").is_none());
        // A run that used a wider base writes that base beside its base option.
        input.base = Some("narrow".to_string());
        input.selection_base = Some("wide".to_string());
        let with = write_run_record(&dir.path().join("with"), &input).unwrap();
        let record = read_record(&with);
        assert_eq!(record["selection_base"], "wide");
        assert_eq!(record["base"], "narrow");
        assert_eq!(record["schema_version"], 1);
    }

    #[test]
    fn record_redecide_a_written_record_is_decided_again_by_a_failures_selection() {
        use crate::selection::previous_failures;
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let holder = TempDir::new().unwrap();
        let config = holder.path().join("empty-config");
        std::fs::write(&config, "").unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &config)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["commit", "-q", "--allow-empty", "-m", "head"]);
        let head = git(&["rev-parse", "HEAD"]);
        let prompt = PathBuf::from(".dev/plans/alpha.prompt.md");
        let mut input = sample_input(Vec::new());
        input.args.prompt = Some(prompt.clone());
        input.head = Some(head.clone());
        input.selection = ledger_selection(&["unit-001", "unit-002", "unit-003"]);
        input.units = ledger_results(&["unit-001", "unit-002-0", "unit-002-1"]);
        input.units[2].status = "timeout".to_owned();
        input
            .cases
            .insert("unit-002-1".to_owned(), "slow_case".to_owned());
        let mut timed_out = ledger_issue(IssueKind::Timeout, Some("unit-002-1"));
        timed_out.symbol = Some("slow_case".to_owned());
        let mut built = ledger_issue(IssueKind::BuildFailed, None);
        built.path = Some(root.display().to_string());
        input.issues = vec![timed_out, built, ledger_issue(IssueKind::ScopeGap, None)];
        // The record that a task run writes decides again which units run, and the earlier
        // pathless gap no longer widens the diff of the failures run.
        input.base = None;
        input.selection_base = Some(base.clone());
        let run_dir = run_dir_for(root, Some(&prompt), "r1");
        let path = write_run_record(&run_dir, &input).unwrap();
        let (Ok(found) | Err(found)) = previous_failures(root, &path, Some(&head), Some(&prompt));
        let rows: Vec<(&str, Option<&str>)> = found
            .reruns
            .iter()
            .map(|unit| (unit.id.as_str(), unit.filter.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("unit-002", Some("slow_case")),
                ("unit-003", Some("unit-003"))
            ]
        );
    }

    fn ledger_selection(ids: &[&str]) -> Vec<SelectionUnit> {
        ids.iter()
            .map(|id| {
                let mut unit = SelectionUnit::test("pkg", "--lib", Some(id), &[], &[], "why");
                unit.id = (*id).to_string();
                unit
            })
            .collect()
    }

    fn ledger_results(ids: &[&str]) -> Vec<UnitResult> {
        let template = sample_input(Vec::new()).units.remove(0);
        ids.iter()
            .map(|id| UnitResult {
                unit_id: (*id).to_string(),
                ..template.clone()
            })
            .collect()
    }

    fn ledger_issue(kind: IssueKind, unit_id: Option<&str>) -> Issue {
        Issue {
            kind,
            unit_id: unit_id.map(str::to_owned),
            path: None,
            symbol: None,
            detail: Some("seen".to_string()),
        }
    }

    /// The unit id of each gap that the ledger adds after the issues it was given.
    fn ledger_added(
        selected: &[&str],
        results: &[&str],
        stage_issues: Vec<Issue>,
    ) -> Vec<Option<String>> {
        let given = stage_issues.len();
        let mut issues = Vec::new();
        testrun_ledger_units(
            &ledger_selection(selected),
            &ledger_results(results),
            stage_issues,
            &mut issues,
        );
        issues
            .split_off(given)
            .into_iter()
            .map(|issue| {
                assert_eq!(issue.kind, IssueKind::ScopeGap, "{issue:?}");
                let detail = issue.detail.unwrap_or_default();
                assert!(detail.starts_with("ledger: "), "{detail}");
                issue.unit_id
            })
            .collect()
    }

    fn ledger_ids(ids: &[&str]) -> Vec<Option<String>> {
        ids.iter().map(|id| Some((*id).to_string())).collect()
    }

    #[test]
    fn ledger_result_under_the_unit_id_or_its_numeric_suffixes_covers_the_unit() {
        let added = ledger_added(
            &["unit-001", "unit-002", "unit-003", "unit-004"],
            &[
                "unit-001",
                "unit-002-175",
                "unit-003-0-12",
                "unit-004-1-2-3",
            ],
            Vec::new(),
        );
        assert!(added.is_empty(), "{added:?}");
    }

    #[test]
    fn ledger_issue_of_any_kind_under_the_unit_id_or_a_suffix_covers_the_unit() {
        let added = ledger_added(
            &["unit-001", "unit-002", "unit-003", "unit-004"],
            &["unit-001"],
            vec![
                ledger_issue(IssueKind::BuildFailed, Some("unit-002")),
                ledger_issue(IssueKind::ListFailed, Some("unit-003-1")),
                ledger_issue(IssueKind::ScopeGap, Some("unit-004-0-2")),
            ],
        );
        assert!(added.is_empty(), "{added:?}");
    }

    #[test]
    fn ledger_id_that_only_starts_like_the_unit_id_does_not_cover_it() {
        for other in [
            "unit-00",
            "unit-0010",
            "unit-0010-1",
            "unit-001-",
            "unit-001--1",
            "unit-001-1-",
            "unit-001-a",
            "unit-001-1a",
            "unit-001-1-a",
            "unit-001x",
            "unit-001_1",
            "unit-001.1",
            "list-001",
            "xunit-001",
            "",
        ] {
            let by_result =
                ledger_added(&["unit-001", "unit-002"], &["unit-002", other], Vec::new());
            assert_eq!(by_result, ledger_ids(&["unit-001"]), "result {other:?}");
            let by_issue = ledger_added(
                &["unit-001", "unit-002"],
                &["unit-002"],
                vec![ledger_issue(IssueKind::CaseFailed, Some(other))],
            );
            assert_eq!(by_issue, ledger_ids(&["unit-001"]), "issue {other:?}");
        }
    }

    #[test]
    fn ledger_selected_ids_that_prefix_each_other_are_covered_separately() {
        let selected = ["unit-100", "unit-1000"];
        assert_eq!(
            ledger_added(&selected, &["unit-1000"], Vec::new()),
            ledger_ids(&["unit-100"])
        );
        assert_eq!(
            ledger_added(&selected, &["unit-100-0"], Vec::new()),
            ledger_ids(&["unit-1000"])
        );
    }

    #[test]
    fn ledger_every_uncovered_unit_beside_a_covered_one_gets_its_own_gap() {
        // An issue without a unit id explains nothing once one unit is covered.
        let added = ledger_added(
            &["unit-001", "unit-002", "unit-003"],
            &[],
            vec![
                ledger_issue(IssueKind::BuildFailed, Some("unit-002")),
                ledger_issue(IssueKind::BuildFailed, None),
            ],
        );
        assert_eq!(added, ledger_ids(&["unit-001", "unit-003"]));
    }

    #[test]
    fn ledger_gap_of_a_unit_names_its_command() {
        let mut selected = ledger_selection(&["unit-001", "unit-002"]);
        selected[1].kind = UnitKind::Command;
        selected[1].command = "node check.mjs".to_string();
        let mut issues = Vec::new();
        testrun_ledger_units(
            &selected,
            &ledger_results(&["unit-001"]),
            Vec::new(),
            &mut issues,
        );
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(
            issues[0].detail.as_deref(),
            Some("ledger: selected unit unit-002 has no result and no issue: node check.mjs")
        );
        assert_eq!(issues[0].path, None);
    }

    #[test]
    fn ledger_no_covered_unit_with_a_stage_issue_without_a_unit_adds_nothing() {
        for kind in [IssueKind::BuildFailed, IssueKind::ListFailed] {
            let added = ledger_added(
                &["unit-001", "unit-002"],
                &["list-000"],
                vec![ledger_issue(kind, None)],
            );
            assert!(added.is_empty(), "{kind:?}: {added:?}");
        }
    }

    #[test]
    fn ledger_no_covered_unit_and_no_stage_reason_adds_one_gap_for_the_run() {
        for stage_issues in [
            Vec::new(),
            vec![ledger_issue(IssueKind::ListFailed, Some("list-000"))],
        ] {
            let added = ledger_added(
                &["unit-001", "unit-002", "unit-003"],
                &["list-000"],
                stage_issues,
            );
            assert_eq!(added, [None]);
        }
        assert_eq!(ledger_added(&["unit-001"], &[], Vec::new()), [None]);
    }

    #[test]
    fn ledger_run_without_a_selected_unit_adds_nothing() {
        assert!(ledger_added(&[], &[], Vec::new()).is_empty());
        let added = ledger_added(
            &[],
            &["list-000"],
            vec![ledger_issue(IssueKind::BuildFailed, None)],
        );
        assert!(added.is_empty(), "{added:?}");
    }

    #[test]
    fn ledger_earlier_issues_neither_cover_nor_excuse_a_unit() {
        // A failures run reports a deleted previous failure under the id it had in that run.
        let earlier = vec![
            ledger_issue(IssueKind::ScopeGap, Some("unit-001")),
            ledger_issue(IssueKind::UnclassifiedPath, None),
        ];
        let selected = ledger_selection(&["unit-001", "unit-002"]);
        let mut one = earlier.clone();
        testrun_ledger_units(
            &selected,
            &ledger_results(&["unit-002"]),
            Vec::new(),
            &mut one,
        );
        assert_eq!(one.len(), 3, "{one:?}");
        assert_eq!(one[2].unit_id.as_deref(), Some("unit-001"));
        let mut none = earlier;
        testrun_ledger_units(&selected, &[], Vec::new(), &mut none);
        assert_eq!(none.len(), 3, "{none:?}");
        assert_eq!(none[2].unit_id, None);
    }

    #[test]
    fn record_unit_ledger_gaps_follow_the_kept_issues_and_fail_the_run() {
        let dir = TempDir::new().unwrap();
        let mut input = sample_input(Vec::new());
        input.selection = ledger_selection(&["u0", "u1"]);
        let mut issues = vec![ledger_issue(IssueKind::ScopeGap, None)];
        testrun_ledger_units(
            &input.selection,
            &input.units,
            vec![ledger_issue(IssueKind::BuildFailed, None)],
            &mut issues,
        );
        input.issues = issues;
        let path = write_run_record(&dir.path().join("run"), &input).unwrap();
        let record = read_record(&path);
        assert_eq!(
            record["issues"],
            json!([
                {"kind": "scope-gap", "unit_id": null, "path": null, "symbol": null,
                 "detail": "seen"},
                {"kind": "build-failed", "unit_id": null, "path": null, "symbol": null,
                 "detail": "seen"},
                {"kind": "scope-gap", "unit_id": "u1", "path": null, "symbol": null,
                 "detail": "ledger: selected unit u1 has no result and no issue: \
                            cargo test -p pkg --lib u1"},
            ])
        );
        assert_eq!(record["selection"].as_array().unwrap().len(), 2);
        assert_eq!(record["units"].as_array().unwrap().len(), 1);
        assert_eq!(record["schema_version"], 1);
        assert_eq!(exit_code_for(&input.issues), TestRunExit::Error);
    }

    #[test]
    fn record_unit_ledger_covered_run_keeps_an_empty_issue_list_and_succeeds() {
        let dir = TempDir::new().unwrap();
        let mut input = sample_input(Vec::new());
        input.selection = ledger_selection(&["u0"]);
        testrun_ledger_units(
            &input.selection,
            &input.units,
            Vec::new(),
            &mut input.issues,
        );
        let path = write_run_record(&dir.path().join("run"), &input).unwrap();
        assert_eq!(read_record(&path)["issues"], json!([]));
        assert_eq!(exit_code_for(&input.issues), TestRunExit::Success);
    }

    /// A fixture with an empty git config and a repository of `files` in one commit. The returned
    /// closure runs git there and reads no config of the machine.
    fn ledger_compile_tree_repo(
        files: &[(&str, &str)],
    ) -> (TempDir, PathBuf, impl Fn(&[&str]) -> String) {
        let dir = TempDir::new().unwrap();
        let config = dir.path().join("gitconfig");
        std::fs::write(&config, "").unwrap();
        let root = dir.path().join("repo");
        for (path, text) in files {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }
        let directory = root.clone();
        let git = move |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&directory)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &config)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "core.autocrlf", "false"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", "base"]);
        (dir, root, git)
    }

    fn ledger_compile_tree_args(mode: &str, head: &str) -> TestRunArgs {
        let mut args = vec!["test-run", "--mode", mode, "--base", head, "--head", head];
        if mode == "failures" {
            args.extend(["--previous", "run.json"]);
        }
        parse_args(&strings(&args)).unwrap()
    }

    #[test]
    fn ledger_compile_tree_difference_is_one_gap_in_affected_and_failures_modes() {
        let (_dir, root, git) = ledger_compile_tree_repo(&[
            ("src/lib.rs", "pub const A: u8 = 1;\n"),
            (".dev/state.md", "state\n"),
        ]);
        let head = git(&["rev-parse", "HEAD"]);
        let gap = |mode: &str| {
            testrun_uncommitted_gap(&root, &ledger_compile_tree_args(mode, &head), Some(&head))
        };
        std::fs::write(root.join(".dev/state.md"), "state two\n").unwrap();
        assert!(gap("affected").is_none());
        assert!(gap("failures").is_none());
        std::fs::write(root.join("src/lib.rs"), "pub const A: u8 = 2;\n").unwrap();
        for mode in ["affected", "failures"] {
            let found = gap(mode).unwrap();
            assert_eq!(found.kind, IssueKind::ScopeGap);
            assert_eq!(
                (found.unit_id, found.path, found.symbol),
                (None, None, None)
            );
            let detail = found.detail.unwrap();
            assert!(detail.starts_with("uncommitted: "), "{detail}");
            assert!(detail.contains(&head), "{detail}");
        }
        let task = parse_args(&strings(&[
            "test-run",
            "--mode",
            "task",
            "--prompt",
            "p.prompt.md",
            "--task",
            "alpha",
        ]))
        .unwrap();
        assert!(testrun_uncommitted_gap(&root, &task, Some(&head)).is_none());
        // The pipeline retry selects in failures mode for a task.
        let retry = TestRunArgs {
            task: Some("alpha".to_owned()),
            ..ledger_compile_tree_args("failures", &head)
        };
        assert!(testrun_uncommitted_gap(&root, &retry, Some(&head)).is_some());
    }

    #[test]
    fn ledger_compile_tree_head_option_that_names_no_object_is_a_gap() {
        let (_dir, root, _git) = ledger_compile_tree_repo(&[("src/lib.rs", "\n")]);
        let args = ledger_compile_tree_args("affected", "no-such-head");
        let detail = testrun_uncommitted_gap(&root, &args, None)
            .unwrap()
            .detail
            .unwrap();
        assert!(
            detail.starts_with("uncommitted: ") && detail.contains("no-such-head"),
            "{detail}"
        );
    }

    #[test]
    fn ledger_compile_tree_snapshot_tree_as_the_head_is_no_gap() {
        let (dir, root, git) = ledger_compile_tree_repo(&[
            ("src/lib.rs", "pub const A: u8 = 1;\n"),
            (".dev/project.md", "project\n"),
        ]);
        std::fs::write(root.join("src/lib.rs"), "pub const A: u8 = 2;\n").unwrap();
        std::fs::write(root.join("src/new.rs"), "pub const B: u8 = 2;\n").unwrap();
        // A snapshot of the working copy outside `.dev`, built in an index of its own.
        let index = dir.path().join("snapshot.index");
        let snapshot = |args: &[&str]| {
            let output = testrun_git_command(&root)
                .env("GIT_INDEX_FILE", &index)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", dir.path().join("gitconfig"))
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        snapshot(&["read-tree", "HEAD"]);
        snapshot(&["add", "-A", "--", ".", ":(exclude).dev"]);
        let tree = snapshot(&["write-tree"]);
        let args = ledger_compile_tree_args("affected", &tree);
        assert!(testrun_uncommitted_gap(&root, &args, Some(&tree)).is_none());
        // The snapshot leaves `.dev` at the head, so a change there that a compiler can read
        // still differs.
        std::fs::write(root.join(".dev/project.md"), "project two\n").unwrap();
        assert!(testrun_uncommitted_gap(&root, &args, Some(&tree)).is_some());
        let head = git(&["rev-parse", "HEAD"]);
        assert!(testrun_uncommitted_gap(&root, &args, Some(&head)).is_some());
    }

    fn ledger_compile_tree_issue(kind: IssueKind, path: Option<&str>, detail: &str) -> Issue {
        Issue {
            kind,
            unit_id: None,
            path: path.map(str::to_owned),
            symbol: None,
            detail: Some(detail.to_owned()),
        }
    }

    #[test]
    fn ledger_compile_tree_merge_writes_a_repeated_precheck_issue_once() {
        use IssueKind::{ScopeGap, UnclassifiedPath};
        let issue = ledger_compile_tree_issue;
        let rows = |issues: &[Issue]| {
            issues
                .iter()
                .map(|issue| {
                    (
                        issue.kind.as_str(),
                        issue.path.clone(),
                        issue.detail.clone().unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let selected = vec![
            issue(UnclassifiedPath, Some("a.txt"), "selected a"),
            issue(ScopeGap, None, "same words"),
            issue(ScopeGap, Some("b.rs"), "selected b"),
        ];
        let mut merged = selected.clone();
        testrun_merge_precheck(
            vec![
                issue(UnclassifiedPath, Some("a.txt"), "other words"),
                issue(ScopeGap, None, "same words"),
            ],
            &mut merged,
        );
        assert_eq!(rows(&merged), rows(&selected));
        let distinct = vec![
            issue(ScopeGap, Some("a.txt"), "another kind"),
            issue(ScopeGap, Some("c.rs"), "another path"),
            issue(ScopeGap, None, "first dirty reason"),
            issue(ScopeGap, None, "second dirty reason"),
            issue(UnclassifiedPath, None, "same words"),
        ];
        let mut merged = selected.clone();
        testrun_merge_precheck(distinct.clone(), &mut merged);
        assert_eq!(rows(&merged), [rows(&selected), rows(&distinct)].concat());
    }

    #[test]
    fn ledger_compile_tree_selection_panic_after_a_precheck_issue_becomes_an_issue() {
        use crate::selection::{Selection, SelectionRequest};
        fn failing(_: &SelectionRequest) -> Selection {
            panic!("selection broke")
        }
        let root = TempDir::new().unwrap();
        let request = SelectionRequest {
            root: root.path(),
            mode: RunMode::Affected,
            prompt: None,
            task: None,
            base: Some("abc"),
            head: Some("abc"),
            previous: None,
        };
        let stopped = testrun_select(&request, true, failing);
        assert!(stopped.units.is_empty());
        assert_eq!(stopped.selection_base.as_deref(), Some("abc"));
        assert_eq!(stopped.issues.len(), 1);
        assert!(stopped.issues[0]
            .detail
            .as_deref()
            .unwrap()
            .ends_with("selected nothing: selection broke"));
        assert!(std::panic::catch_unwind(|| testrun_select(&request, false, failing)).is_err());
    }

    #[test]
    fn ledger_compile_tree_record_of_a_stopped_retry_keeps_the_reruns_and_the_requested_base() {
        use crate::selection::{run_selection, SelectionRequest};
        let module = [
            "pub ",
            "fn",
            " alpha() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    ",
            "fn",
            " a_case() {}\n}\n",
        ]
        .concat();
        let (_dir, root, git) = ledger_compile_tree_repo(&[
            (
                "Cargo.toml",
                "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
            ),
            ("src/lib.rs", "mod a;\n"),
            ("src/a.rs", module.as_str()),
        ]);
        let wider = git(&["rev-parse", "HEAD"]);
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        let first = git(&["rev-parse", "HEAD"]);
        git(&["commit", "-q", "--allow-empty", "-m", "second"]);
        let second = git(&["rev-parse", "HEAD"]);
        let prompt = PathBuf::from(".dev/plans/alpha.prompt.md");
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(
            root.join(&prompt),
            "## Tasks\n- [ ] alpha - body\n\n## Status\n",
        )
        .unwrap();
        let mut unit = SelectionUnit::test("fixture", "--lib", Some("a::"), &[], &[], "why");
        unit.id = "unit-001".to_owned();
        let mut one = sample_input(vec![ledger_compile_tree_issue(
            IssueKind::ScopeGap,
            None,
            "incomplete",
        )]);
        one.args.prompt = Some(prompt.clone());
        one.head = Some(first.clone());
        one.selection_base = Some(wider.clone());
        one.selection = vec![unit.clone()];
        one.units = ledger_results(&["unit-001"]);
        one.units[0].status = "failed".to_owned();
        let one = write_run_record(&run_dir_for(&root, Some(&prompt), "r1"), &one).unwrap();
        let request = |base, head, previous| SelectionRequest {
            root: &root,
            mode: RunMode::Failures,
            prompt: Some(prompt.as_path()),
            task: Some("alpha"),
            base: Some(base),
            head: Some(head),
            previous: Some(previous),
        };
        // The retry that a precheck issue stops selects, and runs nothing.
        let mut stopped = testrun_select(&request(&first, &second, &one), true, run_selection);
        testrun_merge_precheck(
            vec![ledger_compile_tree_issue(
                IssueKind::ScopeGap,
                Some("scratch.txt"),
                "dirty",
            )],
            &mut stopped.issues,
        );
        let mut issues = stopped.issues;
        testrun_ledger_units(&stopped.units, &[], Vec::new(), &mut issues);
        let mut two = sample_input(issues);
        two.args.prompt = Some(prompt.clone());
        two.head = Some(second.clone());
        two.selection_base = stopped.selection_base;
        two.selection = stopped.units;
        two.units = Vec::new();
        let two = write_run_record(&run_dir_for(&root, Some(&prompt), "r2"), &two).unwrap();
        let three = run_selection(&request(&second, &second, &two));
        assert_eq!(three.selection_base, Some(second.clone()));
        assert!(
            three
                .units
                .iter()
                .any(|found| found.command == unit.command),
            "{:?}",
            three.units
        );
    }

    #[test]
    fn heartbeat_emits_one_line_per_injected_interval() {
        let lines = Mutex::new(Vec::<String>::new());
        let emit = |line: &str| lines.lock().unwrap().push(line.to_string());
        let (stage, ()) = run_stage("build", Duration::from_millis(40), &emit, |_| {
            std::thread::sleep(Duration::from_millis(230));
        });
        let lines = lines.into_inner().unwrap();
        assert!(
            (4..=6).contains(&lines.len()),
            "unexpected heartbeat count {lines:?}"
        );
        assert!(lines
            .iter()
            .all(|line| line.starts_with("TEST_RUN_HEARTBEAT: build ")));
        assert!(stage.elapsed_ms >= 230);
        assert_eq!(stage.name, "build");
    }

    #[test]
    fn heartbeat_is_silent_for_stages_shorter_than_the_interval() {
        let lines = Mutex::new(Vec::<String>::new());
        let emit = |line: &str| lines.lock().unwrap().push(line.to_string());
        let (stage, value) = run_stage("entry", Duration::from_secs(30), &emit, |wait| {
            wait.fetch_add(7, Ordering::Relaxed);
            3
        });
        assert_eq!(value, 3);
        assert_eq!(stage.wait_ms, 7);
        assert!(lines.lock().unwrap().is_empty());
    }

    #[test]
    fn run_selected_writes_the_run_record_for_a_given_selection() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"selected\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            concat!("#[test]\n", "fn", " marker() {}\n"),
        )
        .unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n.dev/\n").unwrap();
        assert!(Command::new("cargo")
            .current_dir(root)
            .args(["generate-lockfile", "--offline"])
            .status()
            .unwrap()
            .success());
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=no-hooks-here",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        ] {
            assert!(testrun_git_command(root)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let mut selected = crate::selection::Selection::default();
        let mut unit = SelectionUnit::test("selected", "--lib", None, &[], &[], "given");
        unit.id = "unit-001".to_owned();
        selected.units.push(unit);
        let lines = Mutex::new(Vec::<String>::new());
        let emit = |line: &str| lines.lock().unwrap().push(line.to_string());
        let (path, input) = run_selected(
            root,
            None,
            RunMode::Affected,
            Some("HEAD"),
            Some("HEAD"),
            selected,
            &emit,
        )
        .unwrap();
        let record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(path.starts_with(root.join(".dev")), "{}", path.display());
        assert_eq!(record["run_id"], input.run_id.as_str());
        assert_eq!(record["mode"], "affected");
        assert_eq!(
            record["selection"][0]["command"],
            "cargo test -p selected --lib"
        );
        assert!(
            input
                .units
                .iter()
                .any(|unit| unit.unit_id.starts_with("unit-001") && unit.status == "passed"),
            "{record}"
        );
        assert!(input.issues.is_empty(), "{:?}", input.issues);
        let lines = lines.into_inner().unwrap();
        assert!(
            lines
                .iter()
                .any(|line| line == "test engine: running 1 selected unit(s)"),
            "{lines:?}"
        );
        assert!(
            lines.iter().all(|line| !line.starts_with("TEST_RUN:")),
            "{lines:?}"
        );
    }

    const CLAIMS_ENGINE_PROMPT: &str = ".dev/plans/demo.prompt.md";
    const CLAIMS_ENGINE_TABLE: &str = ".dev/plans/demo.claims.md";

    /// A package `claimed` with one passing and one failing test, a README and a prompt, in one
    /// commit on `main`, with the branch `work` checked out.
    fn claims_engine_repo() -> (TempDir, PathBuf, impl Fn(&[&str]) -> String) {
        let lib = [
            "#[cfg(test)]\nmod tests {\n    #[test]\n    ",
            "fn",
            " passes() {}\n    #[test]\n    ",
            "fn",
            " breaks() {\n        panic!(\"broken\")\n    }\n}\n",
        ]
        .concat();
        let (dir, root, git) = ledger_compile_tree_repo(&[
            (
                "Cargo.toml",
                "[package]\nname = \"claimed\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            ("src/lib.rs", &lib),
            ("README.md", "# Demo\n\nIt works.\n"),
            (".gitignore", "target/\n.dev/pipeline/\n"),
            (
                CLAIMS_ENGINE_PROMPT,
                "## Status\n\nTask Base Commit: —\n\n## Tasks\n",
            ),
        ]);
        assert!(Command::new("cargo")
            .current_dir(&root)
            .args(["generate-lockfile", "--offline"])
            .status()
            .unwrap()
            .success());
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "lock"]);
        git(&["branch", "-M", "main"]);
        git(&["checkout", "-q", "-b", "work"]);
        (dir, root, git)
    }

    /// Writes `files`, commits them and gives the new commit.
    fn claims_engine_commit(
        root: &Path,
        git: &impl Fn(&[&str]) -> String,
        files: &[(&str, &str)],
    ) -> String {
        for (path, text) in files {
            std::fs::write(root.join(path), text).unwrap();
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "change"]);
        git(&["rev-parse", "HEAD"])
    }

    fn claims_engine_table(rows: &[(&str, &str)]) -> String {
        let mut table =
            "| ID | Document | Claim | Code | Proof |\n|---|---|---|---|---|\n".to_owned();
        for (id, proof) in rows {
            table.push_str(&format!(
                "| {id} | README.md:3-3 | It works. | src/lib.rs | {proof} |\n"
            ));
        }
        table
    }

    /// One affected or failures run of the plan, with its record.
    fn claims_engine_run(
        root: &Path,
        mode: RunMode,
        base: &str,
        head: &str,
    ) -> (PathBuf, RunInput, Value) {
        let prompt = Path::new(CLAIMS_ENGINE_PROMPT);
        let selected = match mode {
            RunMode::Failures => {
                crate::selection::select_failures_from(root, base, head, &[], false)
            }
            _ => crate::selection::run_selection(&crate::selection::SelectionRequest {
                root,
                mode,
                prompt: Some(prompt),
                task: None,
                base: Some(base),
                head: Some(head),
                previous: None,
            }),
        };
        let (path, input) = run_selected(
            root,
            Some(prompt),
            mode,
            Some(base),
            Some(head),
            selected,
            &|_| {},
        )
        .unwrap();
        let record = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        (path, input, record)
    }

    fn claims_engine_details(record: &Value) -> Vec<String> {
        record["issues"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|issue| issue["kind"] == "claims-table")
            .map(|issue| issue["detail"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn unified_claims_engine_table_change_adds_the_cited_case_then_reuses_its_pass() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let table = claims_engine_table(&[("C1", "test: claimed tests::passes")]);
        let head = claims_engine_commit(&root, &git, &[(CLAIMS_ENGINE_TABLE, &table)]);

        let (_, input, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert!(input.issues.is_empty(), "{record}");
        assert_eq!(record["selection"].as_array().unwrap().len(), 1, "{record}");
        let reason = record["selection"][0]["reason"].as_str().unwrap();
        assert!(reason.starts_with("claims-added "), "{reason}");
        assert_eq!(
            record["claims"],
            json!([{"id": "C1", "outcome": "run-now"}])
        );

        // The pass of the first run stands, so nothing is selected and the check still runs.
        let (_, input, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert!(input.issues.is_empty(), "{record}");
        assert_eq!(record["selection"], json!([]), "{record}");
        assert_eq!(record["claims"], json!([{"id": "C1", "outcome": "reused"}]));
    }

    #[test]
    fn unified_claims_engine_failed_and_absent_cases_fail_the_run() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let table = claims_engine_table(&[
            ("C1", "test: claimed tests::breaks"),
            ("C2", "test: claimed tests::gone"),
        ]);
        let head = claims_engine_commit(&root, &git, &[(CLAIMS_ENGINE_TABLE, &table)]);

        let (path, input, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert_eq!(exit_code_for(&input.issues), TestRunExit::Error);
        assert_eq!(
            claims_engine_details(&record),
            [
                "C1: failed test `claimed tests::breaks`",
                "C2: nonexistent test `claimed tests::gone`",
            ],
            "{record}"
        );
        assert_eq!(
            record["claims"],
            json!([{"id": "C1", "outcome": "failed"}, {"id": "C2", "outcome": "missing"}])
        );

        // The next failures run does not turn the claims failures into a build or a path.
        let again = crate::selection::run_selection(&crate::selection::SelectionRequest {
            root: &root,
            mode: RunMode::Failures,
            prompt: Some(Path::new(CLAIMS_ENGINE_PROMPT)),
            task: None,
            base: Some(&head),
            head: Some(&head),
            previous: Some(&path),
        });
        assert!(!again.build_head, "{again:?}");
        assert!(
            again.issues.iter().all(|issue| issue.path.is_none()),
            "{again:?}"
        );
    }

    #[test]
    fn unified_claims_engine_documents_without_a_table_fail_each_changed_line() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let readme = "# Demo\n\nIt works.\n\n## More\nFirst new line.\nSecond new line.\n";
        let head = claims_engine_commit(&root, &git, &[("README.md", readme)]);

        let (_, _, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert_eq!(
            claims_engine_details(&record),
            [
                "README.md:6: changed line is not registered",
                "README.md:7: changed line is not registered",
            ],
            "{record}"
        );
    }

    #[test]
    fn unified_claims_engine_tables_of_every_plan_cover_the_branch_diff_together() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let table = |id: &str, line: usize, claim: &str| {
            format!(
                "| ID | Document | Claim | Code | Proof |\n|---|---|---|---|---|\n| {id} | README.md:{line}-{line} | {claim} | src/lib.rs | rationale: r |\n"
            )
        };
        let readme = "# Demo\n\nIt works.\nFirst new line.\nSecond new line.\n";
        let own = table("C1", 4, "First new line.");
        let other = table("C2", 5, "Second new line.");
        let head = claims_engine_commit(
            &root,
            &git,
            &[
                ("README.md", readme),
                (CLAIMS_ENGINE_TABLE, &own),
                (".dev/plans/other.claims.md", &other),
            ],
        );
        let (_, _, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert_eq!(
            claims_engine_details(&record),
            Vec::<String>::new(),
            "{record}"
        );

        // A line that neither table covers fails.
        let readme = format!("{readme}Third new line.\n");
        let head = claims_engine_commit(&root, &git, &[("README.md", &readme)]);
        let (_, _, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert_eq!(
            claims_engine_details(&record),
            ["README.md:6: changed line is not registered"],
            "{record}"
        );

        // Rows of the other table are checked, and its IDs must differ from this one.
        let other = table("C1", 6, "Absent claim.");
        let head = claims_engine_commit(&root, &git, &[(".dev/plans/other.claims.md", &other)]);
        let (_, _, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert_eq!(
            claims_engine_details(&record),
            [
                "duplicate ID `C1` in .dev/plans/demo.claims.md and .dev/plans/other.claims.md",
                "C1: Claim text is not in README.md:6-6",
                "README.md:5: changed line is not registered",
            ],
            "{record}"
        );
    }

    #[test]
    fn unified_claims_engine_failures_run_checks_the_whole_branch_diff() {
        let (_dir, root, git) = claims_engine_repo();
        let readme = "# Demo\n\nIt works.\nAn earlier branch line.\n";
        let earlier = claims_engine_commit(&root, &git, &[("README.md", readme)]);
        let head = claims_engine_commit(&root, &git, &[("notes.txt", "later\n")]);

        let (_, _, record) = claims_engine_run(&root, RunMode::Failures, &earlier, &head);
        assert_eq!(
            claims_engine_details(&record),
            ["README.md:4: changed line is not registered"],
            "{record}"
        );
    }

    #[test]
    fn unified_claims_engine_no_document_change_and_no_table_changes_nothing() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let changed = format!("{manifest}# comment\n");
        let head = claims_engine_commit(&root, &git, &[("Cargo.toml", &changed)]);

        let mut selected = crate::selection::Selection::default();
        crate::selection::selection_claims_extend(
            &root,
            Some(Path::new(CLAIMS_ENGINE_PROMPT)),
            &head,
            &mut selected,
        );
        assert!(selected.units.is_empty() && selected.issues.is_empty());
        let (_, _, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert!(claims_engine_details(&record).is_empty(), "{record}");
        assert!(record.get("claims").is_none(), "{record}");
    }

    #[test]
    fn unified_claims_engine_run_without_a_prompt_does_not_check_claims() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let readme = "# Demo\n\nIt works.\nAn unregistered line.\n";
        let head = claims_engine_commit(&root, &git, &[("README.md", readme)]);

        for mode in [RunMode::Affected, RunMode::Failures] {
            let selected = match mode {
                RunMode::Failures => {
                    crate::selection::select_failures_from(&root, &base, &head, &[], false)
                }
                _ => crate::selection::run_selection(&crate::selection::SelectionRequest {
                    root: &root,
                    mode,
                    prompt: None,
                    task: None,
                    base: Some(&base),
                    head: Some(&head),
                    previous: None,
                }),
            };
            let (path, _) = run_selected(
                &root,
                None,
                mode,
                Some(&base),
                Some(&head),
                selected,
                &|_| {},
            )
            .unwrap();
            let record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert!(claims_engine_details(&record).is_empty(), "{record}");
            assert!(record.get("claims").is_none(), "{record}");

            // The same run of the plan fails the changed line.
            let (_, _, record) = claims_engine_run(&root, mode, &base, &head);
            assert_eq!(
                claims_engine_details(&record),
                ["README.md:4: changed line is not registered"],
                "{record}"
            );
        }
    }

    /// Runs the engine on a computed selection with the given mode, task and precheck verdict.
    fn claims_engine_prepared_run(
        root: &Path,
        mode: RunMode,
        task: Option<&str>,
        base: Option<&str>,
        head: &str,
        buildable: bool,
    ) -> (RunInput, Value) {
        let prompt = Path::new(CLAIMS_ENGINE_PROMPT);
        let selected = match task {
            Some(_) => crate::selection::run_selection(&crate::selection::SelectionRequest {
                root,
                mode,
                prompt: Some(prompt),
                task,
                base: None,
                head: Some(head),
                previous: None,
            }),
            None => crate::selection::Selection::default(),
        };
        let args = TestRunArgs {
            mode,
            prompt: Some(prompt.to_path_buf()),
            task: task.map(str::to_owned),
            base: base.map(str::to_owned),
            head: Some(head.to_owned()),
            previous: None,
        };
        let (path, input) = testrun_finish_selected(
            PreparedRun {
                root,
                run_id: new_run_id(),
                args,
                stages: Vec::new(),
                base: base.map(str::to_owned),
                head: Some(head.to_owned()),
                tree: None,
                uncommitted: None,
                contract_digest: None,
                task_contract_digest: None,
                buildable,
                selected,
            },
            &|_| {},
        )
        .unwrap();
        let record = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        (input, record)
    }

    #[test]
    fn unified_claims_engine_blocked_run_skips_the_check() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let readme = "# Demo\n\nIt works.\nAn unregistered line.\n";
        let head = claims_engine_commit(&root, &git, &[("README.md", readme)]);
        let run = |buildable: bool| {
            let mode = RunMode::Affected;
            claims_engine_prepared_run(&root, mode, None, Some(&base), &head, buildable).1
        };

        let blocked = run(false);
        assert!(claims_engine_details(&blocked).is_empty(), "{blocked}");
        assert!(blocked.get("claims").is_none(), "{blocked}");
        assert_eq!(
            claims_engine_details(&run(true)),
            ["README.md:4: changed line is not registered"]
        );
    }

    #[test]
    fn unified_claims_engine_unresolved_failures_base_uses_the_run_base() {
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let prompt = "## Status\n\nIntegration Branch: absent\n\n## Tasks\n";
        let quiet = claims_engine_commit(&root, &git, &[(CLAIMS_ENGINE_PROMPT, prompt)]);
        let readme = "# Demo\n\nIt works.\nAn unregistered line.\n";
        let changed = claims_engine_commit(&root, &git, &[("README.md", readme)]);
        let table = claims_engine_table(&[("C1", "rationale: design")]);
        let tabled = claims_engine_commit(&root, &git, &[(CLAIMS_ENGINE_TABLE, &table)]);
        let run = |head: &str| {
            let mode = RunMode::Failures;
            claims_engine_prepared_run(&root, mode, None, Some(&base), head, true).1
        };

        let record = run(&quiet);
        assert!(claims_engine_details(&record).is_empty(), "{record}");
        assert!(record.get("claims").is_none(), "{record}");
        assert_eq!(
            claims_engine_details(&run(&changed)),
            ["README.md:4: changed line is not registered"]
        );
        assert_eq!(
            claims_engine_details(&run(&tabled)),
            ["the claims check did not run: \
              no common base with the integration branch absent"]
        );
    }

    #[test]
    fn unified_claims_engine_task_run_without_a_usable_base_needs_a_table() {
        let absent = "0000000000000000000000000000000000000001";
        for (field, reason) in [
            (
                String::new(),
                "the prompt has no Task Base Commit".to_owned(),
            ),
            (
                format!("Task Base Commit: {absent}\n"),
                format!("the Task Base Commit {absent} is not a commit"),
            ),
        ] {
            let (_dir, root, git) = claims_engine_repo();
            let prompt = format!(
                "## Tasks\n- [ ] alpha - change\n  - **Acceptance**: \
                 `cargo test -p claimed --lib tests::passes`\n\n## Status\n\n{field}"
            );
            let readme = "# Demo\n\nIt works.\nAn unregistered line.\n";
            let changed = claims_engine_commit(
                &root,
                &git,
                &[(CLAIMS_ENGINE_PROMPT, &prompt), ("README.md", readme)],
            );
            let table = claims_engine_table(&[("C1", "rationale: design")]);
            let tabled = claims_engine_commit(&root, &git, &[(CLAIMS_ENGINE_TABLE, &table)]);
            let run = |head: &str| {
                claims_engine_prepared_run(&root, RunMode::Task, Some("alpha"), None, head, true)
            };

            let (input, record) = run(&changed);
            assert!(claims_engine_details(&record).is_empty(), "{record}");
            assert_eq!(exit_code_for(&input.issues), TestRunExit::Error, "{record}");
            // The selection reports the base itself, so the run does not pass without a check.
            let named = if field.is_empty() {
                "Task Base Commit"
            } else {
                absent
            };
            assert!(
                input.issues.iter().any(|issue| {
                    issue.kind == IssueKind::ScopeGap
                        && issue
                            .detail
                            .as_deref()
                            .is_some_and(|detail| detail.contains(named))
                }),
                "{record}"
            );
            let (_, record) = run(&tabled);
            assert_eq!(
                claims_engine_details(&record),
                [format!("the claims check did not run: {reason}")],
                "{record}"
            );
        }
    }

    #[test]
    fn unified_claims_engine_reuse_answers_each_case_in_order() {
        use crate::evidence_query::{query_case_reuse, CaseReuse};
        let (_dir, root, git) = claims_engine_repo();
        let base = git(&["rev-parse", "HEAD"]);
        let table = claims_engine_table(&[("C1", "test: claimed tests::passes")]);
        let head = claims_engine_commit(&root, &git, &[(CLAIMS_ENGINE_TABLE, &table)]);
        let (_, input, record) = claims_engine_run(&root, RunMode::Affected, &base, &head);
        assert!(input.issues.is_empty(), "{record}");

        let case = |name: &str| ("claimed".to_owned(), name.to_owned());
        let cases = [
            case("tests::gone"),
            case("tests::passes"),
            case("tests::passes"),
        ];
        let prompt = Some(Path::new(CLAIMS_ENGINE_PROMPT));
        let answers = query_case_reuse(&root, prompt, &head, &cases);
        assert_eq!(answers.len(), 3, "{answers:?}");
        assert!(matches!(answers[0], CaseReuse::Miss(_)), "{answers:?}");
        assert!(matches!(answers[1], CaseReuse::Hit(_)), "{answers:?}");
        assert_eq!(answers[1], answers[2]);
        assert_eq!(
            query_case_reuse(&root, None, &head, &cases),
            vec![CaseReuse::Miss("no plan scope"); 3]
        );
    }

    #[test]
    fn unified_claims_engine_base_follows_the_task_the_branch_or_the_option() {
        let (_dir, root, git) = claims_engine_repo();
        let main = git(&["rev-parse", "HEAD"]);
        let head = claims_engine_commit(&root, &git, &[("notes.txt", "later\n")]);
        let prompt = Path::new(CLAIMS_ENGINE_PROMPT);
        std::fs::write(
            root.join(prompt),
            format!("## Status\n\nTask Base Commit: {head}\n\n## Tasks\n"),
        )
        .unwrap();
        let base_of = |mode: RunMode, task: Option<&str>| {
            let args = TestRunArgs {
                mode,
                prompt: Some(prompt.to_path_buf()),
                task: task.map(str::to_owned),
                base: None,
                head: None,
                previous: None,
            };
            let run = ClaimsRun {
                root: &root,
                args: &args,
                base: Some("given"),
                head: &head,
                selection: &[],
                units: &[],
                cases: &BTreeMap::new(),
                citations: &BTreeMap::new(),
            };
            testrun_claims_base(&run, prompt).unwrap()
        };
        assert_eq!(base_of(RunMode::Task, Some("alpha")), head);
        assert_eq!(base_of(RunMode::Failures, Some("alpha")), head);
        assert_eq!(base_of(RunMode::Failures, None), main);
        assert_eq!(base_of(RunMode::Affected, None), "given");
    }

    fn test_run_progress_read(run_dir: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(run_dir.join(PROGRESS_FILE)).unwrap())
            .unwrap()
    }

    #[test]
    fn test_run_progress_file_holds_the_total_before_a_unit_ends() {
        let dir = TempDir::new().unwrap();
        let run_dir = dir.path().join("test-runs").join("run-1");
        let progress = RunProgress::test_run_progress_start(&run_dir, "run-1", 3);
        let started = test_run_progress_read(&run_dir);
        assert_eq!(started["schema_version"], 1);
        assert_eq!(started["run_id"], "run-1");
        assert_eq!(
            (&started["selected"], &started["total"], &started["done"]),
            (&json!(3), &json!(3), &json!(0))
        );
        assert_eq!(
            progress.test_run_progress_line(),
            "TEST_RUN_PROGRESS: done=0 total=3"
        );

        progress.test_run_progress_total(5);
        progress.test_run_progress_done(2, 0);
        progress.test_run_progress_done(1, 40);
        progress.test_run_progress_done(1, 15);
        let updated = test_run_progress_read(&run_dir);
        assert_eq!(
            (&updated["selected"], &updated["total"], &updated["done"]),
            (&json!(3), &json!(5), &json!(4))
        );
        assert_eq!(updated["capacity_wait_ms"], 40);
        assert_eq!(
            progress.test_run_progress_line(),
            "TEST_RUN_PROGRESS: done=4 total=5"
        );
        assert!(!run_dir.join("progress.json.tmp").exists());
    }

    #[test]
    fn test_run_progress_write_failure_does_not_stop_the_count() {
        let dir = TempDir::new().unwrap();
        // The run directory is a file here, because that makes the progress file impossible to
        // write.
        let run_dir = dir.path().join("run-1");
        std::fs::write(&run_dir, "not a directory").unwrap();
        let progress = RunProgress::test_run_progress_start(&run_dir, "run-1", 2);
        progress.test_run_progress_done(2, 0);
        assert_eq!(
            progress.test_run_progress_line(),
            "TEST_RUN_PROGRESS: done=2 total=2"
        );
    }

    #[test]
    fn test_run_progress_line_follows_each_heartbeat_and_no_other_line() {
        let dir = TempDir::new().unwrap();
        let progress = RunProgress::test_run_progress_start(dir.path(), "run-1", 4);
        progress.test_run_progress_done(1, 0);
        let lines = Mutex::new(Vec::<String>::new());
        let emit = |line: &str| lines.lock().unwrap().push(line.to_owned());
        test_run_progress_emit(&progress, &emit, "TEST_RUN_HEARTBEAT: units 30");
        test_run_progress_emit(&progress, &emit, "REGRESSION ADMITTED: x");
        assert_eq!(
            *lines.lock().unwrap(),
            [
                "TEST_RUN_HEARTBEAT: units 30",
                "TEST_RUN_PROGRESS: done=1 total=4",
                "REGRESSION ADMITTED: x",
            ]
        );
    }
}
