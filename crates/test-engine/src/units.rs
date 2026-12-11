//! Case and command units of `gal test-run`. Every case runs as its own libtest process with
//! `--exact --test-threads=1`, every baseline and opaque command is one unit, and each unit runs
//! through the recorded regression operation with a stop and a cleanup deadline. A problem of
//! any unit becomes a classified issue and the other units still run.

use crate::build::{
    ebuild_acquire_slots, ebuild_compile_tree, ebuild_key_env, ebuild_run_process,
    ebuild_schedule_jobs, ebuild_slot_dirs, ebuild_version_key, ebuild_workspace_is_dirty,
    AcquireFailure, BuildFailure, JobSpec, ProcessResult, TreeSource, VersionKeyInput,
};
use crate::cargo_test_commands::{SelectionUnit, UnitKind};
use crate::regression::{execute_regression_in_scope, RegressionBudget, RegressionLimits};
use crate::run::{
    run_stage, testrun_git_command, testrun_keep_process, Issue, IssueKind, StageProcess,
    StageRecord, UnitResult,
};
use crate::toolchain::{read_toolchain_identity, toolchain_environment};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

type EnvironmentPairs = Vec<(OsString, OsString)>;

/// A case name no test carries. It lets the shared build and listing run without running cases.
const BUILD_PROBE_FILTER: &str = "gal-engine-build-probe-no-such-case";
const OPERATION_TASK_FALLBACK: &str = "test-run";
/// Capacity root that a unit's own `gal test-run` uses, below the scope directory.
pub const NESTED_CAPACITY_DIR: &str = "nested-capacity";
const KEPT_HARNESS_FLAGS: [&str; 3] = ["--ignored", "--include-ignored", "--nocapture"];
const DETAIL_LIMIT: usize = 800;
pub use crate::regression::UNIT_PRELAUNCH_DEADLINE_ERROR;
use pipeline::support::receipt_path::validate_task_component;

pub struct UnitsRequest<'a> {
    pub root: &'a Path,
    pub scope_dir: &'a Path,
    pub capacity: &'a crate::capacity::CapacityScope,
    /// Receives the job count and each ended unit, when the run keeps a progress file.
    pub progress: Option<&'a crate::run::RunProgress>,
    pub run_id: &'a str,
    pub task: Option<&'a str>,
    pub prompt: Option<&'a Path>,
    pub head: Option<&'a str>,
    /// The base of the diff that selected the units. A command unit gets it as
    /// `GAL_TEST_RUN_BASE`, so a check that compares revisions reads the range of the run.
    pub base: Option<&'a str>,
    pub selection: &'a [SelectionUnit],
    pub working_copy: bool,
    pub target_triple: &'a str,
    pub toolchain: &'a str,
    pub admission_start: u64,
    pub heartbeat: Duration,
    pub limits: RegressionLimits,
    /// Build records by version label, the source of every evidence identity.
    pub version_records: &'a BTreeMap<String, Value>,
    /// Toolchain identity and target triple of the evidence. None leaves every unit unqueried.
    pub evidence_platform: Option<(&'a str, &'a str)>,
}

/// The evidence of every unit that the stage prepared and what the shared evidence index said
/// about it.
#[derive(Default)]
pub struct ReuseReport {
    pub evidence: BTreeMap<String, Value>,
    pub citations: BTreeMap<String, Value>,
    pub misses: BTreeMap<String, String>,
}

#[derive(Default)]
pub struct UnitsOutcome {
    pub stage: Option<StageRecord>,
    pub units: Vec<UnitResult>,
    pub issues: Vec<Issue>,
    /// The exact case name each case unit ran, by unit id.
    pub cases: BTreeMap<String, String>,
    pub evidence: BTreeMap<String, Value>,
    pub citations: BTreeMap<String, Value>,
    pub misses: BTreeMap<String, String>,
}

/// Selection the shared build stage receives. Each test unit keeps its package and selector so the
/// build and listing run, while its case filter matches nothing so no real case runs there.
pub fn unitrun_build_selection(units: &[SelectionUnit]) -> Vec<SelectionUnit> {
    units
        .iter()
        .filter(|unit| matches!(unit.kind, UnitKind::Test | UnitKind::Baseline))
        .map(|unit| {
            let mut probe = unit.clone();
            probe.filter = Some(BUILD_PROBE_FILTER.to_owned());
            probe.harness = vec!["--exact".to_owned()];
            if probe.selector.trim().is_empty() {
                probe.command = format!(
                    "cargo test -p {}",
                    unit.package.as_deref().unwrap_or_default()
                );
            }
            probe
        })
        .collect()
}

/// A unit without a target selector takes the selectors its own command names.
fn unitrun_expand_selection(unit: &SelectionUnit) -> Vec<SelectionUnit> {
    if !unit.selector.trim().is_empty() {
        return vec![unit.clone()];
    }
    let Ok(parsed) =
        crate::cargo_test_commands::parse_acceptance(std::slice::from_ref(&unit.command))
    else {
        return vec![unit.clone()];
    };
    let (declared, _) = crate::cargo_test_commands::declared_units(&parsed);
    let named: Vec<SelectionUnit> = declared
        .into_iter()
        .filter(|declared| !declared.selector.trim().is_empty())
        .collect();
    let count = named.len();
    if count == 0 {
        return vec![unit.clone()];
    }
    named
        .into_iter()
        .enumerate()
        .map(|(index, mut part)| {
            part.id = if count == 1 {
                unit.id.clone()
            } else {
                format!("{}-{index}", unit.id)
            };
            part.kind = unit.kind;
            part.bound_commit = unit.bound_commit.clone();
            part.reason = unit.reason.clone();
            part
        })
        .collect()
}

/// Libtest targets a Cargo selector names. `None` means a target this engine does not run.
fn unitrun_selector_targets(selector: &str) -> Option<Vec<(String, Option<String>)>> {
    if selector.trim().is_empty() {
        return Some(vec![
            ("lib".to_owned(), None),
            ("bin".to_owned(), None),
            ("test".to_owned(), None),
        ]);
    }
    let mut targets = Vec::new();
    let mut parts = selector.split_whitespace();
    while let Some(part) = parts.next() {
        match part {
            "--lib" => targets.push(("lib".to_owned(), None)),
            "--bins" => targets.push(("bin".to_owned(), None)),
            "--tests" => targets.push(("test".to_owned(), None)),
            "--bin" | "--test" => {
                let name = parts.next()?;
                targets.push((
                    part.trim_start_matches("--").to_owned(),
                    Some(name.to_owned()),
                ));
            }
            _ => return None,
        }
    }
    (!targets.is_empty()).then_some(targets)
}

fn unitrun_binaries_for(record: &Value, package: &str, selector: &str) -> Vec<Value> {
    let Some(targets) = unitrun_selector_targets(selector) else {
        return Vec::new();
    };
    record["binaries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|binary| binary["test"] == true && binary["package"].as_str() == Some(package))
        .filter(|binary| {
            targets.iter().any(|(kind, name)| {
                binary["kind"].as_str() == Some(kind)
                    && name
                        .as_deref()
                        .is_none_or(|name| binary["target"].as_str() == Some(name))
            })
        })
        .cloned()
        .collect()
}

fn unitrun_clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{kept}...")
}

fn unitrun_sha256(text: &str) -> String {
    pipeline::usage::digest_bytes(text.as_bytes())
}

fn unitrun_issue(
    kind: IssueKind,
    unit_id: Option<&str>,
    path: Option<String>,
    symbol: Option<String>,
    detail: String,
) -> Issue {
    Issue {
        kind,
        unit_id: unit_id.map(str::to_owned),
        path,
        symbol,
        detail: Some(detail),
    }
}

/// A unit id becomes a directory name in the run record, so it must be one path component.
pub fn unitrun_id_is_safe(id: &str) -> bool {
    crate::selection::unit_id_is_path_safe(id)
}

fn unitrun_git(root: &Path, args: &[&str]) -> Option<String> {
    pipeline::support::git_command::keep_successful(testrun_git_command(root).args(args).output())
        .map(|output| pipeline::support::git_command::trim_stdout(&output))
}

fn unitrun_put_env(environment: &mut EnvironmentPairs, name: &str, value: OsString) {
    environment.retain(|(key, _)| {
        if cfg!(windows) {
            !key.to_string_lossy().eq_ignore_ascii_case(name)
        } else {
            key != name
        }
    });
    environment.push((name.into(), value));
}

/// The process environment plus the toolchain variables every unit launch carries.
fn unitrun_base_environment(root: &Path) -> EnvironmentPairs {
    let mut environment: EnvironmentPairs = std::env::vars_os().collect();
    for (name, value) in toolchain_environment(root) {
        if std::env::var_os(name).is_none() {
            environment.push((OsString::from(*name), value.clone().into_os_string()));
        }
    }
    environment
}

