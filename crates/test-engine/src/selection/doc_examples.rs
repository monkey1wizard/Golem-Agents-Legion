use super::*;

/// A part of a doc comment: one comment, or the string of one `doc` attribute.
pub(super) struct SelectionDocPart {
    start: usize,
    end: usize,
    /// True for the docs of the enclosing item.
    inner: bool,
    /// Each Markdown line with the first and last file line that it comes from.
    lines: Vec<(usize, usize, String)>,
}

/// The lines of a plain string literal as Markdown reads them, each with its file lines.
pub(super) fn selection_doc_literal(
    literal: &str,
    raw: bool,
    first: usize,
) -> Vec<(usize, usize, String)> {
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
pub(super) fn selection_doc_parts(text: &str, cfg: &SelectionCfgFile) -> Vec<SelectionDocPart> {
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
pub(super) fn selection_doc_runnable_lines(lines: &[(usize, usize, String)]) -> BTreeSet<usize> {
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
pub(super) fn selection_doc_info_runs(info: &str) -> bool {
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
pub(super) fn selection_doc_item(
    cfg: &SelectionCfgFile,
    path: &str,
    part: &SelectionDocPart,
) -> String {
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
pub(super) fn selection_doc_examples(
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
pub(super) fn selection_doc_fence_issues(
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

/// Adds one scope-gap for each changed Rust source that the diff keeps or adds and that is not
/// UTF-8 at the head or at the base. A deleted file is not read.
pub(super) fn selection_unreadable_extend(
    selection: &mut Selection,
    root: &Path,
    base: &str,
    head: &str,
) {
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
