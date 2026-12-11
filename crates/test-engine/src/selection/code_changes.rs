use super::*;

/// Units for one base to head diff under the task rules. Source files select by function, other
/// changed inputs select by Cargo target, and documentation paths add trusted commands.
/// `selected_earlier` says that the caller already selected a unit, such as a declared or a
/// baseline one. `candidates` goes to `select_from_changes`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn select_code_changes(
    root: &Path,
    graph: &CargoImpactGraph,
    base: &str,
    head: &str,
    body: &str,
    declared: &[CargoTestCommand],
    selected_earlier: bool,
    candidates: bool,
    narrow: bool,
) -> Selection {
    selection_code_beside_claims(
        root,
        graph,
        (base, head),
        body,
        declared,
        selected_earlier,
        candidates,
        narrow,
        None,
    )
}

/// `select_code_changes` for the diff `range`, leaving out the claims table path `claims`. The
/// claims check reads that file, so its change selects nothing and leaves no gap.
#[allow(clippy::too_many_arguments)]
pub(super) fn selection_code_beside_claims(
    root: &Path,
    graph: &CargoImpactGraph,
    range: (&str, &str),
    body: &str,
    declared: &[CargoTestCommand],
    selected_earlier: bool,
    candidates: bool,
    narrow: bool,
    claims: Option<&str>,
) -> Selection {
    // `narrow` keeps a path that no Rust file reads out of the package widening. Only the task
    // mode and the fix loop of a task set it.
    let (base, head) = range;
    let mut selection = Selection::default();
    let mut changed = match selection_changed_paths(root, base, head) {
        Ok(changed) => changed,
        Err(error) => {
            selection.issues.push(gap(error));
            return selection;
        }
    };
    changed.retain(|change| Some(change.path.as_str()) != claims);
    let changes: Vec<String> = changed.iter().map(|change| change.path.clone()).collect();
    let mut parsed = Vec::new();
    let mut read_base_graph = None;
    // Every document path counts, also one that a Cargo target reads.
    let documents: Vec<String> = changes
        .iter()
        .filter(|path| looks_like_document(path))
        .cloned()
        .collect();
    let (sources, others): (Vec<String>, Vec<String>) = changes.into_iter().partition(|path| {
        path.ends_with(".rs") && root.join(path).is_file() && graph.inputs.contains_key(path)
    });
    if !sources.is_empty() {
        // The parser needs one output format, whatever the git config of the user says.
        let mut args = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "-U0",
            "--text",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--inter-hunk-context=0",
        ];
        args.extend(SELECTION_DIFF_FLAGS);
        args.extend([base, head, "--"]);
        args.extend(sources.iter().map(String::as_str));
        match revision_arg(base)
            .and_then(|_| revision_arg(head))
            .and_then(|_| git_bytes(root, &args))
        {
            Ok(bytes) => {
                parsed = parse_diff(&String::from_utf8_lossy(&bytes));
                attach_preimage_test_ranges(root, base, &mut parsed);
                let (units, issues, ledger, notes) =
                    select_from_changes(root, graph, &parsed, declared, candidates);
                selection.units.extend(units);
                selection.notes.extend(notes);
                selection.issues.extend(issues);
                selection.ledger.selection_ledger_merge(ledger);
            }
            Err(error) => selection.issues.push(gap(error)),
        }
    }
    if !others.is_empty() {
        let documents_only = others.iter().all(|path| looks_like_document(path));
        let base_graph = if documents_only {
            Ok(CargoImpactGraph::default())
        } else {
            selection_base_graph(root, base)
        };
        match base_graph {
            Ok(base_graph) if narrow => {
                selection_narrow_others(
                    &mut selection,
                    (root, graph, &base_graph),
                    &others,
                    declared,
                    candidates,
                );
                read_base_graph = (!documents_only).then_some(base_graph);
            }
            Ok(base_graph) => {
                selection_impact_others(&mut selection, (graph, &base_graph), &others, declared);
                read_base_graph = (!documents_only).then_some(base_graph);
            }
            Err(error) => selection.issues.push(gap(error)),
        }
    }
    let nothing_else_selected = !selected_earlier && selection.units.is_empty();
    selection_doc_units_extend(
        &mut selection,
        root,
        body,
        (base, head),
        &documents,
        nothing_else_selected,
    );
    selection.diff = Some(SelectionDiff {
        base: base.to_owned(),
        base_graph: read_base_graph,
        head_graph: graph.clone(),
        changed,
        parsed,
        hunk_checks: true,
    });
    selection
}

/// A path that Cargo or the toolchain reads, which no Rust file reads by a literal path.
pub(super) fn selection_toolchain_path(path: &str) -> bool {
    matches!(
        path,
        "Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml"
    ) || path.starts_with(".cargo/")
}

