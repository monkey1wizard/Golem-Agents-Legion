use super::*;

pub(super) fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = crate::commands::support::git::run_git_in(repo, args)
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(crate::commands::support::git::describe_git_failure(
            args, &output,
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

/// A task result is reused only when the task-level evidence query passes on
/// the tree of `head`. The error holds the query reason, and for a missed unit
/// every missed unit with its reason.
pub(super) fn head_bound_result(
    repo: &Path,
    prompt: &Path,
    task: &str,
    head: &str,
) -> Result<(), String> {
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
pub(super) fn finalize_further_misses(
    request: &TaskQueryRequest,
    first_unit: String,
    reasons: &mut Vec<String>,
) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let task_dir = |task: &str| {
        pipeline::support::receipt_path::resolve_receipt_path(Some(request.prompt), Some(task), "")
    };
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

pub(super) fn render(command: &CargoTestCommand) -> String {
    let mut words = vec!["cargo".to_owned()];
    words.extend(command.argv.iter().cloned());
    words.join(" ")
}

pub(super) fn changed_files(repo: &Path, from: &str, to: &str) -> Result<Vec<String>, String> {
    Ok(git(
        repo,
        &["diff", "--name-only", "--no-renames", "-z", from, to],
    )?
    .split('\0')
    .filter(|path| !path.is_empty())
    .map(str::to_owned)
    .collect())
}

pub(super) fn read_record(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Applies the issue rules of a finalize selection. Issues of the documentation check units are
/// left out. An unclassified path moves to `skipped`, and while a path is skipped the empty
/// selection that such a path leaves is no issue either. Equal issues stay once.
pub(super) fn finalize_map_issues(
    issues: Vec<Issue>,
    skipped: &mut BTreeSet<String>,
) -> Vec<Issue> {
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
pub(super) fn finalize_affected_selection(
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
pub(super) fn finalize_planned_tests(
    range: (&str, &str),
    mut selection: Selection,
    trigger: Option<String>,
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
        trigger,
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
pub(super) fn finalize_precheck(repo: &Path, prompt: &Path, base: &str, head: &str) -> Vec<Issue> {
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
pub(super) fn finalize_add_precheck(repo: &Path, prompt: &Path, planned: &mut PlannedTests) {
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
