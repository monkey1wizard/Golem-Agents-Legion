//! The pure model of the finalize round ledger: the recorded rounds and their parse, the plan of a
//! finalize test selection, and the decisions that read only those values. Reading and writing the
//! ledger file, the git ancestry check and the engine runs stay with the finalize check.

use crate::cargo_test_commands::SelectionUnit;
use crate::full_suite::FULL_SUITE_ENV;
use crate::run::{Issue, IssueKind, RunMode};
use crate::selection::Selection;
use pipeline::receipt::{CheckOutcome, CheckState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Directory of the round ledgers under the git common dir.
pub const ROUNDS_DIRECTORY: &str = "gal/finalize-rounds";

/// Format version of a round ledger.
pub const ROUNDS_VERSION: u64 = 1;

/// The most rounds one plan gets before a human has to intervene.
pub const ROUNDS_LIMIT: u32 = 3;

/// Pointer in a task dir to the engine run record of the task.
pub const FINALIZE_RUN_POINTER: &str = "test-run.current.json";

/// What one finalize test selection holds, for the selection reason.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopedTests {
    pub packages: Vec<String>,
    /// Tasks whose Acceptance units are not run, each with its Acceptance commands.
    pub reused_tasks: Vec<String>,
    /// Tasks whose Acceptance units run, each with why the query did not pass.
    pub rerun_tasks: Vec<String>,
    /// Changed paths that no package owns and that are no document.
    pub skipped_paths: BTreeSet<String>,
    pub units: usize,
}

impl ScopedTests {
    pub fn describe(&self) -> String {
        let skipped: Vec<&str> = self.skipped_paths.iter().map(String::as_str).collect();
        format!(
            "scoped tests: packages [{}]; reused TEST results, the task-level evidence query passed on the HEAD tree, for [{}]; Acceptance reruns, the query did not pass, for [{}]; {} test unit(s); unclassified paths skipped [{}]; the whole suite runs only for a Cargo.lock change other than workspace member versions in the root lockfile, a toolchain, root manifest or cargo config change, or when the owner sets {FULL_SUITE_ENV}=1",
            self.packages.join(", "),
            self.reused_tasks.join(", "),
            self.rerun_tasks.join("; "),
            self.units,
            skipped.join(", ").replace('|', "/")
        )
    }
}

/// The reuse decision of each task, by task id. A shared ledger keys it by `<scope>:<task>`.
pub type TaskDecisions = BTreeMap<String, Result<(), String>>;

/// What a selection read that a test run of the same selection can change: the reuse decisions.
/// The selection after the run reads these values again, so it differs only when another input
/// changed. The round ledger is read again, because the run writes it and a replay of the written
/// round returns the same selection.
#[derive(Debug, Clone, Default)]
pub struct PlanInputs {
    pub decisions: TaskDecisions,
    /// The round that this gate runs, which its own later selection replays.
    pub round: Option<u32>,
}

/// The unit count and the digest over the ordered unit ids and commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestUnitDigest {
    pub count: usize,
    pub sha256: String,
}

/// What running a planned selection does.
#[derive(Debug)]
pub enum PlanAction {
    /// Runs the selection, and writes the round when there is one.
    Run(Option<RoundWrite>),
    /// Returns the recorded rows of a round without a launch.
    Replay(Vec<CheckOutcome>),
    /// Reports a blocker without a launch.
    Stop(String),
}

/// The round that a run writes after all its tests ended.
#[derive(Debug)]
pub struct RoundWrite {
    pub path: PathBuf,
    /// The members of a shared ledger. The ledger records them when a write creates it.
    pub plans: Option<Vec<String>>,
    /// The recorded rounds before the written one.
    pub earlier: Vec<Value>,
    pub number: u32,
    pub toolchain: String,
    pub full_request: bool,
    /// Failed units of an earlier run of this round that the rerun does not select.
    pub kept: Vec<SelectionUnit>,
    /// Set when the run is the merge step.
    pub merge: Option<MergeWrite>,
}

/// What the merge step adds to the round ledger.
#[derive(Debug)]
pub struct MergeWrite {
    pub gate_head: String,
    /// The record of the gate round that is updated in place. None opens a new round.
    pub updated: Option<Value>,
}

