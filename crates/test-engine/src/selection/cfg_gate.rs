use super::*;

/// What the cfg attributes around one place mean for this host. With both sets empty the code is
/// enabled, as far as this module decides it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SelectionCfgState {
    /// Attributes that are proven to leave the code out on this platform.
    pub(super) disabled: BTreeSet<String>,
    /// Attributes that cannot be proven on this platform.
    pub(super) unknown: BTreeSet<String>,
    /// A gate that only a test build passes, so rustdoc collects no example below it.
    pub(super) test_only: bool,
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
pub(super) struct SelectionCfgGate {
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
pub(super) struct SelectionCfgFile {
    /// The text without comments.
    pub(super) kept: String,
    /// The text without comments and literal contents, with the byte offsets of `kept`.
    pub(super) masked: String,
    /// The byte offset of the start of each line.
    pub(super) lines: Vec<usize>,
    gates: Vec<SelectionCfgGate>,
}

/// The byte offset of the bracket that closes the one at `open` in masked `text`.
pub(super) fn selection_bracket_close(text: &str, open: usize) -> Option<usize> {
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
pub(super) fn selection_cfg_names_test(expression: &str) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let atom = regex_once(&CELL, r"\btest\b");
    let masked = mask_source(expression);
    let found = atom
        .find_iter(&masked)
        .any(|found| !masked[found.end()..].trim_start().starts_with('='));
    found
}

/// True when only a test build passes the expression: `test` itself, or an `all` that holds it.
pub(super) fn selection_cfg_needs_test(expression: &str) -> bool {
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
pub(super) fn selection_cfg_verdict(predicates: &[String], expression: &str) -> SelectionCfgState {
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
            .then(|| crate::precheck::cfg_expression_holds_on_host(text))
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
pub(super) fn selection_cfg_content(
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
pub(super) fn selection_construct_end(text: &str, from: usize) -> usize {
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
pub(super) fn selection_construct_key(construct: &str) -> String {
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

pub(super) fn selection_cfg_file(text: &str) -> SelectionCfgFile {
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
pub(super) fn selection_cfg_walk(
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
pub(super) struct SelectionCfgTrees<'a> {
    pub(super) root: &'a Path,
    pub(super) graph: &'a CargoImpactGraph,
    pub(super) walked:
        BTreeMap<(Option<String>, CargoTestTarget), BTreeMap<String, SelectionCfgState>>,
}

impl SelectionCfgTrees<'_> {
    /// The tree of `target` in the checkout, or at `revision`.
    pub(super) fn selection_cfg_tree(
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
pub(super) type SelectionCfgSpans = Vec<(usize, usize)>;

pub(super) fn selection_cfg_spans(hunks: &[Hunk]) -> (SelectionCfgSpans, SelectionCfgSpans) {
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
pub(super) fn selection_cfg_kept_line(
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
pub(super) struct SelectionCfgChange {
    pub(super) head: SelectionCfgFile,
    pub(super) base: Option<SelectionCfgFile>,
    /// The gates on the way to the file, without the disabled ones that the change brought.
    file: SelectionCfgState,
}

impl SelectionCfgChange {
    pub(super) fn selection_cfg_change(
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
    pub(super) fn selection_cfg_line(&self, removed: bool, number: usize) -> SelectionCfgState {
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
