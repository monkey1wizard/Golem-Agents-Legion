use super::*;

/// Applies the inputs that the build scripts declared in `record`, the head build record of the
/// build stage. It is the second ledger pass, so it runs before the units do. The task and
/// failures modes look only at the unclassified paths: such a path with an owner is no longer an
/// issue and gets a no-tests note. The affected mode looks at every changed path and widens it
/// over the declared inputs, as if every target of an owner package owned it. It appends the new
/// units after the numbered ones and checks the cfg gate of their targets. An unclassified path
/// that widens to no unit gets a no-tests note. While any build script has no declared inputs
/// there, no path gets an owner, each unclassified path becomes a scope gap, and the affected
/// mode adds one scope gap for the run. A documentation only diff without a build record gets no
/// such run gap. The empty selection gap goes only when no path stays unclassified and an
/// unclassified path has a testable target. Nothing is compiled here.
pub fn selection_build_inputs_reclassify(
    root: &Path,
    mode: RunMode,
    record: Option<&serde_json::Value>,
    selection: &mut Selection,
) {
    let affected = mode == RunMode::Affected;
    let unclassified: BTreeSet<String> = selection
        .issues
        .iter()
        .filter(|issue| issue.kind == IssueKind::UnclassifiedPath)
        .filter_map(|issue| issue.path.clone())
        .collect();
    if !affected && unclassified.is_empty() {
        return;
    }
    let loaded = selection_cargo_metadata(root).and_then(|metadata| {
        cargo_tests::cargo_impact_graph(root, &metadata).map(|graph| (metadata, graph))
    });
    let (metadata, mut graph) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => {
            selection.issues.push(gap(error));
            return;
        }
    };
    let scripted = selection_build_script_packages(&metadata);
    if scripted.is_empty() {
        return;
    }
    // Only the declared inputs stay, so every owner found below is a build script owner.
    graph.inputs.clear();
    let mut undeclared = Vec::new();
    for package in &scripted {
        let added = record.and_then(|record| {
            let entry = record["packages"]
                .as_array()?
                .iter()
                .find(|entry| entry["name"] == package.as_str())?;
            // Declared paths are absolute in the checkout that was built.
            let source = Path::new(record["source_dir"].as_str()?);
            let directory = Path::new(entry["manifest_dir"].as_str()?);
            entry["build_script_inputs"]
                .as_array()
                .filter(|outputs| !outputs.is_empty())?
                .iter()
                .try_for_each(|output| {
                    cargo_tests::add_build_script_inputs(
                        &mut graph,
                        source,
                        package,
                        directory,
                        output.as_str()?,
                    )
                    .ok()
                })
        });
        if added.is_none() {
            undeclared.push(package.as_str());
        }
    }
    if !undeclared.is_empty() {
        let undeclared = undeclared.join(", ");
        for issue in &mut selection.issues {
            if let (IssueKind::UnclassifiedPath, Some(path)) = (issue.kind, &issue.path) {
                issue.detail = Some(format!(
                    "build script input declarations unavailable for {undeclared}, so {path} cannot be classified"
                ));
                issue.kind = IssueKind::ScopeGap;
            }
        }
        // A documentation only diff selects no test, so it has no record to hold declarations.
        let unbuilt_documents = record.is_none() && selection.documentation_only;
        if affected && !unbuilt_documents {
            selection.issues.push(gap(format!(
                "build script input declarations unavailable for {undeclared}, so no changed path gets a build script owner"
            )));
        }
        return;
    }
    let mut paths = unclassified.clone();
    if affected {
        paths.extend(selection.changed.iter().cloned());
    }
    let mut open = BTreeSet::new();
    let mut resolved_testable = false;
    let mut found = Vec::new();
    // Each widened unit by command, with the paths that widened to it.
    let mut widened: BTreeMap<String, (SelectionUnit, BTreeSet<String>)> = BTreeMap::new();
    for path in paths {
        let owners: BTreeSet<String> = selection_owners(&graph, &path)
            .map(|target| target.package.clone())
            .collect();
        let unowned = unclassified.contains(&path);
        if unowned && owners.is_empty() {
            open.insert(path);
            continue;
        }
        // A path that already has an owner or is a document takes only the added targets, and the
        // issues of this selection are not about it.
        let (units, issues) = selection_widen(&graph, &graph, &path);
        selection_notes_add(
            &mut selection.notes,
            selection_widen_notes(&graph, &graph, &path),
        );
        let key = selection_path_key(&path);
        if unowned {
            resolved_testable |= !units.is_empty();
            found.extend(issues.iter().map(|text| issue_from_text(text)));
            selection.ledger.selection_ledger_reopen(&key);
            let packages = owners.iter().cloned().collect::<Vec<_>>().join(", ");
            let uncovered = if !affected {
                Some(format!(
                    "ledger: no selected test covers the change of {path}, which only a build script declares, for {packages}"
                ))
            } else if units.is_empty() {
                Some(format!(
                    "ledger: cargo tests no target that the build script input {path} reaches, declared for {packages}"
                ))
            } else {
                None
            };
            if let Some(detail) = uncovered {
                selection.ledger.selection_ledger_noted(&key);
                selection_note_no_tests(&mut selection.notes, &path, &detail);
            }
        }
        if affected {
            for unit in units {
                selection.ledger.selection_ledger_unit(&key, &unit.command);
                widened
                    .entry(unit.command.clone())
                    .or_insert_with(|| (unit, BTreeSet::new()))
                    .1
                    .insert(path.clone());
            }
        }
        if !owners.is_empty() {
            selection.build_input_owners.insert(path, owners);
        }
    }
    // The first pass reports an empty selection only when the other changes select nothing.
    let drop_empty = open.is_empty() && resolved_testable;
    selection.issues.retain(|issue| {
        let resolved = issue.kind == IssueKind::UnclassifiedPath
            && issue.path.as_ref().is_some_and(|path| !open.contains(path));
        let empty = drop_empty
            && issue.kind == IssueKind::ScopeGap
            && issue.detail.as_deref() == Some(SELECTION_EMPTY_AFTER_REMOVALS);
        !resolved && !empty
    });
    selection.issues.extend(found);
    for (command, (mut unit, paths)) in widened {
        if selection.units.iter().any(|known| known.command == command) {
            continue;
        }
        unit.reason = format!(
            "changed input: {}",
            paths.into_iter().collect::<Vec<_>>().join(", ")
        );
        for target in graph.targets.iter().filter(|target| {
            unit.package.as_ref() == Some(&target.package)
                && unit.selector == cargo_tests::target_selector(target)
        }) {
            if let Some(found) = crate::precheck::cfg_issue(root, &metadata, target) {
                selection.issues.push(Issue {
                    kind: found.kind,
                    unit_id: None,
                    path: found.path,
                    symbol: None,
                    detail: Some(found.detail),
                });
            }
        }
        selection.units.push(unit);
    }
    // The ids follow the order of the units, so the earlier ones keep theirs.
    cargo_tests::number_units(&mut selection.units);
}

