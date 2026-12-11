use super::*;

pub(super) struct Source {
    pub(super) parsed: ParsedFile,
    /// The masked lines joined by line breaks.
    code: String,
    /// The text that the name occurrence scan reads, with the byte offsets of `code`.
    scan: String,
}

pub(super) fn load_sources(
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

pub(super) fn location(file: &str, def: &FnDef) -> String {
    format!("{file}:{}", def.line)
}

/// The 1-based lines of `source` that use the name which `word` matches in a way that the call
/// scan does not count. Left out are a lifetime or a label, the name that a declaration gives,
/// the whole definitions that `own` selects, and each use in a body which the call scan counts, as
/// `counted` tells for a line and for whether the use has the shape of a call. When
/// `inherent_only` is true, code occurrences without `::` before the name or `.` before it with
/// `(` or `::<` after it are skipped because they cannot refer to an inherent `impl` method.
/// `left_out` tells for the text in front of a use that ends in `::` whether its qualifier
/// cannot name the type of the changed method, and the use is then skipped.
pub(super) fn selection_name_uses(
    source: &Source,
    word: &Regex,
    own: impl Fn(&FnDef) -> bool,
    counted: impl Fn(usize, bool) -> bool,
    inherent_only: bool,
    left_out: impl Fn(&str) -> bool,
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
            let before_trimmed = before.trim_end();
            let after_trimmed = masked.get(found.end()..).map(str::trim_start).unwrap_or("");
            if inherent_only
                && in_code
                && !before_trimmed.ends_with("::")
                && !(before_trimmed.ends_with('.')
                    && (after_trimmed.starts_with('(') || after_trimmed.starts_with("::<")))
            {
                return None;
            }
            // A qualifier that cannot name the type of the changed method leaves the use out.
            if in_code && before_trimmed.ends_with("::") && left_out(before) {
                return None;
            }
            let call = before_trimmed.ends_with("::")
                || after_trimmed.starts_with('(')
                || (inherent_only
                    && before_trimmed.ends_with('.')
                    && after_trimmed.starts_with("::<"));
            (!(in_code && counted(line, call))).then_some(line)
        })
        .collect()
}

/// The place of the first `include` macro whose path is no literal, as `file:line`. The path can
/// sit on a later line than the macro, so each source is matched as one text.
pub(super) fn selection_dynamic_include(sources: &BTreeMap<String, Source>) -> Option<String> {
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
pub(super) fn selection_private_family(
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
pub(super) fn selection_included_files<'a>(
    file: &'a str,
    text: &'a str,
) -> impl Iterator<Item = String> + 'a {
    selection_include_sites(file, text).map(|(_, included)| included)
}