/// The engine selection of one finalize test run.
#[derive(Debug)]
pub struct PlannedTests {
    /// The base that the diff of the selection starts at.
    pub base: String,
    pub head: String,
    pub mode: RunMode,
    pub selection: Selection,
    /// Trigger of the whole suite, if any.
    pub trigger: Option<String>,
    pub summary: ScopedTests,
    pub inputs: PlanInputs,
    /// The number of the round to run or to replay. None without a round.
    pub round: Option<u32>,
    /// The test part of the selection reason.
    pub test_reason: String,
    /// The unit digest that a replayed round recorded.
    pub recorded_units: Option<TestUnitDigest>,
    /// Failed units of the round before that no longer exist at HEAD.
    pub dropped: Vec<SelectionUnit>,
    pub action: PlanAction,
}

impl PlannedTests {
    pub fn test_units(&self) -> TestUnitDigest {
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
    pub fn launches_nothing(&self) -> bool {
        !matches!(self.action, PlanAction::Run(_))
    }

    /// The commands of the selected units.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unit_commands(&self) -> Vec<String> {
        self.selection
            .units
            .iter()
            .map(|unit| unit.command.clone())
            .collect()
    }

    /// True when the gate selected nothing for its HEAD, so it records no round.
    pub fn opens_no_round(&self) -> bool {
        matches!(self.action, PlanAction::Run(None))
    }

    /// The blocker that stops finalize before any test unit, if any.
    pub fn stop_message(&self) -> Option<&str> {
        match &self.action {
            PlanAction::Stop(message) => Some(message),
            _ => None,
        }
    }
}

/// An issue of a round that belongs to no failed unit of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerIssue {
    pub kind: String,
    pub path: Option<String>,
    pub symbol: Option<String>,
    pub detail: Option<String>,
}

impl LedgerIssue {
    pub fn from_issue(issue: &Issue) -> Self {
        LedgerIssue {
            kind: issue.kind.as_str().to_owned(),
            path: issue.path.clone(),
            symbol: issue.symbol.clone(),
            detail: issue.detail.clone(),
        }
    }

    pub fn ledger_json(&self) -> Value {
        json!({"kind":self.kind,"path":self.path,"symbol":self.symbol,"detail":self.detail})
    }

