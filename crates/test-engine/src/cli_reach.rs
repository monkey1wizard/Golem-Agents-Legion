//! Which `gal` subcommands can reach a changed `gal-cli` source file.
//!
//! `gal-cli` keeps the handlers of its subcommands in modules under `src/commands/`. The
//! registry `tests/command-families.json` says which module holds the handler of each subcommand
//! and which subcommands each integration test target starts. This module reads the registry and
//! the sources of one tree and computes, for each module, the modules it names. A module names
//! another when a non-test source file of it writes the other as a path segment under a root of
//! the crate: `crate::commands::`, `commands::`, `crate::gal::`, `crate::init_repo`, or a chain of
//! `super::` or `self::` that ends at one of them. The reach of a module is the transitive
//! closure of that relation. Using an item of a module requires writing the module name in such
//! a path, directly or through a module that re-exports it, and that module then names it. The
//! rule over-approximates, so it never misses a reference, and it fails closed: anything it
//! cannot read makes the caller select every target.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::cargo_test_commands::selection_mask;

/// The registry file of the CLI crate, relative to the crate directory.
pub const REGISTRY_PATH: &str = "tests/command-families.json";

/// One integration test target of the registry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetEntry {
    pub subcommands: BTreeSet<String>,
    /// The target hands the executable to something that the wrapper cannot see, so it can start
    /// any subcommand.
    pub unchecked_launch: bool,
}

/// The registry, as far as the selection reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registry {
    /// Subcommand to the module of `src/commands/` that holds its handler.
    pub subcommands: BTreeMap<String, String>,
    /// Flags such as `--version`. They are handled in `main.rs`.
    pub flags: BTreeSet<String>,
    /// Alias to handler module.
    pub aliases: BTreeMap<String, String>,
    /// Subcommand to the subcommands that its code starts through the gal executable.
    pub spawns: BTreeMap<String, BTreeSet<String>>,
    pub targets: BTreeMap<String, TargetEntry>,
    /// Package and paths whose change only affects the version stamp, and what they affect.
    /// The subcommands that read the embedded gal-core, as the registry lists them.
    pub embedded_core: BTreeSet<String>,
    pub stamp_paths: BTreeSet<String>,
    pub stamp_affects: BTreeSet<String>,
}

fn string_set(value: &serde_json::Value, what: &str) -> Result<BTreeSet<String>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{what} is not a list"))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{what} has a non-string entry"))
        })
        .collect()
}

fn string_map(value: &serde_json::Value, what: &str) -> Result<BTreeMap<String, String>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))?
        .iter()
        .map(|(key, item)| {
            item.as_str()
                .map(|text| (key.clone(), text.to_owned()))
                .ok_or_else(|| format!("{what} has a non-string value for {key}"))
        })
        .collect()
}

impl Registry {
    /// Reads the registry text. Any field that is missing or has the wrong shape is an error,
    /// because a half-read registry must not narrow a selection.
    pub fn parse(text: &str) -> Result<Registry, String> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("registry is not JSON: {e}"))?;
        if value["version"] != 1 {
            return Err("registry version is not 1".into());
        }
        let mut registry = Registry {
            subcommands: string_map(&value["subcommands"], "subcommands")?,
            flags: string_set(&value["flags"], "flags")?,
            aliases: string_map(&value["aliases"], "aliases")?,
            ..Registry::default()
        };
        for (key, item) in value["spawns"]
            .as_object()
            .ok_or("spawns is not an object")?
        {
            registry
                .spawns
                .insert(key.clone(), string_set(item, "spawns entry")?);
        }
        for (key, item) in value["targets"]
            .as_object()
            .ok_or("targets is not an object")?
        {
            registry.targets.insert(
                key.clone(),
                TargetEntry {
                    subcommands: string_set(&item["subcommands"], "target subcommands")?,
                    unchecked_launch: item["unchecked_launch"]
                        .as_bool()
                        .ok_or("target unchecked_launch is not a boolean")?,
                },
            );
        }
        registry.embedded_core = string_set(&value["embedded_core_subcommands"], "embedded set")?;
        let stamp = &value["stamp_only_build_inputs"];
        registry.stamp_paths = string_set(&stamp["paths"], "stamp paths")?;
        registry.stamp_affects = string_set(&stamp["affects"], "stamp affects")?;
        Ok(registry)
    }
}

