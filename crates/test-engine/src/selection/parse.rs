use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Context {
    Plain,
    TraitMethod,
    Macro,
}

#[derive(Debug, Clone)]
pub(super) struct FnDef {
    pub(super) name: String,
    /// The first line of the attributes in front of the function, else `line`.
    pub(super) head: usize,
    pub(super) line: usize,
    pub(super) end: usize,
    pub(super) is_test: bool,
    pub(super) marks: TestMarks,
    inline: Vec<String>,
    pub(super) context: Context,
    /// The byte offset of the `fn` keyword in the masked lines joined by line breaks.
    pub(super) at: usize,
    /// The header of the `impl` or `trait` block that directly holds the function.
    pub(super) block: Option<String>,
    /// True only when the text shows that no code outside the module of the function and its child
    /// modules can name it.
    pub(super) private: bool,
}

#[derive(Debug, Default)]
pub(super) struct ParsedFile {
    pub(super) defs: Vec<FnDef>,
    pub(super) masked: Vec<String>,
    pub(super) has_tests: bool,
    pub(super) macros: Vec<MacroRange>,
    pub(super) comments: BTreeSet<usize>,
}

#[derive(Debug, Clone)]
pub(super) enum FrameKind {
    Block,
    Fn(usize),
    TraitLike,
    Macro,
    Module(String),
}

pub(super) fn parse_source(text: &str) -> ParsedFile {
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
pub(super) fn selection_exposes_fn(prefix: &str) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    regex_once(&CELL, r"\b(?:pub|no_mangle|export_name)\b").is_match(prefix)
}

/// Clears the private mark of every function inside a macro, and of every function whose innermost
/// block is not a module, a function body, a foreign block or an inherent `impl`. A member of a
/// trait or of a trait impl carries no modifier and is still callable through the trait. It also
/// records the `impl` or `trait` block that directly holds a function.
pub(super) fn selection_close_block_marks(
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
pub(super) fn selection_trait_block(def: &FnDef) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let through_trait = regex_once(&CELL, r"\b(?:trait|for)\b");
    def.block
        .as_deref()
        .is_some_and(|header| through_trait.is_match(header))
}

/// True when `defs` still holds the function in the same inline module and block.
pub(super) fn selection_def_remains(defs: &[FnDef], gone: &FnDef) -> bool {
    defs.iter()
        .any(|def| def.name == gone.name && def.inline == gone.inline && def.block == gone.block)
}

/// Records for each function name whether every touched definition of that name is private.
pub(super) fn selection_note_privacy<'a>(
    seen: &mut BTreeMap<String, bool>,
    defs: impl IntoIterator<Item = &'a FnDef>,
) {
    for def in defs {
        *seen.entry(def.name.clone()).or_insert(true) &= def.private;
    }
}

/// Records for each function name whether every touched definition of that name is an inherent
/// `impl` method (not a free function, trait item, or trait impl item).
pub(super) fn selection_note_inherent<'a>(
    seen: &mut BTreeMap<String, bool>,
    defs: impl IntoIterator<Item = &'a FnDef>,
) {
    for def in defs {
        let inherent = def.block.is_some() && !selection_trait_block(def);
        *seen.entry(def.name.clone()).or_insert(true) &= inherent;
    }
}

/// Every function that encloses `line`, its attribute lines included.
pub(super) fn selection_enclosing(defs: &[FnDef], line: usize) -> Vec<&FnDef> {
    defs.iter()
        .filter(|def| def.head <= line && line <= def.end)
        .collect()
}

pub(super) fn full_test_name(module_path: &str, def: &FnDef) -> String {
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
pub(super) fn module_map(
    root: &Path,
    root_relative: &str,
    owns_directory: bool,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    walk_modules(root, root_relative, owns_directory, "", &mut map);
    map
}

pub(super) fn walk_modules(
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

pub(super) fn normalize_relative(path: &Path) -> String {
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

#[derive(Debug, Clone)]
pub struct Hunk {
    pub old_start: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub changed: Vec<String>,
    /// Parallel to `changed`: true for a line the diff deletes.
    pub removed: Vec<bool>,
}

#[derive(Debug, Clone)]
pub struct FileChange {
    pub path: String,
    pub hunks: Vec<Hunk>,
    /// Inclusive 1-based line ranges of `#[cfg(test)]` modules in the pre-image. Empty until a
    /// caller fills it from the base revision.
    pub preimage_test_ranges: Vec<(usize, usize)>,
    /// Macro ranges of the pre-image, filled the same way.
    pub preimage_macros: Vec<MacroRange>,
    /// Functions of the pre-image, filled the same way.
    pub(super) preimage_defs: Vec<FnDef>,
    /// Masked lines of the pre-image, filled the same way.
    pub(super) preimage_masked: Vec<String>,
    /// The base revision and the text of the pre-image, filled the same way. `None` for a file
    /// that the base does not hold.
    pub(super) preimage_source: Option<(String, String)>,
}

/// Parses `git diff -U0` text. Deleted files carry no post-image and are skipped. A path that
/// git quotes is not parsed. A line that starts with a backslash is a remark of git and counts as
/// no line of the file.
pub fn parse_diff(text: &str) -> Vec<FileChange> {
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
