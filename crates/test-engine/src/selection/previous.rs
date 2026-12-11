use super::*;

/// Every target of the head graph when `trigger` fired, else the required targets.
pub fn affected_units(
    graph: &CargoImpactGraph,
    impact: &CargoImpactSelection,
    trigger: Option<&str>,
) -> Vec<SelectionUnit> {
    match trigger {
        Some(trigger) => graph
            .targets
            .iter()
            .map(|target| {
                SelectionUnit::test(
                    &target.package,
                    &cargo_tests::target_selector(target),
                    None,
                    &[],
                    &[],
                    &format!("full suite trigger: {trigger}"),
                )
            })
            .collect(),
        None => cargo_tests::target_units(impact, &[]),
    }
}

/// What a failures run takes from the record of an earlier run.
#[derive(Debug, Default)]
pub struct SelectionPrevious {
    /// The units to run again. No issue removes one of them.
    pub reruns: Vec<SelectionUnit>,
    pub issues: Vec<Issue>,
    /// Paths of earlier issues, which the ledger of this run decides again.
    pub(super) carried: BTreeSet<String>,
    /// True when an earlier issue names no unit, so only a head build can decide it again.
    pub(super) build_head: bool,
}

/// An issue of an earlier record under the id of one of its units or of a part of that unit.
pub(super) struct SelectionPreviousIssue<'a> {
    unit_id: &'a str,
    symbol: Option<&'a str>,
}

/// Reads the record of an earlier run and decides its units and issues again. The record has to
/// sit in the test-runs directory of the scope of `prompt`, use schema 1, name `prompt` and end
/// at `base`. Each failed check is an issue. A record outside every test-runs directory under
/// `.dev/pipeline` is not read. The result is an error when it holds an issue, and the error
/// carries the same outcome, so no issue removes a rerun. The pipeline retry runs in task mode
/// for such a record.
pub fn previous_failures(
    root: &Path,
    previous: &Path,
    base: Option<&str>,
    prompt: Option<&Path>,
) -> Result<SelectionPrevious, SelectionPrevious> {
    let found = selection_previous_decide(root, previous, base, prompt);
    if found.issues.is_empty() {
        Ok(found)
    } else {
        Err(found)
    }
}

