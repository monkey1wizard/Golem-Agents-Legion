//! Test selection for `gal test-run`. Turns a task, an affected diff or a previous failure
//! record into one selection set with a reason per unit. A unit names a package, a target
//! selector and a filter. A ledger keeps what each change of a diff got: a unit, an issue or a
//! note. A change is open when it is left with none of them, or when its units do not run enough,
//! as for a line outside every function, a use of a function name in a target root file, or a path
//! of a procedural macro package. For an open
//! change the task and failures modes write a no-tests note and select nothing more. The affected
//! mode selects every test of the targets that own its path, and reports a scope-gap when it can
//! select none. A changed line under a cfg gate that this platform leaves out gets a note and no
//! unit, and a change inside a doc comment example that rustdoc runs is an issue.

use super::cargo_test_commands::{
    self as cargo_tests, CargoImpactGraph, CargoImpactSelection, CargoTestCommand, CargoTestTarget,
    SelectionUnit, UnitKind,
};
use super::test_engine::{
    plan_scope_key, testrun_git_command, Issue, IssueKind, Note, NoteKind, RunMode,
};
use pipeline::task_spec::claims_table::{scan_claims, ClaimProof, ClaimScan};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Inputs of one selection run.
pub(crate) struct SelectionRequest<'a> {
    pub(crate) root: &'a Path,
    pub(crate) mode: RunMode,
    pub(crate) prompt: Option<&'a Path>,
    pub(crate) task: Option<&'a str>,
    pub(crate) base: Option<&'a str>,
    pub(crate) head: Option<&'a str>,
    pub(crate) previous: Option<&'a Path>,
}

/// One selection set and every problem found while building it.
#[derive(Debug, Default)]
pub(crate) struct Selection {
    pub(crate) units: Vec<SelectionUnit>,
    pub(crate) issues: Vec<Issue>,
    /// Every changed path of an affected diff. The other modes leave it empty.
    pub(crate) changed: Vec<String>,
    /// True when an affected diff is empty or the selection classified every changed path as
    /// documentation. It stays false when the diff was not classified.
    pub(crate) documentation_only: bool,
    /// Build script owner packages of each path that a declared build script input matched. It is
    /// recorded and never blocks.
    pub(crate) build_input_owners: BTreeMap<String, BTreeSet<String>>,
    /// What each changed path, changed function and module-level change got.
    pub(crate) ledger: SelectionLedger,
    /// Changed paths that need no test.
    pub(crate) notes: Vec<Note>,
    /// The base that the diff of this selection starts at, when it is known.
    pub(crate) selection_base: Option<String>,
    /// True when only a head build can decide an issue of the previous record again.
    pub(crate) build_head: bool,
    /// The diff that the ledger close checks. `run_selection` takes it.
    diff: Option<SelectionDiff>,
}

impl Selection {
    /// Adds the selection of one diff.
    fn selection_absorb(&mut self, other: Selection) {
        self.units.extend(other.units);
        self.issues.extend(other.issues);
        self.ledger.selection_ledger_merge(other.ledger);
        self.notes.extend(other.notes);
        self.diff = other.diff;
    }
}

/// The diff behind a selection, as far as the ledger close reads it.
#[derive(Debug)]
struct SelectionDiff {
    base: String,
    /// Read only when the selection needed it, so the affected ledger close may still have to
    /// read it.
    base_graph: Option<CargoImpactGraph>,
    head_graph: CargoImpactGraph,
    changed: Vec<SelectionChangedPath>,
    parsed: Vec<FileChange>,
    /// True in the modes that read changed lines.
    hunk_checks: bool,
}

/// One change item of a path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SelectionItem {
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
pub(crate) type SelectionItemKey = (String, SelectionItem);

/// What the selection gave one change item.
#[derive(Debug, Clone, Default)]
pub(crate) struct SelectionDisposition {
    /// The command of each unit, which stays the same when units are deduped and numbered.
    units: BTreeSet<String>,
    issue: bool,
    note: bool,
    /// An issue names the item itself, so the item stays closed.
    named: bool,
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
pub(crate) struct SelectionLedger(BTreeMap<SelectionItemKey, SelectionDisposition>);

impl SelectionLedger {
    fn selection_ledger_item(&mut self, key: &SelectionItemKey) -> &mut SelectionDisposition {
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

    fn selection_ledger_unit(&mut self, key: &SelectionItemKey, command: &str) {
        self.selection_ledger_record(key, |entry| {
            entry.units.insert(command.to_owned());
        });
    }

    fn selection_ledger_issue(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_record(key, |entry| entry.issue = true);
    }

    fn selection_ledger_named(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_issue(key);
        self.selection_ledger_item(key).named = true;
    }

    fn selection_ledger_missing(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_item(key).missing = true;
    }

    fn selection_ledger_noted(&mut self, key: &SelectionItemKey) {
        self.selection_ledger_record(key, |entry| entry.note = true);
    }

    /// Takes back the issue of a path that a later pass classified, so that the pass can give the
    /// path what it gets instead.
    fn selection_ledger_reopen(&mut self, key: &SelectionItemKey) {
        let entry = self.selection_ledger_item(key);
        entry.issue = false;
        entry.named = false;
        entry.missing = false;
    }

    fn selection_ledger_disposed(&self, path: &str) -> bool {
        self.0
            .get(&(path.to_owned(), SelectionItem::Path))
            .is_some_and(|entry| !entry.units.is_empty() || entry.issue || entry.note)
    }

    fn selection_ledger_merge(&mut self, other: SelectionLedger) {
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
    pub(crate) fn selection_ledger_open(&self) -> Vec<SelectionItemKey> {
        self.0
            .iter()
            .filter(|(_, entry)| entry.is_open())
            .map(|(key, _)| key.clone())
            .collect()
    }
}

fn selection_path_key(path: &str) -> SelectionItemKey {
    (path.to_owned(), SelectionItem::Path)
}

fn selection_function_key(path: &str, name: &str) -> SelectionItemKey {
    (path.to_owned(), SelectionItem::Function(name.to_owned()))
}

/// Adds a no-tests note for `path`, once per detail.
fn selection_note_no_tests(notes: &mut Vec<Note>, path: &str, detail: &str) {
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

/// The units that `select_cargo_impact` gives for `path` alone, each without a test filter, and
/// the issues of that selection. No other code widens a selection.
pub(crate) fn selection_widen(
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
pub(crate) fn selection_ledger_check(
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
pub(crate) fn selection_ledger_close(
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
fn selection_ledger_note_open(selection: &mut Selection) {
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
fn selection_ledger_widen_open(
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
fn selection_ledger_finish(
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
fn selection_owners<'a>(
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
fn selection_ledger_proc_macro(ledger: &mut SelectionLedger, graphs: &[&CargoImpactGraph]) {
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
fn selection_ledger_impact(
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

fn gap(detail: impl Into<String>) -> Issue {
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
pub(crate) fn issue_from_text(text: &str) -> Issue {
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

fn regex_once(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static selection regex"))
}

fn fn_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(&CELL, r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")
}

/// True when a component of `path` marks test code: a `tests` directory, a file named
/// `tests.rs`, or a file name that ends in `_test.rs` or `_tests.rs`.
fn selection_test_path(path: &str) -> bool {
    let (directories, name) = path.rsplit_once('/').unwrap_or(("", path));
    directories.split('/').any(|part| part == "tests")
        || name == "tests.rs"
        || name.ends_with("_test.rs")
        || name.ends_with("_tests.rs")
}

/// True when a deleted function name sits in a test file or inside a quoted string, so it names no
/// production function that lost callers.
fn deleted_name_is_test_only(path: &str, line: &str, found: Option<regex::Match<'_>>) -> bool {
    let in_test_file = selection_test_path(path);
    let in_string = found.is_some_and(|m| {
        let mut open = false;
        let mut escaped = false;
        for ch in line[..m.start()].chars() {
            match (escaped, ch) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => open = !open,
                _ => {}
            }
        }
        open
    });
    in_test_file || in_string
}

fn cfg_test_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(&CELL, r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]")
}

fn decorated_module_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(
        &CELL,
        r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+[A-Za-z_][A-Za-z0-9_]*\s*\{",
    )
}

/// Returns the line index of the inline module that the `#[cfg(test)]` at `attribute_line`
/// decorates. Only other attributes and blank lines may sit between them, so any other item
/// (including a `mod name;` declaration) yields `None`.
fn cfg_test_decorated_module_line(lines: &[&str], attribute_line: usize) -> Option<usize> {
    let attribute_end = cfg_test_regex().find(lines[attribute_line])?.end();
    let mut line = attribute_line;
    let mut text = &lines[line][attribute_end..];
    loop {
        let trimmed = text.trim_start();
        if trimmed.is_empty() {
            line += 1;
            text = *lines.get(line)?;
        } else if trimmed.starts_with("#[") || trimmed.starts_with("#!") {
            line += 1;
            text = *lines.get(line)?;
        } else {
            return decorated_module_regex().is_match(trimmed).then_some(line);
        }
    }
}

/// Returns the inclusive 1-based line ranges of inline modules attributed `#[cfg(test)]`.
fn test_module_ranges(text: &str) -> Vec<(usize, usize)> {
    let masked = mask_source(text);
    let lines: Vec<&str> = masked.lines().collect();
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if !cfg_test_regex().is_match(lines[index]) {
            index += 1;
            continue;
        }
        let Some(start) = cfg_test_decorated_module_line(&lines, index) else {
            index += 1;
            continue;
        };
        let mut depth = 0usize;
        let mut end = None;
        'scan: for (line, content) in lines.iter().enumerate().skip(start) {
            for ch in content.chars() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            end = Some(line);
                            break 'scan;
                        }
                    }
                    _ => {}
                }
            }
        }
        let end = end.unwrap_or(lines.len() - 1);
        ranges.push((index + 1, end + 1));
        index = end + 1;
    }
    ranges
}

/// Fills each change's pre-image test module ranges, macro ranges, functions and masked lines
/// from the file text at `base`.
fn attach_preimage_test_ranges(root: &Path, base: &str, changes: &mut [FileChange]) {
    for change in changes {
        let spec = format!("{base}:{}", change.path);
        if let Ok(bytes) = git_bytes(root, &["show", &spec]) {
            let text = String::from_utf8_lossy(&bytes);
            change.preimage_test_ranges = test_module_ranges(&text);
            let parsed = parse_source(&text);
            change.preimage_macros = parsed.macros;
            change.preimage_defs = parsed.defs;
            change.preimage_masked = parsed.masked;
            change.preimage_source = Some((base.to_owned(), text.into_owned()));
        }
    }
}

/// How the attributes of one function mark it as a test.
#[derive(Debug, Clone, Copy, Default)]
struct TestMarks {
    /// An attribute whose last path segment is `test`, so libtest lists the function by name.
    listed: bool,
    /// The plain `#[test]` attribute, the only form the module selection trusts.
    plain: bool,
    /// Another test attribute, such as one with a longer path, a `test_` prefix or `rstest`.
    other: bool,
}

/// The text before column `column` of line `index` back to the previous item boundary, which holds
/// every attribute of the item that starts there, on the same line or on earlier lines.
fn selection_item_prefix(masked: &[String], index: usize, column: usize) -> String {
    let mut reversed = Vec::new();
    let mut depth = 0i64;
    let mut line = index;
    let mut text = &masked[index][..column];
    'walk: loop {
        for ch in text.chars().rev() {
            match ch {
                ')' | ']' => depth += 1,
                '(' | '[' => depth -= 1,
                '{' | '}' | ';' if depth <= 0 => break 'walk,
                _ => {}
            }
            reversed.push(ch);
        }
        if line == 0 {
            break;
        }
        line -= 1;
        text = &masked[line];
        reversed.push('\n');
    }
    reversed.into_iter().rev().collect()
}

fn selection_test_marks(prefix: &str) -> TestMarks {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let attribute = regex_once(
        &CELL,
        r"#\[\s*((?:::\s*)?(?:\w+\s*::\s*)*)(\w+)\s*([\]\(=])",
    );
    let mut marks = TestMarks::default();
    for capture in attribute.captures_iter(prefix) {
        let plain = capture[1].is_empty() && &capture[2] == "test" && &capture[3] != "=";
        let listed = &capture[2] == "test" && &capture[3] != "=";
        marks.plain |= plain;
        marks.listed |= listed;
        marks.other |=
            !plain && (listed || capture[2].starts_with("test_") || &capture[2] == "rstest");
    }
    static CONDITIONAL: OnceLock<Regex> = OnceLock::new();
    let conditional = regex_once(&CONDITIONAL, r"#\[\s*cfg_attr\s*\(");
    marks.other |= conditional
        .find_iter(prefix)
        .any(|found| selection_cfg_attr_has_test(&prefix[found.end()..]));
    marks
}

/// The comma separated parts of an argument list that starts right after its opening bracket, up
/// to the matching closing bracket.
fn selection_list_parts(list: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut from = 0;
    for (at, ch) in list.char_indices() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                parts.push(&list[from..at]);
                return parts;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&list[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&list[from..]);
    parts
}

/// True when an attribute that a `cfg_attr` applies is a test attribute. `list` starts at the
/// predicate, which is never read.
fn selection_cfg_attr_has_test(list: &str) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let attribute = regex_once(&CELL, r"^\s*(?:::\s*)?(?:\w+\s*::\s*)*(\w+)\s*(\(|=)?");
    selection_list_parts(list).into_iter().skip(1).any(|part| {
        let Some(capture) = attribute.captures(part) else {
            return false;
        };
        let open = capture.get(2);
        match &capture[1] {
            "cfg_attr" => open.is_some_and(|open| selection_cfg_attr_has_test(&part[open.end()..])),
            "test" => open.is_none_or(|open| open.as_str() != "="),
            name => name == "rstest" || name.starts_with("test_"),
        }
    })
}

/// The byte offset of the `#` that opens the attribute which `before` ends with.
fn selection_attribute_open(before: &str) -> Option<usize> {
    if !before.ends_with(']') {
        return None;
    }
    let mut depth = 0usize;
    for (at, ch) in before.char_indices().rev() {
        match ch {
            ']' => depth += 1,
            '[' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return before[..at].trim_end().strip_suffix('#').map(str::len);
                }
            }
            _ => {}
        }
    }
    None
}

/// The byte offset where the item at `at` starts in masked `text`, counting the attributes,
/// visibility and qualifiers in front of it.
fn selection_item_start(text: &str, at: usize) -> usize {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let qualifier = regex_once(
        &CELL,
        r#"(?-u:\b)(?:pub(?:\s*\([^()]*\))?|async|unsafe|const|default|extern(?:\s*"[^"]*")?)$"#,
    );
    let mut start = at;
    loop {
        let before = text[..start].trim_end();
        let found = selection_attribute_open(before)
            .or_else(|| qualifier.find(before).map(|found| found.start()));
        match found {
            Some(earlier) => start = earlier,
            None => return start,
        }
    }
}

/// The byte offset of the brace that closes the function body which opens after `from` in masked
/// `text`, or `None` when `text` holds no whole body there.
fn selection_body_close(text: &str, from: usize) -> Option<usize> {
    // A semicolon or a brace inside brackets belongs to the signature.
    let mut brackets = 0i64;
    let mut braces = 0usize;
    for (offset, ch) in text[from..].char_indices() {
        match ch {
            '(' | '[' if braces == 0 => brackets += 1,
            ')' | ']' if braces == 0 => brackets -= 1,
            ';' if braces == 0 && brackets <= 0 => return None,
            '{' => braces += 1,
            '}' => {
                braces = braces.checked_sub(1)?;
                if braces == 0 && brackets <= 0 {
                    return Some(from + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// True when the macro invocation at `at` opens its line, after optional attributes and
/// visibility, and does not continue an expression such as a wrapped initializer.
fn selection_macro_opens_item(text: &str, at: usize) -> bool {
    let mut path = at;
    while let Some(before) = text[..path].strip_suffix("::") {
        path = before.trim_end_matches(is_identifier_char).len();
    }
    let line = text[..path].rfind('\n').map_or(0, |found| found + 1);
    let first = text.len() - text[line..].trim_start_matches([' ', '\t']).len();
    let start = selection_item_start(text, path);
    if start > first {
        return false;
    }
    let before = text[..start].trim_end();
    match before.strip_suffix('{') {
        Some(opening) => !opening.trim_end().ends_with('='),
        None => !before.ends_with([
            '=', '(', '[', ',', '&', '|', '+', '-', '*', '/', '.', ':', '<', '>',
        ]),
    }
}

/// The lines, 1-based, that hold nothing but comment text.
fn selection_comment_lines(text: &str) -> BTreeSet<usize> {
    let without_comments = selection_mask(text, true);
    text.lines()
        .zip(without_comments.lines())
        .enumerate()
        .filter(|(_, (raw, kept))| !raw.trim().is_empty() && kept.trim().is_empty())
        .map(|(index, _)| index + 1)
        .collect()
}

/// A `macro_rules!` body, or a macro invocation block outside every function body.
#[derive(Debug, Clone)]
pub(crate) struct MacroRange {
    name: String,
    /// Inclusive 1-based lines.
    start: usize,
    end: usize,
    /// False for a `macro_rules!` definition.
    invocation: bool,
}

fn selection_macro_ranges(masked: &[String], defs: &[FnDef]) -> Vec<MacroRange> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let opening = regex_once(
        &CELL,
        r"\b([A-Za-z_]\w*)!\s*(?:((?:r#)?[A-Za-z_]\w*)\s*)?[\(\[\{]",
    );
    let text = masked.join("\n");
    let breaks: Vec<usize> = text.match_indices('\n').map(|(at, _)| at).collect();
    let line_of = |offset: usize| breaks.partition_point(|&at| at < offset) + 1;
    let mut ranges = Vec::new();
    let mut covered = 0;
    // The end of the last invocation that sits inside an expression.
    let mut expression_end = 0;
    for capture in opening.captures_iter(&text) {
        let (Some(whole), Some(ident)) = (capture.get(0), capture.get(1)) else {
            continue;
        };
        let definition = ident.as_str() == "macro_rules";
        if whole.start() < covered || (capture.get(2).is_some() != definition) {
            continue;
        }
        let start = line_of(whole.start());
        let column = whole.start() - text[..whole.start()].rfind('\n').map_or(0, |at| at + 1);
        let in_body = defs.iter().any(|def| {
            (def.line < start && start <= def.end)
                || (def.line == start
                    && fn_regex()
                        .find(&masked[start - 1])
                        .is_some_and(|found| found.start() < column))
        });
        if in_body && !definition {
            continue;
        }
        let mut depth = 0usize;
        let mut close = text.len();
        for (offset, ch) in text[whole.end() - 1..].char_indices() {
            match ch {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        close = whole.end() - 1 + offset;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !definition {
            if whole.start() < expression_end {
                continue;
            }
            if !selection_macro_opens_item(&text, whole.start()) {
                expression_end = close;
                continue;
            }
        }
        covered = close;
        ranges.push(MacroRange {
            name: capture.get(2).unwrap_or(ident).as_str().to_owned(),
            start,
            end: line_of(close),
            invocation: !definition,
        });
    }
    ranges
}

/// The header of an `impl` that starts on line `index`, up to its body or its `;`. A `;` inside
/// brackets belongs to an array type and is dropped.
fn selection_impl_header(masked: &[String], index: usize) -> String {
    let mut header = String::new();
    let mut depth = 0i64;
    for line in &masked[index..] {
        for ch in line.chars() {
            match ch {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                '{' => return header,
                ';' if depth <= 0 => return header,
                ';' => continue,
                _ => {}
            }
            header.push(ch);
        }
        header.push(' ');
    }
    header
}

// ---------------------------------------------------------------------------------------------
// Source scanning
// ---------------------------------------------------------------------------------------------

fn is_identifier_char(value: char) -> bool {
    value.is_alphanumeric() || value == '_'
}

/// Returns `text` with comment, string and char literal contents replaced by spaces. Line breaks
/// stay and each replaced character gives one space per byte, so line numbers and byte offsets
/// match the original.
pub(crate) fn mask_source(text: &str) -> String {
    selection_mask(text, false)
}

/// Blanks comments, and blanks literal contents too unless `keep_literals` is set.
fn selection_mask(text: &str, keep_literals: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let blank = |out: &mut String, value: char| match value {
        '\n' | '\r' => out.push(value),
        _ => out.extend(std::iter::repeat_n(' ', value.len_utf8())),
    };
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        let next = chars.get(index + 1).copied();
        let (from, written) = (index, out.len());
        let comment = current == '/' && matches!(next, Some('/' | '*'));
        if current == '/' && next == Some('/') {
            while index < chars.len() && chars[index] != '\n' {
                blank(&mut out, chars[index]);
                index += 1;
            }
        } else if current == '/' && next == Some('*') {
            let mut depth = 0;
            while index < chars.len() {
                if chars[index] == '/' && chars.get(index + 1) == Some(&'*') {
                    depth += 1;
                    out.push_str("  ");
                    index += 2;
                } else if chars[index] == '*' && chars.get(index + 1) == Some(&'/') {
                    depth -= 1;
                    out.push_str("  ");
                    index += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    blank(&mut out, chars[index]);
                    index += 1;
                }
            }
        } else if current == '"' {
            out.push('"');
            index += 1;
            while index < chars.len() {
                if chars[index] == '\\' {
                    out.push(' ');
                    index += 1;
                    if index < chars.len() {
                        blank(&mut out, chars[index]);
                        index += 1;
                    }
                } else if chars[index] == '"' {
                    out.push('"');
                    index += 1;
                    break;
                } else {
                    blank(&mut out, chars[index]);
                    index += 1;
                }
            }
        } else if current == 'r'
            && (index == 0 || !is_identifier_char(chars[index - 1]) || chars[index - 1] == 'b')
            && raw_string_hashes(&chars, index).is_some()
        {
            let hashes = raw_string_hashes(&chars, index).unwrap_or(0);
            let opening = hashes + 2;
            for _ in 0..opening {
                out.push(' ');
            }
            index += opening;
            while index < chars.len() {
                let closes = chars[index] == '"'
                    && (0..hashes).all(|offset| chars.get(index + 1 + offset) == Some(&'#'));
                if closes {
                    for _ in 0..=hashes {
                        out.push(' ');
                    }
                    index += hashes + 1;
                    break;
                }
                blank(&mut out, chars[index]);
                index += 1;
            }
        } else if current == '\'' {
            if next == Some('\\') {
                // The character behind the backslash belongs to the escape, also a quote.
                let end = (index + 3..chars.len().min(index + 14)).find(|&at| chars[at] == '\'');
                match end {
                    Some(end) => {
                        for &value in &chars[index..=end] {
                            blank(&mut out, value);
                        }
                        index = end + 1;
                    }
                    None => {
                        out.push(current);
                        index += 1;
                    }
                }
            } else if chars.get(index + 2) == Some(&'\'') && next != Some('\'') {
                for &value in &chars[index..index + 3] {
                    blank(&mut out, value);
                }
                index += 3;
            } else {
                out.push(current);
                index += 1;
            }
        } else {
            out.push(current);
            index += 1;
        }
        if keep_literals && !comment {
            out.truncate(written);
            out.extend(&chars[from..index]);
        }
    }
    out
}

/// The lines of `text` as the name occurrence scan reads them: masked, except that inside an
/// attribute the literals stay. Byte offsets match the masked lines joined by line breaks.
fn selection_occurrence_text(text: &str) -> String {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let opening = regex_once(&CELL, r"#\s*(?:!\s*)?\[");
    let masked = mask_source(text);
    let kept = selection_mask(text, true);
    let mut scan = masked.clone().into_bytes();
    let mut covered = 0;
    for found in opening.find_iter(&masked) {
        if found.start() < covered {
            continue;
        }
        let mut depth = 0usize;
        // An attribute that never closes keeps its literals up to the end.
        covered = masked.len();
        for (offset, byte) in masked.bytes().enumerate().skip(found.end() - 1) {
            match byte {
                b'[' => depth += 1,
                b']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        covered = offset + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let range = found.start()..covered;
        if let Some(literal) = kept.as_bytes().get(range.clone()) {
            scan[range].copy_from_slice(literal);
        }
    }
    String::from_utf8_lossy(&scan)
        .lines()
        .collect::<Vec<_>>()
        .join("\n")
}

/// The number of `#` in a raw string opener that starts at `index`, or `None`.
fn raw_string_hashes(chars: &[char], index: usize) -> Option<usize> {
    let hashes = chars[index + 1..]
        .iter()
        .take_while(|value| **value == '#')
        .count();
    (chars.get(index + 1 + hashes) == Some(&'"')).then_some(hashes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Context {
    Plain,
    TraitMethod,
    Macro,
}

#[derive(Debug, Clone)]
struct FnDef {
    name: String,
    /// The first line of the attributes in front of the function, else `line`.
    head: usize,
    line: usize,
    end: usize,
    is_test: bool,
    marks: TestMarks,
    inline: Vec<String>,
    context: Context,
    /// The byte offset of the `fn` keyword in the masked lines joined by line breaks.
    at: usize,
    /// The header of the `impl` or `trait` block that directly holds the function.
    block: Option<String>,
    /// True only when the text shows that no code outside the module of the function and its child
    /// modules can name it.
    private: bool,
}

#[derive(Debug, Default)]
struct ParsedFile {
    defs: Vec<FnDef>,
    masked: Vec<String>,
    has_tests: bool,
    macros: Vec<MacroRange>,
    comments: BTreeSet<usize>,
}

#[derive(Debug, Clone)]
enum FrameKind {
    Block,
    Fn(usize),
    TraitLike,
    Macro,
    Module(String),
}

fn parse_source(text: &str) -> ParsedFile {
    static IMPL_FOR: OnceLock<Regex> = OnceLock::new();
    static TRAIT: OnceLock<Regex> = OnceLock::new();
    static MACRO: OnceLock<Regex> = OnceLock::new();
    static MODULE: OnceLock<Regex> = OnceLock::new();
    static IMPL: OnceLock<Regex> = OnceLock::new();
    let impl_start = regex_once(&IMPL, r"^\s*(?:unsafe\s+)?impl\b");
    let impl_for = regex_once(&IMPL_FOR, r"^\s*(?:unsafe\s+)?impl\b[^{;]*\bfor\b");
    let trait_like = regex_once(
        &TRAIT,
        r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?trait\s+\w+",
    );
    let macro_rules = regex_once(&MACRO, r"\bmacro_rules!\s*\w+");
    let module = regex_once(
        &MODULE,
        r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*(?:\{|$)",
    );
    let masked: Vec<String> = mask_source(text).lines().map(str::to_owned).collect();
    let mut defs: Vec<FnDef> = Vec::new();
    let mut stack: Vec<(FrameKind, i64)> = Vec::new();
    let mut pending: Option<(FrameKind, i64)> = None;
    let mut depth = 0i64;
    let joined = masked.join("\n");
    let mut offset = 0;
    for (index, line) in masked.iter().enumerate() {
        let line_number = index + 1;
        let line_start = offset;
        offset += line.len() + 1;
        if pending.is_none() {
            let kind = if let Some(capture) = fn_regex().captures(line) {
                let mut context = Context::Plain;
                for (frame, _) in &stack {
                    match frame {
                        FrameKind::TraitLike => context = Context::TraitMethod,
                        FrameKind::Macro => context = Context::Macro,
                        _ => {}
                    }
                }
                let column = capture.get(0).map_or(0, |found| found.start());
                let prefix = selection_item_prefix(&masked, index, column);
                let marks = selection_test_marks(&prefix);
                let at = line_start + column;
                let above = joined[selection_item_start(&joined, at)..at]
                    .matches('\n')
                    .count();
                defs.push(FnDef {
                    name: capture[1].to_owned(),
                    head: line_number - above,
                    line: line_number,
                    end: line_number,
                    is_test: marks.listed,
                    marks,
                    inline: stack
                        .iter()
                        .filter_map(|(frame, _)| match frame {
                            FrameKind::Module(name) => Some(name.clone()),
                            _ => None,
                        })
                        .collect(),
                    context,
                    at,
                    block: None,
                    private: context == Context::Plain && !selection_exposes_fn(&prefix),
                });
                Some(FrameKind::Fn(defs.len() - 1))
            } else if (impl_start.is_match(line)
                && impl_for.is_match(&selection_impl_header(&masked, index)))
                || trait_like.is_match(line)
            {
                Some(FrameKind::TraitLike)
            } else if macro_rules.is_match(line) {
                Some(FrameKind::Macro)
            } else {
                module
                    .captures(line)
                    .map(|capture| FrameKind::Module(capture[1].to_owned()))
            };
            pending = kind.map(|kind| (kind, 0));
        }
        for character in line.chars() {
            match character {
                '(' | '[' => {
                    if let Some(open) = pending.as_mut() {
                        open.1 += 1;
                    }
                }
                ')' | ']' => {
                    if let Some(open) = pending.as_mut() {
                        open.1 -= 1;
                    }
                }
                ';' => {
                    if matches!(pending, Some((_, 0))) {
                        // A function without a body ends here, so its signature lines belong to it.
                        if let Some((FrameKind::Fn(def), _)) = pending.take() {
                            defs[def].end = line_number;
                        }
                    }
                }
                '{' => {
                    depth += 1;
                    let kind = pending.take().map_or(FrameKind::Block, |open| open.0);
                    stack.push((kind, depth));
                }
                '}' => {
                    if let Some((kind, opened)) = stack.last() {
                        if *opened == depth {
                            if let FrameKind::Fn(def) = kind {
                                defs[*def].end = line_number;
                            }
                            stack.pop();
                        }
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
    }
    let has_tests = defs.iter().any(|def| def.is_test);
    let macros = selection_macro_ranges(&masked, &defs);
    selection_close_block_marks(&masked, &joined, &macros, &mut defs);
    ParsedFile {
        defs,
        masked,
        has_tests,
        macros,
        comments: selection_comment_lines(text),
    }
}

/// True when the modifiers or attributes in front of a function make it callable from outside its
/// module.
fn selection_exposes_fn(prefix: &str) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(&CELL, r"\b(?:pub|no_mangle|export_name)\b").is_match(prefix)
}

/// Clears the private mark of every function inside a macro, and of every function whose innermost
/// block is not a module, a function body, a foreign block or an inherent `impl`. A member of a
/// trait or of a trait impl carries no modifier and is still callable through the trait. It also
/// records the `impl` or `trait` block that directly holds a function.
fn selection_close_block_marks(
    masked: &[String],
    joined: &str,
    macros: &[MacroRange],
    defs: &mut [FnDef],
) {
    static SAFE: OnceLock<Regex> = OnceLock::new();
    static OPEN: OnceLock<Regex> = OnceLock::new();
    let safe = regex_once(
        &SAFE,
        r#"\bmod\s+(?:r#)?\w+\s*$|\bfn\s+\w|\bimpl\b|\bextern(?:\s*"[^"]*")?\s*$"#,
    );
    let open_to_others = regex_once(&OPEN, r"\b(?:trait|for)\b");
    static MEMBERS: OnceLock<Regex> = OnceLock::new();
    static SIGNATURE: OnceLock<Regex> = OnceLock::new();
    let members = regex_once(&MEMBERS, r"\b(?:impl|trait)\b");
    let signature = regex_once(&SIGNATURE, r"\bfn\s+\w");
    let starts: Vec<usize> = std::iter::once(0)
        .chain(joined.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mut blocks = Vec::new();
    let mut next = 0;
    for (at, byte) in joined.bytes().enumerate() {
        if defs.get(next).map(|def| def.at) == Some(at) {
            if let Some(&open) = blocks.last() {
                let line = starts.partition_point(|&start| start <= open) - 1;
                let header = selection_item_prefix(masked, line, open - starts[line]);
                defs[next].private &= safe.is_match(&header) && !open_to_others.is_match(&header);
                // A header with a signature opens a body, also when it names `impl Trait`.
                if members.is_match(&header) && !signature.is_match(&header) {
                    defs[next].block =
                        Some(header.split_whitespace().collect::<Vec<_>>().join(" "));
                }
            }
            let line = defs[next].line;
            defs[next].private &= !macros
                .iter()
                .any(|range| (range.start..=range.end).contains(&line));
            next += 1;
        }
        match byte {
            b'{' => blocks.push(at),
            b'}' => {
                blocks.pop();
            }
            _ => {}
        }
    }
}

/// True when a trait or a trait impl directly holds the function. Code reaches such a member
/// through the trait, also without writing its name.
fn selection_trait_block(def: &FnDef) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let through_trait = regex_once(&CELL, r"\b(?:trait|for)\b");
    def.block
        .as_deref()
        .is_some_and(|header| through_trait.is_match(header))
}

/// True when `defs` still holds the function in the same inline module and block.
fn selection_def_remains(defs: &[FnDef], gone: &FnDef) -> bool {
    defs.iter()
        .any(|def| def.name == gone.name && def.inline == gone.inline && def.block == gone.block)
}

/// Records for each function name whether every touched definition of that name is private.
fn selection_note_privacy<'a>(
    seen: &mut BTreeMap<String, bool>,
    defs: impl IntoIterator<Item = &'a FnDef>,
) {
    for def in defs {
        *seen.entry(def.name.clone()).or_insert(true) &= def.private;
    }
}

/// Every function that encloses `line`, its attribute lines included.
fn selection_enclosing(defs: &[FnDef], line: usize) -> Vec<&FnDef> {
    defs.iter()
        .filter(|def| def.head <= line && line <= def.end)
        .collect()
}

fn full_test_name(module_path: &str, def: &FnDef) -> String {
    module_path
        .split("::")
        .map(str::to_owned)
        .chain(def.inline.iter().cloned())
        .chain(std::iter::once(def.name.clone()))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("::")
}

/// Module path of every source file reachable from one target root, following `mod x;`
/// declarations and `#[path]` attributes the way that target resolves them. `owns_directory` is
/// true when `root_relative` is a crate root, which resolves children from its own directory.
fn module_map(root: &Path, root_relative: &str, owns_directory: bool) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    walk_modules(root, root_relative, owns_directory, "", &mut map);
    map
}

fn walk_modules(
    root: &Path,
    relative: &str,
    owns_directory: bool,
    module: &str,
    map: &mut BTreeMap<String, String>,
) {
    if map.contains_key(relative) {
        return;
    }
    map.insert(relative.to_owned(), module.to_owned());
    let Ok(text) = std::fs::read_to_string(root.join(relative)) else {
        return;
    };
    static CELL: OnceLock<Regex> = OnceLock::new();
    let declaration = regex_once(
        &CELL,
        r#"(?s)(?:#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]\s*)?(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;"#,
    );
    for capture in declaration.captures_iter(&text) {
        let attribute = capture.get(1).map(|path| path.as_str());
        let name = &capture[2];
        let Some(child) =
            cargo_tests::submodule_candidates(root, relative, owns_directory, name, attribute)
                .into_iter()
                .next()
        else {
            continue;
        };
        let child_module = if module.is_empty() {
            name.to_owned()
        } else {
            format!("{module}::{name}")
        };
        walk_modules(root, &child, attribute.is_some(), &child_module, map);
    }
}

fn normalize_relative(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::CurDir => {}
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    parts.join("/")
}

// ---------------------------------------------------------------------------------------------
// Diff parsing
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Hunk {
    pub(crate) old_start: usize,
    pub(crate) new_start: usize,
    pub(crate) new_count: usize,
    pub(crate) changed: Vec<String>,
    /// Parallel to `changed`: true for a line the diff deletes.
    pub(crate) removed: Vec<bool>,
}

#[derive(Debug, Clone)]
pub(crate) struct FileChange {
    pub(crate) path: String,
    pub(crate) hunks: Vec<Hunk>,
    /// Inclusive 1-based line ranges of `#[cfg(test)]` modules in the pre-image. Empty until a
    /// caller fills it from the base revision.
    pub(crate) preimage_test_ranges: Vec<(usize, usize)>,
    /// Macro ranges of the pre-image, filled the same way.
    pub(crate) preimage_macros: Vec<MacroRange>,
    /// Functions of the pre-image, filled the same way.
    preimage_defs: Vec<FnDef>,
    /// Masked lines of the pre-image, filled the same way.
    preimage_masked: Vec<String>,
    /// The base revision and the text of the pre-image, filled the same way. `None` for a file
    /// that the base does not hold.
    preimage_source: Option<(String, String)>,
}

/// Parses `git diff -U0` text. Deleted files carry no post-image and are skipped. A path that
/// git quotes is not parsed. A line that starts with a backslash is a remark of git and counts as
/// no line of the file.
pub(crate) fn parse_diff(text: &str) -> Vec<FileChange> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let header = regex_once(&CELL, r"^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,(\d+))? @@");
    let mut files = Vec::new();
    let mut current: Option<FileChange> = None;
    let mut in_hunk = false;
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            files.extend(current.take());
            in_hunk = false;
            continue;
        }
        if !in_hunk {
            if let Some(path) = line.strip_prefix("+++ b/") {
                current = Some(FileChange {
                    // git adds a tab after a path that holds a space.
                    path: path.strip_suffix('\t').unwrap_or(path).to_owned(),
                    hunks: Vec::new(),
                    preimage_test_ranges: Vec::new(),
                    preimage_macros: Vec::new(),
                    preimage_defs: Vec::new(),
                    preimage_masked: Vec::new(),
                    preimage_source: None,
                });
                continue;
            }
        }
        if let Some(capture) = header.captures(line) {
            in_hunk = true;
            if let Some(file) = current.as_mut() {
                file.hunks.push(Hunk {
                    old_start: capture[1].parse().unwrap_or(1),
                    new_start: capture[2].parse().unwrap_or(1),
                    new_count: capture
                        .get(3)
                        .map_or(1, |count| count.as_str().parse().unwrap_or(1)),
                    changed: Vec::new(),
                    removed: Vec::new(),
                });
            }
            continue;
        }
        if in_hunk && (line.starts_with('+') || line.starts_with('-')) {
            if let Some(hunk) = current.as_mut().and_then(|file| file.hunks.last_mut()) {
                hunk.changed.push(line[1..].to_owned());
                hunk.removed.push(line.starts_with('-'));
            }
        }
    }
    files.extend(current);
    files
}

// ---------------------------------------------------------------------------------------------
// Platform cfg
// ---------------------------------------------------------------------------------------------

/// What the cfg attributes around one place mean for this host. With both sets empty the code is
/// enabled, as far as this module decides it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SelectionCfgState {
    /// Attributes that are proven to leave the code out on this platform.
    disabled: BTreeSet<String>,
    /// Attributes that cannot be proven on this platform.
    unknown: BTreeSet<String>,
    /// A gate that only a test build passes, so rustdoc collects no example below it.
    test_only: bool,
}

impl SelectionCfgState {
    /// Adds the gates of an enclosing place.
    fn selection_cfg_join(&mut self, other: &SelectionCfgState) {
        self.disabled.extend(other.disabled.iter().cloned());
        self.unknown.extend(other.unknown.iter().cloned());
        self.test_only |= other.test_only;
    }

    /// Orders the ways to reach one file, the most enabled one first.
    fn selection_cfg_rank(&self) -> (bool, bool, bool) {
        (
            !self.disabled.is_empty(),
            !self.unknown.is_empty(),
            self.test_only,
        )
    }
}

/// One cfg attribute that applies to a construct.
#[derive(Debug, Clone)]
struct SelectionCfgGate {
    /// The byte range of the construct, from the end of the code in front of it.
    start: usize,
    end: usize,
    state: SelectionCfgState,
    /// A pattern that finds the construct again in another version of the file. It is empty for
    /// an inner attribute of the whole file.
    key: String,
}

/// The cfg gates of one version of a file.
#[derive(Debug, Default)]
struct SelectionCfgFile {
    /// The text without comments.
    kept: String,
    /// The text without comments and literal contents, with the byte offsets of `kept`.
    masked: String,
    /// The byte offset of the start of each line.
    lines: Vec<usize>,
    gates: Vec<SelectionCfgGate>,
}

/// The byte offset of the bracket that closes the one at `open` in masked `text`.
fn selection_bracket_close(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, byte) in text.as_bytes().iter().enumerate().skip(open) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// True when a cfg expression names the atom `test`.
fn selection_cfg_names_test(expression: &str) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let atom = regex_once(&CELL, r"\btest\b");
    let masked = mask_source(expression);
    let found = atom
        .find_iter(&masked)
        .any(|found| !masked[found.end()..].trim_start().starts_with('='));
    found
}

/// True when only a test build passes the expression: `test` itself, or an `all` that holds it.
fn selection_cfg_needs_test(expression: &str) -> bool {
    let expression = expression.trim();
    expression == "test"
        || expression.strip_prefix("all(").is_some_and(|rest| {
            selection_list_parts(rest)
                .into_iter()
                .any(selection_cfg_needs_test)
        })
}

/// What `cfg(expression)` means when every one of `predicates`, from `cfg_attr` attributes around
/// it, holds. An expression that names `test` is not evaluated.
fn selection_cfg_verdict(predicates: &[String], expression: &str) -> SelectionCfgState {
    let mut state = SelectionCfgState {
        test_only: predicates.is_empty() && selection_cfg_needs_test(expression),
        ..SelectionCfgState::default()
    };
    if predicates
        .iter()
        .map(String::as_str)
        .chain([expression])
        .any(selection_cfg_names_test)
    {
        return state;
    }
    // An escape can spell a value that the plain comparison reads differently.
    let value = |text: &str| {
        (!text.contains('\\'))
            .then(|| super::test_engine_precheck::cfg_expression_holds_on_host(text))
            .flatten()
    };
    let applies: Vec<Option<bool>> = predicates.iter().map(|text| value(text)).collect();
    let holds = value(expression);
    if holds == Some(true) || applies.contains(&Some(false)) {
        return state;
    }
    let collapse = |text: &str| {
        let words: Vec<&str> = text.split_whitespace().collect();
        words.join(" ")
    };
    let mut text = format!("cfg({})", collapse(expression));
    for predicate in predicates.iter().rev() {
        text = format!("cfg_attr({}, {text})", collapse(predicate));
    }
    if holds == Some(false) && applies.iter().all(|value| *value == Some(true)) {
        state.disabled.insert(text);
    } else {
        state.unknown.insert(text);
    }
    state
}

/// The verdicts of the cfg gates that one attribute gives. `masked` and `kept` are the same bytes
/// of the content between its brackets.
fn selection_cfg_content(
    masked: &str,
    kept: &str,
    predicates: &[String],
    found: &mut Vec<SelectionCfgState>,
) {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let head = regex_once(&CELL, r"^\s*(cfg|cfg_attr)\s*\(");
    let Some(capture) = head.captures(masked) else {
        return;
    };
    let (Some(whole), Some(name)) = (capture.get(0), capture.get(1)) else {
        return;
    };
    let open = whole.end() - 1;
    let Some(close) = selection_bracket_close(masked, open) else {
        return;
    };
    if name.as_str() == "cfg" {
        found.push(selection_cfg_verdict(predicates, &kept[open + 1..close]));
        return;
    }
    let mut from = open + 1;
    let mut applied = predicates.to_vec();
    for (index, part) in selection_list_parts(&masked[from..=close])
        .into_iter()
        .enumerate()
    {
        let range = from..from + part.len();
        from = range.end + 1;
        if index == 0 {
            applied.push(kept[range].to_owned());
        } else {
            selection_cfg_content(part, &kept[range], &applied, found);
        }
    }
}

/// The byte offset where the construct that starts at `from` in masked `text` ends. Where the text
/// does not show the whole construct, the answer is the shorter one.
fn selection_construct_end(text: &str, from: usize) -> usize {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    static STATEMENT: OnceLock<Regex> = OnceLock::new();
    let block = regex_once(
        &BLOCK,
        r#"^(?:(?:pub(?:\s*\([^()]*\))?|const|async|unsafe|default|auto|extern(?:\s*"[^"]*")?)\s*\b)*(?:(?:fn|mod|trait|struct|enum|union)\s+(?:r#)?\w|impl\b\s*[<\s!(\[&]|macro_rules\s*!)|^(?:unsafe\s+)?extern(?:\s*"[^"]*")?\s*\{"#,
    );
    let statement = regex_once(
        &STATEMENT,
        r"^(?:pub(?:\s*\([^()]*\))?\s*)?(?:(?:const|type)\s+(?:r#)?\w|static\s+(?:mut\s+)?(?:r#)?\w|use\b|let\b|extern\s+crate\b)",
    );
    let rest = &text[from..];
    let is_block = block.is_match(rest);
    let is_statement = !is_block && statement.is_match(rest);
    let mut depth = 0usize;
    // The angle brackets in front of the value of a statement, which close a generic parameter.
    let mut angles = 0usize;
    let mut valued = false;
    let mut previous = ' ';
    for (offset, ch) in rest.char_indices() {
        let at = from + offset;
        let before = std::mem::replace(&mut previous, ch);
        match ch {
            '{' if is_block && depth == 0 => {
                return selection_bracket_close(text, at).map_or(from, |close| close + 1);
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                if depth == 0 {
                    return at;
                }
                depth -= 1;
                if depth == 0 && ch == '}' && !is_block && !is_statement {
                    let after = text[at + 1..].trim_start();
                    if after.starts_with([',', ';']) {
                        return text.len() - after.len() + 1;
                    }
                    if !after.starts_with("=>") {
                        return at + 1;
                    }
                }
            }
            ';' if depth == 0 => return at + 1,
            ',' if depth == 0 && !is_block && !is_statement => return at + 1,
            ',' if depth == 0 && is_statement && !valued && angles == 0 => return at,
            '=' if depth == 0 && angles == 0 && is_statement => valued = true,
            '<' if depth == 0 && !valued && !is_block => angles += 1,
            // In front of a value, an unmatched one closes the generic list around the construct.
            '>' if depth == 0 && !valued && !is_block && !matches!(before, '-' | '=') => {
                if angles == 0 {
                    return at;
                }
                angles -= 1;
            }
            _ => {}
        }
    }
    text.len()
}

/// A pattern that finds the construct with the text `construct` again: its kind and name for a
/// named item, the header for an `impl`, and else its whole text.
fn selection_construct_key(construct: &str) -> String {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let named = regex_once(
        &CELL,
        r#"^(?:(?:pub(?:\s*\([^()]*\))?|const|async|unsafe|default|auto|extern(?:\s*"[^"]*")?)\s*\b)*(fn|mod|struct|enum|trait|union|type|const|static)\s+(?:mut\s+)?((?:r#)?\w+)"#,
    );
    if let Some(capture) = named.captures(construct) {
        return format!(r"\b{}\s+(?:mut\s+)?{}\b", &capture[1], &capture[2]);
    }
    let header = if construct.starts_with("impl") || construct.starts_with("unsafe impl") {
        construct.split('{').next().unwrap_or(construct)
    } else {
        construct
    };
    let words: Vec<String> = header.split_whitespace().map(regex::escape).collect();
    words.join(r"\s+")
}

fn selection_cfg_file(text: &str) -> SelectionCfgFile {
    static ATTRIBUTE: OnceLock<Regex> = OnceLock::new();
    static MACRO: OnceLock<Regex> = OnceLock::new();
    let attribute = regex_once(&ATTRIBUTE, r"#\s*(!\s*)?\[");
    let invocation = regex_once(
        &MACRO,
        r"\bmacro_rules!\s*(?:r#)?\w+\s*[(\[{]|\b[A-Za-z_]\w*!\s*[(\[{]",
    );
    let masked = mask_source(text);
    let kept = selection_mask(text, true);
    let lines = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mut gates = Vec::new();
    if masked.contains("cfg") {
        // A macro gives its tokens any meaning, so an attribute among them decides nothing.
        let macros: Vec<(usize, usize)> = invocation
            .find_iter(&masked)
            .filter_map(|found| {
                let open = found.end() - 1;
                Some((open, selection_bracket_close(&masked, open)?))
            })
            .collect();
        for capture in attribute.captures_iter(&masked) {
            let Some(whole) = capture.get(0) else {
                continue;
            };
            let (at, open) = (whole.start(), whole.end() - 1);
            let Some(close) = selection_bracket_close(&masked, open) else {
                continue;
            };
            if macros.iter().any(|&(first, last)| first < at && at < last) {
                continue;
            }
            let mut found = Vec::new();
            selection_cfg_content(
                &masked[open + 1..close],
                &kept[open + 1..close],
                &[],
                &mut found,
            );
            found.retain(|state| *state != SelectionCfgState::default());
            if found.is_empty() {
                continue;
            }
            let inner = capture.get(1).is_some();
            // The brace of the block that holds an inner attribute.
            let holder = inner
                .then(|| {
                    let mut open = Vec::new();
                    for (offset, byte) in masked.as_bytes()[..at].iter().enumerate() {
                        match byte {
                            b'{' => open.push(offset),
                            b'}' => {
                                open.pop();
                            }
                            _ => {}
                        }
                    }
                    open.pop()
                })
                .flatten();
            let place = match (inner, holder) {
                (true, None) => Some((0, masked.len(), None)),
                (true, Some(brace)) => {
                    let header = masked[..brace]
                        .rfind(['{', '}', ';'])
                        .map_or(0, |found| found + 1);
                    let item = brace - masked[header..brace].trim_start().len();
                    selection_bracket_close(&masked, brace)
                        .map(|close| (header, close + 1, Some(item)))
                }
                (false, _) => {
                    let first = selection_item_start(&masked, at);
                    let mut item = close + 1;
                    loop {
                        item = masked.len() - masked[item..].trim_start().len();
                        let next = attribute
                            .find_at(&masked, item)
                            .filter(|next| next.start() == item)
                            .and_then(|next| selection_bracket_close(&masked, next.end() - 1));
                        match next {
                            Some(next) => item = next + 1,
                            None => break,
                        }
                    }
                    let start = masked[..first].trim_end().len();
                    Some((start, selection_construct_end(&masked, item), Some(item)))
                }
            };
            let Some((start, end, item)) = place else {
                continue;
            };
            let key = item.map_or_else(String::new, |item| {
                selection_construct_key(kept[item.min(end)..end].trim())
            });
            gates.extend(found.into_iter().map(|state| SelectionCfgGate {
                start,
                end,
                state,
                key: key.clone(),
            }));
        }
    }
    SelectionCfgFile {
        kept,
        masked,
        lines,
        gates,
    }
}

impl SelectionCfgFile {
    /// True when the gate holds all code of the 1-based line `number`.
    fn selection_cfg_holds_line(&self, gate: &SelectionCfgGate, number: usize) -> bool {
        let Some(&start) = number
            .checked_sub(1)
            .and_then(|index| self.lines.get(index))
        else {
            return false;
        };
        let end = self
            .lines
            .get(number)
            .map_or(self.masked.len(), |next| next - 1);
        let line = self.masked.get(start..end).unwrap_or_default();
        if line.trim().is_empty() {
            return gate.start <= start && start < gate.end;
        }
        let first = start + line.len() - line.trim_start().len();
        let last = start + line.trim_end().len();
        gate.start <= first && last <= gate.end
    }

    /// The gates around the byte at `at`.
    fn selection_cfg_at(&self, at: usize) -> SelectionCfgState {
        let mut state = SelectionCfgState::default();
        for gate in self
            .gates
            .iter()
            .filter(|gate| gate.start <= at && at < gate.end)
        {
            state.selection_cfg_join(&gate.state);
        }
        state
    }

    /// The disabled gates that turn code on or off against `other`, the other version of the
    /// file, so a change there follows the normal rules. Such a gate holds a line that the change
    /// left alone and that no disabled gate holds in `other`, or its construct stands outside
    /// disabled gates more or less often there. `own` and `their` are the changed lines of this
    /// version and of the other one.
    fn selection_cfg_changed(
        &self,
        other: &SelectionCfgFile,
        own: &[(usize, usize)],
        their: &[(usize, usize)],
    ) -> Vec<usize> {
        let turns_kept_code = |gate: &SelectionCfgGate| {
            (1..=self.lines.len())
                .filter(|&line| self.selection_cfg_holds_line(gate, line))
                .filter_map(|line| selection_cfg_kept_line(line, own, their))
                .any(|line| {
                    other.selection_cfg_has_code(line)
                        && !other.gates.iter().any(|held| {
                            !held.state.disabled.is_empty()
                                && other.selection_cfg_holds_line(held, line)
                        })
                })
        };
        self.gates
            .iter()
            .enumerate()
            .filter(|(_, gate)| !gate.state.disabled.is_empty())
            .filter(|(_, gate)| {
                let count = self.selection_cfg_active(&gate.key);
                count.is_none()
                    || count != other.selection_cfg_active(&gate.key)
                    || turns_kept_code(gate)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// True when the 1-based line holds more than comments, literal contents and blanks.
    fn selection_cfg_has_code(&self, number: usize) -> bool {
        number
            .checked_sub(1)
            .and_then(|index| self.masked.lines().nth(index))
            .is_some_and(|line| !line.trim().is_empty())
    }

    fn selection_cfg_drop(&mut self, gates: &[usize]) {
        for &index in gates {
            self.gates[index].state.disabled.clear();
        }
    }

    /// How often the construct of `key` stands outside every disabled gate.
    fn selection_cfg_active(&self, key: &str) -> Option<usize> {
        let mut disabled = self
            .gates
            .iter()
            .filter(|gate| !gate.state.disabled.is_empty());
        if key.is_empty() {
            return Some(usize::from(!disabled.any(|gate| gate.key.is_empty())));
        }
        let ranges: Vec<(usize, usize)> = disabled.map(|gate| (gate.start, gate.end)).collect();
        let pattern = Regex::new(key).ok()?;
        let count = pattern
            .find_iter(&self.kept)
            .filter(|found| {
                !ranges
                    .iter()
                    .any(|&(start, end)| (start..end).contains(&found.start()))
            })
            .count();
        Some(count)
    }
}

/// The files of one target at one revision, each with the gates on the way to it from the target
/// root through `mod` declarations and literal includes. `read` gives the text of a file.
fn selection_cfg_walk(
    target_root: &str,
    read: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, SelectionCfgState> {
    static MODULE: OnceLock<Regex> = OnceLock::new();
    static REDIRECT: OnceLock<Regex> = OnceLock::new();
    let module = regex_once(&MODULE, r"\bmod\s+((?:r#)?[A-Za-z_]\w*)\s*;");
    let redirect = regex_once(&REDIRECT, r#"#\s*\[\s*path\s*=\s*"([^"]+)""#);
    let mut reached = BTreeMap::from([(target_root.to_owned(), SelectionCfgState::default())]);
    let mut pending = vec![target_root.to_owned()];
    let mut parsed: BTreeMap<String, Vec<(String, SelectionCfgState)>> = BTreeMap::new();
    while let Some(file) = pending.pop() {
        if !parsed.contains_key(&file) {
            let Some(text) = read(&file) else {
                continue;
            };
            let cfg = selection_cfg_file(&text);
            let source = Path::new(&file);
            let directory = source.parent().unwrap_or_else(|| Path::new(""));
            let stem = source.file_stem().and_then(|stem| stem.to_str());
            let own = file == target_root || matches!(stem, Some("lib" | "main" | "mod"));
            let mut children = Vec::new();
            for capture in module.captures_iter(&cfg.masked) {
                let (Some(whole), Some(name)) = (capture.get(0), capture.get(1)) else {
                    continue;
                };
                let name = name.as_str().trim_start_matches("r#");
                let item = selection_item_start(&cfg.masked, whole.start());
                let named = redirect
                    .captures(&cfg.kept[item..whole.start()])
                    .map(|found| normalize_relative(&directory.join(&found[1])));
                let child = named.unwrap_or_else(|| {
                    let holder = match stem {
                        Some(stem) if !own => directory.join(stem),
                        _ => directory.to_path_buf(),
                    };
                    let direct = normalize_relative(&holder.join(format!("{name}.rs")));
                    if read(&direct).is_some() {
                        direct
                    } else {
                        normalize_relative(&holder.join(name).join("mod.rs"))
                    }
                });
                let before = &cfg.masked[..whole.start()];
                let depth = before.matches(['{', '(', '[']).count()
                    != before.matches(['}', ')', ']']).count();
                // Where a declaration inside a block resolves is not followed, so it gates
                // nothing.
                let state = if depth {
                    SelectionCfgState::default()
                } else {
                    cfg.selection_cfg_at(whole.start())
                };
                children.push((child, state));
            }
            let included: Vec<(String, SelectionCfgState)> =
                selection_include_sites(&file, &cfg.kept)
                    .map(|(at, child)| (child, cfg.selection_cfg_at(at)))
                    .collect();
            children.extend(included);
            parsed.insert(file.clone(), children);
        }
        let from = reached.get(&file).cloned().unwrap_or_default();
        for (child, local) in parsed.get(&file).into_iter().flatten() {
            let mut state = local.clone();
            state.selection_cfg_join(&from);
            let better = reached.get(child).is_none_or(|known: &SelectionCfgState| {
                state.selection_cfg_rank() < known.selection_cfg_rank()
            });
            if better {
                reached.insert(child.clone(), state);
                pending.push(child.clone());
            }
        }
    }
    reached
}

/// The module trees of the targets, read once for the checkout and once for each base revision.
struct SelectionCfgTrees<'a> {
    root: &'a Path,
    graph: &'a CargoImpactGraph,
    walked: BTreeMap<(Option<String>, CargoTestTarget), BTreeMap<String, SelectionCfgState>>,
}

impl SelectionCfgTrees<'_> {
    /// The tree of `target` in the checkout, or at `revision`.
    fn selection_cfg_tree(
        &mut self,
        revision: Option<&str>,
        target: &CargoTestTarget,
    ) -> &BTreeMap<String, SelectionCfgState> {
        let (root, graph) = (self.root, self.graph);
        let key = (revision.map(str::to_owned), target.clone());
        self.walked.entry(key).or_insert_with(|| {
            let read = |file: &str| match revision {
                None => std::fs::read_to_string(root.join(file)).ok(),
                Some(revision) => git_bytes(root, &["show", &format!("{revision}:{file}")])
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            };
            graph
                .target_roots
                .get(target)
                .map(|target_root| selection_cfg_walk(target_root, &read))
                .unwrap_or_default()
        })
    }

    /// The gates on the way to `file`, the most enabled way of its targets. A target whose tree
    /// does not show the file counts as an enabled way in the checkout, and as no way at a
    /// revision.
    fn selection_cfg_file_state(
        &mut self,
        revision: Option<&str>,
        file: &str,
    ) -> Option<SelectionCfgState> {
        let graph = self.graph;
        let mut best: Option<SelectionCfgState> = None;
        for target in graph.inputs.get(file).into_iter().flatten() {
            let found = self.selection_cfg_tree(revision, target).get(file).cloned();
            let found = match (found, revision) {
                (Some(found), _) => found,
                (None, None) => SelectionCfgState::default(),
                (None, Some(_)) => continue,
            };
            if best
                .as_ref()
                .is_none_or(|best| found.selection_cfg_rank() < best.selection_cfg_rank())
            {
                best = Some(found);
            }
        }
        best
    }
}

/// The changed lines of the head and of the base, each as the first line and the count of one
/// hunk. A hunk without lines on a side names the line in front of it.
type SelectionCfgSpans = Vec<(usize, usize)>;

fn selection_cfg_spans(hunks: &[Hunk]) -> (SelectionCfgSpans, SelectionCfgSpans) {
    hunks
        .iter()
        .map(|hunk| {
            let removed = hunk.removed.iter().filter(|removed| **removed).count();
            ((hunk.new_start, hunk.new_count), (hunk.old_start, removed))
        })
        .unzip()
}

/// The line of the other version that holds line `number` of this one, or `None` when the change
/// touches the line.
fn selection_cfg_kept_line(
    number: usize,
    own: &[(usize, usize)],
    their: &[(usize, usize)],
) -> Option<usize> {
    let mut line = number;
    for (&(start, count), &(_, other)) in own.iter().zip(their) {
        if (start..start + count).contains(&number) {
            return None;
        }
        if start + count.max(1) <= number {
            line = (line + other).saturating_sub(count);
        }
    }
    Some(line)
}

/// The cfg gates of one changed file, before and after the change.
struct SelectionCfgChange {
    head: SelectionCfgFile,
    base: Option<SelectionCfgFile>,
    /// The gates on the way to the file, without the disabled ones that the change brought.
    file: SelectionCfgState,
}

impl SelectionCfgChange {
    fn selection_cfg_change(
        trees: &mut SelectionCfgTrees,
        change: &FileChange,
        head: &str,
    ) -> SelectionCfgChange {
        let mut file = trees
            .selection_cfg_file_state(None, &change.path)
            .unwrap_or_default();
        if !file.disabled.is_empty() {
            // A file that the base reached on an enabled way is newly left out.
            let enabled_before = change.preimage_source.as_ref().is_some_and(|(base, _)| {
                trees
                    .selection_cfg_file_state(Some(base), &change.path)
                    .is_some_and(|state| state.disabled.is_empty())
            });
            if enabled_before {
                file.disabled.clear();
            }
        }
        let mut head = selection_cfg_file(head);
        let mut base = change
            .preimage_source
            .as_ref()
            .map(|(_, text)| selection_cfg_file(text));
        // A file that the change added has no earlier code to turn off or on.
        if let Some(base) = &mut base {
            // Both lists are complete before either side loses a gate.
            let (added, removed) = selection_cfg_spans(&change.hunks);
            let head_changed = head.selection_cfg_changed(base, &added, &removed);
            let base_changed = base.selection_cfg_changed(&head, &removed, &added);
            head.selection_cfg_drop(&head_changed);
            base.selection_cfg_drop(&base_changed);
        }
        SelectionCfgChange { head, base, file }
    }

    /// The gates of line `number` of the pre-image when `removed`, else of the head.
    fn selection_cfg_line(&self, removed: bool, number: usize) -> SelectionCfgState {
        let mut state = self.file.clone();
        let side = match (removed, &self.base) {
            (false, _) => &self.head,
            (true, Some(base)) => base,
            (true, None) => return state,
        };
        for gate in &side.gates {
            if side.selection_cfg_holds_line(gate, number) {
                state.selection_cfg_join(&gate.state);
            }
        }
        state
    }
}

// ---------------------------------------------------------------------------------------------
// Doc comment examples
// ---------------------------------------------------------------------------------------------

/// A part of a doc comment: one comment, or the string of one `doc` attribute.
struct SelectionDocPart {
    start: usize,
    end: usize,
    /// True for the docs of the enclosing item.
    inner: bool,
    /// Each Markdown line with the first and last file line that it comes from.
    lines: Vec<(usize, usize, String)>,
}

/// The lines of a plain string literal as Markdown reads them, each with its file lines.
fn selection_doc_literal(literal: &str, raw: bool, first: usize) -> Vec<(usize, usize, String)> {
    let mut lines = Vec::new();
    let (mut text, mut from, mut line) = (String::new(), first, first);
    let mut chars = literal.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if !raw => match chars.next() {
                Some('n') => {
                    lines.push((from, line, std::mem::take(&mut text)));
                    from = line;
                }
                // A backslash at the end of a line joins it with the next one.
                Some('\n' | '\r') => {
                    while let Some(space) = chars.next_if(|next| next.is_whitespace()) {
                        line += usize::from(space == '\n');
                    }
                    line += 1;
                }
                Some('t') => text.push('\t'),
                Some(other) => text.push(other),
                None => {}
            },
            '\n' => {
                lines.push((from, line, std::mem::take(&mut text)));
                line += 1;
                from = line;
            }
            _ => text.push(ch),
        }
    }
    lines.push((from, line, text));
    lines
}

/// Every doc comment and `doc` string of `text`, in text order.
fn selection_doc_parts(text: &str, cfg: &SelectionCfgFile) -> Vec<SelectionDocPart> {
    static ATTRIBUTE: OnceLock<Regex> = OnceLock::new();
    static DOC: OnceLock<Regex> = OnceLock::new();
    let attribute = regex_once(&ATTRIBUTE, r"#\s*(!\s*)?\[");
    let doc = regex_once(&DOC, r"(?-u:\b)doc\s*=");
    let line_of = |at: usize| cfg.lines.partition_point(|&start| start <= at);
    let bytes = text.as_bytes();
    let blank = cfg.kept.as_bytes();
    let mut parts = Vec::new();
    let mut at = 0;
    while at + 1 < bytes.len() {
        let comment = bytes[at] == b'/' && blank[at] == b' ';
        if comment && bytes[at + 1] == b'/' {
            let end = text[at..].find('\n').map_or(text.len(), |found| at + found);
            let body = &text[at..end];
            let inner = body.starts_with("//!");
            if inner || (body.starts_with("///") && !body.starts_with("////")) {
                let number = line_of(at);
                parts.push(SelectionDocPart {
                    start: at,
                    end,
                    inner,
                    lines: vec![(number, number, body[3..].trim_end().to_owned())],
                });
            }
            at = end;
        } else if comment && bytes[at + 1] == b'*' {
            let mut depth = 0usize;
            let mut end = at;
            while end + 1 < bytes.len() {
                match &bytes[end..end + 2] {
                    b"/*" => depth += 1,
                    b"*/" => depth = depth.saturating_sub(1),
                    _ => {
                        end += 1;
                        continue;
                    }
                }
                end += 2;
                if depth == 0 {
                    break;
                }
            }
            let end = if depth == 0 { end } else { text.len() };
            let body = text.get(at..end).unwrap_or_default();
            let inner = body.starts_with("/*!");
            if inner || (body.starts_with("/**") && !body.starts_with("/***") && body.len() > 4) {
                let content = body[3..].strip_suffix("*/").unwrap_or(&body[3..]);
                let first = line_of(at);
                let lines = content
                    .split('\n')
                    .enumerate()
                    .map(|(index, line)| {
                        let trimmed = line.trim_start();
                        let line = match trimmed.strip_prefix('*') {
                            Some(rest) if index > 0 => rest,
                            _ => line,
                        };
                        (first + index, first + index, line.trim_end().to_owned())
                    })
                    .collect();
                parts.push(SelectionDocPart {
                    start: at,
                    end,
                    inner,
                    lines,
                });
            }
            at = end.max(at + 2);
        } else {
            at += 1;
        }
    }
    for capture in attribute.captures_iter(&cfg.masked) {
        let Some(whole) = capture.get(0) else {
            continue;
        };
        let Some(close) = selection_bracket_close(&cfg.masked, whole.end() - 1) else {
            continue;
        };
        for found in doc.find_iter(&cfg.masked[whole.end()..close]) {
            // The mask blanks a raw string whole, so the kept text shows how the value starts.
            let value = cfg.kept[whole.end() + found.end()..close].trim_start();
            let from = close - value.len();
            let (raw, hashes) = match value.strip_prefix('r') {
                Some(rest) => (true, rest.len() - rest.trim_start_matches('#').len()),
                None => (false, 0),
            };
            let quote = from + usize::from(raw) + hashes;
            if cfg.kept.as_bytes().get(quote) != Some(&b'"') {
                continue;
            }
            let length = if raw {
                cfg.kept[quote + 1..close].find(&format!("\"{}", "#".repeat(hashes)))
            } else {
                cfg.masked[quote + 1..close].find('"')
            };
            let Some(length) = length else {
                continue;
            };
            parts.push(SelectionDocPart {
                start: whole.start(),
                end: close + 1,
                inner: capture.get(1).is_some(),
                lines: selection_doc_literal(
                    &text[quote + 1..quote + 1 + length],
                    raw,
                    line_of(quote),
                ),
            });
        }
    }
    parts.sort_by_key(|part| part.start);
    parts
}

/// The 1-based lines of `lines` that belong to a fenced block which rustdoc runs, its fences
/// included. A fence without a closing line runs to the end.
fn selection_doc_runnable_lines(lines: &[(usize, usize, String)]) -> BTreeSet<usize> {
    let mut runnable = BTreeSet::new();
    // The fence character, its length, its indent and whether the block runs.
    let mut open: Option<(char, usize, usize, bool)> = None;
    for (first, last, line) in lines {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let fence = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~'));
        let length = fence.map_or(0, |ch| trimmed.len() - trimmed.trim_start_matches(ch).len());
        match open {
            None => {
                let Some(ch) = fence.filter(|_| length >= 3) else {
                    continue;
                };
                let info = &trimmed[length..];
                if ch == '`' && info.contains('`') {
                    continue;
                }
                let runs = selection_doc_info_runs(info);
                if runs {
                    runnable.extend(*first..=*last);
                }
                open = Some((ch, length, indent, runs));
            }
            Some((ch, opened, margin, runs)) => {
                if runs {
                    runnable.extend(*first..=*last);
                }
                if fence == Some(ch)
                    && length >= opened
                    && indent <= margin + 3
                    && trimmed[length..].trim().is_empty()
                {
                    open = None;
                }
            }
        }
    }
    runnable
}

/// Reads the words after an opening fence as rustdoc does: `ignore` and `text` leave the block
/// out, and so does a language other than Rust.
fn selection_doc_info_runs(info: &str) -> bool {
    let (mut rust, mut other) = (false, false);
    for word in info
        .split([',', ' ', '\t', '{', '}'])
        .filter(|word| !word.is_empty())
    {
        match word {
            "ignore" | "text" | "custom" => return false,
            "rust" | "should_panic" | "no_run" | "compile_fail" | "test_harness"
            | "standalone_crate" => rust = true,
            _ if word.starts_with("edition")
                || word.starts_with("ignore-")
                || word.starts_with('.')
                || word.strip_prefix('E').is_some_and(|code| {
                    code.len() == 4 && code.chars().all(|ch| ch.is_ascii_digit())
                }) =>
            {
                rust = true
            }
            _ => other = true,
        }
    }
    rust || !other
}

/// The name of what the docs at `part` describe: the item after them, or the module around them.
fn selection_doc_item(cfg: &SelectionCfgFile, path: &str, part: &SelectionDocPart) -> String {
    static ITEM: OnceLock<Regex> = OnceLock::new();
    static ATTRIBUTE: OnceLock<Regex> = OnceLock::new();
    static MODULE: OnceLock<Regex> = OnceLock::new();
    let item = regex_once(
        &ITEM,
        r#"^(?:(?:pub(?:\s*\([^()]*\))?|const|async|unsafe|default|extern(?:\s*"[^"]*")?)\s*\b)*(?:(?:fn|mod|struct|enum|trait|union|type|const|static|use|macro_rules\s*!)\s+(?:mut\s+)?|impl\b[^{;]*?\s)?((?:r#)?[A-Za-z_]\w*)"#,
    );
    let attribute = regex_once(&ATTRIBUTE, r"^#\s*!?\s*\[");
    let module = regex_once(&MODULE, r"\bmod\s+((?:r#)?\w+)\s*\{");
    if part.inner {
        let mut open = Vec::new();
        for (at, byte) in cfg.masked.as_bytes()[..part.start].iter().enumerate() {
            match byte {
                b'{' => open.push(at),
                b'}' => {
                    open.pop();
                }
                _ => {}
            }
        }
        return open
            .pop()
            .and_then(|brace| module.captures_iter(&cfg.masked[..=brace]).last())
            .map_or_else(
                || format!("the module of {path}"),
                |capture| capture[1].to_owned(),
            );
    }
    let mut at = part.end;
    loop {
        at = cfg.masked.len() - cfg.masked[at..].trim_start().len();
        let next = attribute
            .find(&cfg.masked[at..])
            .and_then(|found| selection_bracket_close(&cfg.masked, at + found.end() - 1));
        match next {
            Some(close) => at = close + 1,
            None => break,
        }
    }
    item.captures(&cfg.masked[at..]).map_or_else(
        || format!("the item below a doc comment of {path}"),
        |capture| capture[1].to_owned(),
    )
}

/// The 1-based lines of `text` that sit in a doc comment example which rustdoc runs, each with
/// the item that the example documents.
fn selection_doc_examples(
    path: &str,
    text: &str,
    cfg: &SelectionCfgFile,
) -> BTreeMap<usize, String> {
    // What stays of the text without comments and attributes, so that only code parts two docs.
    let mut code = cfg.masked.clone().into_bytes();
    static ATTRIBUTE: OnceLock<Regex> = OnceLock::new();
    let attribute = regex_once(&ATTRIBUTE, r"#\s*(!\s*)?\[");
    for found in attribute.find_iter(&cfg.masked) {
        if let Some(close) = selection_bracket_close(&cfg.masked, found.end() - 1) {
            code[found.start()..=close].fill(b' ');
        }
    }
    let mut groups: Vec<(SelectionDocPart, usize)> = Vec::new();
    for part in selection_doc_parts(text, cfg) {
        match groups.last_mut() {
            Some((group, end))
                if group.inner == part.inner
                    && code
                        .get(*end..part.start)
                        .is_none_or(|gap| gap.iter().all(u8::is_ascii_whitespace)) =>
            {
                *end = (*end).max(part.end);
                group.end = *end;
                group.lines.extend(part.lines);
            }
            _ => {
                let end = part.end;
                groups.push((part, end));
            }
        }
    }
    let mut examples = BTreeMap::new();
    for (group, _) in groups {
        let lines = selection_doc_runnable_lines(&group.lines);
        if lines.is_empty() {
            continue;
        }
        let item = selection_doc_item(cfg, path, &group);
        examples.extend(lines.into_iter().map(|line| (line, item.clone())));
    }
    examples
}

/// One unsupported-harness issue per item whose runnable doc comment example the change touches.
/// Only a library target runs such examples. A removed line counts only while the head still runs
/// an example where the line was, so that turning an example off passes.
fn selection_doc_fence_issues(
    cfg: &SelectionCfgChange,
    change: &FileChange,
    head: &str,
) -> Vec<Issue> {
    let after = selection_doc_examples(&change.path, head, &cfg.head);
    let before = match (&change.preimage_source, &cfg.base) {
        (Some((_, text)), Some(base)) => selection_doc_examples(&change.path, text, base),
        _ => BTreeMap::new(),
    };
    let mut touched: BTreeMap<String, usize> = BTreeMap::new();
    for hunk in &change.hunks {
        let (mut old_line, mut new_line) = (hunk.old_start, hunk.new_start);
        // The head lines where the removed lines were.
        let around = match hunk.new_count {
            0 => hunk.new_start..hunk.new_start + 2,
            count => hunk.new_start..hunk.new_start + count,
        };
        let kept = around.into_iter().find_map(|line| after.get(&line));
        for &removed in &hunk.removed {
            let number = if removed { old_line } else { new_line };
            let item = if removed {
                old_line += 1;
                kept.and(before.get(&number))
            } else {
                new_line += 1;
                after.get(&number)
            };
            let Some(item) = item else {
                continue;
            };
            let state = cfg.selection_cfg_line(removed, number);
            if state.disabled.is_empty() && !state.test_only {
                touched.entry(item.clone()).or_insert(number);
            }
        }
    }
    touched
        .into_iter()
        .map(|(item, line)| Issue {
            kind: IssueKind::UnsupportedHarness,
            unit_id: None,
            path: Some(change.path.clone()),
            detail: Some(format!(
                "change inside the doc comment example of {item} at {}:{line}, which rustdoc runs and this engine does not",
                change.path
            )),
            symbol: Some(item),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Unreadable sources
// ---------------------------------------------------------------------------------------------

/// Adds one scope-gap for each changed Rust source that the diff keeps or adds and that is not
/// UTF-8 at the head or at the base. A deleted file is not read.
fn selection_unreadable_extend(selection: &mut Selection, root: &Path, base: &str, head: &str) {
    // The mode reports a diff that cannot be listed.
    let Ok(changed) = selection_changed_paths(root, base, head) else {
        return;
    };
    let present = |mode: &str| !mode.trim_matches('0').is_empty() && mode != "160000";
    for change in changed {
        if !change.path.ends_with(".rs") || !present(&change.new_mode) {
            continue;
        }
        let sides = [
            ("head", &change.new_mode, &change.new_blob),
            ("base", &change.old_mode, &change.old_blob),
        ];
        let failed = sides.into_iter().find_map(|(side, mode, blob)| {
            if !present(mode) {
                return None;
            }
            match git_bytes(root, &["cat-file", "blob", blob]) {
                Ok(bytes) => std::str::from_utf8(&bytes)
                    .err()
                    .map(|error| format!("at the {side}: {error}")),
                Err(error) => Some(format!("at the {side}: {error}")),
            }
        });
        let Some(reason) = failed else {
            continue;
        };
        selection
            .ledger
            .selection_ledger_named(&selection_path_key(&change.path));
        selection.issues.push(Issue {
            path: Some(change.path.clone()),
            ..gap(format!(
                "unreadable: changed source {} cannot be read as UTF-8 {reason}",
                change.path
            ))
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Code selection
// ---------------------------------------------------------------------------------------------

struct Source {
    parsed: ParsedFile,
    /// The masked lines joined by line breaks.
    code: String,
    /// The text that the name occurrence scan reads, with the byte offsets of `code`.
    scan: String,
}

fn load_sources(
    root: &Path,
    graph: &CargoImpactGraph,
    packages: &BTreeSet<String>,
) -> (
    BTreeMap<String, Source>,
    BTreeMap<String, Vec<CargoTestTarget>>,
) {
    let mut sources = BTreeMap::new();
    let mut owners: BTreeMap<String, Vec<CargoTestTarget>> = BTreeMap::new();
    for (input, targets) in &graph.inputs {
        if !input.ends_with(".rs") {
            continue;
        }
        let relevant: Vec<_> = targets
            .iter()
            .filter(|target| graph.targets.contains(*target) && packages.contains(&target.package))
            .cloned()
            .collect();
        if relevant.is_empty() {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(root.join(input)) {
            let parsed = parse_source(&text);
            let source = Source {
                code: parsed.masked.join("\n"),
                scan: selection_occurrence_text(&text),
                parsed,
            };
            sources.insert(input.clone(), source);
            owners.insert(input.clone(), relevant);
        }
    }
    (sources, owners)
}

fn location(file: &str, def: &FnDef) -> String {
    format!("{file}:{}", def.line)
}

/// The 1-based lines of `source` that use the name which `word` matches in a way that the call
/// scan does not count. Left out are a lifetime or a label, the name that a declaration gives,
/// the whole definitions that `own` selects, and each use in a body which the call scan counts, as
/// `counted` tells for a line and for whether the use has the shape of a call.
fn selection_name_uses(
    source: &Source,
    word: &Regex,
    own: impl Fn(&FnDef) -> bool,
    counted: impl Fn(usize, bool) -> bool,
) -> BTreeSet<usize> {
    if !word.is_match(&source.scan) {
        return BTreeSet::new();
    }
    let masked = source.code.as_str();
    let declares = |before: &str| {
        let head = before.strip_suffix("r#").unwrap_or(before);
        let keyword = head.trim_end();
        keyword.len() < head.len()
            && keyword
                .strip_suffix("fn")
                .is_some_and(|rest| !rest.ends_with(is_identifier_char))
    };
    // The line breaks in front of the last use, counted once as the uses come in order.
    let (mut line, mut counted_to) = (1, 0);
    let definitions: Vec<(usize, usize)> = source
        .parsed
        .defs
        .iter()
        .filter(|def| own(def))
        .filter_map(|def| {
            let close = selection_body_close(masked, def.at + 2)?;
            Some((selection_item_start(masked, def.at), close))
        })
        .collect();
    word.find_iter(&source.scan)
        .filter_map(|found| {
            let at = found.start();
            let before = masked.get(..at)?;
            line += masked.get(counted_to..at)?.matches('\n').count();
            counted_to = at;
            if before.ends_with('\'')
                || declares(before)
                || definitions
                    .iter()
                    .any(|&(start, end)| (start..=end).contains(&at))
            {
                return None;
            }
            // Text inside an attribute string is no code that the call scan reads.
            let in_code = masked.get(at..found.end()) == Some(found.as_str());
            let call = before.ends_with("::")
                || masked
                    .get(found.end()..)
                    .is_some_and(|after| after.trim_start().starts_with('('));
            (!(in_code && counted(line, call))).then_some(line)
        })
        .collect()
}

/// The place of the first `include` macro whose path is no literal, as `file:line`. The path can
/// sit on a later line than the macro, so each source is matched as one text.
fn selection_dynamic_include(sources: &BTreeMap<String, Source>) -> Option<String> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let dynamic = regex_once(&CELL, r#"\binclude!\s*[(\[{]\s*[^"\s]"#);
    sources.iter().find_map(|(file, source)| {
        let text = source.parsed.masked.join("\n");
        let before = &text[..dynamic.find(&text)?.start()];
        Some(format!("{file}:{}", before.matches('\n').count() + 1))
    })
}

/// The files that can call a private function of `file`: the file, the files of its child modules
/// and the files that any of them includes as text. `None` when the source scan cannot list them
/// all, such as for a file outside the module map or a file that another file includes as text.
/// A dynamic include also hides callers, and the caller of this function checks for it.
fn selection_private_family(
    root: &Path,
    graph: &CargoImpactGraph,
    file: &str,
    sources: &BTreeMap<String, Source>,
    source_targets: &BTreeMap<String, Vec<CargoTestTarget>>,
    maps: &BTreeMap<CargoTestTarget, BTreeMap<String, String>>,
) -> Option<BTreeSet<String>> {
    static DECLARATION: OnceLock<Regex> = OnceLock::new();
    static REDIRECT: OnceLock<Regex> = OnceLock::new();
    let declaration = regex_once(
        &DECLARATION,
        r"(#\s*\[\s*path\s*=[^\]]*\]\s*(?:pub(?:\([^)]*\))?\s+)?)?\bmod\s+((?:r#)?\w+)\s*;",
    );
    let redirect = regex_once(&REDIRECT, r#"#\s*\[\s*path\s*=\s*"([^"]+)""#);
    let mut family = BTreeSet::new();
    for target in source_targets.get(file)? {
        let map = maps.get(target)?;
        let module = map.get(file)?;
        let prefix = format!("{module}::");
        family.extend(
            map.iter()
                .filter(|(_, path)| module.is_empty() || path.starts_with(&prefix))
                .map(|(child, _)| child.clone()),
        );
    }
    // Files whose child modules can sit where the module map does not look for them.
    let mut moved: BTreeSet<String> = graph.target_roots.values().cloned().collect();
    for path in sources.keys() {
        let text = std::fs::read_to_string(root.join(path)).ok()?;
        if selection_included_files(path, &text).any(|included| included == file) {
            return None;
        }
        let directory = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
        for capture in redirect.captures_iter(&text) {
            moved.insert(normalize_relative(&directory.join(&capture[1])));
        }
    }
    let owns_directory = graph
        .target_roots
        .values()
        .any(|target_root| target_root == file);
    let children = module_map(root, file, owns_directory);
    let mut pending: Vec<(String, Option<&String>)> = children
        .iter()
        .map(|(child, module)| (child.clone(), Some(module)))
        .collect();
    let mut visited = BTreeSet::new();
    while let Some((member, module)) = pending.pop() {
        if !visited.insert(member.clone()) {
            continue;
        }
        let text = std::fs::read_to_string(root.join(&member)).ok()?;
        let masked = mask_source(&text);
        if !selection_path_attributes_precede_modules(&masked) {
            return None;
        }
        let stem = Path::new(&member)
            .file_stem()
            .and_then(|stem| stem.to_str());
        let displaced = !matches!(stem, Some("lib" | "main" | "mod")) && moved.contains(&member);
        for capture in declaration.captures_iter(&masked) {
            // The module map does not follow a declaration in included text or inside a block.
            let module = module?;
            let before = &masked[..capture.get(0)?.start()];
            let child = if module.is_empty() {
                capture[2].to_owned()
            } else {
                format!("{module}::{}", &capture[2])
            };
            // A `path` attribute names its file from the directory of this one either way.
            if (displaced && capture.get(1).is_none())
                || before.matches('{').count() != before.matches('}').count()
                || !children.values().any(|known| *known == child)
            {
                return None;
            }
        }
        pending.extend(
            selection_included_files(&member, &text)
                .filter(|included| included.ends_with(".rs") && root.join(included).is_file())
                .map(|included| (included, None)),
        );
        family.insert(member);
    }
    Some(family)
}

/// The files that `text`, the content of `file`, includes by a literal path.
fn selection_included_files<'a>(file: &'a str, text: &'a str) -> impl Iterator<Item = String> + 'a {
    selection_include_sites(file, text).map(|(_, included)| included)
}

/// Each literal include of `text`, the content of `file`, with its byte offset.
fn selection_include_sites<'a>(
    file: &'a str,
    text: &'a str,
) -> impl Iterator<Item = (usize, String)> + 'a {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let include = regex_once(&CELL, r#"\binclude!\s*[(\[{]\s*"([^"]+)""#);
    let directory = Path::new(file).parent().unwrap_or_else(|| Path::new(""));
    include.captures_iter(text).filter_map(move |capture| {
        Some((
            capture.get(0)?.start(),
            normalize_relative(&directory.join(capture.get(1)?.as_str())),
        ))
    })
}

/// True when every attribute of masked text that names a path is a plain `path` attribute right in
/// front of its module, the only form the module map follows.
fn selection_path_attributes_precede_modules(masked: &str) -> bool {
    static ANY: OnceLock<Regex> = OnceLock::new();
    static FOLLOWED: OnceLock<Regex> = OnceLock::new();
    let any = regex_once(&ANY, r"#!?\s*\[[^\]]*\bpath\s*=");
    let followed = regex_once(
        &FOLLOWED,
        r#"#\s*\[\s*path\s*=\s*"[^"]*"\s*\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s"#,
    );
    any.find_iter(masked).count() == followed.find_iter(masked).count()
}

/// True when a family file mentions `name` outside every function, other than as a field or in an
/// import that keeps the name. A static, a macro or a renamed import there can call the function
/// from a body that does not hold its name.
fn selection_private_name_escapes(
    name: &str,
    family: &BTreeSet<String>,
    sources: &BTreeMap<String, Source>,
) -> bool {
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    static RENAME: OnceLock<Regex> = OnceLock::new();
    let import = regex_once(&IMPORT, r"\buse\b");
    let rename = regex_once(&RENAME, r"^\s+as\b");
    let word = Regex::new(&format!(r"\b{}\b", regex::escape(name))).expect("name regex");
    family
        .iter()
        .filter_map(|file| sources.get(file))
        .any(|source| {
            let text = source.parsed.masked.join("\n");
            let mut mentions = word.find_iter(&text);
            mentions.any(|found| {
                let line = text[..found.start()].matches('\n').count() + 1;
                if !selection_enclosing(&source.parsed.defs, line).is_empty() {
                    return false;
                }
                let after = &text[found.end()..];
                let rest = after.trim_start();
                if rest.starts_with(':') && !rest.starts_with("::") {
                    return false;
                }
                let before = &text[..found.start()];
                let statement = &before[before.rfind(';').map_or(0, |at| at + 1)..];
                !import.is_match(statement) || rename.is_match(after)
            })
        })
}

/// A target and a module path in it.
type SelectionModuleKey = (CargoTestTarget, String);

/// What one pass found for a changed function that it treated as private.
#[derive(Default)]
struct SelectionPrivateReach {
    /// The module of the changed file in each target that owns it, `None` outside the module map.
    homes: Vec<(CargoTestTarget, Option<String>)>,
    /// The modules of the direct callers that sit outside a target root.
    caller_modules: BTreeSet<SelectionModuleKey>,
    /// The targets in which the function gave a unit that names one test of a root file.
    exact_targets: BTreeSet<CargoTestTarget>,
    /// True when a direct caller in a root file gives no unit and no issue.
    bare_caller: bool,
}

impl SelectionPrivateReach {
    /// True when the changed module gave a unit and every direct caller gave a unit or an issue.
    /// A target root has no module unit, so there a unit that the function itself selected counts.
    fn is_covered(
        &self,
        with_unit: &BTreeSet<SelectionModuleKey>,
        with_issue: &BTreeSet<SelectionModuleKey>,
    ) -> bool {
        !self.bare_caller
            && self
                .caller_modules
                .iter()
                .all(|key| with_unit.contains(key) || with_issue.contains(key))
            && self.homes.iter().all(|(owner, module)| match module {
                None => false,
                Some(module) if module.is_empty() => {
                    self.exact_targets.contains(owner)
                        || self
                            .caller_modules
                            .iter()
                            .any(|key| key.0 == *owner && with_unit.contains(key))
                }
                Some(module) => with_unit.contains(&(owner.clone(), module.clone())),
            })
    }
}

/// What changed functions and module-level lines need from one unit.
#[derive(Default)]
struct SelectionDemand {
    reasons: BTreeSet<String>,
    /// The ledger items that the unit, or an issue in its place, disposes of.
    items: BTreeSet<SelectionItemKey>,
}

/// Selects unit tests for changed `.rs` files. Names of changed functions drive a source scan for
/// direct callers in the same package and in direct reverse dependents. A call in a function body
/// and every other use of the name outside the definition of the function count as a direct caller. For a private function the
/// scan covers only its file and child modules, as long as the finished selection covers its module
/// and every caller found there. Otherwise the selection runs again without that limit for it.
/// Nothing here selects a whole target. The ledger holds each changed function and each
/// module-level line, so that the ledger close finds the ones that got too little.
/// A shared name, a trait method and a definition inside a macro give a scope-gap and no caller.
/// With `candidates` such a name is scanned like any other, the reason of each of its units holds
/// the text of that gap, and the gap is not reported.
pub(crate) fn select_from_changes(
    root: &Path,
    graph: &CargoImpactGraph,
    changes: &[FileChange],
    option_source: &[CargoTestCommand],
    candidates: bool,
) -> (Vec<SelectionUnit>, Vec<Issue>, SelectionLedger, Vec<Note>) {
    // Each entry is a changed path and a function name. The set only grows, so the loop ends.
    let mut widened = BTreeSet::new();
    loop {
        let (units, issues, ledger, notes, uncovered) =
            selection_scan_pass(root, graph, changes, option_source, &widened, candidates);
        if uncovered.is_empty() {
            return (units, issues, ledger, notes);
        }
        widened.extend(uncovered);
    }
}

/// The units, issues, ledger and notes of one pass, with the functions that need another pass.
type SelectionPass = (
    Vec<SelectionUnit>,
    Vec<Issue>,
    SelectionLedger,
    Vec<Note>,
    Vec<(String, String)>,
);

/// One selection over `changes`. A function in `widened` is not treated as private. The last value
/// lists each function that was treated as private and that the finished selection does not cover.
fn selection_scan_pass(
    root: &Path,
    graph: &CargoImpactGraph,
    changes: &[FileChange],
    option_source: &[CargoTestCommand],
    widened: &BTreeSet<(String, String)>,
    select_candidates: bool,
) -> SelectionPass {
    let mut issues = Vec::new();
    // The gap text of each changed function that is scanned although it is not unique.
    let mut explained: BTreeMap<SelectionItemKey, String> = BTreeMap::new();
    let mut ledger = SelectionLedger::default();
    let mut notes = Vec::new();
    let mut trees = SelectionCfgTrees {
        root,
        graph,
        walked: BTreeMap::new(),
    };
    // Test code that a change removes. No caller has to run it, only the tests of its module.
    let mut removals: Vec<(SelectionItemKey, Vec<CargoTestTarget>)> = Vec::new();
    let mut changed_owners: BTreeMap<String, Vec<CargoTestTarget>> = BTreeMap::new();
    let mut packages = BTreeSet::new();
    for change in changes {
        let owners: Vec<CargoTestTarget> = graph
            .inputs
            .get(&change.path)
            .into_iter()
            .flatten()
            .filter(|target| graph.targets.contains(*target))
            .cloned()
            .collect();
        if owners.is_empty() {
            ledger.selection_ledger_named(&selection_path_key(&change.path));
            issues.push(Issue {
                kind: IssueKind::ScopeGap,
                unit_id: None,
                path: Some(change.path.clone()),
                symbol: None,
                detail: Some(format!(
                    "changed source {} maps to no Cargo test target",
                    change.path
                )),
            });
            continue;
        }
        for owner in &owners {
            packages.insert(owner.package.clone());
            if let Some(dependents) = graph.reverse.get(&owner.package) {
                packages.extend(dependents.iter().cloned());
            }
        }
        changed_owners.insert(change.path.clone(), owners);
    }
    let (sources, source_targets) = load_sources(root, graph, &packages);
    let mut maps: BTreeMap<CargoTestTarget, BTreeMap<String, String>> = BTreeMap::new();
    for targets in source_targets.values() {
        for target in targets {
            maps.entry(target.clone()).or_insert_with(|| {
                graph
                    .target_roots
                    .get(target)
                    .map(|target_root| module_map(root, target_root, true))
                    .unwrap_or_default()
            });
        }
    }
    let mut definitions: BTreeMap<String, Vec<(String, FnDef)>> = BTreeMap::new();
    for (file, source) in &sources {
        for def in &source.parsed.defs {
            definitions
                .entry(def.name.clone())
                .or_default()
                .push((file.clone(), def.clone()));
        }
    }
    let dynamic_include = selection_dynamic_include(&sources);
    let mut reaches: BTreeMap<(String, String), SelectionPrivateReach> = BTreeMap::new();
    let mut modules: BTreeMap<SelectionModuleKey, SelectionDemand> = BTreeMap::new();
    let mut exact: BTreeMap<(CargoTestTarget, String), SelectionDemand> = BTreeMap::new();
    let mut reported = BTreeSet::new();
    for change in changes {
        let Some(owners) = changed_owners.get(&change.path) else {
            continue;
        };
        let Some(source) = sources.get(&change.path) else {
            ledger.selection_ledger_named(&selection_path_key(&change.path));
            issues.push(Issue {
                kind: IssueKind::ScopeGap,
                unit_id: None,
                path: Some(change.path.clone()),
                symbol: None,
                detail: Some(format!(
                    "unreadable: changed source {} cannot be read as UTF-8",
                    change.path
                )),
            });
            continue;
        };
        let mut names = BTreeSet::new();
        let mut privacy = BTreeMap::new();
        // The changed lines outside every function.
        let mut module_lines = BTreeSet::new();
        // The place of a hunk of comments and blank lines that sits outside every function.
        let mut comment_level = None;
        // Deleted test functions.
        let mut removed_names = BTreeSet::new();
        // Changed functions of an `impl` or `trait` block whose callers a name scan cannot list.
        let mut unlisted = BTreeSet::new();
        // First changed line of each macro that a change sits in, by macro name.
        let mut macros: BTreeMap<String, usize> = BTreeMap::new();
        let head = std::fs::read_to_string(root.join(&change.path)).unwrap_or_default();
        let cfg = SelectionCfgChange::selection_cfg_change(&mut trees, change, &head);
        let in_library = owners.iter().any(|owner| {
            let state = trees.selection_cfg_tree(None, owner).get(&change.path);
            owner.kind == "lib" && state.is_some_and(|state| !state.test_only)
        });
        if in_library {
            for issue in selection_doc_fence_issues(&cfg, change, &head) {
                ledger.selection_ledger_issue(&selection_path_key(&change.path));
                issues.push(issue);
            }
        }
        // The functions and the module-level lines of code that this platform leaves out.
        let mut off_functions = BTreeSet::new();
        let mut off_lines = BTreeSet::new();
        // True when the cfg gates leave the line out. It records the place, and every gate that
        // cannot be proven.
        let mut gated = |removed: bool, number: usize| {
            let state = cfg.selection_cfg_line(removed, number);
            if state.disabled.is_empty() {
                for expression in &state.unknown {
                    let note = Note {
                        kind: NoteKind::CfgUnknown,
                        path: change.path.clone(),
                        detail: format!(
                            "{expression} around a change of {} cannot be proven on {}",
                            change.path,
                            std::env::consts::OS
                        ),
                    };
                    if !notes.contains(&note) {
                        notes.push(note);
                    }
                }
                return false;
            }
            let defs = if removed {
                &change.preimage_defs
            } else {
                &source.parsed.defs
            };
            let enclosing = selection_enclosing(defs, number);
            let place = match enclosing.last() {
                Some(def) => format!("function {} of {}", def.name, change.path),
                None => format!("module-level code of {}", change.path),
            };
            if enclosing.is_empty() {
                off_lines.insert(number);
            }
            off_functions.extend(enclosing.iter().map(|def| def.name.clone()));
            let gates: Vec<&str> = state.disabled.iter().map(String::as_str).collect();
            selection_note_no_tests(
                &mut notes,
                &change.path,
                &format!(
                    "{place} is under {}, which is disabled on {}, so no test is selected for it",
                    gates.join(" and "),
                    std::env::consts::OS
                ),
            );
            true
        };
        for hunk in &change.hunks {
            let defs = &source.parsed.defs;
            let mut meaningful = false;
            let mut old_line = hunk.old_start;
            let mut new_line = hunk.new_start;
            for (index, line) in hunk.changed.iter().enumerate() {
                let is_removed = hunk.removed.get(index).copied().unwrap_or(false);
                let number = if is_removed { old_line } else { new_line };
                if is_removed {
                    old_line += 1;
                } else {
                    new_line += 1;
                }
                // A removed line counts as code also when it reads as a comment.
                let comment = !is_removed && source.parsed.comments.contains(&number);
                if line.trim().is_empty() || comment {
                    continue;
                }
                meaningful = true;
                if gated(is_removed, number) {
                    continue;
                }
                let holds = |range: &&MacroRange| (range.start..=range.end).contains(&number);
                let inside = if is_removed {
                    change.preimage_macros.iter().find(holds).or_else(|| {
                        // The position between two new lines can sit inside a macro too.
                        source.parsed.macros.iter().find(|range| {
                            hunk.new_count == 0
                                && range.start <= hunk.new_start
                                && hunk.new_start < range.end
                        })
                    })
                } else {
                    source.parsed.macros.iter().find(holds)
                };
                if let Some(range) = inside {
                    macros.entry(range.name.clone()).or_insert(range.start);
                    let key = (change.path.clone(), SelectionItem::MacroLine(number));
                    ledger.selection_ledger_named(&key);
                    continue;
                }
                let in_test_code = is_removed
                    && (change
                        .preimage_test_ranges
                        .iter()
                        .any(|&(first, last)| (first..=last).contains(&number))
                        || deleted_name_is_test_only(&change.path, line, None));
                // The pre-image shows which part of a removed line is code.
                let code = match change.preimage_masked.get(number.wrapping_sub(1)) {
                    Some(known) if is_removed => known.as_str(),
                    _ => line.as_str(),
                };
                for capture in fn_regex().captures_iter(code) {
                    if is_removed
                        && (in_test_code
                            || deleted_name_is_test_only(&change.path, code, capture.get(0)))
                    {
                        // A name inside a string is no function.
                        if !deleted_name_is_test_only("", code, capture.get(0)) {
                            removed_names.insert(capture[1].to_owned());
                        }
                    } else {
                        names.insert(capture[1].to_owned());
                    }
                }
                // A removed line sits where the pre-image had it, an added line where the head
                // has it.
                let enclosing = if is_removed {
                    // A function that was visible before the change keeps its outside callers.
                    if let Some(capture) = fn_regex().captures(line) {
                        if selection_exposes_fn(line) {
                            privacy.insert(capture[1].to_owned(), false);
                        }
                    }
                    selection_enclosing(&change.preimage_defs, number)
                } else {
                    selection_enclosing(defs, number)
                };
                if enclosing.is_empty() {
                    module_lines.insert(number);
                }
                selection_note_privacy(&mut privacy, enclosing.iter().copied());
                for def in enclosing {
                    let gone = is_removed && !selection_def_remains(defs, def);
                    if selection_trait_block(def) || (gone && def.block.is_some()) {
                        unlisted.insert(def.name.clone());
                    }
                    if gone && in_test_code {
                        removed_names.insert(def.name.clone());
                    } else {
                        names.insert(def.name.clone());
                    }
                }
            }
            // A hunk of added comments and blank lines still selects the place it sits in. Its
            // removed lines are blank and sit where the pre-image had them.
            if !meaningful {
                let removed = hunk.removed.iter().filter(|removed| **removed).count();
                let gone = (hunk.old_start..hunk.old_start + removed).map(|number| {
                    let place = selection_enclosing(&change.preimage_defs, number);
                    (true, number, place)
                });
                let added = (hunk.new_count > 0 || removed == 0).then(|| {
                    let place = selection_enclosing(defs, hunk.new_start.max(1));
                    (false, hunk.new_start, place)
                });
                for (is_removed, number, enclosing) in gone.chain(added) {
                    if gated(is_removed, number.max(1)) {
                        continue;
                    }
                    if enclosing.is_empty() {
                        comment_level = Some(number);
                    }
                    selection_note_privacy(&mut privacy, enclosing.iter().copied());
                    names.extend(enclosing.iter().map(|def| def.name.clone()));
                }
            }
        }
        // A function or a line with an enabled change too follows the normal rules.
        for name in off_functions
            .iter()
            .filter(|name| !names.contains(*name) && !removed_names.contains(*name))
        {
            ledger.selection_ledger_noted(&selection_function_key(&change.path, name));
        }
        for &number in off_lines.difference(&module_lines) {
            let key = (change.path.clone(), SelectionItem::ModuleLevel(number));
            ledger.selection_ledger_noted(&key);
        }
        for (name, line) in &macros {
            ledger.selection_ledger_issue(&selection_path_key(&change.path));
            issues.push(Issue {
                kind: IssueKind::ScopeGap,
                unit_id: None,
                path: Some(change.path.clone()),
                symbol: Some(name.clone()),
                detail: Some(format!(
                    "change inside a macro {name} at {}:{line}, so callers cannot be selected uniquely",
                    change.path
                )),
            });
        }
        let mut resolved: Vec<String> = Vec::new();
        // The files that can call each changed private function.
        let mut private_callers: BTreeMap<&String, &BTreeSet<String>> = BTreeMap::new();
        let any_private = names.iter().any(|name| privacy.get(name) == Some(&true));
        let family = (any_private && dynamic_include.is_none())
            .then(|| {
                selection_private_family(
                    root,
                    graph,
                    &change.path,
                    &sources,
                    &source_targets,
                    &maps,
                )
            })
            .flatten();
        // The callers in a root file are selected one by one, so no module filter covers them.
        let in_root = owners.iter().any(|owner| {
            maps.get(owner)
                .and_then(|map| map.get(&change.path))
                .is_some_and(String::is_empty)
        });
        for name in &removed_names {
            let key = selection_function_key(&change.path, name);
            ledger.selection_ledger_item(&key);
            removals.push((key, owners.clone()));
        }
        for name in &unlisted {
            ledger.selection_ledger_missing(&selection_function_key(&change.path, name));
        }
        for name in &names {
            ledger.selection_ledger_item(&selection_function_key(&change.path, name));
            let key = (change.path.clone(), name.clone());
            if let Some(family) = family.as_ref().filter(|family| {
                privacy.get(name) == Some(&true)
                    && !widened.contains(&key)
                    && !(in_root && selection_private_name_escapes(name, family, &sources))
            }) {
                private_callers.insert(name, family);
                resolved.push(name.clone());
                let homes = owners.iter().map(|owner| {
                    let module = maps.get(owner).and_then(|map| map.get(&change.path));
                    (owner.clone(), module.cloned())
                });
                reaches.insert(
                    key,
                    SelectionPrivateReach {
                        homes: homes.collect(),
                        ..SelectionPrivateReach::default()
                    },
                );
                continue;
            }
            let candidates = definitions.get(name).map(Vec::as_slice).unwrap_or(&[]);
            // Why the callers of this name cannot be selected uniquely, if so.
            let unclear = if candidates.len() > 1 {
                let places: Vec<String> = candidates
                    .iter()
                    .map(|(file, def)| location(file, def))
                    .collect();
                let hidden = dynamic_include
                    .as_ref()
                    .filter(|_| privacy.get(name) == Some(&true))
                    .map(|place| format!("; the dynamic include at {place} can hide its callers"))
                    .unwrap_or_default();
                Some(format!(
                    "symbol {name} has {} candidate definitions at {}, so callers cannot be selected uniquely{hidden}",
                    candidates.len(),
                    places.join(", ")
                ))
            } else {
                candidates
                    .first()
                    .filter(|(_, def)| def.context != Context::Plain)
                    .map(|(file, def)| {
                        let reason = if def.context == Context::Macro {
                            "defined inside a macro"
                        } else {
                            "a trait method"
                        };
                        format!(
                            "symbol {name} at {} is {reason}, so callers cannot be selected uniquely",
                            location(file, def)
                        )
                    })
            };
            if let Some(detail) = unclear {
                if select_candidates {
                    explained.insert(selection_function_key(&change.path, name), detail);
                } else {
                    ledger.selection_ledger_named(&selection_function_key(&change.path, name));
                    if reported.insert(name.clone()) {
                        issues.push(Issue {
                            kind: IssueKind::ScopeGap,
                            unit_id: None,
                            path: Some(change.path.clone()),
                            symbol: Some(name.clone()),
                            detail: Some(detail),
                        });
                    }
                    continue;
                }
            }
            resolved.push(name.clone());
        }
        // A comment beside a function change is no change of its own.
        if let Some(number) = comment_level.filter(|_| names.is_empty()) {
            module_lines.insert(number);
        }
        let line_keys: Vec<SelectionItemKey> = module_lines
            .iter()
            .map(|&number| (change.path.clone(), SelectionItem::ModuleLevel(number)))
            .collect();
        // Code anywhere can use what such a line declares, so no module unit covers it.
        for key in &line_keys {
            ledger.selection_ledger_missing(key);
        }
        let function_keys: Vec<SelectionItemKey> = resolved
            .iter()
            .map(|name| selection_function_key(&change.path, name))
            .collect();
        for owner in owners {
            let module = maps
                .get(owner)
                .and_then(|map| map.get(&change.path))
                .cloned();
            let Some(module) = module else {
                ledger.selection_ledger_issue(&selection_path_key(&change.path));
                for key in function_keys.iter().chain(&line_keys) {
                    ledger.selection_ledger_issue(key);
                }
                issues.push(gap(format!(
                    "changed source {} is not reachable from target {}:{}",
                    change.path, owner.package, owner.name
                )));
                continue;
            };
            if module.is_empty() {
                // A root file has no module unit, so its functions rely on their callers.
                for name in &resolved {
                    let item = selection_function_key(&change.path, name);
                    for def in source.parsed.defs.iter().filter(|def| &def.name == name) {
                        if def.is_test {
                            let key = (change.path.clone(), name.clone());
                            if let Some(reach) = reaches.get_mut(&key) {
                                reach.exact_targets.insert(owner.clone());
                            }
                            let demand = exact
                                .entry((owner.clone(), full_test_name(&module, def)))
                                .or_default();
                            demand
                                .reasons
                                .insert(format!("changed test function {name} in {}", change.path));
                            demand.items.insert(item.clone());
                        } else if def.marks.other {
                            ledger.selection_ledger_named(&item);
                            issues.push(selection_unrecognized_gap(owner, &change.path, def));
                        }
                    }
                }
            } else if !resolved.is_empty()
                || !line_keys.is_empty()
                || comment_level.is_some()
                || !macros.is_empty()
            {
                let demand = modules.entry((owner.clone(), module)).or_default();
                demand
                    .reasons
                    .insert(format!("changed source {}", change.path));
                demand
                    .items
                    .extend(function_keys.iter().chain(&line_keys).cloned());
            }
        }
        for name in &resolved {
            let family = private_callers.get(name);
            let mut reach = reaches.get_mut(&(change.path.clone(), name.clone()));
            let shared = definitions.get(name).is_some_and(|found| found.len() > 1);
            // A private function that shares its name also counts a mention without a call, such
            // as a function passed as a value, because no scope gap covers it.
            let pattern = if family.is_some() && shared {
                r"\b{name}\b"
            } else {
                r"\b{name}\s*\(|::{name}\b"
            };
            let call =
                Regex::new(&pattern.replace("{name}", &regex::escape(name))).expect("caller regex");
            let signature =
                Regex::new(&format!(r"\bfn\s+{}\b", regex::escape(name))).expect("signature regex");
            for (file, caller) in &sources {
                if family.is_some_and(|family| !family.contains(file)) {
                    continue;
                }
                // Another private definition of the same name can itself call the changed one.
                for def in caller
                    .parsed
                    .defs
                    .iter()
                    .filter(|def| family.is_some() || &def.name != name)
                {
                    let body = caller.parsed.masked
                        [def.line - 1..def.end.min(caller.parsed.masked.len())]
                        .join("\n");
                    if !call.is_match(&signature.replace_all(&body, "")) {
                        continue;
                    }
                    let item = selection_function_key(&change.path, name);
                    for target in source_targets.get(file).into_iter().flatten() {
                        let mapped = maps.get(target).and_then(|map| map.get(file));
                        // A file outside the module map has no module that a unit can name.
                        if mapped.is_none() {
                            ledger.selection_ledger_missing(&item);
                        }
                        let module = mapped.cloned().unwrap_or_default();
                        let reason =
                            format!("direct caller {} of changed function {name}", def.name);
                        if module.is_empty() {
                            if def.is_test {
                                if let Some(reach) = reach.as_mut() {
                                    reach.exact_targets.insert(target.clone());
                                }
                                if mapped.is_some() {
                                    let demand = exact
                                        .entry((target.clone(), full_test_name(&module, def)))
                                        .or_default();
                                    demand.reasons.insert(reason);
                                    demand.items.insert(item.clone());
                                }
                            } else if def.marks.other {
                                ledger.selection_ledger_issue(&item);
                                issues.push(selection_unrecognized_gap(target, file, def));
                            } else {
                                ledger.selection_ledger_missing(&item);
                                if let Some(reach) = reach.as_mut() {
                                    reach.bare_caller = true;
                                }
                            }
                        } else {
                            if let Some(reach) = reach.as_mut() {
                                let key = (target.clone(), module.clone());
                                reach.caller_modules.insert(key);
                            }
                            let demand = modules.entry((target.clone(), module)).or_default();
                            demand.reasons.insert(reason);
                            demand.items.insert(item.clone());
                        }
                    }
                }
            }
            let word =
                Regex::new(&format!(r"\b{}\b", regex::escape(name))).expect("occurrence regex");
            let item = selection_function_key(&change.path, name);
            for (file, user) in &sources {
                if family.is_some_and(|family| !family.contains(file)) {
                    continue;
                }
                // A private function leaves the other definitions of its name to the call scan.
                let own =
                    |def: &FnDef| &def.name == name && (family.is_none() || file == &change.path);
                let counted = |line: usize, call: bool| {
                    (call || (family.is_some() && shared))
                        && user.parsed.defs.iter().any(|def| {
                            (def.line..=def.end).contains(&line)
                                && (family.is_some() || &def.name != name)
                        })
                };
                let reason = format!("name occurrence of changed function {name} in {file}");
                for line in selection_name_uses(user, &word, own, counted) {
                    for target in source_targets.get(file).into_iter().flatten() {
                        let module = maps.get(target).and_then(|map| map.get(file));
                        if let Some(module) = module.filter(|module| !module.is_empty()) {
                            let key = (target.clone(), module.clone());
                            if let Some(reach) = reach.as_mut() {
                                reach.caller_modules.insert(key.clone());
                            }
                            let demand = modules.entry(key).or_default();
                            demand.reasons.insert(reason.clone());
                            demand.items.insert(item.clone());
                            continue;
                        }
                        // A root file and a file outside the module map have no module unit.
                        ledger.selection_ledger_missing(&item);
                        if module.is_none() {
                            continue;
                        }
                        for def in selection_enclosing(&user.parsed.defs, line) {
                            if def.is_test {
                                if let Some(reach) = reach.as_mut() {
                                    reach.exact_targets.insert(target.clone());
                                }
                                let demand = exact
                                    .entry((target.clone(), full_test_name("", def)))
                                    .or_default();
                                demand.reasons.insert(reason.clone());
                                demand.items.insert(item.clone());
                            } else if def.marks.other {
                                ledger.selection_ledger_issue(&item);
                                issues.push(selection_unrecognized_gap(target, file, def));
                            }
                        }
                    }
                }
            }
        }
    }
    let mut units = Vec::new();
    let mut with_unit = BTreeSet::new();
    let mut with_issue = BTreeSet::new();
    // The command of the unit of each module that got one.
    let mut emitted: BTreeMap<SelectionModuleKey, String> = BTreeMap::new();
    for ((target, module), mut demand) in modules {
        selection_explain_demand(&mut demand, &explained);
        let prefix = format!("{module}::");
        let files: Vec<(&String, &Source)> = maps
            .get(&target)
            .into_iter()
            .flatten()
            .filter(|(_, path)| *path == &module || path.starts_with(&prefix))
            .filter_map(|(file, _)| sources.get(file).map(|source| (file, source)))
            .collect();
        let defs = || {
            files
                .iter()
                .flat_map(|(file, source)| source.parsed.defs.iter().map(move |def| (*file, def)))
        };
        if !defs().any(|(_, def)| def.marks.plain) {
            if let Some((file, def)) = defs().find(|(_, def)| def.marks.other) {
                issues.push(selection_unrecognized_gap(&target, file, def));
                with_issue.insert((target.clone(), module.clone()));
                for item in &demand.items {
                    ledger.selection_ledger_issue(item);
                }
            }
        }
        if !files.iter().any(|(_, source)| source.parsed.has_tests) {
            if !with_issue.contains(&(target, module)) {
                for item in &demand.items {
                    ledger.selection_ledger_missing(item);
                }
            }
            continue;
        }
        with_unit.insert((target.clone(), module.clone()));
        let unit = SelectionUnit::test(
            &target.package,
            &cargo_tests::target_selector(&target),
            Some(&prefix),
            &[],
            &cargo_tests::inherited_options(option_source, &target.package),
            &demand.reasons.into_iter().collect::<Vec<_>>().join("; "),
        );
        for item in &demand.items {
            ledger.selection_ledger_unit(item, &unit.command);
        }
        emitted.insert((target, module), unit.command.clone());
        units.push(unit);
    }
    for ((target, name), mut demand) in exact {
        selection_explain_demand(&mut demand, &explained);
        let unit = SelectionUnit::test(
            &target.package,
            &cargo_tests::target_selector(&target),
            Some(&name),
            &["--exact".to_owned()],
            &cargo_tests::inherited_options(option_source, &target.package),
            &demand.reasons.into_iter().collect::<Vec<_>>().join("; "),
        );
        for item in &demand.items {
            ledger.selection_ledger_unit(item, &unit.command);
        }
        units.push(unit);
    }
    for (item, owners) in removals {
        for owner in owners {
            let module = maps.get(&owner).and_then(|map| map.get(&item.0)).cloned();
            if let Some(command) = module.and_then(|module| emitted.get(&(owner, module))) {
                ledger.selection_ledger_unit(&item, command);
            }
        }
    }
    let mut seen = BTreeSet::new();
    issues.retain(|issue| {
        seen.insert((
            issue.path.clone(),
            issue.symbol.clone(),
            issue.detail.clone(),
        ))
    });
    let uncovered = reaches
        .into_iter()
        .filter(|(_, reach)| !reach.is_covered(&with_unit, &with_issue))
        .map(|(key, _)| key)
        .collect();
    (units, issues, ledger, notes, uncovered)
}

/// Adds to the reasons of `demand` the gap text of each of its items in `explained`.
fn selection_explain_demand(
    demand: &mut SelectionDemand,
    explained: &BTreeMap<SelectionItemKey, String>,
) {
    let texts = demand.items.iter().filter_map(|item| explained.get(item));
    demand.reasons.extend(texts.cloned());
}

/// The gap for a selected test that only carries attributes the scan does not recognize.
fn selection_unrecognized_gap(target: &CargoTestTarget, file: &str, def: &FnDef) -> Issue {
    Issue {
        kind: IssueKind::ScopeGap,
        unit_id: None,
        path: Some(file.to_owned()),
        symbol: Some(def.name.clone()),
        detail: Some(format!(
            "test attributes of {} in target {}:{} are not recognized by the source scan, so its tests cannot be selected uniquely",
            location(file, def),
            target.package,
            target.name
        )),
    }
}

// ---------------------------------------------------------------------------------------------
// Git and Cargo access
// ---------------------------------------------------------------------------------------------

/// The flags of every diff call, so that no git config changes which paths or lines a diff shows.
pub(crate) const SELECTION_DIFF_FLAGS: [&str; 7] = [
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--no-relative",
    "--ignore-submodules=none",
    "--submodule=short",
];

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = testrun_git_command(root)
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn selection_git_text(root: &Path, args: &[&str]) -> Result<String, String> {
    git_bytes(root, args).map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
}

fn revision_arg(value: &str) -> Result<&str, String> {
    if value.is_empty() || value.starts_with('-') {
        Err(format!("invalid revision {value:?}"))
    } else {
        Ok(value)
    }
}

/// One path that differs between two revisions, as git reports it without rename detection.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // production code reads only the path so far
pub(crate) struct SelectionChangedPath {
    pub(crate) path: String,
    pub(crate) status: char,
    pub(crate) old_mode: String,
    pub(crate) new_mode: String,
    pub(crate) old_blob: String,
    pub(crate) new_blob: String,
    /// Lines that a text diff of the path adds, also for a file that git takes as binary.
    pub(crate) added: usize,
    pub(crate) removed: usize,
}

/// The one list of changed paths between two revisions. Both git outputs end every path with a
/// NUL byte, so neither of them quotes a path.
pub(crate) fn selection_changed_paths(
    root: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<SelectionChangedPath>, String> {
    let (base, head) = (revision_arg(base)?, revision_arg(head)?);
    let listing = |format: &[&str]| {
        // git can count other changed lines when it keeps context lines. The hunk checks compare
        // these counts with a patch that has none.
        let mut args = vec!["-c", "diff.context=0", "diff"];
        args.extend(format);
        args.extend(SELECTION_DIFF_FLAGS);
        args.extend([base, head, "--"]);
        git_bytes(root, &args).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    let raw = listing(&["--raw", "-z", "--no-abbrev"])?;
    let numstat = listing(&["--numstat", "-z", "--text"])?;
    // git writes `-` for both counts of a binary file.
    let counts: BTreeMap<&str, Option<(usize, usize)>> = numstat
        .split_terminator('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(3, '\t');
            let added = fields.next()?.parse::<usize>().ok();
            let removed = fields.next()?.parse::<usize>().ok();
            Some((fields.next()?, added.zip(removed)))
        })
        .collect();
    let mut changes = Vec::new();
    let mut fields = raw.split_terminator('\0');
    while let Some(header) = fields.next() {
        let parts: Vec<&str> = header.trim_start_matches(':').split(' ').collect();
        let (&[old_mode, new_mode, old_blob, new_blob, status], Some(path)) =
            (parts.as_slice(), fields.next())
        else {
            return Err(format!("git diff --raw gave an unknown record {header:?}"));
        };
        let (added, removed) = match counts.get(path) {
            Some(Some(counted)) => *counted,
            Some(None) => selection_binary_line_counts(root, base, head, path)?,
            None => return Err(format!("git diff --numstat gave no counts for {path}")),
        };
        changes.push(SelectionChangedPath {
            path: path.to_owned(),
            status: status.chars().next().unwrap_or_default(),
            old_mode: old_mode.to_owned(),
            new_mode: new_mode.to_owned(),
            old_blob: old_blob.to_owned(),
            new_blob: new_blob.to_owned(),
            added,
            removed,
        });
    }
    Ok(changes)
}

/// The added and removed lines of the text patch of one path.
fn selection_binary_line_counts(
    root: &Path,
    base: &str,
    head: &str,
    path: &str,
) -> Result<(usize, usize), String> {
    let pathspec = format!(":(top,literal){path}");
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
    args.extend([base, head, "--", pathspec.as_str()]);
    let patch = git_bytes(root, &args)?;
    let (mut added, mut removed, mut in_hunk) = (0, 0, false);
    for line in patch.split(|byte| *byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            in_hunk = false;
        } else if line.starts_with(b"@@ ") {
            in_hunk = true;
        } else if in_hunk {
            added += usize::from(line.starts_with(b"+"));
            removed += usize::from(line.starts_with(b"-"));
        }
    }
    Ok((added, removed))
}

fn changed_paths(root: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    Ok(selection_changed_paths(root, base, head)?
        .into_iter()
        .map(|change| change.path)
        .collect())
}

fn selection_cargo_metadata(directory: &Path) -> Result<serde_json::Value, String> {
    let output = Command::new("cargo")
        .current_dir(directory)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output();
    super::test_engine::testrun_capture_process(
        "metadata",
        "cargo metadata --no-deps --offline --format-version 1",
        &output,
    );
    let output = output.map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())
}

fn head_graph(root: &Path) -> Result<CargoImpactGraph, String> {
    cargo_tests::cargo_impact_graph(root, &selection_cargo_metadata(root)?)
}

/// Reads the base graph from a detached checkout that is removed before returning.
fn selection_base_graph(root: &Path, base: &str) -> Result<CargoImpactGraph, String> {
    // Two selections of one process can start in the same millisecond, so a counter keeps the
    // names apart.
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let checkout = std::env::temp_dir().join(format!(
        "gal-selection-base-{}-{}-{}",
        std::process::id(),
        super::test_engine::utc_rfc3339(std::time::SystemTime::now()).replace(':', "-"),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let checkout_text = checkout.to_string_lossy().into_owned();
    selection_git_text(
        root,
        &[
            "worktree",
            "add",
            "--detach",
            &checkout_text,
            revision_arg(base)?,
        ],
    )?;
    let graph = selection_cargo_metadata(&checkout)
        .and_then(|metadata| cargo_tests::cargo_impact_graph(&checkout, &metadata));
    let _ = selection_git_text(root, &["worktree", "remove", "--force", &checkout_text]);
    let _ = std::fs::remove_dir_all(&checkout);
    graph
}

/// Workspace packages that have a build script.
fn selection_build_script_packages(metadata: &serde_json::Value) -> BTreeSet<String> {
    metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| {
            package["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|target| {
                    target["kind"]
                        .as_array()
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "custom-build"))
                })
        })
        .filter_map(|package| package["name"].as_str().map(str::to_owned))
        .collect()
}

/// True when a workspace package has a build script, so a build can give a path an owner.
pub(crate) fn selection_has_build_scripts(root: &Path) -> bool {
    selection_cargo_metadata(root)
        .is_ok_and(|metadata| !selection_build_script_packages(&metadata).is_empty())
}

pub(crate) const SELECTION_EMPTY_AFTER_REMOVALS: &str = "empty required selection after removals";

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
pub(crate) fn selection_build_inputs_reclassify(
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
            if let Some(found) = super::test_engine_precheck::cfg_issue(root, &metadata, target) {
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
pub(crate) fn selection_prompt_base(body: &str) -> Option<String> {
    status_field(body, "Task Base Commit:")
}

/// The claims table of the plan of `prompt`, as a path of the repository.
pub(crate) fn selection_claims_path(prompt: &Path) -> String {
    format!(".dev/plans/{}.claims.md", plan_scope_key(prompt))
}

/// The text of the file `path` at the commit `head`, or none when that commit has no such file.
pub(crate) fn selection_claims_file(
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
pub(crate) struct ClaimsTables {
    /// True when the plan of the prompt has a table among them.
    pub(crate) own: bool,
    /// None of the rows when no plan has a table.
    pub(crate) scan: ClaimScan,
}

/// Reads every `.dev/plans/*.claims.md` of the commit `head`, because a branch that integrates
/// several plans registers each changed document line in the table of its plan. An error of another
/// table names that table, and an ID that two tables use is an error.
pub(crate) fn selection_claims_tables(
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
fn selection_claims_covers(path: &str) -> bool {
    path == "README.md"
        || (path.starts_with("docs/") && !path.starts_with("docs/i18n/") && path.ends_with(".md"))
}

/// The new or changed line numbers of each covered document between `base` and `head`.
pub(crate) fn selection_claims_changed_lines(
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
fn selection_claims_runs(unit: &SelectionUnit, package: &str, selector: &str, case: &str) -> bool {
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
pub(crate) fn selection_claims_extend(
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
    let reuse = super::test_evidence_query::query_case_reuse(root, Some(prompt), head, &cited);
    let missed: Vec<(String, String)> = cited
        .into_iter()
        .zip(reuse)
        .filter(|(_, reuse)| matches!(reuse, super::test_evidence_query::CaseReuse::Miss(_)))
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

fn looks_like_document(path: &str) -> bool {
    cargo_tests::is_document_path(path)
}

const SELECTION_DOC_UNITS_UNMATCHED: &str =
    "no-code-tests includes a path outside trusted documentation checks";

const SELECTION_DOC_UNITS_UNCONFIGURED: &str =
    "no-code-tests requires trusted documentation checks, and .dev/project.md has no \
     documentation config";

const SELECTION_DOC_UNITS_CHECKS_CHANGED: &str =
    "a change under tools/writing/ changes the documentation checks";

/// The start of every other detail that the documentation check units report.
const SELECTION_DOC_UNITS_REQUIRES: &str = "no-code-tests requires ";

/// True for an issue that the documentation check units of a diff report. A caller that selects
/// and runs the documentation checks itself leaves these out.
pub(crate) fn selection_doc_units_issue(issue: &Issue) -> bool {
    issue.kind == IssueKind::ScopeGap
        && issue.unit_id.is_none()
        && issue.path.is_none()
        && issue.detail.as_deref().is_some_and(|detail| {
            detail == SELECTION_DOC_UNITS_UNMATCHED
                || detail == SELECTION_DOC_UNITS_CHECKS_CHANGED
                || detail.starts_with(SELECTION_DOC_UNITS_REQUIRES)
        })
}

/// True for the scope gap of a diff whose changed paths select no target.
pub(crate) fn selection_empty_after_removals_issue(issue: &Issue) -> bool {
    issue.kind == IssueKind::ScopeGap
        && issue.unit_id.is_none()
        && issue.detail.as_deref() == Some(SELECTION_EMPTY_AFTER_REMOVALS)
}

/// True when the checkout, `base`, `head` or the merge base of `head` with the integration
/// branch declares a documentation config in `.dev/project.md`, valid or not. A config that was
/// removed, even before `base`, therefore still counts, and so does a file, an authoritative
/// check block or an integration branch declaration that cannot be read.
fn selection_doc_config_declared(root: &Path, body: &str, base: &str, head: &str) -> bool {
    let declares = |project: &str| {
        let Some((_, after)) = project.split_once("<!-- gal:authoritative-check -->") else {
            return false;
        };
        after
            .split_once("```json")
            .and_then(|(_, rest)| rest.split_once("```"))
            .and_then(|(json, _)| serde_json::from_str::<serde_json::Value>(json).ok())
            .is_none_or(|value| value.get("documentation").is_some())
    };
    let checkout = match std::fs::read_to_string(root.join(".dev/project.md")) {
        Ok(project) => declares(&project),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    if checkout {
        return true;
    }
    let merge_base = match super::integration_branch::declared(body) {
        Ok(branch) => super::integration_branch::common_base(root, &branch, head),
        Err(_) => return true,
    };
    let declared_at = |revision: &str| {
        selection_git_text(root, &["show", &format!("{revision}:.dev/project.md")])
            .is_ok_and(|project| declares(&project))
    };
    declared_at(base) || declared_at(head) || merge_base.as_deref().is_some_and(declared_at)
}

/// Adds the documentation check units for the document paths of a diff. When the diff selected
/// other units, a repository without a documentation config and a document path that matches
/// nothing in `documentation.paths` add no unit and no issue. When `nothing_else_selected` is
/// set, every error is a scope-gap. A document path that no documentation check reads gets a
/// no-tests note, unless such an error scope-gap stands for it.
fn selection_doc_units_extend(
    selection: &mut Selection,
    root: &Path,
    body: &str,
    range: (&str, &str),
    documents: &[String],
    nothing_else_selected: bool,
) {
    if documents.is_empty() {
        return;
    }
    // The documents that no documentation check reads.
    let mut unread: Vec<&String> = Vec::new();
    match doc_units(root, body, range.0, range.1, documents) {
        Ok((units, checked)) => {
            unread.extend(documents.iter().filter(|path| !checked.contains(path)));
            for path in checked {
                for unit in &units {
                    selection
                        .ledger
                        .selection_ledger_unit(&selection_path_key(path), &unit.command);
                }
            }
            selection.units.extend(units);
        }
        Err(error)
            if !nothing_else_selected
                && [
                    SELECTION_DOC_UNITS_UNMATCHED,
                    SELECTION_DOC_UNITS_UNCONFIGURED,
                ]
                .contains(&error.as_str()) =>
        {
            unread.extend(documents);
        }
        Err(error) => {
            for path in documents {
                selection
                    .ledger
                    .selection_ledger_named(&selection_path_key(path));
            }
            selection.issues.push(gap(error));
        }
    }
    for path in unread {
        // A test of a Cargo target, or an issue, can already stand for the path.
        let reader = if selection.ledger.selection_ledger_disposed(path) {
            "no documentation check"
        } else {
            "no documentation check and no test"
        };
        selection
            .ledger
            .selection_ledger_noted(&selection_path_key(path));
        selection_note_no_tests(
            &mut selection.notes,
            path,
            &format!("ledger: {reader} reads {path}"),
        );
    }
}

/// The full suite for a trigger change, plus the documentation check units of the same diff.
fn selection_doc_units_full_suite(
    root: &Path,
    body: &str,
    range: (&str, &str),
    graph: &CargoImpactGraph,
    changes: &[String],
    trigger: &str,
) -> Selection {
    let mut selection = Selection::default();
    selection.units = affected_units(graph, &CargoImpactSelection::empty(), Some(trigger));
    // The full suite covers every changed path.
    for path in changes {
        for unit in &selection.units {
            selection
                .ledger
                .selection_ledger_unit(&selection_path_key(path), &unit.command);
        }
    }
    let documents: Vec<String> = changes
        .iter()
        .filter(|path| looks_like_document(path))
        .cloned()
        .collect();
    let nothing_else_selected = selection.units.is_empty();
    selection_doc_units_extend(
        &mut selection,
        root,
        body,
        range,
        &documents,
        nothing_else_selected,
    );
    selection
}

/// Trusted documentation checks as command units, for a diff that contains documentation paths.
/// Other paths of the diff keep their own selection. It also returns the documents that the
/// checks read. A change under `tools/writing/`, a missing
/// documentation config or a documentation policy that is not trusted gives an error and no unit.
pub(crate) fn doc_units<'a>(
    root: &Path,
    body: &str,
    base: &str,
    head: &str,
    documents: &'a [String],
) -> Result<(Vec<SelectionUnit>, Vec<&'a String>), String> {
    let checks_changed = changed_paths(root, base, head)?
        .iter()
        .any(|path| path.starts_with("tools/writing/"));
    if !selection_doc_config_declared(root, body, base, head) {
        return Err(if checks_changed {
            SELECTION_DOC_UNITS_CHECKS_CHANGED
        } else {
            SELECTION_DOC_UNITS_UNCONFIGURED
        }
        .into());
    }
    let branch = super::integration_branch::declared(body).map_err(|error| {
        format!("no-code-tests requires a declared integration branch: {error}")
    })?;
    let config =
        super::documentation_verification::trusted_documentation_config(root, &branch, true)
            .ok_or("no-code-tests requires trusted documentation checks")?;
    if checks_changed {
        return Err(SELECTION_DOC_UNITS_CHECKS_CHANGED.into());
    }
    let checked: Vec<&String> = documents
        .iter()
        .filter(|path| {
            config.paths.iter().any(|scope| {
                super::documentation_verification::documentation_path_matches(scope, path)
            })
        })
        .collect();
    if checked.is_empty() {
        return Err(SELECTION_DOC_UNITS_UNMATCHED.into());
    }
    let units = config
        .commands
        .iter()
        .map(|command| SelectionUnit {
            id: String::new(),
            kind: UnitKind::Command,
            package: None,
            selector: String::new(),
            filter: None,
            harness: Vec::new(),
            command: command.join(" "),
            bound_commit: None,
            reason: "trusted documentation check for a diff with documentation paths".into(),
        })
        .collect();
    Ok((units, checked))
}

/// Units for one base to head diff under the task rules. Source files select by function, other
/// changed inputs select by Cargo target, and documentation paths add trusted commands.
/// `selected_earlier` says that the caller already selected a unit, such as a declared or a
/// baseline one. `candidates` goes to `select_from_changes`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn select_code_changes(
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
fn selection_code_beside_claims(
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
fn selection_toolchain_path(path: &str) -> bool {
    matches!(
        path,
        "Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml"
    ) || path.starts_with(".cargo/")
}

/// Every literal `include_str!`, `include_bytes!` and `include!` of a Rust input of `graph`, by
/// the included path. A site is the reading file, its 1-based line and the text of that line. A
/// macro that a comment hides counts for nothing. One inside a string counts, as it does in the
/// impact graph, so a test fixture only over-selects.
fn selection_read_sites(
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
struct SelectionConstItem {
    name: String,
    /// True for any `pub` form, so a user can sit outside the file.
    public: bool,
    /// The 1-based first and last line of the item.
    first: usize,
    last: usize,
}

/// The module-level `const` or `static` item that the include macro on `line` of `file` sits in.
/// `None` when the macro is in a function, an `impl`, an attribute or another kind of item.
fn selection_const_reader(root: &Path, file: &str, line: usize) -> Option<SelectionConstItem> {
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
type SelectionConstUsers = (Vec<(String, usize, String)>, bool);

/// The 1-based lines of the functions, and of the module-level code, that use the name of `item`,
/// with the text of each line, and whether that list is complete. A use outside every function is
/// no user that a test can follow, so it makes the list incomplete. `None` when the source scan
/// cannot list the users at all: a file outside the module map, a file that another file includes
/// as text, or an include with no literal path.
fn selection_const_users(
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
        for line in selection_name_uses(source, &word, |_| false, |_, _| false) {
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
fn selection_in_function(root: &Path, file: &str, line: usize) -> bool {
    std::fs::read_to_string(root.join(file))
        .is_ok_and(|text| !selection_enclosing(&parse_source(&text).defs, line).is_empty())
}

/// The units, issues and ledger entries that the impact selection of `paths` gives, which widens
/// to the owner targets of each path. Only the task and failures modes come here, so no binary
/// brings test targets.
fn selection_impact_others(
    selection: &mut Selection,
    graphs: (&CargoImpactGraph, &CargoImpactGraph),
    paths: &[String],
    declared: &[CargoTestCommand],
) {
    let (graph, base_graph) = graphs;
    let impact = cargo_tests::select_cargo_impact_reaching(base_graph, graph, paths, false);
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
fn selection_narrow_others(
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

/// Every target of the head graph when `trigger` fired, else the required targets.
pub(crate) fn affected_units(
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

// ---------------------------------------------------------------------------------------------
// Previous failure records
// ---------------------------------------------------------------------------------------------

/// What a failures run takes from the record of an earlier run.
#[derive(Debug, Default)]
pub(crate) struct SelectionPrevious {
    /// The units to run again. No issue removes one of them.
    pub(crate) reruns: Vec<SelectionUnit>,
    pub(crate) issues: Vec<Issue>,
    /// Paths of earlier issues, which the ledger of this run decides again.
    carried: BTreeSet<String>,
    /// True when an earlier issue names no unit, so only a head build can decide it again.
    build_head: bool,
}

/// An issue of an earlier record under the id of one of its units or of a part of that unit.
struct SelectionPreviousIssue<'a> {
    unit_id: &'a str,
    symbol: Option<&'a str>,
}

/// Reads the record of an earlier run and decides its units and issues again. The record has to
/// sit in the test-runs directory of the scope of `prompt`, use schema 1, name `prompt` and end
/// at `base`. Each failed check is an issue. A record outside every test-runs directory under
/// `.dev/pipeline` is not read. The result is an error when it holds an issue, and the error
/// carries the same outcome, so no issue removes a rerun. The pipeline retry runs in task mode
/// for such a record.
pub(crate) fn previous_failures(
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

fn selection_previous_decide(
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
        found.reruns.extend(selection_previous_reruns(
            entry,
            ran,
            issues,
            shared || ran.is_empty(),
        ));
    }
    found
}

/// True when the run of `record` stopped before its selection decided the change of its diff: it
/// has stages and none is the selection, or a scope gap or an unclassified path names no unit and no
/// file of the repository. A record without a stages field counts as complete.
pub(crate) fn previous_record_incomplete(root: &Path, record: &serde_json::Value) -> bool {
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
pub(crate) enum PreviousHeadError {
    /// The record cannot be read, or it is no JSON object. Holds the reason.
    Unreadable(String),
    /// The record has no head.
    NoHead,
    /// The earlier run stopped before its selection, so its failures are not all known.
    Incomplete,
}

/// The head that the record `previous` ended at, the only start that a failures run can have.
/// The path rule is that of `previous_failures`.
pub(crate) fn previous_record_head(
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
fn selection_previous_record(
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
    let in_scope = under(super::test_engine::run_dir_for(root, prompt, ""));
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
fn selection_previous_checks(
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
fn selection_listing_id(id: &str) -> bool {
    id.strip_prefix("list-")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// The id of the entry that `id` names. A split case unit or an expanded baseline part carries
/// one or more trailing `-<digits>` suffixes on the id of the original selection unit.
pub(crate) fn selection_previous_owner<'a>(
    entries: &'a [SelectionUnit],
    id: &str,
) -> Option<&'a str> {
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
pub(crate) fn failed_selection_units(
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

fn selection_previous_unmatched(issues: &mut Vec<Issue>, id: &str) {
    selection_problem_once(
        issues,
        format!("previous failed unit {id:?} has no selection entry"),
    );
}

/// What of `entry` runs again: the whole unit when `whole` is set or something stands for all of
/// it, else the cases that failed or that an issue names, which can be none.
fn selection_previous_reruns(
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
fn selection_previous_path(root: &Path, path: &str) -> Option<String> {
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
fn selection_commit(root: &Path, revision: &str) -> Option<String> {
    let commit = format!("{}^{{commit}}", revision_arg(revision).ok()?);
    selection_git_text(root, &["rev-parse", "--verify", "--quiet", &commit])
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// True when a recorded unit result is neither passed nor skipped.
fn selection_result_unfinished(result: &serde_json::Value) -> bool {
    selection_status_unfinished(result["status"].as_str().unwrap_or_default())
}

/// True when a unit status is neither passed nor skipped.
fn selection_status_unfinished(status: &str) -> bool {
    !matches!(status, "passed" | "skipped")
}

/// The exact case name that a recorded unit result ran, if the record holds one.
fn selection_result_case(unit: &serde_json::Value) -> Option<&str> {
    unit["case"].as_str().filter(|case| !case.is_empty())
}

/// Adds one scope-gap for `detail`, unless that gap is already listed.
fn selection_problem_once(problems: &mut Vec<Issue>, detail: String) {
    if !problems
        .iter()
        .any(|known| known.detail.as_deref() == Some(detail.as_str()))
    {
        problems.push(gap(detail));
    }
}

/// Reason prefix of a unit that runs again because it failed in the previous record.
const SELECTION_PREVIOUS_REASON: &str = "previous failure ";

/// Reason prefix of a unit that `previous_failures` narrowed to one recorded case.
const SELECTION_PREVIOUS_CASE: &str = "previous failed case ";

/// True when `target` is of a kind, and a name, that `selector` names.
fn selection_selector_matches(selector: &str, target: &CargoTestTarget) -> bool {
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
fn selection_case_reruns(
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

/// Splits previous failures into those that still exist at head and one scope-gap per deleted
/// or renamed failure.
pub(crate) fn retain_existing(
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
fn filter_exists(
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

// ---------------------------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------------------------

fn task_block(body: &str, task: &str) -> Option<String> {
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

fn status_field(body: &str, field: &str) -> Option<String> {
    body.split_once("## Status")?
        .1
        .lines()
        .find_map(|line| line.trim().strip_prefix(field))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn dedupe(units: Vec<SelectionUnit>) -> Vec<SelectionUnit> {
    let mut seen = BTreeSet::new();
    units
        .into_iter()
        .filter(|unit| seen.insert((unit.kind == UnitKind::Baseline, unit.command.clone())))
        .collect()
}

/// The command of a unit without its filter and harness flags.
fn selection_build_part(unit: &SelectionUnit) -> &str {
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
fn selection_covers_declared(wider: &SelectionUnit, declared: &SelectionUnit) -> bool {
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
fn selection_declared_has_test(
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
fn selection_certain_test(root: &Path, head: &str, target_root: &str, filter: &str) -> bool {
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
fn selection_merge_declared(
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
fn selection_declared_runs_exact(declared: &SelectionUnit, exact: &SelectionUnit) -> bool {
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
pub(crate) fn run_selection(request: &SelectionRequest) -> Selection {
    run_selection_with_claims(request, &[])
}

/// `run_selection` for a branch with several plans. The affected route also leaves out the claims
/// tables in `extra_claims`, which are repository paths, like the one of the request prompt.
pub(crate) fn run_selection_with_claims(
    request: &SelectionRequest,
    extra_claims: &[PathBuf],
) -> Selection {
    let selection = match request.mode {
        RunMode::Task => select_task_mode(request),
        RunMode::Affected => select_affected(request, extra_claims),
        RunMode::Failures => select_failures(request),
    };
    let mut selection = selection_finish(request, selection);
    if selection.selection_base.is_none() {
        selection.selection_base = selection_requested_base(request);
    }
    selection
}

/// Closes the ledger of a mode selection, then merges and numbers its units.
fn selection_finish(request: &SelectionRequest, mut selection: Selection) -> Selection {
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
pub(crate) fn selection_stopped(request: &SelectionRequest) -> Selection {
    Selection {
        selection_base: selection_requested_base(request),
        ..Selection::default()
    }
}

/// The base that the diff of `request` starts at unless an earlier record widens it: the Task
/// Base Commit in task mode, else the base option.
fn selection_requested_base(request: &SelectionRequest) -> Option<String> {
    if request.mode != RunMode::Task {
        return request.base.map(str::to_owned);
    }
    let body = prompt_body(request).ok()?;
    selection_commit(request.root, &status_field(&body, "Task Base Commit:")?)
}

fn prompt_body(request: &SelectionRequest) -> Result<String, String> {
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

fn select_task_mode(request: &SelectionRequest) -> Selection {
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
    selection_unreadable_extend(&mut selection, request.root, &base, head);
    match head_graph(request.root) {
        Ok(graph) => {
            let selected_earlier = !selection.units.is_empty();
            let code = selection_code_beside_claims(
                request.root,
                &graph,
                (&base, head),
                &body,
                &declared,
                selected_earlier,
                false,
                true,
                request.prompt.map(selection_claims_path).as_deref(),
            );
            selection.selection_absorb(code);
        }
        Err(error) => selection.issues.push(gap(error)),
    }
    selection
}

fn select_affected(request: &SelectionRequest, extra_claims: &[PathBuf]) -> Selection {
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
    if let Some(trigger) = super::finalize_scope::full_suite_trigger(&changes) {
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

fn select_failures(request: &SelectionRequest) -> Selection {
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
    selection_failures_of(request, requested, head, found, false)
}

/// The finished failures selection from `base` to `head` over the units `failed` of an earlier
/// run, for a caller that holds no run record. `candidates` goes to `select_from_changes`.
#[cfg_attr(not(test), allow(dead_code))] // finalize and quickfix call it
pub(crate) fn select_failures_from(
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
fn selection_failures_of(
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
fn selection_previous_paths(selection: &mut Selection, paths: &BTreeSet<String>) {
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
fn selection_compile_unchanged_paths(
    root: &Path,
    base: &str,
    head: &str,
) -> Result<Option<Vec<String>>, String> {
    let tree = |commit: &str| {
        super::test_engine_build::ebuild_compile_tree(
            root,
            super::test_engine_build::TreeSource::Commit(revision_arg(commit)?),
        )
    };
    if tree(base)? != tree(head)? {
        return Ok(None);
    }
    changed_paths(root, base, head).map(Some)
}

/// The Acceptance commands that a task block declares.
fn selection_acceptance(block: &str, issues: &mut Vec<Issue>) -> Vec<CargoTestCommand> {
    cargo_tests::parse_acceptance(&cargo_tests::task_commands(block, "Acceptance")).unwrap_or_else(
        |error| {
            issues.push(gap(format!("Acceptance: {error}")));
            Vec::new()
        },
    )
}

/// Adds the units of the declared Acceptance commands, and the issues for the parts not run.
fn selection_declared_extend(selection: &mut Selection, declared: &[CargoTestCommand]) {
    let (units, issues) = cargo_tests::declared_units(declared);
    selection.units.extend(units);
    selection
        .issues
        .extend(issues.iter().map(|text| issue_from_text(text)));
}

/// Rejects a unit id that could escape a run directory when used as a path component.
pub(crate) fn unit_id_is_path_safe(id: &str) -> bool {
    !id.is_empty()
        && id != ".."
        && id != "."
        && !id.contains("..")
        && !id.contains(['/', '\\', ':'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// The units and issues of one scan.
    fn selection_pair(
        root: &Path,
        graph: &CargoImpactGraph,
        changes: &[FileChange],
        option_source: &[CargoTestCommand],
    ) -> (Vec<SelectionUnit>, Vec<Issue>) {
        let (units, issues, _, _) = select_from_changes(root, graph, changes, option_source, false);
        (units, issues)
    }

    /// The items that one scan leaves open, and the commands of its units. The ledger close of the
    /// task mode must add one note per open item and no unit or issue.
    fn selection_closed(
        root: &Path,
        graph: &CargoImpactGraph,
        changes: &[FileChange],
    ) -> (Vec<String>, Vec<String>) {
        let (units, issues, ledger, _) = select_from_changes(root, graph, changes, &[], false);
        let mut selection = Selection {
            units,
            issues,
            ledger,
            ..Selection::default()
        };
        let open = selection_open_items(&selection.ledger);
        let before = (
            selection_commands_of(&selection.units),
            selection.issues.len(),
        );
        selection_ledger_close(&mut selection, RunMode::Task, graph, graph);
        let after = (
            selection_commands_of(&selection.units),
            selection.issues.len(),
        );
        assert_eq!(after, before, "{open:?}");
        assert_eq!(selection.notes.len(), open.len(), "{open:?}");
        assert!(
            selection
                .notes
                .iter()
                .all(|note| note.detail.starts_with("ledger: ")),
            "{selection:?}"
        );
        (open, after.0)
    }

    /// `selection_closed` for one hunk text of `path`, whose new text is `text`.
    fn selection_closed_hunk(
        fixture: &(TempDir, CargoImpactGraph),
        path: &str,
        text: &str,
        hunk: &str,
    ) -> (Vec<String>, Vec<String>) {
        let changes = selection_change_of(path, &selection_preimage(text, hunk), hunk);
        selection_closed(fixture.0.path(), &fixture.1, &changes)
    }

    fn selection_open_items(ledger: &SelectionLedger) -> Vec<String> {
        ledger
            .selection_ledger_open()
            .into_iter()
            .map(|(path, item)| match item {
                SelectionItem::Path => path,
                SelectionItem::Function(name) => format!("{path} fn {name}"),
                SelectionItem::ModuleLevel(line) => format!("{path} line {line}"),
                SelectionItem::MacroLine(line) => format!("{path} macro line {line}"),
            })
            .collect()
    }

    /// An open function item as `selection_open_items` writes it.
    fn selection_item_of(path: &str, name: &str) -> String {
        format!("{path} {}{} {name}", "f", "n")
    }

    fn selection_commands_of(units: &[SelectionUnit]) -> Vec<String> {
        units.iter().map(|unit| unit.command.clone()).collect()
    }

    fn alpha_target() -> CargoTestTarget {
        CargoTestTarget {
            package: "alpha".into(),
            kind: "lib".into(),
            name: "alpha".into(),
        }
    }

    fn selection_fixture(files: &[(&str, &str)]) -> (TempDir, CargoImpactGraph) {
        let dir = TempDir::new().unwrap();
        let mut graph = CargoImpactGraph::default();
        let target = alpha_target();
        graph.targets.insert(target.clone());
        graph
            .target_roots
            .insert(target.clone(), "src/lib.rs".to_owned());
        for (path, text) in files {
            let full = dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
            graph
                .inputs
                .entry((*path).to_owned())
                .or_default()
                .insert(target.clone());
        }
        (dir, graph)
    }

    const LIB: &str = "mod a;\nmod b;\nmod c;\n";
    const MODULE_A: &str = "pub fn alpha() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a_case() {}\n}\n";
    const MODULE_B: &str = "pub fn beta() -> u32 {\n    crate::a::alpha() + 1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn b_case() {}\n}\n";
    const MODULE_C: &str = "pub fn gamma() -> u32 {\n    3\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn c_case() {}\n}\n";

    fn three_modules() -> (TempDir, CargoImpactGraph) {
        selection_fixture(&[
            ("src/lib.rs", LIB),
            ("src/a.rs", MODULE_A),
            ("src/b.rs", MODULE_B),
            ("src/c.rs", MODULE_C),
        ])
    }

    fn filters(units: &[SelectionUnit]) -> Vec<String> {
        units
            .iter()
            .map(|unit| unit.filter.clone().unwrap_or_default())
            .collect()
    }

    const SELECTION_NARROW_MANIFEST: &str =
        "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n";

    /// A reader of the template, a caller of the reader and a module that has nothing to do
    /// with it, each with one test.
    fn selection_narrow_files(template_include: &str) -> Vec<(String, String)> {
        let reader = format!(
            "pub(crate) {}",
            selection_case_fn("a_reader", &format!("    {template_include}\n"))
        );
        let caller = format!(
            "{}{}",
            selection_open_fn("b_caller", "    crate::a::a_reader().len() as u32\n"),
            selection_case_module(&[("#[test]", "b_case")])
        );
        let other = format!(
            "{}{}",
            selection_open_fn("c_value", "    3\n"),
            selection_case_module(&[("#[test]", "c_case")])
        );
        let reader = format!(
            "{reader}{}",
            selection_case_module(&[("#[test]", "a_case")])
        );
        [
            ("Cargo.toml", SELECTION_NARROW_MANIFEST),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\n"),
            ("src/a.rs", reader.as_str()),
            ("src/b.rs", caller.as_str()),
            ("src/c.rs", other.as_str()),
            ("templates/t.txt", "one\n"),
        ]
        .map(|(path, text)| (path.to_owned(), text.to_owned()))
        .to_vec()
    }

    /// A repository with `base_files` in its first commit and `edits` in its second, where an
    /// edit of `None` removes the file. Returns it with the graph of the head, the base and the
    /// head.
    fn selection_narrow_repo(
        base_files: &[(String, String)],
        edits: &[(&str, Option<&str>)],
    ) -> (TempDir, CargoImpactGraph, String, String) {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        for (path, text) in base_files {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        selection_ledger_git(root, &config, &["init", "-q"]);
        selection_ledger_git(root, &config, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        selection_ledger_git(root, &config, &["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        // The trusted documentation config comes from `main`, so the edits go on a branch.
        selection_ledger_git(root, &config, &["checkout", "-q", "-b", "feature"]);
        for (path, text) in edits {
            let full = root.join(path);
            match text {
                Some(text) => {
                    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                    std::fs::write(full, text).unwrap();
                }
                None => std::fs::remove_file(full).unwrap(),
            }
        }
        selection_ledger_git(root, &config, &["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let graph = head_graph(root).unwrap();
        (repo, graph, base, head)
    }

    fn selection_narrow(
        repo: &TempDir,
        graph: &CargoImpactGraph,
        range: (&str, &str),
    ) -> Selection {
        select_code_changes(
            repo.path(),
            graph,
            range.0,
            range.1,
            "",
            &[],
            false,
            false,
            true,
        )
    }

    fn selection_finalize_notes(selection: &Selection) -> Vec<&str> {
        selection
            .notes
            .iter()
            .filter(|note| note.detail.starts_with("finalize:"))
            .map(|note| note.path.as_str())
            .collect()
    }

    // The fixtures below escape the `!` of an include macro in their source literals. A
    // literal that spells the macro name, the `!`, the parenthesis and then an escaped quote
    // reads as a dynamic include of this file, and the impact selection then cannot classify
    // any path without a Cargo owner.

    #[test]
    fn selection_narrow_reader_function_only() {
        let (repo, graph, base, head) = selection_narrow_repo(
            &selection_narrow_files("include_str\x21(\"../templates/t.txt\")"),
            &[("templates/t.txt", Some("two\n"))],
        );
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(filters(&selection.units), ["a::", "b::"], "{selection:?}");
        assert!(selection.units.iter().all(|unit| unit.selector == "--lib"));
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_included_path_has_no_ledger_note() {
        let (repo, graph, base, head) = selection_narrow_repo(
            &selection_narrow_files("include_str\x21(\"../templates/t.txt\")"),
            &[("templates/t.txt", Some("two\n"))],
        );
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        let key = selection_path_key("templates/t.txt");
        // The path is closed by the units of its readers, not by a note and not by the package.
        assert_eq!(filters(&selection.units), ["a::", "b::"], "{selection:?}");
        assert!(
            selection
                .ledger
                .selection_ledger_disposed("templates/t.txt"),
            "{selection:?}"
        );
        assert!(
            !selection.ledger.selection_ledger_open().contains(&key),
            "{selection:?}"
        );
        assert!(selection.notes.is_empty(), "{:?}", selection.notes);
    }

    #[test]
    fn selection_narrow_commented_include_is_no_reader() {
        // The graph still counts the include as an input, but no function reads the file.
        let (repo, graph, base, head) = selection_narrow_repo(
            &selection_narrow_files("// include_str\x21(\"../templates/t.txt\")\n    \"x\""),
            &[("templates/t.txt", Some("two\n"))],
        );
        assert!(graph.inputs.contains_key("templates/t.txt"));
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        assert!(selection.units.is_empty(), "{selection:?}");
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(
            selection_finalize_notes(&selection),
            ["templates/t.txt"],
            "{selection:?}"
        );
        let detail = &selection.notes[0].detail;
        assert!(
            detail.contains("the first finalize round selects it"),
            "{detail}"
        );
    }

    #[test]
    fn selection_narrow_failures_with_task_matches_task() {
        let (repo, graph, base, head) = selection_narrow_repo(
            &selection_narrow_files("include_str\x21(\"../templates/t.txt\")"),
            &[("templates/t.txt", Some("two\n"))],
        );
        let task = selection_narrow(&repo, &graph, (&base, &head));
        let request = |task| SelectionRequest {
            root: repo.path(),
            mode: RunMode::Failures,
            prompt: None,
            task,
            base: Some(&base),
            head: Some(&head),
            previous: None,
        };
        let with_task = selection_failures_of(
            &request(Some("alpha")),
            &base,
            &head,
            SelectionPrevious::default(),
            false,
        );
        // Without a prompt the only issue is the missing task block, which this check ignores.
        assert!(
            with_task.issues.iter().all(|issue| issue
                .detail
                .as_deref()
                .is_some_and(|detail| detail.ends_with("has no block in the prompt"))),
            "{with_task:?}"
        );
        assert_eq!(
            selection_commands_of(&with_task.units),
            selection_commands_of(&task.units)
        );
        assert_eq!(filters(&with_task.units), ["a::", "b::"]);
    }

    #[test]
    fn selection_narrow_cargo_lock_deferred() {
        // The graph is read before the toolchain files exist, so cargo does not see them.
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        for (path, text) in selection_narrow_files("include_str\x21(\"../templates/t.txt\")") {
            write(&path, &text);
        }
        selection_ledger_git(root, &config, &["init", "-q"]);
        selection_ledger_git(root, &config, &["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        let graph = head_graph(root).unwrap();
        let paths = [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain",
            "rust-toolchain.toml",
            ".cargo/config.toml",
        ];
        write(
            "Cargo.toml",
            &format!("{SELECTION_NARROW_MANIFEST}# edit\n"),
        );
        for path in &paths[1..] {
            write(path, "# edit\n");
        }
        selection_ledger_git(root, &config, &["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        assert!(selection.units.is_empty(), "{selection:?}");
        assert!(selection.issues.is_empty(), "{selection:?}");
        for path in paths {
            let notes: Vec<&Note> = selection
                .notes
                .iter()
                .filter(|note| note.path == path)
                .collect();
            assert_eq!(notes.len(), 1, "{path}: {selection:?}");
            assert_eq!(notes[0].kind, NoteKind::NoTests, "{path}");
            assert!(notes[0].detail.starts_with("finalize:"), "{path}");
            assert!(notes[0].detail.contains(path), "{path}");
        }
        assert!(
            selection.ledger.selection_ledger_open().is_empty(),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_mixed_unowned_path_has_one_issue() {
        let (repo, graph, base, head) = selection_narrow_repo(
            &selection_narrow_files("include_str\x21(\"../templates/t.txt\")"),
            &[
                ("templates/t.txt", Some("two\n")),
                ("scripts/run.sh", Some("echo hi\n")),
            ],
        );
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        assert_eq!(filters(&selection.units), ["a::", "b::"], "{selection:?}");
        let rows: Vec<_> = selection_issue_rows(&selection.issues)
            .into_iter()
            .map(|row| (row.0, row.1))
            .collect();
        assert_eq!(
            rows,
            [(
                IssueKind::UnclassifiedPath,
                Some("scripts/run.sh".to_owned())
            )],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_partial_reader_coverage_defers_the_path() {
        // `a_reader` has a test and `d_untested` has neither a test nor a tested caller.
        let mut files = selection_narrow_files("include_str\x21(\"../templates/t.txt\")");
        for file in &mut files {
            if file.0 == "src/lib.rs" {
                file.1 = "mod a;\nmod b;\nmod c;\nmod d;\n".to_owned();
            }
        }
        files.push((
            "src/d.rs".to_owned(),
            selection_open_fn(
                "d_untested",
                "    include_str\x21(\"../templates/t.txt\").len() as u32\n",
            ),
        ));
        let (repo, graph, base, head) =
            selection_narrow_repo(&files, &[("templates/t.txt", Some("two\n"))]);
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        assert!(selection.issues.is_empty(), "{selection:?}");
        // The tested reader keeps its units, and the path still waits for the first finalize
        // round, with one note, because one reader has no test.
        assert_eq!(filters(&selection.units), ["a::", "b::"], "{selection:?}");
        assert_eq!(
            selection_finalize_notes(&selection),
            ["templates/t.txt"],
            "{selection:?}"
        );
    }

    /// A package of module `a` with `a_source`, a module `b` that has one test, and the template.
    fn selection_const_files(a_source: &str) -> Vec<(String, String)> {
        let other = format!(
            "{}{}",
            selection_open_fn("b_value", "    3\n"),
            selection_case_module(&[("#[test]", "b_case")])
        );
        [
            ("Cargo.toml", SELECTION_NARROW_MANIFEST),
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", a_source),
            ("src/b.rs", other.as_str()),
            ("templates/t.txt", "one\n"),
        ]
        .map(|(path, text)| (path.to_owned(), text.to_owned()))
        .to_vec()
    }

    /// A test of `b` that uses the const `T` of module `a`.
    const SELECTION_CONST_USER_TEST: &str = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn b_case() {\n        assert!(!crate::a::T.is_empty());\n    }\n}\n";

    /// The files of `selection_const_files` with `b_source` as module `b`.
    fn selection_const_pair(a_source: &str, b_source: &str) -> Vec<(String, String)> {
        let mut files = selection_const_files(a_source);
        for file in &mut files {
            if file.0 == "src/b.rs" {
                file.1 = b_source.to_owned();
            }
        }
        files
    }

    fn selection_const_run(files: &[(String, String)]) -> (Selection, CargoImpactGraph) {
        let (repo, graph, base, head) =
            selection_narrow_repo(files, &[("templates/t.txt", Some("two\n"))]);
        (selection_narrow(&repo, &graph, (&base, &head)), graph)
    }

    #[test]
    fn selection_const_item_of_a_macro_in_each_position() {
        let item = |text: &str, line: usize| {
            let dir = TempDir::new().unwrap();
            std::fs::write(dir.path().join("x.rs"), text).unwrap();
            selection_const_reader(dir.path(), "x.rs", line)
                .map(|item| (item.name, item.public, item.first, item.last))
        };
        let read = "include_str\x21(\"t\")";
        assert_eq!(
            item(&format!("const T: &str = {read};\n"), 1),
            Some(("T".to_owned(), false, 1, 1))
        );
        assert_eq!(
            item(
                &format!("#[allow(x)]\npub static mut S: &str =\n    {read};\n"),
                3
            ),
            Some(("S".to_owned(), true, 2, 3))
        );
        assert_eq!(
            item(&format!("mod m {{\n    const T: &str = {read};\n}}\n"), 2),
            Some(("T".to_owned(), false, 2, 2))
        );
        // A function, an `impl` block, an attribute and a value of another item are no reader.
        assert_eq!(
            item(&format!("fn f() {{\n    let t = {read};\n}}\n"), 2),
            None
        );
        assert_eq!(
            item(&format!("impl X {{\n    const T: &str = {read};\n}}\n"), 2),
            None
        );
        assert_eq!(item(&format!("#![doc = {read}]\n"), 1), None);
        assert_eq!(
            item(&format!("#[doc = {read}]\nconst T: u8 = 1;\n"), 1),
            None
        );
        assert_eq!(
            item(
                &format!("fn f(a: &str) {{}}\nstatic X: &str = {read};\n"),
                2
            )
            .map(|i| i.0),
            Some("X".to_owned())
        );
    }

    #[test]
    fn selection_narrow_const_used_by_test() {
        // Module `a` holds the const and no test, so only the user in `b` can select a test.
        let (selection, _) = selection_const_run(&selection_const_pair(
            "pub(crate) const T: &str = include_str\x21(\"../templates/t.txt\");\n",
            SELECTION_CONST_USER_TEST,
        ));
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(filters(&selection.units), ["b::"], "{selection:?}");
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_used_by_helper() {
        // The helper in `b` uses the const of `a`, which has no test. Module `c` calls the helper.
        let b = format!(
            "{}{}",
            selection_open_fn("b_helper", "    crate::a::T.len() as u32\n"),
            selection_case_module(&[("#[test]", "b_case")])
        );
        let c = format!(
            "{}{}",
            selection_open_fn("c_value", "    crate::b::b_helper()\n"),
            selection_case_module(&[("#[test]", "c_case")])
        );
        let mut files = selection_const_pair(
            "pub(crate) const T: &str = include_str\x21(\"../templates/t.txt\");\n",
            &b,
        );
        for file in &mut files {
            if file.0 == "src/lib.rs" {
                file.1 = "mod a;\nmod b;\nmod c;\n".to_owned();
            }
        }
        files.push(("src/c.rs".to_owned(), c));
        let (selection, _) = selection_const_run(&files);
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(filters(&selection.units), ["b::", "c::"], "{selection:?}");
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_empty_scan_in_integration_target() {
        let files: Vec<(String, String)> = [
            ("Cargo.toml", SELECTION_NARROW_MANIFEST),
            ("src/lib.rs", ""),
            (
                "tests/it.rs",
                "const T: &str = include_str\x21(\"../templates/t.txt\");\n#[test]\nfn it_case() {}\n",
            ),
            ("templates/t.txt", "one\n"),
        ]
        .map(|(path, text)| (path.to_owned(), text.to_owned()))
        .to_vec();
        let (selection, _) = selection_const_run(&files);
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(selection.units.len(), 1, "{selection:?}");
        assert_eq!(selection.units[0].selector, "--test it", "{selection:?}");
        assert!(
            selection.units[0].reason.contains("templates/t.txt"),
            "{selection:?}"
        );
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_doc_attribute_reader_deferred() {
        // A module with no test whose only reader is a `#![doc]` attribute.
        let mut files = selection_const_files(&format!(
            "const T: &str = \"x\";\n{}",
            selection_case_module(&[("#[test]", "a_case")])
        ));
        files.push((
            "src/d.rs".to_owned(),
            format!(
                "#![doc = include_str\x21(\"../templates/t.txt\")]\n{}",
                selection_open_fn("d_value", "    1\n")
            ),
        ));
        for file in &mut files {
            if file.0 == "src/lib.rs" {
                file.1 = "mod a;\nmod b;\nmod d;\n".to_owned();
            }
        }
        let (selection, _) = selection_const_run(&files);
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert!(selection.units.is_empty(), "{selection:?}");
        assert_eq!(
            selection_finalize_notes(&selection),
            ["templates/t.txt"],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_multiline_item() {
        let (selection, _) = selection_const_run(&selection_const_pair(
            "pub(crate) const T: &str =\n    include_str\x21(\n        \"../templates/t.txt\"\n    );\n",
            SELECTION_CONST_USER_TEST,
        ));
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(filters(&selection.units), ["b::"], "{selection:?}");
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_with_attribute() {
        let (selection, _) = selection_const_run(&selection_const_pair(
            "#[allow(dead_code)]\npub(crate) const T: &str = include_str\x21(\"../templates/t.txt\");\n",
            SELECTION_CONST_USER_TEST,
        ));
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(filters(&selection.units), ["b::"], "{selection:?}");
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_unlisted_reader_keeps_the_path_deferred() {
        // `A` is read in an integration test target that no function uses, so that target runs.
        // `B` has a use outside every function, so its users are unknown and the path waits.
        let files: Vec<(String, String)> = [
            ("Cargo.toml", SELECTION_NARROW_MANIFEST),
            (
                "src/lib.rs",
                "pub(crate) const B: &str = include_str\x21(\"../templates/t.txt\");\npub(crate) const U: &str = B;\n",
            ),
            (
                "tests/it.rs",
                "const A: &str = include_str\x21(\"../templates/t.txt\");\n#[test]\nfn it_case() {}\n",
            ),
            ("templates/t.txt", "one\n"),
        ]
        .map(|(path, text)| (path.to_owned(), text.to_owned()))
        .to_vec();
        let (selection, _) = selection_const_run(&files);
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert!(
            selection
                .units
                .iter()
                .any(|unit| unit.selector == "--test it"),
            "{selection:?}"
        );
        assert_eq!(
            selection_finalize_notes(&selection),
            ["templates/t.txt"],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_use_outside_a_function_defers_the_path() {
        // The const has a function user with a test and a static that fills itself in a closure.
        let source = "pub(crate) const T: &str = include_str\x21(\"../templates/t.txt\");\n";
        let user = format!(
            "pub(crate) static P: std::sync::LazyLock<usize> =\n    std::sync::LazyLock::new(|| crate::a::T.len());\n{SELECTION_CONST_USER_TEST}"
        );
        let (selection, _) = selection_const_run(&selection_const_pair(source, &user));
        assert!(selection.issues.is_empty(), "{selection:?}");
        // The user in a function keeps its units and the other use adds the note.
        assert_eq!(filters(&selection.units), ["b::"], "{selection:?}");
        assert_eq!(
            selection_finalize_notes(&selection),
            ["templates/t.txt"],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_const_with_a_brace_in_its_value_defers_the_path() {
        let source = "pub(crate) struct Cfg {\n    pub(crate) body: &'static str,\n}\npub(crate) const C: Cfg = Cfg {\n    body: include_str\x21(\"../templates/t.txt\"),\n};\n";
        let (selection, _) =
            selection_const_run(&selection_const_pair(source, SELECTION_CONST_USER_TEST));
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert_eq!(
            selection_finalize_notes(&selection),
            ["templates/t.txt"],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_owned_input_without_reader_deferred() {
        // The base reads the template and the head neither reads nor holds it.
        let reader_removed = format!(
            "{}{}",
            selection_open_fn("a_reader", "    \"x\"\n"),
            selection_case_module(&[("#[test]", "a_case")])
        );
        let (repo, graph, base, head) = selection_narrow_repo(
            &selection_narrow_files("include_str\x21(\"../templates/t.txt\")"),
            &[
                ("templates/t.txt", None),
                ("src/a.rs", Some(&reader_removed)),
            ],
        );
        assert!(!graph.inputs.contains_key("templates/t.txt"));
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        assert!(selection.issues.is_empty(), "{:?}", selection.issues);
        assert_eq!(
            selection_finalize_notes(&selection),
            ["templates/t.txt"],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_unowned_path_keeps_unclassified() {
        let (repo, graph, base, head) = selection_narrow_repo(
            &selection_narrow_files("include_str\x21(\"../templates/t.txt\")"),
            &[("scripts/run.sh", Some("echo hi\n"))],
        );
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        assert!(selection.units.is_empty(), "{selection:?}");
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
        // The issue and its companion gap are the same two that the widening gave before.
        let rows: Vec<_> = selection_issue_rows(&selection.issues)
            .into_iter()
            .map(|row| (row.0, row.1))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    IssueKind::UnclassifiedPath,
                    Some("scripts/run.sh".to_owned())
                ),
                (IssueKind::ScopeGap, None)
            ],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_narrow_failures_without_task_keeps_package_and_dependents() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"2\"\n",
        );
        for (name, extra) in [("alpha", ""), ("beta", "alpha = { path = \"../alpha\" }\n")] {
            write(
                &format!("{name}/Cargo.toml"),
                &format!(
                    "[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[dependencies]\n{extra}"
                ),
            );
            write(&format!("{name}/src/lib.rs"), "mod a;\n");
            write(
                &format!("{name}/src/a.rs"),
                &format!(
                    "{}{}",
                    selection_open_fn(
                        &format!("{name}_reader"),
                        "    include_str\x21(\"../t.txt\").len() as u32\n"
                    ),
                    selection_case_module(&[("#[test]", &format!("{name}_case"))])
                ),
            );
            write(&format!("{name}/t.txt"), "one\n");
        }
        selection_ledger_git(root, &config, &["init", "-q"]);
        selection_ledger_git(root, &config, &["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        write("alpha/t.txt", "two\n");
        selection_ledger_git(root, &config, &["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let request = |task| SelectionRequest {
            root,
            mode: RunMode::Failures,
            prompt: None,
            task,
            base: Some(&base),
            head: Some(&head),
            previous: None,
        };
        let run = |task| {
            selection_failures_of(
                &request(task),
                &base,
                &head,
                SelectionPrevious::default(),
                false,
            )
        };
        let widened = run(None);
        let commands = selection_commands_of(&widened.units);
        assert!(
            commands.contains(&"cargo test -p alpha --lib".to_owned()),
            "{commands:?}"
        );
        assert!(
            commands.contains(&"cargo test -p beta --lib".to_owned()),
            "{commands:?}"
        );
        // The wide failures selection never defers a path, so it has no finalize note.
        assert!(selection_finalize_notes(&widened).is_empty(), "{widened:?}");
        let narrow = run(Some("alpha"));
        assert!(
            selection_commands_of(&narrow.units)
                .iter()
                .all(|command| !command.contains("beta")),
            "{narrow:?}"
        );
        assert!(!narrow.units.is_empty(), "{narrow:?}");
    }

    #[test]
    fn selection_narrow_document_paths() {
        let reader = format!(
            "{}{}{}",
            selection_open_fn(
                "a_reader",
                "    include_str\x21(\"../docs/read.md\").len() as u32\n"
            ),
            selection_open_fn(
                "a_commented",
                "    // include_str\x21(\"../docs/commented.md\")\n    1\n"
            ),
            selection_case_module(&[("#[test]", "a_case")])
        );
        let mut files = selection_narrow_files("include_str\x21(\"../templates/t.txt\")");
        for file in &mut files {
            if file.0 == "src/a.rs" {
                file.1.clone_from(&reader);
            }
        }
        files.extend([
            ("docs/guide.md".to_owned(), "guide\n".to_owned()),
            ("docs/commented.md".to_owned(), "commented\n".to_owned()),
            ("docs/read.md".to_owned(), "read\n".to_owned()),
            (
                ".dev/project.md".to_owned(),
                selection_doc_units_project("\"docs/\""),
            ),
        ]);
        let (repo, graph, base, head) = selection_narrow_repo(
            &files,
            &[
                ("docs/guide.md", Some("guide two\n")),
                ("docs/commented.md", Some("commented two\n")),
                ("docs/read.md", Some("read two\n")),
            ],
        );
        let selection = selection_narrow(&repo, &graph, (&base, &head));
        // Only the document that a function reads selects tests. The other two get no
        // finalize note, because their documentation checks decide them. All three get the
        // documentation units, once.
        let tests: Vec<SelectionUnit> = selection
            .units
            .iter()
            .filter(|unit| unit.kind == UnitKind::Test)
            .cloned()
            .collect();
        assert_eq!(filters(&tests), ["a::", "b::"], "{selection:?}");
        assert_eq!(
            selection_doc_units_commands(&selection.units),
            [
                "node tools/writing/check.mjs --required",
                "node tools/writing/check-recurring.mjs"
            ],
            "{selection:?}"
        );
        assert!(
            selection_finalize_notes(&selection).is_empty(),
            "{selection:?}"
        );
        assert!(
            selection
                .issues
                .iter()
                .all(|issue| issue.kind != IssueKind::UnclassifiedPath),
            "{selection:?}"
        );
    }

    /// Writes `files` under a new directory and returns it with the graph that
    /// `cargo_impact_graph` builds for one package `alpha` at the directory root. `targets`
    /// holds `(kind, name, source)` and `build` the build script, when there is one.
    fn selection_module_repo(
        files: &[(&str, &str)],
        targets: &[(&str, &str, &str)],
        build: Option<&str>,
    ) -> (TempDir, CargoImpactGraph) {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let mut all = files.to_vec();
        all.push((
            "Cargo.toml",
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
        ));
        for (path, text) in all {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        let source = |path: &str| root.join(path).to_string_lossy().into_owned();
        let mut listed: Vec<serde_json::Value> = targets
            .iter()
            .map(|(kind, name, path)| {
                serde_json::json!({"kind": [kind], "name": name, "src_path": source(path), "test": true})
            })
            .collect();
        if let Some(path) = build {
            listed.push(serde_json::json!({
                "kind": ["custom-build"], "name": "build-script-build", "src_path": source(path)
            }));
        }
        let metadata = serde_json::json!({
            "workspace_members": ["alpha-id"],
            "packages": [{
                "id": "alpha-id",
                "name": "alpha",
                "version": "0.1.0",
                "edition": "2021",
                "manifest_path": source("Cargo.toml"),
                "dependencies": [],
                "features": {},
                "targets": listed,
            }],
        });
        let graph = cargo_tests::cargo_impact_graph(root, &metadata).unwrap();
        (dir, graph)
    }

    #[test]
    fn selection_module_path_test_root_child() {
        let (dir, graph) = selection_module_repo(
            &[
                ("tests/flow.rs", "mod common;\n"),
                ("tests/common/mod.rs", "pub fn help() {}\n"),
            ],
            &[("test", "flow", "tests/flow.rs")],
            None,
        );
        let root = dir.path();
        assert_eq!(
            cargo_tests::submodule_candidates(root, "tests/flow.rs", true, "common", None),
            ["tests/common/mod.rs"]
        );
        let map = module_map(root, "tests/flow.rs", true);
        assert_eq!(
            map.get("tests/common/mod.rs").map(String::as_str),
            Some("common")
        );
        assert!(graph.inputs.contains_key("tests/common/mod.rs"));
    }

    #[test]
    fn selection_module_path_build_script_child() {
        let (dir, graph) = selection_module_repo(
            &[
                ("src/lib.rs", ""),
                ("build.rs", "mod generated;\nfn main() {}\n"),
                ("generated.rs", "pub fn make() {}\n"),
            ],
            &[("lib", "alpha", "src/lib.rs")],
            Some("build.rs"),
        );
        assert_eq!(
            cargo_tests::submodule_candidates(dir.path(), "build.rs", true, "generated", None),
            ["generated.rs"]
        );
        assert!(graph.inputs.contains_key("generated.rs"));
    }

    #[test]
    fn selection_module_path_path_attribute_child() {
        let (dir, graph) = selection_module_repo(
            &[
                ("src/lib.rs", "#[path = \"other/x.rs\"]\nmod x;\n"),
                ("src/other/x.rs", "mod y;\n"),
                ("src/other/y.rs", "pub fn leaf() {}\n"),
            ],
            &[("lib", "alpha", "src/lib.rs")],
            None,
        );
        let root = dir.path();
        assert_eq!(
            cargo_tests::submodule_candidates(root, "src/lib.rs", true, "x", Some("other/x.rs")),
            ["src/other/x.rs"]
        );
        // A file that a `path` attribute loads resolves its children from its own directory.
        assert_eq!(
            cargo_tests::submodule_candidates(root, "src/other/x.rs", true, "y", None),
            ["src/other/y.rs"]
        );
        assert!(
            cargo_tests::submodule_candidates(root, "src/other/x.rs", false, "y", None).is_empty()
        );
        let map = module_map(root, "src/lib.rs", true);
        assert_eq!(map.get("src/other/y.rs").map(String::as_str), Some("x::y"));
        assert!(graph.inputs.contains_key("src/other/y.rs"));
    }

    #[test]
    fn selection_module_path_lib_main_and_plain_module_unchanged() {
        let (dir, _) = selection_module_repo(
            &[
                ("src/lib.rs", "mod foo;\n"),
                ("src/foo.rs", "mod inner;\n"),
                ("src/foo/inner.rs", ""),
                ("src/foo/inner/mod.rs", ""),
                ("src/dir/mod.rs", "mod leaf;\n"),
                ("src/dir/leaf.rs", ""),
                ("src/nested/lib.rs", "mod x;\n"),
                ("src/nested/x.rs", ""),
            ],
            &[("lib", "alpha", "src/lib.rs")],
            None,
        );
        let root = dir.path();
        // A crate root resolves from its own directory.
        assert_eq!(
            cargo_tests::submodule_candidates(root, "src/lib.rs", true, "foo", None),
            ["src/foo.rs"]
        );
        // A plain module resolves from the same-named subdirectory, `<name>.rs` first.
        assert_eq!(
            cargo_tests::submodule_candidates(root, "src/foo.rs", false, "inner", None),
            ["src/foo/inner.rs", "src/foo/inner/mod.rs"]
        );
        // A `mod.rs` resolves from its own directory, also when it does not own the directory.
        assert_eq!(
            cargo_tests::submodule_candidates(root, "src/dir/mod.rs", false, "leaf", None),
            ["src/dir/leaf.rs"]
        );
        // A `lib.rs` below the crate root is a plain module, like rustc treats it.
        assert!(
            cargo_tests::submodule_candidates(root, "src/nested/lib.rs", false, "x", None)
                .is_empty()
        );
    }

    #[test]
    fn selection_module_path_certain_test_skips_path_attribute() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        for (path, text) in [
            ("src/lib.rs", "#[path = \"other.rs\"]\nmod x;\nmod y;\n"),
            ("src/other.rs", "#[test]\nfn inside() {}\n"),
            ("src/y.rs", "#[test]\nfn leaf() {}\n"),
        ] {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        selection_doc_units_git(root, &["init", "-q"]);
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "base"]);
        assert!(selection_certain_test(
            root,
            "HEAD",
            "src/lib.rs",
            "y::leaf"
        ));
        assert!(!selection_certain_test(
            root,
            "HEAD",
            "src/lib.rs",
            "x::inside"
        ));
    }

    #[test]
    fn selection_module_path_tests_common_in_affected() {
        let (_dir, graph) = selection_module_repo(
            &[
                (
                    "tests/flow.rs",
                    "mod common;\n#[test]\nfn uses_helper() {\n    common::help();\n}\n",
                ),
                ("tests/common/mod.rs", "pub fn help() {}\n"),
            ],
            &[("test", "flow", "tests/flow.rs")],
            None,
        );
        let selection =
            cargo_tests::select_cargo_impact(&graph, &graph, &["tests/common/mod.rs".to_owned()]);
        let flow = CargoTestTarget {
            package: "alpha".into(),
            kind: "test".into(),
            name: "flow".into(),
        };
        assert!(selection.issues.is_empty(), "{:?}", selection.issues);
        assert!(
            selection.required.contains_key(&flow),
            "{:?}",
            selection.required
        );
    }

    #[test]
    fn selection_module_path_tests_common_helper_in_task() {
        let (dir, graph) = selection_module_repo(
            &[
                (
                    "tests/flow.rs",
                    "mod common;\n\n#[test]\nfn uses_helper() {\n    common::help();\n}\n",
                ),
                ("tests/common/mod.rs", "pub fn help() -> u64 {\n    1\n}\n"),
            ],
            &[("test", "flow", "tests/flow.rs")],
            None,
        );
        let diff = "diff --git a/tests/common/mod.rs b/tests/common/mod.rs\n--- a/tests/common/mod.rs\n+++ b/tests/common/mod.rs\n@@ -1 +1 @@\n-pub fn help() -> u32 {\n+pub fn help() -> u64 {\n";
        let (units, issues) = selection_pair(dir.path(), &graph, &parse_diff(diff), &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(
            units
                .iter()
                .any(|unit| unit.selector == "--test flow" && unit.kind == UnitKind::Test),
            "{units:?}"
        );
    }

    #[test]
    fn selection_changed_function_selects_only_its_module_and_caller_modules() {
        let (dir, graph) = three_modules();
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-pub fn alpha() -> u32 {\n+pub fn alpha() -> u64 {\n";
        let (units, issues) = selection_pair(dir.path(), &graph, &parse_diff(diff), &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::", "b::"]);
        assert!(units.iter().all(|unit| unit.selector == "--lib"));
        assert!(units[1].reason.contains("alpha"));
    }

    #[test]
    fn selection_body_only_change_still_finds_the_enclosing_function() {
        let (dir, graph) = three_modules();
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -2 +2 @@\n-    1\n+    2\n";
        let (units, issues) = selection_pair(dir.path(), &graph, &parse_diff(diff), &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::", "b::"]);
    }

    #[test]
    fn selection_shared_module_fix_does_not_widen_to_a_whole_crate() {
        let (dir, graph) = three_modules();
        let diff = "diff --git a/src/c.rs b/src/c.rs\n--- a/src/c.rs\n+++ b/src/c.rs\n@@ -2 +2 @@\n-    3\n+    4\n";
        let (units, issues) = selection_pair(dir.path(), &graph, &parse_diff(diff), &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["c::"]);
        assert!(units.iter().all(|unit| unit.filter.is_some()));
    }

    #[test]
    fn selection_same_name_functions_give_one_scope_gap_and_select_neither_module() {
        let first = "pub fn helper() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a_case() {}\n}\n";
        let second = first.replace("a_case", "b_case");
        let (dir, graph) = selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", first),
            ("src/b.rs", &second),
        ]);
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -2 +2 @@\n-    1\n+    2\n";
        let mut changes = parse_diff(diff);
        selection_set_preimage(&mut changes[0], first);
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, IssueKind::ScopeGap);
        assert_eq!(issues[0].symbol.as_deref(), Some("helper"));
        let detail = issues[0].detail.as_deref().unwrap();
        assert!(
            detail.contains("src/a.rs:1") && detail.contains("src/b.rs:1"),
            "{detail}"
        );
    }

    const SHARED_NAME: &str = "open";

    fn with_shared_fn(indent: &str) -> String {
        format!("{indent}pub fn {SHARED_NAME}() {{}}\n")
    }

    struct SharedNameFixture {
        dir: TempDir,
        graph: CargoImpactGraph,
        preimage_inside: String,
        preimage_outside: String,
    }

    fn shared_name_fixture() -> SharedNameFixture {
        let kept = format!(
            "pub struct Held;\nimpl Held {{\n{}}}\n\n#[cfg(test)]\nmod tests {{\n    const MARKER: u32 = 1;\n}}\n",
            with_shared_fn("    ")
        );
        let other = format!(
            "pub struct Other;\nimpl Other {{\n{}}}\n",
            with_shared_fn("    ")
        );
        let preimage_inside = format!(
            "{kept}\n#[cfg(test)]\nmod more_tests {{\n    struct Probe;\n    impl Probe {{\n{}    }}\n}}\n",
            with_shared_fn("        ")
        );
        let preimage_outside = format!(
            "{kept}\nstruct Probe;\nimpl Probe {{\n{}}}\n",
            with_shared_fn("    ")
        );
        let (dir, graph) = selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", &kept),
            ("src/b.rs", &other),
        ]);
        SharedNameFixture {
            dir,
            graph,
            preimage_inside,
            preimage_outside,
        }
    }

    fn shared_name_deletion_diff(preimage: &str) -> String {
        let marker = format!("fn {SHARED_NAME}");
        let old_line = preimage
            .lines()
            .enumerate()
            .filter(|(_, text)| text.contains(&marker))
            .map(|(index, _)| index + 1)
            .last()
            .unwrap();
        format!(
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -{old_line} +{old_line},0 @@\n-{}",
            with_shared_fn("    ")
        )
    }

    #[test]
    fn selection_deleted_name_inside_cfg_test_module_is_not_a_scope_gap() {
        let fixture = shared_name_fixture();
        let mut changes = parse_diff(&shared_name_deletion_diff(&fixture.preimage_inside));
        selection_set_preimage(&mut changes[0], &fixture.preimage_inside);
        assert_eq!(changes[0].preimage_test_ranges.len(), 2, "{changes:?}");
        let (units, issues) = selection_pair(fixture.dir.path(), &fixture.graph, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(units.is_empty(), "{units:?}");
        // The module has no test to run for the removed function, so it stays open.
        let (open, commands) = selection_closed(fixture.dir.path(), &fixture.graph, &changes);
        assert_eq!(open, [format!("src/a.rs fn {SHARED_NAME}")]);
        assert_eq!(commands, [""; 0]);
    }

    #[test]
    fn selection_deleted_name_outside_cfg_test_module_or_added_name_still_scope_gap() {
        let fixture = shared_name_fixture();
        let mut outside = parse_diff(&shared_name_deletion_diff(&fixture.preimage_outside));
        selection_set_preimage(&mut outside[0], &fixture.preimage_outside);
        let (units, issues) = selection_pair(fixture.dir.path(), &fixture.graph, &outside, &[]);
        assert!(units.is_empty(), "{units:?}");
        let (open, commands) = selection_closed(fixture.dir.path(), &fixture.graph, &outside);
        assert!(
            open.is_empty() && commands.is_empty(),
            "{open:?} {commands:?}"
        );
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, IssueKind::ScopeGap);
        assert_eq!(issues[0].symbol.as_deref(), Some(SHARED_NAME));

        let added_diff = format!(
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,0 +9 @@\n+{}",
            with_shared_fn("    ")
        );
        let mut added = parse_diff(&added_diff);
        selection_set_preimage(&mut added[0], &fixture.preimage_inside);
        let (units, issues) = selection_pair(fixture.dir.path(), &fixture.graph, &added, &[]);
        assert!(units.is_empty(), "{units:?}");
        // The added line sits outside every function of a module without tests.
        let (open, commands) = selection_closed(fixture.dir.path(), &fixture.graph, &added);
        assert_eq!(open, ["src/a.rs line 9"]);
        assert_eq!(commands, [""; 0]);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].symbol.as_deref(), Some(SHARED_NAME));
    }

    /// The count of test module ranges, the issues, the open items and the commands after the
    /// ledger close for a deletion behind `head`.
    fn selection_scan_extra_module(head: &str) -> (usize, Vec<Issue>, Vec<String>, Vec<String>) {
        let fixture = shared_name_fixture();
        let base = fixture
            .preimage_outside
            .split("\nstruct Probe")
            .next()
            .unwrap();
        let preimage = format!(
            "{base}\n{head}mod prod_area {{\n{}}}\n",
            with_shared_fn("    ")
        );
        let mut changes = parse_diff(&shared_name_deletion_diff(&preimage));
        selection_set_preimage(&mut changes[0], &preimage);
        let count = changes[0].preimage_test_ranges.len();
        let (_, issues) = selection_pair(fixture.dir.path(), &fixture.graph, &changes, &[]);
        let (open, commands) = selection_closed(fixture.dir.path(), &fixture.graph, &changes);
        (count, issues, open, commands)
    }

    #[test]
    fn selection_cfg_test_use_does_not_mark_a_following_production_module() {
        let (count, issues, open, commands) =
            selection_scan_extra_module("#[cfg(test)]\nuse std::fmt::Debug;\n");
        assert!(
            open.is_empty() && commands.is_empty(),
            "{open:?} {commands:?}"
        );
        assert_eq!(count, 1);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, IssueKind::ScopeGap);
        assert_eq!(issues[0].symbol.as_deref(), Some(SHARED_NAME));
    }

    #[test]
    fn selection_cfg_test_module_declaration_does_not_mark_a_following_inline_module() {
        let (count, issues, open, commands) =
            selection_scan_extra_module("#[cfg(test)]\nmod declared_elsewhere;\n");
        assert!(
            open.is_empty() && commands.is_empty(),
            "{open:?} {commands:?}"
        );
        assert_eq!(count, 1);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, IssueKind::ScopeGap);
    }

    #[test]
    fn selection_cfg_test_with_other_attribute_and_blank_line_still_marks_the_module() {
        let (count, issues, open, commands) =
            selection_scan_extra_module("#[cfg(test)]\n#[allow(dead_code)]\n\n");
        assert_eq!(open, [format!("src/a.rs fn {SHARED_NAME}")]);
        assert_eq!(commands, [""; 0]);
        assert_eq!(count, 2);
        assert!(issues.is_empty(), "{issues:?}");
    }

    #[test]
    fn selection_plain_cfg_test_module_is_still_marked() {
        let (count, issues, open, commands) = selection_scan_extra_module("#[cfg(test)]\n");
        assert_eq!(open, [format!("src/a.rs fn {SHARED_NAME}")]);
        assert_eq!(commands, [""; 0]);
        assert_eq!(count, 2);
        assert!(issues.is_empty(), "{issues:?}");
    }

    #[test]
    fn selection_root_module_tests_select_by_exact_name() {
        let root = "pub fn helper() -> u32 {\n    1\n}\n\n#[test]\nfn uses_helper() {\n    helper();\n}\n\n#[test]\nfn unrelated() {}\n";
        let (dir, graph) = selection_fixture(&[("src/lib.rs", root)]);
        let diff = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2 +2 @@\n-    1\n+    2\n";
        let (units, issues) = selection_pair(dir.path(), &graph, &parse_diff(diff), &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["uses_helper"]);
        assert!(units[0].exact());
    }

    #[test]
    fn selection_trigger_file_makes_affected_select_the_full_suite() {
        let (_dir, mut graph) = three_modules();
        graph.targets.insert(CargoTestTarget {
            package: "beta".into(),
            kind: "bin".into(),
            name: "beta".into(),
        });
        let impact = CargoImpactSelection::empty();
        let trigger = super::super::finalize_scope::full_suite_trigger(&["Cargo.lock".into()]);
        assert!(trigger.is_some());
        let units = affected_units(&graph, &impact, trigger.as_deref());
        assert_eq!(units.len(), 2);
        assert!(units.iter().all(|unit| unit.reason.contains("Cargo.lock")));
        assert!(affected_units(&graph, &impact, None).is_empty());
    }

    #[test]
    fn selection_whole_crate_acceptance_is_a_scope_gap_and_is_not_run() {
        let declared = cargo_tests::parse_acceptance(&[
            "cargo test -p alpha".into(),
            "cargo test -p alpha --lib case -- --exact --ignored".into(),
        ])
        .unwrap();
        let (units, issues) = cargo_tests::declared_units(&declared);
        assert_eq!(units.len(), 1);
        assert_eq!(
            units[0].command,
            "cargo test -p alpha --lib case -- --exact --ignored"
        );
        assert!(units[0].exact() && units[0].ignored());
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("whole-crate"), "{issues:?}");
    }

    #[test]
    fn selection_baseline_declaration_gives_a_baseline_unit_bound_to_the_base_commit() {
        let declared =
            cargo_tests::parse_acceptance(&["cargo test -p alpha --lib old_case".into()]).unwrap();
        let units = cargo_tests::baseline_units(&declared, "abc123");
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].kind, UnitKind::Baseline);
        assert_eq!(units[0].bound_commit.as_deref(), Some("abc123"));
        assert!(units[0].reason.contains("abc123"));
    }

    #[test]
    fn selection_task_block_and_status_fields_are_read_from_the_prompt() {
        let body = "## Tasks\n- [ ] alpha - first\n  - **Acceptance**: `cargo test -p x --lib a`\n- [ ] beta - second\n  - **Acceptance**: `cargo test -p y --lib b`\n## Status\nTask Base Commit: abc\n";
        let block = task_block(body, "alpha").unwrap();
        assert!(block.contains("-p x") && !block.contains("-p y"));
        assert_eq!(
            status_field(body, "Task Base Commit:").as_deref(),
            Some("abc")
        );
        assert!(task_block(body, "gamma").is_none());
    }

    fn selection_write_record(root: &Path, relative: &str, record: &serde_json::Value) -> PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string(record).unwrap()).unwrap();
        path
    }

    fn failed_unit(filter: &str) -> SelectionUnit {
        let mut unit = SelectionUnit::test("alpha", "--lib", Some(filter), &[], &[], "earlier");
        unit.id = "unit-001".into();
        unit
    }

    /// The units to run again of a record without a problem, else its issues.
    fn selection_previous_outcome(
        root: &Path,
        path: &Path,
    ) -> Result<Vec<SelectionUnit>, Vec<Issue>> {
        previous_failures(root, path, Some("h"), None)
            .map(|found| found.reruns)
            .map_err(|found| found.issues)
    }

    /// Everything that a failures run takes from the record at `path`.
    fn selection_redecide_read(
        root: &Path,
        path: &Path,
        base: &str,
        prompt: Option<&Path>,
    ) -> SelectionPrevious {
        let (Ok(found) | Err(found)) = previous_failures(root, path, Some(base), prompt);
        found
    }

    fn record_with(unit: &SelectionUnit, head: &str) -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "head": head,
            "prompt": null,
            "selection": [unit.selection_unit_json()],
            "units": [{"unit_id": unit.id, "status": "failed"}],
            "issues": [],
        })
    }

    #[test]
    fn selection_invalid_previous_record_gives_scope_gaps() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".dev/pipeline")).unwrap();
        let outside = selection_write_record(root, "elsewhere/run.json", &serde_json::json!({}));
        let issues = selection_previous_outcome(root, &outside).unwrap_err();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, IssueKind::ScopeGap);
        let schema = selection_write_record(
            root,
            ".dev/pipeline/test-runs/r1/run.json",
            &serde_json::json!({"schema_version": 2, "units": {}}),
        );
        let issues = selection_previous_outcome(root, &schema).unwrap_err();
        assert!(issues.len() >= 2, "{issues:?}");
        let stale = selection_write_record(
            root,
            ".dev/pipeline/test-runs/r2/run.json",
            &record_with(&failed_unit("a::"), "other"),
        );
        let issues = selection_previous_outcome(root, &stale).unwrap_err();
        assert!(issues[0].detail.as_deref().unwrap().contains("--base"));
        let missing = root.join(".dev/pipeline/test-runs/none/run.json");
        assert!(selection_previous_outcome(root, &missing).is_err());
    }

    #[test]
    fn selection_valid_previous_record_keeps_failed_units_that_still_exist() {
        let (dir, graph) = three_modules();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".dev/pipeline")).unwrap();
        let path = selection_write_record(
            root,
            ".dev/pipeline/test-runs/r1/run.json",
            &record_with(&failed_unit("c::"), "h"),
        );
        let failed = selection_previous_outcome(root, &path).unwrap();
        let (kept, issues) = retain_existing(root, &graph, failed);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&kept), ["c::"]);
        assert!(kept[0].reason.contains("previous failure"));
    }

    #[test]
    fn selection_deleted_names_in_test_files_and_strings_give_no_scope_gap() {
        let def = |visibility: &str, name: &str, body: &str| {
            format!("{visibility}fn {name}() {{{body}}}\n")
        };
        let lib_text = format!("mod a;\n{}", def("", "new", ""));
        let a_text = format!(
            "{}{}{}",
            def("pub ", "new", ""),
            def("pub ", "run", ""),
            def("pub ", "run2", " run() ")
        );
        // The deleted function of the test file is gone at the head.
        let cases_text = def("", "other", "");
        let (dir, graph) = selection_fixture(&[
            ("src/lib.rs", lib_text.as_str()),
            ("src/a.rs", a_text.as_str()),
            ("tests/cases.rs", cases_text.as_str()),
        ]);
        let change = |path: &str, line: &str| {
            let mut change = FileChange {
                path: path.to_owned(),
                hunks: vec![Hunk {
                    old_start: 1,
                    new_start: 1,
                    new_count: 0,
                    changed: vec![line.to_owned()],
                    removed: vec![true],
                }],
                preimage_test_ranges: Vec::new(),
                preimage_macros: Vec::new(),
                preimage_defs: Vec::new(),
                preimage_masked: Vec::new(),
                preimage_source: None,
            };
            selection_set_preimage(&mut change, &format!("{line}\n"));
            change
        };
        let quoted = format!("    let fixture = \"{}\";", def("", "new", "").trim_end());
        let plain = def("", "new", "");
        let changes = vec![
            change("src/a.rs", quoted.as_str()),
            change("tests/cases.rs", plain.trim_end()),
        ];
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(units.is_empty(), "{units:?}");
        let (open, commands) = selection_closed(dir.path(), &graph, &changes);
        let removed = selection_item_of("tests/cases.rs", "new");
        assert_eq!(open, ["src/a.rs line 1", removed.as_str()]);
        assert_eq!(commands, [""; 0]);
        assert!(
            issues
                .iter()
                .all(|issue| issue.symbol.as_deref() != Some("new")),
            "{issues:?}"
        );
        let production_line = def("pub ", "new", "");
        let production = vec![change("src/a.rs", production_line.trim_end())];
        let (units, issues) = selection_pair(dir.path(), &graph, &production, &[]);
        assert!(units.is_empty(), "{units:?}");
        let (open, commands) = selection_closed(dir.path(), &graph, &production);
        assert!(
            open.is_empty() && commands.is_empty(),
            "{open:?} {commands:?}"
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.symbol.as_deref() == Some("new")
                    && issue.kind == IssueKind::ScopeGap),
            "{issues:?}"
        );
    }

    #[test]
    fn selection_excluded_deleted_name_keeps_enclosing_edit_selected() {
        let (dir, graph) = three_modules();
        let quoted = format!(
            "    let fixture = \"{} {}() {{}}\";",
            "fn", "probe_removed_name"
        );
        let hunk = Hunk {
            old_start: 1,
            new_start: 2,
            new_count: 1,
            changed: vec![quoted, "    4".to_owned()],
            removed: vec![true, false],
        };
        let changes = vec![FileChange {
            path: "src/c.rs".to_owned(),
            hunks: vec![hunk],
            preimage_test_ranges: Vec::new(),
            preimage_macros: Vec::new(),
            preimage_defs: Vec::new(),
            preimage_masked: Vec::new(),
            preimage_source: None,
        }];
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["c::"]);
    }

    #[test]
    fn selection_deleted_previous_failure_gives_a_named_scope_gap() {
        let (dir, graph) = three_modules();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".dev/pipeline")).unwrap();
        let path = selection_write_record(
            root,
            ".dev/pipeline/test-runs/r1/run.json",
            &record_with(&failed_unit("gone::"), "h"),
        );
        let failed = selection_previous_outcome(root, &path).unwrap();
        let (kept, issues) = retain_existing(root, &graph, failed);
        assert!(kept.is_empty());
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].unit_id.as_deref(), Some("unit-001"));
        assert!(issues[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("deleted or renamed"));
    }

    fn selection_failures_split_outcome(
        failed_ids: &[&str],
        issues: serde_json::Value,
    ) -> Result<Vec<SelectionUnit>, Vec<Issue>> {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".dev/pipeline")).unwrap();
        let mut original = failed_unit("c::");
        original.id = "unit-007".into();
        let units: Vec<serde_json::Value> = failed_ids
            .iter()
            .map(|id| serde_json::json!({"unit_id": id, "status": "failed"}))
            .collect();
        let record = serde_json::json!({
            "schema_version": 1,
            "head": "h",
            "prompt": null,
            "selection": [original.selection_unit_json()],
            "units": units,
            "issues": issues,
        });
        let path = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
        selection_previous_outcome(root, &path)
    }

    #[test]
    fn selection_failures_split_case_selects_original_unit_once() {
        let failed = selection_failures_split_outcome(
            &["unit-007-175", "unit-007-3"],
            serde_json::json!([]),
        )
        .unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].id, "unit-007");
    }

    #[test]
    fn selection_failures_double_suffix_selects_original_unit() {
        let failed =
            selection_failures_split_outcome(&["unit-007-3-5"], serde_json::json!([])).unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].id, "unit-007");
    }

    #[test]
    fn selection_failures_listing_unit_gives_a_named_scope_gap() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let mut record = record_with(&failed_unit("c::"), "h");
        record["units"] = serde_json::json!([
            {"unit_id": "unit-001", "status": "passed"},
            {"unit_id": "list-000", "status": "list-failed"},
        ]);
        let path = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
        let found = selection_redecide_read(root, &path, "h", None);
        assert!(found.reruns.is_empty(), "{:?}", found.reruns);
        assert_eq!(found.issues.len(), 1, "{:?}", found.issues);
        assert_eq!(found.issues[0].kind, IssueKind::ScopeGap);
        let detail = found.issues[0].detail.as_deref().unwrap();
        assert!(
            detail.contains("list-000") && detail.contains("task mode"),
            "{detail}"
        );
        assert!(!detail.contains("has no selection entry"), "{detail}");
    }

    #[test]
    fn selection_failures_unmatched_id_keeps_the_no_selection_entry_gap() {
        let issues =
            selection_failures_split_outcome(&["unit-999-1"], serde_json::json!([])).unwrap_err();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, IssueKind::ScopeGap);
        assert!(issues[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("has no selection entry"));
    }

    #[test]
    fn selection_failures_record_shaped_like_a_real_split_run_reruns_one_unit() {
        let issues = serde_json::json!([{
            "kind": "case-failed",
            "unit_id": "unit-007-175",
            "path": null,
            "symbol": null,
            "detail": "case failed",
        }]);
        let failed = selection_failures_split_outcome(&["unit-007-175"], issues).unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].id, "unit-007");
    }

    /// A committed library where one change touches a shared name, a trait method and a function
    /// that a macro defines, each with a caller module of its own. Returns the base and the head.
    fn failures_selection_ambiguous_repo() -> (TempDir, String, String) {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        // Joined, so that the source scan of this file reads no definition here.
        let define =
            |name: &str, body: &str| format!("pub {}{} {name}() -> u32 {{\n{body}}}\n", "f", "n");
        let held = |value: u32| {
            format!(
                "pub trait Held {{\n    {}{} selection_probe_trait(&self) -> u32 {{\n        {value}\n    }}\n}}\n",
                "f", "n"
            )
        };
        let made = |note: &str| {
            let body = define("selection_probe_made", &format!("{note}            1\n"));
            format!(
                "macro_rules! selection_probe_make {{\n    () => {{\n{body}    }};\n}}\nselection_probe_make!();\n"
            )
        };
        let caller = |name: &str, call: &str| {
            format!(
                "{}{}",
                define(&format!("selection_probe_use_{name}"), call),
                selection_case_module(&[("#[test]", &format!("selection_probe_{name}_case"))])
            )
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
        );
        write(
            "src/lib.rs",
            "pub struct Value;\nimpl held::Held for Value {}\nmod one;\nmod two;\nmod held;\nmod made;\nmod calls_shared;\nmod calls_trait;\nmod calls_made;\n",
        );
        write("src/one.rs", &define("selection_probe_shared", "    1\n"));
        write("src/two.rs", &define("selection_probe_shared", "    7\n"));
        write("src/held.rs", &held(1));
        write("src/made.rs", &made(""));
        write(
            "src/calls_shared.rs",
            &caller("shared", "    crate::one::selection_probe_shared()\n"),
        );
        write(
            "src/calls_trait.rs",
            &caller("trait", "    crate::Value.selection_probe_trait()\n"),
        );
        write(
            "src/calls_made.rs",
            &caller("made", "    crate::made::selection_probe_made()\n"),
        );
        let commit = || {
            selection_ledger_git(root, &config, &["add", "-A", "--", "src", "Cargo.toml"]);
            selection_ledger_git(root, &config, &["commit", "-q", "-m", "step"]);
            selection_ledger_git(root, &config, &["rev-parse", "HEAD"])
        };
        selection_ledger_git(root, &config, &["init", "-q"]);
        let base = commit();
        write("src/one.rs", &define("selection_probe_shared", "    2\n"));
        write("src/held.rs", &held(2));
        // An added comment alone reaches the name, and no line of the macro body changes.
        write("src/made.rs", &made("            // note\n"));
        let head = commit();
        (repo, base, head)
    }

    /// Each changed name of the ambiguous repository, its caller module and its gap text.
    const FAILURES_SELECTION_AMBIGUOUS: [(&str, &str, &str); 3] = [
        (
            "selection_probe_shared",
            "calls_shared::",
            "has 2 candidate definitions",
        ),
        (
            "selection_probe_trait",
            "calls_trait::",
            "is a trait method",
        ),
        (
            "selection_probe_made",
            "calls_made::",
            "is defined inside a macro",
        ),
    ];

    #[test]
    fn failures_selection_from_values_matches_previous_record() {
        let (repo, commits) = selection_redecide_repo(&[(1, 1), (2, 1)]);
        let root = repo.path();
        let (base, head) = (commits[0].as_str(), commits[1].as_str());
        let unit = |id: &str, filter: &str| {
            let mut unit = SelectionUnit::test("alpha", "--lib", Some(filter), &[], &[], "earlier");
            unit.id = id.into();
            unit
        };
        let failed = [unit("unit-001", "b::"), unit("unit-002", "gone::")];
        let record = serde_json::json!({
            "units": failed
                .iter()
                .map(|unit| serde_json::json!({"unit_id": unit.id, "status": "failed"}))
                .collect::<Vec<_>>(),
            "selection": failed
                .iter()
                .map(SelectionUnit::selection_unit_json)
                .collect::<Vec<_>>(),
        });
        let through_record = selection_redecide_run(root, base, head, record);
        let from_values = select_failures_from(root, base, head, &failed, false);
        assert_eq!(
            selection_commands_of(&from_values.units),
            [SELECTION_REDECIDE_B, SELECTION_REDECIDE_A],
            "{from_values:?}"
        );
        assert_eq!(from_values.issues.len(), 1, "{from_values:?}");
        assert_eq!(format!("{from_values:?}"), format!("{through_record:?}"));
    }

    #[test]
    fn failures_selection_reports_ambiguous_callers_without_the_flag() {
        let (repo, base, head) = failures_selection_ambiguous_repo();
        let selection = select_failures_from(repo.path(), &base, &head, &[], false);
        assert_eq!(selection.issues.len(), 3, "{selection:?}");
        for (name, module, text) in FAILURES_SELECTION_AMBIGUOUS {
            let named: Vec<&Issue> = selection
                .issues
                .iter()
                .filter(|issue| issue.symbol.as_deref() == Some(name))
                .collect();
            assert_eq!(named.len(), 1, "{selection:?}");
            assert_eq!(named[0].kind, IssueKind::ScopeGap);
            assert!(named[0].detail.as_deref().unwrap().contains(text));
            assert!(
                !filters(&selection.units).contains(&module.to_owned()),
                "{selection:?}"
            );
        }
    }

    #[test]
    fn failures_selection_runs_candidates_with_the_flag() {
        let (repo, base, head) = failures_selection_ambiguous_repo();
        let root = repo.path();
        let selection = select_failures_from(root, &base, &head, &[], true);
        assert!(selection.issues.is_empty(), "{selection:?}");
        for (name, module, text) in FAILURES_SELECTION_AMBIGUOUS {
            let unit = selection
                .units
                .iter()
                .find(|unit| unit.filter.as_deref() == Some(module))
                .unwrap_or_else(|| panic!("{module} {selection:?}"));
            assert!(
                unit.reason.contains(&format!("symbol {name} ")) && unit.reason.contains(text),
                "{unit:?}"
            );
        }
        for unit in &selection.units {
            assert!(
                unit.reason
                    .contains("so callers cannot be selected uniquely"),
                "{unit:?}"
            );
        }
        // A previous failure with the command of a candidate keeps the gap text too.
        let mut failed = SelectionUnit::test(
            "alpha",
            "--lib",
            Some("calls_shared::"),
            &[],
            &[],
            "earlier",
        );
        failed.id = "unit-001".into();
        let again = select_failures_from(root, &base, &head, &[failed], true);
        assert_eq!(again.units.len(), selection.units.len(), "{again:?}");
        let first = &again.units[0];
        assert!(
            first.reason.starts_with(SELECTION_PREVIOUS_REASON)
                && first.reason.contains("has 2 candidate definitions"),
            "{first:?}"
        );
    }

    #[test]
    fn failures_selection_still_reports_a_deleted_previous_failure() {
        let (repo, commits) = selection_redecide_repo(&[(1, 1), (2, 1)]);
        let mut gone = failed_unit("gone::");
        gone.id = "unit-004".into();
        let selection = select_failures_from(repo.path(), &commits[0], &commits[1], &[gone], true);
        assert_eq!(selection.issues.len(), 1, "{selection:?}");
        assert_eq!(selection.issues[0].kind, IssueKind::ScopeGap);
        assert_eq!(selection.issues[0].unit_id.as_deref(), Some("unit-004"));
        assert!(selection.issues[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("deleted or renamed"));
    }

    #[test]
    fn failures_selection_maps_split_ids_to_the_original_unit() {
        let mut split = failed_unit("c::");
        split.id = "unit-007".into();
        let mut passed = failed_unit("a::");
        passed.id = "unit-008".into();
        let (failed, unrun, issues) = failed_selection_units(
            &[
                ("unit-007-175", "failed"),
                ("unit-007-3-5", "timeout"),
                ("unit-007-4", "passed"),
                ("unit-008-1", "passed"),
                ("unit-999-1", "failed"),
            ],
            &[split, passed],
        );
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].id, "unit-007");
        assert!(unrun.is_empty(), "{unrun:?}");
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, IssueKind::ScopeGap);
        assert!(issues[0].detail.as_deref().unwrap().contains("unit-999-1"));
    }

    #[test]
    fn failures_selection_returns_units_without_a_result() {
        let cited = failed_unit("c::");
        let mut unlisted = failed_unit("a::");
        unlisted.id = "unit-002".into();
        let (failed, unrun, issues) = failed_selection_units(
            &[("unit-001", "passed"), ("list-000", "list-failed")],
            &[cited.clone(), unlisted.clone()],
        );
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(unrun.len(), 1, "{unrun:?}");
        assert_eq!(unrun[0].id, "unit-002");
        assert!(issues.is_empty(), "{issues:?}");
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".dev/pipeline")).unwrap();
        let read = |record: &serde_json::Value| {
            let path = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", record);
            selection_redecide_read(root, &path, "h", None)
        };
        let mut record = record_with(&cited, "h");
        record["units"] = serde_json::json!([
            {"unit_id": "unit-001", "status": "passed"},
            {"unit_id": "list-000", "status": "list-failed"},
        ]);
        let found = read(&record);
        assert_eq!(found.issues.len(), 1, "{:?}", found.issues);
        assert!(found.issues[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("task mode"));
        // The record path runs a unit without a result again, which lists its target again.
        record["selection"] =
            serde_json::json!([cited.selection_unit_json(), unlisted.selection_unit_json(),]);
        let found = read(&record);
        assert!(found.issues.is_empty(), "{:?}", found.issues);
        assert_eq!(filters(&found.reruns), ["a::"]);
    }

    #[test]
    fn selection_mask_hides_braces_in_strings_and_comments() {
        let text = "fn a() {\n    let s = \"{ not code\";\n    // { comment\n    let c = '{';\n    let r = r#\"}\"#;\n}\nfn b() {}\n";
        let parsed = parse_source(text);
        assert_eq!(parsed.defs.len(), 2);
        assert_eq!((parsed.defs[0].line, parsed.defs[0].end), (1, 6));
        assert_eq!(parsed.defs[1].line, 7);
    }

    #[test]
    fn selection_trait_and_macro_methods_are_marked() {
        let text = "trait T {\n    fn declared(&self);\n    fn provided(&self) {}\n}\nimpl T for u8 {\n    fn declared(&self) {}\n}\nfn plain() {}\n";
        let parsed = parse_source(text);
        let context: Vec<_> = parsed
            .defs
            .iter()
            .map(|def| (def.name.as_str(), def.context))
            .collect();
        assert_eq!(
            context,
            [
                ("declared", Context::TraitMethod),
                ("provided", Context::TraitMethod),
                ("declared", Context::TraitMethod),
                ("plain", Context::Plain)
            ]
        );
    }

    #[test]
    fn selection_unit_ids_must_be_path_safe() {
        assert!(unit_id_is_path_safe("unit-001"));
        for bad in ["", "..", "a/b", "a\\b", "x..y", "c:d"] {
            assert!(!unit_id_is_path_safe(bad), "{bad}");
        }
    }

    const SELECTION_DOC_UNITS_ROOT: &str = concat!(
        "pub f",
        "n selection_doc_units_probe() -> u32 {\n    1\n}\n\n#[test]\nf",
        "n selection_doc_units_probe_case() {\n    selection_doc_units_probe();\n}\n"
    );

    fn selection_doc_units_git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn selection_doc_units_project(paths: &str) -> String {
        format!(
            "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{{\"documentation\": {{\"paths\": [{paths}], \"command\": [\"node tools/writing/check.mjs --required\", \"node tools/writing/check-recurring.mjs\"]}}}}\n```\n"
        )
    }

    /// A repository on `main` with one commit, then a `feature` branch carrying `edits`.
    /// Returns the checkout, its graph, the base commit and the feature head.
    fn selection_doc_units_repo(
        project_on_feature: &str,
        edits: &[(&str, &str)],
    ) -> (TempDir, CargoImpactGraph, String, String) {
        let base_project = selection_doc_units_project("\"docs/\"");
        selection_doc_units_repo_from(&base_project, project_on_feature, edits)
    }

    /// The same repository with `base_project` as the project file of the base commit.
    fn selection_doc_units_repo_from(
        base_project: &str,
        project_on_feature: &str,
        edits: &[(&str, &str)],
    ) -> (TempDir, CargoImpactGraph, String, String) {
        let (dir, graph) = selection_fixture(&[("src/lib.rs", SELECTION_DOC_UNITS_ROOT)]);
        let root = dir.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(".dev/project.md", base_project);
        write("docs/guide.md", "guide\n");
        selection_doc_units_git(root, &["init", "-q"]);
        selection_doc_units_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "base"]);
        let base = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
        selection_doc_units_git(root, &["checkout", "-q", "-b", "feature"]);
        for (path, text) in edits {
            write(path, text);
        }
        write(".dev/project.md", project_on_feature);
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "feature"]);
        let head = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
        (dir, graph, base.trim().to_owned(), head.trim().to_owned())
    }

    fn selection_doc_units_commands(units: &[SelectionUnit]) -> Vec<&str> {
        units
            .iter()
            .filter(|unit| unit.kind == UnitKind::Command)
            .map(|unit| unit.command.as_str())
            .collect()
    }

    #[test]
    fn selection_doc_units_join_selected_cargo_targets() {
        let changed = MODULE_A.replace("1\n", "2\n");
        let (dir, graph, base, head) = selection_doc_units_repo(
            &selection_doc_units_project("\"docs/\""),
            &[("src/lib.rs", changed.as_str()), ("docs/guide.md", "new\n")],
        );
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert!(
            selection
                .units
                .iter()
                .any(|unit| unit.kind == UnitKind::Test),
            "{selection:?}"
        );
        assert_eq!(
            selection_doc_units_commands(&selection.units),
            [
                "node tools/writing/check.mjs --required",
                "node tools/writing/check-recurring.mjs"
            ],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_doc_units_tools_writing_change_is_a_scope_gap_without_units() {
        let (dir, _, base, head) = selection_doc_units_repo(
            &selection_doc_units_project("\"docs/\""),
            &[
                ("docs/guide.md", "new\n"),
                ("tools/writing/check.mjs", "changed\n"),
            ],
        );
        let error =
            doc_units(dir.path(), "", &base, &head, &["docs/guide.md".to_owned()]).unwrap_err();
        assert!(error.contains("tools/writing/"), "{error}");
    }

    #[test]
    fn selection_doc_units_changed_documentation_config_is_a_scope_gap() {
        let (dir, graph, base, head) = selection_doc_units_repo(
            &selection_doc_units_project("\"docs/\", \"guides/\""),
            &[("docs/guide.md", "new\n")],
        );
        let error =
            doc_units(dir.path(), "", &base, &head, &["docs/guide.md".to_owned()]).unwrap_err();
        assert!(error.contains("trusted documentation checks"), "{error}");
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert!(selection_doc_units_commands(&selection.units).is_empty());
        assert!(
            selection
                .issues
                .iter()
                .any(|issue| issue.kind == IssueKind::ScopeGap),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_doc_units_unmatched_document_with_code_changes_adds_nothing() {
        let changed = SELECTION_DOC_UNITS_ROOT.replace("    1\n", "    2\n");
        let (dir, graph, base, head) = selection_doc_units_repo(
            &selection_doc_units_project("\"docs/\""),
            &[("src/lib.rs", changed.as_str()), ("README.md", "new\n")],
        );
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert!(
            selection
                .units
                .iter()
                .any(|unit| unit.kind == UnitKind::Test),
            "{selection:?}"
        );
        assert!(
            selection_doc_units_commands(&selection.units).is_empty(),
            "{selection:?}"
        );
        assert!(selection.issues.is_empty(), "{selection:?}");
    }

    #[test]
    fn selection_doc_units_unmatched_document_alone_is_a_scope_gap() {
        let (dir, graph, base, head) = selection_doc_units_repo(
            &selection_doc_units_project("\"docs/\""),
            &[("README.md", "new\n")],
        );
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert!(selection_doc_units_commands(&selection.units).is_empty());
        assert!(
            selection
                .issues
                .iter()
                .any(|issue| issue.kind == IssueKind::ScopeGap),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_doc_units_full_suite_trigger_keeps_documentation_units() {
        let (dir, graph, base, head) = selection_doc_units_repo(
            &selection_doc_units_project("\"docs/\""),
            &[("Cargo.lock", "# lock\n"), ("docs/guide.md", "new\n")],
        );
        let changes = changed_paths(dir.path(), &base, &head).unwrap();
        let trigger = super::super::finalize_scope::full_suite_trigger(&changes).unwrap();
        let selection = selection_doc_units_full_suite(
            dir.path(),
            "",
            (&base, &head),
            &graph,
            &changes,
            &trigger,
        );
        assert!(
            selection
                .units
                .iter()
                .any(|unit| unit.kind == UnitKind::Test && unit.reason.contains("Cargo.lock")),
            "{selection:?}"
        );
        assert_eq!(
            selection_doc_units_commands(&selection.units),
            [
                "node tools/writing/check.mjs --required",
                "node tools/writing/check-recurring.mjs"
            ],
            "{selection:?}"
        );
    }

    const SELECTION_DOC_UNITS_NO_CONFIG: &str = "# Project\n";

    #[test]
    fn selection_doc_units_without_a_config_keep_cargo_units_and_add_no_issue() {
        let changed = SELECTION_DOC_UNITS_ROOT.replace("    1\n", "    2\n");
        let command_only = "<!-- gal:authoritative-check -->\n```json\n{\"command\": [\"cargo test --workspace\"]}\n```\n";
        for project in [SELECTION_DOC_UNITS_NO_CONFIG, command_only] {
            let (dir, graph, base, head) = selection_doc_units_repo_from(
                project,
                project,
                &[("src/lib.rs", changed.as_str()), ("docs/guide.md", "new\n")],
            );
            let selection = select_code_changes(
                dir.path(),
                &graph,
                &base,
                &head,
                "",
                &[],
                false,
                false,
                false,
            );
            assert!(
                selection
                    .units
                    .iter()
                    .any(|unit| unit.kind == UnitKind::Test),
                "{selection:?}"
            );
            assert!(
                selection_doc_units_commands(&selection.units).is_empty(),
                "{selection:?}"
            );
            assert!(selection.issues.is_empty(), "{selection:?}");
        }
    }

    #[test]
    fn selection_doc_units_without_a_config_full_suite_trigger_adds_no_issue() {
        let (dir, graph, base, head) = selection_doc_units_repo_from(
            SELECTION_DOC_UNITS_NO_CONFIG,
            SELECTION_DOC_UNITS_NO_CONFIG,
            &[("Cargo.lock", "# lock\n"), ("docs/guide.md", "new\n")],
        );
        let changes = changed_paths(dir.path(), &base, &head).unwrap();
        let trigger = super::super::finalize_scope::full_suite_trigger(&changes).unwrap();
        let selection = selection_doc_units_full_suite(
            dir.path(),
            "",
            (&base, &head),
            &graph,
            &changes,
            &trigger,
        );
        assert!(!selection.units.is_empty(), "{selection:?}");
        assert!(
            selection_doc_units_commands(&selection.units).is_empty(),
            "{selection:?}"
        );
        assert!(selection.issues.is_empty(), "{selection:?}");
    }

    #[test]
    fn selection_doc_units_without_a_config_documents_alone_are_a_scope_gap() {
        let (dir, graph, base, head) = selection_doc_units_repo_from(
            SELECTION_DOC_UNITS_NO_CONFIG,
            SELECTION_DOC_UNITS_NO_CONFIG,
            &[("docs/guide.md", "new\n")],
        );
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert!(selection.units.is_empty(), "{selection:?}");
        assert!(
            selection.issues.iter().any(|issue| {
                issue.kind == IssueKind::ScopeGap
                    && issue.detail.as_deref() == Some(SELECTION_DOC_UNITS_UNCONFIGURED)
            }),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_doc_units_untrusted_config_with_code_changes_stays_a_scope_gap() {
        let changed = MODULE_A.replace("1\n", "2\n");
        let configured = selection_doc_units_project("\"docs/\"");
        let widened = selection_doc_units_project("\"docs/\", \"guides/\"");
        let invalid = selection_doc_units_project("");
        let unreadable = "<!-- gal:authoritative-check -->\n```json\n{ not json\n```\n";
        for (base_project, feature_project) in [
            (configured.as_str(), widened.as_str()),
            (configured.as_str(), SELECTION_DOC_UNITS_NO_CONFIG),
            (SELECTION_DOC_UNITS_NO_CONFIG, configured.as_str()),
            (invalid.as_str(), invalid.as_str()),
            (unreadable, unreadable),
        ] {
            let (dir, graph, base, head) = selection_doc_units_repo_from(
                base_project,
                feature_project,
                &[("src/lib.rs", changed.as_str()), ("docs/guide.md", "new\n")],
            );
            let selection = select_code_changes(
                dir.path(),
                &graph,
                &base,
                &head,
                "",
                &[],
                false,
                false,
                false,
            );
            assert!(
                selection_doc_units_commands(&selection.units).is_empty(),
                "{selection:?}"
            );
            assert!(
                selection
                    .issues
                    .iter()
                    .any(|issue| issue.kind == IssueKind::ScopeGap),
                "{base_project:?} {feature_project:?} {selection:?}"
            );
        }
    }

    #[test]
    fn selection_doc_units_config_removed_before_the_task_base_stays_a_scope_gap() {
        let configured = selection_doc_units_project("\"docs/\"");
        // The first feature commit removes the config, and it becomes the task base.
        let (dir, graph, _, base) =
            selection_doc_units_repo_from(&configured, SELECTION_DOC_UNITS_NO_CONFIG, &[]);
        let root = dir.path();
        std::fs::write(root.join("src/lib.rs"), MODULE_A.replace("1\n", "2\n")).unwrap();
        std::fs::write(root.join("docs/guide.md"), "new\n").unwrap();
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "change code and a document"]);
        let head = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
        for selected_earlier in [false, true] {
            let selection = select_code_changes(
                root,
                &graph,
                &base,
                &head,
                "",
                &[],
                selected_earlier,
                false,
                false,
            );
            assert!(
                selection
                    .units
                    .iter()
                    .any(|unit| unit.kind == UnitKind::Test),
                "{selection:?}"
            );
            assert!(
                selection_doc_units_commands(&selection.units).is_empty(),
                "{selection:?}"
            );
            assert!(
                selection.issues.iter().any(|issue| {
                    issue.kind == IssueKind::ScopeGap
                        && issue.detail.as_deref()
                            == Some("no-code-tests requires trusted documentation checks")
                }),
                "{selection:?}"
            );
        }
    }

    #[test]
    fn selection_doc_units_tools_writing_change_with_other_units_stays_a_scope_gap() {
        let configured = selection_doc_units_project("\"docs/\"");
        for project in [configured.as_str(), SELECTION_DOC_UNITS_NO_CONFIG] {
            let (dir, _, base, head) = selection_doc_units_repo_from(
                project,
                project,
                &[
                    ("docs/guide.md", "new\n"),
                    ("tools/writing/check.mjs", "changed\n"),
                ],
            );
            let mut selection = Selection::default();
            selection_doc_units_extend(
                &mut selection,
                dir.path(),
                "",
                (&base, &head),
                &["docs/guide.md".to_owned()],
                false,
            );
            assert!(selection.units.is_empty(), "{selection:?}");
            assert!(
                selection.issues.iter().any(|issue| {
                    issue.kind == IssueKind::ScopeGap
                        && issue
                            .detail
                            .as_deref()
                            .is_some_and(|detail| detail.contains("tools/writing/"))
                }),
                "{project:?} {selection:?}"
            );
        }
    }

    #[test]
    fn selection_doc_units_without_a_documentation_path_add_no_unit() {
        let changed = MODULE_A.replace("1\n", "2\n");
        let (dir, graph, base, head) = selection_doc_units_repo(
            &selection_doc_units_project("\"docs/\""),
            &[("src/lib.rs", changed.as_str())],
        );
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert!(
            selection
                .units
                .iter()
                .any(|unit| unit.kind == UnitKind::Test),
            "{selection:?}"
        );
        assert!(
            selection_doc_units_commands(&selection.units).is_empty(),
            "{selection:?}"
        );
    }

    fn selection_doc_units_gaps(selection: &Selection) -> usize {
        selection
            .issues
            .iter()
            .filter(|issue| {
                issue.detail.as_deref() == Some(SELECTION_DOC_UNITS_UNCONFIGURED)
                    && issue.kind == IssueKind::ScopeGap
            })
            .count()
    }

    #[test]
    fn selection_doc_units_source_change_that_selects_nothing_keeps_the_scope_gap() {
        let (dir, graph, _, base) = selection_doc_units_repo_from(
            SELECTION_DOC_UNITS_NO_CONFIG,
            SELECTION_DOC_UNITS_NO_CONFIG,
            &[("src/lib.rs", MODULE_A)],
        );
        let root = dir.path();
        let without_case = MODULE_A.replace(concat!("    #[test]\n    f", "n a_case() {}\n"), "");
        std::fs::write(root.join("src/lib.rs"), without_case).unwrap();
        std::fs::write(root.join("docs/guide.md"), "new\n").unwrap();
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "remove a case"]);
        let head = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
        let head = head.trim();
        let alone = select_code_changes(root, &graph, &base, head, "", &[], false, false, false);
        assert!(alone.units.is_empty(), "{alone:?}");
        assert_eq!(selection_doc_units_gaps(&alone), 1, "{alone:?}");
        let beside = select_code_changes(root, &graph, &base, head, "", &[], true, false, false);
        assert!(beside.issues.is_empty(), "{beside:?}");
    }

    /// Source text of a function, split so that no scan reads a fixture as a definition.
    fn selection_case_fn(name: &str, body: &str) -> String {
        format!("{}{} {name}() {{\n{body}}}\n", "f", "n")
    }

    /// A function that other modules can call.
    fn selection_open_fn(name: &str, body: &str) -> String {
        format!("pub(crate) {}", selection_case_fn(name, body))
    }

    /// A test module holding one case per `(attribute, name)` pair.
    fn selection_case_module(cases: &[(&str, &str)]) -> String {
        let mut text = "#[cfg(test)]\nmod tests {\n".to_owned();
        for (attribute, name) in cases {
            text.push_str(&format!(
                "    {attribute}\n    {}",
                selection_case_fn(name, "")
            ));
        }
        text.push_str("}\n");
        text
    }

    /// Gives a change everything that the selection reads from the pre-image `before`.
    fn selection_set_preimage(change: &mut FileChange, before: &str) {
        let parsed = parse_source(before);
        change.preimage_test_ranges = test_module_ranges(before);
        change.preimage_macros = parsed.macros;
        change.preimage_defs = parsed.defs;
        change.preimage_masked = parsed.masked;
    }

    /// A one file change from `@@ ... @@` hunk text against the pre-image `before`.
    fn selection_change_of(path: &str, before: &str, hunk: &str) -> Vec<FileChange> {
        let mut changes = parse_diff(&format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{hunk}"
        ));
        selection_set_preimage(&mut changes[0], before);
        changes
    }

    /// `src/a.rs` holds `a_text`, and `src/b.rs` calls `selection_probe_outer`.
    fn selection_outer_fixture(a_text: &str) -> (TempDir, CargoImpactGraph) {
        let caller = format!(
            "{}{}",
            selection_case_fn(
                "selection_probe_caller",
                "    crate::a::selection_probe_outer();\n"
            ),
            selection_case_module(&[("#[test]", "selection_probe_b_case")])
        );
        selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", a_text),
            ("src/b.rs", &caller),
        ])
    }

    fn selection_gap_symbols(issues: &[Issue]) -> Vec<&str> {
        issues
            .iter()
            .filter(|issue| issue.kind == IssueKind::ScopeGap)
            .filter_map(|issue| issue.symbol.as_deref())
            .collect()
    }

    #[test]
    fn selection_hunk_with_an_added_fn_also_selects_the_edited_enclosing_function() {
        let outer = selection_open_fn("selection_probe_outer", "    4\n");
        let added = selection_open_fn("selection_probe_added", "");
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        let a_text = format!("{outer}{added}{cases}");
        let (dir, graph) = selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\n"),
            ("src/a.rs", &a_text),
            (
                "src/b.rs",
                &selection_caller_module("selection_probe_outer", "selection_probe_b"),
            ),
            (
                "src/c.rs",
                &selection_caller_module("selection_probe_added", "selection_probe_c"),
            ),
        ]);
        let hunk = format!(
            "@@ -2 +2,4 @@\n-    3\n+    4\n+}}\n+{}",
            added.replace('\n', "\n+").trim_end_matches('+')
        );
        let changes = selection_change_of("src/a.rs", &a_text, &hunk);
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::", "b::", "c::"], "{units:?}");
        for (unit, function) in [
            (&units[1], "selection_probe_outer"),
            (&units[2], "selection_probe_added"),
        ] {
            let reason = format!("of changed function {function}");
            assert!(unit.reason.contains(&reason), "{units:?}");
        }
    }

    /// A module with one function `<prefix>_caller` that calls `a::<callee>`, and one test.
    fn selection_caller_module(callee: &str, prefix: &str) -> String {
        format!(
            "{}{}",
            selection_case_fn(
                &format!("{prefix}_caller"),
                &format!("    crate::a::{callee}();\n")
            ),
            selection_case_module(&[("#[test]", &format!("{prefix}_case"))])
        )
    }

    /// The text that held the removed lines of `hunk` before it became `text`.
    fn selection_preimage(text: &str, hunk: &str) -> String {
        let new: Vec<&str> = text.lines().collect();
        let diff = format!("diff --git a/x b/x\n--- a/x\n+++ b/x\n{hunk}");
        let mut old: Vec<String> = Vec::new();
        let mut next = 0;
        for hunk in parse_diff(&diff).remove(0).hunks {
            let at = if hunk.new_count == 0 {
                hunk.new_start
            } else {
                hunk.new_start - 1
            };
            old.extend(new[next..at].iter().map(|line| line.to_string()));
            let removed = hunk.changed.into_iter().zip(hunk.removed);
            old.extend(removed.filter(|(_, gone)| *gone).map(|(line, _)| line));
            next = (at + hunk.new_count).min(new.len());
        }
        old.extend(new[next..].iter().map(|line| line.to_string()));
        old.join("\n") + "\n"
    }

    /// Selects for one hunk text of `path`, whose new text is `text`.
    fn selection_of_hunk(
        fixture: &(TempDir, CargoImpactGraph),
        path: &str,
        text: &str,
        hunk: &str,
    ) -> (Vec<SelectionUnit>, Vec<Issue>) {
        let changes = selection_change_of(path, &selection_preimage(text, hunk), hunk);
        selection_pair(fixture.0.path(), &fixture.1, &changes, &[])
    }

    #[test]
    fn selection_module_level_change_selects_its_module() {
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        let outer = selection_case_fn("selection_probe_outer", "    1\n");
        for (line, hunk) in [
            (
                "const NEW: u32 = 1;\n",
                "@@ -4 +3,0 @@\n-const OLD: u32 = 1;\n",
            ),
            (
                "const NEW: u32 = 1;\n",
                "@@ -3,0 +4 @@\n+const NEW: u32 = 1;\n",
            ),
            (
                "const NEW: u32 = 1;\n",
                "@@ -4 +4 @@\n-const OLD: u32 = 1;\n+const NEW: u32 = 1;\n",
            ),
            ("// note\n", "@@ -3,0 +4 @@\n+// note\n"),
        ] {
            let a_text = format!("{outer}{line}{cases}");
            let fixture = selection_outer_fixture(&a_text);
            let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &a_text, hunk);
            assert!(issues.is_empty(), "{hunk} {issues:?}");
            assert_eq!(filters(&units), ["a::"], "{hunk} {units:?}");
            // The module unit does not reach every use, so the line stays open.
            let (open, commands) = selection_closed_hunk(&fixture, "src/a.rs", &a_text, hunk);
            assert_eq!(open, ["src/a.rs line 4"], "{hunk}");
            assert_eq!(commands, ["cargo test -p alpha --lib a::"], "{hunk}");
        }
    }

    #[test]
    fn selection_widen_root_module_level_change_beside_a_function_change_stays_open() {
        let root = format!(
            "mod b;\nconst LIMIT: u32 = 2;\n{}",
            selection_case_fn("selection_probe_outer", "    4\n")
        );
        let caller = selection_caller_module("selection_probe_outer", "selection_probe_b")
            .replace("crate::a::", "crate::");
        let fixture = selection_fixture(&[("src/lib.rs", &root), ("src/b.rs", &caller)]);
        let body = "@@ -4 +4 @@\n-    3\n+    4\n";
        let constant = "@@ -2 +2 @@\n-const LIMIT: u32 = 1;\n+const LIMIT: u32 = 2;\n";
        let removed = "@@ -3 +2,0 @@\n-const OLD: u32 = 1;\n";
        for (module_level, line) in [(constant, 2), (removed, 3)] {
            let hunks = format!("{module_level}{body}");
            let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunks);
            assert_eq!(filters(&units), ["b::"], "{hunks} {units:?}");
            assert_eq!(selection_issue_rows(&issues), [], "{hunks}");
            let (open, commands) = selection_closed_hunk(&fixture, "src/lib.rs", &root, &hunks);
            assert_eq!(open, [format!("src/lib.rs line {line}")], "{hunks}");
            assert_eq!(commands, ["cargo test -p alpha --lib b::"], "{hunks}");
        }
        // A comment beside a function change is no module-level change, and alone it still is.
        let comment = "@@ -1,0 +2 @@\n+\n";
        let both = format!("{comment}{body}");
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &both);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::"], "{units:?}");
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, comment);
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(selection_issue_rows(&issues), []);
        let (open, commands) = selection_closed_hunk(&fixture, "src/lib.rs", &root, comment);
        assert_eq!(open, ["src/lib.rs line 2"]);
        assert_eq!(commands, [""; 0]);
    }

    #[test]
    fn selection_attribute_lines_change_their_function() {
        let function = selection_case_fn("selection_probe_outer", "    4\n");
        let root = format!(
            "mod b;\n// above\n#[inline]\n// why\n#[cfg_attr(\n    not(test),\n    allow(dead_code)\n)]\npub(crate) {function}"
        );
        let caller = selection_caller_module("selection_probe_outer", "selection_probe_b")
            .replace("crate::a::", "crate::");
        let fixture = selection_fixture(&[("src/lib.rs", &root), ("src/b.rs", &caller)]);
        let signature = function.lines().next().unwrap();
        for hunk in [
            // Added, replaced inside a multi-line attribute, and removed attribute lines.
            "@@ -2,0 +3 @@\n+#[inline]\n".to_owned(),
            "@@ -7 +7 @@\n-    allow(unused)\n+    allow(dead_code)\n".to_owned(),
            "@@ -3 +2,0 @@\n-#[cold]\n".to_owned(),
            // A comment sits between the removed attribute and the kept ones.
            "@@ -2 +1,0 @@\n-#[cold]\n".to_owned(),
            "@@ -4 +3,0 @@\n-#[cold]\n".to_owned(),
            "@@ -5,3 +4,0 @@\n-#[cfg_attr(\n-    unix,\n-    cold)]\n".to_owned(),
            "@@ -9 +8,0 @@\n-#[cold]\n".to_owned(),
            "@@ -4 +4 @@\n-#[cold]\n+// why\n".to_owned(),
            "@@ -2 +2 @@\n-#[cold]\n+// above\n".to_owned(),
            // A rewritten signature behind a rewritten doc comment.
            format!("@@ -2,2 +2 @@\n-/// old\n-{signature}\n+// above\n"),
        ] {
            let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
            assert!(issues.is_empty(), "{hunk} {issues:?}");
            assert_eq!(filters(&units), ["b::"], "{hunk} {units:?}");
        }
        // A removed line above the attributes that is no attribute stays module level.
        let hunk = "@@ -2 +1,0 @@\n-const OLD: u32 = 1;\n";
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, hunk);
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(selection_issue_rows(&issues), []);
        let (open, commands) = selection_closed_hunk(&fixture, "src/lib.rs", &root, hunk);
        assert_eq!(open, ["src/lib.rs line 2"]);
        assert_eq!(commands, [""; 0]);
        let parsed = parse_source(&root);
        assert_eq!((parsed.defs[0].head, parsed.defs[0].line), (3, 9));
    }

    #[test]
    fn selection_nested_change_selects_every_enclosing_function() {
        let nested = selection_open_fn("selection_probe_nested", "        4\n");
        let outer = selection_open_fn("selection_probe_outer", &format!("    {nested}"));
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        let a_text = format!("{outer}{cases}");
        let fixture = selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\n"),
            ("src/a.rs", &a_text),
            (
                "src/b.rs",
                &selection_caller_module("selection_probe_outer", "selection_probe_b"),
            ),
            (
                "src/c.rs",
                &selection_caller_module("selection_probe_nested", "selection_probe_c"),
            ),
        ]);
        for hunk in [
            "@@ -2 +2 @@\n-        3\n+        4\n",
            "@@ -3 +2,0 @@\n-        let gone = 1;\n",
            "@@ -1,0 +2 @@\n+// note\n",
        ] {
            let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &a_text, hunk);
            assert!(issues.is_empty(), "{hunk} {issues:?}");
            assert_eq!(filters(&units), ["a::", "b::", "c::"], "{hunk} {units:?}");
            for (unit, function) in [
                (&units[1], "selection_probe_outer"),
                (&units[2], "selection_probe_nested"),
            ] {
                let reason = format!("of changed function {function}");
                assert!(unit.reason.contains(&reason), "{units:?}");
            }
        }
    }

    #[test]
    fn selection_cfg_attr_test_attribute_gives_a_scope_gap() {
        for (attribute, test_like) in [
            ("#[cfg_attr(all(), test)]", true),
            (
                "#[cfg_attr(feature = \"x\", allow(unused), tokio::test)]",
                true,
            ),
            ("#[cfg_attr(\n    all(unix, test),\n    rstest\n)]", true),
            ("#[cfg_attr(unix, cfg_attr(windows, test_case(1)))]", true),
            ("#[cfg_attr(not(test), allow(dead_code))]", false),
            ("#[cfg_attr(test, derive(test_helper))]", false),
            ("#[cfg_attr(any(test, test_mode), doc = \"test\")]", false),
        ] {
            let outer = selection_case_fn("selection_probe_outer", "    1\n");
            let cases = selection_case_module(&[(attribute, "selection_probe_a_case")]);
            let a_text = format!("{outer}{cases}");
            let fixture = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &a_text)]);
            let (units, issues) = selection_of_hunk(
                &fixture,
                "src/a.rs",
                &a_text,
                "@@ -2 +2 @@\n-    0\n+    1\n",
            );
            let expected: &[&str] = if test_like {
                &["selection_probe_a_case"]
            } else {
                &[]
            };
            assert_eq!(
                selection_gap_symbols(&issues),
                expected,
                "{attribute} {issues:?}"
            );
            assert!(units.is_empty(), "{attribute} {units:?}");
            let (open, commands) = selection_closed_hunk(
                &fixture,
                "src/a.rs",
                &a_text,
                "@@ -2 +2 @@\n-    0\n+    1\n",
            );
            assert_eq!(commands, [""; 0], "{attribute} {open:?}");
            assert_eq!(open.is_empty(), test_like, "{attribute} {open:?}");
        }
    }

    #[test]
    fn selection_macro_in_an_initializer_is_a_module_level_change() {
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        for initializer in [
            "const SAME: &[u32] = vec![\n    1,\n    2,\n];\n",
            "static WRAPPED: Held =\n    selection_probe! {\n    1\n};\n",
            "static LISTED: &[Held] = &[\n    selection_probe! {\n    1\n}];\n",
            "const BLOCK: u32 = {\n    selection_probe! {\n    1\n}\n};\n",
            "static NESTED: Held = selection_probe! {\n    inner! {\n    1\n}\n};\n",
        ] {
            let a_text = format!("{initializer}{cases}");
            let fixture = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &a_text)]);
            let (units, issues) = selection_of_hunk(
                &fixture,
                "src/a.rs",
                &a_text,
                "@@ -3 +3 @@\n-    0\n+    1\n",
            );
            assert!(issues.is_empty(), "{initializer} {issues:?}");
            assert_eq!(filters(&units), ["a::"], "{initializer} {units:?}");
            let (open, commands) = selection_closed_hunk(
                &fixture,
                "src/a.rs",
                &a_text,
                "@@ -3 +3 @@\n-    0\n+    1\n",
            );
            assert_eq!(open, ["src/a.rs line 3"], "{initializer}");
            assert_eq!(commands, ["cargo test -p alpha --lib a::"], "{initializer}");
        }
        for block in [
            "thread_local! {\n    static A: u32 = 1;\n}\n",
            "#[allow(unused)] pub(crate) ::std::thread_local! {\n    static A: u32 = 1;\n}\n",
            "const A: u32 = 1;\n#[allow(unused)]\nstd::thread_local! { static B: u32 = 1; }\n",
            "mod inner {\n    thread_local! {\n}\n}\n",
        ] {
            let parsed = parse_source(block);
            assert_eq!(parsed.macros.len(), 1, "{block}");
            assert_eq!(parsed.macros[0].name, "thread_local", "{block}");
        }
    }

    /// A record at head `h` whose selection is `unit-001` with the filter `c::` and `unit-002`
    /// with the filter `a::`, read as a record without a prompt.
    fn selection_redecide_two(
        units: serde_json::Value,
        issues: serde_json::Value,
    ) -> SelectionPrevious {
        let mut other = failed_unit("a::");
        other.id = "unit-002".into();
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let mut record = record_with(&failed_unit("c::"), "h");
        record["selection"] = serde_json::json!([
            failed_unit("c::").selection_unit_json(),
            other.selection_unit_json()
        ]);
        record["units"] = units;
        record["issues"] = issues;
        let path = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
        selection_redecide_read(root, &path, "h", None)
    }

    fn selection_redecide_details(found: &SelectionPrevious) -> Vec<&str> {
        found
            .issues
            .iter()
            .map(|issue| {
                assert_eq!(issue.kind, IssueKind::ScopeGap);
                issue.detail.as_deref().unwrap()
            })
            .collect()
    }

    fn selection_redecide_passed() -> serde_json::Value {
        serde_json::json!([
            {"unit_id": "unit-001", "status": "passed"},
            {"unit_id": "unit-002", "status": "skipped"},
        ])
    }

    #[test]
    fn selection_redecide_build_and_listing_issues_rerun_their_units() {
        let issue = |kind: &str, id: Option<&str>| serde_json::json!({"kind": kind, "unit_id": id});
        let found = selection_redecide_two(
            serde_json::json!([]),
            serde_json::json!([
                issue("build-failed", Some("unit-001")),
                issue("list-failed", Some("unit-002-0")),
                issue("list-failed", Some("unit-002-1")),
                issue("build-failed", None),
            ]),
        );
        assert!(found.issues.is_empty(), "{:?}", found.issues);
        let ids: Vec<&str> = found.reruns.iter().map(|unit| unit.id.as_str()).collect();
        assert_eq!(ids, ["unit-001", "unit-002"]);
        assert_eq!(filters(&found.reruns), ["c::", "a::"]);
        assert!(found.build_head);
        // An issue and unit results of one entry rerun it once, as a whole, and the unit
        // without a result runs beside it.
        for result in [
            serde_json::json!({"unit_id": "unit-001", "status": "failed"}),
            serde_json::json!({"unit_id": "unit-001-1", "status": "failed", "case": "c::x"}),
        ] {
            let found = selection_redecide_two(
                serde_json::json!([result]),
                serde_json::json!([issue("build-failed", Some("unit-001"))]),
            );
            assert_eq!(filters(&found.reruns), ["c::", "a::"], "{result}");
            assert!(!found.build_head);
        }
        // Passed units stay out. A gap under a unit id decides nothing.
        let found = selection_redecide_two(
            selection_redecide_passed(),
            serde_json::json!([
                issue("build-failed", None),
                issue("scope-gap", Some("unit-001")),
                issue("unclassified-path", Some("unit-001")),
                issue("scope-gap", Some("unit-999")),
            ]),
        );
        assert!(found.issues.is_empty(), "{:?}", found.issues);
        assert!(found.reruns.is_empty(), "{:?}", found.reruns);
        assert!(found.build_head);
        // A listing id adds nothing while a unit without a result runs again.
        let gaps = |units: serde_json::Value| {
            selection_redecide_two(
                units,
                serde_json::json!([
                    issue("list-failed", Some("list-000")),
                    issue("list-failed", Some("list-001")),
                    issue("build-failed", Some("unit-999")),
                ]),
            )
        };
        let found = gaps(serde_json::json!([{"unit_id": "list-000", "status": "list-failed"}]));
        assert_eq!(filters(&found.reruns), ["c::", "a::"]);
        let details = selection_redecide_details(&found);
        assert_eq!(details.len(), 1, "{details:?}");
        assert!(details[0].contains("unit-999") && details[0].contains("no selection entry"));
        // With a result for every unit nothing lists again, so each listing id stays a gap.
        let found = gaps(selection_redecide_passed());
        assert!(found.reruns.is_empty(), "{:?}", found.reruns);
        let details = selection_redecide_details(&found);
        assert_eq!(details.len(), 3, "{details:?}");
        assert!(details[1].contains("list-000") && details[1].contains("task mode"));
        assert!(details[2].contains("list-001") && details[2].contains("task mode"));
    }

    #[test]
    fn selection_redecide_every_other_issue_with_a_unit_id_reruns_its_unit() {
        let issue = |kind: &str, id: &str, symbol: Option<&str>| serde_json::json!({"kind": kind, "unit_id": id, "symbol": symbol});
        for kind in [
            "timeout",
            "cleanup-failed",
            "case-failed",
            "zero-cases",
            "unsupported-harness",
            "build-failed",
            "list-failed",
        ] {
            let found = selection_redecide_two(
                selection_redecide_passed(),
                serde_json::json!([
                    issue(kind, "unit-002-1", None),
                    issue(kind, "unit-002", None),
                ]),
            );
            assert!(found.issues.is_empty(), "{:?}", found.issues);
            assert_eq!(filters(&found.reruns), ["a::"], "{kind}");
        }
        // A listing timeout of one unit stands beside the failed result of another.
        let found = selection_redecide_two(
            serde_json::json!([{"unit_id": "unit-001", "status": "failed"}]),
            serde_json::json!([
                issue("case-failed", "unit-001", None),
                issue("timeout", "unit-002", None),
            ]),
        );
        assert_eq!(filters(&found.reruns), ["c::", "a::"]);
        let results = serde_json::json!([
            {"unit_id": "unit-001-2", "status": "failed", "case": "c::x"},
            {"unit_id": "unit-002", "status": "passed"},
        ]);
        // The issue of a failed case keeps the rerun at that case.
        let found = selection_redecide_two(
            results.clone(),
            serde_json::json!([issue("case-failed", "unit-001-2", Some("c::x"))]),
        );
        assert_eq!(filters(&found.reruns), ["c::x"]);
        // An issue under the id of a result that names no case of it covers the whole unit.
        for symbol in [None, Some("c::other")] {
            let found = selection_redecide_two(
                results.clone(),
                serde_json::json!([
                    issue("case-failed", "unit-001-2", Some("c::x")),
                    issue("timeout", "unit-001-2", symbol),
                ]),
            );
            assert_eq!(filters(&found.reruns), ["c::"], "{symbol:?}");
        }
        // The symbol has to name the case of a result under the same id.
        let found = selection_redecide_two(
            results,
            serde_json::json!([issue("timeout", "unit-001-3", Some("c::x"))]),
        );
        assert_eq!(filters(&found.reruns), ["c::"]);
    }

    #[test]
    fn selection_redecide_issue_under_a_unit_id_covers_it_unless_it_names_a_case() {
        let result = |id: &str, status: &str| serde_json::json!({"unit_id": id, "status": status, "case": "c::x"});
        let issue = |kind: &str, id: &str, symbol: Option<&str>| serde_json::json!({"kind": kind, "unit_id": id, "symbol": symbol});
        let other = serde_json::json!({"unit_id": "unit-002", "status": "passed"});
        for (status, kind) in [
            ("timeout", "timeout"),
            ("failed", "case-failed"),
            ("cleanup-failed", "cleanup-failed"),
            ("invalidated", "build-failed"),
        ] {
            for id in ["unit-001", "unit-001-2"] {
                for (symbol, expected) in [(Some("c::x"), "c::x"), (None, "c::")] {
                    let found = selection_redecide_two(
                        serde_json::json!([result(id, status), other]),
                        serde_json::json!([issue(kind, id, symbol)]),
                    );
                    assert_eq!(filters(&found.reruns), [expected], "{status} {id}");
                }
            }
        }
        // An issue decides also over a passed or skipped result.
        for status in ["passed", "skipped"] {
            for (symbol, expected) in [(Some("c::x"), "c::x"), (None, "c::")] {
                let found = selection_redecide_two(
                    serde_json::json!([result("unit-001", status), other]),
                    serde_json::json!([issue("timeout", "unit-001", symbol)]),
                );
                assert_eq!(filters(&found.reruns), [expected], "{status}");
            }
            let found = selection_redecide_two(
                serde_json::json!([result("unit-001", status), other]),
                serde_json::json!([]),
            );
            assert!(found.reruns.is_empty(), "{status}: {:?}", found.reruns);
        }
        // Of two results under one id, the failed one still counts.
        let found = selection_redecide_two(
            serde_json::json!([
                result("unit-001-1", "passed"),
                result("unit-001-1", "failed"),
                other
            ]),
            serde_json::json!([issue("case-failed", "unit-001-1", Some("c::x"))]),
        );
        assert_eq!(filters(&found.reruns), ["c::x"]);
        // A timed out case reruns alone beside a failed one, and an issue under an id without a
        // result covers the whole unit.
        let cases = serde_json::json!([
            {"unit_id": "unit-001-0", "status": "failed", "case": "c::x"},
            {"unit_id": "unit-001-1", "status": "timeout", "case": "c::y"},
            {"unit_id": "unit-001-2", "status": "passed", "case": "c::z"},
            other,
        ]);
        let timed_out = issue("timeout", "unit-001-1", Some("c::y"));
        let found = selection_redecide_two(cases.clone(), serde_json::json!([timed_out]));
        assert_eq!(filters(&found.reruns), ["c::x", "c::y"]);
        let found = selection_redecide_two(
            cases,
            serde_json::json!([timed_out, issue("build-failed", "unit-001-7", None)]),
        );
        assert_eq!(filters(&found.reruns), ["c::"]);
    }

    #[test]
    fn selection_redecide_every_unit_without_a_clean_result_runs_again() {
        let unit = |id: &str, filter: &str| {
            let mut unit = failed_unit(filter);
            unit.id = id.into();
            unit
        };
        let mut command = unit("unit-003", "unused");
        command.kind = UnitKind::Command;
        command.filter = None;
        let mut baseline = unit("unit-004", "base_case");
        baseline.kind = UnitKind::Baseline;
        baseline.bound_commit = Some("abc123".into());
        let entries = [
            unit("unit-001", "passed_"),
            unit("unit-002", "never_"),
            command,
            baseline,
            unit("unit-005", "split_"),
            unit("unit-006", "mixed_"),
            unit("unit-007", "flag_"),
            unit("unit-008", "odd_"),
        ];
        let mut selection: Vec<serde_json::Value> = entries
            .iter()
            .map(SelectionUnit::selection_unit_json)
            .collect();
        // A listing entry is no unit of the selection.
        selection.push(serde_json::json!({"id": "list-000", "kind": "list"}));
        let results = serde_json::json!([
            {"unit_id": "unit-001-0", "status": "passed", "case": "passed_a"},
            {"unit_id": "unit-001-1", "status": "skipped"},
            {"unit_id": "unit-005-0", "status": "passed", "case": "split_a"},
            {"unit_id": "unit-005-0-1", "status": "failed", "case": "split_b"},
            {"unit_id": "unit-006-0", "status": "failed", "case": "mixed_a"},
            {"unit_id": "unit-006-1", "status": "failed"},
            {"unit_id": "unit-007", "status": "failed", "case": "--list"},
            {"unit_id": "unit-008", "case": "odd_a"},
            {"unit_id": "unit-999", "status": "passed"},
        ]);
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let mut record = record_with(&entries[0], "h");
        record["selection"] = selection.into();
        record["units"] = results;
        let path = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
        let found = selection_redecide_read(root, &path, "h", None);
        assert!(found.issues.is_empty(), "{:?}", found.issues);
        let rows: Vec<(&str, Option<&str>)> = found
            .reruns
            .iter()
            .map(|unit| (unit.id.as_str(), unit.filter.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("unit-002", Some("never_")),
                ("unit-003", None),
                ("unit-004", Some("base_case")),
                ("unit-005", Some("split_b")),
                ("unit-006", Some("mixed_")),
                ("unit-007", Some("flag_")),
                ("unit-008", Some("odd_a")),
            ]
        );
        assert_eq!(found.reruns[2].bound_commit.as_deref(), Some("abc123"));
        assert_eq!(found.reruns[0].reason, "previous failure unit-002");
        assert_eq!(found.reruns[3].reason, "previous failed case split_b");
    }

    #[test]
    fn selection_redecide_unreadable_entries_and_ids_are_reported_beside_the_reruns() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let twin = failed_unit("c::");
        let mut record = record_with(&twin, "h");
        record["selection"] = serde_json::json!([
            twin.selection_unit_json(),
            twin.selection_unit_json(),
            {"id": "unit-002", "kind": "case"},
            "unit-003",
        ]);
        record["units"] = serde_json::json!([{"unit_id": "unit-001", "status": "passed"}]);
        record["issues"] = serde_json::json!([
            {"kind": "case-failed", "unit_id": 7},
            {"kind": "timeout", "unit_id": ""},
            {"kind": "zero-cases", "unit_id": "../unit-001"},
        ]);
        let path = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
        let found = selection_redecide_read(root, &path, "h", None);
        // Two entries under one id share their results, so both run.
        assert_eq!(filters(&found.reruns), ["c::", "c::"]);
        let details = selection_redecide_details(&found);
        for expected in [
            "entry \"unit-002\" cannot be read",
            "entry null cannot be read",
            "case-failed issue has an unreadable unit id",
            "timeout issue has an unreadable unit id",
            "\"../unit-001\" has no selection entry",
        ] {
            assert!(
                details.iter().any(|detail| detail.contains(expected)),
                "{expected}: {details:?}"
            );
        }
        assert_eq!(details.len(), 5, "{details:?}");
    }

    #[test]
    fn selection_redecide_failed_record_checks_report_and_keep_the_reruns() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        for name in ["alpha", "beta"] {
            std::fs::write(root.join(format!(".dev/plans/{name}.prompt.md")), "").unwrap();
        }
        let alpha = PathBuf::from(".dev/plans/alpha.prompt.md");
        let absolute = root.join(&alpha);
        let scoped = ".dev/pipeline/alpha/test-runs/r1/run.json";
        let unscoped = ".dev/pipeline/test-runs/r1/run.json";
        let check =
            |relative: &str, field: &str, value: serde_json::Value, prompt: Option<&Path>| {
                let mut record = record_with(&failed_unit("c::"), "h");
                record["prompt"] = prompt.map_or(serde_json::Value::Null, |_| {
                    serde_json::json!(absolute.display().to_string())
                });
                if !field.is_empty() {
                    record[field] = value;
                }
                selection_write_record(root, relative, &record);
                let found = selection_redecide_read(root, Path::new(relative), "h", prompt);
                let details: Vec<String> = selection_redecide_details(&found)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                (filters(&found.reruns), details)
            };
        let none = serde_json::Value::Null;
        // The same prompt file in another spelling passes.
        for prompt in [&alpha, &absolute] {
            let (reruns, details) = check(scoped, "", none.clone(), Some(prompt));
            assert_eq!((reruns, details), (vec!["c::".to_owned()], Vec::new()));
        }
        let (_, details) = check(unscoped, "", none.clone(), None);
        assert!(details.is_empty(), "{details:?}");
        let text = |value: &str| serde_json::json!(value);
        for (relative, field, value, prompt, expected) in [
            (unscoped, "", none.clone(), Some(&alpha), "scope"),
            (scoped, "", none.clone(), None, "scope"),
            (
                ".dev/pipeline/beta/test-runs/r1/run.json",
                "",
                none.clone(),
                Some(&alpha),
                "scope",
            ),
            (
                scoped,
                "schema_version",
                serde_json::json!(2),
                Some(&alpha),
                "schema_version",
            ),
            (
                scoped,
                "prompt",
                none.clone(),
                Some(&alpha),
                "does not match the prompt",
            ),
            (
                unscoped,
                "prompt",
                text(".dev/plans/alpha.prompt.md"),
                None,
                "does not match the prompt",
            ),
            (
                unscoped,
                "prompt",
                serde_json::json!(1),
                None,
                "does not match the prompt",
            ),
            (
                scoped,
                "prompt",
                text(".dev/plans/beta.prompt.md"),
                Some(&alpha),
                "does not match the prompt",
            ),
            (
                scoped,
                "prompt",
                text("elsewhere/alpha.prompt.md"),
                Some(&alpha),
                "does not match the prompt",
            ),
            (scoped, "head", text("other"), Some(&alpha), "--base"),
            (
                scoped,
                "issues",
                text("none"),
                Some(&alpha),
                "issues is not an array",
            ),
        ] {
            let (reruns, details) = check(relative, field, value, prompt.map(PathBuf::as_path));
            assert_eq!(reruns, ["c::"], "{relative} {field} {expected}");
            assert!(
                details.iter().any(|detail| detail.contains(expected)),
                "{relative} {field} {expected}: {details:?}"
            );
        }
        // A file outside every test-runs directory of the pipeline is not read.
        let record = record_with(&failed_unit("c::"), "h");
        for relative in [
            "run.json",
            "test-runs/r1/run.json",
            ".dev/pipeline/alpha/run.json",
            ".dev/pipeline/test-runs/r1/other.json",
            ".dev/pipeline/test-runs/../../../outside/test-runs/run.json",
        ] {
            let written = if relative.contains("..") {
                "outside/test-runs/run.json"
            } else {
                relative
            };
            selection_write_record(root, written, &record);
            std::fs::create_dir_all(root.join(".dev/pipeline/test-runs")).unwrap();
            let found = selection_redecide_read(root, Path::new(relative), "h", None);
            assert!(found.reruns.is_empty(), "{relative}");
            let details = selection_redecide_details(&found);
            assert_eq!(details.len(), 1, "{relative}: {details:?}");
            assert!(details[0].contains("is not a run.json"), "{details:?}");
        }
    }

    #[test]
    fn selection_redecide_issue_paths_join_the_run_only_as_files_of_the_repository() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("member/src")).unwrap();
        let outside = TempDir::new().unwrap();
        let inside = root.join("member/src/inside.rs").display().to_string();
        let carried = |kind: &str, unit_id: Option<&str>, path: &str| {
            let mut record = record_with(&failed_unit("c::"), "h");
            record["units"] = serde_json::json!([{"unit_id": "unit-001", "status": "passed"}]);
            record["issues"] =
                serde_json::json!([{"kind": kind, "unit_id": unit_id, "path": path}]);
            record["selection_base"] = serde_json::json!("0".repeat(40));
            let file = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
            selection_redecide_read(root, &file, "h", None)
        };
        for (path, expected) in [
            ("src/gone.rs", "src/gone.rs"),
            ("member/src/inside.rs", "member/src/inside.rs"),
            (inside.as_str(), "member/src/inside.rs"),
        ] {
            for kind in ["scope-gap", "unclassified-path", "build-failed"] {
                let found = carried(kind, None, path);
                assert_eq!(
                    found.carried.iter().collect::<Vec<_>>(),
                    [expected],
                    "{kind} {path}"
                );
                // Nothing is copied, and a path is enough to decide a gap again.
                assert!(found.issues.is_empty(), "{kind} {path}: {:?}", found.issues);
                assert_eq!(found.build_head, kind == "build-failed");
            }
        }
        let foreign = outside.path().join("x.rs").display().to_string();
        let manifest = root.join("member").display().to_string();
        let top = root.display().to_string();
        for path in [
            "",
            "../x.rs",
            "member/../../x.rs",
            "/etc/passwd",
            "member",
            "member/src",
            manifest.as_str(),
            top.as_str(),
            foreign.as_str(),
        ] {
            for kind in ["scope-gap", "unclassified-path"] {
                let found = carried(kind, None, path);
                assert!(
                    found.carried.is_empty(),
                    "{kind} {path}: {:?}",
                    found.carried
                );
                // The gap names no usable place and the run no longer widens its diff for it.
                let details = selection_redecide_details(&found);
                assert!(details.is_empty(), "{kind} {path}: {details:?}");
                // With the id of an earlier unit the gap decides nothing.
                let found = carried(kind, Some("unit-001"), path);
                assert!(found.issues.is_empty() && found.reruns.is_empty(), "{path}");
            }
            let found = carried("build-failed", None, path);
            assert!(found.carried.is_empty() && found.build_head, "{path}");
            assert!(found.issues.is_empty(), "{path}: {:?}", found.issues);
        }
        let found = carried("unsupported-harness", None, "src/gone.rs");
        assert!(!found.build_head);
        assert_eq!(found.carried.len(), 1);
    }

    #[test]
    fn selection_previous_incomplete_record_is_reported_incomplete() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        selection_ledger_git(root, &config, &["init", "-q"]);
        selection_ledger_git(
            root,
            &config,
            &["commit", "-q", "--allow-empty", "-m", "step"],
        );
        let tested = selection_ledger_git(root, &config, &["rev-parse", "HEAD"]);
        let write = |stages: Option<&[&str]>, issues: serde_json::Value| {
            let mut record = record_with(&failed_unit("c::"), &tested);
            record["issues"] = issues;
            if let Some(stages) = stages {
                record["stages"] = stages
                    .iter()
                    .map(|name| serde_json::json!({"name": name}))
                    .collect();
            }
            selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record)
        };
        let gap = |kind: &str, unit: Option<&str>, path: Option<&str>| serde_json::json!([{"kind": kind, "unit_id": unit, "path": path}]);
        let head = |file: &Path| previous_record_head(root, file, None);
        // A run that stopped before it selected left its whole diff undecided, whatever its
        // issues name. A record that names its selection stage did select, and a record without
        // stages counts as complete.
        let file = write(Some(&["entry", "precheck"]), serde_json::json!([]));
        assert_eq!(head(&file), Err(PreviousHeadError::Incomplete));
        let file = write(
            Some(&["entry", "precheck", "selection"]),
            serde_json::json!([]),
        );
        assert_eq!(head(&file), Ok(tested.clone()));
        let file = write(None, serde_json::json!([]));
        assert_eq!(head(&file), Ok(tested.clone()));
        // A scope gap or an unclassified path that names no unit and no file is incomplete.
        for kind in ["scope-gap", "unclassified-path"] {
            let file = write(None, gap(kind, None, None));
            assert_eq!(head(&file), Err(PreviousHeadError::Incomplete), "{kind}");
        }
        // A gap that names a unit or a file, and any other issue, leaves the record complete.
        for issues in [
            gap("scope-gap", Some("unit-001"), None),
            gap("scope-gap", None, Some("src/a.rs")),
            gap("scope-gap", None, Some("scratch.txt")),
            gap("build-failed", None, None),
        ] {
            let file = write(None, issues.clone());
            assert_eq!(head(&file), Ok(tested.clone()), "{issues}");
        }
        // The record of the incomplete run no longer widens the diff of the failures run.
        let file = write(Some(&["entry", "precheck"]), serde_json::json!([]));
        let found = selection_redecide_read(root, &file, &tested, None);
        assert!(found.issues.is_empty(), "{:?}", found.issues);
        assert_eq!(filters(&found.reruns), ["c::"]);
    }

    #[test]
    fn selection_previous_record_head_reports_each_reason() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        selection_ledger_git(root, &config, &["init", "-q"]);
        let head = |file: &Path| previous_record_head(root, file, None);
        let missing = root.join(".dev/pipeline/test-runs/none/run.json");
        assert!(matches!(
            head(&missing),
            Err(PreviousHeadError::Unreadable(_))
        ));
        // A record that is no JSON object is unreadable, and one without a head has none.
        for record in [
            serde_json::json!([]),
            serde_json::json!("text"),
            serde_json::json!(7),
        ] {
            let file = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
            assert!(
                matches!(head(&file), Err(PreviousHeadError::Unreadable(_))),
                "{record}"
            );
        }
        for record in [
            serde_json::json!({"schema_version": 9}),
            serde_json::json!({"head": null}),
            serde_json::json!({"head": 7}),
            serde_json::json!({"head": ""}),
        ] {
            let file = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
            assert_eq!(head(&file), Err(PreviousHeadError::NoHead), "{record}");
        }
        // A record outside every test-runs directory is not read.
        let outside = selection_write_record(root, "elsewhere/run.json", &serde_json::json!({}));
        assert!(matches!(
            head(&outside),
            Err(PreviousHeadError::Unreadable(_))
        ));
    }

    #[test]
    fn selection_diff_format_ignores_repository_diff_config() {
        let module = format!(
            "{}{}{}{}",
            selection_open_fn("selection_probe_first", "    1\n"),
            selection_open_fn("selection_probe_middle", "    2\n"),
            selection_open_fn("selection_probe_last", "    3\n"),
            selection_case_module(&[("#[test]", "selection_probe_a_case")])
        );
        let (dir, graph) = selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\n"),
            ("src/a.rs", &module),
            (
                "src/b.rs",
                &selection_caller_module("selection_probe_first", "selection_probe_b"),
            ),
            (
                "src/c.rs",
                &selection_caller_module("selection_probe_middle", "selection_probe_c"),
            ),
            (
                "src/d.rs",
                &selection_caller_module("selection_probe_last", "selection_probe_d"),
            ),
        ]);
        let root = dir.path();
        let commit = || {
            selection_doc_units_git(root, &["add", "-A"]);
            selection_doc_units_git(root, &["commit", "-q", "-m", "step"]);
            selection_git_text(root, &["rev-parse", "HEAD"]).unwrap()
        };
        selection_doc_units_git(root, &["init", "-q"]);
        let base = commit();
        let changed = module.replace("    1\n", "    4\n");
        std::fs::write(root.join("src/a.rs"), changed.replace("    3\n", "    5\n")).unwrap();
        let head = commit();
        let select = || {
            let selection =
                select_code_changes(root, &graph, &base, &head, "", &[], false, false, false);
            assert!(selection.issues.is_empty(), "{selection:?}");
            selection.units
        };
        let described = |units: &[SelectionUnit]| -> Vec<(String, String)> {
            units
                .iter()
                .map(|unit| (unit.command.clone(), unit.reason.clone()))
                .collect()
        };
        let plain = select();
        assert_eq!(filters(&plain), ["a::", "b::", "d::"], "{plain:?}");
        for setting in [["diff.noprefix", "true"], ["diff.interHunkContext", "20"]] {
            selection_doc_units_git(root, &["config", "--local", setting[0], setting[1]]);
        }
        assert_eq!(described(&select()), described(&plain));
    }

    /// `-U0` hunk text which removes `removed` from `old_start` and adds `added` at `new_start`.
    fn selection_hunk_text(
        old_start: usize,
        removed: &str,
        new_start: usize,
        added: &str,
    ) -> String {
        let mut hunk = format!(
            "@@ -{old_start},{} +{new_start},{} @@\n",
            removed.lines().count(),
            added.lines().count()
        );
        for (sign, text) in [('-', removed), ('+', added)] {
            for line in text.lines() {
                hunk.push_str(&format!("{sign}{line}\n"));
            }
        }
        hunk
    }

    /// A root source holding `text`, with `b` calling `selection_probe_gone` and `c` calling
    /// `selection_probe_also`.
    fn selection_deletion_fixture(text: &str) -> (TempDir, CargoImpactGraph) {
        let caller = |callee: &str, prefix: &str| {
            selection_caller_module(callee, prefix).replace("crate::a::", "crate::")
        };
        selection_fixture(&[
            ("src/lib.rs", text),
            (
                "src/b.rs",
                &caller("selection_probe_gone", "selection_probe_b"),
            ),
            (
                "src/c.rs",
                &caller("selection_probe_also", "selection_probe_c"),
            ),
        ])
    }

    #[test]
    fn selection_deleted_whole_fn_in_a_root_source_is_not_module_level() {
        let root = format!(
            "mod b;\nmod c;\n{}",
            selection_case_fn("selection_probe_kept", "    4\n")
        );
        let fixture = selection_deletion_fixture(&root);
        let gone = selection_case_fn("selection_probe_gone", "    1\n");
        let decorated = format!(
            "/// Doc with {{ a brace.\n#[inline]\n#[cfg_attr(\n    unix,\n    doc = \"}}\"\n)]\npub(crate) {}",
            selection_case_fn(
                "selection_probe_gone",
                "    // }\n    let text = \"} {\";\n    /* { */\n    if text.is_empty() {\n        '}';\n    }\n"
            )
        );
        let signature = format!(
            "{}{} selection_probe_gone(\n    value: [u8; 2],\n) -> [u8; 2]\nwhere\n    u8: Copy,\n{{\n    value\n}}\n",
            "f", "n"
        );
        for removed in [&gone, &decorated, &signature] {
            let hunk = selection_hunk_text(3, removed, 2, "");
            let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
            assert!(issues.is_empty(), "{hunk} {issues:?}");
            assert_eq!(filters(&units), ["b::"], "{hunk} {units:?}");
            assert!(
                units[0]
                    .reason
                    .contains("of changed function selection_probe_gone"),
                "{units:?}"
            );
        }
        let two = format!(
            "{gone}\n{}",
            selection_case_fn("selection_probe_also", "    2\n")
        );
        let hunk = selection_hunk_text(3, &two, 2, "");
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::", "c::"], "{units:?}");
        // A replacement takes the place of the deleted function.
        let kept = selection_case_fn("selection_probe_kept", "    4\n");
        let hunk = selection_hunk_text(3, &gone, 3, &kept);
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::"], "{units:?}");
        // No caller of the replacement is known.
        let (open, commands) = selection_closed_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert_eq!(
            open,
            [selection_item_of("src/lib.rs", "selection_probe_kept")]
        );
        assert_eq!(commands, ["cargo test -p alpha --lib b::"]);
    }

    #[test]
    fn selection_deleted_method_inside_an_impl_is_not_module_level() {
        let kept = selection_case_fn("selection_probe_kept", "    4\n");
        let root = format!("mod b;\nmod c;\nimpl Held {{\n{kept}}}\n");
        let fixture = selection_deletion_fixture(&root);
        let method = format!(
            "    #[inline]\n    pub {}",
            selection_case_fn("selection_probe_gone", "        1\n    ")
        );
        let hunk = selection_hunk_text(4, &method, 3, "");
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::"], "{units:?}");
    }

    #[test]
    fn selection_module_level_line_beside_a_deleted_fn_still_counts() {
        let root = format!(
            "mod b;\nmod c;\n{}",
            selection_case_fn("selection_probe_kept", "    4\n")
        );
        let fixture = selection_deletion_fixture(&root);
        let gone = selection_case_fn("selection_probe_gone", "    1\n");
        let constant = "const OLD: u32 = 1;\n";
        for (removed, line) in [
            (format!("{constant}{gone}"), 3),
            (format!("{gone}{constant}"), 6),
        ] {
            let hunk = selection_hunk_text(3, &removed, 2, "");
            let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
            assert_eq!(filters(&units), ["b::"], "{hunk} {units:?}");
            assert_eq!(selection_issue_rows(&issues), [], "{hunk}");
            let (open, commands) = selection_closed_hunk(&fixture, "src/lib.rs", &root, &hunk);
            assert_eq!(open, [format!("src/lib.rs line {line}")], "{hunk}");
            assert_eq!(commands, ["cargo test -p alpha --lib b::"], "{hunk}");
        }
        // An added module-level line in place of the deleted function counts too.
        let hunk = selection_hunk_text(2, &gone, 2, "mod c;\n");
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert_eq!(filters(&units), ["b::"], "{units:?}");
        assert_eq!(selection_issue_rows(&issues), []);
        let (open, commands) = selection_closed_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert_eq!(open, ["src/lib.rs line 2"]);
        assert_eq!(commands, ["cargo test -p alpha --lib b::"]);
    }

    #[test]
    fn selection_removed_lines_that_merge_two_functions_select_both() {
        let root = format!(
            "mod b;\nmod c;\n{}",
            selection_case_fn("selection_probe_also", "    4\n    let a = 1;\n    a\n")
        );
        let fixture = selection_deletion_fixture(&root);
        let gone = selection_case_fn("selection_probe_gone", "");
        let removed = format!("}}\n{}\n", gone.lines().next().unwrap());
        let hunk = selection_hunk_text(5, &removed, 4, "");
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::", "c::"], "{units:?}");
        // Both removed lines sat in a function of the pre-image.
        let (open, commands) = selection_closed_hunk(&fixture, "src/lib.rs", &root, &hunk);
        assert_eq!(open, [""; 0]);
        assert_eq!(
            commands,
            [
                "cargo test -p alpha --lib b::",
                "cargo test -p alpha --lib c::"
            ]
        );
    }

    #[test]
    fn selection_deleted_test_only_whole_fn_stays_excluded() {
        let root = format!(
            "mod b;\nmod c;\n{}",
            selection_case_fn("selection_probe_kept", "    4\n")
        );
        let fixture = selection_deletion_fixture(&root);
        let gone = selection_case_fn("selection_probe_gone", "    1\n");
        let before = format!("{root}#[cfg(test)]\nmod tests {{\n{gone}}}\n");
        let hunk = selection_hunk_text(8, &gone, 7, "");
        let changes = selection_change_of("src/lib.rs", &before, &hunk);
        let (units, issues) = selection_pair(fixture.0.path(), &fixture.1, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(units.is_empty(), "{units:?}");
        // No test of this root file is selected for the removal, so it stays open.
        let (open, commands) = selection_closed(fixture.0.path(), &fixture.1, &changes);
        assert_eq!(
            open,
            [selection_item_of("src/lib.rs", "selection_probe_gone")]
        );
        assert_eq!(commands, [""; 0]);
        // The same removal outside test code selects the callers.
        let production = format!("{root}mod tests {{\n{gone}}}\n");
        let hunk = selection_hunk_text(7, &gone, 6, "");
        let changes = selection_change_of("src/lib.rs", &production, &hunk);
        let (units, issues) = selection_pair(fixture.0.path(), &fixture.1, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::"], "{units:?}");
    }

    #[test]
    fn selection_comments_of_another_function_in_a_mixed_hunk_do_not_select_it() {
        let edited = selection_open_fn("selection_probe_outer", "    4\n");
        let quiet = selection_open_fn("selection_probe_quiet", "");
        let comments = format!(
            "// Notes on {}{} selection_probe_quiet.\n/*\n    More notes.\n*/\n",
            "f", "n"
        );
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        let a_text = format!("{edited}{comments}{quiet}{cases}");
        let fixture = selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\n"),
            ("src/a.rs", &a_text),
            (
                "src/b.rs",
                &selection_caller_module("selection_probe_outer", "selection_probe_b"),
            ),
            (
                "src/c.rs",
                &selection_caller_module("selection_probe_quiet", "selection_probe_c"),
            ),
        ]);
        let tail = |body: &str, notes: &str| format!("{body}}}\n{notes}");
        let hunk = selection_hunk_text(
            2,
            &tail("    3\n", &comments.replace("More", "Old")),
            2,
            &tail("    4\n", &comments),
        );
        let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &a_text, &hunk);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::", "b::"], "{units:?}");
        assert!(
            units
                .iter()
                .all(|unit| !unit.reason.contains("selection_probe_quiet")),
            "{units:?}"
        );
        // The removed comment lines count as code outside every function, so they stay open.
        let (open, _) = selection_closed_hunk(&fixture, "src/a.rs", &a_text, &hunk);
        assert_eq!(
            open,
            [4, 5, 6, 7].map(|line| format!("src/a.rs line {line}"))
        );
    }

    #[test]
    fn selection_removed_lines_select_the_function_of_the_pre_image() {
        let a_text = selection_open_fn("selection_probe_outer", "    1\n");
        let (dir, graph) = selection_outer_fixture(&a_text);
        let removed = selection_case_fn("selection_probe_nested", "");
        let hunk = format!("@@ -2,3 +1,0 @@\n-    let kept = 0;\n-    {removed}")
            .replace("{\n}\n", "{\n-    }\n");
        let changes = selection_change_of("src/a.rs", &selection_preimage(&a_text, &hunk), &hunk);
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::"], "{units:?}");
        // The module of the functions has no test, so both of them stay open.
        let (open, commands) = selection_closed(dir.path(), &graph, &changes);
        assert_eq!(
            open,
            [
                selection_item_of("src/a.rs", "selection_probe_nested"),
                selection_item_of("src/a.rs", "selection_probe_outer")
            ]
        );
        assert_eq!(commands, ["cargo test -p alpha --lib b::"]);
        // A line removed after the closing brace belongs to no function.
        let removed = "@@ -4 +3,0 @@\n-const OLD: u32 = 1;\n";
        let after = selection_change_of("src/a.rs", &selection_preimage(&a_text, removed), removed);
        let (units, issues) = selection_pair(dir.path(), &graph, &after, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(filters(&units).is_empty(), "{units:?}");
        // The module has no test, so the line stays open.
        let (open, commands) = selection_closed(dir.path(), &graph, &after);
        assert_eq!(open, ["src/a.rs line 4"]);
        assert_eq!(commands, [""; 0]);
    }

    #[test]
    fn selection_comment_lines_enclose_nothing_but_string_lines_do() {
        let nested = format!("    {}{} selection_probe_nested() {{}}", "f", "n");
        let quoted = format!("    {}{} selection_probe_text()", "f", "n");
        let body =
            format!("    /*\n    note\n    */\n{nested}\n    let text = \"\n{quoted}\n    \";\n");
        let a_text = selection_open_fn("selection_probe_outer", &body);
        let (dir, graph) = selection_outer_fixture(&a_text);
        let select = |hunk: String| {
            let changes = selection_change_of("src/a.rs", &a_text, &hunk);
            let (open, commands) = selection_closed(dir.path(), &graph, &changes);
            // The changed module has no test, so its functions stay open.
            assert!(!open.is_empty(), "{hunk}");
            assert_eq!(commands, ["cargo test -p alpha --lib b::"], "{hunk}");
            selection_pair(dir.path(), &graph, &changes, &[])
        };
        // Only the three block comment lines are comments, and the nested function that
        // follows them also selects the function around it.
        assert_eq!(parse_source(&a_text).comments, BTreeSet::from([2, 3, 4]));
        let (units, issues) = select(format!(
            "@@ -1,0 +2,4 @@\n+    /*\n+    note\n+    */\n+{nested}\n"
        ));
        assert!(issues.is_empty(), "{issues:?}");
        assert!(filters(&units).contains(&"b::".to_owned()), "{units:?}");
        // A line inside a string literal is code, also when its text names a function.
        let (units, issues) = select(format!("@@ -6,0 +7 @@\n+{quoted}\n"));
        assert!(issues.is_empty(), "{issues:?}");
        assert!(filters(&units).contains(&"b::".to_owned()), "{units:?}");
    }

    const SELECTION_USE_NAME: &str = "selection_use_target";

    /// A fixture of `src/lib.rs` holding `root` and its module declarations, `src/a.rs` holding the
    /// changed function and a test, and one further module per `(name, text, tested)`.
    fn selection_occurrence_fixture(
        root: &str,
        modules: &[(&str, &str, bool)],
    ) -> ((TempDir, CargoImpactGraph), String) {
        let mut lib = "mod a;\n".to_owned();
        for (name, _, _) in modules {
            lib.push_str(&format!("mod {name};\n"));
        }
        lib.push_str(root);
        let changed = format!(
            "{}{}",
            selection_open_fn(SELECTION_USE_NAME, "    4\n"),
            selection_case_module(&[("#[test]", "selection_use_a_case")])
        );
        let mut files = vec![
            ("src/lib.rs".to_owned(), lib),
            ("src/a.rs".to_owned(), changed.clone()),
        ];
        for (name, text, tested) in modules {
            let cases = if *tested {
                selection_case_module(&[("#[test]", &format!("selection_use_{name}_case"))])
            } else {
                String::new()
            };
            files.push((format!("src/{name}.rs"), format!("{text}{cases}")));
        }
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        (selection_fixture(&files), changed)
    }

    /// The edit of the body of the function in `src/a.rs`.
    const SELECTION_USE_EDIT: &str = "@@ -2 +2 @@\n-    3\n+    4\n";

    /// The commands of the ledger close of the affected mode over one scan.
    fn selection_occurrence_affected(
        fixture: &(TempDir, CargoImpactGraph),
        changes: &[FileChange],
    ) -> Vec<String> {
        let (units, issues, ledger, _) =
            select_from_changes(fixture.0.path(), &fixture.1, changes, &[], false);
        let mut selection = Selection {
            units,
            issues,
            ledger,
            ..Selection::default()
        };
        selection_ledger_close(&mut selection, RunMode::Affected, &fixture.1, &fixture.1);
        selection_commands_of(&selection.units)
    }

    fn selection_occurrence_modules(modules: &[&str]) -> Vec<String> {
        modules
            .iter()
            .map(|module| format!("cargo test -p alpha --lib {module}::"))
            .collect()
    }

    #[test]
    fn selection_occurrence_every_kind_of_use_selects_its_module() {
        let name = SELECTION_USE_NAME;
        let body = |text: &str| selection_case_fn("selection_use_caller", &format!("    {text}\n"));
        let uses = [
            ("b_value", body(&format!("apply({name});"))),
            ("c_turbofish", body(&format!("{name}::<u32>();"))),
            ("d_rename", format!("use crate::a::{{{name} as other}};\n")),
            ("e_static", format!("static HELD: fn() -> u32 = {name};\n")),
            ("f_const", format!("const HELD: u32 = {name}();\n")),
            ("g_argument", format!("register!({name});\n")),
            (
                "h_serde",
                format!("struct S {{\n    #[serde(default = \"crate::a::{name}\")]\n    v: u32,\n}}\n"),
            ),
            (
                "i_lines",
                format!(
                    "// é\n#[derive(Debug)]\n#[serde(\n    bound = \"]\",\n    default = r#\"{name}\"#\n)]\nstruct S;\n"
                ),
            ),
            ("j_arm", format!("macro_rules! m {{\n    () => {{ {name} }};\n}}\n")),
            (
                "k_inner",
                body(&format!("#[serde(default = \"{name}\")]\n    let held = 1;")),
            ),
            // The quote that a character literal escapes opens no literal of its own.
            (
                "l_quote",
                format!("const Q: [char; 2] = ['\\'','x'];\nstatic HELD: F = {name};\n"),
            ),
        ];
        let modules: Vec<(&str, &str, bool)> = uses
            .iter()
            .map(|(module, text)| (*module, text.as_str(), true))
            .collect();
        let (fixture, changed) = selection_occurrence_fixture("", &modules);
        let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
        assert_eq!(selection_issue_rows(&issues), []);
        let mut expected = vec!["a"];
        expected.extend(uses.iter().map(|(module, _)| *module));
        assert_eq!(
            selection_commands_of(&units),
            selection_occurrence_modules(&expected)
        );
        for unit in &units[1..] {
            assert!(unit.reason.contains(name), "{unit:?}");
        }
        let (open, _) = selection_closed_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
        assert_eq!(open, [""; 0]);
    }

    #[test]
    fn selection_occurrence_comments_plain_strings_and_other_words_select_nothing() {
        let name = SELECTION_USE_NAME;
        let body = |text: &str| selection_case_fn("selection_use_other", &format!("    {text}\n"));
        let quiet = [
            ("b_line", format!("// {name}\n/// {name}()\n//! {name}\n")),
            ("c_block", format!("/* outer /* {name} */ {name} */\n")),
            ("d_string", format!("const T: &str = \"{name}\";\n")),
            ("e_raw", format!("const T: &str = r#\"\"{name}\" #[x = \"{name}\"]\"#;\n")),
            ("f_body", body(&format!("let t = \"{name}()\";"))),
            ("g_lifetime", format!("struct S<'{name}>(&'{name} u8);\n")),
            (
                "h_words",
                format!("static HELD: u8 = {name}_more + more_{name};\n"),
            ),
            (
                "i_comment_in_attribute",
                "#[allow(\n    // selection_use_target\n    unused /* selection_use_target */\n)]\nstruct S;\n"
                    .to_owned(),
            ),
            ("j_after_attribute", format!("#[allow(unused)]\nconst T: &str = \"{name}\";\n")),
        ];
        let modules: Vec<(&str, &str, bool)> = quiet
            .iter()
            .map(|(module, text)| (*module, text.as_str(), true))
            .collect();
        // A root file only mentions the name where no use counts.
        let root = format!("// {name}\nconst T: &str = \"{name}\";\n");
        let (fixture, changed) = selection_occurrence_fixture(&root, &modules);
        let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
        assert_eq!(selection_issue_rows(&issues), []);
        assert_eq!(
            selection_commands_of(&units),
            selection_occurrence_modules(&["a"])
        );
        let (open, _) = selection_closed_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
        assert_eq!(open, [""; 0]);
    }

    #[test]
    fn selection_occurrence_inside_the_definition_does_not_count() {
        let name = SELECTION_USE_NAME;
        // The function names itself in its attribute and passes itself on, in a root file where
        // any counted use would leave it open.
        let function = selection_open_fn(
            name,
            &format!("    apply({name});\n    {name}::<u8>();\n    4\n"),
        );
        let root =
            format!("mod b;\n#[instrument(name = \"{name}\")]\n{function}static OTHER: u8 = 1;\n");
        let caller =
            selection_caller_module(name, "selection_use_b").replace("crate::a::", "crate::");
        let fixture = selection_fixture(&[("src/lib.rs", &root), ("src/b.rs", &caller)]);
        let hunk = "@@ -6 +6 @@\n-    3\n+    4\n";
        let (units, issues) = selection_of_hunk(&fixture, "src/lib.rs", &root, hunk);
        assert_eq!(selection_issue_rows(&issues), []);
        assert_eq!(
            selection_commands_of(&units),
            selection_occurrence_modules(&["b"])
        );
        let (open, _) = selection_closed_hunk(&fixture, "src/lib.rs", &root, hunk);
        assert_eq!(open, [""; 0]);
        // A use behind the closing brace, on the same line, is outside the definition.
        let beside = root.replace(
            "}\nstatic OTHER: u8 = 1;",
            &format!("}} static OTHER: F = {name};"),
        );
        let fixture = selection_fixture(&[("src/lib.rs", &beside), ("src/b.rs", &caller)]);
        let (open, _) = selection_closed_hunk(&fixture, "src/lib.rs", &beside, hunk);
        assert_eq!(open, [selection_item_of("src/lib.rs", name)]);
    }

    #[test]
    fn selection_occurrence_in_a_root_or_testless_module_leaves_the_function_open() {
        let name = SELECTION_USE_NAME;
        let used = format!("static HELD: fn() -> u32 = a::{name};\n");
        let imported = format!("pub use a::{name} as other;\n");
        let attributed = format!("#[serde(default = \"a::{name}\")]\nstruct S;\n");
        let testless = format!("static HELD: fn() -> u32 = crate::a::{name};\n");
        for (root, modules) in [
            (used.as_str(), vec![]),
            (imported.as_str(), vec![]),
            (attributed.as_str(), vec![]),
            ("", vec![("b", testless.as_str(), false)]),
        ] {
            let (fixture, changed) = selection_occurrence_fixture(root, &modules);
            let (units, issues) =
                selection_of_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
            assert_eq!(selection_issue_rows(&issues), [], "{root}");
            assert_eq!(
                selection_commands_of(&units),
                selection_occurrence_modules(&["a"])
            );
            // The task close adds a note and no unit, which `selection_closed` checks.
            let (open, _) =
                selection_closed_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
            assert_eq!(open, [selection_item_of("src/a.rs", name)], "{root}");
            let changes = selection_change_of(
                "src/a.rs",
                &selection_preimage(&changed, SELECTION_USE_EDIT),
                SELECTION_USE_EDIT,
            );
            let mut affected = selection_occurrence_affected(&fixture, &changes);
            affected.sort();
            assert_eq!(
                affected,
                ["cargo test -p alpha --lib", "cargo test -p alpha --lib a::"],
                "{root}"
            );
        }
    }

    #[test]
    fn selection_occurrence_in_a_root_test_selects_that_test_and_stays_open() {
        let name = SELECTION_USE_NAME;
        let root = format!(
            "#[test]\n{}",
            selection_case_fn(
                "selection_use_root_case",
                &format!("    apply(a::{name}::<u8>);\n    let f = {name};\n")
            )
        );
        let (fixture, changed) = selection_occurrence_fixture(&root, &[]);
        let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
        assert_eq!(selection_issue_rows(&issues), []);
        assert_eq!(filters(&units), ["a::", "selection_use_root_case"]);
        assert!(units[1].exact(), "{units:?}");
        let (open, _) = selection_closed_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
        assert_eq!(open, [selection_item_of("src/a.rs", name)]);
    }

    #[test]
    fn selection_occurrence_of_a_private_function_stays_in_its_family() {
        let name = SELECTION_USE_NAME;
        let changed = format!(
            "mod child;\n{}{}",
            selection_case_fn(name, "    4\n"),
            selection_case_module(&[("#[test]", "selection_use_a_case")])
        );
        let child = format!(
            "#[serde(default = \"super::{name}\")]\nstruct S;\n{}",
            selection_case_module(&[("#[test]", "selection_use_child_case")])
        );
        let outside = format!(
            "static HELD: u8 = {name};\n{}",
            selection_case_module(&[("#[test]", "selection_use_b_case")])
        );
        let fixture = selection_fixture(&[
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", &changed),
            ("src/a/child.rs", &child),
            ("src/b.rs", &outside),
        ]);
        let hunk = "@@ -3 +3 @@\n-    3\n+    4\n";
        let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &changed, hunk);
        assert_eq!(selection_issue_rows(&issues), []);
        assert_eq!(
            selection_commands_of(&units),
            selection_occurrence_modules(&["a", "a::child"])
        );
    }

    #[test]
    fn selection_occurrence_test_path_matches_whole_components() {
        for path in [
            "tests/cases.rs",
            "alpha/tests/common/mod.rs",
            "src/tests.rs",
            "tests.rs",
            "src/flow_test.rs",
            "src/flow_tests.rs",
        ] {
            assert!(selection_test_path(path), "{path}");
        }
        for path in [
            "src/contests.rs",
            "src/latest.rs",
            "src/attests/mod.rs",
            "testsuite/cases.rs",
            "src/tests_support.rs",
            "src/tests",
            "",
        ] {
            assert!(!selection_test_path(path), "{path}");
        }
    }

    #[test]
    fn selection_occurrence_deleted_function_of_a_file_named_like_tests_is_production_code() {
        let kept = selection_case_fn("selection_use_kept", "    4\n");
        let caller = selection_caller_module("selection_use_gone", "selection_use_b");
        let fixture = selection_fixture(&[
            ("src/lib.rs", "mod contests;\nmod b;\n"),
            ("src/contests.rs", &kept),
            ("src/b.rs", &caller),
        ]);
        let gone = selection_open_fn("selection_use_gone", "    1\n");
        let hunk = selection_hunk_text(1, &gone, 0, "");
        let (units, _) = selection_of_hunk(&fixture, "src/contests.rs", &kept, &hunk);
        assert_eq!(
            selection_commands_of(&units),
            selection_occurrence_modules(&["b"])
        );
    }

    /// A tested module `a` holding `text`, beside a root file without a use of any of its names.
    fn selection_occurrence_single(text: &str) -> ((TempDir, CargoImpactGraph), String) {
        let text = format!(
            "{text}{}",
            selection_case_module(&[("#[test]", "selection_use_a_case")])
        );
        (
            selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &text)]),
            text,
        )
    }

    #[test]
    fn selection_occurrence_removed_const_behind_a_closing_brace_is_module_level() {
        let (fixture, text) =
            selection_occurrence_single(&selection_open_fn("selection_use_kept", "    4\n"));
        for removed in [
            "const OLD: u32 = 1;\n",
            "// A removed comment counts as code.\n",
            "/* So does this one. */\n",
            "#[cfg(unix)]\n",
        ] {
            // The removed line takes the new position behind the closing brace, also beside an
            // added line.
            for added in ["", "const NEW: u32 = 2;\n"] {
                let start = if added.is_empty() { 3 } else { 4 };
                let hunk = selection_hunk_text(4, removed, start, added);
                let (open, commands) = selection_closed_hunk(&fixture, "src/a.rs", &text, &hunk);
                assert_eq!(open, ["src/a.rs line 4"], "{hunk}");
                assert_eq!(commands, selection_occurrence_modules(&["a"]), "{hunk}");
                let changes =
                    selection_change_of("src/a.rs", &selection_preimage(&text, &hunk), &hunk);
                let mut affected = selection_occurrence_affected(&fixture, &changes);
                affected.sort();
                assert_eq!(
                    affected,
                    ["cargo test -p alpha --lib", "cargo test -p alpha --lib a::"],
                    "{hunk}"
                );
            }
        }
        // A blank line holds no code, and alone it still selects its place.
        let hunk = selection_hunk_text(4, "\n", 3, "");
        let (open, _) = selection_closed_hunk(&fixture, "src/a.rs", &text, &hunk);
        assert_eq!(open, ["src/a.rs line 4"]);
    }

    #[test]
    fn selection_occurrence_removed_line_selects_the_function_of_the_pre_image() {
        // The function that held the line moved down, so its old position now sits in another one.
        let first = selection_open_fn("selection_use_first", "    1\n    1\n    1\n");
        let second = selection_open_fn("selection_use_second", "    2\n");
        let (fixture, text) = selection_occurrence_single(&format!("{first}{second}"));
        let before = format!(
            "{}{first}",
            selection_open_fn("selection_use_second", "    let s = \"} // {\";\n    2\n")
        );
        let hunk = "@@ -2 +6,0 @@\n-    let s = \"} // {\";\n";
        let changes = selection_change_of("src/a.rs", &before, hunk);
        let (units, issues, ledger, _) =
            select_from_changes(fixture.0.path(), &fixture.1, &changes, &[], false);
        assert_eq!(selection_issue_rows(&issues), []);
        assert_eq!(
            selection_commands_of(&units),
            selection_occurrence_modules(&["a"])
        );
        assert!(
            ledger
                .0
                .contains_key(&selection_function_key("src/a.rs", "selection_use_second")),
            "{ledger:?}"
        );
        assert!(
            !ledger
                .0
                .contains_key(&selection_function_key("src/a.rs", "selection_use_first")),
            "{ledger:?}"
        );
        assert!(ledger.selection_ledger_open().is_empty(), "{ledger:?}");
        // Lines of a multi-line signature, a comment and an attribute belong to their function.
        let signature = format!(
            "#[inline]\npub(crate) {}{} selection_use_first(\n    // why\n    value: u32,\n) -> u32 {{\n    value\n}}\n",
            "f", "n"
        );
        let (fixture, text_two) = selection_occurrence_single(&signature);
        for hunk in [
            "@@ -1 +0,0 @@\n-#[cold]\n",
            "@@ -3 +2,0 @@\n-    // why\n",
            "@@ -4 +3,0 @@\n-    other: u32,\n",
            "@@ -6 +5,0 @@\n-    // inside\n",
            "@@ -6 +6 @@\n-    other\n+    value\n",
        ] {
            let (open, commands) = selection_closed_hunk(&fixture, "src/a.rs", &text_two, hunk);
            assert_eq!(open, [""; 0], "{hunk}");
            assert_eq!(commands, selection_occurrence_modules(&["a"]), "{hunk}");
            let (units, _) = selection_of_hunk(&fixture, "src/a.rs", &text_two, hunk);
            assert!(units[0].reason.contains("src/a.rs"), "{text} {units:?}");
        }
    }

    #[test]
    fn selection_occurrence_removed_function_names_come_from_code_alone() {
        let (fixture, text) =
            selection_occurrence_single(&selection_open_fn("selection_use_kept", "    4\n"));
        let named = format!("{}{} selection_use_ghost() {{}}", "f", "n");
        // A comment and a raw string over several lines define no function.
        for (before, hunk) in [
            (
                format!("{text}// {named}\n"),
                format!("@@ -9 +8,0 @@\n-// {named}\n"),
            ),
            (
                format!("{text}const T: &str = r\"\n{named}\n\";\n"),
                format!("@@ -10 +9,0 @@\n-{named}\n"),
            ),
        ] {
            let changes = selection_change_of("src/a.rs", &before, &hunk);
            let (open, _) = selection_closed(fixture.0.path(), &fixture.1, &changes);
            assert_eq!(open.len(), 1, "{before} {open:?}");
            assert!(open[0].starts_with("src/a.rs line "), "{open:?}");
        }
    }

    #[test]
    fn selection_occurrence_unlisted_callers_of_a_block_member_leave_it_open() {
        let name = "selection_use_hint";
        let method = selection_case_fn(name, "        1\n    ");
        for header in [
            "impl Iterator for Held",
            "pub trait Held",
            "impl Held",
            "#[cfg(unix)] impl Iterator for Held",
        ] {
            let kept = format!("{header} {{\n}}\n");
            let (fixture, text) = selection_occurrence_single(&kept);
            let removed = format!("    {method}");
            let hunk = selection_hunk_text(2, &removed, 1, "");
            let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &text, &hunk);
            assert_eq!(selection_issue_rows(&issues), [], "{header}");
            assert_eq!(
                selection_commands_of(&units),
                selection_occurrence_modules(&["a"])
            );
            let (items, _) = selection_closed_hunk(&fixture, "src/a.rs", &text, &hunk);
            assert_eq!(items, [selection_item_of("src/a.rs", name)], "{header}");
            let changes = selection_change_of("src/a.rs", &selection_preimage(&text, &hunk), &hunk);
            let mut affected = selection_occurrence_affected(&fixture, &changes);
            affected.sort();
            assert_eq!(
                affected,
                ["cargo test -p alpha --lib", "cargo test -p alpha --lib a::"],
                "{header}"
            );
        }
        // A member of a trait impl that the line scan takes for a plain function.
        let (fixture, text) = selection_occurrence_single(&format!(
            "#[cfg(unix)] impl Iterator for Held {{\n    {method}}}\n"
        ));
        let (open, _) = selection_closed_hunk(
            &fixture,
            "src/a.rs",
            &text,
            "@@ -3 +3 @@\n-        0\n+        1\n",
        );
        assert_eq!(open, [selection_item_of("src/a.rs", name)]);
    }

    #[test]
    fn selection_occurrence_listed_callers_leave_a_function_closed() {
        let name = "selection_use_hint";
        let method = selection_case_fn(name, "        1\n    ");
        let nested = selection_case_fn(name, "        1\n    ");
        let edit = "@@ -3 +3 @@\n-        0\n+        1\n";
        // An inherent method, a function of a module and one inside a body whose signature names
        // `impl` keep their callers in the name scan.
        for text in [
            format!("impl Held {{\n    {method}}}\n"),
            format!("mod inner {{\n    {method}}}\n"),
            format!(
                "{}{} selection_use_outer() -> impl Sized {{\n    {nested}}}\n",
                "f", "n"
            ),
        ] {
            let (fixture, text) = selection_occurrence_single(&text);
            let (open, commands) = selection_closed_hunk(&fixture, "src/a.rs", &text, edit);
            assert_eq!(open, [""; 0], "{text}");
            assert_eq!(commands, selection_occurrence_modules(&["a"]), "{text}");
        }
        // A deleted function outside every block stays closed by its module.
        let (fixture, text) =
            selection_occurrence_single(&selection_open_fn("selection_use_kept", "    4\n"));
        let gone = selection_case_fn(name, "    1\n");
        let hunk = selection_hunk_text(4, &gone, 3, "");
        let (open, commands) = selection_closed_hunk(&fixture, "src/a.rs", &text, &hunk);
        assert_eq!(open, [""; 0]);
        assert_eq!(commands, selection_occurrence_modules(&["a"]));
    }

    #[test]
    fn selection_occurrence_changed_trait_method_keeps_its_named_gap() {
        let method = selection_case_fn("selection_use_hint", "        1\n    ");
        let (fixture, text) =
            selection_occurrence_single(&format!("impl Iterator for Held {{\n    {method}}}\n"));
        let edit = "@@ -3 +3 @@\n-        0\n+        1\n";
        let (_, issues) = selection_of_hunk(&fixture, "src/a.rs", &text, edit);
        assert_eq!(selection_gap_symbols(&issues), ["selection_use_hint"]);
        let (open, _) = selection_closed_hunk(&fixture, "src/a.rs", &text, edit);
        assert_eq!(open, [""; 0]);
    }

    #[test]
    fn selection_change_inside_a_macro_gives_a_named_scope_gap() {
        let definition = format!(
            "macro_rules! selection_probe_make {{\n    ($name:ident) => {{\n        {}{} $name() -> u32 {{ 1 }}\n    }};\n}}\n",
            "f", "n"
        );
        let block = "thread_local! {\n    static VALUE: u32 = 1;\n}\n";
        let in_body = selection_open_fn(
            "selection_probe_outer",
            "    let all = vec![\n        1,\n    ];\n",
        );
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        let a_text = format!("{definition}{block}{in_body}{cases}");
        let (dir, graph) = selection_outer_fixture(&a_text);
        for (line, text, name) in [
            (3, "        changed", "selection_probe_make"),
            (7, "    static VALUE: u32 = 2;", "thread_local"),
        ] {
            let hunk = format!("@@ -{line} +{line} @@\n-old\n+{text}\n");
            let changes = selection_change_of("src/a.rs", &a_text, &hunk);
            let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
            assert_eq!(selection_gap_symbols(&issues), [name], "{issues:?}");
            assert!(issues[0]
                .detail
                .as_deref()
                .unwrap()
                .contains("inside a macro"));
            assert_eq!(filters(&units), ["a::"], "{units:?}");
        }
        let changes = selection_change_of(
            "src/a.rs",
            &a_text,
            "@@ -11 +11 @@\n-        0,\n+        1,\n",
        );
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(filters(&units).contains(&"b::".to_owned()), "{units:?}");
    }

    #[test]
    fn selection_line_removed_from_a_deleted_macro_block_gives_a_scope_gap() {
        let a_text = selection_case_fn("selection_probe_outer", "    1\n");
        let (dir, graph) = selection_outer_fixture(&a_text);
        let before = format!("{a_text}thread_local! {{\n    static VALUE: u32 = 1;\n}}\n");
        let changes = selection_change_of(
            "src/a.rs",
            &before,
            "@@ -4,3 +3,0 @@\n-thread_local! {\n-    static VALUE: u32 = 1;\n-}\n",
        );
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(units.is_empty(), "{units:?}");
        let (open, commands) = selection_closed(dir.path(), &graph, &changes);
        assert!(
            open.is_empty() && commands.is_empty(),
            "{open:?} {commands:?}"
        );
        assert_eq!(
            selection_gap_symbols(&issues),
            ["thread_local"],
            "{issues:?}"
        );
    }

    const SELECTION_PRIVATE_NAME: &str = "selection_probe_text";

    /// A function named `SELECTION_PRIVATE_NAME` behind `modifier`.
    fn selection_private_named(modifier: &str) -> String {
        format!(
            "{modifier}{}",
            selection_case_fn(SELECTION_PRIVATE_NAME, "    4\n")
        )
    }

    /// A function `<prefix>_caller` that calls the shared name by `path`, and one test.
    fn selection_private_caller(path: &str, prefix: &str) -> String {
        format!(
            "{}{}",
            selection_case_fn(
                &format!("{prefix}_caller"),
                &format!("    {path}{SELECTION_PRIVATE_NAME}();\n")
            ),
            selection_case_module(&[("#[test]", &format!("{prefix}_case"))])
        )
    }

    /// Changes the body line of the first function named `SELECTION_PRIVATE_NAME` in `path`.
    fn selection_private_change(
        files: &[(&str, &str)],
        path: &str,
    ) -> (Vec<SelectionUnit>, Vec<Issue>) {
        let fixture = selection_fixture(files);
        let text = files.iter().find(|(file, _)| *file == path).unwrap().1;
        let line = 2 + text
            .lines()
            .position(|line| line.contains(SELECTION_PRIVATE_NAME) && line.ends_with('{'))
            .unwrap();
        let hunk = format!("@@ -{line} +{line} @@\n-    3\n+    4\n");
        selection_of_hunk(&fixture, path, text, &hunk)
    }

    /// `src/a.rs` holds `a_text`, and `src/b.rs` holds a private function of the same name.
    fn selection_private_pair(a_text: &str) -> (Vec<SelectionUnit>, Vec<Issue>) {
        let b_text = format!(
            "{}{}",
            selection_private_named(""),
            selection_private_caller("", "selection_probe_b")
        );
        selection_private_change(
            &[
                ("src/lib.rs", "mod a;\nmod b;\n"),
                ("src/a.rs", a_text),
                ("src/b.rs", &b_text),
            ],
            "src/a.rs",
        )
    }

    #[test]
    fn selection_private_same_name_functions_select_the_defining_file_and_its_children() {
        let a_text = format!(
            "mod child;\n{}{}",
            selection_private_named(""),
            selection_case_module(&[("#[test]", "selection_probe_a_case")])
        );
        let b_text = format!(
            "{}{}",
            selection_private_named(""),
            selection_private_caller("", "selection_probe_b")
        );
        let child = selection_private_caller("super::", "selection_probe_child");
        let files = [
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", a_text.as_str()),
            ("src/a/child.rs", child.as_str()),
            ("src/b.rs", b_text.as_str()),
        ];
        let (units, issues) = selection_private_change(&files, "src/a.rs");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::", "a::child::"], "{units:?}");
        assert!(
            units[1]
                .reason
                .contains("direct caller selection_probe_child_caller"),
            "{units:?}"
        );
        let (units, issues) = selection_private_change(&files, "src/b.rs");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["b::"], "{units:?}");
        // A unique private name has the same callers.
        let outsider = selection_private_caller("crate::a::", "selection_probe_c");
        let (units, issues) = selection_private_change(
            &[
                ("src/lib.rs", "mod a;\nmod c;\n"),
                ("src/a.rs", &a_text),
                ("src/a/child.rs", &child),
                ("src/c.rs", &outsider),
            ],
            "src/a.rs",
        );
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::", "a::child::"], "{units:?}");
    }

    #[test]
    fn selection_private_root_function_selects_calls_and_value_uses_in_child_modules() {
        let root = format!("mod b;\nmod c;\nmod d;\n{}", selection_private_named(""));
        let own = format!(
            "{}{}",
            selection_private_named(""),
            selection_case_module(&[("#[test]", "selection_probe_b_case")])
        );
        let call = selection_private_caller("crate::", "selection_probe_c");
        let value = format!(
            "use super::{SELECTION_PRIVATE_NAME};\n{}{}",
            selection_case_fn(
                "selection_probe_d_caller",
                &format!("    run({SELECTION_PRIVATE_NAME});\n")
            ),
            selection_case_module(&[("#[test]", "selection_probe_d_case")])
        );
        let (units, issues) = selection_private_change(
            &[
                ("src/lib.rs", &root),
                ("src/b.rs", &own),
                ("src/c.rs", &call),
                ("src/d.rs", &value),
            ],
            "src/lib.rs",
        );
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["c::", "d::"], "{units:?}");
    }

    #[test]
    fn selection_pub_crate_same_name_function_keeps_the_scope_gap() {
        for modifier in [
            "pub ",
            "pub(crate) ",
            "pub(super) ",
            "pub(in crate::a) ",
            "pub(crate)\n#[inline]\n",
            "pub(crate) const unsafe ",
            "#[no_mangle]\nextern \"C\" ",
        ] {
            let a_text = selection_private_named(modifier);
            let (units, issues) = selection_private_pair(&a_text);
            assert_eq!(
                selection_gap_symbols(&issues),
                [SELECTION_PRIVATE_NAME],
                "{modifier} {issues:?}"
            );
            assert!(units.is_empty(), "{modifier} {units:?}");
        }
        // A private function in a module without tests selects nothing, so it keeps the gap.
        for modifier in ["", "async ", "unsafe ", "const ", "#[inline]\n"] {
            let a_text = selection_private_named(modifier);
            let (units, issues) = selection_private_pair(&a_text);
            let place = format!("src/a.rs:{}", 1 + modifier.matches('\n').count());
            assert!(units.is_empty(), "{modifier} {units:?}");
            assert_eq!(
                selection_issue_rows(&issues),
                [selection_shared_row(
                    "src/a.rs",
                    &[&place, "src/b.rs:1"],
                    ""
                )],
                "{modifier}"
            );
        }
    }

    /// The kind, path, symbol and detail of each issue.
    type SelectionIssueRow = (IssueKind, Option<String>, Option<String>, Option<String>);

    fn selection_issue_rows(issues: &[Issue]) -> Vec<SelectionIssueRow> {
        issues
            .iter()
            .map(|issue| {
                (
                    issue.kind,
                    issue.path.clone(),
                    issue.symbol.clone(),
                    issue.detail.clone(),
                )
            })
            .collect()
    }

    /// The gap for `SELECTION_PRIVATE_NAME` with a definition at each of `places`.
    fn selection_shared_row(path: &str, places: &[&str], tail: &str) -> SelectionIssueRow {
        let name = SELECTION_PRIVATE_NAME;
        let count = places.len();
        let places = places.join(", ");
        (
            IssueKind::ScopeGap,
            Some(path.to_owned()),
            Some(name.to_owned()),
            Some(format!(
                "symbol {name} has {count} candidate definitions at {places}, so callers cannot be selected uniquely{tail}"
            )),
        )
    }

    /// A tests root file with the private function and then `rest`, next to a library file with a
    /// private function of the same name. The private function of the tests root file changes.
    fn selection_tests_root_change(rest: &str) -> (Vec<SelectionUnit>, Vec<Issue>) {
        let root = format!("{}{rest}", selection_private_named(""));
        let other = selection_private_named("");
        let mut fixture = selection_fixture(&[("tests/cases.rs", &root), ("src/lib.rs", &other)]);
        fixture
            .1
            .target_roots
            .insert(alpha_target(), "tests/cases.rs".to_owned());
        let hunk = "@@ -2 +2 @@\n-    3\n+    4\n";
        selection_of_hunk(&fixture, "tests/cases.rs", &root, hunk)
    }

    /// A function named `function` that only calls `callee`.
    fn selection_probe_calls(function: &str, callee: &str) -> String {
        selection_case_fn(function, &format!("    {callee}();\n"))
    }

    /// The gap of a change in `selection_tests_root_change`.
    fn selection_tests_root_row() -> SelectionIssueRow {
        selection_shared_row("tests/cases.rs", &["src/lib.rs:1", "tests/cases.rs:1"], "")
    }

    #[test]
    fn selection_private_tests_root_function_with_only_a_helper_caller_keeps_the_scope_gap() {
        let rest = format!(
            "{}#[test]\n{}",
            selection_probe_calls("selection_probe_helper", SELECTION_PRIVATE_NAME),
            selection_probe_calls("selection_probe_root_case", "selection_probe_helper")
        );
        let (units, issues) = selection_tests_root_change(&rest);
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(selection_issue_rows(&issues), [selection_tests_root_row()]);
    }

    #[test]
    fn selection_private_root_function_with_a_test_and_a_helper_caller_keeps_the_scope_gap() {
        let test = format!(
            "#[test]\n{}",
            selection_probe_calls("selection_probe_root_case", SELECTION_PRIVATE_NAME)
        );
        // The test caller alone covers the function.
        let (units, issues) = selection_tests_root_change(&test);
        assert_eq!(filters(&units), ["selection_probe_root_case"], "{units:?}");
        assert_eq!(selection_issue_rows(&issues), []);
        let helper = selection_probe_calls("selection_probe_helper", SELECTION_PRIVATE_NAME);
        let (units, issues) = selection_tests_root_change(&format!("{test}{helper}"));
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(selection_issue_rows(&issues), [selection_tests_root_row()]);
    }

    #[test]
    fn selection_private_function_in_a_module_without_tests_keeps_the_scope_gap() {
        let a_text = format!(
            "{}pub {}",
            selection_private_named(""),
            selection_probe_calls("selection_probe_entry", SELECTION_PRIVATE_NAME)
        );
        let (units, issues) = selection_private_pair(&a_text);
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(
            selection_issue_rows(&issues),
            [selection_shared_row(
                "src/a.rs",
                &["src/a.rs:1", "src/b.rs:1"],
                ""
            )]
        );
    }

    #[test]
    fn selection_private_caller_in_a_child_module_uses_the_unit_of_that_child() {
        let child = selection_probe_calls(
            "selection_probe_child_caller",
            &format!("super::{SELECTION_PRIVATE_NAME}"),
        );
        let other = selection_private_named("");
        let a_text = format!(
            "mod child;\n{}{}",
            selection_private_named(""),
            selection_case_module(&[("#[test]", "selection_probe_a_case")])
        );
        // The changed module has a test and the caller module has none.
        let (units, issues) = selection_private_change(
            &[
                ("src/lib.rs", "mod a;\nmod b;\n"),
                ("src/a.rs", &a_text),
                ("src/a/child.rs", &child),
                ("src/b.rs", &other),
            ],
            "src/a.rs",
        );
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(
            selection_issue_rows(&issues),
            [selection_shared_row(
                "src/a.rs",
                &["src/a.rs:2", "src/b.rs:1"],
                ""
            )]
        );
    }

    #[test]
    fn selection_unique_private_function_without_module_tests_selects_outside_callers() {
        let a_text = selection_private_named("");
        let outsider = selection_private_caller("crate::a::", "selection_probe_c");
        let files = [
            ("src/lib.rs", "mod a;\nmod c;\n"),
            ("src/a.rs", a_text.as_str()),
            ("src/c.rs", outsider.as_str()),
        ];
        let (units, issues) = selection_private_change(&files, "src/a.rs");
        assert_eq!(filters(&units), ["c::"], "{units:?}");
        assert_eq!(selection_issue_rows(&issues), []);
        // The module of the function has no test, so the caller module is not enough.
        let (open, commands) = selection_closed_hunk(
            &selection_fixture(&files),
            "src/a.rs",
            &a_text,
            "@@ -2 +2 @@\n-    3\n+    4\n",
        );
        assert_eq!(open, [format!("src/a.rs fn {SELECTION_PRIVATE_NAME}")]);
        assert_eq!(commands, ["cargo test -p alpha --lib c::"]);
    }

    #[test]
    fn selection_private_helper_with_covered_callers_selects_its_module_without_a_gap() {
        let module = |prefix: &str| {
            format!(
                "{}{}#[cfg(test)]\nmod tests {{\n    #[test]\n    fn {prefix}_case() {{\n        super::{prefix}_caller();\n    }}\n}}\n",
                selection_private_named(""),
                selection_probe_calls(&format!("{prefix}_caller"), SELECTION_PRIVATE_NAME)
            )
        };
        let (a_text, b_text) = (module("selection_probe_a"), module("selection_probe_b"));
        let (units, issues) = selection_private_change(
            &[
                ("src/lib.rs", "mod a;\nmod b;\n"),
                ("src/a.rs", &a_text),
                ("src/b.rs", &b_text),
            ],
            "src/a.rs",
        );
        assert_eq!(filters(&units), ["a::"], "{units:?}");
        assert_eq!(selection_issue_rows(&issues), []);
    }

    #[test]
    fn selection_include_with_its_path_on_a_later_line_keeps_the_scope_gap() {
        let a_text = format!(
            "{}{}",
            selection_private_named(""),
            selection_case_module(&[("#[test]", "selection_probe_a_case")])
        );
        // The macro name is a format argument, so no scan of this file sees an inclusion.
        let b_text = format!(
            "{}{}!(\n    concat!(\"a\", \".rs\")\n);\n",
            selection_private_named(""),
            "include"
        );
        let (units, issues) = selection_private_change(
            &[
                ("src/lib.rs", "mod a;\nmod b;\n"),
                ("src/a.rs", &a_text),
                ("src/b.rs", &b_text),
            ],
            "src/a.rs",
        );
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(b_text.lines().nth(3), Some(concat!("include", "!(")));
        assert_eq!(
            selection_issue_rows(&issues),
            [selection_shared_row(
                "src/a.rs",
                &["src/a.rs:1", "src/b.rs:1"],
                "; the dynamic include at src/b.rs:4 can hide its callers"
            )]
        );
    }

    #[test]
    fn selection_private_rule_follows_the_innermost_block_of_a_method() {
        let method = selection_private_named("");
        for open in [
            "impl Wrapper for Held {\n",
            "pub trait Wrapper {\n",
            "impl Wrapper\n    for Held {\n",
            "impl<const N: usize> Wrapper<{ N }> for Held {\n",
            "selection_probe_wrap! {\n",
            "selection_probe_wrap!(\n",
        ] {
            let close = if open.ends_with("(\n") { ");" } else { "}" };
            let a_text = format!("{open}{method}{close}\n");
            assert!(!parse_source(&a_text).defs[0].private, "{open}");
            let (units, issues) = selection_private_pair(&a_text);
            assert!(units.is_empty(), "{open} {units:?}");
            assert!(
                !selection_gap_symbols(&issues).is_empty(),
                "{open} {issues:?}"
            );
        }
        // A trait impl on one line has no modifier either.
        let line = format!(
            "impl Wrapper for Held {{ {}{} {SELECTION_PRIVATE_NAME}() {{}} }}\n",
            "f", "n"
        );
        assert!(!parse_source(&line).defs[0].private);
        for open in ["impl Held {\n", "mod inner {\n", "impl<T> Held<T> {\n"] {
            let a_text = format!(
                "{open}{method}}}\n{}",
                selection_case_module(&[("#[test]", "selection_probe_a_case")])
            );
            let (units, issues) = selection_private_pair(&a_text);
            assert!(issues.is_empty(), "{open} {issues:?}");
            assert_eq!(filters(&units), ["a::"], "{open} {units:?}");
        }
    }

    #[test]
    fn selection_visibility_on_either_side_of_a_change_keeps_the_scope_gap() {
        let private = selection_private_named("");
        let public = selection_private_named("pub ");
        let split = selection_private_named("pub(crate)\n");
        let signature = private.lines().next().unwrap();
        // Two other definitions keep the name shared after a deletion.
        let b_text = format!(
            "{}impl Held {{\n{}}}\n",
            selection_private_named(""),
            selection_private_named("")
        );
        let select = |before: &str, after: &str, hunk: &str| {
            let fixture = selection_fixture(&[
                ("src/lib.rs", "mod a;\nmod b;\n"),
                ("src/a.rs", after),
                ("src/b.rs", &b_text),
            ]);
            let changes = selection_change_of("src/a.rs", before, hunk);
            selection_pair(fixture.0.path(), &fixture.1, &changes, &[])
        };
        let removed_inline = format!("@@ -1 +1 @@\n-pub {signature}\n+{signature}\n");
        let added_inline = format!("@@ -1 +1 @@\n-{signature}\n+pub {signature}\n");
        // The modifier line goes away while the body also changes.
        let removed_line = "@@ -1 +0,0 @@\n-pub(crate)\n@@ -3 +2 @@\n-    3\n+    4\n";
        for (before, after, hunk) in [
            (&public, &private, removed_inline.as_str()),
            (&private, &public, added_inline.as_str()),
            (&split, &private, removed_line),
            (&private, &split, "@@ -0,0 +1 @@\n+pub(crate)\n"),
        ] {
            let (units, issues) = select(before, after, hunk);
            assert!(units.is_empty(), "{hunk} {units:?}");
            assert_eq!(
                selection_gap_symbols(&issues),
                [SELECTION_PRIVATE_NAME],
                "{hunk} {issues:?}"
            );
        }
        // A deleted function is judged by the pre-image.
        let kept = format!(
            "{}{}",
            selection_case_fn("selection_probe_kept", "    4\n"),
            selection_case_module(&[("#[test]", "selection_probe_kept_case")])
        );
        for (gone, gaps, selected) in [(&private, 0, vec!["a::"]), (&split, 1, vec![])] {
            let before = format!("{kept}{gone}");
            let first = 1 + kept.lines().count();
            let hunk = selection_hunk_text(first, gone, first - 1, "");
            let (units, issues) = select(&before, &kept, &hunk);
            assert_eq!(filters(&units), selected, "{hunk} {units:?}");
            let named = selection_gap_symbols(&issues)
                .into_iter()
                .filter(|symbol| *symbol == SELECTION_PRIVATE_NAME)
                .count();
            assert_eq!(named, gaps, "{hunk} {issues:?}");
        }
    }

    #[test]
    fn selection_private_function_outside_the_module_map_keeps_the_scope_gap() {
        let other = selection_private_named("");
        let held = selection_private_named("");
        let inclusion = format!("{}!(\"held.rs\");\n", "include");
        for root in [
            inclusion.clone(),
            format!("mod held;\nmod a {{\n{inclusion}}}\n"),
        ] {
            let (units, issues) = selection_private_change(
                &[
                    ("src/lib.rs", &format!("mod b;\n{root}")),
                    ("src/held.rs", &held),
                    ("src/b.rs", &other),
                ],
                "src/held.rs",
            );
            assert!(units.is_empty(), "{root} {units:?}");
            assert_eq!(
                selection_gap_symbols(&issues),
                [SELECTION_PRIVATE_NAME],
                "{root} {issues:?}"
            );
        }
    }

    #[test]
    fn selection_private_function_with_unlisted_callers_keeps_the_scope_gap() {
        let other = selection_private_named("");
        let child = selection_private_caller("super::", "selection_probe_child");
        let name = SELECTION_PRIVATE_NAME;
        // A child module that the module map does not follow.
        for declaration in [
            "mod inner {\n    mod child;\n}\n",
            "#[path = \"a/child.rs\"]\n#[cfg(unix)]\nmod renamed;\n",
            "#[cfg_attr(unix, path = \"a/child.rs\")]\nmod renamed;\n",
        ] {
            let a_text = format!("{declaration}{}", selection_private_named(""));
            let (units, issues) = selection_private_change(
                &[
                    ("src/lib.rs", "mod a;\nmod b;\n"),
                    ("src/a.rs", &a_text),
                    ("src/a/child.rs", &child),
                    ("src/b.rs", &other),
                ],
                "src/a.rs",
            );
            assert_eq!(
                selection_gap_symbols(&issues),
                [name],
                "{declaration} {issues:?}"
            );
            assert!(units.is_empty(), "{declaration} {units:?}");
        }
        // A root file text outside every function that can call it from elsewhere.
        for outside in [
            format!("static HOOKS: [fn() -> u32; 1] = [{name}];\n"),
            format!("use self::{name} as renamed;\n"),
            format!("macro_rules! selection_probe_run {{\n    () => {{ {name}() }};\n}}\n"),
        ] {
            let root = format!("mod b;\n{}{outside}", selection_private_named(""));
            let (units, issues) = selection_private_change(
                &[("src/lib.rs", &root), ("src/b.rs", &other)],
                "src/lib.rs",
            );
            assert_eq!(
                selection_gap_symbols(&issues),
                [name],
                "{outside} {issues:?}"
            );
            assert!(units.is_empty(), "{outside} {units:?}");
        }
    }

    #[test]
    fn selection_private_callers_follow_path_modules_and_included_text() {
        let inclusion = format!("{}!(\"inserted.rs\");\n", "include");
        let a_text = format!(
            "#[path = \"moved.rs\"]\nmod moved;\n{inclusion}{}{}",
            selection_private_named(""),
            selection_case_module(&[("#[test]", "selection_probe_a_case")])
        );
        let moved = selection_private_caller("super::", "selection_probe_moved");
        let inserted = format!(
            "#[test]\n{}",
            selection_case_fn(
                "selection_probe_inserted_case",
                &format!("    {SELECTION_PRIVATE_NAME}();\n")
            )
        );
        let other = selection_private_named("");
        let files = [
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", a_text.as_str()),
            ("src/moved.rs", moved.as_str()),
            ("src/inserted.rs", inserted.as_str()),
            ("src/b.rs", other.as_str()),
        ];
        let (units, issues) = selection_private_change(&files, "src/a.rs");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::", "a::moved::"], "{units:?}");
        // The included file is in no module, so its caller opens the function.
        let line = 2 + a_text
            .lines()
            .position(|line| line.contains(SELECTION_PRIVATE_NAME))
            .unwrap();
        let (open, commands) = selection_closed_hunk(
            &selection_fixture(&files),
            "src/a.rs",
            &a_text,
            &format!("@@ -{line} +{line} @@\n-    3\n+    4\n"),
        );
        assert_eq!(open, [format!("src/a.rs fn {SELECTION_PRIVATE_NAME}")]);
        assert_eq!(commands.len(), 2, "{commands:?}");
    }

    #[test]
    fn selection_private_function_in_a_target_root_trusts_only_resolvable_modules() {
        for (declaration, listed) in [("#[path = \"helpers.rs\"]\n", true), ("", false)] {
            let root = format!(
                "{declaration}mod helpers;\n{}#[test]\n{}",
                selection_private_named(""),
                selection_case_fn(
                    "selection_probe_root_case",
                    &format!("    {SELECTION_PRIVATE_NAME}();\n")
                )
            );
            let other = selection_private_named("");
            let mut fixture = selection_fixture(&[
                ("tests/cases.rs", &root),
                ("tests/helpers.rs", ""),
                ("tests/cases/helpers.rs", ""),
                ("src/lib.rs", &other),
            ]);
            fixture
                .1
                .target_roots
                .insert(alpha_target(), "tests/cases.rs".to_owned());
            let line = 2 + root
                .lines()
                .position(|line| line.contains(SELECTION_PRIVATE_NAME))
                .unwrap();
            let hunk = format!("@@ -{line} +{line} @@\n-    3\n+    4\n");
            let (units, issues) = selection_of_hunk(&fixture, "tests/cases.rs", &root, &hunk);
            if listed {
                assert!(issues.is_empty(), "{issues:?}");
                assert_eq!(filters(&units), ["selection_probe_root_case"], "{units:?}");
            } else {
                assert!(units.is_empty(), "{units:?}");
                assert_eq!(
                    selection_gap_symbols(&issues),
                    [SELECTION_PRIVATE_NAME],
                    "{issues:?}"
                );
            }
        }
    }

    #[test]
    fn selection_impl_header_split_before_for_is_a_trait_impl() {
        let method = selection_case_fn("selection_probe_show", "");
        let split = format!("impl<T> Show<T>\n    for Wrapper<T>\n{{\n{method}}}\n");
        let array = format!("impl From<[u8; 4]>\n    for Wrapper\n{{\n{method}}}\n");
        let inherent = format!("impl<T> Wrapper<T>\nwhere\n    T: Copy,\n{{\n{method}}}\n");
        let context = |text: &str| parse_source(text).defs[0].context;
        assert_eq!(context(&split), Context::TraitMethod);
        assert_eq!(context(&array), Context::TraitMethod);
        assert_eq!(context(&inherent), Context::Plain);
        let (dir, graph) = selection_outer_fixture(&split);
        let changes = selection_change_of("src/a.rs", &split, "@@ -5 +5 @@\n-old\n+}\n");
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(
            selection_gap_symbols(&issues),
            ["selection_probe_show"],
            "{issues:?}"
        );
    }

    #[test]
    fn selection_same_line_test_attribute_is_recognized_for_its_function_only() {
        let text = format!(
            "#[test] {}{}",
            selection_case_fn("selection_probe_inline", ""),
            selection_case_fn("selection_probe_next", "")
        );
        let parsed = parse_source(&text);
        let marks: Vec<_> = parsed
            .defs
            .iter()
            .map(|def| (def.is_test, def.marks.plain))
            .collect();
        assert_eq!(marks, [(true, true), (false, false)]);
        let split = format!(
            "#[test_case(\n    1\n)]\n{}",
            selection_case_fn("selection_probe_split", "")
        );
        assert!(parse_source(&split).defs[0].marks.other);
    }

    #[test]
    fn selection_module_with_only_unrecognized_test_attributes_gives_a_scope_gap() {
        for (attribute, selected) in [
            ("#[tokio::test]", true),
            ("#[test_case(1)]", false),
            ("#[rstest]", false),
        ] {
            let outer = selection_case_fn("selection_probe_outer", "    1\n");
            let cases = selection_case_module(&[(attribute, "selection_probe_a_case")]);
            let a_text = format!("{outer}{cases}");
            let (dir, graph) =
                selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &a_text)]);
            let changes = selection_change_of("src/a.rs", &a_text, "@@ -2 +2 @@\n-    0\n+    1\n");
            let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
            assert_eq!(
                selection_gap_symbols(&issues),
                ["selection_probe_a_case"],
                "{attribute} {issues:?}"
            );
            assert_eq!(!units.is_empty(), selected, "{attribute} {units:?}");
        }
        let mixed = format!(
            "{}{}",
            selection_case_fn("selection_probe_outer", "    1\n"),
            selection_case_module(&[
                ("#[rstest]", "selection_probe_a_case"),
                ("#[test]", "selection_probe_b_case")
            ])
        );
        let (dir, graph) = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &mixed)]);
        let changes = selection_change_of("src/a.rs", &mixed, "@@ -2 +2 @@\n-    0\n+    1\n");
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&units), ["a::"]);
    }

    #[test]
    fn selection_root_caller_with_an_unrecognized_test_attribute_gives_a_scope_gap() {
        let root = format!(
            "{}#[rstest]\n{}",
            selection_case_fn("selection_probe_outer", "    1\n"),
            selection_case_fn(
                "selection_probe_root_case",
                "    selection_probe_outer();\n"
            )
        );
        let (dir, graph) = selection_fixture(&[("src/lib.rs", &root)]);
        let changes = selection_change_of("src/lib.rs", &root, "@@ -2 +2 @@\n-    0\n+    1\n");
        let (units, issues) = selection_pair(dir.path(), &graph, &changes, &[]);
        assert!(units.is_empty(), "{units:?}");
        assert_eq!(
            selection_gap_symbols(&issues),
            ["selection_probe_root_case"],
            "{issues:?}"
        );
    }

    /// A Cargo package whose library reads `docs/guide.md`, with one commit that changes it.
    fn selection_read_document_repo() -> (TempDir, String, String) {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
        );
        let library = format!(
            "pub const GUIDE: &str = {}{}(\"../docs/guide.md\");\n",
            "include_", "str!"
        );
        write("src/lib.rs", &library);
        write(".dev/project.md", &selection_doc_units_project("\"docs/\""));
        write("docs/guide.md", "guide\n");
        selection_doc_units_git(root, &["init", "-q"]);
        selection_doc_units_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "base"]);
        let base = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
        selection_doc_units_git(root, &["checkout", "-q", "-b", "feature"]);
        write("docs/guide.md", "new\n");
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "document"]);
        let head = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
        (dir, base, head)
    }

    #[test]
    fn selection_run_with_claims_excludes_every_member_claims_file() {
        let (dir, base, _) = selection_read_document_repo();
        let root = dir.path();
        let prompt = root.join("alpha.prompt.md");
        std::fs::write(&prompt, "## Tasks\n- [ ] alpha - documents\n").unwrap();
        // The head also changes the claims tables of two other plans.
        let claims = [".dev/plans/one.claims.md", ".dev/plans/two.claims.md"];
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        for path in claims {
            std::fs::write(root.join(path), "| claim |\n").unwrap();
        }
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "-m", "claims of two plans"]);
        let head = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
        let request = SelectionRequest {
            root,
            mode: RunMode::Affected,
            prompt: Some(&prompt),
            task: None,
            base: Some(&base),
            head: Some(&head),
            previous: None,
        };
        // A claims table that the selection does not leave out is a changed path that no test reads.
        let reported = |selection: &Selection, path: &str| {
            selection.notes.iter().any(|note| note.path == path)
        };
        let plain = run_selection(&request);
        for path in claims {
            assert!(reported(&plain, path), "{path}: {plain:?}");
        }
        let extra: Vec<PathBuf> = claims.iter().map(PathBuf::from).collect();
        let shared = run_selection_with_claims(&request, &extra);
        for path in claims {
            assert!(!reported(&shared, path), "{path}: {shared:?}");
        }
        assert_eq!(
            shared.units.len(),
            plain.units.len(),
            "the claims tables select no unit"
        );
        // An empty list is the selection of a single plan.
        let same = run_selection_with_claims(&request, &[]);
        assert_eq!(format!("{same:?}"), format!("{plain:?}"));
    }

    #[test]
    fn selection_document_read_by_a_target_gets_cargo_and_documentation_units() {
        let (dir, base, head) = selection_read_document_repo();
        let root = dir.path();
        let prompt = root.join("alpha.prompt.md");
        std::fs::write(
            &prompt,
            format!("## Tasks\n- [ ] alpha - documents\n## Status\n\nTask Base Commit: {base}\n"),
        )
        .unwrap();
        for mode in [RunMode::Task, RunMode::Affected] {
            let selection = run_selection(&SelectionRequest {
                root,
                mode,
                prompt: Some(&prompt),
                task: Some("alpha"),
                base: Some(&base),
                head: Some(&head),
                previous: None,
            });
            assert!(selection.issues.is_empty(), "{selection:?}");
            let cargo = selection
                .units
                .iter()
                .any(|unit| unit.kind == UnitKind::Test && unit.selector == "--lib");
            if mode == RunMode::Affected {
                assert!(cargo, "{selection:?}");
            } else {
                // A constant outside every function names no test, so the task mode leaves the
                // document to the first finalize round, and the documentation units stay.
                assert!(!cargo, "{selection:?}");
                assert_eq!(
                    selection_finalize_notes(&selection),
                    ["docs/guide.md"],
                    "{selection:?}"
                );
            }
            assert_eq!(
                selection_doc_units_commands(&selection.units),
                [
                    "node tools/writing/check.mjs --required",
                    "node tools/writing/check-recurring.mjs"
                ],
                "{selection:?}"
            );
        }
    }

    /// A graph with the library of `alpha` and one integration test target.
    fn selection_two_targets() -> (TempDir, CargoImpactGraph) {
        let module = format!(
            "{}#[cfg(test)]\nmod nothing {{}}\n",
            selection_case_module(&[("#[test]", "c_case"), ("#[rstest]", "c_table"),])
        );
        let integration = format!("#[test]\n{}", selection_case_fn("outside_case", ""));
        let (dir, mut graph) =
            selection_fixture(&[("src/lib.rs", "mod c;\n"), ("src/c.rs", &module)]);
        let target = CargoTestTarget {
            package: "alpha".into(),
            kind: "test".into(),
            name: "outside".into(),
        };
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/outside.rs"), integration).unwrap();
        graph
            .target_roots
            .insert(target.clone(), "tests/outside.rs".to_owned());
        graph.targets.insert(target);
        (dir, graph)
    }

    /// Failures mode over one earlier unit whose results are `results`.
    fn selection_rerun(
        dir: &Path,
        graph: &CargoImpactGraph,
        unit: &SelectionUnit,
        results: serde_json::Value,
    ) -> (Vec<SelectionUnit>, Vec<Issue>) {
        let mut record = record_with(unit, "h");
        record["units"] = results;
        let path = selection_write_record(dir, ".dev/pipeline/test-runs/r1/run.json", &record);
        let failed = selection_previous_outcome(dir, &path).unwrap();
        retain_existing(dir, graph, failed)
    }

    fn selection_failed_case(case: &str) -> serde_json::Value {
        serde_json::json!([{"unit_id": "unit-001-2", "status": "failed", "case": case}])
    }

    #[test]
    fn selection_failed_case_reruns_only_that_case() {
        let (dir, graph) = selection_two_targets();
        let (kept, issues) = selection_rerun(
            dir.path(),
            &graph,
            &failed_unit("c::"),
            selection_failed_case("c::tests::c_case"),
        );
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(
            kept[0].command,
            "cargo test -p alpha --lib c::tests::c_case -- --exact"
        );
        assert_eq!(kept[0].reason, "previous failure unit-001");
        let (kept, issues) = selection_rerun(
            dir.path(),
            &graph,
            &failed_unit("c::"),
            selection_failed_case("c::tests::c_table::case_1"),
        );
        assert!(issues.is_empty() && kept.len() == 1, "{kept:?} {issues:?}");
    }

    #[test]
    fn selection_deleted_case_with_a_surviving_module_gives_a_scope_gap() {
        let (dir, graph) = selection_two_targets();
        let (kept, issues) = selection_rerun(
            dir.path(),
            &graph,
            &failed_unit("c::"),
            selection_failed_case("c::tests::c_cas"),
        );
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].symbol.as_deref(), Some("c::tests::c_cas"));
        assert!(issues[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("deleted or renamed"));
    }

    #[test]
    fn selection_whole_unit_failure_covers_its_failed_cases() {
        let (dir, graph) = selection_two_targets();
        let results = serde_json::json!([
            {"unit_id": "unit-001-0", "status": "failed", "case": "c::tests::c_case"},
            {"unit_id": "unit-001-1", "status": "zero-cases"},
        ]);
        let (kept, issues) = selection_rerun(dir.path(), &graph, &failed_unit("c::"), results);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(filters(&kept), ["c::"]);
    }

    #[test]
    fn selection_case_of_a_unit_without_a_selector_reruns_in_its_own_target() {
        let (dir, graph) = selection_two_targets();
        let declared = cargo_tests::parse_acceptance(&["cargo test -p alpha case".into()]).unwrap();
        for mut unit in [
            cargo_tests::declared_units(&declared).0.remove(0),
            cargo_tests::baseline_units(&declared, "abc123").remove(0),
        ] {
            unit.id = "unit-001".into();
            let (kept, issues) = selection_rerun(
                dir.path(),
                &graph,
                &unit,
                selection_failed_case("outside_case"),
            );
            assert!(issues.is_empty(), "{issues:?}");
            assert_eq!(kept.len(), 1, "{kept:?}");
            assert_eq!(kept[0].selector, "--test outside");
            assert_eq!(kept[0].kind, unit.kind);
            assert_eq!(kept[0].bound_commit, unit.bound_commit);
            assert!(kept[0].exact());
            let (kept, issues) = selection_rerun(
                dir.path(),
                &graph,
                &unit,
                selection_failed_case("gone_case"),
            );
            assert!(kept.is_empty() && issues.len() == 1, "{kept:?} {issues:?}");
        }
    }

    #[test]
    fn selection_existing_substring_filters_and_kind_selectors_are_kept() {
        let (dir, graph) = selection_two_targets();
        let unit = |selector: &str, filter: Option<&str>, exact: bool| {
            let harness: Vec<String> = exact.then(|| "--exact".to_owned()).into_iter().collect();
            let mut unit = SelectionUnit::test("alpha", selector, filter, &harness, &[], "earlier");
            unit.id = "unit-001".into();
            unit
        };
        for (selector, filter, exact, exists) in [
            ("--lib", Some("c_ca"), false, true),
            ("--lib", Some("tests::c_"), false, true),
            ("", Some("outside_"), false, true),
            ("--tests", None, false, true),
            ("--tests", Some("side_ca"), false, true),
            ("--lib", None, false, true),
            ("--bins", None, false, false),
            ("--tests", Some("c_case"), false, false),
            ("--lib", Some("c_ca"), true, false),
            ("--lib", Some("c::tests::c_case"), true, true),
            ("--lib", Some("c::nothing::"), false, false),
        ] {
            let (kept, issues) =
                retain_existing(dir.path(), &graph, vec![unit(selector, filter, exact)]);
            assert_eq!(
                (kept.len(), issues.len()),
                (usize::from(exists), usize::from(!exists)),
                "{selector} {filter:?} {exact}"
            );
        }
    }

    #[test]
    fn selection_skipped_unit_is_not_a_previous_failure() {
        let (dir, graph) = selection_two_targets();
        let results = serde_json::json!([{"unit_id": "unit-001", "status": "skipped"}]);
        let (kept, issues) = selection_rerun(dir.path(), &graph, &failed_unit("c::"), results);
        assert!(kept.is_empty() && issues.is_empty(), "{kept:?} {issues:?}");
    }

    #[test]
    fn selection_declared_doctest_and_benchmark_selectors_are_unsupported() {
        for (command, selector, units) in [
            ("cargo test -p alpha --doc some_filter", "--doc", 0),
            ("cargo test -p alpha --bench speed", "--bench speed", 0),
            ("cargo test -p alpha --benches some_filter", "--benches", 0),
            ("cargo test -p alpha --lib --benches", "--benches", 1),
        ] {
            let declared = cargo_tests::parse_acceptance(&[command.to_owned()]).unwrap();
            let (selected, issues) = cargo_tests::declared_units(&declared);
            assert_eq!(selected.len(), units, "{command}: {selected:?}");
            assert_eq!(issues.len(), 1, "{command}: {issues:?}");
            let issue = issue_from_text(&issues[0]);
            assert_eq!(issue.kind, IssueKind::UnsupportedHarness);
            let detail = issue.detail.unwrap();
            assert!(
                detail.contains(command) && detail.contains(selector),
                "{detail}"
            );
            assert_eq!(
                cargo_tests::baseline_units(&declared, "abc123").len(),
                units,
                "{command}"
            );
        }
    }

    #[test]
    fn selection_declared_baseline_doctest_gives_unsupported_harness_in_task_mode() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let prompt = root.join("alpha.prompt.md");
        std::fs::write(
            &prompt,
            "## Tasks\n- [ ] alpha - documents\n  - **Baseline**: `cargo test -p alpha --doc`\n## Status\n\nTask Base Commit: abc123\n",
        )
        .unwrap();
        let selection = run_selection(&SelectionRequest {
            root,
            mode: RunMode::Task,
            prompt: Some(&prompt),
            task: Some("alpha"),
            base: None,
            head: None,
            previous: None,
        });
        assert!(selection.units.is_empty(), "{selection:?}");
        assert_eq!(
            selection
                .issues
                .iter()
                .filter(|issue| issue.kind == IssueKind::UnsupportedHarness)
                .count(),
            1,
            "{selection:?}"
        );
    }

    #[test]
    fn selection_doc_units_task_mode_counts_declared_and_baseline_units() {
        let (dir, _, base, head) = selection_doc_units_repo_from(
            SELECTION_DOC_UNITS_NO_CONFIG,
            SELECTION_DOC_UNITS_NO_CONFIG,
            &[("docs/guide.md", "new\n")],
        );
        let root = dir.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
        )
        .unwrap();
        for (fields, gaps) in [
            ("", 1),
            ("  - **Acceptance**: `cargo test -p alpha --lib`", 0),
            ("  - **Baseline**: `cargo test -p alpha --lib`", 0),
        ] {
            let prompt = root.join("alpha.prompt.md");
            std::fs::write(
                &prompt,
                format!("## Tasks\n- [ ] alpha - documents\n{fields}\n## Status\n\nTask Base Commit: {base}\n"),
            )
            .unwrap();
            let selection = run_selection(&SelectionRequest {
                root,
                mode: RunMode::Task,
                prompt: Some(&prompt),
                task: Some("alpha"),
                base: None,
                head: Some(&head),
                previous: None,
            });
            assert_eq!(
                selection_doc_units_gaps(&selection),
                gaps,
                "{fields}: {selection:?}"
            );
            assert_eq!(selection.units.len(), 1 - gaps, "{fields}: {selection:?}");
        }
    }

    #[test]
    fn selection_ledger_bin_owned_path_selects_the_package_integration_tests() {
        let target = |kind: &str, name: &str| CargoTestTarget {
            package: "alpha".into(),
            kind: kind.into(),
            name: name.into(),
        };
        let (bin, cases) = (target("bin", "alpha"), target("test", "cases"));
        let mut graph = CargoImpactGraph::default();
        for (path, owner) in [("src/main.rs", &bin), ("tests/cases.rs", &cases)] {
            graph.targets.insert(owner.clone());
            graph
                .inputs
                .entry(path.to_owned())
                .or_default()
                .insert(owner.clone());
        }
        let impact = cargo_tests::select_cargo_impact(&graph, &graph, &["src/main.rs".to_owned()]);
        assert!(impact.issues.is_empty(), "{:?}", impact.issues);
        assert_eq!(
            impact.required.keys().cloned().collect::<Vec<_>>(),
            [bin, cases]
        );
    }

    #[test]
    fn selection_ledger_bin_owned_path_adds_integration_targets_in_affected_mode_only() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        );
        let main = format!("{}{} main() {{}}\n", "f", "n");
        write("src/main.rs", &format!("mod gone;\n{main}"));
        write("src/gone.rs", "pub const KEPT: u32 = 1;\n");
        write("tests/cases.rs", "");
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        // A deleted module of the binary selects by its owner, not by a function.
        write("src/main.rs", &main);
        std::fs::remove_file(root.join("src/gone.rs")).unwrap();
        git(&["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let prompt = root.join(".dev/pipeline/alpha.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(
            &prompt,
            format!("## Tasks\n- [ ] alpha - body\n## Status\n\nTask Base Commit: {base}\n"),
        )
        .unwrap();
        let binary = "cargo test -p alpha --bin alpha";
        for (mode, commands) in [
            (RunMode::Task, vec![binary]),
            (
                RunMode::Affected,
                vec![binary, "cargo test -p alpha --test cases"],
            ),
        ] {
            let selection = run_selection(&SelectionRequest {
                root,
                mode,
                prompt: Some(&prompt),
                task: Some("alpha"),
                base: Some(&base),
                head: Some(&head),
                previous: None,
            });
            assert_eq!(
                selection_commands_of(&selection.units),
                commands,
                "{mode:?} {selection:?}"
            );
        }
    }

    /// A graph from `kind:package:name` targets with the paths that each of them reads, and
    /// `(package, dependent)` edges. A target whose text starts with `!` is not tested.
    fn selection_ledger_graph(
        targets: &[(&str, &[&str])],
        dependents: &[(&str, &str)],
    ) -> CargoImpactGraph {
        let mut graph = CargoImpactGraph::default();
        for (text, paths) in targets {
            let mut parts = text.trim_start_matches('!').split(':');
            let mut next = || parts.next().unwrap().to_owned();
            let (kind, package, name) = (next(), next(), next());
            let target = CargoTestTarget {
                package,
                kind,
                name,
            };
            graph.source_targets.insert(target.clone());
            if !text.starts_with('!') {
                graph.targets.insert(target.clone());
            }
            for path in *paths {
                graph
                    .inputs
                    .entry((*path).to_owned())
                    .or_default()
                    .insert(target.clone());
            }
        }
        for (package, dependent) in dependents {
            graph
                .reverse
                .entry((*package).to_owned())
                .or_default()
                .insert((*dependent).to_owned());
        }
        graph
    }

    /// Two packages that depend on `alpha` in a chain, one that does not, and a binary with two
    /// integration test targets in `tool`.
    fn selection_ledger_workspace() -> CargoImpactGraph {
        selection_ledger_graph(
            &[
                ("lib:alpha:alpha", &["alpha/src/lib.rs"]),
                ("test:alpha:flow", &["alpha/tests/flow.rs"]),
                ("lib:beta:beta", &["beta/src/lib.rs"]),
                ("lib:gamma:gamma", &["gamma/src/lib.rs"]),
                ("lib:delta:delta", &["delta/src/lib.rs"]),
                ("bin:tool:tool", &["tool/src/main.rs"]),
                ("lib:tool:tool", &["tool/src/lib.rs"]),
                ("test:tool:first", &["tool/tests/first.rs"]),
                ("test:tool:second", &["tool/tests/second.rs"]),
                ("!example:delta:show", &["delta/examples/show.rs"]),
            ],
            &[("alpha", "beta"), ("beta", "gamma")],
        )
    }

    fn selection_ledger_entry(path: &str) -> SelectionChangedPath {
        SelectionChangedPath {
            path: path.to_owned(),
            status: 'M',
            old_mode: "100644".into(),
            new_mode: "100644".into(),
            old_blob: "1".repeat(40),
            new_blob: "2".repeat(40),
            added: 1,
            removed: 1,
        }
    }

    /// The check and the close of the ledger over `changed`, against one graph for both sides.
    fn selection_ledger_closed(
        mode: RunMode,
        graph: &CargoImpactGraph,
        mut selection: Selection,
        changed: &[SelectionChangedPath],
        parsed: &[FileChange],
        hunk_checks: bool,
    ) -> Selection {
        selection_ledger_check(&mut selection, graph, changed, parsed, hunk_checks);
        selection_ledger_close(&mut selection, mode, graph, graph);
        selection
    }

    /// The command and the reason of each unit.
    fn selection_ledger_units(selection: &Selection) -> Vec<(&str, &str)> {
        selection
            .units
            .iter()
            .map(|unit| (unit.command.as_str(), unit.reason.as_str()))
            .collect()
    }

    fn selection_ledger_note_paths(selection: &Selection) -> Vec<&str> {
        selection
            .notes
            .iter()
            .map(|note| {
                assert_eq!(note.kind, NoteKind::NoTests);
                note.path.as_str()
            })
            .collect()
    }

    const SELECTION_LEDGER_REASON: &str = "ledger: no narrower selection covers the change of ";

    #[test]
    fn selection_ledger_open_path_of_a_library_widens_to_its_package_and_dependents() {
        let graph = selection_ledger_workspace();
        let path = "alpha/src/lib.rs";
        let selection = selection_ledger_closed(
            RunMode::Affected,
            &graph,
            Selection::default(),
            &[selection_ledger_entry(path)],
            &[],
            false,
        );
        let (units, issues) = selection_widen(&graph, &graph, path);
        assert_eq!(
            selection_commands_of(&units),
            selection_commands_of(&selection.units)
        );
        assert!(units.iter().all(|unit| unit.filter.is_none()));
        assert_eq!(issues, Vec::<String>::new());
        let reason = format!("{SELECTION_LEDGER_REASON}{path}");
        assert_eq!(
            selection_ledger_units(&selection),
            [
                "cargo test -p alpha --lib",
                "cargo test -p alpha --test flow",
                "cargo test -p beta --lib",
                "cargo test -p gamma --lib",
            ]
            .map(|command| (command, reason.as_str()))
        );
        assert!(selection.units.iter().all(|unit| unit.filter.is_none()));
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert!(selection.notes.is_empty(), "{selection:?}");
        assert_eq!(
            selection.ledger.selection_ledger_open(),
            Vec::<SelectionItemKey>::new()
        );
    }

    #[test]
    fn selection_ledger_open_path_of_a_binary_widens_to_it_and_every_integration_target() {
        let graph = selection_ledger_workspace();
        let selection = selection_ledger_closed(
            RunMode::Affected,
            &graph,
            Selection::default(),
            &[selection_ledger_entry("tool/src/main.rs")],
            &[],
            false,
        );
        assert_eq!(
            selection_commands_of(&selection.units),
            [
                "cargo test -p tool --bin tool",
                "cargo test -p tool --test first",
                "cargo test -p tool --test second",
            ]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
        // An integration test file of the package selects itself alone.
        let (units, issues) = selection_widen(&graph, &graph, "tool/tests/first.rs");
        assert_eq!(
            selection_commands_of(&units),
            ["cargo test -p tool --test first"]
        );
        assert_eq!(issues, Vec::<String>::new());
    }

    #[test]
    fn selection_ledger_path_without_an_owner_gives_one_ledger_gap() {
        let graph = selection_ledger_workspace();
        let path = "tools/script.sh";
        let selection = selection_ledger_closed(
            RunMode::Affected,
            &graph,
            Selection::default(),
            &[selection_ledger_entry(path)],
            &[],
            true,
        );
        assert_eq!(selection_commands_of(&selection.units), [""; 0]);
        assert_eq!(
            selection_issue_rows(&selection.issues),
            [(
                IssueKind::ScopeGap,
                Some(path.to_owned()),
                None,
                Some(format!(
                    "ledger: no Cargo target owns {path}, so no test can be selected for it"
                ))
            )]
        );
        assert!(selection.notes.is_empty(), "{selection:?}");
        // An open function of such a path is named by its gap.
        let mut selection = Selection::default();
        selection
            .ledger
            .selection_ledger_item(&selection_function_key(path, "selection_probe_lost"));
        let selection = selection_ledger_closed(
            RunMode::Affected,
            &graph,
            selection,
            &[selection_ledger_entry(path)],
            &[],
            true,
        );
        let symbols: Vec<_> = selection
            .issues
            .iter()
            .map(|issue| (issue.path.as_deref(), issue.symbol.as_deref()))
            .collect();
        assert_eq!(symbols, [(Some(path), Some("selection_probe_lost"))]);
    }

    #[test]
    fn selection_ledger_task_and_failures_modes_note_each_open_item_and_widen_nothing() {
        let graph = selection_ledger_workspace();
        let owned = "alpha/src/lib.rs";
        let unowned = "tools/script.sh";
        let untested = "delta/examples/show.rs";
        for mode in [RunMode::Task, RunMode::Failures] {
            let mut selection = Selection::default();
            selection
                .ledger
                .selection_ledger_item(&selection_function_key(owned, "selection_probe_open"));
            selection
                .ledger
                .selection_ledger_item(&(owned.to_owned(), SelectionItem::ModuleLevel(7)));
            let changed = [owned, unowned, untested].map(selection_ledger_entry);
            let selection = selection_ledger_closed(mode, &graph, selection, &changed, &[], false);
            assert_eq!(selection_commands_of(&selection.units), [""; 0]);
            assert_eq!(selection_issue_rows(&selection.issues), []);
            let notes: Vec<(&str, &str)> = selection
                .notes
                .iter()
                .map(|note| {
                    assert_eq!(note.kind, NoteKind::NoTests);
                    (note.path.as_str(), note.detail.as_str())
                })
                .collect();
            let named = [
                (owned, owned.to_owned()),
                (owned, format!("function selection_probe_open of {owned}")),
                (owned, format!("the module-level line {owned}:7")),
                (untested, untested.to_owned()),
                (unowned, unowned.to_owned()),
            ]
            .map(|(path, item)| {
                let detail = format!("ledger: no selected test covers the change of {item}");
                (path, detail)
            });
            let expected: Vec<(&str, &str)> = named
                .iter()
                .map(|(path, detail)| (*path, detail.as_str()))
                .collect();
            assert_eq!(notes, expected, "{mode:?}");
            assert_eq!(selection.ledger.selection_ledger_open(), []);
        }
    }

    #[test]
    fn selection_ledger_path_of_untested_targets_gets_a_no_tests_note() {
        let graph = selection_ledger_workspace();
        let path = "delta/examples/show.rs";
        let selection = selection_ledger_closed(
            RunMode::Affected,
            &graph,
            Selection::default(),
            &[selection_ledger_entry(path)],
            &[],
            false,
        );
        assert_eq!(selection_commands_of(&selection.units), [""; 0]);
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert_eq!(selection_ledger_note_paths(&selection), [path]);
    }

    #[test]
    fn selection_ledger_owner_that_gives_no_unit_gives_a_ledger_gap() {
        // The head has no target of the package that owned the path.
        let base = selection_ledger_graph(&[("lib:gone:gone", &["gone/src/lib.rs"])], &[]);
        let head = selection_ledger_workspace();
        let path = "gone/src/lib.rs";
        let mut selection = Selection::default();
        selection_ledger_check(
            &mut selection,
            &head,
            &[selection_ledger_entry(path)],
            &[],
            false,
        );
        selection_ledger_close(&mut selection, RunMode::Affected, &base, &head);
        assert_eq!(selection_commands_of(&selection.units), [""; 0]);
        assert_eq!(
            selection_issue_rows(&selection.issues),
            [(
                IssueKind::ScopeGap,
                Some(path.to_owned()),
                None,
                Some(format!("ledger: widening selects no unit for {path}"))
            )]
        );
        assert!(selection.notes.is_empty(), "{selection:?}");
    }

    #[test]
    fn selection_ledger_items_with_a_disposition_are_not_widened() {
        let graph = selection_ledger_workspace();
        let paths = ["alpha/src/lib.rs", "beta/src/lib.rs", "gamma/src/lib.rs"];
        let mut selection = Selection::default();
        selection
            .ledger
            .selection_ledger_named(&selection_function_key(paths[0], "selection_probe_named"));
        selection.ledger.selection_ledger_unit(
            &selection_path_key(paths[1]),
            "cargo test -p beta --lib a::",
        );
        selection
            .ledger
            .selection_ledger_noted(&selection_path_key(paths[2]));
        let changed = paths.map(selection_ledger_entry);
        let selection =
            selection_ledger_closed(RunMode::Affected, &graph, selection, &changed, &[], false);
        assert_eq!(selection_commands_of(&selection.units), [""; 0]);
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert!(selection.notes.is_empty(), "{selection:?}");
    }

    #[test]
    fn selection_ledger_named_item_stays_closed_beside_a_missing_caller() {
        let graph = selection_ledger_workspace();
        let key = selection_function_key("delta/src/lib.rs", "selection_probe_named");
        let mut selection = Selection::default();
        selection.ledger.selection_ledger_named(&key);
        selection.ledger.selection_ledger_missing(&key);
        assert_eq!(selection.ledger.selection_ledger_open(), []);
        // An issue that does not name the item leaves it open beside the missing caller.
        let other = selection_function_key("delta/src/lib.rs", "selection_probe_other");
        selection.ledger.selection_ledger_issue(&other);
        selection.ledger.selection_ledger_missing(&other);
        assert_eq!(selection.ledger.selection_ledger_open(), [other]);
        selection_ledger_close(&mut selection, RunMode::Affected, &graph, &graph);
        assert_eq!(
            selection_commands_of(&selection.units),
            ["cargo test -p delta --lib"]
        );
    }

    #[test]
    fn selection_ledger_one_item_closed_by_two_rules_gives_one_unit() {
        let graph = selection_ledger_workspace();
        let paths = ["delta/src/lib.rs", "delta/src/more.rs"];
        let mut graph_with_more = graph.clone();
        graph_with_more
            .inputs
            .insert(paths[1].to_owned(), graph.inputs[paths[0]].clone());
        let mut selection = Selection::default();
        // An open function, and a path whose hunks are missing, on one file.
        selection
            .ledger
            .selection_ledger_item(&selection_function_key(paths[0], "selection_probe_open"));
        let changed = paths.map(selection_ledger_entry);
        let selection = selection_ledger_closed(
            RunMode::Affected,
            &graph_with_more,
            selection,
            &changed,
            &[],
            true,
        );
        assert_eq!(
            selection_ledger_units(&selection),
            [(
                "cargo test -p delta --lib",
                format!("{SELECTION_LEDGER_REASON}{}, {}", paths[0], paths[1]).as_str()
            )]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
        // A unit that the selection already has stays one unit and gains the reason.
        let kept = SelectionUnit::test("delta", "--lib", None, &[], &[], "changed input");
        let selection = selection_ledger_closed(
            RunMode::Affected,
            &graph,
            Selection {
                units: vec![kept],
                ..Selection::default()
            },
            &changed[..1],
            &[],
            false,
        );
        assert_eq!(
            selection_ledger_units(&selection),
            [(
                "cargo test -p delta --lib",
                format!("changed input; {SELECTION_LEDGER_REASON}{}", paths[0]).as_str()
            )]
        );
    }

    /// A parsed change of `path` with one hunk that removes `removed` lines and adds `added`.
    fn selection_ledger_parsed(path: &str, removed: usize, added: usize) -> FileChange {
        let hunk = format!(
            "@@ -1,{removed} +1,{added} @@\n{}{}",
            "-old\n".repeat(removed),
            "+new\n".repeat(added)
        );
        selection_change_of(path, "", &hunk).remove(0)
    }

    #[test]
    fn selection_ledger_hunk_checks_open_only_sources_that_the_parse_does_not_explain() {
        let graph = selection_ledger_workspace();
        let covered = |path: &str| {
            let mut selection = Selection::default();
            // A narrower unit, which a failed check does not accept.
            selection
                .ledger
                .selection_ledger_unit(&selection_path_key(path), "cargo test narrow");
            selection
        };
        let path = "delta/src/lib.rs";
        let run = |change: SelectionChangedPath, parsed: &[FileChange], hunk_checks: bool| {
            let selection = selection_ledger_closed(
                RunMode::Task,
                &graph,
                covered(&change.path),
                &[change],
                parsed,
                hunk_checks,
            );
            assert_eq!(selection_issue_rows(&selection.issues), []);
            let notes: Vec<String> = selection_ledger_note_paths(&selection)
                .into_iter()
                .map(str::to_owned)
                .collect();
            (selection_commands_of(&selection.units), notes)
        };
        let widened = (Vec::<String>::new(), vec![path.to_owned()]);
        let closed = (Vec::new(), Vec::new());
        let entry = || selection_ledger_entry(path);
        // No parsed change, no hunk, and each line count that disagrees.
        assert_eq!(run(entry(), &[], true), widened);
        let other = selection_ledger_parsed("delta/src/other.rs", 1, 1);
        assert_eq!(run(entry(), &[other], true), widened);
        let mut empty = selection_ledger_parsed(path, 1, 1);
        empty.hunks.clear();
        let none = SelectionChangedPath {
            added: 0,
            removed: 0,
            ..entry()
        };
        assert_eq!(run(none, &[empty], true), widened);
        for (removed, added) in [(2, 1), (1, 2), (0, 1), (1, 0)] {
            let parsed = selection_ledger_parsed(path, removed, added);
            assert_eq!(run(entry(), &[parsed], true), widened, "{removed} {added}");
        }
        // Counts that agree, and the paths that the check does not read.
        let parsed = selection_ledger_parsed(path, 1, 1);
        assert_eq!(run(entry(), &[parsed], true), closed);
        assert_eq!(run(entry(), &[], false), closed);
        let deleted = SelectionChangedPath {
            status: 'D',
            new_mode: "000000".into(),
            ..entry()
        };
        assert_eq!(run(deleted, &[], true), closed);
        assert_eq!(
            run(selection_ledger_entry("delta/Cargo.toml"), &[], true),
            closed
        );
        assert_eq!(
            run(selection_ledger_entry("delta/src/unread.rs"), &[], true),
            closed
        );
    }

    #[test]
    fn selection_ledger_mode_only_change_gets_a_note_and_a_deleted_source_keeps_its_unit() {
        let graph = selection_ledger_workspace();
        let path = "delta/src/lib.rs";
        let mode_only = SelectionChangedPath {
            new_mode: "100755".into(),
            new_blob: "1".repeat(40),
            added: 0,
            removed: 0,
            ..selection_ledger_entry(path)
        };
        let selection = selection_ledger_closed(
            RunMode::Task,
            &graph,
            Selection::default(),
            std::slice::from_ref(&mode_only),
            &[],
            true,
        );
        assert_eq!(selection_commands_of(&selection.units), [""; 0]);
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert_eq!(selection_ledger_note_paths(&selection), [path]);
        assert_eq!(
            selection.notes[0].detail,
            format!("only the file mode of {path} changed")
        );
        // Equal blobs with line counts are no mode-only change.
        let counted = SelectionChangedPath {
            added: 1,
            ..mode_only
        };
        let selection = selection_ledger_closed(
            RunMode::Task,
            &graph,
            Selection::default(),
            &[counted],
            &[],
            true,
        );
        assert_eq!(selection_commands_of(&selection.units), [""; 0]);
        assert_eq!(
            selection.notes[0].detail,
            format!("ledger: no selected test covers the change of {path}")
        );
        // A deleted source and the old side of a rename keep what their impact gave them.
        let units = [SelectionUnit::test(
            "delta",
            "--lib",
            None,
            &[],
            &[],
            "changed input",
        )];
        let mut covered = Selection::default();
        selection_ledger_impact(
            &mut covered.ledger,
            &graph,
            &graph,
            &[path.to_owned()],
            &units,
            false,
        );
        let deleted = SelectionChangedPath {
            status: 'D',
            new_mode: "000000".into(),
            new_blob: "0".repeat(40),
            added: 0,
            ..selection_ledger_entry(path)
        };
        let selection =
            selection_ledger_closed(RunMode::Task, &graph, covered, &[deleted], &[], true);
        assert_eq!(selection_commands_of(&selection.units), [""; 0]);
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert!(selection.notes.is_empty(), "{selection:?}");
    }

    #[test]
    fn selection_ledger_impact_records_only_the_units_of_each_path() {
        let graph = selection_ledger_workspace();
        let paths = ["delta/src/lib.rs", "tool/tests/first.rs", "tools/x.sh"].map(str::to_owned);
        // A declared command left the integration target without a unit.
        let units = [SelectionUnit::test(
            "delta",
            "--lib",
            None,
            &[],
            &[],
            "changed input",
        )];
        let mut selection = Selection::default();
        selection_ledger_impact(&mut selection.ledger, &graph, &graph, &paths, &units, true);
        let changed = paths.each_ref().map(|path| selection_ledger_entry(path));
        let selection =
            selection_ledger_closed(RunMode::Affected, &graph, selection, &changed, &[], false);
        // The unowned path has a named issue already, which the caller pushes.
        assert_eq!(
            selection_commands_of(&selection.units),
            ["cargo test -p tool --test first"]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
    }

    /// Scans a body change of line 2 in `path`, then closes the ledger.
    fn selection_ledger_body_change(
        files: &[(&str, &str)],
        path: &str,
    ) -> (Vec<String>, Vec<String>, Vec<SelectionIssueRow>) {
        let fixture = selection_fixture(files);
        let text = files.iter().find(|(file, _)| *file == path).unwrap().1;
        let changes = selection_change_of(path, text, "@@ -2 +2 @@\n-    3\n+    4\n");
        let (_, issues) = selection_pair(fixture.0.path(), &fixture.1, &changes, &[]);
        let (open, commands) = selection_closed(fixture.0.path(), &fixture.1, &changes);
        (open, commands, selection_issue_rows(&issues))
    }

    const SELECTION_LEDGER_NAME: &str = "selection_probe_changed";

    fn selection_ledger_open_name() -> Vec<String> {
        vec![format!("src/a.rs fn {SELECTION_LEDGER_NAME}")]
    }

    #[test]
    fn selection_ledger_function_with_one_caller_that_maps_to_nothing_is_open() {
        let changed = selection_open_fn(SELECTION_LEDGER_NAME, "    4\n");
        let home = format!(
            "{changed}{}",
            selection_case_module(&[("#[test]", "selection_probe_a_case")])
        );
        let covered = selection_caller_module(SELECTION_LEDGER_NAME, "selection_probe_b");
        let call = format!("    crate::a::{SELECTION_LEDGER_NAME}();\n");
        let bare = selection_case_fn("selection_probe_bare", &call);
        let both = [
            "cargo test -p alpha --lib a::",
            "cargo test -p alpha --lib b::",
        ];
        // Every caller maps to a unit.
        let (open, commands, issues) = selection_ledger_body_change(
            &[
                ("src/lib.rs", "mod a;\nmod b;\n"),
                ("src/a.rs", &home),
                ("src/b.rs", &covered),
            ],
            "src/a.rs",
        );
        assert_eq!((open, issues), (Vec::new(), Vec::new()));
        assert_eq!(commands, both);
        // A caller module without tests, a root caller that is no test, and a caller in a file
        // outside the module map each leave the function open.
        let root_helper = format!("mod a;\nmod b;\n{bare}");
        for (root, extra) in [
            ("mod a;\nmod b;\nmod c;\n", ("src/c.rs", bare.as_str())),
            (root_helper.as_str(), ("src/c.rs", "")),
            ("mod a;\nmod b;\n", ("src/loose.rs", bare.as_str())),
        ] {
            let (open, commands, issues) = selection_ledger_body_change(
                &[
                    ("src/lib.rs", root),
                    ("src/a.rs", &home),
                    ("src/b.rs", &covered),
                    extra,
                ],
                "src/a.rs",
            );
            assert_eq!(open, selection_ledger_open_name(), "{root} {}", extra.0);
            assert_eq!(issues, [], "{root} {}", extra.0);
            assert_eq!(commands, both, "{root} {}", extra.0);
        }
        // A test in a file outside the module map names no unit either.
        let loose = format!("#[test]\n{bare}");
        let (open, commands, _) = selection_ledger_body_change(
            &[
                ("src/lib.rs", "mod a;\n"),
                ("src/a.rs", &home),
                ("src/loose.rs", &loose),
            ],
            "src/a.rs",
        );
        assert_eq!(open, selection_ledger_open_name());
        assert_eq!(commands, ["cargo test -p alpha --lib a::"]);
    }

    #[test]
    fn selection_ledger_root_function_is_closed_by_its_callers_alone() {
        let changed = selection_open_fn(SELECTION_LEDGER_NAME, "    4\n");
        let child = selection_caller_module(SELECTION_LEDGER_NAME, "selection_probe_b")
            .replace("crate::a::", "crate::");
        let helper = selection_probe_calls("selection_probe_bare", SELECTION_LEDGER_NAME);
        let open = vec![format!("src/lib.rs fn {SELECTION_LEDGER_NAME}")];
        let module = "cargo test -p alpha --lib b::".to_owned();
        // No caller at all, a child module caller, and a root helper beside it.
        for (rest, files, left, commands) in [
            ("", "", open.clone(), Vec::new()),
            ("mod b;\n", "", Vec::new(), vec![module.clone()]),
            ("mod b;\n", helper.as_str(), open, vec![module]),
        ] {
            // The change sits on line 2, inside the first function of the root file.
            let root = format!("{changed}{rest}{files}");
            let (found, selected, issues) = selection_ledger_body_change(
                &[("src/lib.rs", &root), ("src/b.rs", &child)],
                "src/lib.rs",
            );
            assert_eq!(found, left, "{root}");
            assert_eq!(selected, commands, "{root}");
            assert_eq!(issues, [], "{root}");
        }
    }

    #[test]
    fn selection_ledger_module_without_a_recognized_test_leaves_its_items_open() {
        let changed = selection_open_fn(SELECTION_LEDGER_NAME, "    4\n");
        let (open, commands, issues) = selection_ledger_body_change(
            &[("src/lib.rs", "mod a;\n"), ("src/a.rs", &changed)],
            "src/a.rs",
        );
        assert_eq!(open, selection_ledger_open_name());
        assert_eq!(commands, [""; 0]);
        assert_eq!(issues, []);
        // A module-level line, and a comment alone, in the same module.
        for (hunk, line) in [
            ("@@ -3,0 +4 @@\n+const NEW: u32 = 1;\n", 4),
            ("@@ -3,0 +4 @@\n+// note\n", 4),
        ] {
            let text = format!("{changed}{}", hunk.rsplit_once('+').unwrap().1);
            let fixture = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &text)]);
            let (open, commands) = selection_closed_hunk(&fixture, "src/a.rs", &text, hunk);
            assert_eq!(open, [format!("src/a.rs line {line}")], "{hunk}");
            assert_eq!(commands, [""; 0], "{hunk}");
        }
    }

    #[test]
    fn selection_ledger_deleted_function_has_an_entry_like_a_changed_function() {
        let kept = selection_open_fn("selection_probe_kept", "    4\n");
        let gone = selection_case_fn(SELECTION_LEDGER_NAME, "    1\n");
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        let first = 1 + kept.lines().count();
        let hunk = selection_hunk_text(first, &gone, first - 1, "");
        for (text, open, commands) in [
            (
                format!("{kept}{cases}"),
                Vec::new(),
                vec!["cargo test -p alpha --lib a::"],
            ),
            (kept.clone(), selection_ledger_open_name(), Vec::new()),
        ] {
            let fixture = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &text)]);
            let before = format!("{kept}{gone}");
            let changes = selection_change_of("src/a.rs", &before, &hunk);
            let (_, issues) = selection_pair(fixture.0.path(), &fixture.1, &changes, &[]);
            assert_eq!(selection_issue_rows(&issues), [], "{text}");
            let (found, selected) = selection_closed(fixture.0.path(), &fixture.1, &changes);
            assert_eq!(found, open, "{text}");
            assert_eq!(selected, commands, "{text}");
        }
    }

    #[test]
    fn selection_ledger_removed_test_code_is_covered_by_the_unit_of_its_module_only() {
        let kept = selection_open_fn("selection_probe_kept", "    4\n");
        let gone = selection_case_fn(SELECTION_LEDGER_NAME, "");
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        let before = format!("{kept}#[cfg(test)]\nmod old {{\n{gone}}}\n{cases}");
        let after = format!("{kept}#[cfg(test)]\nmod old {{\n}}\n{cases}");
        let at = 3 + kept.lines().count();
        let removed = selection_hunk_text(at, &gone, at - 1, "");
        let fixture = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &after)]);
        let run = |hunk: &str| {
            let changes = selection_change_of("src/a.rs", &before, hunk);
            selection_closed(fixture.0.path(), &fixture.1, &changes)
        };
        // The removal alone selects no module, so it stays open.
        let (open, commands) = run(&removed);
        assert_eq!(open, selection_ledger_open_name());
        assert_eq!(commands, [""; 0]);
        // Beside a change that selects the module, the module unit covers it.
        let (open, commands) = run(&format!("@@ -2 +2 @@\n-    3\n+    4\n{removed}"));
        assert_eq!(open, Vec::<String>::new());
        assert_eq!(commands, ["cargo test -p alpha --lib a::"]);
    }

    /// A unit of `alpha`, as a declared command or the diff selection builds it.
    fn selection_ledger_unit_of(
        selector: &str,
        filter: Option<&str>,
        harness: &[&str],
        options: &[&str],
        reason: &str,
    ) -> SelectionUnit {
        let owned = |items: &[&str]| -> Vec<String> {
            items.iter().map(|item| (*item).to_owned()).collect()
        };
        SelectionUnit::test(
            "alpha",
            selector,
            filter,
            &owned(harness),
            &owned(options),
            reason,
        )
    }

    #[test]
    fn selection_ledger_declared_filter_inside_a_diff_unit_runs_once() {
        let declared = cargo_tests::DECLARED_ACCEPTANCE_REASON;
        let wanted =
            |filter: &str| selection_ledger_unit_of("--lib", Some(filter), &[], &[], declared);
        for wider in [Some("a::"), Some("a::tests::case"), None] {
            let diff = selection_ledger_unit_of("--lib", wider, &[], &[], "changed source");
            // The declared unit comes first, as in task mode.
            let units =
                selection_merge_declared(vec![wanted("a::tests::case"), diff.clone()], |_| true);
            assert_eq!(units.len(), 1, "{wider:?} {units:?}");
            assert_eq!(units[0].command, diff.command);
            assert_eq!(units[0].reason, format!("changed source; {declared}"));
        }
    }

    #[test]
    fn selection_ledger_declared_filter_that_a_diff_unit_does_not_run_stays() {
        let declared = cargo_tests::DECLARED_ACCEPTANCE_REASON;
        let unit = selection_ledger_unit_of;
        let diff = unit("--lib", Some("a::"), &[], &[], "changed source");
        let wanted = unit("--lib", Some("a::tests"), &[], &[], declared);
        for (acceptance, other) in [
            // An exact filter on either side.
            (
                unit("--lib", Some("a::tests"), &["--exact"], &[], declared),
                diff.clone(),
            ),
            (
                unit("--lib", Some("a::tests"), &["--exact"], &[], declared),
                unit("--lib", Some("a::"), &["--exact"], &[], "changed source"),
            ),
            (
                wanted.clone(),
                unit("--lib", Some("a::"), &["--exact"], &[], "changed source"),
            ),
            // Another target, and a filter that holds no part of the declared one.
            (wanted.clone(), unit("--bins", Some("a::"), &[], &[], "x")),
            (wanted.clone(), unit("--lib", Some("b::"), &[], &[], "x")),
            (
                unit("--lib", Some("a::"), &[], &[], declared),
                unit("--lib", Some("a::tests"), &[], &[], "x"),
            ),
            // Other cases or another build.
            (
                unit("--lib", Some("a::tests"), &["--ignored"], &[], declared),
                diff.clone(),
            ),
            (
                unit("--lib", Some("a::tests"), &[], &["--release"], declared),
                diff.clone(),
            ),
            // Another declared unit and a previous failure are no unit of the diff.
            (
                wanted.clone(),
                unit("--lib", Some("a::"), &[], &[], declared),
            ),
            (
                wanted.clone(),
                unit("--lib", Some("a::"), &[], &[], "previous failure unit-001"),
            ),
        ] {
            let units = selection_merge_declared(vec![acceptance.clone(), other.clone()], |_| true);
            assert_eq!(units, [acceptance, other]);
        }
        let mut other_package = diff.clone();
        other_package.package = Some("beta".into());
        let mut baseline = diff;
        baseline.kind = UnitKind::Baseline;
        for other in [other_package, baseline] {
            let units = selection_merge_declared(vec![wanted.clone(), other.clone()], |_| true);
            assert_eq!(units, [wanted.clone(), other]);
        }
        // Without a test for the declared filter, only a unit with the same command takes its
        // place.
        let wider = unit("--lib", Some("a::"), &[], &[], "changed source");
        let units = selection_merge_declared(vec![wanted.clone(), wider.clone()], |_| false);
        assert_eq!(units, [wanted, wider.clone()]);
        let same = unit("--lib", Some("a::"), &[], &[], declared);
        let units = selection_merge_declared(vec![same, wider.clone()], |_| false);
        assert_eq!(selection_commands_of(&units), [wider.command]);
    }

    #[test]
    fn selection_merge_declared_exact_joins_declared() {
        let declared = cargo_tests::DECLARED_ACCEPTANCE_REASON;
        let unit = selection_ledger_unit_of;
        let wanted = unit("--lib", Some("test_run_"), &[], &[], declared);
        let exact = unit(
            "--lib",
            Some("test_run_alpha"),
            &["--exact"],
            &[],
            "direct caller x of changed function y",
        );
        // The order of the two units does not change the result.
        for units in [
            vec![wanted.clone(), exact.clone()],
            vec![exact.clone(), wanted.clone()],
        ] {
            let units = selection_merge_declared(units, |_| true);
            assert_eq!(units.len(), 1, "{units:?}");
            assert_eq!(units[0].command, wanted.command);
            assert_eq!(
                units[0].reason,
                format!("{declared}; direct caller x of changed function y")
            );
        }
        // Two exact units join the same declared unit.
        let second = unit("--lib", Some("test_run_beta"), &["--exact"], &[], "second");
        let units = selection_merge_declared(vec![exact, wanted.clone(), second], |_| true);
        assert_eq!(units.len(), 1, "{units:?}");
        assert!(units[0].reason.ends_with("; second"), "{units:?}");
    }

    #[test]
    fn selection_merge_declared_exact_ignored_declared_keeps_both() {
        let declared = cargo_tests::DECLARED_ACCEPTANCE_REASON;
        let unit = selection_ledger_unit_of;
        let wanted = unit("--lib", Some("test_run_"), &["--ignored"], &[], declared);
        let exact = unit("--lib", Some("test_run_alpha"), &["--exact"], &[], "x");
        let units = selection_merge_declared(vec![wanted.clone(), exact.clone()], |_| true);
        assert_eq!(units, [wanted, exact]);
    }

    #[test]
    fn selection_merge_declared_exact_other_harness_keeps_both() {
        let declared = cargo_tests::DECLARED_ACCEPTANCE_REASON;
        let unit = selection_ledger_unit_of;
        let wanted = unit(
            "--lib",
            Some("test_run_"),
            &["--test-threads=1"],
            &[],
            declared,
        );
        let exact = unit("--lib", Some("test_run_alpha"), &["--exact"], &[], "x");
        let units = selection_merge_declared(vec![wanted.clone(), exact.clone()], |_| true);
        assert_eq!(units, [wanted, exact]);
        // Another build or another target is no run of the same case either.
        let wanted = unit("--lib", Some("test_run_"), &[], &[], declared);
        for other in [
            unit(
                "--lib",
                Some("test_run_alpha"),
                &["--exact"],
                &["--release"],
                "x",
            ),
            unit("--bins", Some("test_run_alpha"), &["--exact"], &[], "x"),
            unit("--lib", Some("other_alpha"), &["--exact"], &[], "x"),
        ] {
            let units = selection_merge_declared(vec![wanted.clone(), other.clone()], |_| true);
            assert_eq!(units, [wanted.clone(), other]);
        }
    }

    #[test]
    fn selection_merge_declared_exact_ignored_exact_keeps_both() {
        let declared = cargo_tests::DECLARED_ACCEPTANCE_REASON;
        let unit = selection_ledger_unit_of;
        let wanted = unit("--lib", Some("test_run_"), &[], &[], declared);
        let exact = unit(
            "--lib",
            Some("test_run_alpha"),
            &["--exact", "--ignored"],
            &[],
            "x",
        );
        let units = selection_merge_declared(vec![wanted.clone(), exact.clone()], |_| true);
        assert_eq!(units, [wanted, exact]);
    }

    #[test]
    fn selection_merge_declared_exact_previous_failure_keeps_both() {
        let declared = cargo_tests::DECLARED_ACCEPTANCE_REASON;
        let unit = selection_ledger_unit_of;
        let wanted = unit("--lib", Some("test_run_"), &[], &[], declared);
        let exact = unit(
            "--lib",
            Some("test_run_alpha"),
            &["--exact"],
            &[],
            "previous failure unit-001",
        );
        let units = selection_merge_declared(vec![wanted.clone(), exact.clone()], |_| true);
        assert_eq!(units, [wanted, exact]);
    }

    #[test]
    fn selection_ledger_declared_filter_without_a_certain_test_keeps_its_own_unit() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        let cases = |attributed: &[(&str, &str)]| selection_case_module(attributed);
        let case = |name: &str| cases(&[("#[test]", name)]);
        let module = |value: &str| {
            let listed = cases(&[
                ("#[test]", "present_case"),
                ("#[test]\n    #[ignore]", "ignored_case"),
                ("#[test]\n    #[cfg(feature = \"extra\")]", "featured_case"),
                ("#[cfg_attr(unix, test)]", "conditional_case"),
                ("", "helper_case"),
            ]);
            format!(
                "{}pub mod child;\n{listed}wrapped! {{\n{}}}\nwrapped!(\n#[test]\n{});\n#[cfg(windows)]\n{}",
                selection_open_fn("selection_probe_value", value),
                case("braced_case").replace("mod tests", "mod braced"),
                selection_case_fn("listed_case", ""),
                case("platform_case").replace("mod tests", "mod platform"),
            )
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        );
        write(
            "src/lib.rs",
            "pub mod a;\n#[cfg(unix)]\nmod gated;\n#[path = \"elsewhere.rs\"]\nmod moved;\n// mod unused;\nmod inner_gate;\n",
        );
        write("src/a.rs", &module("    1\n"));
        write("src/a/child.rs", &case("nested_case"));
        write("src/gated.rs", &case("gated_case"));
        write("src/elsewhere.rs", &case("moved_case"));
        write("src/unused.rs", &case("unused_case"));
        write(
            "src/inner_gate.rs",
            &format!("#![cfg(unix)]\n{}", case("inner_case")),
        );
        write("tests/outside.rs", &case("outside_case"));
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        write("src/a.rs", &module("    2\n"));
        git(&["add", "-A"]);
        selection_ledger_commit(root, &config);
        let found = ["a::tests::present_", "a::child::tests::nested_"];
        // Each names a module that exists or a function that the diff unit of `a` would not run.
        let missing = [
            "a::tests::absent_",
            "a::tests::ignored_",
            "a::tests::featured_",
            "a::tests::conditional_",
            "a::tests::helper_",
            "a::braced::",
            "a::listed_",
            "a::platform::",
            "a::tests::nested_",
        ];
        let declared: String = found
            .iter()
            .chain(&missing)
            .map(|filter| format!("`cargo test -p alpha --lib {filter}` "))
            .collect();
        let prompt = root.join(".dev/pipeline/alpha.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(
            &prompt,
            format!(
                "## Tasks\n- [ ] alpha - body\n  - **Acceptance**: {declared}\n## Status\n\nTask Base Commit: {base}\n"
            ),
        )
        .unwrap();
        let selection = run_selection(&SelectionRequest {
            root,
            mode: RunMode::Task,
            prompt: Some(&prompt),
            task: Some("alpha"),
            base: None,
            head: None,
            previous: None,
        });
        let command = |filter: &str| format!("cargo test -p alpha --lib {filter}");
        let mut expected: Vec<String> = missing.iter().map(|filter| command(filter)).collect();
        expected.push(command("a::"));
        assert_eq!(
            selection_commands_of(&selection.units),
            expected,
            "{selection:?}"
        );

        // The scan reads only the targets that the declared unit names.
        let graph = head_graph(root).unwrap();
        let has_test = |selector: &str, filter: &str, harness: &[&str]| {
            let reason = cargo_tests::DECLARED_ACCEPTANCE_REASON;
            let unit = selection_ledger_unit_of(selector, Some(filter), harness, &[], reason);
            selection_declared_has_test(root, &graph, "HEAD", &unit)
        };
        assert!(has_test("--lib", "present_case", &[]));
        assert!(has_test("--test outside", "tests::outside_", &[]));
        assert!(has_test("--tests", "outside_", &[]));
        assert!(!has_test("--lib", "outside_", &[]));
        assert!(!has_test("--test outside", "present_", &[]));
        assert!(!has_test("--lib", "present_", &["--ignored"]));
        for passed_over in ["gated_", "moved_", "unused_", "inner_"] {
            assert!(!has_test("--lib", passed_over, &[]), "{passed_over}");
        }
        // A test that only the working copy holds says nothing about the tested commit.
        write(
            "src/a/child.rs",
            &format!(
                "{}{}",
                case("nested_case"),
                case("later_case").replace("mod tests", "mod late")
            ),
        );
        assert!(!has_test("--lib", "late::later_", &[]));
        assert!(!has_test("--lib", "tests::nested_", &[]));
        assert!(has_test("--lib", "present_", &[]));
    }

    /// A package with a module `a` and a module `b` that have tests, a previous record whose
    /// units are `failed`, and one more commit that writes `fix`.
    fn selection_ledger_retry(failed: &[&str], fix: (&str, &str), task: Option<&str>) -> Selection {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        let module = |case: &str, value: u32| {
            format!(
                "pub {}{} value_of_{case}() -> u32 {{\n    {value}\n}}\n{}",
                "f",
                "n",
                selection_case_module(&[("#[test]", case)])
            )
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        );
        write("src/lib.rs", "mod a;\nmod b;\n");
        write("src/a.rs", &module("selection_probe_a_case", 1));
        write("src/b.rs", &module("selection_probe_b_case", 1));
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        match fix.0 {
            "src/a.rs" => write(fix.0, &module("selection_probe_a_case", 2)),
            path => write(path, fix.1),
        }
        git(&["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let units: Vec<SelectionUnit> = failed.iter().map(|filter| failed_unit(filter)).collect();
        let mut record = record_with(&failed_unit("b::"), &base);
        record["selection"] = units
            .iter()
            .map(SelectionUnit::selection_unit_json)
            .collect();
        record["units"] = units
            .iter()
            .map(|unit| serde_json::json!({"unit_id": unit.id, "status": "failed"}))
            .collect();
        let prompt = root.join(".dev/pipeline/alpha.prompt.md");
        record["prompt"] = serde_json::json!(prompt.display().to_string());
        let previous =
            selection_write_record(root, ".dev/pipeline/alpha/test-runs/r1/run.json", &record);
        std::fs::write(
            &prompt,
            "## Tasks\n- [ ] alpha - retry\n  - **Acceptance**: `cargo test -p alpha --lib declared_case`\n",
        )
        .unwrap();
        run_selection(&SelectionRequest {
            root,
            mode: RunMode::Failures,
            prompt: Some(&prompt),
            task,
            base: Some(&base),
            head: Some(&head),
            previous: Some(&previous),
        })
    }

    const SELECTION_LEDGER_DECLARED: &str = "cargo test -p alpha --lib declared_case";

    #[test]
    fn selection_ledger_retry_of_a_plan_only_fix_runs_the_declared_units_alone() {
        let plan = (".dev/plans/alpha.prompt.md", "plan\n");
        let selection = selection_ledger_retry(&[], plan, Some("alpha"));
        assert_eq!(
            selection_commands_of(&selection.units),
            [SELECTION_LEDGER_DECLARED]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert_eq!(selection_ledger_note_paths(&selection), [plan.0]);
        // A previous failure runs again beside them.
        let selection = selection_ledger_retry(&["b::"], plan, Some("alpha"));
        assert_eq!(
            selection_commands_of(&selection.units),
            ["cargo test -p alpha --lib b::", SELECTION_LEDGER_DECLARED]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert_eq!(selection_ledger_note_paths(&selection), [plan.0]);
    }

    #[test]
    fn selection_ledger_retry_of_a_code_fix_runs_failures_fix_units_and_declared_units() {
        let selection = selection_ledger_retry(&["b::"], ("src/a.rs", ""), Some("alpha"));
        assert_eq!(
            selection_commands_of(&selection.units),
            [
                "cargo test -p alpha --lib b::",
                SELECTION_LEDGER_DECLARED,
                "cargo test -p alpha --lib a::",
            ]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert!(selection.notes.is_empty(), "{selection:?}");
        let selection = selection_ledger_retry(&[], ("src/a.rs", ""), Some("alpha"));
        assert_eq!(
            selection_commands_of(&selection.units),
            [SELECTION_LEDGER_DECLARED, "cargo test -p alpha --lib a::"]
        );
        // A document that can reach a compiler is no plan file, so the diff is selected.
        let selection = selection_ledger_retry(&[], ("docs/guide.md", "guide\n"), Some("alpha"));
        assert_eq!(
            selection_ledger_note_paths(&selection),
            ["docs/guide.md"],
            "{selection:?}"
        );
        assert!(
            !selection.notes[0].detail.contains("compile input"),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_ledger_run_widens_a_root_function_without_callers_in_affected_mode_only() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        );
        let source = |value: &str| selection_open_fn(SELECTION_LEDGER_NAME, value);
        write("src/lib.rs", &source("    1\n"));
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        write("src/lib.rs", &source("    2\n"));
        git(&["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let prompt = root.join(".dev/pipeline/alpha.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(
            &prompt,
            format!("## Tasks\n- [ ] alpha - body\n## Status\n\nTask Base Commit: {base}\n"),
        )
        .unwrap();
        for mode in [RunMode::Task, RunMode::Affected] {
            let selection = run_selection(&SelectionRequest {
                root,
                mode,
                prompt: Some(&prompt),
                task: Some("alpha"),
                base: Some(&base),
                head: Some(&head),
                previous: None,
            });
            assert_eq!(selection_issue_rows(&selection.issues), [], "{mode:?}");
            if mode == RunMode::Affected {
                assert_eq!(
                    selection_commands_of(&selection.units),
                    ["cargo test -p alpha --lib"]
                );
                assert!(selection.notes.is_empty(), "{selection:?}");
            } else {
                assert_eq!(selection_commands_of(&selection.units), [""; 0]);
                let details: Vec<&str> = selection
                    .notes
                    .iter()
                    .map(|note| note.detail.as_str())
                    .collect();
                assert_eq!(
                    details,
                    [
                        "ledger: no selected test covers the change of src/lib.rs".to_owned(),
                        format!(
                            "ledger: no selected test covers the change of function {SELECTION_LEDGER_NAME} of src/lib.rs"
                        ),
                    ]
                );
            }
        }
    }

    #[test]
    fn selection_ledger_failures_run_without_a_task_adds_no_declared_unit() {
        let selection = selection_ledger_retry(&["b::"], ("src/a.rs", ""), None);
        assert_eq!(
            selection_commands_of(&selection.units),
            [
                "cargo test -p alpha --lib b::",
                "cargo test -p alpha --lib a::"
            ]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
    }

    #[test]
    fn selection_ledger_renamed_source_leaves_its_old_path_closed() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        );
        write("src/lib.rs", "mod before;\n");
        write(
            "src/before.rs",
            &selection_case_module(&[("#[test]", "selection_probe_moved_case")]),
        );
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        git(&["mv", "src/before.rs", "src/after.rs"]);
        write("src/lib.rs", "mod after;\n");
        git(&["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let changed: Vec<(String, char)> = selection_changed_paths(root, &base, &head)
            .unwrap()
            .into_iter()
            .map(|change| (change.path, change.status))
            .collect();
        assert_eq!(
            changed,
            [
                ("src/after.rs".to_owned(), 'A'),
                ("src/before.rs".to_owned(), 'D'),
                ("src/lib.rs".to_owned(), 'M'),
            ]
        );
        let prompt = root.join(".dev/pipeline/alpha.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(
            &prompt,
            format!("## Tasks\n- [ ] alpha - move\n## Status\n\nTask Base Commit: {base}\n"),
        )
        .unwrap();
        let selection = run_selection(&SelectionRequest {
            root,
            mode: RunMode::Task,
            prompt: Some(&prompt),
            task: Some("alpha"),
            base: None,
            head: Some(&head),
            previous: None,
        });
        // The old path keeps the unit of the base graph, and the new path gets its module.
        assert_eq!(
            selection_commands_of(&selection.units),
            [
                "cargo test -p alpha --lib after::",
                "cargo test -p alpha --lib",
            ]
        );
        assert_eq!(selection_open_items(&selection.ledger), [""; 0]);
        // The declaration in the root file gets no unit. The new file has its module unit, and
        // its lines outside every function stay open beside it.
        assert_eq!(selection_issue_rows(&selection.issues), []);
        let line = "of the module-level line";
        let narrow = format!("ledger: the selected units do not cover the whole change {line}");
        let none = "ledger: no selected test covers the change";
        assert_eq!(
            selection_widen_details(&selection),
            [
                format!("{narrow} src/after.rs:1"),
                format!("{narrow} src/after.rs:2"),
                format!("{narrow} src/after.rs:6"),
                format!("{none} of src/lib.rs"),
                format!("{none} {line} src/lib.rs:1"),
            ]
        );
    }

    #[test]
    fn selection_ledger_covered_path_gets_no_note_when_context_lines_change_the_counts() {
        // Repeated lines among new ones, before a long unchanged tail, make git count other
        // changed lines with context lines than without them.
        let source = |side: &str| {
            let blocks: String = (0..8)
                .map(|block| {
                    let lines: String = (0..4)
                        .map(|line| format!("{side}{block}-{line}\n"))
                        .collect();
                    format!("{lines}}}\n")
                })
                .collect();
            let tail: String = (0..200).map(|line| format!("kept {line:0>80}\n")).collect();
            format!(
                "/*\n{blocks}end {side}\n{tail}*/\n{}",
                selection_case_module(&[("#[test]", "selection_probe_counted_case")])
            )
        };
        let before = source("old");
        let (dir, graph) = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &before)]);
        let root = dir.path();
        let (_holder, config) = selection_ledger_config();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        std::fs::write(root.join("src/a.rs"), source("new")).unwrap();
        git(&["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        let counts = |context: &str| git(&["-c", context, "diff", "--numstat", &base, &head, "--"]);
        assert_ne!(counts("diff.context=3"), counts("diff.context=0"));

        let mut selection =
            select_code_changes(root, &graph, &base, &head, "", &[], false, false, false);
        let diff = selection.diff.take().unwrap();
        selection_ledger_finish(root, &mut selection, RunMode::Task, diff);
        assert_eq!(filters(&selection.units), ["a::"]);
        assert_eq!(selection_issue_rows(&selection.issues), []);
        // The comment lines are module-level lines, and the path itself passes the count check.
        assert!(!selection.notes.is_empty(), "{selection:?}");
        assert!(
            selection
                .notes
                .iter()
                .all(|note| note.detail.contains("of the module-level line src/a.rs:")),
            "{selection:?}"
        );
    }

    #[test]
    fn selection_widen_module_level_line_of_every_item_kind_is_left_open() {
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        // Each text with the number of its changed line.
        for (item, line) in [
            ("const LIMIT: u32 = 2;\n", 1),
            ("static LIMIT: u32 = 2;\n", 1),
            ("type Held = u64;\n", 1),
            ("struct Held {\n    value: u64,\n}\n", 2),
            ("enum Held {\n    Value(u64),\n}\n", 2),
            ("#[derive(Clone, Debug)]\nstruct Held;\n", 1),
            ("#[repr(C)]\nstruct Held;\n", 1),
            ("use std::fmt::Debug;\n", 1),
            ("pub use std::fmt::Display;\n", 1),
            ("impl Debug for Held {\n}\n", 1),
            ("impl Held {\n    const LIMIT: u32 = 2;\n}\n", 2),
            ("impl Held {\n    type Value = u64;\n}\n", 2),
        ] {
            let text = format!("{item}{cases}");
            let changed = item.lines().nth(line - 1).unwrap();
            let hunk = format!("@@ -{line} +{line} @@\n-{changed} // old\n+{changed}\n");
            for (path, root, commands) in [
                (
                    "src/a.rs",
                    "mod a;\n",
                    &["cargo test -p alpha --lib a::"][..],
                ),
                ("src/lib.rs", "", &[][..]),
            ] {
                let files: Vec<(&str, &str)> = if root.is_empty() {
                    vec![(path, &text)]
                } else {
                    vec![("src/lib.rs", root), (path, &text)]
                };
                let fixture = selection_fixture(&files);
                let changes = selection_change_of(path, &text, &hunk);
                let (_, issues) = selection_pair(fixture.0.path(), &fixture.1, &changes, &[]);
                assert_eq!(selection_issue_rows(&issues), [], "{path} {item}");
                let (open, selected) = selection_closed(fixture.0.path(), &fixture.1, &changes);
                assert_eq!(open, [format!("{path} line {line}")], "{path} {item}");
                assert_eq!(selected, commands, "{path} {item}");
                // The affected close widens the open line to its whole library.
                let (units, issues, ledger, _) =
                    select_from_changes(fixture.0.path(), &fixture.1, &changes, &[], false);
                let mut selection = Selection {
                    units,
                    issues,
                    ledger,
                    ..Selection::default()
                };
                selection_ledger_close(&mut selection, RunMode::Affected, &fixture.1, &fixture.1);
                let mut expected = commands.to_vec();
                expected.push("cargo test -p alpha --lib");
                assert_eq!(
                    selection_commands_of(&selection.units),
                    expected,
                    "{path} {item}"
                );
                assert_eq!(selection_issue_rows(&selection.issues), [], "{path} {item}");
                assert!(selection.notes.is_empty(), "{selection:?}");
            }
        }
    }

    #[test]
    fn selection_widen_change_inside_a_function_body_leaves_no_line_open() {
        let changed = selection_open_fn("selection_probe_outer", "    4\n");
        let text = format!(
            "{changed}{}",
            selection_case_module(&[("#[test]", "selection_probe_a_case")])
        );
        let (open, commands, issues) = selection_ledger_body_change(
            &[("src/lib.rs", "mod a;\n"), ("src/a.rs", &text)],
            "src/a.rs",
        );
        assert_eq!(open, Vec::<String>::new());
        assert_eq!(commands, ["cargo test -p alpha --lib a::"]);
        assert_eq!(issues, []);
    }

    #[test]
    fn selection_widen_macro_change_keeps_its_named_gap_and_is_not_widened() {
        let cases = selection_case_module(&[("#[test]", "selection_probe_a_case")]);
        for block in [
            "macro_rules! held {\n    () => {\n        2\n    };\n}\n",
            "thread_local! {\n    static HELD: u32 = {\n        2\n    };\n}\n",
        ] {
            let text = format!("{block}{cases}");
            let hunk = "@@ -3 +3 @@\n-        1\n+        2\n";
            for (path, root) in [("src/a.rs", "mod a;\n"), ("src/lib.rs", "")] {
                let files: Vec<(&str, &str)> = if root.is_empty() {
                    vec![(path, &text)]
                } else {
                    vec![("src/lib.rs", root), (path, &text)]
                };
                let fixture = selection_fixture(&files);
                let changes = selection_change_of(path, &text, hunk);
                let (units, issues, ledger, _) =
                    select_from_changes(fixture.0.path(), &fixture.1, &changes, &[], false);
                assert_eq!(issues.len(), 1, "{path} {block} {issues:?}");
                assert_eq!(issues[0].kind, IssueKind::ScopeGap);
                assert!(
                    issues[0]
                        .detail
                        .as_deref()
                        .unwrap()
                        .contains("inside a macro"),
                    "{issues:?}"
                );
                let commands = selection_commands_of(&units);
                let mut selection = Selection {
                    units,
                    issues,
                    ledger,
                    ..Selection::default()
                };
                assert_eq!(selection_open_items(&selection.ledger), [""; 0], "{block}");
                selection_ledger_close(&mut selection, RunMode::Affected, &fixture.1, &fixture.1);
                assert_eq!(selection_commands_of(&selection.units), commands, "{block}");
                assert_eq!(selection.issues.len(), 1, "{block}");
            }
        }
    }

    /// A workspace of `core`, with a module `a`, and `consumer`, which depends on it. `core` is a
    /// procedural macro library when `procedural` is set. Each pair of `change` writes a file, or
    /// removes it when the text is empty. Returns the repo, the base and the head.
    fn selection_widen_repo(
        procedural: bool,
        change: &[(&str, &str)],
    ) -> (TempDir, String, String) {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        let manifest = |name: &str| {
            format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n")
        };
        let library = if procedural {
            "[lib]\nproc-macro=true\n"
        } else {
            ""
        };
        write(
            "Cargo.toml",
            "[workspace]\nmembers=[\"core\",\"consumer\"]\nresolver=\"2\"\n",
        );
        write("core/Cargo.toml", &format!("{}{library}", manifest("core")));
        write(
            "core/src/lib.rs",
            &selection_widen_source("mod a;\nmod extra;\nconst ROOT: u32 = 1;\n", "root_case"),
        );
        write(
            "core/src/a.rs",
            &selection_widen_module("selection_probe_value", 1, 1),
        );
        write(
            "core/src/extra.rs",
            &selection_widen_source("", "extra_case"),
        );
        write(
            "consumer/Cargo.toml",
            &format!(
                "{}[dependencies]\ncore={{path=\"../core\"}}\n",
                manifest("consumer")
            ),
        );
        write("consumer/src/lib.rs", "mod user;\n");
        write(
            "consumer/src/user.rs",
            &selection_widen_module("selection_probe_user", 1, 1),
        );
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        for (path, text) in change {
            if text.is_empty() {
                std::fs::remove_file(root.join(path)).unwrap();
            } else {
                write(path, text);
            }
        }
        git(&["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        (repo, base, head)
    }

    fn selection_widen_source(items: &str, case: &str) -> String {
        format!("{items}{}", selection_case_module(&[("#[test]", case)]))
    }

    /// A module with a constant on line 1 and a function whose body is line 3.
    fn selection_widen_module(name: &str, constant: u32, body: u32) -> String {
        let value = selection_open_fn(name, &format!("    {body}\n"));
        selection_widen_source(
            &format!("const LIMIT: u32 = {constant};\n{value}"),
            "module_case",
        )
    }

    /// A package `alpha` with the modules `a` and `b`, each with one test, and one commit per
    /// entry of `steps`, which gives the values that `a` and `b` return.
    fn selection_redecide_repo(steps: &[(u32, u32)]) -> (TempDir, Vec<String>) {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        let module = |case: &str, value: u32| {
            format!(
                "pub {}{} value_of_{case}() -> u32 {{\n    {value}\n}}\n{}",
                "f",
                "n",
                selection_case_module(&[("#[test]", case)])
            )
        };
        write(
            "Cargo.toml",
            "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
        );
        write("src/lib.rs", "mod a;\nmod b;\n");
        selection_ledger_git(root, &config, &["init", "-q"]);
        let commits = steps
            .iter()
            .map(|(a, b)| {
                write("src/a.rs", &module("selection_probe_a_case", *a));
                write("src/b.rs", &module("selection_probe_b_case", *b));
                selection_ledger_git(root, &config, &["add", "-A", "--", "src", "Cargo.toml"]);
                selection_ledger_git(
                    root,
                    &config,
                    &["commit", "-q", "--allow-empty", "-m", "step"],
                );
                selection_ledger_git(root, &config, &["rev-parse", "HEAD"])
            })
            .collect();
        (repo, commits)
    }

    /// The failures selection from `base` to `head` over a record without a prompt that ended at
    /// `base`, holds no unit and has the fields of `fields`.
    fn selection_redecide_run(
        root: &Path,
        base: &str,
        head: &str,
        fields: serde_json::Value,
    ) -> Selection {
        let mut record = serde_json::json!({
            "schema_version": 1, "head": base, "prompt": null,
            "selection": [], "units": [], "issues": [],
        });
        for (key, value) in fields.as_object().unwrap() {
            record[key.as_str()] = value.clone();
        }
        let previous = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
        run_selection(&SelectionRequest {
            root,
            mode: RunMode::Failures,
            prompt: None,
            task: None,
            base: Some(base),
            head: Some(head),
            previous: Some(&previous),
        })
    }

    const SELECTION_REDECIDE_A: &str = "cargo test -p alpha --lib a::";
    const SELECTION_REDECIDE_B: &str = "cargo test -p alpha --lib b::";

    #[test]
    fn selection_redecide_carried_and_returned_paths_get_a_note_and_no_unit() {
        let (repo, commits) = selection_redecide_repo(&[(1, 1), (2, 1), (1, 2)]);
        let root = repo.path();
        let carried = serde_json::json!([
            {"kind": "scope-gap", "unit_id": null, "path": "src/a.rs", "detail": "earlier"},
            {"kind": "unclassified-path", "unit_id": null, "path": "tools/gone.sh"},
        ]);
        let selection = selection_redecide_run(
            root,
            &commits[2],
            &commits[2],
            serde_json::json!({"issues": carried}),
        );
        assert!(selection.units.is_empty(), "{selection:?}");
        assert_eq!(selection_issue_rows(&selection.issues), []);
        assert_eq!(
            selection_widen_details(&selection),
            [
                "ledger: no selected test covers the change of src/a.rs",
                "ledger: no selected test covers the change of tools/gone.sh",
            ]
        );
        // A path that this diff changes is decided by the diff.
        let changed = selection_redecide_run(
            root,
            &commits[0],
            &commits[1],
            serde_json::json!({"issues": [carried[0]]}),
        );
        assert_eq!(
            selection_commands_of(&changed.units),
            [SELECTION_REDECIDE_A]
        );
        assert!(changed.notes.is_empty(), "{changed:?}");
    }

    #[test]
    fn selection_redecide_unreadable_head_workspace_keeps_the_reruns_and_the_paths() {
        let (repo, commits) = selection_redecide_repo(&[(1, 1)]);
        let root = repo.path();
        std::fs::write(root.join("Cargo.toml"), "not a manifest").unwrap();
        let unit = failed_unit("a::");
        let selection = selection_redecide_run(
            root,
            &commits[0],
            &commits[0],
            serde_json::json!({
                "selection": [unit.selection_unit_json()],
                "issues": [{"kind": "scope-gap", "unit_id": null, "path": "src/a.rs"}],
            }),
        );
        assert_eq!(selection_commands_of(&selection.units), [unit.command]);
        assert_eq!(selection.issues.len(), 1, "{selection:?}");
        assert_eq!(selection_ledger_note_paths(&selection), ["src/a.rs"]);
        assert_eq!(selection.selection_base.as_ref(), Some(&commits[0]));
    }

    #[test]
    fn selection_redecide_task_and_affected_runs_name_the_base_of_their_diff() {
        let (repo, commits) = selection_redecide_repo(&[(1, 1), (2, 1)]);
        let root = repo.path();
        // The record holds the full id, which names the same commit in a later run.
        let task = selection_widen_run(root, RunMode::Task, &commits[0][..12], &commits[1], "");
        assert_eq!(task.selection_base.as_ref(), Some(&commits[0]));
        let affected = selection_widen_run(root, RunMode::Affected, &commits[0], &commits[1], "");
        assert_eq!(affected.selection_base.as_ref(), Some(&commits[0]));
        let unknown = selection_widen_run(root, RunMode::Task, "abc123", &commits[1], "");
        assert_eq!(unknown.selection_base, None);
    }

    /// One selection of `task` from `base` to `head`. The failures mode reads an earlier record
    /// without a failure.
    fn selection_widen_run(
        root: &Path,
        mode: RunMode,
        base: &str,
        head: &str,
        fields: &str,
    ) -> Selection {
        let prompt = root.join(".dev/pipeline/alpha.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(
            &prompt,
            format!(
                "## Tasks\n- [ ] alpha - widen\n{fields}## Status\n\nTask Base Commit: {base}\n"
            ),
        )
        .unwrap();
        let record = serde_json::json!({
            "schema_version": 1,
            "head": base,
            "prompt": null,
            "selection": [],
            "units": [],
            "issues": [],
        });
        let previous = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
        run_selection(&SelectionRequest {
            root,
            mode,
            prompt: (mode == RunMode::Task).then_some(prompt.as_path()),
            task: (mode == RunMode::Task).then_some("alpha"),
            base: (mode != RunMode::Task).then_some(base),
            head: Some(head),
            previous: (mode == RunMode::Failures).then_some(previous.as_path()),
        })
    }

    fn selection_widen_details(selection: &Selection) -> Vec<&str> {
        selection
            .notes
            .iter()
            .map(|note| {
                assert_eq!(note.kind, NoteKind::NoTests);
                note.detail.as_str()
            })
            .collect()
    }

    fn selection_widen_sorted(selection: &Selection) -> Vec<String> {
        let mut commands = selection_commands_of(&selection.units);
        commands.sort();
        commands
    }

    const SELECTION_WIDEN_BOTH: [&str; 2] =
        ["cargo test -p consumer --lib", "cargo test -p core --lib"];

    #[test]
    fn selection_widen_constant_of_a_module_widens_in_the_affected_mode_alone() {
        let changed = selection_widen_module("selection_probe_value", 2, 1);
        let (repo, base, head) = selection_widen_repo(false, &[("core/src/a.rs", &changed)]);
        let affected = selection_widen_run(repo.path(), RunMode::Affected, &base, &head, "");
        assert_eq!(selection_widen_sorted(&affected), SELECTION_WIDEN_BOTH);
        assert_eq!(selection_issue_rows(&affected.issues), []);
        assert!(affected.notes.is_empty(), "{affected:?}");
        for mode in [RunMode::Task, RunMode::Failures] {
            let selection = selection_widen_run(repo.path(), mode, &base, &head, "");
            assert_eq!(
                selection_commands_of(&selection.units),
                ["cargo test -p core --lib a::"],
                "{mode:?}"
            );
            assert_eq!(selection_issue_rows(&selection.issues), [], "{mode:?}");
            assert_eq!(
                selection_widen_details(&selection),
                ["ledger: the selected units do not cover the whole change of the module-level line core/src/a.rs:1"],
                "{mode:?}"
            );
        }
    }

    #[test]
    fn selection_widen_constant_of_a_root_source_gets_a_note_outside_the_affected_mode() {
        let changed =
            selection_widen_source("mod a;\nmod extra;\nconst ROOT: u32 = 2;\n", "root_case");
        let (repo, base, head) = selection_widen_repo(false, &[("core/src/lib.rs", &changed)]);
        let affected = selection_widen_run(repo.path(), RunMode::Affected, &base, &head, "");
        assert_eq!(selection_widen_sorted(&affected), SELECTION_WIDEN_BOTH);
        assert_eq!(selection_issue_rows(&affected.issues), []);
        assert!(affected.notes.is_empty(), "{affected:?}");
        for mode in [RunMode::Task, RunMode::Failures] {
            let selection = selection_widen_run(repo.path(), mode, &base, &head, "");
            assert_eq!(selection_commands_of(&selection.units), [""; 0], "{mode:?}");
            assert_eq!(selection_issue_rows(&selection.issues), [], "{mode:?}");
            assert_eq!(
                selection_widen_details(&selection),
                [
                    "ledger: no selected test covers the change of core/src/lib.rs",
                    "ledger: no selected test covers the change of the module-level line core/src/lib.rs:3",
                ],
                "{mode:?}"
            );
        }
    }

    #[test]
    fn selection_widen_proc_macro_package_change_is_noted_beside_its_module_unit() {
        let changed = selection_widen_module("selection_probe_value", 1, 2);
        for procedural in [true, false] {
            let (repo, base, head) =
                selection_widen_repo(procedural, &[("core/src/a.rs", &changed)]);
            let affected = selection_widen_run(repo.path(), RunMode::Affected, &base, &head, "");
            assert_eq!(selection_widen_sorted(&affected), SELECTION_WIDEN_BOTH);
            assert_eq!(selection_issue_rows(&affected.issues), []);
            assert!(affected.notes.is_empty(), "{affected:?}");
            for mode in [RunMode::Task, RunMode::Failures] {
                let selection = selection_widen_run(repo.path(), mode, &base, &head, "");
                assert_eq!(
                    selection_commands_of(&selection.units),
                    ["cargo test -p core --lib a::"],
                    "{procedural} {mode:?}"
                );
                assert_eq!(selection_issue_rows(&selection.issues), []);
                let open = "ledger: the selected units do not cover the whole change of";
                let expected = if procedural {
                    vec![
                        format!("{open} core/src/a.rs"),
                        format!("{open} function selection_probe_value of core/src/a.rs"),
                    ]
                } else {
                    Vec::new()
                };
                assert_eq!(
                    selection_widen_details(&selection),
                    expected,
                    "{procedural} {mode:?}"
                );
            }
        }
    }

    #[test]
    fn selection_widen_change_outside_the_proc_macro_package_gets_no_note() {
        let changed = selection_widen_module("selection_probe_user", 1, 2);
        let (repo, base, head) = selection_widen_repo(true, &[("consumer/src/user.rs", &changed)]);
        for mode in [RunMode::Task, RunMode::Failures] {
            let selection = selection_widen_run(repo.path(), mode, &base, &head, "");
            assert_eq!(
                selection_commands_of(&selection.units),
                ["cargo test -p consumer --lib user::"],
                "{mode:?}"
            );
            assert_eq!(selection_issue_rows(&selection.issues), []);
            assert!(selection.notes.is_empty(), "{selection:?}");
        }
    }

    #[test]
    fn selection_widen_deleted_source_of_a_proc_macro_package_is_noted() {
        let root = selection_widen_source("mod a;\nconst ROOT: u32 = 1;\n", "root_case");
        let change = [
            ("core/src/lib.rs", root.as_str()),
            ("core/src/extra.rs", ""),
        ];
        let (repo, base, head) = selection_widen_repo(true, &change);
        let affected = selection_widen_run(repo.path(), RunMode::Affected, &base, &head, "");
        assert_eq!(selection_widen_sorted(&affected), SELECTION_WIDEN_BOTH);
        assert_eq!(selection_issue_rows(&affected.issues), []);
        for mode in [RunMode::Task, RunMode::Failures] {
            let selection = selection_widen_run(repo.path(), mode, &base, &head, "");
            // The deleted source keeps the units that its base owner gives it, and no more.
            assert_eq!(
                selection_widen_sorted(&selection),
                SELECTION_WIDEN_BOTH,
                "{mode:?}"
            );
            assert_eq!(selection_issue_rows(&selection.issues), [], "{mode:?}");
            let deleted =
                "ledger: the selected units do not cover the whole change of core/src/extra.rs";
            assert!(
                selection_widen_details(&selection).contains(&deleted),
                "{selection:?}"
            );
        }
    }

    #[test]
    fn selection_widen_declared_command_with_a_test_filter_covers_no_required_target() {
        let mut impact = CargoImpactSelection::empty();
        impact
            .required
            .insert(alpha_target(), ["data.txt".to_owned()].into());
        for (command, covers) in [
            ("cargo test -p alpha --lib", true),
            ("cargo test -p alpha --all-targets", true),
            ("cargo test --workspace", true),
            ("cargo test -p alpha --lib -- --include-ignored", true),
            ("cargo test -p alpha --lib -- --exact --nocapture", true),
            ("cargo test -p alpha --lib -- --test-threads 1", true),
            ("cargo test -p alpha --lib case", false),
            ("cargo test -p alpha case", false),
            ("cargo test --workspace case", false),
            ("cargo test -p alpha --lib case -- --exact", false),
            ("cargo test -p alpha --lib -- --skip case", false),
            ("cargo test -p alpha --lib -- --ignored", false),
            ("cargo test -p alpha --lib -- --bench", false),
        ] {
            let declared = cargo_tests::parse_acceptance(&[command.to_owned()]).unwrap();
            let units = cargo_tests::target_units(&impact, &declared);
            let expected: &[&str] = if covers {
                &[]
            } else {
                &["cargo test -p alpha --lib"]
            };
            assert_eq!(selection_commands_of(&units), expected, "{command}");
        }
        // One unfiltered command beside a filtered one covers the target.
        let declared = cargo_tests::parse_acceptance(&[
            "cargo test -p alpha --lib case".to_owned(),
            "cargo test -p alpha --lib".to_owned(),
        ])
        .unwrap();
        assert_eq!(cargo_tests::target_units(&impact, &declared), []);
    }

    #[test]
    fn selection_widen_task_run_leaves_a_changed_manifest_to_the_first_finalize_round() {
        let data = "[package]\nname=\"core\"\nversion=\"0.2.0\"\nedition=\"2021\"\n";
        let (repo, base, head) = selection_widen_repo(false, &[("core/Cargo.toml", data)]);
        for acceptance in [
            "cargo test -p core --lib module_case",
            "cargo test -p core --lib",
        ] {
            let fields = format!("  - **Acceptance**: `{acceptance}`\n");
            let selection = selection_widen_run(repo.path(), RunMode::Task, &base, &head, &fields);
            let core: Vec<&SelectionUnit> = selection
                .units
                .iter()
                .filter(|unit| unit.package.as_deref() == Some("core"))
                .collect();
            // The changed manifest no longer widens the task run to the package. Only the
            // declared command runs, and the manifest waits for the first finalize round.
            assert_eq!(core.len(), 1, "{selection:?}");
            assert_eq!(core[0].command, acceptance);
            assert!(core[0].reason.contains("declared Acceptance"), "{core:?}");
            assert_eq!(
                selection_finalize_notes(&selection),
                ["core/Cargo.toml"],
                "{selection:?}"
            );
            assert_eq!(selection_issue_rows(&selection.issues), []);
        }
    }

    #[test]
    fn selection_widen_baseline_over_packages_gives_one_unit_per_package() {
        let units = |command: &str| {
            let declared = cargo_tests::parse_acceptance(&[command.to_owned()]).unwrap();
            cargo_tests::baseline_units(&declared, "abc123")
        };
        let split = units(
            "cargo test -p alpha --package beta --package=gamma -p alpha --features x case -- --exact --skip other",
        );
        let rows: Vec<(Option<&str>, &str)> = split
            .iter()
            .map(|unit| (unit.package.as_deref(), unit.command.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    Some("alpha"),
                    "cargo test -p alpha --features x case -- --exact --skip other"
                ),
                (
                    Some("beta"),
                    "cargo test -p beta --features x case -- --exact --skip other"
                ),
                (
                    Some("gamma"),
                    "cargo test -p gamma --features x case -- --exact --skip other"
                ),
            ]
        );
        for unit in &split {
            assert_eq!(unit.kind, UnitKind::Baseline);
            assert_eq!(unit.bound_commit.as_deref(), Some("abc123"));
            assert_eq!(unit.filter.as_deref(), Some("case"));
            assert_eq!(unit.harness, ["--exact", "--skip", "other"]);
        }
        assert_eq!(units("cargo test -p alpha -p beta").len(), 2);
        // A target selector, one package or the workspace keeps the command as declared.
        for command in [
            "cargo test -p alpha -p beta --lib",
            "cargo test -p alpha -p beta --bins case",
            "cargo test -p alpha -p beta --tests",
            "cargo test -p alpha -p beta --test flow",
            "cargo test -p alpha -p beta --all-targets",
            "cargo test -p alpha case",
            "cargo test --workspace case",
        ] {
            let kept = units(command);
            assert_eq!(selection_commands_of(&kept), [command]);
        }
    }

    #[test]
    fn selection_widen_task_run_gives_a_baseline_unit_to_each_package() {
        let changed = selection_widen_module("selection_probe_value", 1, 2);
        let (repo, base, head) = selection_widen_repo(false, &[("core/src/a.rs", &changed)]);
        let fields = "  - **Baseline**: `cargo test -p core -p consumer module_case`\n";
        let selection = selection_widen_run(repo.path(), RunMode::Task, &base, &head, fields);
        let baselines: Vec<&str> = selection
            .units
            .iter()
            .filter(|unit| unit.kind == UnitKind::Baseline)
            .map(|unit| unit.command.as_str())
            .collect();
        assert_eq!(
            baselines,
            [
                "cargo test -p core module_case",
                "cargo test -p consumer module_case",
            ]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
    }

    /// Files of a fixture package `alpha`. An empty content removes the file.
    type SelectionFenceFiles<'a> = &'a [(&'a str, &'a [u8])];

    /// A package `alpha` with `base` committed and then `change`. Returns the repo and both
    /// commits.
    fn selection_fence_cfg_repo(
        base: SelectionFenceFiles,
        change: SelectionFenceFiles,
    ) -> (TempDir, String, String) {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let write = |files: SelectionFenceFiles| {
            for (path, bytes) in files {
                let full = root.join(path);
                if bytes.is_empty() {
                    std::fs::remove_file(full).unwrap();
                } else {
                    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                    std::fs::write(full, bytes).unwrap();
                }
            }
        };
        write(&[(
            "Cargo.toml",
            b"[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
        )]);
        write(base);
        selection_ledger_git(root, &config, &["init", "-q"]);
        selection_ledger_git(root, &config, &["add", "-A"]);
        let first = selection_ledger_commit(root, &config);
        write(change);
        selection_ledger_git(root, &config, &["add", "-A"]);
        let second = selection_ledger_commit(root, &config);
        (repo, first, second)
    }

    /// The task selection of one source `a` of a library, before and after a change.
    fn selection_fence_cfg_module(before: &str, after: &str) -> Selection {
        let cases = selection_case_module(&[("#[test]", "selection_fence_case")]);
        let (before, after) = (format!("{before}{cases}"), format!("{after}{cases}"));
        let (repo, base, head) = selection_fence_cfg_repo(
            &[("src/lib.rs", b"mod a;\n"), ("src/a.rs", before.as_bytes())],
            &[("src/a.rs", after.as_bytes())],
        );
        selection_widen_run(repo.path(), RunMode::Task, &base, &head, "")
    }

    fn selection_fence_cfg_notes(selection: &Selection, kind: NoteKind) -> Vec<&str> {
        selection
            .notes
            .iter()
            .filter(|note| note.kind == kind)
            .map(|note| note.detail.as_str())
            .collect()
    }

    /// The selection has no unit and no issue, and a note says that the platform leaves it out.
    fn selection_fence_cfg_left_out(selection: &Selection, place: &str) {
        assert_eq!(selection_commands_of(&selection.units), [""; 0], "{place}");
        assert_eq!(selection_issue_rows(&selection.issues), [], "{place}");
        let notes = selection_fence_cfg_notes(selection, NoteKind::NoTests);
        let platform = format!("disabled on {}", std::env::consts::OS);
        assert!(
            notes
                .iter()
                .any(|note| note.starts_with(place) && note.contains(&platform)),
            "{place}: {notes:?}"
        );
    }

    /// The selection runs the module, with no issue and no word about a disabled gate.
    fn selection_fence_cfg_normal(selection: &Selection, what: &str) {
        assert_eq!(
            selection_commands_of(&selection.units),
            ["cargo test -p alpha --lib a::"],
            "{what}: {selection:?}"
        );
        assert_eq!(selection_issue_rows(&selection.issues), [], "{what}");
        assert!(
            !selection
                .notes
                .iter()
                .any(|note| note.detail.contains("disabled on")),
            "{what}: {:?}",
            selection.notes
        );
    }

    /// A function `selection_probe` with the body `body` under the lines of `gate`.
    fn selection_fence_cfg_probe(gate: &str, body: &str) -> String {
        format!(
            "{gate}{}",
            selection_open_fn("selection_probe", &format!("    {body}\n"))
        )
    }

    #[test]
    fn selection_fence_cfg_change_under_a_disabled_gate_gets_a_note_and_no_unit() {
        let off = "target_os = \"none\"";
        let name = "selection_probe";
        let gates = [
            format!("#[cfg({off})]\n"),
            format!("#[cfg(all(unix, {off}))]\n"),
            format!("#[cfg(not(any(unix, windows)))]\n#[inline]\n"),
            format!("#[cfg_attr(all(), cfg({off}))]\n"),
            format!("#[allow(dead_code)]\n#[cfg(\n    {off}\n)]\n// kept\n"),
        ];
        for gate in &gates {
            let selection = selection_fence_cfg_module(
                &selection_fence_cfg_probe(gate, "1"),
                &selection_fence_cfg_probe(gate, "2"),
            );
            selection_fence_cfg_left_out(&selection, &format!("function {name} of src/a.rs"));
        }
        // A gate on an enclosing module, impl or block holds for everything inside.
        let wrappers: [(&str, &str); 4] = [
            ("#[cfg(OFF)]\nmod inner {\n", "}\n"),
            ("mod inner {\n#![cfg(OFF)]\n", "}\n"),
            ("struct S;\n#[cfg(OFF)]\nimpl S {\n", "}\n"),
            ("#![cfg(OFF)]\n", ""),
        ];
        for (open, close) in wrappers {
            let open = open.replace("OFF", off);
            let wrap = |body| format!("{open}{}{close}", selection_fence_cfg_probe("", body));
            let selection = selection_fence_cfg_module(&wrap("1"), &wrap("2"));
            selection_fence_cfg_left_out(&selection, &format!("function {name} of src/a.rs"));
        }
        // Module-level lines, a comment, a new item and a deleted function.
        let constant = |value| format!("#[cfg({off})]\nconst LIMIT: u32 = {value};\n");
        let documented = |value| format!("#[cfg({off})]\n// {value}\nconst LIMIT: u32 = 1;\n");
        let record = |value| {
            format!(
                "struct S {{\n    #[cfg({off})]\n    limit: [u8; {value}],\n    kept: u32,\n}}\n"
            )
        };
        for (before, after) in [
            (constant("1"), constant("2")),
            (documented("one"), documented("one\n// two")),
            (record("1"), record("2")),
            (String::new(), constant("1")),
        ] {
            let selection = selection_fence_cfg_module(&before, &after);
            selection_fence_cfg_left_out(&selection, "module-level code of src/a.rs");
        }
        let gate = format!("#[cfg({off})]\n");
        let added = selection_fence_cfg_probe(&gate, "1");
        for (before, after) in [("", added.as_str()), (added.as_str(), "")] {
            let selection = selection_fence_cfg_module(before, after);
            selection_fence_cfg_left_out(&selection, "");
        }
    }

    #[test]
    fn selection_fence_cfg_disabled_twin_is_left_out_and_its_enabled_neighbours_are_not() {
        let off = "#[cfg(target_os = \"none\")]\n";
        // The other definition of the name is the one of this platform.
        let twins = |left, right| {
            format!(
                "{off}f\x6e twin() -> u32 {{\n    {left}\n}}\n#[cfg(not(target_os = \"none\"))]\nf\x6e twin() -> u32 {{\n    {right}\n}}\n"
            )
        };
        let selection = selection_fence_cfg_module(&twins(1, 1), &twins(2, 1));
        selection_fence_cfg_left_out(&selection, "function twin of src/a.rs");
        // Each neighbour of a gated construct stays enabled.
        let neighbours = [
            ("#[cfg(OFF)]\nconst A: u32 = 1;\nconst B: u32 = NEW;\n", ""),
            ("#[cfg(OFF)] const A: u32 = 1; const B: u32 = NEW;\n", ""),
            (
                "struct S {\n    #[cfg(OFF)]\n    a: u32,\n    b: [u8; NEW],\n}\n",
                "",
            ),
            (
                "struct S {\n    #[cfg(OFF)]\n    union: u32,\n    b: [u8; NEW],\n}\nmod m {}\n",
                "",
            ),
            (
                "enum E {\n    #[cfg(OFF)]\n    A { x: u32 },\n    B = NEW,\n}\n",
                "",
            ),
            ("#[cfg(OFF)]\nuse crate::{a, b};\nconst B: u32 = NEW;\n", ""),
            (
                "f\x6e f<#[cfg(OFF)] const N: usize>() {}\nconst B: u32 = NEW;\n",
                "",
            ),
            (
                "struct S<\n    #[cfg(OFF)]\n    T,\n    #[cfg(OFF)]\n    U>(\n    [u8; NEW],\n);\n",
                "",
            ),
            ("#[cfg(OFF)]\nimpl S {}\nconst B: u32 = NEW;\n", ""),
            // A macro gives the attribute its own meaning.
            (
                "choose! {\n    if #[cfg(OFF)] {\n    } else {\n        const B: u32 = NEW;\n    }\n}\n",
                "macro",
            ),
        ];
        for (text, kind) in neighbours {
            let text = text.replace("OFF", "target_os = \"none\"");
            let selection =
                selection_fence_cfg_module(&text.replace("NEW", "1"), &text.replace("NEW", "2"));
            assert!(
                selection_fence_cfg_notes(&selection, NoteKind::NoTests)
                    .iter()
                    .all(|note| !note.contains("disabled on")),
                "{text}: {:?}",
                selection.notes
            );
            if kind.is_empty() {
                selection_fence_cfg_normal(&selection, &text);
            } else {
                assert!(!selection.issues.is_empty(), "{text}: {selection:?}");
            }
        }
        // One function with a change in an enabled and in a disabled statement runs its module.
        let mixed = |left, right| {
            format!(
                "f\x6e probe() {{\n    #[cfg(target_os = \"none\")]\n    first({left});\n    second({right});\n}}\n"
            )
        };
        let selection = selection_fence_cfg_module(&mixed(1, 1), &mixed(2, 2));
        assert_eq!(
            selection_commands_of(&selection.units),
            ["cargo test -p alpha --lib a::"]
        );
        assert_eq!(selection_issue_rows(&selection.issues), []);
    }

    #[test]
    fn selection_fence_cfg_a_change_that_turns_code_off_or_on_follows_the_normal_rules() {
        let off = "#[cfg(target_os = \"none\")]\n";
        let plain = selection_fence_cfg_probe("", "1");
        let gated = selection_fence_cfg_probe(off, "1");
        for (before, after) in [(&plain, &gated), (&gated, &plain)] {
            let selection = selection_fence_cfg_module(before, after);
            selection_fence_cfg_normal(&selection, after);
        }
        let statement = |gate: &str| format!("f\x6e probe() {{\n{gate}    cleanup();\n}}\n");
        for (before, after) in [("", off), (off, "")] {
            let selection = selection_fence_cfg_module(&statement(before), &statement(after));
            selection_fence_cfg_normal(&selection, after);
        }
        // A new gated module or block around code that stays turns that code off, and removing it
        // turns the code on.
        for (open, close) in [("mod wrapper {\n", "}\n"), ("const _: () = {\n", "};\n")] {
            let wrapped = format!("{off}{open}{plain}{close}");
            for (before, after) in [(&plain, &wrapped), (&wrapped, &plain)] {
                let selection = selection_fence_cfg_module(before, after);
                assert!(
                    selection
                        .notes
                        .iter()
                        .all(|note| !note.detail.contains("disabled on")),
                    "{after}: {:?}",
                    selection.notes
                );
            }
        }
        for header in ["mod inner {\n", "struct S;\nimpl S {\n"] {
            let body = selection_fence_cfg_probe("", "1");
            let before = format!("{header}{body}}}\n");
            let after = before.replacen(
                header.lines().last().unwrap(),
                &format!("{off}{}", header.lines().last().unwrap()),
                1,
            );
            let selection = selection_fence_cfg_module(&before, &after);
            assert!(
                selection_fence_cfg_notes(&selection, NoteKind::NoTests)
                    .iter()
                    .all(|note| !note.contains("disabled on")),
                "{after}: {:?}",
                selection.notes
            );
        }
    }

    #[test]
    fn selection_fence_cfg_unproven_gate_follows_the_normal_rules_with_one_note() {
        let cases = [
            ("#[cfg(feature = \"extra\")]\n", "cfg(feature = \"extra\")"),
            ("#[cfg(debug_assertions)]\n", "cfg(debug_assertions)"),
            (
                "#[cfg(any(target_os = \"none\", feature = \"extra\"))]\n",
                "cfg(any(target_os = \"none\", feature = \"extra\"))",
            ),
            (
                "#[cfg_attr(feature = \"extra\", cfg(target_os = \"none\"))]\n",
                "cfg_attr(feature = \"extra\", cfg(target_os = \"none\"))",
            ),
            ("#[cfg(feature = \"test\")]\n", "cfg(feature = \"test\")"),
        ];
        for (gate, named) in cases {
            let selection = selection_fence_cfg_module(
                &selection_fence_cfg_probe(gate, "1\n    + 1"),
                &selection_fence_cfg_probe(gate, "2\n    + 2"),
            );
            selection_fence_cfg_normal(&selection, gate);
            assert_eq!(
                selection_fence_cfg_notes(&selection, NoteKind::CfgUnknown),
                [format!(
                    "{named} around a change of src/a.rs cannot be proven on {}",
                    std::env::consts::OS
                )],
                "{gate}"
            );
        }
        // The atom `test` is not evaluated, a proven gate holds and other attributes are no gate.
        for gate in [
            "#[cfg(not(test))]\n",
            "#[cfg(all(test, unix))]\n",
            "#[cfg(any(test, target_os = \"none\"))]\n",
            "#[cfg(test)]\n",
            "#[cfg(any(unix, windows))]\n",
            "#[cfg(not(target_os = \"none\"))]\n",
            "#[cfg_attr(target_os = \"none\", cfg(feature = \"extra\"))]\n",
            "#[cfg_attr(feature = \"extra\", derive(Debug))]\n",
            "#[doc = \"#[cfg(target_os = \\\"none\\\")]\"]\n",
        ] {
            let selection = selection_fence_cfg_module(
                &selection_fence_cfg_probe(gate, "1"),
                &selection_fence_cfg_probe(gate, "2"),
            );
            selection_fence_cfg_normal(&selection, gate);
            assert_eq!(selection.notes, [], "{gate}");
        }
    }

    #[test]
    fn selection_fence_cfg_module_declaration_gates_its_file_on_every_way() {
        let off = "#[cfg(target_os = \"none\")]\n";
        let cases = selection_case_module(&[("#[test]", "selection_fence_case")]);
        let source = |body| format!("{}{cases}", selection_fence_cfg_probe("", body));
        let (before, after) = (source("1"), source("2"));
        let run = |root: String, extra: &str| {
            let (repo, base, head) = selection_fence_cfg_repo(
                &[
                    ("src/lib.rs", root.as_bytes()),
                    ("src/main.rs", extra.as_bytes()),
                    ("src/a.rs", b"mod b;\n"),
                    ("src/a/b.rs", before.as_bytes()),
                ],
                &[("src/a/b.rs", after.as_bytes())],
            );
            selection_widen_run(repo.path(), RunMode::Task, &base, &head, "")
        };
        let bin = "f\x6e main() {}\n";
        // The gate sits two files above the change.
        let selection = run(format!("{off}mod a;\n"), bin);
        selection_fence_cfg_left_out(&selection, "function selection_probe of src/a/b.rs");
        // Another declaration, another target or an include reaches the file without the gate.
        for (root, extra) in [
            ("mod a;\n".to_owned(), bin),
            (format!("{off}mod a;\n"), "mod a;\nf\x6e main() {}\n"),
            (
                format!("{off}mod a;\nmacro_rules! declare {{ () => {{ mod a; }}; }}\n"),
                bin,
            ),
        ] {
            let selection = run(root.clone(), extra);
            assert!(!selection.units.is_empty(), "{root}{extra}: {selection:?}");
            assert!(
                selection
                    .notes
                    .iter()
                    .all(|note| !note.detail.contains("disabled on")),
                "{root}{extra}: {:?}",
                selection.notes
            );
        }
        // A declaration that the change gates follows the normal rules for the file too.
        let (repo, base, head) = selection_fence_cfg_repo(
            &[("src/lib.rs", b"mod a;\n"), ("src/a.rs", before.as_bytes())],
            &[
                ("src/lib.rs", format!("{off}mod a;\n").as_bytes()),
                ("src/a.rs", after.as_bytes()),
            ],
        );
        let selection = selection_widen_run(repo.path(), RunMode::Task, &base, &head, "");
        assert_eq!(
            selection_commands_of(&selection.units),
            ["cargo test -p alpha --lib a::"],
            "{selection:?}"
        );
        assert!(
            selection
                .notes
                .iter()
                .all(|note| !note.detail.contains("disabled on")),
            "{:?}",
            selection.notes
        );
    }

    /// The lines of `text` that sit in a runnable doc comment example, with their items.
    fn selection_fence_cfg_examples(text: &str) -> Vec<(usize, String)> {
        selection_doc_examples("src/a.rs", text, &selection_cfg_file(text))
            .into_iter()
            .collect()
    }

    #[test]
    fn selection_fence_cfg_doc_examples_follow_the_fence_and_its_words() {
        let fence = "`".repeat(3);
        let lines = |numbers: &[usize], item: &str| {
            numbers
                .iter()
                .map(|&number| (number, item.to_owned()))
                .collect::<Vec<_>>()
        };
        for words in [
            "",
            "rust",
            " rust",
            "no_run",
            "compile_fail,E0308",
            "should_panic",
            "edition2021",
            "ignore-windows",
            "rust,other",
        ] {
            let text =
                format!("/// {fence}{words}\n/// call();\n/// {fence}\nf\x6e probe() {{}}\n");
            assert_eq!(
                selection_fence_cfg_examples(&text),
                lines(&[1, 2, 3], "probe"),
                "{words}"
            );
        }
        for words in ["ignore", "rust,ignore", "text", "toml", "json", "sh"] {
            let text =
                format!("/// {fence}{words}\n/// call();\n/// {fence}\nf\x6e probe() {{}}\n");
            assert_eq!(selection_fence_cfg_examples(&text), [], "{words}");
        }
        let forms = [
            // Tildes, a longer closing fence and prose around the block.
            ("/// Prose\n/// ~~~\n/// x();\n/// ~~~~\n/// Prose\npub struct Probe;\n", vec![2, 3, 4], "Probe"),
            // An unclosed fence runs to the end of the docs, also across another attribute.
            ("/// FENCE\n#[inline]\n// note\n///\n/// x();\nasync f\x6e probe() {}\n/// Prose\nf\x6e other() {}\n", vec![1, 4, 5], "probe"),
            ("/**\n * FENCE\n * x();\n * FENCE\n */\nconst PROBE: u32 = 1;\n", vec![2, 3, 4], "PROBE"),
            ("/*! FENCE\nx();\nFENCE */\n", vec![1, 2, 3], "the module of src/a.rs"),
            ("mod probe {\n    //! FENCE\n    //! x();\n}\n", vec![2, 3], "probe"),
            ("#[doc = \"FENCE\"]\n#[doc = \"x();\"]\n#[doc = \"FENCE\"]\nfn probe() {}\n", vec![1, 2, 3], "probe"),
            ("#[doc = \"FENCE\\nx();\\nFENCE\"]\nfn probe() {}\n", vec![1], "probe"),
            ("#[doc = r#\"\nFENCE\nlet a = \"\\n\";\nFENCE\n\"#]\nfn probe() {}\n", vec![2, 3, 4], "probe"),
            ("#![doc = \"FENCE\\nx();\"]\n", vec![1], "the module of src/a.rs"),
        ];
        for (text, numbers, item) in forms {
            let text = text.replace("FENCE", &fence);
            assert_eq!(
                selection_fence_cfg_examples(&text),
                lines(&numbers, item),
                "{text}"
            );
        }
        for text in [
            "//// FENCE\n//// x();\nfn probe() {}\n",
            "// FENCE\n// x();\nfn probe() {}\n",
            "/* FENCE */\nfn probe() {}\n",
            "const PROBE: &str = \"/// FENCE\";\n",
            "const PROBE: &str = \"#[doc = r\\\"FENCE\\\"]\";\n",
            "/// A `x` and ``` inline ``` text.\nfn probe() {}\n",
        ] {
            let text = text.replace("FENCE", &fence);
            assert_eq!(selection_fence_cfg_examples(&text), [], "{text}");
        }
    }

    /// The doc comment issues of a task selection, as items.
    fn selection_fence_cfg_symbols(selection: &Selection) -> Vec<&str> {
        selection
            .issues
            .iter()
            .map(|issue| {
                assert_eq!(issue.kind, IssueKind::UnsupportedHarness, "{issue:?}");
                assert_eq!(issue.path.as_deref(), Some("src/a.rs"), "{issue:?}");
                issue.symbol.as_deref().unwrap_or_default()
            })
            .collect()
    }

    #[test]
    fn selection_fence_cfg_change_inside_a_runnable_example_names_the_item() {
        let fence = "`".repeat(3);
        let docs = |words: &str, body: &str| {
            format!(
                "/// Prose.\n/// {fence}{words}\n/// {body}\n/// {fence}\n{}",
                selection_open_fn("selection_probe", "    1\n")
            )
        };
        // An edited, added or removed line of the example and a fence that starts to run.
        for (before, after) in [
            (docs("", "one();"), docs("", "two();")),
            (
                docs("no_run", "one();"),
                docs("no_run", "one();\n/// two();"),
            ),
            (docs("", "one();\n/// two();"), docs("", "one();")),
            (docs("ignore", "one();"), docs("", "one();")),
            (String::new(), docs("rust", "one();")),
        ] {
            let selection = selection_fence_cfg_module(&before, &after);
            assert_eq!(
                selection_fence_cfg_symbols(&selection),
                ["selection_probe"],
                "{after}"
            );
        }
        // The comment rule still selects the module beside the issue.
        let selection = selection_fence_cfg_module(&docs("", "one();"), &docs("", "two();"));
        assert_eq!(
            selection_commands_of(&selection.units),
            ["cargo test -p alpha --lib a::"]
        );
        // Examples that do not run, prose, an example turned off or removed and a gated item.
        let off = "#[cfg(target_os = \"none\")]\n";
        for (before, after) in [
            (docs("ignore", "one();"), docs("ignore", "two();")),
            (docs("text", "one();"), docs("text", "two();")),
            (docs("", "one();"), docs("ignore", "one();")),
            (
                docs("", "one();"),
                selection_fence_cfg_probe("/// Prose.\n", "1"),
            ),
            (
                docs("", "one();"),
                docs("", "one();").replace("Prose.", "Other."),
            ),
            (
                format!("{off}{}", docs("", "one();")),
                format!("{off}{}", docs("", "two();")),
            ),
            (
                format!("#[cfg(test)]\nmod inner {{\n{}}}\n", docs("", "one();")),
                format!("#[cfg(test)]\nmod inner {{\n{}}}\n", docs("", "two();")),
            ),
        ] {
            let selection = selection_fence_cfg_module(&before, &after);
            assert_eq!(selection_fence_cfg_symbols(&selection), [""; 0], "{after}");
        }
    }

    #[test]
    fn selection_fence_cfg_only_a_library_runs_doc_examples() {
        let fence = "`".repeat(3);
        let source = |body: &str| {
            format!("/// {fence}\n/// {body}\n/// {fence}\npub f\x6e documented() {{}}\n")
        };
        let (before, after) = (source("one();"), source("two();"));
        for (declared, runs) in [("lib", true), ("bin", false)] {
            let root = if declared == "lib" {
                ("src/lib.rs", "mod a;\n")
            } else {
                ("src/main.rs", "mod a;\nf\x6e main() {}\n")
            };
            let (repo, base, head) = selection_fence_cfg_repo(
                &[(root.0, root.1.as_bytes()), ("src/a.rs", before.as_bytes())],
                &[("src/a.rs", after.as_bytes())],
            );
            let selection = selection_widen_run(repo.path(), RunMode::Task, &base, &head, "");
            let expected: &[&str] = if runs { &["documented"] } else { &[] };
            assert_eq!(
                selection_fence_cfg_symbols(&selection),
                expected,
                "{declared}: {selection:?}"
            );
        }
    }

    /// The scope-gaps of unreadable sources, as paths.
    fn selection_fence_cfg_unreadable(selection: &Selection) -> Vec<&str> {
        selection
            .issues
            .iter()
            .filter(|issue| {
                issue
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.starts_with("unreadable: "))
            })
            .map(|issue| {
                assert_eq!(issue.kind, IssueKind::ScopeGap, "{issue:?}");
                issue.path.as_deref().unwrap_or_default()
            })
            .collect()
    }

    #[test]
    fn selection_fence_cfg_source_that_is_not_utf8_gives_an_unreadable_scope_gap() {
        let valid: &[u8] = b"pub f\x6e a() {}\n";
        let broken: &[u8] = b"// \xff\npub f\x6e a() {}\n";
        let other: &[u8] = b"// \xfe\npub f\x6e a() { }\n";
        let root: &[u8] = b"mod a;\n";
        let modes = [RunMode::Task, RunMode::Affected, RunMode::Failures];
        // Broken at the head, at the base, or added broken under another name.
        let cases: [(SelectionFenceFiles, SelectionFenceFiles, &[&str]); 5] = [
            (
                &[("src/a.rs", valid)],
                &[("src/a.rs", broken)],
                &["src/a.rs"],
            ),
            (
                &[("src/a.rs", broken)],
                &[("src/a.rs", valid)],
                &["src/a.rs"],
            ),
            (
                &[("src/a.rs", valid)],
                &[("src/loose.rs", other)],
                &["src/loose.rs"],
            ),
            // A deleted file and a file that is no Rust source are not read.
            (
                &[("src/a.rs", valid), ("src/gone.rs", broken)],
                &[("src/gone.rs", b""), ("data.bin", broken)],
                &[],
            ),
            (
                &[("src/a.rs", valid)],
                &[("src/a.rs", b"pub f\x6e a() { }\n")],
                &[],
            ),
        ];
        for (before, change, expected) in cases {
            let mut files = vec![("src/lib.rs", root)];
            files.extend_from_slice(before);
            let (repo, base, head) = selection_fence_cfg_repo(&files, change);
            for mode in modes {
                let selection = selection_widen_run(repo.path(), mode, &base, &head, "");
                assert_eq!(
                    selection_fence_cfg_unreadable(&selection),
                    expected,
                    "{mode:?} {change:?}: {selection:?}"
                );
            }
        }
        // A full suite trigger keeps the gap.
        let (repo, base, head) = selection_fence_cfg_repo(
            &[("src/lib.rs", root), ("src/a.rs", broken)],
            &[("src/a.rs", valid), ("Cargo.lock", b"# lock\n")],
        );
        let selection = selection_widen_run(repo.path(), RunMode::Affected, &base, &head, "");
        assert_eq!(
            selection_fence_cfg_unreadable(&selection),
            ["src/a.rs"],
            "{selection:?}"
        );
    }

    #[test]
    fn selection_fence_cfg_document_that_no_check_reads_gets_a_note() {
        let configured = selection_doc_units_project("\"docs/\"");
        let root = concat!(
            "pub const GUIDE: &str = include_str",
            "!(\"../NOTES.md\");\n"
        );
        let (dir, mut graph, base, head) = selection_doc_units_repo(
            &configured,
            &[
                ("docs/guide.md", "new\n"),
                ("NOTES.md", "read by the library\n"),
                ("README.md", "read by nothing\n"),
            ],
        );
        graph
            .inputs
            .entry("NOTES.md".to_owned())
            .or_default()
            .insert(alpha_target());
        std::fs::write(dir.path().join("src/lib.rs"), root).unwrap();
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert!(selection.issues.is_empty(), "{selection:?}");
        assert!(!selection.units.is_empty(), "{selection:?}");
        assert_eq!(
            selection_fence_cfg_notes(&selection, NoteKind::NoTests),
            [
                "ledger: no documentation check reads NOTES.md",
                "ledger: no documentation check and no test reads README.md",
            ],
            "{selection:?}"
        );
        // Where no unit at all stands for the documents, the gap stays and no note joins it.
        let (dir, graph, base, head) =
            selection_doc_units_repo(&configured, &[("README.md", "new\n")]);
        let selection = select_code_changes(
            dir.path(),
            &graph,
            &base,
            &head,
            "",
            &[],
            false,
            false,
            false,
        );
        assert_eq!(selection.issues.len(), 1, "{selection:?}");
        assert_eq!(selection.notes, [], "{selection:?}");
    }

    /// An empty git config file, kept outside every fixture repository.
    fn selection_ledger_config() -> (TempDir, PathBuf) {
        let holder = TempDir::new().unwrap();
        let config = holder.path().join("empty-config");
        std::fs::write(&config, "").unwrap();
        (holder, config)
    }

    /// A fixture git call that reads no git config of the machine.
    fn selection_ledger_git(root: &Path, config: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", config)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn selection_ledger_commit(root: &Path, config: &Path) -> String {
        selection_ledger_git(root, config, &["commit", "-q", "-m", "step"]);
        selection_ledger_git(root, config, &["rev-parse", "HEAD"])
    }

    #[test]
    fn selection_changed_paths_list_every_path_once_with_modes_blobs_and_counts() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        let write = |path: &str, bytes: &[u8]| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, bytes).unwrap();
        };
        git(&["init", "-q"]);
        write("bin.dat", b"a\0b\nc\0\n");
        write("kept.rs", b"kept\n");
        write("mode.sh", b"x\n");
        write("old.rs", b"old\nsame\n");
        write("src/sp ace.rs", b"l1\nl2\n");
        write("src/\u{e9}.rs", b"q\n");
        git(&["add", "-A"]);
        let link = |commit: &str| format!("160000,{commit},vendor");
        std::fs::create_dir(root.join("vendor")).unwrap();
        git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &link(&"1".repeat(40)),
        ]);
        let base = selection_ledger_commit(root, &config);
        write("bin.dat", b"a\0b\nd\0\ne\n");
        std::fs::rename(root.join("old.rs"), root.join("new.rs")).unwrap();
        write("src/sp ace.rs", b"l1\nl3");
        write("src/\u{e9}.rs", b"r\n");
        git(&["add", "-A"]);
        git(&["update-index", "--chmod=+x", "mode.sh"]);
        git(&["update-index", "--cacheinfo", &link(&"2".repeat(40))]);
        let head = selection_ledger_commit(root, &config);
        // Each setting would drop, merge or reformat an entry of a diff without the fixed flags.
        for setting in [
            ["core.quotePath", "true"],
            ["diff.external", "gal-no-such-diff"],
            ["diff.ignoreSubmodules", "all"],
            ["diff.noprefix", "true"],
            ["diff.relative", "true"],
            ["diff.renames", "true"],
        ] {
            git(&["config", "--local", setting[0], setting[1]]);
        }

        let changes = selection_changed_paths(root, &base, &head).unwrap();
        let listed: Vec<(&str, char, &str, &str, usize, usize)> = changes
            .iter()
            .map(|change| {
                (
                    change.path.as_str(),
                    change.status,
                    change.old_mode.as_str(),
                    change.new_mode.as_str(),
                    change.added,
                    change.removed,
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("bin.dat", 'M', "100644", "100644", 2, 1),
                ("mode.sh", 'M', "100644", "100755", 0, 0),
                ("new.rs", 'A', "000000", "100644", 2, 0),
                ("old.rs", 'D', "100644", "000000", 0, 2),
                ("src/sp ace.rs", 'M', "100644", "100644", 1, 1),
                ("src/\u{e9}.rs", 'M', "100644", "100644", 1, 1),
                ("vendor", 'M', "160000", "160000", 1, 1),
            ]
        );
        for change in &changes {
            let blob = |revision: &str, mode: &str| {
                if mode == "000000" {
                    "0".repeat(40)
                } else if mode == "160000" {
                    git(&["ls-tree", "--format=%(objectname)", revision, &change.path])
                } else {
                    git(&["rev-parse", &format!("{revision}:{}", change.path)])
                }
            };
            assert_eq!(change.old_blob, blob(&base, &change.old_mode), "{change:?}");
            assert_eq!(change.new_blob, blob(&head, &change.new_mode), "{change:?}");
        }
        assert_eq!(changes[1].old_blob, changes[1].new_blob);
        assert_eq!(
            selection_changed_paths(&root.join("src"), &base, &head).unwrap(),
            changes
        );
        let paths: Vec<&str> = changes.iter().map(|change| change.path.as_str()).collect();
        assert_eq!(changed_paths(root, &base, &head).unwrap(), paths);
        assert!(selection_changed_paths(root, &head, &head)
            .unwrap()
            .is_empty());
        assert!(selection_changed_paths(root, "--output=x", &head).is_err());
        assert!(selection_changed_paths(root, &base, "no-such-revision").is_err());
    }

    #[test]
    fn selection_patch_diff_reads_sources_with_a_space_a_non_ascii_name_or_a_null_byte() {
        let module = |probe: &str, remark: &str| {
            format!(
                "{}{remark}{}",
                selection_case_fn(probe, "    1\n"),
                selection_case_module(&[("#[test]", &format!("{probe}_case"))])
            )
        };
        let spaced = module("selection_probe_spaced", "");
        let accented = module("selection_probe_accented", "");
        let binary = module("selection_probe_binary", "// \0\n");
        let untouched = module("selection_probe_untouched", "");
        let (dir, graph) = selection_fixture(&[
            (
                "src/lib.rs",
                "#[path = \"sp ace.rs\"]\nmod spaced;\n#[path = \"\u{e9}.rs\"]\nmod accented;\nmod binary;\nmod untouched;\n",
            ),
            ("src/sp ace.rs", &spaced),
            ("src/\u{e9}.rs", &accented),
            ("src/binary.rs", &binary),
            ("src/untouched.rs", &untouched),
        ]);
        let root = dir.path();
        let (_holder, config) = selection_ledger_config();
        let git = |args: &[&str]| selection_ledger_git(root, &config, args);
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let base = selection_ledger_commit(root, &config);
        for (path, text) in [
            ("src/sp ace.rs", &spaced),
            ("src/\u{e9}.rs", &accented),
            ("src/binary.rs", &binary),
        ] {
            std::fs::write(root.join(path), text.replace("    1\n", "    2\n")).unwrap();
        }
        git(&["add", "-A"]);
        let head = selection_ledger_commit(root, &config);
        git(&["config", "--local", "core.quotePath", "true"]);
        git(&["config", "--local", "diff.noprefix", "true"]);

        let selection =
            select_code_changes(root, &graph, &base, &head, "", &[], false, false, false);
        assert!(selection.issues.is_empty(), "{selection:?}");
        let mut selected = filters(&selection.units);
        selected.sort();
        assert_eq!(selected, ["accented::", "binary::", "spaced::"]);
    }

    #[test]
    fn selection_parse_diff_strips_the_path_tab_and_leaves_out_remarks_and_quoted_paths() {
        let diff = concat!(
            "diff --git a/src/sp ace.rs b/src/sp ace.rs\n",
            "--- a/src/sp ace.rs\t\n",
            "+++ b/src/sp ace.rs\t\n",
            "@@ -2 +2 @@\n",
            "-old\n",
            "\\ No newline at end of file\n",
            "+new\n",
            "\\ No newline at end of file\n",
            "diff --git \"a/src/q\\\".rs\" \"b/src/q\\\".rs\"\n",
            "--- \"a/src/q\\\".rs\"\n",
            "+++ \"b/src/q\\\".rs\"\n",
            "@@ -1 +1 @@\n",
            "-quoted old\n",
            "+quoted new\n",
            "diff --git a/src/plain.rs b/src/plain.rs\n",
            "--- a/src/plain.rs\n",
            "+++ b/src/plain.rs\n",
            "@@ -1,0 +2 @@\n",
            "+added\n",
        );
        let changes = parse_diff(diff);
        let paths: Vec<&str> = changes.iter().map(|change| change.path.as_str()).collect();
        assert_eq!(paths, ["src/sp ace.rs", "src/plain.rs"]);
        assert_eq!(changes[0].hunks.len(), 1);
        assert_eq!(changes[0].hunks[0].changed, ["old", "new"]);
        assert_eq!(changes[0].hunks[0].removed, [true, false]);
        assert_eq!(changes[1].hunks.len(), 1);
        assert_eq!(changes[1].hunks[0].changed, ["added"]);
    }

    const SELECTION_BUILDER_PROBE: &str = "GAL_SELECTION_GIT_BUILDER_PROBE";

    /// Runs as a case of the test binary. It checks the git builder only when the test below
    /// starts it with the inherited variables set.
    #[test]
    fn selection_git_builder_probe_when_asked() {
        let Some(root) = std::env::var_os(SELECTION_BUILDER_PROBE) else {
            return;
        };
        let root = PathBuf::from(root);
        let removed: BTreeSet<String> = testrun_git_command(&root)
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().to_ascii_uppercase())
            .collect();
        let mut expected = BTreeSet::from(
            [
                "GIT_CONFIG_COUNT",
                "GIT_CONFIG_KEY_0",
                "GIT_CONFIG_KEY_12",
                "GIT_CONFIG_PARAMETERS",
                "GIT_CONFIG_VALUE_0",
                "GIT_CONFIG_VALUE_12",
                "GIT_DIFF_OPTS",
                "GIT_DIR",
                "GIT_EXTERNAL_DIFF",
                "GIT_INDEX_FILE",
                "GIT_WORK_TREE",
            ]
            .map(str::to_owned),
        );
        if cfg!(windows) {
            expected.insert("GIT_CONFIG_KEY_3".to_owned());
        }
        assert_eq!(removed, expected);
        let run = |args: &[&str]| testrun_git_command(&root).args(args).output().unwrap();
        let kept = run(&["config", "--get", "gal.global"]);
        assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), "kept");
        for key in ["gal.counted", "gal.parameter"] {
            let dropped = run(&["config", "--get", key]);
            assert_eq!(dropped.status.code(), Some(1), "{key}: {dropped:?}");
        }
        let top = run(&["rev-parse", "--show-toplevel"]);
        assert!(top.status.success(), "{top:?}");
    }

    #[test]
    fn selection_git_builder_removes_listed_inherited_variables() {
        let (_holder, config) = selection_ledger_config();
        let repo = TempDir::new().unwrap();
        selection_ledger_git(repo.path(), &config, &["init", "-q"]);
        std::fs::write(&config, "[gal]\n\tglobal = kept\n").unwrap();
        let mut probe = Command::new(std::env::current_exe().unwrap());
        probe.args([
            "commands::test_engine_selection::tests::selection_git_builder_probe_when_asked",
            "--exact",
            "--test-threads=1",
        ]);
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("GIT_CONFIG_") {
                probe.env_remove(name);
            }
        }
        let elsewhere = repo.path().join("no-such-place");
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            probe.env(name, &elsewhere);
        }
        probe.envs([
            ("GIT_DIFF_OPTS", "--unified=9"),
            ("GIT_EXTERNAL_DIFF", "gal-no-such-diff"),
            ("GIT_CONFIG_PARAMETERS", "'gal.parameter=1'"),
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "gal.counted"),
            ("GIT_CONFIG_VALUE_0", "1"),
            ("GIT_CONFIG_KEY_12", "gal.numbered"),
            ("GIT_CONFIG_VALUE_12", "1"),
            // Names that only look like the removed ones stay.
            ("GIT_CONFIG_KEYS", "stays"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "stays"),
        ]);
        if cfg!(windows) {
            probe.env("git_config_key_3", "gal.lowercase");
        }
        let output = probe
            .env("GIT_CONFIG_GLOBAL", &config)
            .env(SELECTION_BUILDER_PROBE, repo.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("1 passed"), "{stdout}");
    }

    const SELECTION_SCRIPT_INPUT: &str = "contracts/schema.txt";

    /// A workspace in which the package `scripted` has a build script, a library, a binary, an
    /// integration test and an example, `consumer` depends on it and `app` does not. Nothing is
    /// ever built here. `extra` is appended to the manifest of `scripted`.
    fn selection_script_workspace(extra: &str) -> TempDir {
        let repo = TempDir::new().unwrap();
        let main = format!("{} main() {{}}\n", "fn");
        let package = |name: &str| {
            format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n")
        };
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nmembers=[\"app\",\"consumer\",\"scripted\"]\nresolver=\"2\"\n"
                    .to_owned(),
            ),
            ("app/Cargo.toml", package("app")),
            ("app/src/lib.rs", String::new()),
            (
                "consumer/Cargo.toml",
                format!(
                    "{}[dependencies]\nscripted={{path=\"../scripted\"}}\n",
                    package("consumer")
                ),
            ),
            ("consumer/src/lib.rs", String::new()),
            (
                "scripted/Cargo.toml",
                format!("{}{extra}", package("scripted")),
            ),
            ("scripted/build.rs", main.clone()),
            ("scripted/src/lib.rs", String::new()),
            ("scripted/src/bin/tool.rs", main.clone()),
            ("scripted/tests/run.rs", String::new()),
            ("scripted/examples/demo.rs", main),
        ];
        for (path, text) in files {
            let full = repo.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        repo
    }

    /// A head build record in which the build script of `scripted` declared `inputs`, each
    /// relative to its package directory.
    fn selection_script_record(root: &Path, inputs: &[&str]) -> serde_json::Value {
        let output: String = inputs
            .iter()
            .map(|input| format!("cargo:rerun-if-changed={input}\n"))
            .collect();
        serde_json::json!({
            "source_dir": root,
            "packages": [{
                "name": "scripted",
                "manifest_dir": root.join("scripted"),
                "build_script_inputs": [output],
            }],
        })
    }

    /// The selection that the first pass leaves for changed paths without a Cargo owner.
    fn selection_script_unowned(paths: &[&str]) -> Selection {
        let mut selection = Selection::default();
        for path in paths {
            selection
                .issues
                .push(issue_from_text(&format!("unclassified-path: {path}")));
            selection
                .ledger
                .selection_ledger_named(&selection_path_key(path));
            selection.changed.push((*path).to_owned());
        }
        selection
            .issues
            .push(gap(SELECTION_EMPTY_AFTER_REMOVALS.to_owned()));
        selection
    }

    fn selection_script_unit(package: &str, selector: &str) -> SelectionUnit {
        let mut unit = SelectionUnit::test(package, selector, None, &[], &[], "first pass");
        unit.id = "unit-001".to_owned();
        unit
    }

    fn selection_script_commands(selection: &Selection) -> Vec<(&str, &str)> {
        selection
            .units
            .iter()
            .map(|unit| (unit.id.as_str(), unit.command.as_str()))
            .collect()
    }

    /// Every tested target of `scripted` and of `consumer`, as the units after `first`.
    const SELECTION_SCRIPT_WIDENED: [&str; 4] = [
        "cargo test -p consumer --lib",
        "cargo test -p scripted --bin tool",
        "cargo test -p scripted --lib",
        "cargo test -p scripted --test run",
    ];

    #[test]
    fn selection_build_script_only_affected_widens_to_the_package_and_its_dependents() {
        let repo = selection_script_workspace("");
        let record = selection_script_record(repo.path(), &["../contracts"]);
        let mut selection = selection_script_unowned(&[SELECTION_SCRIPT_INPUT]);
        selection.units.push(selection_script_unit("app", "--lib"));

        selection_build_inputs_reclassify(
            repo.path(),
            RunMode::Affected,
            Some(&record),
            &mut selection,
        );

        let mut expected = vec![("unit-001", "cargo test -p app --lib")];
        expected.extend(
            ["unit-002", "unit-003", "unit-004", "unit-005"]
                .into_iter()
                .zip(SELECTION_SCRIPT_WIDENED),
        );
        assert_eq!(selection_script_commands(&selection), expected);
        for unit in &selection.units[1..] {
            assert_eq!(
                unit.reason,
                format!("changed input: {SELECTION_SCRIPT_INPUT}")
            );
        }
        assert!(selection.issues.is_empty(), "{:?}", selection.issues);
        assert!(selection.notes.is_empty(), "{:?}", selection.notes);
        assert!(selection.ledger.selection_ledger_open().is_empty());
        let entry = &selection.ledger.0[&selection_path_key(SELECTION_SCRIPT_INPUT)];
        assert!(!entry.issue && !entry.named, "{entry:?}");
        assert_eq!(
            entry.units,
            SELECTION_SCRIPT_WIDENED.map(str::to_owned).into()
        );
        assert_eq!(
            selection.build_input_owners[SELECTION_SCRIPT_INPUT],
            BTreeSet::from(["scripted".to_owned()])
        );
    }

    #[test]
    fn selection_build_script_only_affected_keeps_a_selected_unit_and_merges_paths() {
        let repo = selection_script_workspace("");
        let record = selection_script_record(repo.path(), &["../contracts"]);
        let mut selection =
            selection_script_unowned(&[SELECTION_SCRIPT_INPUT, "contracts/other.txt"]);
        selection
            .units
            .push(selection_script_unit("scripted", "--lib"));

        selection_build_inputs_reclassify(
            repo.path(),
            RunMode::Affected,
            Some(&record),
            &mut selection,
        );

        assert_eq!(
            selection_script_commands(&selection),
            [
                ("unit-001", "cargo test -p scripted --lib"),
                ("unit-002", "cargo test -p consumer --lib"),
                ("unit-003", "cargo test -p scripted --bin tool"),
                ("unit-004", "cargo test -p scripted --test run"),
            ]
        );
        assert_eq!(selection.units[0].reason, "first pass");
        assert_eq!(
            selection.units[1].reason,
            format!("changed input: contracts/other.txt, {SELECTION_SCRIPT_INPUT}")
        );
        assert!(selection.issues.is_empty(), "{:?}", selection.issues);
        assert!(selection.ledger.selection_ledger_open().is_empty());
    }

    #[test]
    fn selection_build_script_only_task_and_failures_note_the_path_and_widen_nothing() {
        let repo = selection_script_workspace("");
        let record = selection_script_record(repo.path(), &["../contracts"]);
        for mode in [RunMode::Task, RunMode::Failures] {
            let mut selection = selection_script_unowned(&[SELECTION_SCRIPT_INPUT]);
            selection.units.push(selection_script_unit("app", "--lib"));

            selection_build_inputs_reclassify(repo.path(), mode, Some(&record), &mut selection);

            assert_eq!(
                selection_script_commands(&selection),
                [("unit-001", "cargo test -p app --lib")]
            );
            assert!(selection.issues.is_empty(), "{:?}", selection.issues);
            let [note] = selection.notes.as_slice() else {
                panic!("one note: {:?}", selection.notes);
            };
            assert_eq!(note.kind, NoteKind::NoTests);
            assert_eq!(note.path, SELECTION_SCRIPT_INPUT);
            assert!(
                note.detail.starts_with("ledger:")
                    && note.detail.contains(SELECTION_SCRIPT_INPUT)
                    && note.detail.contains("scripted"),
                "{}",
                note.detail
            );
            let entry = &selection.ledger.0[&selection_path_key(SELECTION_SCRIPT_INPUT)];
            assert!(
                entry.note && !entry.issue && !entry.named && entry.units.is_empty(),
                "{entry:?}"
            );
        }
    }

    #[test]
    fn selection_build_script_only_unresolved_path_keeps_its_issue() {
        let repo = selection_script_workspace("");
        let record = selection_script_record(repo.path(), &["../contracts"]);
        for mode in [RunMode::Task, RunMode::Affected, RunMode::Failures] {
            let mut selection = selection_script_unowned(&[SELECTION_SCRIPT_INPUT, "stray.txt"]);

            selection_build_inputs_reclassify(repo.path(), mode, Some(&record), &mut selection);

            let issues: Vec<_> = selection
                .issues
                .iter()
                .map(|issue| (issue.kind, issue.path.as_deref()))
                .collect();
            // The empty selection gap stays beside a path that stays unclassified.
            assert_eq!(
                issues,
                [
                    (IssueKind::UnclassifiedPath, Some("stray.txt")),
                    (IssueKind::ScopeGap, None),
                ],
                "{mode:?}"
            );
            let entry = &selection.ledger.0[&selection_path_key("stray.txt")];
            assert!(
                entry.issue && entry.named && entry.units.is_empty() && !entry.note,
                "{mode:?} {entry:?}"
            );
            assert!(
                selection.notes.iter().all(|note| note.path != "stray.txt"),
                "{mode:?}"
            );
            let units = if mode == RunMode::Affected { 4 } else { 0 };
            assert_eq!(selection.units.len(), units, "{mode:?}");
        }
    }

    #[test]
    fn selection_build_script_only_without_declarations_selects_nothing() {
        let repo = selection_script_workspace("");
        for mode in [RunMode::Task, RunMode::Affected, RunMode::Failures] {
            let mut selection = selection_script_unowned(&[SELECTION_SCRIPT_INPUT]);

            selection_build_inputs_reclassify(repo.path(), mode, None, &mut selection);

            assert!(selection.units.is_empty(), "{mode:?}");
            assert!(selection.notes.is_empty(), "{mode:?}");
            assert!(
                selection.issues.iter().any(|issue| {
                    issue.kind == IssueKind::ScopeGap
                        && issue.path.as_deref() == Some(SELECTION_SCRIPT_INPUT)
                }),
                "{mode:?} {:?}",
                selection.issues
            );
            assert!(
                selection.ledger.0[&selection_path_key(SELECTION_SCRIPT_INPUT)].named,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn selection_build_script_only_workspace_without_a_build_script_keeps_the_issue() {
        let repo = selection_script_workspace("");
        std::fs::remove_file(repo.path().join("scripted/build.rs")).unwrap();
        for mode in [RunMode::Task, RunMode::Affected, RunMode::Failures] {
            let mut selection = selection_script_unowned(&[SELECTION_SCRIPT_INPUT]);

            selection_build_inputs_reclassify(repo.path(), mode, None, &mut selection);

            assert!(selection.units.is_empty(), "{mode:?}");
            assert!(selection.notes.is_empty(), "{mode:?}");
            assert_eq!(selection.issues.len(), 2, "{mode:?}");
            assert_eq!(selection.issues[0].kind, IssueKind::UnclassifiedPath);
        }
    }

    #[test]
    fn selection_build_script_only_owner_without_a_tested_target_gets_a_note() {
        let untested = "[lib]\ntest=false\ndoctest=false\n\
                        [[bin]]\nname=\"tool\"\ntest=false\n\
                        [[test]]\nname=\"run\"\ntest=false\n";
        let repo = selection_script_workspace(untested);
        std::fs::write(
            repo.path().join("consumer/Cargo.toml"),
            "[package]\nname=\"consumer\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        )
        .unwrap();
        let record = selection_script_record(repo.path(), &["../contracts"]);
        for earlier in [false, true] {
            let mut selection = selection_script_unowned(&[SELECTION_SCRIPT_INPUT]);
            if earlier {
                selection.units.push(selection_script_unit("app", "--lib"));
            }

            selection_build_inputs_reclassify(
                repo.path(),
                RunMode::Affected,
                Some(&record),
                &mut selection,
            );

            assert_eq!(selection.units.len(), usize::from(earlier));
            let [note] = selection.notes.as_slice() else {
                panic!("one note: {:?}", selection.notes);
            };
            assert!(
                note.detail.starts_with("ledger: cargo tests no target")
                    && note.detail.contains(SELECTION_SCRIPT_INPUT),
                "{}",
                note.detail
            );
            // The first pass reported the empty selection, and nothing here adds a target.
            let [issue] = selection.issues.as_slice() else {
                panic!("the empty selection gap: {:?}", selection.issues);
            };
            assert_eq!(
                issue.detail.as_deref(),
                Some(SELECTION_EMPTY_AFTER_REMOVALS)
            );
            assert!(selection.ledger.selection_ledger_open().is_empty());
        }
    }

    #[test]
    fn selection_build_script_only_document_input_keeps_its_documentation_unit() {
        let repo = selection_script_workspace("");
        let record = selection_script_record(repo.path(), &["../docs"]);
        let document = "docs/guide.md";
        for mode in [RunMode::Task, RunMode::Affected, RunMode::Failures] {
            let mut selection = Selection::default();
            let mut check = selection_script_unit("app", "--lib");
            check.kind = UnitKind::Command;
            check.package = None;
            check.selector.clear();
            check.command = "check documents".to_owned();
            selection.units.push(check);
            selection.changed.push(document.to_owned());
            selection
                .ledger
                .selection_ledger_unit(&selection_path_key(document), "check documents");

            selection_build_inputs_reclassify(repo.path(), mode, Some(&record), &mut selection);

            assert_eq!(
                selection_script_commands(&selection)[0],
                ("unit-001", "check documents"),
                "{mode:?}"
            );
            let widened = if mode == RunMode::Affected { 4 } else { 0 };
            assert_eq!(selection.units.len(), 1 + widened, "{mode:?}");
            let entry = &selection.ledger.0[&selection_path_key(document)];
            assert_eq!(entry.units.len(), 1 + widened, "{mode:?}");
            assert!(selection.issues.is_empty(), "{mode:?}");
            assert!(selection.notes.is_empty(), "{mode:?}");
        }
    }

    #[test]
    fn selection_build_script_only_unreported_build_failures_become_issues() {
        let record = |complete: bool, status: &str| {
            serde_json::json!({
                "complete": complete,
                "detail": "",
                "packages": [
                    {"name": "scripted", "manifest_dir": "scripted", "status": status,
                     "detail": "broken"},
                    {"name": "app", "manifest_dir": "app", "status": "ok", "detail": ""},
                ],
            })
        };
        let report = |record: &serde_json::Value, units: &[SelectionUnit]| -> Vec<_> {
            super::super::test_engine_build::ebuild_unreported_failures(record, units)
                .into_iter()
                .map(|issue| {
                    assert_eq!(issue.kind, IssueKind::BuildFailed);
                    assert_eq!(issue.unit_id, None);
                    (issue.path, issue.detail.unwrap())
                })
                .collect()
        };
        let app = [selection_script_unit("app", "--lib")];
        let scripted = [selection_script_unit("scripted", "--lib")];

        assert!(report(&record(true, "ok"), &[]).is_empty());
        for status in ["failed", "blocked"] {
            assert_eq!(
                report(&record(false, status), &app),
                [(
                    Some("scripted".to_owned()),
                    "package scripted did not build: broken".to_owned()
                )]
            );
            // The unit of the package reports its failure when it runs.
            assert!(report(&record(false, status), &scripted).is_empty());
        }
        // A failed build script leaves every package without a failed status.
        let [(path, detail)]: [(Option<String>, String); 1] =
            report(&record(false, "ok"), &scripted).try_into().unwrap();
        assert_eq!(path, None);
        assert!(detail.starts_with("the head build failed"), "{detail}");
    }
}