/// Every literal `include_str!`, `include_bytes!` and `include!` of a Rust input of `graph`, by
/// the included path. A site is the reading file, its 1-based line and the text of that line. A
/// macro that a comment hides counts for nothing. One inside a string counts, as it does in the
/// impact graph, so a test fixture only over-selects.
pub(super) fn selection_read_sites(
    root: &Path,
    graph: &CargoImpactGraph,
) -> BTreeMap<String, Vec<(String, usize, String)>> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let include = regex_once(
        &CELL,
        r#"\b(?:include_str|include_bytes|include)!\s*[(\[{]\s*"([^"]+)""#,
    );
    let mut sites: BTreeMap<String, Vec<(String, usize, String)>> = BTreeMap::new();
    for file in graph.inputs.keys().filter(|path| path.ends_with(".rs")) {
        let Ok(text) = std::fs::read_to_string(root.join(file)) else {
            continue;
        };
        let masked = selection_mask(&text, true);
        let directory = Path::new(file).parent().unwrap_or_else(|| Path::new(""));
        let lines: Vec<&str> = text.lines().collect();
        for capture in include.captures_iter(&masked) {
            let (Some(whole), Some(path)) = (capture.get(0), capture.get(1)) else {
                continue;
            };
            let line = masked[..whole.start()].matches('\n').count() + 1;
            sites
                .entry(normalize_relative(&directory.join(path.as_str())))
                .or_default()
                .push((
                    file.clone(),
                    line,
                    lines.get(line - 1).copied().unwrap_or("").to_owned(),
                ));
        }
    }
    sites
}

/// A module-level `const` or `static` item that holds an include macro.
pub(super) struct SelectionConstItem {
    pub(super) name: String,
    /// True for any `pub` form, so a user can sit outside the file.
    pub(super) public: bool,
    /// The 1-based first and last line of the item.
    pub(super) first: usize,
    pub(super) last: usize,
}

/// The module-level `const` or `static` item that the include macro on `line` of `file` sits in.
/// `None` when the macro is in a function, an `impl`, an attribute or another kind of item.
pub(super) fn selection_const_reader(
    root: &Path,
    file: &str,
    line: usize,
) -> Option<SelectionConstItem> {
    static INCLUDE: OnceLock<Regex> = OnceLock::new();
    static HEAD: OnceLock<Regex> = OnceLock::new();
    static MODULE: OnceLock<Regex> = OnceLock::new();
    let include = regex_once(&INCLUDE, r"\b(?:include_str|include_bytes|include)\s*!");
    let head = regex_once(
        &HEAD,
        r"^(pub(?:\s*\([^()]*\))?\s+)?(?:const|static)\s+(?:mut\s+)?((?:r#)?\w+)",
    );
    let module = regex_once(&MODULE, r"\bmod\s+(?:r#)?\w+$");
    let masked = mask_source(&std::fs::read_to_string(root.join(file)).ok()?);
    let line_start: usize = masked
        .split_inclusive('\n')
        .take(line.checked_sub(1)?)
        .map(str::len)
        .sum();
    let at = line_start + include.find(masked[line_start..].lines().next()?)?.start();
    // The item starts after the last `;` or `}` at the brace level of the macro, or after the `{`
    // that opens the level. Only `mod` blocks may surround a module-level item.
    let bytes = masked.as_bytes();
    let mut stack: Vec<(u8, bool)> = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate().take(at) {
        match byte {
            b'{' => {
                stack.push((b'{', module.is_match(masked[..index].trim_end())));
                start = index + 1;
            }
            b'(' | b'[' => stack.push((*byte, false)),
            b')' | b']' => {
                stack.pop();
            }
            b'}' => {
                stack.pop();
                start = index + 1;
            }
            b';' if stack.last().is_none_or(|(open, _)| *open == b'{') => start = index + 1,
            _ => {}
        }
    }
    if stack.iter().any(|(open, module)| *open == b'{' && !module) {
        return None;
    }
    // The item ends at the next `;` outside brackets, or where the level closes.
    let mut depth = 0_i32;
    let mut end = masked.len();
    for (index, byte) in bytes.iter().enumerate().skip(at) {
        match byte {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => {
                depth -= 1;
                if depth < 0 {
                    end = index;
                    break;
                }
            }
            b';' if depth == 0 => {
                end = index + 1;
                break;
            }
            _ => {}
        }
    }
    // Outer attributes come off the front. A macro inside one of them reads for the item, not
    // for a value.
    let mut body = start;
    loop {
        let rest = masked[body..].trim_start();
        body = masked.len() - rest.len();
        if !rest.starts_with("#[") {
            break;
        }
        let mut depth = 0_i32;
        let close = rest.bytes().enumerate().find_map(|(index, byte)| {
            match byte {
                b'[' => depth += 1,
                b']' => depth -= 1,
                _ => {}
            }
            (byte == b']' && depth == 0).then_some(index)
        })?;
        body += close + 1;
    }
    if at < body || end < body {
        return None;
    }
    let capture = head.captures(&masked[body..end])?;
    let lines_before = |offset: usize| masked[..offset].matches('\n').count() + 1;
    Some(SelectionConstItem {
        name: capture[2].to_owned(),
        public: capture.get(1).is_some(),
        first: lines_before(body),
        last: lines_before(end.saturating_sub(1).max(body)),
    })
}

