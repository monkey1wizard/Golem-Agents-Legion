use super::*;
use crate::cli_reach::CliReach;
use std::fs;
use std::path::PathBuf;

const PACKAGE: &str = "gal-cli";

fn registry(targets: &str, embedded: &str) -> String {
    format!(
        r#"{{
  "version": 1,
  "subcommands": {{"alpha": "a", "beta": "b"}},
  "flags": ["--version"],
  "aliases": {{}},
  "spawns": {{}},
  "targets": {{{targets}}},
  "embedded_core_subcommands": [{embedded}],
  "stamp_only_build_inputs": {{"package": "gal-cli", "paths": ["plugins/gal-core"], "affects": ["--version"]}}
}}"#
    )
}

const TARGETS: &str = r#"
    "t_alpha": {"subcommands": ["alpha"], "prepare": [], "unchecked_launch": false},
    "t_beta": {"subcommands": ["beta"], "prepare": [], "unchecked_launch": false},
    "t_none": {"subcommands": [], "prepare": [], "unchecked_launch": false},
    "t_version": {"subcommands": ["--version"], "prepare": [], "unchecked_launch": false},
    "t_unchecked": {"subcommands": [], "prepare": [], "unchecked_launch": true}"#;

/// A CLI tree: `a` handles alpha and names `c`, `b` handles beta, `c` is a helper.
fn cli_tree(registry: &str, a_body: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let cli = root.path().join("crates/cli");
    fs::create_dir_all(cli.join("tests")).unwrap();
    fs::write(cli.join("tests/command-families.json"), registry).unwrap();
    for (name, body) in [
        (
            "commands/mod.rs",
            "pub mod a;\npub mod b;\npub mod c;\npub mod support;\npub mod run_state;\n",
        ),
        ("commands/support.rs", ""),
        ("commands/run_state/mod.rs", ""),
        ("commands/a.rs", a_body),
        ("commands/b.rs", ""),
        ("commands/c.rs", ""),
        ("main.rs", ""),
        ("gal/mod.rs", "pub mod render;\n"),
        ("gal/render.rs", ""),
        ("dispatch_script/mod.rs", ""),
    ] {
        let path = cli.join("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    // Two workspace crates with top-level modules, for the rules that map a crate change.
    for (name, files) in [
        ("lib-k", ["lib.rs", "x.rs", "y.rs"]),
        ("pipeline", ["lib.rs", "support.rs", "receipt.rs"]),
    ] {
        let src = root.path().join("crates").join(name).join("src");
        fs::create_dir_all(&src).unwrap();
        for file in files {
            fs::write(src.join(file), "").unwrap();
        }
    }
    let engine = root.path().join("crates/gal-engine/src");
    fs::create_dir_all(&engine).unwrap();
    fs::write(engine.join("lib.rs"), "pub mod embedded;\n").unwrap();
    fs::write(engine.join("embedded.rs"), "").unwrap();
    root
}

fn target(package: &str, kind: &str, name: &str) -> CargoTestTarget {
    CargoTestTarget {
        package: package.into(),
        kind: kind.into(),
        name: name.into(),
    }
}

/// A graph of gal-cli with the targets of the registry, a dependency `lib-k`, and gal-engine.
fn graph(registry: &str, a_body: &str) -> CargoImpactGraph {
    let root = cli_tree(registry, a_body);
    let mut graph = CargoImpactGraph::default();
    let bin = target(PACKAGE, "bin", "gal");
    let lib_k = target("lib-k", "lib", "lib_k");
    let engine = target("gal-engine", "lib", "gal_engine");
    graph.targets.insert(bin.clone());
    graph.targets.insert(lib_k.clone());
    graph.targets.insert(engine.clone());
    for name in [
        "t_alpha",
        "t_beta",
        "t_none",
        "t_version",
        "t_unchecked",
        "t_unreg",
    ] {
        let test = target(PACKAGE, "test", name);
        graph.targets.insert(test.clone());
        graph
            .inputs
            .entry(format!("crates/cli/tests/{name}.rs"))
            .or_default()
            .insert(test);
    }
    graph.source_targets = graph.targets.clone();
    for input in [
        "crates/cli/src/dispatch_script/mod.rs",
        "crates/cli/src/main.rs",
        "crates/cli/src/commands/mod.rs",
        "crates/cli/src/commands/a.rs",
        "crates/cli/src/commands/b.rs",
        "crates/cli/src/commands/c.rs",
        "crates/cli/src/commands/support.rs",
        "crates/cli/src/commands/run_state/mod.rs",
        "crates/cli/src/gal/render.rs",
        "crates/cli/Cargo.toml",
    ] {
        graph
            .inputs
            .entry(input.into())
            .or_default()
            .insert(bin.clone());
    }
    graph
        .inputs
        .entry("crates/k/src/lib.rs".into())
        .or_default()
        .insert(lib_k);
    // The registry and the sources are read from the files, like the real graph does.
    graph
        .reverse
        .insert("lib-k".into(), BTreeSet::from([PACKAGE.into()]));
    graph
        .reverse
        .insert("gal-engine".into(), BTreeSet::from([PACKAGE.into()]));
    graph
        .manifests
        .insert(PACKAGE.into(), "crates/cli/Cargo.toml".into());
    graph
        .manifests
        .insert("gal-engine".into(), "crates/gal-engine/Cargo.toml".into());
    graph.cli = Some(CliReach::read(
        root.path(),
        "crates/cli",
        Some("crates/gal-engine"),
    ));
    for name in ["t_alpha", "t_beta", "t_none", "t_version", "t_unchecked"] {
        graph.cli_target_idents.insert(name.into(), BTreeSet::new());
        graph
            .cli_target_mentions
            .insert(name.into(), BTreeSet::new());
    }
    graph
}

fn names(selection: &CargoImpactSelection) -> Vec<String> {
    selection
        .required
        .keys()
        .filter(|t| t.kind == "test")
        .map(|t| t.name.clone())
        .collect()
}

fn select(graph: &CargoImpactGraph, change: &str, binary_tests: bool) -> CargoImpactSelection {
    select_cargo_impact_reaching(graph, graph, &[change.to_owned()], binary_tests)
}

#[test]
fn a_change_in_a_commands_module_selects_only_the_targets_of_its_own_subcommands() {
    let graph = graph(&registry(TARGETS, ""), "use crate::commands::c;");
    // c is a helper under commands/ that alpha's handler names. No subcommand has c as its handler.
    let selection = select(&graph, "crates/cli/src/commands/c.rs", true);
    assert_eq!(names(&selection), ["t_unchecked", "t_unreg"]);
    let (path, note) = selection
        .narrowed
        .iter()
        .find(|(_, note)| note.contains("t_alpha"))
        .unwrap();
    assert_eq!(path, "crates/cli/src/commands/c.rs");
    assert!(
        note.contains("t_beta") && note.contains("t_none") && note.contains("t_version"),
        "{note}"
    );
    assert!(note.contains("has module c as its handler"), "{note}");
    let reasons: Vec<&str> = selection
        .fallbacks
        .iter()
        .map(|(_, r)| r.as_str())
        .collect();
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("t_unreg is not in the registry")),
        "{reasons:?}"
    );
    assert!(
        reasons.iter().any(|r| r.contains("t_unchecked starts gal")),
        "{reasons:?}"
    );
}

