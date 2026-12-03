#[path = "../src/commands/pipeline_execution.rs"]
mod pipeline_execution;

#[path = "../src/commands/cargo_test_commands.rs"]
mod cargo_test_commands;

fn select_impact_ok(
    base: &cargo_test_commands::CargoImpactGraph,
    final_graph: &cargo_test_commands::CargoImpactGraph,
    changes: &[String],
) -> cargo_test_commands::CargoImpactSelection {
    let selection = cargo_test_commands::select_cargo_impact(base, final_graph, changes);
    assert!(selection.issues.is_empty(), "{:?}", selection.issues);
    selection
}

fn select_impact_issues(
    base: &cargo_test_commands::CargoImpactGraph,
    final_graph: &cargo_test_commands::CargoImpactGraph,
    changes: &[String],
) -> Vec<String> {
    cargo_test_commands::select_cargo_impact(base, final_graph, changes).issues
}

#[path = "common/mod.rs"]
mod common;

use sha2::{Digest, Sha256};
use std::{fs, path::Path, thread, time::Instant};
use tempfile::TempDir;

#[test]
fn recovery_cli_rejects_unpaired_options_before_tester_dispatch() {
    let task = format!("{}-{:02}", 'T', 1);
    let repo = TempDir::new().unwrap();
    let prompt = repo.path().join(".dev/plans/example.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(&prompt, "# Plan\n").unwrap();
    for option in ["--recover-attempt", "--recovery-evidence"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
            .current_dir(repo.path())
            .args([
                "pipeline",
                ".dev/plans/example.prompt.md",
                "--task",
                &task,
                "--phase",
                "test",
                option,
                "fixture",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("must be paired"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!repo
            .path()
            .join(format!(".dev/pipeline/example/{task}/test.log"))
            .exists());
    }
}

const PHASE_FAILING_CASE: &str = "{ panic!(\"case failed\"); }";

/// A repo whose final commit changes two modules. With `failing`, the two declared cases fail.
fn engine_phase_fixture(failing: bool, versioned: bool) -> (TempDir, TempDir, String) {
    let task = format!("{}-{:02}", 'T', 1);
    let (repo, base) = selection_repo();
    let root = repo.path();
    let edit = |name: &str, from: &str, to: &str| {
        let path = root.join(name);
        fs::write(&path, fs::read_to_string(&path).unwrap().replace(from, to)).unwrap();
    };
    edit("src/a.rs", "    1\n", "    2\n");
    edit("src/b.rs", "+ 1", "+ 2");
    if failing {
        for module in ["a", "b"] {
            let case = format!("{module}_case");
            edit(
                &format!("src/{module}.rs"),
                &format!("{} {case}() {{}}", "fn"),
                &format!("{} {case}() {PHASE_FAILING_CASE}", "fn"),
            );
        }
    }
    let head = precheck_commit(root, "final");
    fs::create_dir_all(root.join("plugins/gal-core/agents")).unwrap();
    fs::write(
        root.join("plugins/gal-core/agents/golem-tester.agent.md"),
        "---\nname: golem-tester\n---\n",
    )
    .unwrap();
    let exclude = root.join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, "plugins/\n.dev/pipeline/\ntarget/\n").unwrap();
    let contract = if versioned {
        "  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n"
    } else {
        ""
    };
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    fs::write(
        root.join(".dev/plans/alpha.prompt.md"),
        format!(
            "# Plan\n\n## Tasks\n- [ ] {task} — phase fixture.\n  - **Files**: `src/a.rs`, `src/b.rs`\n{contract}  - **Acceptance**: `cargo test -p fixture --lib a::tests::a_case -- --exact` and `cargo test -p fixture --lib b::tests::b_case -- --exact`\n\n## Test Results\n\n## Review Results\n\n## Status\nTask Base Commit: {base}\nTask Final Commit: {head}\n"
        ),
    )
    .unwrap();
    let directory = root.join(".dev/pipeline/alpha");
    fs::create_dir_all(directory.join(&task)).unwrap();
    fs::write(
        directory.join("preflight.receipt.md"),
        format!(
            "run_id: phase-run\nhost: claude\ndispatch_mode: host-subagent\nexecution_binding_sha256: {}\n",
            "f".repeat(64)
        ),
    )
    .unwrap();
    fs::write(
        directory.join(&task).join("fixture-implement.log"),
        format!("GAL-DISPATCH-LOG v1\nattempt_id: fixture-implement\ntimestamp_start: epoch+1s\ntimestamp_end: epoch+2s\nexecutor: host-subagent\nphase: implement\ntask_id: {task}\nterminal_state: completed\ntier: standard\n"),
    )
    .unwrap();
    (repo, TempDir::new().unwrap(), task)
}

fn engine_phase_run(root: &Path, home: &Path, task: &str) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .args([
            "pipeline",
            ".dev/plans/alpha.prompt.md",
            "--task",
            task,
            "--phase",
            "test",
            "--dispatch",
            "host-subagent",
        ])
        .env(
            "RUSTUP_HOME",
            std::env::var_os("RUSTUP_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| dirs::home_dir().unwrap().join(".rustup")),
        )
        .env(
            "CARGO_HOME",
            std::env::var_os("CARGO_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| dirs::home_dir().unwrap().join(".cargo")),
        )
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .unwrap()
}

fn engine_phase_record(text: &str) -> serde_json::Value {
    let path = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("TEST_RUN: "))
        .unwrap_or_else(|| panic!("no TEST_RUN line in {text}"));
    serde_json::from_str(&fs::read_to_string(path.trim()).unwrap()).unwrap()
}

fn engine_phase_spec(root: &Path, task: &str) -> String {
    let attempts = root.join(format!(".dev/pipeline/alpha/{task}/host-attempts"));
    let mut specs: Vec<_> = fs::read_dir(attempts)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".spec.md"))
        .collect();
    specs.sort();
    fs::read_to_string(specs.pop().expect("no TESTER spec was written")).unwrap()
}

/// The bullet lines under the allowlist heading of a dispatched spec.
fn spec_allowlist(spec: &str) -> Vec<&str> {
    spec.lines()
        .skip_while(|line| !line.starts_with("## Affected Files"))
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with("- "))
        .collect()
}

fn engine_phase_rewrite(root: &Path, from: &str, to: &str) {
    let path = root.join(".dev/plans/alpha.prompt.md");
    let prompt = fs::read_to_string(&path).unwrap();
    let rewritten = prompt.replace(from, to);
    assert_ne!(rewritten, prompt, "fixture prompt has no {from:?}");
    fs::write(path, rewritten).unwrap();
}

const PHASE_FILES_LINE: &str = "  - **Files**: `src/a.rs`, `src/b.rs`\n";

#[test]
fn canonical_execution_dispatched_allowlist_equals_the_files_paths() {
    let (repo, home, task) = engine_phase_fixture(false, false);
    let root = repo.path();
    engine_phase_rewrite(
        root,
        PHASE_FILES_LINE,
        &format!("{PHASE_FILES_LINE}  - **Change**: Mentions `src/narrative.rs`.\n"),
    );
    let output = engine_phase_run(root, home.path(), &task);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let spec = engine_phase_spec(root, &task);
    assert_eq!(
        spec_allowlist(&spec),
        ["- `src/a.rs`", "- `src/b.rs`"],
        "{spec}"
    );
}

#[test]
fn canonical_execution_missing_or_empty_files_refuses_the_dispatch() {
    for replacement in ["", "  - **Files**:\n"] {
        let (repo, home, task) = engine_phase_fixture(false, false);
        let root = repo.path();
        // A narrative path stays in the task block and must not stand in.
        engine_phase_rewrite(
            root,
            PHASE_FILES_LINE,
            &format!("{replacement}  - **Change**: Mentions `src/a.rs`.\n"),
        );
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
            .current_dir(root)
            .args([
                "pipeline",
                ".dev/plans/alpha.prompt.md",
                "--task",
                &task,
                "--phase",
                "implement",
                "--dispatch",
                "host-subagent",
            ])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{replacement:?}: {stderr}");
        assert!(
            stderr.contains(&format!("invalid Files field for {task}")),
            "{replacement:?}: {stderr}"
        );
        assert!(!root
            .join(format!(".dev/pipeline/alpha/{task}/host-attempts"))
            .exists());
    }
}

fn engine_phase_failed_run(versioned: bool) {
    let (repo, home, task) = engine_phase_fixture(true, versioned);
    let root = repo.path();
    let output = engine_phase_run(root, home.path(), &task);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("TEST_RUN: "), "{stderr}");
    let record = engine_phase_record(&stderr);
    let failed: Vec<_> = record["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|issue| issue["kind"] == "case-failed")
        .collect();
    assert!(failed.len() >= 2, "{record}");
    assert!(
        stderr.matches("case-failed").count() >= failed.len(),
        "{stderr}"
    );
    let directory = root.join(format!(".dev/pipeline/alpha/{task}"));
    assert!(!directory.join("host-attempts").exists());
    assert!(!directory.join("bounded-selection.current.json").exists());
    assert!(directory.join("test-run.current.json").is_file());
}

#[test]
fn test_engine_phase_issues_legacy_task_lists_every_failure_and_dispatches_no_tester() {
    engine_phase_failed_run(false);
}

#[test]
fn test_engine_phase_issues_versioned_task_lists_every_failure_and_dispatches_no_tester() {
    engine_phase_failed_run(true);
}

fn engine_phase_passed_run(versioned: bool) {
    let (repo, home, task) = engine_phase_fixture(false, versioned);
    let root = repo.path();
    let output = engine_phase_run(root, home.path(), &task);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let record = engine_phase_record(&stdout);
    assert!(record["issues"].as_array().unwrap().is_empty(), "{record}");
    let directory = root.join(format!(".dev/pipeline/alpha/{task}"));
    let pointer: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.join("test-run.current.json")).unwrap())
            .unwrap();
    assert_eq!(pointer["head"], record["head"]);
    assert_eq!(pointer["build_id"], record["build_id"]);
    let run_path = pointer["run"].as_str().unwrap();
    let spec = engine_phase_spec(root, &task);
    let block = spec
        .split("## Executed Acceptance Selection")
        .nth(1)
        .expect("no Executed Acceptance Selection block");
    assert!(
        block.contains(&format!("TEST_RUN: `{run_path}`")),
        "{block}"
    );
    assert!(block.contains("Summary: "), "{block}");
    let outside_spans: String = block.split('`').step_by(2).collect();
    assert!(!outside_spans.contains(';'), "{block}");
    let slot: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join(".dev/pipeline/alpha/test-slot.current.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(slot["slot"], record["slot"]);
    if versioned {
        assert!(block.contains("Bounded Selection: "), "{block}");
        let selection: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.join("bounded-selection.current.json")).unwrap(),
        )
        .unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.join(selection["manifest"].as_str().unwrap())).unwrap(),
        )
        .unwrap();
        let unit = &manifest["units"][0];
        let result = fs::read(unit["result"].as_str().unwrap()).unwrap();
        assert_eq!(
            unit["result_sha256"],
            format!("{:x}", Sha256::digest(&result))
        );
        let result: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(result["outcome"]["code"], 0);
    } else {
        assert!(!directory.join("bounded-selection.current.json").exists());
    }
}

#[test]
fn test_engine_phase_entry_evidence_legacy_spec_carries_the_run_record() {
    engine_phase_passed_run(false);
}

#[test]
fn test_engine_phase_entry_evidence_versioned_spec_carries_the_run_record() {
    engine_phase_passed_run(true);
}

#[test]
fn test_engine_phase_entry_evidence_standalone_run_writes_no_slot_pointer() {
    let (repo, _home, task) = engine_phase_fixture(false, false);
    let root = repo.path();
    let (code, record) = precheck_run(
        root,
        &[
            "--mode",
            "task",
            "--prompt",
            ".dev/plans/alpha.prompt.md",
            "--task",
            &task,
        ],
    );
    assert_eq!(code, Some(0), "{record}");
    assert!(!root
        .join(".dev/pipeline/alpha/test-slot.current.json")
        .exists());
    assert!(!root
        .join(format!(".dev/pipeline/alpha/{task}/test-run.current.json"))
        .exists());
}

#[test]
fn test_time_capacity_engine_results_record_every_unit_within_the_limit() {
    let (repo, home, task) = engine_phase_fixture(false, false);
    let output = engine_phase_run(repo.path(), home.path(), &task);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    let record = engine_phase_record(&stdout);
    let units = record["units"].as_array().unwrap();
    assert!(!units.is_empty(), "{record}");
    let mut last = None;
    for unit in units {
        assert_eq!(unit["status"], "passed", "{unit}");
        assert!(unit["elapsed_ms"].as_u64().unwrap() < 300_000, "{unit}");
        let sequence = unit["admission_seq"].as_u64().unwrap();
        assert!(last.is_none_or(|earlier| sequence > earlier), "{record}");
        last = Some(sequence);
    }
}

#[test]
fn test_time_capacity_engine_issue_list_keeps_running_the_other_units() {
    let (repo, home, task) = engine_phase_fixture(true, false);
    let output = engine_phase_run(repo.path(), home.path(), &task);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let record = engine_phase_record(&stderr);
    let units = record["units"].as_array().unwrap();
    let failed = units
        .iter()
        .filter(|unit| unit["status"] != "passed")
        .count();
    assert!(failed >= 2, "{record}");
    assert_eq!(
        record["issues"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|issue| issue["kind"] == "case-failed")
            .count(),
        failed,
        "{record}"
    );
}

#[test]
fn test_time_selection_cargo_snapshots_preserve_deleted_edges_and_target_ownership() {
    use cargo_test_commands::{
        baseline_units, cargo_impact_graph, check_declared_targets, declared_units, number_units,
        parse_acceptance, target_selector, target_units, SelectionUnit, UnitKind,
    };
    use std::collections::BTreeSet;
    use std::process::Command;
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=[\"core\",\"consumer\",\"unrelated\"]\nresolver=\"2\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("fixtures")).unwrap();
    fs::write(root.join("fixtures/shared.rs"), "pub fn shared() {}\n").unwrap();
    for name in ["core", "consumer", "unrelated"] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(root.join(name).join("Cargo.toml"), format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[features]\nselected=[]\n")).unwrap();
        fs::write(root.join(name).join("src/lib.rs"), "#[test] fn case() {}\n").unwrap();
    }
    fs::write(root.join("consumer/Cargo.toml"), "[package]\nname=\"consumer\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[build-dependencies]\ncore={path=\"../core\"}\n").unwrap();
    fs::write(root.join("consumer/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("consumer/src/other.rs"), "fn main() {}\n").unwrap();
    let manifest = fs::read_to_string(root.join("consumer/Cargo.toml")).unwrap();
    fs::write(
        root.join("consumer/Cargo.toml"),
        format!("{manifest}\n[[bin]]\nname=\"other\"\npath=\"src/other.rs\"\n"),
    )
    .unwrap();
    fs::write(root.join("core/src/lib.rs"), "#[path=\"../../fixtures/shared.rs\"] mod shared;\n#[test] fn case() { shared::shared(); }\n").unwrap();
    let metadata = || {
        let output = Command::new("cargo")
            .current_dir(root)
            .args([
                "metadata",
                "--offline",
                "--no-deps",
                "--format-version",
                "1",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let base = cargo_impact_graph(root, &metadata()).unwrap();
    fs::write(
        root.join("consumer/Cargo.toml"),
        fs::read_to_string(root.join("consumer/Cargo.toml"))
            .unwrap()
            .replace("[build-dependencies]\ncore={path=\"../core\"}\n", ""),
    )
    .unwrap();
    let final_graph = cargo_impact_graph(root, &metadata()).unwrap();
    for changed in ["core/src/lib.rs", "fixtures/shared.rs"] {
        let selection = select_impact_ok(&base, &final_graph, &[changed.into()]);
        let packages: BTreeSet<_> = selection
            .required
            .keys()
            .map(|target| target.package.as_str())
            .collect();
        assert_eq!(packages, BTreeSet::from(["core", "consumer"]), "{changed}");
        assert!(selection
            .required
            .values()
            .all(|reasons| reasons.contains(changed)));
    }
    let selection = select_impact_ok(&base, &final_graph, &["consumer/src/main.rs".into()]);
    assert_eq!(selection.required.len(), 1);
    assert_eq!(selection.required.keys().next().unwrap().name, "consumer");
    let wrong = parse_acceptance(&["cargo test -p consumer --bin other".into()]).unwrap();
    assert!(check_declared_targets(&wrong, &selection)
        .unwrap_err()
        .contains("wrong target"));
    let selection = select_impact_ok(&base, &final_graph, &["core/src/lib.rs".into()]);
    let commands = parse_acceptance(&["cargo test -p core --lib --features selected --profile dev case -- --exact --ignored --skip excluded".into()]).unwrap();
    check_declared_targets(&commands, &selection).unwrap();
    let (mut units, declared_issues) = declared_units(&commands);
    assert!(declared_issues.is_empty(), "{declared_issues:?}");
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].filter.as_deref(), Some("case"));
    assert_eq!(
        units[0].harness,
        ["--exact", "--ignored", "--skip", "excluded"]
    );
    assert!(units[0].exact() && units[0].ignored());
    units.extend(target_units(&selection, &commands));
    // The declared command runs only some cases, so its target also gets a unit of its own.
    let core: Vec<Option<&str>> = units
        .iter()
        .filter(|unit| unit.package.as_deref() == Some("core"))
        .map(|unit| unit.filter.as_deref())
        .collect();
    assert_eq!(core, [Some("case"), None]);
    assert_eq!(units.len(), selection.required.len() + 1);
    let unfiltered = parse_acceptance(&["cargo test -p core --lib".into()]).unwrap();
    let uncovered = target_units(&selection, &unfiltered);
    assert_eq!(uncovered.len(), selection.required.len() - 1);
    assert!(uncovered
        .iter()
        .all(|unit| unit.package.as_deref() != Some("core")));
    assert!(base.proc_macro_targets.is_empty() && final_graph.proc_macro_targets.is_empty());
    assert!(selection
        .required
        .keys()
        .all(|target| units.iter().any(|unit| {
            unit.package.as_deref() == Some(target.package.as_str())
                && unit.selector == target_selector(target)
        })));
    // Only the units of the declared package take its features.
    assert!(units.iter().skip(1).all(|unit| {
        unit.command.contains("--features") == (unit.package.as_deref() == Some("core"))
            && unit.command.contains("--profile dev")
    }));
    assert!(units.iter().all(|unit| !unit.selector.is_empty()));
    number_units(&mut units);
    assert_eq!(units[0].id, "unit-001");
    assert!(units
        .iter()
        .all(|unit| SelectionUnit::from_json(&unit.selection_unit_json()).as_ref() == Some(unit)));
    let (_, whole) = declared_units(&parse_acceptance(&["cargo test -p core".into()]).unwrap());
    assert_eq!(whole.len(), 1);
    assert!(cargo_test_commands::CargoImpactSelection::empty()
        .required
        .is_empty());
    let baseline = baseline_units(&commands, "abc123");
    assert_eq!(baseline[0].kind, UnitKind::Baseline);
    assert_eq!(baseline[0].bound_commit.as_deref(), Some("abc123"));
    let settings = select_impact_ok(&base, &final_graph, &[".cargo/config.toml".into()]);
    assert_eq!(settings.required.len(), final_graph.targets.len());
    let documents = select_impact_ok(&base, &final_graph, &["docs/guide.md".into()]);
    assert!(documents.required.is_empty());
    assert_eq!(documents.documents, ["docs/guide.md"]);
    for contract in ["AGENTS.md", "docs/structure/structure-map.ndjson"] {
        let selection = select_impact_ok(&base, &final_graph, &[contract.into()]);
        assert!(selection.required.is_empty(), "{contract}");
        assert_eq!(selection.documents, [contract]);
    }
    for unmapped in [
        "nested/NOTES.md",
        "docs-extra/guide.md",
        "tools/script.ndjson",
    ] {
        assert!(
            select_impact_issues(&base, &final_graph, &[unmapped.into()])
                .contains(&format!("unclassified-path: {unmapped}")),
            "{unmapped}"
        );
    }
    assert!(
        select_impact_issues(&base, &final_graph, &["unmapped.contract".into()])
            .contains(&"unclassified-path: unmapped.contract".to_owned())
    );
    assert!(parse_acceptance(&["cargo test -p core --unknown".into()]).is_err());
    let generate_lock = || {
        let output = Command::new("cargo")
            .current_dir(root)
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    generate_lock();
    let locked_base = cargo_impact_graph(root, &metadata()).unwrap();
    let manifest = root.join("unrelated/Cargo.toml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("0.1.0", "0.2.0"),
    )
    .unwrap();
    generate_lock();
    let locked_final = cargo_impact_graph(root, &metadata()).unwrap();
    let lock_selection = select_impact_ok(&locked_base, &locked_final, &["Cargo.lock".into()]);
    assert_eq!(
        lock_selection
            .required
            .keys()
            .map(|target| target.package.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["unrelated"])
    );
    let workspace_manifest = root.join("Cargo.toml");
    fs::write(
        &workspace_manifest,
        format!(
            "{}\n[profile.test]\nopt-level=1\n",
            fs::read_to_string(&workspace_manifest).unwrap()
        ),
    )
    .unwrap();
    let profile_final = cargo_impact_graph(root, &metadata()).unwrap();
    let profile_selection = select_impact_ok(&locked_final, &profile_final, &["Cargo.toml".into()]);
    assert_eq!(
        profile_selection.required.len(),
        profile_final.targets.len()
    );
}

#[test]
fn test_time_selection_observes_dynamic_cargo_build_script_inputs() {
    use cargo_test_commands::{add_build_script_inputs, cargo_impact_graph};
    use std::process::Command;
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("contracts")).unwrap();
    fs::write(root.join("contracts/schema.txt"), "contract\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"external-input\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), "#[test] fn contract_case() {}\n").unwrap();
    fs::write(root.join("build.rs"), "fn main() { let path = std::path::PathBuf::from(std::env::var(\"CARGO_MANIFEST_DIR\").unwrap()).join(\"contracts\"); println!(\"cargo:rerun-if-changed={}\", path.display()); }\n").unwrap();
    let metadata = Command::new("cargo")
        .current_dir(root)
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap();
    assert!(metadata.status.success());
    let mut graph =
        cargo_impact_graph(root, &serde_json::from_slice(&metadata.stdout).unwrap()).unwrap();
    assert!(!select_impact_issues(
        &Default::default(),
        &graph,
        &["contracts/schema.txt".into()]
    )
    .is_empty());
    let output = Command::new("cargo")
        .current_dir(root)
        .args([
            "check",
            "--offline",
            "--message-format=json",
            "--target-dir",
            "target",
            "--jobs",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let messages: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let build = messages
        .iter()
        .find(|message| message["reason"] == "build-script-executed")
        .unwrap();
    let declarations = cargo_test_commands::read_build_script_output(build).unwrap();
    add_build_script_inputs(&mut graph, root, "external-input", root, &declarations).unwrap();
    let selection = select_impact_ok(
        &Default::default(),
        &graph,
        &["contracts/schema.txt".into()],
    );
    assert_eq!(selection.required.len(), 1);
    assert_eq!(
        selection.required.keys().next().unwrap().package,
        "external-input"
    );
}

#[test]
fn task_commit_drift_is_accepted_only_at_test_when_task_files_are_unchanged() {
    use std::process::Command;
    for scenario in [
        "unrelated",
        "modified",
        "rename_from",
        "rename_to",
        "non_ancestor",
        "empty",
        "audit",
    ] {
        let repo = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "user.name", "test"]);
        fs::write(root.join("task.txt"), "task contents\n").unwrap();
        fs::write(root.join("other.txt"), "other contents\n").unwrap();
        let agents = root.join("plugins/gal-core/agents");
        fs::create_dir_all(&agents).unwrap();
        for role in ["tester", "auditor"] {
            fs::write(
                agents.join(format!("golem-{role}.agent.md")),
                format!("---\nname: golem-{role}\n---\n"),
            )
            .unwrap();
        }
        git(&["add", "."]);
        git(&["-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        match scenario {
            "modified" => fs::write(root.join("task.txt"), "changed\n").unwrap(),
            "rename_from" => {
                git(&["mv", "task.txt", "renamed.txt"]);
            }
            "rename_to" => {
                git(&["mv", "other.txt", "renamed.txt"]);
            }
            _ => fs::write(root.join("other.txt"), "changed\n").unwrap(),
        }
        git(&["add", "."]);
        git(&["-c", "commit.gpgsign=false", "commit", "-qm", "next"]);
        let next = git(&["rev-parse", "HEAD"]);
        let recorded = if scenario == "non_ancestor" {
            git(&["reset", "--hard", "-q", &base]);
            &next
        } else {
            &base
        };
        let task = format!("T-{:02}", 1);
        let files = match scenario {
            "empty" => "",
            "rename_to" => "`renamed.txt`",
            _ => "`task.txt`",
        };
        let prompt = root.join(".dev/plans/example.prompt.md");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        let original = format!("# Plan\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Files**: {files}\n  - Change: Fixture.\n  - Acceptance: Pass.\n\n## Status\n\nTask Base Commit: {base}\nTask Final Commit: {recorded}\n\n### Deviations\n\n| ID | Status | Description | Evidence |\n| --- | --- | --- | --- |\n\n## Test Results\n\n## Review Results\n");
        fs::write(&prompt, &original).unwrap();
        let phase = if scenario == "audit" { "audit" } else { "test" };
        let run = || {
            Command::new(env!("CARGO_BIN_EXE_gal"))
                .current_dir(root)
                .args([
                    "pipeline",
                    ".dev/plans/example.prompt.md",
                    "--task",
                    &task,
                    "--phase",
                    phase,
                    "--dispatch",
                    "host-subagent",
                ])
                .env("HOME", home.path())
                .env("USERPROFILE", home.path())
                .output()
                .unwrap()
        };
        let output = run();
        let actual = fs::read_to_string(&prompt).unwrap();
        if scenario == "unrelated" {
            assert!(
                actual.contains(&format!("Task Final Commit: {next}")),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(actual.contains(&format!("Task Base Commit: {base}")));
            assert_eq!(
                actual.matches("Accepted Task Final Commit drift").count(),
                1
            );
        } else {
            assert!(!output.status.success(), "{scenario}");
            assert_eq!(actual, original, "{scenario}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("Task Final Commit drift"),
                "{scenario}: {error}"
            );
            if scenario.starts_with("rename") || scenario == "modified" {
                assert!(
                    error.contains(if scenario == "rename_to" {
                        "renamed.txt"
                    } else {
                        "task.txt"
                    }),
                    "{error}"
                );
            }
            if scenario == "audit" {
                assert!(error.contains("--phase test"), "{error}");
                let again = run();
                assert!(!again.status.success());
                assert!(String::from_utf8_lossy(&again.stderr).contains("--phase test"));
                assert_eq!(fs::read_to_string(&prompt).unwrap(), original);
                assert!(!root
                    .join(".dev/pipeline/example")
                    .join(&task)
                    .join("audit.log")
                    .exists());
            }
        }
    }
}

fn check_legacy_routed_test_host_open(
    terminal: &str,
    same_head: bool,
    host: &str,
    guarded: bool,
    dirty: bool,
    handoff: bool,
    opens: bool,
) {
    use std::process::Command;
    let repo = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let root = repo.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "test"]);
    fs::write(root.join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    let lock = Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let agents = root.join("plugins/gal-core/agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(
        agents.join("golem-tester.agent.md"),
        "---\nname: golem-tester\n---\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(
        root.join("src/lib.rs"),
        format!("#[test]\n{} fixture_case() {{}}\n", "fn"),
    )
    .unwrap();
    git(&["add", "."]);
    git(&["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"]);
    let head = git(&["rev-parse", "HEAD"]);
    let short = git(&["rev-parse", "--short", "HEAD"]);
    let task_id = format!("T-{:02}", 1);
    let prompt = root.join(".dev/plans/example.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(&prompt, format!("# Plan\n\n## Tasks\n\n- [ ] {task_id} — Test fixture.\n  - **Files**: `example.txt`\n  - Change: Verify behavior.\n  - Acceptance: Pass.\n\n## Status\n\nTask Base Commit: {base}\nTask Final Commit: {head}\n\n## Test Results\n\n## Review Results\n")).unwrap();
    if handoff {
        let body = fs::read_to_string(&prompt).unwrap().replace("## Test Results", &format!("### Handoff Notes\n\n#### Retry Handoff — {task_id} / IMPLEMENT\n- Status: OPEN\n- Problem: repair\n- Next human step: repair\n\n## Test Results"));
        fs::write(&prompt, body).unwrap();
    }
    if dirty {
        fs::write(root.join("unrestored.txt"), "changed").unwrap();
    }
    let scope = root.join(".dev/pipeline/example");
    let task = scope.join(&task_id);
    fs::create_dir_all(&task).unwrap();
    let pin = format!(
        "run_id: run-1\nhost: {host}\ndispatch_mode: routed\nexecution_binding_sha256: {}\n",
        "a".repeat(64)
    );
    fs::write(scope.join("preflight.receipt.md"), &pin).unwrap();
    fs::write(task.join("implement.log"), format!("GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-01-01T00:00:00.000Z\nexecutor: agy\nphase: implement\ntask_id: {task_id}\nterminal_state: completed\ntier: standard\n---STDOUT---\n")).unwrap();
    fs::write(task.join("test.log"), format!("GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-01-02T00:00:00.000Z\nexecutor: agy\nphase: test\ntask_id: {task_id}\ngit_head: {}\nterminal_state: {terminal}\n---STDOUT---\n", if same_head { &short } else { "badhead" })).unwrap();
    if guarded {
        fs::write(scope.join("coordinator.json"), "{}\n").unwrap();
    }
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_gal"))
            .current_dir(root)
            .args([
                "pipeline",
                ".dev/plans/example.prompt.md",
                "--task",
                &task_id,
                "--phase",
                "test",
                "--dispatch",
                "host-subagent",
            ])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .output()
            .unwrap()
    };
    let first = run();
    assert_eq!(
        first.status.success(),
        opens,
        "terminal={terminal}, same_head={same_head}, host={host}, guarded={guarded}, dirty={dirty}, handoff={handoff}: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(
        fs::read_to_string(scope.join("preflight.receipt.md")).unwrap(),
        pin
    );
    if opens {
        let second = run();
        assert!(!second.status.success(), "second host OPEN succeeded");
    }
}

#[test]
fn legacy_routed_test_host_open_timeout_opens_once() {
    check_legacy_routed_test_host_open("timeout-midrun", true, "codex", false, false, false, true);
}

#[test]
fn legacy_routed_test_host_open_workdir_changed_opens_once() {
    check_legacy_routed_test_host_open("workdir-changed", true, "codex", false, false, false, true);
}

#[test]
fn legacy_routed_test_host_open_failed_is_refused() {
    check_legacy_routed_test_host_open("failed", true, "codex", false, false, false, false);
}

#[test]
fn legacy_routed_test_host_open_other_head_is_refused() {
    check_legacy_routed_test_host_open(
        "timeout-midrun",
        false,
        "codex",
        false,
        false,
        false,
        false,
    );
}

#[test]
fn legacy_routed_test_host_open_without_host_is_refused() {
    check_legacy_routed_test_host_open("timeout-midrun", true, "none", false, false, false, false);
}

#[test]
fn legacy_routed_test_host_open_guarded_is_refused() {
    check_legacy_routed_test_host_open("timeout-midrun", true, "codex", true, false, false, false);
}

#[test]
fn legacy_routed_test_host_open_dirty_workdir_is_refused() {
    check_legacy_routed_test_host_open("workdir-changed", true, "codex", false, true, false, false);
}

#[test]
fn legacy_routed_test_host_open_open_handoff_is_refused() {
    check_legacy_routed_test_host_open("timeout-midrun", true, "codex", false, false, true, false);
}

const FIXTURE_PACKAGE_CASE: &str = "cargo test -p fixture --lib tests::kept -- --exact";

/// Writes the root Cargo package that the test engine of the TEST entry builds, with its
/// lockfile. `members` joins further packages into the workspace.
fn write_fixture_package(root: &Path, members: &[&str]) {
    let workspace = if members.is_empty() {
        String::new()
    } else {
        format!("[workspace]\nmembers = {members:?}\n")
    };
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{workspace}"
        ),
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        format!(
            "#[cfg(test)]\nmod tests {{\n    #[test]\n    {} kept() {{}}\n}}\n",
            "fn"
        ),
    )
    .unwrap();
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
}

#[test]
fn local_workdir_observation_is_frozen() {
    use pipeline::report::{freeze_inputs, EvidenceMembership, EvidenceStore};
    use serde_json::json;
    use std::process::Command;

    for (scenario, terminal, exit_code) in [
        ("measured", "workdir-changed", 1),
        ("no-receipt", "no-receipt", 1),
        ("publication-failed", "completed", 0),
    ] {
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        let home = TempDir::new().unwrap();
        let config = home.path().join(".gal/config");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.json"),
            br#"{"executorRouting":{"executors":{"codex":"fixture-model"},"pipeline":{"TESTER":{"executor":"codex"}}}}"#,
        )
        .unwrap();
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        write_workdir_observation_executor(&bin);
        let path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();

        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        let agents = root.join("plugins/gal-core/agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("golem-tester.agent.md"),
            "---\nname: golem-tester\n---\n",
        )
        .unwrap();
        fs::write(root.join(".gitignore"), ".dev/pipeline/\n/target/\n").unwrap();
        write_fixture_package(root, &[]);
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ]);
        let head = git(&["rev-parse", "HEAD"]);
        let task = format!("T-{:02}", 1);
        let prompt_path = ".dev/plans/workdir-observation.prompt.md";
        fs::create_dir_all(root.join(".dev/plans")).unwrap();
        fs::write(root.join(prompt_path), format!("# Plan\n\n## Tasks\n\n- [ ] {task} — Verify fixture.\n  - **Files**: `changed.txt`\n  - Change: Fixture.\n  - **Acceptance**: `{FIXTURE_PACKAGE_CASE}`\n\n## Status\n\nTask Base Commit: {head}\nTask Final Commit: {head}\n\n## Test Results\n\n## Review Results\n")).unwrap();
        let scope = root.join(".dev/pipeline/workdir-observation");
        fs::create_dir_all(scope.join(&task)).unwrap();
        let run_id = "workdir-observation-run";
        fs::write(scope.join("preflight.receipt.md"), format!("run_id: {run_id}\nhost: none\ndispatch_mode: routed\nexecution_binding_sha256: {}\n", "a".repeat(64))).unwrap();
        let receipt = format!("### [{task}] 2026-11-18\nVerdict: PASS\nEvidence: Fixture completed.\nPipeline Evidence: {{\"schema_version\":1,\"executor_terminal_state\":\"completed\"}}\n");
        let receipt_source = home.path().join("receipt.md");
        fs::write(&receipt_source, &receipt).unwrap();
        let receipt_path = scope.join(&task).join(format!("{task}-test.receipt.md"));
        let common = root.join(".git");
        let evidence_dir = common.join("gal/evidence/v1").join(run_id).join("evidence");

        let mut command = Command::new(env!("CARGO_BIN_EXE_gal"));
        command.current_dir(root).args([
            "pipeline",
            prompt_path,
            "--task",
            &task,
            "--phase",
            "test",
        ]);
        if scenario == "measured" {
            command.args(["--executor", "codex"]);
        }
        let output = command
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("PATH", path)
            .env("OPENAI_API_KEY", "fixture-key")
            .env("OBSERVATION_SCENARIO", scenario)
            .env("OBSERVATION_RECEIPT_SOURCE", &receipt_source)
            .env("OBSERVATION_RECEIPT", &receipt_path)
            .env("OBSERVATION_EVIDENCE_DIR", &evidence_dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(exit_code),
            "{scenario}\n{stdout}\n{stderr}"
        );
        assert!(
            stdout.contains(&format!("state={terminal} ")),
            "{scenario}\n{stdout}\n{stderr}"
        );

        let frozen = freeze_inputs(&common, run_id).unwrap();
        let binding = frozen
            .records
            .iter()
            .find(|record| record.source_kind == "phase-binding")
            .unwrap();
        let attempt = binding.attempt_id.as_deref().unwrap();
        let event_id = format!("workdir-observation-{attempt}");
        assert_eq!(binding.content["expected_workdir_observation_version"], 1);
        assert_eq!(
            binding.content["evidence_refs"],
            json!([{"scope": run_id, "event_id": event_id}])
        );
        assert_eq!(binding.run_id, run_id);
        assert_eq!(binding.task_id.as_deref(), Some(task.as_str()));
        assert_eq!(binding.phase, "test");
        let observations: Vec<_> = frozen
            .records
            .iter()
            .filter(|record| record.source_kind == "workdir-observation")
            .collect();
        let phase = frozen
            .records
            .iter()
            .find(|record| record.source_kind == "phase")
            .unwrap();
        if scenario == "no-receipt" {
            assert!(!receipt_path.exists());
            assert_eq!(phase.content["raw_bytes"], json!([]));
        } else {
            assert_eq!(fs::read(receipt_path).unwrap(), receipt.as_bytes());
            assert_eq!(phase.content["raw_bytes"], json!(receipt.as_bytes()));
            assert_eq!(
                phase.content["fields"]["executor_terminal_state"],
                "completed"
            );
        }

        if scenario == "publication-failed" {
            assert!(
                stderr.contains("workdir observation publication failed"),
                "{stderr}"
            );
            assert!(observations.is_empty());
            assert!(evidence_dir
                .join(format!(".{event_id}.record.json.tmp"))
                .is_dir());
            assert!(!evidence_dir
                .join(format!("{event_id}.record.json"))
                .exists());
            let binding_only = TempDir::new().unwrap();
            EvidenceStore::open(binding_only.path())
                .unwrap()
                .publish(binding)
                .unwrap();
            let binding_only = freeze_inputs(binding_only.path(), run_id).unwrap();
            assert_eq!(
                binding_only.records.as_slice(),
                std::slice::from_ref(binding)
            );
            for input in [&frozen, &binding_only] {
                let gap = input
                    .missing_references
                    .iter()
                    .find(|gap| gap.reference == event_id)
                    .unwrap();
                assert_eq!(gap.source_scope, run_id);
                assert_eq!(gap.source_id, binding.event_id);
                assert_eq!(gap.reason, "evidence-unavailable");
            }
            continue;
        }

        let [observation] = observations.as_slice() else {
            panic!("expected one workdir observation for {scenario}: {observations:?}");
        };
        assert_eq!(observation.event_id, event_id);
        assert_eq!(observation.schema_version, 1);
        assert_eq!(observation.source_version, "1");
        assert_eq!(observation.run_id, binding.run_id);
        assert_eq!(observation.operation_id, binding.operation_id);
        assert_eq!(observation.task_id, binding.task_id);
        assert_eq!(observation.phase, binding.phase);
        assert_eq!(observation.attempt_id, binding.attempt_id);
        assert_eq!(observation.content["native_terminal_state"], terminal);
        assert!(frozen
            .scoped_evidence
            .iter()
            .any(|entry| entry.scope == run_id
                && entry.event_id == event_id
                && entry.membership == EvidenceMembership::Run));
        assert!(!frozen
            .missing_references
            .iter()
            .any(|gap| gap.reference == event_id));
        if scenario == "measured" {
            assert_eq!(observation.content["status"], "observed-change");
            assert_eq!(observation.content["changed_paths"], json!(["changed.txt"]));
            assert_eq!(
                observation.content["before_paths_sha256"],
                format!("{:x}", Sha256::digest(b"[]"))
            );
            assert_eq!(
                observation.content["after_paths_sha256"],
                format!("{:x}", Sha256::digest(br#"["changed.txt"]"#))
            );
        } else {
            assert_eq!(observation.content["status"], "unsampled");
            for field in [
                "sampled_before",
                "sampled_after",
                "before_paths_sha256",
                "after_paths_sha256",
                "changed_paths",
            ] {
                assert!(observation.content[field].is_null(), "{field}");
            }
        }
    }
}

#[cfg(not(windows))]
fn write_workdir_observation_executor(bin: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let executor = bin.join("codex");
    fs::write(
        &executor,
        r#"#!/bin/sh
set -eu
[ "$1" = exec ] || exit 1
if [ "$2" = --help ]; then printf 'Usage: codex exec\n'; exit 0; fi
cat >/dev/null
case "$OBSERVATION_SCENARIO" in
  measured) printf 'changed\n' > changed.txt ;;
  no-receipt) exit 0 ;;
  publication-failed)
    for binding in "$OBSERVATION_EVIDENCE_DIR"/phase-binding-*.manifest.json; do
      name=${binding##*/phase-binding-}
      attempt=${name%.manifest.json}
      mkdir "$OBSERVATION_EVIDENCE_DIR/.workdir-observation-$attempt.record.json.tmp"
    done ;;
esac
cp "$OBSERVATION_RECEIPT_SOURCE" "$OBSERVATION_RECEIPT"
"#,
    )
    .unwrap();
    fs::set_permissions(&executor, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(windows)]
fn write_workdir_observation_executor(bin: &Path) {
    let script = r#"@echo off
setlocal EnableDelayedExpansion
if not "%~1"=="exec" exit /b 1
if "%~2"=="--help" (
  echo Usage: codex exec
  exit /b 0
)
more > nul
if "%OBSERVATION_SCENARIO%"=="no-receipt" exit /b 0
if "%OBSERVATION_SCENARIO%"=="measured" echo changed>changed.txt
if "%OBSERVATION_SCENARIO%"=="publication-failed" (
  for %%F in ("%OBSERVATION_EVIDENCE_DIR%\phase-binding-*.manifest.json") do (
    set "attempt=%%~nF"
    set "attempt=!attempt:phase-binding-=!"
    set "attempt=!attempt:.manifest=!"
    mkdir "%OBSERVATION_EVIDENCE_DIR%\.workdir-observation-!attempt!.record.json.tmp" || exit /b 1
  )
)
copy /b "%OBSERVATION_RECEIPT_SOURCE%" "%OBSERVATION_RECEIPT%" > nul
exit /b %errorlevel%
"#;
    fs::write(bin.join("codex.cmd"), script.replace('\n', "\r\n")).unwrap();
}

fn write_project(root: &Path, source: &str) -> std::path::PathBuf {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"gal\"\npath = \"src/main.rs\"\n").unwrap();
    fs::write(root.join("src/main.rs"), source).unwrap();
    root.join("Cargo.toml")
}

fn hash(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}

#[test]
fn private_builds_serialize_publish_immutable_hashes_and_keep_binding_on_failure() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("source");
    fs::create_dir_all(&root).unwrap();
    let manifest = write_project(&root, "fn main() { println!(\"generation-one\"); }\n");

    let started = Instant::now();
    let root_a = root.clone();
    let manifest_a = manifest.clone();
    let first = thread::spawn(move || {
        pipeline_execution::build_private_generation(&root_a, &manifest_a).unwrap()
    });
    let root_b = root.clone();
    let manifest_b = manifest.clone();
    let second = thread::spawn(move || {
        pipeline_execution::build_private_generation(&root_b, &manifest_b).unwrap()
    });
    let generation_a = first.join().unwrap();
    let generation_b = second.join().unwrap();
    let elapsed = started.elapsed();

    assert_eq!(
        generation_a, generation_b,
        "serialized process results must reuse one immutable generation"
    );
    let digest = hash(&generation_a);
    assert_eq!(
        generation_a
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy(),
        digest
    );
    assert!(
        root.join("target/gal-pipeline/cargo-target/debug").is_dir(),
        "Cargo must use the worktree-private target directory"
    );
    let original_bytes = fs::read(&generation_a).unwrap();

    let binding = root.join("binding.json");
    fs::write(&binding, b"previous-binding\n").unwrap();
    let failed_manifest = write_project(&root, "fn main( { this is invalid rust\n");
    let failure =
        pipeline_execution::build_private_generation(&root, &failed_manifest).unwrap_err();
    assert!(
        failure.to_string().contains("cargo build failed"),
        "failed Cargo process result: {failure}"
    );
    assert_eq!(
        fs::read(&binding).unwrap(),
        b"previous-binding\n",
        "a failed build must preserve the previous binding"
    );
    assert_eq!(
        fs::read(&generation_a).unwrap(),
        original_bytes,
        "a failed build must preserve published generation bytes"
    );
    assert_eq!(
        hash(&generation_a),
        digest,
        "published executable hash must remain immutable"
    );

    eprintln!(
        "Process results: concurrent builds returned the same generation; invalid source returned a Cargo failure"
    );
    eprintln!(
        "Overlap and serialization timing: two concurrent calls completed in {elapsed:?} under one fs2 worktree lock"
    );
    eprintln!("Immutable hash: {digest}; prior binding bytes unchanged after failure");
}

#[test]
fn changed_entry_source_publishes_a_new_private_generation() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("source");
    fs::create_dir_all(&root).unwrap();
    let manifest = write_project(&root, "fn main() { println!(\"before-recovery\"); }\n");
    let before = pipeline_execution::build_private_generation(&root, &manifest).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() { println!(\"after-recovery\"); }\n",
    )
    .unwrap();

    let after = pipeline_execution::build_private_generation(&root, &manifest).unwrap();
    assert_ne!(
        before, after,
        "changed HEAD source must publish a new generation"
    );
    assert_eq!(
        hash(&after),
        after
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
    );
}

#[test]
fn forced_rebind_from_existing_private_executable_runs_the_new_child_once() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("source");
    fs::create_dir_all(&root).unwrap();
    let main_source = |text: &str| format!("fn {}() {{ println!(\"{text}\"); }}\n", "main");
    let manifest = write_project(&root, &main_source("old-child"));
    let prior = pipeline_execution::build_private_generation(&root, &manifest).unwrap();
    fs::write(root.join("src/main.rs"), main_source("rebound-child")).unwrap();

    let rebound = pipeline_execution::build_private_generation(&root, &manifest).unwrap();
    assert_ne!(prior, rebound, "recovery must not reuse the old executable");
    let output = std::process::Command::new(&rebound)
        .output()
        .expect("rebound child must start");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "rebound-child"
    );
}

#[test]
fn real_engine_build_accepts_private_target_from_canonical_worktree() {
    let worktree = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("workspace root must canonicalize");
    let manifest = worktree.join("Cargo.toml");
    let private_target = worktree.join("target/gal-pipeline/cargo-target");
    let cargo_worktree = pipeline_execution::strip_windows_verbatim_prefix(&worktree);
    let cargo_manifest = pipeline_execution::strip_windows_verbatim_prefix(&manifest);
    let cargo_target = pipeline_execution::strip_windows_verbatim_prefix(&private_target);
    fs::create_dir_all(&private_target).unwrap();

    let output = std::process::Command::new("cargo")
        .current_dir(&cargo_worktree)
        .args(["build", "--manifest-path"])
        .arg(&cargo_manifest)
        .args(["-p", "gal-engine"])
        .env("CARGO_TARGET_DIR", &cargo_target)
        .output()
        .expect("cargo must start");
    assert!(
        output.status.success(),
        "cargo build -p gal-engine failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "builds the real gal binary into the worktree-private target; run with --ignored"]
fn real_worktree_build_reuses_the_published_generation_when_nothing_changed() {
    let worktree = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("workspace root must canonicalize");
    let manifest = worktree.join("Cargo.toml");
    let generations = worktree.join("target/gal-pipeline/bin");

    let first = pipeline_execution::build_private_generation(&worktree, &manifest)
        .expect("first private build must succeed");
    let count_after_first = fs::read_dir(&generations).unwrap().count();
    let second = pipeline_execution::build_private_generation(&worktree, &manifest)
        .expect("second private build must succeed");

    assert_eq!(
        first, second,
        "an unchanged tree must reuse the published generation"
    );
    assert_eq!(hash(&first), hash(&second));
    assert_eq!(
        fs::read_dir(&generations).unwrap().count(),
        count_after_first,
        "a repeated build must not publish another generation"
    );
}

#[cfg(windows)]
fn bounded_git(root: &Path, args: &[&str]) -> String {
    use std::process::Command;
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[cfg(windows)]
fn bounded_code_task_fixture(
    root: &Path,
    home: &Path,
    git: &dyn Fn(&[&str]) -> String,
    first_task: &str,
    second_task: &str,
) -> (std::path::PathBuf, std::path::PathBuf, String) {
    use std::process::Command;
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "test"]);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    fs::create_dir_all(root.join("plugins/gal-core/agents")).unwrap();
    fs::write(
        root.join("plugins/gal-core/agents/golem-tester.agent.md"),
        "---\nname: golem-tester\n---\n",
    )
    .unwrap();
    fs::write(
        root.join("plugins/gal-core/agents/golem-auditor.agent.md"),
        "---\nname: golem-auditor\n---\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".dev/\ntarget/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"bounded-fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"bounded-fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), concat!("\nfn ", r#"
mark(name: &str, state: &str) {
    use std::io::Write;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(std::env::var("BOUNDED_EVENTS").unwrap()).unwrap();
    file.write_all(format!("{name} {state} {now}\n").as_bytes()).unwrap();
}

#[test] fn first() { mark("first","start"); std::thread::sleep(std::time::Duration::from_millis(600)); mark("first","end"); }
#[test] fn second() { mark("second","start"); std::thread::sleep(std::time::Duration::from_millis(600)); mark("second","end"); }
"#)).unwrap();
    let lock = Command::new("cargo")
        .current_dir(root)
        .arg("generate-lockfile")
        .output()
        .unwrap();
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    git(&["add", "."]);
    git(&["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let prompt = root.join(".dev/plans/bounded.prompt.md");
    let events = home.join("events.txt");
    let text = format!("# Plan\n\n## Tasks\n- [ ] {first_task} — first consumer.\n  - **Files**: \u{60}src/lib.rs\u{60}\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n  - **Test Resources**: isolated\n  - **Baseline**: cargo test -p bounded-fixture --lib\n  - **Acceptance**: cargo test -p bounded-fixture --lib first -- --exact\n- [ ] {second_task} — second consumer.\n  - **Files**: \u{60}src/lib.rs\u{60}\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n  - **Test Resources**: isolated\n  - **Baseline**: cargo test -p bounded-fixture --lib\n  - **Acceptance**: cargo test -p bounded-fixture --lib first -- --exact\n\n## Test Results\n\n## Review Results\n\n## Status\nTask Base Commit: {commit}\nTask Final Commit: {commit}\n");
    fs::write(&prompt, &text).unwrap();
    fs::create_dir_all(root.join(".dev/pipeline/bounded")).unwrap();
    fs::write(root.join(".dev/pipeline/bounded/preflight.receipt.md"), format!("run_id: bounded-run-1\nhost: claude\ndispatch_mode: host-subagent\nexecution_binding_sha256: {}\n", "f".repeat(64))).unwrap();
    (prompt, events, commit)
}

#[cfg(windows)]
fn bounded_test_round(
    root: &Path,
    home: &Path,
    events: &Path,
    task: &str,
) -> (serde_json::Value, std::path::PathBuf) {
    use std::process::Command;
    let task_directory = root.join(format!(".dev/pipeline/bounded/{task}"));
    fs::create_dir_all(&task_directory).unwrap();
    fs::write(
        task_directory.join("fixture-implement.log"),
        format!("GAL-DISPATCH-LOG v1\nattempt_id: fixture-implement\ntimestamp_start: epoch+1s\ntimestamp_end: epoch+2s\nexecutor: host-subagent\nphase: implement\ntask_id: {task}\nterminal_state: completed\ntier: standard\n"),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .args([
            "pipeline",
            ".dev/plans/bounded.prompt.md",
            "--task",
            task,
            "--phase",
            "test",
            "--dispatch",
            "host-subagent",
        ])
        .env(
            "RUSTUP_HOME",
            std::env::var_os("RUSTUP_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| dirs::home_dir().unwrap().join(".rustup")),
        )
        .env(
            "CARGO_HOME",
            std::env::var_os("CARGO_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| dirs::home_dir().unwrap().join(".cargo")),
        )
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("BOUNDED_EVENTS", events)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("REGRESSION:"), "{task}: {stdout}\n{stderr}");
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let attempts = root.join(format!(".dev/pipeline/bounded/{task}/host-attempts"));
    let state = fs::read_dir(attempts)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            dispatch::host_attempt_state::HostAttemptState::load(
                &path,
                path.file_stem().unwrap().to_str().unwrap(),
            )
            .unwrap()
        })
        .max_by_key(|state| dispatch::host_session::epoch_seconds(&state.started_at).unwrap())
        .unwrap();

    let pointer_path = task_directory.join("bounded-selection.current.json");
    let pointer_bytes = fs::read(&pointer_path).unwrap();
    let pointer: serde_json::Value = serde_json::from_slice(&pointer_bytes).unwrap();
    let selection: serde_json::Value = serde_json::from_slice(
        &fs::read(task_directory.join(pointer["manifest"].as_str().unwrap())).unwrap(),
    )
    .unwrap();
    let units = selection["units"].as_array().unwrap();
    assert!(!units.is_empty(), "no units selected: {selection}");
    let selected: Vec<_> = units.iter().map(|unit| unit["id"].clone()).collect();
    let results: Vec<_> = units.iter().map(|unit| unit["result"].clone()).collect();
    let evidence = serde_json::json!({"version":1,"mode":"final-only","selected":selected,"completed":selected,"failed":[],"results":results});
    let receipt = format!("### [{task}] 2026-11-18\nVerdict: PASS\nEvidence: exact cases completed\nAcceptance Evidence: {evidence}\nBounded Selection: {pointer}\n");
    let receipt_path = std::path::PathBuf::from(state.receipt_path.clone().unwrap());
    fs::write(&receipt_path, receipt).unwrap();
    let sessions = home.join(".claude/projects/demo/session/subagents");
    fs::create_dir_all(&sessions).unwrap();
    let user = serde_json::json!({"type":"user","cwd":root,"timestamp":state.started_at,"message":{"content":state.attempt_id}});
    let assistant = serde_json::json!({"type":"assistant","message":{"model":state.model,"content":[{"type":"tool_use","name":"Read"}]}});
    fs::write(
        sessions.join("agent-tester.jsonl"),
        format!("{user}\n{assistant}\n"),
    )
    .unwrap();
    fs::write(
        sessions.join("agent-tester.meta.json"),
        r#"{"agentType":"general-purpose"}"#,
    )
    .unwrap();
    let closed = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .args([
            "pipeline",
            ".dev/plans/bounded.prompt.md",
            "--task",
            task,
            "--phase",
            "test",
            "--close",
            &state.attempt_id,
            "--session",
            "claude:tester",
        ])
        .envs(consumer_toolchain_env())
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("BOUNDED_EVENTS", home.join("close-events.txt"))
        .output()
        .unwrap();
    assert!(
        closed.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&closed.stdout),
        String::from_utf8_lossy(&closed.stderr)
    );
    (pointer, receipt_path)
}

#[cfg(windows)]
fn bounded_audit(root: &Path, home: &Path, task: &str) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .args([
            "pipeline",
            ".dev/plans/bounded.prompt.md",
            "--task",
            task,
            "--phase",
            "audit",
            "--dispatch",
            "host-subagent",
        ])
        .envs(consumer_toolchain_env())
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .unwrap()
}

#[cfg(windows)]
fn bounded_close_audit(root: &Path, home: &Path, task: &str) {
    use std::process::Command;
    let task_directory = root.join(format!(".dev/pipeline/bounded/{task}"));
    let state = fs::read_dir(task_directory.join("host-attempts"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            dispatch::host_attempt_state::HostAttemptState::load(
                &path,
                path.file_stem().unwrap().to_str().unwrap(),
            )
            .unwrap()
        })
        .filter(|state| state.phase == "audit")
        .max_by_key(|state| dispatch::host_session::epoch_seconds(&state.started_at).unwrap())
        .unwrap();
    fs::write(
        state.receipt_path.as_ref().unwrap(),
        format!(
            "### [{task}] 2026-11-18

**Date:** 2026-11-18
**Findings:** 0 total

<!-- AUDIT_REVIEW: CLEAR -->
"
        ),
    )
    .unwrap();
    let sessions = home.join(".claude/projects/demo/session/subagents");
    fs::create_dir_all(&sessions).unwrap();
    let user = serde_json::json!({"type":"user","cwd":root,"timestamp":state.started_at,"message":{"content":state.attempt_id}});
    let assistant = serde_json::json!({"type":"assistant","message":{"model":state.model,"content":[{"type":"tool_use","name":"Read"}]}});
    fs::write(
        sessions.join("agent-auditor.jsonl"),
        format!(
            "{user}
{assistant}
"
        ),
    )
    .unwrap();
    fs::write(
        sessions.join("agent-auditor.meta.json"),
        r#"{"agentType":"general-purpose"}"#,
    )
    .unwrap();
    let closed = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .args([
            "pipeline",
            ".dev/plans/bounded.prompt.md",
            "--task",
            task,
            "--phase",
            "audit",
            "--close",
            &state.attempt_id,
            "--session",
            "claude:auditor",
        ])
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .unwrap();
    assert!(
        closed.status.success(),
        "{}
{}",
        String::from_utf8_lossy(&closed.stdout),
        String::from_utf8_lossy(&closed.stderr)
    );
}

#[test]
#[cfg(windows)]
fn bounded_binding_mismatch_recovery_reruns_test_before_audit() {
    let [first_task, second_task, _] = [1, 2, 3].map(|id| format!("T-{id:02}"));
    let repo = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let root = repo.path();
    let git = |args: &[&str]| bounded_git(root, args);
    let (prompt, events, _) =
        bounded_code_task_fixture(root, home.path(), &git, &first_task, &second_task);

    let (pointer, record) = bounded_test_round(root, home.path(), &events, &first_task);
    let record_text = fs::read_to_string(&record).unwrap();
    let accepted = bounded_audit(root, home.path(), &first_task);
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );

    bounded_close_audit(root, home.path(), &first_task);

    let pin = root.join(".dev/pipeline/bounded/preflight.receipt.md");
    fs::write(
        &pin,
        fs::read_to_string(&pin)
            .unwrap()
            .replace("bounded-run-1", "bounded-run-2"),
    )
    .unwrap();
    let rejected = bounded_audit(root, home.path(), &first_task);
    let rejected_stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(!rejected.status.success(), "{rejected_stderr}");
    assert!(
        rejected_stderr.contains("bounded selection pointer binding mismatch")
            && rejected_stderr.contains("rerun TEST on the current binding before AUDIT"),
        "{rejected_stderr}"
    );
    assert_eq!(fs::read_to_string(&record).unwrap(), record_text);

    let (rerun_pointer, rerun_record) = bounded_test_round(root, home.path(), &events, &first_task);
    assert_ne!(rerun_pointer, pointer);
    assert_eq!(rerun_record, record);
    let reaccepted = bounded_audit(root, home.path(), &first_task);
    assert!(
        reaccepted.status.success(),
        "{}",
        String::from_utf8_lossy(&reaccepted.stderr)
    );
    let original_manifest = root
        .join(format!(".dev/pipeline/bounded/{first_task}"))
        .join(pointer["manifest"].as_str().unwrap());
    assert!(
        original_manifest.exists(),
        "original TEST selection record must remain: {}",
        original_manifest.display()
    );
    assert!(fs::read_to_string(&prompt)
        .unwrap()
        .contains(&format!("Bounded Selection: {rerun_pointer}")));
}

fn setup_orphan_cli_fixture(
    root: &Path,
    home: &Path,
    plan: &str,
    task: &str,
    phase: &str,
) -> (
    std::path::PathBuf,
    dispatch::host_attempt_state::HostAttemptState,
) {
    use std::process::Command;

    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    fs::create_dir_all(root.join("plugins/gal-core/agents")).unwrap();
    fs::write(
        root.join("plugins/gal-core/agents/golem-implementer.agent.md"),
        "---\nname: golem-implementer\n---\n",
    )
    .unwrap();
    fs::write(
        root.join("plugins/gal-core/agents/golem-tester.agent.md"),
        "---\nname: golem-tester\n---\n",
    )
    .unwrap();
    let prompt = root.join(format!(".dev/plans/{plan}.prompt.md"));
    fs::write(
        &prompt,
        format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — Orphan recovery CLI fixture.\n  - **Files**: `src/lib.rs`\n  - **Acceptance**: cargo test\n"
        ),
    )
    .unwrap();
    let preflight = root.join(format!(".dev/pipeline/{plan}/preflight.receipt.md"));
    fs::create_dir_all(preflight.parent().unwrap()).unwrap();
    fs::write(
        &preflight,
        "# pipeline-preflight receipt\nrun_id: orphan-run-1\nhost: claude\ndispatch_mode: host-subagent\n",
    )
    .unwrap();
    if phase == "test" {
        let task_dir = root.join(format!(".dev/pipeline/{plan}/{task}"));
        fs::create_dir_all(&task_dir).unwrap();
        fs::write(
            task_dir.join("fixture-implement.log"),
            format!(
                "GAL-DISPATCH-LOG v1\nattempt_id: fixture-implement\ntimestamp_start: epoch+1s\ntimestamp_end: epoch+2s\nexecutor: host-subagent\nphase: implement\ntask_id: {task}\nterminal_state: completed\ntier: standard\n"
            ),
        )
        .unwrap();
    }
    fs::write(root.join(".gitignore"), ".dev/\n").unwrap();
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "commit.gpgsign", "false"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "fixture"]);

    let prompt_arg = format!(".dev/plans/{plan}.prompt.md");
    let open = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .args([
            "pipeline",
            &prompt_arg,
            "--task",
            task,
            "--phase",
            phase,
            "--dispatch",
            "host-subagent",
        ])
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .unwrap();
    assert!(
        open.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&open.stdout),
        String::from_utf8_lossy(&open.stderr)
    );

    let attempts_dir = root.join(format!(".dev/pipeline/{plan}/{task}/host-attempts"));
    let manifest_path = fs::read_dir(&attempts_dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .expect("host open must publish an attempt manifest");
    let attempt_id = manifest_path
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let state =
        dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, &attempt_id).unwrap();
    (prompt, state)
}

fn remove_host_attempt_leases(root: &Path) {
    let locks = root.join(dispatch::dispatch::LEASE_ROOT);
    if let Ok(entries) = fs::read_dir(locks.join("prompt-writers")) {
        for entry in entries.flatten() {
            let _ = fs::remove_file(entry.path());
        }
    }
    if let Ok(entries) = fs::read_dir(&locks) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "lock") {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn collect_tree_bytes(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn walk(
        base: &Path,
        current: &Path,
        out: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    ) {
        let Ok(entries) = fs::read_dir(current) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else if path.is_file() {
                out.insert(
                    path.strip_prefix(base).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn recover_missing_leases_valid_cli_abandons_orphan_and_allows_next_open() {
    use std::process::Command;

    let task = format!("{}-{:02}", 'T', 1);
    let repo = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let (prompt, state) =
        setup_orphan_cli_fixture(repo.path(), home.path(), "orphan", &task, "implement");
    let prompt_before = fs::read(&prompt).unwrap();
    remove_host_attempt_leases(repo.path());

    let prompt_arg = ".dev/plans/orphan.prompt.md";
    let abandon = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(repo.path())
        .args([
            "pipeline",
            prompt_arg,
            "--task",
            &task,
            "--phase",
            "implement",
            "--abandon",
            &state.attempt_id,
            "--recover-missing-leases",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .unwrap();
    assert!(
        abandon.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&abandon.stdout),
        String::from_utf8_lossy(&abandon.stderr)
    );
    let log = fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  abandoned"), "{log}");
    assert!(log.contains("prior_terminal_state: started"), "{log}");
    assert!(!state.snapshot_path.exists());
    assert!(!state.spec_path.exists());
    assert!(!repo
        .path()
        .join(format!(
            ".dev/pipeline/orphan/{task}/host-attempts/{}.close-claim",
            state.attempt_id
        ))
        .exists());
    assert_eq!(fs::read(&prompt).unwrap(), prompt_before);

    let reopen = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(repo.path())
        .args([
            "pipeline",
            prompt_arg,
            "--task",
            &task,
            "--phase",
            "implement",
            "--dispatch",
            "host-subagent",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .unwrap();
    assert!(
        reopen.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&reopen.stdout),
        String::from_utf8_lossy(&reopen.stderr)
    );
}

#[test]
fn recover_missing_leases_refuses_incompatible_flags_and_preserves_evidence() {
    use std::process::Command;

    let task = format!("{}-{:02}", 'T', 1);
    let repo = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let (prompt, state) =
        setup_orphan_cli_fixture(repo.path(), home.path(), "orphan", &task, "implement");
    let task_scope_dir = repo.path().join(format!(".dev/pipeline/orphan/{task}"));
    let manifest_path = dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
        &task_scope_dir,
        &state.attempt_id,
    )
    .unwrap();
    let close_claim = manifest_path.with_extension("close-claim");
    fs::create_dir_all(&close_claim).unwrap();
    fs::write(close_claim.join("marker.txt"), b"retained-claim\n").unwrap();
    let red_proof_dir = task_scope_dir.join("red-proof");
    fs::create_dir_all(&red_proof_dir).unwrap();
    fs::write(red_proof_dir.join("probe.txt"), b"retained-red-proof\n").unwrap();

    let raw_spec = repo.path().join(".dev/generated/task-specs/raw-spec.md");
    fs::create_dir_all(raw_spec.parent().unwrap()).unwrap();
    fs::write(&raw_spec, "# Raw Spec\n").unwrap();
    let custom_receipt = task_scope_dir.join("custom.receipt.md");

    let snapshot_protected = || {
        (
            fs::read(&manifest_path).unwrap(),
            collect_tree_bytes(&repo.path().join(dispatch::dispatch::LEASE_ROOT)),
            collect_tree_bytes(&close_claim),
            fs::read(&prompt).unwrap(),
            fs::read(&state.snapshot_path).unwrap(),
            collect_tree_bytes(&red_proof_dir),
            fs::read(&state.log_path).unwrap(),
        )
    };
    let before = snapshot_protected();

    let prompt_arg = ".dev/plans/orphan.prompt.md";
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (
            vec![
                "pipeline",
                prompt_arg,
                "--task",
                &task,
                "--phase",
                "implement",
                "--recover-missing-leases",
            ],
            "requires --abandon",
        ),
        (
            vec![
                "pipeline",
                prompt_arg,
                "--task",
                &task,
                "--phase",
                "implement",
                "--abandon",
                &state.attempt_id,
                "--recover-missing-leases",
                "--close",
                &state.attempt_id,
                "--session",
                "claude:sub",
            ],
            "--close",
        ),
        (
            vec![
                "pipeline",
                prompt_arg,
                "--task",
                &task,
                "--phase",
                "implement",
                "--abandon",
                &state.attempt_id,
                "--recover-missing-leases",
                "--fix",
            ],
            "--fix",
        ),
        (
            vec![
                "pipeline",
                prompt_arg,
                "--task",
                &task,
                "--phase",
                "implement",
                "--abandon",
                &state.attempt_id,
                "--recover-missing-leases",
                "--receipt",
                custom_receipt.to_str().unwrap(),
            ],
            "--receipt",
        ),
        (
            vec![
                "pipeline",
                prompt_arg,
                "--phase",
                "finalize-review",
                "--abandon",
                &state.attempt_id,
                "--recover-missing-leases",
            ],
            "finalize-review",
        ),
        (
            vec![
                "pipeline",
                ".dev/generated/task-specs/raw-spec.md",
                "--task",
                &task,
                "--phase",
                "implement",
                "--abandon",
                &state.attempt_id,
                "--recover-missing-leases",
            ],
            "plan-scoped prompt",
        ),
        (
            vec![
                "pipeline",
                prompt_arg,
                "--task",
                &task,
                "--phase",
                "implement",
                "--abandon",
                "host_99999_99999",
                "--recover-missing-leases",
            ],
            "manifest",
        ),
        (
            vec![
                "pipeline",
                prompt_arg,
                "--task",
                &task,
                "--phase",
                "implement",
                "--abandon",
                &state.attempt_id,
                "--recover-missing-leases",
            ],
            "claim",
        ),
    ];

    for (args, expected_reason) in cases {
        let output = Command::new(env!("CARGO_BIN_EXE_gal"))
            .current_dir(repo.path())
            .args(&args)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "args={args:?} stderr={stderr}");
        assert!(
            stderr.contains(expected_reason),
            "args={args:?} expected `{expected_reason}` in stderr: {stderr}"
        );
        assert_eq!(snapshot_protected(), before, "args={args:?}");
    }

    let coordinator = repo.path().join(".dev/pipeline/orphan/coordinator.json");
    fs::write(&coordinator, b"{\"profile\":\"codex_stop_v1\"}\n").unwrap();
    let coord_out = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(repo.path())
        .args([
            "pipeline",
            prompt_arg,
            "--task",
            &task,
            "--phase",
            "implement",
            "--abandon",
            &state.attempt_id,
            "--recover-missing-leases",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .unwrap();
    let coord_stderr = String::from_utf8_lossy(&coord_out.stderr);
    assert!(!coord_out.status.success(), "{coord_stderr}");
    assert!(coord_stderr.contains("coordinator"), "{coord_stderr}");
    assert_eq!(snapshot_protected(), before);
    fs::remove_file(&coordinator).unwrap();

    let other_repo = TempDir::new().unwrap();
    fs::create_dir_all(other_repo.path().join(".dev/plans")).unwrap();
    fs::copy(
        &prompt,
        other_repo.path().join(".dev/plans/orphan.prompt.md"),
    )
    .unwrap();
    let other_preflight = other_repo
        .path()
        .join(".dev/pipeline/orphan/preflight.receipt.md");
    fs::create_dir_all(other_preflight.parent().unwrap()).unwrap();
    fs::write(
        &other_preflight,
        "# pipeline-preflight receipt\nrun_id: orphan-run-1\nhost: claude\ndispatch_mode: host-subagent\n",
    )
    .unwrap();
    let mismatch_out = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(repo.path())
        .args([
            "pipeline",
            prompt_arg,
            "--workdir",
            other_repo.path().to_str().unwrap(),
            "--task",
            &task,
            "--phase",
            "implement",
            "--abandon",
            &state.attempt_id,
            "--recover-missing-leases",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .unwrap();
    let mismatch_stderr = String::from_utf8_lossy(&mismatch_out.stderr);
    assert!(!mismatch_out.status.success(), "{mismatch_stderr}");
    assert!(mismatch_stderr.contains("manifest"), "{mismatch_stderr}");
    assert_eq!(snapshot_protected(), before);

    let other_manifest_dir = other_repo
        .path()
        .join(format!(".dev/pipeline/orphan/{task}/host-attempts"));
    fs::create_dir_all(&other_manifest_dir).unwrap();
    fs::copy(
        &manifest_path,
        other_manifest_dir.join(format!("{}.json", state.attempt_id)),
    )
    .unwrap();
    let worktree_mismatch_out = Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(repo.path())
        .args([
            "pipeline",
            prompt_arg,
            "--workdir",
            other_repo.path().to_str().unwrap(),
            "--task",
            &task,
            "--phase",
            "implement",
            "--abandon",
            &state.attempt_id,
            "--recover-missing-leases",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .unwrap();
    let worktree_mismatch_stderr = String::from_utf8_lossy(&worktree_mismatch_out.stderr);
    assert!(
        !worktree_mismatch_out.status.success(),
        "{worktree_mismatch_stderr}"
    );
    assert!(
        worktree_mismatch_stderr.contains("identity"),
        "{worktree_mismatch_stderr}"
    );
    assert_eq!(snapshot_protected(), before);
}

#[test]
fn recover_missing_leases_flag_is_projected_to_every_runtime() {
    let temp = TempDir::new().unwrap();
    let repo_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let source_root = repo_root.join("plugins").join("gal-core");
    let home = temp.path().join("home");
    let options = projection::CommandUpdateOptions {
        repo_root,
        sources: vec![projection::ProjectionSource {
            root: source_root,
            id: "gal-core".into(),
            persistent: true,
        }],
        user_home: home.clone(),
        selected_runtimes: vec![
            "codex".into(),
            "copilot".into(),
            "antigravity".into(),
            "claude".into(),
            "opencode".into(),
        ],
        registration_snapshot: projection::plugin_registration::RegistrationSnapshot::observe(
            &home,
        ),
        dry_run: false,
        replace: true,
    };

    projection::run_update_commands(&options).unwrap();

    let projected_files = [
        home.join(".agents/skills/gal-pipeline/SKILL.md"),
        home.join(".copilot/skills/gal-pipeline/SKILL.md"),
        home.join(".gemini/antigravity-cli/skills/gal-pipeline/SKILL.md"),
        home.join(".claude/commands/gal-pipeline.md"),
        home.join(".config/opencode/commands/gal-pipeline.md"),
    ];
    for projected in projected_files {
        assert!(
            projected.is_file(),
            "missing rendered file: {}",
            projected.display()
        );
        let content = fs::read_to_string(&projected).unwrap();
        assert!(
            content.contains("--recover-missing-leases"),
            "{} is missing --recover-missing-leases documentation",
            projected.display()
        );
    }
}

fn run_test_run(repo: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(repo)
        .arg("test-run")
        .args(args)
        .output()
        .unwrap()
}

fn test_run_record_path(output: &std::process::Output) -> std::path::PathBuf {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("TEST_RUN: "))
        .unwrap_or_else(|| panic!("no TEST_RUN line in {stdout}"));
    std::path::PathBuf::from(line.trim())
}

/// The record path below the repository. Git reports the long form of a path,
/// and a Windows temporary directory can be spelled in the short 8.3 form, so
/// both sides are canonical.
fn test_run_record_relative(path: &Path, repo: &Path) -> std::path::PathBuf {
    path.canonicalize()
        .unwrap()
        .strip_prefix(repo.canonicalize().unwrap())
        .unwrap()
        .to_path_buf()
}

fn assert_test_run_stage_times(record: &serde_json::Value) {
    let stages = record["stages"].as_array().unwrap();
    assert!(!stages.is_empty());
    for stage in stages {
        for key in ["name", "start", "end", "elapsed_ms", "wait_ms"] {
            assert!(!stage[key].is_null(), "stage missing {key}: {stage}");
        }
    }
}

#[test]
fn test_run_record_task_mode_writes_the_record_under_the_prompt_scope() {
    let (repo, base) = selection_repo();
    selection_prompt(repo.path(), &base, &base, "");
    let output = run_test_run(
        repo.path(),
        &[
            "--prompt",
            ".dev/plans/alpha.prompt.md",
            "--mode",
            "task",
            "--task",
            "alpha",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let path = test_run_record_path(&output);
    assert!(path.is_file());
    let relative = test_run_record_relative(&path, repo.path());
    let parts: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    assert_eq!(&parts[..4], [".dev", "pipeline", "alpha", "test-runs"]);
    assert_eq!(parts.last().unwrap(), "run.json");
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(record["mode"], "task");
    assert_eq!(record["task"], "alpha");
    assert_eq!(record["issues"].as_array().unwrap().len(), 0);
    assert_test_run_stage_times(&record);
}

#[test]
fn test_run_record_without_prompt_uses_the_fixed_scope() {
    let (repo, _base) = selection_repo();
    let output = run_test_run(
        repo.path(),
        &["--mode", "affected", "--base", "HEAD", "--head", "HEAD"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let path = test_run_record_path(&output);
    let relative = test_run_record_relative(&path, repo.path());
    let parts: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    assert_eq!(&parts[..3], [".dev", "pipeline", "test-runs"]);
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(record["prompt"].is_null());
    assert_eq!(record["mode"], "affected");
    assert_test_run_stage_times(&record);
}

#[test]
fn test_run_record_cli_errors_exit_64_without_a_record_line() {
    let repo = TempDir::new().unwrap();
    for args in [
        &["--mode", "task", "--task", "alpha"][..],
        &["--mode", "affected", "--base", "HEAD"][..],
        &["--mode", "bogus"][..],
        &[][..],
    ] {
        let output = run_test_run(repo.path(), args);
        assert_eq!(output.status.code(), Some(64), "{args:?}: {output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("TEST_RUN:"));
    }
    assert!(!repo.path().join(".dev/pipeline").exists());
}

fn precheck_git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn precheck_commit(root: &Path, message: &str) -> String {
    precheck_git(root, &["add", "-A"]);
    precheck_git(
        root,
        &[
            "-c",
            "user.name=alpha",
            "-c",
            "user.email=alpha@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ],
    );
    precheck_git(root, &["rev-parse", "HEAD"])
}

fn precheck_run(root: &Path, args: &[&str]) -> (Option<i32>, serde_json::Value) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .arg("test-run")
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let record_path = stdout
        .lines()
        .find_map(|line| line.strip_prefix("TEST_RUN: "))
        .unwrap_or_else(|| {
            panic!(
                "no run record: stdout={stdout} stderr={}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
    let record = serde_json::from_str(&fs::read_to_string(record_path).unwrap()).unwrap();
    (output.status.code(), record)
}

fn precheck_stage_names(record: &serde_json::Value) -> Vec<String> {
    record["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["name"].as_str().unwrap().to_owned())
        .collect()
}

fn precheck_issues(record: &serde_json::Value) -> Vec<(String, Option<String>)> {
    record["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| {
            (
                issue["kind"].as_str().unwrap().to_owned(),
                issue["path"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[test]
fn test_run_precheck_lists_every_issue_in_one_run_before_build() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    precheck_git(root, &["init", "-q"]);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=[\"core\"]\nresolver=\"2\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("core/src")).unwrap();
    fs::write(
        root.join("core/Cargo.toml"),
        "[package]\nname=\"core\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::write(root.join("core/src/lib.rs"), "pub fn alpha() {}\n").unwrap();
    let base = precheck_commit(root, "base");
    fs::write(
        root.join("core/src/lib.rs"),
        "pub fn alpha() {}\n#[cfg(feature = \"beta\")]\nmod gated {\n    #[test]\n    fn case() {}\n}\n",
    )
    .unwrap();
    fs::write(root.join("stray.txt"), "unowned\n").unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
    let head = precheck_commit(root, "head");
    let (code, record) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_ne!(code, Some(0));
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection"]
    );
    // The two precheck issues stand beside the gap for the selected unit that did not run. The
    // unclassified path that precheck and selection both report is listed once.
    let issues = precheck_issues(&record);
    assert_eq!(issues.len(), 3, "{issues:?}");
    assert_eq!(selection_commands(&record), ["cargo test -p core --lib"]);
    assert!(
        selection_details(&record)
            .iter()
            .any(|detail| detail.starts_with("ledger: none of the 1 selected units")),
        "{record}"
    );
    assert!(
        issues.iter().any(|(kind, path)| kind == "scope-gap"
            && path
                .as_deref()
                .is_some_and(|p| p.ends_with("core/src/lib.rs"))),
        "{issues:?}"
    );
    assert!(
        issues.contains(&("unclassified-path".into(), Some("stray.txt".into()))),
        "{issues:?}"
    );
}

#[test]
fn test_run_precheck_task_head_mismatch_records_one_scope_gap() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    precheck_git(root, &["init", "-q"]);
    fs::write(root.join("notes.txt"), "alpha\n").unwrap();
    precheck_commit(root, "base");
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    fs::write(
        root.join(".dev/plans/alpha.prompt.md"),
        "## Status\n\nTask Final Commit: 0000000000000000000000000000000000000000\n",
    )
    .unwrap();
    let (code, record) = precheck_run(
        root,
        &[
            "--mode",
            "task",
            "--prompt",
            ".dev/plans/alpha.prompt.md",
            "--task",
            "alpha",
        ],
    );
    assert_ne!(code, Some(0));
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection"]
    );
    // The selection issue and the precheck issue have no path and different details, so both
    // stay.
    let issues = precheck_issues(&record);
    let unplaced = ("scope-gap".to_owned(), None);
    assert_eq!(issues, [unplaced.clone(), unplaced], "{issues:?}");
    let details = selection_details(&record);
    assert_eq!(details[0], "task alpha has no block in the prompt");
    assert!(
        details[1].contains("does not match Task Final Commit"),
        "{details:?}"
    );
}

#[test]
fn test_run_precheck_task_dirty_file_records_one_scope_gap() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    precheck_git(root, &["init", "-q"]);
    fs::write(root.join("notes.txt"), "alpha\n").unwrap();
    let head = precheck_commit(root, "base");
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    fs::write(
        root.join(".dev/plans/alpha.prompt.md"),
        format!("## Status\n\nTask Final Commit: {head}\n"),
    )
    .unwrap();
    fs::write(root.join("scratch.txt"), "unrecorded\n").unwrap();
    let (code, record) = precheck_run(
        root,
        &[
            "--mode",
            "task",
            "--prompt",
            ".dev/plans/alpha.prompt.md",
            "--task",
            "alpha",
        ],
    );
    assert_ne!(code, Some(0));
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection"]
    );
    let issues = precheck_issues(&record);
    assert_eq!(
        issues,
        [
            ("scope-gap".to_owned(), None),
            ("scope-gap".to_owned(), Some("scratch.txt".to_owned()))
        ],
        "{issues:?}"
    );
    assert_eq!(
        selection_details(&record)[0],
        "task alpha has no block in the prompt"
    );
}

const SELECTION_MODULE_A: &str = "pub fn alpha() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a_case() {}\n}\n";
const SELECTION_MODULE_B: &str = "pub fn beta() -> u32 {\n    crate::a::alpha() + 1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn b_case() {}\n}\n";
const SELECTION_MODULE_C: &str = "pub fn gamma() -> u32 {\n    3\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn c_case() {}\n}\n";

/// A one-package repo with three lib modules, a bin, a lock file and a documentation scope.
/// Returns the repo and the base commit.
fn selection_repo() -> (TempDir, String) {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    precheck_git(root, &["init", "-q", "-b", "main"]);
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "mod a;\nmod b;\nmod c;\n").unwrap();
    fs::write(root.join("src/main.rs"), format!("fn {}() {{}}\n", "main")).unwrap();
    fs::write(root.join("src/a.rs"), SELECTION_MODULE_A).unwrap();
    fs::write(root.join("src/b.rs"), SELECTION_MODULE_B).unwrap();
    fs::write(root.join("src/c.rs"), SELECTION_MODULE_C).unwrap();
    fs::write(root.join("README.md"), "one\n").unwrap();
    fs::create_dir_all(root.join(".dev")).unwrap();
    fs::write(
        root.join(".dev/project.md"),
        "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"node check.mjs\"]}}\n```\n",
    )
    .unwrap();
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let base = precheck_commit(root, "base");
    (fixture, base)
}

fn selection_prompt(root: &Path, base: &str, head: &str, fields: &str) {
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    fs::write(
        root.join(".dev/plans/alpha.prompt.md"),
        format!(
            "## Tasks\n- [ ] alpha - body change\n{fields}\n## Status\n\nTask Base Commit: {base}\nTask Final Commit: {head}\n"
        ),
    )
    .unwrap();
}

fn selection_commands(record: &serde_json::Value) -> Vec<String> {
    record["selection"]
        .as_array()
        .unwrap()
        .iter()
        .map(|unit| unit["command"].as_str().unwrap().to_owned())
        .collect()
}

fn selection_details(record: &serde_json::Value) -> Vec<String> {
    record["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["detail"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn test_run_selection_task_mode_selects_module_callers_and_baseline() {
    let (fixture, base) = selection_repo();
    let root = fixture.path();
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    2\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "body only");
    selection_prompt(
        root,
        &base,
        &head,
        "  - **Baseline**: `cargo test -p fixture --lib a::tests::a_case`\n  - **Acceptance**: `cargo test -p fixture --lib a::tests::a_case -- --exact`",
    );
    let (code, record) = precheck_run(
        root,
        &[
            "--mode",
            "task",
            "--prompt",
            ".dev/plans/alpha.prompt.md",
            "--task",
            "alpha",
        ],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection", "build", "list", "units"]
    );
    let units = record["selection"].as_array().unwrap();
    let baselines: Vec<_> = units
        .iter()
        .filter(|unit| unit["kind"] == "baseline")
        .collect();
    assert_eq!(baselines.len(), 1);
    assert_eq!(baselines[0]["bound_commit"], base.as_str());
    let commands = selection_commands(&record);
    assert!(
        commands.contains(&"cargo test -p fixture --lib a::tests::a_case -- --exact".to_owned())
    );
    assert!(
        commands.contains(&"cargo test -p fixture --lib a::".to_owned()),
        "{commands:?}"
    );
    assert!(
        commands.contains(&"cargo test -p fixture --lib b::".to_owned()),
        "{commands:?}"
    );
    assert!(
        !commands.iter().any(|command| command.contains("c::")),
        "{commands:?}"
    );
    assert!(units
        .iter()
        .all(|unit| unit["id"].as_str().unwrap().starts_with("unit-")));
    assert!(units
        .iter()
        .all(|unit| !unit["reason"].as_str().unwrap().is_empty()));
}

#[test]
fn test_run_ledger_git_environment_does_not_change_the_selection() {
    let (fixture, _) = selection_repo();
    let root = fixture.path();
    let holder = TempDir::new().unwrap();
    let config = holder.path().join("empty-config");
    fs::write(&config, "").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .args(["-c", "user.name=alpha", "-c"])
            .arg("user.email=alpha@example.invalid")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let commit = || {
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "step"]);
        git(&["rev-parse", "HEAD"])
    };
    // A diff with context lines reports the change at the first line of the file, which is in
    // `delta`, so it selects the module of the caller of `delta` instead of that of `alpha`.
    let module = format!(
        "pub fn delta() -> u32 {{\n    4\n}}\n\n{}",
        SELECTION_MODULE_A
    );
    fs::write(root.join("src/a.rs"), &module).unwrap();
    fs::write(
        root.join("src/c.rs"),
        SELECTION_MODULE_C.replace("    3\n", "    crate::a::delta()\n"),
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
    let base = commit();
    fs::write(root.join("src/a.rs"), module.replace("    1\n", "    2\n")).unwrap();
    let head = commit();
    selection_prompt(root, &base, &head, "");
    let run = |inherited: &[(&str, &str)]| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .env_remove("GIT_DIFF_OPTS")
            .env_remove("GIT_EXTERNAL_DIFF")
            .envs(inherited.iter().copied())
            .args(["test-run", "--mode", "task", "--task", "alpha"])
            .args(["--prompt", ".dev/plans/alpha.prompt.md"])
            .output()
            .unwrap();
        let record: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap())
                .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{inherited:?}: {:?}",
            selection_details(&record)
        );
        record
    };
    let plain = run(&[]);
    assert_eq!(
        selection_commands(&plain),
        [
            "cargo test -p fixture --lib a::",
            "cargo test -p fixture --lib b::",
        ]
    );
    let inherited = run(&[
        ("GIT_DIFF_OPTS", "--unified=9"),
        ("GIT_EXTERNAL_DIFF", "gal-no-such-diff"),
    ]);
    assert_eq!(inherited["selection"], plain["selection"]);
}

#[test]
fn test_run_selection_task_mode_whole_crate_acceptance_is_a_scope_gap_and_not_run() {
    let (fixture, base) = selection_repo();
    let root = fixture.path();
    fs::write(
        root.join("src/c.rs"),
        SELECTION_MODULE_C.replace("    3\n", "    4\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "shared change");
    selection_prompt(
        root,
        &base,
        &head,
        "  - **Acceptance**: `cargo test -p fixture`",
    );
    let (code, record) = precheck_run(
        root,
        &[
            "--mode",
            "task",
            "--prompt",
            ".dev/plans/alpha.prompt.md",
            "--task",
            "alpha",
        ],
    );
    assert_ne!(code, Some(0));
    let details = selection_details(&record);
    assert_eq!(details.len(), 1, "{details:?}");
    assert!(details[0].contains("whole-crate"), "{details:?}");
    assert_eq!(
        selection_commands(&record),
        ["cargo test -p fixture --lib c::"]
    );
}

#[test]
fn test_run_selection_affected_trigger_file_selects_the_full_suite() {
    let (fixture, _base) = selection_repo();
    let root = fixture.path();
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    2\n"),
    )
    .unwrap();
    let middle = precheck_commit(root, "source");
    let lock = fs::read_to_string(root.join("Cargo.lock")).unwrap();
    fs::write(root.join("Cargo.lock"), format!("{lock}# touched\n")).unwrap();
    let head = precheck_commit(root, "lock");
    let (code, record) = precheck_run(
        root,
        &["--mode", "affected", "--base", &middle, "--head", &head],
    );
    assert_eq!(code, Some(1), "{:?}", selection_details(&record));
    let kinds: Vec<String> = precheck_issues(&record)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(
        kinds,
        ["zero-cases"],
        "only the bin target has no cases: {:?}",
        selection_details(&record)
    );
    let mut commands = selection_commands(&record);
    commands.sort();
    assert_eq!(
        commands,
        [
            "cargo test -p fixture --bin fixture",
            "cargo test -p fixture --lib"
        ]
    );
}

#[test]
fn test_run_selection_affected_documentation_only_diff_selects_trusted_commands() {
    let (fixture, _first) = selection_repo();
    let root = fixture.path();
    fs::write(root.join("check.mjs"), "console.log(\"docs ok\");\n").unwrap();
    let base = precheck_commit(root, "check script");
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    fs::write(root.join("README.md"), "two\n").unwrap();
    let head = precheck_commit(root, "docs");
    let (code, record) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    let details = selection_details(&record);
    assert_eq!(code, Some(0), "{details:?}");
    let units = record["selection"].as_array().unwrap();
    assert_eq!(units.len(), 1, "{units:?}");
    assert_eq!(units[0]["kind"], "command");
    assert_eq!(units[0]["command"], "node check.mjs");
}

fn selection_failures_record(root: &Path, head: &str, filter: &str) -> std::path::PathBuf {
    let unit = serde_json::json!({
        "id": "unit-001", "kind": "test", "package": "fixture", "selector": "--lib",
        "filter": filter, "exact": false, "ignored": false, "harness": [],
        "command": format!("cargo test -p fixture --lib {filter}"),
        "bound_commit": null, "reason": "earlier",
    });
    let record = serde_json::json!({
        "schema_version": 1, "head": head, "prompt": null, "selection": [unit],
        "units": [{"unit_id": "unit-001", "status": "failed"}], "issues": [],
    });
    let path = root.join(".dev/pipeline/test-runs/earlier/run.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_string(&record).unwrap()).unwrap();
    path
}

fn selection_failures_run(
    root: &Path,
    previous: &str,
    base: &str,
    head: &str,
) -> (Option<i32>, serde_json::Value) {
    precheck_run(
        root,
        &[
            "--mode",
            "failures",
            "--previous",
            previous,
            "--base",
            base,
            "--head",
            head,
        ],
    )
}

#[test]
fn test_run_selection_failures_mode_keeps_previous_failures_and_fix_diff_units() {
    let (fixture, _base) = selection_repo();
    let root = fixture.path();
    let before = precheck_git(root, &["rev-parse", "HEAD"]);
    fs::write(
        root.join("src/c.rs"),
        SELECTION_MODULE_C.replace("    3\n", "    4\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "fix");
    let previous = selection_failures_record(root, &before, "a::");
    let (code, record) = selection_failures_run(root, previous.to_str().unwrap(), &before, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        selection_commands(&record),
        [
            "cargo test -p fixture --lib a::",
            "cargo test -p fixture --lib c::"
        ]
    );
}

#[test]
fn test_run_selection_failures_mode_reports_deleted_previous_failures() {
    let (fixture, _base) = selection_repo();
    let root = fixture.path();
    let before = precheck_git(root, &["rev-parse", "HEAD"]);
    fs::write(
        root.join("src/c.rs"),
        SELECTION_MODULE_C.replace("    3\n", "    4\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "fix");
    let deleted = selection_failures_record(root, &before, "gone::");
    let (code, record) = selection_failures_run(root, deleted.to_str().unwrap(), &before, &head);
    assert_ne!(code, Some(0));
    let details = selection_details(&record);
    assert_eq!(details.len(), 1, "{details:?}");
    assert!(details[0].contains("deleted or renamed"), "{details:?}");
}

/// Runs failures mode that has to be refused. Returns the stderr text. The run exits with the usage
/// code, prints no record and leaves no new run directory.
fn failures_refused(root: &Path, previous: &str, base: &str, head: &str) -> String {
    let runs = root.join(".dev/pipeline/test-runs");
    let count = || fs::read_dir(&runs).map_or(0, Iterator::count);
    let before = count();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .args([
            "test-run",
            "--mode",
            "failures",
            "--previous",
            previous,
            "--base",
            base,
            "--head",
            head,
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(64), "{stdout} {stderr}");
    assert!(!stdout.contains("TEST_RUN: "), "{stdout}");
    assert_eq!(count(), before, "no new run directory: {stderr}");
    stderr
}

/// A repository with a fix commit, and a record that ended at the commit before it.
fn failures_refusal_repo() -> (TempDir, String, String, std::path::PathBuf) {
    let (fixture, _base) = selection_repo();
    let root = fixture.path();
    let before = precheck_git(root, &["rev-parse", "HEAD"]);
    fs::write(
        root.join("src/c.rs"),
        SELECTION_MODULE_C.replace("    3\n", "    4\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "fix");
    let previous = selection_failures_record(root, &before, "a::");
    (fixture, before, head, previous)
}

#[test]
fn test_run_failures_refuses_a_base_other_than_the_recorded_head() {
    let (fixture, before, head, previous) = failures_refusal_repo();
    let root = fixture.path();
    let stderr = failures_refused(root, previous.to_str().unwrap(), &head, &head);
    assert!(stderr.contains(&before), "{stderr}");
    assert!(stderr.contains("--base"), "{stderr}");
    // The recorded head as the base runs.
    let (code, _) = selection_failures_run(root, previous.to_str().unwrap(), &before, &head);
    assert_eq!(code, Some(0));
}

#[test]
fn test_run_failures_refuses_a_base_that_is_no_commit() {
    let (fixture, _before, head, previous) = failures_refusal_repo();
    let root = fixture.path();
    let unknown_id = "1".repeat(40);
    for base in ["no-such-revision", "HEAD:src/lib.rs", unknown_id.as_str()] {
        let stderr = failures_refused(root, previous.to_str().unwrap(), base, &head);
        assert!(stderr.contains("is no commit"), "{base}: {stderr}");
    }
}

#[test]
fn test_run_failures_refuses_an_unreadable_or_invalid_record() {
    let (fixture, before, head, previous) = failures_refusal_repo();
    let root = fixture.path();
    let stderr = failures_refused(root, "missing/run.json", &before, &head);
    assert!(stderr.contains("unreadable"), "{stderr}");
    for invalid in ["{", "[]", "7"] {
        fs::write(&previous, invalid).unwrap();
        let stderr = failures_refused(root, previous.to_str().unwrap(), &before, &head);
        assert!(stderr.contains("cannot be used"), "{invalid}: {stderr}");
    }
}

#[test]
fn test_run_failures_refuses_a_record_without_head() {
    let (fixture, before, head, previous) = failures_refusal_repo();
    let root = fixture.path();
    for record in ["{\"schema_version\": 9}", "{\"head\": null}"] {
        fs::write(&previous, record).unwrap();
        let stderr = failures_refused(root, previous.to_str().unwrap(), &before, &head);
        assert!(stderr.contains("has no head"), "{record}: {stderr}");
    }
}

#[test]
fn test_run_failures_refuses_an_incomplete_record() {
    let (fixture, before, head, previous) = failures_refusal_repo();
    let root = fixture.path();
    let record = serde_json::json!({
        "schema_version": 1, "head": before, "prompt": null, "selection": [], "units": [],
        "issues": [], "stages": [{"name": "entry"}, {"name": "precheck"}],
    });
    fs::write(&previous, record.to_string()).unwrap();
    let stderr = failures_refused(root, previous.to_str().unwrap(), &before, &head);
    assert!(stderr.contains("incomplete"), "{stderr}");
    assert!(stderr.contains("task mode"), "{stderr}");
    assert!(stderr.contains("affected mode"), "{stderr}");
    assert!(!stderr.contains("  "), "no double space: {stderr}");
}

#[test]
fn test_run_redecide_failures_run_reruns_failed_and_never_run_units_beside_the_fix_diff() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    fs::write(
        root.join("src/c.rs"),
        SELECTION_MODULE_C.replace("    3\n", "    4\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "fix");
    let unit = |id: &str, filter: &str| units_test_unit(id, "--lib", Some(filter), &[]);
    let previous = ".dev/pipeline/test-runs/earlier/run.json";
    ledger_write(
        root,
        previous,
        &serde_json::json!({
            "schema_version": 1, "head": base, "prompt": null,
            "selection": [
                unit("unit-001", "a::"),
                unit("unit-002", "b::"),
                unit("unit-003", "tests::a_case"),
            ],
            "units": [
                {"unit_id": "unit-001", "status": "failed"},
                {"unit_id": "unit-003", "status": "passed"},
            ],
            "issues": [{"kind": "case-failed", "unit_id": "unit-001"}],
        })
        .to_string(),
    );
    let (code, record) = selection_failures_run(root, previous, &base, &head);
    assert_eq!(code, Some(0), "{record}");
    assert_eq!(
        selection_commands(&record),
        [
            "cargo test -p fixture --lib a::",
            "cargo test -p fixture --lib b::",
            "cargo test -p fixture --lib c::",
        ]
    );
    assert_eq!(record["selection_base"], base.as_str());
    assert!(units_non_list(&record)
        .iter()
        .all(|unit| unit["status"] == "passed"));
}

/// The earlier record is the one that the engine wrote itself.
#[test]
fn test_run_redecide_a_failed_build_runs_every_selected_unit_again() {
    let (fixture, _) = shared_build_repo();
    let root = fixture.path();
    // Every target that cargo tests needs a case, also the binary.
    let main = format!(
        "{keyword} {}() {{}}\n\n#[test]\n{keyword} bin_case() {{}}\n",
        "main",
        keyword = "fn"
    );
    fs::write(root.join("src/main.rs"), main).unwrap();
    let base = precheck_commit(root, "binary case");
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    missing_value\n"),
    )
    .unwrap();
    let broken = precheck_commit(root, "broken");
    let (code, first) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &broken],
    );
    assert_eq!(code, Some(1), "{first}");
    assert!(units_non_list(&first).is_empty(), "{first}");
    assert_eq!(first["selection_base"], base.as_str());
    fs::write(root.join("src/a.rs"), SELECTION_MODULE_A).unwrap();
    let fixed = precheck_commit(root, "fixed");
    let previous = format!(
        ".dev/pipeline/test-runs/{}/run.json",
        first["run_id"].as_str().unwrap()
    );
    let (code, second) = selection_failures_run(root, &previous, &broken, &fixed);
    assert_eq!(code, Some(0), "{second}");
    let commands = selection_commands(&second);
    assert!(!selection_commands(&first).is_empty(), "{first}");
    for command in selection_commands(&first) {
        assert!(commands.contains(&command), "{command}: {commands:?}");
    }
    let passed = units_non_list(&second);
    assert!(
        !passed.is_empty() && passed.iter().all(|unit| unit["status"] == "passed"),
        "{second}"
    );
}

#[test]
fn test_run_redecide_a_build_failure_without_a_unit_builds_the_head_again() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    missing_value\n"),
    )
    .unwrap();
    let broken = precheck_commit(root, "broken");
    let previous = ".dev/pipeline/test-runs/earlier/run.json";
    ledger_write(
        root,
        previous,
        &serde_json::json!({
            "schema_version": 1, "head": broken, "prompt": null, "base": base,
            "selection": [], "units": [],
            "issues": [{
                "kind": "build-failed", "unit_id": null, "path": root.display().to_string(),
            }],
        })
        .to_string(),
    );
    let (code, record) = selection_failures_run(root, previous, &broken, &broken);
    assert_eq!(code, Some(1), "{record}");
    assert!(selection_commands(&record).is_empty(), "{record}");
    assert!(
        precheck_stage_names(&record).contains(&"build".to_owned()),
        "{record}"
    );
    let kinds: Vec<String> = precheck_issues(&record)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(kinds, ["build-failed"], "{record}");
    assert!(record.get("notes").is_none(), "{record}");
}

#[test]
fn test_run_compile_tree_a_run_that_stops_at_the_precheck_selects_and_names_its_base() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    selection_prompt(root, &base[..12], &base, "");
    fs::write(root.join("scratch.txt"), "unrecorded\n").unwrap();
    let (code, record) = precheck_run(root, &shared_build_args());
    assert_ne!(code, Some(0));
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection"]
    );
    assert_eq!(record["selection_base"], base.as_str());
}

/// A one-package repository whose git calls read no config of the machine.
struct CompileTreeFixture {
    directory: TempDir,
    root: std::path::PathBuf,
}

impl CompileTreeFixture {
    /// The library holds the modules `a` and `c`, each with one test. The state file is tracked.
    fn compile_tree_new() -> Self {
        let directory = TempDir::new().unwrap();
        let root = directory.path().join("repo");
        fs::write(directory.path().join("gitconfig"), "").unwrap();
        let fixture = Self { directory, root };
        for (path, text) in [
            (".gitignore", ".dev/pipeline/\ntarget/\n"),
            (
                "Cargo.toml",
                "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
            ),
            ("src/lib.rs", "mod a;\nmod c;\n"),
            ("src/a.rs", SELECTION_MODULE_A),
            ("src/c.rs", SELECTION_MODULE_C),
            (".dev/state.md", "state\n"),
        ] {
            ledger_write(&fixture.root, path, text);
        }
        let lock = std::process::Command::new("cargo")
            .current_dir(&fixture.root)
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap();
        assert!(lock.status.success(), "{lock:?}");
        fixture.compile_tree_git(&["init", "-q"]);
        fixture.compile_tree_git(&["config", "core.autocrlf", "false"]);
        fixture.compile_tree_commit("base");
        fixture
    }

    fn compile_tree_command(&self, program: &str) -> std::process::Command {
        let mut command = std::process::Command::new(program);
        command
            .current_dir(&self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.directory.path().join("gitconfig"));
        command
    }

    fn compile_tree_git_output(&self, mut command: std::process::Command, args: &[&str]) -> String {
        let output = command
            .args(["-c", "user.name=alpha"])
            .args(["-c", "user.email=alpha@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn compile_tree_git(&self, args: &[&str]) -> String {
        self.compile_tree_git_output(self.compile_tree_command("git"), args)
    }

    fn compile_tree_commit(&self, message: &str) -> String {
        self.compile_tree_git(&["add", "-A"]);
        self.compile_tree_git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.compile_tree_git(&["rev-parse", "HEAD"])
    }

    /// Changes the value that the function of module `c` returns.
    fn compile_tree_change_c(&self, value: &str) {
        let text = SELECTION_MODULE_C.replace("    3\n", &format!("    {value}\n"));
        ledger_write(&self.root, "src/c.rs", &text);
    }

    fn compile_tree_change_a(&self) {
        let text = SELECTION_MODULE_A.replace("    1\n", "    2\n");
        ledger_write(&self.root, "src/a.rs", &text);
    }

    fn compile_tree_run(&self, args: &[&str]) -> (Option<i32>, serde_json::Value) {
        let output = self
            .compile_tree_command(env!("CARGO_BIN_EXE_gal"))
            .arg("test-run")
            .args(args)
            .output()
            .unwrap();
        let path = test_run_record_path(&output);
        let record = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        (output.status.code(), record)
    }

    fn compile_tree_affected(&self, base: &str, head: &str) -> (Option<i32>, serde_json::Value) {
        self.compile_tree_run(&["--mode", "affected", "--base", base, "--head", head])
    }

    /// A failures run over a record in which the test of module `c` failed at `base`.
    fn compile_tree_failures(&self, base: &str, head: &str) -> (Option<i32>, serde_json::Value) {
        let previous = self.root.join(".dev/pipeline/test-runs/earlier/run.json");
        let record = serde_json::json!({
            "schema_version": 1, "head": base, "prompt": null,
            "selection": [units_test_unit("unit-001", "--lib", Some("c::"), &[])],
            "units": [{"unit_id": "unit-001", "status": "failed"}], "issues": [],
        });
        fs::create_dir_all(previous.parent().unwrap()).unwrap();
        fs::write(&previous, record.to_string()).unwrap();
        self.compile_tree_run(&[
            "--mode",
            "failures",
            "--previous",
            previous.to_str().unwrap(),
            "--base",
            base,
            "--head",
            head,
        ])
    }
}

/// The one gap about the compile tree, which names both trees, beside units that all ran.
fn compile_tree_expect_gap(
    fixture: &CompileTreeFixture,
    head: &str,
    code: Option<i32>,
    record: &serde_json::Value,
) {
    assert_eq!(code, Some(1), "{record}");
    let details = selection_details(record);
    assert_eq!(details.len(), 1, "{record}");
    assert!(details[0].starts_with("uncommitted: "), "{record}");
    assert_eq!(record["issues"][0]["kind"], "scope-gap", "{record}");
    // The state file is the only file of the fixture that no compiler reads.
    let index = fixture.directory.path().join("expected.index");
    let compile_tree = |read: &str, add: bool| {
        let git = |args: &[&str]| {
            let mut command = fixture.compile_tree_command("git");
            command.env("GIT_INDEX_FILE", &index);
            fixture.compile_tree_git_output(command, args)
        };
        git(&["read-tree", read]);
        if add {
            git(&["add", "-A", "--", ".", ":(exclude,glob)[.]dev/pipeline/**"]);
        }
        git(&["rm", "-q", "--cached", "--ignore-unmatch", ".dev/state.md"]);
        git(&["write-tree"])
    };
    for tree in [compile_tree("HEAD", true), compile_tree(head, false)] {
        assert!(details[0].contains(&tree), "{tree}: {record}");
    }
    let stages = precheck_stage_names(record);
    assert!(stages.contains(&"build".to_owned()), "{record}");
    assert!(stages.contains(&"units".to_owned()), "{record}");
    let units = units_non_list(record);
    assert!(
        !units.is_empty() && units.iter().all(|unit| unit["status"] == "passed"),
        "{record}"
    );
}

#[test]
fn test_run_compile_tree_affected_run_with_an_uncommitted_source_change_reports_it() {
    let fixture = CompileTreeFixture::compile_tree_new();
    let base = fixture.compile_tree_git(&["rev-parse", "HEAD"]);
    fixture.compile_tree_change_c("4");
    let head = fixture.compile_tree_commit("change");
    fixture.compile_tree_change_a();
    let (code, record) = fixture.compile_tree_affected(&base, &head);
    compile_tree_expect_gap(&fixture, &head, code, &record);
}

#[test]
fn test_run_compile_tree_failures_run_with_an_uncommitted_source_change_reports_it() {
    let fixture = CompileTreeFixture::compile_tree_new();
    let base = fixture.compile_tree_git(&["rev-parse", "HEAD"]);
    fixture.compile_tree_change_c("4");
    let head = fixture.compile_tree_commit("change");
    fixture.compile_tree_change_a();
    let (code, record) = fixture.compile_tree_failures(&base, &head);
    compile_tree_expect_gap(&fixture, &head, code, &record);
}

#[test]
fn test_run_compile_tree_affected_run_for_a_head_that_is_not_checked_out_reports_it() {
    let fixture = CompileTreeFixture::compile_tree_new();
    let base = fixture.compile_tree_git(&["rev-parse", "HEAD"]);
    fixture.compile_tree_change_c("4");
    let named = fixture.compile_tree_commit("named");
    fixture.compile_tree_change_a();
    fixture.compile_tree_commit("checked out");
    let (code, record) = fixture.compile_tree_affected(&base, &named);
    compile_tree_expect_gap(&fixture, &named, code, &record);
}

#[test]
fn test_run_compile_tree_failures_run_for_a_head_that_is_not_checked_out_reports_it() {
    let fixture = CompileTreeFixture::compile_tree_new();
    let base = fixture.compile_tree_git(&["rev-parse", "HEAD"]);
    fixture.compile_tree_change_c("4");
    let named = fixture.compile_tree_commit("named");
    fixture.compile_tree_change_a();
    fixture.compile_tree_commit("checked out");
    let (code, record) = fixture.compile_tree_failures(&base, &named);
    compile_tree_expect_gap(&fixture, &named, code, &record);
}

#[test]
fn test_run_compile_tree_changed_state_file_gives_no_gap() {
    let fixture = CompileTreeFixture::compile_tree_new();
    let base = fixture.compile_tree_git(&["rev-parse", "HEAD"]);
    fixture.compile_tree_change_c("4");
    let head = fixture.compile_tree_commit("change");
    ledger_write(&fixture.root, ".dev/state.md", "state two\n");
    ledger_write(&fixture.root, ".dev/plans/alpha.md", "plan\n");
    let (code, record) = fixture.compile_tree_affected(&base, &head);
    assert_eq!(code, Some(0), "{record}");
    assert_eq!(record["issues"], serde_json::json!([]), "{record}");
    assert!(!units_non_list(&record).is_empty(), "{record}");
}

#[test]
fn test_run_compile_tree_snapshot_tree_passed_as_the_head_gives_no_gap() {
    let fixture = CompileTreeFixture::compile_tree_new();
    fixture.compile_tree_change_c("4");
    let index = fixture.directory.path().join("snapshot.index");
    let snapshot = |args: &[&str]| {
        let mut command = fixture.compile_tree_command("git");
        command.env("GIT_INDEX_FILE", &index);
        fixture.compile_tree_git_output(command, args)
    };
    snapshot(&["read-tree", "HEAD"]);
    snapshot(&["add", "-A", "--", ".", ":(exclude).dev"]);
    let tree = snapshot(&["write-tree"]);
    let base = fixture.compile_tree_git(&["rev-parse", "HEAD"]);
    let (code, record) = fixture.compile_tree_affected(&base, &tree);
    assert_eq!(code, Some(0), "{record}");
    assert_eq!(record["issues"], serde_json::json!([]), "{record}");
    assert!(!units_non_list(&record).is_empty(), "{record}");
}

#[test]
fn test_run_compile_tree_failures_refuses_a_precheck_stopped_record() {
    let fixture = CompileTreeFixture::compile_tree_new();
    let base = fixture.compile_tree_git(&["rev-parse", "HEAD"]);
    fixture.compile_tree_change_c("4");
    ledger_write(&fixture.root, "stray.txt", "unowned\n");
    let stopped_head = fixture.compile_tree_commit("change with a path that nothing owns");
    let (code, stopped) = fixture.compile_tree_affected(&base, &stopped_head);
    assert_eq!(code, Some(1), "{stopped}");
    assert_eq!(
        precheck_stage_names(&stopped),
        ["entry", "precheck", "selection"]
    );
    assert!(stopped["units"].as_array().unwrap().is_empty(), "{stopped}");
    let selected = selection_commands(&stopped);
    assert_eq!(selected, ["cargo test -p fixture --lib"], "{stopped}");
    // The precheck and the selection report the path, which the record lists once.
    let unclassified: Vec<_> = precheck_issues(&stopped)
        .into_iter()
        .filter(|(kind, _)| kind == "unclassified-path")
        .collect();
    assert_eq!(unclassified.len(), 1, "{stopped}");
    assert!(
        selection_details(&stopped)
            .iter()
            .any(|detail| detail.starts_with("ledger: none of the 1 selected units")),
        "{stopped}"
    );
    fs::remove_file(fixture.root.join("stray.txt")).unwrap();
    let fixed = fixture.compile_tree_commit("remove the path");
    let previous = format!(
        ".dev/pipeline/test-runs/{}/run.json",
        stopped["run_id"].as_str().unwrap()
    );
    // The record is incomplete, because of the scope gap that names no path. Failures mode
    // refuses it and points to the other modes.
    let stderr = failures_refused(&fixture.root, &previous, &stopped_head, &fixed);
    assert!(stderr.contains("incomplete"), "{stderr}");
    assert!(stderr.contains("task mode"), "{stderr}");
    assert!(stderr.contains("affected mode"), "{stderr}");
    assert!(!stderr.contains("  "), "no double space: {stderr}");
}

const SHARED_BUILD_ACCEPT_A: &str =
    "  - **Acceptance**: `cargo test -p fixture --lib a::tests::a_case -- --exact`";
const SHARED_BUILD_ACCEPT_B: &str =
    "  - **Acceptance**: `cargo test -p fixture --lib b::tests::b_case -- --exact`";

/// The selection fixture with the engine's own output ignored, so repeated runs stay clean.
fn shared_build_repo() -> (TempDir, String) {
    let (fixture, _base) = selection_repo();
    let root = fixture.path();
    fs::write(root.join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
    let base = precheck_commit(root, "ignore engine output");
    (fixture, base)
}

fn shared_build_args() -> Vec<&'static str> {
    vec![
        "--mode",
        "task",
        "--prompt",
        ".dev/plans/alpha.prompt.md",
        "--task",
        "alpha",
    ]
}

fn shared_build_records(root: &Path) -> Vec<serde_json::Value> {
    let runs = root.join(".dev/pipeline/alpha/test-runs");
    let mut records = Vec::new();
    for entry in fs::read_dir(runs).unwrap() {
        let path = entry.unwrap().path().join("run.json");
        records.push(serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap());
    }
    records
}

fn shared_build_stage_names(record: &serde_json::Value) -> Vec<String> {
    precheck_stage_names(record)
}

fn shared_build_spawn(root: &Path) -> std::process::Child {
    std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .arg("test-run")
        .args(shared_build_args())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

fn shared_build_finish(child: std::process::Child) -> (Option<i32>, serde_json::Value) {
    let output = child.wait_with_output().unwrap();
    let record = serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap())
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    (output.status.code(), record)
}

#[test]
fn test_run_shared_build_sequential_selections_build_once() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    selection_prompt(root, &base, &base, SHARED_BUILD_ACCEPT_A);
    let (code, first) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&first));
    assert_eq!(first["build_reused"], false);
    assert!(first["build_id"].is_string());
    assert_eq!(
        shared_build_stage_names(&first),
        ["entry", "precheck", "selection", "build", "list", "units"]
    );
    selection_prompt(root, &base, &base, SHARED_BUILD_ACCEPT_B);
    let (code, second) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&second));
    assert_eq!(second["build_reused"], true);
    assert_eq!(first["build_id"], second["build_id"]);
    assert_eq!(first["build_key"], second["build_key"]);
    let records = shared_build_records(root);
    assert_eq!(records.len(), 2);
    assert_eq!(
        records
            .iter()
            .filter(|record| record["build_reused"] == false)
            .count(),
        1
    );
    let units = second["units"].as_array().unwrap();
    assert!(units.iter().any(|unit| {
        unit["unit_id"].as_str().unwrap().starts_with("list-") && unit["status"] == "passed"
    }));
    assert!(units
        .iter()
        .any(|unit| unit["unit_id"] == "unit-001" && unit["status"] == "passed"));
    assert!(units
        .iter()
        .all(|unit| unit["build_id"] == second["build_id"]));
}

#[test]
fn test_run_shared_build_concurrent_processes_share_one_build() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    selection_prompt(root, &base, &base, SHARED_BUILD_ACCEPT_A);
    let first = shared_build_spawn(root);
    let second = shared_build_spawn(root);
    let (first_code, first) = shared_build_finish(first);
    let (second_code, second) = shared_build_finish(second);
    assert_eq!(first_code, Some(0), "{:?}", selection_details(&first));
    assert_eq!(second_code, Some(0), "{:?}", selection_details(&second));
    let fresh = [&first, &second]
        .iter()
        .filter(|record| record["build_reused"] == false)
        .count();
    assert_eq!(fresh, 1, "exactly one run builds");
    assert!(first["build_id"].is_string());
    assert_eq!(first["build_id"], second["build_id"]);
}

#[test]
fn test_run_shared_build_waits_for_a_holder_with_another_key() {
    let (fixture, _base) = shared_build_repo();
    let root = fixture.path();
    let marker = root.join("slow-started.marker");
    let gate = TempDir::new().unwrap();
    let release = gate.path().join("release.marker");
    let slow = format!(
        "{}    #[test]\n{}",
        shared_build_item("a_case", ""),
        shared_build_item(
            "slow_case",
            &format!(
                "\n        std::fs::write({marker:?}, \"started\").unwrap();\n        let held = std::time::Instant::now();\n        while !std::path::Path::new({release:?}).exists() {{\n            assert!(held.elapsed().as_secs() < 240, \"never released\");\n            std::thread::sleep(std::time::Duration::from_millis(50));\n        }}\n    "
            )
        ),
    );
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace(&shared_build_item("a_case", ""), &slow),
    )
    .unwrap();
    let first_head = precheck_commit(root, "slow case");
    selection_prompt(
        root,
        &first_head,
        &first_head,
        "  - **Acceptance**: `cargo test -p fixture --lib slow_case`",
    );
    let mut holder = shared_build_spawn(root);
    let started = Instant::now();
    while !marker.exists() {
        if holder.try_wait().unwrap().is_some() || started.elapsed().as_secs() > 280 {
            let (code, record) = shared_build_finish(holder);
            panic!(
                "the holder never started its unit: {code:?} {:?}",
                selection_details(&record)
            );
        }
        thread::sleep(std::time::Duration::from_millis(100));
    }
    fs::write(
        root.join("src/c.rs"),
        SELECTION_MODULE_C.replace("    3\n", "    5\n"),
    )
    .unwrap();
    let second_head = precheck_commit(root, "different version");
    selection_prompt(root, &second_head, &second_head, SHARED_BUILD_ACCEPT_A);
    let mut waiter = shared_build_spawn(root);
    let mut waiter_lines =
        std::io::BufRead::lines(std::io::BufReader::new(waiter.stderr.take().unwrap()));
    // The holder is released only after this line, so a slow waiter cannot miss the hold.
    let waited = waiter_lines
        .by_ref()
        .any(|line| line.unwrap() == "TEST_RUN_WAIT: capacity budget");
    if waited {
        // The waiter started its wait clock before it printed the line.
        thread::sleep(std::time::Duration::from_millis(500));
    }
    fs::write(&release, "release").unwrap();
    waiter_lines.for_each(drop);
    let (code, waiter) = shared_build_finish(waiter);
    let (holder_code, holder) = shared_build_finish(holder);
    assert!(waited, "the waiter never waited for the budget: {waiter}");
    assert_eq!(holder_code, Some(0), "{:?}", selection_details(&holder));
    assert_eq!(code, Some(0), "{:?}", selection_details(&waiter));
    assert_ne!(holder["build_key"], waiter["build_key"]);
    assert_ne!(holder["build_id"], waiter["build_id"]);
    let build_stage = waiter["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stage| stage["name"] == "build")
        .unwrap();
    assert!(
        build_stage["wait_ms"].as_u64().unwrap() >= 500,
        "{build_stage}"
    );
}

/// Runs the shared-build selection with a private user home. `config` is the text of the
/// machine config in that home, and `None` leaves the home without one.
fn capacity_config_run(config: Option<&str>) -> (TempDir, TempDir, std::process::Output) {
    let (fixture, base) = shared_build_repo();
    selection_prompt(fixture.path(), &base, &base, SHARED_BUILD_ACCEPT_A);
    let home = TempDir::new().unwrap();
    if let Some(text) = config {
        let directory = home.path().join(".gal").join("config");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("config.json"), text).unwrap();
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(fixture.path())
        .arg("test-run")
        .args(shared_build_args())
        .envs(consumer_toolchain_env())
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .unwrap();
    (fixture, home, output)
}

/// Asserts a passed run whose every acquire reported `slots` and `memory_mib` from `source`.
fn capacity_assert_lines(output: &std::process::Output, slots: u64, memory_mib: u64, source: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let reported: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("TEST_RUN_CAPACITY:"))
        .collect();
    let expected = format!(
        "TEST_RUN_CAPACITY: unit_capacity={slots} unit_capacity_source={source} memory_mib={memory_mib} memory_mib_source={source}"
    );
    assert!(!reported.is_empty(), "{stderr}");
    assert!(reported.iter().all(|line| *line == expected), "{stderr}");
    let scheduled: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("REGRESSION CAPACITY:"))
        .collect();
    let expected = format!(
        "REGRESSION CAPACITY: slots={slots} estimated_cpu={slots} estimated_memory_mib={memory_mib} heavy=1"
    );
    assert!(!scheduled.is_empty(), "{stdout}");
    assert!(scheduled.iter().all(|line| *line == expected), "{stdout}");
}

#[test]
fn test_run_capacity_without_config_follows_the_cpu_formula() {
    let slots = thread::available_parallelism().map_or(1, |n| n.get().min(3).max(n.get() / 3));
    let slots = slots as u64;
    let (_fixture, _home, output) = capacity_config_run(None);
    capacity_assert_lines(&output, slots, slots * 512, "auto");
}

#[test]
fn test_run_capacity_uses_both_configured_values() {
    let (_fixture, _home, output) =
        capacity_config_run(Some(r#"{"testRun":{"unitCapacity":2,"memoryMib":1024}}"#));
    capacity_assert_lines(&output, 2, 1024, "config");
}

#[test]
fn test_run_capacity_malformed_config_fails_the_run() {
    let (_fixture, home, output) = capacity_config_run(Some(r#"{"testRun":{"unitCapacity":0}}"#));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap()).unwrap();
    let path = home.path().join(".gal").join("config").join("config.json");
    let expected = format!(
        "{}: testRun.unitCapacity must be a positive integer, got 0",
        path.display()
    );
    // The record escapes backslashes, so compare against the JSON form of the text.
    let expected = serde_json::to_string(&expected).unwrap();
    assert!(
        record.to_string().contains(expected.trim_matches('"')),
        "{record}"
    );
    assert!(
        record["units"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|unit| unit["status"] != "passed"),
        "{record}"
    );
}

#[test]
fn test_run_shared_build_next_task_baseline_reuses_the_previous_build() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    selection_prompt(root, &base, &base, SHARED_BUILD_ACCEPT_A);
    let (code, previous) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&previous));
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    2\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "next task");
    selection_prompt(
        root,
        &base,
        &head,
        "  - **Baseline**: `cargo test -p fixture --lib a::tests::a_case -- --exact`\n  - **Acceptance**: `cargo test -p fixture --lib b::tests::b_case -- --exact`",
    );
    let (code, next) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&next));
    assert_eq!(next["build_reused"], false, "a new commit builds again");
    assert_ne!(next["build_id"], previous["build_id"]);
    assert_ne!(next["build_key"], previous["build_key"]);
    let baseline = next["selection"]
        .as_array()
        .unwrap()
        .iter()
        .find(|unit| unit["kind"] == "baseline")
        .expect("a baseline unit");
    let units = next["units"].as_array().unwrap();
    let ran = units
        .iter()
        .find(|unit| unit["unit_id"] == baseline["id"])
        .expect("the baseline unit ran");
    assert_eq!(ran["build_id"], previous["build_id"]);
    assert!(units
        .iter()
        .any(|unit| unit["build_id"] == next["build_id"] && unit["unit_id"] != baseline["id"]));
}

const CLAUDE_MARKDOWN_PATH: &str = ".claude/skills/demo/SKILL.md";

/// The shared-build fixture with a documentation check that reads README.md only.
fn claude_markdown_repo() -> (TempDir, String) {
    let (fixture, _base) = shared_build_repo();
    let root = fixture.path();
    build_stamp_prepare_affected(root);
    let base = precheck_commit(root, "affected targets");
    // The documentation check is trusted only against a recorded common base.
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    (fixture, base)
}

/// Commits a source change together with the Markdown under .claude/.
fn claude_markdown_commit_beside_source(root: &Path) -> String {
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    2\n"),
    )
    .unwrap();
    ledger_write(root, CLAUDE_MARKDOWN_PATH, "text\n");
    precheck_commit(root, "source and claude markdown")
}

/// The run reached selection and reports nothing that marks a path as unknown to selection.
fn claude_markdown_expect_a_known_path(record: &serde_json::Value) {
    assert!(
        precheck_stage_names(record)
            .iter()
            .any(|name| *name == "selection"),
        "{record}"
    );
    assert!(
        precheck_issues(record)
            .iter()
            .all(|(kind, _)| kind != "unclassified-path"),
        "{record}"
    );
    let uncovered = format!("ledger: no selected test covers the change of {CLAUDE_MARKDOWN_PATH}");
    assert!(
        selection_details(record).iter().all(|detail| {
            !detail.contains("ledger: no Cargo target owns") && !detail.contains(&uncovered)
        }),
        "{record}"
    );
}

/// The run passed, and the path has the documentation note as its only note.
fn claude_markdown_expect_the_note(code: Option<i32>, record: &serde_json::Value) {
    assert_eq!(code, Some(0), "{record}");
    claude_markdown_expect_a_known_path(record);
    assert!(precheck_issues(record).is_empty(), "{record}");
    let notes: Vec<_> = ledger_notes(record)
        .into_iter()
        .filter(|(path, _)| path == CLAUDE_MARKDOWN_PATH)
        .map(|(_, detail)| detail)
        .collect();
    assert_eq!(
        notes,
        [format!(
            "ledger: no documentation check and no test reads {CLAUDE_MARKDOWN_PATH}"
        )],
        "{record}"
    );
    assert!(!units_non_list(record).is_empty(), "{record}");
}

#[test]
fn test_run_claude_markdown_beside_other_units_gets_the_documentation_note() {
    let (fixture, base) = claude_markdown_repo();
    let root = fixture.path();
    let head = claude_markdown_commit_beside_source(root);
    selection_prompt(root, &base, &head, SHARED_BUILD_ACCEPT_A);
    let (code, record) = precheck_run(root, &shared_build_args());
    claude_markdown_expect_the_note(code, &record);
}

#[test]
fn test_run_claude_markdown_affected_run_gets_the_documentation_note() {
    let (fixture, base) = claude_markdown_repo();
    let root = fixture.path();
    let head = claude_markdown_commit_beside_source(root);
    let (code, record) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    claude_markdown_expect_the_note(code, &record);
}

#[test]
fn test_run_claude_markdown_failures_run_gets_the_documentation_note() {
    let (fixture, base) = claude_markdown_repo();
    let root = fixture.path();
    // The previous run ends before the Markdown exists, so it cannot carry the path over.
    fs::write(
        root.join("src/b.rs"),
        SELECTION_MODULE_B.replace("() + 1", "() + 2"),
    )
    .unwrap();
    let middle = precheck_commit(root, "earlier source change");
    let (code, previous) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &middle],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&previous));
    let head = claude_markdown_commit_beside_source(root);
    let previous = format!(
        ".dev/pipeline/test-runs/{}/run.json",
        previous["run_id"].as_str().unwrap()
    );
    let (code, record) = precheck_run(
        root,
        &[
            "--mode",
            "failures",
            "--previous",
            &previous,
            "--base",
            &middle,
            "--head",
            &head,
        ],
    );
    claude_markdown_expect_the_note(code, &record);
}

#[test]
fn test_run_claude_markdown_alone_gets_the_doc_units_scope_gap() {
    let (fixture, base) = claude_markdown_repo();
    let root = fixture.path();
    let gap_of = |base: &str, path: &str| {
        ledger_write(root, path, "text\n");
        let head = precheck_commit(root, "one document");
        let (code, record) = precheck_run(
            root,
            &["--mode", "affected", "--base", base, "--head", &head],
        );
        assert_eq!(code, Some(1), "{record}");
        let gaps: Vec<_> = selection_details(&record)
            .into_iter()
            .filter(|detail| detail.starts_with("no-code-tests "))
            .collect();
        (head, gaps, record)
    };
    let (head, claude, record) = gap_of(&base, CLAUDE_MARKDOWN_PATH);
    claude_markdown_expect_a_known_path(&record);
    let (_, dev, _) = gap_of(&head, ".dev/research/note.md");
    assert_eq!(
        claude,
        ["no-code-tests includes a path outside trusted documentation checks"],
        "{record}"
    );
    assert_eq!(claude, dev);
}

/// Every unit other than a listing ran on the recorded build and passed, and no unit lost the
/// record of the build stage.
fn build_stamp_expect_units_on_the_recorded_build(record: &serde_json::Value) {
    let units = units_non_list(record);
    assert!(!units.is_empty(), "{record}");
    assert!(
        units
            .iter()
            .all(|unit| unit["status"] == "passed" && unit["build_id"] == record["build_id"]),
        "{record}"
    );
    assert!(
        selection_details(record)
            .iter()
            .all(|detail| !detail.contains("the build record is no longer available")),
        "{record}"
    );
}

#[test]
fn test_run_build_key_docs_only_commit_builds_again_and_a_rerun_reuses() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    selection_prompt(root, &base, &base, SHARED_BUILD_ACCEPT_A);
    let (code, first) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&first));
    // The state file reaches no compiler, so both commits have the same compile tree.
    fs::write(root.join(".dev/state.md"), "state\n").unwrap();
    let head = precheck_commit(root, "documents only");
    selection_prompt(root, &head, &head, SHARED_BUILD_ACCEPT_A);
    let (code, second) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&second));
    assert_eq!(second["build_reused"], false, "{second}");
    assert_ne!(second["build_key"], first["build_key"]);
    assert_ne!(second["build_id"], first["build_id"]);
    build_stamp_expect_units_on_the_recorded_build(&second);
    let (code, third) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&third));
    assert_eq!(third["build_reused"], true, "{third}");
    assert_eq!(third["build_key"], second["build_key"]);
    assert_eq!(third["build_id"], second["build_id"]);
}

#[test]
fn test_run_build_key_commit_of_a_working_copy_change_builds_again() {
    let (fixture, _base) = shared_build_repo();
    let root = fixture.path();
    build_stamp_prepare_affected(root);
    let base = precheck_commit(root, "affected targets");
    // The documentation check is trusted only against a recorded common base.
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    2\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "source change");
    fs::write(root.join(".dev/state.md"), "state\n").unwrap();
    let (code, working) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&working));
    assert_eq!(working["build_reused"], false, "{working}");
    build_stamp_expect_units_on_the_recorded_build(&working);
    let committed_head = precheck_commit(root, "the same documents");
    let (code, committed) = precheck_run(
        root,
        &[
            "--mode",
            "affected",
            "--base",
            &base,
            "--head",
            &committed_head,
        ],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&committed));
    assert_eq!(committed["build_reused"], false, "{committed}");
    assert_ne!(committed["build_key"], working["build_key"]);
    assert_ne!(committed["build_id"], working["build_id"]);
}

#[test]
fn test_run_build_key_baseline_units_run_on_the_build_stage_build() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    selection_prompt(
        root,
        &base,
        &base,
        "  - **Baseline**: `cargo test -p fixture --lib a::tests::a_case -- --exact`\n  - **Acceptance**: `cargo test -p fixture --lib b::tests::b_case -- --exact`",
    );
    let (code, record) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert!(
        record["selection"]
            .as_array()
            .unwrap()
            .iter()
            .any(|unit| unit["kind"] == "baseline"),
        "{record}"
    );
    build_stamp_expect_units_on_the_recorded_build(&record);
}

/// A build script that stamps the checked-out commit and watches the git paths that move with it.
/// The keyword is filled in later so fixture text never repeats it.
const BUILD_STAMP_SCRIPT: &str = r#"KEYWORD ENTRY() {
    let stamp_git = |args: &[&str]| {
        let output = std::process::Command::new("git").args(args).output().unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let reference = stamp_git(&["symbolic-ref", "-q", "HEAD"]);
    for name in ["HEAD", reference.as_str(), "packed-refs"] {
        if name.is_empty() {
            continue;
        }
        let path = stamp_git(&["rev-parse", "--path-format=absolute", "--git-path", name]);
        if std::path::Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    println!("cargo:rustc-env=FIXTURE_STAMP={}", stamp_git(&["rev-parse", "HEAD"]));
}
"#;

const BUILD_STAMP_CASE: &str = "stamp::tests::stamp_case";

/// Gives the bin target one case, because an affected run takes every target of a changed package.
/// Also declares a documentation check that git alone can run, so a change that no check reads is
/// only noted. The caller commits both files.
fn build_stamp_prepare_affected(root: &Path) {
    fs::write(
        root.join("src/main.rs"),
        format!(
            "{} {}() {{}}\n\n{UNITS_FAILING_MODULE_PREFIX}{}}}\n",
            "fn",
            "main",
            shared_build_item("bin_case", "")
        ),
    )
    .unwrap();
    fs::write(
        root.join(".dev/project.md"),
        "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"git --version\"]}}\n```\n",
    )
    .unwrap();
}

/// The shared-build fixture with a stamping build script and one case that prints the stamp.
fn build_stamp_repo() -> (TempDir, String) {
    let (fixture, _base) = shared_build_repo();
    let root = fixture.path();
    build_stamp_prepare_affected(root);
    fs::write(
        root.join("build.rs"),
        BUILD_STAMP_SCRIPT
            .replace("KEYWORD", "fn")
            .replace("ENTRY", "main"),
    )
    .unwrap();
    let printing = "\n        println!(\"stamp={}\", env!(\"FIXTURE_STAMP\"));\n    ";
    fs::write(
        root.join("src/stamp.rs"),
        format!(
            "{UNITS_FAILING_MODULE_PREFIX}{}}}\n",
            shared_build_item("stamp_case", printing)
        ),
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "mod a;\nmod b;\nmod c;\nmod stamp;\n",
    )
    .unwrap();
    let base = precheck_commit(root, "stamping build script");
    // The documentation check is trusted only against a recorded common base.
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    (fixture, base)
}

/// The stamp that the test binary of one recorded build prints. `scope` holds the slot dirs.
fn build_stamp_printed(scope: &Path, build_id: &serde_json::Value) -> String {
    assert!(build_id.is_string(), "{build_id}");
    let build = ["cargo-target-base", "cargo-target-head"]
        .iter()
        .filter_map(|slot| fs::read_to_string(scope.join(slot).join("gal-build-record.json")).ok())
        .map(|text| serde_json::from_str::<serde_json::Value>(&text).unwrap())
        .find(|build| build["build_id"] == *build_id)
        .unwrap_or_else(|| panic!("no slot holds build {build_id}"));
    let binary = build["binaries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|binary| binary["test"] == true && binary["kind"] == "lib")
        .expect("a lib test binary");
    let output = std::process::Command::new(binary["path"].as_str().unwrap())
        .args([BUILD_STAMP_CASE, "--exact", "--nocapture"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let (_, after) = stdout
        .split_once("stamp=")
        .unwrap_or_else(|| panic!("no stamp in {stdout}"));
    after.split_whitespace().next().unwrap().to_owned()
}

#[test]
fn test_run_build_key_baseline_checkout_stamps_the_base_commit() {
    let (fixture, base) = build_stamp_repo();
    let root = fixture.path();
    // Both commits have the same compile tree, and no earlier run built the base commit.
    fs::write(root.join(".dev/state.md"), "state\n").unwrap();
    let head = precheck_commit(root, "documents only");
    selection_prompt(
        root,
        &base,
        &head,
        &format!(
            "  - **Baseline**: `cargo test -p fixture --lib {BUILD_STAMP_CASE} -- --exact`\n  - **Acceptance**: `cargo test -p fixture --lib {BUILD_STAMP_CASE} -- --exact`"
        ),
    );
    let (code, record) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    let baseline = record["selection"]
        .as_array()
        .unwrap()
        .iter()
        .find(|unit| unit["kind"] == "baseline")
        .expect("a baseline unit");
    let ran = units_non_list(&record)
        .into_iter()
        .find(|unit| unit["unit_id"] == baseline["id"])
        .expect("the baseline unit ran");
    assert_eq!(ran["status"], "passed", "{record}");
    assert_ne!(ran["build_id"], record["build_id"], "{record}");
    let scope = root.join(".dev/pipeline/alpha");
    assert_eq!(build_stamp_printed(&scope, &ran["build_id"]), base);
    assert_eq!(build_stamp_printed(&scope, &record["build_id"]), head);
}

#[test]
fn test_run_build_key_head_option_stamps_the_head_commit() {
    let (fixture, base) = build_stamp_repo();
    let root = fixture.path();
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace("    1\n", "    2\n"),
    )
    .unwrap();
    let head = precheck_commit(root, "source change");
    fs::write(root.join(".dev/state.md"), "state\n").unwrap();
    let workspace_head = precheck_commit(root, "one document more");
    let scope = root.join(".dev/pipeline/test-runs");
    // The workspace commit is built first, so a build shared across commits would serve the head.
    let (code, earlier) = precheck_run(
        root,
        &[
            "--mode",
            "affected",
            "--base",
            &base,
            "--head",
            &workspace_head,
        ],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&earlier));
    assert_eq!(
        build_stamp_printed(&scope, &earlier["build_id"]),
        workspace_head
    );
    let (code, record) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    build_stamp_expect_units_on_the_recorded_build(&record);
    assert_eq!(build_stamp_printed(&scope, &record["build_id"]), head);
}

fn build_recovery_broken_source() -> String {
    format!("pub {} broken( {{\n", "fn")
}

fn build_recovery_good_source() -> String {
    format!(
        "#[cfg(test)]\nmod tests {{\n    #[test]\n{}    #[test]\n{}}}\n",
        shared_build_item("passes", ""),
        shared_build_item("fails", "\n        assert_eq!(1, 2);\n    ")
    )
}

fn build_recovery_manifest(name: &str) -> String {
    format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n")
}

/// A two-package workspace where `broken` does not compile and `good` has one failing case.
fn build_recovery_repo(good_source: &str) -> (TempDir, String) {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    precheck_git(root, &["init", "-q", "-b", "main"]);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=[\"good\",\"broken\"]\nresolver=\"2\"\n",
    )
    .unwrap();
    let broken = build_recovery_broken_source();
    for (name, source) in [("good", good_source), ("broken", broken.as_str())] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            build_recovery_manifest(name),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), source).unwrap();
    }
    fs::write(root.join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let head = precheck_commit(root, "base");
    (fixture, head)
}

fn build_recovery_prompt(root: &Path, head: &str, fields: &str) {
    selection_prompt(root, head, head, fields);
}

fn build_recovery_issues(record: &serde_json::Value) -> Vec<(String, String)> {
    let mut issues: Vec<(String, String)> = record["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| {
            (
                issue["kind"].as_str().unwrap().to_owned(),
                issue["detail"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    issues.sort();
    issues
}

#[test]
fn test_run_build_recovery_partial_failure_lists_each_problem_and_replays() {
    let (fixture, head) = build_recovery_repo(&build_recovery_good_source());
    let root = fixture.path();
    build_recovery_prompt(
        root,
        &head,
        "  - **Acceptance**: `cargo test -p good --lib tests::fails -- --exact`\n  - `cargo test -p broken --lib anything -- --exact`",
    );
    let (code, first) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(1), "{:?}", build_recovery_issues(&first));
    let kinds: Vec<String> = build_recovery_issues(&first)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(kinds, ["build-failed", "case-failed"], "{first}");
    assert_eq!(first["build_reused"], false);
    let (code, again) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(1));
    assert_eq!(
        again["build_reused"], true,
        "a same-key rerun never recompiles"
    );
    assert_eq!(again["build_id"], first["build_id"]);
    let replayed: Vec<String> = build_recovery_issues(&again)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(replayed, kinds);
}

/// Compiles a `RUSTC` wrapper that forwards to the real compiler. While `marker` exists under
/// `control`, its `-vV` output carries one more line. While `flip-on-compile` exists, a compile
/// creates the marker.
fn build_recovery_wrapper(dir: &Path, control: &Path) -> std::path::PathBuf {
    let entry = format!("fn {}() {{", "main");
    let source = [
        "use std::io::Write;".to_owned(),
        entry,
        format!("    let control = std::path::PathBuf::from({:?});", control),
        "    let args: Vec<String> = std::env::args().skip(1).collect();".to_owned(),
        "    let mut command = std::process::Command::new(\"rustc\");".to_owned(),
        "    command.args(&args);".to_owned(),
        "    let code = if args.first().map(String::as_str) == Some(\"-vV\") {".to_owned(),
        "        let output = command.output().unwrap();".to_owned(),
        "        let mut out = std::io::stdout();".to_owned(),
        "        out.write_all(&output.stdout).unwrap();".to_owned(),
        "        if let Ok(text) = std::fs::read_to_string(control.join(\"marker\")) {".to_owned(),
        "            writeln!(out, \"wrapper-marker: {text}\").unwrap();".to_owned(),
        "        }".to_owned(),
        "        output.status.code().unwrap_or(1)".to_owned(),
        "    } else {".to_owned(),
        "        let status = command.status().unwrap();".to_owned(),
        "        if args.iter().any(|a| a == \"--crate-name\") && control.join(\"flip-on-compile\").exists() {".to_owned(),
        "            std::fs::write(control.join(\"marker\"), \"flipped\").unwrap();".to_owned(),
        "        }".to_owned(),
        "        status.code().unwrap_or(1)".to_owned(),
        "    };".to_owned(),
        "    std::process::exit(code);".to_owned(),
        "}".to_owned(),
    ]
    .join("\n");
    let source_path = dir.join("wrapper.rs");
    fs::write(&source_path, source).unwrap();
    let program = dir.join(format!("wrapper{}", std::env::consts::EXE_SUFFIX));
    let output = std::process::Command::new("rustc")
        .arg(&source_path)
        .arg("-o")
        .arg(&program)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    program
}

fn build_recovery_run_with(root: &Path, compiler: &Path) -> (Option<i32>, serde_json::Value) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .env("RUSTC", compiler)
        .arg("test-run")
        .args(shared_build_args())
        .output()
        .unwrap();
    let record = serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap())
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    (output.status.code(), record)
}

/// A repo whose lib compiles, plus the wrapper and its control directory. With `writes_marker`
/// the first case creates the wrapper marker while it runs.
fn build_recovery_swap_repo(writes_marker: bool) -> (TempDir, String, TempDir, std::path::PathBuf) {
    let (fixture, _) = selection_repo();
    let root = fixture.path();
    let control = TempDir::new().unwrap();
    let wrapper = build_recovery_wrapper(control.path(), control.path());
    fs::write(root.join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
    let case = if writes_marker {
        shared_build_item(
            "a_case",
            &format!(
                "\n        std::fs::write({:?}, \"swapped\").unwrap();\n    ",
                control.path().join("marker")
            ),
        )
    } else {
        shared_build_item("a_case", "")
    };
    fs::write(
        root.join("src/a.rs"),
        SELECTION_MODULE_A.replace(&shared_build_item("a_case", ""), &case),
    )
    .unwrap();
    let head = precheck_commit(root, "swap case");
    (fixture, head, control, wrapper)
}

const BUILD_RECOVERY_TWO_CASES: &str = "  - **Acceptance**: `cargo test -p fixture --lib a::tests::a_case -- --exact`\n  - `cargo test -p fixture --lib b::tests::b_case -- --exact`";

#[test]
fn test_run_build_recovery_toolchain_change_during_build_is_build_failed_for_each_case() {
    let (fixture, head, control, wrapper) = build_recovery_swap_repo(false);
    let root = fixture.path();
    selection_prompt(root, &head, &head, BUILD_RECOVERY_TWO_CASES);
    fs::write(control.path().join("flip-on-compile"), "1").unwrap();
    let (code, swapped) = build_recovery_run_with(root, &wrapper);
    assert_eq!(code, Some(1));
    let issues = build_recovery_issues(&swapped);
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(issues.iter().all(|(kind, detail)| kind == "build-failed"
        && detail.contains("toolchain changed during build")));
    assert_eq!(
        shared_build_stage_names(&swapped),
        ["entry", "precheck", "selection", "build"]
    );
    for slot in ["cargo-target-base", "cargo-target-head"] {
        assert!(!root
            .join(".dev/pipeline/alpha")
            .join(slot)
            .join("gal-build-record.json")
            .exists());
    }
    fs::remove_file(control.path().join("flip-on-compile")).unwrap();
    let (code, with_marker) = build_recovery_run_with(root, &wrapper);
    assert_eq!(code, Some(0), "{:?}", build_recovery_issues(&with_marker));
    fs::remove_file(control.path().join("marker")).unwrap();
    let (code, restored) = build_recovery_run_with(root, &wrapper);
    assert_eq!(code, Some(0), "{:?}", build_recovery_issues(&restored));
    assert_eq!(restored["build_reused"], false);
    assert_ne!(restored["build_key"], with_marker["build_key"]);
    assert_ne!(restored["build_id"], with_marker["build_id"]);
}

#[test]
fn test_run_build_recovery_toolchain_change_after_units_is_build_failed_for_each_case() {
    let (fixture, head, _control, wrapper) = build_recovery_swap_repo(true);
    let root = fixture.path();
    selection_prompt(root, &head, &head, BUILD_RECOVERY_TWO_CASES);
    let (code, swapped) = build_recovery_run_with(root, &wrapper);
    assert_eq!(code, Some(1));
    let issues = build_recovery_issues(&swapped);
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(issues.iter().all(|(kind, detail)| kind == "build-failed"
        && detail.contains("toolchain changed during execution")));
    assert!(swapped["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|unit| !unit["unit_id"].as_str().unwrap().starts_with("list-"))
        .all(|unit| unit["status"] == "invalidated"));
    let (code, rerun) = build_recovery_run_with(root, &wrapper);
    assert_eq!(code, Some(0), "{:?}", build_recovery_issues(&rerun));
    assert_ne!(rerun["build_key"], swapped["build_key"]);
    assert_ne!(rerun["build_id"], swapped["build_id"]);
}

#[test]
fn test_run_build_recovery_rewritten_binary_triggers_a_rebuild() {
    let (fixture, base) = shared_build_repo();
    let root = fixture.path();
    selection_prompt(root, &base, &base, SHARED_BUILD_ACCEPT_A);
    let (code, first) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&first));
    let mut damaged = None;
    for slot in ["cargo-target-base", "cargo-target-head"] {
        let path = root
            .join(".dev/pipeline/alpha")
            .join(slot)
            .join("gal-build-record.json");
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        if record["build_id"] == first["build_id"] {
            damaged = record["binaries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|binary| binary["test"] == true)
                .map(|binary| std::path::PathBuf::from(binary["path"].as_str().unwrap()));
        }
    }
    let binary = damaged.expect("a recorded test binary");
    let mut file = fs::OpenOptions::new().append(true).open(&binary).unwrap();
    std::io::Write::write_all(&mut file, b"rewritten").unwrap();
    drop(file);
    let (code, rebuilt) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", selection_details(&rebuilt));
    assert_eq!(rebuilt["build_reused"], false);
    assert_ne!(rebuilt["build_id"], first["build_id"]);
    assert_eq!(rebuilt["build_key"], first["build_key"]);
}

/// One indented test-module function. The keyword is joined here so fixture text never repeats it.
fn shared_build_item(name: &str, body: &str) -> String {
    format!("    {} {name}() {{{body}}}\n", "fn")
}

const UNITS_FAILING_MODULE_PREFIX: &str = "#[cfg(test)]\nmod tests {\n    #[test]\n";

/// The shared-build fixture plus a failing lib case, a target without cases, a custom harness
/// target, an integration case that prints its toolchain, and a trusted documentation command.
fn units_fixture() -> (TempDir, String) {
    let (fixture, _base) = shared_build_repo();
    let root = fixture.path();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!("{manifest}\n[[test]]\nname = \"custom\"\nharness = false\n\n[[test]]\nname = \"empty\"\n\n[[test]]\nname = \"other\"\n"),
    )
    .unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/custom.rs"),
        format!("{} {}() {{}}\n", "fn", "main"),
    )
    .unwrap();
    fs::write(root.join("tests/empty.rs"), "// no cases here\n").unwrap();
    let printing = "\n        println!(\"toolchain={}\", std::env::var(\"RUSTUP_TOOLCHAIN\").unwrap_or_default());\n    ";
    fs::write(
        root.join("tests/other.rs"),
        format!("#[test]\n{}", shared_build_item("other_case", printing)),
    )
    .unwrap();
    fs::write(
        root.join("src/d.rs"),
        format!(
            "{UNITS_FAILING_MODULE_PREFIX}{}}}\n",
            shared_build_item("fails", "\n        assert_eq!(1, 2);\n    ")
        ),
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), "mod a;\nmod b;\nmod c;\nmod d;\n").unwrap();
    fs::write(
        root.join(".dev/project.md"),
        "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"git --version\"]}}\n```\n",
    )
    .unwrap();
    let head = precheck_commit(root, "units fixture");
    (fixture, head)
}

fn units_test_unit(
    id: &str,
    selector: &str,
    filter: Option<&str>,
    harness: &[&str],
) -> serde_json::Value {
    let mut command = format!("cargo test -p fixture {selector}");
    if let Some(filter) = filter {
        command.push(' ');
        command.push_str(filter);
    }
    serde_json::json!({
        "id": id, "kind": "test", "package": "fixture", "selector": selector,
        "filter": filter, "exact": harness.contains(&"--exact"), "ignored": false,
        "harness": harness, "command": command, "bound_commit": null, "reason": "earlier",
    })
}

/// Writes a previous run record whose units all failed, so a failures run selects each of them.
fn units_previous_record(root: &Path, head: &str, selection: Vec<serde_json::Value>) -> String {
    let failed: Vec<serde_json::Value> = selection
        .iter()
        .map(|unit| serde_json::json!({"unit_id": unit["id"], "status": "failed"}))
        .collect();
    let record = serde_json::json!({
        "schema_version": 1, "head": head, "prompt": null, "selection": selection,
        "units": failed, "issues": [],
    });
    let path = root.join(".dev/pipeline/test-runs/earlier/run.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_string(&record).unwrap()).unwrap();
    path.to_str().unwrap().to_owned()
}

fn units_non_list(record: &serde_json::Value) -> Vec<serde_json::Value> {
    record["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|unit| !unit["unit_id"].as_str().unwrap().starts_with("list-"))
        .cloned()
        .collect()
}

#[test]
fn test_run_units_mixed_issues_collect_every_kind_and_the_command_runs_last() {
    let (fixture, head) = units_fixture();
    let root = fixture.path();
    let previous = units_previous_record(
        root,
        &head,
        vec![
            units_test_unit("unit-001", "--lib", Some("d::tests::fails"), &["--exact"]),
            units_test_unit("unit-002", "--test empty", None, &[]),
            units_test_unit("unit-003", "--test custom", None, &[]),
            units_test_unit("unit-004", "--lib", Some("a::tests::a_case"), &["--exact"]),
            serde_json::json!({
                "id": "unit-005", "kind": "command", "package": null, "selector": "",
                "filter": null, "exact": false, "ignored": false, "harness": [],
                "command": "git --version", "bound_commit": null, "reason": "earlier",
            }),
        ],
    );
    let (code, record) = precheck_run(
        root,
        &[
            "--mode",
            "failures",
            "--previous",
            &previous,
            "--base",
            &head,
            "--head",
            &head,
        ],
    );
    let issues = build_recovery_issues(&record);
    assert_eq!(code, Some(1), "{issues:?}");
    let kinds: Vec<String> = issues.iter().map(|(kind, _)| kind.clone()).collect();
    assert_eq!(
        kinds,
        ["case-failed", "unsupported-harness", "zero-cases"],
        "{issues:?}"
    );
    let run = units_non_list(&record);
    let passed: Vec<&str> = run
        .iter()
        .filter(|unit| unit["status"] == "passed")
        .map(|unit| unit["unit_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        passed.len(),
        2,
        "the other case and the command ran: {run:?}"
    );
    let command = run
        .iter()
        .find(|unit| {
            record["selection"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["id"] == unit["unit_id"] && entry["kind"] == "command")
        })
        .expect("the command unit ran");
    assert_eq!(command["status"], "passed");
    let command_seq = command["admission_seq"].as_u64().unwrap();
    assert!(
        run.iter()
            .filter(|unit| unit["unit_id"] != command["unit_id"])
            .all(|unit| unit["admission_seq"].as_u64().unwrap() < command_seq),
        "the command unit is admitted last: {run:?}"
    );
}

#[test]
fn test_run_units_order_location_toolchain_and_process_groups() {
    let (fixture, head) = units_fixture();
    let root = fixture.path();
    selection_prompt(
        root,
        &head,
        &head,
        "  - **Acceptance**: `cargo test -p fixture --lib a::tests::a_case -- --exact`\n  - `cargo test -p fixture --test other other_case -- --exact --nocapture`",
    );
    let (code, record) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(0), "{:?}", build_recovery_issues(&record));
    let run = units_non_list(&record);
    assert_eq!(run.len(), 2, "{run:?}");
    // Binary sizes come from the build record of the slot that holds this run's build.
    let mut sizes = std::collections::BTreeMap::new();
    for slot in ["cargo-target-base", "cargo-target-head"] {
        let path = root
            .join(".dev/pipeline/alpha")
            .join(slot)
            .join("gal-build-record.json");
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let build: serde_json::Value = serde_json::from_str(&text).unwrap();
        if build["build_id"] != record["build_id"] {
            continue;
        }
        for binary in build["binaries"].as_array().unwrap() {
            if binary["test"] == true && binary["package"] == "fixture" {
                sizes.insert(
                    (
                        binary["kind"].as_str().unwrap().to_owned(),
                        binary["target"].as_str().unwrap().to_owned(),
                    ),
                    binary["size"].as_u64().unwrap(),
                );
            }
        }
    }
    let lib_size = sizes[&("lib".to_owned(), "fixture".to_owned())];
    let other_size = sizes[&("test".to_owned(), "other".to_owned())];
    let selection = record["selection"].as_array().unwrap();
    let id_of = |selector: &str| {
        selection
            .iter()
            .find(|unit| unit["selector"] == selector)
            .map(|unit| unit["id"].as_str().unwrap().to_owned())
            .unwrap()
    };
    let (lib_id, other_id) = (id_of("--lib"), id_of("--test other"));
    let admitted = |id: &str| {
        run.iter()
            .find(|unit| unit["unit_id"] == id)
            .map(|unit| unit["admission_seq"].as_u64().unwrap())
            .unwrap()
    };
    assert_ne!(lib_size, other_size, "the fixture needs distinct sizes");
    assert_eq!(
        admitted(&lib_id) < admitted(&other_id),
        lib_size > other_size,
        "larger binaries are admitted first"
    );
    let run_dir = root
        .join(".dev/pipeline/alpha/test-runs")
        .join(record["run_id"].as_str().unwrap());
    let printed = fs::read_to_string(run_dir.join("units").join(&other_id).join("stdout.log"))
        .unwrap_or_else(|error| panic!("{error}: {run_dir:?}"));
    let value = printed
        .lines()
        .find_map(|line| line.split_once("toolchain=").map(|(_, value)| value))
        .unwrap_or_default();
    assert!(
        !value.trim().is_empty(),
        "RUSTUP_TOOLCHAIN reached the unit: {printed}"
    );
    let operations = root.join(".dev/pipeline/alpha/alpha/operations");
    let mut attempts = Vec::new();
    for key in fs::read_dir(&operations).unwrap() {
        for attempt in fs::read_dir(key.unwrap().path()).unwrap() {
            attempts.push(attempt.unwrap().path());
        }
    }
    assert_eq!(
        attempts.len(),
        2,
        "one operation record per unit: {attempts:?}"
    );
    #[cfg(unix)]
    for attempt in &attempts {
        let started: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(attempt.join("started.json")).unwrap())
                .unwrap();
        let pid = started["process"]["pid"].as_u64().unwrap();
        let probe = std::process::Command::new("kill")
            .args(["-0", "--", &format!("-{pid}")])
            .output()
            .unwrap();
        assert!(!probe.status.success(), "process group {pid} is empty");
    }
}

#[test]
fn test_run_record_lists_stages_issues_and_unit_output() {
    let (fixture, head) = units_fixture();
    let root = fixture.path();
    selection_prompt(
        root,
        &head,
        &head,
        "  - **Acceptance**: `cargo test -p fixture --lib d::tests::fails -- --exact`\n  - `cargo test -p fixture --lib a::tests::a_case -- --exact`",
    );
    let (code, record) = precheck_run(root, &shared_build_args());
    assert_eq!(code, Some(1), "{:?}", build_recovery_issues(&record));
    assert_eq!(
        shared_build_stage_names(&record),
        ["entry", "precheck", "selection", "build", "list", "units"]
    );
    for stage in record["stages"].as_array().unwrap() {
        for key in ["start", "end", "elapsed_ms", "wait_ms"] {
            assert!(!stage[key].is_null(), "{stage}");
        }
    }
    let issues = build_recovery_issues(&record);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].0, "case-failed");
    let units_dir = root
        .join(".dev/pipeline/alpha/test-runs")
        .join(record["run_id"].as_str().unwrap())
        .join("units");
    let mut failing_output = String::new();
    for unit in record["units"].as_array().unwrap() {
        let id = unit["unit_id"].as_str().unwrap();
        for name in ["stdout.log", "stderr.log"] {
            assert!(units_dir.join(id).join(name).is_file(), "{id} {name}");
        }
        if unit["status"] == "failed" {
            failing_output = fs::read_to_string(units_dir.join(id).join("stdout.log")).unwrap();
        }
    }
    assert!(
        failing_output.contains("assertion"),
        "the failing unit keeps its full output: {failing_output}"
    );
}

fn engine_phase_undeclared_legacy_run(failing: bool) -> (TempDir, String, std::process::Output) {
    let (repo, home, task) = engine_phase_fixture(failing, false);
    let root = repo.path();
    let prompt = root.join(".dev/plans/alpha.prompt.md");
    let text = fs::read_to_string(&prompt).unwrap();
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("- **Acceptance**"))
        .collect();
    assert!(kept.len() < text.lines().count());
    fs::write(&prompt, format!("{}\n", kept.join("\n"))).unwrap();
    let output = engine_phase_run(root, home.path(), &task);
    (repo, task, output)
}

#[test]
fn test_engine_phase_entry_evidence_legacy_without_acceptance_carries_the_run_record() {
    let (repo, task, output) = engine_phase_undeclared_legacy_run(false);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let record = engine_phase_record(&stdout);
    assert!(record["issues"].as_array().unwrap().is_empty(), "{record}");
    let spec = engine_phase_spec(repo.path(), &task);
    let block = spec
        .split("## Executed Acceptance Selection")
        .nth(1)
        .expect("no Executed Acceptance Selection block");
    assert!(block.contains("TEST_RUN: `"), "{block}");
    let directory = repo.path().join(format!(".dev/pipeline/alpha/{task}"));
    assert!(!directory.join("bounded-selection.current.json").exists());
}

#[test]
fn test_engine_phase_issues_legacy_without_acceptance_still_blocks_the_tester() {
    let (repo, task, output) = engine_phase_undeclared_legacy_run(true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("TEST_RUN: "), "{stderr}");
    let record = engine_phase_record(&stderr);
    assert!(!record["issues"].as_array().unwrap().is_empty(), "{record}");
    let directory = repo.path().join(format!(".dev/pipeline/alpha/{task}"));
    assert!(!directory.join("host-attempts").exists());
}

const BUILD_INPUTS_PATH: &str = "contracts/schema.txt";
const BUILD_INPUTS_COMMAND: &str = "cargo test -p app --lib tests::app_case -- --exact";

fn build_inputs_source(name: &str, value: u32) -> String {
    format!(
        "pub {} {name}() -> u32 {{\n    {value}\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    {} {name}_case() {{}}\n}}\n",
        "fn", "fn"
    )
}

/// A workspace with a code package and a package whose build script declares the `contracts`
/// directory, which no package owns by its sources. A failing script prints no message.
fn build_inputs_repo(script_fails: bool) -> (TempDir, String) {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    precheck_git(root, &["init", "-q", "-b", "main"]);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=[\"app\",\"scripted\"]\nresolver=\"2\"\n",
    )
    .unwrap();
    for name in ["app", "scripted"] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n"),
        )
        .unwrap();
        fs::write(
            root.join(name).join("src/lib.rs"),
            build_inputs_source(name, 1),
        )
        .unwrap();
    }
    let body = if script_fails {
        "std::process::exit(1);"
    } else {
        "println!(\"cargo:rerun-if-changed=../contracts\");"
    };
    fs::write(
        root.join("scripted/build.rs"),
        format!("{} {}() {{ {body} }}\n", "fn", "main"),
    )
    .unwrap();
    fs::create_dir_all(root.join("contracts")).unwrap();
    fs::write(root.join(BUILD_INPUTS_PATH), "one\n").unwrap();
    fs::write(root.join(".gitignore"), ".dev/\ntarget/\n").unwrap();
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let base = precheck_commit(root, "base");
    (fixture, base)
}

/// Commits a changed contract file, with a code change in `app` when `with_code` is set.
fn build_inputs_change(root: &Path, with_code: bool) -> String {
    fs::write(root.join(BUILD_INPUTS_PATH), "two\n").unwrap();
    if with_code {
        fs::write(root.join("app/src/lib.rs"), build_inputs_source("app", 2)).unwrap();
    }
    precheck_commit(root, "change")
}

fn build_inputs_task_run(root: &Path, base: &str, head: &str) -> (Option<i32>, serde_json::Value) {
    let accept = format!("  - **Acceptance**: `{BUILD_INPUTS_COMMAND}`");
    selection_prompt(root, base, head, &accept);
    precheck_run(root, &shared_build_args())
}

fn build_inputs_affected_run(
    root: &Path,
    base: &str,
    head: &str,
) -> (Option<i32>, serde_json::Value) {
    precheck_run(
        root,
        &["--mode", "affected", "--base", base, "--head", head],
    )
}

/// Asserts one build stage, and one build behind every unit.
fn build_inputs_assert_one_build(record: &serde_json::Value) {
    let stages = precheck_stage_names(record);
    assert_eq!(
        stages,
        ["entry", "precheck", "selection", "build", "list", "units"]
    );
    assert_eq!(record["build_reused"], false);
    for unit in record["units"].as_array().unwrap() {
        assert_eq!(unit["build_id"], record["build_id"], "{unit}");
    }
}

/// Asserts the one note that the task and failures modes give the changed contract file.
fn build_inputs_assert_contract_note(record: &serde_json::Value) {
    let mut notes = ledger_notes(record);
    notes.retain(|(path, _)| path == BUILD_INPUTS_PATH);
    assert_eq!(notes.len(), 1, "{record}");
    assert!(
        notes[0].1.starts_with("ledger:")
            && notes[0].1.contains(BUILD_INPUTS_PATH)
            && notes[0].1.contains("scripted"),
        "{record}"
    );
}

#[test]
fn test_run_build_script_inputs_task_mode_notes_the_owned_path_without_a_unit() {
    let (fixture, base) = build_inputs_repo(false);
    let root = fixture.path();
    let head = build_inputs_change(root, true);
    let (code, record) = build_inputs_task_run(root, &base, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert!(precheck_issues(&record).is_empty(), "{record}");
    assert_eq!(selection_commands(&record), [BUILD_INPUTS_COMMAND]);
    build_inputs_assert_contract_note(&record);
    build_inputs_assert_one_build(&record);
}

#[test]
fn test_run_build_script_inputs_affected_mode_selects_the_owner_package_tests() {
    let (fixture, base) = build_inputs_repo(false);
    let root = fixture.path();
    let head = build_inputs_change(root, true);
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert!(precheck_issues(&record).is_empty(), "{record}");
    let mut commands = selection_commands(&record);
    commands.sort();
    assert_eq!(
        commands,
        ["cargo test -p app --lib", "cargo test -p scripted --lib"]
    );
    let scripted = record["selection"]
        .as_array()
        .unwrap()
        .iter()
        .find(|unit| unit["package"] == "scripted")
        .unwrap();
    assert!(
        scripted["reason"]
            .as_str()
            .unwrap()
            .contains(BUILD_INPUTS_PATH),
        "{scripted}"
    );
    assert!(record["units"].as_array().unwrap().iter().any(|unit| {
        unit["unit_id"]
            .as_str()
            .unwrap()
            .starts_with(scripted["id"].as_str().unwrap())
            && unit["status"] == "passed"
    }));
    build_inputs_assert_one_build(&record);
}

#[test]
fn test_run_build_script_inputs_without_a_script_message_names_the_path_in_a_scope_gap() {
    let (fixture, base) = build_inputs_repo(true);
    let root = fixture.path();
    let head = build_inputs_change(root, true);
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_ne!(code, Some(0));
    let issues = precheck_issues(&record);
    assert!(
        issues.contains(&("scope-gap".to_owned(), Some(BUILD_INPUTS_PATH.to_owned()))),
        "{issues:?}"
    );
    assert!(
        !issues.iter().any(|(kind, _)| kind == "unclassified-path"),
        "{issues:?}"
    );
    assert!(
        selection_details(&record)
            .iter()
            .any(|detail| detail.contains("unavailable for scripted")),
        "{record}"
    );
}

/// No unit needs the build, which still runs to classify the changed contract file. Only the
/// affected mode then runs the tests of the owner package.
#[test]
fn test_run_build_script_inputs_only_input_change_builds_the_head() {
    for affected in [false, true] {
        let (fixture, base) = build_inputs_repo(false);
        let root = fixture.path();
        let head = build_inputs_change(root, false);
        let (code, record) = if affected {
            build_inputs_affected_run(root, &base, &head)
        } else {
            selection_prompt(root, &base, &head, "");
            precheck_run(root, &shared_build_args())
        };
        assert_eq!(code, Some(0), "{:?}", selection_details(&record));
        assert!(precheck_issues(&record).is_empty(), "{record}");
        assert!(
            precheck_stage_names(&record).contains(&"build".to_owned()),
            "{record}"
        );
        if affected {
            assert_eq!(
                selection_commands(&record),
                ["cargo test -p scripted --lib"]
            );
            assert_eq!(record["units"][0]["status"], "passed", "{record}");
            assert!(record.get("notes").is_none(), "{record}");
        } else {
            assert!(selection_commands(&record).is_empty(), "{record}");
            build_inputs_assert_contract_note(&record);
        }
    }
}

#[test]
fn test_run_build_script_inputs_record_without_script_messages_builds_again_once() {
    let (fixture, base) = build_inputs_repo(false);
    let root = fixture.path();
    let head = build_inputs_change(root, true);
    let (code, first) = build_inputs_affected_run(root, &base, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&first));
    let mut stripped = 0;
    for slot in ["cargo-target-base", "cargo-target-head"] {
        let path = root
            .join(".dev/pipeline/test-runs")
            .join(slot)
            .join("gal-build-record.json");
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut record: serde_json::Value = serde_json::from_str(&text).unwrap();
        for package in record["packages"].as_array_mut().unwrap() {
            package
                .as_object_mut()
                .unwrap()
                .remove("build_script_inputs");
        }
        fs::write(&path, record.to_string()).unwrap();
        stripped += 1;
    }
    assert!(stripped > 0, "a build record exists: {first}");
    let (code, rebuilt) = build_inputs_affected_run(root, &base, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&rebuilt));
    assert!(precheck_issues(&rebuilt).is_empty(), "{rebuilt}");
    assert_eq!(rebuilt["build_key"], first["build_key"]);
    assert_ne!(rebuilt["build_id"], first["build_id"]);
    build_inputs_assert_one_build(&rebuilt);
    let (code, reused) = build_inputs_affected_run(root, &base, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&reused));
    assert_eq!(reused["build_reused"], true, "{reused}");
    assert_eq!(reused["build_id"], rebuilt["build_id"]);
}

/// Commits a leading comment in a root Cargo file, next to a code and a contract change. The
/// comment sits before every package block, so no target owns the file.
fn build_inputs_root_file_change(root: &Path, file: &str) -> String {
    // Both checkouts of the diff must read the lock with the same line endings.
    precheck_git(root, &["config", "core.autocrlf", "false"]);
    let path = root.join(file);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("# unowned comment\n{text}")).unwrap();
    build_inputs_change(root, true)
}

/// Asserts that both modes build. The affected mode keeps `file` unclassified. The task mode
/// leaves a root Cargo file to the first finalize round, which selects in the affected mode.
fn build_inputs_assert_root_file_stays_unclassified(file: &str) {
    for affected in [true, false] {
        let (fixture, base) = build_inputs_repo(false);
        let root = fixture.path();
        let head = build_inputs_root_file_change(root, file);
        let (code, record) = if affected {
            build_inputs_affected_run(root, &base, &head)
        } else {
            build_inputs_task_run(root, &base, &head)
        };
        assert_eq!(code != Some(0), affected, "affected={affected} {record}");
        assert!(
            precheck_stage_names(&record).contains(&"build".to_owned()),
            "{record}"
        );
        let issues = precheck_issues(&record);
        if affected {
            assert_eq!(
                issues,
                [("unclassified-path".to_owned(), Some(file.to_owned()))],
                "{record}"
            );
            assert_eq!(
                selection_commands(&record),
                ["cargo test -p app --lib", "cargo test -p scripted --lib"]
            );
        } else {
            assert!(issues.is_empty(), "{record}");
            assert_eq!(selection_commands(&record), [BUILD_INPUTS_COMMAND]);
            let mut notes = ledger_notes(&record);
            notes.retain(|(path, _)| path == file);
            assert_eq!(notes.len(), 1, "{record}");
            assert!(notes[0].1.starts_with("finalize:"), "{record}");
        }
    }
}

#[test]
fn test_run_build_script_inputs_root_manifest_change_without_an_owner_stays_unclassified() {
    build_inputs_assert_root_file_stays_unclassified("Cargo.toml");
}

#[test]
fn test_run_build_script_inputs_lock_change_without_an_owner_stays_unclassified() {
    build_inputs_assert_root_file_stays_unclassified("Cargo.lock");
}

/// Commits a contract change together with the removal of a package that no other package
/// consumes, and returns the base and head commits. Without `scripted_testable` the build
/// script package has no testable target.
fn build_inputs_removed_package_change(root: &Path, scripted_testable: bool) -> (String, String) {
    // Both checkouts of the diff must read the lock with the same line endings.
    precheck_git(root, &["config", "core.autocrlf", "false"]);
    let workspace = |members: &str| {
        fs::write(
            root.join("Cargo.toml"),
            format!("[workspace]\nmembers=[{members}]\nresolver=\"2\"\n"),
        )
        .unwrap();
        let lock = std::process::Command::new("cargo")
            .current_dir(root)
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap();
        assert!(lock.status.success(), "{lock:?}");
    };
    if !scripted_testable {
        let manifest = root.join("scripted/Cargo.toml");
        let mut scripted = fs::read_to_string(&manifest).unwrap();
        scripted.push_str("[lib]\ntest=false\ndoctest=false\n");
        fs::write(&manifest, scripted).unwrap();
        // An example is built but never tested, so the build still runs the build script.
        fs::create_dir_all(root.join("scripted/examples")).unwrap();
        fs::write(
            root.join("scripted/examples/demo.rs"),
            format!("{} {}() {{}}\n", "fn", "main"),
        )
        .unwrap();
    }
    fs::create_dir_all(root.join("extra/src")).unwrap();
    fs::write(
        root.join("extra/Cargo.toml"),
        "[package]\nname=\"extra\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::write(
        root.join("extra/src/lib.rs"),
        build_inputs_source("extra", 1),
    )
    .unwrap();
    workspace("\"app\",\"scripted\",\"extra\"");
    let base = precheck_commit(root, "base with a removable package");
    fs::remove_dir_all(root.join("extra")).unwrap();
    workspace("\"app\",\"scripted\"");
    let head = build_inputs_change(root, false);
    (base, head)
}

/// Asserts that the run builds and then reports only the empty selection gap.
fn build_inputs_assert_only_the_empty_selection_gap(code: Option<i32>, record: &serde_json::Value) {
    assert_ne!(code, Some(0), "{record}");
    assert!(
        precheck_stage_names(record).contains(&"build".to_owned()),
        "{record}"
    );
    assert_eq!(
        precheck_issues(record),
        [("scope-gap".to_owned(), None)],
        "{record}"
    );
    assert_eq!(
        selection_details(record),
        ["empty required selection after removals"]
    );
}

/// The build script package has no testable target, so its declared input selects nothing. The
/// diff also removes a package that no other package consumes.
#[test]
fn test_run_build_script_inputs_keep_the_empty_selection_gap_when_nothing_else_selects() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    let (base, head) = build_inputs_removed_package_change(root, false);
    let (code, record) = build_inputs_task_run(root, &base, &head);
    build_inputs_assert_only_the_empty_selection_gap(code, &record);
    assert_eq!(selection_commands(&record), [BUILD_INPUTS_COMMAND]);
    build_inputs_assert_contract_note(&record);
}

/// The declared input adds a testable target and no path stays unclassified, so the selection
/// is no longer empty.
#[test]
fn test_run_build_script_inputs_drop_the_empty_selection_gap_beside_a_testable_input() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    let (base, head) = build_inputs_removed_package_change(root, true);
    let (code, record) = build_inputs_task_run(root, &base, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert!(precheck_issues(&record).is_empty(), "{record}");
    assert_eq!(selection_commands(&record), [BUILD_INPUTS_COMMAND]);
    build_inputs_assert_contract_note(&record);
}

#[test]
fn test_run_build_script_inputs_keep_the_empty_selection_gap_beside_an_unclassified_path() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    let (base, _) = build_inputs_removed_package_change(root, true);
    fs::write(root.join("stray.txt"), "unowned\n").unwrap();
    let head = precheck_commit(root, "stray");
    let (code, record) = build_inputs_task_run(root, &base, &head);
    assert_ne!(code, Some(0));
    let mut issues = precheck_issues(&record);
    issues.sort();
    assert_eq!(
        issues,
        [
            ("scope-gap".to_owned(), None),
            ("unclassified-path".to_owned(), Some("stray.txt".to_owned()))
        ],
        "{record}"
    );
    assert_eq!(selection_commands(&record), [BUILD_INPUTS_COMMAND]);
    build_inputs_assert_contract_note(&record);
}

/// Replaces the build script of `package` with one that prints the given declarations, or that
/// fails when there are none, then commits a new base.
fn build_inputs_rebase_script(root: &Path, package: &str, declarations: &[&str]) -> String {
    let mut body: String = declarations
        .iter()
        .map(|input| format!("println!(\"cargo:rerun-if-changed={input}\");"))
        .collect();
    if declarations.is_empty() {
        body = "std::process::exit(1);".to_owned();
    }
    fs::write(
        root.join(package).join("build.rs"),
        format!("{} {}() {{ {body} }}\n", "fn", "main"),
    )
    .unwrap();
    precheck_commit(root, "build script")
}

/// The owner packages that the selection stage recorded.
fn build_inputs_recorded_owners(record: &serde_json::Value) -> serde_json::Value {
    record["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stage| stage["name"] == "selection")
        .map(|stage| stage["build_input_owners"].clone())
        .unwrap()
}

#[test]
fn test_run_build_script_inputs_record_the_owner_packages_in_the_selection_stage() {
    for affected in [false, true] {
        let (fixture, base) = build_inputs_repo(false);
        let root = fixture.path();
        let head = build_inputs_change(root, true);
        let (code, record) = if affected {
            build_inputs_affected_run(root, &base, &head)
        } else {
            build_inputs_task_run(root, &base, &head)
        };
        assert_eq!(code, Some(0), "{:?}", selection_details(&record));
        assert_eq!(
            build_inputs_recorded_owners(&record),
            serde_json::json!({ BUILD_INPUTS_PATH: ["scripted"] }),
            "affected={affected} {record}"
        );
    }
}

#[test]
fn test_run_build_script_inputs_declared_root_files_and_member_directories_get_no_owner() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    precheck_git(root, &["config", "core.autocrlf", "false"]);
    let base = build_inputs_rebase_script(
        root,
        "scripted",
        &["../contracts", "../Cargo.toml", "../Cargo.lock", "../app"],
    );
    fs::write(root.join("app/notes.txt"), "unowned\n").unwrap();
    for file in ["Cargo.toml", "Cargo.lock"] {
        let path = root.join(file);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("# unowned comment\n{text}")).unwrap();
    }
    let head = build_inputs_change(root, true);
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_ne!(code, Some(0));
    let mut issues = precheck_issues(&record);
    issues.sort();
    let expected: Vec<_> = ["Cargo.lock", "Cargo.toml", "app/notes.txt"]
        .iter()
        .map(|path| ("unclassified-path".to_owned(), Some((*path).to_owned())))
        .collect();
    assert_eq!(issues, expected, "{record}");
    assert_eq!(
        build_inputs_recorded_owners(&record),
        serde_json::json!({ BUILD_INPUTS_PATH: ["scripted"] }),
        "{record}"
    );
}

#[test]
fn test_run_build_script_inputs_one_package_without_declarations_resolves_no_path() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=[\"app\",\"scripted\",\"broken\"]\nresolver=\"2\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("broken/src")).unwrap();
    fs::write(
        root.join("broken/Cargo.toml"),
        "[package]\nname=\"broken\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fs::write(
        root.join("broken/src/lib.rs"),
        build_inputs_source("broken", 1),
    )
    .unwrap();
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let base = build_inputs_rebase_script(root, "broken", &[]);
    fs::write(root.join("stray.txt"), "unowned\n").unwrap();
    let head = build_inputs_change(root, true);
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_ne!(code, Some(0));
    let issues = precheck_issues(&record);
    for path in [BUILD_INPUTS_PATH, "stray.txt"] {
        assert!(
            issues.contains(&("scope-gap".to_owned(), Some(path.to_owned()))),
            "{issues:?}"
        );
    }
    assert!(
        !issues.iter().any(|(kind, _)| kind == "unclassified-path"),
        "{issues:?}"
    );
    assert!(
        selection_details(&record)
            .iter()
            .any(|detail| detail.contains("unavailable for broken, so")),
        "{record}"
    );
    assert_eq!(selection_commands(&record), ["cargo test -p app --lib"]);
    assert!(build_inputs_recorded_owners(&record).is_null(), "{record}");
}

#[test]
fn test_run_build_script_inputs_added_target_with_an_unprovable_cfg_gate_is_a_scope_gap() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    let gated = format!(
        "#[cfg(feature = \"extra\")]\nmod gated {{}}\n{}",
        build_inputs_source("scripted", 1)
    );
    fs::write(root.join("scripted/src/lib.rs"), gated).unwrap();
    let base = precheck_commit(root, "gated target");
    let head = build_inputs_change(root, true);
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_ne!(code, Some(0));
    assert_eq!(
        precheck_issues(&record),
        [(
            "scope-gap".to_owned(),
            Some("scripted/src/lib.rs".to_owned())
        )],
        "{record}"
    );
    assert!(
        selection_details(&record)[0].contains("cfg expression not provable"),
        "{record}"
    );
}

#[test]
fn test_run_build_script_inputs_zero_cases_only_a_platform_gated_target_is_skipped() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    fs::create_dir_all(root.join("app/tests")).unwrap();
    let targets = [
        (
            "gated",
            "#[cfg(not(any(unix, windows)))]\nmod elsewhere {}\n",
        ),
        ("empty", "\n"),
    ];
    for (name, text) in targets {
        fs::write(root.join(format!("app/tests/{name}.rs")), text).unwrap();
    }
    let base = precheck_commit(root, "targets without a case");
    for (name, text) in targets {
        let path = root.join(format!("app/tests/{name}.rs"));
        fs::write(path, format!("{text}// changed\n")).unwrap();
    }
    let head = precheck_commit(root, "change");
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_ne!(code, Some(0));
    let status = |selector: &str| {
        let id = record["selection"]
            .as_array()
            .unwrap()
            .iter()
            .find(|unit| unit["selector"] == selector)
            .unwrap_or_else(|| panic!("{selector} is selected: {record}"))["id"]
            .clone();
        record["units"]
            .as_array()
            .unwrap()
            .iter()
            .find(|unit| unit["unit_id"] == id)
            .unwrap_or_else(|| panic!("{selector} ran: {record}"))["status"]
            .clone()
    };
    assert_eq!(status("--test gated"), "skipped", "{record}");
    assert_eq!(status("--test empty"), "zero-cases", "{record}");
}

/// The contract file already has an owner, because an `app` test target includes it.
#[test]
fn test_run_build_script_inputs_affected_mode_adds_owners_to_an_owned_path() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    fs::create_dir_all(root.join("app/tests")).unwrap();
    fs::write(
        root.join("app/tests/reader.rs"),
        concat!(
            "#[test]\nf",
            "n reader_case() {\n    assert!(!include_str",
            "!(\"../../contracts/schema.txt\").is_empty());\n}\n"
        ),
    )
    .unwrap();
    let base = precheck_commit(root, "reader of the contract");
    let head = build_inputs_change(root, false);
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert!(precheck_issues(&record).is_empty(), "{record}");
    let mut commands = selection_commands(&record);
    commands.sort();
    assert_eq!(
        commands,
        [
            "cargo test -p app --test reader",
            "cargo test -p scripted --lib"
        ]
    );
    for unit in record["selection"].as_array().unwrap() {
        assert!(
            record["units"].as_array().unwrap().iter().any(|ran| {
                ran["unit_id"]
                    .as_str()
                    .unwrap()
                    .starts_with(unit["id"].as_str().unwrap())
                    && ran["status"] == "passed"
            }),
            "{unit} {record}"
        );
    }
    assert_eq!(
        build_inputs_recorded_owners(&record),
        serde_json::json!({ BUILD_INPUTS_PATH: ["scripted"] }),
        "{record}"
    );
    build_inputs_assert_one_build(&record);
}

/// Only a source file changes, so no path is unclassified. A second build script fails and so
/// has no declared inputs.
#[test]
fn test_run_build_script_inputs_affected_mode_without_declarations_adds_one_run_gap() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    let base = build_inputs_rebase_script(root, "app", &[]);
    fs::write(
        root.join("scripted/src/lib.rs"),
        build_inputs_source("scripted", 2),
    )
    .unwrap();
    let head = precheck_commit(root, "change");
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_ne!(code, Some(0));
    let gaps: Vec<_> = precheck_issues(&record)
        .into_iter()
        .filter(|(kind, _)| kind == "scope-gap" || kind == "unclassified-path")
        .collect();
    assert_eq!(gaps, [("scope-gap".to_owned(), None)], "{record}");
    assert!(
        selection_details(&record)
            .iter()
            .any(|detail| detail.contains("unavailable for app, so no changed path")),
        "{record}"
    );
    let (_, task) = build_inputs_task_run(root, &base, &head);
    assert!(
        !precheck_issues(&task)
            .iter()
            .any(|(kind, _)| kind == "scope-gap"),
        "{task}"
    );
}

/// An empty diff and a documentation only diff build nothing, so no record holds declarations.
/// One more changed path that is not documentation keeps the run gap.
#[test]
fn test_run_build_script_inputs_documentation_only_diff_adds_no_declaration_gap() {
    let (fixture, _) = build_inputs_repo(false);
    let root = fixture.path();
    fs::create_dir_all(root.join(".dev")).unwrap();
    fs::write(
        root.join(".dev/project.md"),
        "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"git --version\"]}}\n```\n",
    )
    .unwrap();
    fs::write(
        root.join(".gitignore"),
        ".dev/*\n!.dev/project.md\ntarget/\n",
    )
    .unwrap();
    let base = precheck_commit(root, "documentation config");
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
    let documents = precheck_commit(root, "documentation");
    for (head, commands) in [(&base, vec![]), (&documents, vec!["git --version"])] {
        precheck_git(root, &["checkout", "-q", head]);
        let (code, record) = build_inputs_affected_run(root, &base, head);
        assert_eq!(code, Some(0), "{:?}", selection_details(&record));
        assert!(precheck_issues(&record).is_empty(), "{record}");
        assert_eq!(selection_commands(&record), commands, "{record}");
        assert!(
            !precheck_stage_names(&record).contains(&"build".to_owned()),
            "{record}"
        );
    }
    // The contract file has no owner before the build, so it forces one.
    let mixed = build_inputs_change(root, false);
    let (code, record) = build_inputs_affected_run(root, &base, &mixed);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert!(precheck_issues(&record).is_empty(), "{record}");
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection", "build", "units"]
    );
    assert_eq!(
        selection_commands(&record),
        ["git --version", "cargo test -p scripted --lib"]
    );
    assert_eq!(record["selection"][0]["id"], "unit-001", "{record}");
    assert_eq!(record["selection"][1]["id"], "unit-002", "{record}");
    assert_eq!(record["units"].as_array().unwrap().len(), 2, "{record}");
}

/// The only changed path is a document that an `app` test reads, so the run builds and holds a
/// head build record.
#[test]
fn test_run_build_script_inputs_documentation_only_diff_with_a_build_record() {
    for undeclared in [false, true] {
        let (fixture, _) = build_inputs_repo(false);
        let root = fixture.path();
        fs::create_dir_all(root.join(".dev")).unwrap();
        fs::write(
            root.join(".dev/project.md"),
            "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"git --version\"]}}\n```\n",
        )
        .unwrap();
        fs::write(
            root.join(".gitignore"),
            ".dev/*\n!.dev/project.md\ntarget/\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
        fs::create_dir_all(root.join("app/tests")).unwrap();
        fs::write(
            root.join("app/tests/reader.rs"),
            concat!(
                "#[test]\nf",
                "n reader_case() {\n    assert!(!include_str",
                "!(\"../../docs/guide.md\").is_empty());\n}\n"
            ),
        )
        .unwrap();
        let mut base = precheck_commit(root, "reader of the document");
        if undeclared {
            // A failing script prints no declaration.
            base = build_inputs_rebase_script(root, "scripted", &[]);
        }
        precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
        fs::write(root.join("docs/guide.md"), "changed guide\n").unwrap();
        let head = precheck_commit(root, "documentation");
        let (code, record) = build_inputs_affected_run(root, &base, &head);
        assert!(
            precheck_stage_names(&record).contains(&"build".to_owned()),
            "{record}"
        );
        assert_eq!(
            selection_commands(&record),
            ["cargo test -p app --test reader", "git --version"],
            "{record}"
        );
        let run_gaps = selection_details(&record)
            .iter()
            .filter(|detail| detail.contains("unavailable for scripted, so no changed path"))
            .count();
        assert_eq!(run_gaps, usize::from(undeclared), "{record}");
        if undeclared {
            assert_ne!(code, Some(0));
            assert!(
                precheck_issues(&record).contains(&("scope-gap".to_owned(), None)),
                "{record}"
            );
        } else {
            assert_eq!(code, Some(0), "{:?}", selection_details(&record));
            assert!(precheck_issues(&record).is_empty(), "{record}");
            let case = record["units"]
                .as_array()
                .unwrap()
                .iter()
                .find_map(|unit| unit["case"].as_str());
            assert_eq!(case, Some("reader_case"), "{record}");
            assert_eq!(record["schema_version"], 1);
        }
    }
}

#[test]
fn test_run_build_script_inputs_undeclared_path_stays_unclassified() {
    let (fixture, base) = build_inputs_repo(false);
    let root = fixture.path();
    fs::write(root.join("stray.txt"), "unowned\n").unwrap();
    let head = build_inputs_change(root, true);
    let (code, record) = build_inputs_affected_run(root, &base, &head);
    assert_ne!(code, Some(0));
    assert_eq!(
        precheck_issues(&record),
        [("unclassified-path".to_owned(), Some("stray.txt".to_owned()))],
        "{record}"
    );
}

const BUILD_ONLY_SCRIPT: &str = "println!(\"cargo:rerun-if-changed=../contracts\");";

/// A package whose build script runs `script` and declares what it prints, beside the contract
/// file that no target reads. Without a `script` the workspace has no build script. Returns the
/// repo, an empty git config and the base commit.
fn build_only_repo(script: Option<&str>) -> (TempDir, TempDir, String) {
    let fixture = TempDir::new().unwrap();
    let holder = TempDir::new().unwrap();
    let config = holder.path().join("empty-config");
    fs::write(&config, "").unwrap();
    let root = fixture.path();
    ledger_git(root, &config, &["init", "-q", "-b", "main"]);
    ledger_write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers=[\"scripted\"]\nresolver=\"2\"\n",
    );
    ledger_write(
        root,
        "scripted/Cargo.toml",
        "[package]\nname=\"scripted\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    );
    ledger_write(
        root,
        "scripted/src/lib.rs",
        &build_inputs_source("scripted", 1),
    );
    if let Some(script) = script {
        ledger_write(
            root,
            "scripted/build.rs",
            &format!("{} {}() {{ {script} }}\n", "fn", "main"),
        );
    }
    ledger_write(root, BUILD_INPUTS_PATH, "one\n");
    ledger_write(root, ".gitignore", ".dev/\ntarget/\n");
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let base = build_only_commit(root, &config);
    (fixture, holder, base)
}

fn build_only_commit(root: &Path, config: &Path) -> String {
    ledger_git(root, config, &["add", "-A"]);
    ledger_git(root, config, &["commit", "-q", "-m", "state"]);
    ledger_git(root, config, &["rev-parse", "HEAD"])
}

/// Commits `text` as the new contract file, the only change of the diff.
fn build_only_change(root: &Path, config: &Path, text: &str) -> String {
    ledger_write(root, BUILD_INPUTS_PATH, text);
    build_only_commit(root, config)
}

fn build_only_run(root: &Path, config: &Path, args: &[&str]) -> (Option<i32>, serde_json::Value) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .arg("test-run")
        .args(args)
        .output()
        .unwrap();
    let record = serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap())
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    (output.status.code(), record)
}

/// Kind, unit id and path of every issue, sorted.
fn build_only_issues(record: &serde_json::Value) -> Vec<(String, Option<String>, Option<String>)> {
    let mut issues: Vec<_> = record["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| {
            (
                issue["kind"].as_str().unwrap().to_owned(),
                issue["unit_id"].as_str().map(str::to_owned),
                issue["path"].as_str().map(str::to_owned),
            )
        })
        .collect();
    issues.sort();
    issues
}

#[test]
fn test_run_build_script_only_affected_run_tests_the_owner_package() {
    let (fixture, holder, base) = build_only_repo(Some(BUILD_ONLY_SCRIPT));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let head = build_only_change(root, &config, "two\n");
    let (code, record) = build_only_run(
        root,
        &config,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(0), "{record}");
    assert!(build_only_issues(&record).is_empty(), "{record}");
    assert!(record.get("notes").is_none(), "{record}");
    assert_eq!(
        selection_commands(&record),
        ["cargo test -p scripted --lib"]
    );
    assert_eq!(record["selection"][0]["id"], "unit-001", "{record}");
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection", "build", "units"]
    );
    assert_eq!(record["build_reused"], false, "{record}");
    let units = record["units"].as_array().unwrap();
    assert_eq!(units.len(), 1, "{record}");
    assert_eq!(units[0]["unit_id"], "unit-001", "{record}");
    assert_eq!(units[0]["status"], "passed", "{record}");
    assert_eq!(units[0]["build_id"], record["build_id"], "{record}");
    assert_eq!(units[0]["case"], "tests::scripted_case", "{record}");
    assert_eq!(
        build_inputs_recorded_owners(&record),
        serde_json::json!({ BUILD_INPUTS_PATH: ["scripted"] })
    );
}

#[test]
fn test_run_build_script_only_task_run_notes_the_input() {
    let (fixture, holder, base) = build_only_repo(Some(BUILD_ONLY_SCRIPT));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let head = build_only_change(root, &config, "two\n");
    selection_prompt(root, &base, &head, "");
    let (code, record) = build_only_run(root, &config, &shared_build_args());
    assert_eq!(code, Some(0), "{record}");
    assert!(build_only_issues(&record).is_empty(), "{record}");
    assert!(selection_commands(&record).is_empty(), "{record}");
    assert!(record["units"].as_array().unwrap().is_empty(), "{record}");
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection", "build"]
    );
    assert!(record["build_id"].is_string(), "{record}");
    build_inputs_assert_contract_note(&record);
}

/// The previous record holds no failure, so only the fix diff decides the run.
#[test]
fn test_run_build_script_only_failures_run_notes_the_input() {
    let (fixture, holder, base) = build_only_repo(Some(BUILD_ONLY_SCRIPT));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let head = build_only_change(root, &config, "two\n");
    let previous = ".dev/pipeline/test-runs/previous/run.json";
    ledger_write(
        root,
        previous,
        &serde_json::json!({
            "schema_version": 1, "head": base, "units": [], "selection": [], "issues": []
        })
        .to_string(),
    );
    let (code, record) = build_only_run(
        root,
        &config,
        &[
            "--mode",
            "failures",
            "--previous",
            previous,
            "--base",
            &base,
            "--head",
            &head,
        ],
    );
    assert_eq!(code, Some(0), "{record}");
    assert!(build_only_issues(&record).is_empty(), "{record}");
    assert!(selection_commands(&record).is_empty(), "{record}");
    assert!(
        precheck_stage_names(&record).contains(&"build".to_owned()),
        "{record}"
    );
    build_inputs_assert_contract_note(&record);
}

/// A baseline unit builds the base commit, so the head needs its own build for the declarations.
#[test]
fn test_run_build_script_only_task_run_with_a_baseline_still_builds_the_head() {
    let (fixture, holder, base) = build_only_repo(Some(BUILD_ONLY_SCRIPT));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let head = build_only_change(root, &config, "two\n");
    selection_prompt(
        root,
        &base,
        &head,
        "  - **Baseline**: `cargo test -p scripted --lib tests::scripted_case -- --exact`",
    );
    let (code, record) = build_only_run(root, &config, &shared_build_args());
    assert_eq!(code, Some(0), "{record}");
    assert!(build_only_issues(&record).is_empty(), "{record}");
    assert_eq!(record["selection"].as_array().unwrap().len(), 1, "{record}");
    assert_eq!(record["selection"][0]["kind"], "baseline", "{record}");
    build_inputs_assert_contract_note(&record);
}

/// The build script fails, so it declares nothing, and no unit stands for the failed build.
#[test]
fn test_run_build_script_only_failed_build_script_is_reported() {
    let (fixture, holder, base) = build_only_repo(Some("std::process::exit(1);"));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let head = build_only_change(root, &config, "two\n");
    selection_prompt(root, &base, &head, "");
    let (code, record) = build_only_run(root, &config, &shared_build_args());
    assert_eq!(code, Some(1), "{record}");
    assert!(selection_commands(&record).is_empty(), "{record}");
    let issues = build_only_issues(&record);
    assert!(
        issues
            .iter()
            .any(|(kind, unit, _)| kind == "build-failed" && unit.is_none()),
        "{record}"
    );
    assert!(
        issues.contains(&(
            "scope-gap".to_owned(),
            None,
            Some(BUILD_INPUTS_PATH.to_owned())
        )),
        "{record}"
    );
}

/// The changed contract file makes the owner package fail to compile, and the task mode selects
/// no unit for it.
#[test]
fn test_run_build_script_only_task_run_reports_a_package_that_no_longer_compiles() {
    let script = concat!(
        "println!(\"cargo:rerun-if-changed=../contracts\"); ",
        "println!(\"cargo:rustc-check-cfg=cfg(broken)\"); ",
        "if std::fs::read_to_string(\"../contracts/schema.txt\").unwrap().contains(\"broken\") ",
        "{ println!(\"cargo:rustc-cfg=broken\"); }"
    );
    let (fixture, holder, _) = build_only_repo(Some(script));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    ledger_write(
        root,
        "scripted/src/lib.rs",
        "#[cfg(broken)]\ncompile_error!(\"broken contract\");\n",
    );
    let base = build_only_commit(root, &config);
    let head = build_only_change(root, &config, "broken\n");
    selection_prompt(root, &base, &head, "");
    let (code, record) = build_only_run(root, &config, &shared_build_args());
    assert_eq!(code, Some(1), "{record}");
    assert!(selection_commands(&record).is_empty(), "{record}");
    let issues = build_only_issues(&record);
    assert_eq!(issues.len(), 1, "{record}");
    assert_eq!(
        (issues[0].0.as_str(), &issues[0].1),
        ("build-failed", &None)
    );
    assert!(
        selection_details(&record)[0].contains("package scripted did not build"),
        "{record}"
    );
    build_inputs_assert_contract_note(&record);
}

#[test]
fn test_run_build_script_only_workspace_without_a_build_script_does_not_build() {
    let (fixture, holder, base) = build_only_repo(None);
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let head = build_only_change(root, &config, "two\n");
    selection_prompt(root, &base, &head, "");
    let (code, record) = build_only_run(root, &config, &shared_build_args());
    assert_eq!(code, Some(1), "{record}");
    assert!(selection_commands(&record).is_empty(), "{record}");
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection"]
    );
    assert!(
        build_only_issues(&record).contains(&(
            "unclassified-path".to_owned(),
            None,
            Some(BUILD_INPUTS_PATH.to_owned())
        )),
        "{record}"
    );
    assert!(record.get("notes").is_none(), "{record}");
}

/// An affected precheck that finds more than unclassified paths stops the forced build.
#[test]
fn test_run_build_script_only_another_precheck_issue_stops_the_build() {
    let (fixture, holder, _) = build_only_repo(Some(BUILD_ONLY_SCRIPT));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let gated = |value: u32| {
        format!(
            "#[cfg(feature = \"extra\")]\nmod gated {{}}\n{}",
            build_inputs_source("scripted", value)
        )
    };
    ledger_write(root, "scripted/src/lib.rs", &gated(1));
    let base = build_only_commit(root, &config);
    ledger_write(root, "scripted/src/lib.rs", &gated(2));
    let head = build_only_change(root, &config, "two\n");
    let (code, record) = build_only_run(
        root,
        &config,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(1), "{record}");
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection"]
    );
    assert!(record["units"].as_array().unwrap().is_empty(), "{record}");
    let issues = build_only_issues(&record);
    assert!(
        issues.iter().all(|(kind, _, _)| kind == "scope-gap"),
        "{record}"
    );
    assert!(
        issues
            .iter()
            .any(|(_, _, path)| path.as_deref() == Some(BUILD_INPUTS_PATH)),
        "{record}"
    );
}

/// A fixture git call that reads no git config of the machine.
fn ledger_git(root: &Path, config: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .args([
            "-c",
            "user.name=alpha",
            "-c",
            "user.email=alpha@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn ledger_write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, text).unwrap();
}

/// A library source with one function that nothing calls, and one test.
fn ledger_source(name: &str, value: u32, case: &str) -> String {
    format!(
        "pub {} {name}() -> u32 {{\n    {value}\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n{}}}\n",
        "fn",
        shared_build_item(case, "")
    )
}

/// `core` with a library, a module, a binary and an integration test, and `consumer`, which
/// depends on it. Returns the repo, an empty git config and the base commit.
fn ledger_repo() -> (TempDir, TempDir, String) {
    let fixture = TempDir::new().unwrap();
    let holder = TempDir::new().unwrap();
    let config = holder.path().join("empty-config");
    fs::write(&config, "").unwrap();
    let root = fixture.path();
    let library = format!("mod a;\n{}", ledger_source("spare", 1, "core_case"));
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers=[\"core\",\"consumer\"]\nresolver=\"2\"\n".to_owned(),
        ),
        ("core/Cargo.toml", build_recovery_manifest("core")),
        ("core/src/lib.rs", library),
        ("core/src/a.rs", ledger_source("alpha", 1, "a_case")),
        (
            "core/src/main.rs",
            format!(
                "{} {}() {{}}\n\n{}",
                "fn",
                "main",
                ledger_source("flag", 1, "bin_case")
            ),
        ),
        (
            "core/tests/flow.rs",
            format!("#[test]\n{}", shared_build_item("flow_case", "")),
        ),
        (
            "consumer/Cargo.toml",
            format!(
                "{}[dependencies]\ncore_fixture={{package=\"core\",path=\"../core\"}}\n",
                build_recovery_manifest("consumer")
            ),
        ),
        (
            "consumer/src/lib.rs",
            ledger_source("consume", 1, "consumer_case"),
        ),
        (".gitignore", ".dev/pipeline/\ntarget/\n".to_owned()),
    ] {
        ledger_write(root, path, &text);
    }
    // The library takes another name than the built-in crate of the same name.
    ledger_write(
        root,
        "core/Cargo.toml",
        &format!(
            "{}[lib]\nname=\"core_fixture\"\n[[bin]]\nname=\"core\"\npath=\"src/main.rs\"\n",
            build_recovery_manifest("core")
        ),
    );
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    ledger_git(root, &config, &["init", "-q", "-b", "main"]);
    ledger_git(root, &config, &["add", "-A"]);
    ledger_git(root, &config, &["commit", "-q", "-m", "base"]);
    let base = ledger_git(root, &config, &["rev-parse", "HEAD"]);
    (fixture, holder, base)
}

/// Commits what is staged and runs the task selection from `base` to that commit.
fn ledger_run(root: &Path, config: &Path, base: &str) -> (Option<i32>, serde_json::Value) {
    ledger_git(root, config, &["commit", "-q", "-m", "change"]);
    let head = ledger_git(root, config, &["rev-parse", "HEAD"]);
    selection_prompt(root, base, &head, "");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .arg("test-run")
        .args(shared_build_args())
        .output()
        .unwrap();
    let record = serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap())
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    (output.status.code(), record)
}

/// Package, target selector and filter of each selected unit, sorted.
fn ledger_selected(record: &serde_json::Value) -> Vec<(String, String, Option<String>)> {
    let mut selected: Vec<_> = record["selection"]
        .as_array()
        .unwrap()
        .iter()
        .map(|unit| {
            (
                unit["package"].as_str().unwrap().to_owned(),
                unit["selector"].as_str().unwrap().to_owned(),
                unit["filter"].as_str().map(str::to_owned),
            )
        })
        .collect();
    selected.sort();
    selected
}

fn ledger_unit(
    package: &str,
    selector: &str,
    filter: Option<&str>,
) -> (String, String, Option<String>) {
    (
        package.to_owned(),
        selector.to_owned(),
        filter.map(str::to_owned),
    )
}

/// Runs affected mode from `base` to a commit of what is staged.
fn ledger_affected_run(root: &Path, config: &Path, base: &str) -> (Option<i32>, serde_json::Value) {
    ledger_git(root, config, &["commit", "-q", "-m", "change"]);
    let head = ledger_git(root, config, &["rev-parse", "HEAD"]);
    precheck_run(
        root,
        &["--mode", "affected", "--base", base, "--head", &head],
    )
}

/// The path and detail of each note, all of them no-tests notes, sorted.
fn ledger_notes(record: &serde_json::Value) -> Vec<(String, String)> {
    let mut notes: Vec<_> = record["notes"]
        .as_array()
        .unwrap_or_else(|| panic!("no notes: {record}"))
        .iter()
        .map(|note| {
            assert_eq!(note["kind"], "no-tests", "{note}");
            (
                note["path"].as_str().unwrap().to_owned(),
                note["detail"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    notes.sort();
    notes
}

#[test]
fn test_run_ledger_task_run_notes_what_no_unit_covers_and_exits_zero() {
    let (fixture, holder, base) = ledger_repo();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    ledger_write(
        root,
        "core/src/lib.rs",
        &format!("mod a;\n{}", ledger_source("spare", 2, "core_case")),
    );
    ledger_write(root, "core/src/a.rs", &ledger_source("alpha", 2, "a_case"));
    ledger_write(root, "docs/guide.md", "guide\n");
    // The claims table of the plan registers the changed line of the document.
    ledger_write(
        root,
        ".dev/plans/alpha.claims.md",
        "| ID | Document | Claim | Code | Proof |\n|---|---|---|---|---|\n\
         | C1 | docs/guide.md:1-1 | guide | core/src/a.rs | rationale: fixture |\n",
    );
    ledger_git(
        root,
        &config,
        &[
            "add",
            "-A",
            "--",
            "core",
            "docs",
            ".dev/plans/alpha.claims.md",
        ],
    );
    ledger_git(
        root,
        &config,
        &["update-index", "--chmod=+x", "consumer/src/lib.rs"],
    );
    // The file on disk follows the index where the file system keeps the mode.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("consumer/src/lib.rs");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (code, record) = ledger_run(root, &config, &base);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        ledger_selected(&record),
        [ledger_unit("core", "--lib", Some("a::"))]
    );
    assert!(precheck_issues(&record).is_empty(), "{record}");
    let open = "ledger: no selected test covers the change of";
    let expected = [
        (
            "consumer/src/lib.rs",
            "only the file mode of consumer/src/lib.rs changed".to_owned(),
        ),
        ("core/src/lib.rs", format!("{open} core/src/lib.rs")),
        (
            "core/src/lib.rs",
            format!("{open} function spare of core/src/lib.rs"),
        ),
        (
            "docs/guide.md",
            "ledger: no documentation check and no test reads docs/guide.md".to_owned(),
        ),
    ]
    .map(|(path, detail)| (path.to_owned(), detail));
    assert_eq!(ledger_notes(&record), expected);
    assert!(units_non_list(&record)
        .iter()
        .all(|unit| unit["status"] == "passed"));
}

#[test]
fn test_run_ledger_affected_run_of_a_root_function_without_callers_runs_the_whole_targets() {
    let (fixture, holder, base) = ledger_repo();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    ledger_write(
        root,
        "core/src/lib.rs",
        &format!("mod a;\n{}", ledger_source("spare", 2, "core_case")),
    );
    ledger_git(root, &config, &["add", "core/src/lib.rs"]);
    let (code, record) = ledger_affected_run(root, &config, &base);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        ledger_selected(&record),
        [
            ledger_unit("consumer", "--lib", None),
            ledger_unit("core", "--bin core", None),
            ledger_unit("core", "--lib", None),
            ledger_unit("core", "--test flow", None),
        ]
    );
    assert!(record.get("notes").is_none(), "{record}");
}

#[test]
fn test_run_ledger_affected_run_of_a_binary_change_runs_its_integration_tests() {
    let (fixture, holder, base) = ledger_repo();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    ledger_write(
        root,
        "core/src/main.rs",
        &format!(
            "{} {}() {{}}\n\n{}",
            "fn",
            "main",
            ledger_source("flag", 2, "bin_case")
        ),
    );
    ledger_git(root, &config, &["add", "core/src/main.rs"]);
    let (code, record) = ledger_affected_run(root, &config, &base);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        ledger_selected(&record),
        [
            ledger_unit("core", "--bin core", None),
            ledger_unit("core", "--test flow", None),
        ]
    );
}

#[test]
fn test_run_ledger_path_without_an_owner_is_an_issue_beside_the_selected_units() {
    let (fixture, holder, base) = ledger_repo();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    ledger_write(root, "core/src/a.rs", &ledger_source("alpha", 2, "a_case"));
    ledger_write(root, "tools/script.sh", "exit 0\n");
    ledger_git(root, &config, &["add", "-A", "--", "core", "tools"]);
    let (code, record) = ledger_run(root, &config, &base);
    assert_eq!(code, Some(1), "{:?}", selection_details(&record));
    assert_eq!(
        ledger_selected(&record),
        [ledger_unit("core", "--lib", Some("a::"))]
    );
    // The other changed paths of the diff select no Cargo target, which stays its own gap.
    assert_eq!(
        precheck_issues(&record),
        [
            (
                "unclassified-path".to_owned(),
                Some("tools/script.sh".to_owned())
            ),
            ("scope-gap".to_owned(), None),
        ]
    );
    assert_eq!(
        selection_details(&record)[1],
        "empty required selection after removals"
    );
    assert!(record.get("notes").is_none(), "{record}");
}

/// The engine phase fixture whose declared cases pass.
/// Returns the repo, the home directory, the task id and an empty git config.
fn engine_retry_fixture() -> (TempDir, TempDir, String, std::path::PathBuf) {
    let (repo, home, task) = engine_phase_fixture(false, false);
    let config = home.path().join("empty-config");
    fs::write(&config, "").unwrap();
    (repo, home, task, config)
}

/// Commits `path` and makes that commit the Task Final Commit of the prompt.
fn engine_retry_commit(root: &Path, config: &Path, path: &str) -> String {
    ledger_git(root, config, &["add", "-f", "--", path]);
    ledger_git(root, config, &["commit", "-q", "-m", "step"]);
    let head = ledger_git(root, config, &["rev-parse", "HEAD"]);
    let prompt = root.join(".dev/plans/alpha.prompt.md");
    let text = fs::read_to_string(&prompt).unwrap();
    let kept: Vec<String> = text
        .lines()
        .map(|line| {
            if line.starts_with("Task Final Commit:") {
                format!("Task Final Commit: {head}")
            } else {
                line.to_owned()
            }
        })
        .collect();
    fs::write(&prompt, format!("{}\n", kept.join("\n"))).unwrap();
    head
}

fn engine_retry_pointer(root: &Path, task: &str) -> serde_json::Value {
    let path = root.join(format!(".dev/pipeline/alpha/{task}/test-run.current.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn test_engine_phase_retry_runs_the_failed_unit_the_fix_diff_and_the_declared_units_alone() {
    let (repo, home, task, config) = engine_retry_fixture();
    let root = repo.path();
    let empty = format!("{} c_case() {{}}", "fn");
    let failing = format!("{} c_case() {PHASE_FAILING_CASE}", "fn");
    ledger_write(
        root,
        "src/c.rs",
        &SELECTION_MODULE_C.replace(&empty, &failing),
    );
    let first_head = engine_retry_commit(root, &config, "src/c.rs");
    let output = engine_phase_run(root, home.path(), &task);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let first = engine_phase_record(&stderr);
    assert_eq!(first["mode"], "task");
    // The task diff of the first run reaches the modules `a`, `b` and `c`.
    let commands = selection_commands(&first);
    for module in ["a::", "b::", "c::"] {
        assert!(
            commands.contains(&format!("cargo test -p fixture --lib {module}")),
            "{commands:?}"
        );
    }
    assert_eq!(
        engine_retry_pointer(root, &task)["head"],
        first_head.as_str()
    );

    ledger_write(
        root,
        "src/c.rs",
        &SELECTION_MODULE_C.replace("    3\n", "    4\n"),
    );
    let second_head = engine_retry_commit(root, &config, "src/c.rs");
    let output = engine_phase_run(root, home.path(), &task);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let record = engine_phase_record(&stdout);
    assert_eq!(record["mode"], "failures", "{record}");
    assert_eq!(record["task"], task.as_str());
    assert_eq!(record["base"], first_head.as_str());
    assert_eq!(record["head"], second_head.as_str());
    assert!(record["issues"].as_array().unwrap().is_empty(), "{record}");
    assert_eq!(
        selection_commands(&record),
        [
            "cargo test -p fixture --lib c::tests::c_case -- --exact",
            "cargo test -p fixture --lib a::tests::a_case -- --exact",
            "cargo test -p fixture --lib b::tests::b_case -- --exact",
            "cargo test -p fixture --lib c::",
        ]
    );
    assert!(units_non_list(&record)
        .iter()
        .all(|unit| unit["status"] == "passed"));
    assert_eq!(
        engine_retry_pointer(root, &task)["head"],
        second_head.as_str()
    );
    let spec = engine_phase_spec(root, &task);
    assert!(spec.contains("TEST_RUN: `"), "{spec}");
    // Each TEST operation names the mode of its run.
    let operations = root.join(format!(".dev/pipeline/alpha/{task}/operations"));
    let mut modes: Vec<String> = fs::read_dir(operations)
        .unwrap()
        .flat_map(|key| fs::read_dir(key.unwrap().path()).unwrap())
        .filter_map(|attempt| fs::read(attempt.unwrap().path().join("claim.json")).ok())
        .filter_map(|claim| {
            let claim: serde_json::Value = serde_json::from_slice(&claim).unwrap();
            let argv = &claim["binding"]["authority"]["argv"];
            // The operations of the units sit beside those of the TEST phase.
            (argv[0] == "test-run").then(|| argv[2].as_str().unwrap().to_owned())
        })
        .collect();
    modes.sort();
    assert_eq!(modes, ["failures", "task"]);
}

#[test]
fn test_engine_phase_retry_of_a_plan_only_fix_runs_the_declared_units_alone() {
    let (repo, home, task, config) = engine_retry_fixture();
    let root = repo.path();
    let first_head = ledger_git(root, &config, &["rev-parse", "HEAD"]);
    // The earlier run leaves no TESTER attempt open: a standalone run and its pointer.
    let (code, first) = precheck_run(
        root,
        &[
            "--mode",
            "task",
            "--prompt",
            ".dev/plans/alpha.prompt.md",
            "--task",
            &task,
        ],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&first));
    let run = root
        .join(".dev/pipeline/alpha/test-runs")
        .join(first["run_id"].as_str().unwrap())
        .join("run.json");
    fs::write(
        root.join(format!(".dev/pipeline/alpha/{task}/test-run.current.json")),
        serde_json::json!({"run":run,"head":first_head,"build_id":first["build_id"]}).to_string(),
    )
    .unwrap();

    ledger_write(root, ".dev/plans/notes.md", "wording\n");
    let second_head = engine_retry_commit(root, &config, ".dev/plans/notes.md");
    let output = engine_phase_run(root, home.path(), &task);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let record = engine_phase_record(&stdout);
    assert_eq!(record["mode"], "failures", "{record}");
    assert_eq!(record["base"], first_head.as_str());
    assert_eq!(record["head"], second_head.as_str());
    assert!(record["issues"].as_array().unwrap().is_empty(), "{record}");
    assert_eq!(
        selection_commands(&record),
        [
            "cargo test -p fixture --lib a::tests::a_case -- --exact",
            "cargo test -p fixture --lib b::tests::b_case -- --exact",
        ]
    );
    assert_eq!(record["notes"][0]["path"], ".dev/plans/notes.md");
    assert_eq!(
        engine_retry_pointer(root, &task)["head"],
        second_head.as_str()
    );
}

/// `ledger_repo` with a constant in the module of `core` at its base, and that constant changed
/// and staged. Returns the repo, an empty git config and the base commit.
fn widen_constant_change() -> (TempDir, TempDir, String) {
    let (fixture, holder, _) = ledger_repo();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    let module = |value: u32| {
        format!(
            "pub const LIMIT: u32 = {value};\n{}",
            ledger_source("alpha", 1, "a_case")
        )
    };
    ledger_write(root, "core/src/a.rs", &module(1));
    ledger_git(root, &config, &["add", "core/src/a.rs"]);
    ledger_git(root, &config, &["commit", "-q", "-m", "constant"]);
    let base = ledger_git(root, &config, &["rev-parse", "HEAD"]);
    ledger_write(root, "core/src/a.rs", &module(2));
    ledger_git(root, &config, &["add", "core/src/a.rs"]);
    (fixture, holder, base)
}

/// The sorted names of the cases that the run record shows as run and passed.
fn widen_passed_cases(root: &Path, record: &serde_json::Value) -> Vec<String> {
    // A run with a prompt sits one directory below a run without one.
    let pipeline = root.join(".dev/pipeline");
    let run_id = record["run_id"].as_str().unwrap();
    let run = fs::read_dir(&pipeline)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .chain([pipeline.clone()])
        .map(|scope| scope.join("test-runs").join(run_id))
        .find(|run| run.is_dir())
        .unwrap_or_else(|| panic!("no run directory: {record}"));
    let units = units_non_list(record);
    assert!(
        units.iter().all(|unit| unit["status"] == "passed"),
        "{record}"
    );
    let mut cases: Vec<String> = units
        .iter()
        .flat_map(|unit| {
            let stdout = fs::read_to_string(run.join(unit["stdout"].as_str().unwrap())).unwrap();
            stdout
                .lines()
                .filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    cases.sort();
    cases
}

#[test]
fn test_run_widen_affected_run_of_a_module_constant_runs_the_owner_and_its_dependent() {
    let (fixture, holder, base) = widen_constant_change();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    let (code, record) = ledger_affected_run(root, &config, &base);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        ledger_selected(&record),
        [
            ledger_unit("consumer", "--lib", None),
            ledger_unit("core", "--bin core", None),
            ledger_unit("core", "--lib", None),
            ledger_unit("core", "--test flow", None),
        ]
    );
    assert!(precheck_issues(&record).is_empty(), "{record}");
    assert!(record.get("notes").is_none(), "{record}");
    assert_eq!(
        widen_passed_cases(root, &record),
        [
            "a::tests::a_case",
            "flow_case",
            "tests::bin_case",
            "tests::consumer_case",
            "tests::core_case",
        ]
    );
}

#[test]
fn test_run_widen_task_run_of_a_module_constant_runs_its_module_and_notes_it() {
    let (fixture, holder, base) = widen_constant_change();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    let (code, record) = ledger_run(root, &config, &base);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        ledger_selected(&record),
        [ledger_unit("core", "--lib", Some("a::"))]
    );
    assert!(precheck_issues(&record).is_empty(), "{record}");
    assert_eq!(
        ledger_notes(&record),
        [(
            "core/src/a.rs".to_owned(),
            "ledger: the selected units do not cover the whole change of the module-level line core/src/a.rs:1"
                .to_owned()
        )]
    );
    assert_eq!(widen_passed_cases(root, &record), ["a::tests::a_case"]);
}

#[test]
fn test_run_occurrence_task_run_of_a_function_passed_as_a_value_runs_that_module() {
    let (fixture, holder, _) = ledger_repo();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    // `b` passes the function on without calling it, and `c` only mentions it in a comment and a
    // string.
    let name = "occurrence_passed_value";
    let changed = |value: u32| ledger_source(name, value, "a_case");
    let user = format!(
        "pub {} hand_on() -> u32 {{\n    Some(0).map_or_else(crate::a::{name}, |held| held)\n}}\n\n{}",
        "fn",
        ledger_source("beside", 2, "b_case")
    );
    let quiet = format!(
        "// {name}\npub const NAME: &str = \"{name}\";\n\n{}",
        ledger_source("quiet", 3, "c_case")
    );
    ledger_write(
        root,
        "core/src/lib.rs",
        "pub mod a;\npub mod b;\npub mod c;\n",
    );
    ledger_write(root, "core/src/a.rs", &changed(1));
    ledger_write(root, "core/src/b.rs", &user);
    ledger_write(root, "core/src/c.rs", &quiet);
    ledger_git(root, &config, &["add", "core/src"]);
    ledger_git(root, &config, &["commit", "-q", "-m", "value"]);
    let base = ledger_git(root, &config, &["rev-parse", "HEAD"]);
    ledger_write(root, "core/src/a.rs", &changed(2));
    ledger_git(root, &config, &["add", "core/src/a.rs"]);
    let (code, record) = ledger_run(root, &config, &base);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert_eq!(
        ledger_selected(&record),
        [
            ledger_unit("core", "--lib", Some("a::")),
            ledger_unit("core", "--lib", Some("b::")),
        ]
    );
    assert!(precheck_issues(&record).is_empty(), "{record}");
    assert!(record.get("notes").is_none(), "{record}");
    assert_eq!(
        widen_passed_cases(root, &record),
        ["a::tests::a_case", "b::tests::b_case"]
    );
}

/// A package whose lib has two cases, whose bin has one and whose trusted documentation command
/// is `git --version`. Its last commit changes one function and the documented file. Returns the
/// repo, an empty git config, the base commit and the head commit.
fn unit_ledger_repo() -> (TempDir, TempDir, String, String) {
    let fixture = TempDir::new().unwrap();
    let holder = TempDir::new().unwrap();
    let config = holder.path().join("empty-config");
    fs::write(&config, "").unwrap();
    let root = fixture.path();
    let library = |value: u32| {
        format!(
            "{}{}",
            ledger_source("alpha", value, "a_case"),
            format_args!(
                "#[cfg(test)]\nmod more {{\n    #[test]\n{}}}\n",
                shared_build_item("second_case", "")
            )
        )
    };
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n".to_owned(),
        ),
        ("src/lib.rs", library(1)),
        (
            "src/main.rs",
            format!(
                "{} {}() {{}}\n\n{}",
                "fn",
                "main",
                ledger_source("flag", 1, "bin_case")
            ),
        ),
        ("README.md", "one\n".to_owned()),
        (
            ".dev/project.md",
            "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"git --version\"]}}\n```\n".to_owned(),
        ),
        (".gitignore", ".dev/pipeline/\ntarget/\n".to_owned()),
    ] {
        ledger_write(root, path, &text);
    }
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    ledger_git(root, &config, &["init", "-q", "-b", "main"]);
    let base = build_only_commit(root, &config);
    ledger_git(root, &config, &["update-ref", "refs/gal/last-good", &base]);
    ledger_write(root, "src/lib.rs", &library(2));
    ledger_write(root, "README.md", "two\n");
    let head = build_only_commit(root, &config);
    (fixture, holder, base, head)
}

/// The id of each selected unit of `kind`.
fn unit_ledger_ids(record: &serde_json::Value, kind: &str) -> Vec<String> {
    record["selection"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|unit| unit["kind"] == kind)
        .map(|unit| unit["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The unit ids of the results beside the listing, sorted.
fn unit_ledger_result_ids(record: &serde_json::Value) -> Vec<String> {
    let mut ids: Vec<String> = units_non_list(record)
        .iter()
        .map(|unit| unit["unit_id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

#[test]
fn test_run_unit_ledger_affected_run_with_split_cases_and_a_command_adds_no_gap() {
    let (fixture, holder, base, head) = unit_ledger_repo();
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let (code, record) = build_only_run(
        root,
        &config,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(0), "{record}");
    assert!(build_only_issues(&record).is_empty(), "{record}");
    assert_eq!(
        selection_commands(&record),
        [
            "cargo test -p fixture --bin fixture",
            "cargo test -p fixture --lib",
            "git --version",
        ],
        "{record}"
    );
    // The two cases of the lib unit run under the unit id and a number.
    assert_eq!(
        unit_ledger_result_ids(&record),
        ["unit-001", "unit-002-0", "unit-002-1", "unit-003"],
        "{record}"
    );
}

#[test]
fn test_run_unit_ledger_task_run_with_baseline_parts_adds_no_gap() {
    let (fixture, holder, _, head) = unit_ledger_repo();
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    selection_prompt(
        root,
        &head,
        &head,
        "  - **Baseline**: `cargo test -p fixture --lib --bin fixture`",
    );
    let (code, record) = build_only_run(root, &config, &shared_build_args());
    assert_eq!(code, Some(0), "{record}");
    assert!(build_only_issues(&record).is_empty(), "{record}");
    assert_eq!(unit_ledger_ids(&record, "baseline"), ["unit-001"]);
    // The unit splits by target, and the lib part splits again by case.
    assert_eq!(
        unit_ledger_result_ids(&record),
        ["unit-001-0-0", "unit-001-0-1", "unit-001-1"],
        "{record}"
    );
}

/// A file stands where the first build slot belongs, so the build stage stops before the listing
/// and the command unit never starts.
#[test]
fn test_run_unit_ledger_command_unit_that_a_stopped_build_leaves_out_gets_a_gap() {
    let (fixture, holder, base, head) = unit_ledger_repo();
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    ledger_write(root, ".dev/pipeline/test-runs/cargo-target-base", "blocked");
    let (code, record) = build_only_run(
        root,
        &config,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(1), "{record}");
    assert_eq!(
        precheck_stage_names(&record),
        ["entry", "precheck", "selection", "build"]
    );
    assert!(record["units"].as_array().unwrap().is_empty(), "{record}");
    assert_eq!(unit_ledger_ids(&record, "command"), ["unit-003"]);
    let issue = |kind: &str, unit: &str| (kind.to_owned(), Some(unit.to_owned()), None);
    assert_eq!(
        build_only_issues(&record),
        [
            issue("build-failed", "unit-001"),
            issue("build-failed", "unit-002"),
            issue("scope-gap", "unit-003"),
        ],
        "{record}"
    );
    assert_eq!(
        selection_details(&record).last().unwrap(),
        "ledger: selected unit unit-003 has no result and no issue: git --version",
        "{record}"
    );
}

#[test]
fn test_run_unit_ledger_unit_added_after_the_build_adds_no_gap() {
    let (fixture, holder, base) = build_only_repo(Some(BUILD_ONLY_SCRIPT));
    let (root, config) = (fixture.path(), holder.path().join("empty-config"));
    let head = build_only_change(root, &config, "two\n");
    let (code, record) = build_only_run(
        root,
        &config,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(0), "{record}");
    assert!(build_only_issues(&record).is_empty(), "{record}");
    assert_eq!(unit_ledger_ids(&record, "test"), ["unit-001"], "{record}");
    assert_eq!(unit_ledger_result_ids(&record), ["unit-001"], "{record}");
}

#[test]
fn test_run_fence_cfg_test_run_ledger_change_under_a_disabled_cfg_writes_a_note_and_exits_zero() {
    let (fixture, holder, _) = ledger_repo();
    let root = fixture.path();
    let config = holder.path().join("empty-config");
    let changed = |value: u32| {
        format!(
            "#[cfg(target_os = \"none\")]\npub {} gated_off() -> u32 {{\n    {value}\n}}\n\n{}",
            "fn",
            ledger_source("alpha", 1, "a_case")
        )
    };
    ledger_write(root, "core/src/a.rs", &changed(1));
    ledger_git(root, &config, &["add", "core/src/a.rs"]);
    ledger_git(root, &config, &["commit", "-q", "-m", "gated"]);
    let base = ledger_git(root, &config, &["rev-parse", "HEAD"]);
    ledger_write(root, "core/src/a.rs", &changed(2));
    ledger_git(root, &config, &["add", "core/src/a.rs"]);
    let (code, record) = ledger_run(root, &config, &base);
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    assert!(precheck_issues(&record).is_empty(), "{record}");
    assert!(ledger_selected(&record).is_empty(), "{record}");
    assert_eq!(
        ledger_notes(&record),
        [(
            "core/src/a.rs".to_owned(),
            format!(
                "function gated_off of core/src/a.rs is under cfg(target_os = \"none\"), which is disabled on {}, so no test is selected for it",
                std::env::consts::OS
            ),
        )]
    );
}

const EVIDENCE_ACCEPTANCE: &str = "  - **Acceptance**: `cargo test -p evcore --lib tests::core_case -- --exact`\n  - `cargo test -p evapp --lib tests::app_case -- --exact`\n  - `cargo test -p evapp --lib tests::cwd_is_manifest_dir -- --exact`\n  - `cargo test -p evsolo --lib tests::solo_case -- --exact`\n  - `cargo test -p evanchor --lib tests::anchor_case -- --exact`\n  - `cargo test -p evprobe --test bound bound_case -- --exact`\n  - `cargo test -p evprobe --test sandbox sandbox_case -- --exact`\n  - `cargo test -p evprobe --test cwd cwd_case -- --exact`";
const EVIDENCE_UNITS: [&str; 8] = [
    "evcore::tests::core_case",
    "evapp::tests::app_case",
    "evapp::tests::cwd_is_manifest_dir",
    "evsolo::tests::solo_case",
    "evanchor::tests::anchor_case",
    "evprobe::bound_case",
    "evprobe::sandbox_case",
    "evprobe::cwd_case",
];

/// One indented fixture function. The keyword is joined here so fixture text never repeats it.
fn evidence_fn(name: &str, body: &str) -> String {
    format!("{} {name}() {{{body}}}\n", "fn")
}

fn evidence_write(root: &Path, path: &str, text: &str) {
    let target = root.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(target, text).unwrap();
}

fn evidence_package(root: &Path, name: &str, dependency: Option<&str>, lib: &str) {
    let mut manifest =
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    if let Some(dependency) = dependency {
        manifest.push_str(&format!(
            "\n[dependencies]\n{dependency} = {{ path = \"../{dependency}\" }}\n"
        ));
    }
    evidence_write(root, &format!("crates/{name}/Cargo.toml"), &manifest);
    evidence_write(root, &format!("crates/{name}/src/lib.rs"), lib);
}

fn evidence_core_source(body: &str) -> String {
    format!(
        "pub {} {} {{ {body} }}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n{}}}\n",
        "fn",
        "core_value() -> u32",
        evidence_fn("core_case", "")
    )
}

/// A workspace of five packages. Package evapp depends on package evcore, package evsolo stands
/// alone, package evanchor anchors at the repo root and package evprobe holds three integration
/// targets: one bound to the real repo HEAD, one that reads HEAD only in a scratch dir and one
/// that discovers the current dir. Returns the repo and its commit.
fn evidence_repo() -> (TempDir, String) {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path();
    precheck_git(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    evidence_package(root, "evcore", None, &evidence_core_source("1"));
    let app = format!(
        "pub {} {} {{ evcore::core_value() + 1 }}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n{}    #[test]\n{}}}\n",
        "fn", "app_value() -> u32",
        evidence_fn("app_case", " assert_eq!(super::app_value(), 2); "),
        evidence_fn(
            "cwd_is_manifest_dir",
            " let cwd = std::env::current_dir().unwrap(); let mut out = std::io::stdout(); std::io::Write::write_all(&mut out, format!(\"EVCWD:{}\\n\", cwd.display()).as_bytes()).unwrap(); std::io::Write::flush(&mut out).unwrap(); let manifest = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")); assert_eq!(cwd.canonicalize().unwrap(), manifest.canonicalize().unwrap()); "
        )
    );
    evidence_package(root, "evapp", Some("evcore"), &app);
    evidence_package(
        root,
        "evsolo",
        None,
        &format!(
            "#[cfg(test)]\nmod tests {{\n    #[test]\n{}}}\n",
            evidence_fn("solo_case", "")
        ),
    );
    evidence_write(
        root,
        "crates/evsolo/build.rs",
        &evidence_fn("main", " println!(\"cargo:rerun-if-changed=build.rs\"); "),
    );
    let anchor = format!(
        "pub {} {} {{\n    std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\")\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n{}}}\n",
        "fn", "repo_root() -> std::path::PathBuf",
        evidence_fn(
            "anchor_case",
            " assert!(super::repo_root().join(\"Cargo.toml\").exists()); "
        )
    );
    evidence_package(root, "evanchor", None, &anchor);
    evidence_package(root, "evprobe", None, "");
    evidence_write(
        root,
        "crates/evprobe/tests/bound.rs",
        &format!(
            "#[test]\n{}",
            evidence_fn(
                "bound_case",
                "\n    let _ = std::process::Command::new(\"git\")\n        .args([\"-C\", env!(\"CARGO_MANIFEST_DIR\"), \"rev-parse\", \"HEAD\"])\n        .output();\n"
            )
        ),
    );
    evidence_write(
        root,
        "crates/evprobe/tests/sandbox.rs",
        &format!(
            "#[test]\n{}",
            evidence_fn(
                "sandbox_case",
                "\n    let scratch = std::env::temp_dir();\n    let _ = std::process::Command::new(\"git\")\n        .args([\"-C\", scratch.to_str().unwrap_or(\".\"), \"rev-parse\", \"HEAD\"])\n        .output();\n"
            )
        ),
    );
    evidence_write(
        root,
        "crates/evprobe/tests/cwd.rs",
        &format!(
            "#[test]\n{}",
            evidence_fn("cwd_case", " let _ = std::env::current_dir(); ")
        ),
    );
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/spec.md"), "spec one\n").unwrap();
    fs::write(root.join("README.md"), "one\n").unwrap();
    evidence_write(
        root,
        ".dev/project.md",
        "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"git --version\"]}}\n```\n",
    );
    let lock = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let head = precheck_commit(root, "evidence fixture");
    (fixture, head)
}

fn evidence_run(root: &Path, head: &str, env: &[(&str, &str)]) -> serde_json::Value {
    selection_prompt(root, head, head, EVIDENCE_ACCEPTANCE);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .arg("test-run")
        .args(shared_build_args())
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let record = serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap())
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    record
}

/// The evidence of every case and command unit of a run, keyed by package and case name.
fn evidence_by_unit(
    record: &serde_json::Value,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    record["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|unit| !unit["unit_id"].as_str().unwrap().starts_with("list-"))
        .map(|unit| {
            let evidence = unit["evidence"].clone();
            assert!(evidence.is_object(), "unit without evidence: {unit}");
            let key = format!(
                "{}::{}",
                evidence["unit_key"]["package"].as_str().unwrap_or("?"),
                evidence["unit_key"]["case"].as_str().unwrap_or("?")
            );
            (key, evidence)
        })
        .collect()
}

fn evidence_run_units(
    root: &Path,
    head: &str,
    env: &[(&str, &str)],
) -> std::collections::BTreeMap<String, serde_json::Value> {
    let units = evidence_by_unit(&evidence_run(root, head, env));
    for name in EVIDENCE_UNITS {
        assert!(
            units.contains_key(name),
            "no evidence for {name}: {units:?}"
        );
        assert!(
            units[name]["identity"].is_string(),
            "{name}: {}",
            units[name]
        );
    }
    units
}

fn evidence_identity_of(
    units: &std::collections::BTreeMap<String, serde_json::Value>,
    name: &str,
) -> String {
    units[name]["identity"].as_str().unwrap().to_owned()
}

fn evidence_established(
    units: &std::collections::BTreeMap<String, serde_json::Value>,
    name: &str,
) -> bool {
    units[name]["input_coverage"] == "established"
}

#[test]
fn evidence_identity_plan_only_commit_keeps_established_identity() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first = evidence_run_units(root, &head, &[]);
    evidence_write(root, ".dev/plans/other.md", "a plan note\n");
    let next = precheck_commit(root, "plan only");
    let second = evidence_run_units(root, &next, &[]);
    for name in EVIDENCE_UNITS {
        let same = evidence_identity_of(&first, name) == evidence_identity_of(&second, name);
        let bound = first[name]["commit_bound"] == true;
        if evidence_established(&first, name) && !bound {
            assert!(
                same,
                "{name} changed after a commit that only touches plans"
            );
        } else {
            assert!(!same, "{name} must change: bound={bound}");
        }
    }
    assert!(EVIDENCE_UNITS
        .iter()
        .any(|name| evidence_established(&first, name)));
}

#[test]
fn evidence_identity_one_crate_change_moves_only_units_whose_closure_holds_it() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first = evidence_run_units(root, &head, &[]);
    evidence_write(
        root,
        "crates/evcore/src/lib.rs",
        &evidence_core_source("1 + 0"),
    );
    let next = precheck_commit(root, "change evcore");
    let second = evidence_run_units(root, &next, &[]);
    for name in [
        "evcore::tests::core_case",
        "evapp::tests::app_case",
        "evapp::tests::cwd_is_manifest_dir",
    ] {
        assert_ne!(
            evidence_identity_of(&first, name),
            evidence_identity_of(&second, name),
            "{name}"
        );
    }
    for name in ["evsolo::tests::solo_case", "evprobe::sandbox_case"] {
        assert_eq!(
            evidence_identity_of(&first, name),
            evidence_identity_of(&second, name),
            "{name}"
        );
    }
}

#[test]
fn evidence_identity_repo_shared_tree_file_changes_every_established_unit() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first = evidence_run_units(root, &head, &[]);
    fs::write(root.join("docs/spec.md"), "spec two\n").unwrap();
    let next = precheck_commit(root, "change docs");
    let second = evidence_run_units(root, &next, &[]);
    for name in EVIDENCE_UNITS {
        assert_ne!(
            evidence_identity_of(&first, name),
            evidence_identity_of(&second, name),
            "{name}"
        );
    }
}

#[test]
fn evidence_identity_gal_prefixed_variable_changes_it() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first = evidence_run_units(root, &head, &[]);
    let second = evidence_run_units(root, &head, &[("GAL_EVIDENCE_PROBE", "1")]);
    let third = evidence_run_units(root, &head, &[("GAL_EVIDENCE_PROBE", "2")]);
    for name in EVIDENCE_UNITS {
        let (one, two, three) = (
            evidence_identity_of(&first, name),
            evidence_identity_of(&second, name),
            evidence_identity_of(&third, name),
        );
        assert_ne!(one, two, "{name}");
        assert_ne!(two, three, "{name}");
    }
}

#[test]
fn evidence_identity_rustflags_change_it() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first = evidence_run_units(root, &head, &[]);
    let second = evidence_run_units(root, &head, &[("RUSTFLAGS", "--cap-lints=warn")]);
    for name in EVIDENCE_UNITS {
        assert_ne!(
            evidence_identity_of(&first, name),
            evidence_identity_of(&second, name),
            "{name}"
        );
    }
}

#[test]
fn evidence_identity_binary_hash_difference_with_the_same_inputs_keeps_it() {
    let (fixture, head) = evidence_repo();
    let first_root = fixture.path();
    let copy = TempDir::new().unwrap();
    let copy_root = copy.path().join("copy");
    precheck_git(
        copy.path(),
        &[
            "clone",
            "-q",
            first_root.to_str().unwrap(),
            copy_root.to_str().unwrap(),
        ],
    );
    let first_record = evidence_run(first_root, &head, &[]);
    let second_record = evidence_run(&copy_root, &head, &[]);
    assert_ne!(first_record["build_id"], second_record["build_id"]);
    let (first, second) = (
        evidence_by_unit(&first_record),
        evidence_by_unit(&second_record),
    );
    for name in EVIDENCE_UNITS {
        assert!(first[name]["binary_hash"].is_string());
        assert!(second[name]["binary_hash"].is_string());
        assert_ne!(
            first[name]["binary_hash"], second[name]["binary_hash"],
            "{name}"
        );
        assert_eq!(
            evidence_identity_of(&first, name),
            evidence_identity_of(&second, name),
            "{name}"
        );
        assert_ne!(first[name]["build_id"], second[name]["build_id"], "{name}");
    }
}

#[test]
fn evidence_identity_repo_root_anchor_and_current_dir_target_are_unestablished() {
    let (fixture, head) = evidence_repo();
    let units = evidence_run_units(fixture.path(), &head, &[]);
    let anchor = &units["evanchor::tests::anchor_case"];
    assert_eq!(anchor["input_coverage"], "unestablished");
    assert_eq!(anchor["coverage_reason"], "anchor-repo-root");
    assert_eq!(anchor["coverage_location"], "crates/evanchor/src/lib.rs:2");
    let discovery = &units["evprobe::cwd_case"];
    assert_eq!(discovery["input_coverage"], "unestablished");
    assert_eq!(discovery["coverage_reason"], "runtime-repo-discovery");
    assert_eq!(
        discovery["coverage_location"],
        "crates/evprobe/tests/cwd.rs:2"
    );
    for evidence in [anchor, discovery] {
        let inputs = evidence["inputs"].as_array().unwrap();
        assert!(
            inputs.iter().any(|input| input["kind"] == "whole-tree"),
            "{evidence}"
        );
        assert!(
            inputs.iter().all(|input| input["kind"] != "package-tree"),
            "{evidence}"
        );
    }
    for name in [
        "evcore::tests::core_case",
        "evsolo::tests::solo_case",
        "evprobe::sandbox_case",
    ] {
        assert_eq!(units[name]["input_coverage"], "established", "{name}");
        assert!(units[name]["coverage_reason"].is_null(), "{name}");
    }
}

#[test]
fn evidence_identity_commit_bound_target_needs_a_real_repo_head_form() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first = evidence_run_units(root, &head, &[]);
    let bound = &first["evprobe::bound_case"];
    assert_eq!(bound["commit_bound"], true);
    assert_eq!(bound["input_coverage"], "established");
    assert!(bound["commit_bound_location"]
        .as_str()
        .unwrap()
        .starts_with("crates/evprobe/tests/bound.rs:"));
    let sandbox = &first["evprobe::sandbox_case"];
    assert_eq!(sandbox["commit_bound"], false);
    assert_eq!(sandbox["input_coverage"], "established");
    // A commit with the same tree moves the bound identity and leaves the other one.
    let next = precheck_commit(root, "empty commit");
    let second = evidence_run_units(root, &next, &[]);
    assert_ne!(
        evidence_identity_of(&first, "evprobe::bound_case"),
        evidence_identity_of(&second, "evprobe::bound_case")
    );
    assert_eq!(
        evidence_identity_of(&first, "evprobe::sandbox_case"),
        evidence_identity_of(&second, "evprobe::sandbox_case")
    );
}

#[test]
fn evidence_identity_opaque_command_unit_binds_the_whole_tree() {
    let (fixture, base) = evidence_repo();
    let root = fixture.path();
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    fs::write(root.join("README.md"), "two\n").unwrap();
    let head = precheck_commit(root, "docs");
    let (code, record) = precheck_run(
        root,
        &["--mode", "affected", "--base", &base, "--head", &head],
    );
    assert_eq!(code, Some(0), "{:?}", selection_details(&record));
    let units = evidence_by_unit(&record);
    let command = units
        .values()
        .find(|evidence| evidence["unit_key"]["kind"] == "command")
        .unwrap_or_else(|| panic!("no command unit: {units:?}"));
    assert!(command["identity"].is_string());
    assert_eq!(command["input_coverage"], "unestablished");
    assert_eq!(command["coverage_reason"], "opaque-command");
    assert_eq!(command["coverage_location"], "git --version");
    assert!(command["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|input| input["kind"] == "whole-tree"));
    assert!(command["tested_tree"].is_string());
}

#[test]
fn evidence_identity_opaque_command_unit_moves_with_a_plan_only_commit() {
    let (fixture, base) = evidence_repo();
    let root = fixture.path();
    precheck_git(root, &["update-ref", "refs/gal/last-good", &base]);
    fs::write(root.join("README.md"), "two\n").unwrap();
    let head = precheck_commit(root, "docs");
    let args = |head: &str| {
        vec![
            "--mode".to_owned(),
            "affected".to_owned(),
            "--base".to_owned(),
            base.clone(),
            "--head".to_owned(),
            head.to_owned(),
        ]
    };
    let command_identity = |head: &str| {
        let owned = args(head);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        let (code, record) = precheck_run(root, &refs);
        assert_eq!(code, Some(0), "{:?}", selection_details(&record));
        let units = evidence_by_unit(&record);
        let command = units
            .values()
            .find(|evidence| evidence["unit_key"]["kind"] == "command")
            .unwrap_or_else(|| panic!("no command unit: {units:?}"));
        assert_eq!(command["input_coverage"], "unestablished");
        command["identity"].as_str().unwrap().to_owned()
    };
    let first = command_identity(&head);
    evidence_write(root, ".dev/plans/other.md", "a plan note\n");
    let next = precheck_commit(root, "plan only");
    let second = command_identity(&next);
    assert_ne!(
        first, second,
        "a plan-only commit must move the opaque unit"
    );
}

#[test]
fn evidence_identity_unit_runs_in_the_package_manifest_dir() {
    let (fixture, head) = evidence_repo();
    let record = evidence_run(fixture.path(), &head, &[]);
    let unit = record["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|unit| unit["case"] == "tests::cwd_is_manifest_dir")
        .unwrap_or_else(|| panic!("no cwd unit in {record}"));
    assert_eq!(unit["status"], "passed", "{unit}");
    assert!(unit["evidence"]["identity"].is_string());
    assert_eq!(unit["evidence"]["scan_rule_version"], 2);
    assert!(unit["evidence"]["toolchain_identity"].is_string());
    assert!(unit["evidence"]["build_id"].is_string());
    let stdout_log = fixture
        .path()
        .join(".dev/pipeline/alpha/test-runs")
        .join(record["run_id"].as_str().unwrap())
        .join("units")
        .join(unit["unit_id"].as_str().unwrap())
        .join("stdout.log");
    let printed =
        fs::read_to_string(&stdout_log).unwrap_or_else(|error| panic!("{error}: {stdout_log:?}"));
    let reported = printed
        .lines()
        .find_map(|line| line.split_once("EVCWD:").map(|(_, rest)| rest))
        .unwrap_or_else(|| panic!("no EVCWD line in {printed:?}"));
    // Canonicalizing both sides removes any verbatim prefix difference on Windows.
    let reported = std::path::Path::new(reported.trim())
        .canonicalize()
        .unwrap();
    let manifest_dir = fixture.path().join("crates/evapp").canonicalize().unwrap();
    assert_eq!(reported, manifest_dir, "{printed:?}");
}

/// The slot dir that holds the build of a run, named by the slot number in the run record.
fn evidence_slot_dir(root: &Path, record: &serde_json::Value) -> std::path::PathBuf {
    let name = match record["slot"].as_u64() {
        Some(0) => "cargo-target-base",
        Some(1) => "cargo-target-head",
        other => panic!("no slot in the run record: {other:?}"),
    };
    root.join(".dev/pipeline/alpha").join(name)
}

fn evidence_build_record(dir: &Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(dir.join("gal-build-record.json")).unwrap()).unwrap()
}

#[test]
fn evidence_identity_build_record_lists_filenames_artifacts_and_script_out_dirs() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let record = evidence_run(root, &head, &[]);
    let slot = evidence_slot_dir(root, &record);
    let build = evidence_build_record(&slot);
    assert_eq!(build["build_id"], record["build_id"]);
    let binaries = build["binaries"].as_array().unwrap();
    assert!(!binaries.is_empty());
    for binary in binaries {
        let names = binary["filenames"]
            .as_array()
            .unwrap_or_else(|| panic!("no filenames: {binary}"));
        assert!(!names.is_empty(), "{binary}");
    }
    let artifacts = build["artifacts"].as_array().unwrap();
    for artifact in artifacts {
        assert!(artifact["package_id"].is_string(), "{artifact}");
        assert!(artifact["filenames"].is_array(), "{artifact}");
    }
    let scripts = build["build_scripts"].as_array().unwrap();
    assert!(!scripts.is_empty(), "{build}");
    for script in scripts {
        assert!(script["package_id"].is_string(), "{script}");
        assert!(script["out_dir"].is_string(), "{script}");
    }
}

#[test]
fn evidence_identity_deleted_dep_info_unestablishes_coverage_and_binds_the_whole_tree() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first_record = evidence_run(root, &head, &[]);
    let build = evidence_build_record(&evidence_slot_dir(root, &first_record));
    let mut removed = 0;
    for binary in build["binaries"].as_array().unwrap() {
        if binary["package"] != "evsolo" {
            continue;
        }
        for name in binary["filenames"].as_array().unwrap() {
            let path = Path::new(name.as_str().unwrap());
            let (dir, stem) = (path.parent().unwrap(), path.file_stem().unwrap());
            let stem = stem.to_string_lossy();
            let mut candidates = vec![dir.join(format!("{stem}.d"))];
            if let Some(bare) = stem.strip_prefix("lib") {
                candidates.push(dir.join(format!("{bare}.d")));
            }
            for candidate in candidates {
                if candidate.is_file() {
                    fs::remove_file(candidate).unwrap();
                    removed += 1;
                }
            }
        }
    }
    assert!(removed > 0, "no dep-info file found to delete");
    let second_record = evidence_run(root, &head, &[]);
    assert_eq!(second_record["build_reused"], true);
    let units = evidence_by_unit(&second_record);
    let unit = &units["evsolo::tests::solo_case"];
    assert_eq!(unit["input_coverage"], "unestablished", "{unit}");
    assert_eq!(unit["coverage_reason"], "dep-info-unreadable", "{unit}");
    assert!(
        !unit["coverage_location"].as_str().unwrap().is_empty(),
        "{unit}"
    );
    let triggers = unit["coverage_triggers"].as_array().unwrap();
    assert!(
        triggers
            .iter()
            .any(|trigger| trigger["reason"] == "dep-info-unreadable"),
        "{unit}"
    );
    assert!(unit["identity"].is_string());
    let whole: Vec<_> = unit["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|input| input["kind"] == "whole-tree")
        .collect();
    assert_eq!(whole.len(), 1, "{unit}");
    assert_eq!(whole[0]["oid"], unit["tested_tree"], "{unit}");
    assert!(unit["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|input| input["kind"] != "package-tree"));
}

#[test]
fn evidence_identity_rebuild_after_the_slot_is_deleted_keeps_every_identity() {
    let (fixture, head) = evidence_repo();
    let root = fixture.path();
    let first_record = evidence_run(root, &head, &[]);
    let first = evidence_by_unit(&first_record);
    let slot = evidence_slot_dir(root, &first_record);
    assert!(slot.join("gal-build-record.json").is_file());
    fs::remove_dir_all(&slot).unwrap();
    assert!(!slot.exists());
    let second_record = evidence_run(root, &head, &[]);
    assert_eq!(second_record["build_reused"], false);
    assert_ne!(first_record["build_id"], second_record["build_id"]);
    let rebuilt = evidence_build_record(&evidence_slot_dir(root, &second_record));
    assert_eq!(rebuilt["build_id"], second_record["build_id"]);
    let second = evidence_by_unit(&second_record);
    for name in EVIDENCE_UNITS {
        assert_eq!(
            evidence_identity_of(&first, name),
            evidence_identity_of(&second, name),
            "{name}"
        );
        assert_ne!(first[name]["build_id"], second[name]["build_id"], "{name}");
    }
}

/// One counted case. Each run of the case adds one line to the file named by the environment, so a
/// test sees how many cases really ran.
fn reuse_case(name: &str, check: &str) -> String {
    format!(
        "    #[test]\n{}",
        evidence_fn(
            name,
            &format!(
                " let path = std::env::var(\"EV_COUNTER_FILE\").unwrap(); let mut file = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap(); std::io::Write::write_all(&mut file, b\"{name}\n\").unwrap(); {check} "
            )
        )
    )
}

fn reuse_lib(tag: &str, value: &str, extra: &str, cases: &[(&str, &str)]) -> String {
    let body: String = cases
        .iter()
        .map(|(name, check)| reuse_case(name, check))
        .collect();
    format!(
        "// {tag}\npub {} {} {{ {value} }}\n{extra}\n#[cfg(test)]\nmod tests {{\n{body}}}\n",
        "fn", "value() -> u32"
    )
}

/// What the three fixture packages hold at one step. Package rapp depends on package rcore and
/// package rsolo stands alone.
fn reuse_write_packages(root: &Path, tag: &str, core_value: &str) {
    evidence_package(
        root,
        "rcore",
        None,
        &reuse_lib(
            tag,
            core_value,
            "",
            &[
                ("core_ok", ""),
                ("core_checked", "assert_eq!(super::value(), 1);"),
            ],
        ),
    );
    evidence_package(
        root,
        "rapp",
        Some("rcore"),
        &reuse_lib(tag, "rcore::value() + 1", "", &[("app_ok", "")]),
    );
    evidence_package(
        root,
        "rsolo",
        None,
        &reuse_lib(tag, "7", "", &[("solo_ok", "")]),
    );
}

struct ReuseFixture {
    _temp: TempDir,
    temp_path: std::path::PathBuf,
    repo: std::path::PathBuf,
    counter: std::path::PathBuf,
    base: String,
}

/// A repo `r` and a counter file next to it, so a linked worktree can sit beside the repo under
/// a short path. Returns the fixture after its base commit.
fn reuse_fixture() -> ReuseFixture {
    let temp = TempDir::new().unwrap();
    let temp_path = temp.path().to_path_buf();
    let repo = temp_path.join("r");
    fs::create_dir_all(&repo).unwrap();
    precheck_git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".dev/pipeline/\ntarget/\n").unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    reuse_write_packages(&repo, "base", "1");
    evidence_write(
        &repo,
        ".dev/project.md",
        "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"git --version\"]}}\n```\n",
    );
    fs::write(repo.join("README.md"), "one\n").unwrap();
    let lock = std::process::Command::new("cargo")
        .current_dir(&repo)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let base = precheck_commit(&repo, "base");
    ReuseFixture {
        counter: temp_path.join("counter.txt"),
        _temp: temp,
        temp_path,
        repo,
        base,
    }
}

impl ReuseFixture {
    /// A commit that changes every package, with the core value as given.
    fn commit_sources(&self, tag: &str, core_value: &str) -> String {
        reuse_write_packages(&self.repo, tag, core_value);
        precheck_commit(&self.repo, tag)
    }

    fn lines(&self) -> usize {
        fs::read_to_string(&self.counter)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }
}

fn reuse_run_in(
    root: &Path,
    fixture: &ReuseFixture,
    base: &str,
    head: &str,
) -> (Option<i32>, serde_json::Value) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(root)
        .env("EV_COUNTER_FILE", &fixture.counter)
        .args([
            "test-run", "--mode", "affected", "--base", base, "--head", head,
        ])
        .output()
        .unwrap();
    let record = serde_json::from_str(&fs::read_to_string(test_run_record_path(&output)).unwrap())
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    (output.status.code(), record)
}

fn reuse_run(fixture: &ReuseFixture, head: &str) -> serde_json::Value {
    reuse_run_in(&fixture.repo, fixture, &fixture.base, head).1
}

/// The case units of a run, keyed by package and case name.
fn reuse_units(
    record: &serde_json::Value,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    let by_unit = evidence_by_unit(record);
    record["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|unit| !unit["unit_id"].as_str().unwrap().starts_with("list-"))
        .map(|unit| {
            let evidence = &unit["evidence"];
            let key = format!(
                "{}::{}",
                evidence["unit_key"]["package"].as_str().unwrap_or("?"),
                evidence["unit_key"]["case"].as_str().unwrap_or("?")
            );
            assert!(by_unit.contains_key(&key), "{key}");
            (key, unit.clone())
        })
        .collect()
}

impl ReuseFixture {
    /// A commit that changes only package rcore.
    fn commit_core(&self, tag: &str, core_value: &str) -> String {
        evidence_package(
            &self.repo,
            "rcore",
            None,
            &reuse_lib(
                tag,
                core_value,
                "",
                &[
                    ("core_ok", ""),
                    ("core_checked", "assert_eq!(super::value(), 1);"),
                ],
            ),
        );
        precheck_commit(&self.repo, tag)
    }

    fn fixture_index_dir(&self) -> std::path::PathBuf {
        self.repo.join(".git/gal/test-evidence/v1")
    }
}

const REUSE_CASES: [&str; 4] = [
    "rcore::tests::core_ok",
    "rcore::tests::core_checked",
    "rapp::tests::app_ok",
    "rsolo::tests::solo_ok",
];

fn reuse_assert_every_unit_cited(record: &serde_json::Value) {
    let units = reuse_units(record);
    for name in REUSE_CASES {
        let citation = &units[name]["citation"];
        assert!(citation.is_object(), "{name} is not cited: {}", units[name]);
        for field in [
            "original_tested_commit",
            "original_run_record",
            "original_build_id",
            "original_binary_hash",
            "applicable_commit",
            "decision_basis",
        ] {
            assert!(
                citation[field].is_string(),
                "{name} lacks {field}: {citation}"
            );
        }
        assert_eq!(units[name]["status"], "passed", "{name}");
    }
}

#[test]
fn evidence_reuse_second_run_of_the_same_input_cites_every_unit_and_launches_none() {
    let fixture = reuse_fixture();
    let head = fixture.commit_sources("head", "1");
    let first = reuse_run(&fixture, &head);
    let launched = fixture.lines();
    assert_eq!(launched, REUSE_CASES.len(), "{first}");
    assert!(reuse_units(&first)
        .values()
        .all(|unit| unit["citation"].is_null()));
    let second = reuse_run(&fixture, &head);
    assert_eq!(fixture.lines(), launched, "the second run launched a case");
    assert_ne!(first["run_id"], second["run_id"]);
    reuse_assert_every_unit_cited(&second);
    let units = reuse_units(&second);
    let original = reuse_units(&first);
    for name in REUSE_CASES {
        let citation = &units[name]["citation"];
        assert_eq!(citation["original_tested_commit"], head.as_str(), "{name}");
        assert_eq!(citation["applicable_commit"], head.as_str(), "{name}");
        assert_eq!(citation["original_build_id"], first["build_id"], "{name}");
        assert_eq!(
            citation["original_binary_hash"], original[name]["evidence"]["binary_hash"],
            "{name}"
        );
        let record = citation["original_run_record"].as_str().unwrap();
        assert!(record.ends_with("run.json"), "{record}");
        assert!(Path::new(record).is_file(), "{record}");
    }
}

#[test]
fn evidence_reuse_fixed_unit_reruns_only_the_units_whose_identity_changed() {
    let fixture = reuse_fixture();
    let broken = fixture.commit_sources("broken", "2");
    let (code, first) = reuse_run_in(&fixture.repo, &fixture, &fixture.base, &broken);
    assert_eq!(code, Some(1), "{first}");
    let before = fixture.lines();
    assert_eq!(before, REUSE_CASES.len());
    let fixed = fixture.commit_core("broken", "1");
    let (code, second) = reuse_run_in(&fixture.repo, &fixture, &fixture.base, &fixed);
    assert_eq!(code, Some(0), "{second}");
    let one = reuse_units(&first);
    let two = reuse_units(&second);
    let changed: Vec<&str> = REUSE_CASES
        .into_iter()
        .filter(|name| one[*name]["evidence"]["identity"] != two[*name]["evidence"]["identity"])
        .collect();
    assert_eq!(
        changed,
        [
            "rcore::tests::core_ok",
            "rcore::tests::core_checked",
            "rapp::tests::app_ok"
        ]
    );
    assert_eq!(fixture.lines() - before, changed.len());
    assert!(two["rsolo::tests::solo_ok"]["citation"].is_object());
    for name in &changed {
        assert!(two[*name]["citation"].is_null(), "{name} must run again");
    }
    assert_eq!(two["rcore::tests::core_ok"]["miss_reason"], "input-changed");
    assert_eq!(
        two["rcore::tests::core_checked"]["miss_reason"],
        "no-record"
    );
    assert!(two.values().all(|unit| unit["status"] == "passed"));
}

#[test]
fn evidence_reuse_two_selections_on_one_commit_have_the_same_build_id() {
    let fixture = reuse_fixture();
    let middle = fixture.commit_sources("middle", "1");
    let head = fixture.commit_core("tip", "1");
    let (_, wide) = reuse_run_in(&fixture.repo, &fixture, &fixture.base, &head);
    let (_, narrow) = reuse_run_in(&fixture.repo, &fixture, &middle, &head);
    let wide_commands = selection_commands(&wide);
    let narrow_commands = selection_commands(&narrow);
    assert_ne!(wide_commands, narrow_commands);
    assert!(wide["build_id"].is_string(), "{wide}");
    assert_eq!(wide["build_id"], narrow["build_id"]);
    assert_eq!(wide["build_key"], narrow["build_key"]);
}

#[test]
fn evidence_reuse_rewritten_original_output_reports_output_mismatch_and_reruns() {
    let fixture = reuse_fixture();
    let head = fixture.commit_sources("head", "1");
    let first = reuse_run(&fixture, &head);
    let before = fixture.lines();
    let units = reuse_units(&first);
    let target = &units["rapp::tests::app_ok"];
    let record = fixture
        .repo
        .join(".dev/pipeline/test-runs")
        .join(first["run_id"].as_str().unwrap());
    let stdout = record.join(target["stdout"].as_str().unwrap());
    assert!(stdout.is_file(), "{}", stdout.display());
    fs::write(&stdout, "rewritten after the run\n").unwrap();
    let second = reuse_run(&fixture, &head);
    let cited = reuse_units(&second);
    assert_eq!(
        cited["rapp::tests::app_ok"]["miss_reason"],
        "output-mismatch"
    );
    assert!(cited["rapp::tests::app_ok"]["citation"].is_null());
    assert_eq!(fixture.lines() - before, 1);
    for name in [
        "rcore::tests::core_ok",
        "rcore::tests::core_checked",
        "rsolo::tests::solo_ok",
    ] {
        assert!(cited[name]["citation"].is_object(), "{name}");
    }
}

#[test]
fn evidence_reuse_rewritten_index_entry_reports_record_corrupt_and_reruns() {
    let fixture = reuse_fixture();
    let head = fixture.commit_sources("head", "1");
    let first = reuse_run(&fixture, &head);
    let before = fixture.lines();
    assert_eq!(before, REUSE_CASES.len(), "{first}");
    let units = reuse_units(&first);
    let evidence = &units["rapp::tests::app_ok"]["evidence"];
    let entry = fixture
        .fixture_index_dir()
        .join(evidence["unit_key_digest"].as_str().unwrap())
        .join(format!("{}.json", evidence["identity"].as_str().unwrap()));
    assert!(entry.is_file(), "{}", entry.display());
    fs::write(&entry, "rewritten after the run\n").unwrap();
    let second = reuse_run(&fixture, &head);
    let cited = reuse_units(&second);
    assert_eq!(
        cited["rapp::tests::app_ok"]["miss_reason"],
        "record-corrupt"
    );
    assert!(cited["rapp::tests::app_ok"]["citation"].is_null());
    assert_eq!(fixture.lines() - before, 1);
    for name in [
        "rcore::tests::core_ok",
        "rcore::tests::core_checked",
        "rsolo::tests::solo_ok",
    ] {
        assert!(cited[name]["citation"].is_object(), "{name}");
    }
}

fn reuse_index_entries(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for folder in fs::read_dir(dir).into_iter().flatten().flatten() {
        for file in fs::read_dir(folder.path()).unwrap().flatten() {
            files.push(file.path());
        }
    }
    files
}

#[test]
fn evidence_index_passed_units_get_entries_and_a_failed_unit_gets_none() {
    let fixture = reuse_fixture();
    let broken = fixture.commit_sources("broken", "2");
    let (code, record) = reuse_run_in(&fixture.repo, &fixture, &fixture.base, &broken);
    assert_eq!(code, Some(1), "{record}");
    let units = reuse_units(&record);
    assert_eq!(units["rcore::tests::core_checked"]["status"], "failed");
    let entries = reuse_index_entries(&fixture.fixture_index_dir());
    assert_eq!(entries.len(), 3, "{entries:?}");
    for name in [
        "rcore::tests::core_ok",
        "rapp::tests::app_ok",
        "rsolo::tests::solo_ok",
    ] {
        let evidence = &units[name]["evidence"];
        let path = fixture
            .fixture_index_dir()
            .join(evidence["unit_key_digest"].as_str().unwrap())
            .join(format!("{}.json", evidence["identity"].as_str().unwrap()));
        assert!(path.is_file(), "{name}: {}", path.display());
    }
    let failed = &units["rcore::tests::core_checked"]["evidence"];
    let failed_dir = fixture
        .fixture_index_dir()
        .join(failed["unit_key_digest"].as_str().unwrap());
    assert!(!failed_dir.exists(), "{}", failed_dir.display());
}

/// Adds a linked worktree of the fixture repo at a short path beside it.
fn reuse_second_worktree(fixture: &ReuseFixture, head: &str) -> std::path::PathBuf {
    let second = fixture.temp_path.join("w2");
    precheck_git(
        &fixture.repo,
        &[
            "worktree",
            "add",
            "--detach",
            second.to_str().unwrap(),
            head,
        ],
    );
    second
}

#[test]
fn evidence_index_second_worktree_cites_the_first_worktree_results() {
    let fixture = reuse_fixture();
    let head = fixture.commit_sources("head", "1");
    let first = reuse_run(&fixture, &head);
    let launched = fixture.lines();
    assert!(launched > 0);
    let second_root = reuse_second_worktree(&fixture, &head);
    let (_, second) = reuse_run_in(&second_root, &fixture, &fixture.base, &head);
    assert_eq!(
        fixture.lines(),
        launched,
        "the second worktree launched a case"
    );
    let units = reuse_units(&second);
    for name in REUSE_CASES {
        if units[name]["evidence"]["input_coverage"] == "established" {
            let citation = &units[name]["citation"];
            assert!(citation.is_object(), "{name}: {}", units[name]);
            let original =
                std::fs::canonicalize(citation["original_run_record"].as_str().unwrap()).unwrap();
            let expected = std::fs::canonicalize(
                fixture
                    .repo
                    .join(".dev/pipeline/test-runs")
                    .join(first["run_id"].as_str().unwrap())
                    .join("run.json"),
            )
            .unwrap();
            assert_eq!(original, expected, "{name}");
        }
    }
    assert!(units
        .values()
        .any(|unit| unit["evidence"]["input_coverage"] == "established"));
}

#[test]
fn evidence_index_second_worktree_cites_after_the_first_run_record_dir_is_deleted() {
    let fixture = reuse_fixture();
    let head = fixture.commit_sources("head", "1");
    let first = reuse_run(&fixture, &head);
    let launched = fixture.lines();
    let run_dir = fixture
        .repo
        .join(".dev/pipeline/test-runs")
        .join(first["run_id"].as_str().unwrap());
    assert!(run_dir.join("run.json").is_file());
    fs::remove_dir_all(&run_dir).unwrap();
    let second_root = reuse_second_worktree(&fixture, &head);
    let (_, second) = reuse_run_in(&second_root, &fixture, &fixture.base, &head);
    assert_eq!(fixture.lines(), launched);
    reuse_assert_every_unit_cited(&second);
}

const EQUERY_PROMPT: &str = ".dev/plans/alpha.prompt.md";
const EQUERY_TASK: &str = "alpha";

/// The fixture after a commit that changes every package, with a prompt whose task spans the
/// whole commit. The prompt stays outside the commit, as the pipeline keeps it.
fn equery_fixture() -> (ReuseFixture, String) {
    let fixture = reuse_fixture();
    let head = fixture.commit_sources("head", "1");
    equery_write_prompt(&fixture, &head, "body change");
    (fixture, head)
}

const EQUERY_ACCEPTANCE: &str = "`cargo test -p rcore --lib tests::core_ok -- --exact` and `cargo test -p rcore --lib tests::core_checked -- --exact` and `cargo test -p rapp --lib tests::app_ok -- --exact` and `cargo test -p rsolo --lib tests::solo_ok -- --exact`";

fn equery_write_prompt(fixture: &ReuseFixture, head: &str, title: &str) {
    fs::create_dir_all(fixture.repo.join(".dev/plans")).unwrap();
    fs::write(
        fixture.repo.join(EQUERY_PROMPT),
        format!(
            "## Tasks\n- [ ] alpha - {title}\n  - **Acceptance**: {EQUERY_ACCEPTANCE}\n\n## Status\n\nTask Base Commit: {}\nTask Final Commit: {head}\n",
            fixture.base
        ),
    )
    .unwrap();
}

fn equery_run(fixture: &ReuseFixture, extra: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(&fixture.repo)
        .env("EV_COUNTER_FILE", &fixture.counter)
        .args([
            "test-run",
            "--prompt",
            EQUERY_PROMPT,
            "--mode",
            "task",
            "--task",
            EQUERY_TASK,
        ])
        .args(extra)
        .output()
        .unwrap()
}

fn equery_record(output: &std::process::Output) -> serde_json::Value {
    let path = test_run_record_path(output);
    serde_json::from_str(&fs::read_to_string(path).unwrap())
        .unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

/// Runs the task and reads its record. The pointer file that the pipeline TEST phase writes is
/// written here too, because the pre-build query and the evidence-only query start from it.
fn equery_run_with_pointer(
    fixture: &ReuseFixture,
    head: &str,
    extra: &[&str],
) -> (Option<i32>, serde_json::Value) {
    let output = equery_run(fixture, extra);
    let record = equery_record(&output);
    let pointer = fixture.repo.join(".dev/pipeline/alpha").join(EQUERY_TASK);
    fs::create_dir_all(&pointer).unwrap();
    fs::write(
        pointer.join("test-run.current.json"),
        serde_json::json!({
            "run": test_run_record_path(&output),
            "head": head,
            "build_id": record["build_id"],
        })
        .to_string(),
    )
    .unwrap();
    (output.status.code(), record)
}

fn equery_stage_names(record: &serde_json::Value) -> Vec<String> {
    record["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The digest and the modification time of the build record of the slot that a run used.
fn equery_build_record_state(
    fixture: &ReuseFixture,
    record: &serde_json::Value,
) -> (String, std::time::SystemTime) {
    let path = evidence_slot_dir(&fixture.repo, record).join("gal-build-record.json");
    (
        hash(&path),
        fs::metadata(&path).unwrap().modified().unwrap(),
    )
}

#[test]
fn evidence_query_task_mode_run_record_holds_the_contract_digest() {
    let (fixture, head) = equery_fixture();
    let (code, record) = equery_run_with_pointer(&fixture, &head, &[]);
    assert_eq!(code, Some(0), "{record}");
    let digest = record["contract_digest"].as_str().unwrap();
    assert!(digest.starts_with("v1:"), "{digest}");
    assert_eq!(record["build_skipped"], false);
    assert!(record["build_id"].is_string(), "{record}");
    assert!(fixture.lines() > 0, "{record}");
}

#[test]
fn evidence_query_same_task_selection_rerun_skips_the_build_and_launches_nothing() {
    let (fixture, head) = equery_fixture();
    let (code, first) = equery_run_with_pointer(&fixture, &head, &[]);
    assert_eq!(code, Some(0), "{first}");
    let launched = fixture.lines();
    assert!(launched > 0);
    let build_before = equery_build_record_state(&fixture, &first);
    let (code, second) = equery_run_with_pointer(&fixture, &head, &[]);
    assert_eq!(code, Some(0), "{second}");
    assert_eq!(second["build_skipped"], true, "{second}");
    assert!(second["build_id"].is_null());
    assert!(second["build_key"].is_null());
    assert_eq!(second["build_reused"], false);
    assert_eq!(second["contract_digest"], first["contract_digest"]);
    let names = equery_stage_names(&second);
    assert!(!names.iter().any(|name| name == "build"), "{names:?}");
    assert!(second["issues"].as_array().unwrap().is_empty());
    assert_eq!(fixture.lines(), launched, "the rerun launched a case");
    assert_eq!(equery_build_record_state(&fixture, &first), build_before);
    let units = reuse_units(&second);
    for name in REUSE_CASES {
        let citation = &units[name]["citation"];
        assert!(citation.is_object(), "{name}: {}", units[name]);
        assert_eq!(citation["original_build_id"], first["build_id"], "{name}");
        assert!(units[name]["build_id"].is_null(), "{name}");
        assert_eq!(units[name]["status"], "passed", "{name}");
    }
}

#[test]
fn evidence_query_modified_contract_takes_the_query_after_build_path() {
    let (fixture, head) = equery_fixture();
    let (_, first) = equery_run_with_pointer(&fixture, &head, &[]);
    let launched = fixture.lines();
    equery_write_prompt(&fixture, &head, "body change reworded");
    let (code, second) = equery_run_with_pointer(&fixture, &head, &[]);
    assert_eq!(code, Some(0), "{second}");
    assert_eq!(second["build_skipped"], false, "{second}");
    assert_ne!(second["contract_digest"], first["contract_digest"]);
    let names = equery_stage_names(&second);
    assert!(names.iter().any(|name| name == "build"), "{names:?}");
    assert!(second["build_id"].is_string(), "{second}");
    // The query after the build still cites the unchanged units.
    assert_eq!(fixture.lines(), launched, "{second}");
    reuse_assert_every_unit_cited(&second);
}

#[test]
fn evidence_query_evidence_only_passes_with_exit_0_and_neither_builds_nor_launches() {
    let (fixture, head) = equery_fixture();
    let (_, first) = equery_run_with_pointer(&fixture, &head, &[]);
    let launched = fixture.lines();
    let build_before = equery_build_record_state(&fixture, &first);
    let output = equery_run(&fixture, &["--evidence-only"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let record = equery_record(&output);
    assert!(record["issues"].as_array().unwrap().is_empty(), "{record}");
    assert_eq!(equery_stage_names(&record), ["entry"]);
    assert!(record["build_id"].is_null());
    assert_eq!(fixture.lines(), launched);
    assert_eq!(equery_build_record_state(&fixture, &first), build_before);
    reuse_assert_every_unit_cited(&record);
}

#[test]
fn evidence_query_evidence_only_without_a_run_record_exits_1_with_one_scope_gap() {
    let (fixture, _head) = equery_fixture();
    let output = equery_run(&fixture, &["--evidence-only"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let record = equery_record(&output);
    let issues = record["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{record}");
    assert_eq!(issues[0]["kind"], "scope-gap");
    assert!(issues[0]["detail"]
        .as_str()
        .unwrap()
        .starts_with("no-run-record"));
    assert_eq!(fixture.lines(), 0);
    for slot in ["cargo-target-head", "cargo-target-base"] {
        assert!(!fixture.repo.join(".dev/pipeline/alpha").join(slot).exists());
    }
}

#[test]
fn evidence_query_evidence_only_after_a_contract_change_exits_1_with_the_reason() {
    let (fixture, head) = equery_fixture();
    let (_, first) = equery_run_with_pointer(&fixture, &head, &[]);
    let launched = fixture.lines();
    let build_before = equery_build_record_state(&fixture, &first);
    equery_write_prompt(&fixture, &head, "body change reworded");
    let output = equery_run(&fixture, &["--evidence-only"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let record = equery_record(&output);
    let issues = record["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{record}");
    assert_eq!(issues[0]["kind"], "scope-gap");
    assert_eq!(issues[0]["detail"], "contract-changed");
    assert_eq!(fixture.lines(), launched);
    assert_eq!(equery_build_record_state(&fixture, &first), build_before);
}

#[test]
fn evidence_query_evidence_only_with_another_mode_exits_64() {
    let repo = TempDir::new().unwrap();
    for args in [
        &[
            "--mode",
            "affected",
            "--base",
            "HEAD",
            "--head",
            "HEAD",
            "--evidence-only",
        ][..],
        &[
            "--mode",
            "failures",
            "--previous",
            "run.json",
            "--base",
            "HEAD",
            "--head",
            "HEAD",
            "--evidence-only",
        ][..],
    ] {
        let output = run_test_run(repo.path(), args);
        assert_eq!(output.status.code(), Some(64), "{args:?}: {output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("TEST_RUN:"));
    }
    assert!(!repo.path().join(".dev/pipeline").exists());
}

/// The toolchain homes of this process. A command that replaces the user home still needs them to
/// read the compiler identity.
fn consumer_toolchain_env() -> [(&'static str, std::path::PathBuf); 2] {
    [("RUSTUP_HOME", ".rustup"), ("CARGO_HOME", ".cargo")].map(|(name, folder)| {
        let path = std::env::var_os(name)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().unwrap().join(folder));
        (name, path)
    })
}

/// The counter fixture with one pipeline task over the commit that changes every package.
struct ConsumerCase {
    fixture: ReuseFixture,
    home: TempDir,
    task: String,
    head: String,
}

impl ConsumerCase {
    fn consumer_prompt(&self) -> std::path::PathBuf {
        self.fixture.repo.join(EQUERY_PROMPT)
    }

    fn consumer_task_dir(&self) -> std::path::PathBuf {
        self.fixture
            .repo
            .join(".dev/pipeline/alpha")
            .join(&self.task)
    }

    fn consumer_gal(&self, args: &[&str]) -> std::process::Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
            .current_dir(&self.fixture.repo)
            .args(args)
            .envs(consumer_toolchain_env())
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("EV_COUNTER_FILE", &self.fixture.counter)
            .output()
            .unwrap()
    }

    fn consumer_host_phase(&self, phase: &str) -> std::process::Output {
        self.consumer_gal(&[
            "pipeline",
            EQUERY_PROMPT,
            "--task",
            &self.task,
            "--phase",
            phase,
            "--dispatch",
            "host-subagent",
        ])
    }

    fn consumer_query_run(&self, extra: &[&str]) -> std::process::Output {
        let mut args = vec![
            "test-run",
            "--prompt",
            EQUERY_PROMPT,
            "--mode",
            "task",
            "--task",
            self.task.as_str(),
        ];
        args.extend_from_slice(extra);
        self.consumer_gal(&args)
    }

    /// One engine task run with the pointer that the pipeline TEST phase writes for it. Returns
    /// the path of the run record.
    fn consumer_engine_record(&self) -> std::path::PathBuf {
        let output = self.consumer_query_run(&[]);
        assert!(output.status.success(), "{output:?}");
        let record = test_run_record_path(&output);
        fs::create_dir_all(self.consumer_task_dir()).unwrap();
        fs::write(
            self.consumer_task_dir().join("test-run.current.json"),
            serde_json::json!({"run": record, "head": self.head}).to_string(),
        )
        .unwrap();
        record
    }

    fn consumer_edit_prompt(&self, from: &str, to: &str) {
        let text = fs::read_to_string(self.consumer_prompt()).unwrap();
        assert!(text.contains(from), "{from}: {text}");
        fs::write(self.consumer_prompt(), text.replacen(from, to, 1)).unwrap();
    }

    /// Writes a passing TEST verdict into the prompt, as an agent report does.
    fn consumer_report_pass(&self) {
        let report = format!("## Test Results\n\n### [{}]\n\nVerdict: PASS\n", self.task);
        self.consumer_edit_prompt("## Test Results\n", &report);
    }

    /// Checks the task bullet with the commit note of the task.
    fn consumer_check_task(&self) {
        let open = format!("- [ ] {} — consumer fixture.", self.task);
        let checked = format!("- [x] {} — consumer fixture. *({})*", self.task, self.head);
        self.consumer_edit_prompt(&open, &checked);
    }

    /// Runs converge for the task and returns its `phase-test` row.
    fn consumer_phase_test_row(&self) -> String {
        let receipt = self.home.path().join("converge.receipt.md");
        let output = self.consumer_gal(&[
            "pipeline-converge-check",
            EQUERY_PROMPT,
            "--task",
            &self.task,
            "--receipt",
            receipt.to_str().unwrap(),
        ]);
        let text =
            fs::read_to_string(&receipt).unwrap_or_else(|error| panic!("{error}: {output:?}"));
        text.lines()
            .find(|line| line.starts_with("| phase-test |"))
            .unwrap_or_else(|| panic!("no phase-test row: {text}"))
            .to_owned()
    }
}

fn consumer_case() -> ConsumerCase {
    let fixture = reuse_fixture();
    let head = fixture.commit_sources("head", "1");
    let task = format!("T-{:02}", 1);
    let root = fixture.repo.clone();
    for role in ["tester", "auditor", "implementer"] {
        evidence_write(
            &root,
            &format!("plugins/gal-core/agents/golem-{role}.agent.md"),
            &format!("---\nname: golem-{role}\n---\n"),
        );
    }
    evidence_write(&root, ".git/info/exclude", "plugins/\n");
    let base = &fixture.base;
    evidence_write(
        &root,
        EQUERY_PROMPT,
        &format!(
            "# Plan\n\n## Tasks\n- [ ] {task} — consumer fixture.\n  - **Files**: `crates/rcore/src/lib.rs`\n  - **Acceptance**: {EQUERY_ACCEPTANCE}\n\n## Test Results\n\n## Review Results\n\n## Status\nTask Base Commit: {base}\nTask Final Commit: {head}\n"
        ),
    );
    let binding = "f".repeat(64);
    evidence_write(
        &root,
        ".dev/pipeline/alpha/preflight.receipt.md",
        &format!(
            "run_id: consumer-run\nhost: claude\ndispatch_mode: host-subagent\nexecution_binding_sha256: {binding}\n"
        ),
    );
    evidence_write(
        &root,
        &format!(".dev/pipeline/alpha/{task}/fixture-implement.log"),
        &format!("GAL-DISPATCH-LOG v1\nattempt_id: fixture-implement\ntimestamp_start: epoch+1s\ntimestamp_end: epoch+2s\nexecutor: host-subagent\nphase: implement\ntask_id: {task}\nterminal_state: completed\ntier: standard\n"),
    );
    ConsumerCase {
        fixture,
        home: TempDir::new().unwrap(),
        task,
        head,
    }
}

#[test]
fn evidence_consumer_converge_and_evidence_only_after_the_test_entry_launch_nothing() {
    let case = consumer_case();
    let entry = case.consumer_host_phase("test");
    assert!(entry.status.success(), "{entry:?}");
    let launched = case.fixture.lines();
    assert_eq!(launched, REUSE_CASES.len(), "{entry:?}");
    case.consumer_phase_test_row();
    assert_eq!(case.fixture.lines(), launched, "converge launched a case");
    let output = case.consumer_query_run(&["--evidence-only"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(case.fixture.lines(), launched);
}

#[test]
fn evidence_consumer_converge_refuses_a_reported_pass_without_an_engine_record() {
    let case = consumer_case();
    case.consumer_report_pass();
    case.consumer_check_task();
    let row = case.consumer_phase_test_row();
    assert!(row.contains("| fail |"), "{row}");
    assert!(
        row.contains("NotRun") && row.contains("no-run-record"),
        "{row}"
    );
}

#[test]
fn evidence_consumer_record_without_a_contract_digest_reports_record_outdated() {
    let case = consumer_case();
    let path = case.consumer_engine_record();
    let mut record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(record
        .as_object_mut()
        .unwrap()
        .remove("contract_digest")
        .is_some());
    fs::write(&path, record.to_string()).unwrap();
    case.consumer_report_pass();
    case.consumer_check_task();
    let row = case.consumer_phase_test_row();
    assert!(row.contains("| fail |"), "{row}");
    assert!(row.contains("record-outdated"), "{row}");
}

#[test]
fn evidence_consumer_audit_entry_without_drift_refuses_until_the_query_passes() {
    let case = consumer_case();
    let task = &case.task;
    evidence_write(
        &case.fixture.repo,
        &format!(".dev/pipeline/alpha/{task}/fixture-test.log"),
        &format!("GAL-DISPATCH-LOG v1\nattempt_id: fixture-test\ntimestamp_start: epoch+3s\ntimestamp_end: epoch+4s\nexecutor: host-subagent\nphase: test\ntask_id: {task}\nterminal_state: completed\ntier: standard\n"),
    );
    case.consumer_report_pass();
    let attempts = case.consumer_task_dir().join("host-attempts");
    let refused = case.consumer_host_phase("audit");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{stderr}");
    assert!(
        stderr.contains("AUDIT refused") && stderr.contains("no-run-record"),
        "{stderr}"
    );
    assert!(!attempts.exists(), "a refused AUDIT opened a worker");
    case.consumer_engine_record();
    let accepted = case.consumer_host_phase("audit");
    assert!(accepted.status.success(), "{accepted:?}");
    assert!(attempts.exists());
}

#[test]
fn evidence_consumer_later_dependency_change_keeps_the_earlier_task_passing() {
    let case = consumer_case();
    case.consumer_engine_record();
    case.consumer_report_pass();
    case.consumer_check_task();
    let later = case.fixture.commit_core("later", "2");
    case.consumer_edit_prompt(
        &format!("Task Final Commit: {}", case.head),
        &format!("Task Final Commit: {later}"),
    );
    let row = case.consumer_phase_test_row();
    assert!(row.contains("| pass |"), "{row}");
    // The query on the later tree misses, so converge decided on the earlier task commit.
    let output = case.consumer_query_run(&["--evidence-only", "--head", &later]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let record = equery_record(&output);
    let detail = record["issues"][0]["detail"].as_str().unwrap();
    assert!(detail.starts_with("unit-miss"), "{detail}");
}

/// A routed executor that reports a passing TEST or AUDIT with passing safety evidence. When the
/// pointer variable is set, it also removes the engine run pointer that the TEST entry wrote.
fn consumer_reporting_executor(directory: &Path) {
    let source = directory.join("consumer_tester.rs");
    let text = r####"
use std::io::Read;
fn @MAIN@() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let receipt = input
        .lines()
        .find_map(|line| line.split_once("receipt file: "))
        .map(|(_, path)| path.trim().trim_end_matches('.'))
        .unwrap();
    let task = std::env::var("CONSUMER_TASK").unwrap();
    let evidence = format!(
        "{{\"schema_version\":1,\"task_id\":\"{task}\",\"repair_round\":0,\"attempt_id\":\"fixture-attempt\",\"implement_fix_attempt_id\":null,\"prompt_sha256\":\"{}\",\"head_sha\":\"{}\",\"producer\":\"TESTER\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"pass\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"fixture-gate\",\"premise_id\":\"fixture-premise\",\"premise_text\":\"fixture premise\",\"outcome\":\"pass\",\"findings\":[]}}]}}",
        "a".repeat(64),
        "b".repeat(40)
    );
    let mut body = format!(
        "### [{task}] 2026-11-27\n\nVerdict: PASS\nEvidence: reported\nPipeline Evidence: {evidence}\n"
    );
    if receipt.contains("-audit.receipt.md") {
        body = body.replace("Verdict: PASS", "<!-- AUDIT_REVIEW: CLEAR -->");
        body = body.replace("TESTER", "AUDITOR");
        // An AUDIT receipt lists a PASS row for every file the task changed.
        let prompt_text = input
            .lines()
            .find_map(|line| line.strip_prefix("Source prompt: "))
            .and_then(|prompt| std::fs::read_to_string(prompt.trim()).ok())
            .unwrap_or_default();
        let commit = |label: &str| {
            prompt_text
                .lines()
                .rev()
                .find_map(|line| line.trim_end().strip_prefix(label))
                .map(|value| value.trim().to_owned())
                .filter(|value| value.len() >= 7 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        if let (Some(base), Some(last)) = (commit("Task Base Commit:"), commit("Task Final Commit:")) {
            let listing = std::process::Command::new("git")
                .args(["diff", "--name-only", "-z", "--no-renames", &base, &last])
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default();
            body.push_str("\n| File | Verdict | Note |\n| --- | --- | --- |\n");
            for file in listing.split('\0').filter(|name| !name.is_empty()) {
                body.push_str(&format!("| {file} | PASS | fixture |\n"));
            }
        }
    }
    std::fs::create_dir_all(std::path::Path::new(receipt).parent().unwrap()).unwrap();
    std::fs::write(receipt, body).unwrap();
    if let Ok(pointer) = std::env::var("CONSUMER_POINTER") {
        let _ = std::fs::remove_file(pointer);
    }
    println!("{{\"conversation_id\":\"176f1141-b606-47aa-a47b-76f2a6147623\",\"status\":\"SUCCESS\"}}");
}
"####;
    fs::write(&source, text.replace("@MAIN@", "main")).unwrap();
    let name = format!("agy{}", std::env::consts::EXE_SUFFIX);
    let output = std::process::Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(directory.join(name))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Resumes the guarded TEST phase of the case with the routed reporting executor.
fn consumer_guarded_test_run(case: &ConsumerCase, forget_record: bool) -> std::process::Output {
    use pipeline::coordinator::{
        ContinuationProfile, CoordinatorState, ExecutionBinding, NextAction,
    };
    let root = case.fixture.repo.clone();
    let task = case.task.as_str();
    case.consumer_edit_prompt(
        "  - **Files**",
        "  - **Verification Impact**: {\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}\n  - **Files**",
    );
    case.consumer_edit_prompt("## Status\n", "## Status\nWorkflow: IMPLEMENT\n");
    let probe = format!("TP-{:02}", 1);
    case.consumer_edit_prompt(
        "## Test Results\n",
        &format!("## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | unit | cargo test | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | integration | consumer | {task} |\n\n## Test Results\n"),
    );
    evidence_write(
        &root,
        "plugins/gal-core/conventions/task-quality.md",
        "# Task Quality\n",
    );
    evidence_write(
        &root,
        ".dev/state.md",
        "# State\n\n| alpha | .dev/plans/alpha.prompt.md |\n",
    );
    evidence_write(
        case.home.path(),
        ".gal/config/config.json",
        r#"{"executorRouting":{"executors":{"agy":"fixture-model"},"pipeline":{"TESTER":{"executor":"agy"},"AUDITOR":{"executor":"agy"}}}}"#,
    );
    // Without the host pin of the fixture, the guarded driver routes the TESTER.
    fs::remove_file(root.join(".dev/pipeline/alpha/preflight.receipt.md")).unwrap();
    let tools = TempDir::new().unwrap();
    consumer_reporting_executor(tools.path());
    let mut paths = vec![tools.path().to_path_buf()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));

    let executable = fs::canonicalize(env!("CARGO_BIN_EXE_gal")).unwrap();
    let plain = |path: &Path| {
        let text = path.to_string_lossy();
        text.strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .replace('\\', "/")
    };
    let prompt_hash = hash(&case.consumer_prompt());
    let mut state = CoordinatorState::new_legacy("alpha", &prompt_hash, task, "test");
    state.profile = ContinuationProfile::CodexStopV1;
    state
        .guarded_entry(ExecutionBinding {
            version: ExecutionBinding::VERSION,
            binding_scope: "coordinator:alpha".to_owned(),
            worktree_root: plain(&fs::canonicalize(&root).unwrap()),
            executable_path: plain(&executable),
            executable_sha256: hash(&executable),
        })
        .unwrap();
    state.revision = 1;
    state.next_action = NextAction::ResumeTask {
        task_id: task.to_owned(),
        phase: "test".into(),
    };
    let coordinator = root.join(".dev/pipeline/alpha/coordinator.json");
    fs::write(&coordinator, serde_json::to_vec(&state).unwrap()).unwrap();

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_gal"));
    if forget_record {
        let pointer = case.consumer_task_dir().join("test-run.current.json");
        command.env("CONSUMER_POINTER", pointer);
    }
    command
        .current_dir(&root)
        .args(["pipeline", "--require-codex-stop-v1"])
        .arg(case.consumer_prompt())
        .args(["--resume", "--task", task, "--phase", "test"])
        .envs(consumer_toolchain_env())
        .env("HOME", case.home.path())
        .env("USERPROFILE", case.home.path())
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("GEMINI_API_KEY", "fixture-key")
        .env("EV_COUNTER_FILE", &case.fixture.counter)
        .env("CONSUMER_TASK", task)
        .output()
        .unwrap()
}

#[test]
fn evidence_consumer_guarded_test_with_an_engine_record_passes_test_and_audit() {
    let case = consumer_case();
    let output = consumer_guarded_test_run(&case, false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("NotRun"), "{stderr}");
    let coordinator = case
        .fixture
        .repo
        .join(".dev/pipeline/alpha/coordinator.json");
    let recorded = fs::read_to_string(coordinator).unwrap();
    assert!(
        recorded.contains("audit-verdict:pass"),
        "{recorded}\n{stderr}"
    );
    let prompt = fs::read_to_string(case.consumer_prompt()).unwrap();
    assert!(prompt.contains("Verdict: PASS"), "{prompt}");
}

#[test]
fn evidence_consumer_guarded_test_without_an_engine_record_is_recorded_as_not_run() {
    let case = consumer_case();
    let output = consumer_guarded_test_run(&case, true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(case.fixture.lines(), REUSE_CASES.len(), "{stderr}");
    let pointer = case.consumer_task_dir().join("test-run.current.json");
    assert!(!pointer.exists(), "{stderr}");
    assert!(
        stderr.contains("NotRun") && stderr.contains("no-run-record"),
        "{stderr}"
    );
    let coordinator = case
        .fixture
        .repo
        .join(".dev/pipeline/alpha/coordinator.json");
    let recorded = fs::read_to_string(coordinator).unwrap();
    assert!(!recorded.contains("test-verdict:pass"), "{recorded}");
    assert!(recorded.contains("verdict:not-run"), "{recorded}");
    let prompt = fs::read_to_string(case.consumer_prompt()).unwrap();
    assert!(prompt.contains("Verdict: NotRun"), "{prompt}");
    assert!(!prompt.contains("Verdict: PASS"), "{prompt}");
    case.consumer_check_task();
    let row = case.consumer_phase_test_row();
    assert!(row.contains("| fail |"), "{row}");
    assert!(row.contains("no-run-record"), "{row}");
}

#[test]
fn evidence_consumer_root_package_test_entry_keeps_the_pass_and_the_query_passes() {
    let mut case = consumer_case();
    let root = case.fixture.repo.clone();
    evidence_write(
        &root,
        "Cargo.toml",
        "[package]\nname = \"rroot\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    );
    evidence_write(
        &root,
        "src/lib.rs",
        &format!(
            "#[cfg(test)]\nmod tests {{\n{}}}\n",
            reuse_case("root_ok", "")
        ),
    );
    let lock = std::process::Command::new("cargo")
        .current_dir(&root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    // The prompt stays untracked, so only the package files enter the commit.
    precheck_git(&root, &["add", "Cargo.toml", "Cargo.lock", "src"]);
    precheck_git(
        &root,
        &[
            "-c",
            "user.name=alpha",
            "-c",
            "user.email=alpha@example.invalid",
            "commit",
            "-q",
            "-m",
            "root package",
        ],
    );
    let head = precheck_git(&root, &["rev-parse", "HEAD"]);
    case.consumer_edit_prompt(
        &format!("Task Final Commit: {}", case.head),
        &format!("Task Final Commit: {head}"),
    );
    case.consumer_edit_prompt(
        EQUERY_ACCEPTANCE,
        "`cargo test -p rroot --lib tests::root_ok -- --exact`",
    );
    case.consumer_edit_prompt("`crates/rcore/src/lib.rs`", "`src/lib.rs`");
    case.head = head;

    let output = consumer_guarded_test_run(&case, false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let launched = fs::read_to_string(&case.fixture.counter).unwrap();
    assert!(
        launched.lines().any(|line| line == "root_ok"),
        "{launched}\n{stderr}"
    );
    let prompt = fs::read_to_string(case.consumer_prompt()).unwrap();
    assert!(prompt.contains("Verdict: PASS"), "{prompt}\n{stderr}");
    assert!(!prompt.contains("Verdict: NotRun"), "{prompt}\n{stderr}");

    let pointer: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(case.consumer_task_dir().join("test-run.current.json")).unwrap(),
    )
    .unwrap();
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(pointer["run"].as_str().unwrap()).unwrap())
            .unwrap();
    let names_the_root = record["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|unit| unit["evidence"]["inputs"].as_array())
        .flatten()
        .any(|input| input["kind"] == "package-tree" && input["path"] == "");
    assert!(names_the_root, "{record}");

    let query = case.consumer_query_run(&["--evidence-only"]);
    assert_eq!(query.status.code(), Some(0), "{query:?}");
}

/// Commits only the named paths, so the untracked prompt of a consumer case stays out of the
/// commit. An empty list makes a commit with the same tree. Returns the new commit.
fn audit_drift_commit(root: &Path, paths: &[&str]) -> String {
    for path in paths {
        precheck_git(root, &["add", "-f", path]);
    }
    precheck_git(
        root,
        &[
            "-c",
            "user.name=alpha",
            "-c",
            "user.email=alpha@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "drift",
        ],
    );
    precheck_git(root, &["rev-parse", "HEAD"])
}

fn audit_drift_plan_commit(root: &Path) -> String {
    evidence_write(root, ".dev/plans/note.md", "progress only\n");
    audit_drift_commit(root, &[".dev/plans/note.md"])
}

/// Gives the consumer case an engine TEST record and the reported pass that AUDIT follows.
fn audit_drift_tested(case: &ConsumerCase) {
    case.consumer_engine_record();
    let task = &case.task;
    evidence_write(
        &case.fixture.repo,
        &format!(".dev/pipeline/alpha/{task}/fixture-test.log"),
        &format!("GAL-DISPATCH-LOG v1\nattempt_id: fixture-test\ntimestamp_start: epoch+3s\ntimestamp_end: epoch+4s\nexecutor: host-subagent\nphase: test\ntask_id: {task}\nterminal_state: completed\ntier: standard\n"),
    );
    case.consumer_report_pass();
}

fn audit_drift_no_probe_directory(case: &ConsumerCase) {
    for entry in fs::read_dir(case.fixture.repo.join(".dev/pipeline/alpha")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains("drift-probe"), "left behind: {name}");
    }
}

/// Checks an AUDIT refusal over drift and returns its stderr. The prompt keeps its Task Final
/// Commit and no worker opens.
fn audit_drift_refused(
    case: &ConsumerCase,
    before: &str,
    head: &str,
    output: &std::process::Output,
) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "Task Final Commit drift: recorded '{}', HEAD is '{head}'",
            case.head
        )),
        "{stderr}"
    );
    assert!(
        stderr.trim_end().ends_with("run --phase test first"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(case.consumer_prompt()).unwrap(),
        before,
        "{stderr}"
    );
    assert!(!case.consumer_task_dir().join("host-attempts").exists());
    audit_drift_no_probe_directory(case);
    stderr
}

/// The part of a refusal that names the missed unit of one case.
fn audit_drift_unit_entry<'a>(stderr: &'a str, case_name: &str) -> &'a str {
    stderr
        .split("unit ")
        .find(|entry| entry.contains(" reason ") && entry.contains(case_name))
        .unwrap_or_else(|| panic!("no missed unit {case_name}: {stderr}"))
}

fn audit_drift_assert_accepted(case: &ConsumerCase, head: &str, output: &std::process::Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        !stderr.contains("bounded selection pointer binding mismatch"),
        "{stderr}"
    );
    let prompt = fs::read_to_string(case.consumer_prompt()).unwrap();
    assert!(
        prompt.contains(&format!("Task Final Commit: {head}")),
        "{prompt}"
    );
    assert!(prompt.contains("### Deviations"), "{prompt}");
    assert_eq!(
        prompt.matches("Accepted Task Final Commit drift").count(),
        1,
        "{prompt}"
    );
    assert!(
        prompt.contains(&format!("{} to {head}", case.head)),
        "{prompt}"
    );
    audit_drift_no_probe_directory(case);
}

#[test]
fn audit_drift_plan_only_commit_updates_the_final_commit_and_records_a_deviation() {
    let case = consumer_case();
    audit_drift_tested(&case);
    let head = audit_drift_plan_commit(&case.fixture.repo);
    let output = case.consumer_host_phase("audit");
    audit_drift_assert_accepted(&case, &head, &output);
    assert!(case.consumer_task_dir().join("host-attempts").exists());
    assert_eq!(case.fixture.lines(), REUSE_CASES.len());
}

#[test]
fn audit_drift_source_change_outside_task_files_lists_each_missed_unit() {
    let case = consumer_case();
    audit_drift_tested(&case);
    let root = &case.fixture.repo;
    evidence_package(
        root,
        "rapp",
        Some("rcore"),
        &reuse_lib("later", "rcore::value() + 2", "", &[("app_ok", "")]),
    );
    evidence_package(
        root,
        "rsolo",
        None,
        &reuse_lib("later", "8", "", &[("solo_ok", "")]),
    );
    let head = audit_drift_commit(root, &["crates/rapp/src/lib.rs", "crates/rsolo/src/lib.rs"]);
    let before = fs::read_to_string(case.consumer_prompt()).unwrap();
    let output = case.consumer_host_phase("audit");
    let stderr = audit_drift_refused(&case, &before, &head, &output);
    assert!(stderr.contains("unit-miss"), "{stderr}");
    for name in ["app_ok", "solo_ok"] {
        let entry = audit_drift_unit_entry(&stderr, name);
        assert!(entry.contains("reason input-changed"), "{stderr}");
    }
    assert!(
        !stderr.contains("core_ok") && !stderr.contains("core_checked"),
        "{stderr}"
    );
}

/// The consumer case whose one unit lives in a package that anchors at the repo root.
fn audit_drift_anchored_case() -> ConsumerCase {
    let mut case = consumer_case();
    let root = case.fixture.repo.clone();
    let source = format!(
        "pub {} {} {{\n    std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\")\n}}\n\n#[cfg(test)]\nmod tests {{\n{}}}\n",
        "fn",
        "repo_root() -> std::path::PathBuf",
        reuse_case("anchor_ok", "")
    );
    evidence_package(&root, "ranchor", None, &source);
    let lock = std::process::Command::new("cargo")
        .current_dir(&root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    let head = audit_drift_commit(&root, &["Cargo.lock", "crates/ranchor"]);
    case.consumer_edit_prompt(
        &format!("Task Final Commit: {}", case.head),
        &format!("Task Final Commit: {head}"),
    );
    case.consumer_edit_prompt(
        EQUERY_ACCEPTANCE,
        "`cargo test -p ranchor --lib tests::anchor_ok -- --exact`",
    );
    case.head = head;
    case
}

#[test]
fn audit_drift_root_anchored_unit_fails_a_plan_only_commit_as_coverage_unestablished() {
    let case = audit_drift_anchored_case();
    audit_drift_tested(&case);
    let head = audit_drift_plan_commit(&case.fixture.repo);
    let before = fs::read_to_string(case.consumer_prompt()).unwrap();
    let output = case.consumer_host_phase("audit");
    let stderr = audit_drift_refused(&case, &before, &head, &output);
    let entry = audit_drift_unit_entry(&stderr, "anchor_ok");
    assert!(entry.contains("reason coverage-unestablished"), "{stderr}");
}

#[test]
fn audit_drift_unestablished_unit_misses_even_when_the_tree_is_identical() {
    let case = audit_drift_anchored_case();
    audit_drift_tested(&case);
    let head = audit_drift_commit(&case.fixture.repo, &[]);
    case.consumer_edit_prompt(
        &format!("Task Final Commit: {}", case.head),
        &format!("Task Final Commit: {head}"),
    );
    let query = case.consumer_query_run(&["--evidence-only"]);
    assert_eq!(query.status.code(), Some(0), "{query:?}");
    case.consumer_edit_prompt(
        &format!("Task Final Commit: {head}"),
        &format!("Task Final Commit: {}", case.head),
    );
    let before = fs::read_to_string(case.consumer_prompt()).unwrap();
    let output = case.consumer_host_phase("audit");
    let stderr = audit_drift_refused(&case, &before, &head, &output);
    let entry = audit_drift_unit_entry(&stderr, "anchor_ok");
    assert!(entry.contains("reason coverage-unestablished"), "{stderr}");
}

#[test]
fn audit_drift_changed_gal_variable_lists_environment_changed() {
    let case = consumer_case();
    audit_drift_tested(&case);
    let head = audit_drift_plan_commit(&case.fixture.repo);
    let before = fs::read_to_string(case.consumer_prompt()).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
        .current_dir(&case.fixture.repo)
        .args(["pipeline", EQUERY_PROMPT, "--task", &case.task])
        .args(["--phase", "audit", "--dispatch", "host-subagent"])
        .envs(consumer_toolchain_env())
        .env("HOME", case.home.path())
        .env("USERPROFILE", case.home.path())
        .env("EV_COUNTER_FILE", &case.fixture.counter)
        .env("GAL_AUDIT_DRIFT_PROBE", "changed")
        .output()
        .unwrap();
    let stderr = audit_drift_refused(&case, &before, &head, &output);
    for name in REUSE_CASES {
        let case_name = name.rsplit("::").next().unwrap();
        let entry = audit_drift_unit_entry(&stderr, case_name);
        assert!(entry.contains("reason environment-changed"), "{stderr}");
    }
}

#[test]
fn audit_drift_docs_task_with_a_verification_record_is_refused_without_the_query() {
    let case = consumer_case();
    audit_drift_tested(&case);
    evidence_write(
        &case.consumer_task_dir(),
        "documentation-accepted.json",
        "{}",
    );
    let head = audit_drift_plan_commit(&case.fixture.repo);
    let before = fs::read_to_string(case.consumer_prompt()).unwrap();
    let output = case.consumer_host_phase("audit");
    let stderr = audit_drift_refused(&case, &before, &head, &output);
    assert!(
        stderr.contains(&format!("HEAD is '{head}'; run --phase test first")),
        "{stderr}"
    );
    assert!(!stderr.contains("evidence query"), "{stderr}");
}

/// A versioned consumer case after one bounded TEST round through the host entry and close.
fn audit_drift_versioned_case() -> ConsumerCase {
    let case = consumer_case();
    case.consumer_edit_prompt(
        "  - **Files**",
        "  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n  - **Files**",
    );
    let opened = case.consumer_host_phase("test");
    assert!(opened.status.success(), "{opened:?}");
    let directory = case.consumer_task_dir();
    let state = fs::read_dir(directory.join("host-attempts"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            dispatch::host_attempt_state::HostAttemptState::load(
                &path,
                path.file_stem().unwrap().to_str().unwrap(),
            )
            .unwrap()
        })
        .unwrap();
    let pointer: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(directory.join("bounded-selection.current.json")).unwrap(),
    )
    .unwrap();
    let manifest: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(directory.join(pointer["manifest"].as_str().unwrap())).unwrap(),
    )
    .unwrap();
    let units = manifest["units"].as_array().unwrap();
    let selected: Vec<_> = units.iter().map(|unit| unit["id"].clone()).collect();
    let results: Vec<_> = units.iter().map(|unit| unit["result"].clone()).collect();
    let evidence = serde_json::json!({"version":1,"mode":"final-only","selected":selected,"completed":selected,"failed":[],"results":results});
    let task = &case.task;
    fs::write(
        state.receipt_path.as_ref().unwrap(),
        format!("### [{task}] 2026-11-27\nVerdict: PASS\nEvidence: exact cases completed\nAcceptance Evidence: {evidence}\nBounded Selection: {pointer}\n"),
    )
    .unwrap();
    let sessions = case
        .home
        .path()
        .join(".claude/projects/demo/session/subagents");
    fs::create_dir_all(&sessions).unwrap();
    let user = serde_json::json!({"type":"user","cwd":case.fixture.repo,"timestamp":state.started_at,"message":{"content":state.attempt_id}});
    let assistant = serde_json::json!({"type":"assistant","message":{"model":state.model,"content":[{"type":"tool_use","name":"Read"}]}});
    fs::write(
        sessions.join("agent-tester.jsonl"),
        format!("{user}\n{assistant}\n"),
    )
    .unwrap();
    fs::write(
        sessions.join("agent-tester.meta.json"),
        r#"{"agentType":"general-purpose"}"#,
    )
    .unwrap();
    let closed = case.consumer_gal(&[
        "pipeline",
        EQUERY_PROMPT,
        "--task",
        task,
        "--phase",
        "test",
        "--close",
        &state.attempt_id,
        "--session",
        "claude:tester",
    ]);
    assert!(closed.status.success(), "{closed:?}");
    case
}

/// The number of host attempt files of the task, to see whether an AUDIT opened a worker.
fn audit_drift_attempt_files(case: &ConsumerCase) -> usize {
    fs::read_dir(case.consumer_task_dir().join("host-attempts"))
        .unwrap()
        .count()
}

#[test]
fn audit_drift_versioned_task_passes_the_bounded_binding_check() {
    let case = audit_drift_versioned_case();
    let head = audit_drift_plan_commit(&case.fixture.repo);
    let opened = audit_drift_attempt_files(&case);
    let output = case.consumer_host_phase("audit");
    audit_drift_assert_accepted(&case, &head, &output);
    assert!(audit_drift_attempt_files(&case) > opened);
}

#[test]
fn audit_drift_versioned_task_with_another_run_keeps_the_binding_mismatch() {
    let case = audit_drift_versioned_case();
    audit_drift_plan_commit(&case.fixture.repo);
    let pin = case
        .fixture
        .repo
        .join(".dev/pipeline/alpha/preflight.receipt.md");
    let text = fs::read_to_string(&pin).unwrap();
    fs::write(&pin, text.replace("consumer-run", "consumer-run-two")).unwrap();
    let opened = audit_drift_attempt_files(&case);
    let output = case.consumer_host_phase("audit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("bounded selection pointer binding mismatch: rerun TEST on the current binding before AUDIT"),
        "{stderr}"
    );
    assert_eq!(audit_drift_attempt_files(&case), opened);
}

#[test]
fn audit_drift_versioned_final_commit_without_evidence_keeps_the_binding_mismatch() {
    let case = audit_drift_versioned_case();
    let later = case.fixture.commit_core("later", "2");
    case.consumer_edit_prompt(
        &format!("Task Final Commit: {}", case.head),
        &format!("Task Final Commit: {later}"),
    );
    let opened = audit_drift_attempt_files(&case);
    let output = case.consumer_host_phase("audit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("bounded selection pointer binding mismatch: rerun TEST on the current binding before AUDIT"),
        "{stderr}"
    );
    assert_eq!(audit_drift_attempt_files(&case), opened);
}

/// A repository whose one documentation task is committed and eligible for documentation
/// verification, with no verification record yet.
struct DocumentationRefusalCase {
    repo: TempDir,
    home: TempDir,
    task: String,
}

const DOCUMENTATION_REFUSAL_PROMPT: &str = ".dev/plans/documentation.prompt.md";

fn documentation_refusal_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn documentation_refusal_case() -> DocumentationRefusalCase {
    let repo = TempDir::new_in(dirs::home_dir().unwrap()).unwrap();
    let root = repo.path();
    precheck_git(root, &["init", "-q"]);
    for (key, value) in [
        ("user.name", "alpha"),
        ("user.email", "alpha@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        precheck_git(root, &["config", key, value]);
    }
    precheck_git(root, &["checkout", "-q", "-B", "main"]);
    let policy = serde_json::json!({"paths":["docs/"],"command":[["node","--version"]]});
    evidence_write(root, ".gitignore", ".dev/pipeline/\n");
    evidence_write(root, ".dev/project.md", "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n");
    evidence_write(
        root,
        ".dev/state.md",
        &format!("| documentation | {DOCUMENTATION_REFUSAL_PROMPT} |\n"),
    );
    evidence_write(
        root,
        "plugins/gal-core/conventions/task-quality.md",
        "# Task Quality\n\nCanonical questions for checking whether a task is sufficiently specified\n",
    );
    evidence_write(root, "docs/guide.rst", "Original guide\n");
    let task = format!("{}-{:02}", 'T', 1);
    let probe = task.replacen('T', "TP", 1);
    let text = format!(
        "# Documentation fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide describes the feature.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: `docs/guide.rst`\n  - **Change**: Update the guide.\n  - **Acceptance**: `node --version`\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | `node --version` | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
    );
    evidence_write(root, DOCUMENTATION_REFUSAL_PROMPT, &text);
    evidence_write(root, ".dev/plans/documentation.md", &text);
    let base = precheck_commit(root, "fixture base");
    precheck_git(root, &["checkout", "-q", "-b", "documentation"]);
    evidence_write(root, "docs/guide.rst", "Updated guide\n");
    let head = precheck_commit(root, "update guide");
    let committed = text
        .replace(
            "Task Base Commit: pending",
            &format!("Task Base Commit: {base}"),
        )
        .replace(
            "Task Final Commit: pending",
            &format!("Task Final Commit: {head}"),
        );
    evidence_write(root, DOCUMENTATION_REFUSAL_PROMPT, &committed);
    let content = serde_json::json!({"documentation_binding":{"candidate_head":base,"integration_head":base,"common_base":base,"policy_sha256":documentation_refusal_hash(&serde_json::to_vec(&policy).unwrap()),"prompt_snapshot":text,"source_snapshot":text}});
    pipeline::report::EvidenceStore::open(&root.join(".git"))
        .unwrap()
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "run".into(),
            operation_id: "fixture".into(),
            run_id: "documentation-run".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "pipeline".into(),
            source_kind: "run".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 0,
            content_hash: documentation_refusal_hash(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    DocumentationRefusalCase {
        repo,
        home: TempDir::new().unwrap(),
        task,
    }
}

impl DocumentationRefusalCase {
    fn documentation_refusal_scope(&self) -> std::path::PathBuf {
        self.repo.path().join(".dev/pipeline/documentation")
    }

    fn documentation_refusal_pin(&self, host: &str, mode: &str) {
        evidence_write(
            &self.documentation_refusal_scope(),
            "preflight.receipt.md",
            &format!(
                "run_id: documentation-run\nhost: {host}\ndispatch_mode: {mode}\nexecution_binding_sha256: {}\n",
                "f".repeat(64)
            ),
        );
    }

    fn documentation_refusal_gal(&self, args: &[&str]) -> std::process::Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_gal"))
            .current_dir(self.repo.path())
            .args(args)
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .output()
            .unwrap()
    }

    fn documentation_refusal_host_entry(&self) -> std::process::Output {
        self.documentation_refusal_pin("claude", "host-subagent");
        self.documentation_refusal_gal(&[
            "pipeline",
            DOCUMENTATION_REFUSAL_PROMPT,
            "--task",
            &self.task,
            "--phase",
            "audit",
            "--dispatch",
            "host-subagent",
        ])
    }

    fn documentation_refusal_routed_entry(&self) -> std::process::Output {
        self.documentation_refusal_pin("none", "routed");
        self.documentation_refusal_gal(&[
            "pipeline",
            DOCUMENTATION_REFUSAL_PROMPT,
            "--task",
            &self.task,
            "--phase",
            "audit",
        ])
    }

    /// Resumes AUDIT through a guarded coordinator that holds the given retry count.
    fn documentation_refusal_guarded_entry(&self, retries: u64) -> std::process::Output {
        use pipeline::coordinator::{ContinuationProfile, CoordinatorState, ExecutionBinding};
        self.documentation_refusal_pin("none", "routed");
        let plain = |path: &Path| {
            let text = path.to_string_lossy();
            text.strip_prefix(r"\\?\")
                .unwrap_or(&text)
                .replace('\\', "/")
        };
        let executable = fs::canonicalize(env!("CARGO_BIN_EXE_gal")).unwrap();
        let prompt = fs::read(self.repo.path().join(DOCUMENTATION_REFUSAL_PROMPT)).unwrap();
        let mut state = CoordinatorState::new_legacy(
            "documentation",
            documentation_refusal_hash(&prompt),
            self.task.as_str(),
            "audit",
        );
        state.profile = ContinuationProfile::CodexStopV1;
        state
            .guarded_entry(ExecutionBinding {
                version: ExecutionBinding::VERSION,
                binding_scope: "coordinator:documentation".into(),
                worktree_root: plain(&fs::canonicalize(self.repo.path()).unwrap()),
                executable_path: plain(&executable),
                executable_sha256: documentation_refusal_hash(&fs::read(&executable).unwrap()),
            })
            .unwrap();
        state.retry.max_attempts = 3;
        state.retry.attempt = retries.try_into().unwrap();
        fs::write(
            self.documentation_refusal_scope().join("coordinator.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
        self.documentation_refusal_gal(&[
            "pipeline",
            "--require-codex-stop-v1",
            DOCUMENTATION_REFUSAL_PROMPT,
            "--resume",
            "--task",
            &self.task,
            "--phase",
            "audit",
        ])
    }

    /// Every file and directory of the repository outside the Git object store.
    fn documentation_refusal_paths(&self) -> Vec<String> {
        let mut pending = vec![self.repo.path().to_path_buf()];
        let mut paths = Vec::new();
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.ends_with(".git/objects") {
                    continue;
                }
                if path.is_dir() {
                    pending.push(path.clone());
                }
                paths.push(path.to_string_lossy().replace('\\', "/"));
            }
        }
        paths
    }

    /// Runs the three AUDIT entries and checks that each prints the one refusal line for the
    /// reason, exits with 1 and leaves no OPEN, worker or placement record.
    fn documentation_refusal_check_entries(&self, reason: &str) {
        let expected = format!("gal pipeline: documentation evidence invalid: {reason}");
        let prompt = self.repo.path().join(DOCUMENTATION_REFUSAL_PROMPT);
        let before = fs::read(&prompt).unwrap();
        for entry in ["host", "routed", "guarded"] {
            let output = match entry {
                "host" => self.documentation_refusal_host_entry(),
                "routed" => self.documentation_refusal_routed_entry(),
                _ => self.documentation_refusal_guarded_entry(0),
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{entry}: {stdout}{stderr}");
            let lines: Vec<_> = stderr
                .lines()
                .filter(|line| line.contains(reason))
                .collect();
            assert_eq!(lines, [expected.as_str()], "{entry}: {stderr}");
            assert!(!stdout.contains("OPEN"), "{entry}: {stdout}");
            assert!(!stderr.contains("OPEN"), "{entry}: {stderr}");
            let records: Vec<_> = self
                .documentation_refusal_paths()
                .into_iter()
                .filter(|path| {
                    path.contains("host-attempts")
                        || path.contains("placement")
                        || path.ends_with(".log")
                })
                .collect();
            assert!(records.is_empty(), "{entry}: {records:?}");
            assert_eq!(fs::read(&prompt).unwrap(), before, "{entry}");
        }
        let state: pipeline::coordinator::CoordinatorState = serde_json::from_slice(
            &fs::read(self.documentation_refusal_scope().join("coordinator.json")).unwrap(),
        )
        .unwrap();
        assert!(state.active_attempt.is_none());
    }
}

#[test]
fn audit_diagnostics_invalid_evidence_prints_one_line_at_the_host_routed_and_guarded_entries() {
    let case = documentation_refusal_case();
    evidence_write(
        &case.documentation_refusal_scope().join(&case.task),
        "documentation-accepted.json",
        "{\"run_id\":\"foreign\",\"event_id\":\"foreign\"}",
    );
    case.documentation_refusal_check_entries("foreign documentation run");
}

#[test]
fn audit_diagnostics_missing_verification_record_prints_one_line_at_all_three_entries() {
    let case = documentation_refusal_case();
    case.documentation_refusal_check_entries("documentation verification must pass before AUDIT");
}

#[test]
fn audit_diagnostics_verified_evidence_prints_no_refusal_line_at_any_audit_check() {
    let case = documentation_refusal_case();
    case.documentation_refusal_pin("none", "routed");
    let verify = [
        "pipeline",
        DOCUMENTATION_REFUSAL_PROMPT,
        "--phase",
        "test",
        "--task",
        case.task.as_str(),
    ];
    let requested = case.documentation_refusal_gal(&verify);
    assert!(requested.status.success(), "{requested:?}");
    let scope = case.documentation_refusal_scope();
    let action: serde_json::Value =
        serde_json::from_slice(&fs::read(scope.join("documentation-action.json")).unwrap())
            .unwrap();
    let checkpoint = &action["checkpoint"];
    let node = std::process::Command::new("node")
        .arg("--version")
        .output()
        .unwrap();
    assert!(node.status.success());
    let version = String::from_utf8(node.stdout).unwrap();
    let receipt = serde_json::json!({"receipt_id":"documentation-receipt","checkpoint_id":checkpoint["checkpoint_id"],"revision":checkpoint["revision"],"prompt_sha256":checkpoint["prompt_sha256"],"execution_binding_sha256":checkpoint["execution_binding_sha256"],"commit":checkpoint["commit"],"accepted":true,
        "documentation":{"selection":action["selection"],"checks":[{"check_id":action["selection"]["checks"][0],"command":["node","--version"],"exit_code":0,"output":version,"output_sha256":documentation_refusal_hash(version.as_bytes())}]}});
    fs::write(
        scope.join("orchestrator-receipt.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    let accepted = case.documentation_refusal_gal(&verify);
    assert!(accepted.status.success(), "{accepted:?}");
    // The host entry checks the evidence on the line that the routed entry also takes. The
    // guarded entry holds an exhausted retry count, so neither run starts a provider.
    let host = case.documentation_refusal_host_entry();
    let guarded = case.documentation_refusal_guarded_entry(3);
    for output in [&host, &guarded] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("documentation evidence invalid"),
            "{stderr}"
        );
    }
    let stderr = String::from_utf8_lossy(&guarded.stderr);
    assert!(stderr.contains("retry limit exhausted"), "{stderr}");
}

/// A package whose one case checks a limit function with a name that no other package defines.
fn retry_carry_package(root: &Path, package: &str, limit: &str, value: u32, expected: u32) {
    let name = format!("retry_{limit}_limit");
    let item = format!("pub {} {name}() -> u32 {{ {value} }}", "fn");
    let case = format!("{limit}_checked");
    let check = format!("assert_eq!(super::{name}(), {expected});");
    let body = reuse_case(&case, &check);
    let lib = format!(
        "{item}
#[cfg(test)]
mod tests {{
{body}}}
"
    );
    evidence_package(root, package, None, &lib);
}

/// Commits the named sources and makes that commit the Task Final Commit of the consumer prompt.
fn retry_carry_commit(case: &mut ConsumerCase, packages: &[&str]) -> String {
    let paths: Vec<String> = packages
        .iter()
        .map(|package| format!("crates/{package}/src/lib.rs"))
        .collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let head = audit_drift_commit(&case.fixture.repo, &paths);
    case.consumer_edit_prompt(
        &format!("Task Final Commit: {}", case.head),
        &format!("Task Final Commit: {head}"),
    );
    case.head = head.clone();
    head
}

/// A consumer case whose first TEST failed on the declared rcore case. The case of package rsolo
/// is selected by the task diff alone.
fn retry_carry_failed_case() -> ConsumerCase {
    let mut case = consumer_case();
    case.consumer_edit_prompt(
        EQUERY_ACCEPTANCE,
        "`cargo test -p rcore --lib tests::core_checked -- --exact`",
    );
    let root = case.fixture.repo.clone();
    retry_carry_package(&root, "rcore", "core", 2, 1);
    retry_carry_package(&root, "rsolo", "solo", 7, 7);
    retry_carry_commit(&mut case, &["rcore", "rsolo"]);
    let first = case.consumer_host_phase("test");
    assert!(!first.status.success(), "{first:?}");
    case
}

/// Repairs the rcore limit alone, so package rsolo keeps its tree.
fn retry_carry_fix(case: &mut ConsumerCase) -> String {
    retry_carry_package(&case.fixture.repo, "rcore", "core", 1, 1);
    retry_carry_commit(case, &["rcore"])
}

fn retry_carry_pointed_record(case: &ConsumerCase) -> serde_json::Value {
    let pointer: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(case.consumer_task_dir().join("test-run.current.json")).unwrap(),
    )
    .unwrap();
    serde_json::from_str(&fs::read_to_string(pointer["run"].as_str().unwrap()).unwrap()).unwrap()
}

#[test]
fn evidence_retry_carry_record_after_a_fix_serves_the_task_query() {
    let mut case = retry_carry_failed_case();
    let head = retry_carry_fix(&mut case);
    let retry = case.consumer_host_phase("test");
    assert!(retry.status.success(), "{retry:?}");
    let record = retry_carry_pointed_record(&case);
    assert_eq!(record["mode"], "failures", "{record}");
    assert!(record["contract_digest"].is_string(), "{record}");
    assert!(record["task_contract_digest"].is_string(), "{record}");
    let carried: Vec<&serde_json::Value> = record["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|unit| unit["carried_from"].is_string())
        .collect();
    assert!(!carried.is_empty(), "{record}");
    assert!(
        carried
            .iter()
            .all(|unit| unit["unit_id"].as_str().unwrap().starts_with("carried-")),
        "{record}"
    );
    let query = case.consumer_query_run(&["--evidence-only", "--head", &head]);
    assert_eq!(query.status.code(), Some(0), "{query:?}\n{record}");
}

#[test]
fn evidence_retry_carry_after_a_task_change_reports_the_gap_and_fails_the_query() {
    let mut case = retry_carry_failed_case();
    case.consumer_edit_prompt("consumer fixture.", "consumer fixture reworded.");
    let head = retry_carry_fix(&mut case);
    case.consumer_host_phase("test");
    let record = retry_carry_pointed_record(&case);
    assert_eq!(record["mode"], "failures", "{record}");
    assert!(
        record["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["kind"] == "retry-carry-unavailable"),
        "{record}"
    );
    let query = case.consumer_query_run(&["--evidence-only", "--head", &head]);
    assert_eq!(query.status.code(), Some(1), "{query:?}");
}

/// A passing record of the Task Final Commit, followed by a commit that changes a tested input.
fn evidence_only_final_commit_fixture() -> (ReuseFixture, String, String) {
    let (fixture, head) = equery_fixture();
    let (code, record) = equery_run_with_pointer(&fixture, &head, &[]);
    assert_eq!(code, Some(0), "{record}");
    let later = fixture.commit_sources("later", "1");
    (fixture, head, later)
}

#[test]
fn evidence_only_final_commit_decides_a_query_without_a_head() {
    let (fixture, head, _) = evidence_only_final_commit_fixture();
    let output = equery_run(&fixture, &["--evidence-only"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let record = equery_record(&output);
    assert_eq!(record["head"], head.as_str(), "{record}");
    assert!(record["issues"].as_array().unwrap().is_empty(), "{record}");
}

#[test]
fn evidence_only_final_commit_missing_exits_1_and_names_it() {
    let (fixture, head, _) = evidence_only_final_commit_fixture();
    let prompt = fixture.repo.join(EQUERY_PROMPT);
    let text = fs::read_to_string(&prompt).unwrap();
    let line = format!("Task Final Commit: {head}");
    assert!(text.contains(&line), "{text}");
    fs::write(&prompt, text.replace(&line, "")).unwrap();
    let output = equery_run(&fixture, &["--evidence-only"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let record = equery_record(&output);
    let issues = record["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{record}");
    assert_eq!(issues[0]["kind"], "scope-gap");
    let detail = issues[0]["detail"].as_str().unwrap();
    assert!(detail.contains("Task Final Commit"), "{detail}");
    assert!(record["head"].is_null(), "{record}");
}

#[test]
fn evidence_only_final_commit_yields_to_a_named_head() {
    let (fixture, head, later) = evidence_only_final_commit_fixture();
    let output = equery_run(&fixture, &["--evidence-only", "--head", &later]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(equery_record(&output)["head"], later.as_str());
    let output = equery_run(&fixture, &["--evidence-only", "--head", &head]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(equery_record(&output)["head"], head.as_str());
}

// The adopt chain holds the steps that each need the one before: prepare, TEST, AUDIT, seal and
// the converge check of the sealed recovery.
#[test]
fn interrupted_implementation_adoption() {
    check_implementation_recovery("interrupted_implementation_adoption", false, &["adopt"]);
}

// Each `adopt:` scenario checks one branch apart from the others, so each test stays well under
// the limit of one test unit. A branch whose step must leave the state usable also runs the later
// steps that prove it.
#[test]
fn interrupted_implementation_adopt_candidate_receipt_verifies() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_candidate_receipt_verifies",
        false,
        &["adopt:candidate-receipt"],
    );
}

#[test]
fn interrupted_implementation_adopt_prepare_again_succeeds() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_prepare_again_succeeds",
        false,
        &["adopt:prepare-again"],
    );
}

#[test]
fn interrupted_implementation_adopt_converge_before_seal_is_refused() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_converge_before_seal_is_refused",
        false,
        &["adopt:converge-before-seal"],
    );
}

#[test]
fn interrupted_implementation_adopt_handback_before_seal_has_no_witness() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_handback_before_seal_has_no_witness",
        false,
        &["adopt:handback-before-seal"],
    );
}

#[test]
fn interrupted_implementation_adopt_test_reuse_and_seal_before_audit() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_test_reuse_and_seal_before_audit",
        false,
        &["adopt:test-reuse"],
    );
}

#[test]
fn interrupted_implementation_adopt_audit_reuse() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_audit_reuse",
        false,
        &["adopt:audit-reuse"],
    );
}

#[test]
fn interrupted_implementation_adopt_seal_again_keeps_the_receipt() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_seal_again_keeps_the_receipt",
        false,
        &["adopt:seal-again"],
    );
}

#[test]
fn interrupted_implementation_adopt_dirty_tree_refuses_test() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_dirty_tree_refuses_test",
        false,
        &["adopt:dirty-tree"],
    );
}

#[test]
fn interrupted_implementation_adopt_head_drift_refuses_test() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_head_drift_refuses_test",
        false,
        &["adopt:head-drift"],
    );
}

#[test]
fn interrupted_implementation_adopt_handback_after_seal() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_handback_after_seal",
        false,
        &["adopt:handback-after-seal"],
    );
}

#[test]
fn interrupted_implementation_adopt_contract_change_drops_the_recovery() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_contract_change_drops_the_recovery",
        false,
        &["adopt:contract-change"],
    );
}

// These two scenarios hold rejection checks of the adopt fixture. They run apart from the adopt
// chain, so each test stays well under the limit of one test unit.
#[test]
fn interrupted_implementation_adopt_preconditions() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_preconditions",
        false,
        &["adopt-preconditions"],
    );
}

#[test]
fn interrupted_implementation_adopt_rejections() {
    check_implementation_recovery(
        "interrupted_implementation_adopt_rejections",
        false,
        &["adopt-rejections"],
    );
}

// The rejection scenarios run in groups, so each test stays well under the 300 s limit
// of one test unit, also when the machine is busy.
#[test]
fn interrupted_implementation_rejects_missing_revise_and_wrong_candidate() {
    check_implementation_recovery(
        "interrupted_implementation_rejects_missing_revise_and_wrong_candidate",
        false,
        &["missing", "revise", "wrong-candidate"],
    );
}

#[test]
fn interrupted_implementation_rejects_wrong_base_final_and_contract() {
    check_implementation_recovery(
        "interrupted_implementation_rejects_wrong_base_final_and_contract",
        false,
        &["wrong-base", "wrong-final", "wrong-contract"],
    );
}

#[test]
fn interrupted_implementation_rejects_wrong_delta_placement_and_selection() {
    check_implementation_recovery(
        "interrupted_implementation_rejects_wrong_delta_placement_and_selection",
        false,
        &["wrong-delta", "placement-failed", "wrong-selection"],
    );
}

#[test]
fn interrupted_implementation_rejects_wrong_acceptance_and_criterion() {
    check_implementation_recovery(
        "interrupted_implementation_rejects_wrong_acceptance_and_criterion",
        false,
        &["wrong-acceptance", "wrong-criterion"],
    );
}

#[test]
fn completed_implementation_supersedes_candidate() {
    check_implementation_recovery("completed_implementation_supersedes_candidate", true, &[]);
}

fn check_implementation_recovery(case: &str, supersession: bool, scenarios: &[&str]) {
    use pipeline::coordinator::ExecutionBinding;
    use pipeline::report::{
        freeze_inputs, CriterionDeclaration, CriterionMapping, CriterionPayload, CriterionSource,
        CriterionTestPlan, EvidenceRecord, EvidenceStore,
    };
    use pipeline::usage::digest_bytes;
    use serde_json::{json, Value};
    use std::collections::BTreeSet;
    use std::io::Write;
    use std::process::{Command, Output};

    fn publish(
        store: &EvidenceStore,
        run: &str,
        event: &str,
        kind: &str,
        task: Option<&str>,
        attempt: Option<&str>,
        content: Value,
    ) {
        store
            .publish(&EvidenceRecord {
                schema_version: 1,
                event_id: event.into(),
                operation_id: attempt.unwrap_or(event).into(),
                run_id: run.into(),
                plan_generation: Some("adoption".into()),
                task_id: task.map(str::to_owned),
                attempt_id: attempt.map(str::to_owned),
                parent_attempt_id: None,
                phase: if attempt.is_some() {
                    "implement"
                } else {
                    "pipeline"
                }
                .into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 1,
                content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
    }

    fn expect(output: Output, success: bool) -> String {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), success, "{stdout}\n{stderr}");
        format!("{stdout}\n{stderr}")
    }

    fn place_generation(root: &Path, built: &Path, sha: &str) -> std::path::PathBuf {
        let generation = root.join("target/gal-pipeline/bin").join(sha);
        fs::create_dir_all(&generation).unwrap();
        let executable = generation.join(format!("gal{}", std::env::consts::EXE_SUFFIX));
        fs::copy(built, &executable).unwrap();
        executable
    }

    if std::env::var_os("RECOVERY_FIXTURE_CHILD").is_some() {
        write_adoption_phase_receipt();
        return;
    }
    let fixture_child = std::env::current_exe().unwrap();
    let built = Path::new(env!("CARGO_BIN_EXE_gal")).canonicalize().unwrap();
    let executable_sha = hash(&built);
    let fixtures = TempDir::new().unwrap();
    let historical_build = fixtures
        .path()
        .join(format!("historical{}", std::env::consts::EXE_SUFFIX));
    fs::copy(&built, &historical_build).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&historical_build)
        .unwrap()
        .write_all(b"historical fixture generation")
        .unwrap();
    let old_executable_sha = hash(&historical_build);

    let run_scenario = |scenario: &str| {
        let branch = scenario.strip_prefix("adopt:");
        let adopted = scenario == "adopt" || branch.is_some();
        let versioned = branch.is_some()
            || matches!(
                scenario,
                "adopt"
                    | "adopt-preconditions"
                    | "adopt-rejections"
                    | "placement-failed"
                    | "wrong-selection"
                    | "wrong-acceptance"
                    | "wrong-criterion"
                    | "supersession"
            );
        let repo = TempDir::new().unwrap();
        let root = repo.path().canonicalize().unwrap();
        let executable = place_generation(&root, &built, &executable_sha);
        let old_executable = place_generation(&root, &historical_build, &old_executable_sha);
        let home = TempDir::new().unwrap();
        let alias = home.path().join("bin");
        fs::create_dir(&alias).unwrap();
        write_recovery_executor(&alias);
        let path = std::env::join_paths(
            std::iter::once(alias).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let config = home.path().join(".gal/config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("config.json"), br#"{"executorRouting":{"executors":{"codex":"fixture-model"},"pipeline":{"TESTER":{"executor":"codex"},"AUDITOR":{"executor":"codex"}}}}"#).unwrap();
        let hooks = home.path().join("empty-hooks");
        fs::create_dir(&hooks).unwrap();
        let git = |args: &[&str]| {
            let hooks_config = format!(
                "core.hooksPath={}",
                pipeline_execution::binding_path_text(&hooks)
            );
            let output = Command::new("git")
                .current_dir(&root)
                .args(["-c", &hooks_config])
                .args(args)
                .output()
                .unwrap();
            expect(output, true)
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "config",
            "--local",
            "core.hooksPath",
            &pipeline_execution::binding_path_text(&hooks),
        ]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        fs::write(root.join(".gitignore"), ".dev/pipeline/\n/target/\n").unwrap();
        fs::create_dir_all(root.join("crates/cli")).unwrap();
        fs::write(
            root.join("crates/cli/Cargo.toml"),
            "[package]\nname = \"gal-cli\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("crates/cli/src")).unwrap();
        fs::write(root.join("crates/cli/src/lib.rs"), "").unwrap();
        write_fixture_package(&root, &["crates/cli"]);
        let agents = root.join("plugins/gal-core/agents");
        fs::create_dir_all(&agents).unwrap();
        for role in ["implementer", "tester", "auditor"] {
            fs::write(
                agents.join(format!("golem-{role}.agent.md")),
                format!("---\nname: golem-{role}\n---\n"),
            )
            .unwrap();
        }
        let task = format!("T-{:02}", 1);
        let next_task = format!("T-{:02}", 2);
        let test_plan = format!("TP-{:02}", 1);
        let prompt_path = ".dev/plans/adoption.prompt.md";
        let source_path = ".dev/plans/adoption.md";
        let mut task_block = format!("## Tasks\n\n- [ ] {task} — Retain fixture.\n  - **Files**: `docs/product.txt`\n  - **Change**: Retain the committed file.\n");
        let criterion_manifest = if versioned {
            let command = "git grep -q -F -w retained -- docs/product.txt";
            let trusted = json!({"documentation": {"paths": ["docs/"], "command": [command]}});
            let declaration = CriterionDeclaration {
                criterion_id: "retained-product".into(),
                requirements: BTreeSet::from(["R1".into()]),
                gate_id: "retained-product".into(),
                pass_condition: "The retained product matches the expected content.".into(),
                source_kind: CriterionSource::Test,
                target: None,
                security: None,
            };
            task_block.push_str(&format!("  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n  - **Acceptance**: `{command}`\n\n- [ ] {next_task} — Update the fixture.\n  - **Files**: `docs/product.txt`\n\n## Requirements\n\n- [ ] R1 — Retain the product.\n\n## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {test_plan} | integration | Check retained content. | {task}, {next_task} | {} |\n", json!([&declaration])));
            let covers = BTreeSet::from([task.clone(), next_task.clone()]);
            let payload = CriterionPayload {
                schema_version: 1,
                test_plans: BTreeSet::from([CriterionTestPlan {
                    id: test_plan.clone(),
                    test_type: "integration".into(),
                    covers: covers.clone(),
                }]),
                mappings: covers
                    .iter()
                    .map(|id| CriterionMapping {
                        tp_id: test_plan.clone(),
                        task_id: id.clone(),
                        gate_id: declaration.gate_id.clone(),
                    })
                    .collect(),
                declaration,
            };
            let contract = json!({"schema_version": 1, "criteria": {"retained-product": payload}});
            let content = json!({
                "schema_version": 1,
                "membership_sha256": digest_bytes(&serde_json::to_vec(&contract).unwrap()),
                "contract": contract,
                "files": {(&task): ["docs/product.txt"], (&next_task): ["docs/product.txt"]},
                "source_path": source_path,
                "source_sha256": digest_bytes(task_block.as_bytes()),
            });
            fs::create_dir_all(root.join(".dev")).unwrap();
            fs::write(
                root.join(".dev/project.md"),
                format!("<!-- gal:authoritative-check -->\n```json\n{trusted}\n```\n"),
            )
            .unwrap();
            Some(content)
        } else {
            let command = "git grep -q -F -w retained -- docs/product.txt";
            let trusted = json!({"documentation": {"paths": ["docs/"], "command": [command]}});
            fs::create_dir_all(root.join(".dev")).unwrap();
            fs::write(
                root.join(".dev/project.md"),
                format!("<!-- gal:authoritative-check -->\n```json\n{trusted}\n```\n"),
            )
            .unwrap();
            task_block.push_str(&format!("  - **Acceptance**: Verify the retained file.\n\n- [ ] {next_task} — Update the fixture.\n  - **Files**: `docs/product.txt`\n"));
            None
        };
        fs::create_dir_all(root.join(".dev/plans")).unwrap();
        fs::write(root.join(prompt_path), &task_block).unwrap();
        fs::write(root.join(source_path), &task_block).unwrap();
        fs::write(root.join(".dev/state.md"), "Initial workflow state.\n").unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/product.txt"), "base\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "historical"]);
        let original_base = git(&["rev-parse", "HEAD"]);
        git(&["switch", "-qc", "retained"]);
        fs::write(root.join("bootstrap.txt"), "private recovery generation\n").unwrap();
        git(&["add", "bootstrap.txt"]);
        git(&["commit", "-qm", "bootstrap"]);
        let base = git(&["rev-parse", "HEAD"]);
        let committed_prompt = format!("# Retained workflow state\n\n{task_block}");
        fs::write(root.join(prompt_path), &committed_prompt).unwrap();
        fs::write(root.join(".dev/state.md"), "Retained workflow state.\n").unwrap();
        git(&["add", prompt_path, ".dev/state.md"]);
        let alternate_commits = if scenario == "adopt-preconditions" {
            git(&["switch", "-qc", "excluded"]);
            git(&["commit", "-qm", "workflow only"]);
            let workflow_only = git(&["rev-parse", "HEAD"]);
            fs::write(root.join("docs/product.txt"), "retained\n").unwrap();
            fs::write(
                root.join(source_path),
                format!("# Sibling plan edit\n\n{task_block}"),
            )
            .unwrap();
            git(&["add", "docs/product.txt", source_path]);
            git(&["commit", "-qm", "include sibling plan"]);
            let sibling_plan = git(&["rev-parse", "HEAD"]);
            git(&["switch", "-q", "retained"]);
            fs::write(root.join(prompt_path), &committed_prompt).unwrap();
            fs::write(root.join(".dev/state.md"), "Retained workflow state.\n").unwrap();
            git(&["add", prompt_path, ".dev/state.md"]);
            Some([workflow_only, sibling_plan])
        } else {
            None
        };
        fs::write(root.join("docs/product.txt"), "retained\n").unwrap();
        git(&["add", "docs/product.txt"]);
        git(&["commit", "-qm", "adoption"]);
        let final_commit = git(&["rev-parse", "HEAD"]);
        let active_prompt = |commit: &str| {
            format!("# Plan\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: {base}\nTask Final Commit: {commit}\nTest Retry Count: 1\nReview Retry Count: 1\n\n{task_block}\n\n## Test Results\n\n## Review Results\n")
        };
        let prompt = active_prompt(&final_commit);
        fs::write(root.join(prompt_path), &prompt).unwrap();

        let scope = root.join(".dev/pipeline/adoption");
        let evidence = scope.join(&task);
        fs::create_dir_all(&evidence).unwrap();
        let pin_path = scope.join("preflight.receipt.md");
        let run = "adoption-fixture";
        let store = EvidenceStore::open(&root.join(".git")).unwrap();
        let association = format!(
            "entry-scope-{}",
            &digest_bytes(scope.canonicalize().unwrap().to_string_lossy().as_bytes())[..24]
        );
        publish(
            &store,
            &association,
            "run-association",
            "run-association",
            None,
            None,
            json!({"run_id": run}),
        );
        let executable_path = pipeline_execution::binding_path_text(&executable);
        let old_path = pipeline_execution::binding_path_text(&old_executable);
        let old_prompt_sha = digest_bytes(task_block.as_bytes());
        let current_prompt_sha = digest_bytes(prompt.as_bytes());
        publish(
            &store,
            run,
            "run",
            "run",
            None,
            None,
            json!({
                "workload": "pipeline", "worktree": pipeline_execution::binding_path_text(&root), "prompt_path": prompt_path,
                "prompt_sha256": old_prompt_sha, "git_base": original_base, "executable_path": old_path,
                "executable_sha256": old_executable_sha,
            }),
        );
        let preflight = |path: &str, executable_sha: &str, prompt_sha: &str| {
            let binding = ExecutionBinding {
                version: ExecutionBinding::VERSION,
                binding_scope: "standalone".into(),
                worktree_root: pipeline_execution::binding_path_text(&root),
                executable_path: path.into(),
                executable_sha256: executable_sha.into(),
            }
            .digest()
            .unwrap();
            let input = ["standalone", path, executable_sha, prompt_sha]
                .into_iter()
                .flat_map(|field| {
                    (field.len() as u64)
                        .to_be_bytes()
                        .into_iter()
                        .chain(field.bytes())
                })
                .collect::<Vec<_>>();
            format!("prompt: adoption.prompt.md\nrun_id: {run}\nhost: none\ndispatch_mode: routed\nbinding_scope: standalone\nexecution_digest: {}\nexecution_binding_sha256: {binding}\nexecutable_path: {path}\nexecutable_sha256: {executable_sha}\noverall: pass\n", digest_bytes(&input))
        };
        let old_pin = preflight(&old_path, &old_executable_sha, &old_prompt_sha);
        let mut new_pin = preflight(&executable_path, &executable_sha, &current_prompt_sha);
        if let Some(content) = criterion_manifest {
            let digest = digest_bytes(&serde_json::to_vec(&content).unwrap());
            publish(
                &store,
                run,
                &format!("criterion-manifest-{digest}"),
                "criterion-manifest",
                None,
                None,
                content,
            );
            new_pin.push_str(&format!("criterion_manifest_sha256: {digest}\n"));
        }
        for (id, pin) in [("old-transition", &old_pin), ("new-transition", &new_pin)] {
            publish(
                &store,
                run,
                id,
                "transition",
                None,
                None,
                json!({
                    "request": {"command": "pipeline-preflight", "prompt": prompt_path, "receipt": ".dev/pipeline/adoption/preflight.receipt.md"},
                    "detail": {"outcome": "pass", "receipt_text": pin, "receipt_sha256": digest_bytes(pin.as_bytes())},
                }),
            );
        }
        let route = dispatch::routing::resolve_one_shot_route(
            &dispatch::cli::OneShotRouteRequest {
                executor: Some("codex".into()),
                model: Some("fixture-model".into()),
                ..Default::default()
            },
            &dispatch::routing::RoutingTable::default(),
            None,
        )
        .unwrap();
        let dispatch::cli::ResolvedOneShotRoute::Routed(route) = route else {
            unreachable!();
        };
        for (attempt, start, terminal, exit, dirt) in [
            (
                "original",
                1,
                "timeout-midrun",
                "none",
                "[\".dev/plans/adoption.prompt.md\",\".dev/state.md\"]",
            ),
            (
                "retry",
                3,
                "no-writeback",
                "0",
                "[\".dev/plans/adoption.prompt.md\",\".dev/state.md\",\"docs/product.txt\"]",
            ),
        ] {
            let native = json!({"type":"thread.started","thread_id":attempt});
            let log = format!("GAL-DISPATCH-LOG v1\nattempt_id: {attempt}\ntimestamp_start: epoch+{start}s\ntimestamp_end: epoch+{}s\nexecutor: codex\nphase: implement\ntask_id: {task}\ngit_head: {}\nexit_code: {exit}\nterminal_state: {terminal}\nsession_id: {attempt}\nroute_digest: {}\nworkdir_dirty_at_dispatch: {dirt}\n---STDOUT---\n{native}\n---STDERR---\n", start + 1, &original_base[..8], route.digest());
            fs::write(
                evidence.join(format!(
                    "{start:010}-000000000-000000-{task}-implement-codex.log"
                )),
                log,
            )
            .unwrap();
            publish(
                &store,
                run,
                &format!("expected-{attempt}"),
                "attempt-expected",
                None,
                Some(attempt),
                json!({"status": "expected"}),
            );
            publish(
                &store,
                run,
                &format!("usage-{attempt}-fixture"),
                "attempt-usage",
                Some(&task),
                Some(attempt),
                json!({}),
            );
        }
        let implement_receipt = evidence.join(format!("{task}-implement.receipt.md"));
        fs::write(&implement_receipt, "Retained receipt.\n").unwrap();
        let original_logs = fs::read_dir(&evidence)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let content = fs::read(&path).unwrap();
                (path, content)
            })
            .collect::<Vec<_>>();
        let authorization = evidence.join("owner.md");
        let authorize = |commit: &str| {
            fs::write(&authorization, format!("version: 1\nscope: adoption\ntask: {task}\nrun_id: {run}\nbase_commit: {base}\nfinal_commit: {commit}\nstatement: Adopt the retained fixture.\ndate: 2026-11-19\nsource: Fixture owner\n")).unwrap()
        };
        authorize(&final_commit);

        let fixture_spec = home.path().join("delivered-spec.md");
        let fixture_receipt = home.path().join("fixture-receipt.md");
        let correction_receipt = evidence.join("correction.receipt.md");
        let receipt_only = evidence.join("receipt-only.receipt.md");
        let cli = |args: &[&str], phase: &str, mode: &str| {
            let receipt = if phase == "implement" && mode == "receipt-only" {
                receipt_only.clone()
            } else if phase == "implement" {
                correction_receipt.clone()
            } else {
                evidence.join(format!("{task}-{phase}.receipt.md"))
            };
            Command::new(&executable)
                .current_dir(&root)
                .args(args)
                .env("HOME", home.path())
                .env("USERPROFILE", home.path())
                .env("PATH", &path)
                .env("OPENAI_API_KEY", "fixture-key")
                .env("RECOVERY_SPEC", &fixture_spec)
                .env("RECOVERY_FIXTURE_RECEIPT", &fixture_receipt)
                .env("RECOVERY_CHILD_EXE", &fixture_child)
                .env("RECOVERY_CASE", case)
                .env("RECOVERY_PRODUCT", root.join("docs/product.txt"))
                .env("RECOVERY_PHASE", phase)
                .env("RECOVERY_VERSIONED", if versioned { "yes" } else { "no" })
                .env("RECOVERY_RECEIPT", receipt)
                .env(
                    "RECOVERY_SESSION",
                    format!("fixture-{phase}-{mode}-session"),
                )
                .env("RECOVERY_PROMPT", root.join(prompt_path))
                .env("RECOVERY_MODE", mode)
                .output()
                .unwrap()
        };
        let converge = |recovery: Option<&str>| {
            let mut args = vec!["pipeline-converge-check", prompt_path, "--task", &task];
            if let Some(recovery) = recovery {
                args.extend([recovery, "--authorization", authorization.to_str().unwrap()]);
            }
            cli(&args, "", "")
        };
        let prepare = "--prepare-implementation-recovery";
        let seal = "--recover-implementation";
        let phase = |name: &str, mode: &str| {
            cli(
                &[
                    "pipeline",
                    prompt_path,
                    "--task",
                    &task,
                    "--phase",
                    name,
                    "--executor",
                    "codex",
                ],
                name,
                mode,
            )
        };
        let verify_receipt = |receipt: &Path| {
            expect(
                cli(
                    &[
                        "doctor",
                        "--verify-receipt",
                        receipt.to_str().unwrap(),
                        "--expect-scope",
                        "standalone",
                    ],
                    "",
                    "",
                ),
                true,
            );
        };
        let handback = |stop: bool| {
            let mut args = vec!["pipeline-handback-check", prompt_path];
            if stop {
                args.extend(["--stop-at", &task]);
            }
            expect(cli(&args, "", ""), stop);
            let receipt = scope.join("pipeline-handback-check.receipt.md");
            verify_receipt(&receipt);
            fs::read_to_string(receipt).unwrap()
        };
        let recovery = evidence.join("implementation-recovery");
        let assert_history_retained = || {
            for (path, bytes) in &original_logs {
                assert_eq!(&fs::read(path).unwrap(), bytes);
            }
            assert_eq!(
                store.read(run, "old-transition").unwrap().content["detail"]["receipt_text"],
                old_pin
            );
            assert_eq!(fs::read_to_string(&pin_path).unwrap(), new_pin);
        };
        if scenario == "adopt-preconditions" {
            fs::write(&pin_path, &old_pin).unwrap();
            let historical = evidence.join("historical-preflight.receipt.md");
            fs::write(&historical, &old_pin).unwrap();
            expect(
                Command::new(&old_executable)
                    .current_dir(&root)
                    .arg("doctor")
                    .arg("--verify-receipt")
                    .arg(&historical)
                    .args(["--expect-scope", "standalone"])
                    .output()
                    .unwrap(),
                true,
            );
            assert!(expect(converge(Some(prepare)), false).contains("issuer binding"));
        }
        fs::write(&pin_path, &new_pin).unwrap();
        if let Some([workflow_only, sibling_plan]) = alternate_commits {
            for (commit, error) in [
                (workflow_only, "empty Git product delta"),
                (
                    sibling_plan,
                    "ordinary boundary rejected product path: .dev/plans/adoption.md",
                ),
            ] {
                fs::write(root.join(prompt_path), &committed_prompt).unwrap();
                git(&["switch", "-q", "--detach", &commit]);
                fs::write(root.join(prompt_path), active_prompt(&commit)).unwrap();
                authorize(&commit);
                let rejected = expect(converge(Some(prepare)), false);
                assert!(rejected.contains(error), "{rejected}");
                assert!(!recovery.join("candidate.json").exists());
            }
            fs::write(root.join(prompt_path), &committed_prompt).unwrap();
            git(&["switch", "-q", "retained"]);
            fs::write(root.join(prompt_path), &prompt).unwrap();
            authorize(&final_commit);
        }
        if scenario == "adopt-preconditions" {
            return;
        }
        expect(converge(Some(prepare)), true);
        let candidate_receipt = fs::read_to_string(recovery.join("candidate.receipt.md")).unwrap();
        assert!(candidate_receipt.contains("outcome: verification-pending"));
        assert!(!recovery.join("recovery.receipt.md").exists());
        let candidate_bytes = fs::read(recovery.join("candidate.json")).unwrap();
        let candidate: Value = serde_json::from_slice(&candidate_bytes).unwrap();
        let sources = &candidate["sources"];
        assert_eq!(sources["historical_run_id"], sources["current_run_id"]);
        assert_eq!(sources["historical_execution"]["executable_path"], old_path);
        assert_eq!(
            sources["issuer_execution"]["executable_path"],
            executable_path
        );
        assert_ne!(
            sources["historical_execution"]["executable_sha256"],
            sources["issuer_execution"]["executable_sha256"]
        );
        assert_eq!(sources["original_base"], original_base);
        assert_eq!(sources["base_commit"], base);
        assert_eq!(sources["final_commit"], final_commit);
        assert_eq!(sources["delta"].as_array().unwrap().len(), 1);
        assert_eq!(sources["delta"][0]["path"], "docs/product.txt");
        if scenario == "adopt-rejections" {
            expect(
                cli(
                    &[
                        "pipeline",
                        prompt_path,
                        "--task",
                        &task,
                        "--phase",
                        "test",
                        "--dispatch",
                        "host-subagent",
                    ],
                    "",
                    "",
                ),
                false,
            );
            assert!(!fixture_spec.exists());
            let denied = expect(phase("audit", ""), false);
            assert!(
                denied.contains("missing versioned TEST receipt before AUDIT"),
                "{denied}"
            );
            expect(converge(Some(seal)), false);
            return;
        }
        if scenario == "supersession" {
            let implement = |mode| {
                let receipt = if mode == "receipt-only" {
                    &receipt_only
                } else {
                    &correction_receipt
                };
                cli(
                    &[
                        "pipeline",
                        prompt_path,
                        "--task",
                        &task,
                        "--phase",
                        "implement",
                        "--executor",
                        "codex",
                        "--model",
                        "fixture-model",
                        "--receipt",
                        receipt.to_str().unwrap(),
                    ],
                    "implement",
                    mode,
                )
            };
            fs::write(&fixture_receipt, "Completed fixture correction.\n").unwrap();
            thread::sleep(std::time::Duration::from_millis(20));
            let implemented = expect(implement("correct"), true);
            assert!(implemented.contains("state=completed"), "{implemented}");
            assert!(implemented.contains("session_id=fixture-implement-correct-session"));
            assert_eq!(
                fs::read_to_string(&correction_receipt).unwrap(),
                "Completed fixture correction.\n"
            );
            git(&["add", "docs/product.txt"]);
            git(&["commit", "-qm", "correct retained product"]);
            let corrected = git(&["rev-parse", "HEAD"]);
            assert_ne!(corrected, final_commit);
            fs::write(root.join(prompt_path), active_prompt(&corrected)).unwrap();

            for (name, receipt) in [
                ("test", "Verdict: PASS\nEvidence: Fixture verified."),
                ("audit", "<!-- AUDIT_REVIEW: CLEAR -->"),
            ] {
                let tables = if name == "audit" {
                    common::audit_receipt_tables(&root, &root.join(prompt_path))
                } else {
                    String::new()
                };
                fs::write(
                    &fixture_receipt,
                    format!("### [{task}] 2026-11-19\n{receipt}\n{tables}"),
                )
                .unwrap();
                let output = expect(phase(name, ""), true);
                assert!(output.contains("state=completed"), "{output}");
                assert!(
                    output.contains(&format!("session_id=fixture-{name}--session")),
                    "{output}"
                );
                assert!(!fs::read_to_string(&fixture_spec)
                    .unwrap()
                    .contains("## Implementation Recovery"));
            }
            let rejected_seal = expect(converge(Some(seal)), false);
            assert!(
                rejected_seal.contains("invalid routed timeout-midrun attempt"),
                "{rejected_seal}"
            );
            assert!(!recovery.join("recovery.receipt.md").exists());
            assert!(!recovery.join("record.json").exists());

            let frozen = freeze_inputs(&root.join(".git"), run).unwrap();
            for (phase, version) in [("test", "2"), ("audit", "1")] {
                let retained = frozen
                    .records
                    .iter()
                    .filter(|record| record.phase == phase && record.source_kind == "phase")
                    .collect::<Vec<_>>();
                assert_eq!(retained.len(), 1);
                assert_eq!(retained[0].source_version, version);
            }
            assert!(!frozen
                .records
                .iter()
                .any(|record| record.source_kind == "implementation-recovery-placement"));
            let active = fs::read_to_string(root.join(prompt_path)).unwrap();
            assert!(active.contains("Test Retry Count: 1\nReview Retry Count: 1"));
            let checked = active
                .replace(&format!("Current Task: {task}"), "Current Task: —")
                .replace(
                    &format!("- [ ] {task} — Retain fixture."),
                    &format!("- [x] {task} — Retain fixture. *({corrected})*"),
                );
            fs::write(root.join(prompt_path), &checked).unwrap();
            fs::write(root.join(source_path), &checked).unwrap();
            expect(converge(None), true);
            let converged =
                fs::read_to_string(evidence.join(format!("{task}-converge-check.receipt.md")))
                    .unwrap();
            for phase in ["implement", "test", "audit"] {
                assert!(
                    converged.contains(&format!("| phase-{phase} | pass | — | dispatch-offload")),
                    "{converged}"
                );
            }
            assert!(
                !converged.contains("recovered-in-conversation"),
                "{converged}"
            );
            let stopped = handback(true);
            assert!(stopped.contains("decision: stop-at"), "{stopped}");
            assert!(
                !stopped.contains("host_dispatch_evidence: fail"),
                "{stopped}"
            );
            fs::write(root.join(source_path), &task_block).unwrap();
            fs::write(root.join(prompt_path), &active).unwrap();
            fs::write(&fixture_receipt, "Receipt-only fixture retry.\n").unwrap();
            let noop = expect(implement("receipt-only"), false);
            assert!(noop.contains("state=no-writeback"), "{noop}");
            assert!(expect(phase("test", ""), false).contains("invalid routed completed attempt"));
            assert!(expect(phase("audit", ""), false).contains("invalid routed completed attempt"));

            assert_eq!(
                fs::read(recovery.join("candidate.json")).unwrap(),
                candidate_bytes
            );
            assert_eq!(
                fs::read_to_string(recovery.join("candidate.receipt.md")).unwrap(),
                candidate_receipt
            );
            assert_eq!(fs::read_to_string(&pin_path).unwrap(), new_pin);
            for (path, bytes) in original_logs {
                assert_eq!(fs::read(path).unwrap(), bytes);
            }
            println!("Fixture completed IMPLEMENT, TEST, and AUDIT with sessions fixture-implement-correct-session, fixture-test--session, and fixture-audit--session.");
            return;
        }
        if scenario == "missing" {
            let denied = expect(phase("audit", ""), false);
            assert!(denied.contains("AUDIT refused: TEST is NotRun"), "{denied}");
            assert!(!fixture_spec.exists());
        }
        if branch == Some("candidate-receipt") {
            verify_receipt(&recovery.join("candidate.receipt.md"));
            assert_history_retained();
            return;
        }
        if branch == Some("prepare-again") {
            let candidate_bytes = fs::read(recovery.join("candidate.json")).unwrap();
            let candidate_text = fs::read(recovery.join("candidate.receipt.md")).unwrap();
            expect(converge(Some(prepare)), true);
            assert_eq!(
                fs::read(recovery.join("candidate.json")).unwrap(),
                candidate_bytes
            );
            assert_eq!(
                fs::read(recovery.join("candidate.receipt.md")).unwrap(),
                candidate_text
            );
            assert_history_retained();
            return;
        }
        // These two refusals continue to the seal below, which proves that they block nothing.
        if branch == Some("converge-before-seal") {
            expect(converge(None), false);
            let refused =
                fs::read_to_string(evidence.join(format!("{task}-converge-check.receipt.md")))
                    .unwrap();
            assert!(
                refused.contains(&format!(
                    "| phase-implement | fail | — | latest attempt '0000000003-000000000-000000-{task}-implement-codex.log' is 'no-writeback': phase exited cleanly but changed nothing in the assigned workdir |"
                )),
                "{refused}"
            );
            assert!(!refused.contains("recovered-in-conversation"), "{refused}");
        }
        if branch == Some("handback-before-seal") {
            assert!(handback(false).contains("no-writeback-without-witness"));
        }

        fs::write(
            &fixture_receipt,
            format!("### [{task}] 2026-11-19\nVerdict: PASS\nEvidence: Fixture verified.\n"),
        )
        .unwrap();
        let test_error = match scenario {
            "wrong-selection" => Some("bounded selection differs from the attempt spec"),
            "wrong-acceptance" => Some("is not a manifest value"),
            "wrong-criterion" => Some("criterion binding digest mismatch"),
            _ => None,
        };
        let mode = test_error.map_or("", |_| scenario);
        let tested = expect(phase("test", mode), test_error.is_none());
        if let Some(error) = test_error {
            assert!(tested.contains(error), "{tested}");
            expect(converge(Some(seal)), false);
            assert!(!recovery.join("recovery.receipt.md").exists());
            let frozen = freeze_inputs(&root.join(".git"), run).unwrap();
            assert!(!frozen
                .records
                .iter()
                .any(|record| record.source_kind == "implementation-recovery-placement"));
            assert_eq!(fs::read_to_string(root.join(prompt_path)).unwrap(), prompt);
            for (path, bytes) in original_logs {
                assert_eq!(fs::read(path).unwrap(), bytes);
            }
            assert_eq!(fs::read_to_string(&pin_path).unwrap(), new_pin);
            return;
        }
        let digest = digest_bytes(&serde_json::to_vec(&candidate).unwrap());
        assert!(fs::read_to_string(&fixture_spec).unwrap().contains(&digest));
        let test_spec_sha = hash(&fixture_spec);
        let mut binding = [
            digest,
            base.clone(),
            final_commit.clone(),
            sources["contract_sha256"].as_str().unwrap().to_owned(),
            sources["delta_sha256"].as_str().unwrap().to_owned(),
        ];
        let accepted_binding = binding.join(" ");
        if let Some(index) = [
            "wrong-candidate",
            "wrong-base",
            "wrong-final",
            "wrong-contract",
            "wrong-delta",
        ]
        .iter()
        .position(|name| *name == scenario)
        {
            binding[index] = "0".repeat(binding[index].len());
        }
        if branch == Some("test-reuse") {
            assert!(expect(phase("test", ""), true)
                .contains("Reused implementation recovery test evidence"));
            let refused = expect(converge(Some(seal)), false);
            assert!(
                refused.contains(
                    "implementation recovery refused: implementation recovery requires normal TEST PASS and AUDIT adoption APPROVE"
                ),
                "{refused}"
            );
            assert!(!recovery.join("recovery.receipt.md").exists());
            assert_history_retained();
        }
        let finding = if scenario == "missing" {
            String::new()
        } else {
            let verdict = if scenario == "revise" {
                "REVISE"
            } else {
                "APPROVE"
            };
            format!("Recovery Adoption: {verdict} {}\n", binding.join(" "))
        };
        fs::write(
            &fixture_receipt,
            format!(
                "### [{task}] 2026-11-19\n<!-- AUDIT_REVIEW: CLEAR -->\n{finding}{}",
                common::audit_receipt_tables(&root, &root.join(prompt_path))
            ),
        )
        .unwrap();
        let audit_mode = if adopted { "adopt" } else { scenario };
        let audited = expect(phase("audit", audit_mode), adopted);
        if !adopted {
            let error = if scenario == "placement-failed" {
                "recovery verification prompt changed before receipt placement"
            } else {
                "AUDIT requires one matching Recovery Adoption APPROVE finding"
            };
            assert!(audited.contains(error), "{audited}");
        }
        assert!(fs::read_to_string(&fixture_spec)
            .unwrap()
            .contains(&format!("Recovery Adoption: APPROVE {accepted_binding}")));
        let audit_spec_sha = hash(&fixture_spec);
        let frozen = freeze_inputs(&root.join(".git"), run).unwrap();
        for (phase, spec_sha) in [("test", test_spec_sha), ("audit", audit_spec_sha)] {
            assert_eq!(
                frozen
                    .records
                    .iter()
                    .filter(|record| record.phase == phase && record.source_kind == "phase")
                    .count(),
                1
            );
            assert_eq!(
                frozen
                    .records
                    .iter()
                    .filter(|record| record.phase == phase
                        && record.source_kind == "implementation-recovery-placement")
                    .count(),
                usize::from(phase == "test" || adopted)
            );
            if let Some(placement) = frozen.records.iter().find(|record| {
                record.phase == phase && record.source_kind == "implementation-recovery-placement"
            }) {
                let attempt = placement.attempt_id.as_deref().unwrap();
                let raw = store.read(run, &format!("phase-{attempt}")).unwrap();
                let inputs = store
                    .read(run, &format!("phase-binding-{attempt}"))
                    .unwrap();
                let observation = store
                    .read(run, &format!("workdir-observation-{attempt}"))
                    .unwrap();
                assert_eq!(placement.content["native_spec_sha256"], spec_sha);
                assert_eq!(placement.content["phase_evidence_sha256"], raw.content_hash);
                assert_eq!(
                    placement.content["phase_binding_sha256"],
                    inputs.content_hash
                );
                assert_eq!(
                    placement.content["observation_sha256"],
                    observation.content_hash
                );
                assert_eq!(inputs.content["head_sha"], final_commit);
                assert_eq!(
                    placement.content["prompt_sha256"],
                    inputs.content["prompt_sha256"]
                );
                assert_eq!(
                    placement.content["receipt_sha256"],
                    digest_bytes(raw.content["raw_content"].as_str().unwrap().as_bytes())
                );
                assert_eq!(
                    raw.source_version,
                    if phase == "test" && versioned {
                        "2"
                    } else if versioned {
                        "1"
                    } else {
                        "missing"
                    }
                );
            }
        }
        // The checks above show that the reused TEST and the refused seal added no record.
        if branch == Some("test-reuse") {
            assert!(fs::read_to_string(root.join(prompt_path))
                .unwrap()
                .contains("Test Retry Count: 1\nReview Retry Count: 1"));
            assert_history_retained();
            return;
        }
        if branch == Some("audit-reuse") {
            assert!(expect(phase("audit", ""), true)
                .contains("Reused implementation recovery audit evidence"));
        }
        if !adopted {
            expect(converge(Some(seal)), false);
            assert!(!recovery.join("recovery.receipt.md").exists());
            assert!(!fs::read_to_string(root.join(prompt_path))
                .unwrap()
                .contains("AUDIT_REVIEW: CLEAR"));
            assert_history_retained();
            return;
        }
        expect(converge(Some(seal)), true);
        let receipt = fs::read_to_string(recovery.join("recovery.receipt.md")).unwrap();
        assert!(receipt.contains("mode: owner-adopted-current-content"));
        assert_ne!(receipt, candidate_receipt);
        let active = fs::read_to_string(root.join(prompt_path)).unwrap();
        assert!(active.contains("Test Retry Count: 1\nReview Retry Count: 1"));
        let checked = active
            .replace(&format!("Current Task: {task}"), "Current Task: —")
            .replace(
                &format!("- [ ] {task} — Retain fixture."),
                &format!("- [x] {task} — Retain fixture. *({final_commit})*"),
            );
        let later_change = || {
            fs::write(root.join("docs/product.txt"), "next task\n").unwrap();
            git(&["add", "docs/product.txt"]);
            git(&["commit", "-qm", "later change"]);
        };
        let check_off = || {
            fs::write(root.join(prompt_path), &checked).unwrap();
            fs::write(root.join(source_path), &checked).unwrap();
        };
        let converge_recovered = || {
            check_off();
            expect(converge(None), true);
            assert!(
                fs::read_to_string(evidence.join(format!("{task}-converge-check.receipt.md")))
                    .unwrap()
                    .contains("recovered-in-conversation")
            );
        };
        match branch {
            None => {
                verify_receipt(&recovery.join("recovery.receipt.md"));
                converge_recovered();
            }
            Some("converge-before-seal" | "handback-before-seal") => {}
            Some("audit-reuse") => verify_receipt(&recovery.join("recovery.receipt.md")),
            Some("seal-again") => {
                expect(converge(Some(seal)), true);
                assert_eq!(
                    fs::read_to_string(recovery.join("recovery.receipt.md")).unwrap(),
                    receipt
                );
                assert!(fs::read_to_string(root.join(prompt_path))
                    .unwrap()
                    .contains("Test Retry Count: 1\nReview Retry Count: 1"));
                converge_recovered();
            }
            Some("dirty-tree") => {
                fs::write(root.join("docs/product.txt"), "dirty\n").unwrap();
                let refused = expect(phase("test", ""), false);
                assert!(
                    refused.contains("recovery requires clean product files: docs/product.txt"),
                    "{refused}"
                );
                fs::write(root.join("docs/product.txt"), "retained\n").unwrap();
                converge_recovered();
            }
            // A commit after the Task Final Commit refuses another TEST, and the sealed recovery
            // still converges the checked task.
            Some("head-drift") => {
                later_change();
                let drift = expect(phase("test", ""), false);
                assert!(
                    drift.contains("Task Final Commit drift touches recovered task files"),
                    "{drift}"
                );
                converge_recovered();
            }
            Some("handback-after-seal") => {
                later_change();
                // The refused TEST must leave the handback decisions unchanged.
                let drift = expect(phase("test", ""), false);
                assert!(
                    drift.contains("Task Final Commit drift touches recovered task files"),
                    "{drift}"
                );
                check_off();
                expect(converge(None), true);
                let retained = handback(false);
                assert!(retained.contains("decision: continue"), "{retained}");
                assert!(
                    !retained.contains("host_dispatch_evidence: fail"),
                    "{retained}"
                );
                let stopped = handback(true);
                assert!(stopped.contains("decision: stop-at"), "{stopped}");
                assert!(
                    !stopped.contains("host_dispatch_evidence: fail"),
                    "{stopped}"
                );
            }
            Some("contract-change") => {
                later_change();
                converge_recovered();
                let changed_contract =
                    checked.replace("Retain the committed file.", "Change the task contract.");
                fs::write(root.join(prompt_path), &changed_contract).unwrap();
                expect(converge(None), false);
                let refused =
                    fs::read_to_string(evidence.join(format!("{task}-converge-check.receipt.md")))
                        .unwrap();
                assert!(
                    refused.contains(
                        "| phase-implement | fail | — | implementation recovery source evidence changed |"
                    ),
                    "{refused}"
                );
                assert!(
                    refused.contains(
                        "TEST is NotRun: the task-level evidence query did not pass: contract-changed |"
                    ),
                    "{refused}"
                );
                assert!(!refused.contains("recovered-in-conversation"), "{refused}");
            }
            Some(other) => panic!("unknown adopt branch {other}"),
        }
        assert_history_retained();
    };
    if supersession {
        run_scenario("supersession");
        return;
    }
    thread::scope(|scope| {
        for scenario in scenarios {
            let run_scenario = &run_scenario;
            scope.spawn(move || run_scenario(scenario));
        }
    });
}

fn write_adoption_phase_receipt() {
    use pipeline::report::CriterionBinding;
    use pipeline::usage::digest_bytes;
    use serde_json::{json, Value};
    use std::io::Write;

    let read = |name| fs::read_to_string(std::env::var_os(name).unwrap()).unwrap();
    let spec = read("RECOVERY_SPEC");
    let mut receipt = read("RECOVERY_FIXTURE_RECEIPT");
    let mode = std::env::var("RECOVERY_MODE").unwrap();
    if std::env::var("RECOVERY_PHASE").unwrap() == "implement" {
        if mode == "correct" {
            fs::write(
                std::env::var_os("RECOVERY_PRODUCT").unwrap(),
                "retained\ncorrected\n",
            )
            .unwrap();
        }
        fs::write(std::env::var_os("RECOVERY_RECEIPT").unwrap(), receipt).unwrap();
        return;
    }
    if std::env::var("RECOVERY_VERSIONED").unwrap() == "yes" {
        let prefix =
            "Use this single-line shape with dispatch-bound JSON values: `Pipeline Evidence: ";
        let example = spec
            .lines()
            .find_map(|line| line.trim_start().strip_prefix(prefix))
            .unwrap();
        let mut evidence: Value =
            serde_json::from_str(example.strip_suffix("`.").unwrap()).unwrap();
        let mut gate = json!({"gate_id":"recovery-review","premise_id":"retained-product","premise_text":"The retained product belongs to the task.","outcome":"pass","findings":[]});
        if std::env::var("RECOVERY_PHASE").unwrap() == "test" {
            let selection = spec
                .lines()
                .find_map(|line| line.strip_prefix("Bounded Selection: "))
                .unwrap();
            let mut pointer: Value = serde_json::from_str(selection).unwrap();
            let receipt_path = std::env::var_os("RECOVERY_RECEIPT").unwrap();
            let manifest_path = Path::new(&receipt_path)
                .parent()
                .unwrap()
                .join(pointer["manifest"].as_str().unwrap());
            let bytes = fs::read(manifest_path).unwrap();
            assert_eq!(pointer["sha256"], digest_bytes(&bytes));
            let manifest: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(manifest["binding"], pointer["binding"]);
            let units = manifest["units"].as_array().unwrap();
            assert_eq!(units.len(), 1);
            let selected = [&units[0]["id"]];
            let result = units[0]["result"].as_str().unwrap();
            let mut acceptance = json!({"version":1,"mode":"final-only","selected":selected,"completed":selected,"failed":[],"results":[result],"differential":null});
            if mode == "wrong-selection" {
                pointer["sha256"] = json!("0".repeat(64));
            }
            if mode == "wrong-acceptance" {
                acceptance["results"] = json!(["unselected-result.json"]);
            }
            receipt.push_str(&format!(
                "Bounded Selection: {pointer}\nAcceptance Evidence: {acceptance}\n"
            ));

            let binding = spec
                .lines()
                .find_map(|line| line.strip_prefix("- binding_sha256="))
                .unwrap();
            let (binding_sha, binding_json) = binding.split_once(" binding=").unwrap();
            let criterion: CriterionBinding = serde_json::from_str(binding_json).unwrap();
            assert_eq!(binding_sha, digest_bytes(binding_json.as_bytes()));
            let mapping = spec
                .lines()
                .find_map(|line| line.strip_prefix("  - tp_id="))
                .unwrap();
            let (tp, mapping) = mapping.split_once(" criterion_id=").unwrap();
            let (criterion_id, mapping) = mapping.split_once(" gate_id=").unwrap();
            let (gate_id, mapping_sha) = mapping.split_once(" binding_sha256=").unwrap();
            assert_eq!(criterion.criterion_id, criterion_id);
            assert_eq!(binding_sha, mapping_sha);
            let result_binding = if mode == "wrong-criterion" {
                "0".repeat(64)
            } else {
                binding_sha.into()
            };
            gate["gate_id"] = json!(gate_id);
            gate["criterion_results"] = json!([{"tp_id":tp,"criterion_id":criterion_id,"outcome":"pass","binding_sha256":result_binding,"evidence":[result]}]);
        }
        evidence["gates"] = json!([gate]);
        receipt.push_str(&format!("Pipeline Evidence: {evidence}\n"));
    }
    fs::write(std::env::var_os("RECOVERY_RECEIPT").unwrap(), receipt).unwrap();
    if mode == "placement-failed" {
        fs::OpenOptions::new()
            .append(true)
            .open(std::env::var_os("RECOVERY_PROMPT").unwrap())
            .unwrap()
            .write_all(b"\nChanged before placement.\n")
            .unwrap();
    }
}

#[cfg(not(windows))]
fn write_recovery_executor(bin: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let path = bin.join("codex");
    fs::write(
        &path,
        r#"#!/bin/sh
set -eu
[ "$1" = exec ] || exit 1
if [ "$2" = --help ]; then printf 'Usage: codex exec\n'; exit 0; fi
cat > "$RECOVERY_SPEC"
RECOVERY_FIXTURE_CHILD=1 "$RECOVERY_CHILD_EXE" --exact "$RECOVERY_CASE" --nocapture 1>&2
printf '{"type":"thread.started","thread_id":"%s"}\n' "$RECOVERY_SESSION"
"#,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(windows)]
fn write_recovery_executor(bin: &Path) {
    let script = r#"@echo off
if not "%~1"=="exec" exit /b 1
if "%~2"=="--help" (
    echo Usage: codex exec
    exit /b 0
)
powershell.exe -NoProfile -Command "$f = [IO.File]::Create($env:RECOVERY_SPEC); try { [Console]::OpenStandardInput().CopyTo($f) } finally { $f.Dispose() }" || exit /b 1
set "RECOVERY_FIXTURE_CHILD=1"
"%RECOVERY_CHILD_EXE%" --exact "%RECOVERY_CASE%" --nocapture 1>&2 || exit /b 1
echo {"type":"thread.started","thread_id":"%RECOVERY_SESSION%"}
"#;
    fs::write(bin.join("codex.cmd"), script.replace('\n', "\r\n")).unwrap();
}
