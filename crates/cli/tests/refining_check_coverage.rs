//! Black-box fixtures for the `test-plan-coverage` receipt row in
//! `gal refining-check`.
//!
//! `manual-limit` receipt rows in `gal refining-check`.
//!
//! Every `## Test Plan` row's `Covers` cell must resolve to a declared
//! `T-NN`, and every declared blocking task must have at least one covering
//! row. A row may cover several tasks, and `TP-NN` numbers need not equal
//! task numbers. A plan holds at most one `manual` row, and that row's
//! Description carries text after `Why manual:`. These probes drive the
//! `gal` binary black-box and read only the emitted receipt.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::{tempdir, TempDir};

#[path = "common/mod.rs"]
mod common;

// Compose plan-task IDs at runtime — never hardcode `T-NN`/`TP-NN` literals
// in source (naming-gate provenance rule: plan-task IDs belong only in
// `.dev`), matching the convention already used in
// `refining_check.rs`'s own unit tests.
fn tid(n: u32) -> String {
    format!("T-{n:02}")
}
fn tpid(n: u32) -> String {
    format!("TP-{n:02}")
}

/// A temp repo shaped like `refining_check.rs`'s own `temp_repo()`: a git
/// root (naming-gate's `scan_tree` is git-proven and fails closed outside
/// one) plus the doc fixtures every sample plan below references.
fn repo() -> TempDir {
    let tmp = tempdir().expect("fixture tempdir");
    std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
    std::fs::write(tmp.path().join("docs").join("example.md"), "ok\n").unwrap();
    std::fs::write(
        tmp.path().join("docs").join("glossary.md"),
        "# RETIRED-TERMS:BEGIN\n# RETIRED-TERMS:END\n",
    )
    .unwrap();
    let status = Command::new("git")
        .arg("-C")
        .arg(tmp.path())
        .arg("init")
        .arg("--quiet")
        .status()
        .expect("git init spawns");
    assert!(status.success(), "git init must succeed");
    tmp
}

fn write_plan(repo: &Path, name: &str, text: &str) -> PathBuf {
    let path = repo.join(format!("{name}.md"));
    std::fs::write(&path, text).unwrap();
    path
}