/// A node outside commands/ handles no subcommand, so the handler modules that name it directly
/// are its only mapping. Break: if that edge went with the one-step part, nothing would be selected.
#[test]
fn a_change_in_a_gal_module_selects_the_targets_whose_handler_names_it() {
    let graph = graph(&registry(TARGETS, ""), "use crate::gal::render;");
    let selection = select(&graph, "crates/cli/src/gal/render.rs", true);
    // alpha's handler names gal::render. beta's does not.
    assert_eq!(names(&selection), ["t_alpha", "t_unchecked", "t_unreg"]);
    assert!(selection
        .kept
        .iter()
        .any(|(_, t, r)| t == "t_alpha" && r == "direct"));
    // A handler module that does not name it, and the tree with no such handler, select none.
    let none = graph_without_naming();
    assert_eq!(
        names(&select(&none, "crates/cli/src/gal/render.rs", true)),
        ["t_unchecked", "t_unreg"]
    );
}

fn graph_without_naming() -> CargoImpactGraph {
    graph(&registry(TARGETS, ""), "")
}

#[test]
fn a_change_in_one_handler_selects_only_its_own_targets() {
    let graph = graph(&registry(TARGETS, ""), "use crate::commands::c;");
    let selection = select(&graph, "crates/cli/src/commands/b.rs", true);
    assert_eq!(names(&selection), ["t_beta", "t_unchecked", "t_unreg"]);
    assert!(selection.required.keys().any(|t| t.kind == "bin"));
}

#[test]
fn task_mode_selects_the_targets_of_the_handler_module_itself() {
    let graph = graph(&registry(TARGETS, ""), "use crate::commands::c;");
    // a is the handler of alpha. c is a helper that no subcommand has as its handler.
    let selection = select(&graph, "crates/cli/src/commands/a.rs", false);
    assert_eq!(names(&selection), ["t_alpha", "t_unchecked", "t_unreg"]);
    let helper = select(&graph, "crates/cli/src/commands/c.rs", false);
    assert_eq!(names(&helper), ["t_unchecked", "t_unreg"]);
}

#[test]
fn a_file_that_routes_every_subcommand_selects_every_target_and_says_why() {
    let graph = graph(&registry(TARGETS, ""), "");
    for change in ["crates/cli/src/main.rs", "crates/cli/src/commands/mod.rs"] {
        let selection = select(&graph, change, true);
        assert_eq!(names(&selection).len(), 6, "{change}");
        assert!(selection.narrowed.is_empty());
        assert!(selection
            .fallbacks
            .iter()
            .any(|(_, r)| r.contains("routes every subcommand")));
    }
}

#[test]
fn a_registry_that_cannot_be_used_selects_every_target_and_says_why() {
    let mut graph = graph(&registry(TARGETS, ""), "");
    graph.cli = Some(Err("registry cannot be read: gone".into()));
    let selection = select(&graph, "crates/cli/src/commands/b.rs", true);
    assert_eq!(names(&selection).len(), 6);
    assert!(selection
        .fallbacks
        .iter()
        .any(|(_, r)| r.contains("registry cannot be read: gone")));
    // A tree without gal-cli information keeps the old rule.
    graph.cli = None;
    assert_eq!(
        names(&select(&graph, "crates/cli/src/commands/b.rs", true)).len(),
        6
    );
}

#[test]
fn a_registry_that_differs_between_the_trees_uses_the_union() {
    let base = graph(
        &registry(
            &TARGETS.replace(
                r#""t_none": {"subcommands": []"#,
                r#""t_none": {"subcommands": ["alpha"]"#,
            ),
            "",
        ),
        "",
    );
    let fin = graph(&registry(TARGETS, ""), "");
    let selection = select_cargo_impact_reaching(
        &base,
        &fin,
        &["crates/cli/src/commands/a.rs".to_owned()],
        true,
    );
    // In the base tree t_none started alpha, so it stays.
    assert_eq!(
        names(&selection),
        ["t_alpha", "t_none", "t_unchecked", "t_unreg"]
    );
}

#[test]
fn a_dependency_selects_the_targets_that_name_a_crate_it_changes() {
    let mut graph = graph(&registry(TARGETS, ""), "fn f() { lib_k::go(); }");
    // t_none starts nothing but its own source names lib_k.
    graph.cli_target_uses.insert(
        "t_none".into(),
        BTreeSet::from([("lib_k".to_owned(), "go".to_owned())]),
    );
    let selection = select(&graph, "crates/k/src/lib.rs", true);
    // alpha's module names lib_k. The binary stays, because its unit tests link lib_k.
    assert_eq!(
        names(&selection),
        ["t_alpha", "t_none", "t_unchecked", "t_unreg"]
    );
    assert!(selection.required.keys().any(|t| t.kind == "bin"));
    let (_, note) = &selection.narrowed[0];
    assert!(
        note.contains("t_beta") && note.contains("names the part of a crate that"),
        "{note}"
    );
}

