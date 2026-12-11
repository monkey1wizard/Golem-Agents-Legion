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

fn selection_narrow(repo: &TempDir, graph: &CargoImpactGraph, range: (&str, &str)) -> Selection {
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
    // R5: include text in a comment is not an input, so no function reads the changed file.
    // The file has no Cargo owner, so it is an unclassified path with its companion gap,
    // and no finalize note is given.
    let (repo, graph, base, head) = selection_narrow_repo(
        &selection_narrow_files("// include_str\x21(\"../templates/t.txt\")\n    \"x\""),
        &[("templates/t.txt", Some("two\n"))],
    );
    assert!(!graph.inputs.contains_key("templates/t.txt"));
    let selection = selection_narrow(&repo, &graph, (&base, &head));
    assert!(selection.units.is_empty(), "{selection:?}");
    let rows: Vec<_> = selection_issue_rows(&selection.issues)
        .into_iter()
        .map(|row| (row.0, row.1))
        .collect();
    assert_eq!(
        rows,
        [
            (
                IssueKind::UnclassifiedPath,
                Some("templates/t.txt".to_owned())
            ),
            (IssueKind::ScopeGap, None)
        ],
        "{selection:?}"
    );
    assert!(selection_finalize_notes(&selection).is_empty());
    assert!(selection.notes.is_empty(), "{:?}", selection.notes);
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
    assert!(cargo_tests::submodule_candidates(root, "src/other/x.rs", false, "y", None).is_empty());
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
        cargo_tests::submodule_candidates(root, "src/nested/lib.rs", false, "x", None).is_empty()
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
    let trigger = crate::full_suite::full_suite_trigger(&["Cargo.lock".into()]);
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
fn selection_previous_outcome(root: &Path, path: &Path) -> Result<Vec<SelectionUnit>, Vec<Issue>> {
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
fn selection_previous_pass_that_cannot_serve_another_commit_runs_again() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".dev/pipeline")).unwrap();
    let unit = |id: &str, filter: &str| {
        let mut unit = SelectionUnit::test("alpha", "--lib", Some(filter), &[], &[], "earlier");
        unit.id = id.into();
        unit
    };
    let evidence = |coverage: &str, bound: bool| serde_json::json!({"identity":"i","input_coverage":coverage,"commit_bound":bound});
    let entries = [
        unit("unit-001", "a::"),
        unit("unit-002", "b::"),
        unit("unit-003", "c::"),
        unit("unit-004", "d::"),
        unit("unit-005", "e::"),
    ];
    let record = serde_json::json!({
        "schema_version": 1,
        "head": "h",
        "prompt": null,
        "selection": entries.iter().map(SelectionUnit::selection_unit_json).collect::<Vec<_>>(),
        "units": [
            {"unit_id":"unit-001","status":"failed"},
            {"unit_id":"unit-002","status":"passed","evidence":evidence("unestablished", false)},
            {"unit_id":"unit-003","status":"passed","evidence":evidence("established", true)},
            {"unit_id":"unit-004","status":"passed","evidence":evidence("established", false)},
            {"unit_id":"unit-005","status":"passed",
                "evidence":{"identity":null,"input_coverage":"established","commit_bound":false}},
        ],
        "issues": [],
    });
    let path = selection_write_record(root, ".dev/pipeline/test-runs/r1/run.json", &record);
    let reruns = selection_previous_outcome(root, &path).unwrap();
    let ids: Vec<&str> = reruns.iter().map(|unit| unit.id.as_str()).collect();
    // Only the pass whose identity a later tree can match is carried.
    assert_eq!(ids, ["unit-001", "unit-002", "unit-003", "unit-005"]);
}