pub(super) fn selection_previous_decide(
    root: &Path,
    previous: &Path,
    base: Option<&str>,
    prompt: Option<&Path>,
) -> SelectionPrevious {
    let mut found = SelectionPrevious::default();
    let Some(record) = selection_previous_record(root, previous, prompt, &mut found.issues) else {
        return found;
    };
    selection_previous_checks(root, &record, base, prompt, &mut found.issues);
    let list = |key: &str| record[key].as_array().map_or(&[][..], Vec::as_slice);
    let mut entries = Vec::new();
    for value in list("selection") {
        if value["kind"] == "list" {
            continue;
        }
        match SelectionUnit::from_json(value) {
            Some(entry) => entries.push(entry),
            None => found.issues.push(gap(format!(
                "previous selection entry {} cannot be read, so it does not run again",
                value["id"]
            ))),
        }
    }
    let statuses: Vec<(&str, &str)> = list("units")
        .iter()
        .map(|result| {
            let text = |key: &str| result[key].as_str().unwrap_or_default();
            (text("unit_id"), text("status"))
        })
        .collect();
    let (_, unrun, unmatched) = failed_selection_units(&statuses, &entries);
    found.issues.extend(unmatched);
    // The failed listing ids, which name no selection entry.
    let mut listings = BTreeSet::new();
    let mut results: BTreeMap<&str, Vec<&serde_json::Value>> = BTreeMap::new();
    for result in list("units") {
        let id = result["unit_id"].as_str().unwrap_or_default();
        if selection_listing_id(id) {
            if selection_result_unfinished(result) {
                listings.insert(id);
            }
        } else if let Some(owner) = selection_previous_owner(&entries, id) {
            results.entry(owner).or_default().push(result);
        }
    }
    let mut reported: BTreeMap<&str, Vec<SelectionPreviousIssue>> = BTreeMap::new();
    for issue in list("issues") {
        let kind = issue["kind"].as_str().unwrap_or_default();
        let id = issue["unit_id"].as_str().filter(|id| !id.is_empty());
        let path = issue["path"]
            .as_str()
            .and_then(|path| selection_previous_path(root, path));
        // Every run checks the claims table again, so the earlier failure selects nothing and
        // asks for no build.
        if kind == "claims-table" {
            continue;
        }
        // A gap can carry the id of a unit of a still earlier record, so its id maps to nothing.
        if matches!(kind, "scope-gap" | "unclassified-path") {
            found.carried.extend(path);
            continue;
        }
        if issue["unit_id"].is_null() {
            found.carried.extend(path);
            // A build cannot decide what the selection itself reports as unsupported.
            found.build_head |= kind != "unsupported-harness";
            continue;
        }
        let Some(id) = id else {
            selection_problem_once(
                &mut found.issues,
                format!("previous {kind} issue has an unreadable unit id"),
            );
            continue;
        };
        if selection_listing_id(id) {
            listings.insert(id);
        } else if let Some(owner) = selection_previous_owner(&entries, id) {
            reported
                .entry(owner)
                .or_default()
                .push(SelectionPreviousIssue {
                    unit_id: id,
                    symbol: issue["symbol"].as_str(),
                });
        } else {
            selection_previous_unmatched(&mut found.issues, id);
        }
    }
    // A unit without a result runs again and is listed again. With a result for every unit,
    // nothing of this run lists what the earlier run failed to list.
    if unrun.is_empty() {
        for id in listings {
            selection_problem_once(
                &mut found.issues,
                format!(
                    "previous failed unit {id:?} is a listing unit that cannot be rerun in failures mode, so rerun in task mode"
                ),
            );
        }
    }
    for entry in &entries {
        let id = entry.id.as_str();
        // Two entries under one id share their results, so no result speaks for either.
        let shared = entries.iter().filter(|other| other.id == id).count() > 1;
        let ran = results.get(id).map_or(&[][..], Vec::as_slice);
        let issues = reported.get(id).map_or(&[][..], Vec::as_slice);
        // A pass that cannot stand on another commit cannot be carried, so the unit runs again.
        let unbound = ran.iter().any(|result| selection_result_unportable(result));
        found.reruns.extend(selection_previous_reruns(
            entry,
            ran,
            issues,
            shared || ran.is_empty() || unbound,
        ));
    }
    found
}

/// True when a passed or skipped result of an earlier run cannot serve a later commit. Its
/// evidence has no identity, its identity holds the whole tree because the input coverage is
/// unestablished, or its identity holds the tested commit. A failures run always tests another
/// commit than its record, so the task query would refuse such a carried result.
pub(super) fn selection_result_unportable(result: &serde_json::Value) -> bool {
    let evidence = &result["evidence"];
    !selection_result_unfinished(result)
        && evidence.is_object()
        && (!evidence["identity"].is_string()
            || evidence["input_coverage"] == "unestablished"
            || evidence["commit_bound"] == true)
}

/// True when the run of `record` stopped before its selection decided the change of its diff: it
/// has stages and none is the selection, or a scope gap or an unclassified path names no unit and no
/// file of the repository. A record without a stages field counts as complete.
pub fn previous_record_incomplete(root: &Path, record: &serde_json::Value) -> bool {
    let no_selection_stage = record["stages"]
        .as_array()
        .is_some_and(|stages| stages.iter().all(|stage| stage["name"] != "selection"));
    no_selection_stage
        || record["issues"].as_array().is_some_and(|issues| {
            issues.iter().any(|issue| {
                matches!(
                    issue["kind"].as_str(),
                    Some("scope-gap" | "unclassified-path")
                ) && issue["unit_id"].as_str().is_none_or(str::is_empty)
                    && issue["path"]
                        .as_str()
                        .and_then(|path| selection_previous_path(root, path))
                        .is_none()
            })
        })
}

/// Why the head of a previous record cannot start a failures run.
#[derive(Debug, PartialEq, Eq)]
pub enum PreviousHeadError {
    /// The record cannot be read, or it is no JSON object. Holds the reason.
    Unreadable(String),
    /// The record has no head.
    NoHead,
    /// The earlier run stopped before its selection, so its failures are not all known.
    Incomplete,
}

