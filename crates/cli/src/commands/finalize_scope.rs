//! Finalize test selection and test rows for `gal finalize-check`.
//!
//! Finalize never runs a declared test command itself. It selects test engine units: the units
//! that the engine selects for the branch diff, plus the units of the Acceptance commands of each
//! task whose results cannot be reused. A task's results are reused when the task-level evidence
//! query passes on the HEAD tree. Otherwise its units run, and the receipt states the query reason
//! and every missed unit. Finalize drops the documentation check units and their issues, because it
//! selects and runs the documentation commands itself. It skips a changed path that no package owns
//! and that is no document, and lists that path.
//!
//! The test engine runs the selection once. One build serves a commit, a unit that already passed
//! is cited, and each unit has the engine's own time limit. The round lists every failed unit and
//! every engine issue. Nothing is rerun in the same round, and no failure becomes advisory.
//! Non-test commands such as clippy and fmt run unchanged.
//!
//! A `Cargo.lock` or Rust toolchain change, a change to the root `Cargo.toml`, `.cargo/config`
//! or `.cargo/config.toml`, or an explicit owner request makes the engine select the whole suite
//! in round 1.
//!
//! Every gate run that tested something is one round of the round ledger, a file under the git
//! common dir that `gal pipeline-clean` and a worktree removal keep. Round 1 selects the tests of
//! the branch diff. Round 2 and round 3 select only the failures of the round before plus the
//! units that the fix diff affects, with every candidate test where the engine cannot decide, and
//! never switch to the whole suite. The same HEAD, toolchain and whole-suite request replay the
//! recorded results without a launch. A changed toolchain, or a whole-suite request that is new
//! in round 1, reruns the same round. There is no fourth round: finalize then stops for human
//! intervention, as it does for a ledger it cannot read or whose HEAD is no ancestor of HEAD.
//!
//! The tests of the integration merge step belong to the round of the gate. When the last round
//! ran at the gate HEAD, the merge step updates it in place: its HEAD becomes the merged HEAD, and
//! a merge sub-record holds the selection and the failures of the step. A gate that recorded no
//! round leaves the merge step to open one under the same limit. The same gate HEAD at the same
//! merged HEAD replays the sub-record. From round 2 on the merge step selects the failures of the
//! round plus the units that the merge diff affects.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::cargo_test_commands::{
    declared_units, number_units, parse_acceptance, task_commands, CargoImpactSelection,
    CargoTestCommand, SelectionUnit, UnitKind,
};
use super::finalize_check::{CheckOutcome, CheckState};
use super::test_engine::{
    run_selected, testrun_ledger_id_covers, testrun_merge_precheck, Issue, IssueKind, RunInput,
    RunMode,
};
use super::test_engine_precheck::{run_precheck, PrecheckRequest};
use super::test_engine_selection::{
    affected_units, failed_selection_units, issue_from_text, run_selection,
    run_selection_with_claims, select_failures_from, selection_claims_path,
    selection_doc_units_issue, selection_empty_after_removals_issue, Selection, SelectionRequest,
};
use super::test_evidence_query::{query_task_evidence, TaskQueryMiss, TaskQueryRequest};

/// Environment switch for an explicit owner request to run the whole suite.
pub(crate) const FULL_SUITE_ENV: &str = "GAL_FINALIZE_FULL_SUITE";

/// Directory of the round ledgers under the git common dir.
const ROUNDS_DIRECTORY: &str = "gal/finalize-rounds";

/// Format version of a round ledger.
const ROUNDS_VERSION: u64 = 1;

/// The most rounds one plan gets before a human has to intervene.
const ROUNDS_LIMIT: u32 = 3;

/// Pointer in a task dir to the engine run record of the task.
const FINALIZE_RUN_POINTER: &str = "test-run.current.json";

/// An explicit owner request for one whole-suite run.
pub(crate) fn full_suite_requested() -> bool {
    std::env::var_os(FULL_SUITE_ENV).is_some_and(|value| value == "1")
}

/// The single decision point for a whole-suite finalize run. An explicit
/// owner request, a changed `Cargo.lock` or Rust toolchain file in any
/// directory, or a changed root `Cargo.toml`, `.cargo/config` or
/// `.cargo/config.toml` triggers it. A member crate's `Cargo.toml` does not.
/// Every other change stays scoped. Add any future trigger here and nowhere
/// else.
pub(crate) fn full_suite_trigger(changed: &[String]) -> Option<String> {
    if full_suite_requested() {
        return Some(format!("owner request ({FULL_SUITE_ENV}=1)"));
    }
    let lock_hits: Vec<&str> = changed
        .iter()
        .map(String::as_str)
        .filter(|path| {
            matches!(
                path.rsplit('/').next().unwrap_or(path),
                "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml"
            )
        })
        .collect();
    let manifest_hits: Vec<&str> = changed
        .iter()
        .map(String::as_str)
        .filter(|path| matches!(*path, "Cargo.toml" | ".cargo/config" | ".cargo/config.toml"))
        .collect();
    let mut reasons = Vec::new();
    if !lock_hits.is_empty() {
        reasons.push(format!(
            "Cargo.lock or toolchain changed: {}",
            lock_hits.join(", ")
        ));
    }
    if !manifest_hits.is_empty() {
        reasons.push(format!(
            "workspace manifest or cargo config changed: {}",
            manifest_hits.join(", ")
        ));
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// True for a `cargo test` or `rtk cargo test` command line.
pub(crate) fn is_test_command(command: &str) -> bool {
    let mut words = command.split_whitespace();
    let mut first = words.next();
    if first == Some("rtk") {
        first = words.next();
    }
    first == Some("cargo") && words.next() == Some("test")
}

/// What one finalize test selection holds, for the selection reason.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ScopedTests {
    pub(crate) packages: Vec<String>,
    /// Tasks whose Acceptance units are not run, each with its Acceptance commands.
    pub(crate) reused_tasks: Vec<String>,
    /// Tasks whose Acceptance units run, each with why the query did not pass.
    pub(crate) rerun_tasks: Vec<String>,
    /// Changed paths that no package owns and that are no document.
    pub(crate) skipped_paths: BTreeSet<String>,
    pub(crate) units: usize,
}

impl ScopedTests {
    pub(crate) fn describe(&self) -> String {
        let skipped: Vec<&str> = self.skipped_paths.iter().map(String::as_str).collect();
        format!(
            "scoped tests: packages [{}]; reused TEST results, the task-level evidence query passed on the HEAD tree, for [{}]; Acceptance reruns, the query did not pass, for [{}]; {} test unit(s); unclassified paths skipped [{}]; the whole suite runs only for a Cargo.lock, toolchain, root manifest or cargo config change or when the owner sets {FULL_SUITE_ENV}=1",
            self.packages.join(", "),
            self.reused_tasks.join(", "),
            self.rerun_tasks.join("; "),
            self.units,
            skipped.join(", ").replace('|', "/")
        )
    }
}

/// The reuse decision of each task, by task id. A shared ledger keys it by `<scope>:<task>`.
type TaskDecisions = BTreeMap<String, Result<(), String>>;

/// What a selection read that a test run of the same selection can change: the reuse decisions.
/// The selection after the run reads these values again, so it differs only when another input
/// changed. The round ledger is read again, because the run writes it and a replay of the written
/// round returns the same selection.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlanInputs {
    decisions: TaskDecisions,
    /// The round that this gate runs, which its own later selection replays.
    round: Option<u32>,
}

/// The unit count and the digest over the ordered unit ids and commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TestUnitDigest {
    pub(crate) count: usize,
    pub(crate) sha256: String,
}

/// What running a planned selection does.
#[derive(Debug)]
enum PlanAction {
    /// Runs the selection, and writes the round when there is one.
    Run(Option<RoundWrite>),
    /// Returns the recorded rows of a round without a launch.
    Replay(Vec<CheckOutcome>),
    /// Reports a blocker without a launch.
    Stop(String),
}

/// The round that a run writes after all its tests ended.
#[derive(Debug)]
struct RoundWrite {
    path: PathBuf,
    /// The members of a shared ledger. The ledger records them when a write creates it.
    plans: Option<Vec<String>>,
    /// The recorded rounds before the written one.
    earlier: Vec<Value>,
    number: u32,
    toolchain: String,
    full_request: bool,
    /// Failed units of an earlier run of this round that the rerun does not select.
    kept: Vec<SelectionUnit>,
    /// Set when the run is the merge step.
    merge: Option<MergeWrite>,
}

/// What the merge step adds to the round ledger.
#[derive(Debug)]
struct MergeWrite {
    gate_head: String,
    /// The record of the gate round that is updated in place. None opens a new round.
    updated: Option<Value>,
}

/// The engine selection of one finalize test run.
#[derive(Debug)]
pub(crate) struct PlannedTests {
    /// The base that the diff of the selection starts at.
    base: String,
    head: String,
    mode: RunMode,
    pub(crate) selection: Selection,
    /// Trigger of the whole suite, if any.
    pub(crate) trigger: Option<String>,
    pub(crate) summary: ScopedTests,
    pub(crate) inputs: PlanInputs,
    /// The number of the round to run or to replay. None without a round.
    pub(crate) round: Option<u32>,
    /// The test part of the selection reason.
    pub(crate) test_reason: String,
    /// The unit digest that a replayed round recorded.
    recorded_units: Option<TestUnitDigest>,
    /// Failed units of the round before that no longer exist at HEAD.
    dropped: Vec<SelectionUnit>,
    action: PlanAction,
}

impl PlannedTests {
    pub(crate) fn test_units(&self) -> TestUnitDigest {
        if let Some(recorded) = &self.recorded_units {
            return recorded.clone();
        }
        let mut digest = Sha256::new();
        for unit in &self.selection.units {
            digest.update(format!("{}\0{}\n", unit.id, unit.command).as_bytes());
        }
        TestUnitDigest {
            count: self.selection.units.len(),
            sha256: format!("{:x}", digest.finalize()),
        }
    }

    /// True when the selection reports a recorded round or a blocker and launches nothing.
    pub(crate) fn launches_nothing(&self) -> bool {
        !matches!(self.action, PlanAction::Run(_))
    }

    /// The commands of the selected units.
    #[cfg(test)]
    pub(crate) fn unit_commands(&self) -> Vec<String> {
        self.selection
            .units
            .iter()
            .map(|unit| unit.command.clone())
            .collect()
    }

    /// True when the gate selected nothing for its HEAD, so it records no round.
    pub(crate) fn opens_no_round(&self) -> bool {
        matches!(self.action, PlanAction::Run(None))
    }

