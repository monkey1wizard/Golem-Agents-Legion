//! `cargo test -p gal-cli --test quickfix_check_cli`
//!
//! Real-binary coverage for `gal quickfix-check`: scope limits, Protected Path
//! reporting, dependency-file checks, check-command execution against the committed
//! `.dev/project.md`, the empty-change `not-run` result, whitespace-insensitive
//! line counting, and the `quickfix` configuration key. Cargo workspace fixtures
//! cover the test commands that run through the test engine.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

#[path = "common/mod.rs"]
mod common;

const PASSING_COMMAND: &str = "git --version";

struct Fixture {
    repo: TempDir,
    home: TempDir,
}

impl Fixture {
    fn receipt_path(&self) -> PathBuf {
        self.home.path().join("quickfix.receipt.md")
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.repo.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn write_config(&self, json: &str) {
        let dir = self.home.path().join(".gal").join("config");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.json"), json).unwrap();
    }

    fn run(&self) -> Output {
        common::gal_command!("quickfix-check")
            .current_dir(self.repo.path())
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("CARGO_HOME", qc_tool_home("CARGO_HOME", ".cargo"))
            .env("RUSTUP_HOME", qc_tool_home("RUSTUP_HOME", ".rustup"))
            .env("LAUNCH_LOG", self.home.path().join("launch.log"))
            .env_remove("GAL_FINALIZE_FULL_SUITE")
            .arg("--receipt")
            .arg(self.receipt_path())
            .output()
            .unwrap()
    }

    fn receipt(&self) -> String {
        fs::read_to_string(self.receipt_path()).unwrap()
    }
}

/// The tool directory of the account that runs the tests, which a fixture home hides.
fn qc_tool_home(variable: &str, directory: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .unwrap();
            PathBuf::from(home).join(directory)
        })
}

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn project_md(command: &str) -> String {
    format!(
        "## Tech Stack\n<!-- gal:authoritative-check -->\n```json\n{{\n  \"command\": [\"{command}\"]\n}}\n```\n\n## Protected Paths\n\n- `plugins/gal-core/conventions/` — workflow semantics\n"
    )
}

fn numbered_lines(count: usize) -> String {
    (1..=count).map(|n| format!("line {n}\n")).collect()
}

fn fixture_with_command(command: &str) -> Fixture {
    let fixture = Fixture {
        repo: tempfile::tempdir().unwrap(),
        home: tempfile::tempdir().unwrap(),
    };
    let repo = fixture.repo.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "t@t"]);
    git(repo, &["config", "user.name", "t"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    fixture.write(".dev/project.md", &project_md(command));
    fixture.write("wide.txt", &numbered_lines(80));
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fixture.write(name, &numbered_lines(30));
    }
    fixture.write("plugins/gal-core/conventions/rule.md", "one\ntwo\n");
    fixture.write("Cargo.lock", "# lock\n");
    fixture.write("web/package-lock.json", "{}\n");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "fixture"]);
    fixture
}

fn fixture() -> Fixture {
    fixture_with_command(PASSING_COMMAND)
}

fn append_lines(fixture: &Fixture, name: &str, count: usize) {
    let path = fixture.repo.path().join(name);
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str(&numbered_lines(count));
    fs::write(path, text).unwrap();
}

#[test]
fn small_diff_with_passing_check_passes() {
    let fixture = fixture();
    append_lines(&fixture, "a.txt", 10);
    append_lines(&fixture, "b.txt", 10);

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: pass"), "{receipt}");
    assert!(receipt.contains("files: 2"), "{receipt}");
    assert!(receipt.contains("lines: 20"), "{receipt}");
    assert!(receipt.contains(PASSING_COMMAND), "{receipt}");
    assert!(
        receipt.contains("| protected-paths | pass | — | no Protected Path(s) touched |"),
        "{receipt}"
    );
}

#[test]
fn file_count_over_limit_fails_with_scope_reason() {
    let fixture = fixture();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        append_lines(&fixture, name, 1);
    }

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: fail"), "{receipt}");
    assert!(
        receipt.contains("scope exceeded: 4 file(s) changed, limit 3"),
        "{receipt}"
    );
}