/// Label and commit of the version a unit is tested at. A baseline unit keeps its fixed commit.
fn unitrun_version_label(
    unit: &SelectionUnit,
    head_commit: &str,
    working_copy: bool,
) -> (String, String) {
    match (unit.kind, unit.bound_commit.as_deref()) {
        (UnitKind::Baseline, Some(commit)) => (commit.to_owned(), commit.to_owned()),
        _ if working_copy => ("working-copy".to_owned(), head_commit.to_owned()),
        _ => (head_commit.to_owned(), head_commit.to_owned()),
    }
}

/// Working directory of a binary's package inside the version's own checkout.
fn unitrun_package_dir(record: &Value, source_dir: &Path, package: &str) -> PathBuf {
    let manifest_dir = record["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["name"].as_str() == Some(package))
        .and_then(|entry| entry["manifest_dir"].as_str())
        .map(PathBuf::from)
        .unwrap_or_default();
    let built_from = record["source_dir"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_default();
    match manifest_dir.strip_prefix(&built_from) {
        Ok(relative) if source_dir.join(relative).is_dir() => source_dir.join(relative),
        _ => manifest_dir,
    }
}

/// True when a source has a `cfg` attribute that names a platform predicate. Such an attribute
/// can leave a whole target without a case on this platform.
fn unitrun_source_has_platform_gate(text: &str) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let gate = CELL.get_or_init(|| {
        Regex::new(r"#!?\s*\[\s*cfg\s*\([^\]]*\b(?:windows|unix|target_os|target_family)\b")
            .expect("static platform gate regex")
    });
    gate.is_match(&crate::selection::mask_source(text))
}

/// True when the attributes right before the function named by the last path segment of `case`
/// include a platform `cfg`. The attributes are the text between the end of the previous item and
/// the function, so a gate on an enclosing module counts only when the function is its first item.
fn unitrun_source_gates_case(text: &str, case: &str) -> bool {
    let name = case.rsplit("::").next().unwrap_or(case);
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return false;
    }
    let masked = crate::selection::mask_source(text);
    let Ok(function) = Regex::new(&format!(r"\bfn\s+{name}\s*[<(]")) else {
        return false;
    };
    let gated = function.find_iter(&masked).any(|found| {
        let before = &masked[..found.start()];
        let start = before.rfind(['}', ';']).map_or(0, |end| end + 1);
        unitrun_source_has_platform_gate(&before[start..])
    });
    gated
}

/// The root source of a binary's target, read from the version's own checkout. An unknown or
/// unreadable source is `None`.
fn unitrun_binary_source(record: &Value, source_dir: &Path, binary: &Value) -> Option<String> {
    let source = Path::new(binary["src_path"].as_str()?);
    let built_from = Path::new(record["source_dir"].as_str().unwrap_or_default());
    let source = match source.strip_prefix(built_from) {
        Ok(relative) if source_dir.join(relative).is_file() => source_dir.join(relative),
        _ => source.to_path_buf(),
    };
    std::fs::read_to_string(source).ok()
}

/// True when the root source of a binary's target, read from the version's own checkout, has a
/// platform gate. An unknown or unreadable source has none.
fn unitrun_binary_platform_gate(record: &Value, source_dir: &Path, binary: &Value) -> bool {
    unitrun_binary_source(record, source_dir, binary)
        .is_some_and(|text| unitrun_source_has_platform_gate(&text))
}

/// One process to run as a unit, with everything its operation binding needs.
pub struct UnitJob {
    pub unit_id: String,
    pub is_command: bool,
    pub symbol: Option<String>,
    pub program: PathBuf,
    pub program_sha256: String,
    pub cwd: PathBuf,
    pub args: Vec<String>,
    pub environment: EnvironmentPairs,
    pub size: u64,
    pub build_id: Option<String>,
    pub binding: Value,
    /// The source of the target has a platform gate.
    pub platform_gate: bool,
    /// The one case this job names is a function under a platform `cfg` in the target's root
    /// source.
    pub case_platform_gate: bool,
}

/// Inputs of one operation binding. The build id enters the binding through the baseline field,
/// so a new build of the same commit never replays an old result.
pub struct BindingInput<'a> {
    pub worktree: &'a Path,
    pub prompt: &'a str,
    pub scope: &'a str,
    pub run_id: &'a str,
    pub task: &'a str,
    pub commit: &'a str,
    pub build_id: &'a str,
    pub program: &'a Path,
    pub program_sha256: &'a str,
    pub args: &'a [String],
    pub unit_id: &'a str,
}

pub fn unitrun_binding(input: &BindingInput) -> Value {
    json!({
        "schema_version": 1,
        "canonical_worktree": input.worktree.to_string_lossy(),
        "canonical_prompt_path": input.prompt,
        "plan_scope": input.scope,
        "run_id": input.run_id,
        "task_id": input.task,
        "phase": "test",
        "commit": input.commit,
        "prompt_sha256": unitrun_sha256(input.prompt),
        "execution_binding_sha256": unitrun_sha256(&format!(
            "{}\n{}", input.program.display(), input.program_sha256
        )),
        "baseline_sha256": unitrun_sha256(input.build_id),
        "authority": {
            "kind": "regression",
            "argv": input.args,
            "acceptance_sha256": unitrun_sha256(input.unit_id),
        },
    })
}

/// Result of one libtest summary: passed, failed and ignored counts, or `None` when the output has
/// no libtest summary line.
fn unitrun_libtest_summary(stdout: &str) -> Option<(u64, u64, u64)> {
    let mut total = None;
    for line in stdout.lines() {
        let Some(rest) = line.trim().strip_prefix("test result:") else {
            continue;
        };
        let mut counts = (0u64, 0u64, 0u64);
        for part in rest.split(';') {
            let words: Vec<&str> = part.split_whitespace().collect();
            let Some(position) = words.iter().position(|word| word.parse::<u64>().is_ok()) else {
                continue;
            };
            let number: u64 = words[position].parse().unwrap_or(0);
            match words.get(position + 1).copied() {
                Some("passed") => counts.0 += number,
                Some("failed") => counts.1 += number,
                Some("ignored") => counts.2 += number,
                _ => {}
            }
        }
        let current: (u64, u64, u64) = total.unwrap_or_default();
        total = Some((
            current.0 + counts.0,
            current.1 + counts.1,
            current.2 + counts.2,
        ));
    }
    total
}

/// What one finished unit looked like, before it is classified.
pub struct UnitObservation {
    pub outcome: Value,
    pub stdout: String,
    pub stderr: String,
    pub total_ms: u64,
    pub group_empty: bool,
    pub is_command: bool,
    /// The unit ran a whole target with no test filter.
    pub whole_target: bool,
    /// The source of the target has a platform gate.
    pub platform_gate: bool,
    /// The one case the unit names is a function under a platform `cfg`.
    pub case_platform_gate: bool,
}

pub struct UnitVerdict {
    pub status: &'static str,
    pub kind: Option<IssueKind>,
    pub detail: Option<String>,
}

impl UnitVerdict {
    fn unitrun_failed(status: &'static str, kind: IssueKind, detail: String) -> Self {
        UnitVerdict {
            status,
            kind: Some(kind),
            detail: Some(detail),
        }
    }
}

