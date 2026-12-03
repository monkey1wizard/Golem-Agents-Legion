//! `gal quickfix-check [--receipt <path>]` — scope and verification gate for the
//! quickfix lane.
//!
//! The gate judges a set of changed paths against the committed `.dev/project.md`
//! (read from `HEAD`, never the working tree, so an edit cannot loosen its own
//! gate): the diff must stay within the configured file and line limits, touch no
//! Protected Path and no dependency manifest, and every authoritative check
//! command must pass. An empty change set is `not-run`, never `pass`.
//!
//! The declared `cargo test` commands are not launched. The test engine runs one
//! selection on the working copy and every such command gets the result of that one
//! run. Without earlier failed units the run is a reproduction: it selects the units
//! that the diff from `refs/gal/last-good` to a snapshot of the working tree
//! affects, or every unit when that ref does not exist or is no ancestor of `HEAD`.
//! With earlier failed units it is a reverification: those units plus the units that
//! the diff from `HEAD` to the snapshot affects. Every other command runs unchanged.
//!
//! Limits come from the `quickfix` key of `~/.gal/config/config.json`. A missing
//! file or key means the defaults. A malformed key is an error with no fallback.

use super::cargo_test_commands::{
    cargo_impact_graph, number_units, CargoImpactSelection, SelectionUnit, UnitKind,
};
use super::finalize_check::{
    locate_authoritative_commands, run_command_verbatim, CheckOutcome, CheckState, Receipt,
};
use super::finalize_scope::is_test_command;
use super::quickfix_run::snapshot_tree;
use super::test_engine::{run_selected, testrun_ledger_id_covers, Issue, IssueKind, RunMode};
use super::test_engine_build::ebuild_worktree_is_clean;
use super::test_engine_selection::{
    affected_units, failed_selection_units, issue_from_text, run_selection, select_failures_from,
    selection_doc_units_issue, selection_empty_after_removals_issue, Selection, SelectionRequest,
};
use gal_engine::ExitCode;
use regex::Regex;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_MAX_FILES: u64 = 3;
const DEFAULT_MAX_LINES: u64 = 50;
const DEFAULT_MAX_ATTEMPTS: u64 = 2;
const DEFAULT_RECEIPT: &str = ".dev/pipeline/quickfix/check.receipt.md";
/// The fixed plan scope of the quickfix lane. A caller's receipt path never changes it.
const QUICKFIX_SCOPE: &str = "quickfix";
const DEPENDENCY_FILE_NAMES: [&str; 3] = ["Cargo.toml", "Cargo.lock", "package-lock.json"];
/// The commit that a reproduction diffs from.
const LAST_GOOD_REF: &str = "refs/gal/last-good";
const MAX_ISSUE_DETAIL_CHARS: usize = 300;

/// Limits and switches of the quickfix lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QuickfixConfig {
    pub(crate) max_files: u64,
    pub(crate) max_lines: u64,
    pub(crate) max_attempts: u64,
    pub(crate) hook: bool,
}

impl Default for QuickfixConfig {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_MAX_FILES,
            max_lines: DEFAULT_MAX_LINES,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            hook: false,
        }
    }
}

fn read_unsigned_field(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: u64,
) -> Result<u64, String> {
    match object.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| format!("quickfix.{key} must be a non-negative integer")),
    }
}

/// Parse the `quickfix` key out of a parsed `config.json` root.
pub(crate) fn parse_quickfix_config(root: &serde_json::Value) -> Result<QuickfixConfig, String> {
    let Some(root_object) = root.as_object() else {
        return Err("config.json root must be a JSON object".to_string());
    };
    let Some(section) = root_object.get("quickfix") else {
        return Ok(QuickfixConfig::default());
    };
    let Some(object) = section.as_object() else {
        return Err("quickfix must be a JSON object".to_string());
    };
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "maxFiles" | "maxLines" | "maxAttempts" | "hook"
        ) {
            return Err(format!("quickfix.{key} is not a recognised field"));
        }
    }
    let hook = match object.get("hook") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or("quickfix.hook must be true or false")?,
    };
    Ok(QuickfixConfig {
        max_files: read_unsigned_field(object, "maxFiles", DEFAULT_MAX_FILES)?,
        max_lines: read_unsigned_field(object, "maxLines", DEFAULT_MAX_LINES)?,
        max_attempts: read_unsigned_field(object, "maxAttempts", DEFAULT_MAX_ATTEMPTS)?,
        hook,
    })
}

/// Load the quickfix configuration from the machine config file.
pub(crate) fn load_quickfix_config() -> Result<QuickfixConfig, String> {
    let Some(path) = gal_foundation::paths::machine_config_path() else {
        return Ok(QuickfixConfig::default());
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(QuickfixConfig::default());
        }
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let root: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| format!("{} is not valid JSON: {error}", path.display()))?;
    parse_quickfix_config(&root).map_err(|error| format!("{}: {error}", path.display()))
}

/// Overall outcome of a gate evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuickfixVerdict {
    Pass,
    Fail,
    NotRun,
}

/// Result of evaluating one changed-path set.
#[derive(Debug, Clone)]
pub(crate) struct QuickfixEvaluation {
    pub(crate) receipt: Receipt,
    pub(crate) file_count: usize,
    pub(crate) line_count: u64,
    pub(crate) config: QuickfixConfig,
    pub(crate) touched_protected_paths: Vec<String>,
    /// The selected test units that failed or got no result. `None` when the test
    /// engine established nothing, as when no test command ran.
    pub(crate) failed_units: Option<Vec<SelectionUnit>>,
}

impl QuickfixEvaluation {
    /// `Fail` when any check failed, `NotRun` when nothing failed but a check
    /// could not run, otherwise `Pass`.
    pub(crate) fn verdict_kind(&self) -> QuickfixVerdict {
        if self
            .receipt
            .checks
            .iter()
            .any(|check| check.state == CheckState::Fail)
        {
            QuickfixVerdict::Fail
        } else if self
            .receipt
            .checks
            .iter()
            .any(|check| check.state == CheckState::NotRun)
        {
            QuickfixVerdict::NotRun
        } else {
            QuickfixVerdict::Pass
        }
    }