/// The head that the record `previous` ended at, the only start that a failures run can have.
/// The path rule is that of `previous_failures`.
pub fn previous_record_head(
    root: &Path,
    previous: &Path,
    prompt: Option<&Path>,
) -> Result<String, PreviousHeadError> {
    let mut issues = Vec::new();
    let Some(record) = selection_previous_record(root, previous, prompt, &mut issues) else {
        let reason = issues
            .first()
            .and_then(|issue| issue.detail.clone())
            .unwrap_or_else(|| "the record cannot be read".to_owned());
        return Err(PreviousHeadError::Unreadable(reason));
    };
    if !record.is_object() {
        return Err(PreviousHeadError::Unreadable(
            "the record is not a JSON object".to_owned(),
        ));
    }
    let Some(head) = record["head"].as_str().filter(|head| !head.is_empty()) else {
        return Err(PreviousHeadError::NoHead);
    };
    if previous_record_incomplete(root, &record) {
        return Err(PreviousHeadError::Incomplete);
    }
    Ok(head.to_owned())
}

/// The record file that `previous` names, when it is one that a run can have written. A record of
/// another scope is read and reported.
pub(super) fn selection_previous_record(
    root: &Path,
    previous: &Path,
    prompt: Option<&Path>,
    issues: &mut Vec<Issue>,
) -> Option<serde_json::Value> {
    let candidate = root.join(previous);
    let canonical = match std::fs::canonicalize(&candidate) {
        Ok(canonical) => canonical,
        Err(error) => {
            issues.push(gap(format!(
                "previous record unreadable {}: {error}",
                candidate.display()
            )));
            return None;
        }
    };
    let under = |directory: PathBuf| {
        std::fs::canonicalize(directory).is_ok_and(|directory| canonical.starts_with(directory))
    };
    let in_scope = under(crate::run::run_dir_for(root, prompt, ""));
    let in_pipeline = under(root.join(".dev").join("pipeline"))
        && canonical
            .components()
            .any(|part| part.as_os_str() == "test-runs");
    let named = canonical.file_name().is_some_and(|name| name == "run.json");
    if !named || !in_pipeline {
        issues.push(gap(format!(
            "previous record {} is not a run.json under .dev/pipeline test-runs",
            canonical.display()
        )));
        return None;
    }
    if !in_scope {
        issues.push(gap(format!(
            "previous record {} is not under the test-runs directory of this run's scope",
            canonical.display()
        )));
    }
    std::fs::read_to_string(&canonical)
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
        .map_err(|error| {
            issues.push(gap(format!("previous record is not valid JSON: {error}")));
        })
        .ok()
}

/// One issue for each field of `record` that does not fit this run.
pub(super) fn selection_previous_checks(
    root: &Path,
    record: &serde_json::Value,
    base: Option<&str>,
    prompt: Option<&Path>,
    issues: &mut Vec<Issue>,
) {
    if record["schema_version"] != 1 {
        issues.push(gap("previous record schema_version is not 1"));
    }
    for key in ["units", "selection", "issues"] {
        if !record[key].is_array() {
            issues.push(gap(format!("previous record field {key} is not an array")));
        }
    }
    match (base, record["head"].as_str()) {
        (Some(base), Some(head)) if base == head => {}
        (Some(base), Some(head)) => issues.push(gap(format!(
            "previous record head {head} does not match --base {base}"
        ))),
        _ => issues.push(gap("previous record has no head to compare with --base")),
    }
    let resolved = |path: &Path| {
        let full = root.join(path);
        std::fs::canonicalize(&full).unwrap_or(full)
    };
    let recorded = &record["prompt"];
    let same = match (recorded.as_str(), prompt) {
        (Some(recorded), Some(prompt)) => resolved(Path::new(recorded)) == resolved(prompt),
        (None, None) => recorded.is_null(),
        _ => false,
    };
    if !same {
        issues.push(gap(format!(
            "previous record prompt {recorded} does not match the prompt of this run, {}",
            prompt.map_or_else(|| "none".to_owned(), |path| path.display().to_string())
        )));
    }
}

