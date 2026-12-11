//! Guards for `command-families.json`, the registry of the gal subcommands each integration
//! test target starts.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[path = "common/mod.rs"]
mod common;

const REGISTRY: &str = include_str!("command-families.json");

fn registry() -> serde_json::Value {
    serde_json::from_str(REGISTRY).expect("command-families.json is valid JSON")
}

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn target_files() -> BTreeSet<String> {
    std::fs::read_dir(tests_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn registry_lists_exactly_the_integration_test_targets() {
    let registry = registry();
    let registered: BTreeSet<String> = registry["targets"]
        .as_object()
        .expect("targets is an object")
        .keys()
        .cloned()
        .collect();
    let files = target_files();
    let missing: Vec<_> = files.difference(&registered).collect();
    let stale: Vec<_> = registered.difference(&files).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "targets without a registry entry: {missing:?}; entries without a target file: {stale:?}"
    );
}

#[test]
fn registry_target_subcommands_are_known_names() {
    let registry = registry();
    let mut known: BTreeSet<String> = BTreeSet::new();
    for section in ["subcommands", "aliases"] {
        known.extend(registry[section].as_object().unwrap().keys().cloned());
    }
    known.extend(
        registry["flags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|flag| flag.as_str().unwrap().to_owned()),
    );
    for (target, entry) in registry["targets"].as_object().unwrap() {
        for name in entry["subcommands"].as_array().unwrap() {
            let name = name.as_str().unwrap();
            assert!(
                known.contains(name),
                "target `{target}` lists `{name}`, which is neither a subcommand, an alias nor a flag"
            );
        }
    }
    for name in registry["embedded_core_subcommands"].as_array().unwrap() {
        let name = name.as_str().unwrap();
        assert!(
            known.contains(name),
            "embedded_core_subcommands lists unknown `{name}`"
        );
    }
}

#[test]
fn only_registered_exceptions_name_the_cargo_built_binary() {
    let registry = registry();
    let marker = "cargo_built_gal_exe()";
    // A checked target may name the cargo-built path only as the first argument of
    // `gal_command_at!`, because that macro runs the registry check on the subcommand.
    let checked_use =
        regex::Regex::new(r"gal_command_at!\(\s*(?:common::)?cargo_built_gal_exe\(\)").unwrap();
    let mut offenders = Vec::new();
    for target in target_files() {
        if target == "command_registry_guard" {
            continue;
        }
        let unchecked = registry["targets"][&target]["unchecked_launch"]
            .as_bool()
            .unwrap_or(false);
        let text = std::fs::read_to_string(tests_dir().join(format!("{target}.rs"))).unwrap();
        if !unchecked && text.matches(marker).count() != checked_use.find_iter(&text).count() {
            offenders.push(target);
        }
    }
    assert!(
        offenders.is_empty(),
        "these targets name {marker} outside the first argument of gal_command_at! without \
         `unchecked_launch: true`; start gal through common::gal_command! instead: {offenders:?}"
    );
}

#[test]
fn only_registered_exceptions_start_the_cargo_built_path() {
    let registry = registry();
    // `cargo_built_gal_path()` is the same path as `cargo_built_gal_exe()`, so a launch on it
    // would skip the registry check without naming the guarded accessor.
    let launch =
        regex::Regex::new(r"Command::new\(\s*&?\s*(?:common::)?cargo_built_gal_path\(\)").unwrap();
    let mut offenders = Vec::new();
    for target in target_files() {
        if target == "command_registry_guard" {
            continue;
        }
        let unchecked = registry["targets"][&target]["unchecked_launch"]
            .as_bool()
            .unwrap_or(false);
        let text = std::fs::read_to_string(tests_dir().join(format!("{target}.rs"))).unwrap();
        if !unchecked && launch.is_match(&text) {
            offenders.push(target);
        }
    }
    assert!(
        offenders.is_empty(),
        "these targets pass cargo_built_gal_path() to Command::new without `unchecked_launch: true`; \
         start gal through common::gal_command_at! instead: {offenders:?}"
    );
}

#[test]
fn gal_command_starts_a_registered_flag() {
    let output = common::gal_command!("--version").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("gal "));
}

#[test]
fn gal_command_at_starts_a_registered_flag_on_the_given_path() {
    let output = common::gal_command_at!(common::cargo_built_gal_exe(), "--version")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("gal "));
}