/// Classifies one finished unit. `limit_ms` is the cleanup deadline and `total_ms` runs from setup
/// through cleanup.
pub fn unitrun_classify(observation: &UnitObservation, limit_ms: u64) -> UnitVerdict {
    let outcome = &observation.outcome;
    let output = unitrun_clip(
        &format!("{}\n{}", observation.stdout, observation.stderr),
        DETAIL_LIMIT,
    );
    match outcome["kind"].as_str() {
        Some("terminated") if outcome["reason"].as_str() == Some("Deadline") => {
            return UnitVerdict::unitrun_failed(
                "timeout",
                IssueKind::Timeout,
                format!("unit passed its {limit_ms} ms limit and was stopped"),
            );
        }
        Some("terminated") => {
            return UnitVerdict::unitrun_failed(
                "failed",
                IssueKind::CaseFailed,
                format!("unit was stopped early: {}", outcome["reason"]),
            );
        }
        Some("unknown") if outcome["stage"].as_str() == Some("Cleanup") => {
            return UnitVerdict::unitrun_failed(
                "cleanup-failed",
                IssueKind::CleanupFailed,
                format!("cleanup was not confirmed: {}", outcome["error"]),
            );
        }
        Some("unknown") => {
            return UnitVerdict::unitrun_failed(
                "failed",
                IssueKind::CaseFailed,
                format!("unit outcome is unknown: {outcome}"),
            );
        }
        Some("not_started")
            if outcome["error"]
                .as_str()
                .is_some_and(|error| error == UNIT_PRELAUNCH_DEADLINE_ERROR) =>
        {
            return UnitVerdict::unitrun_failed(
                "timeout",
                IssueKind::Timeout,
                format!("unit passed its {limit_ms} ms limit before the child launched"),
            );
        }
        Some("not_started") => {
            return UnitVerdict::unitrun_failed(
                "failed",
                IssueKind::CaseFailed,
                format!("unit did not start: {}", outcome["error"]),
            );
        }
        _ => {}
    }
    if !observation.group_empty {
        return UnitVerdict::unitrun_failed(
            "cleanup-failed",
            IssueKind::CleanupFailed,
            "the process group still has members after the unit".to_owned(),
        );
    }
    if observation.total_ms > limit_ms {
        return UnitVerdict::unitrun_failed(
            "timeout",
            IssueKind::Timeout,
            format!(
                "setup, run and cleanup took {} ms, over the {limit_ms} ms limit",
                observation.total_ms
            ),
        );
    }
    let code = outcome["code"].as_i64();
    if code != Some(0) {
        return UnitVerdict::unitrun_failed(
            "failed",
            IssueKind::CaseFailed,
            format!("exit {code:?}: {output}"),
        );
    }
    if observation.is_command {
        return UnitVerdict {
            status: "passed",
            kind: None,
            detail: None,
        };
    }
    match unitrun_libtest_summary(&observation.stdout) {
        None => UnitVerdict::unitrun_failed(
            "unsupported-harness",
            IssueKind::UnsupportedHarness,
            "the target printed no libtest summary, so it is not a libtest harness".to_owned(),
        ),
        Some((0, 0, ignored)) if ignored > 0 => UnitVerdict {
            status: "skipped",
            kind: None,
            detail: Some(format!("only ignored cases matched ({ignored})")),
        },
        Some((0, 0, _)) if observation.whole_target && observation.platform_gate => UnitVerdict {
            status: "skipped",
            kind: None,
            detail: Some("the target has no case on this platform".to_owned()),
        },
        Some((0, 0, _)) if observation.case_platform_gate => UnitVerdict {
            status: "skipped",
            kind: None,
            detail: Some("the selected case is not compiled on this platform".to_owned()),
        },
        Some((0, 0, _)) => UnitVerdict::unitrun_failed(
            "zero-cases",
            IssueKind::ZeroCases,
            "no case matched".to_owned(),
        ),
        Some((_, failed, _)) if failed > 0 => UnitVerdict::unitrun_failed(
            "failed",
            IssueKind::CaseFailed,
            format!("{failed} case(s) failed: {output}"),
        ),
        Some(_) => UnitVerdict {
            status: "passed",
            kind: None,
            detail: None,
        },
    }
}

fn unitrun_group_is_empty(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // `kill -0 -<pgid>`: success means the group still has a member, ESRCH means it is empty.
        let result = unsafe { libc::kill(-(pid as libc::pid_t), 0) };
        result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

fn unitrun_started_pid(attempt_dir: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(attempt_dir.join("started.json")).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    record["process"]["pid"].as_u64().map(|pid| pid as u32)
}

/// What one job produced, with the verdict and the saved output.
pub struct JobRun {
    pub verdict: UnitVerdict,
    pub stdout: String,
    pub stderr: String,
}

/// Runs one job as a recorded operation under `scope_dir`. Time starts before setup and ends after
/// the process group check.
pub fn unitrun_run_job(
    scope_dir: &Path,
    task: &str,
    job: &UnitJob,
    limits: RegressionLimits,
) -> JobRun {
    let started = Instant::now();
    let run = execute_regression_in_scope(
        scope_dir,
        task,
        job.binding.clone(),
        &job.cwd,
        &job.args,
        Some((&job.program, &job.program_sha256, &job.environment, true)),
        None,
        None,
        None,
        limits,
    );
    let run = match run {
        Ok(run) => run,
        Err(error) => {
            return JobRun {
                verdict: UnitVerdict::unitrun_failed(
                    "failed",
                    IssueKind::CaseFailed,
                    format!("operation could not be recorded: {error}"),
                ),
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    };
    let read = |name: &str| std::fs::read_to_string(run.attempt_dir.join(name)).unwrap_or_default();
    let stdout = read("stdout.out");
    let stderr = read("stderr.out");
    let group_empty = unitrun_started_pid(&run.attempt_dir).is_none_or(unitrun_group_is_empty);
    let observation = UnitObservation {
        outcome: run.outcome.clone(),
        stdout: stdout.clone(),
        stderr: stderr.clone(),
        total_ms: started.elapsed().as_millis() as u64,
        group_empty,
        is_command: job.is_command,
        whole_target: unitrun_args_cover_whole_target(job.is_command, &job.args),
        platform_gate: job.platform_gate,
        case_platform_gate: job.case_platform_gate,
    };
    JobRun {
        verdict: unitrun_classify(&observation, limits.deadline_ms),
        stdout,
        stderr,
    }
}

/// True for a libtest run that names no test filter. `--ignored` narrows the run, so it counts
/// as a filter.
fn unitrun_args_cover_whole_target(is_command: bool, args: &[String]) -> bool {
    !is_command
        && args
            .iter()
            .all(|arg| arg.starts_with("--") && arg != "--ignored")
}

/// Orders jobs by binary size descending and keeps command units last.
pub fn unitrun_order_jobs(jobs: &mut [UnitJob]) {
    jobs.sort_by_key(|job| (job.is_command, std::cmp::Reverse(job.size)));
}

fn unitrun_find_program(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_absolute() && candidate.is_file() {
        return std::fs::canonicalize(candidate).ok();
    }
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let suffixes: &[&str] = if cfg!(windows) { &[".exe", ""] } else { &[""] };
        for suffix in suffixes {
            let path = directory.join(format!("{name}{suffix}"));
            if path.is_file() {
                return std::fs::canonicalize(path).ok();
            }
        }
    }
    None
}

fn unitrun_file_sha256(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(pipeline::usage::digest_bytes(&bytes))
}

/// Trusted documentation commands of the tested commit. A command unit runs only when its text
/// equals one of them, so command text copied from an older record never runs.
fn unitrun_trusted_commands(root: &Path, head: &str) -> Vec<Vec<String>> {
    let Some(text) = unitrun_git(root, &["show", &format!("{head}:.dev/project.md")]) else {
        return Vec::new();
    };
    let mut commands = pipeline::doc_config::parse_documentation_config(&text)
        .map(|config| config.commands)
        .unwrap_or_default();
    commands.extend(
        pipeline::doc_config::parse_path_checks(&text)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|check| check.commands),
    );
    commands
}

/// A case name filter for a non-exact unit: libtest matches the filter as a substring.
fn unitrun_case_names(listing: &str, filter: Option<&str>) -> (Vec<String>, usize) {
    let mut names = Vec::new();
    let mut benchmarks = 0;
    for line in listing.lines().map(str::trim) {
        if let Some(name) = line.strip_suffix(": test") {
            if filter.is_none_or(|filter| name.contains(filter)) {
                names.push(name.to_owned());
            }
        } else if line.ends_with(": benchmark") {
            benchmarks += 1;
        }
    }
    (names, benchmarks)
}

struct ResolvedUnit<'a> {
    unit: &'a SelectionUnit,
    version: usize,
    binaries: Vec<Value>,
}

struct Prepared {
    jobs: Vec<UnitJob>,
    issues: Vec<Issue>,
    cases: BTreeMap<String, String>,
    _holds: Vec<crate::build::SlotHold>,
}

fn unitrun_fail_all(issues: &mut Vec<Issue>, wanted: &[SelectionUnit], detail: &str) {
    for unit in wanted {
        issues.push(unitrun_issue(
            IssueKind::BuildFailed,
            Some(&unit.id),
            None,
            None,
            detail.to_owned(),
        ));
    }
}

struct VersionInput {
    key: String,
    source_dir: PathBuf,
}