/// The Task Base Commit that the `## Status` section of the prompt `body` names.
pub fn selection_prompt_base(body: &str) -> Option<String> {
    status_field(body, "Task Base Commit:")
}

/// The claims table of the plan of `prompt`, as a path of the repository.
pub fn selection_claims_path(prompt: &Path) -> String {
    format!(".dev/plans/{}.claims.md", plan_scope_key(prompt))
}

/// The text of the file `path` at the commit `head`, or none when that commit has no such file.
pub fn selection_claims_file(
    root: &Path,
    head: &str,
    path: &str,
) -> Result<Option<String>, String> {
    let head = revision_arg(head)?;
    let spec = format!(":(top,literal){path}");
    let listed = git_bytes(root, &["ls-tree", "--full-tree", head, "--", &spec])?;
    if !listed.windows(6).any(|part| part == b" blob ") {
        return Ok(None);
    }
    let content = git_bytes(root, &["show", &format!("{head}:{path}")])?;
    Ok(Some(String::from_utf8_lossy(&content).into_owned()))
}

/// The rows and errors of every claims table of one commit.
pub struct ClaimsTables {
    /// True when the plan of the prompt has a table among them.
    pub own: bool,
    /// None of the rows when no plan has a table.
    pub scan: ClaimScan,
}

/// Reads every `.dev/plans/*.claims.md` of the commit `head`, because a branch that integrates
/// several plans registers each changed document line in the table of its plan. An error of another
/// table names that table, and an ID that two tables use is an error.
pub fn selection_claims_tables(
    root: &Path,
    head: &str,
    prompt: &Path,
) -> Result<ClaimsTables, String> {
    let own_path = selection_claims_path(prompt);
    let revision = revision_arg(head)?;
    let listed = git_bytes(
        root,
        &[
            "ls-tree",
            "--full-tree",
            "--name-only",
            "-z",
            revision,
            "--",
            ":(top,literal).dev/plans/",
        ],
    )?;
    let mut tables = ClaimsTables {
        own: false,
        scan: ClaimScan::default(),
    };
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for path in String::from_utf8_lossy(&listed)
        .split('\0')
        .filter(|path| path.ends_with(".claims.md"))
    {
        let Some(text) = selection_claims_file(root, head, path)? else {
            continue;
        };
        let own = path == own_path;
        tables.own |= own;
        let scan = scan_claims(&text);
        tables
            .scan
            .errors
            .extend(scan.errors.into_iter().map(|error| {
                if own {
                    error
                } else {
                    format!("{path}: {error}")
                }
            }));
        for row in &scan.rows {
            // A repeat inside one table is already an error of that table.
            if let Some(first) = owners.get(&row.id).filter(|first| *first != path) {
                tables
                    .scan
                    .errors
                    .push(format!("duplicate ID `{}` in {first} and {path}", row.id));
            }
            owners
                .entry(row.id.clone())
                .or_insert_with(|| path.to_owned());
        }
        tables.scan.rows.extend(scan.rows);
    }
    Ok(tables)
}

