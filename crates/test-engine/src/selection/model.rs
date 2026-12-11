use super::*;

/// Inputs of one selection run.
pub struct SelectionRequest<'a> {
    pub root: &'a Path,
    pub mode: RunMode,
    pub prompt: Option<&'a Path>,
    pub task: Option<&'a str>,
    pub base: Option<&'a str>,
    pub head: Option<&'a str>,
    pub previous: Option<&'a Path>,
}

/// One selection set and every problem found while building it.
#[derive(Debug, Default)]
pub struct Selection {
    pub units: Vec<SelectionUnit>,
    pub issues: Vec<Issue>,
    /// Every changed path of an affected diff. The other modes leave it empty.
    pub changed: Vec<String>,
    /// True when an affected diff is empty or the selection classified every changed path as
    /// documentation. It stays false when the diff was not classified.
    pub documentation_only: bool,
    /// Build script owner packages of each path that a declared build script input matched. It is
    /// recorded and never blocks.
    pub build_input_owners: BTreeMap<String, BTreeSet<String>>,
    /// What each changed path, changed function and module-level change got.
    pub ledger: SelectionLedger,
    /// Changed paths that need no test.
    pub notes: Vec<Note>,
    /// The base that the diff of this selection starts at, when it is known.
    pub selection_base: Option<String>,
    /// True when only a head build can decide an issue of the previous record again.
    pub build_head: bool,
    /// Changed paths that a declared path check covers. The precheck reports them as
    /// unclassified before the selection reads the declarations, so the run drops those issues.
    pub path_checked: BTreeSet<String>,
    /// The diff that the ledger close checks. `run_selection` takes it.
    pub(super) diff: Option<SelectionDiff>,
}

impl Selection {
    /// Adds the selection of one diff.
    pub(super) fn selection_absorb(&mut self, other: Selection) {
        self.units.extend(other.units);
        self.issues.extend(other.issues);
        self.ledger.selection_ledger_merge(other.ledger);
        self.notes.extend(other.notes);
        self.diff = other.diff;
    }
}

/// The diff behind a selection, as far as the ledger close reads it.
#[derive(Debug)]
pub(super) struct SelectionDiff {
    pub(super) base: String,
    /// Read only when the selection needed it, so the affected ledger close may still have to
    /// read it.
    pub(super) base_graph: Option<CargoImpactGraph>,
    pub(super) head_graph: CargoImpactGraph,
    pub(super) changed: Vec<SelectionChangedPath>,
    pub(super) parsed: Vec<FileChange>,
    /// True in the modes that read changed lines.
    pub(super) hunk_checks: bool,
}

/// One change item of a path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SelectionItem {
    /// The changed path itself.
    Path,
    /// A changed or deleted function of the path.
    Function(String),
    /// A changed line outside every function body, numbered in the head file, or in the base
    /// file for a removed line.
    ModuleLevel(usize),
    /// A changed line inside a macro, numbered the same way.
    MacroLine(usize),
}

/// A changed path and one of its items.
pub type SelectionItemKey = (String, SelectionItem);

/// What the selection gave one change item.
#[derive(Debug, Clone, Default)]
pub struct SelectionDisposition {
    /// The command of each unit, which stays the same when units are deduped and numbered.
    pub(super) units: BTreeSet<String>,
    pub(super) issue: bool,
    pub(super) note: bool,
    /// An issue names the item itself, so the item stays closed.
    pub(super) named: bool,
    /// What the item got does not run all that the change needs: a place that has to run it got
    /// neither a unit nor an issue, or its narrow units cannot reach every use of it.
    missing: bool,
}

impl SelectionDisposition {
    /// True when the ledger close still has to decide the item.
    fn is_open(&self) -> bool {
        !self.named && (self.missing || (self.units.is_empty() && !self.issue && !self.note))
    }
}

/// The change items of a diff with their dispositions. What an item gets, its path gets too. A
/// missing disposition and an issue that names an item stay with that item.
#[derive(Debug, Default)]
pub struct SelectionLedger(pub(super) BTreeMap<SelectionItemKey, SelectionDisposition>);