    /// The verdict as the word printed in receipts.
    pub(crate) fn verdict(&self) -> &'static str {
        match self.verdict_kind() {
            QuickfixVerdict::Pass => "pass",
            QuickfixVerdict::Fail => "fail",
            QuickfixVerdict::NotRun => "not-run",
        }
    }
}

pub(crate) fn run_git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    run_git_env(repo, args, &[])
}

/// Run `git` in `repo` with extra environment variables.
pub(crate) fn run_git_env(
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &OsStr)],
) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    command.current_dir(repo).args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .output()
        .map_err(|error| format!("cannot run git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

pub(crate) fn split_nul_paths(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).replace('\\', "/"))
        .collect()
}

fn list_untracked_paths(repo: &Path) -> Result<BTreeSet<String>, String> {
    let bytes = run_git(repo, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    Ok(split_nul_paths(&bytes).into_iter().collect())
}

/// Every path whose working tree differs from `HEAD`, including untracked files.
pub(crate) fn collect_working_tree_changes(repo: &Path) -> Result<BTreeSet<String>, String> {
    let tracked = run_git(repo, &["diff", "--name-only", "-z", "--no-renames", "HEAD"])?;
    let mut paths: BTreeSet<String> = split_nul_paths(&tracked).into_iter().collect();
    paths.extend(list_untracked_paths(repo)?);
    Ok(paths)
}

/// Count non-blank lines of an untracked file. A file holding a NUL byte is
/// binary and contributes no lines.
fn count_untracked_lines(path: &Path) -> Result<u64, String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("cannot read untracked file {}: {error}", path.display()))?;
    if bytes.contains(&0) {
        return Ok(0);
    }
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count() as u64)
}

/// Lines changed across `changed`, ignoring whitespace-only and blank-line
/// edits. A binary tracked file (numstat `-`) counts as zero lines.
fn count_changed_lines(repo: &Path, changed: &BTreeSet<String>) -> Result<u64, String> {
    let numstat = run_git(
        repo,
        &[
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--ignore-all-space",
            "--ignore-blank-lines",
            "HEAD",
        ],
    )?;
    let mut total: u64 = 0;
    for record in numstat.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
        let text = String::from_utf8_lossy(record);
        let mut fields = text.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(format!("unreadable numstat record '{text}'"));
        };
        if !changed.contains(&path.replace('\\', "/")) {
            continue;
        }
        if let (Ok(added), Ok(deleted)) = (added.parse::<u64>(), deleted.parse::<u64>()) {
            total += added + deleted;
        }
    }
    for path in list_untracked_paths(repo)? {
        if changed.contains(&path) {
            total += count_untracked_lines(&repo.join(&path))?;
        }
    }
    Ok(total)
}

/// True when `project_md` has a `## Protected Paths` heading.
pub(crate) fn has_protected_paths_heading(project_md: &str) -> bool {
    project_md
        .lines()
        .any(|line| line.trim_end() == "## Protected Paths")
}

/// Backticked entries under the `## Protected Paths` heading.
pub(crate) fn parse_protected_paths(project_md: &str) -> Vec<String> {
    let mut in_section = false;
    let mut section = String::new();
    for line in project_md.lines() {
        if line.starts_with("## ") {
            in_section = line.trim_end() == "## Protected Paths";
            continue;
        }
        if in_section {
            section.push_str(line);
            section.push('\n');
        }
    }
    let ticks = Regex::new(r"`([^`\r\n]+)`").expect("static regex");
    ticks
        .captures_iter(&section)
        .map(|capture| capture[1].trim().replace('\\', "/"))
        .map(|entry| entry.trim_start_matches("./").to_string())
        .filter(|entry| !entry.is_empty() && !entry.contains(char::is_whitespace))
        .collect()
}

pub(crate) fn is_under_protected_path(path: &str, entry: &str) -> bool {
    let entry = entry.trim_end_matches('/');
    path == entry || path.starts_with(&format!("{entry}/"))
}

/// Protected Paths entries from the `.dev/project.md` committed at `commit`.
/// Working-tree edits are ignored. Each failure names what went wrong.
pub(crate) fn protected_paths_at(repo: &Path, commit: &str) -> Result<Vec<String>, String> {
    let listing = run_git(
        repo,
        &["ls-tree", "--name-only", commit, "--", ".dev/project.md"],
    )
    .map_err(|error| format!("cannot read .dev/project.md at {commit}: {error}"))?;
    if listing.iter().all(u8::is_ascii_whitespace) {
        return Err(format!(".dev/project.md is missing at {commit}"));
    }
    let bytes = run_git(repo, &["show", &format!("{commit}:.dev/project.md")])
        .map_err(|error| format!("cannot read .dev/project.md at {commit}: {error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    if !has_protected_paths_heading(&text) {
        return Err(format!(
            ".dev/project.md at {commit} has no Protected Paths heading"
        ));
    }
    let entries = parse_protected_paths(&text);
    if entries.is_empty() {
        return Err(format!(
            ".dev/project.md at {commit} lists no path under Protected Paths"
        ));
    }
    Ok(entries)
}

fn touched_paths(changed: &BTreeSet<String>, protected: &[String]) -> Vec<String> {
    changed
        .iter()
        .filter(|path| {
            protected
                .iter()
                .any(|entry| is_under_protected_path(path, entry))
        })
        .cloned()
        .collect()
}

fn is_dependency_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    DEPENDENCY_FILE_NAMES.contains(&name)
}

fn check(name: &str, state: CheckState, summary: String) -> CheckOutcome {
    CheckOutcome {
        name: name.to_string(),
        command: None,
        state,
        summary,
    }
}

