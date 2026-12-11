use super::*;

/// The ledger of the gate of `prompt` and the plans that share it. One member keeps the ledger
/// `<scope>.json`. Two or more share `shared/<hex>.json`, where `<hex>` is the SHA-256 of the
/// sorted scope keys joined by a newline. An error that starts with `BLOCKER` is a stop of the
/// gate. Any other error is a failure to resolve.
pub(crate) fn rounds_ledger_resolve(
    repo: &Path,
    prompt: &Path,
    text: Option<&str>,
) -> Result<RoundsLedger, String> {
    let scope = crate::commands::run_state::plan_input::resolve_scope(prompt)?;
    let directory = pipeline::support::git_dir::git_common_dir_in(repo)?.join(ROUNDS_DIRECTORY);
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
pub(super) fn rounds_ledger_or_stop(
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

pub(super) fn rounds_read(path: &Path) -> RoundLedger {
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
pub(super) fn rounds_review_only(number: usize, head: &str) -> Value {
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
pub(super) fn rounds_keep_review(path: &Path, round: &mut Value) {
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

/// The selection and the rows that a recorded round holds, without a launch.
pub(super) fn rounds_replay_plan(head: &str, round: &RoundRecord, path: &Path) -> PlannedTests {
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
pub(super) fn rounds_without_full_request<T>(action: impl FnOnce() -> T) -> T {
    let owner_request = std::env::var_os(FULL_SUITE_ENV);
    std::env::remove_var(FULL_SUITE_ENV);
    let result = action();
    if let Some(value) = owner_request {
        std::env::set_var(FULL_SUITE_ENV, value);
    }
    result
}

/// The parsed Acceptance commands of each task that name a part of the workspace.
pub(super) fn finalize_task_acceptance(
    prompt_text: &str,
) -> Result<Vec<(String, Vec<CargoTestCommand>)>, String> {
    let mut tasks = Vec::new();
    for (task, lines) in
        crate::commands::support::verification_map::verification_declarations(prompt_text).tasks
    {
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
pub(super) struct SelectionMember {
    /// The prompt path that the task evidence of the plan is looked up by.
    prompt: PathBuf,
    scope: String,
    text: String,
}

/// The plans whose Acceptance one selection covers: the target alone, or every member of a shared
/// ledger.
pub(super) struct SelectionPlans {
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
    pub(super) fn claims(&self) -> Vec<PathBuf> {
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
pub(super) fn rounds_selected_or_stop(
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
pub(super) fn rounds_first_selection(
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
        full_suite_trigger_in(repo, base, head, &changed),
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
pub(super) fn rounds_reclassified(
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

/// Why `units` cover every test unit of the workspace, or None when they leave one out. `diff`
/// names the diff whose impact they are.
pub(super) fn rounds_covers_every_unit(
    repo: &Path,
    diff: &str,
    units: &[SelectionUnit],
) -> Option<String> {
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
    crate::commands::test_engine::testrun_capture_process(
        "metadata",
        "cargo metadata --no-deps --offline --format-version 1",
        &output,
    );
    let output = output.ok().filter(|output| output.status.success())?;
    let metadata: Value = serde_json::from_slice(&output.stdout).ok()?;
    let graph = ::test_engine::cargo_test_commands::cargo_impact_graph(repo, &metadata).ok()?;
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
pub(super) fn rounds_later_selection(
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
pub(super) fn rounds_failure_plan(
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
        full_suite_trigger_in(repo, from, head, &changed),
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

/// Whether `older` is an ancestor of `head`. Only the exit codes 0 and 1 of
/// `git merge-base --is-ancestor` answer. Any other exit code, and a failure to start git, is an
/// error, so a failing git never counts as "not an ancestor".
pub(super) fn rounds_try_ancestor(repo: &Path, older: &str, head: &str) -> Result<bool, String> {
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
pub(super) fn rounds_is_ancestor(repo: &Path, older: &str, head: &str) -> bool {
    !older.starts_with('-')
        && Command::new("git")
            .current_dir(repo)
            .args(["merge-base", "--is-ancestor", older, head])
            .output()
            .is_ok_and(|output| output.status.success())
}