#[test]
fn deleted_and_untracked_files_count_toward_the_file_limit() {
    let fixture = fixture();
    fs::remove_file(fixture.repo.path().join("a.txt")).unwrap();
    append_lines(&fixture, "b.txt", 1);
    fixture.write("new-one.txt", "x\n");
    fixture.write("new-two.txt", "y\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(receipt.contains("files: 4"), "{receipt}");
    assert!(receipt.contains("scope exceeded"), "{receipt}");
}

#[test]
fn configured_limit_overrides_the_default() {
    let fixture = fixture();
    fixture.write_config(r#"{"quickfix":{"maxFiles":4}}"#);
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        append_lines(&fixture, name, 1);
    }

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: pass"), "{receipt}");
    assert!(receipt.contains("maxFiles=4"), "{receipt}");
}

#[test]
fn line_count_over_limit_fails() {
    let fixture = fixture();
    append_lines(&fixture, "a.txt", 51);

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(
        receipt.contains("scope exceeded: 51 line(s) changed, limit 50"),
        "{receipt}"
    );
}

#[test]
fn protected_paths_are_reported_and_checks_run() {
    let fixture = fixture();
    append_lines(&fixture, "plugins/gal-core/conventions/rule.md", 1);
    fixture.write("plugins/gal-core/conventions-x/a.md", "sibling\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: pass"), "{receipt}");
    assert!(
        receipt.contains("| protected-paths | pass | — | Protected Path(s) touched (arch-review required): plugins/gal-core/conventions/rule.md |"),
        "{receipt}"
    );
    assert!(!receipt.contains("conventions-x"), "{receipt}");
    assert!(
        receipt.contains("| authoritative-command | pass |"),
        "{receipt}"
    );
}

#[test]
fn lock_file_change_fails_as_dependency_change() {
    let fixture = fixture();
    fixture.write("Cargo.lock", "# lock\n# changed\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(
        receipt.contains("dependency file(s) touched: Cargo.lock"),
        "{receipt}"
    );
}

#[test]
fn nested_package_lock_fails_as_dependency_change() {
    let fixture = fixture();
    fixture.write("web/package-lock.json", "{\"changed\": true}\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(
        receipt.contains("dependency file(s) touched: web/package-lock.json"),
        "{receipt}"
    );
}

#[test]
fn failing_check_command_fails_and_is_named() {
    let failing = "git rev-parse --verify refs/heads/no-such-branch";
    let fixture = fixture_with_command(failing);
    append_lines(&fixture, "a.txt", 1);

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: fail"), "{receipt}");
    assert!(
        receipt.contains(&format!("command failed: {failing}")),
        "{receipt}"
    );
}

#[test]
fn empty_diff_is_not_run_never_pass() {
    let fixture = fixture();

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: not-run"), "{receipt}");
    assert!(!receipt.contains("overall: pass"), "{receipt}");
}

#[test]
fn working_tree_edit_of_the_command_block_does_not_change_the_commands() {
    let fixture = fixture();
    fixture.write(".dev/project.md", &project_md("git bogus-subcommand-zzz"));

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: pass"), "{receipt}");
    assert!(receipt.contains(PASSING_COMMAND), "{receipt}");
    assert!(!receipt.contains("bogus-subcommand-zzz"), "{receipt}");
}

#[test]
fn whitespace_only_edits_do_not_count_as_lines() {
    let fixture = fixture();
    let indented: String = (1..=80).map(|n| format!("    line {n}\n")).collect();
    fixture.write("wide.txt", &indented);
    append_lines(&fixture, "a.txt", 10);

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: pass"), "{receipt}");
    assert!(receipt.contains("files: 2"), "{receipt}");
    assert!(receipt.contains("lines: 10"), "{receipt}");
}

#[test]
fn untracked_file_lines_are_counted() {
    let fixture = fixture();
    fixture.write("fresh.txt", &numbered_lines(60));

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(
        receipt.contains("scope exceeded: 60 line(s) changed, limit 50"),
        "{receipt}"
    );
}