#[test]
fn selection_deleted_names_in_test_files_and_strings_give_no_scope_gap() {
    let def =
        |visibility: &str, name: &str, body: &str| format!("{visibility}fn {name}() {{{body}}}\n");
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
        issues.iter().any(
            |issue| issue.symbol.as_deref() == Some("new") && issue.kind == IssueKind::ScopeGap
        ),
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
    let failed =
        selection_failures_split_outcome(&["unit-007-175", "unit-007-3"], serde_json::json!([]))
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
fn task_selection_runs_candidates_instead_of_a_scope_gap() {
    let (repo, base, head) = failures_selection_ambiguous_repo();
    let root = repo.path();
    let prompt = root.join(".dev/pipeline/alpha.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(
        &prompt,
        format!("## Tasks\n- [ ] alpha - change\n## Status\n\nTask Base Commit: {base}\n"),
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
    assert!(
        !selection
            .issues
            .iter()
            .any(|issue| issue.kind == IssueKind::ScopeGap),
        "{selection:?}"
    );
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
fn full_suite_lock_affected_selection_ignores_member_versions() {
    let _guard = crate::ENV_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    };
    let manifest = |name: &str, version: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n")
    };
    let lock = |alpha: &str| {
        format!("version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"{alpha}\"\n\n[[package]]\nname = \"beta\"\nversion = \"0.1.0\"\n")
    };
    let commit = || {
        selection_doc_units_git(root, &["add", "-A"]);
        selection_doc_units_git(root, &["commit", "-q", "--allow-empty", "-m", "change"]);
        selection_git_text(root, &["rev-parse", "HEAD"]).unwrap()
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    );
    for name in ["alpha", "beta"] {
        write(
            &format!("crates/{name}/Cargo.toml"),
            &manifest(name, "0.1.0"),
        );
        write(
            &format!("crates/{name}/src/lib.rs"),
            concat!("#[test]\n", "fn", " marker() {}\n"),
        );
    }
    write("Cargo.lock", &lock("0.1.0"));
    selection_doc_units_git(root, &["init", "-q"]);
    // The base checkout and the working tree must hold the same lockfile line endings.
    selection_doc_units_git(root, &["config", "core.autocrlf", "false"]);
    let base = commit();
    write("crates/alpha/Cargo.toml", &manifest("alpha", "0.2.0"));
    write("Cargo.lock", &lock("0.2.0"));
    let head = commit();
    let selection = select_affected(
        &SelectionRequest {
            root,
            mode: RunMode::Affected,
            prompt: None,
            task: None,
            base: Some(&base),
            head: Some(&head),
            previous: None,
        },
        &[],
    );
    assert_eq!(
        selection_commands_of(&selection.units),
        ["cargo test -p alpha --lib"],
        "{selection:?}"
    );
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
    let error = doc_units(dir.path(), "", &base, &head, &["docs/guide.md".to_owned()]).unwrap_err();
    assert!(error.contains("tools/writing/"), "{error}");
}

#[test]
fn selection_doc_units_changed_documentation_config_is_a_scope_gap() {
    let (dir, graph, base, head) = selection_doc_units_repo(
        &selection_doc_units_project("\"docs/\", \"guides/\""),
        &[("docs/guide.md", "new\n")],
    );
    let error = doc_units(dir.path(), "", &base, &head, &["docs/guide.md".to_owned()]).unwrap_err();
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
    let trigger = crate::full_suite::full_suite_trigger(&changes).unwrap();
    let selection =
        selection_doc_units_full_suite(dir.path(), "", (&base, &head), &graph, &changes, &trigger);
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
    let trigger = crate::full_suite::full_suite_trigger(&changes).unwrap();
    let selection =
        selection_doc_units_full_suite(dir.path(), "", (&base, &head), &graph, &changes, &trigger);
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
    let check = |relative: &str, field: &str, value: serde_json::Value, prompt: Option<&Path>| {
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
        record["issues"] = serde_json::json!([{"kind": kind, "unit_id": unit_id, "path": path}]);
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
fn selection_hunk_text(old_start: usize, removed: &str, new_start: usize, added: &str) -> String {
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
    let caller = selection_caller_module(name, "selection_use_b").replace("crate::a::", "crate::");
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
        let (units, issues) = selection_of_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
        assert_eq!(selection_issue_rows(&issues), [], "{root}");
        assert_eq!(
            selection_commands_of(&units),
            selection_occurrence_modules(&["a"])
        );
        // The task close adds a note and no unit, which `selection_closed` checks.
        let (open, _) = selection_closed_hunk(&fixture, "src/a.rs", &changed, SELECTION_USE_EDIT);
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
            let changes = selection_change_of("src/a.rs", &selection_preimage(&text, &hunk), &hunk);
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
        let (units, issues) =
            selection_private_change(&[("src/lib.rs", &root), ("src/b.rs", &other)], "src/lib.rs");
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
        let (dir, graph) = selection_fixture(&[("src/lib.rs", "mod a;\n"), ("src/a.rs", &a_text)]);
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
    let reported =
        |selection: &Selection, path: &str| selection.notes.iter().any(|note| note.path == path);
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
    let (dir, mut graph) = selection_fixture(&[("src/lib.rs", "mod c;\n"), ("src/c.rs", &module)]);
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
    let selection = selection_ledger_closed(RunMode::Task, &graph, covered, &[deleted], &[], true);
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
    let owned =
        |items: &[&str]| -> Vec<String> { items.iter().map(|item| (*item).to_owned()).collect() };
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
    let wanted = |filter: &str| selection_ledger_unit_of("--lib", Some(filter), &[], &[], declared);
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
fn selection_widen_repo(procedural: bool, change: &[(&str, &str)]) -> (TempDir, String, String) {
    let (_holder, config) = selection_ledger_config();
    let repo = TempDir::new().unwrap();
    let root = repo.path();
    let git = |args: &[&str]| selection_ledger_git(root, &config, args);
    let write = |path: &str, text: &str| {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    };
    let manifest =
        |name: &str| format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n");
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
        format!("## Tasks\n- [ ] alpha - widen\n{fields}## Status\n\nTask Base Commit: {base}\n"),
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
    let changed = selection_widen_source("mod a;\nmod extra;\nconst ROOT: u32 = 2;\n", "root_case");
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
        let (repo, base, head) = selection_widen_repo(procedural, &[("core/src/a.rs", &changed)]);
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
        format!("struct S {{\n    #[cfg({off})]\n    limit: [u8; {value}],\n    kept: u32,\n}}\n")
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
        let text = format!("/// {fence}{words}\n/// call();\n/// {fence}\nf\x6e probe() {{}}\n");
        assert_eq!(
            selection_fence_cfg_examples(&text),
            lines(&[1, 2, 3], "probe"),
            "{words}"
        );
    }
    for words in ["ignore", "rust,ignore", "text", "toml", "json", "sh"] {
        let text = format!("/// {fence}{words}\n/// call();\n/// {fence}\nf\x6e probe() {{}}\n");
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
    let source =
        |body: &str| format!("/// {fence}\n/// {body}\n/// {fence}\npub f\x6e documented() {{}}\n");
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
    let (dir, graph, base, head) = selection_doc_units_repo(&configured, &[("README.md", "new\n")]);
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

    let selection = select_code_changes(root, &graph, &base, &head, "", &[], false, false, false);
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
        "selection::tests::selection_git_builder_probe_when_asked",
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
    let package =
        |name: &str| format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n");
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers=[\"app\",\"consumer\",\"scripted\"]\nresolver=\"2\"\n".to_owned(),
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
    let mut selection = selection_script_unowned(&[SELECTION_SCRIPT_INPUT, "contracts/other.txt"]);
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
        crate::build::ebuild_unreported_failures(record, units)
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

const RELEASE_CLAIMS_PROMPT: &str = ".dev/plans/demo.prompt.md";

/// A package with a README and a plan prompt, committed as the base of the runs.
fn release_claims_scope_repo() -> (TempDir, PathBuf, impl Fn(&[&str]) -> String) {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("gitconfig");
    std::fs::write(&config, "").unwrap();
    let root = dir.path().join("repo");
    for (path, text) in [
            (
                "Cargo.toml",
                "[package]\nname = \"claimed\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            ("src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n"),
            ("README.md", "# Demo\n\nIt works.\n"),
            (".gitignore", "target/\n.dev/pipeline/\n"),
            (
                RELEASE_CLAIMS_PROMPT,
                "## Status\n\nTask Base Commit: —\n\n## Tasks\n",
            ),
        ] {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }
    let directory = root.clone();
    let git = move |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["config", "core.autocrlf", "false"]);
    assert!(Command::new("cargo")
        .current_dir(&root)
        .args(["generate-lockfile", "--offline"])
        .status()
        .unwrap()
        .success());
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    (dir, root, git)
}

/// Writes the README of `readme`, commits it and gives the new commit.
fn release_claims_scope_commit(
    root: &Path,
    git: &impl Fn(&[&str]) -> String,
    readme: &str,
) -> String {
    std::fs::write(root.join("README.md"), readme).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "docs"]);
    git(&["rev-parse", "HEAD"])
}

fn release_claims_scope_issues(record: &serde_json::Value) -> Vec<String> {
    record["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|issue| issue["kind"] == "claims-table")
        .map(|issue| issue["detail"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// The English README change of the release runs: a line that no claims table registers.
const RELEASE_CLAIMS_README: &str = "# Demo\n\nIt works.\nAn unregistered line.\n";

#[test]
fn release_claims_scope_affected_without_prompt_has_no_claims_issue() {
    let (_dir, root, git) = release_claims_scope_repo();
    let base = git(&["rev-parse", "HEAD"]);
    let head = release_claims_scope_commit(&root, &git, RELEASE_CLAIMS_README);
    let selected = run_selection(&SelectionRequest {
        root: &root,
        mode: RunMode::Affected,
        prompt: None,
        task: None,
        base: Some(&base),
        head: Some(&head),
        previous: None,
    });
    let (path, _) = crate::run::run_selected(
        &root,
        None,
        RunMode::Affected,
        Some(&base),
        Some(&head),
        selected,
        &|_| {},
    )
    .unwrap();
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(release_claims_scope_issues(&record).is_empty(), "{record}");
    assert!(record.get("claims").is_none(), "{record}");
}

#[test]
fn release_claims_scope_failures_without_prompt_has_no_claims_issue() {
    let (_dir, root, git) = release_claims_scope_repo();
    let base = git(&["rev-parse", "HEAD"]);
    let head = release_claims_scope_commit(&root, &git, RELEASE_CLAIMS_README);
    let selected = select_failures_from(&root, &base, &head, &[], false);
    let (path, _) = crate::run::run_selected(
        &root,
        None,
        RunMode::Failures,
        Some(&base),
        Some(&head),
        selected,
        &|_| {},
    )
    .unwrap();
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(release_claims_scope_issues(&record).is_empty(), "{record}");
    assert!(record.get("claims").is_none(), "{record}");
}

#[test]
fn release_claims_scope_affected_with_prompt_reports_claims_issue() {
    let (_dir, root, git) = release_claims_scope_repo();
    let base = git(&["rev-parse", "HEAD"]);
    let head = release_claims_scope_commit(&root, &git, RELEASE_CLAIMS_README);
    let prompt = Path::new(RELEASE_CLAIMS_PROMPT);
    let selected = run_selection(&SelectionRequest {
        root: &root,
        mode: RunMode::Affected,
        prompt: Some(prompt),
        task: None,
        base: Some(&base),
        head: Some(&head),
        previous: None,
    });
    let (path, _) = crate::run::run_selected(
        &root,
        Some(prompt),
        RunMode::Affected,
        Some(&base),
        Some(&head),
        selected,
        &|_| {},
    )
    .unwrap();
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        release_claims_scope_issues(&record),
        ["README.md:4: changed line is not registered"],
        "{record}"
    );
}

#[test]
fn selection_integration_test_change_stays_within_owner_target() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let mut graph = CargoImpactGraph::default();
    let lib_target = alpha_target();
    let test_target = CargoTestTarget {
        package: "alpha".into(),
        kind: "test".into(),
        name: "usage_host".into(),
    };
    let beta_lib = CargoTestTarget {
        package: "beta".into(),
        kind: "lib".into(),
        name: "beta".into(),
    };
    for target in [&lib_target, &test_target, &beta_lib] {
        graph.targets.insert(target.clone());
    }
    graph
        .target_roots
        .insert(lib_target.clone(), "alpha/src/lib.rs".into());
    graph
        .target_roots
        .insert(test_target.clone(), "alpha/tests/usage_host.rs".into());
    graph
        .target_roots
        .insert(beta_lib.clone(), "beta/src/lib.rs".into());
    graph
        .reverse
        .entry("alpha".into())
        .or_default()
        .insert("beta".into());

    let lib_text =
        "pub struct Alpha;\nimpl Alpha {\n    pub fn new() -> Self {\n        Self\n    }\n}\n";
    let test_text = "struct Sandbox;\nimpl Sandbox {\n    fn new() -> Self {\n        Self\n    }\n}\nfn helper() -> Sandbox {\n    Sandbox::new()\n}\n#[test]\nfn usage_case() {\n    let _ = Sandbox::new();\n    let _ = helper();\n}\n";
    let beta_lib_text = "mod commands;\n";
    let beta_cmd_text = "pub fn run() {\n    let new = 1;\n    let _ = new;\n    let _ = alpha::Alpha::new();\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn beta_case() {}\n}\n";
    for (path, text, target) in [
        ("alpha/src/lib.rs", lib_text, &lib_target),
        ("alpha/tests/usage_host.rs", test_text, &test_target),
        ("beta/src/lib.rs", beta_lib_text, &beta_lib),
        ("beta/src/commands.rs", beta_cmd_text, &beta_lib),
    ] {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
        graph
            .inputs
            .entry(path.into())
            .or_default()
            .insert(target.clone());
    }

    let hunk = "@@ -4 +4 @@\n-        Self\n+        Sandbox\n";
    let before = selection_preimage(test_text, hunk);
    let changes = selection_change_of("alpha/tests/usage_host.rs", &before, hunk);
    let (units, issues, _, _) = select_from_changes(root, &graph, &changes, &[], true);
    assert!(issues.is_empty(), "{issues:?}");
    assert!(!units.is_empty(), "{units:?}");
    assert!(
        units.iter().all(|unit| {
            unit.package.as_deref() == Some("alpha") && unit.selector == "--test usage_host"
        }),
        "{units:?}"
    );
}

#[test]
fn selection_private_widened_candidates_stay_within_private_family() {
    let a_text = "mod child;\nstruct Held;\nimpl Held {\n    fn shared_probe() -> u32 {\n        4\n    }\n}\nfn helper() -> u32 {\n    Held::shared_probe()\n}\n";
    let child_text = "pub fn child_entry() -> u32 {\n    super::helper()\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn child_case() {}\n}\n";
    let b_text = "pub fn shared_probe() -> u32 {\n    9\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn b_case() {}\n}\n";
    let c_text = "pub fn outsider() -> u32 {\n    crate::b::shared_probe()\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn c_case() {}\n}\n";
    let fixture = selection_fixture(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod c;\n"),
        ("src/a.rs", a_text),
        ("src/a/child.rs", child_text),
        ("src/b.rs", b_text),
        ("src/c.rs", c_text),
    ]);
    let hunk = "@@ -5 +5 @@\n-        3\n+        4\n";
    let before = selection_preimage(a_text, hunk);
    let changes = selection_change_of("src/a.rs", &before, hunk);
    let (units, issues, _, _) =
        select_from_changes(fixture.0.path(), &fixture.1, &changes, &[], true);
    assert!(issues.is_empty(), "{issues:?}");
    assert!(
        !filters(&units)
            .iter()
            .any(|filter| filter == "c::" || filter == "b::"),
        "{units:?}"
    );
}

#[test]
fn selection_inherent_method_ignores_bare_names_and_fields() {
    let a_text = "pub struct Item {\n    pub new: u32,\n}\nimpl Item {\n    pub fn new() -> Self {\n        Self { new: 4 }\n    }\n    pub fn ping(&self) -> u32 {\n        self.new\n    }\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a_case() {}\n}\n";
    let b_text = "pub fn unrelated() -> u32 {\n    let new = 1;\n    let item = crate::a::Item { new: 2 };\n    let _ = item.new;\n    new\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn b_case() {}\n}\n";
    let c_text = "pub fn caller() -> crate::a::Item {\n    crate::a::Item::new()\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn c_case() {}\n}\n";
    let d_text = "pub fn method_caller(item: &crate::a::Item) -> u32 {\n    item.ping()\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn d_case() {}\n}\n";
    let fixture = selection_fixture(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\n"),
        ("src/a.rs", a_text),
        ("src/b.rs", b_text),
        ("src/c.rs", c_text),
        ("src/d.rs", d_text),
    ]);
    let hunk = "@@ -6 +6 @@\n-        Self { new: 3 }\n+        Self { new: 4 }\n";
    let before = selection_preimage(a_text, hunk);
    let changes = selection_change_of("src/a.rs", &before, hunk);
    let (units, issues, _, _) =
        select_from_changes(fixture.0.path(), &fixture.1, &changes, &[], true);
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(filters(&units), ["a::", "c::"], "{units:?}");

    let hunk_ping = "@@ -9 +9 @@\n-        self.new + 1\n+        self.new\n";
    let before_ping = selection_preimage(a_text, hunk_ping);
    let changes_ping = selection_change_of("src/a.rs", &before_ping, hunk_ping);
    let (units_ping, issues_ping, _, _) =
        select_from_changes(fixture.0.path(), &fixture.1, &changes_ping, &[], true);
    assert!(issues_ping.is_empty(), "{issues_ping:?}");
    assert_eq!(filters(&units_ping), ["a::", "d::"], "{units_ping:?}");
}

#[test]
fn selection_doc_units_workflow_document_alone_is_no_scope_gap_and_leaves_a_note() {
    let (dir, graph, base, head) = selection_doc_units_repo_from(
        &selection_doc_units_project("\"docs/\""),
        &selection_doc_units_project("\"docs/\""),
        &[(".dev/release.md", "notes\n")],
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
    assert!(selection.issues.is_empty(), "{selection:?}");
    assert!(
        selection
            .notes
            .iter()
            .any(|note| note.detail.contains("only listed workflow files changed")),
        "{selection:?}"
    );
}

#[test]
fn selection_doc_units_workflow_document_in_a_fix_round_range_is_no_scope_gap() {
    let (dir, graph, base, head) = selection_doc_units_repo_from(
        &selection_doc_units_project("\"docs/\""),
        &selection_doc_units_project("\"docs/\""),
        &[
            (".dev/release.md", "notes\n"),
            (".dev/mistake-register.md", "entry\n"),
        ],
    );
    let selection =
        select_code_changes(dir.path(), &graph, &base, &head, "", &[], true, false, true);
    assert!(selection.issues.is_empty(), "{selection:?}");
}

#[test]
fn selection_doc_units_stray_document_beside_a_workflow_document_stays_a_scope_gap() {
    let (dir, graph, base, head) = selection_doc_units_repo_from(
        &selection_doc_units_project("\"docs/\""),
        &selection_doc_units_project("\"docs/\""),
        &[(".dev/release.md", "notes\n"), ("STRAY.md", "x\n")],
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
        selection.issues.iter().any(|issue| {
            issue.kind == IssueKind::ScopeGap
                && issue.detail.as_deref() == Some(SELECTION_DOC_UNITS_UNMATCHED)
        }),
        "{selection:?}"
    );
}

/// A task whose branch merged `main` in the middle: `main` added `OTHER.md` and the task changed
/// `docs/guide.md`. Returns the checkout, the task base and the head after the merge.
fn selection_own_base_repo() -> (TempDir, String, String) {
    let project = selection_doc_units_project("\"docs/\"");
    let (dir, _, base, _) =
        selection_doc_units_repo_from(&project, &project, &[("docs/guide.md", "new\n")]);
    let root = dir.path();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
    )
    .unwrap();
    selection_doc_units_git(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("OTHER.md"), "main only\n").unwrap();
    selection_doc_units_git(root, &["add", "OTHER.md"]);
    selection_doc_units_git(root, &["commit", "-q", "-m", "main change"]);
    selection_doc_units_git(root, &["checkout", "-q", "feature"]);
    selection_doc_units_git(root, &["merge", "-q", "--no-edit", "main"]);
    let head = selection_git_text(root, &["rev-parse", "HEAD"]).unwrap();
    (dir, base, head.trim().to_owned())
}

fn selection_own_base_task(root: &Path, base: &str, head: &str) -> Selection {
    let prompt = root.join("alpha.prompt.md");
    std::fs::write(
        &prompt,
        format!(
            "## Tasks\n- [ ] alpha - documents\n  - **Acceptance**: `cargo test -p alpha --lib`\n## Status\n\nTask Base Commit: {base}\n"
        ),
    )
    .unwrap();
    run_selection(&SelectionRequest {
        root,
        mode: RunMode::Task,
        prompt: Some(&prompt),
        task: Some("alpha"),
        base: None,
        head: Some(head),
        previous: None,
    })
}

#[test]
fn selection_task_mode_integration_branch_merge_is_not_a_change_of_the_task() {
    let (dir, base, head) = selection_own_base_repo();
    let selection = selection_own_base_task(dir.path(), &base, &head);
    assert_eq!(selection_doc_units_gaps(&selection), 0, "{selection:?}");
    assert!(
        !selection_doc_units_commands(&selection.units).is_empty(),
        "{selection:?}"
    );
    // The document that only `main` changed is no change of the task.
    assert!(
        selection.notes.iter().all(|note| note.path != "OTHER.md"),
        "{selection:?}"
    );
    assert!(
        selection
            .units
            .iter()
            .filter(|unit| unit.command.starts_with("node "))
            .all(|unit| unit.reason.contains("merged with")),
        "{selection:?}"
    );
}

#[test]
fn selection_impl_type_reads_inherent_headers_and_refuses_the_uncertain_ones() {
    for (header, expected) in [
        ("impl Widget", Some("Widget")),
        ("impl<T> Wrapper<T>", Some("Wrapper")),
        ("impl<T: Copy> Wrapper<T> where T: Copy", Some("Wrapper")),
        ("impl crate::widget::Widget", Some("Widget")),
        ("unsafe impl Widget", Some("Widget")),
        ("impl Display for Widget", None),
        ("impl<F: Fn() -> u8> Wrapper<F>", None),
        ("impl &Widget", None),
        ("trait Widget", None),
    ] {
        assert_eq!(selection_impl_type(header).as_deref(), expected, "{header}");
    }
}

/// A library whose `Widget::new` changes. `widget_calls` and `alias_calls` call it, `vec_calls`
/// only calls `Vec::new` and `String::new`. Returns the checkout, the base and the head.
fn selection_qualifier_repo() -> (TempDir, String, String) {
    let (_holder, config) = selection_ledger_config();
    let repo = TempDir::new().unwrap();
    let root = repo.path();
    let write = |path: &str, text: &str| {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    };
    // Joined, so that the source scan of this file reads no definition here.
    let kw = format!("{}{}", "f", "n");
    let widget = |value: u32| {
        format!("pub struct Widget;\nimpl Widget {{\n    pub {kw} new() -> u32 {{\n        {value}\n    }}\n}}\n")
    };
    let calls = |name: &str, setup: &str, body: &str, expected: &str| {
        format!(
            "{setup}pub {kw} use_{name}() -> usize {{\n    {body}\n}}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    {kw} {name}_case() {{\n        assert_eq!(super::use_{name}(), {expected});\n    }}\n}}\n"
        )
    };
    write(
        "Cargo.toml",
        "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
    );
    write(
        "src/lib.rs",
        "mod widget;\nmod widget_calls;\nmod vec_calls;\nmod alias_calls;\n",
    );
    write("src/widget.rs", &widget(1));
    write(
        "src/widget_calls.rs",
        &calls(
            "widget_calls",
            "use crate::widget::Widget;\n",
            "Widget::new() as usize",
            "1",
        ),
    );
    write(
        "src/vec_calls.rs",
        &calls(
            "vec_calls",
            "",
            "let items: Vec<u8> = Vec::new();\n    items.len() + String::new().len()",
            "0",
        ),
    );
    write(
        "src/alias_calls.rs",
        &calls(
            "alias_calls",
            "use crate::widget::Widget;\ntype Alias = Widget;\n",
            "Alias::new() as usize",
            "1",
        ),
    );
    let commit = || {
        selection_ledger_git(root, &config, &["add", "-A", "--", "src", "Cargo.toml"]);
        selection_ledger_git(root, &config, &["commit", "-q", "-m", "step"]);
        selection_ledger_git(root, &config, &["rev-parse", "HEAD"])
    };
    selection_ledger_git(root, &config, &["init", "-q"]);
    let base = commit();
    // The change breaks the function on purpose.
    write("src/widget.rs", &widget(2));
    let head = commit();
    (repo, base, head)
}

#[test]
fn selection_named_type_call_of_another_type_is_left_out_and_the_broken_caller_stays() {
    let (repo, base, head) = selection_qualifier_repo();
    let root = repo.path();
    let selection = select_failures_from(root, &base, &head, &[], true);
    let selected = filters(&selection.units);
    assert!(
        selected.contains(&"widget_calls::".to_owned()),
        "{selection:?}"
    );
    assert!(
        selected.contains(&"alias_calls::".to_owned()),
        "a `type` alias can name the type: {selection:?}"
    );
    assert!(
        !selected.contains(&"vec_calls::".to_owned()),
        "{selection:?}"
    );
    let note = selection
        .notes
        .iter()
        .find(|note| note.kind == NoteKind::Narrowed)
        .unwrap_or_else(|| panic!("{selection:?}"));
    assert_eq!(note.path, "src/widget.rs");
    assert!(
        note.detail.contains("String::new")
            && note.detail.contains("Vec::new")
            && note.detail.contains("src/vec_calls.rs")
            && note.detail.contains("Widget"),
        "{note:?}"
    );
    // The tests that the broken function fails are all selected.
    let output = Command::new("cargo")
        .current_dir(root)
        .args(["test", "--lib", "--offline", "-q"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let failed: Vec<&str> = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("tests::"))
        .collect();
    let failing: Vec<&str> = text
        .lines()
        .filter_map(|line| line.trim().strip_suffix(" stdout ----"))
        .filter_map(|line| line.strip_prefix("---- "))
        .collect();
    assert!(!output.status.success(), "{text}");
    assert!(!failing.is_empty(), "{failed:?} {text}");
    for name in failing {
        let module = name.split("::").next().unwrap_or_default();
        assert!(
            selected.contains(&format!("{module}::")),
            "{name} fails and is not selected: {selected:?}"
        );
    }
}

#[test]
fn selection_receiver_method_call_is_never_left_out_by_a_qualifier() {
    let (_holder, config) = selection_ledger_config();
    let repo = TempDir::new().unwrap();
    let root = repo.path();
    let write = |path: &str, text: &str| {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    };
    let kw = format!("{}{}", "f", "n");
    let widget = |value: u32| {
        format!("pub struct Widget;\nimpl Widget {{\n    pub {kw} size(&self) -> usize {{\n        {value}\n    }}\n}}\n")
    };
    write(
        "Cargo.toml",
        "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
    );
    write("src/lib.rs", "mod widget;\nmod recv_calls;\n");
    write("src/widget.rs", &widget(1));
    write(
        "src/recv_calls.rs",
        &format!(
            "pub {kw} use_recv(items: &[u8]) -> usize {{\n    items.size()\n}}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    {kw} recv_case() {{}}\n}}\n"
        ),
    );
    let commit = || {
        selection_ledger_git(root, &config, &["add", "-A", "--", "src", "Cargo.toml"]);
        selection_ledger_git(root, &config, &["commit", "-q", "-m", "step"]);
        selection_ledger_git(root, &config, &["rev-parse", "HEAD"])
    };
    selection_ledger_git(root, &config, &["init", "-q"]);
    let base = commit();
    write("src/widget.rs", &widget(2));
    let head = commit();
    let selection = select_failures_from(root, &base, &head, &[], true);
    assert!(
        filters(&selection.units).contains(&"recv_calls::".to_owned()),
        "{selection:?}"
    );
    assert!(
        selection
            .notes
            .iter()
            .all(|note| note.kind != NoteKind::Narrowed),
        "{selection:?}"
    );
}

#[test]
fn selection_name_scan_stays_in_the_crates_that_depend_on_the_changed_one() {
    let (_holder, config) = selection_ledger_config();
    let repo = TempDir::new().unwrap();
    let root = repo.path();
    let write = |path: &str, text: &str| {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    };
    let kw = format!("{}{}", "f", "n");
    let package = |name: &str, dependency: &str| {
        format!(
            "[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[dependencies]\n{dependency}"
        )
    };
    let tests = |name: &str| {
        format!("#[cfg(test)]\nmod tests {{\n    #[test]\n    {kw} {name}_case() {{}}\n}}\n")
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers=[\"alpha\",\"beta\",\"gamma\"]\nresolver=\"2\"\n",
    );
    write("alpha/Cargo.toml", &package("alpha", ""));
    write(
        "beta/Cargo.toml",
        &package("beta", "alpha={path=\"../alpha\"}\n"),
    );
    write("gamma/Cargo.toml", &package("gamma", ""));
    let probe = |value: u32| format!("pub {kw} reach_probe() -> u32 {{\n    {value}\n}}\n");
    write("alpha/src/lib.rs", &probe(1));
    write("beta/src/lib.rs", "mod uses;\n");
    write(
        "beta/src/uses.rs",
        &format!(
            "pub {kw} use_probe() -> u32 {{\n    alpha::reach_probe()\n}}\n{}",
            tests("beta_uses")
        ),
    );
    write("gamma/src/lib.rs", "mod uses;\n");
    write(
        "gamma/src/uses.rs",
        &format!(
            "{kw} reach_probe() -> u32 {{\n    9\n}}\npub {kw} use_probe() -> u32 {{\n    reach_probe()\n}}\n{}",
            tests("gamma_uses")
        ),
    );
    let commit = || {
        selection_ledger_git(root, &config, &["add", "-A", "--", "."]);
        selection_ledger_git(root, &config, &["commit", "-q", "-m", "step"]);
        selection_ledger_git(root, &config, &["rev-parse", "HEAD"])
    };
    selection_ledger_git(root, &config, &["init", "-q"]);
    let base = commit();
    write("alpha/src/lib.rs", &probe(2));
    let head = commit();
    let selection = select_failures_from(root, &base, &head, &[], true);
    let packages: Vec<&str> = selection
        .units
        .iter()
        .filter_map(|unit| unit.package.as_deref())
        .collect();
    assert!(packages.contains(&"beta"), "{selection:?}");
    assert!(!packages.contains(&"gamma"), "{selection:?}");
}

/// The project file of `selection_doc_units_project("\"docs/\"")` plus one path check for
/// `tools/writing/` that runs on `os`, or on every platform when `os` is empty.
fn selection_path_checks_project(os: &str) -> String {
    let os = if os.is_empty() {
        String::new()
    } else {
        format!(", \"os\": [\"{os}\"]")
    };
    format!(
        "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{{\"documentation\": {{\"paths\": [\"docs/\"], \"command\": [\"node tools/writing/check.mjs --required\"]}}, \"pathChecks\": [{{\"paths\": [\"tools/writing/\"], \"command\": [\"node --test tools/writing/tests/check.test.mjs\"]{os}}}]}}\n```\n"
    )
}

/// Replaces the scope gap of the fixture without a Cargo manifest with the unclassified-path
/// issue that the impact selection gives the changed checker in a real workspace.
fn selection_path_checks_seed(selection: &mut Selection) {
    selection.issues.retain(|issue| {
        !issue
            .detail
            .as_deref()
            .is_some_and(|d| d.starts_with("cargo metadata"))
    });
    selection.issues.push(issue_from_text(
        "unclassified-path: tools/writing/check.mjs",
    ));
}

#[test]
fn selection_path_checks_cover_a_changed_checker_and_run_the_documentation_checks() {
    let project = selection_path_checks_project("");
    let (dir, graph, base, head) = selection_doc_units_repo_from(
        &project,
        &project,
        &[
            ("docs/guide.md", "new\n"),
            ("tools/writing/check.mjs", "changed\n"),
        ],
    );
    let mut selection = select_code_changes(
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
    selection_path_checks_seed(&mut selection);
    selection_path_checks_extend(dir.path(), "", &head, &mut selection);
    assert!(selection.issues.is_empty(), "{selection:?}");
    let commands = selection_doc_units_commands(&selection.units);
    assert!(
        commands.contains(&"node --test tools/writing/tests/check.test.mjs"),
        "{commands:?}"
    );
    assert!(
        commands.contains(&"node tools/writing/check.mjs --required"),
        "{commands:?}"
    );
}

#[test]
fn selection_path_checks_for_another_platform_leave_the_checker_scope_gap() {
    let other = if std::env::consts::OS == "linux" {
        "windows"
    } else {
        "linux"
    };
    let project = selection_path_checks_project(other);
    let (dir, graph, base, head) = selection_doc_units_repo_from(
        &project,
        &project,
        &[
            ("docs/guide.md", "new\n"),
            ("tools/writing/check.mjs", "changed\n"),
        ],
    );
    let mut selection = select_code_changes(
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
    selection_path_checks_seed(&mut selection);
    selection_path_checks_extend(dir.path(), "", &head, &mut selection);
    assert!(
        !selection
            .issues
            .iter()
            .any(|issue| issue.kind == IssueKind::UnclassifiedPath),
        "{selection:?}"
    );
    assert!(
        selection
            .notes
            .iter()
            .any(|note| note.path == "tools/writing/check.mjs"
                && note.detail.contains(&format!("runs only on {other}"))),
        "{selection:?}"
    );
    assert!(
        selection.issues.iter().any(|issue| issue
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("tools/writing/"))),
        "{selection:?}"
    );
    assert!(
        !selection_doc_units_commands(&selection.units)
            .contains(&"node --test tools/writing/tests/check.test.mjs"),
        "{selection:?}"
    );
}