/// The module graph of the CLI crate in one tree.
#[derive(Clone, Debug, Default)]
pub struct CliReach {
    pub registry: Registry,
    /// The crate directory, relative to the tree root, such as `crates/cli`.
    pub crate_dir: String,
    /// Every node. A node is a module under `src/commands/`, a module under `src/gal/` written
    /// `gal::<name>`, `init_repo`, or another top-level module of the crate written
    /// `crate::<name>`.
    pub nodes: BTreeSet<String>,
    /// The nodes that each node names directly.
    pub edges: BTreeMap<String, BTreeSet<String>>,
    /// Nodes with a glob import of a module root. They name every node of that root.
    pub globs: BTreeMap<String, BTreeSet<String>>,
    /// Nodes that the rule cannot bound, with the reason.
    pub shared: BTreeMap<String, String>,
    /// The non-test source files of each node, relative to the tree root.
    pub files: BTreeMap<String, Vec<String>>,
    /// The test-only source files of the crate, relative to the tree root.
    pub test_files: BTreeSet<String>,
    /// The engine crate, when its directory was given.
    pub engine: Option<EngineReach>,
    /// The engine nodes that each node names, with `lib` for an item of the crate root.
    pub engine_named: BTreeMap<String, BTreeSet<String>>,
    /// The first segment of every path that a node writes, which names a crate or a module.
    pub node_idents: BTreeMap<String, BTreeSet<String>>,
    /// The workspace crate items that each node names: the crate identifier and the segment that
    /// follows it. A group `K::{a, b}` gives one pair per element, and `K::*` gives `*`.
    pub node_crate_uses: BTreeMap<String, BTreeSet<(String, String)>>,
    /// The workspace crates other than the CLI crate, by identifier.
    pub crate_modules: BTreeMap<String, CrateModules>,
}

/// The top-level modules of one workspace crate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrateModules {
    /// The top-level modules of the crate, from its `src/` directory.
    pub modules: BTreeSet<String>,
    /// `lib.rs` re-exports an item, so a root item may come from any module.
    pub reexports: bool,
}

/// Where a changed path sits in the CLI crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliPath {
    /// A source file of a node.
    Node(String),
    /// A file of the crate that the module graph cannot bound, with the reason.
    Unbounded(String),
    /// Not a file of the CLI crate that the graph reads. Test targets that own the file decide.
    Outside,
}

/// The first segment of every path in masked source: an identifier that is not the continuation
/// of a longer path and is followed by `::`, or that follows `use` or `extern crate`.
pub fn path_start_idents(masked: &str) -> BTreeSet<String> {
    let tokens = tokenize(masked);
    let mut out = BTreeSet::new();
    for (index, token) in tokens.iter().enumerate() {
        let Token::Ident(name) = token else { continue };
        let before = index.checked_sub(1).map(|i| &tokens[i]);
        let continues = match before {
            Some(Token::PathSep) => {
                // A leading `::` starts a path. A `::` after an identifier continues one.
                index >= 2 && matches!(tokens[index - 2], Token::Ident(_))
            }
            _ => false,
        };
        let after_use = matches!(before, Some(Token::Ident(word)) if word == "use")
            || (index >= 2
                && matches!((&tokens[index - 2], before), (Token::Ident(a), Some(Token::Ident(b))) if a == "extern" && b == "crate"));
        if !continues && (tokens.get(index + 1) == Some(&Token::PathSep) || after_use) {
            out.insert(name.clone());
        }
    }
    out
}