#[test]
fn the_gal_core_plugin_tree_selects_the_embedded_readers_and_the_version_targets() {
    let mut graph = graph(
        &registry(TARGETS, r#""alpha""#),
        "fn f() { gal_engine::embedded::core(); }",
    );
    // Both build scripts declare plugins/gal-core. gal-cli only to stamp the version.
    let tests: Vec<CargoTestTarget> = graph
        .targets
        .iter()
        .filter(|t| t.package == PACKAGE)
        .cloned()
        .collect();
    for test in tests {
        graph
            .inputs
            .entry("plugins/gal-core".into())
            .or_default()
            .insert(test.clone());
        graph
            .build_declared
            .insert(("plugins/gal-core".into(), test));
    }
    let engine = target("gal-engine", "lib", "gal_engine");
    graph
        .inputs
        .entry("plugins/gal-core".into())
        .or_default()
        .insert(engine);
    // One target reads the tree at run time, which only its source text shows.
    graph.cli_target_mentions.insert(
        "t_none".into(),
        BTreeSet::from(["plugins/gal-core".to_owned()]),
    );
    let selection = select(&graph, "plugins/gal-core/commands/x.md", true);
    // alpha reads the embedded core, t_version registers the version output, t_none mentions it.
    assert_eq!(
        names(&selection),
        ["t_alpha", "t_none", "t_unchecked", "t_unreg", "t_version"]
    );
    assert!(selection.required.keys().any(|t| t.package == "gal-engine"));
    let (_, note) = &selection.narrowed[0];
    assert!(
        note.contains("t_beta") && note.contains("reads plugins/gal-core"),
        "{note}"
    );
}

#[test]
fn a_file_that_a_dependency_and_one_test_target_read_does_not_select_every_target() {
    let mut graph = graph(&registry(TARGETS, ""), "fn f() { lib_k::go(); }");
    // One file is an input of the dependency library and of one gal-cli test target.
    let owners = graph.inputs.entry("shared/data.md".into()).or_default();
    owners.insert(target("lib-k", "lib", "lib_k"));
    owners.insert(target(PACKAGE, "test", "t_none"));
    let selection = select(&graph, "shared/data.md", true);
    // t_none owns the file. t_alpha names lib_k through its handler. The rest stay out.
    assert_eq!(
        names(&selection),
        ["t_alpha", "t_none", "t_unchecked", "t_unreg"]
    );
    assert!(selection
        .kept
        .iter()
        .any(|(_, t, r)| t == "t_none" && r == "direct owner"));
    assert!(selection
        .kept
        .iter()
        .any(|(_, t, r)| t == "t_alpha" && r == "direct: names lib_k"));
}

#[test]
fn a_gal_core_file_selects_the_target_that_reads_it_and_not_one_that_reads_another_file() {
    let mut graph = graph(&registry(TARGETS, ""), "");
    let tests: Vec<CargoTestTarget> = graph
        .targets
        .iter()
        .filter(|t| t.package == PACKAGE && t.kind == "test")
        .cloned()
        .collect();
    for test in tests {
        graph
            .inputs
            .entry("plugins/gal-core".into())
            .or_default()
            .insert(test.clone());
        graph
            .build_declared
            .insert(("plugins/gal-core".into(), test));
    }
    graph.cli_target_mentions.insert(
        "t_alpha".into(),
        BTreeSet::from(["plugins/gal-core/commands/x.md".to_owned()]),
    );
    graph.cli_target_mentions.insert(
        "t_beta".into(),
        BTreeSet::from(["plugins/gal-core/agents/y.md".to_owned()]),
    );
    graph.cli_target_mentions.insert(
        "t_none".into(),
        BTreeSet::from(["plugins/gal-core/commands".to_owned()]),
    );
    let selection = select(&graph, "plugins/gal-core/commands/x.md", true);
    // t_alpha names the file, t_none names its directory, t_version registers --version, which
    // carries the stamp of the whole tree. t_beta names another file.
    assert_eq!(
        names(&selection),
        ["t_alpha", "t_none", "t_unchecked", "t_unreg", "t_version"]
    );
    let (_, note) = &selection.narrowed[0];
    assert!(
        note.contains("t_beta") && !note.contains("t_version"),
        "{note}"
    );
    // A change to a directory that holds the file that a target names selects that target.
    let selection = select(&graph, "plugins/gal-core/agents", true);
    assert_eq!(
        names(&selection),
        ["t_beta", "t_unchecked", "t_unreg", "t_version"]
    );
}

#[test]
fn a_name_in_the_source_is_read_as_a_path_that_it_covers() {
    let root = "plugins/gal-core";
    let text = r#"let a = "plugins/gal-core/commands/x.md"; let b = format!("plugins/gal-core/agents/{name}.md");"#;
    assert_eq!(
        path_mentions(text, root),
        BTreeSet::from([
            "plugins/gal-core/agents".to_owned(),
            "plugins/gal-core/commands/x.md".to_owned()
        ])
    );
    // A path written one segment at a time names the whole root.
    let pieces = r#"root.join("plugins").join("gal-core").join(name)"#;
    assert_eq!(
        path_mentions(pieces, root),
        BTreeSet::from([root.to_owned()])
    );
    // A longer directory name is not a mention.
    assert!(path_mentions("\"plugins/gal-core-old/x\"", root).is_empty());
    assert!(mention_covers(
        "plugins/gal-core/commands",
        "plugins/gal-core/commands/x.md"
    ));
    assert!(mention_covers(
        "plugins/gal-core/commands/x.md",
        "plugins/gal-core"
    ));
    assert!(!mention_covers(
        "plugins/gal-core/agents/y.md",
        "plugins/gal-core/commands/x.md"
    ));
}

#[test]
fn a_change_in_a_top_level_module_selects_the_targets_whose_handlers_reach_it() {
    let graph = graph(
        &registry(TARGETS, ""),
        "fn f() { crate::dispatch_script::go(); }",
    );
    let selection = select(&graph, "crates/cli/src/dispatch_script/mod.rs", true);
    // alpha's module names the module. beta, none and version do not.
    assert_eq!(names(&selection), ["t_alpha", "t_unchecked", "t_unreg"]);
    let (_, note) = &selection.narrowed[0];
    assert!(
        note.contains("t_beta") && note.contains("module crate::dispatch_script as its handler"),
        "{note}"
    );
    // The routing file stays a fallback.
    let routed = select(&graph, "crates/cli/src/main.rs", true);
    assert_eq!(names(&routed).len(), 6);
}

#[test]
fn a_test_file_of_the_crate_is_decided_by_its_own_owners_only() {
    let graph = graph(&registry(TARGETS, ""), "");
    let selection = select(&graph, "crates/cli/tests/t_beta.rs", true);
    assert_eq!(names(&selection), ["t_beta"]);
    assert!(selection.narrowed.is_empty() && selection.fallbacks.is_empty());
}

#[test]
fn a_manifest_change_of_the_cli_package_selects_every_target() {
    let graph = graph(&registry(TARGETS, ""), "");
    let selection = select(&graph, "crates/cli/Cargo.toml", true);
    assert_eq!(names(&selection).len(), 6);
}

fn with_crate_inputs(graph: &mut CargoImpactGraph) {
    let lib_k = target("lib-k", "lib", "lib_k");
    let pipeline = target("pipeline", "lib", "pipeline");
    graph.targets.insert(pipeline.clone());
    graph.source_targets.insert(pipeline.clone());
    for input in ["x", "y"] {
        graph
            .inputs
            .entry(format!("crates/lib-k/src/{input}.rs"))
            .or_default()
            .insert(lib_k.clone());
    }
    graph
        .inputs
        .entry("crates/lib-k/src/lib.rs".into())
        .or_default()
        .insert(lib_k);
    for input in ["support", "receipt"] {
        graph
            .inputs
            .entry(format!("crates/pipeline/src/{input}.rs"))
            .or_default()
            .insert(pipeline.clone());
    }
    graph
        .reverse
        .insert("pipeline".into(), BTreeSet::from([PACKAGE.into()]));
}

fn uses(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    pairs
        .iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

/// Clause 3: a change in a top-level module of a crate selects the targets that name that module.
/// Break: if the rule followed the whole crate again, t_none would be selected for x.rs.
#[test]
fn a_change_in_one_module_of_a_crate_selects_only_the_targets_that_name_that_module() {
    let mut graph = graph(&registry(TARGETS, ""), "fn f() { lib_k::x::go(); }");
    with_crate_inputs(&mut graph);
    graph
        .cli_target_uses
        .insert("t_none".into(), uses(&[("lib_k", "y")]));
    let x = select(&graph, "crates/lib-k/src/x.rs", true);
    // alpha's handler names lib_k::x. t_none's own source names lib_k::y.
    assert_eq!(names(&x), ["t_alpha", "t_unchecked", "t_unreg"]);
    assert!(x
        .kept
        .iter()
        .any(|(_, t, r)| t == "t_alpha" && r == "direct: names lib_k::x"));
    let y = select(&graph, "crates/lib-k/src/y.rs", true);
    assert_eq!(names(&y), ["t_none", "t_unchecked", "t_unreg"]);
    // lib.rs counts as the whole crate.
    let lib = select(&graph, "crates/lib-k/src/lib.rs", true);
    assert_eq!(names(&lib), ["t_alpha", "t_none", "t_unchecked", "t_unreg"]);
    // A glob over the crate names every module of it.
    graph
        .cli_target_uses
        .insert("t_beta".into(), uses(&[("lib_k", "*")]));
    assert!(names(&select(&graph, "crates/lib-k/src/x.rs", true)).contains(&"t_beta".to_owned()));
}

/// Clause 4: each entry of the shared base selects every target and writes the reason.
#[test]
fn a_change_in_the_shared_base_selects_every_target_and_says_why() {
    let mut graph = graph(&registry(TARGETS, ""), "");
    with_crate_inputs(&mut graph);
    for change in [
        "crates/pipeline/src/support.rs",
        "crates/pipeline/src/receipt.rs",
        "crates/cli/src/commands/support.rs",
        "crates/cli/src/commands/run_state/mod.rs",
    ] {
        let selection = select(&graph, change, true);
        assert_eq!(names(&selection).len(), 6, "{change}");
        assert!(selection.narrowed.is_empty(), "{change}");
        assert!(
            selection
                .kept
                .iter()
                .any(|(c, t, r)| c == change && t == "t_beta" && r.contains("shared base")),
            "{change}: {:?}",
            selection.kept
        );
    }
    // The routing files and the manifest select every target through the unbounded fallback.
    for change in [
        "crates/cli/src/main.rs",
        "crates/cli/src/commands/mod.rs",
        "crates/cli/Cargo.toml",
    ] {
        assert_eq!(names(&select(&graph, change, true)).len(), 6, "{change}");
    }
}

/// Clause 5: only a handler module that itself calls an embedded reader reads the embedded core.
/// Break: if the reach set were used again, t_beta would be selected, because b names a.
#[test]
fn the_embedded_clause_reads_direct_callers_and_not_the_reach_set() {
    let mut graph = graph(
        &registry(TARGETS, r#""alpha""#),
        "fn f() { gal_engine::embedded::core(); }",
    );
    let tests: Vec<CargoTestTarget> = graph
        .targets
        .iter()
        .filter(|t| t.package == PACKAGE && t.kind == "test")
        .cloned()
        .collect();
    for test in tests {
        graph
            .inputs
            .entry("plugins/gal-core".into())
            .or_default()
            .insert(test.clone());
        graph
            .build_declared
            .insert(("plugins/gal-core".into(), test));
    }
    graph
        .inputs
        .entry("plugins/gal-core".into())
        .or_default()
        .insert(target("gal-engine", "lib", "gal_engine"));
    // Rebuild the CLI graph with beta's handler naming alpha's module.
    let root = cli_tree(
        &registry(TARGETS, r#""alpha""#),
        "fn f() { gal_engine::embedded::core(); }",
    );
    fs::write(
        root.path().join("crates/cli/src/commands/b.rs"),
        "use crate::commands::a;",
    )
    .unwrap();
    graph.cli = Some(CliReach::read(
        root.path(),
        "crates/cli",
        Some("crates/gal-engine"),
    ));
    let selection = select(&graph, "plugins/gal-core/commands/x.md", true);
    assert!(names(&selection).contains(&"t_alpha".to_owned()));
    assert!(!names(&selection).contains(&"t_beta".to_owned()));
}

/// The graph of this repository, read the way the selection reads it.
fn real_graph() -> CargoImpactGraph {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = std::process::Command::new("cargo")
        .current_dir(&root)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output()
        .expect("cargo metadata");
    assert!(output.status.success());
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let workspace = PathBuf::from(metadata["workspace_root"].as_str().unwrap());
    let mut graph = cargo_impact_graph(&workspace, &metadata).unwrap();
    // The declarations that the two build scripts print, which the real flow reads from a build.
    let mut declared = |package: &str, directory: &str, lines: &[&str]| {
        let output: String = lines
            .iter()
            .map(|l| {
                format!(
                    "cargo:rerun-if-changed={l}
"
                )
            })
            .collect();
        add_build_script_inputs(
            &mut graph,
            &workspace,
            package,
            &workspace.join(directory),
            &output,
        )
        .unwrap();
    };
    declared(
        "gal-cli",
        "crates/cli",
        &[
            "../../crates",
            "../../plugins/gal-core",
            "../../Cargo.toml",
            "../../Cargo.lock",
        ],
    );
    declared(
        "gal-engine",
        "crates/gal-engine",
        &["../../plugins/gal-core"],
    );
    graph
}

fn cli_test_targets(graph: &CargoImpactGraph) -> usize {
    graph
        .targets
        .iter()
        .filter(|t| t.package == PACKAGE && t.kind == "test")
        .count()
}

/// A change in one top module selects fewer targets than the 42 and every target that the
/// registry lists for a subcommand of that module.
#[test]
fn a_change_in_one_real_module_selects_every_registered_target_and_fewer_than_all() {
    let graph = real_graph();
    let all = cli_test_targets(&graph);
    assert!(all >= 42, "{all}");
    let selection = select(&graph, "crates/cli/src/commands/pipeline_clean.rs", true);
    let chosen = names(&selection);
    let Some(Ok(cli)) = &graph.cli else {
        panic!(
            "the real registry must read: {:?}",
            graph.cli.as_ref().map(|r| r.as_ref().err())
        )
    };
    for (name, entry) in &cli.registry.targets {
        if entry.subcommands.contains("pipeline-clean") {
            assert!(
                chosen.contains(name),
                "{name} registers pipeline-clean but is not selected"
            );
        }
    }
    assert!(chosen.len() < all, "{} of {all}", chosen.len());
    assert!(!selection.narrowed.is_empty());
}

/// Prints how many gal-cli test targets some changes select. Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn measure_the_real_selection() {
    let graph = real_graph();
    let all = cli_test_targets(&graph);
    for (target, tokens) in &graph.cli_target_mentions {
        if !tokens.is_empty() {
            println!("MENTION {target}: {tokens:?}");
        }
    }
    for change in [
        "crates/cli/src/commands/pipeline_clean.rs",
        "crates/cli/src/commands/restore.rs",
        "crates/cli/src/commands/finalize_check.rs",
        "crates/cli/src/commands/run_state/observation.rs",
        "crates/cli/src/gal/render.rs",
        "crates/cli/src/main.rs",
        "crates/pipeline/src/coordinator.rs",
        "crates/test-engine/src/run.rs",
        "crates/gal-foundation/src/config.rs",
        "crates/gal-engine/src/render/mod.rs",
        "plugins/gal-core/commands/gal/SKILL.template.md",
        "Cargo.lock",
    ] {
        for binary_tests in [true, false] {
            let selection = select(&graph, change, binary_tests);
            if change.starts_with("plugins/") && binary_tests {
                for (_, target, reason) in &selection.kept {
                    println!("  KEPT {target}: {reason}");
                }
            }
            if names(&selection).is_empty() {
                println!("{change}: issues {:?}", selection.issues);
            }
            let cli_only = selection
                .required
                .keys()
                .filter(|t| t.package == PACKAGE && t.kind == "test")
                .count();
            println!(
                "{change} binary_tests={binary_tests}: gal-cli {cli_only} of {all}; narrowed {}; fallbacks {}",
                selection.narrowed.len(),
                selection.fallbacks.len()
            );
        }
    }
}

/// The graph of a revision of this repository, extracted to `directory`.
fn revision_graph(repository: &Path, revision: &str, directory: &Path) -> CargoImpactGraph {
    std::fs::create_dir_all(directory).unwrap();
    let archive = std::process::Command::new("git")
        .current_dir(repository)
        .args(["archive", "--format=tar", revision])
        .output()
        .unwrap();
    assert!(archive.status.success(), "git archive {revision}");
    let mut tar = std::process::Command::new("tar")
        .current_dir(directory)
        .args(["-x", "-f", "-"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut tar.stdin.take().unwrap(), &archive.stdout).unwrap();
    assert!(tar.wait().unwrap().success());
    // A replay of a revision that predates the registry reads the current one.
    let registry = directory.join("crates/cli/tests/command-families.json");
    if !registry.exists() {
        std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
        std::fs::copy(
            repository.join("crates/cli/tests/command-families.json"),
            &registry,
        )
        .unwrap();
    }
    let output = std::process::Command::new("cargo")
        .current_dir(directory)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "cargo metadata {revision}");
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let workspace = PathBuf::from(metadata["workspace_root"].as_str().unwrap());
    let mut graph = cargo_impact_graph(&workspace, &metadata).unwrap();
    let mut declared = |package: &str, dir: &str, lines: &[&str]| {
        let output: String = lines
            .iter()
            .map(|l| format!("cargo:rerun-if-changed={l}\n"))
            .collect();
        add_build_script_inputs(
            &mut graph,
            &workspace,
            package,
            &workspace.join(dir),
            &output,
        )
        .unwrap();
    };
    declared(
        "gal-cli",
        "crates/cli",
        &[
            "../../crates",
            "../../plugins/gal-core",
            "../../Cargo.toml",
            "../../Cargo.lock",
        ],
    );
    declared(
        "gal-engine",
        "crates/gal-engine",
        &["../../plugins/gal-core"],
    );
    graph
}

/// Reads `TP06_PAIRS` as `base..head` pairs separated by `;` and prints, for each
/// changed path, how many gal-cli test targets the old rule and the new rule select, and whether
/// the new rule selects every target that the registry says starts a subcommand reaching the path.
#[test]
#[ignore]
fn measure_landed_plans() {
    let Ok(pairs) = std::env::var("TP06_PAIRS") else {
        return;
    };
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = repository.join(std::env::var("TP06_DIR").unwrap_or_else(|_| ".dev/tp06".into()));
    for (index, pair) in pairs.split(';').enumerate() {
        let (base, head) = pair.split_once("..").unwrap();
        let base_graph = revision_graph(&repository, base, &scratch.join(format!("{index}-base")));
        let head_graph = revision_graph(&repository, head, &scratch.join(format!("{index}-head")));
        let diff = std::process::Command::new("git")
            .current_dir(&repository)
            .args(["diff", "--name-only", base, head])
            .output()
            .unwrap();
        let changes: Vec<String> = String::from_utf8_lossy(&diff.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        let mut old_base = base_graph.clone();
        let mut old_head = head_graph.clone();
        old_base.cli = None;
        old_head.cli = None;
        let count = |selection: &CargoImpactSelection| {
            selection
                .required
                .keys()
                .filter(|t| t.package == PACKAGE && t.kind == "test")
                .count()
        };
        let old = select_cargo_impact_reaching(&old_base, &old_head, &changes, true);
        let new = select_cargo_impact_reaching(&base_graph, &head_graph, &changes, true);
        println!(
            "PLAN {pair}: {} changed paths, gal-cli targets old {} new {}; narrowed {} fallbacks {}",
            changes.len(),
            count(&old),
            count(&new),
            new.narrowed.len(),
            new.fallbacks.len()
        );
        println!(
            "  units old {} new {}",
            target_units(&old, &[]).len(),
            target_units(&new, &[]).len()
        );
        let mut per_path: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
        for (path, _, reason) in &new.kept {
            *per_path.entry(path).or_default().entry(reason).or_default() += 1;
        }
        for change in &changes {
            if let Some(owners) = head_graph.inputs.get(change) {
                let names: Vec<String> = owners
                    .iter()
                    .map(|t| format!("{}:{}", t.kind, t.name))
                    .collect();
                println!("  INPUT {change}: {}", names.join(","));
            }
        }
        for (path, reasons) in &per_path {
            println!("  PATH {path}: {reasons:?}");
        }
        let mut by_target: BTreeMap<&str, BTreeMap<&str, BTreeSet<&str>>> = BTreeMap::new();
        for (path, target, reason) in &new.kept {
            by_target
                .entry(target)
                .or_default()
                .entry(reason)
                .or_default()
                .insert(path);
        }
        for (target, reasons) in &by_target {
            let text: Vec<String> = reasons
                .iter()
                .map(|(reason, paths)| format!("{reason} x{}", paths.len()))
                .collect();
            println!("  REASON {target}: {}", text.join(", "));
        }
        if std::env::var("TP06_NARROWED").is_ok() {
            for note in &new.narrowed {
                println!("  narrowed {}: {}", note.0, note.1);
            }
        }
        let Some(Ok(cli)) = &head_graph.cli else {
            continue;
        };
        for change in &changes {
            let single = select_cargo_impact_reaching(
                &base_graph,
                &head_graph,
                std::slice::from_ref(change),
                true,
            );
            let chosen: BTreeSet<_> = single.required.keys().map(|t| t.name.clone()).collect();
            if let crate::cli_reach::CliPath::Node(node) = cli.locate(change) {
                for (name, entry) in &cli.registry.targets {
                    let reaches = entry
                        .subcommands
                        .iter()
                        .filter_map(|s| cli.handler(s))
                        .any(|module| cli.reach(module).contains(&node));
                    if reaches {
                        assert!(
                            chosen.contains(name),
                            "{change}: {name} reaches {node} but is not selected"
                        );
                    }
                }
                println!(
                    "  sound {change}: gal-cli {} of {}",
                    count(&single),
                    old_head
                        .targets
                        .iter()
                        .filter(|t| t.package == PACKAGE && t.kind == "test")
                        .count()
                );
            }
        }
    }
}

fn bin_target() -> CargoTestTarget {
    target(PACKAGE, "bin", "gal")
}

fn bin_units(selection: &CargoImpactSelection) -> Vec<SelectionUnit> {
    target_units(selection, &[])
        .into_iter()
        .filter(|unit| unit.selector == "--bin gal")
        .collect()
}

#[test]
fn a_change_in_a_family_runs_only_the_bin_tests_under_that_family() {
    let graph = graph(&registry(TARGETS, ""), "use crate::gal::render;");
    let selection = select(&graph, "crates/cli/src/commands/b.rs", true);
    let units = bin_units(&selection);
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].filter.as_deref(), Some("commands::b::"));
    assert!(
        units[0].command.ends_with("commands::b::"),
        "{}",
        units[0].command
    );
    // The record shows the filter.
    assert_eq!(units[0].selection_unit_json()["filter"], "commands::b::");
    assert!(selection
        .narrowed
        .iter()
        .any(|(_, note)| note.contains("only the tests under commands::b::")));
    // Several families give one unit each. Modules outside commands/ use their own path.
    let many = select_cargo_impact_reaching(
        &graph,
        &graph,
        &[
            "crates/cli/src/commands/a.rs".to_owned(),
            "crates/cli/src/gal/render.rs".to_owned(),
            "crates/cli/src/dispatch_script/mod.rs".to_owned(),
        ],
        true,
    );
    let filters: Vec<Option<String>> = bin_units(&many).into_iter().map(|u| u.filter).collect();
    assert_eq!(
        filters,
        [
            Some("commands::a::".to_owned()),
            Some("dispatch_script::".to_owned()),
            Some("gal::render::".to_owned()),
        ]
    );
    // The trailing separator keeps a family from matching a longer name.
    assert!(!"commands::dispatch_script::tests::x".contains(&module_filter("dispatch")));
    assert_eq!(module_filter("init_repo"), "init_repo::");
}

/// Each case that maps to no module runs the whole bin unit with no filter and writes the reason.
#[test]
fn a_change_that_maps_to_no_module_runs_the_whole_bin_unit_and_says_why() {
    let mut graph = graph(&registry(TARGETS, ""), "");
    with_crate_inputs(&mut graph);
    let all: Vec<CargoTestTarget> = graph
        .targets
        .iter()
        .filter(|t| t.package == PACKAGE)
        .cloned()
        .collect();
    for test in all {
        graph
            .inputs
            .entry("plugins/gal-core".into())
            .or_default()
            .insert(test.clone());
        graph
            .build_declared
            .insert(("plugins/gal-core".into(), test));
    }
    // The embedded core is also an input of the engine library, which the binary links.
    graph
        .inputs
        .entry("plugins/gal-core".into())
        .or_default()
        .insert(target("gal-engine", "lib", "gal_engine"));
    let cases: [(&[&str], &str); 6] = [
        (
            &["crates/cli/src/commands/support.rs"],
            "shared base module support",
        ),
        (&["crates/lib-k/src/x.rs"], "dependency"),
        (
            &["plugins/gal-core/commands/x.md"],
            "no module of the crate calls an embedded reader or names that crate",
        ),
        (&["crates/cli/src/main.rs"], "unbounded"),
        (&["crates/cli/Cargo.toml"], "changes how the crate is built"),
        // A mix that holds one such change.
        (
            &[
                "crates/cli/src/commands/a.rs",
                "crates/cli/src/commands/support.rs",
            ],
            "shared base module support",
        ),
    ];
    for (changes, reason) in cases {
        let changes: Vec<String> = changes.iter().map(|c| (*c).to_owned()).collect();
        let selection = select_cargo_impact_reaching(&graph, &graph, &changes, true);
        let units = bin_units(&selection);
        assert_eq!(units.len(), 1, "{changes:?}");
        assert_eq!(units[0].filter, None, "{changes:?}");
        assert!(
            units[0].reason.contains("No filter") && units[0].reason.contains(reason),
            "{changes:?}: {}",
            units[0].reason
        );
        assert!(
            selection.bin_whole.contains_key(&bin_target()),
            "{changes:?}"
        );
        assert!(
            selection
                .fallbacks
                .iter()
                .any(|(_, note)| note.contains("run without a filter") && note.contains(reason)),
            "{changes:?}"
        );
    }
    // A registry that cannot be used runs the whole unit too.
    let mut broken = graph.clone();
    broken.cli = Some(Err("registry cannot be read: gone".into()));
    let selection = select(&broken, "crates/cli/src/commands/b.rs", true);
    let units = bin_units(&selection);
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].filter, None);
    assert!(units[0].reason.contains("registry cannot be used"));
}