fn limit_check(name: &str, label: &str, actual: u64, limit: u64) -> CheckOutcome {
    if actual > limit {
        check(
            name,
            CheckState::Fail,
            format!("scope exceeded: {actual} {label} changed, limit {limit}"),
        )
    } else {
        check(
            name,
            CheckState::Pass,
            format!("{actual} {label} changed, limit {limit}"),
        )
    }
}

fn restricted_paths_check(name: &str, what: &str, offenders: Vec<String>) -> CheckOutcome {
    if offenders.is_empty() {
        check(name, CheckState::Pass, format!("no {what} touched"))
    } else {
        check(
            name,
            CheckState::Fail,
            format!("{what} touched: {}", offenders.join(", ")),
        )
    }
}

/// Write the working tree of the repository that holds `repo` as a tree object. The
/// temporary index sits in a new directory under the system temp directory, which is
/// removed before this returns.
pub(crate) fn quickfix_scratch_snapshot(repo: &Path) -> Result<String, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = quickfix_repository_root(repo)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let scratch = std::env::temp_dir().join(format!(
        "gal-quickfix-snapshot-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&scratch)
        .map_err(|error| format!("cannot create {}: {error}", scratch.display()))?;
    let tree = snapshot_tree(&root, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    tree
}

fn git_line(repo: &Path, args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&run_git(repo, args)?)
        .trim()
        .to_string())
}