/// Each literal include of `text`, the content of `file`, with its byte offset.
pub(super) fn selection_include_sites<'a>(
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
pub(super) fn selection_path_attributes_precede_modules(masked: &str) -> bool {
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
pub(super) fn selection_private_name_escapes(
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
pub(super) type SelectionModuleKey = (CargoTestTarget, String);

/// What one pass found for a changed function that it treated as private.
#[derive(Default)]
pub(super) struct SelectionPrivateReach {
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

/// True when `target` is a library target whose symbols other packages can import.
pub(super) fn selection_is_library_target(target: &CargoTestTarget) -> bool {
    matches!(
        target.kind.as_str(),
        "lib" | "rlib" | "proc-macro" | "cdylib" | "dylib" | "staticlib"
    )
}

/// The loaded source files reachable from `owners` of `change_path`, or `None` when a dynamic
/// include or an `include!` from outside that set requires scanning all loaded sources.
pub(super) fn selection_change_scope(
    root: &Path,
    graph: &CargoImpactGraph,
    change_path: &str,
    owners: &[CargoTestTarget],
    sources: &BTreeMap<String, Source>,
    source_targets: &BTreeMap<String, Vec<CargoTestTarget>>,
    dynamic_include: Option<&String>,
) -> Option<BTreeSet<String>> {
    if dynamic_include.is_some() {
        return None;
    }
    let mut lib_packages = BTreeSet::new();
    for owner in owners {
        if selection_is_library_target(owner) {
            lib_packages.insert(owner.package.as_str());
            if let Some(dependents) = graph.reverse.get(&owner.package) {
                lib_packages.extend(dependents.iter().map(String::as_str));
            }
        }
    }
    let scope: BTreeSet<String> = source_targets
        .iter()
        .filter(|(_, targets)| {
            targets.iter().any(|target| {
                owners.contains(target) || lib_packages.contains(target.package.as_str())
            })
        })
        .map(|(file, _)| file.clone())
        .collect();
    for path in sources.keys() {
        if scope.contains(path) {
            continue;
        }
        let text = std::fs::read_to_string(root.join(path)).ok()?;
        if selection_included_files(path, &text).any(|included| included == change_path) {
            return None;
        }
    }
    Some(scope)
}

/// What changed functions and module-level lines need from one unit.
#[derive(Default)]
pub(super) struct SelectionDemand {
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
pub fn select_from_changes(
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
pub(super) type SelectionPass = (
    Vec<SelectionUnit>,
    Vec<Issue>,
    SelectionLedger,
    Vec<Note>,
    Vec<(String, String)>,
);

/// One selection over `changes`. A function in `widened` is not treated as private. The last value
/// lists each function that was treated as private and that the finished selection does not cover.
pub(super) fn selection_scan_pass(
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
            if selection_is_library_target(owner) {
                if let Some(dependents) = graph.reverse.get(&owner.package) {
                    packages.extend(dependents.iter().cloned());
                }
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
    let aliases = selection_alias_names(&sources);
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
        let mut inherent_only = BTreeMap::new();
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
                    for capture in fn_regex().captures_iter(code) {
                        inherent_only.insert(capture[1].to_owned(), false);
                    }
                }
                selection_note_privacy(&mut privacy, enclosing.iter().copied());
                selection_note_inherent(&mut inherent_only, enclosing.iter().copied());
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
                    selection_note_inherent(&mut inherent_only, enclosing.iter().copied());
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
            if select_candidates && widened.contains(&key) {
                if let Some(family) = family.as_ref().filter(|family| {
                    privacy.get(name) == Some(&true)
                        && !(in_root && selection_private_name_escapes(name, family, &sources))
                }) {
                    private_callers.insert(name, family);
                    ledger.selection_ledger_missing(&selection_function_key(&change.path, name));
                    resolved.push(name.clone());
                    continue;
                }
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
        let change_scope = selection_change_scope(
            root,
            graph,
            &change.path,
            owners,
            &sources,
            &source_targets,
            dynamic_include.as_ref(),
        );
        for name in &resolved {
            let family = private_callers.get(name);
            let mut reach = reaches.get_mut(&(change.path.clone(), name.clone()));
            let shared = definitions.get(name).is_some_and(|found| found.len() > 1);
            let inherent = inherent_only.get(name) == Some(&true);
            // A private function that shares its name also counts a mention without a call, such
            // as a function passed as a value, because no scope gap covers it.
            let pattern = if family.is_some() && shared {
                r"\b{name}\b"
            } else if inherent {
                r"\.\s*{name}\s*(?:\(|::<)|::{name}\b"
            } else {
                r"\b{name}\s*\(|::{name}\b"
            };
            let call =
                Regex::new(&pattern.replace("{name}", &regex::escape(name))).expect("caller regex");
            let signature =
                Regex::new(&format!(r"\bfn\s+{}\b", regex::escape(name))).expect("signature regex");
            // Only a method of an inherent `impl` block can be told apart by its qualifier.
            let narrowing = inherent
                .then(|| selection_inherent_types(source, name))
                .flatten()
                .map(|types| SelectionQualifiers::new(types, &aliases));
            for (file, caller) in &sources {
                if change_scope
                    .as_ref()
                    .is_some_and(|scope| !scope.contains(file))
                    || family.is_some_and(|family| !family.contains(file))
                {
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
                    let text = signature.replace_all(&body, "");
                    let reaches_name = call.find_iter(&text).any(|found| {
                        narrowing.as_ref().is_none_or(|narrowing| {
                            // A `::name` match ends the text in front with the qualifier.
                            let upto = found.start()
                                + if found.as_str().starts_with("::") {
                                    2
                                } else {
                                    0
                                };
                            !narrowing.excludes(text.get(..upto).unwrap_or(""), file)
                        })
                    });
                    if !reaches_name {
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
                if change_scope
                    .as_ref()
                    .is_some_and(|scope| !scope.contains(file))
                    || family.is_some_and(|family| !family.contains(file))
                {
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
                let left_out = |before: &str| {
                    narrowing
                        .as_ref()
                        .is_some_and(|narrowing| narrowing.excludes(before, file))
                };
                for line in selection_name_uses(user, &word, own, counted, inherent, left_out) {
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
            if let Some(note) = narrowing
                .as_ref()
                .and_then(|narrowing| narrowing.note(&change.path, name))
            {
                if !notes.contains(&note) {
                    notes.push(note);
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
pub(super) fn selection_explain_demand(
    demand: &mut SelectionDemand,
    explained: &BTreeMap<SelectionItemKey, String>,
) {
    let texts = demand.items.iter().filter_map(|item| explained.get(item));
    demand.reasons.extend(texts.cloned());
}

/// The gap for a selected test that only carries attributes the scan does not recognize.
pub(super) fn selection_unrecognized_gap(
    target: &CargoTestTarget,
    file: &str,
    def: &FnDef,
) -> Issue {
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

/// The type that the header of an inherent `impl` block names, such as `Foo` for
/// `impl<T> Foo<T> where T: Copy`. It is `None` for a header that the scan cannot read with
/// certainty, so that no occurrence is left out because of it.
pub(super) fn selection_impl_type(header: &str) -> Option<String> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let keyword = regex_once(&CELL, r"(?:^|\s)impl\b");
    let after = &header[keyword.find(header)?.end()..];
    let mut rest = after.trim_start();
    if rest.starts_with('<') {
        let mut depth = 0usize;
        let mut end = None;
        for (at, character) in rest.char_indices() {
            match character {
                '<' => depth += 1,
                '>' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        end = Some(at + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let generics = rest.get(..end?)?;
        // A bound with `->` or `=` makes the end of the generics uncertain.
        if generics.contains("->") || generics.contains('=') {
            return None;
        }
        rest = rest.get(end?..)?.trim_start();
    }
    let mut name: String;
    loop {
        let length = rest
            .char_indices()
            .find(|(_, character)| !is_identifier_char(*character))
            .map_or(rest.len(), |(at, _)| at);
        if length == 0 {
            return None;
        }
        name = rest[..length].to_owned();
        rest = rest[length..].trim_start();
        match rest.strip_prefix("::") {
            Some(next) => rest = next.trim_start(),
            None => break,
        }
    }
    let ends = rest.is_empty()
        || rest.starts_with('<')
        || rest.starts_with('{')
        || rest
            .strip_prefix("where")
            .is_some_and(|tail| !tail.starts_with(is_identifier_char));
    ends.then_some(name)
}

/// The types that hold every definition of `name` in `source`, when each is a method of an
/// inherent `impl` block whose type the scan can read. `None` when any definition is something
/// else, because then no qualifier tells the callers apart.
pub(super) fn selection_inherent_types(source: &Source, name: &str) -> Option<BTreeSet<String>> {
    let mut types = BTreeSet::new();
    for def in source.parsed.defs.iter().filter(|def| def.name == name) {
        let block = def
            .block
            .as_deref()
            .filter(|_| !selection_trait_block(def))?;
        types.insert(selection_impl_type(block)?);
    }
    (!types.is_empty()).then_some(types)
}

/// Every name that a `type` alias or an `as` rename gives, in the loaded sources.
pub(super) fn selection_alias_names(sources: &BTreeMap<String, Source>) -> BTreeSet<String> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let alias = regex_once(&CELL, r"\b(?:type|as)\s+([A-Za-z_]\w*)");
    sources
        .values()
        .flat_map(|source| {
            alias
                .captures_iter(&source.code)
                .map(|found| found[1].to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The qualifiers that cannot name the type of a changed inherent method. A name written
/// `Bar::name(` cannot call `Foo::name` when `Bar` is no type of the changed definitions, is not
/// `Self`, and no `as` rename and no `type` alias gives the name `Bar` anywhere. A receiver call
/// such as `x.name()` is never left out, because the scan cannot know the type of `x`.
pub(super) struct SelectionQualifiers<'a> {
    types: BTreeSet<String>,
    aliases: &'a BTreeSet<String>,
    /// The qualifiers that were left out, with the files that wrote them.
    left_out: std::cell::RefCell<BTreeMap<String, BTreeSet<String>>>,
}

impl<'a> SelectionQualifiers<'a> {
    pub(super) fn new(types: BTreeSet<String>, aliases: &'a BTreeSet<String>) -> Self {
        Self {
            types,
            aliases,
            left_out: std::cell::RefCell::default(),
        }
    }

    /// True when `before`, the text in front of an occurrence of the name, ends in `Bar::` with a
    /// `Bar` that cannot name one of the types. It records the qualifier for the note.
    pub(super) fn excludes(&self, before: &str, file: &str) -> bool {
        let Some(path) = before.trim_end().strip_suffix("::") else {
            return false;
        };
        let path = path.trim_end();
        let Some(start) = path
            .char_indices()
            .rev()
            .take_while(|(_, character)| is_identifier_char(*character))
            .last()
            .map(|(at, _)| at)
        else {
            return false;
        };
        let qualifier = &path[start..];
        if qualifier == "Self" || self.types.contains(qualifier) || self.aliases.contains(qualifier)
        {
            return false;
        }
        self.left_out
            .borrow_mut()
            .entry(qualifier.to_owned())
            .or_default()
            .insert(file.to_owned());
        true
    }

    /// The note that says which occurrences of `name` were left out, if any.
    pub(super) fn note(&self, path: &str, name: &str) -> Option<Note> {
        let left_out = self.left_out.borrow();
        if left_out.is_empty() {
            return None;
        }
        let qualifiers: Vec<String> = left_out
            .keys()
            .map(|qualifier| format!("{qualifier}::{name}"))
            .collect();
        let files: BTreeSet<&String> = left_out.values().flatten().collect();
        let types: Vec<&str> = self.types.iter().map(String::as_str).collect();
        Some(Note {
            kind: NoteKind::Narrowed,
            path: path.to_owned(),
            detail: format!(
                "narrowed: {} in {} cannot call the changed {}::{name}, because the qualifier is \
                 no {} or Self, and no `as` rename and no `type` alias gives its name",
                qualifiers.join(", "),
                files
                    .iter()
                    .map(|file| file.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                types.join(" or "),
                types.join(" or "),
            ),
        })
    }
}
