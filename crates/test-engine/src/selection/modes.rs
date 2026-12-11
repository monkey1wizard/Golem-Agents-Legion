use super::*;

/// Splits previous failures into those that still exist at head and one scope-gap per deleted
/// or renamed failure.
pub fn retain_existing(
    root: &Path,
    graph: &CargoImpactGraph,
    units: Vec<SelectionUnit>,
) -> (Vec<SelectionUnit>, Vec<Issue>) {
    let mut kept = Vec::new();
    let mut issues = Vec::new();
    for unit in units {
        let case_rerun = unit.reason.starts_with(SELECTION_PREVIOUS_CASE);
        if unit.kind != UnitKind::Test && !case_rerun {
            kept.push(unit);
            continue;
        }
        let mut targets = graph.targets.iter().filter(|target| {
            Some(&target.package) == unit.package.as_ref()
                && selection_selector_matches(&unit.selector, target)
        });
        let exists = if case_rerun {
            let reruns = selection_case_reruns(root, graph, &unit);
            if !reruns.is_empty() {
                kept.extend(reruns);
                continue;
            }
            false
        } else {
            match unit.filter.as_deref() {
                None => targets.next().is_some(),
                Some(filter) => {
                    targets.any(|target| filter_exists(root, graph, target, filter, unit.exact()))
                }
            }
        };
        if exists {
            let mut unit = unit;
            unit.reason = format!("{SELECTION_PREVIOUS_REASON}{}", unit.id);
            kept.push(unit);
        } else {
            issues.push(Issue {
                kind: IssueKind::ScopeGap,
                unit_id: Some(unit.id.clone()),
                path: None,
                symbol: unit.filter.clone(),
                detail: Some(format!(
                    "previous failure {} ({}) no longer exists at head, so it was deleted or renamed",
                    unit.id, unit.command
                )),
            });
        }
    }
    (kept, issues)
}

/// Follows libtest: a filter exists when it is part of the full name of a test in the target, and
/// an exact filter only when it is a whole name. A name that a macro invocation or a test
/// generating attribute can produce counts too.
pub(super) fn filter_exists(
    root: &Path,
    graph: &CargoImpactGraph,
    target: &CargoTestTarget,
    filter: &str,
    exact: bool,
) -> bool {
    let Some(target_root) = graph.target_roots.get(target) else {
        return false;
    };
    let matches = |name: &str| {
        if exact {
            name == filter
        } else {
            name.contains(filter)
        }
    };
    module_map(root, target_root, true)
        .iter()
        .any(|(file, module)| {
            let Ok(text) = std::fs::read_to_string(root.join(file)) else {
                return false;
            };
            let parsed = parse_source(&text);
            let defined = parsed.defs.iter().any(|def| {
                let name = full_test_name(module, def);
                // An attribute such as `rstest` generates cases below the function name.
                let generated = def.marks.other && !def.is_test;
                ((def.is_test || generated) && matches(&name))
                    || (generated && filter.starts_with(&format!("{name}::")))
            });
            defined
                || parsed
                    .macros
                    .iter()
                    .filter(|range| range.invocation)
                    .flat_map(|range| &parsed.masked[range.start - 1..range.end])
                    .flat_map(|line| line.split(|ch: char| !is_identifier_char(ch)))
                    .filter(|word| !word.is_empty())
                    .any(|word| {
                        let name = if module.is_empty() {
                            word.to_owned()
                        } else {
                            format!("{module}::{word}")
                        };
                        matches(&name)
                    })
        })
}

pub(super) fn task_block(body: &str, task: &str) -> Option<String> {
    let mut block = Vec::new();
    let mut inside = false;
    for line in body.lines() {
        if line.starts_with("- [") {
            inside = line.get(6..).is_some_and(|rest| {
                rest.starts_with(task)
                    && !rest[task.len()..].starts_with(|c: char| c.is_ascii_alphanumeric())
            });
        } else if line.starts_with('#') {
            inside = false;
        }
        if inside {
            block.push(line);
        }
    }
    (!block.is_empty()).then(|| block.join("\n"))
}