/// True when `id` is the id of a listing unit.
pub(super) fn selection_listing_id(id: &str) -> bool {
    id.strip_prefix("list-")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// The id of the entry that `id` names. A split case unit or an expanded baseline part carries
/// one or more trailing `-<digits>` suffixes on the id of the original selection unit.
pub fn selection_previous_owner<'a>(entries: &'a [SelectionUnit], id: &str) -> Option<&'a str> {
    let mut stem = id;
    loop {
        if let Some(entry) = entries.iter().find(|entry| entry.id == stem) {
            return Some(&entry.id);
        }
        let (head, tail) = stem.rsplit_once('-')?;
        if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        stem = head;
    }
}

/// Maps the unit results of one run, each a unit id and a status, back to the units of
/// `selection`. A result belongs to a unit under its id or under its id with numeric suffixes.
/// Returns each unit with a result that is neither passed nor skipped, each unit without any
/// result, and one issue per unfinished id that no unit owns. A cited unit has a passed result.
/// A listing unit is no selection unit and gives no issue here. The cases that it did not list
/// leave their units without a result.
pub fn failed_selection_units(
    results: &[(&str, &str)],
    selection: &[SelectionUnit],
) -> (Vec<SelectionUnit>, Vec<SelectionUnit>, Vec<Issue>) {
    let mut ran = BTreeSet::new();
    let mut failed = BTreeSet::new();
    let mut issues = Vec::new();
    for &(id, status) in results {
        if selection_listing_id(id) {
            continue;
        }
        let unfinished = selection_status_unfinished(status);
        if let Some(owner) = selection_previous_owner(selection, id) {
            ran.insert(owner);
            if unfinished {
                failed.insert(owner);
            }
        } else if unfinished {
            selection_previous_unmatched(&mut issues, id);
        }
    }
    // Each unit id counts once, in selection order.
    let mut seen = BTreeSet::new();
    let (mut broken, mut unrun) = (Vec::new(), Vec::new());
    for unit in selection {
        let id = unit.id.as_str();
        if !seen.insert(id) {
            continue;
        }
        if failed.contains(id) {
            broken.push(unit.clone());
        } else if !ran.contains(id) {
            unrun.push(unit.clone());
        }
    }
    (broken, unrun, issues)
}

pub(super) fn selection_previous_unmatched(issues: &mut Vec<Issue>, id: &str) {
    selection_problem_once(
        issues,
        format!("previous failed unit {id:?} has no selection entry"),
    );
}

/// What of `entry` runs again: the whole unit when `whole` is set or something stands for all of
/// it, else the cases that failed or that an issue names, which can be none.
pub(super) fn selection_previous_reruns(
    entry: &SelectionUnit,
    results: &[&serde_json::Value],
    issues: &[SelectionPreviousIssue],
    whole: bool,
) -> Vec<SelectionUnit> {
    let failed = results
        .iter()
        .filter(|result| selection_result_unfinished(result))
        .map(|result| selection_result_case(result));
    // An issue stands for one case only when its symbol names the case of a result under its id.
    let named = issues.iter().map(|issue| {
        issue.symbol.filter(|symbol| {
            results.iter().any(|result| {
                result["unit_id"] == issue.unit_id && selection_result_case(result) == Some(*symbol)
            })
        })
    });
    // A case that libtest would read as a flag cannot be run alone.
    let cases: Option<BTreeSet<&str>> = failed
        .chain(named)
        .map(|case| case.filter(|case| !case.starts_with('-')))
        .collect();
    match cases.filter(|_| !whole) {
        Some(cases) => cases
            .into_iter()
            .map(|case| {
                let mut rerun = entry.clone();
                rerun.reason = format!("{SELECTION_PREVIOUS_CASE}{case}");
                rerun.filter = Some(case.to_owned());
                rerun
            })
            .collect(),
        None => {
            let mut rerun = entry.clone();
            rerun.reason = format!("{SELECTION_PREVIOUS_REASON}{}", entry.id);
            vec![rerun]
        }
    }
}

/// `path` of an earlier issue as a path of the repository. A path outside the repository, one
/// that climbs with `..` and a directory give none.
pub(super) fn selection_previous_path(root: &Path, path: &str) -> Option<String> {
    let given = Path::new(path);
    let relative = if given.is_absolute() {
        given.strip_prefix(root).ok()?
    } else {
        given
    };
    let parts = relative
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty() && !root.join(relative).is_dir()).then(|| parts.join("/"))
}

