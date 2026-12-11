use super::*;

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
pub(super) fn rounds_kept_failures(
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
pub(super) enum MergeRoundStep {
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
pub(super) fn merge_round_decide(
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
pub(super) fn merge_round_replay_plan(
    head: &str,
    round: &RoundRecord,
    path: &Path,
) -> PlannedTests {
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
pub(super) fn merge_round_first_selection(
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
        full_suite_trigger_in(repo, gate, head, &changed),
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

pub(crate) use ::test_engine::toolchain::read_toolchain_identity;
#[cfg(test)]
pub(crate) use ::test_engine::toolchain::toolchain_environment;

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
pub(super) fn finalize_test_row(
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
pub(super) struct EngineRows {
    pub(super) rows: Vec<CheckOutcome>,
    /// Selected units with a failed result or without any result.
    pub(super) failed_units: Vec<SelectionUnit>,
    /// Failures that belong to none of those units.
    pub(super) unitless: Vec<Issue>,
}

/// Turns the results and the issues of one engine run into finalize rows. Passed and cited units
/// share one row. Each failed unit and each issue that belongs to no failed unit gives one failed
/// row. `issues` are the run's issues after the finalize issue rules.
pub(super) fn engine_result_rows(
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
        failed_units: broken
            .iter()
            .flat_map(|unit| case_units_for_failed(unit, input, issues))
            .chain(unrun)
            .collect(),
        unitless: rest,
    }
}

/// The units that the ledger records for one broken selection unit. When every unfinished result
/// of the unit names its case, the unit becomes one unit per case, so round 2 reruns only those
/// cases. Any other broken unit stays whole.
pub(super) fn case_units_for_failed(
    unit: &SelectionUnit,
    input: &RunInput,
    issues: &[Issue],
) -> Vec<SelectionUnit> {
    let whole = || vec![unit.clone()];
    let Some(package) = unit.package.as_deref() else {
        return whole();
    };
    if unit.kind != UnitKind::Test || unit.filter.is_some() {
        return whole();
    }
    let mut cases = BTreeSet::new();
    for result in input.units.iter().filter(|result| {
        !matches!(result.status.as_str(), "passed" | "skipped")
            && testrun_ledger_id_covers(&result.unit_id, &unit.id)
    }) {
        match input.cases.get(&result.unit_id) {
            Some(case) if !case.is_empty() && !case.starts_with('-') => {
                cases.insert(case.as_str());
            }
            _ => return whole(),
        }
    }
    if cases.is_empty() {
        return whole();
    }
    // An issue that names a case must name one of the cases of this unit.
    let owned_issues = issues.iter().filter(|issue| {
        issue
            .unit_id
            .as_deref()
            .is_some_and(|id| testrun_ledger_id_covers(id, &unit.id))
    });
    if owned_issues.into_iter().any(|issue| {
        issue
            .symbol
            .as_deref()
            .is_some_and(|symbol| !cases.contains(symbol))
    }) {
        return whole();
    }
    let Some(options) = case_rerun_options(unit, package) else {
        return whole();
    };
    let mut harness = vec!["--exact".to_owned()];
    harness.extend(
        unit.harness
            .iter()
            .filter(|flag| {
                ["--ignored", "--include-ignored", "--nocapture"].contains(&flag.as_str())
            })
            .cloned(),
    );
    cases
        .into_iter()
        .map(|case| {
            let mut case_unit = SelectionUnit::test(
                package,
                &unit.selector,
                Some(case),
                &harness,
                &options,
                &unit.reason,
            );
            case_unit.id.clone_from(&unit.id);
            case_unit.kind = unit.kind;
            case_unit.bound_commit.clone_from(&unit.bound_commit);
            case_unit
        })
        .collect()
}

/// The options that sit between the selector and the libtest harness of a test unit's command.
/// None when a command rebuilt from them would differ from `unit.command`.
pub(super) fn case_rerun_options(unit: &SelectionUnit, package: &str) -> Option<Vec<String>> {
    let mut rest = unit
        .command
        .strip_prefix(&format!("cargo test -p {package}"))?;
    if !unit.harness.is_empty() {
        rest = rest.strip_suffix(&format!(" -- {}", unit.harness.join(" ")))?;
    }
    if !unit.selector.is_empty() {
        rest = rest.strip_prefix(&format!(" {}", unit.selector))?;
    }
    let options: Vec<String> = rest.split_whitespace().map(str::to_owned).collect();
    let rebuilt = SelectionUnit::test(package, &unit.selector, None, &unit.harness, &options, "");
    (rebuilt.command == unit.command).then_some(options)
}

/// The values of the pre-run selection that its round records.
pub(super) struct PlanRecord {
    pub(super) head: String,
    pub(super) trigger: Option<String>,
    pub(super) units: Vec<Value>,
    pub(super) digest: TestUnitDigest,
    pub(super) test_reason: String,
}

/// The units that the engine ran although `planned` does not hold them, such as a unit that the
/// claims table adds.
pub(super) fn rounds_added_units(planned: &[Value], input: &RunInput) -> Vec<Value> {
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
pub(super) fn rounds_record(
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
pub(super) fn merge_round_record(merge: &MergeWrite, run: Value) -> Result<Value, String> {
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
pub(super) fn rounds_write(path: &Path, earlier: &[Value], round: Value) -> Result<(), String> {
    rounds_write_plans(path, None, earlier, round)
}

/// Writes the ledger. A shared ledger carries the scope keys of its members in `plans`.
pub(super) fn rounds_write_plans(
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
    crate::commands::report_capture::atomic_write(path, &bytes).map_err(|error| error.to_string())
}

/// Check id of the row about an earlier run of a round that was stopped.
pub(crate) const ROUNDS_INTERRUPTED_CHECK: &str = "finalize-round-interrupted";

/// The file beside the ledger that names the round whose tests are running. Its name does not
/// end in `.json`, because every such file in the shared directory is read as a ledger.
pub(super) fn rounds_started_path(ledger: &Path) -> PathBuf {
    let mut name = ledger.file_name().unwrap_or_default().to_os_string();
    name.push(".started");
    ledger.with_file_name(name)
}

/// The row about the run that `started` records. That run was stopped, because a run that ends
/// removes its record.
pub(super) fn rounds_started_row(started: &Value, path: &Path) -> CheckOutcome {
    let text = |key: &str| started[key].as_str().unwrap_or("unknown").to_owned();
    let number = |key: &str| {
        started[key]
            .as_u64()
            .map_or_else(|| "unknown".to_owned(), |value| value.to_string())
    };
    finalize_test_row(
        ROUNDS_INTERRUPTED_CHECK,
        None,
        CheckState::Advisory,
        &format!(
            "an earlier run of finalize round {} at HEAD {} started at {} as process {} with {} selected unit(s) and was stopped before it ended; no round was counted for it; record={}",
            number("round"),
            text("head"),
            text("started"),
            number("process"),
            number("units"),
            path.display()
        ),
    )
}

/// Records that the tests of a round start now, before the first unit. The ledger is written
/// only after the last unit, so this record is what a stopped run leaves of its round. Returns
/// the row about an earlier run that left its own record. A write failure is reported on stderr
/// and does not fail the gate, because the record is no part of the verdict.
pub(super) fn rounds_started_write(
    write: &RoundWrite,
    head: &str,
    units: usize,
) -> Option<CheckOutcome> {
    let path = rounds_started_path(&write.path);
    let earlier = std::fs::read(&path).ok().map(|bytes| {
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        rounds_started_row(&value, &path)
    });
    let record = json!({
        "version": 1,
        "round": write.number,
        "head": head,
        "merge_step": write.merge.is_some(),
        "units": units,
        "process": std::process::id(),
        "started": ::test_engine::run::utc_rfc3339(std::time::SystemTime::now()),
    });
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            crate::commands::report_capture::atomic_write(&path, record.to_string().as_bytes())
        });
    if let Err(error) = written {
        eprintln!(
            "gal finalize-check: cannot record the started round {}: {error}",
            path.display()
        );
    }
    earlier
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
    let interrupted = write
        .as_ref()
        .and_then(|write| rounds_started_write(write, &head, record.units.len()));
    // The owner request chose this selection. The tests themselves must not inherit it.
    let run = rounds_without_full_request(|| {
        run_selected(
            repo,
            Some(prompt),
            mode,
            Some(&base),
            Some(&head),
            selection,
            &crate::commands::support::finalize_progress::finalize_gate_progress_emit,
        )
    });
    // The run ended inside this process, so the round is no longer a started one.
    if let Some(write) = &write {
        let _ = std::fs::remove_file(rounds_started_path(&write.path));
    }
    let (run_record, input) = match run {
        Ok(run) => run,
        Err(error) => return interrupted.into_iter().chain([not_run(error)]).collect(),
    };
    // The digest stays the one of the plan, which the receipt of the selection states.
    let added = rounds_added_units(&record.units, &input);
    record.units.extend(added);
    let issues = finalize_map_issues(input.issues.clone(), &mut skipped);
    let mut found = engine_result_rows(&input, &run_record, &issues, trigger.as_deref());
    found.rows.extend(interrupted);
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