/// Run `gal refining-check <target> --receipt <receipt>` and return the
/// process exit code plus the receipt's contents (empty string if the
/// receipt was never written).
fn run(repo: &Path, target: &Path, receipt: &Path) -> (i32, String) {
    if receipt.exists() {
        std::fs::remove_file(receipt).unwrap();
    }
    let output = common::gal_command!("refining-check")
        .current_dir(repo)
        .arg(target)
        .arg("--receipt")
        .arg(receipt)
        .output()
        .expect("failed to spawn gal binary");
    let code = output
        .status
        .code()
        .expect("process was not terminated by signal");
    let receipt_text = std::fs::read_to_string(receipt).unwrap_or_else(|_| {
        format!(
            "missing receipt; stdout: {}; stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (code, receipt_text)
}

/// Assemble a minimal, otherwise-clean plan around caller-supplied
/// `## Test Plan` rows and `## Tasks` bullets, so each probe below isolates
/// the coverage relation instead of tripping unrelated checks.
fn plan(test_plan_rows: &str, tasks: &str) -> String {
    format!(
        "# Plan\n\n## Test Plan\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n{test_plan_rows}\n## Review Results\n### Engineering Review\nCLEAR\n\n<!-- ENG_REVIEW: CLEAR -->\n\n## Tasks\n{tasks}\n"
    )
}

fn coverage_check(receipt: &str) -> Option<&str> {
    receipt
        .lines()
        .find(|line| line.starts_with("| test-plan-coverage |"))
}

#[test]
fn documentation_path_can_have_a_behavior_test() {
    let fixture = repo();
    let row = format!("| {} | unit | check behavior | {} |\n", tpid(1), tid(1));
    let tasks = format!(
        "- [ ] {} - `docs/example.md` update.\n  - **Files**: `docs/example.md`\n",
        tid(1)
    );
    let target = write_plan(fixture.path(), "behavior", &plan(&row, &tasks));
    let receipt_path = fixture.path().join("receipt.md");
    let (_, receipt) = run(fixture.path(), &target, &receipt_path);
    let check = receipt
        .lines()
        .find(|line| line.starts_with("| declared-vs-touched |"));
    assert!(
        check.is_some_and(|line| line.contains("| pass |")),
        "{receipt}"
    );
}

fn git_fixture(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.hooksPath="])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn documentation_project(paths: &[&str], commands: &[&str]) -> String {
    format!(
        "<!-- gal:authoritative-check -->\n```json\n{}\n```\n",
        serde_json::json!({
            "command": ["cargo test --workspace"],
            "documentation": {"paths": paths, "command": commands}
        })
    )
}

fn refining_documentation_fixture() -> TempDir {
    let fixture = repo();
    std::fs::create_dir_all(fixture.path().join(".dev")).unwrap();
    std::fs::write(fixture.path().join("docs/guide.rst"), "Guide\n").unwrap();
    std::fs::write(
        fixture.path().join(".dev/project.md"),
        documentation_project(&["docs/"], &["node check.mjs --required"]),
    )
    .unwrap();
    git_fixture(fixture.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git_fixture(fixture.path(), &["add", "."]);
    git_fixture(
        fixture.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ],
    );
    git_fixture(
        fixture.path(),
        &["checkout", "--quiet", "-b", "documentation"],
    );
    fixture
}

fn documentation_plan(path: &str, acceptance: &str, proof: &str) -> String {
    let id = tid(1);
    let rows = format!("| {} | documentation | inspect content | {id} |\n", tpid(1));
    let tasks = format!("- [ ] {id} - Update content.\n  - **Verification Impact**: `{{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}`\n  - **Risk**: none\n  - **Files**: `{path}`\n  - **Acceptance**: `{acceptance}`\n");
    format!("{}\n## Verification Map\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {id} | contract-doc | `{proof}` | exit 0 | IMPLEMENTER | command output |\n", plan(&rows, &tasks))
}

fn run_documentation_plan(repo: &Path, text: &str) -> (i32, String) {
    let target = write_plan(repo, "documentation-plan", text);
    run(repo, &target, &repo.join("receipt.md"))
}

#[test]
fn trusted_non_markdown_documentation_selects_commands_without_launching_them() {
    let fixture = refining_documentation_fixture();
    let (code, receipt) = run_documentation_plan(
        fixture.path(),
        &documentation_plan(
            "docs/guide.rst",
            "node check.mjs --required",
            "node   check.mjs\t--required",
        ),
    );
    assert_eq!(code, 0, "{receipt}");
    let selection = section_row(&receipt, "baseline-verification");
    assert!(
        selection.contains("| pass |") && selection.contains("route: documentation"),
        "{receipt}"
    );
    assert!(
        section_row(&receipt, "baseline-command-1").contains("node check.mjs --required"),
        "{receipt}"
    );
    assert!(!fixture.path().join("check.mjs").exists());
}

#[test]
fn documentation_command_conflicts_block_before_baseline_and_name_the_field() {
    let fixture = refining_documentation_fixture();
    for (acceptance, proof, field) in [
        (
            "cargo test --workspace",
            "node check.mjs --required",
            "Acceptance",
        ),
        (
            "node check.mjs --required",
            "cargo test --workspace",
            "Proof Command",
        ),
        (
            "node check.mjs --required && echo unsafe",
            "node check.mjs --required",
            "Acceptance",
        ),
        (
            "node check.mjs --required",
            "node check.mjs --required > output.log",
            "Proof Command",
        ),
        (
            "node check.mjs --required",
            "node \"check.mjs\" --required",
            "Proof Command",
        ),
    ] {
        let (code, receipt) = run_documentation_plan(
            fixture.path(),
            &documentation_plan("docs/guide.rst", acceptance, proof),
        );
        assert_eq!(code, 1, "{receipt}");
        let selection = section_row(&receipt, "baseline-verification");
        assert!(
            selection.contains("| fail |")
                && selection.contains(&tid(1))
                && selection.contains(field),
            "{receipt}"
        );
        assert!(!receipt.contains("| baseline-command-"), "{receipt}");
    }
}

#[test]
fn documentation_scope_cannot_be_widened_by_working_tree_or_branch_config() {
    let fixture = refining_documentation_fixture();
    std::fs::write(
        fixture.path().join(".dev/project.md"),
        documentation_project(&["docs/", "README.md"], &["node check.mjs --required"]),
    )
    .unwrap();
    let text = documentation_plan(
        "docs/guide.rst",
        "node check.mjs --required",
        "node check.mjs --required",
    );
    for committed in [false, true] {
        if committed {
            git_fixture(fixture.path(), &["add", ".dev/project.md"]);
            git_fixture(
                fixture.path(),
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.test",
                    "commit",
                    "--quiet",
                    "-m",
                    "change config",
                ],
            );
        }
        let (code, receipt) = run_documentation_plan(fixture.path(), &text);
        assert_eq!(code, 0, "{receipt}");
        assert!(
            section_row(&receipt, "baseline-verification").contains("route: program"),
            "{receipt}"
        );
        assert!(!receipt.contains("| baseline-command-"), "{receipt}");
    }
}

#[test]
fn integration_config_movement_and_missing_trusted_base_preserve_program_route() {
    for remove_main in [false, true] {
        let fixture = refining_documentation_fixture();
        if remove_main {
            git_fixture(fixture.path(), &["branch", "-D", "main"]);
        } else {
            git_fixture(fixture.path(), &["checkout", "--quiet", "main"]);
            std::fs::write(
                fixture.path().join(".dev/project.md"),
                documentation_project(&["docs/guide.rst"], &["node check.mjs --required"]),
            )
            .unwrap();
            git_fixture(fixture.path(), &["add", ".dev/project.md"]);
            git_fixture(
                fixture.path(),
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.test",
                    "commit",
                    "--quiet",
                    "-m",
                    "change integration config",
                ],
            );
            git_fixture(fixture.path(), &["checkout", "--quiet", "documentation"]);
        }
        let (code, receipt) = run_documentation_plan(
            fixture.path(),
            &documentation_plan(
                "docs/guide.rst",
                "node check.mjs --required",
                "node check.mjs --required",
            ),
        );
        assert_eq!(code, 0, "{receipt}");
        assert!(
            section_row(&receipt, "baseline-verification").contains("route: program"),
            "{receipt}"
        );
    }
}

#[test]
fn absent_declarations_and_behavior_tests_preserve_existing_verification() {
    let fixture = refining_documentation_fixture();
    let text = documentation_plan(
        "docs/example.md",
        "cargo test --workspace",
        "cargo test --workspace",
    );
    // The flag says whether the candidate still carries a parseable Files field.
    for (candidate, usable_files) in [
        (
            text.replace("**Verification Impact**", "**Unspecified Impact**"),
            true,
        ),
        (
            text.replace("\"code_logic\":false", "\"code_logic\":true")
                .replace("| documentation |", "| unit |"),
            true,
        ),
        (text.replace("| documentation |", "| integration |"), true),
        (text.replace("## Verification Map", "## Other Map"), true),
        (text.replace("**Files**", "**Unspecified Files**"), false),
        (
            text.replace("**Acceptance**", "**Unspecified Acceptance**"),
            true,
        ),
        (
            text.replace("`docs/example.md`", "`docs/example.md`, docs/tool.py"),
            false,
        ),
        (text.replace("`docs/example.md`", "docs/example.md"), false),
        (
            text.replace("`docs/example.md`", "`docs/example.md`, `docs/example.md`"),
            true,
        ),
    ] {
        let (code, receipt) = run_documentation_plan(fixture.path(), &candidate);
        assert_eq!(code, i32::from(!usable_files), "{receipt}");
        assert!(
            section_row(&receipt, "baseline-verification").contains("route: program"),
            "{receipt}"
        );
        let expected = if usable_files { "| pass |" } else { "| fail |" };
        assert!(
            section_row(&receipt, "declared-vs-touched").contains(expected),
            "{receipt}"
        );
    }
}

#[test]
fn canonical_gate_unusable_files_fail_both_refining_scope_rows() {
    let fixture = refining_documentation_fixture();
    let id = tid(1);
    let text = documentation_plan(
        "docs/example.md",
        "cargo test --workspace",
        "cargo test --workspace",
    );
    for candidate in [
        text.replace("  - **Files**: `docs/example.md`\n", ""),
        text.replace("**Files**: `docs/example.md`", "**Files**:"),
        text.replace("**Files**: `docs/example.md`", "**Files**: docs/example.md"),
    ] {
        let (code, receipt) = run_documentation_plan(fixture.path(), &candidate);
        assert_eq!(code, 1, "{receipt}");
        for name in ["declared-vs-touched", "acceptance-scope"] {
            let row = section_row(&receipt, name);
            assert!(row.contains("| fail |"), "{receipt}");
            assert!(
                row.contains(&format!("invalid Files field for {id}")),
                "{receipt}"
            );
        }
    }
}

#[test]
fn canonical_gate_description_spans_stay_out_of_refining_scope_rows() {
    let fixture = refining_documentation_fixture();
    let rows = format!("| {} | grep | check | {} |\n", tpid(1), tid(1));
    // `crates/ghost/src/lib.rs` would demand a cargo selection and fail the
    // grep-only row if either scope row read it.
    let tasks = format!(
        "- [ ] {} - Update content.\n  - **Files**: `docs/example.md`: see `crates/ghost/src/lib.rs`\n  - **Change**: Mentions `crates/other/src/lib.rs`.\n",
        tid(1)
    );
    let (_, receipt) = run_documentation_plan(fixture.path(), &plan(&rows, &tasks));
    for name in ["declared-vs-touched", "acceptance-scope"] {
        assert!(
            section_row(&receipt, name).contains("| pass |"),
            "{receipt}"
        );
    }
}

#[test]
fn canonical_gate_documentation_route_selects_only_plain_parser_paths() {
    let fixture = refining_documentation_fixture();
    let command = "node check.mjs --required";
    let route = |path: &str| {
        let text = documentation_plan("docs/guide.rst", command, command)
            .replace("**Files**: `docs/guide.rst`", &format!("**Files**: {path}"));
        let (_, receipt) = run_documentation_plan(fixture.path(), &text);
        section_row(&receipt, "baseline-verification").to_owned()
    };
    let selected = route("`docs/guide.rst`, `docs/other.rst`");
    assert!(selected.contains("route: documentation"), "{selected}");
    for refused in [
        "`docs/guide.rst`: the guide",
        "`docs/guide.rst`, `docs/guide.rst`",
        "`docs/{guide,other}.rst`",
        "`docs/guide.rst`, `src/outside.rst`",
    ] {
        let row = route(refused);
        assert!(row.contains("route: program"), "{refused}: {row}");
    }
}

#[test]
fn behavior_proof_or_covering_row_preserves_program_verification() {
    let fixture = refining_documentation_fixture();
    let text = documentation_plan(
        "docs/example.md",
        "cargo test --workspace",
        "cargo test --workspace",
    );
    for candidate in [
        format!(
            "{text}| {} | unit | `cargo test --workspace` | exit 0 | IMPLEMENTER | command output |\n",
            tid(1)
        ),
        text.replace(
            "## Review Results",
            &format!(
                "| {} | unit | check behavior | {} |\n\n## Review Results",
                tpid(2), tid(1)
            ),
        ),
        text.replace(
            "## Review Results",
            &format!(
                "| {} | unit | check behavior | {}, invalid |\n\n## Review Results",
                tpid(2), tid(1)
            ),
        ),
    ] {
        let (code, receipt) = run_documentation_plan(fixture.path(), &candidate);
        assert_eq!(code, 0, "{receipt}");
        assert!(
            section_row(&receipt, "baseline-verification").contains("route: program"),
            "{receipt}"
        );
        assert!(!receipt.contains("| baseline-command-"), "{receipt}");
    }
}

#[test]
fn documentation_prefixes_exclude_known_machine_contracts_and_program_paths() {
    let fixture = refining_documentation_fixture();
    for path in [
        "docs/structure/map.ndjson",
        "docs/config.json",
        "docs/tool.py",
        "docs/commands/SKILL.template.md",
        "docs/workflows/coding.md",
        "docs/conventions/task-quality.md",
        "docs/CLAUDE.md",
        "docs/glossary.md",
        "docs-other/guide.rst",
        "docs/../guide.rst",
        "/docs/guide.rst",
        "docs//guide.rst",
    ] {
        let (code, receipt) = run_documentation_plan(
            fixture.path(),
            &documentation_plan(path, "cargo test --workspace", "cargo test --workspace"),
        );
        assert_eq!(code, 0, "{receipt}");
        assert!(
            section_row(&receipt, "baseline-verification").contains("route: program"),
            "{path}: {receipt}"
        );
    }
}

#[test]
fn exact_documentation_scope_and_multiple_commands_keep_the_complete_command_set() {
    let fixture = refining_documentation_fixture();
    git_fixture(fixture.path(), &["checkout", "--quiet", "main"]);
    std::fs::write(
        fixture.path().join(".dev/project.md"),
        documentation_project(
            &["docs/guide.rst"],
            &["node check.mjs --required", "node links.mjs"],
        ),
    )
    .unwrap();
    git_fixture(fixture.path(), &["add", ".dev/project.md"]);
    git_fixture(
        fixture.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "--quiet",
            "-m",
            "configure documentation",
        ],
    );
    git_fixture(fixture.path(), &["checkout", "--quiet", "documentation"]);
    git_fixture(fixture.path(), &["merge", "--quiet", "main"]);
    let text = documentation_plan(
        "docs/guide.rst",
        "node check.mjs --required`, `node links.mjs",
        "node check.mjs --required`, `node links.mjs",
    );
    let (code, receipt) = run_documentation_plan(fixture.path(), &text);
    assert_eq!(code, 0, "{receipt}");
    assert!(
        section_row(&receipt, "baseline-verification").contains("route: documentation"),
        "{receipt}"
    );
    assert!(
        section_row(&receipt, "baseline-command-2").contains("node links.mjs"),
        "{receipt}"
    );
    for candidate in [
        text.replace(
            "node check.mjs --required`, `node links.mjs",
            "node links.mjs`, `node check.mjs --required",
        ),
        text.replace(
            "node check.mjs --required`, `node links.mjs",
            "node check.mjs --required`, `node links.mjs`, `node links.mjs",
        ),
    ] {
        let (code, receipt) = run_documentation_plan(fixture.path(), &candidate);
        assert_eq!(code, 1, "{receipt}");
        assert!(
            section_row(&receipt, "baseline-verification").contains("route: blocked"),
            "{receipt}"
        );
        assert!(!receipt.contains("| baseline-command-"), "{receipt}");
    }
    let (_, receipt) = run_documentation_plan(
        fixture.path(),
        &text.replace("docs/guide.rst", "docs/example.md"),
    );
    assert!(
        section_row(&receipt, "baseline-verification").contains("route: program"),
        "{receipt}"
    );
}