/// The full id of the commit that `revision` names.
pub(super) fn selection_commit(root: &Path, revision: &str) -> Option<String> {
    let commit = format!("{}^{{commit}}", revision_arg(revision).ok()?);
    selection_git_text(root, &["rev-parse", "--verify", "--quiet", &commit])
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// True when a recorded unit result is neither passed nor skipped.
pub(super) fn selection_result_unfinished(result: &serde_json::Value) -> bool {
    selection_status_unfinished(result["status"].as_str().unwrap_or_default())
}

/// True when a unit status is neither passed nor skipped.
pub(super) fn selection_status_unfinished(status: &str) -> bool {
    !matches!(status, "passed" | "skipped")
}

/// The exact case name that a recorded unit result ran, if the record holds one.
pub(super) fn selection_result_case(unit: &serde_json::Value) -> Option<&str> {
    unit["case"].as_str().filter(|case| !case.is_empty())
}

/// Adds one scope-gap for `detail`, unless that gap is already listed.
pub(super) fn selection_problem_once(problems: &mut Vec<Issue>, detail: String) {
    if !problems
        .iter()
        .any(|known| known.detail.as_deref() == Some(detail.as_str()))
    {
        problems.push(gap(detail));
    }
}

/// Reason prefix of a unit that runs again because it failed in the previous record.
pub(super) const SELECTION_PREVIOUS_REASON: &str = "previous failure ";

/// Reason prefix of a unit that `previous_failures` narrowed to one recorded case.
pub(super) const SELECTION_PREVIOUS_CASE: &str = "previous failed case ";

/// True when `target` is of a kind, and a name, that `selector` names.
pub(super) fn selection_selector_matches(selector: &str, target: &CargoTestTarget) -> bool {
    let mut words = selector.split_whitespace().peekable();
    if words.peek().is_none() {
        return true;
    }
    while let Some(word) = words.next() {
        let matched = match word {
            "--all-targets" => true,
            "--lib" => target.kind == "lib",
            "--bins" => target.kind == "bin",
            "--tests" => target.kind == "test",
            "--examples" => target.kind == "example",
            "--bin" | "--test" | "--example" => {
                words.next() == Some(target.name.as_str()) && word[2..] == target.kind
            }
            _ => false,
        };
        if matched {
            return true;
        }
    }
    false
}

/// One unit per target of the head graph that still holds the exact case of `unit`.
pub(super) fn selection_case_reruns(
    root: &Path,
    graph: &CargoImpactGraph,
    unit: &SelectionUnit,
) -> Vec<SelectionUnit> {
    let Some(case) = unit.filter.as_deref() else {
        return Vec::new();
    };
    let parsed =
        cargo_tests::parse_acceptance(std::slice::from_ref(&unit.command)).unwrap_or_default();
    // A baseline unit names its targets in its command only.
    let mut scopes: Vec<(Option<String>, String)> = Vec::new();
    if unit.selector.trim().is_empty() {
        scopes.extend(
            cargo_tests::declared_units(&parsed)
                .0
                .into_iter()
                .map(|part| (part.package, part.selector)),
        );
    }
    if scopes.is_empty() {
        scopes.push((unit.package.clone(), unit.selector.clone()));
    }
    let mut harness = vec!["--exact".to_owned()];
    harness.extend(
        unit.harness
            .iter()
            .filter(|flag| {
                ["--ignored", "--include-ignored", "--nocapture"].contains(&flag.as_str())
            })
            .cloned(),
    );
    graph
        .targets
        .iter()
        .filter(|target| {
            scopes.iter().any(|(package, selector)| {
                package.as_ref().is_none_or(|name| name == &target.package)
                    && selection_selector_matches(selector, target)
            })
        })
        .filter(|target| filter_exists(root, graph, target, case, true))
        .map(|target| {
            let mut rerun = SelectionUnit::test(
                &target.package,
                &cargo_tests::target_selector(target),
                Some(case),
                &harness,
                &cargo_tests::inherited_options(&parsed, &target.package),
                &format!("{SELECTION_PREVIOUS_REASON}{}", unit.id),
            );
            rerun.id.clone_from(&unit.id);
            rerun.kind = unit.kind;
            rerun.bound_commit.clone_from(&unit.bound_commit);
            rerun
        })
        .collect()
}
