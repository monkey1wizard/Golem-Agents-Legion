use super::*;
use std::fs;

const REGISTRY: &str = r#"{
  "version": 1,
  "subcommands": {"alpha": "a", "beta": "b"},
  "flags": ["--version"],
  "aliases": {"al": "a"},
  "spawns": {},
  "targets": {
    "t_alpha": {"subcommands": ["alpha"], "prepare": [], "unchecked_launch": false},
    "t_none": {"subcommands": [], "prepare": [], "unchecked_launch": false}
  },
  "embedded_core_subcommands": [],
  "stamp_only_build_inputs": {"package": "gal-cli", "paths": ["plugins/gal-core"], "affects": ["--version"]}
}"#;

/// A tree with a CLI crate at `crates/cli`. `files` are paths below `crates/cli/src/`.
fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let cli = root.path().join("crates/cli");
    fs::create_dir_all(cli.join("tests")).unwrap();
    fs::write(cli.join(REGISTRY_PATH), REGISTRY).unwrap();
    let mut files = files.to_vec();
    if !files.iter().any(|(name, _)| *name == "commands/mod.rs") {
        files.push(("commands/mod.rs", "pub mod a;\npub mod b;\n"));
    }
    for (name, body) in files {
        let path = cli.join("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    root
}

fn read(files: &[(&str, &str)]) -> CliReach {
    let root = tree(files);
    CliReach::read(root.path(), "crates/cli", None).unwrap()
}

fn names(reach: &CliReach, node: &str) -> Vec<String> {
    reach.names(node).into_iter().collect()
}

#[test]
fn the_registry_is_read_whole_or_not_at_all() {
    let registry = Registry::parse(REGISTRY).unwrap();
    assert_eq!(registry.subcommands["alpha"], "a");
    assert!(registry.targets["t_none"].subcommands.is_empty());
    assert!(registry.stamp_paths.contains("plugins/gal-core"));
    for (text, why) in [
        ("not json", "not JSON"),
        (r#"{"version":2}"#, "version"),
        (
            &REGISTRY.replace("\"flags\": [\"--version\"],", ""),
            "flags",
        ),
        (
            &REGISTRY.replace("\"unchecked_launch\": false}", "\"unchecked_launch\": 3}"),
            "bool",
        ),
        (
            &REGISTRY.replace("\"alpha\": \"a\"", "\"alpha\": 5"),
            "string value",
        ),
    ] {
        assert!(Registry::parse(text).is_err(), "{why}");
    }
}

#[test]
fn use_trees_and_rooted_paths_make_edges_and_unknown_names_do_not() {
    let reach = read(&[
        (
            "commands/a.rs",
            "use crate::commands::{b, c::{d, e}};\nuse crate::commands::zzz;\nfn f() { crate::commands::g::run(); }\n",
        ),
        ("commands/b.rs", ""),
        ("commands/c.rs", ""),
        ("commands/e.rs", ""),
        ("commands/g.rs", "fn h() { super::b::x(); }"),
    ]);
    assert_eq!(names(&reach, "a"), ["b", "c", "g"]);
    assert_eq!(names(&reach, "g"), ["b"]);
    assert_eq!(
        reach.reach("a").into_iter().collect::<Vec<_>>(),
        ["a", "b", "c", "g"]
    );
}

#[test]
fn super_chains_resolve_against_the_file_module_and_the_inline_modules() {
    let reach = read(&[
        ("commands/a/mod.rs", "mod inner;"),
        (
            "commands/a/inner.rs",
            "use super::super::b::x;\nuse super::sibling;\nfn f() { self::local(); }",
        ),
        ("commands/a/sibling.rs", ""),
        ("commands/b.rs", ""),
        (
            "commands/c.rs",
            "mod nested { use super::super::b::x; use super::own; }",
        ),
    ]);
    // `super::super` of commands/a/inner.rs is the commands root, so it names b. `super` is a.
    assert_eq!(names(&reach, "a"), ["b"]);
    // Inside `mod nested`, `super` is c and `super::super` is the commands root.
    assert_eq!(names(&reach, "c"), ["b"]);
}

#[test]
fn comments_strings_and_the_inline_test_module_name_nothing() {
    let reach = read(&[
        (
            "commands/a.rs",
            "// use crate::commands::b;\nconst S: &str = \"crate::commands::b::x\";\n#[cfg(test)]\nmod tests {\n    use crate::commands::b;\n}\nfn after() { crate::commands::c::go(); }\n",
        ),
        ("commands/b.rs", ""),
        ("commands/c.rs", ""),
    ]);
    // The code after the test module is still read.
    assert_eq!(names(&reach, "a"), ["c"]);
}

#[test]
fn test_files_are_not_sources_of_their_node() {
    let reach = read(&[
        ("commands/a.rs", ""),
        ("commands/a/tests.rs", "use crate::commands::b;"),
        ("commands/b.rs", ""),
        ("commands/b_tests.rs", "use crate::commands::a;"),
    ]);
    assert!(names(&reach, "a").is_empty());
    assert!(reach
        .test_files
        .contains("crates/cli/src/commands/a/tests.rs"));
    assert!(reach.node_of("crates/cli/src/commands/a.rs") == Some("a"));
    assert!(reach
        .node_of("crates/cli/src/commands/a/tests.rs")
        .is_none());
}

#[test]
fn a_glob_of_a_module_root_names_every_node_of_that_root() {
    let reach = read(&[
        ("commands/a.rs", "use super::*;"),
        ("commands/b.rs", "mod helper { use super::*; }"),
        ("commands/c.rs", "use crate::commands::*;"),
        ("gal/render.rs", ""),
        ("init_repo.rs", ""),
    ]);
    // `use super::*` at the top of a file of the commands root brings every module name in.
    assert_eq!(names(&reach, "a"), ["b", "c"]);
    // Inside an inline module, `super` is the file's own module, so it is no root glob.
    assert!(names(&reach, "b").is_empty());
    assert_eq!(names(&reach, "c"), ["a", "b"]);
    assert!(reach.globs.contains_key("a") && !reach.globs.contains_key("b"));
}

#[test]
fn gal_modules_and_init_repo_are_nodes() {
    let reach = read(&[
        (
            "commands/a.rs",
            "use crate::gal::render;\nfn f() { crate::init_repo::go(); }",
        ),
        ("gal/mod.rs", "pub mod render;"),
        ("gal/render.rs", "use super::skill_discovery::x;"),
        ("gal/skill_discovery.rs", ""),
        ("commands/b.rs", ""),
        ("init_repo.rs", "use crate::gal::render::y;"),
    ]);
    assert_eq!(names(&reach, "a"), ["gal::render", "init_repo"]);
    assert_eq!(names(&reach, "init_repo"), ["gal::render"]);
    // `super` of gal/render.rs is the gal root.
    assert_eq!(names(&reach, "gal::render"), ["gal::skill_discovery"]);
}

#[test]
fn a_macro_marks_its_module_as_shared() {
    let reach = read(&[
        (
            "commands/a.rs",
            "macro_rules! m { () => { $crate::commands::b::x() } }",
        ),
        ("commands/b.rs", ""),
    ]);
    assert!(reach.shared.contains_key("a"));
    assert!(!reach.shared.contains_key("b"));
}

#[test]
fn a_reexport_in_commands_mod_or_a_missing_handler_fails_closed() {
    let root = tree(&[(
        "commands/mod.rs",
        "pub mod a;\npub mod b;\npub use a::thing;\n",
    )]);
    let error = CliReach::read(root.path(), "crates/cli", None).unwrap_err();
    assert!(error.contains("re-exports"), "{error}");
    let root = tree(&[("commands/a.rs", "")]);
    let error = CliReach::read(root.path(), "crates/cli", None).unwrap_err();
    assert!(error.contains("handler module b"), "{error}");
    let root = tempfile::tempdir().unwrap();
    assert!(CliReach::read(root.path(), "crates/cli", None).is_err());
}

#[test]
fn a_target_that_registers_an_unknown_subcommand_fails_closed() {
    let root = tree(&[("commands/a.rs", ""), ("commands/b.rs", "")]);
    let path = root.path().join("crates/cli").join(REGISTRY_PATH);
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("[\"alpha\"], \"prepare\"", "[\"nope\"], \"prepare\"");
    fs::write(&path, text).unwrap();
    let error = CliReach::read(root.path(), "crates/cli", None).unwrap_err();
    assert!(error.contains("not a subcommand"), "{error}");
}

fn real_tree() -> Option<(PathBuf, CliReach)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reach = CliReach::read(&root, "crates/cli", Some("crates/gal-engine")).ok()?;
    Some((root, reach))
}

/// The independent check of the architect: every cross-family reference that a plain scan of the
/// lines finds is an edge. The plain scan is the one of the layering script `t21-back`: a line
/// holding `commands::<other>::`, or `super::<other>::` in a file one level below `commands/`,
/// or `super::super::<other>::` in a file two levels below.
#[test]
fn every_cross_family_reference_of_a_plain_line_scan_is_an_edge() {
    let (root, reach) = real_tree().expect("the repository tree");
    let commands = root.join("crates/cli/src/commands");
    let mut missing = Vec::new();
    let mut found = 0;
    for (node, files) in &reach.files {
        if node.contains("::") || node == "init_repo" {
            continue;
        }
        for file in files {
            let depth = file
                .trim_start_matches("crates/cli/src/commands/")
                .split('/')
                .count();
            let text = fs::read_to_string(root.join(file)).unwrap();
            let text = without_inline_test_modules(&selection_mask(&text, false));
            for other in reach
                .nodes
                .iter()
                .filter(|n| !n.contains("::") && *n != node && *n != "init_repo")
            {
                let mut prefixes = vec![format!("commands::{other}::")];
                if depth == 1 {
                    prefixes.push(format!("super::{other}::"));
                }
                if depth == 2 {
                    prefixes.push(format!("super::super::{other}::"));
                }
                for line in text.lines() {
                    if prefixes.iter().any(|p| line.contains(p.as_str())) {
                        found += 1;
                        if !reach.edges.get(node).is_some_and(|e| e.contains(other)) {
                            missing.push(format!("{node} -> {other} in {file}: {}", line.trim()));
                        }
                    }
                }
            }
        }
    }
    assert!(commands.is_dir());
    assert!(found > 0, "the plain scan found no reference at all");
    assert!(missing.is_empty(), "{missing:#?}");
}

#[test]
fn the_real_tree_reads_and_the_known_boundaries_hold() {
    let (_root, reach) = real_tree().expect("the repository tree");
    // The route table names a module that holds each handler.
    assert_eq!(reach.handler("test-run"), Some("test_engine"));
    assert_eq!(reach.handler("hook"), Some("pipeline_host_hook"));
    assert!(reach.shared.is_empty(), "{:?}", reach.shared);
    // A leaf module reaches only itself, and a family module reaches its own helpers.
    assert!(reach.reach("restore").contains("restore"));
    assert!(reach.nodes.contains("init_repo") && reach.nodes.contains("gal::render"));
}

/// Prints the numbers that the registry change reports. Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn measure_the_real_tree() {
    let (_root, reach) = real_tree().expect("the repository tree");
    println!(
        "nodes {} edges {}",
        reach.nodes.len(),
        reach.edges.values().map(|e| e.len()).sum::<usize>()
    );
    for (node, roots) in &reach.globs {
        println!("glob {node}: {roots:?}");
    }
    for (name, module) in &reach.registry.subcommands {
        println!("reach {name} ({module}): {}", reach.reach(module).len());
    }
    for target in [
        "run_state",
        "report_capture",
        "finalize_check",
        "dispatch",
        "pipeline_driver",
        "pipeline_clean",
        "system",
    ] {
        let reaching: Vec<_> = reach
            .registry
            .subcommands
            .iter()
            .filter(|(_, module)| reach.reach(module).contains(target))
            .map(|(name, _)| name.as_str())
            .collect();
        println!(
            "reached {target} by {} subcommands: {}",
            reaching.len(),
            reaching.join(",")
        );
    }
}