#[test]
fn main_requires_a_trusted_last_good_configuration() {
    let fixture = refining_documentation_fixture();
    git_fixture(fixture.path(), &["checkout", "--quiet", "main"]);
    let text = documentation_plan(
        "docs/guide.rst",
        "node check.mjs --required",
        "node check.mjs --required",
    );
    let (_, receipt) = run_documentation_plan(fixture.path(), &text);
    assert!(
        section_row(&receipt, "baseline-verification").contains("route: program"),
        "{receipt}"
    );
    git_fixture(
        fixture.path(),
        &["update-ref", "refs/gal/last-good", "HEAD"],
    );
    let (code, receipt) = run_documentation_plan(fixture.path(), &text);
    assert_eq!(code, 0, "{receipt}");
    assert!(
        section_row(&receipt, "baseline-verification").contains("route: documentation"),
        "{receipt}"
    );
}

#[test]
fn legacy_and_invalid_documentation_configuration_keep_program_verification() {
    for project in [
        "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test --workspace\"]}\n```".to_string(),
        documentation_project(&["docs/"], &["node check.mjs && echo unsafe"]),
        documentation_project(&["../docs/"], &["node check.mjs --required"]),
        documentation_project(&["docs/", "docs/"], &["node check.mjs --required"]),
    ] {
        let fixture = refining_documentation_fixture();
        std::fs::write(fixture.path().join(".dev/project.md"), project).unwrap();
        let (code, receipt) = run_documentation_plan(fixture.path(), &documentation_plan("docs/guide.rst", "cargo test --workspace", "cargo test --workspace"));
        assert_eq!(code, 0, "{receipt}");
        assert!(section_row(&receipt, "baseline-verification").contains("route: program"), "{receipt}");
    }
}