    /// The blocker that stops finalize before any test unit, if any.
    pub(crate) fn stop_message(&self) -> Option<&str> {
        match &self.action {
            PlanAction::Stop(message) => Some(message),
            _ => None,
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

/// A task result is reused only when the task-level evidence query passes on
/// the tree of `head`. The error holds the query reason, and for a missed unit
/// every missed unit with its reason.
fn head_bound_result(repo: &Path, prompt: &Path, task: &str, head: &str) -> Result<(), String> {
    let request = TaskQueryRequest {
        root: repo,
        prompt,
        task,
        commit: head,
    };
    let Err(miss) = query_task_evidence(&request) else {
        return Ok(());
    };
    let mut reasons = vec![miss.task_miss_reason_text()];
    if let TaskQueryMiss::UnitMiss { unit_id, .. } = miss {
        if let Err(error) = finalize_further_misses(&request, unit_id, &mut reasons) {
            reasons.push(format!("further units were not queried: {error}"));
        }
    }
    Err(reasons.join(", "))
}

/// Adds every missed unit after the first one to `reasons`. The query stops at
/// its first miss, so it is asked again about a copy of the run record without
/// the units that it reported already. The copy lives in a scratch task dir of
/// the plan, which is removed before this returns.
fn finalize_further_misses(
    request: &TaskQueryRequest,
    first_unit: String,
    reasons: &mut Vec<String>,
) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let task_dir =
        |task: &str| super::dispatch::resolve_receipt_path(Some(request.prompt), Some(task), "");
    let read = |path: PathBuf| {
        read_record(&request.root.join(&path))
            .ok_or_else(|| format!("cannot read {}", path.display()))
    };
    let pointer = read(task_dir(request.task)?.join(FINALIZE_RUN_POINTER))?;
    let run = pointer["run"].as_str().ok_or("invalid test run pointer")?;
    let mut record = read(PathBuf::from(run))?;
    let probe = format!(
        "{}-finalize-probe-{}-{}",
        request.task,
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let directory = task_dir(&probe)?;
    let copy = directory.join("run.json");
    let scratch = request.root.join(&directory);
    let mut missed = first_unit;
    let mut query_remaining = || -> Result<(), String> {
        let save = |name: &str, value: &Value| {
            std::fs::write(scratch.join(name), value.to_string()).map_err(|error| error.to_string())
        };
        std::fs::create_dir_all(&scratch).map_err(|error| error.to_string())?;
        save(FINALIZE_RUN_POINTER, &json!({"run": copy}))?;
        loop {
            let units = record["units"]
                .as_array_mut()
                .ok_or("the run record has no units")?;
            let count = units.len();
            units.retain(|unit| unit["unit_id"].as_str().unwrap_or_default() != missed);
            if units.len() == count {
                return Err(format!("unit {missed} is not in the run record"));
            }
            save("run.json", &record)?;
            let Err(miss) = query_task_evidence(&TaskQueryRequest {
                root: request.root,
                prompt: request.prompt,
                task: &probe,
                commit: request.commit,
            }) else {
                return Ok(());
            };
            if miss == TaskQueryMiss::NoEvidenceUnits {
                return Ok(());
            }
            reasons.push(miss.task_miss_reason_text());
            let TaskQueryMiss::UnitMiss { unit_id, .. } = miss else {
                return Ok(());
            };
            missed = unit_id;
        }
    };
    let result = query_remaining();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn render(command: &CargoTestCommand) -> String {
    let mut words = vec!["cargo".to_owned()];
    words.extend(command.argv.iter().cloned());
    words.join(" ")
}

fn changed_files(repo: &Path, from: &str, to: &str) -> Result<Vec<String>, String> {
    Ok(git(
        repo,
        &["diff", "--name-only", "--no-renames", "-z", from, to],
    )?
    .split('\0')
    .filter(|path| !path.is_empty())
    .map(str::to_owned)
    .collect())
}

fn read_record(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Applies the issue rules of a finalize selection. Issues of the documentation check units are
/// left out. An unclassified path moves to `skipped`, and while a path is skipped the empty
/// selection that such a path leaves is no issue either. Equal issues stay once.
fn finalize_map_issues(issues: Vec<Issue>, skipped: &mut BTreeSet<String>) -> Vec<Issue> {
    let mut kept = Vec::new();
    for issue in issues {
        if selection_doc_units_issue(&issue) {
            continue;
        }
        match (&issue.kind, &issue.path) {
            (IssueKind::UnclassifiedPath, Some(path)) => {
                skipped.insert(path.clone());
            }
            _ => kept.push(issue),
        }
    }
    if !skipped.is_empty() {
        kept.retain(|issue| !selection_empty_after_removals_issue(issue));
    }
    let mut seen = BTreeSet::new();
    kept.retain(|issue| {
        seen.insert((
            issue.kind.as_str(),
            issue.unit_id.clone(),
            issue.path.clone(),
            issue.detail.clone(),
        ))
    });
    kept
}

/// The affected-mode engine selection of `base..head`. An error means that git cannot list the
/// changed files. Every other problem is an issue of the selection. `extra_claims` are the claims
/// tables of the other plans of a shared ledger. With none, the selection is the one of a single
/// plan.
fn finalize_affected_selection(
    repo: &Path,
    prompt: &Path,
    base: &str,
    head: &str,
    extra_claims: &[PathBuf],
) -> Result<(Selection, Vec<String>), String> {
    let changed = changed_files(repo, base, head)?;
    let request = SelectionRequest {
        root: repo,
        mode: RunMode::Affected,
        prompt: Some(prompt),
        task: None,
        base: Some(base),
        head: Some(head),
        previous: None,
    };
    let selection = if extra_claims.is_empty() {
        run_selection(&request)
    } else {
        run_selection_with_claims(&request, extra_claims)
    };
    Ok((selection, changed))
}

/// Turns an engine selection into a finalize selection. Command units are dropped, the affected
/// units come first, units with the same command stay once, and the units are numbered again.
fn finalize_planned_tests(
    range: (&str, &str),
    mut selection: Selection,
    changed: &[String],
    extra: (Vec<SelectionUnit>, Vec<Issue>),
    mut summary: ScopedTests,
    inputs: PlanInputs,
) -> PlannedTests {
    selection.units.extend(extra.0);
    selection
        .units
        .retain(|unit| unit.kind != UnitKind::Command);
    let mut seen = BTreeSet::new();
    selection
        .units
        .retain(|unit| seen.insert(unit.command.clone()));
    number_units(&mut selection.units);
    selection.issues.extend(extra.1);
    let issues = std::mem::take(&mut selection.issues);
    selection.issues = finalize_map_issues(issues, &mut summary.skipped_paths);
    summary.packages = selection
        .units
        .iter()
        .filter_map(|unit| unit.package.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    summary.units = selection.units.len();
    PlannedTests {
        base: range.0.to_owned(),
        head: range.1.to_owned(),
        mode: RunMode::Affected,
        selection,
        trigger: full_suite_trigger(changed),
        summary,
        inputs,
        round: None,
        test_reason: String::new(),
        recorded_units: None,
        dropped: Vec::new(),
        action: PlanAction::Run(None),
    }
}

/// The affected precheck of `base..head` as run issues.
fn finalize_precheck(repo: &Path, prompt: &Path, base: &str, head: &str) -> Vec<Issue> {
    run_precheck(&PrecheckRequest {
        root: repo,
        mode: RunMode::Affected,
        prompt: Some(prompt.strip_prefix(repo).unwrap_or(prompt)),
        base: Some(base),
        head: Some(head),
    })
    .into_iter()
    .map(|issue| Issue {
        kind: issue.kind,
        unit_id: None,
        path: issue.path,
        symbol: None,
        detail: Some(issue.detail),
    })
    .collect()
}

/// Adds the precheck issues of an affected selection under the finalize issue rules.
fn finalize_add_precheck(repo: &Path, prompt: &Path, planned: &mut PlannedTests) {
    let precheck = finalize_precheck(repo, prompt, &planned.base, &planned.head);
    let precheck = finalize_map_issues(precheck, &mut planned.summary.skipped_paths);
    testrun_merge_precheck(precheck, &mut planned.selection.issues);
    if !planned.summary.skipped_paths.is_empty() {
        planned
            .selection
            .issues
            .retain(|issue| !selection_empty_after_removals_issue(issue));
    }
}

/// An issue of a round that belongs to no failed unit of it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LedgerIssue {
    kind: String,
    path: Option<String>,
    symbol: Option<String>,
    detail: Option<String>,
}

impl LedgerIssue {
    fn from_issue(issue: &Issue) -> Self {
        LedgerIssue {
            kind: issue.kind.as_str().to_owned(),
            path: issue.path.clone(),
            symbol: issue.symbol.clone(),
            detail: issue.detail.clone(),
        }
    }

    fn ledger_json(&self) -> Value {
        json!({"kind":self.kind,"path":self.path,"symbol":self.symbol,"detail":self.detail})
    }

    fn ledger_text(&self) -> String {
        [
            Some(&self.kind),
            self.path.as_ref(),
            self.symbol.as_ref(),
            self.detail.as_ref(),
        ]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect()
    }

    /// True when `issue` reports this problem again. Kind, path and symbol identify it, and the
    /// detail too when it names neither a path nor a symbol.
    fn reported_by(&self, issue: &Issue) -> bool {
        self.kind == issue.kind.as_str()
            && self.path == issue.path
            && self.symbol == issue.symbol
            && (self.path.is_some() || self.symbol.is_some() || self.detail == issue.detail)
    }
}

/// The latest finalize review of a round.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RoundReview {
    verdict: String,
    /// The IDs of the claims table rows that the review left unresolved.
    unresolved: Vec<String>,
}

impl RoundReview {
    fn ledger_review_parse(value: &Value) -> Option<Self> {
        Some(RoundReview {
            verdict: value["verdict"].as_str()?.to_owned(),
            unresolved: value["unresolved"]
                .as_array()?
                .iter()
                .map(|row| row.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
        })
    }

    fn ledger_review_revises(&self) -> bool {
        self.verdict == "REVISE"
    }

    /// The unresolved rows. A revision that names no row is listed by its verdict.
    fn ledger_review_texts(&self) -> Vec<String> {
        if self.unresolved.is_empty() && self.ledger_review_revises() {
            return vec![format!("review verdict {}", self.verdict)];
        }
        self.unresolved
            .iter()
            .map(|row| format!("review row {row}"))
            .collect()
    }
}

/// One recorded round. `value` is the whole record as the ledger holds it.
#[derive(Debug, Clone)]
struct RoundRecord {
    number: u32,
    head: String,
    toolchain: String,
    full_request: bool,
    /// The failed units of the round, with those of its merge sub-record.
    failed: Vec<SelectionUnit>,
    issues: Vec<LedgerIssue>,
    /// The gate HEAD of the merge sub-record, if the merge step joined the round.
    merge_gate: Option<String>,
    /// None when no finalize review was recorded for the round. Only a ledger of one plan holds
    /// it.
    review: Option<RoundReview>,
    /// The review of each member of a shared ledger, by scope key. Empty for a single plan.
    reviews: BTreeMap<String, RoundReview>,
    value: Value,
}

impl RoundRecord {
    fn ledger_round_parse(value: &Value) -> Option<Self> {
        let text = |entry: &Value, key: &str| entry[key].as_str().map(str::to_owned);
        value["test_units"]["count"].as_u64()?;
        value["test_units"]["sha256"].as_str()?;
        value["test_reason"].as_str()?;
        value["rows"].as_array()?;
        let (mut failed, mut issues) = ledger_round_failures(value)?;
        let mut merge_gate = None;
        if let Some(merge) = value.get("merge") {
            merge_gate = Some(text(merge, "gate_head")?);
            merge["reason"].as_str()?;
            merge["rows"].as_array()?;
            let selected = merge_round_commands(merge)?;
            let (merge_failed, merge_issues) = ledger_round_failures(merge)?;
            // A failure of the gate that the merge step ran again has the merge result.
            failed.retain(|unit| !selected.contains(&unit.command));
            for unit in merge_failed {
                if !failed.iter().any(|known| known.command == unit.command) {
                    failed.push(unit);
                }
            }
            for issue in merge_issues {
                if !issues.contains(&issue) {
                    issues.push(issue);
                }
            }
        }
        let review = match value.get("review") {
            Some(review) => Some(RoundReview::ledger_review_parse(review)?),
            None => None,
        };
        let mut reviews = BTreeMap::new();
        if let Some(recorded) = value.get("reviews") {
            for (scope, review) in recorded.as_object()? {
                reviews.insert(scope.clone(), RoundReview::ledger_review_parse(review)?);
            }
        }
        Some(RoundRecord {
            number: u32::try_from(value["round"].as_u64()?).ok()?,
            head: text(value, "head")?,
            toolchain: text(value, "toolchain")?,
            full_request: value["full_request"].as_bool()?,
            failed,
            issues,
            merge_gate,
            review,
            reviews,
            value: value.clone(),
        })
    }

    fn has_failures(&self) -> bool {
        !self.failed.is_empty() || !self.issues.is_empty()
    }

    /// True when a new HEAD needs a round also with an empty selection, because a review of this
    /// round asked for a revision or its claims check failed. In a shared ledger the revision of
    /// any member counts.
    fn ledger_round_forces_next(&self) -> bool {
        self.review
            .as_ref()
            .is_some_and(RoundReview::ledger_review_revises)
            || self
                .reviews
                .values()
                .any(RoundReview::ledger_review_revises)
            || self
                .issues
                .iter()
                .any(|issue| issue.kind == IssueKind::ClaimsTable.as_str())
    }
}

/// The failed units and the issues without a unit of a round or of its merge sub-record.
fn ledger_round_failures(value: &Value) -> Option<(Vec<SelectionUnit>, Vec<LedgerIssue>)> {
    let text = |entry: &Value, key: &str| entry[key].as_str().map(str::to_owned);
    let failed = value["failed_units"]
        .as_array()?
        .iter()
        .map(SelectionUnit::from_json)
        .collect::<Option<_>>()?;
    let issues = value["issues"]
        .as_array()?
        .iter()
        .map(|issue| {
            Some(LedgerIssue {
                kind: text(issue, "kind")?,
                path: text(issue, "path"),
                symbol: text(issue, "symbol"),
                detail: text(issue, "detail"),
            })
        })
        .collect::<Option<_>>()?;
    Some((failed, issues))
}

/// The commands that a merge sub-record selected.
fn merge_round_commands(merge: &Value) -> Option<BTreeSet<String>> {
    merge["units"]
        .as_array()?
        .iter()
        .map(|unit| SelectionUnit::from_json(unit).map(|unit| unit.command))
        .collect()
}

/// The recorded rounds, none without a ledger, or why the ledger cannot be used.
type RoundLedger = Result<Vec<RoundRecord>, String>;

/// A plan that finalizes on one branch together with the target plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoundsMember {
    /// The path of the prompt in the repository. Its content is read from the HEAD tree.
    pub(crate) prompt: String,
    /// The plan scope key of the prompt.
    pub(crate) scope: String,
}

/// The ledger of a gate and the plans that share it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoundsLedger {
    pub(crate) path: PathBuf,
    /// The members sorted by scope key. The target is always one of them.
    pub(crate) members: Vec<RoundsMember>,
}

impl RoundsLedger {
    /// The scope keys that a shared ledger records in its `plans` field. A ledger of one plan has
    /// no such field.
    pub(crate) fn plans(&self) -> Option<Vec<String>> {
        (self.members.len() > 1).then(|| {
            self.members
                .iter()
                .map(|member| member.scope.clone())
                .collect()
        })
    }
}

fn rounds_git(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The blob id of each file directly under `.dev/plans/` in the tree of `rev`, by path.
fn rounds_plan_blobs(repo: &Path, rev: &str) -> Result<BTreeMap<String, String>, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["ls-tree", "-z", "--full-tree", rev, ".dev/plans/"])
        .output()
        .map_err(|error| format!("cannot run git to list the plans of {rev}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git cannot list the plans of {rev}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let mut meta = meta.split(' ');
            let (_mode, kind, blob) = (meta.next()?, meta.next()?, meta.next()?);
            (kind == "blob").then(|| (path.to_owned(), blob.to_owned()))
        })
        .collect())
}

/// The path of `prompt` in the repository, with `/` separators. A path that is not under `repo`
/// stays as it is.
fn rounds_repo_relative(repo: &Path, prompt: &Path) -> String {
    let relative = prompt
        .strip_prefix(repo)
        .map(Path::to_path_buf)
        .or_else(|_| {
            let (repo, prompt) = (repo.canonicalize()?, prompt.canonicalize()?);
            prompt
                .strip_prefix(&repo)
                .map(Path::to_path_buf)
                .map_err(|_| std::io::Error::other("not under the repository"))
        });
    relative
        .unwrap_or_else(|_| prompt.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/")
}

/// The plans that finalize together on this branch: the target, and every prompt of the HEAD tree
/// that differs from both the merge base with the landing branch and the landing branch tip. Only
/// blob ids are compared, so no other prompt is parsed. Without a resolvable landing branch the
/// target is the only member, because the gate has no base then and stops before the ledger. A
/// plan listing that git cannot make is an error. `text` is the prompt text of the caller. Without
/// it the prompt file is read, and a file that cannot be read is an error.
fn rounds_members(
    repo: &Path,
    prompt: &Path,
    scope: &str,
    text: Option<&str>,
) -> Result<MemberScan, String> {
    let target = RoundsMember {
        prompt: rounds_repo_relative(repo, prompt),
        scope: scope.to_owned(),
    };
    let text = match text {
        Some(text) => text.to_owned(),
        None => std::fs::read_to_string(prompt)
            .map_err(|error| format!("cannot read the prompt {}: {error}", prompt.display()))?,
    };
    let single = |target: RoundsMember| MemberScan {
        members: vec![target],
        refused: Vec::new(),
        landing_tip: None,
    };
    let Ok(landing) = super::integration_branch::resolve(repo, &text) else {
        return Ok(single(target));
    };
    let Some(base) = rounds_git(
        repo,
        &[
            "merge-base",
            &format!("refs/heads/{}", landing.branch),
            "HEAD",
        ],
    ) else {
        return Ok(single(target));
    };
    let at_head = rounds_plan_blobs(repo, "HEAD")?;
    let at_base = rounds_plan_blobs(repo, &base)?;
    let at_tip = rounds_plan_blobs(repo, &landing.tip)?;
    let mut members = BTreeMap::from([(scope.to_owned(), target)]);
    let mut refused = Vec::new();
    for (path, blob) in &at_head {
        if !path.ends_with(".prompt.md")
            || at_base.get(path) == Some(blob)
            || at_tip.get(path) == Some(blob)
        {
            continue;
        }
        // A prompt that has no scope key, or the key of another prompt, still counts as a plan of
        // the branch. The checks of two or more members refuse it.
        match super::dispatch::resolve_scope(Path::new(path)) {
            Ok(member) => match members.get(&member) {
                Some(known)
                    if known.prompt != *path && !known.prompt.ends_with(&format!("/{path}")) =>
                {
                    refused.push(format!(
                        "the prompts {} and {path} derive the same plan scope key {member}",
                        known.prompt
                    ));
                }
                Some(_) => {}
                None => {
                    members.insert(
                        member.clone(),
                        RoundsMember {
                            prompt: path.clone(),
                            scope: member,
                        },
                    );
                }
            },
            Err(error) => refused.push(format!(
                "the prompt {path} gives no plan scope key: {error}"
            )),
        }
    }
    Ok(MemberScan {
        members: members.into_values().collect(),
        refused,
        landing_tip: Some(landing.tip),
    })
}

/// The plans of a branch, and the prompts that give no usable scope key.
#[derive(Debug)]
struct MemberScan {
    members: Vec<RoundsMember>,
    /// One message for each prompt that is a plan of the branch and has no scope key of its own.
    refused: Vec<String>,
    /// The tip of the landing branch, when it was resolved.
    landing_tip: Option<String>,
}

fn multi_plan_invalid(cause: &str, remedy: &str) -> String {
    format!(
        "BLOCKER finalize-multi-plan-invalid: {cause}; human intervention is required: {remedy}"
    )
}

const MULTI_PLAN_REMEDY: &str =
    "complete the named plan or remove its changes from this branch, then run the gate again";
const MULTI_PLAN_REMEDY_NOTE: &str =
    "fix the note, or merge the landing branch if the plan already landed, then run the gate again";
const MULTI_PLAN_REMEDY_PROMPT: &str = "fix the prompt, then run the gate again";
const MULTI_PLAN_REMEDY_LANDING: &str = "make every plan declare the same Integration Branch, or move a plan to its own branch, then run the gate again";
const MULTI_PLAN_REMEDY_GIT: &str =
    "fix the repository error that git reports, then run the gate again";

/// The text of the prompt of `member` in the HEAD tree.
fn member_prompt_text(repo: &Path, member: &RoundsMember) -> Result<String, String> {
    let unreadable = |why: String| {
        multi_plan_invalid(
            &format!(
                "the prompt {} cannot be read from the HEAD tree: {why}",
                member.prompt
            ),
            MULTI_PLAN_REMEDY,
        )
    };
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("HEAD:{}", member.prompt)])
        .output()
        .map_err(|error| unreadable(error.to_string()))?;
    if !output.status.success() {
        return Err(unreadable(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| unreadable("it is not valid text".into()))
}

/// The lines of the `## Tasks` section.
fn member_task_lines(text: &str) -> Vec<&str> {
    let mut in_tasks = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        if line.starts_with("## ") {
            in_tasks = line.trim() == "## Tasks";
        } else if in_tasks {
            lines.push(line);
        }
    }
    lines
}

/// The commits that the notes of the checked task lines of `member` record, as full ids in order
/// and without repeats. A note that names no commit, or a commit that HEAD does not contain, is a
/// stop, and so is a prompt without any checked task line that has a note. A checked line without
/// a note adds nothing and does not stop.
pub(crate) fn member_notes(
    repo: &Path,
    member: &RoundsMember,
    text: &str,
) -> Result<Vec<String>, String> {
    let mut commits: Vec<String> = Vec::new();
    for line in member_task_lines(text) {
        for token in pipeline::task_spec::commit_note_hashes(line) {
            let commit = rounds_git(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{token}^{{commit}}"),
                ],
            )
            .ok_or_else(|| {
                multi_plan_invalid(
                    &format!(
                        "the note {token} in the prompt {} names no commit of this repository",
                        member.prompt
                    ),
                    MULTI_PLAN_REMEDY_NOTE,
                )
            })?;
            let contained = rounds_try_ancestor(repo, &commit, "HEAD")
                .map_err(|error| multi_plan_invalid(&error, MULTI_PLAN_REMEDY_GIT))?;
            if !contained {
                return Err(multi_plan_invalid(
                    &format!(
                        "the note {token} in the prompt {} is no ancestor of HEAD",
                        member.prompt
                    ),
                    MULTI_PLAN_REMEDY_NOTE,
                ));
            }
            if !commits.contains(&commit) {
                commits.push(commit);
            }
        }
    }
    if commits.is_empty() {
        return Err(multi_plan_invalid(
            &format!(
                "the prompt {} has no checked task line with a commit note",
                member.prompt
            ),
            MULTI_PLAN_REMEDY,
        ));
    }
    Ok(commits)
}