/// A graph where `plugins/gal-core` is a build input of every gal-cli target and an input of the
/// engine library, and module `a` calls an embedded reader. `root_edit` changes the source tree.
fn embedded_graph(root_edit: impl Fn(&Path)) -> CargoImpactGraph {
    let mut graph = graph(
        &registry(TARGETS, r#""alpha""#),
        "fn f() { gal_engine::embedded::core(); }",
    );
    let all: Vec<CargoTestTarget> = graph
        .targets
        .iter()
        .filter(|t| t.package == PACKAGE)
        .cloned()
        .collect();
    for test in all {
        graph
            .inputs
            .entry("plugins/gal-core".into())
            .or_default()
            .insert(test.clone());
        graph
            .build_declared
            .insert(("plugins/gal-core".into(), test));
    }
    graph
        .inputs
        .entry("plugins/gal-core".into())
        .or_default()
        .insert(target("gal-engine", "lib", "gal_engine"));
    let root = cli_tree(
        &registry(TARGETS, r#""alpha""#),
        "fn f() { gal_engine::embedded::core(); }",
    );
    root_edit(root.path());
    graph.cli = Some(CliReach::read(
        root.path(),
        "crates/cli",
        Some("crates/gal-engine"),
    ));
    graph
}

#[test]
fn a_plugins_change_runs_the_bin_tests_of_the_modules_that_call_an_embedded_reader() {
    let graph = embedded_graph(|_| {});
    let selection = select(&graph, "plugins/gal-core/commands/x.md", true);
    let units = bin_units(&selection);
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].filter.as_deref(), Some("commands::a::"));
    assert!(
        units[0].reason.contains("Filter: commands::a::"),
        "{}",
        units[0].reason
    );
    assert!(selection
        .narrowed
        .iter()
        .any(|(path, note)| path == "plugins/gal-core/commands/x.md"
            && note.contains("only the tests under commands::a::")));
    // A second caller gives a second filter, and the filters stay sorted.
    let two = embedded_graph(|root| {
        fs::write(
            root.join("crates/cli/src/commands/b.rs"),
            "fn g() { gal_engine::embedded::core(); }",
        )
        .unwrap();
    });
    let filters: Vec<Option<String>> =
        bin_units(&select(&two, "plugins/gal-core/commands/x.md", true))
            .into_iter()
            .map(|u| u.filter)
            .collect();
    assert_eq!(
        filters,
        [
            Some("commands::a::".to_owned()),
            Some("commands::b::".to_owned())
        ]
    );
}