#[test]
#[should_panic(expected = "command_registry_guard` starts gal subcommand `pipeline-clean`")]
fn gal_command_at_refuses_an_unregistered_subcommand() {
    let _ = common::gal_command_at!(common::cargo_built_gal_exe(), "pipeline-clean");
}

/// Module reach over `crates/cli/src`, the rooted-path rule of the registry design. A node is a
/// top-level module of `commands/`, a module of `gal/`, or `init_repo`. Node G names node F
/// when a non-test file of G has F as a path segment directly after `crate::commands::`,
/// `commands::`, a chain of `super::` or `self::`, `crate::gal::`, `gal::` or `crate::init_repo`,
/// at any depth of a `use` tree. A glob that brings the root module names into scope names
/// every node.
mod reach {
    use regex::Regex;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    struct FileInfo {
        root: &'static str,
        depth: usize,
    }

    fn is_test_file(path: &Path) -> bool {
        let name = path.file_name().unwrap().to_string_lossy();
        name == "tests.rs"
            || name == "test.rs"
            || name.ends_with("_tests.rs")
            || name.ends_with("_test.rs")
            || path.components().any(|part| part.as_os_str() == "tests")
    }

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|extension| extension == "rs")
                && !is_test_file(&path)
            {
                out.push(path);
            }
        }
    }

    /// Removes each `#[cfg(test)] mod tests { ... }` block, matched by braces, from masked text.
    /// Code after the block stays. An unbalanced block runs to the end of the file.
    fn without_test_modules(masked: &str) -> String {
        let open = Regex::new(r"#\[cfg\(test\)\]\s*mod tests\s*\{").unwrap();
        let mut text = masked.to_owned();
        while let Some(found) = open.find(&text) {
            let mut depth = 1;
            let mut end = text.len();
            for (offset, c) in text[found.end()..].char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    end = found.end() + offset + 1;
                    break;
                }
            }
            text.replace_range(found.start()..end, " ");
        }
        text
    }

    /// Removes comments, strings, character literals and the test modules.
    fn mask(text: &str) -> String {
        without_test_modules(&mask_literals(text))
    }

    fn mask_literals(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let (mut out, mut i) = (String::new(), 0);
        let at = |index: usize| chars.get(index).copied().unwrap_or('\0');
        while i < chars.len() {
            let (c, next) = (chars[i], at(i + 1));
            let previous = if i > 0 { chars[i - 1] } else { ' ' };
            if c == '/' && next == '/' {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                out.push(' ');
            } else if c == '/' && next == '*' {
                let mut depth = 1;
                i += 2;
                while i < chars.len() && depth > 0 {
                    if chars[i] == '/' && at(i + 1) == '*' {
                        depth += 1;
                        i += 2;
                    } else if chars[i] == '*' && at(i + 1) == '/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                out.push(' ');
            } else if (c == 'r' || (c == 'b' && next == 'r'))
                && !(previous.is_alphanumeric() || previous == '_')
                && raw_string_hashes(&chars, i).is_some()
            {
                let (hashes, open) = raw_string_hashes(&chars, i).unwrap();
                let close: Vec<char> = std::iter::once('"')
                    .chain(std::iter::repeat_n('#', hashes))
                    .collect();
                i = open;
                while i < chars.len() && chars[i..].iter().take(close.len()).ne(close.iter()) {
                    i += 1;
                }
                i = (i + close.len()).min(chars.len());
                out.push(' ');
            } else if c == '"' {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
                out.push(' ');
            } else if c == '\'' && char_literal_len(&chars, i).is_some() {
                i += char_literal_len(&chars, i).unwrap();
                out.push(' ');
            } else {
                out.push(c);
                i += 1;
            }
        }
        out
    }

    /// For `r"`, `r#"` or `br"` at `start`, returns the hash count and the index after the quote.
    fn raw_string_hashes(chars: &[char], start: usize) -> Option<(usize, usize)> {
        let mut i = start + usize::from(chars[start] == 'b') + 1;
        let hashes = chars[i..].iter().take_while(|c| **c == '#').count();
        i += hashes;
        (chars.get(i) == Some(&'"')).then_some((hashes, i + 1))
    }

    fn char_literal_len(chars: &[char], start: usize) -> Option<usize> {
        let tail: String = chars[start..].iter().take(14).collect();
        let literal =
            Regex::new(r"^'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])'").unwrap();
        literal
            .find(&tail)
            .map(|found| found.as_str().chars().count())
    }

    struct TreeParser {
        chars: Vec<char>,
        at: usize,
    }

    impl TreeParser {
        fn skip_space(&mut self) {
            while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
                self.at += 1;
            }
        }

        fn tree(&mut self, prefix: &[String]) -> Vec<Vec<String>> {
            self.skip_space();
            if self.chars.get(self.at) == Some(&'{') {
                self.at += 1;
                let mut out = Vec::new();
                loop {
                    self.skip_space();
                    match self.chars.get(self.at) {
                        None => return out,
                        Some('}') => {
                            self.at += 1;
                            return out;
                        }
                        _ => {}
                    }
                    out.extend(self.tree(prefix));
                    self.skip_space();
                    if self.chars.get(self.at) == Some(&',') {
                        self.at += 1;
                    }
                }
            }
            let mut segments = prefix.to_vec();
            loop {
                self.skip_space();
                match self.chars.get(self.at) {
                    Some('*') => {
                        segments.push("*".into());
                        self.at += 1;
                        return vec![segments];
                    }
                    Some('{') => return self.tree(&segments),
                    _ => {}
                }
                let start = self.at;
                while self
                    .chars
                    .get(self.at)
                    .is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
                {
                    self.at += 1;
                }
                if self.at == start {
                    return vec![segments];
                }
                segments.push(self.chars[start..self.at].iter().collect());
                self.skip_space();
                if self.chars[self.at..].starts_with(&['a', 's', ' ']) {
                    return vec![segments];
                }
                if self.chars[self.at..].starts_with(&[':', ':']) {
                    self.at += 2;
                    continue;
                }
                return vec![segments];
            }
        }
    }

    fn use_paths(tree: &str) -> Vec<Vec<String>> {
        TreeParser {
            chars: tree.chars().collect(),
            at: 0,
        }
        .tree(&[])
    }

    /// Counts the inline `mod x {` blocks that enclose the byte `index` of `text`.
    fn inline_mod_depth(text: &str, index: usize) -> usize {
        let line_start = text[..index].rfind('\n').map_or(0, |at| at + 1);
        let mod_open = Regex::new(r"^\s*(pub(\([^)]*\))?\s+)?mod\s+\w+\s*\{\s*$").unwrap();
        let indent_of = |line: &str| line.len() - line.trim_start().len();
        let before: Vec<&str> = text[..line_start].split('\n').collect();
        let (mut depth, mut current) = (0, index - line_start);
        if let Some(line) = before.iter().rev().find(|line| !line.trim().is_empty()) {
            if mod_open.is_match(line) {
                depth += 1;
                current = indent_of(line);
            }
        }
        for line in before.iter().rev() {
            if current == 0 {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let indent = indent_of(line);
            if indent < current {
                if mod_open.is_match(line) {
                    depth += 1;
                }
                current = indent;
            }
        }
        depth
    }

    struct Graph {
        commands: BTreeSet<String>,
        gal: BTreeSet<String>,
    }

    impl Graph {
        fn resolve(&self, segments: &[String], info: &FileInfo) -> Option<String> {
            let head = segments.first()?;
            let mut i = usize::from(head == "$crate" || head == "crate");
            let mut relative = false;
            while i < segments.len() && (segments[i] == "super" || segments[i] == "self") {
                i += 1;
                relative = true;
            }
            let (first, second) = (segments.get(i)?, segments.get(i + 1));
            match first.as_str() {
                "commands" => second.filter(|s| self.commands.contains(*s)).cloned(),
                "gal" => second
                    .filter(|s| self.gal.contains(*s))
                    .map(|s| format!("gal::{s}")),
                "init_repo" => Some("init_repo".into()),
                name if relative && info.root == "gal" && self.gal.contains(name) => {
                    Some(format!("gal::{name}"))
                }
                name if relative && info.root == "commands" && self.commands.contains(name) => {
                    Some(name.into())
                }
                _ => None,
            }
        }
    }

    fn glob_names_root(segments: &[String], info: &FileInfo) -> bool {
        if segments.last().map(String::as_str) != Some("*") {
            return false;
        }
        let path = &segments[..segments.len() - 1];
        match path {
            [a] if a == "crate" => info.root == "engine",
            [a, b] if a == "crate" => b == "commands" || b == "gal",
            [a, _] if a == "commands" => true,
            _ if !path.is_empty() && path.iter().all(|s| s == "super") => {
                info.root != "crate" && info.depth == path.len()
            }
            _ => false,
        }
    }

    type NodeFiles = BTreeMap<String, Vec<(PathBuf, FileInfo)>>;

    pub struct Reach {
        edges: BTreeMap<String, BTreeSet<String>>,
        direct_callers: BTreeSet<String>,
    }

    fn node_entries(base: &Path, skip: &[&str]) -> Vec<PathBuf> {
        let mut entries: Vec<_> = std::fs::read_dir(base)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                !skip.iter().any(|skipped| *skipped == name)
            })
            .collect();
        entries.sort();
        entries
    }

    fn node_source_files(path: &Path, base: &Path) -> Vec<(PathBuf, usize)> {
        let mut files = Vec::new();
        if path.is_dir() {
            rust_files(path, &mut files);
        } else if !is_test_file(path) {
            files.push(path.to_path_buf());
        }
        files
            .into_iter()
            .map(|file| {
                let depth = file.strip_prefix(base).unwrap().components().count();
                (file, depth)
            })
            .collect()
    }

    /// The modules of `crates/cli/src`: `commands/` modules, `gal/` modules and `init_repo`.
    fn cli_nodes(src: &Path) -> (NodeFiles, Graph) {
        let mut node_files = NodeFiles::new();
        let mut graph = Graph {
            commands: BTreeSet::new(),
            gal: BTreeSet::new(),
        };
        for (root, key_prefix) in [("commands", ""), ("gal", "gal::")] {
            let base = src.join(root);
            for path in node_entries(&base, &["mod.rs"]) {
                let name = path.file_stem().unwrap().to_string_lossy().into_owned();
                if root == "commands" {
                    graph.commands.insert(name.clone());
                } else {
                    graph.gal.insert(name.clone());
                }
                for (file, depth) in node_source_files(&path, &base) {
                    node_files
                        .entry(format!("{key_prefix}{name}"))
                        .or_default()
                        .push((file, FileInfo { root, depth }));
                }
            }
        }
        node_files.insert(
            "init_repo".into(),
            vec![(
                src.join("init_repo.rs"),
                FileInfo {
                    root: "crate",
                    depth: 1,
                },
            )],
        );
        (node_files, graph)
    }

    /// Scans every non-test file of every node for rooted paths. `resolve` maps a path to the node
    /// it names. `on_path` sees every path of every node.
    fn scan(
        node_files: &NodeFiles,
        extra_roots: &str,
        resolve: &dyn Fn(&[String], &FileInfo) -> Option<String>,
        mut on_path: impl FnMut(&str, &[String]),
    ) -> BTreeMap<String, BTreeSet<String>> {
        let all_nodes: Vec<&String> = node_files.keys().collect();
        let use_statement = Regex::new(r"\buse\s+([^;]+);").unwrap();
        let inline_path = Regex::new(&format!(
            r"(?:^|[^\w:])((?:\$crate|crate|super|self{extra_roots})(?:\s*::\s*[A-Za-z_]\w*)+)"
        ))
        .unwrap();
        let separator = Regex::new(r"\s*::\s*").unwrap();
        let mut edges: BTreeMap<String, BTreeSet<String>> = all_nodes
            .iter()
            .map(|node| ((*node).clone(), BTreeSet::new()))
            .collect();
        for (node, files) in node_files {
            for (file, info) in files {
                let masked = mask(&std::fs::read_to_string(file).unwrap());
                let mut add = |target: String| {
                    if &target != node {
                        edges.get_mut(node).unwrap().insert(target);
                    }
                };
                for statement in use_statement.captures_iter(&masked) {
                    let whole = statement.get(0).unwrap();
                    let nested = inline_mod_depth(&masked, whole.start());
                    let at = FileInfo {
                        root: info.root,
                        depth: info.depth + nested,
                    };
                    for segments in use_paths(&statement[1]) {
                        on_path(node, &segments);
                        if glob_names_root(&segments, &at) {
                            for other in all_nodes
                                .iter()
                                .filter(|other| other.as_str() != node.as_str())
                            {
                                add((*other).clone());
                            }
                        }
                        if let Some(target) = resolve(&segments, info) {
                            add(target);
                        }
                    }
                }
                for path in inline_path.captures_iter(&masked) {
                    let segments: Vec<String> =
                        separator.split(&path[1]).map(str::to_owned).collect();
                    on_path(node, &segments);
                    if let Some(target) = resolve(&segments, info) {
                        add(target);
                    }
                }
            }
        }
        edges
    }

    fn reaches(
        edges: &BTreeMap<String, BTreeSet<String>>,
        from: &str,
        goal: &dyn Fn(&str) -> bool,
    ) -> bool {
        let mut seen = BTreeSet::from([from.to_owned()]);
        let mut stack = vec![from.to_owned()];
        while let Some(current) = stack.pop() {
            if goal(&current) {
                return true;
            }
            for next in edges.get(&current).into_iter().flatten() {
                if seen.insert(next.clone()) {
                    stack.push(next.clone());
                }
            }
        }
        false
    }

    /// The top-level modules of `crates/gal-engine/src` that reach the `embedded` module, itself
    /// included. `lib.rs` is not a node.
    pub fn engine_readers(engine_src: &Path) -> BTreeSet<String> {
        let mut node_files = NodeFiles::new();
        for path in node_entries(engine_src, &["lib.rs"]) {
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            for (file, depth) in node_source_files(&path, engine_src) {
                node_files.entry(name.clone()).or_default().push((
                    file,
                    FileInfo {
                        root: "engine",
                        depth,
                    },
                ));
            }
        }
        let nodes: BTreeSet<String> = node_files.keys().cloned().collect();
        let resolve = |segments: &[String], _: &FileInfo| -> Option<String> {
            let head = segments.first()?.as_str();
            let mut i = usize::from(head == "crate" || head == "$crate");
            while segments.get(i).is_some_and(|s| s == "super" || s == "self") {
                i += 1;
            }
            segments.get(i).filter(|s| nodes.contains(*s)).cloned()
        };
        let edges = scan(&node_files, "", &resolve, |_, _| {});
        nodes
            .iter()
            .filter(|node| reaches(&edges, node, &|current| current == "embedded"))
            .cloned()
            .collect()
    }

    /// The module graph of `crates/cli/src`. A node is a direct caller of the embedded API when a
    /// file of it names a module of `readers` through `gal_engine::`.
    pub fn cli(src: &Path, readers: &BTreeSet<String>) -> Reach {
        let (node_files, graph) = cli_nodes(src);
        let mut direct_callers = BTreeSet::new();
        let edges = scan(
            &node_files,
            "|commands|gal|init_repo|gal_engine",
            &|segments, info| graph.resolve(segments, info),
            |node, segments| {
                if segments.first().map(String::as_str) == Some("gal_engine")
                    && segments
                        .get(1)
                        .is_some_and(|module| readers.contains(module))
                {
                    direct_callers.insert(node.to_owned());
                }
            },
        );
        Reach {
            edges,
            direct_callers,
        }
    }

    impl Reach {
        /// Whether the handler module reaches a direct caller of the embedded API, itself included.
        pub fn reaches_embedded_api(&self, module: &str) -> bool {
            reaches(&self.edges, module, &|current| {
                self.direct_callers.contains(current)
            })
        }

        pub fn direct_callers(&self) -> &BTreeSet<String> {
            &self.direct_callers
        }

        fn has_edge(&self, from: &str, to: &str) -> bool {
            self.edges.get(from).is_some_and(|set| set.contains(to))
        }
    }

    /// The cross-family references that `t21-back.cjs` reports for the all-module order, which
    /// are textual `commands::<module>::` and `super::<module>::` paths, that the edge set lacks.
    /// Each entry names the file and the line.
    pub fn t21_missing_edges(src: &Path, reach: &Reach) -> Vec<String> {
        let (node_files, graph) = cli_nodes(src);
        let braces = Regex::new(r"\{[^{};]*\}").unwrap();
        let mut missing = Vec::new();
        for (node, files) in &node_files {
            if !graph.commands.contains(node) {
                continue;
            }
            for (file, info) in files {
                let masked = mask(&std::fs::read_to_string(file).unwrap());
                let flat = braces.replace_all(&masked, |found: &regex::Captures| {
                    found[0].split_whitespace().collect::<Vec<_>>().join(" ")
                });
                for (number, line) in flat.lines().enumerate() {
                    for other in graph.commands.iter().filter(|other| *other != node) {
                        let mut prefixes = vec![format!("commands::{other}::")];
                        if info.depth == 1 {
                            prefixes.push(format!("super::{other}::"));
                        }
                        if info.depth == 2 {
                            prefixes.push(format!("super::super::{other}::"));
                        }
                        let found = prefixes.iter().any(|prefix| {
                            line.match_indices(prefix.as_str()).any(|(at, _)| {
                                !prefix.starts_with("super")
                                    || !line[..at].chars().next_back().is_some_and(|before| {
                                        before.is_alphanumeric() || before == '_' || before == ':'
                                    })
                            })
                        });
                        if found && !reach.has_edge(node, other) {
                            missing.push(format!(
                                "{node} -> {other} at {}:{}",
                                file.display(),
                                number + 1
                            ));
                        }
                    }
                }
            }
        }
        missing
    }
}