impl SelectionLedger {
    pub(super) fn selection_ledger_item(
        &mut self,
        key: &SelectionItemKey,
    ) -> &mut SelectionDisposition {
        self.0.entry(key.clone()).or_default()
    }

    /// Applies `change` to the item and to its path.
    fn selection_ledger_record(
        &mut self,
        key: &SelectionItemKey,
        change: impl Fn(&mut SelectionDisposition),
    ) {
        change(self.selection_ledger_item(key));
        if key.1 != SelectionItem::Path {
            change(self.selection_ledger_item(&(key.0.clone(), SelectionItem::Path)));
        }
    }

    pub(super) fn selection_ledger_unit(&mut self, key: &SelectionItemKey, command: &str) {
        self.selection_ledger_record(key, |entry| {
            entry.units.insert(command.to_owned());
        });
    }

    pub(super) fn selection_ledger_issue(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_record(key, |entry| entry.issue = true);
    }

    pub(super) fn selection_ledger_named(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_issue(key);
        self.selection_ledger_item(key).named = true;
    }

    pub(super) fn selection_ledger_missing(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_item(key).missing = true;
    }

    pub(super) fn selection_ledger_noted(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_record(key, |entry| entry.note = true);
    }

    /// Takes back the issue of a path that a later pass classified, so that the pass can give the
    /// path what it gets instead.
    pub(super) fn selection_ledger_reopen(&mut self, key: &SelectionItemKey) {
        let entry = self.selection_ledger_item(key);
        entry.issue = false;
        entry.named = false;
        entry.missing = false;
    }

    pub(super) fn selection_ledger_disposed(&self, path: &str) -> bool {
        self.0
            .get(&(path.to_owned(), SelectionItem::Path))
            .is_some_and(|entry| !entry.units.is_empty() || entry.issue || entry.note)
    }

    pub(super) fn selection_ledger_merge(&mut self, other: SelectionLedger) {
        for (key, added) in other.0 {
            let entry = self.0.entry(key).or_default();
            entry.units.extend(added.units);
            entry.issue |= added.issue;
            entry.note |= added.note;
            entry.named |= added.named;
            entry.missing |= added.missing;
        }
    }

    /// Every item that the ledger close still has to decide.
    pub fn selection_ledger_open(&self) -> Vec<SelectionItemKey> {
        self.0
            .iter()
            .filter(|(_, entry)| entry.is_open())
            .map(|(key, _)| key.clone())
            .collect()
    }
}

pub(super) fn selection_path_key(path: &str) -> SelectionItemKey {
    (path.to_owned(), SelectionItem::Path)
}

pub(super) fn selection_function_key(path: &str, name: &str) -> SelectionItemKey {
    (path.to_owned(), SelectionItem::Function(name.to_owned()))
}

/// Adds a no-tests note for `path`, once per detail.
pub(super) fn selection_note_no_tests(notes: &mut Vec<Note>, path: &str, detail: &str) {
    if !notes
        .iter()
        .any(|note| note.path == path && note.detail == detail)
    {
        notes.push(Note {
            kind: NoteKind::NoTests,
            path: path.to_owned(),
            detail: detail.to_owned(),
        });
    }
}

/// The notes that tell why `impact` left a gal-cli test target out or kept one the rule could
/// not decide. They are the reasons that `run.json` records.
pub(super) fn selection_impact_notes(impact: &cargo_tests::CargoImpactSelection) -> Vec<Note> {
    let narrowed = impact
        .narrowed
        .iter()
        .map(|(path, detail)| (NoteKind::Narrowed, path, detail));
    let kept = impact
        .fallbacks
        .iter()
        .map(|(path, detail)| (NoteKind::Fallback, path, detail));
    narrowed
        .chain(kept)
        .map(|(kind, path, detail)| Note {
            kind,
            path: path.clone(),
            detail: detail.clone(),
        })
        .collect()
}

/// Adds `notes` that the list does not hold yet.
pub(super) fn selection_notes_add(notes: &mut Vec<Note>, added: Vec<Note>) {
    for note in added {
        if !notes.contains(&note) {
            notes.push(note);
        }
    }
}