/// Finds the build record of every needed version and turns each selected unit into jobs.
fn unitrun_prepare(
    request: &UnitsRequest,
    wanted: &[SelectionUnit],
    commands: &[&SelectionUnit],
    wait: &AtomicU64,
) -> Prepared {
    let mut prepared = Prepared {
        jobs: Vec::new(),
        issues: Vec::new(),
        cases: BTreeMap::new(),
        _holds: Vec::new(),
    };
    let root = request.root;
    let mut environment = unitrun_base_environment(root);
    unitrun_put_env(
        &mut environment,
        crate::capacity::CAPACITY_DIR_ENV,
        request.scope_dir.join(NESTED_CAPACITY_DIR).into_os_string(),
    );
    let task = request
        .task
        .filter(|task| validate_task_component(task).is_ok())
        .unwrap_or(OPERATION_TASK_FALLBACK);
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let prompt_text = request
        .prompt
        .map(|prompt| prompt.display().to_string())
        .unwrap_or_default();
    let scope_name = request
        .scope_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let root_head = unitrun_git(root, &["rev-parse", "HEAD"]).unwrap_or_default();
    let head_commit = request
        .head
        .map(str::to_owned)
        .unwrap_or_else(|| root_head.clone());
    let binding_for = |commit: &str,
                       build_id: &str,
                       program: &Path,
                       program_sha256: &str,
                       args: &[String],
                       unit_id: &str| {
        unitrun_binding(&BindingInput {
            worktree: &canonical_root,
            prompt: &prompt_text,
            scope: &scope_name,
            run_id: request.run_id,
            task,
            commit,
            build_id,
            program,
            program_sha256,
            args,
            unit_id,
        })
    };
    if !wanted.is_empty() {
        let working_copy = request.working_copy;
        let process_env = ebuild_key_env(std::env::vars());
        let workspace_dirty = ebuild_workspace_is_dirty(root);
        let mut versions: Vec<VersionInput> = Vec::new();
        let mut labels: Vec<String> = Vec::new();
        for unit in wanted {
            let (label, commit) = unitrun_version_label(unit, &head_commit, working_copy);
            if labels.contains(&label) {
                continue;
            }
            let source = if label == "working-copy" {
                TreeSource::WorkingCopy
            } else {
                TreeSource::Commit(&commit)
            };
            let tree = match ebuild_compile_tree(root, source) {
                Ok(tree) => tree,
                Err(error) => {
                    unitrun_fail_all(
                        &mut prepared.issues,
                        wanted,
                        &format!("cannot compute the build key: {error}"),
                    );
                    return prepared;
                }
            };
            let key = ebuild_version_key(VersionKeyInput {
                label: &label,
                commit: &commit,
                workspace_head: &root_head,
                workspace_dirty,
                tree,
                target_triple: request.target_triple,
                toolchain: request.toolchain,
                profile: "test",
                env: &process_env,
            });
            let source_dir = if label == "working-copy" || (commit == root_head && !working_copy) {
                root.to_path_buf()
            } else if commit.len() >= 12 {
                request
                    .scope_dir
                    .join(format!("checkout-{}", &commit[..12]))
            } else {
                unitrun_fail_all(
                    &mut prepared.issues,
                    wanted,
                    &format!("invalid commit {commit}"),
                );
                return prepared;
            };
            labels.push(label);
            versions.push(VersionInput { key, source_dir });
        }
        let keys: Vec<String> = versions.iter().map(|version| version.key.clone()).collect();
        let slot_dirs = ebuild_slot_dirs(request.scope_dir, &canonical_root);
        let acquired = ebuild_acquire_slots(
            &slot_dirs,
            &keys,
            request.capacity,
            wait,
            &|_| {},
            |_, _, _| {
                Err(BuildFailure::Other(
                    "the build record is no longer available".to_owned(),
                ))
            },
        );
        let acquired = match acquired {
            Ok(acquired) => acquired,
            Err(failure) => {
                let detail = match failure {
                    AcquireFailure::Contention(text) => text,
                    AcquireFailure::Build(BuildFailure::ToolchainChanged) => {
                        "toolchain changed during build".to_owned()
                    }
                    AcquireFailure::Build(BuildFailure::Other(text)) => text,
                };
                unitrun_fail_all(&mut prepared.issues, wanted, &detail);
                return prepared;
            }
        };
        prepared._holds = acquired.holds;
        let mut resolved: Vec<ResolvedUnit> = Vec::new();
        for unit in wanted {
            let (label, _) = unitrun_version_label(unit, &head_commit, working_copy);
            let version = labels.iter().position(|known| *known == label).unwrap_or(0);
            let record = &acquired.records[version];
            let package = unit.package.as_deref().unwrap_or_default();
            let package_record = record["packages"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|entry| entry["name"].as_str() == Some(package));
            if unitrun_selector_targets(&unit.selector).is_none() {
                prepared.issues.push(unitrun_issue(
                    IssueKind::UnsupportedHarness,
                    Some(&unit.id),
                    None,
                    None,
                    format!(
                        "target selector `{}` is not a libtest target",
                        unit.selector
                    ),
                ));
                continue;
            }
            if let Some(entry) = package_record.filter(|entry| entry["status"] != "ok") {
                prepared.issues.push(unitrun_issue(
                    IssueKind::BuildFailed,
                    Some(&unit.id),
                    entry["manifest_dir"].as_str().map(str::to_owned),
                    None,
                    format!(
                        "package {package} did not build: {}",
                        entry["detail"].as_str().unwrap_or_default()
                    ),
                ));
                continue;
            }
            let binaries = unitrun_binaries_for(record, package, &unit.selector);
            if binaries.is_empty() {
                let (kind, detail) = if package_record.is_none() && record["complete"] != true {
                    (
                        IssueKind::BuildFailed,
                        format!(
                            "no build output for package {package}: {}",
                            record["detail"]
                                .as_str()
                                .unwrap_or("workspace build failed")
                        ),
                    )
                } else {
                    (
                        IssueKind::ListFailed,
                        format!(
                            "no test binary for package {package} selector {}",
                            unit.selector
                        ),
                    )
                };
                prepared
                    .issues
                    .push(unitrun_issue(kind, Some(&unit.id), None, None, detail));
                continue;
            }
            resolved.push(ResolvedUnit {
                unit,
                version,
                binaries,
            });
        }
        let make_environment =
            |record: &Value, version: usize, binary: &Value| -> (PathBuf, EnvironmentPairs) {
                let package = binary["package"].as_str().unwrap_or_default();
                let directory = unitrun_package_dir(record, &versions[version].source_dir, package);
                let mut environment = environment.clone();
                unitrun_put_env(
                    &mut environment,
                    "CARGO_MANIFEST_DIR",
                    directory.as_os_str().to_owned(),
                );
                unitrun_put_env(&mut environment, "CARGO_PKG_NAME", package.into());
                for other in record["binaries"].as_array().into_iter().flatten() {
                    if other["test"] == false
                        && other["kind"] == "bin"
                        && other["package"].as_str() == Some(package)
                    {
                        if let (Some(target), Some(path)) =
                            (other["target"].as_str(), other["path"].as_str())
                        {
                            unitrun_put_env(
                                &mut environment,
                                &format!("CARGO_BIN_EXE_{target}"),
                                path.into(),
                            );
                        }
                    }
                }
                (directory, environment)
            };
        let budget = match RegressionBudget::engine_budget_jobs(request.capacity) {
            Ok(budget) => budget,
            Err(error) => {
                for item in &resolved {
                    prepared.issues.push(unitrun_issue(
                        IssueKind::ListFailed,
                        Some(&item.unit.id),
                        None,
                        None,
                        format!("capacity budget unavailable: {error}"),
                    ));
                }
                return prepared;
            }
        };
        // Case enumeration for units that do not name one exact case.
        let mut listing_jobs: Vec<(usize, usize, usize)> = Vec::new();
        let mut listing_specs: Vec<JobSpec> = Vec::new();
        let mut listing_envs: Vec<EnvironmentPairs> = Vec::new();
        for (unit_index, item) in resolved.iter().enumerate() {
            if item.unit.exact() && item.unit.filter.is_some() {
                continue;
            }
            for (binary_index, binary) in item.binaries.iter().enumerate() {
                let (directory, listing_env) =
                    make_environment(&acquired.records[item.version], item.version, binary);
                let mut args = vec![
                    "--list".to_owned(),
                    "--format".to_owned(),
                    "terse".to_owned(),
                ];
                if item.unit.ignored() {
                    args.push("--ignored".to_owned());
                }
                listing_specs.push((
                    PathBuf::from(binary["path"].as_str().unwrap_or_default()),
                    directory,
                    args,
                ));
                listing_envs.push(listing_env);
                listing_jobs.push((unit_index, binary_index, listing_specs.len() - 1));
            }
        }
        let scratch_admission = AtomicU64::new(0);
        let listed: Vec<Option<(crate::build::JobTrace, ProcessResult)>> =
            ebuild_schedule_jobs(&budget, &listing_specs, &scratch_admission, |index| {
                let (program, cwd, args) = &listing_specs[index];
                ebuild_run_process(
                    program,
                    args,
                    cwd,
                    &listing_envs[index],
                    Duration::from_millis(request.limits.deadline_ms),
                )
            });
        wait.fetch_add(
            budget.engine_budget_job_wait_ms(),
            std::sync::atomic::Ordering::Relaxed,
        );
        drop(budget);
        let mut names_of: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
        for (unit_index, binary_index, spec_index) in &listing_jobs {
            let item = &resolved[*unit_index];
            let path = item.binaries[*binary_index]["path"]
                .as_str()
                .map(str::to_owned);
            let listing = &listed[*spec_index];
            if let Some((_, result)) = listing.as_ref().filter(|_| item.unit.ignored()) {
                let (program, _, args) = &listing_specs[*spec_index];
                testrun_keep_process(StageProcess {
                    kind: "list-ignored",
                    command: format!("{} {}", program.display(), args.join(" ")),
                    exit_code: result.code,
                    stdout: result.stdout.clone().into_bytes(),
                    stderr: result.stderr.clone().into_bytes(),
                });
            }
            let Some((_, result)) = listing else {
                prepared.issues.push(unitrun_issue(
                    IssueKind::ListFailed,
                    Some(&item.unit.id),
                    path,
                    None,
                    "listing did not finish".to_owned(),
                ));
                continue;
            };
            if result.timed_out || result.code != Some(0) {
                prepared.issues.push(unitrun_issue(
                    if result.timed_out {
                        IssueKind::Timeout
                    } else {
                        IssueKind::ListFailed
                    },
                    Some(&item.unit.id),
                    path,
                    None,
                    format!(
                        "listing exited with {:?}: {}",
                        result.code,
                        unitrun_clip(&result.stderr, 400)
                    ),
                ));
                continue;
            }
            let (names, benchmarks) =
                unitrun_case_names(&result.stdout, item.unit.filter.as_deref());
            if benchmarks > 0 {
                prepared.issues.push(unitrun_issue(
                    IssueKind::UnsupportedHarness,
                    Some(&item.unit.id),
                    path.clone(),
                    None,
                    format!("the target lists {benchmarks} benchmark(s), which this engine does not run"),
                ));
            }
            if names.is_empty() && benchmarks > 0 {
                continue;
            }
            names_of.insert((*unit_index, *binary_index), names);
        }
        for (unit_index, item) in resolved.iter().enumerate() {
            // A case is one exact name. A binary whose listing names no case runs once with the
            // unit's own filter, so its own output shows zero cases or a foreign harness.
            let mut cases: Vec<(usize, Option<String>)> = Vec::new();
            for (binary_index, _) in item.binaries.iter().enumerate() {
                if item.unit.exact() && item.unit.filter.is_some() {
                    cases.push((binary_index, item.unit.filter.clone()));
                } else if let Some(names) = names_of.get(&(unit_index, binary_index)) {
                    if names.is_empty() {
                        cases.push((binary_index, None));
                    } else {
                        cases.extend(names.iter().map(|name| (binary_index, Some(name.clone()))));
                    }
                }
            }
            let single = cases.len() == 1;
            for (position, (binary_index, name)) in cases.iter().enumerate() {
                let binary = &item.binaries[*binary_index];
                let record = &acquired.records[item.version];
                let unit_id = if single {
                    item.unit.id.clone()
                } else {
                    format!("{}-{position}", item.unit.id)
                };
                let mut args: Vec<String> = match name {
                    Some(name) => vec![name.clone(), "--exact".to_owned()],
                    None => item.unit.filter.iter().cloned().collect(),
                };
                for flag in &item.unit.harness {
                    if KEPT_HARNESS_FLAGS.contains(&flag.as_str()) && !args.contains(flag) {
                        args.push(flag.clone());
                    }
                }
                args.push("--test-threads=1".to_owned());
                let program = PathBuf::from(binary["path"].as_str().unwrap_or_default());
                let program_sha256 = binary["sha256"].as_str().unwrap_or_default().to_owned();
                let build_id = record["build_id"].as_str().unwrap_or_default().to_owned();
                let (_, commit) = unitrun_version_label(item.unit, &head_commit, working_copy);
                let (directory, job_env) = make_environment(record, item.version, binary);
                // Only a job without a filter can run a whole target.
                let platform_gate = name.is_none()
                    && item.unit.filter.is_none()
                    && unitrun_binary_platform_gate(
                        record,
                        &versions[item.version].source_dir,
                        binary,
                    );
                // A job that names one case, by an exact name or by the unit's filter, is gated
                // when that case is a function under a platform `cfg`.
                let case_platform_gate = name
                    .as_deref()
                    .or(item.unit.filter.as_deref())
                    .is_some_and(|case| {
                        unitrun_binary_source(record, &versions[item.version].source_dir, binary)
                            .is_some_and(|text| unitrun_source_gates_case(&text, case))
                    });
                let binding = binding_for(
                    &commit,
                    &build_id,
                    &program,
                    &program_sha256,
                    &args,
                    &unit_id,
                );
                if let Some(name) = name {
                    prepared.cases.insert(unit_id.clone(), name.clone());
                }
                prepared.jobs.push(UnitJob {
                    unit_id,
                    is_command: false,
                    symbol: name.clone().or_else(|| item.unit.filter.clone()),
                    program,
                    program_sha256,
                    cwd: directory,
                    args,
                    environment: job_env,
                    size: binary["size"].as_u64().unwrap_or(0),
                    build_id: Some(build_id),
                    binding,
                    platform_gate,
                    case_platform_gate,
                });
            }
        }
    }
    if !commands.is_empty() {
        let trusted = unitrun_trusted_commands(root, &head_commit);
        let mut command_environment = environment.clone();
        if let Some(base) = request.base {
            unitrun_put_env(&mut command_environment, "GAL_TEST_RUN_BASE", base.into());
        }
        unitrun_put_env(
            &mut command_environment,
            "GAL_TEST_RUN_HEAD",
            head_commit.clone().into(),
        );
        for unit in commands {
            let argv = trusted.iter().find(|argv| argv.join(" ") == unit.command);
            let Some(argv) = argv else {
                prepared.issues.push(unitrun_issue(
                    IssueKind::ScopeGap,
                    Some(&unit.id),
                    None,
                    None,
                    format!(
                        "command `{}` is not a trusted documentation command, so it is not run",
                        unit.command
                    ),
                ));
                continue;
            };
            let Some(program) = argv.first().and_then(|name| unitrun_find_program(name)) else {
                prepared.issues.push(unitrun_issue(
                    IssueKind::CaseFailed,
                    Some(&unit.id),
                    None,
                    None,
                    format!("executable for `{}` was not found", unit.command),
                ));
                continue;
            };
            let program_sha256 = unitrun_file_sha256(&program).unwrap_or_default();
            let args: Vec<String> = argv.iter().skip(1).cloned().collect();
            let binding = binding_for(
                &head_commit,
                "command",
                &program,
                &program_sha256,
                &args,
                &unit.id,
            );
            prepared.jobs.push(UnitJob {
                unit_id: unit.id.clone(),
                is_command: true,
                symbol: None,
                program,
                program_sha256,
                cwd: root.to_path_buf(),
                args,
                environment: command_environment.clone(),
                size: 0,
                build_id: None,
                binding,
                platform_gate: false,
                case_platform_gate: false,
            });
        }
    }
    prepared
}