fn cli_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn engine_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../gal-engine/src")
}

#[test]
fn embedded_core_subcommands_are_the_derived_set() {
    let registry = registry();
    let readers = reach::engine_readers(&engine_src());
    assert!(
        readers.contains("embedded") && readers.contains("render"),
        "gal-engine modules that reach embedded: {readers:?}"
    );
    let reach = reach::cli(&cli_src(), &readers);
    let mut derived = BTreeSet::new();
    for (subcommand, module) in registry["subcommands"].as_object().unwrap() {
        if reach.reaches_embedded_api(module.as_str().unwrap()) {
            derived.insert(subcommand.clone());
        }
    }
    let registered: BTreeSet<String> = registry["embedded_core_subcommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        registered,
        derived,
        "`embedded_core_subcommands` must be the subcommands whose handler module reaches a module \
         that names a gal-engine module that reaches the embedded gal-core tree. Direct callers: \
         {:?}. Engine readers: {readers:?}",
        reach.direct_callers()
    );
}

#[test]
fn every_textual_cross_family_reference_is_an_edge() {
    let readers = reach::engine_readers(&engine_src());
    let reach = reach::cli(&cli_src(), &readers);
    let missing = reach::t21_missing_edges(&cli_src(), &reach);
    assert!(
        missing.is_empty(),
        "cross-family references of the commands/ modules that the edge set lacks: {missing:#?}"
    );
}

#[test]
#[should_panic(expected = "command_registry_guard` starts gal subcommand `pipeline-clean`")]
fn gal_command_refuses_an_unregistered_subcommand() {
    let _ = common::gal_command!("pipeline-clean");
}