/// The notes of the impact selection that `selection_widen` makes for `path`.
pub(super) fn selection_widen_notes(
    base: &CargoImpactGraph,
    head: &CargoImpactGraph,
    path: &str,
) -> Vec<Note> {
    selection_impact_notes(&cargo_tests::select_cargo_impact(
        base,
        head,
        &[path.to_owned()],
    ))
}

/// The units that `select_cargo_impact` gives for `path` alone, each without a test filter, and
/// the issues of that selection. No other code widens a selection.
pub fn selection_widen(
    base: &CargoImpactGraph,
    head: &CargoImpactGraph,
    path: &str,
) -> (Vec<SelectionUnit>, Vec<String>) {
    let impact = cargo_tests::select_cargo_impact(base, head, &[path.to_owned()]);
    let units = cargo_tests::target_units(&impact, &[]);
    let issues = impact
        .issues
        .into_iter()
        .filter(|text| !text.ends_with(SELECTION_EMPTY_AFTER_REMOVALS))
        .collect();
    (units, issues)
}

/// Gives every changed path an entry. With `hunk_checks`, a Rust source that exists at the head
/// and is an input of the head graph needs parsed hunks that agree with the line counts of git,
/// else its path is open. A change of the file mode alone has no line to run and gets a note.
pub fn selection_ledger_check(
    selection: &mut Selection,
    head: &CargoImpactGraph,
    changed: &[SelectionChangedPath],
    parsed: &[FileChange],
    hunk_checks: bool,
) {
    for change in changed {
        let key = selection_path_key(&change.path);
        selection.ledger.selection_ledger_item(&key);
        if !hunk_checks
            || !change.path.ends_with(".rs")
            || change.new_mode.trim_matches('0').is_empty()
            || !head.inputs.contains_key(&change.path)
        {
            continue;
        }
        let (mut hunks, mut added, mut removed) = (0, 0, 0);
        for file in parsed.iter().filter(|file| file.path == change.path) {
            hunks += file.hunks.len();
            for &gone in file.hunks.iter().flat_map(|hunk| &hunk.removed) {
                removed += usize::from(gone);
                added += usize::from(!gone);
            }
        }
        let same_blob = change.old_blob == change.new_blob;
        if (hunks == 0 && !same_blob) || (added, removed) != (change.added, change.removed) {
            selection.ledger.selection_ledger_missing(&key);
        } else if same_blob && !selection.ledger.selection_ledger_disposed(&change.path) {
            selection.ledger.selection_ledger_noted(&key);
            selection_note_no_tests(
                &mut selection.notes,
                &change.path,
                &format!("only the file mode of {} changed", change.path),
            );
        }
    }
}

/// Gives every open item what its mode gives a change without a disposition. The task and failures
/// modes write a note and select nothing. Only the affected mode widens, over `base` and `head`.
pub fn selection_ledger_close(
    selection: &mut Selection,
    mode: RunMode,
    base: &CargoImpactGraph,
    head: &CargoImpactGraph,
) {
    match mode {
        RunMode::Affected => selection_ledger_widen_open(selection, base, head),
        RunMode::Task | RunMode::Failures => selection_ledger_note_open(selection),
    }
}

/// One no-tests note per open item, which names the item.
pub(super) fn selection_ledger_note_open(selection: &mut Selection) {
    for key in selection.ledger.selection_ledger_open() {
        let (path, item) = &key;
        let named = match item {
            SelectionItem::Path => path.clone(),
            SelectionItem::Function(name) => format!("function {name} of {path}"),
            SelectionItem::ModuleLevel(line) => format!("the module-level line {path}:{line}"),
            SelectionItem::MacroLine(line) => format!("the macro line {path}:{line}"),
        };
        let shortfall = if selection
            .ledger
            .selection_ledger_item(&key)
            .units
            .is_empty()
        {
            "no selected test covers the change"
        } else {
            "the selected units do not cover the whole change"
        };
        selection_note_no_tests(
            &mut selection.notes,
            path,
            &format!("ledger: {shortfall} of {named}"),
        );
        selection.ledger.selection_ledger_noted(&key);
        selection.ledger.selection_ledger_item(&key).missing = false;
    }
}