    pub fn ledger_text(&self) -> String {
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
    pub fn reported_by(&self, issue: &Issue) -> bool {
        self.kind == issue.kind.as_str()
            && self.path == issue.path
            && self.symbol == issue.symbol
            && (self.path.is_some() || self.symbol.is_some() || self.detail == issue.detail)
    }
}

/// The latest finalize review of a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundReview {
    pub verdict: String,
    /// The IDs of the claims table rows that the review left unresolved.
    pub unresolved: Vec<String>,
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
    pub fn ledger_review_texts(&self) -> Vec<String> {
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
pub struct RoundRecord {
    pub number: u32,
    pub head: String,
    pub toolchain: String,
    pub full_request: bool,
    /// The failed units of the round, with those of its merge sub-record.
    pub failed: Vec<SelectionUnit>,
    pub issues: Vec<LedgerIssue>,
    /// The gate HEAD of the merge sub-record, if the merge step joined the round.
    pub merge_gate: Option<String>,
    /// None when no finalize review was recorded for the round. Only a ledger of one plan holds
    /// it.
    pub review: Option<RoundReview>,
    /// The review of each member of a shared ledger, by scope key. Empty for a single plan.
    pub reviews: BTreeMap<String, RoundReview>,
    pub value: Value,
}

impl RoundRecord {
    pub fn ledger_round_parse(value: &Value) -> Option<Self> {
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

    pub fn has_failures(&self) -> bool {
        !self.failed.is_empty() || !self.issues.is_empty()
    }

    /// True when a new HEAD needs a round also with an empty selection, because a review of this
    /// round asked for a revision or its claims check failed. In a shared ledger the revision of
    /// any member counts.
    pub fn ledger_round_forces_next(&self) -> bool {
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
pub fn ledger_round_failures(value: &Value) -> Option<(Vec<SelectionUnit>, Vec<LedgerIssue>)> {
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
pub fn merge_round_commands(merge: &Value) -> Option<BTreeSet<String>> {
    merge["units"]
        .as_array()?
        .iter()
        .map(|unit| SelectionUnit::from_json(unit).map(|unit| unit.command))
        .collect()
}

/// The recorded rounds, none without a ledger, or why the ledger cannot be used.
pub type RoundLedger = Result<Vec<RoundRecord>, String>;

/// A plan that finalizes on one branch together with the target plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundsMember {
    /// The path of the prompt in the repository. Its content is read from the HEAD tree.
    pub prompt: String,
    /// The plan scope key of the prompt.
    pub scope: String,
}

/// The ledger of a gate and the plans that share it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundsLedger {
    pub path: PathBuf,
    /// The members sorted by scope key. The target is always one of them.
    pub members: Vec<RoundsMember>,
}

impl RoundsLedger {
    /// The scope keys that a shared ledger records in its `plans` field. A ledger of one plan has
    /// no such field.
    pub fn plans(&self) -> Option<Vec<String>> {
        (self.members.len() > 1).then(|| {
            self.members
                .iter()
                .map(|member| member.scope.clone())
                .collect()
        })
    }
}

/// The next step of the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoundStep {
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
pub fn rounds_decide(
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

pub fn rounds_exhausted_message(rounds: &[RoundRecord], path: &Path) -> String {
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

pub fn rounds_invalid_message(cause: &str, path: &Path) -> String {
    format!(
        "BLOCKER finalize-rounds-ledger-invalid: {cause}; ledger={}; human intervention is required: the owner deletes the ledger file, and the next run starts at round 1",
        path.display()
    )
}

/// A selection that launches nothing and holds no unit.
pub fn rounds_idle_plan(head: &str, test_reason: String, action: PlanAction) -> PlannedTests {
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

pub fn rounds_stop_plan(head: &str, message: String) -> PlannedTests {
    rounds_idle_plan(
        head,
        "finalize stops before any test unit".into(),
        PlanAction::Stop(message),
    )
}

/// The rows of a recorded round: those of the gate, then those of its merge sub-record. A failed
/// gate row of a unit that the merge step ran again gives way to the merge rows, and so does the
/// failure list of the gate then.
pub fn rounds_recorded_rows(value: &Value) -> Vec<Value> {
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
pub fn rounds_replayed_plan(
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

/// The issues of `current` that report a problem of `previous` again.
pub fn rounds_still_reported(previous: &[LedgerIssue], current: Vec<Issue>) -> Vec<Issue> {
    current
        .into_iter()
        .filter(|issue| previous.iter().any(|earlier| earlier.reported_by(issue)))
        .collect()
}

/// The candidate tests of a selection: the scope gaps that only the candidate selection leaves
/// out, and the number of units that were selected for them.
pub fn rounds_candidates(strict: &[Issue], selected: &Selection) -> Option<String> {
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

/// A reason that lands in one receipt table cell, so it holds no pipe and no line break.
pub fn rounds_cell_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .replace('|', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::issue_from_text;

    fn recorded(number: u32, head: &str) -> Value {
        json!({"round":number,"head":head,"toolchain":"rustc 1","full_request":false,
            "failed_units":[],"issues":[],
            "test_units":{"count":0,"sha256":"digest"},"test_reason":"recorded","rows":[]})
    }

    #[test]
    fn a_recorded_round_parses_and_a_malformed_one_does_not() {
        let round = RoundRecord::ledger_round_parse(&recorded(2, "abc")).expect("a valid round");
        assert_eq!((round.number, round.head.as_str()), (2, "abc"));
        assert!(!round.has_failures());
        assert!(RoundRecord::ledger_round_parse(&json!({"round":1})).is_none());
    }

    #[test]
    fn the_next_step_follows_the_last_round_and_the_head() {
        let ledger: RoundLedger = Ok(vec![
            RoundRecord::ledger_round_parse(&recorded(1, "abc")).unwrap()
        ]);
        let step = |head: &str, ancestor: bool, empty: bool| {
            rounds_decide(&ledger, head, ancestor, "rustc 1", false, empty)
        };
        assert_eq!(step("abc", true, false), RoundStep::Replay(1));
        assert_eq!(step("def", true, false), RoundStep::New(2));
        assert_eq!(step("def", true, true), RoundStep::NoRound);
        assert!(matches!(step("def", false, false), RoundStep::Invalid(_)));
        assert_eq!(
            rounds_decide(&Ok(Vec::new()), "abc", true, "rustc 1", false, false),
            RoundStep::New(1)
        );
    }

    #[test]
    fn a_reason_for_a_table_cell_holds_no_pipe_and_no_line_break() {
        assert_eq!(rounds_cell_text("a|b\nc"), "a/b c");
    }

    #[test]
    fn a_stop_plan_launches_nothing_and_carries_its_message() {
        let planned = rounds_stop_plan("abc", "blocked".into());
        assert!(planned.launches_nothing());
        assert_eq!(planned.stop_message(), Some("blocked"));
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

    fn engine_result_unit(id: &str, package: &str) -> SelectionUnit {
        let mut unit = SelectionUnit::test(package, "--lib", None, &[], &[], "changed");
        unit.id = id.into();
        unit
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
}