pub(super) fn status_field(body: &str, field: &str) -> Option<String> {
    body.split_once("## Status")?
        .1
        .lines()
        .find_map(|line| line.trim().strip_prefix(field))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(super) fn dedupe(units: Vec<SelectionUnit>) -> Vec<SelectionUnit> {
    let mut seen = BTreeSet::new();
    units
        .into_iter()
        .filter(|unit| seen.insert((unit.kind == UnitKind::Baseline, unit.command.clone())))
        .collect()
}

/// The command of a unit without its filter and harness flags.
pub(super) fn selection_build_part(unit: &SelectionUnit) -> &str {
    let mut part = unit.command.as_str();
    if !unit.harness.is_empty() {
        let harness = format!(" -- {}", unit.harness.join(" "));
        part = part.strip_suffix(&harness).unwrap_or(part);
    }
    match &unit.filter {
        Some(filter) => part
            .strip_suffix(filter.as_str())
            .unwrap_or(part)
            .trim_end(),
        None => part,
    }
}

/// True when `wider` runs every case that the filtered unit `declared` runs, built the same way.
pub(super) fn selection_covers_declared(wider: &SelectionUnit, declared: &SelectionUnit) -> bool {
    wider.reason != cargo_tests::DECLARED_ACCEPTANCE_REASON
        // A previous failure unit is no unit of the diff selection.
        && !wider.reason.starts_with(SELECTION_PREVIOUS_REASON)
        && wider.kind == UnitKind::Test
        && wider.package == declared.package
        && wider.selector == declared.selector
        && !wider.exact()
        && wider.harness == declared.harness
        && selection_build_part(wider) == selection_build_part(declared)
        && declared.filter.as_deref().is_some_and(|filter| {
            wider
                .filter
                .as_deref()
                .is_none_or(|wider| filter.contains(wider))
        })
}

/// True when the sources show that a test target of `declared`, built at `head`, runs a test
/// whose full name contains its filter. Everything that the scan cannot decide counts as no test.
pub(super) fn selection_declared_has_test(
    root: &Path,
    graph: &CargoImpactGraph,
    head: &str,
    declared: &SelectionUnit,
) -> bool {
    let Some(filter) = declared.filter.as_deref() else {
        return false;
    };
    !declared.ignored()
        && graph
            .targets
            .iter()
            .filter(|target| {
                declared.package.as_ref() == Some(&target.package)
                    && selection_selector_matches(&declared.selector, target)
            })
            .filter_map(|target| graph.target_roots.get(target))
            .any(|target_root| selection_certain_test(root, head, target_root, filter))
}

/// Looks from the root file of one target for a plain `#[test]` function that is not ignored and
/// whose full name contains `filter`. It enters only inline modules and `mod x;` declarations that
/// carry no attribute which can leave them out. So it passes over `#[path]` modules, other `cfg`
/// gates, function bodies and the contents of macros. Each file on the way to the test must be the
/// same at `head`.
pub(super) fn selection_certain_test(
    root: &Path,
    head: &str,
    target_root: &str,
    filter: &str,
) -> bool {
    static GATE: OnceLock<Regex> = OnceLock::new();
    static MODULE: OnceLock<Regex> = OnceLock::new();
    static FRONT: OnceLock<Regex> = OnceLock::new();
    static TEST: OnceLock<Regex> = OnceLock::new();
    static IGNORE: OnceLock<Regex> = OnceLock::new();
    static NAME: OnceLock<Regex> = OnceLock::new();
    // An inner `cfg` or `cfg_attr` can leave out everything around it.
    let inner_gate = regex_once(&GATE, r"#\s*!\s*\[\s*cfg");
    let module = regex_once(
        &MODULE,
        r"^(?:\s*#\s*!?\s*\[\s*(?:cfg\s*\(\s*test\s*\)|(?:allow|warn|deny|expect|forbid|doc|recursion_limit)\b[^\[\]]*)\s*\])*\s*(?:pub(?:\s*\([^()]*\))?\s+)?mod\s+(\w+)\s*$",
    );
    let front = regex_once(
        &FRONT,
        r"^(?:\s*#\s*!?\s*\[\s*(?:cfg\s*\(\s*test\s*\)|(?:test|allow|warn|deny|expect|forbid|doc|should_panic|recursion_limit)\b[^\[\]]*)\s*\])*\s*(?:pub(?:\s*\([^()]*\))?\s+)?$",
    );
    let plain_test = regex_once(&TEST, r"#\s*\[\s*test\s*\]");
    let ignored = regex_once(&IGNORE, r"#\s*\[\s*ignore\b");
    let test_name = regex_once(&NAME, r"\bfn\s+(\w+)\s*\(\s*\)");
    let same_at_head = |file: &str, text: &str| {
        revision_arg(head)
            .and_then(|head| git_bytes(root, &["show", &format!("{head}:{file}")]))
            .is_ok_and(|bytes| {
                String::from_utf8_lossy(&bytes).replace('\r', "") == text.replace('\r', "")
            })
    };
    // Each file with its module path, the files that declare it and whether it is the root.
    let mut pending = vec![(target_root.to_owned(), Vec::new(), Vec::new(), true)];
    let mut seen = BTreeSet::new();
    while let Some((file, path, mut chain, is_root)) = pending.pop() {
        if !seen.insert(file.clone()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(&file)) else {
            continue;
        };
        let masked = mask_source(&text);
        if inner_gate.is_match(&masked) {
            continue;
        }
        chain.push((file.clone(), text));
        let names: BTreeMap<usize, &str> = test_name
            .captures_iter(&masked)
            .filter_map(|capture| Some((capture.get(0)?.start(), capture.get(1)?.as_str())))
            .collect();
        // The open brackets, each with the module name when it opens an entered module.
        let mut open: Vec<Option<&str>> = Vec::new();
        let mut item = 0;
        for (at, ch) in masked.char_indices() {
            if let Some(name) = names.get(&at) {
                let before = &masked[item..at];
                if front.is_match(before)
                    && plain_test.is_match(before)
                    && !ignored.is_match(before)
                    && open.iter().all(Option::is_some)
                {
                    let full: Vec<&str> = path
                        .iter()
                        .map(String::as_str)
                        .chain(open.iter().flatten().copied())
                        .chain([*name])
                        .collect();
                    if full.join("::").contains(filter)
                        && chain.iter().all(|(file, text)| same_at_head(file, text))
                    {
                        return true;
                    }
                }
            }
            if !matches!(ch, '(' | '[' | '{' | ')' | ']' | '}' | ';') {
                continue;
            }
            let declared = module
                .captures(&masked[item..at])
                .and_then(|capture| capture.get(1))
                .map(|name| name.as_str());
            match ch {
                '(' | '[' => open.push(None),
                '{' => open.push(declared),
                ';' => {
                    // A declaration inside another block resolves to another directory.
                    if let Some(name) = declared.filter(|_| open.is_empty()) {
                        let children =
                            cargo_tests::submodule_candidates(root, &file, is_root, name, None);
                        if let [child] = children.as_slice() {
                            let mut inner = path.clone();
                            inner.push(name.to_owned());
                            pending.push((child.clone(), inner, chain.clone(), false));
                        }
                    }
                }
                _ => {
                    open.pop();
                }
            }
            if matches!(ch, '{' | '}' | ';') {
                item = at + 1;
            }
        }
    }
    false
}

/// Leaves out each declared Acceptance filter unit that a unit of the diff selection runs in
/// full, and adds its reason to that unit, so that no case runs twice. A unit with another
/// command takes its place only when `has_test` finds a test for it, so that a declared filter
/// which matches no case still runs and fails.
pub(super) fn selection_merge_declared(
    mut units: Vec<SelectionUnit>,
    has_test: impl Fn(&SelectionUnit) -> bool,
) -> Vec<SelectionUnit> {
    let mut index = 0;
    while index < units.len() {
        let declared = &units[index];
        let wider = (declared.reason == cargo_tests::DECLARED_ACCEPTANCE_REASON
            && !declared.exact())
        .then(|| {
            units
                .iter()
                .position(|unit| selection_covers_declared(unit, declared))
                .filter(|&wider| units[wider].command == declared.command || has_test(declared))
        })
        .flatten();
        match wider {
            Some(wider) => {
                units[wider].reason = format!(
                    "{}; {}",
                    units[wider].reason,
                    cargo_tests::DECLARED_ACCEPTANCE_REASON
                );
                units.remove(index);
            }
            None => index += 1,
        }
    }
    // The reverse case: a declared filter that already runs an exact unit of the diff selection.
    let mut index = 0;
    while index < units.len() {
        let joined = units
            .iter()
            .position(|declared| selection_declared_runs_exact(declared, &units[index]));
        match joined {
            Some(declared) => {
                let exact = units.remove(index);
                let declared = if declared > index {
                    declared - 1
                } else {
                    declared
                };
                units[declared].reason = format!("{}; {}", units[declared].reason, exact.reason);
            }
            None => index += 1,
        }
    }
    units
}

/// True when the declared Acceptance filter unit `declared` runs the case of the exact unit
/// `exact`, built the same way, so that `exact` would run that case a second time.
pub(super) fn selection_declared_runs_exact(
    declared: &SelectionUnit,
    exact: &SelectionUnit,
) -> bool {
    let without_exact = |unit: &SelectionUnit| -> Vec<String> {
        unit.harness
            .iter()
            .filter(|arg| arg.as_str() != "--exact")
            .cloned()
            .collect()
    };
    declared.reason.starts_with(cargo_tests::DECLARED_ACCEPTANCE_REASON)
        && declared.kind == UnitKind::Test
        && !declared.exact()
        && !declared.ignored()
        && exact.kind == UnitKind::Test
        && !exact.reason.starts_with(cargo_tests::DECLARED_ACCEPTANCE_REASON)
        // A previous failure unit keeps its link to the evidence of its failure.
        && !exact.reason.starts_with(SELECTION_PREVIOUS_REASON)
        && exact.exact()
        && !exact.ignored()
        && exact.package == declared.package
        && exact.selector == declared.selector
        && without_exact(exact) == without_exact(declared)
        && selection_build_part(exact) == selection_build_part(declared)
        && declared
            .filter
            .as_deref()
            .zip(exact.filter.as_deref())
            .is_some_and(|(filter, case)| case.contains(filter))
}

/// Builds the selection set for one request. Every problem is returned, not only the first.
pub fn run_selection(request: &SelectionRequest) -> Selection {
    run_selection_with_claims(request, &[])
}

/// `run_selection` for a branch with several plans. The affected route also leaves out the claims
/// tables in `extra_claims`, which are repository paths, like the one of the request prompt.
pub fn run_selection_with_claims(
    request: &SelectionRequest,
    extra_claims: &[PathBuf],
) -> Selection {
    let selection = match request.mode {
        RunMode::Task => select_task_mode(request),
        RunMode::Affected => select_affected(request, extra_claims),
        RunMode::Failures => select_failures(request),
    };
    let mut selection = selection;
    let body = prompt_body(request).unwrap_or_default();
    selection_path_checks_extend(
        request.root,
        &body,
        request.head.unwrap_or("HEAD"),
        &mut selection,
    );
    let mut selection = selection_finish(request, selection);
    if selection.selection_base.is_none() {
        selection.selection_base = selection_requested_base(request);
    }
    selection
}

/// Closes the ledger of a mode selection, then merges and numbers its units.
pub(super) fn selection_finish(request: &SelectionRequest, mut selection: Selection) -> Selection {
    let graph = selection
        .diff
        .take()
        .map(|diff| selection_ledger_finish(request.root, &mut selection, request.mode, diff));
    let head = request.head.unwrap_or("HEAD");
    selection.units = dedupe(selection_merge_declared(selection.units, |declared| {
        graph
            .as_ref()
            .is_some_and(|graph| selection_declared_has_test(request.root, graph, head, declared))
    }));
    cargo_tests::number_units(&mut selection.units);
    selection
}

/// The empty selection of a run that stops before it selects. It names the base that its diff
/// would have started at.
pub fn selection_stopped(request: &SelectionRequest) -> Selection {
    Selection {
        selection_base: selection_requested_base(request),
        ..Selection::default()
    }
}

/// The base that the diff of `request` starts at unless an earlier record widens it: the Task
/// Base Commit in task mode, else the base option.
pub(super) fn selection_requested_base(request: &SelectionRequest) -> Option<String> {
    if request.mode != RunMode::Task {
        return request.base.map(str::to_owned);
    }
    let body = prompt_body(request).ok()?;
    selection_commit(request.root, &status_field(&body, "Task Base Commit:")?)
}

pub(super) fn prompt_body(request: &SelectionRequest) -> Result<String, String> {
    let Some(prompt) = request.prompt else {
        return Ok(String::new());
    };
    let path = if prompt.is_absolute() {
        prompt.to_path_buf()
    } else {
        request.root.join(prompt)
    };
    std::fs::read_to_string(&path)
        .map_err(|error| format!("prompt unreadable {}: {error}", path.display()))
}

pub(super) fn select_task_mode(request: &SelectionRequest) -> Selection {
    let mut selection = Selection::default();
    let body = match prompt_body(request) {
        Ok(body) => body,
        Err(error) => {
            selection.issues.push(gap(error));
            return selection;
        }
    };
    let task = request.task.unwrap_or_default();
    let Some(block) = task_block(&body, task) else {
        selection
            .issues
            .push(gap(format!("task {task} has no block in the prompt")));
        return selection;
    };
    let declared = selection_acceptance(&block, &mut selection.issues);
    let baseline_lines = cargo_tests::task_commands(&block, "Baseline");
    let base = status_field(&body, "Task Base Commit:");
    if baseline_lines.iter().any(|line| !line.trim().is_empty()) {
        match (
            cargo_tests::parse_acceptance(&baseline_lines),
            base.as_deref(),
        ) {
            (Ok(commands), Some(base)) => {
                selection.issues.extend(
                    commands
                        .iter()
                        .filter_map(|command| {
                            cargo_tests::declared_unsupported_issue(command, "Baseline")
                        })
                        .map(|text| issue_from_text(&text)),
                );
                selection
                    .units
                    .extend(cargo_tests::baseline_units(&commands, base));
            }
            (Ok(_), None) => selection
                .issues
                .push(gap("declared Baseline requires a fixed Task Base Commit")),
            (Err(error), _) => selection.issues.push(gap(format!("Baseline: {error}"))),
        }
    }
    selection_declared_extend(&mut selection, &declared);
    let Some(base) = base else {
        selection
            .issues
            .push(gap("task mode requires Task Base Commit in the prompt"));
        return selection;
    };
    let head = request.head.unwrap_or("HEAD");
    // The integration branch merged into the task is no change of the task.
    let own = pipeline::support::integration_branch::declared(&body)
        .map(|branch| {
            pipeline::support::integration_branch::task_own_base(request.root, &branch, &base, head)
        })
        .unwrap_or_else(|_| pipeline::support::integration_branch::TaskOwnBase {
            base: base.clone(),
            reason: String::new(),
        });
    let base = own.base;
    let base_reason = own.reason;
    selection_unreadable_extend(&mut selection, request.root, &base, head);
    match head_graph(request.root) {
        Ok(graph) => {
            let selected_earlier = !selection.units.is_empty();
            let mut code = selection_code_beside_claims(
                request.root,
                &graph,
                (&base, head),
                &body,
                &declared,
                selected_earlier,
                // A shared name, a trait method or a macro definition selects the callers of
                // every candidate, with the gap text as the reason, instead of a scope-gap.
                true,
                true,
                request.prompt.map(selection_claims_path).as_deref(),
            );
            if !base_reason.is_empty() {
                for unit in &mut code.units {
                    unit.reason = format!("{} ({base_reason})", unit.reason);
                }
            }
            selection.selection_absorb(code);
        }
        Err(error) => selection.issues.push(gap(error)),
    }
    selection
}

pub(super) fn select_affected(request: &SelectionRequest, extra_claims: &[PathBuf]) -> Selection {
    let mut selection = Selection::default();
    let (Some(base), Some(head)) = (request.base, request.head) else {
        selection
            .issues
            .push(gap("affected mode requires base and head"));
        return selection;
    };
    let mut changed = match selection_changed_paths(request.root, base, head) {
        Ok(changed) => changed,
        Err(error) => {
            selection.issues.push(gap(error));
            return selection;
        }
    };
    selection.changed = changed.iter().map(|change| change.path.clone()).collect();
    // The claims check reads the claims table of the plan, so its change selects nothing.
    let claims = request.prompt.map(selection_claims_path);
    changed.retain(|change| {
        Some(&change.path) != claims.as_ref()
            && !extra_claims
                .iter()
                .any(|claims| claims.as_path() == Path::new(&change.path))
    });
    let changes: Vec<String> = changed.iter().map(|change| change.path.clone()).collect();
    selection_unreadable_extend(&mut selection, request.root, base, head);
    let graph = match head_graph(request.root) {
        Ok(graph) => graph,
        Err(error) => {
            selection.issues.push(gap(error));
            return selection;
        }
    };
    if let Some(trigger) =
        crate::full_suite::full_suite_trigger_in(request.root, base, head, &changes)
    {
        let body = prompt_body(request).unwrap_or_default();
        let mut full = selection_doc_units_full_suite(
            request.root,
            &body,
            (base, head),
            &graph,
            &changes,
            &trigger,
        );
        full.changed = selection.changed;
        // Only the unreadable sources are known so far.
        full.issues.extend(selection.issues);
        full.ledger.selection_ledger_merge(selection.ledger);
        full.diff = Some(SelectionDiff {
            base: base.to_owned(),
            base_graph: None,
            head_graph: graph,
            changed,
            parsed: Vec::new(),
            hunk_checks: false,
        });
        return full;
    }
    let base_graph = if changes.iter().all(|path| looks_like_document(path)) {
        Ok(CargoImpactGraph::default())
    } else {
        selection_base_graph(request.root, base)
    };
    let base_graph = match base_graph {
        Ok(base_graph) => base_graph,
        Err(error) => {
            selection.issues.push(gap(error));
            return selection;
        }
    };
    let impact = cargo_tests::select_cargo_impact(&base_graph, &graph, &changes);
    selection_notes_add(&mut selection.notes, selection_impact_notes(&impact));
    selection
        .issues
        .extend(impact.issues.iter().map(|text| issue_from_text(text)));
    selection.units = affected_units(&graph, &impact, None);
    selection_ledger_impact(
        &mut selection.ledger,
        &base_graph,
        &graph,
        &changes,
        &selection.units,
        true,
    );
    selection.documentation_only = impact.documents.len() == changes.len();
    let body = prompt_body(request).unwrap_or_default();
    let documents: Vec<String> = changes
        .iter()
        .filter(|path| looks_like_document(path))
        .cloned()
        .collect();
    let nothing_else_selected = selection.units.is_empty();
    selection_doc_units_extend(
        &mut selection,
        request.root,
        &body,
        (base, head),
        &documents,
        nothing_else_selected,
    );
    let documents_only = documents.len() == changes.len();
    selection.diff = Some(SelectionDiff {
        base: base.to_owned(),
        base_graph: (!documents_only).then_some(base_graph),
        head_graph: graph,
        changed,
        parsed: Vec::new(),
        hunk_checks: false,
    });
    selection
}

pub(super) fn select_failures(request: &SelectionRequest) -> Selection {
    let (Some(requested), Some(head), Some(previous)) =
        (request.base, request.head, request.previous)
    else {
        let mut selection = Selection::default();
        selection
            .issues
            .push(gap("failures mode requires base, head and previous"));
        return selection;
    };
    let (Ok(found) | Err(found)) =
        previous_failures(request.root, previous, Some(requested), request.prompt);
    // A shared name, a trait method or a macro definition selects every candidate caller, as
    // in task mode, so that a retry of such a change is not refused for the same reason.
    selection_failures_of(request, requested, head, found, true)
}

/// The finished failures selection from `base` to `head` over the units `failed` of an earlier
/// run, for a caller that holds no run record. `candidates` goes to `select_from_changes`.
#[cfg_attr(not(test), allow(dead_code))] // finalize and quickfix call it
pub fn select_failures_from(
    root: &Path,
    base: &str,
    head: &str,
    failed: &[SelectionUnit],
    candidates: bool,
) -> Selection {
    let request = SelectionRequest {
        root,
        mode: RunMode::Failures,
        prompt: None,
        task: None,
        base: Some(base),
        head: Some(head),
        previous: None,
    };
    let found = SelectionPrevious {
        // Each unit runs again as a whole, as one does that a record gives no case for.
        reruns: failed
            .iter()
            .flat_map(|unit| selection_previous_reruns(unit, &[], &[], true))
            .collect(),
        ..SelectionPrevious::default()
    };
    let selection = selection_failures_of(&request, base, head, found, candidates);
    selection_finish(&request, selection)
}

/// The failures selection over what an earlier run left to do.
pub(super) fn selection_failures_of(
    request: &SelectionRequest,
    requested: &str,
    head: &str,
    found: SelectionPrevious,
    candidates: bool,
) -> Selection {
    let mut selection = Selection::default();
    let base = requested;
    selection.selection_base = Some(base.to_owned());
    selection.build_head = found.build_head;
    let nothing_failed = found.reruns.is_empty()
        && found.issues.is_empty()
        && found.carried.is_empty()
        && !found.build_head;
    selection.issues.extend(found.issues);
    let carried = found.carried;
    selection_unreadable_extend(&mut selection, request.root, base, head);
    let graph = match head_graph(request.root) {
        Ok(graph) => graph,
        Err(error) => {
            selection.issues.push(gap(error));
            selection.units.extend(found.reruns);
            selection_previous_paths(&mut selection, &carried);
            return selection;
        }
    };
    let (kept, issues) = retain_existing(request.root, &graph, found.reruns);
    selection.units.extend(kept);
    selection.issues.extend(issues);
    // The fix diff is selected also when the previous record is rejected.
    let body = prompt_body(request).unwrap_or_default();
    // Only the pipeline TEST of a retry names a task, and it runs its declared filters too.
    let declared = match request.task {
        Some(task) => match task_block(&body, task) {
            Some(block) => selection_acceptance(&block, &mut selection.issues),
            None => {
                selection
                    .issues
                    .push(gap(format!("task {task} has no block in the prompt")));
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    selection_declared_extend(&mut selection, &declared);
    if request.task.is_some() && nothing_failed {
        match selection_compile_unchanged_paths(request.root, base, head) {
            Ok(Some(paths)) => {
                for path in paths {
                    selection
                        .ledger
                        .selection_ledger_noted(&selection_path_key(&path));
                    selection_note_no_tests(
                        &mut selection.notes,
                        &path,
                        &format!(
                            "ledger: {path} is no compile input, so the retry tests nothing for it"
                        ),
                    );
                }
                return selection;
            }
            Ok(None) => {}
            Err(error) => selection.issues.push(gap(error)),
        }
    }
    let selected_earlier = !selection.units.is_empty();
    let fix = selection_code_beside_claims(
        request.root,
        &graph,
        (base, head),
        &body,
        // A declared command can run only some cases of a target, so it covers none here.
        &[],
        selected_earlier,
        candidates,
        request.task.is_some(),
        request.prompt.map(selection_claims_path).as_deref(),
    );
    if candidates {
        // Only the first unit of a command stays, so it takes the reasons of the fix diff too.
        for unit in &mut selection.units {
            for twin in fix.units.iter().filter(|twin| twin.command == unit.command) {
                unit.reason = format!("{}; {}", unit.reason, twin.reason);
            }
        }
    }
    selection.selection_absorb(fix);
    selection_previous_paths(&mut selection, &carried);
    selection
}

/// Gives each of `paths`, which come from an earlier record, an entry in the ledger, so that the
/// ledger close decides it when this diff does not. Without a diff to close, each path gets its
/// note here.
pub(super) fn selection_previous_paths(selection: &mut Selection, paths: &BTreeSet<String>) {
    for path in paths {
        if selection.diff.is_some() {
            selection
                .ledger
                .selection_ledger_item(&selection_path_key(path));
        } else {
            selection_note_no_tests(
                &mut selection.notes,
                path,
                &format!("ledger: no selected test covers the change of {path}"),
            );
        }
    }
}

/// Every changed path from `base` to `head` when both have the same compile inputs, else `None`.
pub(super) fn selection_compile_unchanged_paths(
    root: &Path,
    base: &str,
    head: &str,
) -> Result<Option<Vec<String>>, String> {
    let tree = |commit: &str| {
        crate::build::ebuild_compile_tree(
            root,
            crate::build::TreeSource::Commit(revision_arg(commit)?),
        )
    };
    if tree(base)? != tree(head)? {
        return Ok(None);
    }
    changed_paths(root, base, head).map(Some)
}

/// The Acceptance commands that a task block declares.
pub(super) fn selection_acceptance(block: &str, issues: &mut Vec<Issue>) -> Vec<CargoTestCommand> {
    cargo_tests::parse_acceptance(&cargo_tests::task_commands(block, "Acceptance")).unwrap_or_else(
        |error| {
            issues.push(gap(format!("Acceptance: {error}")));
            Vec::new()
        },
    )
}

/// Adds the units of the declared Acceptance commands, and the issues for the parts not run.
pub(super) fn selection_declared_extend(selection: &mut Selection, declared: &[CargoTestCommand]) {
    let (units, issues) = cargo_tests::declared_units(declared);
    selection.units.extend(units);
    selection
        .issues
        .extend(issues.iter().map(|text| issue_from_text(text)));
}

/// Rejects a unit id that could escape a run directory when used as a path component.
pub fn unit_id_is_path_safe(id: &str) -> bool {
    !id.is_empty()
        && id != ".."
        && id != "."
        && !id.contains("..")
        && !id.contains(['/', '\\', ':'])
}