#[test]
fn a_plugins_file_that_the_bin_includes_directly_runs_the_whole_bin() {
    let mut graph = embedded_graph(|_| {});
    // The sources of the binary include this file, so the binary is a direct owner of it.
    graph
        .inputs
        .entry("plugins/gal-core/templates/plan.md".into())
        .or_default()
        .insert(bin_target());
    let selection = select(&graph, "plugins/gal-core/templates/plan.md", true);
    let units = bin_units(&selection);
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].filter, None);
    assert!(
        units[0]
            .reason
            .contains("included by the sources of the binary"),
        "{}",
        units[0].reason
    );
    // A caller in the shared base also runs the whole bin.
    let shared = embedded_graph(|root| {
        fs::write(
            root.join("crates/cli/src/commands/support.rs"),
            "fn s() { gal_engine::embedded::core(); }",
        )
        .unwrap();
    });
    let units = bin_units(&select(&shared, "plugins/gal-core/commands/x.md", true));
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].filter, None);
    assert!(
        units[0]
            .reason
            .contains("the shared base module support uses it"),
        "{}",
        units[0].reason
    );
}

#[test]
fn a_plugins_file_that_projection_also_reads_adds_the_modules_that_name_projection() {
    let mut graph = embedded_graph(|root| {
        fs::create_dir_all(root.join("crates/projection/src")).unwrap();
        fs::write(root.join("crates/projection/src/lib.rs"), "pub fn go() {}").unwrap();
        fs::write(
            root.join("crates/cli/src/commands/c.rs"),
            "fn h() { projection::go(); }",
        )
        .unwrap();
    });
    let projection = target("projection", "lib", "projection");
    graph.targets.insert(projection.clone());
    graph.source_targets.insert(projection.clone());
    graph
        .inputs
        .entry("plugins/gal-core/workflows/y.md".into())
        .or_default()
        .insert(projection.clone());
    graph
        .inputs
        .entry("crates/projection/src/lib.rs".into())
        .or_default()
        .insert(projection);
    graph
        .reverse
        .insert("projection".into(), BTreeSet::from([PACKAGE.into()]));
    // The plugins file reaches the binary through gal-engine and projection. The filters are the
    // embedded callers and the modules that name projection.
    let selection = select(&graph, "plugins/gal-core/workflows/y.md", true);
    let filters: Vec<Option<String>> = bin_units(&selection)
        .into_iter()
        .map(|u| u.filter)
        .collect();
    assert_eq!(
        filters,
        [
            Some("commands::a::".to_owned()),
            Some("commands::c::".to_owned())
        ]
    );
    // A path in the projection crate itself is a crate path, and the whole bin runs.
    let units = bin_units(&select(&graph, "crates/projection/src/lib.rs", true));
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].filter, None);
    assert!(
        units[0].reason.contains("dependency or a plugin tree"),
        "{}",
        units[0].reason
    );
}