fn quickfix_repository_root(repo: &Path) -> Result<PathBuf, String> {
    git_line(repo, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

/// The test selection of one quickfix evaluation.
struct QuickfixTestPlan {
    mode: RunMode,
    base: String,
    selection: Selection,
    /// Changed paths that no package owns and that are no document.
    skipped: BTreeSet<String>,
    /// Why these units are selected.
    scope: String,
}

/// Leaves out the issues of the documentation check units. An unclassified path moves to
/// `skipped`, and while a path is skipped the empty selection that it leaves is no issue.
fn quickfix_map_issues(issues: Vec<Issue>, skipped: &mut BTreeSet<String>) -> Vec<Issue> {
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
    kept
}

/// The commit of the last-good ref when it is an ancestor of `HEAD`, else why it is
/// no usable base.
fn usable_last_good(root: &Path) -> Result<String, String> {
    let revision = format!("{LAST_GOOD_REF}^{{commit}}");
    let commit = git_line(root, &["rev-parse", "--verify", "--quiet", &revision])
        .map_err(|_| format!("{LAST_GOOD_REF} does not exist"))?;
    run_git(root, &["merge-base", "--is-ancestor", &commit, "HEAD"])
        .map_err(|_| format!("{LAST_GOOD_REF} ({commit}) is not an ancestor of HEAD"))?;
    Ok(commit)
}

/// Every test target of the working copy.
fn every_unit_selection(root: &Path, reason: &str) -> Selection {
    let loaded = Command::new("cargo")
        .current_dir(root)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output()
        .map_err(|error| format!("cannot run cargo metadata: {error}"))
        .and_then(|output| {
            if !output.status.success() {
                return Err(format!(
                    "cargo metadata failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            serde_json::from_slice::<serde_json::Value>(&output.stdout)
                .map_err(|error| format!("cargo metadata is not JSON: {error}"))
        })
        .and_then(|metadata| cargo_impact_graph(root, &metadata));
    let mut selection = Selection::default();
    match loaded {
        Ok(graph) => {
            selection.units = affected_units(&graph, &CargoImpactSelection::empty(), Some(reason));
        }
        Err(error) => selection
            .issues
            .push(issue_from_text(&format!("scope-gap: {error}"))),
    }
    selection
}

/// Select the test units for the working tree `snapshot`. Without `earlier` failed
/// units this is a reproduction, otherwise a reverification.
fn quickfix_test_plan(
    root: &Path,
    snapshot: &str,
    earlier: Option<&[SelectionUnit]>,
) -> Result<QuickfixTestPlan, String> {
    let head = git_line(root, &["rev-parse", "HEAD"])?;
    let (mode, base, mut selection, scope) = match earlier {
        Some(failed) => (
            RunMode::Failures,
            head.clone(),
            select_failures_from(root, &head, snapshot, failed, false),
            format!(
                "reverification of {} earlier failed unit(s) plus the units that the diff \
                 {head}..{snapshot} affects",
                failed.len()
            ),
        ),
        None => match usable_last_good(root) {
            Ok(commit) => {
                let selection = run_selection(&SelectionRequest {
                    root,
                    mode: RunMode::Affected,
                    prompt: None,
                    task: None,
                    base: Some(&commit),
                    head: Some(snapshot),
                    previous: None,
                });
                let scope = format!(
                    "reproduction of the units that the diff {commit}..{snapshot} from \
                     {LAST_GOOD_REF} affects"
                );
                (RunMode::Affected, commit, selection, scope)
            }
            Err(reason) => (
                RunMode::Affected,
                head.clone(),
                every_unit_selection(root, &reason),
                format!("reproduction of every unit, because {reason}"),
            ),
        },
    };
    selection
        .units
        .retain(|unit| unit.kind != UnitKind::Command);
    number_units(&mut selection.units);
    let mut skipped = BTreeSet::new();
    let issues = std::mem::take(&mut selection.issues);
    selection.issues = quickfix_map_issues(issues, &mut skipped);
    Ok(QuickfixTestPlan {
        mode,
        base,
        selection,
        skipped,
        scope,
    })
}

/// The head of the engine run. A clean working tree has the content of `HEAD`, and the
/// engine can check out only a commit when the working copy is not the tested version.
fn engine_run_head(root: &Path, snapshot: &str) -> Result<String, String> {
    if ebuild_worktree_is_clean(root) {
        git_line(root, &["rev-parse", "HEAD"])
    } else {
        Ok(snapshot.to_string())
    }
}

/// What the one engine run of the declared test commands established.
struct EngineTestResult {
    state: CheckState,
    summary: String,
    failed_units: Option<Vec<SelectionUnit>>,
}

/// A summary that stays inside one receipt table cell.
fn receipt_cell(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .replace('|', "\\|")
}

fn quickfix_issue_line(issue: &Issue) -> String {
    let detail: String = [&issue.unit_id, &issue.path, &issue.symbol, &issue.detail]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_ISSUE_DETAIL_CHARS)
        .collect();
    format!("{} {detail}", issue.kind.as_str())
}

/// Select and run the tests of the working tree `snapshot` once through the test engine.
fn run_engine_tests(
    repo: &Path,
    snapshot: &str,
    earlier: Option<&[SelectionUnit]>,
) -> EngineTestResult {
    try_engine_tests(repo, snapshot, earlier).unwrap_or_else(|error| EngineTestResult {
        state: CheckState::NotRun,
        summary: receipt_cell(&format!("test engine: {error}")),
        failed_units: None,
    })
}

fn try_engine_tests(
    repo: &Path,
    snapshot: &str,
    earlier: Option<&[SelectionUnit]>,
) -> Result<EngineTestResult, String> {
    let root = quickfix_repository_root(repo)?;
    let QuickfixTestPlan {
        mode,
        base,
        selection,
        mut skipped,
        scope,
    } = quickfix_test_plan(&root, snapshot, earlier)?;
    if selection.units.is_empty() && selection.issues.is_empty() {
        let skipped: Vec<String> = skipped.into_iter().collect();
        return Ok(EngineTestResult {
            state: CheckState::Pass,
            summary: receipt_cell(&format!(
                "test engine: no test unit selected; scope: {scope}; unclassified paths \
                 skipped [{}]",
                skipped.join(", ")
            )),
            failed_units: Some(Vec::new()),
        });
    }
    let head = engine_run_head(&root, snapshot)?;
    let (record, input) = run_selected(
        &root,
        None,
        mode,
        Some(&base),
        Some(&head),
        selection,
        &|line| eprintln!("{line}"),
    )?;
    let issues = quickfix_map_issues(input.issues.clone(), &mut skipped);
    // A listing result is no selection unit. Its failure comes with an issue of the run.
    let results: Vec<(&str, &str)> = input
        .units
        .iter()
        .filter(|unit| !unit.unit_id.starts_with("list-"))
        .map(|unit| (unit.unit_id.as_str(), unit.status.as_str()))
        .collect();
    let (broken, unrun, unmatched) = failed_selection_units(&results, &input.selection);
    let run_dir = record.parent().unwrap_or(&record);
    let failed_lines: Vec<String> = broken
        .iter()
        .chain(&unrun)
        .map(|unit| {
            let outputs: Vec<String> = results
                .iter()
                .filter(|(id, status)| {
                    !matches!(*status, "passed" | "skipped")
                        && testrun_ledger_id_covers(id, &unit.id)
                })
                .map(|(id, status)| {
                    let log = run_dir.join("units").join(id).join("stdout.log");
                    format!("{status}, output {}", log.display())
                })
                .collect();
            let outcome = if outputs.is_empty() {
                "no result".to_string()
            } else {
                outputs.join(", ")
            };
            format!("{} `{}` ({outcome})", unit.id, unit.command)
        })
        .collect();
    let issue_lines: Vec<String> = issues
        .iter()
        .chain(&unmatched)
        .map(quickfix_issue_line)
        .collect();
    let durations: Vec<String> = input
        .units
        .iter()
        .filter(|unit| !unit.unit_id.starts_with("list-"))
        .map(|unit| {
            let command = input
                .selection
                .iter()
                .find(|selected| testrun_ledger_id_covers(&unit.unit_id, &selected.id))
                .map_or("-", |selected| selected.command.as_str());
            let case = input
                .cases
                .get(&unit.unit_id)
                .map_or_else(String::new, |case| format!(" {case}"));
            let cited = if input.citations.contains_key(&unit.unit_id) {
                " cited"
            } else {
                ""
            };
            format!(
                "{} `{command}`{case} {}{cited} {} ms",
                unit.unit_id, unit.status, unit.elapsed_ms
            )
        })
        .collect();
    let state = if broken.is_empty() && unrun.is_empty() && issue_lines.is_empty() {
        CheckState::Pass
    } else {
        CheckState::Fail
    };
    let skipped: Vec<String> = skipped.into_iter().collect();
    // The problems come first, so a bounded copy of this summary keeps them.
    let summary = format!(
        "test engine: failed units [{}]; issues [{}]; scope: {scope}; run record {}; unit \
         durations [{}]; unclassified paths skipped [{}]",
        failed_lines.join("; "),
        issue_lines.join("; "),
        record.display(),
        durations.join("; "),
        skipped.join(", ")
    );
    Ok(EngineTestResult {
        state,
        summary: receipt_cell(&summary),
        failed_units: Some(broken.into_iter().chain(unrun).collect()),
    })
}

fn command_row(command: &str, state: CheckState, summary: String) -> CheckOutcome {
    let summary = if state == CheckState::Fail {
        format!("command failed: {command}; {summary}")
    } else {
        summary
    };
    CheckOutcome {
        name: "authoritative-command".to_string(),
        command: Some(command.to_string()),
        state,
        summary,
    }
}

fn unrunnable_commands(reason: &str) -> (Vec<CheckOutcome>, Option<Vec<SelectionUnit>>) {
    let row = check(
        "authoritative-command",
        CheckState::NotRun,
        reason.to_string(),
    );
    (vec![row], None)
}

/// One row per declared command, plus the failed test units. `run_tests` runs at most
/// once, and every test command gets its result.
fn command_checks(
    project_md: Option<&str>,
    run_tests: impl FnOnce() -> EngineTestResult,
) -> (Vec<CheckOutcome>, Option<Vec<SelectionUnit>>) {
    let commands = match project_md.and_then(locate_authoritative_commands) {
        None => {
            return unrunnable_commands(
                "no <!-- gal:authoritative-check --> json fence in committed .dev/project.md",
            )
        }
        Some(commands) if commands.is_empty() => {
            return unrunnable_commands("authoritative-check fence has an empty command array")
        }
        Some(commands) => commands,
    };
    let mut run_tests = Some(run_tests);
    let mut tests: Option<EngineTestResult> = None;
    let mut rows = Vec::new();
    for command in &commands {
        if is_test_command(command) {
            if let Some(run) = run_tests.take() {
                tests = Some(run());
            }
            if let Some(result) = &tests {
                rows.push(command_row(
                    command,
                    result.state.clone(),
                    result.summary.clone(),
                ));
            }
        } else {
            let (passed, summary) = run_command_verbatim(command);
            let state = if passed {
                CheckState::Pass
            } else {
                CheckState::Fail
            };
            rows.push(command_row(command, state, summary));
        }
    }
    (rows, tests.and_then(|result| result.failed_units))
}

/// Evaluate `changed` (repo-relative, `/`-separated) against the quickfix gate.
///
/// Check commands run in the process working directory, which the caller keeps
/// at `repo`. Scope checks always run. The check commands run only when every
/// scope check passed, otherwise they are recorded as `not-run`.
///
/// The tests run for the working tree `snapshot`. `earlier` holds the failed units of
/// an earlier evaluation and makes this one a reverification.
pub(crate) fn evaluate_change_set(
    repo: &Path,
    config: &QuickfixConfig,
    changed: &BTreeSet<String>,
    snapshot: &str,
    earlier: Option<&[SelectionUnit]>,
) -> QuickfixEvaluation {
    let mut checks = Vec::new();
    let file_count = changed.len();
    let mut line_count = 0;

    if changed.is_empty() {
        checks.push(check(
            "change-set",
            CheckState::NotRun,
            "no changed files to check".to_string(),
        ));
        return QuickfixEvaluation {
            receipt: Receipt { checks },
            file_count,
            line_count,
            config: config.clone(),
            touched_protected_paths: Vec::new(),
            failed_units: None,
        };
    }

    let project_md = run_git(repo, &["show", "HEAD:.dev/project.md"])
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());

    checks.push(limit_check(
        "scope-files",
        "file(s)",
        file_count as u64,
        config.max_files,
    ));
    match count_changed_lines(repo, changed) {
        Ok(lines) => {
            line_count = lines;
            checks.push(limit_check(
                "scope-lines",
                "line(s)",
                lines,
                config.max_lines,
            ));
        }
        Err(error) => checks.push(check(
            "scope-lines",
            CheckState::Fail,
            format!("cannot count changed lines: {error}"),
        )),
    }

    let mut touched_protected_paths = Vec::new();
    match &project_md {
        Ok(text) if !has_protected_paths_heading(text) => checks.push(check(
            "protected-paths",
            CheckState::NotRun,
            "committed .dev/project.md has no ## Protected Paths heading".to_string(),
        )),
        Ok(text) => {
            let protected = parse_protected_paths(text);
            touched_protected_paths = touched_paths(changed, &protected);
            let summary = if touched_protected_paths.is_empty() {
                "no Protected Path(s) touched".to_string()
            } else {
                format!(
                    "Protected Path(s) touched (arch-review required): {}",
                    touched_protected_paths.join(", ")
                )
            };
            checks.push(check("protected-paths", CheckState::Pass, summary));
        }
        Err(error) => checks.push(check(
            "protected-paths",
            CheckState::Fail,
            format!("cannot read committed .dev/project.md: {error}"),
        )),
    }

    checks.push(restricted_paths_check(
        "dependency-files",
        "dependency file(s)",
        changed
            .iter()
            .filter(|path| is_dependency_file(path))
            .cloned()
            .collect(),
    ));

    let mut failed_units = None;
    if checks.iter().all(|c| c.state == CheckState::Pass) {
        let (rows, failed) = command_checks(project_md.as_ref().ok().map(String::as_str), || {
            run_engine_tests(repo, snapshot, earlier)
        });
        checks.extend(rows);
        failed_units = failed;
    } else {
        checks.push(check(
            "authoritative-command",
            CheckState::NotRun,
            "skipped because a scope check did not pass".to_string(),
        ));
    }

    QuickfixEvaluation {
        receipt: Receipt { checks },
        file_count,
        line_count,
        config: config.clone(),
        touched_protected_paths,
        failed_units,
    }
}

pub(crate) fn render_quickfix_receipt(evaluation: &QuickfixEvaluation) -> String {
    let config = &evaluation.config;
    let mut out = String::from("# quickfix-check receipt\n\n");
    out.push_str(&format!("overall: {}\n", evaluation.verdict()));
    out.push_str(&format!(
        "files: {}\nlines: {}\n",
        evaluation.file_count, evaluation.line_count
    ));
    out.push_str(&format!(
        "config: maxFiles={} maxLines={} maxAttempts={} hook={}\n\n",
        config.max_files, config.max_lines, config.max_attempts, config.hook
    ));
    out.push_str("| check | state | command | summary |\n");
    out.push_str("| --- | --- | --- | --- |\n");
    for outcome in &evaluation.receipt.checks {
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            outcome.name,
            outcome.state.as_str(),
            outcome.command.as_deref().unwrap_or("—"),
            outcome.summary,
        ));
    }
    out.push_str("\nrepair_context: unavailable\nrepair_context_authority: none\n\n| check | disposition | repair_id |\n| --- | --- | --- |\n");
    for outcome in &evaluation.receipt.checks {
        if matches!(&outcome.state, CheckState::Fail | CheckState::NotRun) {
            out.push_str(&format!("| {} | owner | — |\n", outcome.name));
        }
    }
    out
}

fn parse_receipt_argument(args: &[String]) -> Result<PathBuf, String> {
    let mut receipt: Option<PathBuf> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--receipt" => {
                let value = iter.next().ok_or("--receipt requires a path")?;
                super::dispatch::reject_tracked_receipt_path(
                    value,
                    &std::env::current_dir().map_err(|e| e.to_string())?,
                )?;
                receipt = Some(PathBuf::from(value));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
    }
    Ok(receipt.unwrap_or_else(|| PathBuf::from(DEFAULT_RECEIPT)))
}