/// True for a document whose changed lines the claims table has to register.
pub(super) fn selection_claims_covers(path: &str) -> bool {
    path == "README.md"
        || (path.starts_with("docs/") && !path.starts_with("docs/i18n/") && path.ends_with(".md"))
}

/// The new or changed line numbers of each covered document between `base` and `head`.
pub fn selection_claims_changed_lines(
    root: &Path,
    base: &str,
    head: &str,
) -> Result<BTreeMap<String, BTreeSet<usize>>, String> {
    let mut changed = BTreeMap::new();
    for change in selection_changed_paths(root, base, head)? {
        if !selection_claims_covers(&change.path) || change.new_mode.trim_matches('0').is_empty() {
            continue;
        }
        let spec = format!(":(top,literal){}", change.path);
        let mut args = vec!["diff", "-U0", "--text", "--inter-hunk-context=0"];
        args.extend(SELECTION_DIFF_FLAGS);
        args.extend([base, head, "--", spec.as_str()]);
        let patch = git_bytes(root, &args)?;
        let mut lines = BTreeSet::new();
        for header in String::from_utf8_lossy(&patch)
            .lines()
            .filter(|line| line.starts_with("@@ "))
        {
            let added = header
                .split(' ')
                .nth(2)
                .and_then(|range| range.strip_prefix('+'))
                .and_then(|range| {
                    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
                    Some((start.parse::<usize>().ok()?, count.parse::<usize>().ok()?))
                });
            let Some((start, count)) = added else {
                return Err(format!(
                    "git diff gave an unknown hunk header for {}: {header}",
                    change.path
                ));
            };
            lines.extend(start..start + count);
        }
        changed.insert(change.path, lines);
    }
    Ok(changed)
}

/// True when `unit` already runs the exact case `case` of the target that `selector` names.
pub(super) fn selection_claims_runs(
    unit: &SelectionUnit,
    package: &str,
    selector: &str,
    case: &str,
) -> bool {
    unit.kind == UnitKind::Test
        && unit.package.as_deref() == Some(package)
        && unit.selector == selector
        && !unit
            .harness
            .iter()
            .any(|flag| flag == "--skip" || flag == "--ignored")
        && unit
            .filter
            .as_deref()
            .is_none_or(|filter| filter == case || (!unit.exact() && case.contains(filter)))
}

/// Adds one unit for each test that a claims table of `head` cites and that has no valid
/// reuse on `head`. This is the only widening of a selection for the claims check. A case that no
/// target of its package holds adds nothing, and the check reports it as nonexistent.
pub fn selection_claims_extend(
    root: &Path,
    prompt: Option<&Path>,
    head: &str,
    selection: &mut Selection,
) {
    let Some(prompt) = prompt else {
        return;
    };
    // The check itself reports a table that cannot be read.
    let Ok(tables) = selection_claims_tables(root, head, prompt) else {
        return;
    };
    let cited: BTreeSet<(String, String)> = tables
        .scan
        .rows
        .into_iter()
        .filter_map(|row| match row.proof {
            ClaimProof::Test { package, case } if !case.starts_with('-') => Some((package, case)),
            _ => None,
        })
        .collect();
    let cited: Vec<(String, String)> = cited.into_iter().collect();
    let reuse = crate::evidence_query::query_case_reuse(root, Some(prompt), head, &cited);
    let missed: Vec<(String, String)> = cited
        .into_iter()
        .zip(reuse)
        .filter(|(_, reuse)| matches!(reuse, crate::evidence_query::CaseReuse::Miss(_)))
        .map(|(cited, _)| cited)
        .collect();
    if missed.is_empty() {
        return;
    }
    let graph = match head_graph(root) {
        Ok(graph) => graph,
        Err(error) => {
            selection.issues.push(gap(format!("claims table: {error}")));
            return;
        }
    };
    let harness = ["--exact".to_owned()];
    let before = selection.units.len();
    for (package, case) in missed {
        for target in graph.targets.iter().filter(|t| t.package == package) {
            let selector = cargo_tests::target_selector(target);
            if !filter_exists(root, &graph, target, &case, true)
                || selection
                    .units
                    .iter()
                    .any(|unit| selection_claims_runs(unit, &package, &selector, &case))
            {
                continue;
            }
            selection.units.push(SelectionUnit::test(
                &package,
                &selector,
                Some(&case),
                &harness,
                &[],
                &format!("claims-added case without valid reuse: {case}"),
            ));
        }
    }
    if selection.units.len() > before {
        cargo_tests::number_units(&mut selection.units);
    }
}