#[test]
fn binary_file_counts_as_one_file_and_zero_lines() {
    let fixture = fixture();
    fs::write(fixture.repo.path().join("blob.bin"), [0u8, 1, 2, 3, 0, 255]).unwrap();
    git(fixture.repo.path(), &["add", "blob.bin"]);
    git(fixture.repo.path(), &["commit", "-q", "-m", "binary"]);
    fs::write(
        fixture.repo.path().join("blob.bin"),
        [0u8, 9, 9, 0, 0, 7, 7],
    )
    .unwrap();

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert!(receipt.contains("files: 1"), "{receipt}");
    assert!(receipt.contains("lines: 0"), "{receipt}");
}

#[test]
fn malformed_quickfix_key_is_a_parse_error_failure() {
    let fixture = fixture();
    fixture.write_config(r#"{"quickfix":{"maxFiles":"three"}}"#);
    append_lines(&fixture, "a.txt", 1);

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: fail"), "{receipt}");
    assert!(receipt.contains("quickfix-config"), "{receipt}");
    assert!(
        receipt.contains("quickfix.maxFiles must be a non-negative integer"),
        "{receipt}"
    );
}

#[test]
fn committed_project_without_protected_paths_heading_is_not_run() {
    let fixture = fixture();
    let without_heading = format!(
        "## Tech Stack\n<!-- gal:authoritative-check -->\n```json\n{{\n  \"command\": [\"{PASSING_COMMAND}\"]\n}}\n```\n"
    );
    fixture.write(".dev/project.md", &without_heading);
    git(fixture.repo.path(), &["add", "-A"]);
    git(fixture.repo.path(), &["commit", "-q", "-m", "drop heading"]);
    append_lines(&fixture, "a.txt", 1);

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(receipt.contains("overall: not-run"), "{receipt}");
    assert!(!receipt.contains("overall: pass"), "{receipt}");
    assert!(
        receipt.contains("| protected-paths | not-run |"),
        "{receipt}"
    );
}

/// Writes the library of `package`. Each case appends its name to the launch log and
/// then evaluates its verdict.
fn qc_write_package(fixture: &Fixture, package: &str, cases: &[(&str, &str)]) {
    let mut source = format!(
        "pub {} launched(name: &str) {{ use std::io::Write; let path = std::env::var(\"LAUNCH_LOG\").unwrap(); std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(format!(\"{{name}}\\n\").as_bytes()).unwrap(); }}\n",
        "fn"
    );
    for (case, verdict) in cases {
        source.push_str(&format!(
            "#[test] {} {case}() {{ launched(\"{package}::{case}\"); {verdict} }}\n",
            "fn"
        ));
    }
    fixture.write(&format!("crates/{package}/src/lib.rs"), &source);
}

/// A committed workspace of the packages `a`, `b` and `c` that declares
/// `cargo test --workspace`. `failing` names the packages whose case fails.
fn qc_workspace(failing: &[&str]) -> Fixture {
    let fixture = fixture_with_command("cargo test --workspace");
    fs::remove_file(fixture.repo.path().join("Cargo.lock")).unwrap();
    fixture.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    );
    for name in ["a", "b", "c"] {
        fixture.write(
            &format!("crates/{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
        let verdict = if failing.contains(&name) {
            "panic!(\"broken\");"
        } else {
            ""
        };
        qc_write_package(&fixture, name, &[("marker", verdict)]);
    }
    fixture.write(".gitignore", "target/\n.dev/pipeline/\n");
    let repo = fixture.repo.path();
    assert!(Command::new("cargo")
        .current_dir(repo)
        .args(["generate-lockfile", "--offline"])
        .status()
        .unwrap()
        .success());
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "workspace"]);
    fixture
}

/// The launched case names, sorted.
fn qc_launches(fixture: &Fixture) -> Vec<String> {
    let mut lines: Vec<String> = fs::read_to_string(fixture.home.path().join("launch.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    lines
}

/// The text of one bracketed list of the engine summary.
fn qc_summary_list<'a>(receipt: &'a str, label: &str) -> &'a str {
    receipt
        .split_once(&format!("{label} ["))
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list)
        .unwrap_or_else(|| panic!("no {label} list in {receipt}"))
}

const QC_EVERY_CASE: [&str; 3] = ["a::marker", "b::marker", "c::marker"];