fn write_receipt(path: &Path, content: &str) -> Result<(), String> {
    super::report_capture::write_gate_receipt(
        "quickfix",
        "default",
        path,
        content,
        Some(QUICKFIX_SCOPE),
        || {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|error| {
                    format!("cannot create receipt dir {}: {error}", parent.display())
                })?;
            }
            std::fs::write(path, content)
                .map_err(|error| format!("cannot write receipt {}: {error}", path.display()))
        },
    )
}

fn render_config_failure(error: &str) -> String {
    let mut out = String::from("# quickfix-check receipt\n\noverall: fail\n\n");
    out.push_str("| check | state | command | summary |\n");
    out.push_str("| --- | --- | --- | --- |\n");
    out.push_str(&format!(
        "| quickfix-config | fail | — | {} |\n",
        error.replace('\n', " ").replace('|', "\\|")
    ));
    out.push_str("\nrepair_context: unavailable\nrepair_context_authority: none\n\n| check | disposition | repair_id |\n| --- | --- | --- |\n| quickfix-config | owner | — |\n");
    out
}

/// Run `gal quickfix-check`: judge the whole working-tree diff against `HEAD`.
pub(crate) fn cmd_quickfix_check(args: &[String]) -> ExitCode {
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let receipt_path = match parse_receipt_argument(&rest) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal quickfix-check: {error}");
            return ExitCode::Usage;
        }
    };
    let repo = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    let config = match load_quickfix_config() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("gal quickfix-check: {error}");
            if let Err(write_error) = write_receipt(&receipt_path, &render_config_failure(&error)) {
                eprintln!("gal quickfix-check: {write_error}");
            }
            return ExitCode::Error;
        }
    };

    let mut changed = match collect_working_tree_changes(&repo) {
        Ok(changed) => changed,
        Err(error) => {
            eprintln!("gal quickfix-check: {error}");
            return ExitCode::Error;
        }
    };
    // A receipt written inside the repository is gate output, not part of the
    // change under review.
    let absolute_receipt = if receipt_path.is_absolute() {
        receipt_path.clone()
    } else {
        repo.join(&receipt_path)
    };
    if let (Ok(receipt_real), Ok(repo_real)) =
        (absolute_receipt.canonicalize(), repo.canonicalize())
    {
        if let Ok(relative) = receipt_real.strip_prefix(&repo_real) {
            changed.remove(&relative.to_string_lossy().replace('\\', "/"));
        }
    }

    let snapshot = match quickfix_scratch_snapshot(&repo) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("gal quickfix-check: {error}");
            return ExitCode::Error;
        }
    };

    let evaluation = evaluate_change_set(&repo, &config, &changed, &snapshot, None);
    if let Err(error) = write_receipt(&receipt_path, &render_quickfix_receipt(&evaluation)) {
        eprintln!("gal quickfix-check: {error}");
        return ExitCode::Error;
    }
    println!(
        "gal quickfix-check: {} ({} file(s), {} line(s)) → {}",
        evaluation.verdict(),
        evaluation.file_count,
        evaluation.line_count,
        receipt_path.display()
    );
    if evaluation.verdict() == "pass" {
        ExitCode::Success
    } else {
        ExitCode::Error
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn gate_scope_uses_resolved_target() {
        // The lane scope is fixed, so a receipt under another directory changes nothing.
        for (closed, captured) in [("quickfix", [false, false]), ("elsewhere", [true, true])] {
            let observed =
                crate::commands::report_capture::probe_gate_scope(closed, |_, receipt| {
                    super::cmd_quickfix_check(&[
                        "quickfix-check".into(),
                        "--receipt".into(),
                        receipt.into(),
                    ]);
                });
            assert_eq!(observed, captured, "{closed}");
        }
    }
    use super::*;

    #[test]
    fn touched_paths_include_exact_and_children_but_not_siblings() {
        let changed = [
            "plugins/rules",
            "plugins/rules/a.md",
            "plugins/rules-x/a.md",
            "other",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(
            touched_paths(&changed, &["plugins/rules/".into()]),
            vec!["plugins/rules", "plugins/rules/a.md"]
        );
        assert!(touched_paths(&changed, &[]).is_empty());
    }

    struct EngineRepo {
        temp: tempfile::TempDir,
    }

    impl EngineRepo {
        /// A committed workspace of the packages `a`, `b` and `c`, one library each.
        fn engine_repo_new() -> Self {
            let repo = EngineRepo {
                temp: tempfile::tempdir().unwrap(),
            };
            repo.engine_repo_git(&["init", "-q", "-b", "main"]);
            repo.engine_repo_git(&["config", "user.email", "t@t"]);
            repo.engine_repo_git(&["config", "user.name", "t"]);
            repo.engine_repo_git(&["config", "commit.gpgsign", "false"]);
            repo.engine_repo_write(
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
            );
            for name in ["a", "b", "c"] {
                repo.engine_repo_write(
                    &format!("crates/{name}/Cargo.toml"),
                    &format!(
                        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
                    ),
                );
                repo.engine_repo_change(name, 1);
            }
            repo.engine_repo_write(".gitignore", "target/\n");
            assert!(Command::new("cargo")
                .current_dir(repo.engine_repo_root())
                .args(["generate-lockfile", "--offline"])
                .status()
                .unwrap()
                .success());
            repo.engine_repo_commit("init");
            repo
        }

        fn engine_repo_root(&self) -> &Path {
            self.temp.path()
        }

        fn engine_repo_git(&self, args: &[&str]) -> String {
            git_line(self.engine_repo_root(), args).unwrap()
        }

        fn engine_repo_write(&self, relative: &str, text: &str) {
            let path = self.engine_repo_root().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// Rewrites the library of `package` with one test case that holds `value`.
        fn engine_repo_change(&self, package: &str, value: u32) {
            self.engine_repo_write(
                &format!("crates/{package}/src/lib.rs"),
                &format!(
                    "#[test]\n{} holds() {{\n    assert!({value} > 0);\n}}\n",
                    "fn"
                ),
            );
        }

        fn engine_repo_commit(&self, message: &str) -> String {
            self.engine_repo_git(&["add", "-A"]);
            self.engine_repo_git(&["commit", "-q", "-m", message]);
            self.engine_repo_git(&["rev-parse", "HEAD"])
        }

        fn engine_repo_plan(
            &self,
            earlier: Option<&[SelectionUnit]>,
        ) -> (String, QuickfixTestPlan) {
            let snapshot = quickfix_scratch_snapshot(self.engine_repo_root()).unwrap();
            let plan = quickfix_test_plan(self.engine_repo_root(), &snapshot, earlier).unwrap();
            (snapshot, plan)
        }
    }

    fn selected_packages(plan: &QuickfixTestPlan) -> Vec<&str> {
        plan.selection
            .units
            .iter()
            .filter_map(|unit| unit.package.as_deref())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    #[test]
    fn engine_tests_select_from_last_good_to_the_snapshot() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = EngineRepo::engine_repo_new();
        let good = repo.engine_repo_git(&["rev-parse", "HEAD"]);
        repo.engine_repo_git(&["update-ref", LAST_GOOD_REF, &good]);
        repo.engine_repo_change("b", 2);
        repo.engine_repo_commit("change b");
        repo.engine_repo_change("a", 2);

        let (snapshot, plan) = repo.engine_repo_plan(None);

        assert_eq!(plan.mode, RunMode::Affected);
        assert_eq!(plan.base, good);
        assert!(
            plan.scope.contains(&format!("{good}..{snapshot}")),
            "{}",
            plan.scope
        );
        assert_eq!(selected_packages(&plan), ["a", "b"]);
        assert!(
            plan.selection.issues.is_empty(),
            "{:?}",
            plan.selection.issues
        );
    }

    #[test]
    fn engine_tests_run_everything_without_a_usable_ref() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = EngineRepo::engine_repo_new();
        repo.engine_repo_change("a", 2);

        let (_, missing) = repo.engine_repo_plan(None);
        assert_eq!(selected_packages(&missing), ["a", "b", "c"]);
        assert!(
            missing.scope.contains("refs/gal/last-good does not exist"),
            "{}",
            missing.scope
        );

        let tree = repo.engine_repo_git(&["rev-parse", "HEAD^{tree}"]);
        let foreign = repo.engine_repo_git(&["commit-tree", &tree, "-m", "foreign"]);
        repo.engine_repo_git(&["update-ref", LAST_GOOD_REF, &foreign]);
        let (_, unrelated) = repo.engine_repo_plan(None);
        assert_eq!(selected_packages(&unrelated), ["a", "b", "c"]);
        assert!(
            unrelated.scope.contains("is not an ancestor of HEAD"),
            "{}",
            unrelated.scope
        );
    }

    #[test]
    fn engine_tests_reverify_uses_recorded_units() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = EngineRepo::engine_repo_new();
        let head = repo.engine_repo_git(&["rev-parse", "HEAD"]);
        repo.engine_repo_git(&["update-ref", LAST_GOOD_REF, &head]);
        let recorded = [SelectionUnit::test(
            "b",
            "--lib",
            None,
            &[],
            &[],
            "recorded",
        )];
        repo.engine_repo_change("a", 2);

        let (_, plan) = repo.engine_repo_plan(Some(&recorded));

        assert_eq!(plan.mode, RunMode::Failures);
        assert_eq!(plan.base, head);
        assert_eq!(selected_packages(&plan), ["a", "b"]);
    }

    #[test]
    fn engine_tests_use_the_commit_as_run_head_for_a_clean_worktree() {
        let repo = EngineRepo::engine_repo_new();
        let root = repo.engine_repo_root();
        let head = repo.engine_repo_git(&["rev-parse", "HEAD"]);
        let clean = quickfix_scratch_snapshot(root).unwrap();
        assert_eq!(engine_run_head(root, &clean).unwrap(), head);
        repo.engine_repo_change("a", 2);
        let dirty = quickfix_scratch_snapshot(root).unwrap();
        assert_eq!(engine_run_head(root, &dirty).unwrap(), dirty);
    }

    #[test]
    fn engine_tests_share_one_run_across_declared_commands() {
        let project = "<!-- gal:authoritative-check -->\n```json\n{\"command\": [\"cargo test --workspace\", \"git --version\", \"rtk cargo test -p a\"]}\n```\n";
        let runs = std::cell::Cell::new(0);

        let (rows, failed) = command_checks(Some(project), || {
            runs.set(runs.get() + 1);
            EngineTestResult {
                state: CheckState::Fail,
                summary: "shared engine result".to_string(),
                failed_units: Some(Vec::new()),
            }
        });

        assert_eq!(runs.get(), 1);
        assert_eq!(failed, Some(Vec::new()));
        let commands: Vec<&str> = rows
            .iter()
            .filter_map(|row| row.command.as_deref())
            .collect();
        assert_eq!(
            commands,
            [
                "cargo test --workspace",
                "git --version",
                "rtk cargo test -p a"
            ]
        );
        assert_eq!(rows[1].state, CheckState::Pass);
        for row in [&rows[0], &rows[2]] {
            let command = row.command.as_deref().unwrap();
            assert_eq!(row.state, CheckState::Fail);
            assert_eq!(
                row.summary,
                format!("command failed: {command}; shared engine result")
            );
        }
    }

    fn parse(text: &str) -> Result<QuickfixConfig, String> {
        parse_quickfix_config(&serde_json::from_str(text).unwrap())
    }

    #[test]
    fn quickfix_failure_stays_owner_without_repair_helper_authority() {
        let evaluation = QuickfixEvaluation {
            receipt: Receipt {
                checks: vec![CheckOutcome {
                    name: "changed-paths".into(),
                    command: None,
                    state: CheckState::Fail,
                    summary: "policy check failed".into(),
                }],
            },
            file_count: 1,
            line_count: 1,
            config: QuickfixConfig::default(),
            touched_protected_paths: Vec::new(),
            failed_units: None,
        };
        let rendered = render_quickfix_receipt(&evaluation);
        assert!(rendered.contains("repair_context: unavailable"));
        assert!(rendered.contains("| changed-paths | owner | — |"));
        assert!(!rendered.contains("gate_attempt_id:"));
    }

    #[test]
    fn missing_key_gives_defaults() {
        assert_eq!(parse("{}").unwrap(), QuickfixConfig::default());
    }

    #[test]
    fn explicit_fields_override_defaults() {
        let config =
            parse(r#"{"quickfix":{"maxFiles":5,"maxLines":9,"maxAttempts":1,"hook":true}}"#)
                .unwrap();
        assert_eq!(
            config,
            QuickfixConfig {
                max_files: 5,
                max_lines: 9,
                max_attempts: 1,
                hook: true
            }
        );
    }

    #[test]
    fn malformed_fields_are_errors() {
        assert!(parse(r#"{"quickfix":{"maxFiles":"three"}}"#).is_err());
        assert!(parse(r#"{"quickfix":{"maxLines":-1}}"#).is_err());
        assert!(parse(r#"{"quickfix":{"hook":"yes"}}"#).is_err());
        assert!(parse(r#"{"quickfix":[]}"#).is_err());
        assert!(parse(r#"{"quickfix":{"maxFile":3}}"#).is_err());
    }

    #[test]
    fn protected_paths_read_only_their_section() {
        let md = "## Other\n`not/this`\n\n## Protected Paths\n\n- `a/b/` — why\n- `c.txt`\n\n## Next\n`nor/this`\n";
        assert_eq!(parse_protected_paths(md), vec!["a/b/", "c.txt"]);
    }

    #[test]
    fn protected_paths_heading_is_detected() {
        assert!(has_protected_paths_heading(
            "## A

## Protected Paths
- `x`
"
        ));
        assert!(!has_protected_paths_heading(
            "## A
Protected Paths
### Protected Paths
"
        ));
    }

    #[test]
    fn protected_prefix_matches_whole_components() {
        assert!(is_under_protected_path("a/b/c.rs", "a/b/"));
        assert!(is_under_protected_path("a/b", "a/b/"));
        assert!(!is_under_protected_path("a/bc/d.rs", "a/b/"));
    }

    fn unified_protected_repo(project_md: Option<&str>) -> (tempfile::TempDir, String) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        run_git(root, &["init", "-q", "-b", "main"]).unwrap();
        run_git(root, &["config", "user.email", "t@t"]).unwrap();
        run_git(root, &["config", "user.name", "t"]).unwrap();
        run_git(root, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(root.join("README.md"), "x\n").unwrap();
        if let Some(text) = project_md {
            std::fs::create_dir_all(root.join(".dev")).unwrap();
            std::fs::write(root.join(".dev/project.md"), text).unwrap();
        }
        run_git(root, &["add", "-A"]).unwrap();
        run_git(root, &["commit", "-q", "-m", "init"]).unwrap();
        let head = git_line(root, &["rev-parse", "HEAD"]).unwrap();
        (temp, head)
    }

    #[test]
    fn unified_protected_reads_committed_entries() {
        let md = "## Protected Paths\n\n- `a\\b/`\n- `./c.txt`\n";
        let (temp, head) = unified_protected_repo(Some(md));
        assert_eq!(
            protected_paths_at(temp.path(), &head).unwrap(),
            vec!["a/b/", "c.txt"]
        );
    }

    #[test]
    fn unified_protected_missing_file_is_an_error() {
        let (temp, head) = unified_protected_repo(None);
        let error = protected_paths_at(temp.path(), &head).unwrap_err();
        assert!(error.contains("missing"), "{error}");
    }

    #[test]
    fn unified_protected_unreadable_commit_is_an_error() {
        let (temp, _) = unified_protected_repo(Some("## Protected Paths\n- `a`\n"));
        let error = protected_paths_at(temp.path(), "0123456789abcdef").unwrap_err();
        assert!(error.contains("cannot read"), "{error}");
    }

    #[test]
    fn unified_protected_missing_heading_is_an_error() {
        let (temp, head) = unified_protected_repo(Some("## Other\n- `a`\n"));
        let error = protected_paths_at(temp.path(), &head).unwrap_err();
        assert!(error.contains("no Protected Paths heading"), "{error}");
    }

    #[test]
    fn unified_protected_empty_section_is_an_error() {
        let (temp, head) = unified_protected_repo(Some("## Protected Paths\n\nnone\n"));
        let error = protected_paths_at(temp.path(), &head).unwrap_err();
        assert!(error.contains("lists no path"), "{error}");
    }

    #[test]
    fn unified_protected_ignores_uncommitted_edits() {
        let (temp, head) = unified_protected_repo(Some("## Protected Paths\n- `a/`\n"));
        std::fs::write(
            temp.path().join(".dev/project.md"),
            "## Protected Paths\n- `z/`\n",
        )
        .unwrap();
        assert_eq!(protected_paths_at(temp.path(), &head).unwrap(), vec!["a/"]);
        std::fs::remove_file(temp.path().join(".dev/project.md")).unwrap();
        assert_eq!(protected_paths_at(temp.path(), &head).unwrap(), vec!["a/"]);
    }

    #[test]
    fn dependency_files_match_at_any_depth() {
        assert!(is_dependency_file("Cargo.lock"));
        assert!(is_dependency_file("web/app/package-lock.json"));
        assert!(!is_dependency_file("docs/Cargo.toml.md"));
    }
}