/// The users of a const as `(file, line, text)` and whether that list is complete.
pub(super) type SelectionConstUsers = (Vec<(String, usize, String)>, bool);

/// The 1-based lines of the functions, and of the module-level code, that use the name of `item`,
/// with the text of each line, and whether that list is complete. A use outside every function is
/// no user that a test can follow, so it makes the list incomplete. `None` when the source scan
/// cannot list the users at all: a file outside the module map, a file that another file includes
/// as text, or an include with no literal path.
pub(super) fn selection_const_users(
    root: &Path,
    graph: &CargoImpactGraph,
    file: &str,
    item: &SelectionConstItem,
) -> Option<SelectionConstUsers> {
    let owners: Vec<&CargoTestTarget> = graph
        .inputs
        .get(file)?
        .iter()
        .filter(|target| graph.targets.contains(*target))
        .collect();
    if owners.is_empty() {
        return None;
    }
    let mut packages = BTreeSet::new();
    for owner in owners {
        packages.insert(owner.package.clone());
        if item.public {
            if let Some(dependents) = graph.reverse.get(&owner.package) {
                packages.extend(dependents.iter().cloned());
            }
        }
    }
    let (sources, source_targets) = load_sources(root, graph, &packages);
    if selection_dynamic_include(&sources).is_some() {
        return None;
    }
    let mut maps: BTreeMap<CargoTestTarget, BTreeMap<String, String>> = BTreeMap::new();
    for target in source_targets.values().flatten() {
        maps.entry(target.clone()).or_insert_with(|| {
            graph
                .target_roots
                .get(target)
                .map(|target_root| module_map(root, target_root, true))
                .unwrap_or_default()
        });
    }
    let family = if item.public {
        None
    } else {
        Some(selection_private_family(
            root,
            graph,
            file,
            &sources,
            &source_targets,
            &maps,
        )?)
    };
    let word = Regex::new(&format!(r"\b{}\b", regex::escape(&item.name))).ok()?;
    let mut users = Vec::new();
    let mut complete = true;
    for (path, source) in &sources {
        if family.as_ref().is_some_and(|family| !family.contains(path)) {
            continue;
        }
        let lines: Vec<String> = std::fs::read_to_string(root.join(path))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        for line in selection_name_uses(source, &word, |_| false, |_, _| false, false, |_| false) {
            if path == file && (item.first..=item.last).contains(&line) {
                continue;
            }
            if selection_enclosing(&source.parsed.defs, line).is_empty() {
                // A static that a closure fills, an alias, a re-export or a macro body.
                complete = false;
                continue;
            }
            let text = lines.get(line - 1).cloned().unwrap_or_default();
            users.push((path.clone(), line, text));
        }
    }
    Some((users, complete))
}

/// True when `line` of `file` is inside a function body.
pub(super) fn selection_in_function(root: &Path, file: &str, line: usize) -> bool {
    std::fs::read_to_string(root.join(file))
        .is_ok_and(|text| !selection_enclosing(&parse_source(&text).defs, line).is_empty())
}

/// The units, issues and ledger entries that the impact selection of `paths` gives, which widens
/// to the owner targets of each path. Only the task and failures modes come here, so no binary
/// brings test targets.
pub(super) fn selection_impact_others(
    selection: &mut Selection,
    graphs: (&CargoImpactGraph, &CargoImpactGraph),
    paths: &[String],
    declared: &[CargoTestCommand],
) {
    let (graph, base_graph) = graphs;
    let impact = cargo_tests::select_cargo_impact_reaching(base_graph, graph, paths, false);
    selection_notes_add(&mut selection.notes, selection_impact_notes(&impact));
    selection
        .issues
        .extend(impact.issues.iter().map(|text| issue_from_text(text)));
    let units = cargo_tests::target_units(&impact, declared);
    selection_ledger_impact(
        &mut selection.ledger,
        base_graph,
        graph,
        paths,
        &units,
        false,
    );
    selection.units.extend(units);
}