/// Computes the evidence of every prepared job and queries the shared evidence index for it. A
/// unit that hits is cited and needs no process.
fn unitrun_reuse(
    request: &UnitsRequest,
    jobs: &[UnitJob],
    cases: &BTreeMap<String, String>,
) -> ReuseReport {
    let mut report = ReuseReport::default();
    let Some((toolchain, target_triple)) = request.evidence_platform else {
        return report;
    };
    if jobs.is_empty() {
        return report;
    }
    let pending: Vec<UnitResult> = jobs
        .iter()
        .map(|job| UnitResult {
            unit_id: job.unit_id.clone(),
            admission_seq: 0,
            start: String::new(),
            end: String::new(),
            status: "pending".to_owned(),
            elapsed_ms: 0,
            build_id: job.build_id.clone(),
            stdout: String::new(),
            stderr: String::new(),
        })
        .collect();
    report.evidence = crate::evidence::evidence_for_units(&crate::evidence::EvidenceRequest {
        root: request.root,
        head: request.head,
        working_copy: request.working_copy,
        selection: request.selection,
        results: &pending,
        cases,
        version_records: request.version_records,
        toolchain,
        target_triple,
        environment: crate::evidence::evidence_environment(std::env::vars()),
    });
    let Some(dir) = crate::evidence_index::index_dir(request.root) else {
        return report;
    };
    let tree = crate::evidence_index::TreeLookup::tree_lookup_at(request.root);
    for job in jobs {
        let Some(current) = report.evidence.get(&job.unit_id) else {
            continue;
        };
        let lookup = |kind: &str, path: &str| tree.resolve_input_oid(current, kind, path);
        let wanted = crate::evidence_index::PASSED;
        match crate::evidence_index::index_query(&dir, current, &lookup, wanted) {
            crate::evidence_index::UnitQuery::Hit(citation) => {
                report.citations.insert(job.unit_id.clone(), citation);
            }
            crate::evidence_index::UnitQuery::Miss(reason) => {
                report.misses.insert(job.unit_id.clone(), reason.to_owned());
            }
        }
    }
    report
}

/// Runs the selected units: cases from the shared build and the opaque command units.
/// The `TEST_RUN_UNIT_FAIL: <unit_id> <kind>` line of a unit that did not pass. It is printed when
/// the unit ends, because the run record is written only after the last unit.
pub fn unitrun_fail_line(unit_id: &str, verdict: &UnitVerdict) -> Option<String> {
    if matches!(verdict.status, "passed" | "skipped") {
        return None;
    }
    let kind = verdict.kind.map_or(verdict.status, IssueKind::as_str);
    Some(format!("TEST_RUN_UNIT_FAIL: {unit_id} {kind}"))
}