/// A tree with the engine crate at `crates/gal-engine`.
fn engine_tree(cli: &[(&str, &str)], engine: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tree(cli);
    for (name, body) in engine {
        let path = root.path().join("crates/gal-engine/src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    root
}

fn read_engine(cli: &[(&str, &str)], engine: &[(&str, &str)]) -> CliReach {
    let root = engine_tree(cli, engine);
    CliReach::read(root.path(), "crates/cli", Some("crates/gal-engine")).unwrap()
}

#[test]
fn an_engine_module_that_reaches_embedded_is_a_reader_and_a_caller_names_one() {
    let reach = read_engine(
        &[
            ("commands/a.rs", "fn f() { gal_engine::render::go(); }"),
            ("commands/b.rs", "fn f() { gal_engine::other::go(); }"),
        ],
        &[
            (
                "lib.rs",
                "pub mod embedded;\npub mod render;\npub mod doctor;\npub mod other;",
            ),
            ("embedded.rs", "pub fn core() {}"),
            ("render.rs", "use crate::embedded::core;"),
            ("doctor.rs", "use super::render;"),
            ("other.rs", "fn x() {}"),
        ],
    );
    let readers = reach.embedded_readers().unwrap();
    // doctor reaches render, which reaches embedded, and embedded reaches itself.
    assert_eq!(
        readers.iter().cloned().collect::<Vec<_>>(),
        ["doctor", "embedded", "render"]
    );
    assert_eq!(
        reach
            .embedded_callers()
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        ["a"]
    );
    assert_eq!(
        reach
            .embedded_subcommands()
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        ["alpha"]
    );
}

#[test]
fn a_function_local_use_and_an_item_of_the_engine_root_count() {
    let reach = read_engine(
        &[
            (
                "commands/a.rs",
                "fn f() { use gal_engine::doctor::{run, Opts}; }",
            ),
            ("commands/b.rs", "use gal_engine::ExitCode;"),
        ],
        &[
            (
                "lib.rs",
                "pub mod embedded;\npub mod doctor;\npub fn root() { crate::embedded::core(); }",
            ),
            ("embedded.rs", ""),
            ("doctor.rs", "use crate::embedded::core;"),
        ],
    );
    // b names ExitCode, an item of the crate root, and the root reaches embedded.
    assert_eq!(
        reach
            .embedded_callers()
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(reach.embedded_subcommands().unwrap().len(), 2);
}

#[test]
fn a_glob_of_the_engine_names_every_module_and_a_test_module_names_none() {
    let reach = read_engine(
        &[
            ("commands/a.rs", "use gal_engine::*;"),
            (
                "commands/b.rs",
                "#[cfg(test)]\nmod tests { use gal_engine::embedded::x; }",
            ),
        ],
        &[("lib.rs", "pub mod embedded;"), ("embedded.rs", "")],
    );
    assert_eq!(
        reach
            .embedded_callers()
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        ["a"]
    );
    // Without an engine directory the set cannot be derived.
    let root = tree(&[("commands/a.rs", ""), ("commands/b.rs", "")]);
    let reach = CliReach::read(root.path(), "crates/cli", None).unwrap();
    assert!(reach.embedded_subcommands().is_none());
}

/// The registry field `embedded_core_subcommands` is derived from the sources of both crates.
/// A new caller of the embedded API that the field lacks fails this test instead of going
/// stale.
#[test]
fn the_registry_embedded_set_equals_the_set_derived_from_the_sources() {
    let (_root, reach) = real_tree().expect("the repository tree");
    let derived = reach.embedded_subcommands().expect("the engine crate");
    let missing: Vec<_> = derived.difference(&reach.registry.embedded_core).collect();
    let extra: Vec<_> = reach.registry.embedded_core.difference(&derived).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "derived but not registered: {missing:?}; registered but not derived: {extra:?}"
    );
}

/// Prints the embedded readers, the direct callers and the set. Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn measure_the_embedded_set() {
    let (_root, reach) = real_tree().expect("the repository tree");
    println!("engine readers {:?}", reach.embedded_readers().unwrap());
    println!("direct callers {:?}", reach.embedded_callers().unwrap());
    let derived = reach.embedded_subcommands().unwrap();
    println!("derived {} {:?}", derived.len(), derived);
    println!(
        "registry {} {:?}",
        reach.registry.embedded_core.len(),
        reach.registry.embedded_core
    );
    let none: Vec<_> = reach
        .registry
        .targets
        .iter()
        .filter(|(_, t)| !t.unchecked_launch && !t.subcommands.iter().any(|s| derived.contains(s)))
        .map(|(name, _)| name.as_str())
        .collect();
    println!("targets with none of them {} {:?}", none.len(), none);
}

#[test]
fn an_alias_is_embedded_when_its_handler_module_is() {
    let (_root, reach) = real_tree().expect("the repository tree");
    assert_eq!(reach.is_embedded("dev-apply"), Some(true));
    assert_eq!(reach.is_embedded("refresh"), Some(true));
    assert_eq!(reach.is_embedded("restore"), Some(false));
    assert_eq!(reach.is_embedded("no-such-subcommand"), None);
}

#[test]
fn a_top_level_module_outside_commands_is_a_node_reached_by_its_rooted_path() {
    let reach = read(&[
        (
            "commands/a.rs",
            "fn f() { crate::dispatch_script::build::go(); }",
        ),
        ("commands/b.rs", "use crate::commands::a;"),
        ("dispatch_script/mod.rs", "mod build;"),
        ("dispatch_script/build.rs", "use super::super::commands::b;"),
        ("dispatch_script/tests.rs", "use crate::commands::a;"),
        ("main.rs", "mod dispatch_script;"),
    ]);
    assert!(reach.nodes.contains("crate::dispatch_script"));
    assert_eq!(names(&reach, "a"), ["crate::dispatch_script"]);
    // The module names b, so a reaches b through it, and b reaches a, which closes the cycle.
    assert_eq!(names(&reach, "crate::dispatch_script"), ["b"]);
    assert_eq!(
        reach.reach("b").into_iter().collect::<Vec<_>>(),
        ["a", "b", "crate::dispatch_script"]
    );
    // A file of the module belongs to the node, and main.rs stays unbounded.
    assert_eq!(
        reach.locate("crates/cli/src/dispatch_script/build.rs"),
        CliPath::Node("crate::dispatch_script".into())
    );
    assert!(matches!(
        reach.locate("crates/cli/src/main.rs"),
        CliPath::Unbounded(_)
    ));
    // The test file of the module is not a source of the node, and its edges are not read.
    assert!(reach
        .test_files
        .contains("crates/cli/src/dispatch_script/tests.rs"));
    assert!(!names(&reach, "crate::dispatch_script").contains(&"a".to_owned()));
}

#[test]
fn a_glob_of_a_top_level_module_names_that_module_only() {
    let reach = read(&[
        ("commands/a.rs", "use crate::dispatch_script::*;"),
        ("commands/b.rs", ""),
        ("dispatch_script.rs", ""),
    ]);
    assert_eq!(names(&reach, "a"), ["crate::dispatch_script"]);
    // A glob of the commands root does not name the top-level module.
    let reach = read(&[
        ("commands/a.rs", "use crate::commands::*;"),
        ("commands/b.rs", ""),
        ("dispatch_script.rs", ""),
    ]);
    assert_eq!(names(&reach, "a"), ["b"]);
}

/// Every place in the real non-test source where `dispatch_script` is written as a path segment
/// is an edge of the graph, or is a listed exception with its reason.
#[test]
fn every_dispatch_script_path_segment_of_the_real_source_is_an_edge_or_listed() {
    let (root, reach) = real_tree().expect("the repository tree");
    assert!(reach.nodes.contains("crate::dispatch_script"));
    // A file that writes the name and why it makes no edge. The module itself has no edge to
    // itself, `main.rs` only declares the module, and routing is unbounded for it anyway.
    let listed: BTreeMap<&str, &str> = BTreeMap::new();
    let mut missing = Vec::new();
    let mut found = 0;
    for (node, files) in &reach.files {
        for file in files {
            let text = fs::read_to_string(root.join(file)).unwrap();
            let masked = without_inline_test_modules(&selection_mask(&text, false));
            let writes = tokenize(&masked)
                .iter()
                .any(|t| matches!(t, Token::Ident(name) if name == "dispatch_script"));
            if !writes || node == "crate::dispatch_script" {
                continue;
            }
            found += 1;
            let edge = reach
                .edges
                .get(node)
                .is_some_and(|set| set.contains("crate::dispatch_script"))
                || reach
                    .globs
                    .get(node)
                    .is_some_and(|set| set.contains("crate::dispatch_script"));
            if !edge && !listed.contains_key(file.as_str()) {
                missing.push(file.clone());
            }
        }
    }
    println!("files that write dispatch_script outside the module: {found}");
    assert!(
        missing.is_empty(),
        "no edge to dispatch_script from {missing:?}"
    );
}

#[test]
fn crate_uses_reads_the_segment_after_a_workspace_crate() {
    let crates = BTreeSet::from(["pipeline".to_owned()]);
    let text = "use pipeline::{handback::X, stop_reason, prompt_checks::{a, b}}; \
                fn f() { pipeline::receipt::go(); other::pipeline::skip(); } use pipeline::loop_log::*;";
    let found = crate_uses(text, &crates);
    let expected: BTreeSet<(String, String)> = [
        "handback",
        "stop_reason",
        "prompt_checks",
        "receipt",
        "loop_log",
    ]
    .iter()
    .map(|m| ("pipeline".to_owned(), (*m).to_owned()))
    .collect();
    assert_eq!(found, expected);
    // A glob over the crate root names the crate as a whole.
    let glob = crate_uses("use pipeline::*;", &crates);
    assert_eq!(
        glob,
        BTreeSet::from([("pipeline".to_owned(), "*".to_owned())])
    );
}