/// Stops when the notes of two members interleave: a note commit of one member equals or precedes
/// a note commit of the other. Only notes that the landing branch tip cannot reach count, because
/// a landed note belongs to no history of this branch.
pub(crate) fn interleaved_notes(
    repo: &Path,
    tip: &str,
    notes: &[(&RoundsMember, Vec<String>)],
) -> Result<(), String> {
    let git_failed = |error: String| multi_plan_invalid(&error, MULTI_PLAN_REMEDY_GIT);
    let mut open: Vec<Vec<&String>> = Vec::new();
    for (_, commits) in notes {
        let mut kept = Vec::new();
        for commit in commits {
            if !rounds_try_ancestor(repo, commit, tip).map_err(git_failed)? {
                kept.push(commit);
            }
        }
        open.push(kept);
    }
    for first in 0..notes.len() {
        for second in first + 1..notes.len() {
            for a in &open[first] {
                for b in &open[second] {
                    let (older, newer) = if rounds_try_ancestor(repo, a, b).map_err(git_failed)? {
                        ((first, a), (second, b))
                    } else if rounds_try_ancestor(repo, b, a).map_err(git_failed)? {
                        ((second, b), (first, a))
                    } else {
                        continue;
                    };
                    return Err(multi_plan_invalid(
                        &format!(
                            "the notes of the plans {} and {} interleave: the commit {} of {} equals or precedes the commit {} of {}",
                            notes[first].0.scope,
                            notes[second].0.scope,
                            older.1,
                            notes[older.0].0.scope,
                            newer.1,
                            notes[newer.0].0.scope
                        ),
                        "land one of the plans first, then merge the landing branch into this branch",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The full ids of the commits that `git rev-list <args>` lists, or a stop that names the git error.
fn rounds_rev_list(repo: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .arg("rev-list")
        .args(args)
        .output()
        .map_err(|error| multi_plan_invalid(&error.to_string(), MULTI_PLAN_REMEDY_GIT))?;
    if !output.status.success() {
        return Err(multi_plan_invalid(
            &format!(
                "git cannot list the commits of the plans: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            MULTI_PLAN_REMEDY_GIT,
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect())
}

/// The commits that the finalize review of the plan `prompt` leaves to the other plans of its
/// branch, as full ids in sorted order. None when the branch has one plan, because its review
/// range is not narrowed then.
///
/// The commits of a member `X` are the non-merge commits that its notes reach and the landing
/// branch tip does not, plus the tail: every non-merge commit of `landing..HEAD` that is in no
/// member's first part joins each member that has an open note, one that the landing tip cannot
/// reach, among the ancestors of that commit. The
/// result is the union of the commits of the other members, minus the commits of the target. The
/// checks of the members, including interleaved notes, are those of [`rounds_ledger_resolve`],
/// and any stop of them is returned unchanged.
pub(crate) fn review_exclusion(
    repo: &Path,
    prompt: &Path,
    text: &str,
) -> Result<Option<Vec<String>>, String> {
    let ledger = rounds_ledger_resolve(repo, prompt, Some(text))?;
    if ledger.members.len() < 2 {
        return Ok(None);
    }
    let scope = super::dispatch::resolve_scope(prompt)?;
    let landing = super::integration_branch::resolve(repo, text)?;
    let tip_ref = format!("refs/heads/{}", landing.branch);
    let git_failed = |error: String| multi_plan_invalid(&error, MULTI_PLAN_REMEDY_GIT);
    let mut notes: Vec<Vec<String>> = Vec::new();
    let mut owned: Vec<BTreeSet<String>> = Vec::new();
    for member in &ledger.members {
        let member_text = member_prompt_text(repo, member)?;
        let commits = member_notes(repo, member, &member_text)?;
        let mut args = vec!["--no-merges"];
        args.extend(commits.iter().map(String::as_str));
        args.extend(["--not", tip_ref.as_str()]);
        owned.push(rounds_rev_list(repo, &args)?.into_iter().collect());
        notes.push(commits);
    }
    let claimed: BTreeSet<String> = owned.iter().flatten().cloned().collect();
    let tail = rounds_rev_list(repo, &["--no-merges", "HEAD", "--not", tip_ref.as_str()])?;
    // A note that the landing tip reaches is an ancestor of every tail commit, so it claims none
    // of them. Only the open notes count, as in `interleaved_notes`.
    let mut open: Vec<Vec<&String>> = Vec::new();
    for commits in &notes {
        let mut kept = Vec::new();
        for note in commits {
            if !rounds_try_ancestor(repo, note, &landing.tip).map_err(git_failed)? {
                kept.push(note);
            }
        }
        open.push(kept);
    }
    for commit in tail.into_iter().filter(|commit| !claimed.contains(commit)) {
        for (member, commits) in open.iter().enumerate() {
            let mut reached = false;
            for note in commits {
                if rounds_try_ancestor(repo, note, &commit).map_err(git_failed)? {
                    reached = true;
                    break;
                }
            }
            if reached {
                owned[member].insert(commit.clone());
            }
        }
    }
    let target = ledger
        .members
        .iter()
        .position(|member| member.scope == scope)
        .ok_or("the target plan is not a member of its own ledger")?;
    let mut excluded: BTreeSet<String> = BTreeSet::new();
    for (member, commits) in owned.iter().enumerate() {
        if member != target {
            excluded.extend(commits.iter().cloned());
        }
    }
    Ok(Some(
        excluded
            .difference(&owned[target])
            .cloned()
            .collect::<Vec<_>>(),
    ))
}

/// The checks of a branch with two or more plans, before any unit starts. The first problem stops
/// the gate.
fn rounds_multi_check(repo: &Path, scan: &MemberScan) -> Result<(), String> {
    if let Some(message) = scan.refused.first() {
        return Err(multi_plan_invalid(message, MULTI_PLAN_REMEDY_PROMPT));
    }
    let mut texts = Vec::new();
    let mut landings = Vec::new();
    for member in &scan.members {
        let text = member_prompt_text(repo, member)?;
        if let Some(task) = member_task_lines(&text)
            .into_iter()
            .filter_map(pipeline::task_spec::parse_plan_task_bullet)
            .find(|task| !task.checked)
        {
            return Err(multi_plan_invalid(
                &format!(
                    "the prompt {} has the unchecked task {}",
                    member.prompt, task.id
                ),
                MULTI_PLAN_REMEDY,
            ));
        }
        let landing = super::integration_branch::declared(&text).map_err(|error| {
            multi_plan_invalid(
                &format!(
                    "the prompt {} has no usable landing branch: {error}",
                    member.prompt
                ),
                MULTI_PLAN_REMEDY_PROMPT,
            )
        })?;
        landings.push((member, landing));
        texts.push(text);
    }
    if landings
        .iter()
        .any(|(_, landing)| *landing != landings[0].1)
    {
        let listed: Vec<String> = landings
            .iter()
            .map(|(member, landing)| format!("{} lands on {landing}", member.scope))
            .collect();
        return Err(multi_plan_invalid(
            &format!(
                "the plans have different landing branches: {}",
                listed.join(", ")
            ),
            MULTI_PLAN_REMEDY_LANDING,
        ));
    }
    let mut notes = Vec::new();
    for (member, text) in scan.members.iter().zip(&texts) {
        notes.push((member, member_notes(repo, member, text)?));
    }
    match scan.landing_tip.as_deref() {
        Some(tip) => interleaved_notes(repo, tip, &notes),
        None => Ok(()),
    }
}

/// The scope keys that a shared ledger records, or why the ledger cannot be used.
fn rounds_shared_plans(path: &Path) -> Result<Vec<String>, String> {
    rounds_read(path)?;
    let bytes =
        std::fs::read(path).map_err(|error| format!("the ledger cannot be read: {error}"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("the ledger cannot be parsed: {error}"))?;
    let plans: Vec<String> = value["plans"]
        .as_array()
        .ok_or("the ledger holds no plans field")?
        .iter()
        .map(|plan| plan.as_str().map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or("the plans field of the ledger holds an entry that is no text")?;
    let mut sorted = plans.clone();
    sorted.sort();
    let digest = format!("{:x}", Sha256::digest(sorted.join("\n").as_bytes()));
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(digest.as_str()) {
        return Err("the plans field of the ledger does not match the file name".into());
    }
    Ok(plans)
}

/// Stops a gate before any unit when the shared ledgers cannot tell whether the members may take
/// the rounds. Every ledger under `shared` has to be readable. A shared ledger that lists a member
/// has to list exactly the members of this branch. When there are two or more members, none of
/// them may have a ledger of its own plan.
fn rounds_shared_check(directory: &Path, members: &[RoundsMember]) -> Result<(), String> {
    let shared = directory.join("shared");
    let current: BTreeSet<&str> = members.iter().map(|member| member.scope.as_str()).collect();
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&shared) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json") && path.is_file())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            let cause = format!("the shared ledger directory cannot be read: {error}");
            return Err(rounds_invalid_message(&cause, &shared));
        }
    };
    files.sort();
    for path in files {
        let plans = rounds_shared_plans(&path).map_err(|cause| {
            rounds_invalid_message(&format!("the shared ledger cannot be used: {cause}"), &path)
        })?;
        let listed: BTreeSet<&str> = plans.iter().map(String::as_str).collect();
        if listed != current && listed.intersection(&current).next().is_some() {
            let cause = format!(
                "the shared ledger belongs to the plans [{}], but this branch finalizes [{}]",
                plans.join(", "),
                members
                    .iter()
                    .map(|member| member.scope.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            return Err(rounds_invalid_message(&cause, &path));
        }
    }
    if members.len() > 1 {
        for member in members {
            let own = directory.join(format!("{}.json", member.scope));
            if own.exists() {
                let cause = format!(
                    "the plan {} has a ledger of its own and now finalizes with other plans",
                    member.scope
                );
                return Err(rounds_invalid_message(&cause, &own));
            }
        }
    }
    Ok(())
}

/// The ledger of the gate of `prompt` and the plans that share it. One member keeps the ledger
/// `<scope>.json`. Two or more share `shared/<hex>.json`, where `<hex>` is the SHA-256 of the
/// sorted scope keys joined by a newline. An error that starts with `BLOCKER` is a stop of the
/// gate. Any other error is a failure to resolve.
pub(crate) fn rounds_ledger_resolve(
    repo: &Path,
    prompt: &Path,
    text: Option<&str>,
) -> Result<RoundsLedger, String> {
    let scope = super::dispatch::resolve_scope(prompt)?;
    let directory = super::usage::git_common_dir_in(repo)?.join(ROUNDS_DIRECTORY);
    let scan = rounds_members(repo, prompt, &scope, text)?;
    if scan.members.len() + scan.refused.len() > 1 {
        rounds_multi_check(repo, &scan)?;
    }
    let members = scan.members;
    rounds_shared_check(&directory, &members)?;
    let path = if members.len() > 1 {
        let keys: Vec<&str> = members.iter().map(|member| member.scope.as_str()).collect();
        let digest = format!("{:x}", Sha256::digest(keys.join("\n").as_bytes()));
        directory.join("shared").join(format!("{digest}.json"))
    } else {
        directory.join(format!("{scope}.json"))
    };
    Ok(RoundsLedger { path, members })
}

/// The ledger of a gate, or the stop plan when the ledgers forbid the gate. Other errors stay
/// errors.
fn rounds_ledger_or_stop(
    repo: &Path,
    prompt: &Path,
    text: &str,
    head: &str,
) -> Result<Result<RoundsLedger, PlannedTests>, String> {
    match rounds_ledger_resolve(repo, prompt, Some(text)) {
        Ok(ledger) => Ok(Ok(ledger)),
        Err(message) if message.starts_with("BLOCKER") => Ok(Err(rounds_stop_plan(head, message))),
        Err(error) => Err(error),
    }
}

fn rounds_read(path: &Path) -> RoundLedger {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("the ledger cannot be read: {error}")),
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("the ledger cannot be parsed: {error}"))?;
    if value["version"].as_u64() != Some(ROUNDS_VERSION) {
        return Err("the ledger cannot be parsed: unknown version".into());
    }
    let rounds: Vec<RoundRecord> = value["rounds"]
        .as_array()
        .filter(|rounds| !rounds.is_empty())
        .ok_or("the ledger cannot be parsed: it holds no round")?
        .iter()
        .map(RoundRecord::ledger_round_parse)
        .collect::<Option<_>>()
        .ok_or("the ledger cannot be parsed: a round is incomplete")?;
    if !(1u32..)
        .zip(&rounds)
        .all(|(number, round)| round.number == number)
    {
        return Err("the ledger cannot be parsed: the round numbers are out of order".into());
    }
    Ok(rounds)
}

/// The recorded rounds of the ledger of `prompt`, in round order and as the ledger holds them.
pub(crate) fn rounds_ledger_values(repo: &Path, prompt: &Path) -> Result<Vec<Value>, String> {
    rounds_values_at(&rounds_ledger_resolve(repo, prompt, None)?.path)
}

/// The recorded rounds of the ledger file `path`, in round order and as the ledger holds them.
pub(crate) fn rounds_values_at(path: &Path) -> Result<Vec<Value>, String> {
    Ok(rounds_read(path)?
        .into_iter()
        .map(|round| round.value)
        .collect())
}

/// Why the ledger cannot take the finalize review of `head`. A HEAD without a round gets one only
/// when the ledger holds fewer rounds than the limit and the gate opens no round for that HEAD.
/// Otherwise the review would replace the round that has to run the tests of that HEAD.
pub(crate) fn rounds_review_room(
    ledger: &Path,
    head: &str,
    gate_opens_no_round: impl FnOnce() -> Result<bool, String>,
) -> Result<(), String> {
    let rounds = rounds_read(ledger)?;
    if rounds.iter().any(|round| round.head == head) {
        return Ok(());
    }
    if rounds.len() >= ROUNDS_LIMIT as usize {
        return Err(format!(
            "the round ledger holds {ROUNDS_LIMIT} rounds, so the review of HEAD {head} cannot open another one; ledger={}",
            ledger.display()
        ));
    }
    if !gate_opens_no_round()? {
        return Err(format!(
            "the round ledger holds no round of HEAD {head}, and the finalize gate does not skip its round for that HEAD; run full-mode gal finalize-check at that HEAD before the review; ledger={}",
            ledger.display()
        ));
    }
    Ok(())
}

/// The record of a round that a finalize review opens. It ran no test, so it names no toolchain.
fn rounds_review_only(number: usize, head: &str) -> Value {
    let reason = "finalize round opened by the finalize review; the gate selected no test";
    json!({
        "round": number,
        "mode": "scoped",
        "head": head,
        "toolchain": "",
        "full_request": false,
        "units": [],
        "reason": reason,
        "failed_units": [],
        "issues": [],
        "run_record": null,
        "test_units": {"count": 0, "sha256": format!("{:x}", Sha256::digest(b""))},
        "full_suite": null,
        "test_reason": reason,
        "rows": [],
    })
}

/// Records the finalize review of the round of `head`. When the ledger holds none, it opens that
/// round only as [`rounds_review_room`] allows. A later review of the round replaces the recorded
/// one. The record keeps the reviewed HEAD, because the merge step moves the HEAD of a round. A
/// shared ledger (`plans` is set) keeps the review of each member under `reviews.<scope>`, and
/// this call writes only the entry of `scope`. A ledger of one plan keeps its `review` field.
pub(crate) fn record_round_review(
    ledger: &Path,
    plans: Option<&[String]>,
    scope: &str,
    head: &str,
    verdict: &str,
    unresolved: &[String],
    gate_opens_no_round: impl FnOnce() -> Result<bool, String>,
) -> Result<(), String> {
    if !matches!(verdict, "PASS" | "REVISE") {
        return Err(format!("unknown finalize review verdict {verdict}"));
    }
    rounds_review_room(ledger, head, gate_opens_no_round)?;
    let rounds = rounds_read(ledger)?;
    let held = rounds.iter().rposition(|round| round.head == head);
    let mut values: Vec<Value> = rounds.into_iter().map(|round| round.value).collect();
    let index = held.unwrap_or_else(|| {
        values.push(rounds_review_only(values.len() + 1, head));
        values.len() - 1
    });
    let review = json!({"verdict":verdict,"unresolved":unresolved,"head":head});
    if plans.is_some() {
        values[index]["reviews"][scope] = review;
    } else {
        values[index]["review"] = review;
    }
    let last = values.pop().ok_or("the round ledger holds no round")?;
    rounds_write_plans(ledger, plans, &values, last)
}

/// Keeps the recorded review when a run writes the record of a round and HEAD again.
fn rounds_keep_review(path: &Path, round: &mut Value) {
    let Ok(recorded) = rounds_read(path) else {
        return;
    };
    let earlier = recorded.iter().find(|earlier| {
        earlier.value["round"] == round["round"] && earlier.value["head"] == round["head"]
    });
    for key in ["review", "reviews"] {
        if let Some(kept) = earlier.and_then(|earlier| earlier.value.get(key)) {
            round[key] = kept.clone();
        }
    }
}

/// The next step of the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RoundStep {
    New(u32),
    Replay(u32),
    /// Runs the same round number again.
    Rerun(u32),
    /// The selection is empty and the last round forces no other one, so nothing is recorded.
    NoRound,
    Exhausted,
    Invalid(String),
}

/// Decides the next step. `ancestor` says whether the HEAD of the last round is an ancestor of
/// `head`, and `empty` whether the new selection of a new HEAD is empty. An empty selection
/// still opens a round after a review that asked for a revision or after a claims failure.
fn rounds_decide(
    ledger: &RoundLedger,
    head: &str,
    ancestor: bool,
    toolchain: &str,
    full_request: bool,
    empty: bool,
) -> RoundStep {
    let rounds = match ledger {
        Ok(rounds) => rounds,
        Err(cause) => return RoundStep::Invalid(cause.clone()),
    };
    let Some(last) = rounds.last() else {
        return if empty {
            RoundStep::NoRound
        } else {
            RoundStep::New(1)
        };
    };
    if last.head == head {
        // A round that a review opened names no toolchain and replays.
        return if (!last.toolchain.is_empty() && last.toolchain != toolchain)
            || (last.number == 1 && full_request && !last.full_request)
        {
            RoundStep::Rerun(last.number)
        } else if last.number >= ROUNDS_LIMIT && last.has_failures() {
            RoundStep::Exhausted
        } else {
            RoundStep::Replay(last.number)
        };
    }
    if !ancestor {
        RoundStep::Invalid(format!(
            "the HEAD {} of round {} is not an ancestor of HEAD {head}",
            last.head, last.number
        ))
    } else if empty && !last.ledger_round_forces_next() {
        RoundStep::NoRound
    } else if last.number >= ROUNDS_LIMIT {
        RoundStep::Exhausted
    } else {
        RoundStep::New(last.number + 1)
    }
}

fn rounds_exhausted_message(rounds: &[RoundRecord], path: &Path) -> String {
    let remaining: Vec<String> = rounds
        .last()
        .into_iter()
        .flat_map(|round| {
            round
                .failed
                .iter()
                .map(|unit| format!("{} `{}`", unit.id, unit.command))
                .chain(
                    round
                        .review
                        .iter()
                        .flat_map(RoundReview::ledger_review_texts),
                )
                .chain(round.reviews.iter().flat_map(|(scope, review)| {
                    review
                        .ledger_review_texts()
                        .into_iter()
                        .map(move |text| format!("{scope}: {text}"))
                }))
                .chain(round.issues.iter().map(LedgerIssue::ledger_text))
        })
        .collect();
    let remaining = if remaining.is_empty() {
        "no failures remain".to_owned()
    } else {
        format!("remaining failures: [{}]", remaining.join("; "))
    };
    format!(
        "BLOCKER finalize-rounds-exhausted: the round ledger holds {ROUNDS_LIMIT} rounds and another one is needed; {remaining}; ledger={}; human intervention is required: the owner deletes the ledger file, and the next run starts at round 1",
        path.display()
    )
}

fn rounds_invalid_message(cause: &str, path: &Path) -> String {
    format!(
        "BLOCKER finalize-rounds-ledger-invalid: {cause}; ledger={}; human intervention is required: the owner deletes the ledger file, and the next run starts at round 1",
        path.display()
    )
}

/// A selection that launches nothing and holds no unit.
fn rounds_idle_plan(head: &str, test_reason: String, action: PlanAction) -> PlannedTests {
    PlannedTests {
        base: head.to_owned(),
        head: head.to_owned(),
        mode: RunMode::Affected,
        selection: Selection::default(),
        trigger: None,
        summary: ScopedTests::default(),
        inputs: PlanInputs::default(),
        round: None,
        test_reason,
        recorded_units: None,
        dropped: Vec::new(),
        action,
    }
}

fn rounds_stop_plan(head: &str, message: String) -> PlannedTests {
    rounds_idle_plan(
        head,
        "finalize stops before any test unit".into(),
        PlanAction::Stop(message),
    )
}

/// The rows of a recorded round: those of the gate, then those of its merge sub-record. A failed
/// gate row of a unit that the merge step ran again gives way to the merge rows, and so does the
/// failure list of the gate then.
fn rounds_recorded_rows(value: &Value) -> Vec<Value> {
    let rows = |entry: &Value| entry["rows"].as_array().cloned().unwrap_or_default();
    let mut gate = rows(value);
    let Some(merge) = value.get("merge") else {
        return gate;
    };
    let selected = merge_round_commands(merge).unwrap_or_default();
    let count = gate.len();
    gate.retain(|row| {
        row["passed"] == true
            || !row["command"]
                .as_str()
                .is_some_and(|command| selected.contains(command))
    });
    if gate.len() < count {
        gate.retain(|row| row["name"] != "finalize-failure-list");
    }
    gate.extend(rows(merge));
    gate
}

/// A selection that replays recorded rows of round `number`, without a launch. `failed` is the
/// verdict of what is replayed, and `note` is appended to every row.
fn rounds_replayed_plan(
    head: &str,
    (number, test_reason): (u32, String),
    recorded: &[Value],
    failed: bool,
    note: &str,
) -> PlannedTests {
    let note = note.replace('|', "\\|");
    let mut rows: Vec<CheckOutcome> = recorded
        .iter()
        .map(|row| CheckOutcome {
            name: row["name"]
                .as_str()
                .unwrap_or("authoritative-command")
                .to_owned(),
            command: row["command"].as_str().map(str::to_owned),
            state: if row["passed"] == true {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
            summary: format!("{}{note}", row["summary"].as_str().unwrap_or_default()),
        })
        .collect();
    let state = if failed {
        CheckState::Fail
    } else {
        CheckState::Pass
    };
    // A replayed round always shows its verdict, also when no recorded row carries it.
    if !rows.iter().any(|row| row.state == state) {
        rows.push(CheckOutcome {
            name: "authoritative-command".into(),
            command: None,
            state,
            summary: format!("recorded round result{note}"),
        });
    }
    let mut planned = rounds_idle_plan(head, test_reason, PlanAction::Replay(rows));
    planned.round = Some(number);
    planned
}

/// The selection and the rows that a recorded round holds, without a launch.
fn rounds_replay_plan(head: &str, round: &RoundRecord, path: &Path) -> PlannedTests {
    let value = &round.value;
    let mut note = format!(
        "; replay of finalize round {} recorded at HEAD {}; no unit launched; ledger={}",
        round.number,
        round.head,
        path.display()
    );
    if full_suite_requested() && !round.full_request {
        note.push_str(&format!(
            "; {FULL_SUITE_ENV} has no effect on a replayed round"
        ));
    }
    let reason = value["test_reason"].as_str().unwrap_or_default().to_owned();
    let mut planned = rounds_replayed_plan(
        head,
        (round.number, reason),
        &rounds_recorded_rows(value),
        round.has_failures(),
        &note,
    );
    planned.trigger = value["full_suite"].as_str().map(str::to_owned);
    planned.recorded_units = Some(TestUnitDigest {
        count: value["test_units"]["count"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or_default(),
        sha256: value["test_units"]["sha256"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    });
    planned
}

/// Runs `action` without the whole-suite request, which only round 1 follows.
fn rounds_without_full_request<T>(action: impl FnOnce() -> T) -> T {
    let owner_request = std::env::var_os(FULL_SUITE_ENV);
    std::env::remove_var(FULL_SUITE_ENV);
    let result = action();
    if let Some(value) = owner_request {
        std::env::set_var(FULL_SUITE_ENV, value);
    }
    result
}

/// The parsed Acceptance commands of each task that name a part of the workspace.
fn finalize_task_acceptance(
    prompt_text: &str,
) -> Result<Vec<(String, Vec<CargoTestCommand>)>, String> {
    let mut tasks = Vec::new();
    for (task, lines) in super::prompt_check::verification_declarations(prompt_text).tasks {
        let block = lines.join("\n");
        let acceptance: Vec<CargoTestCommand> =
            parse_acceptance(&task_commands(&block, "Acceptance"))
                .map_err(|error| format!("{task}: invalid Acceptance declaration: {error}"))?
                .into_iter()
                .filter(|command| !command.workspace)
                .collect();
        if !acceptance.is_empty() {
            tasks.push((task, acceptance));
        }
    }
    Ok(tasks)
}

/// A plan whose Acceptance a round selects.
struct SelectionMember {
    /// The prompt path that the task evidence of the plan is looked up by.
    prompt: PathBuf,
    scope: String,
    text: String,
}

/// The plans whose Acceptance one selection covers: the target alone, or every member of a shared
/// ledger.
struct SelectionPlans {
    members: Vec<SelectionMember>,
    shared: bool,
}

impl SelectionPlans {
    /// The plans of `members`. The target uses `prompt_text`, and every other member is read from
    /// the HEAD tree. With one member the plans are the target alone.
    fn new(
        repo: &Path,
        prompt: &Path,
        prompt_text: &str,
        members: &[RoundsMember],
    ) -> Result<Self, String> {
        let target = rounds_repo_relative(repo, prompt);
        let mut plans = Vec::new();
        for member in members.iter().filter(|_| members.len() > 1) {
            let (path, text) = if member.prompt == target {
                (prompt.to_path_buf(), prompt_text.to_owned())
            } else {
                (repo.join(&member.prompt), member_prompt_text(repo, member)?)
            };
            plans.push(SelectionMember {
                prompt: path,
                scope: member.scope.clone(),
                text,
            });
        }
        let shared = !plans.is_empty();
        if !shared {
            plans.push(SelectionMember {
                prompt: prompt.to_path_buf(),
                scope: String::new(),
                text: prompt_text.to_owned(),
            });
        }
        Ok(SelectionPlans {
            members: plans,
            shared,
        })
    }

    /// The key of a task in the reuse decisions and the receipt text. A shared ledger prefixes the
    /// scope key, because two plans can hold the same task id.
    fn key(&self, member: &SelectionMember, task: &str) -> String {
        if self.shared {
            format!("{}:{task}", member.scope)
        } else {
            task.to_owned()
        }
    }

    /// The Acceptance commands of each task of `member`.
    fn acceptance(
        &self,
        member: &SelectionMember,
    ) -> Result<Vec<(String, Vec<CargoTestCommand>)>, String> {
        finalize_task_acceptance(&member.text).map_err(|error| {
            if self.shared {
                format!("{}: {error}", member.scope)
            } else {
                error
            }
        })
    }

    /// The claims tables of every member, which the affected selection leaves out. The list holds
    /// the one of the target too. A single plan has none.
    fn claims(&self) -> Vec<PathBuf> {
        if !self.shared {
            return Vec::new();
        }
        self.members
            .iter()
            .map(|member| PathBuf::from(selection_claims_path(&member.prompt)))
            .collect()
    }
}

/// The plans of a selection, or the stop of a member whose prompt cannot be read. Only a message
/// that starts with `BLOCKER` is a stop, and any other error propagates, like the ledger resolve.
fn rounds_selected_or_stop(
    repo: &Path,
    prompt: &Path,
    prompt_text: &str,
    members: &[RoundsMember],
    head: &str,
) -> Result<Result<SelectionPlans, PlannedTests>, String> {
    match SelectionPlans::new(repo, prompt, prompt_text, members) {
        Ok(plans) => Ok(Ok(plans)),
        Err(message) if message.starts_with("BLOCKER") => Ok(Err(rounds_stop_plan(head, message))),
        Err(error) => Err(error),
    }
}

/// The round 1 selection: the affected units of `base..head` plus the Acceptance units of each
/// task of each plan whose results cannot be reused.
fn rounds_first_selection(
    repo: &Path,
    prompt: &Path,
    plans: &SelectionPlans,
    base: &str,
    head: &str,
    pinned: Option<&PlanInputs>,
) -> Result<PlannedTests, String> {
    let (selection, changed) =
        finalize_affected_selection(repo, prompt, base, head, &plans.claims())?;
    let mut inputs = PlanInputs::default();
    let mut summary = ScopedTests::default();
    let mut units = Vec::new();
    let mut issues = Vec::new();
    for member in &plans.members {
        for (task, acceptance) in plans.acceptance(member)? {
            let key = plans.key(member, &task);
            let decision = pinned
                .and_then(|pinned| pinned.decisions.get(&key).cloned())
                .unwrap_or_else(|| head_bound_result(repo, &member.prompt, &task, head));
            inputs.decisions.insert(key.clone(), decision.clone());
            // The text lands in one receipt table cell, so it holds no pipe.
            match decision {
                Ok(()) => {
                    let rendered: Vec<String> = acceptance.iter().map(render).collect();
                    summary
                        .reused_tasks
                        .push(format!("{key}: {}", rendered.join(" and ")).replace('|', "/"));
                }
                Err(reason) => {
                    summary
                        .rerun_tasks
                        .push(format!("{key}: {reason}").replace('|', "/"));
                    let (declared, problems) = declared_units(&acceptance);
                    units.extend(declared);
                    issues.extend(problems.iter().map(|text| issue_from_text(text)));
                }
            }
        }
    }
    let mut planned = finalize_planned_tests(
        (base, head),
        selection,
        &changed,
        (units, issues),
        summary,
        inputs,
    );
    finalize_add_precheck(repo, prompt, &mut planned);
    planned.test_reason = planned.summary.describe();
    Ok(planned)
}

/// The issues without a unit of the round before that affected mode still reports on
/// `base..head`.
fn rounds_reclassified(
    repo: &Path,
    prompt: &Path,
    plans: &SelectionPlans,
    base: &str,
    head: &str,
    previous: &[LedgerIssue],
) -> Result<Vec<Issue>, String> {
    if previous.is_empty() {
        return Ok(Vec::new());
    }
    let claims = plans.claims();
    let (selection, _) = rounds_without_full_request(|| {
        finalize_affected_selection(repo, prompt, base, head, &claims)
    })?;
    let mut current = selection.issues;
    current.extend(finalize_precheck(repo, prompt, base, head));
    for member in &plans.members {
        for (_, acceptance) in plans.acceptance(member)? {
            let (_, problems) = declared_units(&acceptance);
            current.extend(problems.iter().map(|text| issue_from_text(text)));
        }
    }
    Ok(rounds_still_reported(
        previous,
        finalize_map_issues(current, &mut BTreeSet::new()),
    ))
}

/// The issues of `current` that report a problem of `previous` again.
fn rounds_still_reported(previous: &[LedgerIssue], current: Vec<Issue>) -> Vec<Issue> {
    current
        .into_iter()
        .filter(|issue| previous.iter().any(|earlier| earlier.reported_by(issue)))
        .collect()
}

/// The candidate tests of a selection: the scope gaps that only the candidate selection leaves
/// out, and the number of units that were selected for them.
fn rounds_candidates(strict: &[Issue], selected: &Selection) -> Option<String> {
    let gaps: BTreeSet<&str> = strict
        .iter()
        .filter(|issue| issue.kind == IssueKind::ScopeGap)
        .filter_map(|issue| issue.detail.as_deref())
        .filter(|detail| {
            !selected
                .issues
                .iter()
                .any(|issue| issue.detail.as_deref() == Some(*detail))
                && selected
                    .units
                    .iter()
                    .any(|unit| unit.reason.contains(*detail))
        })
        .collect();
    let count = selected
        .units
        .iter()
        .filter(|unit| gaps.iter().any(|gap| unit.reason.contains(gap)))
        .count();
    (count > 0).then(|| {
        format!(
            "{count} candidate test unit(s) selected because the engine cannot decide the affected tests: [{}]",
            gaps.into_iter().collect::<Vec<_>>().join("; ")
        )
    })
}

/// Why `units` cover every test unit of the workspace, or None when they leave one out. `diff`
/// names the diff whose impact they are.
fn rounds_covers_every_unit(repo: &Path, diff: &str, units: &[SelectionUnit]) -> Option<String> {
    let output = Command::new("cargo")
        .current_dir(repo)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output();
    super::test_engine::testrun_capture_process(
        "metadata",
        "cargo metadata --no-deps --offline --format-version 1",
        &output,
    );
    let output = output.ok().filter(|output| output.status.success())?;
    let metadata: Value = serde_json::from_slice(&output.stdout).ok()?;
    let graph = super::cargo_test_commands::cargo_impact_graph(repo, &metadata).ok()?;
    let every = affected_units(&graph, &CargoImpactSelection::empty(), Some("every unit"));
    let covered = !every.is_empty()
        && every
            .iter()
            .all(|full| units.iter().any(|unit| unit.command == full.command));
    covered.then(|| {
        let reasons: BTreeSet<&str> = units.iter().map(|unit| unit.reason.as_str()).collect();
        format!(
            "the proven impact of the {diff} diff covers every unit, because: [{}]",
            reasons.into_iter().collect::<Vec<_>>().join("; ")
        )
    })
}

/// The selection of round 2 or round 3: the failures of the round before plus the units that the
/// diff since its HEAD affects. A whole-suite trigger has no effect here.
fn rounds_later_selection(
    repo: &Path,
    prompt: &Path,
    plans: &SelectionPlans,
    base: &str,
    previous: &RoundRecord,
    head: &str,
) -> Result<PlannedTests, String> {
    let carried = rounds_reclassified(repo, prompt, plans, base, head, &previous.issues)?;
    rounds_failure_plan(
        repo,
        (&previous.head, head),
        previous,
        carried,
        ("fix", previous.number + 1),
    )
}

/// The failed units of the round `previous` plus the units that the diff `from..head` affects,
/// with every candidate test where the engine cannot decide. `carried` are the issues without a
/// unit that still stand. `diff` names the diff, and `number` is the round that runs.
fn rounds_failure_plan(
    repo: &Path,
    (from, head): (&str, &str),
    previous: &RoundRecord,
    carried: Vec<Issue>,
    (diff, number): (&str, u32),
) -> Result<PlannedTests, String> {
    let changed = changed_files(repo, from, head)?;
    // An id of its own for each earlier failure tells which of them no longer exist.
    let prior: Vec<SelectionUnit> = previous
        .failed
        .iter()
        .enumerate()
        .map(|(index, unit)| {
            let mut unit = unit.clone();
            unit.id = format!("prior-{index}");
            unit
        })
        .collect();
    let selection = select_failures_from(repo, from, head, &prior, true);
    let strict = select_failures_from(repo, from, head, &prior, false);
    let dropped: Vec<SelectionUnit> = prior
        .iter()
        .filter(|unit| {
            selection
                .issues
                .iter()
                .any(|issue| issue.unit_id.as_deref() == Some(unit.id.as_str()))
        })
        .cloned()
        .collect();
    let mut planned = finalize_planned_tests(
        (from, head),
        selection,
        &changed,
        (Vec::new(), carried),
        ScopedTests::default(),
        PlanInputs::default(),
    );
    planned.mode = RunMode::Failures;
    planned.trigger = None;
    planned.dropped = dropped;
    let skipped: Vec<&str> = planned
        .summary
        .skipped_paths
        .iter()
        .map(String::as_str)
        .collect();
    let mut reason = format!(
        "scoped tests: the failures of round {} ({} failed unit(s), {} issue(s) without a unit) plus the units that the {diff} diff {from}..{head} affects; packages [{}]; {} test unit(s); unclassified paths skipped [{}]",
        previous.number,
        previous.failed.len(),
        previous.issues.len(),
        planned.summary.packages.join(", "),
        planned.summary.units,
        skipped.join(", ")
    );
    for note in [
        rounds_candidates(&strict.issues, &planned.selection),
        rounds_covers_every_unit(repo, diff, &planned.selection.units),
        full_suite_requested().then(|| format!("{FULL_SUITE_ENV} has no effect in round {number}")),
    ]
    .into_iter()
    .flatten()
    {
        reason.push_str("; ");
        reason.push_str(&note);
    }
    planned.test_reason = rounds_cell_text(&reason);
    Ok(planned)
}

/// A reason that lands in one receipt table cell, so it holds no pipe and no line break.
fn rounds_cell_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .replace('|', "/")
}

/// Whether `older` is an ancestor of `head`. Only the exit codes 0 and 1 of
/// `git merge-base --is-ancestor` answer. Any other exit code, and a failure to start git, is an
/// error, so a failing git never counts as "not an ancestor".
fn rounds_try_ancestor(repo: &Path, older: &str, head: &str) -> Result<bool, String> {
    if older.starts_with('-') || head.starts_with('-') {
        return Err(format!("{older} and {head} are no commit ids"));
    }
    let output = Command::new("git")
        .current_dir(repo)
        .args(["merge-base", "--is-ancestor", older, head])
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "git cannot compare {older} with {head}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// True when `older` names a commit that is an ancestor of `head`.
fn rounds_is_ancestor(repo: &Path, older: &str, head: &str) -> bool {
    !older.starts_with('-')
        && Command::new("git")
            .current_dir(repo)
            .args(["merge-base", "--is-ancestor", older, head])
            .output()
            .is_ok_and(|output| output.status.success())
}

/// The gate selection of `base..head`, as the round ledger decides it: a new round, a replay of
/// the recorded one, a rerun of it, or a stop. `pinned` repeats the reuse decisions of an
/// earlier selection of the same gate.
pub(crate) fn plan_tests(
    repo: &Path,
    prompt: &Path,
    prompt_text: &str,
    base: Option<&str>,
    head: Option<&str>,
    pinned: Option<&PlanInputs>,
) -> Result<PlannedTests, String> {
    let base = base.ok_or("fixed diff base unavailable")?;
    let head = head.ok_or("HEAD unavailable")?;
    let resolved = match rounds_ledger_or_stop(repo, prompt, prompt_text, head)? {
        Ok(resolved) => resolved,
        Err(stop) => return Ok(stop),
    };
    let plans = resolved.plans();
    let path = resolved.path;
    let ledger = rounds_read(&path);
    let toolchain = read_toolchain_identity(repo)?.digest;
    let full_request = full_suite_requested();
    let rounds: &[RoundRecord] = ledger.as_deref().unwrap_or_default();
    let last = rounds.last();
    let same_head = last.is_some_and(|round| round.head == head);
    let ancestor = last.is_none_or(|round| rounds_is_ancestor(repo, &round.head, head));
    let decide = |empty| rounds_decide(&ledger, head, ancestor, &toolchain, full_request, empty);
    let exhausted = || rounds_stop_plan(head, rounds_exhausted_message(rounds, &path));
    // The first decision tells which round to select for. Only a new HEAD can find its
    // selection empty, so the second decision settles that after the selection.
    let mut first = decide(false);
    // A failed last round stops the next gate, not the selection after the run that wrote it.
    let ran = pinned.and_then(|pinned| pinned.round);
    if let Some(last) = last.filter(|round| same_head && ran == Some(round.number)) {
        if first == RoundStep::Exhausted {
            first = RoundStep::Replay(last.number);
        }
    }
    let number = match first {
        RoundStep::Invalid(cause) => {
            let message = rounds_invalid_message(&cause, &path);
            return Ok(rounds_stop_plan(head, message));
        }
        RoundStep::Replay(number) => {
            let replayed = rounds.iter().find(|round| round.number == number);
            let replayed = replayed.ok_or("the replayed round is not in the ledger")?;
            return Ok(rounds_replay_plan(head, replayed, &path));
        }
        RoundStep::Exhausted if same_head => return Ok(exhausted()),
        RoundStep::Rerun(number) => number,
        _ => last.map_or(1, |round| round.number + 1),
    };
    // The rounds before the one to run.
    let before = &rounds[..rounds.len().min(number as usize - 1)];
    let selected =
        match rounds_selected_or_stop(repo, prompt, prompt_text, &resolved.members, head)? {
            Ok(selected) => selected,
            Err(stop) => return Ok(stop),
        };
    let mut planned = match before.last() {
        None => rounds_first_selection(repo, prompt, &selected, base, head, pinned)?,
        Some(previous) => rounds_later_selection(repo, prompt, &selected, base, previous, head)?,
    };
    let empty = planned.selection.units.is_empty() && planned.selection.issues.is_empty();
    let step = decide(empty);
    if step == RoundStep::Exhausted {
        return Ok(exhausted());
    }
    if let RoundStep::New(number) | RoundStep::Rerun(number) = step {
        // A rerun keeps the failures of the original run that it does not select.
        let kept = rounds
            .iter()
            .find(|round| round.number == number)
            .map(|round| rounds_kept_failures(&round.failed, &planned.selection.units))
            .unwrap_or_default();
        planned.round = Some(number);
        planned.inputs.round = Some(number);
        planned.test_reason = format!("finalize round {number}; {}", planned.test_reason);
        let earlier = before.iter().map(|round| round.value.clone()).collect();
        planned.action = PlanAction::Run(Some(RoundWrite {
            path,
            plans,
            earlier,
            number,
            toolchain,
            full_request,
            kept,
            merge: None,
        }));
    } else {
        planned.test_reason = format!(
            "no finalize round, the selection is empty; {}",
            planned.test_reason
        );
    }
    if let Some(trigger) = &planned.trigger {
        planned.test_reason = format!(
            "{}; one parallel whole-suite run triggered by {trigger}",
            planned.test_reason
        );
    }
    Ok(planned)
}

/// The failed units of `original` whose command `selected` does not run.
fn rounds_kept_failures(
    original: &[SelectionUnit],
    selected: &[SelectionUnit],
) -> Vec<SelectionUnit> {
    original
        .iter()
        .filter(|failed| !selected.iter().any(|unit| unit.command == failed.command))
        .cloned()
        .collect()
}

/// The next step of the merge step.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeRoundStep {
    /// Updates the round of the gate.
    InPlace(u32),
    /// Replays the merge sub-record of the round.
    Replay(u32),
    New(u32),
    /// The selection is empty and the gate recorded no round for it, so nothing is recorded.
    NoRound,
    Exhausted,
    Invalid(String),
}

/// Decides the next merge step. `before_gate` says whether the HEAD of the last round is an
/// ancestor of `gate`, and `empty` whether the merge selection is empty.
fn merge_round_decide(
    ledger: &RoundLedger,
    gate: &str,
    head: &str,
    before_gate: bool,
    empty: bool,
) -> MergeRoundStep {
    let rounds = match ledger {
        Ok(rounds) => rounds,
        Err(cause) => return MergeRoundStep::Invalid(cause.clone()),
    };
    let opened = |number| {
        if empty {
            MergeRoundStep::NoRound
        } else if number > ROUNDS_LIMIT {
            MergeRoundStep::Exhausted
        } else {
            MergeRoundStep::New(number)
        }
    };
    let Some(last) = rounds.last() else {
        return opened(1);
    };
    if last.head == gate {
        MergeRoundStep::InPlace(last.number)
    } else if last.head == head && last.merge_gate.as_deref() == Some(gate) {
        MergeRoundStep::Replay(last.number)
    } else if before_gate {
        opened(last.number + 1)
    } else {
        MergeRoundStep::Invalid(format!(
            "the HEAD {} of round {} is neither the gate HEAD {gate} nor an ancestor of it, and the round holds no merge result of that gate HEAD at HEAD {head}",
            last.head, last.number
        ))
    }
}

/// The merge result that a round holds, without a launch.
fn merge_round_replay_plan(head: &str, round: &RoundRecord, path: &Path) -> PlannedTests {
    let merge = &round.value["merge"];
    let note = format!(
        "; replay of the merge step of finalize round {} recorded at HEAD {}; no unit launched; ledger={}",
        round.number,
        round.head,
        path.display()
    );
    let reason = merge["reason"].as_str().unwrap_or_default().to_owned();
    let rows = merge["rows"].as_array().cloned().unwrap_or_default();
    // The failures of the merge step alone decide the verdict of its replay.
    let failed = ledger_round_failures(merge)
        .is_some_and(|(failed, issues)| !failed.is_empty() || !issues.is_empty());
    let mut planned = rounds_replayed_plan(head, (round.number, reason), &rows, failed, &note);
    planned.trigger = merge["full_suite"].as_str().map(str::to_owned);
    planned
}

/// The round 1 selection of the merge step: the units that the merge diff `gate..head` affects.
/// A whole-suite trigger in that diff selects the whole suite.
fn merge_round_first_selection(
    repo: &Path,
    prompt: &Path,
    gate: &str,
    head: &str,
    claims: &[PathBuf],
) -> Result<PlannedTests, String> {
    let (selection, changed) = finalize_affected_selection(repo, prompt, gate, head, claims)?;
    let mut planned = finalize_planned_tests(
        (gate, head),
        selection,
        &changed,
        (Vec::new(), Vec::new()),
        ScopedTests::default(),
        PlanInputs::default(),
    );
    finalize_add_precheck(repo, prompt, &mut planned);
    let skipped: Vec<&str> = planned
        .summary
        .skipped_paths
        .iter()
        .map(String::as_str)
        .collect();
    let reason = format!(
        "scoped tests: the units that the merge diff {gate}..{head} affects; packages [{}]; {} test unit(s); unclassified paths skipped [{}]",
        planned.summary.packages.join(", "),
        planned.summary.units,
        skipped.join(", ")
    );
    planned.test_reason = rounds_cell_text(&reason);
    Ok(planned)
}

/// The merge step selection for the diff that merging the integration branch introduced,
/// `gate_head..head`, as the round ledger decides it: an update of the gate round, a new round, a
/// replay of the merge result, or a stop. `base` is the common base of the gate HEAD and the
/// integration branch, where the issues of an earlier round are classified again.
pub(crate) fn merge_tests(
    repo: &Path,
    prompt: &Path,
    prompt_text: &str,
    base: &str,
    gate_head: &str,
    head: &str,
) -> Result<PlannedTests, String> {
    let resolved = match rounds_ledger_or_stop(repo, prompt, prompt_text, head)? {
        Ok(resolved) => resolved,
        Err(stop) => return Ok(stop),
    };
    let plans = resolved.plans();
    let path = resolved.path;
    let ledger = rounds_read(&path);
    let rounds: &[RoundRecord] = ledger.as_deref().unwrap_or_default();
    let last = rounds.last();
    let before_gate = last.is_none_or(|round| rounds_is_ancestor(repo, &round.head, gate_head));
    let decide = |empty| merge_round_decide(&ledger, gate_head, head, before_gate, empty);
    // The first decision tells which round to select for, and the second one settles an empty
    // selection.
    let number = match decide(false) {
        MergeRoundStep::Invalid(cause) => {
            let message = rounds_invalid_message(&cause, &path);
            return Ok(rounds_stop_plan(head, message));
        }
        MergeRoundStep::Replay(number) => {
            let replayed = rounds.iter().find(|round| round.number == number);
            let replayed = replayed.ok_or("the replayed round is not in the ledger")?;
            return Ok(merge_round_replay_plan(head, replayed, &path));
        }
        MergeRoundStep::InPlace(number) | MergeRoundStep::New(number) => number,
        MergeRoundStep::Exhausted | MergeRoundStep::NoRound => {
            last.map_or(1, |round| round.number + 1)
        }
    };
    let selected =
        match rounds_selected_or_stop(repo, prompt, prompt_text, &resolved.members, head)? {
            Ok(selected) => selected,
            Err(stop) => return Ok(stop),
        };
    let mut planned = match last.filter(|_| number > 1) {
        None => merge_round_first_selection(repo, prompt, gate_head, head, &selected.claims())?,
        Some(previous) => {
            // Only a new round classifies the issues again. An update keeps those of the gate.
            let carried = if previous.number < number {
                rounds_reclassified(repo, prompt, &selected, base, head, &previous.issues)?
            } else {
                Vec::new()
            };
            let range = (gate_head, head);
            rounds_failure_plan(repo, range, previous, carried, ("merge", number))?
        }
    };
    let empty = planned.selection.units.is_empty() && planned.selection.issues.is_empty();
    let (number, updated) = match decide(empty) {
        MergeRoundStep::InPlace(number) => (number, last.map(|round| round.value.clone())),
        MergeRoundStep::New(number) => (number, None),
        MergeRoundStep::Exhausted => {
            let message = rounds_exhausted_message(rounds, &path);
            return Ok(rounds_stop_plan(head, message));
        }
        _ => {
            planned.test_reason = format!(
                "no finalize round, the selection is empty; {}",
                planned.test_reason
            );
            return Ok(planned);
        }
    };
    planned.round = Some(number);
    planned.test_reason = format!(
        "finalize round {number}, merge step; {}",
        planned.test_reason
    );
    let earlier = rounds
        .iter()
        .take(number as usize - 1)
        .map(|round| round.value.clone())
        .collect();
    planned.action = PlanAction::Run(Some(RoundWrite {
        path,
        plans,
        earlier,
        number,
        toolchain: read_toolchain_identity(repo)?.digest,
        full_request: full_suite_requested(),
        kept: Vec::new(),
        merge: Some(MergeWrite {
            gate_head: gate_head.to_owned(),
            updated,
        }),
    }));
    Ok(planned)
}

/// The toolchain variables `cargo test` passes to test processes through the
/// rustup proxy. Without them a test that sets its own HOME cannot run
/// `rustc` or `cargo`, because rustup then finds no default toolchain.
pub(crate) fn toolchain_environment(repo: &Path) -> &'static [(&'static str, PathBuf)] {
    static ENVIRONMENT: std::sync::OnceLock<Vec<(&'static str, PathBuf)>> =
        std::sync::OnceLock::new();
    ENVIRONMENT.get_or_init(|| {
        let Ok(output) = Command::new("rustc")
            .current_dir(repo)
            .args(["--print", "sysroot"])
            .output()
        else {
            return Vec::new();
        };
        let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let mut environment = Vec::new();
        if let (Some(name), Some(toolchains)) = (sysroot.file_name(), sysroot.parent()) {
            if toolchains.file_name().is_some_and(|n| n == "toolchains") {
                environment.push(("RUSTUP_TOOLCHAIN", PathBuf::from(name)));
                if let Some(home) = toolchains.parent() {
                    environment.push(("RUSTUP_HOME", home.to_path_buf()));
                }
            }
        }
        let cargo = sysroot
            .join("bin")
            .join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
        if cargo.is_file() {
            environment.push(("CARGO", cargo));
        }
        environment
    })
}

/// Digest of the compiler a unit actually uses, plus its host triple.
pub(crate) struct ToolchainIdentity {
    pub(crate) digest: String,
    pub(crate) host: String,
}

/// Reads the toolchain identity from the compiler again on every call, never through a cache.
/// The compiler is `RUSTC` when set and runs under the same toolchain environment as units.
pub(crate) fn read_toolchain_identity(repo: &Path) -> Result<ToolchainIdentity, String> {
    use sha2::{Digest, Sha256};
    let program = std::env::var_os("RUSTC")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "rustc".into());
    let read = |args: &[&str]| -> Result<String, String> {
        let mut command = Command::new(&program);
        command.current_dir(repo).args(args);
        for (key, value) in toolchain_environment(repo) {
            if std::env::var_os(key).is_none() {
                command.env(key, value);
            }
        }
        let output = command.output();
        if args == ["--print", "sysroot"] {
            super::test_engine::testrun_capture_process(
                "sysroot",
                "rustc --print sysroot",
                &output,
            );
        }
        let output = output.map_err(|error| format!("cannot run the compiler: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "compiler {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let version = read(&["-vV"])?;
    let sysroot = read(&["--print", "sysroot"])?;
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host:"))
        .map(|host| host.trim().to_owned())
        .unwrap_or_default();
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{version}\n{}", sysroot.trim()).as_bytes())
    );
    Ok(ToolchainIdentity { digest, host })
}

/// One consolidated failure list for a batch fix. Pipes are escaped so the
/// list stays inside one receipt table cell.
pub(crate) fn consolidated_blocker(kind: &str, failures: &[String], record: &Path) -> String {
    format!(
        "BLOCKER {kind}: {} failure(s), each as unit | command | engine issue kind | output: [{}]; record={}; next=fix every listed failure in one batch and commit, then run gal finalize-check once. That run is the next round: it selects these failures plus the units the fix diff affects. After three rounds finalize stops for human intervention. Do not loop",
        failures.len(),
        failures.join("; "),
        record.display()
    )
    .replace('|', "\\|")
}

/// A receipt row of the test run. Its summary stays inside one table cell.
fn finalize_test_row(
    name: &str,
    command: Option<String>,
    state: CheckState,
    summary: &str,
) -> CheckOutcome {
    CheckOutcome {
        name: name.into(),
        command,
        state,
        summary: summary
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .replace('|', "\\|"),
    }
}

/// The rows of one engine run and what the next round has to select again.
struct EngineRows {
    rows: Vec<CheckOutcome>,
    /// Selected units with a failed result or without any result.
    failed_units: Vec<SelectionUnit>,
    /// Failures that belong to none of those units.
    unitless: Vec<Issue>,
}

/// Turns the results and the issues of one engine run into finalize rows. Passed and cited units
/// share one row. Each failed unit and each issue that belongs to no failed unit gives one failed
/// row. `issues` are the run's issues after the finalize issue rules.
fn engine_result_rows(
    input: &RunInput,
    run_record: &Path,
    issues: &[Issue],
    trigger: Option<&str>,
) -> EngineRows {
    let blocker = if trigger.is_some() {
        "finalize-full-suite-failed"
    } else {
        "finalize-scoped-test-failed"
    };
    let build_id = input
        .build
        .as_ref()
        .and_then(|build| build.build_id.as_deref())
        .unwrap_or("none");
    let mut context = format!("run record {}; build_id {build_id}", run_record.display());
    if let Some(trigger) = trigger {
        context.push_str(&format!("; whole suite ({trigger})"));
    }
    let run_dir = run_record.parent().unwrap_or(run_record);
    let output = |id: &str| {
        run_dir
            .join("units")
            .join(id)
            .join("stdout.log")
            .display()
            .to_string()
    };
    // A listing result is no selection unit. Its failure comes with an issue of the run.
    let results: Vec<(&str, &str)> = input
        .units
        .iter()
        .filter(|unit| !unit.unit_id.starts_with("list-"))
        .map(|unit| (unit.unit_id.as_str(), unit.status.as_str()))
        .collect();
    let unfinished = |status: &str| !matches!(status, "passed" | "skipped");
    let (broken, unrun, unmatched) = failed_selection_units(&results, &input.selection);
    let failed: BTreeSet<&str> = broken
        .iter()
        .chain(&unrun)
        .map(|unit| unit.id.as_str())
        .collect();

    let mut rows = Vec::new();
    let passed = results
        .iter()
        .filter(|(id, status)| !unfinished(status) && !input.citations.contains_key(*id))
        .count();
    let cited = results
        .iter()
        .filter(|(id, _)| input.citations.contains_key(*id))
        .count();
    if passed + cited > 0 {
        let mut summary = format!("test engine: {passed} passed, {cited} cited; {context}");
        for unit in &input.selection {
            let commits: BTreeSet<&str> = input
                .citations
                .iter()
                .filter(|(id, _)| testrun_ledger_id_covers(id, &unit.id))
                .filter_map(|(_, citation)| citation["original_tested_commit"].as_str())
                .collect();
            if !commits.is_empty() {
                summary.push_str(&format!(
                    "; cited {} `{}` originally tested at {}",
                    unit.id,
                    unit.command,
                    commits.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        rows.push(finalize_test_row(
            "authoritative-command",
            None,
            CheckState::Pass,
            &summary,
        ));
    }

    let mut listed = Vec::new();
    let mut attached = vec![false; issues.len()];
    let detail_of = |issue: &Issue| {
        [&issue.path, &issue.symbol, &issue.detail]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(300)
            .collect::<String>()
    };
    let mut fail = |command: Option<String>, unit: &str, kinds: &str, outputs: &str, note: &str| {
        let label = command.as_deref().unwrap_or("-");
        listed.push(format!("{unit} | {label} | {kinds} | {outputs}"));
        let summary = format!(
            "BLOCKER {blocker}: unit {unit}; engine issue kind {kinds}; output {outputs}; {context}{note}"
        );
        rows.push(finalize_test_row(
            "authoritative-command",
            command,
            CheckState::Fail,
            &summary,
        ));
    };
    for unit in input
        .selection
        .iter()
        .filter(|unit| failed.contains(unit.id.as_str()))
    {
        let own: Vec<(&str, &str)> = results
            .iter()
            .copied()
            .filter(|(id, status)| unfinished(status) && testrun_ledger_id_covers(id, &unit.id))
            .collect();
        let mut kinds = BTreeSet::new();
        let mut details = Vec::new();
        for (index, issue) in issues.iter().enumerate() {
            let covered = issue
                .unit_id
                .as_deref()
                .is_some_and(|id| testrun_ledger_id_covers(id, &unit.id));
            if covered {
                attached[index] = true;
                kinds.insert(issue.kind.as_str().to_owned());
                details.push(detail_of(issue));
            }
        }
        if kinds.is_empty() {
            kinds.extend(own.iter().map(|(_, status)| (*status).to_owned()));
        }
        if kinds.is_empty() {
            kinds.insert("no-result".to_owned());
        }
        let timeout = kinds.contains(IssueKind::Timeout.as_str())
            || own.iter().any(|(_, status)| *status == "timeout");
        let outputs = if own.is_empty() {
            run_record.display().to_string()
        } else {
            own.iter()
                .map(|(id, _)| output(id))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut note = String::new();
        if timeout {
            note.push_str("; the unit exceeded 300 seconds and must be split");
        }
        if !details.is_empty() {
            note.push_str(&format!("; detail: {}", details.join("; ")));
        }
        fail(
            Some(unit.command.clone()),
            &unit.id,
            &kinds.into_iter().collect::<Vec<_>>().join(", "),
            &outputs,
            &note,
        );
    }
    let rest = issues
        .iter()
        .zip(&attached)
        .filter(|(_, attached)| !**attached)
        .map(|(issue, _)| issue)
        .chain(unmatched.iter().filter(|extra| {
            // The run may report the same unfinished result itself.
            !issues.iter().any(|issue| {
                issue.unit_id.as_deref().is_some_and(|id| {
                    extra
                        .detail
                        .as_deref()
                        .is_some_and(|detail| detail.contains(&format!("{id:?}")))
                })
            })
        }));
    let rest: Vec<Issue> = rest.cloned().collect();
    for issue in &rest {
        let unit = issue.unit_id.as_deref().unwrap_or("-");
        let outputs = if input.units.iter().any(|result| result.unit_id == unit) {
            output(unit)
        } else {
            run_record.display().to_string()
        };
        let timeout = if issue.kind == IssueKind::Timeout {
            "; the unit exceeded 300 seconds and must be split"
        } else {
            ""
        };
        fail(
            None,
            unit,
            issue.kind.as_str(),
            &outputs,
            &format!("{timeout}; detail: {}", detail_of(issue)),
        );
    }
    if listed.len() > 1 {
        rows.push(CheckOutcome {
            name: "finalize-failure-list".into(),
            command: None,
            state: CheckState::Fail,
            summary: consolidated_blocker("finalize-scoped-tests-failed", &listed, run_record)
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect(),
        });
    }
    EngineRows {
        rows,
        failed_units: broken.into_iter().chain(unrun).collect(),
        unitless: rest,
    }
}

/// The values of the pre-run selection that its round records.
struct PlanRecord {
    head: String,
    trigger: Option<String>,
    units: Vec<Value>,
    digest: TestUnitDigest,
    test_reason: String,
}

/// The units that the engine ran although `planned` does not hold them, such as a unit that the
/// claims table adds.
fn rounds_added_units(planned: &[Value], input: &RunInput) -> Vec<Value> {
    input
        .selection
        .iter()
        .filter(|unit| {
            input
                .units
                .iter()
                .any(|result| testrun_ledger_id_covers(&result.unit_id, &unit.id))
        })
        .map(SelectionUnit::selection_unit_json)
        .filter(|unit| {
            !planned
                .iter()
                .any(|known| known["command"] == unit["command"])
        })
        .collect()
}

/// The ledger record of a round whose tests all ended. `dropped` are earlier failures that no
/// longer exist, so they stay failed.
fn rounds_record(
    write: &RoundWrite,
    planned: &PlanRecord,
    found: &EngineRows,
    dropped: Vec<SelectionUnit>,
    run_record: &Path,
) -> Value {
    let mut seen = BTreeSet::new();
    let failed: Vec<Value> = found
        .failed_units
        .iter()
        .cloned()
        .chain(dropped)
        .chain(write.kept.iter().cloned())
        .filter(|unit| seen.insert(unit.command.clone()))
        .map(|unit| unit.selection_unit_json())
        .collect();
    let mut issues: Vec<LedgerIssue> = Vec::new();
    for issue in found.unitless.iter().map(LedgerIssue::from_issue) {
        if !issues.contains(&issue) {
            issues.push(issue);
        }
    }
    let issues: Vec<Value> = issues.iter().map(LedgerIssue::ledger_json).collect();
    let rows: Vec<Value> = found
        .rows
        .iter()
        .map(|row| {
            json!({"name":row.name,"command":row.command,
                "passed":row.state == CheckState::Pass,"summary":row.summary})
        })
        .collect();
    json!({
        "round": write.number,
        "mode": if planned.trigger.is_some() { "full-suite" } else { "scoped" },
        "head": planned.head,
        "toolchain": write.toolchain,
        "full_request": write.full_request,
        "units": planned.units,
        "reason": planned.test_reason,
        "failed_units": failed,
        "issues": issues,
        "run_record": run_record,
        "test_units": {"count": planned.digest.count, "sha256": planned.digest.sha256},
        "full_suite": planned.trigger,
        "test_reason": planned.test_reason,
        "rows": rows,
    })
}

/// The round record that the merge step writes from the record `run` of its own run. The round
/// moves to the merged HEAD and holds the run in its merge sub-record. A round that the merge
/// step opens has an empty gate part. A sub-record of an earlier merge step is first folded into
/// the gate part, so no failure of it is lost.
fn merge_round_record(merge: &MergeWrite, run: Value) -> Result<Value, String> {
    let mut sub = serde_json::Map::new();
    sub.insert("gate_head".into(), json!(merge.gate_head));
    for key in [
        "units",
        "reason",
        "failed_units",
        "issues",
        "run_record",
        "full_suite",
        "rows",
    ] {
        sub.insert(key.into(), run[key].clone());
    }
    let mut round = match &merge.updated {
        Some(updated) => {
            let mut round = updated.clone();
            if let Some(earlier) = updated.get("merge") {
                let folded = RoundRecord::ledger_round_parse(updated)
                    .ok_or("the updated round is incomplete")?;
                let mut units = updated["units"].as_array().cloned().unwrap_or_default();
                units.extend(earlier["units"].as_array().cloned().unwrap_or_default());
                round["units"] = json!(units);
                round["failed_units"] = folded
                    .failed
                    .iter()
                    .map(SelectionUnit::selection_unit_json)
                    .collect();
                round["issues"] = folded.issues.iter().map(LedgerIssue::ledger_json).collect();
                round["rows"] = json!(rounds_recorded_rows(updated));
                // The new sub-record replaces the earlier one, so its run record stays here.
                let mut kept = updated["folded_run_records"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                kept.push(earlier["run_record"].clone());
                round["folded_run_records"] = json!(kept);
            }
            round
        }
        None => {
            let reason = "the gate selected no test, so the merge step opened this round";
            json!({
                "round": run["round"],
                "mode": run["mode"],
                "toolchain": run["toolchain"],
                "full_request": run["full_request"],
                "units": [],
                "reason": reason,
                "failed_units": [],
                "issues": [],
                "run_record": null,
                "test_units": {"count": 0, "sha256": format!("{:x}", Sha256::digest(b""))},
                "full_suite": null,
                "test_reason": reason,
                "rows": [],
            })
        }
    };
    round["head"] = run["head"].clone();
    round["merge"] = Value::Object(sub);
    Ok(round)
}

#[cfg(test)]
fn rounds_write(path: &Path, earlier: &[Value], round: Value) -> Result<(), String> {
    rounds_write_plans(path, None, earlier, round)
}

/// Writes the ledger. A shared ledger carries the scope keys of its members in `plans`.
fn rounds_write_plans(
    path: &Path,
    plans: Option<&[String]>,
    earlier: &[Value],
    round: Value,
) -> Result<(), String> {
    let mut rounds = earlier.to_vec();
    rounds.push(round);
    let mut ledger = json!({"version":ROUNDS_VERSION,"rounds":rounds});
    if let Some(plans) = plans {
        ledger["plans"] = json!(plans);
    }
    let bytes = serde_json::to_vec_pretty(&ledger).map_err(|error| error.to_string())?;
    super::pipeline_driver::atomic_write(path, &bytes).map_err(|error| error.to_string())
}

/// Runs one finalize selection once through the test engine and returns its receipt rows. A
/// replay returns the recorded rows and a stop its blocker, both without a launch. A round is
/// written to the ledger after all its tests ended.
pub(crate) fn run_planned_tests(
    repo: &Path,
    prompt: &Path,
    planned: PlannedTests,
) -> Vec<CheckOutcome> {
    let digest = planned.test_units();
    let PlannedTests {
        base,
        head,
        mode,
        selection,
        trigger,
        summary,
        test_reason,
        dropped,
        action,
        ..
    } = planned;
    let write = match action {
        PlanAction::Run(write) => write,
        PlanAction::Replay(rows) => return rows,
        PlanAction::Stop(message) => {
            return vec![finalize_test_row(
                "authoritative-command",
                None,
                CheckState::Fail,
                &message,
            )]
        }
    };
    let not_run = |error: String| {
        finalize_test_row(
            "authoritative-command",
            None,
            CheckState::NotRun,
            &format!("test engine: {error}"),
        )
    };
    let mut record = PlanRecord {
        head: head.clone(),
        trigger: trigger.clone(),
        units: selection
            .units
            .iter()
            .map(SelectionUnit::selection_unit_json)
            .collect(),
        digest,
        test_reason,
    };
    let prompt = prompt.strip_prefix(repo).unwrap_or(prompt);
    let mut skipped = summary.skipped_paths;
    // The owner request chose this selection. The tests themselves must not inherit it.
    let run = rounds_without_full_request(|| {
        run_selected(
            repo,
            Some(prompt),
            mode,
            Some(&base),
            Some(&head),
            selection,
            &|line| eprintln!("{line}"),
        )
    });
    let (run_record, input) = match run {
        Ok(run) => run,
        Err(error) => return vec![not_run(error)],
    };
    // The digest stays the one of the plan, which the receipt of the selection states.
    let added = rounds_added_units(&record.units, &input);
    record.units.extend(added);
    let issues = finalize_map_issues(input.issues.clone(), &mut skipped);
    let mut found = engine_result_rows(&input, &run_record, &issues, trigger.as_deref());
    let Some(write) = write else {
        return found.rows;
    };
    let blocker = if trigger.is_some() {
        "finalize-full-suite-failed"
    } else {
        "finalize-scoped-test-failed"
    };
    for unit in &write.kept {
        found.rows.push(finalize_test_row(
            "authoritative-command",
            Some(unit.command.clone()),
            CheckState::Fail,
            &format!(
                "BLOCKER {blocker}: unit {}; engine issue kind not-rerun; round {} failed this unit before, and its rerun does not select it; ledger={}",
                unit.id,
                write.number,
                write.path.display()
            ),
        ));
    }
    // A round that a claims failure or a review forced can select no unit at all.
    if found.rows.is_empty() {
        let summary = format!(
            "test engine: 0 passed, 0 cited; run record {}",
            run_record.display()
        );
        found.rows.push(finalize_test_row(
            "authoritative-command",
            None,
            CheckState::Pass,
            &summary,
        ));
    }
    let value = rounds_record(&write, &record, &found, dropped, &run_record);
    let value = match &write.merge {
        Some(merge) => merge_round_record(merge, value),
        None => Ok(value),
    };
    let value = value.map(|mut value| {
        rounds_keep_review(&write.path, &mut value);
        value
    });
    let written = value.and_then(|value| {
        rounds_write_plans(&write.path, write.plans.as_deref(), &write.earlier, value)
    });
    if let Err(error) = written {
        found.rows.push(not_run(format!(
            "cannot write the round ledger {}: {error}",
            write.path.display()
        )));
    }
    found.rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_suite_commands_are_recognized() {
        assert!(is_test_command("cargo test --workspace"));
        assert!(is_test_command("rtk cargo test -p a"));
        assert!(!is_test_command("cargo clippy --workspace"));
        assert!(!is_test_command("cargo fmt --check"));
        assert!(!is_test_command("node tools/writing/check.mjs --required"));
    }

    #[test]
    fn only_lockfile_or_toolchain_changes_trigger_the_whole_suite() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(full_suite_trigger(&["crates/core/src/lib.rs".into()]).is_none());
        for path in [
            "Cargo.lock",
            "rust-toolchain.toml",
            "rust-toolchain",
            "sub/Cargo.lock",
        ] {
            let trigger = full_suite_trigger(&[path.into()]).unwrap();
            assert!(trigger.contains(path), "{trigger}");
        }
    }

    #[test]
    fn full_suite_trigger_ignores_member_cargo_toml() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for path in [
            "crates/cli/Cargo.toml",
            "sub/Cargo.toml",
            "crates/x/.cargo/config.toml",
            "docs/Cargo.toml.md",
        ] {
            assert!(full_suite_trigger(&[path.into()]).is_none(), "{path}");
        }
    }

    #[test]
    fn full_suite_trigger_matches_root_cargo_toml_and_cargo_config() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for path in ["Cargo.toml", ".cargo/config", ".cargo/config.toml"] {
            let trigger = full_suite_trigger(&[path.into(), "docs/a.md".into()]).unwrap();
            assert_eq!(
                trigger,
                format!("workspace manifest or cargo config changed: {path}")
            );
        }
        let lock = full_suite_trigger(&["Cargo.lock".into()]).unwrap();
        assert_eq!(lock, "Cargo.lock or toolchain changed: Cargo.lock");
    }

    #[test]
    fn full_suite_trigger_joins_both_reasons() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let trigger = full_suite_trigger(&[
            "Cargo.toml".into(),
            "Cargo.lock".into(),
            ".cargo/config.toml".into(),
        ])
        .unwrap();
        assert_eq!(
            trigger,
            "Cargo.lock or toolchain changed: Cargo.lock; \
             workspace manifest or cargo config changed: Cargo.toml, .cargo/config.toml"
        );
    }

    /// Test units get the rustup toolchain that cargo would pass, so a test
    /// with its own HOME can still run rustc.
    #[test]
    fn whole_suite_units_get_the_rustup_toolchain() {
        let repo = std::env::current_dir().unwrap();
        let environment = toolchain_environment(&repo);
        let sysroot = Command::new("rustc")
            .args(["--print", "sysroot"])
            .output()
            .unwrap();
        let sysroot = PathBuf::from(String::from_utf8_lossy(&sysroot.stdout).trim());
        if sysroot
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "toolchains")
        {
            let toolchain = environment
                .iter()
                .find(|(key, _)| *key == "RUSTUP_TOOLCHAIN");
            assert_eq!(toolchain.map(|(_, v)| v.as_os_str()), sysroot.file_name());
            assert!(environment.iter().any(|(key, _)| *key == "RUSTUP_HOME"));
        }
    }

    const EVIDENCE_FINALIZE_PROMPT: &str = ".dev/plans/fix-one.prompt.md";

    /// A repo with one run record of one task. Each recorded unit depends on one
    /// package tree and has its entry in the shared evidence index.
    struct EvidenceFinalizeRepo {
        temp: tempfile::TempDir,
        task: String,
        entries: Vec<PathBuf>,
    }

    impl EvidenceFinalizeRepo {
        fn evidence_finalize_commit(&self, path: &str, text: &str) -> String {
            let root = self.temp.path();
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
            git(root, &["add", "--", path]).unwrap();
            git(
                root,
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
                    path,
                ],
            )
            .unwrap();
            git(root, &["rev-parse", "HEAD"]).unwrap().trim().to_owned()
        }

        fn evidence_finalize_query(&self, head: &str) -> Result<(), String> {
            head_bound_result(
                self.temp.path(),
                Path::new(EVIDENCE_FINALIZE_PROMPT),
                &self.task,
                head,
            )
        }

        fn evidence_finalize_task_dirs(&self) -> Vec<String> {
            std::fs::read_dir(self.temp.path().join(".dev/pipeline/fix-one"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }
    }

    fn evidence_finalize_repo(packages: &[&str]) -> EvidenceFinalizeRepo {
        use super::super::test_evidence::{
            evidence_environment, evidence_identity, EvidenceInput, SCAN_RULE_VERSION,
        };
        use super::super::test_evidence_index::{index_dir, index_write, Origin, Written};

        let temp = tempfile::tempdir().unwrap();
        git(temp.path(), &["init", "-q"]).unwrap();
        let mut repo = EvidenceFinalizeRepo {
            temp,
            task: format!("{}-{:02}", 'T', 1),
            entries: Vec::new(),
        };
        for package in packages {
            repo.evidence_finalize_commit(&format!("crates/{package}/source.txt"), "one\n");
        }
        let prompt = "# Plan\n\n## Requirements\n\n- one\n";
        let head = repo.evidence_finalize_commit(EVIDENCE_FINALIZE_PROMPT, prompt);
        let root = repo.temp.path().to_path_buf();
        let tree = git(&root, &["rev-parse", "HEAD^{tree}"]).unwrap();
        let toolchain = read_toolchain_identity(&root).unwrap().digest;
        let run = root.join("run-dir/run.json");
        let mut units = Vec::new();
        for (index, package) in packages.iter().enumerate() {
            let key = format!("{index}").repeat(64);
            let path = format!("crates/{package}");
            let oid = git(&root, &["rev-parse", &format!("HEAD:{path}")]).unwrap();
            let mut inputs = vec![EvidenceInput {
                kind: "package-tree".into(),
                path,
                oid: oid.trim().to_owned(),
            }];
            inputs.extend(evidence_environment(std::env::vars()).into_iter().map(
                |(name, value)| EvidenceInput {
                    kind: "env".into(),
                    path: name,
                    oid: format!("set:{value}"),
                },
            ));
            let listed: Vec<Value> = inputs
                .iter()
                .map(|input| json!({"kind":input.kind,"path":input.path,"oid":input.oid}))
                .collect();
            let evidence = json!({"identity":evidence_identity(&key, &inputs, None),
                "unit_key":{"package":package},"unit_key_digest":key,"inputs":listed,
                "exclusions":[],"input_coverage":"established","commit_bound":false,
                "scan_rule_version":SCAN_RULE_VERSION,"tested_commit":head,
                "tested_tree":tree.trim(),"build_id":"build-one","binary_hash":"binary-one",
                "toolchain_identity":toolchain});
            let unit_id = format!("u-{package}");
            let written = index_write(
                &index_dir(&root).unwrap(),
                &evidence,
                "passed",
                &Origin {
                    run_record: &run,
                    unit_id: &unit_id,
                    record_time: "2026-01-01T00:00:00.000Z",
                    stdout: "",
                    stderr: "",
                },
            )
            .unwrap();
            let Written::Created(entry) = written else {
                panic!("no index entry: {written:?}");
            };
            repo.entries.push(entry);
            units.push(json!({"unit_id":unit_id,"status":"passed","evidence":evidence}));
        }
        let record = json!({"task":repo.task,"selection":[],"issues":[],"units":units,
            "contract_digest":pipeline::task_spec::immutable_task_digest(prompt)});
        std::fs::create_dir_all(run.parent().unwrap()).unwrap();
        std::fs::write(&run, record.to_string()).unwrap();
        let directory = root.join(".dev/pipeline/fix-one").join(&repo.task);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(FINALIZE_RUN_POINTER),
            json!({"run":run}).to_string(),
        )
        .unwrap();
        repo
    }

    #[test]
    fn evidence_finalize_plans_only_commit_keeps_the_task_reused() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = evidence_finalize_repo(&["alpha"]);
        let later = repo.evidence_finalize_commit(".dev/plans/note.md", "later\n");
        assert_eq!(repo.evidence_finalize_query(&later), Ok(()));
    }

    #[test]
    fn evidence_finalize_changed_input_lists_the_unit_key_and_reason() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = evidence_finalize_repo(&["alpha"]);
        let later = repo.evidence_finalize_commit("crates/alpha/source.txt", "two\n");
        assert_eq!(
            repo.evidence_finalize_query(&later).unwrap_err(),
            format!(
                "unit-miss: unit u-alpha key {} reason input-changed",
                json!({"package":"alpha"})
            )
        );
    }

    #[test]
    fn finalize_zero_units_removing_the_last_miss_adds_no_zero_unit_reason() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = evidence_finalize_repo(&["alpha"]);
        let later = repo.evidence_finalize_commit("crates/alpha/source.txt", "two\n");
        let reason = repo.evidence_finalize_query(&later).unwrap_err();
        assert!(reason.starts_with("unit-miss: unit u-alpha "), "{reason}");
        assert!(!reason.contains("no-evidence-units"), "{reason}");
        assert!(!reason.contains("not queried"), "{reason}");
        assert_eq!(
            repo.evidence_finalize_task_dirs(),
            std::slice::from_ref(&repo.task)
        );
    }

    #[test]
    fn evidence_finalize_every_missed_unit_is_listed_and_the_scratch_copy_removed() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = evidence_finalize_repo(&["alpha", "beta", "gamma"]);
        repo.evidence_finalize_commit("crates/alpha/source.txt", "two\n");
        let later = repo.evidence_finalize_commit("crates/gamma/source.txt", "two\n");
        let reason = repo.evidence_finalize_query(&later).unwrap_err();
        assert_eq!(reason.matches("unit-miss").count(), 2, "{reason}");
        assert!(
            reason.contains("unit u-alpha ") && reason.contains("unit u-gamma "),
            "{reason}"
        );
        assert!(!reason.contains("u-beta"), "{reason}");
        assert!(!reason.contains("not queried"), "{reason}");
        assert_eq!(
            repo.evidence_finalize_task_dirs(),
            std::slice::from_ref(&repo.task)
        );
    }

    #[test]
    fn evidence_finalize_rewritten_index_entry_reports_record_corrupt() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = evidence_finalize_repo(&["alpha"]);
        let head = git(repo.temp.path(), &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(repo.evidence_finalize_query(head.trim()), Ok(()));
        let text = std::fs::read_to_string(&repo.entries[0]).unwrap();
        assert!(text.contains("build-one"), "{text}");
        std::fs::write(&repo.entries[0], text.replace("build-one", "build-two")).unwrap();
        let reason = repo.evidence_finalize_query(head.trim()).unwrap_err();
        assert!(reason.ends_with("reason record-corrupt"), "{reason}");
    }

    #[test]
    fn evidence_finalize_task_without_a_run_record_states_no_run_record() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            head_bound_result(
                temp.path(),
                Path::new(EVIDENCE_FINALIZE_PROMPT),
                &format!("{}-{:02}", 'T', 1),
                "head",
            ),
            Err("no-run-record".to_owned())
        );
    }

    #[test]
    fn evidence_finalize_receipt_text_names_the_query_for_reused_and_rerun_tasks() {
        let text = ScopedTests {
            reused_tasks: vec!["first: cargo test -p core".into()],
            rerun_tasks: vec!["second: no-run-record".into()],
            ..ScopedTests::default()
        }
        .describe();
        assert!(
            text.contains("the task-level evidence query passed on the HEAD tree, for [first: cargo test -p core]"),
            "{text}"
        );
        assert!(
            text.contains("the query did not pass, for [second: no-run-record]"),
            "{text}"
        );
    }

    const ROUND_ONE_PROMPT: &str = ".dev/plans/round-one.prompt.md";

    fn round_one_write(root: &Path, path: &str, text: &str) {
        let target = root.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, text).unwrap();
    }

    fn round_one_commit(root: &Path) -> String {
        git(root, &["add", "-A"]).unwrap();
        git(
            root,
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
                "--allow-empty",
                "-m",
                "change",
            ],
        )
        .unwrap();
        git(root, &["rev-parse", "HEAD"]).unwrap().trim().to_owned()
    }

    /// A workspace of three packages, where app depends on core. Returns the base commit.
    fn round_one_repo() -> (tempfile::TempDir, String) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "-q"]).unwrap();
        round_one_write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
        );
        for (name, dependency) in [
            ("core", ""),
            ("app", "core = { path = \"../core\" }\n"),
            ("other", ""),
        ] {
            round_one_write(
                root,
                &format!("crates/{name}/Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{dependency}"),
            );
            round_one_write(
                root,
                &format!("crates/{name}/src/lib.rs"),
                concat!("#[test]\n", "fn", " marker() {}\n"),
            );
        }
        round_one_write(root, ".gitignore", "target/\nCargo.lock\n.dev/pipeline/\n");
        round_one_write(root, ".dev/project.md", "# Project\n");
        let base = round_one_commit(root);
        (temp, base)
    }

    fn round_one_plan(root: &Path, prompt_text: &str, base: &str, head: &str) -> PlannedTests {
        plan_tests(
            root,
            Path::new(ROUND_ONE_PROMPT),
            prompt_text,
            Some(base),
            Some(head),
            None,
        )
        .unwrap()
    }

    fn round_one_commands(planned: &PlannedTests) -> Vec<(&str, &str)> {
        planned
            .selection
            .units
            .iter()
            .map(|unit| (unit.id.as_str(), unit.command.as_str()))
            .collect()
    }

    fn round_one_details(planned: &PlannedTests) -> Vec<String> {
        planned
            .selection
            .issues
            .iter()
            .map(|issue| format!("{} {:?}", issue.kind.as_str(), issue.detail))
            .collect()
    }

    #[test]
    fn round_one_selection_unions_affected_and_declared_units() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (temp, base) = round_one_repo();
        let root = temp.path();
        round_one_write(
            root,
            "crates/core/src/lib.rs",
            concat!(
                "pub ",
                "fn",
                " changed() {}\n#[test]\n",
                "fn",
                " marker() {}\n"
            ),
        );
        let head = round_one_commit(root);
        let prompt = format!("## Tasks\n\n- [x] {}-{:02} \u{2014} change\n  - **Acceptance**: `cargo test -p other --lib marker` and `cargo test -p core --lib`\n", 'T', 1);
        let planned = round_one_plan(root, &prompt, &base, &head);
        assert_eq!(
            round_one_commands(&planned),
            [
                ("unit-001", "cargo test -p app --lib"),
                ("unit-002", "cargo test -p core --lib"),
                ("unit-003", "cargo test -p other --lib marker"),
            ]
        );
        assert!(
            planned.selection.issues.is_empty(),
            "{:?}",
            round_one_details(&planned)
        );
        assert_eq!(planned.summary.rerun_tasks.len(), 1);
        assert_eq!(planned.test_units().count, 3);
        assert_eq!(
            planned.test_units(),
            round_one_plan(root, &prompt, &base, &head).test_units()
        );
    }

    #[test]
    fn round_one_selection_drops_command_units_and_document_gaps() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (temp, base) = round_one_repo();
        let root = temp.path();
        // A diff of documents only, in a repo without a documentation config.
        round_one_write(root, "README.md", "docs\n");
        let documents = round_one_commit(root);
        let planned = round_one_plan(root, "", &base, &documents);
        assert!(planned.selection.units.is_empty());
        assert!(
            planned.selection.issues.is_empty(),
            "{:?}",
            round_one_details(&planned)
        );
        // A change of the documentation checks.
        round_one_write(root, "README.md", "more docs\n");
        round_one_write(root, "tools/writing/check.mjs", "// check\n");
        let checks = round_one_commit(root);
        let planned = round_one_plan(root, "", &documents, &checks);
        assert!(
            planned.selection.issues.is_empty(),
            "{:?}",
            round_one_details(&planned)
        );

        let command = SelectionUnit {
            id: "unit-001".into(),
            kind: UnitKind::Command,
            package: None,
            selector: String::new(),
            filter: None,
            harness: Vec::new(),
            command: "node check.mjs".into(),
            bound_commit: None,
            reason: "documentation".into(),
        };
        let mut selection = Selection::default();
        selection.units.push(command);
        selection
            .issues
            .push(issue_from_text("scope-gap: another problem"));
        let planned = finalize_planned_tests(
            (&base, &checks),
            selection,
            &[],
            (Vec::new(), Vec::new()),
            ScopedTests::default(),
            PlanInputs::default(),
        );
        assert!(planned.selection.units.is_empty());
        assert_eq!(planned.selection.issues.len(), 1);
        assert_eq!(
            planned.selection.issues[0].detail.as_deref(),
            Some("another problem")
        );
    }

    #[test]
    fn round_one_selection_skips_unclassified_paths() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (temp, base) = round_one_repo();
        let root = temp.path();
        round_one_write(
            root,
            "crates/other/src/lib.rs",
            concat!(
                "pub ",
                "fn",
                " changed() {}\n#[test]\n",
                "fn",
                " marker() {}\n"
            ),
        );
        round_one_write(root, "notes.txt", "notes\n");
        let head = round_one_commit(root);
        let planned = round_one_plan(root, "", &base, &head);
        assert!(
            planned.selection.issues.is_empty(),
            "{:?}",
            round_one_details(&planned)
        );
        assert_eq!(
            round_one_commands(&planned),
            [("unit-001", "cargo test -p other --lib")]
        );
        assert!(
            planned
                .summary
                .describe()
                .contains("unclassified paths skipped [notes.txt]"),
            "{}",
            planned.summary.describe()
        );
    }

    #[test]
    fn round_one_selection_skips_the_empty_selection_gap_with_unclassified_paths() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (temp, base) = round_one_repo();
        let root = temp.path();
        round_one_write(root, "notes.txt", "notes\n");
        let head = round_one_commit(root);
        let planned = round_one_plan(root, "", &base, &head);
        assert!(planned.selection.units.is_empty());
        assert!(
            planned.selection.issues.is_empty(),
            "{:?}",
            round_one_details(&planned)
        );
        assert!(planned.summary.skipped_paths.contains("notes.txt"));

        let empty = issue_from_text("scope-gap: empty required selection after removals");
        let mut skipped = BTreeSet::new();
        assert_eq!(finalize_map_issues(vec![empty], &mut skipped).len(), 1);
    }

    #[test]
    fn round_one_selection_is_empty_for_a_dev_only_diff() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (temp, base) = round_one_repo();
        let root = temp.path();
        round_one_write(root, ".dev/state.md", "state\n");
        let head = round_one_commit(root);
        let planned = round_one_plan(root, "", &base, &head);
        assert!(planned.selection.units.is_empty());
        assert!(
            planned.selection.issues.is_empty(),
            "{:?}",
            round_one_details(&planned)
        );
    }

    fn engine_result_unit(id: &str, package: &str) -> SelectionUnit {
        let mut unit = SelectionUnit::test(package, "--lib", None, &[], &[], "changed");
        unit.id = id.into();
        unit
    }

    fn engine_result_input(selection: Vec<SelectionUnit>, statuses: &[(&str, &str)]) -> RunInput {
        RunInput {
            run_id: "run-1".into(),
            args: super::super::test_engine::TestRunArgs {
                mode: RunMode::Affected,
                prompt: None,
                task: None,
                base: None,
                head: None,
                previous: None,
            },
            base: None,
            head: None,
            tree: None,
            stages: Vec::new(),
            selection,
            units: statuses
                .iter()
                .map(|(id, status)| super::super::test_engine::UnitResult {
                    unit_id: (*id).into(),
                    admission_seq: 0,
                    start: String::new(),
                    end: String::new(),
                    status: (*status).into(),
                    elapsed_ms: 0,
                    build_id: None,
                    stdout: String::new(),
                    stderr: String::new(),
                })
                .collect(),
            cases: BTreeMap::new(),
            issues: Vec::new(),
            notes: Vec::new(),
            selection_base: None,
            build: None,
            evidence: BTreeMap::new(),
            citations: BTreeMap::new(),
            misses: BTreeMap::new(),
            contract_digest: None,
            build_skipped: false,
            task_contract_digest: None,
            carried: Default::default(),
        }
    }

    #[test]
    fn engine_result_timeout_is_a_failure_with_split_advice() {
        let input = engine_result_input(
            vec![engine_result_unit("unit-001", "core")],
            &[("unit-001", "timeout")],
        );
        let issue = Issue {
            kind: IssueKind::Timeout,
            unit_id: Some("unit-001".into()),
            path: None,
            symbol: None,
            detail: None,
        };
        let found = engine_result_rows(&input, Path::new("runs/run.json"), &[issue], None);
        assert_eq!(found.rows.len(), 1, "{:?}", found.rows);
        assert_eq!(found.rows[0].state, CheckState::Fail);
        let summary = &found.rows[0].summary;
        assert!(
            summary.contains("unit unit-001; engine issue kind timeout")
                && summary.contains("exceeded 300 seconds and must be split")
                && summary.contains("stdout.log"),
            "{summary}"
        );
        assert_eq!(found.failed_units.len(), 1);
    }

    #[test]
    fn engine_result_cited_unit_names_the_original_commit() {
        let mut input = engine_result_input(
            vec![engine_result_unit("unit-001", "core")],
            &[("unit-001", "passed")],
        );
        input.citations.insert(
            "unit-001".into(),
            json!({"original_tested_commit":"commit-one"}),
        );
        let found = engine_result_rows(&input, Path::new("runs/run.json"), &[], None);
        assert_eq!(found.rows.len(), 1, "{:?}", found.rows);
        assert_eq!(found.rows[0].state, CheckState::Pass);
        let summary = &found.rows[0].summary;
        assert!(
            summary.contains("0 passed, 1 cited")
                && summary.contains(
                    "cited unit-001 `cargo test -p core --lib` originally tested at commit-one"
                ),
            "{summary}"
        );
    }

    #[test]
    fn engine_result_maps_blocker_names() {
        let both = || {
            engine_result_input(
                vec![
                    engine_result_unit("unit-001", "core"),
                    engine_result_unit("unit-002", "app"),
                ],
                &[("unit-001-1", "failed"), ("unit-002", "failed")],
            )
        };
        for (trigger, name) in [
            (None, "BLOCKER finalize-scoped-test-failed"),
            (Some("Cargo.lock"), "BLOCKER finalize-full-suite-failed"),
        ] {
            let found = engine_result_rows(&both(), Path::new("runs/run.json"), &[], trigger);
            let (list, rows): (Vec<_>, Vec<_>) = found
                .rows
                .iter()
                .partition(|row| row.name == "finalize-failure-list");
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert!(
                rows.iter().all(|row| row.summary.starts_with(name)),
                "{rows:?}"
            );
            assert_eq!(list.len(), 1);
            assert!(
                list[0]
                    .summary
                    .starts_with("BLOCKER finalize-scoped-tests-failed: 2 failure(s)"),
                "{}",
                list[0].summary
            );
        }
        let one = engine_result_input(
            vec![engine_result_unit("unit-001", "core")],
            &[("unit-001", "failed")],
        );
        let found = engine_result_rows(&one, Path::new("runs/run.json"), &[], None);
        assert_eq!(found.rows.len(), 1, "{:?}", found.rows);
    }

    const LEDGER_TOOLCHAIN: &str = "toolchain-one";

    fn rounds_test_issue(kind: &str, detail: &str) -> LedgerIssue {
        LedgerIssue {
            kind: kind.into(),
            path: None,
            symbol: None,
            detail: Some(detail.into()),
        }
    }

    /// A recorded round at the head `head-<number>` with `failed` failed units.
    fn ledger_round(number: u32, failed: usize, full_request: bool) -> RoundRecord {
        RoundRecord {
            number,
            head: format!("head-{number}"),
            toolchain: LEDGER_TOOLCHAIN.into(),
            full_request,
            failed: (0..failed)
                .map(|index| engine_result_unit(&format!("unit-{index}"), "core"))
                .collect(),
            issues: Vec::new(),
            merge_gate: None,
            review: None,
            reviews: BTreeMap::new(),
            value: Value::Null,
        }
    }

    /// A recorded round as the ledger holds it, without a review.
    fn unified_rounds_value(number: u32, head: &str) -> Value {
        json!({"round":number,"head":head,"toolchain":LEDGER_TOOLCHAIN,"full_request":false,
            "units":[],"failed_units":[],"issues":[],
            "test_units":{"count":0,"sha256":"digest"},"test_reason":"recorded","rows":[]})
    }

    fn unified_rounds_claims_issue() -> LedgerIssue {
        LedgerIssue {
            kind: IssueKind::ClaimsTable.as_str().into(),
            path: Some(".dev/plans/round-one.claims.md".into()),
            symbol: None,
            detail: Some("README.md:1: changed line is not registered".into()),
        }
    }

    /// `count` rounds without a failure, whose last one has the review `verdict` and `rows`.
    fn unified_rounds_reviewed(count: u32, verdict: &str, rows: &[&str]) -> RoundLedger {
        let mut rounds = ledger_rounds(count, 0)?;
        if let Some(last) = rounds.last_mut() {
            last.review = Some(RoundReview {
                verdict: verdict.into(),
                unresolved: rows.iter().map(|row| (*row).to_owned()).collect(),
            });
        }
        Ok(rounds)
    }

    #[test]
    fn unified_rounds_review_reads_back_from_the_ledger() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ledger.json");
        let rows = ["C2".to_owned(), "C5".to_owned()];
        let first = unified_rounds_value(1, "head-1");
        rounds_write(
            &path,
            std::slice::from_ref(&first),
            unified_rounds_value(2, "head-2"),
        )
        .unwrap();
        record_round_review(&path, None, "plan", "head-2", "REVISE", &rows, || Ok(true)).unwrap();
        let rounds = rounds_read(&path).unwrap();
        assert_eq!(rounds[0].value, first);
        assert_eq!(
            rounds[1].review,
            Some(RoundReview {
                verdict: "REVISE".into(),
                unresolved: rows.to_vec(),
            })
        );
        record_round_review(&path, None, "plan", "head-1", "PASS", &[], || Ok(true)).unwrap();
        record_round_review(&path, None, "plan", "head-2", "PASS", &[], || Ok(true)).unwrap();
        let rounds = rounds_read(&path).unwrap();
        assert_eq!(rounds.len(), 2);
        for round in &rounds {
            let review = round.review.as_ref().unwrap();
            assert_eq!(review.verdict, "PASS");
            assert!(review.unresolved.is_empty());
        }
        let before = std::fs::read(&path).unwrap();
        let verdict =
            record_round_review(&path, None, "plan", "head-2", "revise", &rows, || Ok(true))
                .unwrap_err();
        assert!(
            verdict.contains("unknown finalize review verdict"),
            "{verdict}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn unified_review_a_head_without_a_round_opens_one_up_to_the_limit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("gal").join("ledger.json");
        let rows = ["C1".to_owned()];
        for number in 1..=ROUNDS_LIMIT {
            let head = format!("head-{number}");
            record_round_review(&path, None, "plan", &head, "REVISE", &rows, || Ok(true)).unwrap();
            let rounds = rounds_read(&path).unwrap();
            assert_eq!(rounds.len(), number as usize);
            assert_eq!(rounds[number as usize - 1].head, head);
            assert_eq!(
                rounds[number as usize - 1]
                    .review
                    .as_ref()
                    .unwrap()
                    .unresolved,
                rows
            );
            // The opened round replays at its HEAD with any toolchain.
            let ledger = Ok(rounds);
            assert_eq!(ledger_step(&ledger, &head, true), RoundStep::Replay(number));
        }
        let before = std::fs::read(&path).unwrap();
        // A HEAD whose round the gate still has to run, or cannot decide, gets none.
        let fresh = temp.path().join("fresh.json");
        let refused =
            record_round_review(&fresh, None, "plan", "head-1", "PASS", &[], || Ok(false))
                .unwrap_err();
        assert!(
            refused.contains("run full-mode gal finalize-check"),
            "{refused}"
        );
        let unknown = record_round_review(&fresh, None, "plan", "head-1", "PASS", &[], || {
            Err("no base".into())
        })
        .unwrap_err();
        assert_eq!(unknown, "no base");
        assert!(!fresh.exists());
        let full = record_round_review(&path, None, "plan", "head-4", "PASS", &[], || Ok(true))
            .unwrap_err();
        assert!(full.contains("cannot open another one"), "{full}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        record_round_review(&path, None, "plan", "head-3", "PASS", &[], || Ok(true)).unwrap();
        assert_eq!(rounds_read(&path).unwrap().len(), ROUNDS_LIMIT as usize);
    }

    #[test]
    fn unified_rounds_a_rewritten_round_keeps_its_review() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ledger.json");
        rounds_write(&path, &[], unified_rounds_value(1, "head-1")).unwrap();
        record_round_review(
            &path,
            None,
            "plan",
            "head-1",
            "REVISE",
            &["C1".to_owned()],
            || Ok(true),
        )
        .unwrap();
        let mut again = unified_rounds_value(1, "head-1");
        rounds_keep_review(&path, &mut again);
        assert_eq!(
            again["review"],
            json!({"verdict":"REVISE","unresolved":["C1"],"head":"head-1"})
        );
        for mut other in [
            unified_rounds_value(1, "head-2"),
            unified_rounds_value(2, "head-1"),
        ] {
            rounds_keep_review(&path, &mut other);
            assert!(other.get("review").is_none(), "{other}");
        }
    }

    /// Writes a shared ledger of the plans a and b with `count` rounds and returns its path.
    fn rounds_reviews_ledger(dir: &Path, count: u32) -> PathBuf {
        let path = dir.join("shared").join("ledger.json");
        let plans = ["a".to_owned(), "b".to_owned()];
        let earlier: Vec<Value> = (1..count)
            .map(|number| unified_rounds_value(number, &format!("head-{number}")))
            .collect();
        let last = unified_rounds_value(count, &format!("head-{count}"));
        rounds_write_plans(&path, Some(&plans), &earlier, last).unwrap();
        path
    }

    fn rounds_reviews_record(path: &Path, scope: &str, head: &str, verdict: &str, rows: &[&str]) {
        let plans = ["a".to_owned(), "b".to_owned()];
        let rows: Vec<String> = rows.iter().map(|row| (*row).to_owned()).collect();
        record_round_review(path, Some(&plans), scope, head, verdict, &rows, || Ok(true)).unwrap();
    }

    #[test]
    fn rounds_reviews_keep_each_member() {
        let temp = tempfile::tempdir().unwrap();
        let path = rounds_reviews_ledger(temp.path(), 1);
        rounds_reviews_record(&path, "a", "head-1", "REVISE", &["C1"]);
        rounds_reviews_record(&path, "b", "head-1", "PASS", &[]);
        let round = &rounds_read(&path).unwrap()[0];
        assert_eq!(round.reviews["a"].verdict, "REVISE");
        assert_eq!(round.reviews["a"].unresolved, ["C1"]);
        assert_eq!(round.reviews["b"].verdict, "PASS");
        assert!(round.review.is_none(), "{:?}", round.value);
        // A later review of one member replaces only its own entry.
        rounds_reviews_record(&path, "b", "head-1", "REVISE", &["C2"]);
        let round = &rounds_read(&path).unwrap()[0];
        assert_eq!(round.reviews["a"].unresolved, ["C1"]);
        assert_eq!(round.reviews["b"].unresolved, ["C2"]);
        // A rewritten round of the same HEAD keeps the whole object.
        let mut again = unified_rounds_value(1, "head-1");
        rounds_keep_review(&path, &mut again);
        assert_eq!(again["reviews"], round.value["reviews"]);
        // A ledger of one plan still uses the review field.
        let single = temp.path().join("single.json");
        record_round_review(&single, None, "a", "head-1", "PASS", &[], || Ok(true)).unwrap();
        let round = &rounds_read(&single).unwrap()[0];
        assert!(round.review.is_some() && round.reviews.is_empty());
    }

    #[test]
    fn rounds_reviews_any_revise_forces_the_next_round() {
        let temp = tempfile::tempdir().unwrap();
        let path = rounds_reviews_ledger(temp.path(), 1);
        rounds_reviews_record(&path, "a", "head-1", "PASS", &[]);
        rounds_reviews_record(&path, "b", "head-1", "PASS", &[]);
        let ledger = Ok(rounds_read(&path).unwrap());
        assert_eq!(ledger_step(&ledger, "head-new", true), RoundStep::NoRound);
        // The revision of one member opens a round although the selection is empty.
        rounds_reviews_record(&path, "b", "head-1", "REVISE", &[]);
        let ledger = Ok(rounds_read(&path).unwrap());
        assert_eq!(ledger_step(&ledger, "head-new", true), RoundStep::New(2));
        assert_eq!(ledger_step(&ledger, "head-1", true), RoundStep::Replay(1));
    }

    #[test]
    fn rounds_reviews_room_counts_shared_rounds() {
        let temp = tempfile::tempdir().unwrap();
        let path = rounds_reviews_ledger(temp.path(), ROUNDS_LIMIT);
        let before = std::fs::read(&path).unwrap();
        // The rounds of every member fill the one ledger, so a new HEAD gets no review round.
        let full = rounds_review_room(&path, "head-new", || Ok(true)).unwrap_err();
        assert!(full.contains("cannot open another one"), "{full}");
        assert!(rounds_review_room(&path, "head-1", || Ok(true)).is_ok());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let short = rounds_reviews_ledger(&temp.path().join("short"), ROUNDS_LIMIT - 1);
        assert!(rounds_review_room(&short, "head-new", || Ok(true)).is_ok());
    }

    #[test]
    fn rounds_reviews_exhausted_message_names_each_scope() {
        let temp = tempfile::tempdir().unwrap();
        let path = rounds_reviews_ledger(temp.path(), ROUNDS_LIMIT);
        let head = format!("head-{ROUNDS_LIMIT}");
        rounds_reviews_record(&path, "a", &head, "REVISE", &["C1"]);
        rounds_reviews_record(&path, "b", &head, "REVISE", &[]);
        let rounds = rounds_read(&path).unwrap();
        let message = rounds_exhausted_message(&rounds, &path);
        assert!(message.contains("a: review row C1"), "{message}");
        assert!(message.contains("b: review verdict REVISE"), "{message}");
    }

    #[test]
    fn unified_rounds_revision_or_claims_failure_advances_with_an_empty_selection() {
        for count in [1, 2] {
            let mut claims = ledger_rounds(count, 0).unwrap();
            claims[count as usize - 1].issues = vec![unified_rounds_claims_issue()];
            for ledger in [
                unified_rounds_reviewed(count, "REVISE", &["C1"]),
                unified_rounds_reviewed(count, "REVISE", &[]),
                Ok(claims),
            ] {
                assert_eq!(
                    ledger_step(&ledger, "head-new", true),
                    RoundStep::New(count + 1)
                );
                // The same HEAD still replays its round.
                assert_eq!(
                    ledger_step(&ledger, &format!("head-{count}"), true),
                    RoundStep::Replay(count)
                );
            }
        }
    }

    #[test]
    fn unified_rounds_a_pass_or_no_review_keeps_an_empty_selection_without_a_round() {
        for count in [1, 3] {
            let mut other = ledger_rounds(count, 1).unwrap();
            other[count as usize - 1].issues = vec![rounds_test_issue("scope-gap", "gap")];
            // Only the previous round counts, not an earlier revision or claims failure.
            if count > 1 {
                other[0].issues = vec![unified_rounds_claims_issue()];
                other[0].review = Some(RoundReview {
                    verdict: "REVISE".into(),
                    unresolved: Vec::new(),
                });
            }
            for ledger in [
                unified_rounds_reviewed(count, "PASS", &[]),
                ledger_rounds(count, 0),
                Ok(other),
            ] {
                assert_eq!(ledger_step(&ledger, "head-new", true), RoundStep::NoRound);
            }
        }
    }

    #[test]
    fn unified_rounds_round_three_opens_no_fourth_and_lists_everything_unresolved() {
        let mut claims = ledger_rounds(3, 0).unwrap();
        claims[2].issues = vec![unified_rounds_claims_issue()];
        for ledger in [unified_rounds_reviewed(3, "REVISE", &["C1"]), Ok(claims)] {
            for empty in [false, true] {
                assert_eq!(
                    ledger_step(&ledger, "head-new", empty),
                    RoundStep::Exhausted
                );
            }
        }
        let mut all = unified_rounds_reviewed(3, "REVISE", &["C1", "C3"]).unwrap();
        all[2].failed = vec![engine_result_unit("unit-007", "core")];
        all[2].issues = vec![unified_rounds_claims_issue()];
        let message = rounds_exhausted_message(&all, Path::new("ledger.json"));
        for expected in [
            "BLOCKER finalize-rounds-exhausted",
            "unit-007 `cargo test -p core --lib`",
            "review row C1",
            "review row C3",
            "claims-table .dev/plans/round-one.claims.md README.md:1: changed line is not registered",
        ] {
            assert!(message.contains(expected), "{expected}: {message}");
        }
        let unnamed = unified_rounds_reviewed(3, "REVISE", &[]).unwrap();
        let message = rounds_exhausted_message(&unnamed, Path::new("ledger.json"));
        assert!(
            message.contains("remaining failures: [review verdict REVISE]"),
            "{message}"
        );
    }

    #[test]
    fn unified_rounds_ledger_without_review_reads_and_decides_as_before() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ledger.json");
        rounds_write(&path, &[], unified_rounds_value(1, "head-1")).unwrap();
        let ledger = rounds_read(&path);
        assert_eq!(ledger.as_ref().unwrap()[0].review, None);
        assert_eq!(ledger_step(&ledger, "head-1", false), RoundStep::Replay(1));
        assert_eq!(ledger_step(&ledger, "head-2", true), RoundStep::NoRound);
        assert_eq!(ledger_step(&ledger, "head-2", false), RoundStep::New(2));
        for review in [json!(null), json!({"verdict":"REVISE"})] {
            let mut value = unified_rounds_value(1, "head-1");
            value["review"] = review;
            rounds_write(&path, &[], value).unwrap();
            let step = ledger_step(&rounds_read(&path), "head-2", true);
            assert!(matches!(step, RoundStep::Invalid(_)), "{step:?}");
        }
    }

    #[test]
    fn unified_rounds_forced_round_with_an_empty_selection_runs_and_is_recorded() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (temp, base) = round_one_repo();
        let root = temp.path();
        let path = rounds_ledger_resolve(root, Path::new(ROUND_ONE_PROMPT), Some(""))
            .unwrap()
            .path;
        round_one_write(root, ".dev/state.md", "first\n");
        let gate = round_one_commit(root);
        let mut first = unified_rounds_value(1, &gate);
        first["toolchain"] = json!(read_toolchain_identity(root).unwrap().digest);
        rounds_write(&path, &[], first).unwrap();
        round_one_write(root, ".dev/state.md", "second\n");
        let head = round_one_commit(root);
        let without = round_one_plan(root, "", &base, &head);
        assert_eq!(without.round, None);
        record_round_review(
            &path,
            None,
            "plan",
            &gate,
            "REVISE",
            &["C1".to_owned()],
            || Ok(true),
        )
        .unwrap();
        let planned = round_one_plan(root, "", &base, &head);
        assert_eq!(planned.round, Some(2), "{}", planned.test_reason);
        assert!(planned.selection.units.is_empty());
        assert!(!planned.launches_nothing());
        let rows = run_planned_tests(root, Path::new(ROUND_ONE_PROMPT), planned);
        assert!(
            rows.len() == 1 && rows[0].state == CheckState::Pass,
            "{rows:?}"
        );
        let rounds = rounds_read(&path).unwrap();
        assert_eq!(rounds.len(), 2);
        assert_eq!(rounds[1].value["rows"][0]["passed"], true);
        assert_eq!(rounds[1].head, head);
        assert_eq!(rounds[0].review.as_ref().unwrap().unresolved, ["C1"]);
        assert_eq!(rounds[1].review, None);
        let replay = round_one_plan(root, "", &base, &head);
        assert_eq!(replay.round, Some(2));
        assert!(replay.launches_nothing());
    }

    #[test]
    fn unified_rounds_a_unit_that_the_claims_table_adds_is_in_the_round_units() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (temp, _) = round_one_repo();
        let root = temp.path();
        round_one_write(root, "README.md", "The tool marks packages.\n");
        round_one_write(
            root,
            ".dev/plans/round-one.claims.md",
            "| ID | Document | Claim | Code | Proof |\n| --- | --- | --- | --- | --- |\n| C1 | README.md:1-1 | The tool marks packages. | crates/other/src/lib.rs | test: other marker |\n",
        );
        let base = round_one_commit(root);
        round_one_write(
            root,
            "crates/core/src/lib.rs",
            concat!("#[test]\n", "fn", " changed() {}\n"),
        );
        let head = round_one_commit(root);
        let planned = round_one_plan(root, "", &base, &head);
        let digest = planned.test_units();
        let commands: Vec<String> = planned
            .selection
            .units
            .iter()
            .map(|unit| unit.command.clone())
            .collect();
        assert!(
            !commands.is_empty() && !commands.iter().any(|command| command.contains("other")),
            "{commands:?}"
        );
        let rows = run_planned_tests(root, Path::new(ROUND_ONE_PROMPT), planned);
        assert!(
            rows.iter().all(|row| row.state == CheckState::Pass),
            "{rows:?}"
        );
        let path = rounds_ledger_resolve(root, Path::new(ROUND_ONE_PROMPT), Some(""))
            .unwrap()
            .path;
        let rounds = rounds_read(&path).unwrap();
        let recorded: Vec<&str> = rounds[0].value["units"]
            .as_array()
            .unwrap()
            .iter()
            .map(|unit| unit["command"].as_str().unwrap())
            .collect();
        assert_eq!(recorded.len(), commands.len() + 1, "{recorded:?}");
        assert!(
            recorded
                .iter()
                .any(|command| command.contains("other") && command.contains("marker")),
            "{recorded:?}"
        );
        assert_eq!(
            rounds[0].value["test_units"],
            json!({"count":digest.count,"sha256":digest.sha256})
        );
        assert_eq!(digest.count, commands.len());
        let replay = round_one_plan(root, "", &base, &head);
        assert_eq!(replay.test_units(), digest);
    }

    fn ledger_rounds(count: u32, failed: usize) -> RoundLedger {
        Ok((1..=count)
            .map(|number| ledger_round(number, failed, false))
            .collect())
    }

    /// The step for `head`, with an ancestor head, the recorded toolchain and no request.
    fn ledger_step(ledger: &RoundLedger, head: &str, empty: bool) -> RoundStep {
        rounds_decide(ledger, head, true, LEDGER_TOOLCHAIN, false, empty)
    }

    #[test]
    fn round_ledger_missing_starts_round_one() {
        let temp = tempfile::tempdir().unwrap();
        let ledger = rounds_read(&temp.path().join("none.json"));
        assert!(ledger.as_ref().is_ok_and(Vec::is_empty));
        assert_eq!(ledger_step(&ledger, "head", false), RoundStep::New(1));
    }

    #[test]
    fn round_ledger_same_key_replays() {
        for (count, failed) in [(1, 1), (2, 0), (3, 0)] {
            let head = format!("head-{count}");
            assert_eq!(
                ledger_step(&ledger_rounds(count, failed), &head, false),
                RoundStep::Replay(count)
            );
        }
    }

    #[test]
    fn round_ledger_toolchain_change_reruns_in_place() {
        for (count, failed) in [(1, 0), (2, 1), (3, 1)] {
            let ledger = ledger_rounds(count, failed);
            let head = format!("head-{count}");
            assert_eq!(
                rounds_decide(&ledger, &head, true, "toolchain-two", false, false),
                RoundStep::Rerun(count)
            );
        }
    }

    #[test]
    fn round_ledger_full_request_reruns_round_one_in_place() {
        let ledger = ledger_rounds(1, 0);
        assert_eq!(
            rounds_decide(&ledger, "head-1", true, LEDGER_TOOLCHAIN, true, false),
            RoundStep::Rerun(1)
        );
    }

    #[test]
    fn round_ledger_dropping_the_full_request_replays() {
        let ledger = Ok(vec![ledger_round(1, 1, true)]);
        assert_eq!(ledger_step(&ledger, "head-1", false), RoundStep::Replay(1));
    }

    #[test]
    fn round_ledger_later_rounds_ignore_the_full_request() {
        for count in [2, 3] {
            for request in [false, true] {
                let mut rounds: Vec<RoundRecord> = (1..=count)
                    .map(|number| ledger_round(number, 0, false))
                    .collect();
                rounds[count as usize - 1].full_request = !request;
                let head = format!("head-{count}");
                assert_eq!(
                    rounds_decide(&Ok(rounds), &head, true, LEDGER_TOOLCHAIN, request, false),
                    RoundStep::Replay(count)
                );
            }
        }
    }

    #[test]
    fn round_ledger_round_three_failure_on_same_head_is_exhausted() {
        assert_eq!(
            ledger_step(&ledger_rounds(3, 1), "head-3", false),
            RoundStep::Exhausted
        );
    }

    #[test]
    fn round_ledger_fourth_round_is_exhausted() {
        for failed in [0, 1] {
            assert_eq!(
                ledger_step(&ledger_rounds(3, failed), "head-4", false),
                RoundStep::Exhausted
            );
        }
        let path = Path::new("ledger.json");
        let message = rounds_exhausted_message(&ledger_rounds(3, 0).unwrap(), path);
        assert!(
            message.starts_with("BLOCKER finalize-rounds-exhausted")
                && message.contains("no failures remain")
                && message.contains("ledger=ledger.json")
                && message.contains("human intervention is required"),
            "{message}"
        );
        let message = rounds_exhausted_message(&ledger_rounds(3, 1).unwrap(), path);
        assert!(
            message.contains("remaining failures: [unit-0 `cargo test -p core --lib`]"),
            "{message}"
        );
    }

    #[test]
    fn round_ledger_unparsable_or_foreign_head_is_invalid() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ledger.json");
        for text in [
            "not json",
            "{\"version\":1,\"rounds\":[]}",
            "{\"version\":1,\"rounds\":[{}]}",
            "{\"version\":9}",
        ] {
            std::fs::write(&path, text).unwrap();
            let step = ledger_step(&rounds_read(&path), "head", false);
            assert!(matches!(step, RoundStep::Invalid(_)), "{text}: {step:?}");
        }
        let ledger = ledger_rounds(1, 0);
        let step = rounds_decide(&ledger, "head-2", false, LEDGER_TOOLCHAIN, false, false);
        assert!(matches!(step, RoundStep::Invalid(_)), "{step:?}");
        let message = rounds_invalid_message("cause", &path);
        assert!(
            message.starts_with("BLOCKER finalize-rounds-ledger-invalid: cause")
                && message.contains(&path.display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn round_ledger_empty_selection_adds_no_round() {
        let missing = Ok(Vec::new());
        assert_eq!(ledger_step(&missing, "head", true), RoundStep::NoRound);
        for count in [1, 3] {
            assert_eq!(
                ledger_step(&ledger_rounds(count, 0), "head-new", true),
                RoundStep::NoRound
            );
        }
    }

    #[test]
    fn round_ledger_rerun_keeps_uncovered_failures() {
        let original = [
            engine_result_unit("unit-001", "core"),
            engine_result_unit("unit-002", "app"),
        ];
        let selected = [engine_result_unit("unit-009", "core")];
        let kept = rounds_kept_failures(&original, &selected);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0].command, "cargo test -p app --lib");
    }

    #[test]
    fn round_ledger_unitless_issue_stays_failed_until_reclassified() {
        let previous = [rounds_test_issue("scope-gap", "whole crate")];
        let current = vec![
            issue_from_text("scope-gap: whole crate"),
            issue_from_text("scope-gap: another gap"),
        ];
        let kept = rounds_still_reported(&previous, current);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0].detail.as_deref(), Some("whole crate"));
        let current = vec![issue_from_text("scope-gap: another gap")];
        assert!(rounds_still_reported(&previous, current).is_empty());
    }

    #[test]
    fn round_ledger_failed_listing_reselects_units_without_a_result() {
        let mut input = engine_result_input(
            vec![
                engine_result_unit("unit-001", "core"),
                engine_result_unit("unit-002", "app"),
            ],
            &[("list-1", "failed"), ("unit-001-2", "failed")],
        );
        input.issues.push(Issue {
            kind: IssueKind::ListFailed,
            unit_id: Some("list-1".into()),
            path: None,
            symbol: None,
            detail: Some("listing failed".into()),
        });
        let found = engine_result_rows(&input, Path::new("runs/run.json"), &input.issues, None);
        let failed: Vec<&str> = found
            .failed_units
            .iter()
            .map(|unit| unit.id.as_str())
            .collect();
        assert_eq!(failed, ["unit-001", "unit-002"]);
        assert_eq!(found.unitless.len(), 1, "{:?}", found.rows);
        assert_eq!(found.unitless[0].kind, IssueKind::ListFailed);
    }

    #[test]
    fn rounds_members_fail_on_a_failed_listing_or_an_unreadable_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        // A listing that git cannot make is an error, not an empty set of plans.
        let error = rounds_plan_blobs(root, "HEAD").unwrap_err();
        assert!(error.contains("cannot list the plans of HEAD"), "{error}");
        // A prompt that cannot be read does not fall back to the default landing branch.
        let missing = root.join(".dev/plans/gone.prompt.md");
        let error = rounds_members(root, &missing, "gone", None).unwrap_err();
        assert!(error.contains("cannot read the prompt"), "{error}");
    }

    #[test]
    fn rounds_try_ancestor_fails_when_git_fails() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        // A failing git is an error, never "not an ancestor".
        let error = rounds_try_ancestor(root, "HEAD", "HEAD").unwrap_err();
        assert!(error.contains("git cannot compare"), "{error}");
        let error = rounds_try_ancestor(root, "--all", "HEAD").unwrap_err();
        assert!(error.contains("no commit ids"), "{error}");
    }

    #[test]
    fn rounds_repo_relative_keeps_the_real_path_of_the_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let inside = root.join("docs").join("x.prompt.md");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, "").unwrap();
        assert_eq!(rounds_repo_relative(root, &inside), "docs/x.prompt.md");
        assert_eq!(
            rounds_repo_relative(root, Path::new(".dev/plans/y.prompt.md")),
            ".dev/plans/y.prompt.md"
        );
    }

    #[test]
    fn round_ledger_replay_returns_recorded_selection_verbatim() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("gal").join("ledger.json");
        let write = RoundWrite {
            path: path.clone(),
            plans: None,
            earlier: Vec::new(),
            number: 1,
            toolchain: LEDGER_TOOLCHAIN.into(),
            full_request: false,
            kept: Vec::new(),
            merge: None,
        };
        let before = PlanRecord {
            head: "head-1".into(),
            trigger: Some("Cargo.lock or toolchain changed: Cargo.lock".into()),
            units: Vec::new(),
            digest: TestUnitDigest {
                count: 2,
                sha256: "digest".into(),
            },
            test_reason: "finalize round 1; reason  with spaces".into(),
        };
        let input = engine_result_input(
            vec![engine_result_unit("unit-001", "core")],
            &[("unit-001", "passed")],
        );
        let found = engine_result_rows(&input, Path::new("runs/run.json"), &[], None);
        let value = rounds_record(&write, &before, &found, Vec::new(), Path::new("run.json"));
        rounds_write(&path, &write.earlier, value).unwrap();
        let rounds = rounds_read(&path).unwrap();
        let replay = rounds_replay_plan("head-1", &rounds[0], &path);
        assert_eq!(replay.test_units(), before.digest);
        assert_eq!(replay.round, Some(1));
        assert_eq!(replay.trigger, before.trigger);
        assert_eq!(replay.test_reason, before.test_reason);
        assert!(replay.selection.units.is_empty());
        let PlanAction::Replay(rows) = &replay.action else {
            panic!("not a replay: {:?}", replay.action);
        };
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(
            rows[0].summary.starts_with(&found.rows[0].summary)
                && rows[0].summary.contains("replay of finalize round 1"),
            "{rows:?}"
        );
    }

    /// The merge step for the gate HEAD `gate` and the merged HEAD `merged`.
    fn merge_test_step(ledger: &RoundLedger, before_gate: bool, empty: bool) -> MergeRoundStep {
        merge_round_decide(ledger, "gate", "merged", before_gate, empty)
    }

    /// `count` recorded rounds whose last one ran at `head`.
    fn merge_test_rounds(count: u32, head: &str) -> RoundLedger {
        let mut rounds = ledger_rounds(count, 0)?;
        if let Some(last) = rounds.last_mut() {
            last.head = head.into();
        }
        Ok(rounds)
    }

    #[test]
    fn merge_round_updates_the_gate_round_in_place() {
        for count in [1, 2, 3] {
            for empty in [false, true] {
                assert_eq!(
                    merge_test_step(&merge_test_rounds(count, "gate"), true, empty),
                    MergeRoundStep::InPlace(count)
                );
            }
        }
        // The update keeps a gate failure that the merge step does not select, and replaces
        // the one that it runs again.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ledger.json");
        let unit = |id: &str, package: &str| engine_result_unit(id, package).selection_unit_json();
        let row = |package: &str| {
            json!({"name":"authoritative-command",
                "command":format!("cargo test -p {package} --lib"),
                "passed":false,"summary":package})
        };
        let gate = json!({"round":1,"head":"gate","toolchain":LEDGER_TOOLCHAIN,
            "full_request":false,"units":[unit("unit-001","core"),unit("unit-002","app")],
            "failed_units":[unit("unit-001","core"),unit("unit-002","app")],"issues":[],
            "test_units":{"count":2,"sha256":"digest"},"test_reason":"gate",
            "rows":[row("core"),row("app")]});
        let run = json!({"head":"merged","units":[unit("unit-001","core")],
            "reason":"merge","failed_units":[],"issues":[],"rows":[]});
        let write = MergeWrite {
            gate_head: "gate".into(),
            updated: Some(gate),
        };
        let value = merge_round_record(&write, run).unwrap();
        rounds_write(&path, &[], value).unwrap();
        let rounds = rounds_read(&path).unwrap();
        assert_eq!(rounds[0].head, "merged");
        assert_eq!(rounds[0].merge_gate.as_deref(), Some("gate"));
        let failed: Vec<&str> = rounds[0]
            .failed
            .iter()
            .map(|unit| unit.command.as_str())
            .collect();
        assert_eq!(failed, ["cargo test -p app --lib"]);
        let rows = rounds_recorded_rows(&rounds[0].value);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["summary"], "app");
    }

    #[test]
    fn merge_round_replays_a_repeated_merge() {
        let mut ledger = merge_test_rounds(2, "merged");
        if let Ok(rounds) = &mut ledger {
            rounds[1].merge_gate = Some("gate".into());
        }
        for empty in [false, true] {
            assert_eq!(
                merge_test_step(&ledger, false, empty),
                MergeRoundStep::Replay(2)
            );
        }
    }

    #[test]
    fn merge_round_opens_a_new_round_without_a_gate_round() {
        let missing = Ok(Vec::new());
        assert_eq!(
            merge_test_step(&missing, true, false),
            MergeRoundStep::New(1)
        );
        let earlier = ledger_rounds(2, 1);
        assert_eq!(
            merge_test_step(&earlier, true, false),
            MergeRoundStep::New(3)
        );
        for ledger in [missing, earlier] {
            assert_eq!(
                merge_test_step(&ledger, true, true),
                MergeRoundStep::NoRound
            );
        }
    }

    #[test]
    fn merge_round_at_three_rounds_is_exhausted() {
        for failed in [0, 1] {
            assert_eq!(
                merge_test_step(&ledger_rounds(3, failed), true, false),
                MergeRoundStep::Exhausted
            );
        }
        assert_eq!(
            merge_test_step(&ledger_rounds(3, 0), true, true),
            MergeRoundStep::NoRound
        );
    }

    #[test]
    fn merge_round_foreign_head_is_invalid() {
        let unreadable = Err("the ledger cannot be parsed".to_owned());
        // A last round that is not before the gate HEAD, and a merge result of another gate HEAD.
        let foreign = ledger_rounds(1, 0);
        let unmerged = merge_test_rounds(1, "merged");
        let mut other_gate = merge_test_rounds(1, "merged");
        if let Ok(rounds) = &mut other_gate {
            rounds[0].merge_gate = Some("other-gate".into());
        }
        for ledger in [unreadable, foreign, unmerged, other_gate] {
            for empty in [false, true] {
                let step = merge_test_step(&ledger, false, empty);
                assert!(matches!(step, MergeRoundStep::Invalid(_)), "{step:?}");
            }
        }
    }
}