pub fn unitrun_run_stage(request: &UnitsRequest, emit: &(dyn Fn(&str) + Sync)) -> UnitsOutcome {
    let wanted: Vec<SelectionUnit> = request
        .selection
        .iter()
        .filter(|unit| matches!(unit.kind, UnitKind::Test | UnitKind::Baseline))
        .flat_map(unitrun_expand_selection)
        .collect();
    let commands: Vec<&SelectionUnit> = request
        .selection
        .iter()
        .filter(|unit| unit.kind == UnitKind::Command)
        .collect();
    if wanted.is_empty() && commands.is_empty() {
        return UnitsOutcome::default();
    }
    let task = request
        .task
        .filter(|task| validate_task_component(task).is_ok())
        .unwrap_or(OPERATION_TASK_FALLBACK);
    let (stage, (units, issues, cases, reuse)) =
        run_stage("units", request.heartbeat, emit, |wait| {
            let mut prepared = unitrun_prepare(request, &wanted, &commands, wait);
            let mut issues = std::mem::take(&mut prepared.issues);
            let cases = std::mem::take(&mut prepared.cases);
            let mut units: Vec<UnitResult> = Vec::new();
            prepared.jobs.retain(|job| {
                let safe = unitrun_id_is_safe(&job.unit_id);
                if !safe {
                    issues.push(unitrun_issue(
                        IssueKind::ScopeGap,
                        Some(&job.unit_id),
                        None,
                        None,
                        "unit id is not a safe path component".to_owned(),
                    ));
                }
                safe
            });
            unitrun_order_jobs(&mut prepared.jobs);
            let reuse = unitrun_reuse(request, &prepared.jobs, &cases);
            // A unit that hits launches nothing. Its result is the original pass.
            let mut cited_seq = request.admission_start;
            for job in &prepared.jobs {
                let Some(citation) = reuse.citations.get(&job.unit_id) else {
                    continue;
                };
                let (stdout, stderr) = crate::evidence_index::index_original_output(citation);
                let now = crate::run::utc_rfc3339(std::time::SystemTime::now());
                units.push(UnitResult {
                    unit_id: job.unit_id.clone(),
                    admission_seq: cited_seq,
                    start: now.clone(),
                    end: now,
                    status: "passed".to_owned(),
                    elapsed_ms: 0,
                    build_id: job.build_id.clone(),
                    stdout,
                    stderr,
                });
                cited_seq += 1;
            }
            prepared
                .jobs
                .retain(|job| !reuse.citations.contains_key(&job.unit_id));
            if let Some(progress) = request.progress {
                progress.test_run_progress_total(units.len() + prepared.jobs.len());
                progress.test_run_progress_done(units.len(), 0);
            }
            if prepared.jobs.is_empty() {
                return (units, issues, cases, reuse);
            }
            let budget = match RegressionBudget::engine_budget_jobs(request.capacity) {
                Ok(budget) => budget,
                Err(error) => {
                    for job in &prepared.jobs {
                        issues.push(unitrun_issue(
                            IssueKind::CaseFailed,
                            Some(&job.unit_id),
                            None,
                            None,
                            format!("capacity budget unavailable: {error}"),
                        ));
                    }
                    return (units, issues, cases, reuse);
                }
            };
            let specs: Vec<JobSpec> = prepared
                .jobs
                .iter()
                .map(|job| (job.program.clone(), job.cwd.clone(), job.args.clone()))
                .collect();
            let admission = AtomicU64::new(cited_seq);
            let ran = ebuild_schedule_jobs(&budget, &specs, &admission, |index| {
                let run = unitrun_run_job(
                    request.scope_dir,
                    task,
                    &prepared.jobs[index],
                    request.limits,
                );
                if let Some(progress) = request.progress {
                    progress.test_run_progress_done(1, budget.engine_budget_job_wait_ms());
                }
                if let Some(line) = unitrun_fail_line(&prepared.jobs[index].unit_id, &run.verdict) {
                    emit(&line);
                }
                run
            });
            wait.fetch_add(
                budget.engine_budget_job_wait_ms(),
                std::sync::atomic::Ordering::Relaxed,
            );
            drop(budget);
            let mut verdict_issues = Vec::new();
            for (index, entry) in ran.into_iter().enumerate() {
                let job = &prepared.jobs[index];
                let Some((trace, run)) = entry else {
                    verdict_issues.push(unitrun_issue(
                        IssueKind::CaseFailed,
                        Some(&job.unit_id),
                        None,
                        job.symbol.clone(),
                        "unit did not finish".to_owned(),
                    ));
                    continue;
                };
                if let (Some(kind), Some(detail)) = (run.verdict.kind, run.verdict.detail.clone()) {
                    verdict_issues.push(unitrun_issue(
                        kind,
                        Some(&job.unit_id),
                        Some(job.program.display().to_string()),
                        job.symbol.clone(),
                        detail,
                    ));
                }
                units.push(UnitResult {
                    unit_id: job.unit_id.clone(),
                    admission_seq: trace.admission_seq,
                    start: trace.start,
                    end: trace.end,
                    status: run.verdict.status.to_owned(),
                    elapsed_ms: trace.elapsed_ms,
                    build_id: job.build_id.clone(),
                    stdout: run.stdout,
                    stderr: run.stderr,
                });
            }
            units.sort_by_key(|unit| unit.admission_seq);
            let unchanged = request.toolchain.is_empty()
                || read_toolchain_identity(request.root)
                    .is_ok_and(|identity| identity.digest == request.toolchain);
            if unchanged {
                issues.extend(verdict_issues);
            } else {
                let detail = "toolchain changed during execution";
                unitrun_fail_all(&mut issues, &wanted, detail);
                let invalidated: Vec<SelectionUnit> =
                    commands.iter().map(|unit| (*unit).clone()).collect();
                unitrun_fail_all(&mut issues, &invalidated, detail);
                for unit in &mut units {
                    unit.status = "invalidated".to_owned();
                }
            }
            (units, issues, cases, reuse)
        });
    UnitsOutcome {
        stage: Some(stage),
        units,
        issues,
        cases,
        evidence: reuse.evidence,
        citations: reuse.citations,
        misses: reuse.misses,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    const SLEEP_ENV: &str = "GAL_UNIT_HELPER_SLEEP_MS";

    /// Runs as a case of the test binary. It sleeps only when a test below asks for it.
    #[test]
    fn unit_helper_sleep_when_asked() {
        if let Some(ms) = std::env::var(SLEEP_ENV)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    fn unit_deadline_job(scope: &Path, is_command: bool, sleep_ms: u64) -> UnitJob {
        let program = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let program_sha256 = unitrun_file_sha256(&program).unwrap();
        let args = vec![
            "units::tests::unit_helper_sleep_when_asked".to_owned(),
            "--exact".to_owned(),
            "--test-threads=1".to_owned(),
            "--nocapture".to_owned(),
        ];
        let mut environment: EnvironmentPairs = std::env::vars_os().collect();
        unitrun_put_env(&mut environment, SLEEP_ENV, sleep_ms.to_string().into());
        let unit_id = if is_command { "command-1" } else { "case-1" };
        let binding = unitrun_binding(&BindingInput {
            worktree: scope,
            prompt: "",
            scope: "unit-scope",
            run_id: "unit-run",
            task: "unit-task",
            commit: "0000000000000000000000000000000000000000",
            build_id: "build-1",
            program: &program,
            program_sha256: &program_sha256,
            args: &args,
            unit_id,
        });
        UnitJob {
            unit_id: unit_id.to_owned(),
            is_command,
            symbol: None,
            program,
            program_sha256,
            cwd: scope.to_path_buf(),
            args,
            environment,
            size: 0,
            build_id: None,
            binding,
            platform_gate: false,
            case_platform_gate: false,
        }
    }

    fn unit_deadline_limits() -> RegressionLimits {
        RegressionLimits {
            stop_ms: 500,
            deadline_ms: 3_000,
        }
    }

    fn unit_deadline_observation(
        outcome: Value,
        total_ms: u64,
        group_empty: bool,
    ) -> UnitObservation {
        UnitObservation {
            outcome,
            stdout: "running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n"
                .to_owned(),
            stderr: String::new(),
            total_ms,
            group_empty,
            is_command: false,
            whole_target: false,
            platform_gate: false,
            case_platform_gate: false,
        }
    }

    #[test]
    fn unit_deadline_case_over_the_limit_is_a_timeout() {
        let dir = TempDir::new().unwrap();
        let job = unit_deadline_job(dir.path(), false, 20_000);
        let run = unitrun_run_job(dir.path(), "unit-task", &job, unit_deadline_limits());
        assert_eq!(
            run.verdict.kind,
            Some(IssueKind::Timeout),
            "{:?}",
            run.verdict.detail
        );
        assert_eq!(run.verdict.status, "timeout");
        let operations = dir.path().join("unit-task").join("operations");
        assert!(
            operations.is_dir(),
            "the operation record sits under the passed scope root"
        );
    }

    #[test]
    fn unit_deadline_command_over_the_limit_is_a_timeout() {
        let dir = TempDir::new().unwrap();
        let job = unit_deadline_job(dir.path(), true, 20_000);
        let run = unitrun_run_job(dir.path(), "unit-task", &job, unit_deadline_limits());
        assert_eq!(
            run.verdict.kind,
            Some(IssueKind::Timeout),
            "{:?}",
            run.verdict.detail
        );
    }

    #[test]
    fn unit_deadline_fast_case_inside_the_limit_passes() {
        let dir = TempDir::new().unwrap();
        let job = unit_deadline_job(dir.path(), false, 0);
        let roomy = RegressionLimits {
            stop_ms: 60_000,
            deadline_ms: 65_000,
        };
        let run = unitrun_run_job(dir.path(), "unit-task", &job, roomy);
        assert_eq!(
            run.verdict.kind, None,
            "{:?} {}",
            run.verdict.detail, run.stdout
        );
        assert_eq!(run.verdict.status, "passed");
    }

    #[test]
    fn unit_deadline_setup_and_cleanup_over_the_limit_is_a_timeout() {
        let exited = json!({"kind": "exited", "code": 0});
        let verdict = unitrun_classify(
            &unit_deadline_observation(exited.clone(), 300_001, true),
            300_000,
        );
        assert_eq!(verdict.kind, Some(IssueKind::Timeout));
        let verdict = unitrun_classify(&unit_deadline_observation(exited, 300_000, true), 300_000);
        assert_eq!(verdict.kind, None);
    }

    #[test]
    fn unit_deadline_unconfirmed_cleanup_is_cleanup_failed() {
        let unconfirmed =
            json!({"kind": "unknown", "stage": "Cleanup", "error": "group not empty"});
        let verdict = unitrun_classify(&unit_deadline_observation(unconfirmed, 10, true), 300_000);
        assert_eq!(verdict.kind, Some(IssueKind::CleanupFailed));
        let exited = json!({"kind": "exited", "code": 0});
        let verdict = unitrun_classify(&unit_deadline_observation(exited, 10, false), 300_000);
        assert_eq!(verdict.kind, Some(IssueKind::CleanupFailed));
    }

    #[test]
    fn unit_deadline_terminated_at_the_deadline_is_a_timeout() {
        let terminated = json!({"kind": "terminated", "reason": "Deadline"});
        let verdict = unitrun_classify(&unit_deadline_observation(terminated, 10, true), 300_000);
        assert_eq!(verdict.kind, Some(IssueKind::Timeout));
    }

    #[test]
    fn unit_deadline_expired_before_launch_is_a_timeout() {
        let expired = json!({"kind": "not_started", "stage": "pre_provider", "error": UNIT_PRELAUNCH_DEADLINE_ERROR});
        let verdict = unitrun_classify(&unit_deadline_observation(expired, 10, true), 300_000);
        assert_eq!(
            (verdict.status, verdict.kind),
            ("timeout", Some(IssueKind::Timeout))
        );
        let refused = json!({"kind": "not_started", "stage": "spawn", "error": "no such file"});
        let verdict = unitrun_classify(&unit_deadline_observation(refused, 10, true), 300_000);
        assert_eq!(verdict.kind, Some(IssueKind::CaseFailed));
    }

    #[test]
    fn unit_ignored_only_match_is_skipped_and_raises_no_zero_cases_issue() {
        let exited = json!({"kind": "exited", "code": 0});
        let mut observation = unit_deadline_observation(exited, 10, true);
        observation.stdout = "test result: ok. 0 passed; 0 failed; 2 ignored; 0 measured\n".into();
        let verdict = unitrun_classify(&observation, 300_000);
        assert_eq!(verdict.status, "skipped");
        assert_eq!(verdict.kind, None);
        assert!(verdict
            .detail
            .unwrap()
            .contains("only ignored cases matched"));
        observation.stdout = "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured\n".into();
        let verdict = unitrun_classify(&observation, 300_000);
        assert_eq!((verdict.status, verdict.kind), ("passed", None));
    }

    #[test]
    fn unit_classify_separates_failure_zero_cases_and_foreign_harness() {
        let exited = json!({"kind": "exited", "code": 0});
        let mut observation = unit_deadline_observation(exited.clone(), 10, true);
        observation.stdout = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured\n".into();
        assert_eq!(
            unitrun_classify(&observation, 300_000).kind,
            Some(IssueKind::ZeroCases)
        );
        observation.stdout = "custom harness output\n".into();
        assert_eq!(
            unitrun_classify(&observation, 300_000).kind,
            Some(IssueKind::UnsupportedHarness)
        );
        let failed = json!({"kind": "exited", "code": 101});
        let observation = unit_deadline_observation(failed, 10, true);
        assert_eq!(
            unitrun_classify(&observation, 300_000).kind,
            Some(IssueKind::CaseFailed)
        );
        let mut command = unit_deadline_observation(exited, 10, true);
        command.is_command = true;
        command.stdout = "ok\n".into();
        assert_eq!(unitrun_classify(&command, 300_000).kind, None);
    }

    fn unit_zero_cases_observation(args: &[&str], summary: &str) -> UnitObservation {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let exited = json!({"kind": "exited", "code": 0});
        let mut observation = unit_deadline_observation(exited, 10, true);
        observation.stdout = format!("test result: ok. {summary}; 0 measured\n");
        observation.whole_target = unitrun_args_cover_whole_target(false, &args);
        observation.platform_gate = true;
        observation
    }

    #[test]
    fn unit_zero_cases_whole_target_without_a_platform_gate_stays_zero_cases() {
        let mut observation =
            unit_zero_cases_observation(&["--test-threads=1"], "0 passed; 0 failed; 0 ignored");
        observation.platform_gate = false;
        let verdict = unitrun_classify(&observation, 300_000);
        assert_eq!(
            (verdict.status, verdict.kind),
            ("zero-cases", Some(IssueKind::ZeroCases))
        );
    }

    #[test]
    fn unit_zero_cases_only_a_platform_cfg_attribute_is_a_gate() {
        for gated in [
            "#[cfg(windows)]\nmod cases {}\n",
            "#![cfg(unix)]\n",
            "#[cfg(not(target_os = \"windows\"))]\nmod cases {}\n",
            "#[cfg(target_family = \"unix\")]\nmod cases {}\n",
            "#[cfg(all(\n    test,\n    any(unix, feature = \"x\")\n))]\nmod cases {}\n",
        ] {
            assert!(unitrun_source_has_platform_gate(gated), "{gated}");
        }
        for plain in [
            "",
            "#[cfg(test)]\nmod cases {}\n",
            "#[cfg(feature = \"unix\")]\nmod cases {}\n",
            "// #[cfg(unix)]\n/* #[cfg(windows)] */\n",
            "const TEXT: &str = \"#[cfg(unix)]\";\n",
            "const HOST: bool = cfg!(windows);\n",
        ] {
            assert!(!unitrun_source_has_platform_gate(plain), "{plain}");
        }
    }

    #[test]
    fn unit_zero_cases_gate_is_read_from_the_version_checkout() {
        let built = TempDir::new().unwrap();
        let version = TempDir::new().unwrap();
        for (root, text) in [(&built, "#[cfg(test)]\n"), (&version, "#![cfg(unix)]\n")] {
            std::fs::create_dir_all(root.path().join("tests")).unwrap();
            std::fs::write(root.path().join("tests/parity.rs"), text).unwrap();
        }
        let record = json!({"source_dir": built.path()});
        let binary = json!({"src_path": built.path().join("tests/parity.rs")});
        assert!(unitrun_binary_platform_gate(
            &record,
            version.path(),
            &binary
        ));
        assert!(!unitrun_binary_platform_gate(
            &record,
            built.path(),
            &binary
        ));
        assert!(!unitrun_binary_platform_gate(
            &record,
            built.path(),
            &json!({})
        ));
    }

    #[test]
    fn unit_zero_cases_whole_target_without_a_case_is_skipped() {
        for args in [
            &["--test-threads=1"][..],
            &["--nocapture", "--test-threads=1"][..],
            &["--include-ignored", "--test-threads=1"][..],
        ] {
            let observation = unit_zero_cases_observation(args, "0 passed; 0 failed; 0 ignored");
            let verdict = unitrun_classify(&observation, 300_000);
            assert_eq!(
                (verdict.status, verdict.kind),
                ("skipped", None),
                "{args:?}"
            );
            assert!(verdict.detail.unwrap().contains("no case on this platform"));
        }
    }

    #[test]
    fn unit_zero_cases_case_gate_reads_the_attributes_of_that_function() {
        let source = "use std::fs;\n\n#[test]\nfn plain() {}\n\n#[cfg(unix)]\n#[test]\nfn unix_only() {\n    let _ = 1;\n}\n\n#[test]\nfn after_gate() {}\n\n#[cfg(windows)]\nmod windows_cases {\n    #[test]\n    fn first_in_module() {}\n}\n\n// #[cfg(unix)]\n#[test]\nfn commented_gate() {}\n";
        for case in ["unix_only", "tests::unix_only", "first_in_module"] {
            assert!(unitrun_source_gates_case(source, case), "{case}");
        }
        for case in [
            "plain",
            "after_gate",
            "commented_gate",
            "missing",
            "",
            "unix_.*",
        ] {
            assert!(!unitrun_source_gates_case(source, case), "{case}");
        }
    }

    #[test]
    fn unit_zero_cases_gated_case_is_skipped_and_an_ungated_case_is_not() {
        for args in [
            &["unix_only", "--exact", "--test-threads=1"][..],
            &["unix_only", "--test-threads=1"][..],
        ] {
            let mut observation =
                unit_zero_cases_observation(args, "0 passed; 0 failed; 0 ignored");
            observation.case_platform_gate = true;
            let verdict = unitrun_classify(&observation, 300_000);
            assert_eq!(
                (verdict.status, verdict.kind),
                ("skipped", None),
                "{args:?}"
            );
            assert!(verdict
                .detail
                .unwrap()
                .contains("not compiled on this platform"));
            observation.case_platform_gate = false;
            let verdict = unitrun_classify(&observation, 300_000);
            assert_eq!(
                (verdict.status, verdict.kind),
                ("zero-cases", Some(IssueKind::ZeroCases)),
                "{args:?}"
            );
        }
        // A gated case that does run keeps its real result.
        let mut observation = unit_zero_cases_observation(
            &["unix_only", "--exact", "--test-threads=1"],
            "1 passed; 0 failed; 0 ignored",
        );
        observation.case_platform_gate = true;
        assert_eq!(unitrun_classify(&observation, 300_000).status, "passed");
    }

    #[test]
    fn unit_zero_cases_filtered_unit_without_a_match_stays_zero_cases() {
        for args in [
            &["missing::", "--test-threads=1"][..],
            &["missing::case", "--exact", "--test-threads=1"][..],
            &["--ignored", "--test-threads=1"][..],
        ] {
            let observation = unit_zero_cases_observation(args, "0 passed; 0 failed; 0 ignored");
            let verdict = unitrun_classify(&observation, 300_000);
            assert_eq!(
                (verdict.status, verdict.kind),
                ("zero-cases", Some(IssueKind::ZeroCases)),
                "{args:?}"
            );
        }
    }

    #[test]
    fn unit_zero_cases_command_and_foreign_output_are_not_skipped() {
        assert!(!unitrun_args_cover_whole_target(true, &[]));
        let mut observation =
            unit_zero_cases_observation(&["--test-threads=1"], "0 passed; 0 failed; 0 ignored");
        observation.stdout = "custom harness output\n".into();
        assert_eq!(
            unitrun_classify(&observation, 300_000).kind,
            Some(IssueKind::UnsupportedHarness)
        );
        let ran =
            unit_zero_cases_observation(&["--test-threads=1"], "1 passed; 0 failed; 0 ignored");
        assert_eq!(unitrun_classify(&ran, 300_000).status, "passed");
    }

    fn unit_order_job(id: &str, is_command: bool, size: u64) -> UnitJob {
        let mut job = unit_deadline_job(Path::new("."), is_command, 0);
        job.unit_id = id.to_owned();
        job.size = size;
        job
    }

    #[test]
    fn unit_order_puts_large_binaries_first_and_commands_last() {
        let mut jobs = vec![
            unit_order_job("small", false, 10),
            unit_order_job("command", true, 0),
            unit_order_job("large", false, 900),
            unit_order_job("middle", false, 50),
        ];
        unitrun_order_jobs(&mut jobs);
        let order: Vec<&str> = jobs.iter().map(|job| job.unit_id.as_str()).collect();
        assert_eq!(order, ["large", "middle", "small", "command"]);
    }

    #[test]
    fn unit_binding_includes_the_build_id_and_unit_id() {
        let dir = TempDir::new().unwrap();
        let first = unit_deadline_job(dir.path(), false, 0);
        let program = first.program.clone();
        let make = |build_id: &str, unit_id: &str| {
            unitrun_binding(&BindingInput {
                worktree: dir.path(),
                prompt: "",
                scope: "s",
                run_id: "r",
                task: "t",
                commit: "c",
                build_id,
                program: &program,
                program_sha256: &first.program_sha256,
                args: &first.args,
                unit_id,
            })
        };
        let keys: Vec<String> = [("b1", "u1"), ("b2", "u1"), ("b1", "u2")]
            .iter()
            .map(|(build, unit)| {
                crate::operation_record::operation_key(&make(build, unit)).unwrap()
            })
            .collect();
        assert_ne!(keys[0], keys[1]);
        assert_ne!(keys[0], keys[2]);
    }

    #[test]
    fn unit_listing_splits_cases_and_flags_benchmarks_and_foreign_output() {
        let listing = "a::tests::one: test\na::tests::two: test\nb::bench_one: benchmark\n\n2 tests, 1 benchmarks\n";
        let (names, benchmarks) = unitrun_case_names(listing, Some("a::"));
        assert_eq!(names, ["a::tests::one", "a::tests::two"]);
        assert_eq!(benchmarks, 1);
        let (names, benchmarks) = unitrun_case_names("custom\n", None);
        assert!(names.is_empty() && benchmarks == 0);
    }

    #[test]
    fn unit_toolchain_change_gives_every_command_unit_an_issue() {
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        std::fs::create_dir_all(root.join(".dev")).unwrap();
        std::fs::write(
            root.join(".dev/project.md"),
            "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"git --version\",\"git --exec-path\"]}}\n```\n",
        )
        .unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"][..],
            &["commit", "-q", "-m", "base"][..],
        ] {
            let status = Command::new("git")
                .current_dir(root)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let selection: Vec<SelectionUnit> = ["git --version", "git --exec-path"]
            .iter()
            .enumerate()
            .map(|(index, command)| SelectionUnit {
                id: format!("unit-{:03}", index + 1),
                kind: UnitKind::Command,
                package: None,
                selector: String::new(),
                filter: None,
                harness: Vec::new(),
                command: (*command).to_owned(),
                bound_commit: None,
                reason: "documentation".to_owned(),
            })
            .collect();
        let scope = TempDir::new().unwrap();
        let outcome = unitrun_run_stage(
            &UnitsRequest {
                root,
                scope_dir: scope.path(),
                capacity: &crate::capacity::CapacityScope::machine_capacity_worktree(
                    scope.path(),
                    "test",
                ),
                progress: None,
                run_id: "toolchain-run",
                task: None,
                prompt: None,
                head: None,
                base: None,
                selection: &selection,
                working_copy: false,
                target_triple: "",
                toolchain: "an-earlier-toolchain",
                admission_start: 0,
                heartbeat: Duration::from_secs(30),
                limits: RegressionLimits::regression_default_limits(),
                version_records: &BTreeMap::new(),
                evidence_platform: None,
            },
            &|_| {},
        );
        assert_eq!(outcome.units.len(), 2, "{:?}", outcome.issues);
        assert!(outcome
            .units
            .iter()
            .all(|unit| unit.status == "invalidated"));
        let issues: Vec<_> = outcome
            .issues
            .iter()
            .map(|issue| {
                (
                    issue.kind,
                    issue.unit_id.as_deref(),
                    issue.detail.as_deref(),
                )
            })
            .collect();
        let detail = Some("toolchain changed during execution");
        assert_eq!(
            issues,
            [
                (IssueKind::BuildFailed, Some("unit-001"), detail),
                (IssueKind::BuildFailed, Some("unit-002"), detail),
            ]
        );
        assert!(outcome.cases.is_empty());
    }

    #[test]
    fn unit_ids_must_be_one_safe_path_component() {
        assert!(unitrun_id_is_safe("unit-001-2"));
        for bad in ["", "..", "a/b", "a\\b", "x..y"] {
            assert!(!unitrun_id_is_safe(bad), "{bad}");
        }
    }

    #[test]
    fn finalize_gate_progress_fail_line_names_the_unit_and_the_issue_kind() {
        let failed = UnitVerdict {
            status: "failed",
            kind: Some(IssueKind::Timeout),
            detail: None,
        };
        assert_eq!(
            unitrun_fail_line("unit-004", &failed).as_deref(),
            Some("TEST_RUN_UNIT_FAIL: unit-004 timeout")
        );
        let unnamed = UnitVerdict {
            status: "failed",
            kind: None,
            detail: None,
        };
        assert_eq!(
            unitrun_fail_line("unit-005", &unnamed).as_deref(),
            Some("TEST_RUN_UNIT_FAIL: unit-005 failed")
        );
        for status in ["passed", "skipped"] {
            let ended = UnitVerdict {
                status,
                kind: None,
                detail: None,
            };
            assert_eq!(unitrun_fail_line("unit-006", &ended), None, "{status}");
        }
    }
}