/// The task mode and fix loop selection for the changed paths that no Rust source change
/// explains. A Rust path keeps the impact selection, such as a deleted module that selects its
/// owner target. Any other path that a Rust file includes selects the tests of the functions
/// that read it. A path that no test can be named for waits for the first finalize round.
pub(super) fn selection_narrow_others(
    selection: &mut Selection,
    graphs: (&Path, &CargoImpactGraph, &CargoImpactGraph),
    others: &[String],
    declared: &[CargoTestCommand],
    candidates: bool,
) {
    let (root, graph, base_graph) = graphs;
    let (rust, others): (Vec<String>, Vec<String>) = others
        .iter()
        .cloned()
        .partition(|path| path.ends_with(".rs"));
    if !rust.is_empty() {
        selection_impact_others(selection, (graph, base_graph), &rust, declared);
    }
    let sites = if others.is_empty() {
        BTreeMap::new()
    } else {
        selection_read_sites(root, graph)
    };
    let mut unowned = Vec::new();
    for path in &others {
        let key = selection_path_key(path);
        let owned = graph.inputs.contains_key(path) || base_graph.inputs.contains_key(path);
        let deferred = if selection_toolchain_path(path) {
            true
        } else if let Some(readers) = sites.get(path) {
            // One line added at each read site makes the reading function the changed one. A const
            // or static that reads the path hands over to the functions that use its name.
            let mut reads: Vec<(String, usize, String)> = Vec::new();
            let mut unlisted = false;
            let mut const_files: BTreeSet<&str> = BTreeSet::new();
            for (file, line, text) in readers {
                let item = selection_const_reader(root, file, *line);
                let Some(item) = item else {
                    // A site outside every function that is no plain const or static, such as
                    // a `#![doc]` attribute or a const with a brace in its value, waits for the
                    // first finalize round, beside the units that the module-level rule gets.
                    unlisted |= !selection_in_function(root, file, *line);
                    reads.push((file.clone(), *line, text.clone()));
                    continue;
                };
                const_files.insert(file.as_str());
                match selection_const_users(root, graph, file, &item) {
                    Some((users, complete)) => {
                        reads.extend(users);
                        unlisted |= !complete;
                    }
                    None => unlisted = true,
                }
            }
            let changes: Vec<FileChange> = reads
                .iter()
                .flat_map(|(file, line, text)| {
                    parse_diff(&format!(
                        "diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -{line},0 +{line} @@\n+{text}\n"
                    ))
                })
                .collect();
            let (mut units, issues, ledger, notes) =
                select_from_changes(root, graph, &changes, declared, candidates);
            // A reader that no selected test covers is open in the ledger of these changes. The
            // path then waits for the first finalize round, beside the units that it did get.
            let mut partial =
                units.is_empty() || unlisted || !ledger.selection_ledger_open().is_empty();
            if units.is_empty() {
                // A const of an integration test target that no function uses is read by that
                // whole target, so the target runs.
                for (target, target_root) in &graph.target_roots {
                    if target.kind == "test" && const_files.contains(target_root.as_str()) {
                        units.push(SelectionUnit::test(
                            &target.package,
                            &cargo_tests::target_selector(target),
                            None,
                            &[],
                            &[],
                            &format!("{path} is read by a const of this test target"),
                        ));
                    }
                }
                partial =
                    units.is_empty() || unlisted || !ledger.selection_ledger_open().is_empty();
            }
            for unit in &units {
                selection.ledger.selection_ledger_unit(&key, &unit.command);
            }
            selection.units.extend(units);
            selection.issues.extend(issues);
            selection.notes.extend(notes);
            partial
        } else if looks_like_document(path) {
            // A document without a reader gets only its documentation units.
            if !owned {
                unowned.push(path.clone());
            }
            false
        } else if owned {
            true
        } else {
            unowned.push(path.clone());
            false
        };
        if deferred {
            selection.ledger.selection_ledger_noted(&key);
            selection_note_no_tests(
                &mut selection.notes,
                path,
                &format!(
                    "finalize: {path} has no test to run in the task mode, the first finalize round selects it"
                ),
            );
        }
    }
    if !unowned.is_empty() {
        let impact = cargo_tests::select_cargo_impact_reaching(base_graph, graph, &unowned, false);
        // The ledger records each of their issues, so that it gives such a path no note of its
        // own and the build script pass can take the issue back.
        selection_ledger_impact(
            &mut selection.ledger,
            base_graph,
            graph,
            &unowned,
            &[],
            false,
        );
        // The unowned paths alone select no target. The gap that says so only helps when no
        // other path outside the Rust source changes was handled.
        let others_handled = others.len() > unowned.len() || !rust.is_empty();
        selection.issues.extend(
            impact
                .issues
                .iter()
                .filter(|text| !(others_handled && text.ends_with(SELECTION_EMPTY_AFTER_REMOVALS)))
                .map(|text| issue_from_text(text)),
        );
    }
}
