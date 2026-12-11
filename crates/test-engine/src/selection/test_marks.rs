use super::*;

pub(super) fn regex_once(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static selection regex"))
}

pub(super) fn fn_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(&CELL, r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")
}

/// True when a component of `path` marks test code: a `tests` directory, a file named
/// `tests.rs`, or a file name that ends in `_test.rs` or `_tests.rs`.
pub(super) fn selection_test_path(path: &str) -> bool {
    let (directories, name) = path.rsplit_once('/').unwrap_or(("", path));
    directories.split('/').any(|part| part == "tests")
        || name == "tests.rs"
        || name.ends_with("_test.rs")
        || name.ends_with("_tests.rs")
}

/// True when a deleted function name sits in a test file or inside a quoted string, so it names no
/// production function that lost callers.
pub(super) fn deleted_name_is_test_only(
    path: &str,
    line: &str,
    found: Option<regex::Match<'_>>,
) -> bool {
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

pub(super) fn cfg_test_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(&CELL, r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]")
}

pub(super) fn decorated_module_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(
        &CELL,
        r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+[A-Za-z_][A-Za-z0-9_]*\s*\{",
    )
}

/// Returns the line index of the inline module that the `#[cfg(test)]` at `attribute_line`
/// decorates. Only other attributes and blank lines may sit between them, so any other item
/// (including a `mod name;` declaration) yields `None`.
pub(super) fn cfg_test_decorated_module_line(
    lines: &[&str],
    attribute_line: usize,
) -> Option<usize> {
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
pub(super) fn test_module_ranges(text: &str) -> Vec<(usize, usize)> {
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
pub(super) fn attach_preimage_test_ranges(root: &Path, base: &str, changes: &mut [FileChange]) {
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
pub(super) struct TestMarks {
    /// An attribute whose last path segment is `test`, so libtest lists the function by name.
    pub(super) listed: bool,
    /// The plain `#[test]` attribute, the only form the module selection trusts.
    pub(super) plain: bool,
    /// Another test attribute, such as one with a longer path, a `test_` prefix or `rstest`.
    pub(super) other: bool,
}

/// The text before column `column` of line `index` back to the previous item boundary, which holds
/// every attribute of the item that starts there, on the same line or on earlier lines.
pub(super) fn selection_item_prefix(masked: &[String], index: usize, column: usize) -> String {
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

pub(super) fn selection_test_marks(prefix: &str) -> TestMarks {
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
pub(super) fn selection_list_parts(list: &str) -> Vec<&str> {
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
pub(super) fn selection_cfg_attr_has_test(list: &str) -> bool {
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
pub(super) fn selection_attribute_open(before: &str) -> Option<usize> {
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
pub(super) fn selection_item_start(text: &str, at: usize) -> usize {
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
pub(super) fn selection_body_close(text: &str, from: usize) -> Option<usize> {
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
pub(super) fn selection_macro_opens_item(text: &str, at: usize) -> bool {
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
pub(super) fn selection_comment_lines(text: &str) -> BTreeSet<usize> {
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
pub struct MacroRange {
    pub(super) name: String,
    /// Inclusive 1-based lines.
    pub(super) start: usize,
    pub(super) end: usize,
    /// False for a `macro_rules!` definition.
    pub(super) invocation: bool,
}

pub(super) fn selection_macro_ranges(masked: &[String], defs: &[FnDef]) -> Vec<MacroRange> {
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
pub(super) fn selection_impl_header(masked: &[String], index: usize) -> String {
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

/// The lines of `text` as the name occurrence scan reads them: masked, except that inside an
/// attribute the literals stay. Byte offsets match the masked lines joined by line breaks.
pub(super) fn selection_occurrence_text(text: &str) -> String {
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