// A Test Plan row whose `Description` cell carries an unescaped `|` shifts every
// cell after it by one column, so the `Covers` column reads the wrong cell.
// `test-plan-coverage` must resolve the cell, find it names no declared `T-NN`, and fail.
#[test]
fn ef01_unescaped_pipe_shifts_covers_cell_and_fails_coverage() {
    let fixture = repo();
    let row = format!("| {} | grep | check | broken | {} |\n", tpid(1), tid(1));
    let tasks = format!("- [ ] {} - `docs/example.md` update.\n", tid(1));
    let target = write_plan(fixture.path(), "ef01", &plan(&row, &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let row_line = coverage_check(&receipt_text)
        .expect("test-plan-coverage check must be present in the receipt");
    assert!(
        row_line.contains("| fail |"),
        "test-plan-coverage must fail on a Covers cell shifted by an unescaped pipe: {row_line}"
    );
    assert!(
        row_line.contains(&tpid(1)),
        "test-plan-coverage must name the offending row: {row_line}"
    );
}

// A row's `Covers` cell can resolve to a well-formed `T-NN` token that is
// simply never declared in `## Tasks`. The row covers nothing real, and the
// one declared task is left with no covering row at all.
#[test]
fn covers_cell_naming_undeclared_task_fails_coverage_and_leaves_declared_task_uncovered() {
    let fixture = repo();
    let row = format!("| {} | grep | check | {} |\n", tpid(1), tid(9));
    let tasks = format!("- [ ] {} - `docs/example.md` update.\n", tid(1));
    let target = write_plan(fixture.path(), "undeclared-covers", &plan(&row, &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let row_line = coverage_check(&receipt_text)
        .expect("test-plan-coverage check must be present in the receipt");
    assert!(
        row_line.contains("| fail |"),
        "a Covers cell naming an undeclared task must fail: {row_line}"
    );
    assert!(
        row_line.contains(&tid(1)),
        "the uncovered declared task must be named: {row_line}"
    );
}

// Two rows both cover the first task and none covers the second, so the
// second declared task has zero covering rows. Matching `TP-NN` identifiers
// alone must not satisfy coverage, and the receipt carries no
// `task-test-pairing` row.
#[test]
fn uncovered_task_fails_coverage_and_receipt_has_no_pairing_row() {
    let fixture = repo();
    let rows = format!(
        "| {} | grep | check | {} |\n| {} | grep | check | {} |\n",
        tpid(1),
        tid(1),
        tpid(2),
        tid(1)
    );
    let tasks = format!(
        "- [ ] {} - `docs/example.md` update.\n- [ ] {} - `docs/example.md` update.\n",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), "suffix-only", &plan(&rows, &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    assert!(
        !receipt_text.contains("task-test-pairing"),
        "receipt must not carry a task-test-pairing row: {receipt_text}"
    );
    let row_line = coverage_check(&receipt_text)
        .expect("test-plan-coverage check must be present in the receipt");
    assert!(
        row_line.contains("| fail |"),
        "test-plan-coverage must fail when a declared task has no covering row: {row_line}"
    );
    assert!(
        row_line.contains(&tid(2)),
        "the uncovered declared task must be named: {row_line}"
    );
}

#[test]
fn one_row_covering_several_tasks_passes_coverage() {
    let fixture = repo();
    let rows = format!("| {} | grep | check | {}, {} |\n", tpid(7), tid(1), tid(2));
    let tasks = format!(
        "- [ ] {} - `docs/example.md` update.\n  - **Risk**: none\n  - **Files**: `docs/example.md`\n- [ ] {} - `docs/glossary.md` update.\n  - **Risk**: none\n  - **Files**: `docs/glossary.md`\n",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), "multi-cover", &plan(&rows, &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let row_line = coverage_check(&receipt_text)
        .expect("test-plan-coverage check must be present in the receipt");
    assert!(row_line.contains("| pass |"), "must pass: {row_line}");
    assert!(
        !receipt_text.contains("task-test-pairing"),
        "receipt must not carry a task-test-pairing row: {receipt_text}"
    );
    assert_eq!(code, 0, "{receipt_text}");
}

fn manual_limit_line(name: &str, rows: &str) -> String {
    let fixture = repo();
    let tasks = format!(
        "- [ ] {} - `docs/example.md` update.\n- [ ] {} - `docs/glossary.md` update.\n",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), name, &plan(rows, &tasks));
    let receipt_path = fixture.path().join("receipt.md");
    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);
    receipt_text
        .lines()
        .find(|line| line.starts_with("| manual-limit |"))
        .expect("manual-limit row must be present")
        .to_string()
}

#[test]
fn two_manual_rows_fail_manual_limit() {
    let rows = format!(
        "| {} | manual | Why manual: a | {} |\n| {} | manual | Why manual: b | {} |\n",
        tpid(1),
        tid(1),
        tpid(2),
        tid(2)
    );
    let line = manual_limit_line("two-manual", &rows);
    assert!(line.contains("| fail |"), "must fail: {line}");
}

#[test]
fn manual_row_without_reason_fails_manual_limit() {
    let rows = format!(
        "| {} | manual | check | {} |\n| {} | grep | check | {} |\n",
        tpid(1),
        tid(1),
        tpid(2),
        tid(2)
    );
    let line = manual_limit_line("no-reason", &rows);
    assert!(line.contains("| fail |"), "must fail: {line}");
    assert!(line.contains(&tpid(1)), "must name the row: {line}");
}

#[test]
fn manual_row_with_empty_reason_fails_manual_limit() {
    let rows = format!(
        "| {} | manual | Why manual:   | {} |\n| {} | grep | check | {} |\n",
        tpid(1),
        tid(1),
        tpid(2),
        tid(2)
    );
    let line = manual_limit_line("empty-reason", &rows);
    assert!(line.contains("| fail |"), "must fail: {line}");
}

#[test]
fn single_manual_row_with_reason_passes_manual_limit() {
    let rows = format!(
        "| {} | manual | Run probe. Why manual: no harness fits | {} |\n| {} | grep | check | {} |\n",
        tpid(1),
        tid(1),
        tpid(2),
        tid(2)
    );
    let line = manual_limit_line("one-manual", &rows);
    assert!(line.contains("| pass |"), "must pass: {line}");
}

// Happy path: every row's Covers cell resolves to a declared task, and
// every declared task has at least one covering row.
#[test]
fn every_row_and_task_resolved_passes_coverage() {
    let fixture = repo();
    let rows = format!(
        "| {} | grep | check | {} |\n| {} | grep | check | {} |\n",
        tpid(1),
        tid(1),
        tpid(2),
        tid(2)
    );
    let tasks = format!(
        "- [ ] {} - `docs/example.md` update.\n  - **Risk**: none\n  - **Files**: `docs/example.md`\n- [ ] {} - `docs/glossary.md` update.\n  - **Risk**: none\n  - **Files**: `docs/glossary.md`\n",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), "clean", &plan(&rows, &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let row_line = coverage_check(&receipt_text)
        .expect("test-plan-coverage check must be present in the receipt");
    assert!(
        row_line.contains("| pass |"),
        "fully resolved row/task coverage must pass: {row_line}"
    );
    assert_eq!(
        code, 0,
        "a plan with resolved coverage and no other violations should pass overall: {receipt_text}"
    );
}

fn split_check(receipt: &str) -> Option<&str> {
    receipt
        .lines()
        .find(|line| line.starts_with("| translation-split |"))
}

fn split_rows() -> String {
    format!(
        "| {} | grep | check | {} |\n| {} | grep | check | {} |\n",
        tpid(1),
        tid(1),
        tpid(2),
        tid(2)
    )
}

// A document and one of its language variants edited by two different tasks
// is a translation split: the receipt must name the key and both task IDs.
#[test]
fn translation_split_fails_when_two_tasks_share_a_document_key() {
    let fixture = repo();
    let tasks = format!(
        "- [ ] {} - `docs/workflows.md` update.\n- [ ] {} - `docs/i18n/ja/workflows.ja.md` update.\n",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), "split", &plan(&split_rows(), &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let line = split_check(&receipt_text).expect("translation-split row must be present");
    assert!(line.contains("| fail |"), "must fail: {line}");
    assert!(line.contains("workflows"), "must name the key: {line}");
    assert!(
        line.contains(&tid(1)) && line.contains(&tid(2)),
        "must name both task IDs: {line}"
    );
}

#[test]
fn translation_split_fails_when_two_tasks_name_the_identical_path() {
    let fixture = repo();
    let tasks = format!(
        "- [ ] {} - `docs/workflows.md` update.
- [ ] {} - `docs/workflows.md` update.
",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), "identical", &plan(&split_rows(), &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let line = split_check(&receipt_text).expect("translation-split row must be present");
    assert!(line.contains("| fail |"), "must fail: {line}");
    assert!(
        line.contains("workflows") && line.contains(&tid(1)) && line.contains(&tid(2)),
        "must name the key and both task IDs: {line}"
    );
}

#[test]
fn translation_split_passes_when_one_task_references_both_variants() {
    let fixture = repo();
    let rows = format!("| {} | grep | check | {} |\n", tpid(1), tid(1));
    let tasks = format!(
        "- [ ] {} - `docs/workflows.md` and `docs/i18n/ja/workflows.ja.md` update.\n",
        tid(1)
    );
    let target = write_plan(fixture.path(), "joined", &plan(&rows, &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let line = split_check(&receipt_text).expect("translation-split row must be present");
    assert!(line.contains("| pass |"), "must pass: {line}");
}

#[test]
fn translation_split_matches_root_readme_with_localized_readme() {
    let fixture = repo();
    let tasks = format!(
        "- [ ] {} - `README.md` update.\n- [ ] {} - `docs/i18n/zh-Hant/README.zh-Hant.md` update.\n",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), "readme", &plan(&split_rows(), &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let line = split_check(&receipt_text).expect("translation-split row must be present");
    assert!(
        line.contains("| fail |") && line.contains("README"),
        "{line}"
    );
}

// Paths outside the doc convention never match, so unrelated files in two
// tasks do not trip the check.
#[test]
fn translation_split_ignores_paths_outside_the_convention() {
    let fixture = repo();
    let tasks = format!(
        "- [ ] {} - `docs/example.md` update.\n- [ ] {} - `docs/other/example.md` update.\n",
        tid(1),
        tid(2)
    );
    let target = write_plan(fixture.path(), "outside", &plan(&split_rows(), &tasks));
    let receipt_path = fixture.path().join("receipt.md");

    let (_code, receipt_text) = run(fixture.path(), &target, &receipt_path);

    let line = split_check(&receipt_text).expect("translation-split row must be present");
    assert!(line.contains("| pass |"), "must pass: {line}");
}

// `owner-acceptance` and `preconditions` receipt rows. A missing section
// passes. A present section fails with the offending ID and column named.
fn section_row<'a>(receipt: &'a str, name: &str) -> &'a str {
    receipt
        .lines()
        .find(|line| line.starts_with(&format!("| {name} |")))
        .unwrap_or_else(|| panic!("{name} row must be present in the receipt"))
}

fn run_with_sections(sections: &str) -> String {
    let fixture = repo();
    let rows = format!("| {} | grep | check | {} |\n", tpid(1), tid(1));
    let tasks = format!("- [ ] {} - `docs/example.md` update.\n", tid(1));
    let text = format!("{}\n{sections}\n", plan(&rows, &tasks));
    let target = write_plan(fixture.path(), "sections", &text);
    let receipt_path = fixture.path().join("receipt.md");
    run(fixture.path(), &target, &receipt_path).1
}

const OA_HEADER: &str = "## Owner Acceptance\n| ID | What to check | Expected result | Pass/fail rule | Why not automated |\n| --- | --- | --- | --- | --- |\n";
const PC_HEADER: &str = "## Preconditions\n| ID | Requirement | Check command | Expected result | How to satisfy |\n| --- | --- | --- | --- | --- |\n";

fn oa_row(id: &str, what: &str, expected: &str) -> String {
    format!("| {id} | {what} | {expected} | Window shows it | Needs eyes |\n")
}

#[test]
fn owner_acceptance_missing_sections_pass() {
    let receipt = run_with_sections("");
    assert!(section_row(&receipt, "owner-acceptance").contains("| pass |"));
    assert!(section_row(&receipt, "preconditions").contains("| pass |"));
}

#[test]
fn owner_acceptance_valid_tables_pass() {
    let sections = format!(
        "{OA_HEADER}{}{PC_HEADER}| PC-01 | Tool installed | `tool --version` | prints 1.0 | Install the tool |\n",
        oa_row("OA-01", "Open `docs/example.md`", "Page renders")
    );
    let receipt = run_with_sections(&sections);
    assert!(
        section_row(&receipt, "owner-acceptance").contains("| pass |"),
        "{receipt}"
    );
    assert!(
        section_row(&receipt, "preconditions").contains("| pass |"),
        "{receipt}"
    );
}

#[test]
fn owner_acceptance_bad_cells_fail_with_offending_id() {
    let long = "x".repeat(201);
    let cases = [
        oa_row("OA-01", "Open `docs/example.md`", ""),
        oa_row("OA-01", "Open `docs/example.md`", "TBD"),
        oa_row("OA-01", "Open `docs/example.md`", "<path>"),
        oa_row("OA-01", "Open `docs/example.md`", &long),
        oa_row("OA-01", "Open the example page", "Page renders"),
    ];
    for row in cases {
        let receipt = run_with_sections(&format!("{OA_HEADER}{row}"));
        let line = section_row(&receipt, "owner-acceptance");
        assert!(
            line.contains("| fail |") && line.contains("OA-01"),
            "{row}: {line}"
        );
    }
}

#[test]
fn owner_acceptance_backticked_text_is_not_counted_toward_length() {
    let cell = format!("{} `{}`", "a".repeat(40), "c".repeat(260));
    let receipt = run_with_sections(&format!(
        "{OA_HEADER}{}",
        oa_row("OA-01", "Open `docs/example.md`", &cell)
    ));
    assert!(
        section_row(&receipt, "owner-acceptance").contains("| pass |"),
        "{receipt}"
    );
}

#[test]
fn owner_acceptance_fourth_item_fails() {
    let rows: String = (1..=4)
        .map(|n| {
            oa_row(
                &format!("OA-{n:02}"),
                "Open `docs/example.md`",
                "Page renders",
            )
        })
        .collect();
    let receipt = run_with_sections(&format!("{OA_HEADER}{rows}"));
    let line = section_row(&receipt, "owner-acceptance");
    assert!(
        line.contains("| fail |") && line.contains("OA-04"),
        "{line}"
    );
}

#[test]
fn owner_acceptance_missing_column_and_malformed_id_fail() {
    let no_column = "## Owner Acceptance\n| ID | What to check | Expected result | Pass/fail rule |\n| --- | --- | --- | --- |\n| OA-01 | `a` | b | c |\n";
    let receipt = run_with_sections(no_column);
    let line = section_row(&receipt, "owner-acceptance");
    assert!(
        line.contains("| fail |") && line.contains("Why not automated"),
        "{line}"
    );

    let receipt = run_with_sections(&format!(
        "{OA_HEADER}{}",
        oa_row("OA-1", "Open `docs/example.md`", "Page renders")
    ));
    let line = section_row(&receipt, "owner-acceptance");
    assert!(line.contains("| fail |") && line.contains("OA-1"), "{line}");
}

#[test]
fn owner_acceptance_precondition_check_command_needs_backticks() {
    let receipt = run_with_sections(&format!(
        "{PC_HEADER}| PC-01 | Tool installed | tool --version | prints 1.0 | Install it |\n"
    ));
    let line = section_row(&receipt, "preconditions");
    assert!(
        line.contains("| fail |") && line.contains("PC-01") && line.contains("Check command"),
        "{line}"
    );

    let receipt = run_with_sections(&format!(
        "{PC_HEADER}| PC-1 | Tool installed | `tool` | prints 1.0 | Install it |\n"
    ));
    assert!(
        section_row(&receipt, "preconditions").contains("| fail |"),
        "{receipt}"
    );
}

#[test]
fn owner_acceptance_and_preconditions_reject_angle_placeholders_inside_commands() {
    let receipt = run_with_sections(&format!(
        "{OA_HEADER}{}\n{PC_HEADER}| PC-01 | File exists | `cat <path>` | contents print | Create the file |\n",
        oa_row("OA-01", "Run `cat <path>`", "Contents print")
    ));
    let owner = section_row(&receipt, "owner-acceptance");
    assert!(
        owner.contains("| fail |") && owner.contains("OA-01") && owner.contains("`What to check`"),
        "owner-acceptance must reject the placeholder and name its cell: {owner}"
    );
    let precondition = section_row(&receipt, "preconditions");
    assert!(
        precondition.contains("| fail |")
            && precondition.contains("PC-01")
            && precondition.contains("`Check command`"),
        "preconditions must reject the placeholder and name its cell: {precondition}"
    );
}

#[test]
fn preconditions_concrete_backticked_command_passes() {
    let receipt = run_with_sections(&format!(
        "{PC_HEADER}| PC-01 | Tool installed | `tool --version` | prints 1.0 | Install the tool |\n"
    ));
    assert!(
        section_row(&receipt, "preconditions").contains("| pass |"),
        "{receipt}"
    );
}

fn rust_acceptance_plan_for(source: &str, command: &str) -> String {
    format!(
        "# Plan\n\n## Test Plan\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {} | unit | check | {} |\n\n## Review Results\n### Engineering Review\nCLEAR\n\n<!-- ENG_REVIEW: CLEAR -->\n\n## Tasks\n- [ ] {} — update Rust source.\n  - **Risk**: none\n  - **Files**: `{source}`\n  - **Acceptance**: `{command}`\n",
        tpid(1),
        tid(1),
        tid(1)
    )
}

fn rust_acceptance_plan(command: &str) -> String {
    rust_acceptance_plan_for("crates/fixture/src/lib.rs", command)
}

fn rust_fixture() -> TempDir {
    let fixture = repo();
    std::fs::write(
        fixture.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/fixture\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let package = fixture.path().join("crates/fixture");
    std::fs::create_dir_all(package.join("src")).unwrap();
    std::fs::create_dir_all(package.join("tests")).unwrap();
    std::fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"fixture-pkg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        package.join("src/lib.rs"),
        "#[cfg(test)]\nmod tests { #[test] fn unit_probe() {} }\n",
    )
    .unwrap();
    std::fs::write(
        package.join("src/main.rs"),
        "fn main() {}\n#[cfg(test)] mod tests { #[test] fn binary_probe() {} }\n",
    )
    .unwrap();
    std::fs::write(
        package.join("tests/integration.rs"),
        "#[test] fn integration_probe() {}\n",
    )
    .unwrap();
    fixture
}

fn acceptance_row(receipt: &str) -> &str {
    receipt
        .lines()
        .find(|line| line.starts_with("| acceptance-scope |"))
        .expect("acceptance-scope check must be present")
}

#[test]
fn rust_acceptance_scope_traces_a_planned_child_through_its_declared_parent() {
    let fixture = rust_fixture();
    let package = fixture.path().join("crates/fixture");
    std::fs::create_dir_all(package.join("src/report")).unwrap();
    std::fs::write(package.join("src/lib.rs"), "pub mod report;\n").unwrap();
    std::fs::write(package.join("src/report/mod.rs"), "pub fn probe() {}\n").unwrap();
    std::fs::write(
        package.join("tests/integration.rs"),
        "#[test] fn integration_probe() { fixture_pkg::report::probe(); }\n",
    )
    .unwrap();

    let receipt_path = fixture.path().join("receipt.md");
    for (command, declared_parent, passes) in [
        (
            "--test integration integration_probe -- --exact",
            true,
            true,
        ),
        (
            "--test integration integration_probe -- --exact",
            false,
            false,
        ),
        ("--bins", true, false),
    ] {
        let mut plan = rust_acceptance_plan_for(
            "crates/fixture/src/report/planned.rs",
            &format!("cargo test -p fixture-pkg {command}"),
        )
        .replace("| unit |", "| integration |");
        if declared_parent {
            plan = plan.replace(
                "`crates/fixture/src/report/planned.rs`",
                "`crates/fixture/src/report/planned.rs`, `crates/fixture/src/report/mod.rs`",
            );
        }
        let target = write_plan(fixture.path(), "planned-module-acceptance", &plan);
        let (_, receipt) = run(fixture.path(), &target, &receipt_path);
        let row = acceptance_row(&receipt);
        assert_eq!(row.contains("| pass |"), passes, "{command}: {row}");
    }
}

#[test]
fn rust_acceptance_scope_rechecks_pending_tasks_only() {
    let fixture = rust_fixture();
    let legacy = rust_acceptance_plan("cargo test -p fixture-pkg --test integration");
    let completed = legacy.replace("- [ ]", "- [x]");
    let receipt_path = fixture.path().join("receipt.md");

    let target = write_plan(fixture.path(), "completed-acceptance", &completed);
    let (_, receipt) = run(fixture.path(), &target, &receipt_path);
    assert!(acceptance_row(&receipt).contains("| pass |"), "{receipt}");
    assert!(
        receipt.contains("| test-plan-coverage | pass |"),
        "{receipt}"
    );

    let target = write_plan(fixture.path(), "pending-acceptance", &legacy);
    let (_, receipt) = run(fixture.path(), &target, &receipt_path);
    let row = acceptance_row(&receipt);
    assert!(
        row.contains("| fail |") && row.contains("missing its unit-test run"),
        "{row}"
    );
}

#[test]
fn rust_acceptance_scope_requires_unit_coverage_and_rejects_narrowing_flags() {
    let cases = [
        (
            "cargo test -p fixture-pkg --test integration",
            true,
            "missing its unit-test run",
        ),
        ("cargo test -p fixture-pkg", false, ""),
        ("cargo test --package fixture-pkg", false, ""),
        ("cargo test --package=fixture-pkg", false, ""),
        ("cargo test --workspace", false, ""),
        (
            "cargo test --workspace --exclude fixture-pkg",
            true,
            "selecting package",
        ),
        ("cargo test -p fixture-pkg --lib", false, ""),
        (
            "cargo test -p fixture-pkg --bins",
            true,
            "selecting package",
        ),
        (
            "cargo test -p fixture-pkg --no-run",
            true,
            "selecting package",
        ),
        ("cargo test -p fixture-pkg -- --ignored", false, ""),
        ("cargo test -p fixture-pkg -- --skip unit_probe", false, ""),
    ];
    for (index, (command, should_fail, expected)) in cases.iter().enumerate() {
        let fixture = rust_fixture();
        let target = write_plan(
            fixture.path(),
            &format!("acceptance-{index}"),
            &rust_acceptance_plan(command),
        );
        let receipt_path = fixture.path().join("receipt.md");
        let (_, receipt) = run(fixture.path(), &target, &receipt_path);
        let row = acceptance_row(&receipt);
        assert_eq!(row.contains("| fail |"), *should_fail, "{row}");
        assert!(row.contains(expected), "expected {expected:?} in {row}");
    }
}

#[test]
fn rust_acceptance_scope_handles_new_sources_and_unknown_wrappers_conservatively() {
    let fixture = rust_fixture();
    let target = write_plan(
        fixture.path(),
        "new-source",
        &rust_acceptance_plan_for(
            "crates/fixture/src/new_module.rs",
            "cargo test -p fixture-pkg --test integration",
        ),
    );
    let receipt_path = fixture.path().join("receipt.md");
    let (_, receipt) = run(fixture.path(), &target, &receipt_path);
    let row = acceptance_row(&receipt);
    assert!(row.contains("| fail |") && row.contains(&tid(1)), "{row}");
    assert!(row.contains("crates/fixture/src/new_module.rs"), "{row}");
    assert!(row.contains("missing its unit-test run"), "{row}");

    let marker = fixture.path().join("should-not-run");
    let command = format!(
        "powershell -Command \"Set-Content '{}' touched; cargo test -p fixture-pkg\"",
        marker.display()
    );
    let target = write_plan(
        fixture.path(),
        "unknown-wrapper",
        &rust_acceptance_plan(&command),
    );
    let (_, receipt) = run(fixture.path(), &target, &receipt_path);
    let row = acceptance_row(&receipt);
    assert!(row.contains("| fail |") && row.contains(&tid(1)), "{row}");
    assert!(row.contains("crates/fixture/src/lib.rs"), "{row}");
    assert!(!marker.exists(), "acceptance command must not execute");
}

#[test]
fn rust_acceptance_scope_fails_when_source_has_no_resolvable_package() {
    let fixture = rust_fixture();
    let target = write_plan(
        fixture.path(),
        "missing-package",
        &rust_acceptance_plan_for("crates/other/src/lib.rs", "cargo test --workspace"),
    );
    let receipt_path = fixture.path().join("receipt.md");
    let (_, receipt) = run(fixture.path(), &target, &receipt_path);
    let row = acceptance_row(&receipt);
    assert!(row.contains("| fail |") && row.contains(&tid(1)), "{row}");
    assert!(row.contains("crates/other/src/lib.rs"), "{row}");
    assert!(row.contains("no enclosing Cargo package/manifest"), "{row}");
}

#[test]
fn rust_acceptance_scope_reports_task_and_source_when_metadata_cannot_resolve_manifest() {
    let fixture = rust_fixture();
    std::fs::remove_file(fixture.path().join("crates/fixture/Cargo.toml")).unwrap();
    let target = write_plan(
        fixture.path(),
        "missing-manifest",
        &rust_acceptance_plan("cargo test --workspace"),
    );
    let receipt_path = fixture.path().join("receipt.md");
    let (_, receipt) = run(fixture.path(), &target, &receipt_path);
    let row = acceptance_row(&receipt);
    assert!(row.contains("| fail |") && row.contains(&tid(1)), "{row}");
    assert!(row.contains("crates/fixture/src/lib.rs"), "{row}");
    assert!(
        row.contains("package and unit-test scope unresolved"),
        "{row}"
    );
    assert!(row.contains("cargo metadata failed"), "{row}");
}

#[test]
fn rust_acceptance_scope_uses_workspace_metadata_package_name() {
    let fixture = rust_fixture();
    let target = write_plan(
        fixture.path(),
        "metadata-package-name",
        &rust_acceptance_plan("cargo test --workspace"),
    );
    let receipt_path = fixture.path().join("receipt.md");
    let (code, receipt) = run(fixture.path(), &target, &receipt_path);
    assert!(acceptance_row(&receipt).contains("| pass |"), "{receipt}");
    assert_eq!(code, 0, "{receipt}");
}

#[test]
fn rust_acceptance_scope_allows_direct_bin_root_selection() {
    let fixture = rust_fixture();
    let target = write_plan(
        fixture.path(),
        "metadata-bin-root",
        &rust_acceptance_plan_for(
            "crates/fixture/src/main.rs",
            "cargo test -p fixture-pkg --bins",
        ),
    );
    let receipt_path = fixture.path().join("receipt.md");
    let (code, receipt) = run(fixture.path(), &target, &receipt_path);
    assert!(acceptance_row(&receipt).contains("| pass |"), "{receipt}");
    assert_eq!(code, 0, "{receipt}");
}

#[test]
fn rust_acceptance_scope_checks_selected_bin_module_unit_tests() {
    let fixture = rust_fixture();
    let package = fixture.path().join("crates/fixture");
    std::fs::remove_file(package.join("src/lib.rs")).unwrap();
    std::fs::create_dir_all(package.join("src/commands")).unwrap();
    std::fs::write(package.join("src/main.rs"), "mod commands;\nfn main() {}\n").unwrap();
    std::fs::write(package.join("src/commands/mod.rs"), "mod x;\n").unwrap();
    std::fs::write(
        package.join("src/commands/x.rs"),
        "#[cfg(test)] mod tests { #[test] fn unit_probe() {} }\n",
    )
    .unwrap();

    for (command, passes) in [
        ("cargo test -p fixture-pkg --bins", true),
        ("cargo test -p fixture-pkg --test integration", false),
        ("cargo test -p fixture-pkg", true),
        ("cargo test -p fixture-pkg --lib", false),
    ] {
        let target = write_plan(
            fixture.path(),
            "bin-module",
            &rust_acceptance_plan_for("crates/fixture/src/commands/x.rs", command),
        );
        let (_, receipt) = run(fixture.path(), &target, &fixture.path().join("receipt.md"));
        let row = acceptance_row(&receipt);
        assert_eq!(row.contains("| pass |"), passes, "{command}: {row}");
    }
}

#[test]
fn cargo_acceptance_rejects_invalid_groups_and_accepts_complete_scopes() {
    let cases = [
        (
            "cargo test -p fixture-pkg -p other --locked --no-fail-fast",
            true,
        ),
        ("rtk cargo test --all --all-targets --offline", false),
        ("cargo test --workspace --lib --bins", false),
        ("cargo test --workspace --unknown", true),
        ("cargo test -p", true),
        ("cargo test --workspace -p fixture-pkg", true),
        ("cargo test -p fixture-pkg --test", true),
        ("cargo test -p fixture-pkg filter", false),
        ("cargo test -p fixture-pkg && echo unsafe", true),
        ("cargo test -p fixture-pkg --doc --lib", true),
        ("cargo test -p fixture-pkg --test integration", true),
        (
            "cargo test -p fixture-pkg --locked ` and `cargo test --workspace --bogus",
            true,
        ),
    ];
    for (index, (command, should_fail)) in cases.iter().enumerate() {
        let fixture = rust_fixture();
        let target = write_plan(
            fixture.path(),
            &format!("cargo-grammar-{index}"),
            &rust_acceptance_plan(command),
        );
        let (_, receipt) = run(fixture.path(), &target, &fixture.path().join("receipt.md"));
        let row = acceptance_row(&receipt);
        assert_eq!(row.contains("| fail |"), *should_fail, "{command}: {row}");
    }
}

#[test]
fn bounded_selection_follows_nested_modules_and_rejects_other_targets() {
    let fixture = rust_fixture();
    let package = fixture.path().join("crates/fixture");
    std::fs::create_dir_all(package.join("src/nested")).unwrap();
    std::fs::write(package.join("src/lib.rs"), "pub mod nested;").unwrap();
    std::fs::write(package.join("src/nested/mod.rs"), "pub mod logic;").unwrap();
    std::fs::write(
        package.join("src/nested/logic.rs"),
        "#[cfg(test)] mod tests { #[test] fn selected() {} }",
    )
    .unwrap();
    for (index, command, pass) in [
        (
            0,
            "cargo test -p fixture-pkg --lib nested::logic::tests::selected -- --exact",
            true,
        ),
        (
            1,
            "cargo test -p fixture-pkg --bin fixture-pkg selected -- --exact",
            false,
        ),
        (
            2,
            "cargo test -p fixture-pkg --test integration selected -- --exact",
            false,
        ),
        (
            3,
            "cargo test -p fixture-pkg --lib selected -- --unknown",
            false,
        ),
    ] {
        let target = write_plan(
            fixture.path(),
            &format!("bounded-{index}"),
            &rust_acceptance_plan_for("crates/fixture/src/nested/logic.rs", command),
        );
        let (_, receipt) = run(
            fixture.path(),
            &target,
            &fixture.path().join(format!("receipt-{index}.md")),
        );
        assert_eq!(
            acceptance_row(&receipt).contains("| pass |"),
            pass,
            "{receipt}"
        );
    }
}

#[test]
fn bounded_baseline_selection_does_not_include_final_acceptance() {
    let fixture = rust_fixture();
    let plan = rust_acceptance_plan("cargo test -p fixture-pkg --lib final_case -- --exact")
        .replace("  - **Acceptance**:", "  - **Baseline**: rtk cargo test -p fixture-pkg --lib base_case -- --exact\n  - **Acceptance**:");
    let target = write_plan(fixture.path(), "baseline-role", &plan);
    let (_, receipt) = run(fixture.path(), &target, &fixture.path().join("receipt.md"));
    let commands: Vec<_> = receipt
        .lines()
        .filter(|line| line.starts_with("| baseline-command-"))
        .collect();
    assert_eq!(commands.len(), 1, "{receipt}");
    assert!(commands[0].contains("base_case"));
    assert!(!commands[0].contains("final_case"));
}

#[test]
fn bounded_selection_ignores_fake_modules_and_resolves_inline_and_crate_roots() {
    let fixture = rust_fixture();
    let package = fixture.path().join("crates/fixture");
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(package.join("Cargo.toml"))
        .unwrap()
        .write_all(b"\n[[test]]\nname = \"custom\"\npath = \"src/driver.rs\"\n")
        .unwrap();
    std::fs::create_dir_all(package.join("src/outer")).unwrap();
    std::fs::write(
        package.join("src/lib.rs"),
        "mod outer { pub mod actual; }\n// mod fake;\n#[cfg(any())] mod fake;\nmacro_rules! unused { () => { mod fake; } }\nconst TEXT: &str = r#\"mod fake;\"#;",
    )
    .unwrap();
    std::fs::write(package.join("src/outer/actual.rs"), "pub fn value() {}").unwrap();
    std::fs::write(package.join("src/fake.rs"), "pub fn value() {}").unwrap();
    std::fs::write(
        package.join("src/driver.rs"),
        "mod support; #[test] fn case() {}",
    )
    .unwrap();
    std::fs::write(package.join("src/support.rs"), "pub fn value() {}").unwrap();
    for (index, path, command, pass) in [
        (
            0,
            "crates/fixture/src/outer/actual.rs",
            "cargo test -p fixture-pkg --lib case -- --exact",
            true,
        ),
        (
            1,
            "crates/fixture/src/fake.rs",
            "cargo test -p fixture-pkg --lib case -- --exact",
            false,
        ),
        (
            2,
            "crates/fixture/src/support.rs",
            "cargo test -p fixture-pkg --test custom case -- --exact",
            true,
        ),
    ] {
        let target = write_plan(
            fixture.path(),
            &format!("lexical-{index}"),
            &rust_acceptance_plan_for(path, command),
        );
        let (_, receipt) = run(
            fixture.path(),
            &target,
            &fixture.path().join(format!("receipt-{index}.md")),
        );
        assert_eq!(
            acceptance_row(&receipt).contains("| pass |"),
            pass,
            "{receipt}"
        );
    }
}