/// The workspace crate items that masked source names, as pairs of the crate identifier and the
/// segment that follows it. Only paths that start at one of `crates` count.
pub fn crate_uses(masked: &str, crates: &BTreeSet<String>) -> BTreeSet<(String, String)> {
    let tokens = tokenize(masked);
    let mut out = BTreeSet::new();
    for (index, token) in tokens.iter().enumerate() {
        let Token::Ident(name) = token else { continue };
        if !crates.contains(name) {
            continue;
        }
        let continues = index >= 2
            && tokens[index - 1] == Token::PathSep
            && matches!(tokens[index - 2], Token::Ident(_));
        if continues || tokens.get(index + 1) != Some(&Token::PathSep) {
            continue;
        }
        match tokens.get(index + 2) {
            Some(Token::Ident(next)) => {
                out.insert((name.clone(), next.clone()));
            }
            Some(Token::Star) => {
                out.insert((name.clone(), "*".to_owned()));
            }
            Some(Token::Open) => {
                let mut depth = 0usize;
                let mut at_start = true;
                for token in &tokens[index + 2..] {
                    match token {
                        Token::Open => {
                            depth += 1;
                            at_start = true;
                        }
                        Token::Close => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        Token::Comma => at_start = depth == 1,
                        Token::Ident(element) if at_start && depth == 1 => {
                            out.insert((name.clone(), element.clone()));
                            at_start = false;
                        }
                        Token::Star if at_start && depth == 1 => {
                            out.insert((name.clone(), "*".to_owned()));
                            at_start = false;
                        }
                        _ => at_start = false,
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The module graph of the engine crate. A node is a top-level module or `lib`.
#[derive(Clone, Debug, Default)]
pub struct EngineReach {
    pub nodes: BTreeSet<String>,
    pub edges: BTreeMap<String, BTreeSet<String>>,
    /// Nodes with `use crate::*`.
    pub globs: BTreeSet<String>,
}

impl EngineReach {
    /// The nodes that reach `target`, itself included.
    pub fn reaching(&self, target: &str) -> BTreeSet<String> {
        self.nodes
            .iter()
            .filter(|node| {
                let mut seen = BTreeSet::from([node.to_string()]);
                let mut pending = vec![node.to_string()];
                while let Some(next) = pending.pop() {
                    if next == target {
                        return true;
                    }
                    let named: Vec<String> = if self.globs.contains(&next) {
                        self.nodes.iter().cloned().collect()
                    } else {
                        self.edges
                            .get(&next)
                            .into_iter()
                            .flatten()
                            .cloned()
                            .collect()
                    };
                    for name in named {
                        if seen.insert(name.clone()) {
                            pending.push(name);
                        }
                    }
                }
                false
            })
            .cloned()
            .collect()
    }
}

fn is_test_file(relative: &str) -> bool {
    let file = relative.rsplit('/').next().unwrap_or(relative);
    file == "tests.rs"
        || file == "test.rs"
        || file.ends_with("_tests.rs")
        || file.ends_with("_test.rs")
        || relative.split('/').any(|part| part == "tests")
}

/// The `.rs` files under `directory`, as paths relative to `root` with `/` separators.
fn rust_files(root: &Path, directory: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let entries = std::fs::read_dir(directory)
        .map_err(|e| format!("cannot read {}: {e}", directory.display()))?;
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            rust_files(root, &path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            let relative = path
                .strip_prefix(root)
                .map_err(|_| format!("{} is outside the tree", path.display()))?;
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

/// Removes every brace-matched `#[cfg(test)] mod <name> { ... }` block from masked source.
/// The text after a block is kept.
fn without_inline_test_modules(masked: &str) -> String {
    let mut out = String::new();
    let mut rest = masked;
    loop {
        let Some(start) = find_cfg_test_module(rest) else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..start.0]);
        let bytes = rest.as_bytes();
        let mut depth = 0usize;
        let mut end = rest.len();
        for (offset, byte) in bytes.iter().enumerate().skip(start.1) {
            match byte {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = offset + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &rest[end..];
    }
}

/// The byte offset where `#[cfg(test)]` starts and the offset of the opening brace of the inline
/// module that follows it. A declaration `mod tests;` has no block and is skipped.
fn find_cfg_test_module(text: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(found) = text[from..].find("#[cfg(test)]") {
        let start = from + found;
        let after = start + "#[cfg(test)]".len();
        let tail = text[after..].trim_start();
        let tail_offset = text.len() - tail.len();
        if let Some(rest) = tail.strip_prefix("mod ") {
            let name_end = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_' || c.is_whitespace()))
                .unwrap_or(rest.len());
            if rest[name_end..].starts_with('{') {
                return Some((start, tail_offset + 4 + name_end));
            }
        }
        from = after;
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    PathSep,
    Open,
    Close,
    Semi,
    Comma,
    Star,
    Other,
}

fn tokenize(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c.is_alphabetic() || c == '_' {
            let start = index;
            while index < chars.len() && (chars[index].is_alphanumeric() || chars[index] == '_') {
                index += 1;
            }
            tokens.push(Token::Ident(chars[start..index].iter().collect()));
            continue;
        }
        match c {
            ':' if chars.get(index + 1) == Some(&':') => {
                tokens.push(Token::PathSep);
                index += 2;
                continue;
            }
            '{' => tokens.push(Token::Open),
            '}' => tokens.push(Token::Close),
            ';' => tokens.push(Token::Semi),
            ',' => tokens.push(Token::Comma),
            '*' => tokens.push(Token::Star),
            c if c.is_whitespace() => {}
            _ => tokens.push(Token::Other),
        }
        index += 1;
    }
    tokens
}

/// The module path of a source file from the crate root, such as `["commands", "run_state"]`.
fn module_path(relative_to_src: &str) -> Vec<String> {
    let mut parts: Vec<String> = relative_to_src.split('/').map(str::to_owned).collect();
    if let Some(last) = parts.last_mut() {
        *last = last.trim_end_matches(".rs").to_owned();
    }
    if parts.last().is_some_and(|last| last == "mod") {
        parts.pop();
    }
    parts
}

/// What a scan of one file found.
#[derive(Default)]
struct Found {
    named: BTreeSet<String>,
    globs: BTreeSet<String>,
    macros: bool,
    /// The `gal_engine` items that the file names, as the first segment after the crate.
    engine: BTreeSet<String>,
    /// The file imports `gal_engine::*`.
    engine_glob: bool,
}

/// Whose paths a scan reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A file of the CLI crate.
    Cli,
    /// A file of the engine crate, whose nodes are its top-level modules and `lib`.
    Engine,
}

struct Scanner<'a> {
    tokens: &'a [Token],
    index: usize,
    nodes: &'a BTreeSet<String>,
    mode: Mode,
    found: Found,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.index)
    }

    fn ident_at(&self, index: usize) -> Option<&str> {
        match self.tokens.get(index) {
            Some(Token::Ident(name)) => Some(name),
            _ => None,
        }
    }

    /// Records the edge that the path `at` makes, when it ends at a node.
    fn record(&mut self, at: &[String]) {
        if self.mode == Mode::Engine {
            // A path `crate::name` names the module, or the crate root `lib` for any other item.
            if let [name] = at {
                let node = if self.nodes.contains(name) {
                    name.as_str()
                } else {
                    "lib"
                };
                if self.nodes.contains(node) {
                    self.found.named.insert(node.to_owned());
                }
            }
            return;
        }
        if let [root, name] = at {
            if root == "gal_engine" {
                self.found.engine.insert(name.clone());
            }
        }
        let node = match at {
            [root, name] if root == "commands" => name.clone(),
            [root, name] if root == "gal" => format!("gal::{name}"),
            [root] if root == "init_repo" => root.clone(),
            [root] if self.nodes.contains(&format!("crate::{root}")) => format!("crate::{root}"),
            _ => return,
        };
        if self.nodes.contains(&node) {
            self.found.named.insert(node);
        }
    }

    fn record_glob(&mut self, at: &[String]) {
        if self.mode == Mode::Engine {
            if at.is_empty() {
                self.found.globs.insert("crate".into());
            }
            return;
        }
        if at == ["gal_engine"] {
            self.found.engine_glob = true;
        }
        if at == ["commands"] {
            self.found.globs.insert("commands".into());
        } else if at == ["gal"] {
            self.found.globs.insert("gal".into());
        } else if let [root] = at {
            if self.nodes.contains(&format!("crate::{root}")) {
                self.found.globs.insert(format!("crate::{root}"));
            }
        }
    }

    /// Applies one path segment to `at`. `first` is true for the first segment of a path.
    fn step(
        &mut self,
        at: &mut Option<Vec<String>>,
        module: &[String],
        segment: &str,
        first: bool,
    ) {
        if first {
            *at = match segment {
                "crate" => Some(Vec::new()),
                "self" => Some(module.to_vec()),
                "super" => Some(module[..module.len().saturating_sub(1)].to_vec()),
                "commands" | "gal" | "init_repo" | "gal_engine" if self.mode == Mode::Cli => {
                    Some(vec![segment.to_owned()])
                }
                _ if self.mode == Mode::Cli
                    && self.nodes.contains(&format!("crate::{segment}")) =>
                {
                    Some(vec![segment.to_owned()])
                }
                _ => None,
            };
        } else if let Some(path) = at.as_mut() {
            match segment {
                "self" => {}
                "super" => {
                    path.pop();
                }
                _ => path.push(segment.to_owned()),
            }
        }
        if let Some(path) = at.clone() {
            self.record(&path);
        }
    }

    /// Reads a use tree whose prefix is `at`, from the current token.
    fn use_tree(&mut self, at: Option<Vec<String>>, module: &[String], first: bool) {
        let mut at = at;
        let mut first = first;
        if self.peek() == Some(&Token::PathSep) {
            self.index += 1;
        }
        loop {
            match self.peek().cloned() {
                Some(Token::Open) => {
                    self.index += 1;
                    loop {
                        self.use_tree(at.clone(), module, first);
                        match self.peek() {
                            Some(Token::Comma) => self.index += 1,
                            Some(Token::Close) => {
                                self.index += 1;
                                break;
                            }
                            _ => return,
                        }
                    }
                    return;
                }
                Some(Token::Star) => {
                    self.index += 1;
                    if let Some(path) = at.clone() {
                        self.record_glob(&path);
                    }
                    return;
                }
                Some(Token::Ident(name)) => {
                    self.index += 1;
                    if name == "as" {
                        self.index += 1;
                        return;
                    }
                    self.step(&mut at, module, &name, first);
                    first = false;
                    if self.peek() == Some(&Token::PathSep) {
                        self.index += 1;
                        continue;
                    }
                    if self.ident_at(self.index) == Some("as") {
                        self.index += 2;
                    }
                    return;
                }
                _ => return,
            }
        }
    }

    /// Reads an expression or type path that starts at the current identifier.
    fn plain_path(&mut self, module: &[String]) {
        let mut at: Option<Vec<String>> = None;
        let mut first = true;
        while let Some(name) = self.ident_at(self.index).map(str::to_owned) {
            self.index += 1;
            self.step(&mut at, module, &name, first);
            first = false;
            if self.peek() == Some(&Token::PathSep)
                && matches!(self.tokens.get(self.index + 1), Some(Token::Ident(_)))
            {
                self.index += 1;
            } else {
                break;
            }
        }
    }
}

/// Scans masked source of the module `module`. Inline modules change what `super` means.
fn scan(masked: &str, module: &[String], nodes: &BTreeSet<String>, mode: Mode) -> Found {
    let tokens = tokenize(masked);
    let mut scanner = Scanner {
        tokens: &tokens,
        index: 0,
        nodes,
        mode,
        found: Found::default(),
    };
    // Inline modules that enclose the current token, with the brace depth that closes them.
    let mut inline: Vec<(String, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut previous_path_sep = false;
    while scanner.index < tokens.len() {
        let token = tokens[scanner.index].clone();
        let current: Vec<String> = module
            .iter()
            .cloned()
            .chain(inline.iter().map(|(name, _)| name.clone()))
            .collect();
        match token {
            Token::Open => {
                depth += 1;
                scanner.index += 1;
            }
            Token::Close => {
                depth = depth.saturating_sub(1);
                if inline.last().is_some_and(|(_, at)| *at == depth) {
                    inline.pop();
                }
                scanner.index += 1;
            }
            Token::PathSep => {
                previous_path_sep = true;
                scanner.index += 1;
                continue;
            }
            Token::Ident(ref name) if !previous_path_sep => match name.as_str() {
                "use" => {
                    scanner.index += 1;
                    scanner.use_tree(None, &current, true);
                }
                "mod" => {
                    let named = scanner.ident_at(scanner.index + 1).map(str::to_owned);
                    if let (Some(named), Some(Token::Open)) = (named, tokens.get(scanner.index + 2))
                    {
                        inline.push((named, depth));
                        depth += 1;
                        scanner.index += 3;
                    } else {
                        scanner.index += 1;
                    }
                }
                "macro_rules" => {
                    scanner.found.macros = true;
                    scanner.index += 1;
                }
                "crate" | "super" | "self" | "commands" | "gal" | "init_repo" | "gal_engine" => {
                    scanner.plain_path(&current);
                }
                top if mode == Mode::Cli && nodes.contains(&format!("crate::{top}")) => {
                    scanner.plain_path(&current);
                }
                _ => scanner.index += 1,
            },
            _ => scanner.index += 1,
        }
        previous_path_sep = false;
    }
    scanner.found
}

/// Reads the module graph of the engine crate.
fn read_engine(root: &Path, engine_dir: &str) -> Result<EngineReach, String> {
    let src = root.join(engine_dir).join("src");
    let mut all = Vec::new();
    rust_files(root, &src, &mut all)?;
    let prefix = format!("{engine_dir}/src/");
    let mut engine = EngineReach::default();
    let mut sources: Vec<(String, String)> = Vec::new();
    for relative in &all {
        let inside = relative.strip_prefix(&prefix).unwrap_or(relative);
        let node = match inside.split('/').next() {
            Some("lib.rs") => "lib".to_owned(),
            Some(first) => first.trim_end_matches(".rs").to_owned(),
            None => continue,
        };
        engine.nodes.insert(node.clone());
        if !is_test_file(inside) {
            sources.push((relative.clone(), node));
        }
    }
    for (relative, node) in sources {
        let text = std::fs::read_to_string(root.join(&relative))
            .map_err(|e| format!("cannot read {relative}: {e}"))?;
        let masked = without_inline_test_modules(&selection_mask(&text, false));
        let inside = relative.strip_prefix(&prefix).unwrap_or(&relative);
        let module = if inside == "lib.rs" {
            Vec::new()
        } else {
            module_path(inside)
        };
        let found = scan(&masked, &module, &engine.nodes, Mode::Engine);
        engine
            .edges
            .entry(node.clone())
            .or_default()
            .extend(found.named.into_iter().filter(|n| *n != node));
        if found.globs.contains("crate") {
            engine.globs.insert(node);
        }
    }
    Ok(engine)
}

/// The top-level modules of every other workspace crate that sits beside the CLI crate.
fn read_crate_modules(
    root: &Path,
    crate_dir: &str,
) -> Result<BTreeMap<String, CrateModules>, String> {
    let mut out = BTreeMap::new();
    let Some(parent) = Path::new(crate_dir).parent() else {
        return Ok(out);
    };
    let entries = std::fs::read_dir(root.join(parent))
        .map_err(|e| format!("cannot read {}: {e}", parent.display()))?;
    let own = Path::new(crate_dir).file_name();
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if Some(entry.file_name().as_os_str()) == own || !path.join("src").is_dir() {
            continue;
        }
        let ident = entry.file_name().to_string_lossy().replace('-', "_");
        let mut modules = BTreeSet::new();
        let src = std::fs::read_dir(path.join("src"))
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        for item in src.filter_map(|e| e.ok()) {
            let name = item.file_name().to_string_lossy().into_owned();
            let module = name.trim_end_matches(".rs");
            if !matches!(module, "lib" | "main" | "mod") && !name.starts_with('.') {
                modules.insert(module.to_owned());
            }
        }
        let lib = std::fs::read_to_string(path.join("src/lib.rs")).unwrap_or_default();
        let masked = selection_mask(&lib, false);
        let reexports = tokenize(&masked)
            .windows(2)
            .any(|w| matches!((&w[0], &w[1]), (Token::Ident(a), Token::Ident(b)) if a == "pub" && b == "use"))
            || masked.contains("pub(crate) use");
        out.insert(ident, CrateModules { modules, reexports });
    }
    Ok(out)
}

impl CliReach {
    /// Reads the registry and the sources of the CLI crate under `root`. `crate_dir` is the crate
    /// directory relative to `root`. Any failure is an error and means: select every target.
    pub fn read(
        root: &Path,
        crate_dir: &str,
        engine_dir: Option<&str>,
    ) -> Result<CliReach, String> {
        let registry_text = std::fs::read_to_string(root.join(crate_dir).join(REGISTRY_PATH))
            .map_err(|e| format!("registry cannot be read: {e}"))?;
        let registry = Registry::parse(&registry_text)?;
        let src = root.join(crate_dir).join("src");
        let mut reach = CliReach {
            registry,
            crate_dir: crate_dir.to_owned(),
            ..CliReach::default()
        };
        let mut all = Vec::new();
        rust_files(root, &src, &mut all)?;
        let prefix = format!("{crate_dir}/src/");
        let mut file_nodes: Vec<(String, String)> = Vec::new();
        for relative in &all {
            let inside = relative.strip_prefix(&prefix).unwrap_or(relative);
            let node = match inside.split('/').collect::<Vec<_>>().as_slice() {
                ["commands", "mod.rs"] | ["main.rs"] => continue,
                ["commands", first, ..] => first.trim_end_matches(".rs").to_owned(),
                ["gal", "mod.rs"] => continue,
                ["gal", first, ..] => format!("gal::{}", first.trim_end_matches(".rs")),
                ["init_repo.rs"] => "init_repo".to_owned(),
                // Any other module that `main.rs` declares. A single file or a directory.
                [first, ..] if *first != "main.rs" => {
                    format!("crate::{}", first.trim_end_matches(".rs"))
                }
                _ => continue,
            };
            reach.nodes.insert(node.clone());
            if is_test_file(inside) {
                reach.test_files.insert(relative.clone());
            } else {
                file_nodes.push((relative.clone(), node));
            }
        }
        reach.check_commands_mod(root)?;
        reach.crate_modules = read_crate_modules(root, crate_dir)?;
        let crate_names: BTreeSet<String> = reach.crate_modules.keys().cloned().collect();
        for (relative, node) in file_nodes {
            let text = std::fs::read_to_string(root.join(&relative))
                .map_err(|e| format!("cannot read {relative}: {e}"))?;
            let masked = without_inline_test_modules(&selection_mask(&text, false));
            let inside = relative.strip_prefix(&prefix).unwrap_or(&relative);
            reach
                .node_idents
                .entry(node.clone())
                .or_default()
                .extend(path_start_idents(&masked));
            let uses = crate_uses(&masked, &crate_names);
            if !uses.is_empty() {
                reach
                    .node_crate_uses
                    .entry(node.clone())
                    .or_default()
                    .extend(uses);
            }
            let found = scan(&masked, &module_path(inside), &reach.nodes, Mode::Cli);
            if found.engine_glob {
                reach
                    .engine_named
                    .entry(node.clone())
                    .or_default()
                    .insert("*".into());
            }
            if !found.engine.is_empty() {
                reach
                    .engine_named
                    .entry(node.clone())
                    .or_default()
                    .extend(found.engine.iter().cloned());
            }
            reach.files.entry(node.clone()).or_default().push(relative);
            if found.macros {
                reach
                    .shared
                    .insert(node.clone(), "a macro is defined in this module".into());
            }
            let named: BTreeSet<String> = found.named.into_iter().filter(|n| *n != node).collect();
            reach.edges.entry(node.clone()).or_default().extend(named);
            if !found.globs.is_empty() {
                reach.globs.entry(node).or_default().extend(found.globs);
            }
        }
        reach.validate()?;
        if let Some(engine_dir) = engine_dir {
            reach.engine = Some(read_engine(root, engine_dir)?);
        }
        Ok(reach)
    }

    /// `commands/mod.rs` must declare modules only. A re-export of an item would let a module be
    /// used without its name written at the use site.
    fn check_commands_mod(&self, root: &Path) -> Result<(), String> {
        let path = root.join(&self.crate_dir).join("src/commands/mod.rs");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let masked = selection_mask(&text, false);
        if tokenize(&masked)
            .windows(2)
            .any(|w| matches!((&w[0], &w[1]), (Token::Ident(a), Token::Ident(b)) if a == "pub" && b == "use"))
            || masked.contains("pub(crate) use")
            || masked.contains("pub(super) use")
        {
            return Err("commands/mod.rs re-exports items".into());
        }
        Ok(())
    }

    /// The registry must be consistent with the sources.
    fn validate(&self) -> Result<(), String> {
        let handlers = self
            .registry
            .subcommands
            .values()
            .chain(self.registry.aliases.values());
        for module in handlers {
            if !self.nodes.contains(module) {
                return Err(format!(
                    "registry names a handler module {module} that does not exist"
                ));
            }
        }
        for (name, entry) in &self.registry.targets {
            for subcommand in &entry.subcommands {
                if !self.registry.subcommands.contains_key(subcommand)
                    && !self.registry.aliases.contains_key(subcommand)
                    && !self.registry.flags.contains(subcommand)
                {
                    return Err(format!(
                        "target {name} registers {subcommand}, which is not a subcommand"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The nodes that `node` names directly, with the roots it imports by glob expanded.
    pub fn names(&self, node: &str) -> BTreeSet<String> {
        let mut out = self.edges.get(node).cloned().unwrap_or_default();
        for root in self.globs.get(node).into_iter().flatten() {
            let wanted = |n: &String| match root.as_str() {
                "gal" => n.starts_with("gal::"),
                "commands" => {
                    !n.starts_with("gal::") && !n.starts_with("crate::") && n != "init_repo"
                }
                top => n == top,
            };
            out.extend(self.nodes.iter().filter(|n| wanted(n)).cloned());
        }
        out.remove(node);
        out
    }

    /// The nodes that `node` reaches, itself included.
    pub fn reach(&self, node: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::from([node.to_owned()]);
        let mut pending = vec![node.to_owned()];
        while let Some(next) = pending.pop() {
            for named in self.names(&next) {
                if seen.insert(named.clone()) {
                    pending.push(named);
                }
            }
        }
        seen
    }

    /// The engine modules that read the embedded gal-core: those that reach `embedded`.
    pub fn embedded_readers(&self) -> Option<BTreeSet<String>> {
        self.engine
            .as_ref()
            .map(|engine| engine.reaching("embedded"))
    }

    /// The nodes that name an embedded reader of the engine anywhere in a non-test file.
    pub fn embedded_callers(&self) -> Option<BTreeSet<String>> {
        let readers = self.embedded_readers()?;
        let engine = self.engine.as_ref()?;
        Some(
            self.engine_named
                .iter()
                .filter(|(_, named)| {
                    named.iter().any(|item| {
                        if item == "*" {
                            return !readers.is_empty();
                        }
                        let node = if engine.nodes.contains(item) {
                            item.as_str()
                        } else {
                            "lib"
                        };
                        readers.contains(node)
                    })
                })
                .map(|(node, _)| node.clone())
                .collect(),
        )
    }

    /// The subcommands whose handler reaches a node that calls an embedded reader, derived from
    /// the sources of both crates. An alias is not listed. It reads the embedded gal-core when
    /// its handler module does, which `is_embedded` asks for any name.
    pub fn embedded_subcommands(&self) -> Option<BTreeSet<String>> {
        let callers = self.embedded_callers()?;
        Some(
            self.registry
                .subcommands
                .iter()
                .filter(|(_, module)| self.reach(module).iter().any(|n| callers.contains(n)))
                .map(|(name, _)| name.clone())
                .collect(),
        )
    }

    /// True when the subcommand, flag or alias reaches a node that calls an embedded reader.
    /// None when the engine crate was not read or the name has no handler.
    pub fn is_embedded(&self, name: &str) -> Option<bool> {
        let callers = self.embedded_callers()?;
        let module = self.handler(name)?;
        Some(self.reach(module).iter().any(|n| callers.contains(n)))
    }

    /// The nodes that name the workspace crate `krate` in a non-test file.
    pub fn crate_users(&self, krate: &str) -> BTreeSet<String> {
        self.node_crate_uses
            .iter()
            .filter(|(_, uses)| uses.iter().any(|(name, _)| name == krate))
            .map(|(node, _)| node.clone())
            .collect()
    }

    /// True when the subcommand, flag or alias has a handler module that itself calls an embedded
    /// reader. None when the engine crate was not read or the name has no handler.
    pub fn is_embedded_direct(&self, name: &str) -> Option<bool> {
        let callers = self.embedded_callers()?;
        let module = self.handler(name)?;
        Some(callers.contains(module))
    }

    /// The handler module of a subcommand, flag or alias.
    pub fn handler(&self, subcommand: &str) -> Option<&str> {
        self.registry
            .subcommands
            .get(subcommand)
            .or_else(|| self.registry.aliases.get(subcommand))
            .map(String::as_str)
    }

    /// The node of a changed path, or None when the path is not a source file of a node.
    pub fn node_of(&self, path: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(_, files)| files.iter().any(|file| file == path))
            .map(|(node, _)| node.as_str())
    }

    /// Where `path` sits in the CLI crate. A test file of a node belongs to the node, because a
    /// file name does not tell whether the module is compiled only for tests.
    pub fn locate(&self, path: &str) -> CliPath {
        let Some(rest) = path
            .strip_prefix(self.crate_dir.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            return CliPath::Outside;
        };
        if matches!(rest, "Cargo.toml" | "build.rs") {
            return CliPath::Unbounded(format!("{path} changes how the crate is built"));
        }
        let Some(inside) = rest.strip_prefix("src/") else {
            return CliPath::Outside;
        };
        let parts: Vec<&str> = inside.split('/').collect();
        let node = match parts.as_slice() {
            ["main.rs"] | ["commands", "mod.rs"] | ["gal", "mod.rs"] => {
                return CliPath::Unbounded(format!("{path} routes every subcommand"))
            }
            ["commands", first, ..] => first.trim_end_matches(".rs").to_owned(),
            ["gal", first, ..] => format!("gal::{}", first.trim_end_matches(".rs")),
            ["init_repo.rs"] => "init_repo".to_owned(),
            [first, ..] => format!("crate::{}", first.trim_end_matches(".rs")),
            [] => return CliPath::Unbounded(format!("{path} is outside the module graph")),
        };
        if self.nodes.contains(&node) {
            CliPath::Node(node)
        } else {
            CliPath::Unbounded(format!("{path} belongs to no module the graph read"))
        }
    }
}

#[cfg(test)]
mod tests;