/// Widens the path of every open item. A path that no target owns gives one scope-gap per open
/// item, and a path whose owners cargo does not test gives a no-tests note.
pub(super) fn selection_ledger_widen_open(
    selection: &mut Selection,
    base: &CargoImpactGraph,
    head: &CargoImpactGraph,
) {
    let mut open: BTreeMap<String, Vec<SelectionItemKey>> = BTreeMap::new();
    for key in selection.ledger.selection_ledger_open() {
        open.entry(key.0.clone()).or_default().push(key);
    }
    // Each widened unit by command, with the paths that widened to it.
    let mut widened: BTreeMap<String, (SelectionUnit, Vec<String>)> = BTreeMap::new();
    for (path, keys) in open {
        let (units, issues) = selection_widen(base, head, &path);
        selection_notes_add(
            &mut selection.notes,
            selection_widen_notes(base, head, &path),
        );
        if !units.is_empty() {
            for unit in units {
                for key in &keys {
                    selection.ledger.selection_ledger_unit(key, &unit.command);
                }
                widened
                    .entry(unit.command.clone())
                    .or_insert_with(|| (unit, Vec::new()))
                    .1
                    .push(path.clone());
            }
            for key in &keys {
                selection.ledger.selection_ledger_item(key).missing = false;
            }
            for text in issues {
                let mut issue = issue_from_text(&text);
                if !selection
                    .issues
                    .iter()
                    .any(|known| known.kind == issue.kind && known.detail == issue.detail)
                {
                    issue.path.get_or_insert_with(|| path.clone());
                    selection.issues.push(issue);
                }
            }
            continue;
        }
        let owners: Vec<&CargoTestTarget> = [base, head]
            .iter()
            .flat_map(|graph| selection_owners(graph, &path))
            .collect();
        let untested = |target: &&CargoTestTarget| {
            head.source_targets.contains(*target) && !head.targets.contains(*target)
        };
        if !owners.is_empty() && owners.iter().all(untested) {
            for key in &keys {
                selection.ledger.selection_ledger_noted(key);
                selection.ledger.selection_ledger_item(key).missing = false;
            }
            selection_note_no_tests(
                &mut selection.notes,
                &path,
                &format!("ledger: cargo tests no target that owns {path}"),
            );
            continue;
        }
        let reason = if owners.is_empty() {
            format!("ledger: no Cargo target owns {path}, so no test can be selected for it")
        } else {
            format!("ledger: widening selects no unit for {path}")
        };
        // One issue per open function, else one for the path.
        let mut symbols = Vec::new();
        for key in &keys {
            selection.ledger.selection_ledger_named(key);
            if let SelectionItem::Function(name) = &key.1 {
                symbols.push(Some(name.clone()));
            }
        }
        if symbols.is_empty() {
            symbols.push(None);
        }
        selection
            .issues
            .extend(symbols.into_iter().map(|symbol| Issue {
                path: Some(path.clone()),
                symbol,
                ..gap(reason.clone())
            }));
    }
    for (command, (mut unit, paths)) in widened {
        let reason = format!(
            "ledger: no narrower selection covers the change of {}",
            paths.join(", ")
        );
        match selection
            .units
            .iter_mut()
            .find(|known| known.kind == unit.kind && known.command == command)
        {
            Some(known) => known.reason = format!("{}; {reason}", known.reason),
            None => {
                unit.reason = reason;
                selection.units.push(unit);
            }
        }
    }
}