#[test]
fn quickfix_runs_tests_through_engine_with_full_problem_list() {
    let fixture = qc_workspace(&["a", "b"]);
    fixture.write("notes.txt", "change\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(
        receipt.contains(
            "| authoritative-command | fail | cargo test --workspace | command failed: cargo test --workspace; test engine:"
        ),
        "{receipt}"
    );
    let failed = qc_summary_list(&receipt, "failed units");
    assert!(failed.contains("`cargo test -p a --lib`"), "{receipt}");
    assert!(failed.contains("`cargo test -p b --lib`"), "{receipt}");
    assert!(!failed.contains("cargo test -p c"), "{receipt}");
    let durations = qc_summary_list(&receipt, "unit durations");
    for package in ["a", "b", "c"] {
        let command = format!("`cargo test -p {package} --lib`");
        assert!(
            durations
                .split("; ")
                .any(|entry| entry.contains(&command) && entry.ends_with(" ms")),
            "{receipt}"
        );
    }
    let record = receipt
        .split_once("run record ")
        .and_then(|(_, rest)| rest.split_once(';'))
        .map(|(path, _)| path)
        .unwrap_or_else(|| panic!("no run record in {receipt}"));
    assert!(Path::new(record).is_file(), "{receipt}");
}

#[test]
fn quickfix_runs_tests_through_engine_selects_from_last_good() {
    let fixture = qc_workspace(&[]);
    let repo = fixture.repo.path();
    git(repo, &["update-ref", "refs/gal/last-good", "HEAD"]);
    qc_write_package(&fixture, "b", &[("marker", ""), ("committed", "")]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "change b"]);
    fixture.write("notes.txt", "change\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert_eq!(
        qc_launches(&fixture),
        ["b::committed", "b::marker"],
        "{receipt}"
    );
}

#[test]
fn quickfix_runs_tests_through_engine_includes_uncommitted_changes() {
    let fixture = qc_workspace(&[]);
    git(
        fixture.repo.path(),
        &["update-ref", "refs/gal/last-good", "HEAD"],
    );
    qc_write_package(&fixture, "a", &[("marker", ""), ("uncommitted", "")]);

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert_eq!(
        qc_launches(&fixture),
        ["a::marker", "a::uncommitted"],
        "{receipt}"
    );
}

#[test]
fn quickfix_runs_tests_through_engine_runs_everything_without_last_good() {
    let fixture = qc_workspace(&[]);
    fixture.write("notes.txt", "change\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert_eq!(qc_launches(&fixture), QC_EVERY_CASE, "{receipt}");
    assert!(
        receipt.contains("because refs/gal/last-good does not exist"),
        "{receipt}"
    );
}

#[test]
fn quickfix_runs_tests_through_engine_runs_everything_for_a_foreign_last_good() {
    let fixture = qc_workspace(&[]);
    let repo = fixture.repo.path();
    let foreign = Command::new("git")
        .current_dir(repo)
        .args(["commit-tree", "HEAD^{tree}", "-m", "foreign"])
        .output()
        .unwrap();
    assert!(foreign.status.success());
    let foreign = String::from_utf8_lossy(&foreign.stdout).trim().to_string();
    git(repo, &["update-ref", "refs/gal/last-good", &foreign]);
    fixture.write("notes.txt", "change\n");

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(output.status.success(), "{receipt}");
    assert_eq!(qc_launches(&fixture), QC_EVERY_CASE, "{receipt}");
    assert!(receipt.contains("is not an ancestor of HEAD"), "{receipt}");
}

#[test]
fn quickfix_runs_tests_through_engine_keeps_not_run_on_scope_failure() {
    let fixture = qc_workspace(&[]);
    fixture.write("notes.txt", "change\n");
    let first = fixture.run();
    assert!(first.status.success(), "{}", fixture.receipt());
    let launched = qc_launches(&fixture);
    assert_eq!(launched, QC_EVERY_CASE);
    qc_write_package(&fixture, "a", &[("marker", ""), ("unlaunched", "")]);
    fixture.write("notes.txt", &numbered_lines(60));

    let output = fixture.run();
    let receipt = fixture.receipt();

    assert!(!output.status.success(), "{receipt}");
    assert!(
        receipt.contains("| authoritative-command | not-run |"),
        "{receipt}"
    );
    assert_eq!(qc_launches(&fixture), launched, "{receipt}");
}