/// Deliberate breaks, each run once by hand: making `cmd_quickfix_hook` return an
/// error fails `quickfix_hook_cli`, and dropping "design-defect" from `is_stop_reason` in
/// `pipeline::stop_reason` fails `report_capture::all_stop_reasons_are_accepted...`. The rule
/// must select the target that failed.
#[test]
fn a_deliberate_break_selects_the_target_that_fails_in_the_real_tree() {
    let graph = real_graph();
    for (change, failing) in [
        (
            "crates/cli/src/commands/quickfix_hook.rs",
            "quickfix_hook_cli",
        ),
        ("crates/pipeline/src/stop_reason.rs", "report_capture"),
    ] {
        let selection = select(&graph, change, true);
        assert!(
            names(&selection).contains(&failing.to_owned()),
            "{change} must select {failing}: {:?}",
            names(&selection)
        );
    }
    // A file under commands/finalize_check/ belongs to the node of the finalize-check handler, so
    // the finalize_check target that starts that subcommand is selected in both modes.
    for binary_tests in [true, false] {
        let selection = select(
            &graph,
            "crates/cli/src/commands/finalize_check/selected_commands.rs",
            binary_tests,
        );
        assert!(
            names(&selection).contains(&"finalize_check".to_owned()),
            "binary_tests={binary_tests}: {:?}",
            names(&selection)
        );
    }
    // A break in the family also fails a bin unit test under `commands::quickfix_hook::`
    // (`arguments_require_host_and_stop`), and the bin unit carries that filter.
    let selection = select(&graph, "crates/cli/src/commands/quickfix_hook.rs", true);
    let units = bin_units(&selection);
    assert_eq!(units.len(), 1);
    assert_eq!(
        units[0].filter.as_deref(),
        Some("commands::quickfix_hook::")
    );
    // A break in `run_snapshot` of commands/marketplace_snapshot.rs, which renders the embedded
    // core, fails `commands::marketplace_snapshot::tests::snapshot_produces_tree_without_bin`. A
    // change under plugins/gal-core that only the embedded core carries selects that filter.
    let selection = select(&graph, "plugins/gal-core/conventions/token-budget.md", true);
    let filters: Vec<Option<String>> = bin_units(&selection)
        .into_iter()
        .map(|u| u.filter)
        .collect();
    assert!(
        filters.contains(&Some("commands::marketplace_snapshot::".to_owned())),
        "{filters:?}"
    );
}