/// Runs the ledger checks and the ledger close of one diff, and returns its head graph.
pub(super) fn selection_ledger_finish(
    root: &Path,
    selection: &mut Selection,
    mode: RunMode,
    diff: SelectionDiff,
) -> CargoImpactGraph {
    selection_ledger_check(
        selection,
        &diff.head_graph,
        &diff.changed,
        &diff.parsed,
        diff.hunk_checks,
    );
    // The affected selection of a path already reaches the packages that use its macros.
    if mode != RunMode::Affected {
        let graphs = diff.base_graph.iter().chain([&diff.head_graph]);
        selection_ledger_proc_macro(&mut selection.ledger, &graphs.collect::<Vec<_>>());
    }
    if selection.ledger.selection_ledger_open().is_empty() {
        return diff.head_graph;
    }
    // Only widening reads the base graph.
    let base_graph = match diff.base_graph {
        None if mode == RunMode::Affected => {
            selection_base_graph(root, &diff.base).unwrap_or_else(|error| {
                selection.issues.push(gap(format!("ledger: {error}")));
                CargoImpactGraph::default()
            })
        }
        graph => graph.unwrap_or_default(),
    };
    selection_ledger_close(selection, mode, &base_graph, &diff.head_graph);
    diff.head_graph
}

/// The targets of `graph` that read `path` or a directory that holds it.
pub(super) fn selection_owners<'a>(
    graph: &'a CargoImpactGraph,
    path: &'a str,
) -> impl Iterator<Item = &'a CargoTestTarget> {
    graph
        .inputs
        .iter()
        .filter(move |(input, _)| *input == path || path.starts_with(&format!("{input}/")))
        .flat_map(|(_, targets)| targets)
}

/// Leaves open every item of a path that a procedural macro package reads in one of `graphs`.
/// Code that uses a macro by a derive or an attribute does not name its function, so the name
/// scan cannot find the tests of that code.
pub(super) fn selection_ledger_proc_macro(
    ledger: &mut SelectionLedger,
    graphs: &[&CargoImpactGraph],
) {
    for ((path, _), entry) in &mut ledger.0 {
        let in_macro_package = graphs.iter().any(|graph| {
            selection_owners(graph, path).any(|owner| {
                graph
                    .proc_macro_targets
                    .iter()
                    .any(|library| library.package == owner.package)
            })
        });
        entry.missing |= in_macro_package;
    }
}

/// Records for each of `paths` what its own impact selection gave it among `units`. The caller
/// passes the `binary_tests` value of the selection that gave those units.
pub(super) fn selection_ledger_impact(
    ledger: &mut SelectionLedger,
    base: &CargoImpactGraph,
    head: &CargoImpactGraph,
    paths: &[String],
    units: &[SelectionUnit],
    binary_tests: bool,
) {
    for path in paths {
        let key = selection_path_key(path);
        let impact = cargo_tests::select_cargo_impact_reaching(
            base,
            head,
            std::slice::from_ref(path),
            binary_tests,
        );
        if impact
            .issues
            .iter()
            .any(|text| !text.ends_with(SELECTION_EMPTY_AFTER_REMOVALS))
        {
            ledger.selection_ledger_named(&key);
        }
        for target in impact.required.keys() {
            let selector = cargo_tests::target_selector(target);
            for unit in units.iter().filter(|unit| {
                unit.package.as_ref() == Some(&target.package) && unit.selector == selector
            }) {
                ledger.selection_ledger_unit(&key, &unit.command);
            }
        }
    }
}

pub(super) fn gap(detail: impl Into<String>) -> Issue {
    Issue {
        kind: IssueKind::ScopeGap,
        unit_id: None,
        path: None,
        symbol: None,
        detail: Some(detail.into()),
    }
}

/// Maps a `scope-gap: ...`, `unclassified-path: ...` or `unsupported-harness: ...` text from the
/// impact selection or the declared commands.
pub fn issue_from_text(text: &str) -> Issue {
    if let Some(detail) = text.strip_prefix("unsupported-harness: ") {
        return Issue {
            kind: IssueKind::UnsupportedHarness,
            ..gap(detail)
        };
    }
    match text.strip_prefix("unclassified-path: ") {
        Some(path) => Issue {
            kind: IssueKind::UnclassifiedPath,
            unit_id: None,
            path: Some(path.to_owned()),
            symbol: None,
            detail: Some("changed path has no Cargo owner and is not documentation".into()),
        },
        None => gap(text.strip_prefix("scope-gap: ").unwrap_or(text)),
    }
}
