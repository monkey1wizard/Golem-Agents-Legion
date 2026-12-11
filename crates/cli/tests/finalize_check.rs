//! `cargo test -p gal-cli --test finalize_check`
//!
//! Real-binary coverage for `gal finalize-check` (check(g)), including target
//! validation, authoritative-command execution, full and hygiene-only modes,
//! receipt rendering, and fail-closed working-tree checks:
//!
//! 1. `cmd_finalize_check` still reads its target through
//!    `read_validated_bytes` instead of a naive
//!    `std::fs::read_to_string(..).unwrap_or_default()` — a target path
//!    routed through a linked (symlinked/junctioned) directory component is
//!    rejected before any bytes are read, and non-UTF-8 target content is
//!    rejected explicitly instead of silently treated as empty.
//! 2. Full mode still restricts its target to a canonical
//!    `.dev/plans/<slug>.prompt.md` execution prompt, still runs the
//!    authoritative-command list, and `working-tree-clean` is still the
//!    fail-closed terminal row in both modes.
//! 3. Full-mode receipts preserve their expected rows and terminal ordering.

use pipeline::task_spec::extract_plan_slug;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

#[path = "common/mod.rs"]
mod common;

fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

fn run_gal(repo: &Path, args: &[&str]) -> std::process::Output {
    common::gal_command!(args[0])
        .current_dir(repo)
        .args(&args[1..])
        .output()
        .unwrap()
}

#[test]
fn archive_modes_exclude_each_other_and_receipt_modes() {
    let repo = tempfile::tempdir().unwrap();
    for first in ["--archive", "--verify-archive"] {
        for second in [
            "--archive",
            "--verify-archive",
            "--hygiene-only",
            "--full",
            "--receipt",
            "--durable-commit",
            "--scope",
        ] {
            let output = run_gal(
                repo.path(),
                &[
                    "finalize-check",
                    ".dev/plans/archive.prompt.md",
                    first,
                    second,
                ],
            );
            assert_eq!(
                output.status.code(),
                Some(64),
                "{first} {second}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!repo.path().join(".dev").exists());
        }
    }
}

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn make_git_repo() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-q", "-b", "main"]);
    git(tmp.path(), &["config", "user.email", "t@t"]);
    git(tmp.path(), &["config", "user.name", "t"]);
    git(tmp.path(), &["config", "commit.gpgsign", "false"]);
    tmp
}

fn write_project_fixture(repo: &Path) {
    let dev = repo.join(".dev");
    fs::create_dir_all(&dev).unwrap();
    fs::write(
        dev.join("project.md"),
        "## What This Is\nFixture\n\n## Tech Stack\n<!-- gal:authoritative-check -->\n```json\n{\n  \"command\": [\"git --version\"]\n}\n```\n\n## Architecture\nFixture\n\n## Constraints\nFixture\n\n## Response Style\nFixture\n\n## Freshness\nFixture\n\n## Project Language\n- PROJECT_LANGUAGE: `en`\n\n## Protected Paths\nFixture\n",
    )
    .unwrap();
}

fn commit_all(repo: &Path, msg: &str) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", msg]);
    let out = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn full_head(repo: &Path) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn finalize_check(repo: &Path, target: &Path) -> (std::process::Output, String) {
    let receipt_path = repo.join("finalize.receipt.md");
    let output = run_gal(
        repo,
        &[
            "finalize-check",
            target.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );
    let receipt = fs::read_to_string(&receipt_path).unwrap_or_default();
    (output, receipt)
}

fn finalize_check_hygiene(repo: &Path, target: &Path) -> (std::process::Output, String) {
    let receipt_path = repo.join("finalize-hygiene.receipt.md");
    let durable_commit = full_head(repo);
    let output = run_gal(
        repo,
        &[
            "finalize-check",
            target.to_str().unwrap(),
            "--hygiene-only",
            "--durable-commit",
            &durable_commit,
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );
    let receipt = fs::read_to_string(&receipt_path).unwrap_or_default();
    (output, receipt)
}

#[test]
fn full_mode_attributes_gate_to_the_unique_open_finalize_operation() {
    use pipeline::report::{EvidenceRecord, EvidenceStore};
    use pipeline::usage::digest_bytes;
    use serde_json::json;

    let repo = make_git_repo();
    write_project_fixture(repo.path());
    let prompt = write_plan_and_prompt(repo.path(), "operation", "");
    fs::write(
        repo.path().join(".gitignore"),
        ".dev/pipeline/\n*.receipt.md\n",
    )
    .unwrap();
    commit_all(repo.path(), "fixture");
    let scope = repo.path().join(".dev/pipeline/operation");
    fs::create_dir_all(&scope).unwrap();
    let store = EvidenceStore::open(&repo.path().join(".git")).unwrap();
    let count_operations = |run: &str| {
        let mut count = 0;
        let mut cursor = None;
        loop {
            let page = store.list_page(run, cursor.as_deref(), 256).unwrap();
            for item in page.entries {
                let record = store.read(run, &item.record_id).unwrap();
                if record.source_kind == "operation-begin" && record.phase == "finalize" {
                    count += 1;
                }
            }
            cursor = page.next_after;
            if cursor.is_none() {
                break;
            }
        }
        count
    };
    let stable_receipt = |text: &str| {
        text.lines()
            .filter(|line| !line.starts_with("gate_attempt_id:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    fs::write(scope.join("preflight.receipt.md"), "status: pass\n").unwrap();
    let (unbound, unbound_receipt) = finalize_check(repo.path(), &prompt);
    assert!(!unbound_receipt.is_empty());
    assert!(!String::from_utf8_lossy(&unbound.stdout).contains("operation_id:"));
    for entry in fs::read_dir(repo.path().join(".git/gal/evidence/v1")).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_type().unwrap().is_dir() {
            continue;
        }
        let run = entry.file_name().to_string_lossy().into_owned();
        assert_eq!(count_operations(&run), 0, "unexpected operation in {run}");
    }

    fs::write(scope.join("preflight.receipt.md"), "run_id: run-test\n").unwrap();
    let before = count_operations("run-test");
    let (absent, receipt) = finalize_check(repo.path(), &prompt);
    assert_eq!(count_operations("run-test"), before);
    assert_eq!(unbound.status.code(), absent.status.code());
    assert_eq!(stable_receipt(&unbound_receipt), stable_receipt(&receipt));
    assert!(!receipt.is_empty());
    assert!(!String::from_utf8_lossy(&absent.stdout).contains("operation_id:"));

    let publish_begin = |id: &str| {
        let content = json!({"run_id":"run-test"});
        let record = EvidenceRecord {
            schema_version: 1,
            event_id: format!("finalize-{id}"),
            operation_id: id.into(),
            run_id: "run-test".into(),
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "finalize".into(),
            source_kind: "operation-begin".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap()),
            content,
        };
        store.publish(&record).unwrap();
    };
    publish_begin("op-0000000000000001");
    let before = count_operations("run-test");
    let (unique, unique_receipt) = finalize_check(repo.path(), &prompt);
    assert_eq!(count_operations("run-test"), before);
    assert_eq!(absent.status.code(), unique.status.code());
    assert_eq!(stable_receipt(&receipt), stable_receipt(&unique_receipt));
    assert!(String::from_utf8_lossy(&unique.stdout).contains("operation_id: op-0000000000000001"));
    let page = store.list_page("run-test", None, 256).unwrap();
    assert!(page.entries.iter().any(|item| {
        let record = store.read("run-test", &item.record_id).unwrap();
        record.source_kind == "gate-result" && record.operation_id == "op-0000000000000001"
    }));
    publish_begin("op-0000000000000002");
    let before = count_operations("run-test");
    let (ambiguous, ambiguous_receipt) = finalize_check(repo.path(), &prompt);
    assert_eq!(count_operations("run-test"), before);
    assert_eq!(absent.status.code(), ambiguous.status.code());
    assert_eq!(stable_receipt(&receipt), stable_receipt(&ambiguous_receipt));
    assert!(!String::from_utf8_lossy(&ambiguous.stdout).contains("operation_id:"));
    let (hygiene, hygiene_receipt) = finalize_check_hygiene(repo.path(), &prompt);
    assert!(!hygiene_receipt.is_empty());
    assert!(!String::from_utf8_lossy(&hygiene.stdout).contains("operation_id:"));
    let entries = fs::read_dir(repo.path().join(".git/gal/evidence/v1")).unwrap();
    let mut reasons = Vec::new();
    for entry in entries {
        let id = entry.unwrap().file_name().to_string_lossy().into_owned();
        if !id.starts_with("entry-") {
            continue;
        }
        let page = store.list_page(&id, None, 256).unwrap();
        for item in page.entries {
            let record = store.read(&id, &item.record_id).unwrap();
            if record.source_kind == "gate-result" {
                if let Some(reason) = record.content["reason"].as_str() {
                    reasons.push(reason.to_owned());
                }
            }
        }
    }
    assert!(reasons.iter().any(|r| r == "finalize-operation-absent"));
    assert!(reasons.iter().any(|r| r == "finalize-operation-ambiguous"));
}

#[test]
fn receipt_modes_accept_git_common_directory_parent_components() {
    let repo = make_git_repo();
    write_project_fixture(repo.path());
    let prompt = write_plan_and_prompt(repo.path(), "common-directory", "");
    commit_all(repo.path(), "fixture");

    for hygiene in [false, true] {
        let receipt_path = repo.path().join(if hygiene {
            "hygiene.receipt.md"
        } else {
            "full.receipt.md"
        });
        let mut command = common::gal_command!("finalize-check");
        command.args([
            prompt.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ]);
        if hygiene {
            command
                .current_dir(repo.path().join(".dev/plans"))
                .arg("--hygiene-only");
        } else {
            command
                .current_dir(repo.path())
                .env("GIT_COMMON_DIR", ".git/../.git");
        }
        let output = command.output().unwrap();
        let receipt = fs::read_to_string(&receipt_path).unwrap_or_else(|error| {
            panic!(
                "receipt unavailable: {error}; stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        let mode = if hygiene { "hygiene-only" } else { "full" };
        assert!(receipt.lines().any(|line| line == format!("mode: {mode}")));
        assert!(receipt_check_names(&receipt).contains(&"working-tree-clean"));
        assert!(!repo.path().join(".git/gal/archive/v1/proofs").exists());
    }
}

fn receipt_check_names(receipt: &str) -> Vec<&str> {
    receipt
        .lines()
        .filter_map(|line| {
            let cells = line.split('|').map(str::trim).collect::<Vec<_>>();
            (cells.len() >= 4 && matches!(cells[2], "pass" | "advisory" | "fail" | "not-run"))
                .then(|| cells[1])
        })
        .collect()
}

#[test]
fn finalize_project_md_over_cap_is_advisory() {
    let tmp = make_git_repo();
    let prompt = write_plan_and_prompt(tmp.path(), "finalize-project-md-bound", "");
    let project = String::from("## Verified Facts\nsmall fixture\n");
    fs::create_dir_all(tmp.path().join(".dev")).unwrap();
    let project_path = tmp.path().join(".dev/project.md");
    fs::write(&project_path, &project).unwrap();
    commit_all(tmp.path(), "fixture");

    let (_, before) = finalize_check(tmp.path(), &prompt);
    let before_sync = extract_receipt_line(&before, "sync-idempotency").unwrap();
    let before_state = before_sync.split('|').nth(2).unwrap().trim();
    assert!(before.contains("| project-md-bound | pass |"), "{before}");

    let current = fs::read_to_string(&project_path).unwrap();
    let marker = "## Verified Facts\n";
    let section = current.strip_prefix(marker).unwrap();
    let padded = format!("{marker}{section}{}", "x".repeat(30_721 - current.len()));
    fs::write(&project_path, padded).unwrap();
    let (_, after) = finalize_check(tmp.path(), &prompt);
    let after_sync = extract_receipt_line(&after, "sync-idempotency").unwrap();
    let after_state = after_sync.split('|').nth(2).unwrap().trim();
    assert_eq!(
        before_state, after_state,
        "before: {before}\nafter: {after}"
    );
    let row = extract_receipt_line(&after, "project-md-bound").unwrap();
    assert!(row.contains("| advisory |"), "{row}");
    assert!(!row.contains("30720"), "{row}");
}

fn extract_receipt_line<'a>(receipt: &'a str, check_name: &str) -> Option<&'a str> {
    receipt
        .lines()
        .find(|line| line.starts_with(&format!("| {check_name} |")))
}

/// Writes matching source plan + execution prompt bodies under
/// `.dev/plans/<slug>.{md,prompt.md}`. Both surfaces get byte-identical bodies
/// so three-surface agreement holds trivially.
fn write_plan_and_prompt(repo: &Path, slug: &str, tasks_body: &str) -> PathBuf {
    write_plan_and_prompt_with_status(repo, slug, "", tasks_body)
}

fn write_plan_and_prompt_with_status(
    repo: &Path,
    slug: &str,
    extra_status: &str,
    tasks_body: &str,
) -> PathBuf {
    let body = format!(
        "# Plan Prompt: {slug}\n\n## Status\n\nCurrent Task: —\n\nTest Retry Count: 0\n\n{extra_status}\n## Tasks\n\n{tasks_body}\n"
    );
    let plans_dir = repo.join(".dev").join("plans");
    fs::create_dir_all(&plans_dir).unwrap();
    fs::write(plans_dir.join(format!("{slug}.md")), &body).unwrap();
    let prompt_path = plans_dir.join(format!("{slug}.prompt.md"));
    fs::write(&prompt_path, &body).unwrap();
    prompt_path
}

#[test]
fn finalize_authoritative_command_failure_reports_bounded_stderr_bytes() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-authoritative-stderr-bytes";
    let tasks_body = format!(
        "- [x] {task} — legacy placeholder. *({hash})*\n\n\
         ## Test Results\n\n`this_fn_absolutely_does_not_exist_zzz` PASS\n"
    );
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);

    // Oracle: capture the exact bytes the failing command itself writes to
    // stderr, invoked the same verbatim whitespace-split-argv way
    // `run_command_verbatim` invokes it (no shell). This keeps the expected
    // byte count environment-derived rather than a hardcoded literal that
    // would drift with the installed `git` version's message text.
    let failing_command = "git this-is-not-a-real-git-subcommand-zzz";
    let oracle = Command::new("git")
        .arg("this-is-not-a-real-git-subcommand-zzz")
        .output()
        .unwrap();
    assert!(!oracle.status.success(), "fixture command must fail");
    let expected_stderr_bytes = oracle.stderr.len();
    assert!(
        expected_stderr_bytes > 0,
        "fixture command must emit stderr"
    );

    let project_md = format!(
        "<!-- gal:authoritative-check -->\n```json\n{{\n  \"command\": [\"{failing_command}\"]\n}}\n```\n"
    );
    let dev_dir = tmp.path().join(".dev");
    fs::create_dir_all(&dev_dir).unwrap();
    fs::write(dev_dir.join("project.md"), project_md).unwrap();

    let (_output, receipt) = finalize_check(tmp.path(), &prompt_path);

    let row = extract_receipt_line(&receipt, "authoritative-command")
        .unwrap_or_else(|| panic!("no authoritative-command row in receipt: {receipt}"));
    assert!(
        row.contains("| fail |"),
        "a nonzero exit must fail the row: {row}"
    );
    assert!(
        row.contains(&format!("stderr_bytes={expected_stderr_bytes}")),
        "row must carry stderr_bytes={expected_stderr_bytes} (the original count), \
         not a bare exit code: {row}"
    );
    assert!(
        row.contains("this-is-not-a-real-git-subcommand-zzz"),
        "the bounded stream must name the real failing command, not just exit N: {row}"
    );
}

#[cfg(windows)]
#[test]
fn finalize_check_target_read_rejects_junctioned_path() {
    let tmp = make_git_repo();
    let repo_root = tmp.path();

    let real_dir = repo_root.join("real_plans");
    fs::create_dir_all(&real_dir).unwrap();
    let real_prompt = real_dir.join("junctioned.prompt.md");
    fs::write(
        &real_prompt,
        "# Plan Prompt: junctioned\n\n## Status\n\nCurrent Task: —\n\n## Tasks\n\n",
    )
    .unwrap();

    let dev_dir = repo_root.join(".dev");
    fs::create_dir_all(&dev_dir).unwrap();
    let junction_dir = dev_dir.join("plans");
    let output = Command::new("cmd")
        .args([
            "/c",
            "mklink",
            "/J",
            &junction_dir.to_string_lossy(),
            &real_dir.to_string_lossy(),
        ])
        .output()
        .expect("cmd must be available on Windows");
    assert!(
        output.status.success(),
        "mklink /J failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let receipt_path = repo_root.join("finalize.receipt.md");
    let target = junction_dir.join("junctioned.prompt.md");
    let out = run_gal(
        repo_root,
        &[
            "finalize-check",
            target.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );

    assert_eq!(
        out.status.code(),
        Some(64),
        "a junctioned target must fail closed with ExitCode::Usage, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("target validation failed"),
        "stderr must name the validated-read rejection, not a generic error: {stderr}"
    );
    assert!(
        stderr.contains("symlink, junction, or reparse point"),
        "stderr must name the actual reason: {stderr}"
    );
    assert!(
        !receipt_path.exists(),
        "a rejected target must never reach receipt creation"
    );
}

#[cfg(unix)]
#[test]
fn finalize_check_target_read_rejects_symlinked_path() {
    let tmp = make_git_repo();
    let repo_root = tmp.path();

    let real_dir = repo_root.join("real_plans");
    fs::create_dir_all(&real_dir).unwrap();
    let real_prompt = real_dir.join("linked.prompt.md");
    fs::write(
        &real_prompt,
        "# Plan Prompt: linked\n\n## Status\n\nCurrent Task: —\n\n## Tasks\n\n",
    )
    .unwrap();

    let dev_dir = repo_root.join(".dev");
    fs::create_dir_all(&dev_dir).unwrap();
    let link_dir = dev_dir.join("plans");
    std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

    let receipt_path = repo_root.join("finalize.receipt.md");
    let target = link_dir.join("linked.prompt.md");
    let out = run_gal(
        repo_root,
        &[
            "finalize-check",
            target.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );

    assert_eq!(
        out.status.code(),
        Some(64),
        "a symlinked target must fail closed with ExitCode::Usage, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("target validation failed"),
        "stderr must name the validated-read rejection, not a generic error: {stderr}"
    );
    assert!(
        !receipt_path.exists(),
        "a rejected target must never reach receipt creation"
    );
}

#[test]
fn finalize_check_rejects_non_utf8_target_instead_of_silently_reading_empty() {
    let tmp = make_git_repo();
    let repo_root = tmp.path();
    let plans_dir = repo_root.join(".dev").join("plans");
    fs::create_dir_all(&plans_dir).unwrap();
    let prompt_path = plans_dir.join("binary-garbage.prompt.md");
    fs::write(&prompt_path, [0x23, 0x20, 0xFF, 0xFE, 0x00]).unwrap();

    let receipt_path = repo_root.join("finalize.receipt.md");
    let out = run_gal(
        repo_root,
        &[
            "finalize-check",
            prompt_path.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );

    assert_eq!(
        out.status.code(),
        Some(64),
        "non-UTF-8 target must fail closed with ExitCode::Usage, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("target is not UTF-8"),
        "stderr must name the exact rejection reason, not silently treat the file as \
         empty text: {stderr}"
    );
    assert!(
        !receipt_path.exists(),
        "a rejected target must never reach receipt creation"
    );
}

#[test]
fn finalize_full_mode_rejects_source_plan_before_authoritative_commands() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    commit_all(tmp.path(), "init");

    // Side-effect sentinel: an authoritative command that creates a real,
    // externally observable Git tag. If full mode ever spawns the
    // authoritative-command list for a rejected target, the tag exists.
    let sentinel_tag = "canonical-target-sentinel-source-plan";
    let project_md = format!(
        "<!-- gal:authoritative-check -->\n```json\n{{\n  \"command\": [\"git tag {sentinel_tag}\"]\n}}\n```\n"
    );
    let dev_dir = tmp.path().join(".dev");
    fs::create_dir_all(&dev_dir).unwrap();
    fs::write(dev_dir.join("project.md"), project_md).unwrap();

    let slug = "finalize-canonical-target-source-plan";
    let plans_dir = dev_dir.join("plans");
    fs::create_dir_all(&plans_dir).unwrap();
    let source_plan_path = plans_dir.join(format!("{slug}.md"));
    fs::write(
        &source_plan_path,
        "# Plan: finalize-canonical-target-source-plan\n\n## Status\n\nCurrent Task: —\n\n## Tasks\n\n",
    )
    .unwrap();

    let receipt_path = tmp.path().join("finalize.receipt.md");
    let out = run_gal(
        tmp.path(),
        &[
            "finalize-check",
            source_plan_path.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );

    // Error-first: the locked-first assertion is the diagnostic text itself
    // (stream=stderr, matcher "execution prompt"), checked before the
    // exit-code and receipt-absence assertions below.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("execution prompt"),
        "stderr must name the execution prompt requirement, not a generic error: {stderr}"
    );
    assert_eq!(
        out.status.code(),
        Some(64),
        "a source-plan target in full mode must fail closed with ExitCode::Usage before any \
         command runs, got: stdout={}, stderr={stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        !receipt_path.exists(),
        "a rejected target must never reach receipt creation"
    );

    let tags = Command::new("git")
        .current_dir(tmp.path())
        .args(["tag", "--list"])
        .output()
        .unwrap();
    let tag_list = String::from_utf8_lossy(&tags.stdout);
    assert!(
        !tag_list.contains(sentinel_tag),
        "authoritative commands must never run for a rejected source-plan target: {tag_list}"
    );
}

fn write_crate(root: &Path, name: &str, body: &str) {
    let directory = root.join("crates").join(name);
    fs::create_dir_all(directory.join("src")).unwrap();
    fs::write(
        directory.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .unwrap();
    fs::write(directory.join("src/lib.rs"), body).unwrap();
}

/// The test case lines of a source whose cases each append their name to the launch log.
fn launch_source(package: &str, cases: &[(&str, &str)]) -> String {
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
    source
}

/// A workspace fixture whose test cases write the launch log, which sits outside the repo. The
/// first commit is on `main`, and the fixture ends on branch `feature`.
struct LaunchRepo {
    temp: TempDir,
    prompt: PathBuf,
}

impl LaunchRepo {
    /// `packages` names each package with the package it depends on.
    fn launch_repo_new(slug: &str, packages: &[(&str, Option<&str>)], tasks: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("r");
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.email", "t@t"]);
        git(&root, &["config", "user.name", "t"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n\n[profile.dev]\ndebug = 0\n\n[profile.test]\ndebug = 0\n",
        )
        .unwrap();
        for (name, dependency) in packages {
            write_crate(&root, name, &launch_source(name, &[("marker", "")]));
            if let Some(dependency) = dependency {
                let manifest = root.join("crates").join(name).join("Cargo.toml");
                let text = fs::read_to_string(&manifest).unwrap();
                fs::write(
                    &manifest,
                    format!(
                        "{text}\n[dependencies]\n{dependency} = {{ path = \"../{dependency}\" }}\n"
                    ),
                )
                .unwrap();
            }
        }
        fs::write(
            root.join(".gitignore"),
            "target/\n.dev/pipeline/\nfinalize.receipt.md\nmerge.receipt.md\n",
        )
        .unwrap();
        fs::create_dir_all(root.join(".dev")).unwrap();
        fs::write(
            root.join(".dev/project.md"),
            "<!-- gal:authoritative-check -->\n```json\n{\n  \"command\": [\"cargo test --workspace\", \"git --version\"]\n}\n```\n",
        )
        .unwrap();
        assert!(Command::new("cargo")
            .current_dir(&root)
            .args(["generate-lockfile", "--offline"])
            .status()
            .unwrap()
            .success());
        let prompt = write_plan_and_prompt(&root, slug, tasks);
        commit_all(&root, "init");
        git(&root, &["checkout", "-q", "-b", "feature"]);
        LaunchRepo { temp, prompt }
    }

    fn launch_repo_root(&self) -> PathBuf {
        self.temp.path().join("r")
    }

    fn launch_repo_log(&self) -> PathBuf {
        self.temp.path().join("launch.log")
    }

    /// The launched case names, sorted.
    fn launch_repo_launches(&self) -> Vec<String> {
        let mut lines: Vec<String> = fs::read_to_string(self.launch_repo_log())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    }

    fn launch_repo_clear(&self) {
        let _ = fs::remove_file(self.launch_repo_log());
    }

    fn launch_repo_gal(&self, directory: &Path, args: &[&str]) -> std::process::Output {
        common::gal_command!(args[0])
            .current_dir(directory)
            .env("LAUNCH_LOG", self.launch_repo_log())
            .env_remove("GAL_FINALIZE_FULL_SUITE")
            .args(&args[1..])
            .output()
            .unwrap()
    }

    fn launch_repo_check(&self, receipt_name: &str, extra: &[&str]) -> String {
        let receipt = self.launch_repo_root().join(receipt_name);
        let _ = fs::remove_file(&receipt);
        let mut args = vec!["finalize-check", self.prompt.to_str().unwrap()];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["--receipt", receipt.to_str().unwrap()]);
        let output = self.launch_repo_gal(&self.launch_repo_root(), &args);
        fs::read_to_string(&receipt).unwrap_or_else(|error| panic!("{error}: {output:?}"))
    }

    fn launch_repo_finalize(&self) -> String {
        self.launch_repo_check("finalize.receipt.md", &[])
    }

    fn launch_repo_merge_step(&self, gate: &str) -> String {
        self.launch_repo_check("merge.receipt.md", &["--integration-merge", gate])
    }

    /// Replaces the cases of one package and commits.
    fn launch_repo_change(&self, package: &str, cases: &[(&str, &str)]) {
        write_crate_source(
            &self.launch_repo_root(),
            package,
            &launch_source(package, cases),
        );
        commit_all(&self.launch_repo_root(), &format!("change {package}"));
    }
}

/// Rewrites only the library source, so a declared dependency stays.
fn write_crate_source(root: &Path, name: &str, body: &str) {
    fs::write(root.join("crates").join(name).join("src/lib.rs"), body).unwrap();
}

/// The failed test rows of a receipt.
fn failed_test_rows(receipt: &str) -> Vec<&str> {
    receipt
        .lines()
        .filter(|line| line.starts_with("| authoritative-command | fail |"))
        .collect()
}

/// The run record path that the first engine row of a receipt names.
fn engine_run_record(receipt: &str) -> serde_json::Value {
    let path = receipt
        .split_once("run record ")
        .and_then(|(_, rest)| rest.split_once(';'))
        .map(|(path, _)| path.trim())
        .unwrap_or_else(|| panic!("no run record in {receipt}"));
    serde_json::from_slice(&fs::read(path).unwrap_or_else(|error| panic!("{path}: {error}")))
        .unwrap()
}

/// A Cargo.lock change triggers one whole-suite run. The run has no fail-fast,
/// so failures in two packages are listed together. The same HEAD replays the
/// round instead of rerunning, and a fix commit runs only the failed units and
/// the units the fix diff affects.
#[test]
fn finalize_whole_suite_runs_once_per_lockfile_trigger_then_stays_scoped() {
    let repo = LaunchRepo::launch_repo_new("suite-trigger", &[("core", None)], "");
    let root = repo.launch_repo_root();
    write_crate(
        &root,
        "extra",
        &launch_source(
            "extra",
            &[("extra_case", "panic!(\"broken\");"), ("extra_ok", "")],
        ),
    );
    write_crate(
        &root,
        "second",
        &launch_source("second", &[("second_case", "panic!(\"second broken\");")]),
    );
    assert!(Command::new("cargo")
        .current_dir(&root)
        .args(["generate-lockfile", "--offline"])
        .status()
        .unwrap()
        .success());
    commit_all(&root, "add extra and second crates");

    let receipt = repo.launch_repo_finalize();
    let rows = failed_test_rows(&receipt);
    assert_eq!(rows.len(), 2, "{receipt}");
    for command in ["cargo test -p extra --lib", "cargo test -p second --lib"] {
        assert!(
            rows.iter().any(|row| row.contains(command)
                && row.contains("BLOCKER finalize-full-suite-failed")
                && row.contains("engine issue kind case-failed")),
            "{command}: {receipt}"
        );
    }
    assert!(
        receipt.contains("Cargo.lock or toolchain changed: Cargo.lock"),
        "{receipt}"
    );
    assert!(!receipt.contains("| cargo test --workspace |"), "{receipt}");
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
    assert_eq!(
        repo.launch_repo_launches(),
        [
            "core::marker",
            "extra::extra_case",
            "extra::extra_ok",
            "second::second_case"
        ],
        "every case launches exactly once"
    );
    let ledger = repo.round_cli_ledger("suite-trigger");
    let round = &ledger["rounds"][0];
    assert_eq!(round["head"], full_head(&root));
    assert_eq!(round["mode"], "full-suite");
    assert_eq!(
        round["failed_units"].as_array().unwrap().len(),
        2,
        "{ledger}"
    );

    repo.launch_repo_clear();
    let receipt = repo.launch_repo_finalize();
    assert_eq!(failed_test_rows(&receipt).len(), 2, "{receipt}");
    assert!(receipt.contains("replay of finalize round 1"), "{receipt}");
    assert!(
        repo.launch_repo_launches().is_empty(),
        "the same HEAD replays the round and never reruns"
    );

    write_crate_source(
        &root,
        "extra",
        &launch_source("extra", &[("extra_case", ""), ("extra_ok", "")]),
    );
    write_crate_source(
        &root,
        "second",
        &launch_source("second", &[("second_case", "")]),
    );
    commit_all(&root, "fix extra and second in one batch");
    let receipt = repo.launch_repo_finalize();
    assert!(
        !receipt.contains("whole suite ("),
        "a fix without a Cargo.lock change must not run the whole suite: {receipt}"
    );
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(
        receipt.contains("the failures of round 1 (2 failed unit(s)"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
    let launches = repo.launch_repo_launches();
    assert!(
        !launches.iter().any(|case| case.starts_with("core::")),
        "{launches:?}"
    );
}

/// Full mode replaces the declared whole-suite test command with tests of the
/// changed package, its workspace consumers, and the task Acceptance commands.
#[test]
fn finalize_full_mode_runs_scoped_tests_instead_of_the_whole_suite() {
    let task = tid(1);
    let repo = LaunchRepo::launch_repo_new(
        "scoped-finalize",
        &[("core", None), ("app", Some("core")), ("other", None)],
        &format!(
            "- [x] {task} — Change core\n  - **Acceptance**: `cargo test -p other --lib marker`\n"
        ),
    );
    write_crate_source(
        &repo.launch_repo_root(),
        "other",
        &launch_source("other", &[("marker", ""), ("unrelated", "")]),
    );
    commit_all(&repo.launch_repo_root(), "add an unrelated case");
    git(&repo.launch_repo_root(), &["branch", "-f", "main", "HEAD"]);
    repo.launch_repo_change("core", &[("marker", ""), ("unrelated", "")]);

    let receipt = repo.launch_repo_finalize();
    assert!(
        !receipt.contains("cargo test --workspace |"),
        "the whole suite must not run by default: {receipt}"
    );
    assert!(
        receipt.contains("| authoritative-command | pass | git --version |"),
        "{receipt}"
    );
    assert!(
        receipt.contains("| authoritative-command | pass | — | test engine: "),
        "{receipt}"
    );
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert_eq!(
        repo.launch_repo_launches(),
        [
            "app::marker",
            "core::marker",
            "core::unrelated",
            "other::marker"
        ],
        "an unaffected case must not run: {receipt}"
    );
}

#[test]
fn finalize_full_mode_accepts_canonical_prompt_and_runs_authoritative_commands() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    commit_all(tmp.path(), "init");

    let sentinel_tag = "canonical-target-sentinel-canonical-prompt";
    let project_md = format!(
        "<!-- gal:authoritative-check -->\n```json\n{{\n  \"command\": [\"git tag {sentinel_tag}\"]\n}}\n```\n"
    );
    let dev_dir = tmp.path().join(".dev");
    fs::create_dir_all(&dev_dir).unwrap();
    fs::write(dev_dir.join("project.md"), project_md).unwrap();

    let slug = "finalize-canonical-target-canonical-prompt";
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, "");

    let (_output, _receipt) = finalize_check(tmp.path(), &prompt_path);

    let tags = Command::new("git")
        .current_dir(tmp.path())
        .args(["tag", "--list"])
        .output()
        .unwrap();
    let tag_list = String::from_utf8_lossy(&tags.stdout);
    assert!(
        tag_list.contains(sentinel_tag),
        "a canonical execution prompt (.dev/plans/<slug>.prompt.md) must still reach \
         authoritative-command execution: {tag_list}"
    );
}

#[test]
fn finalize_full_mode_rejects_non_canonical_prompt_path_before_authoritative_commands() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    commit_all(tmp.path(), "init");

    let sentinel_tag = "canonical-target-sentinel-non-canonical-prompt";
    let project_md = format!(
        "<!-- gal:authoritative-check -->\n```json\n{{\n  \"command\": [\"git tag {sentinel_tag}\"]\n}}\n```\n"
    );
    let dev_dir = tmp.path().join(".dev");
    fs::create_dir_all(&dev_dir).unwrap();
    fs::write(dev_dir.join("project.md"), project_md).unwrap();

    let docs_dir = tmp.path().join("docs");
    fs::create_dir_all(&docs_dir).unwrap();
    let prompt_path = docs_dir.join("notes.prompt.md");
    fs::write(
        &prompt_path,
        "# Plan Prompt: notes\n\n## Status\n\nCurrent Task: —\n\n## Tasks\n\n",
    )
    .unwrap();

    let receipt_path = tmp.path().join("finalize.receipt.md");
    let out = run_gal(
        tmp.path(),
        &[
            "finalize-check",
            prompt_path.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("execution prompt"),
        "stderr must name the execution prompt requirement, not a generic error: {stderr}"
    );
    assert_eq!(
        out.status.code(),
        Some(64),
        "a non-canonical prompt path target in full mode must fail closed with ExitCode::Usage before any command runs"
    );
    assert!(
        !receipt_path.exists(),
        "a rejected target must never reach receipt creation"
    );

    let tags = Command::new("git")
        .current_dir(tmp.path())
        .args(["tag", "--list"])
        .output()
        .unwrap();
    let tag_list = String::from_utf8_lossy(&tags.stdout);
    assert!(
        !tag_list.contains(sentinel_tag),
        "authoritative commands must never run for a non-canonical prompt path target: {tag_list}"
    );
}

#[test]
fn finalize_hygiene_mode_still_accepts_non_canonical_target() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    commit_all(tmp.path(), "init");

    // A source plan (`.dev/plans/<slug>.md`), the same non-canonical shape
    // full mode rejects. Hygiene-only mode's lifecycle-target contract
    // predates that restriction and must not be narrowed by it.
    let slug = "finalize-canonical-target-hygiene-non-canonical";
    let plans_dir = tmp.path().join(".dev").join("plans");
    fs::create_dir_all(&plans_dir).unwrap();
    let source_plan_path = plans_dir.join(format!("{slug}.md"));
    fs::write(
        &source_plan_path,
        "# Plan: finalize-canonical-target-hygiene-non-canonical\n\n## Status\n\nCurrent Task: —\n\n## Tasks\n\n",
    )
    .unwrap();
    commit_all(tmp.path(), "add source plan");

    let (_output, receipt) = finalize_check_hygiene(tmp.path(), &source_plan_path);

    assert!(
        !receipt.is_empty(),
        "hygiene-only mode must still evaluate a non-canonical target and write a receipt, \
         not adopt full mode's new rejection"
    );
    assert!(
        !receipt.contains("execution prompt"),
        "the new full-mode-only execution-prompt rejection must not leak into hygiene-only \
         receipts: {receipt}"
    );
    assert!(
        receipt_check_names(&receipt).contains(&"state-bound"),
        "hygiene-only evaluation of a non-canonical target must still reach its normal rows: \
         {receipt}"
    );
}

// `extract_plan_slug` is exercised indirectly through the `plan_slug:` field
// assertion above; keep the import used explicitly so a future refactor that
// stops needing it here is caught by an unused-import warning rather than
// silently going stale.
#[test]
fn plan_slug_helper_matches_the_slug_this_file_writes_plans_under() {
    let slug = extract_plan_slug(".dev/plans/finalize-plan-1.prompt.md");
    assert_eq!(slug, "finalize-plan-1");
}

#[test]
fn finalize_full_mode_receipt_contains_none_of_the_removed_rows() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-removed-rows-absent";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *({hash})*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);
    commit_all(tmp.path(), "add plan");

    let (_output, receipt) = finalize_check(tmp.path(), &prompt_path);
    assert!(!receipt.is_empty(), "full mode must still write a receipt");

    for removed in [
        "executor-log-scan",
        "test-first-evaluation",
        "test-results-structure",
        "cited-test-existence",
        "pipeline-goal-binding",
    ] {
        assert!(
            !receipt.contains(removed),
            "full-mode receipt must never contain the removed row {removed}: {receipt}"
        );
    }
}

/// Oracle helper: the real dirty-entry count from the exact porcelain
/// invocation the contract names, taken over the same tree finalize-check
/// inspects — never a hardcoded literal that could drift from what the
/// fixture actually produces.
fn count_porcelain_entries(repo: &Path) -> usize {
    let out = Command::new("git")
        .current_dir(repo)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "oracle `git status` must succeed on a real, valid repo"
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

fn finalize_check_with_env(
    repo: &Path,
    target: &Path,
    env: &[(&str, &str)],
) -> (std::process::Output, String) {
    let receipt_path = repo.join("finalize.receipt.md");
    let mut cmd = common::gal_command!("finalize-check");
    cmd.current_dir(repo).args([
        target.to_str().unwrap(),
        "--receipt",
        receipt_path.to_str().unwrap(),
    ]);
    for (key, value) in env {
        cmd.env(key, value);
    }
    let output = cmd.output().unwrap();
    let receipt = fs::read_to_string(&receipt_path).unwrap_or_default();
    (output, receipt)
}

/// Writing the plan+prompt pair (never
/// committed) leaves exactly two new untracked files in the working tree —
/// a deterministic, environment-derived dirty fixture rather than a
/// hardcoded entry count.
#[test]
fn finalize_working_tree_clean_dirty_fixture_fails_naming_entry_count() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-working-tree-dirty";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *({hash})*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);

    let expected_dirty = count_porcelain_entries(tmp.path());
    assert!(
        expected_dirty > 0,
        "fixture must leave a genuinely dirty tree (the unwritten plan/prompt pair)"
    );

    let (_output, receipt) = finalize_check(tmp.path(), &prompt_path);

    let row = extract_receipt_line(&receipt, "working-tree-clean")
        .unwrap_or_else(|| panic!("no working-tree-clean row in receipt: {receipt}"));
    assert!(
        row.contains("| fail |"),
        "a dirty tree must fail the row: {row}"
    );
    assert!(
        row.contains(&expected_dirty.to_string()),
        "row must report the real dirty entry count ({expected_dirty}): {row}"
    );
}

/// Happy path: once the plan/prompt pair is itself committed, the tree the
/// row inspects is genuinely clean and the row must pass.
#[test]
fn finalize_working_tree_clean_clean_fixture_passes() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-working-tree-clean";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *({hash})*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);
    commit_all(tmp.path(), "add plan");
    assert_eq!(
        count_porcelain_entries(tmp.path()),
        0,
        "fixture setup must leave a clean tree before the real assertion"
    );

    let (_output, receipt) = finalize_check(tmp.path(), &prompt_path);

    let row = extract_receipt_line(&receipt, "working-tree-clean")
        .unwrap_or_else(|| panic!("no working-tree-clean row in receipt: {receipt}"));
    assert!(
        row.contains("| pass |"),
        "a clean tree must pass the row: {row}"
    );
}

#[test]
fn finalize_working_tree_clean_is_the_terminal_row_in_both_modes() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    write_project_fixture(tmp.path());
    // The gate writes its evidence view under the pipeline record dir.
    fs::write(tmp.path().join(".gitignore"), ".dev/pipeline/\n").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-working-tree-terminal";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *({hash})*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);
    commit_all(tmp.path(), "add plan");

    let (_, full_receipt) = finalize_check(tmp.path(), &prompt_path);
    let rendered_dirty = {
        let _ = fs::remove_file(tmp.path().join("finalize.receipt.md"));
        count_porcelain_entries(tmp.path())
    };
    assert_eq!(
        rendered_dirty, 0,
        "full finalize must not dirty the tree (no adapter files written)"
    );
    let (_, hygiene_receipt) = finalize_check_hygiene(tmp.path(), &prompt_path);
    let hygiene_dirty = {
        let _ = fs::remove_file(tmp.path().join("finalize-hygiene.receipt.md"));
        count_porcelain_entries(tmp.path())
    };
    assert_eq!(hygiene_dirty, 0, "hygiene finalize must not dirty the tree");

    for (mode, receipt) in [("full", full_receipt), ("hygiene-only", hygiene_receipt)] {
        let names = receipt_check_names(&receipt);
        assert_eq!(
            names.last().copied(),
            Some("working-tree-clean"),
            "{mode} must evaluate working-tree-clean after every preceding in-process operation: {receipt}"
        );
        let row = extract_receipt_line(&receipt, "working-tree-clean").unwrap();
        assert!(
            row.contains("| pass |"),
            "{mode} must pass when working tree is clean: {row}"
        );
    }
}

#[test]
fn finalize_working_tree_clean_passes_in_both_modes_after_rendered_outputs_are_committed() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    write_project_fixture(tmp.path());
    // The gate writes its evidence view under the pipeline record dir.
    fs::write(tmp.path().join(".gitignore"), ".dev/pipeline/\n").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-working-tree-rendered-clean";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *({hash})*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);
    commit_all(tmp.path(), "add plan");

    // Full finalize must pass working-tree-clean directly without needing adapter mutation committed
    let (_, full_receipt_pre) = finalize_check(tmp.path(), &prompt_path);
    let pre_row = extract_receipt_line(&full_receipt_pre, "working-tree-clean").unwrap();
    assert!(
        pre_row.contains("| pass |"),
        "full mode must pass working-tree-clean without needing rendered adapters committed: {pre_row}"
    );
    fs::remove_file(tmp.path().join("finalize.receipt.md")).unwrap();

    let render_out = run_gal(tmp.path(), &["render-adapters"]);
    assert!(
        render_out.status.success(),
        "gal render-adapters failed: {}",
        String::from_utf8_lossy(&render_out.stderr)
    );
    commit_all(tmp.path(), "commit rendered adapters");

    let (_, full_receipt) = finalize_check(tmp.path(), &prompt_path);
    fs::remove_file(tmp.path().join("finalize.receipt.md")).unwrap();
    let (_, hygiene_receipt) = finalize_check_hygiene(tmp.path(), &prompt_path);

    for (mode, receipt) in [("full", full_receipt), ("hygiene-only", hygiene_receipt)] {
        let row = extract_receipt_line(&receipt, "working-tree-clean").unwrap();
        assert!(
            row.contains("| pass |"),
            "{mode} must pass when rendered outputs are committed and stable: {row}"
        );
    }
}

#[test]
fn finalize_working_tree_clean_hygiene_dirty_fixture_fails() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-working-tree-hygiene-dirty";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *({hash})*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);

    let expected_dirty = count_porcelain_entries(tmp.path());
    let (_, receipt) = finalize_check_hygiene(tmp.path(), &prompt_path);
    let row = extract_receipt_line(&receipt, "working-tree-clean")
        .unwrap_or_else(|| panic!("no working-tree-clean row in hygiene receipt: {receipt}"));

    assert!(
        row.contains("| fail |"),
        "a dirty hygiene tree must fail: {row}"
    );
    assert!(
        row.contains(&expected_dirty.to_string()),
        "hygiene row must report the real dirty-entry count ({expected_dirty}): {row}"
    );
}

/// Clearing `PATH` (both casings, for the Windows-insensitive lookup) makes
/// the authoritative `git status` subprocess unfindable — a real spawn
/// failure, not a nonzero exit from a found binary. The row must still fail
/// closed rather than pass or panic the whole command.
#[test]
fn finalize_working_tree_clean_git_spawn_failure_fails_closed() {
    let tmp = make_git_repo();
    fs::write(tmp.path().join("README.md"), "x").unwrap();
    let hash = commit_all(tmp.path(), "init");
    let task = tid(1);
    let slug = "finalize-working-tree-spawn-failure";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *({hash})*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);
    commit_all(tmp.path(), "add plan");

    let (_output, receipt) =
        finalize_check_with_env(tmp.path(), &prompt_path, &[("PATH", ""), ("Path", "")]);

    let row = extract_receipt_line(&receipt, "working-tree-clean")
        .unwrap_or_else(|| panic!("no working-tree-clean row in receipt: {receipt}"));
    assert!(
        row.contains("| fail |"),
        "a `git status` spawn failure must fail the row closed, not pass or panic: {row}"
    );
}

/// A working directory that is deliberately not a Git work tree at all (no
/// `git init`). The `git` binary is still found on `PATH` and spawns
/// successfully, but `git status --porcelain=v1 --untracked-files=all` — like
/// every other authoritative `git` invocation run from that directory — exits
/// nonzero (`fatal: not a git repository`). This is a distinct code path from
/// the spawn-failure fixture above, which never reaches an exit status at
/// all.
#[test]
fn finalize_working_tree_clean_git_nonzero_exit_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let task = tid(1);
    let slug = "finalize-working-tree-nonzero-exit";
    let tasks_body = format!("- [x] {task} — legacy placeholder. *(0000000)*\n");
    let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);

    // Oracle: confirm `git status` really does spawn and exit nonzero from
    // this plain, non-repository directory, rather than assuming it.
    let oracle = Command::new("git")
        .current_dir(tmp.path())
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(
        !oracle.status.success(),
        "fixture must leave `git status` exiting nonzero from a plain non-repo directory"
    );

    let (_output, receipt) = finalize_check(tmp.path(), &prompt_path);

    let row = extract_receipt_line(&receipt, "working-tree-clean")
        .unwrap_or_else(|| panic!("no working-tree-clean row in receipt: {receipt}"));
    assert!(
        row.contains("| fail |"),
        "a nonzero `git status` exit must fail the row closed, not pass or panic: {row}"
    );
}

/// Runs the hygiene check on the L4 cells of the table cases in cases.
fn review_l4_cases(cases: std::ops::Range<usize>) {
    let mut mismatches = Vec::new();
    let table = [
        (
            "finalize-review-l4-valid",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-valid.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-valid.prompt.md:1\"]}}",
            "pass",
        ),
        (
            "finalize-review-l4-any",
            "Any",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-any.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-any.prompt.md:1\"]}}",
            "pass",
        ),
        (
            "finalize-review-l4-host-subagent",
            "host-subagent",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-host-subagent.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-host-subagent.prompt.md:1\"]}}",
            "pass",
        ),
        (
            "finalize-review-l4-false",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":false,\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-false.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-false.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-outer-fail-well-formed",
            "full",
            "FAIL — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-outer-fail-well-formed.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-outer-fail-well-formed.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-na-with-pass",
            "full",
            "N/A — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-na-with-pass.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-na-with-pass.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-not-run",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"not-run\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-not-run.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-not-run.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-empty-location",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-empty-location.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-absolute-location",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\"C:/outside.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-absolute-location.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-missing-line",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-missing-line.prompt.md:99999\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-missing-line.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-unknown-result",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"unknown\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-unknown-result.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-unknown-result.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-inner-fail",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-inner-fail.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"fail\",\"reason\":\"not preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-inner-fail.prompt.md:1\"]}}",
            "fail",
        ),
        (
            "finalize-review-l4-invalid-json",
            "full",
            "PASS — {bad json}",
            "fail",
        ),
        (
            "finalize-review-l4-comment-token",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-comment-token.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-comment-token.prompt.md:1\"]}} <!-- comment -->",
            "fail",
        ),
        (
            "finalize-review-l4-fence-token",
            "full",
            "PASS — ```json {\"new-trust-boundaries\":{},\"guard-preservation\":{}} ```",
            "fail",
        ),
        (
            "finalize-review-l4-na-valid",
            "Any",
            "N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new boundary\",\"evidence\":[\".dev/plans/finalize-review-l4-na-valid.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/finalize-review-l4-na-valid.prompt.md:1\"]}}",
            "pass",
        ),
        (
            "finalize-review-l4-wrong-cell",
            "full",
            "PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/finalize-review-l4-wrong-cell.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/finalize-review-l4-wrong-cell.prompt.md:1\"]}}",
            "fail",
        ),
    ];
    for (slug, independence, l4_cell, expected) in
        table.into_iter().skip(cases.start).take(cases.len())
    {
        let tmp = make_git_repo();
        fs::write(tmp.path().join("README.md"), "evidence\n").unwrap();
        let task_hash = commit_all(tmp.path(), "fixture");
        let task_id = format!("T-{:02}", 1);
        let tasks_body = format!("- [x] {task_id} — fixture. *({task_hash})*\n");
        let prompt_path = write_plan_and_prompt(tmp.path(), slug, &tasks_body);
        let review = format!(
            "\n## Requirements\n\n- [ ] R1 — fixture requirement\n\n\
             ## Review Results\n\n### Finalize Review 2026-10-29\n\n\
             | Requirement | L1 | L2 | L3 | L4 |\n\
             | --- | --- | --- | --- | --- |\n\
             | R1 | PASS — manual review | PASS — file exists | PASS — wired | {l4_cell} |\n\n\
             Review Independence: {independence}\n"
        );
        let review = if slug == "finalize-review-l4-wrong-cell" {
            review.replace(
                "| R1 | PASS — manual review | PASS — file exists | PASS — wired |",
                "| R1 | PASS — manual review | PASS — file exists | {l4_cell} |",
            )
        } else {
            review
        };
        let prompt = fs::read_to_string(&prompt_path).unwrap() + &review;
        fs::write(&prompt_path, prompt).unwrap();

        let receipt_path = tmp.path().join("finalize-hygiene.receipt.md");
        let durable_commit = full_head(tmp.path());
        let source_binary = common::cargo_built_gal_path();
        #[cfg(windows)]
        let binary_name = "gal.exe";
        #[cfg(not(windows))]
        let binary_name = "gal";
        let private_binary = tmp
            .path()
            .join("target/gal-pipeline/bin/test-fixture")
            .join(binary_name);
        fs::create_dir_all(private_binary.parent().unwrap()).unwrap();
        fs::copy(source_binary, &private_binary).unwrap();
        // On Linux, a child forked by a parallel test can briefly inherit the
        // write handle of the just-copied binary, so exec fails with ETXTBSY.
        // Retry until that child has exec'd and the handle is closed.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let output = loop {
            match common::gal_command_at!(&private_binary, "finalize-check")
                .current_dir(tmp.path())
                .args([
                    prompt_path.to_str().unwrap(),
                    "--hygiene-only",
                    "--durable-commit",
                    &durable_commit,
                    "--receipt",
                    receipt_path.to_str().unwrap(),
                ])
                .output()
            {
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                result => break result.unwrap(),
            }
        };
        let receipt = fs::read_to_string(receipt_path).unwrap_or_default();
        let row = extract_receipt_line(&receipt, "finalize-review-shape").unwrap_or_else(|| {
            panic!(
                "no finalize-review-shape row in receipt: {receipt}; stdout: {}; stderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        if !row.contains(&format!("| {expected} |")) {
            mismatches.push(format!("{slug}: expected {expected}, observed {row}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn finalize_review_shape_cli_requires_l4_json_evidence_cases_1_to_6() {
    review_l4_cases(0..6);
}

#[test]
fn finalize_review_shape_cli_requires_l4_json_evidence_cases_7_to_12() {
    review_l4_cases(6..12);
}

#[test]
fn finalize_review_shape_cli_requires_l4_json_evidence_cases_13_to_17() {
    review_l4_cases(12..17);
}

/// The authoritative-check JSON of this repository. It is read from the tracked
/// `AGENTS.md` projection, because a public release snapshot has no `.dev/`.
fn repository_check_configuration() -> &'static str {
    include_str!("../../../AGENTS.md")
        .split_once("<!-- gal:authoritative-check -->")
        .unwrap()
        .1
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0
}

fn repository_documentation_policy() -> serde_json::Value {
    let configuration: serde_json::Value =
        serde_json::from_str(repository_check_configuration()).unwrap();
    let mut policy = configuration["documentation"].clone();
    policy["command"] = serde_json::json!(policy["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command
            .as_str()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>())
        .collect::<Vec<_>>());
    policy
}

fn documentation_finalize_fixture(real_config: bool) -> (TempDir, PathBuf, String) {
    let repo = make_git_repo();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["checkout", "-B", "main"]);
    fs::create_dir_all(repo.path().join(".dev/plans")).unwrap();
    fs::create_dir_all(repo.path().join("docs")).unwrap();
    fs::write(
        repo.path().join(".gitignore"),
        ".dev/pipeline/\nhome/\ntarget/\n*.receipt.md\n",
    )
    .unwrap();
    let (document, commands, policy) = if real_config {
        fs::create_dir_all(repo.path().join("tools/writing")).unwrap();
        fs::write(
            repo.path().join("tools/writing/check.mjs"),
            "console.log('fixture writing check');\n",
        )
        .unwrap();
        fs::write(
            repo.path().join("tools/writing/check-recurring.mjs"),
            "console.log('fixture recurring check');\n",
        )
        .unwrap();
        fs::write(repo.path().join(".dev/mistake-register.md"), "# Fixture\n").unwrap();
        // The claims table of the plan registers the line that the task changes.
        fs::write(
            repo.path().join(".dev/plans/documentation.claims.md"),
            "| ID | Document | Claim | Code | Proof |\n|---|---|---|---|---|\n\
             | C1 | README.md:1-1 | Updated guide | tools/writing/check.mjs | rationale: fixture |\n",
        )
        .unwrap();
        fs::write(
            repo.path().join(".dev/project.md"),
            format!(
                "<!-- gal:authoritative-check -->
```json{}```
",
                repository_check_configuration()
            ),
        )
        .unwrap();
        let policy = repository_documentation_policy();
        let commands = policy["command"]
            .as_array()
            .unwrap()
            .iter()
            .map(|command| {
                let parts = command.as_array().unwrap();
                format!(
                    "`{}`",
                    parts
                        .iter()
                        .map(|part| part.as_str().unwrap())
                        .collect::<Vec<_>>()
                        .join(" ")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        ("README.md", commands, policy)
    } else {
        fs::write(repo.path().join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --invalid-program-check\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\",\"git --version\"]}}\n```\n").unwrap();
        (
            "docs/guide.rst",
            "`node --version`, `git --version`".to_owned(),
            serde_json::json!({"paths":["docs/"],"command":[["node","--version"],["git","--version"]]}),
        )
    };
    fs::write(repo.path().join(document), "Original guide\n").unwrap();
    let task = tid(1);
    let probe = task.replacen('T', "TP", 1);
    let text = format!(
        "# Documentation fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide describes the feature.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: `{document}`\n  - **Change**: Update the guide.\n  - **Acceptance**: {commands}\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | {commands} | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
    );
    let prompt = repo.path().join(".dev/plans/documentation.prompt.md");
    let text = text.replace(
        "## Success Criteria",
        "## Requirements\n\n- [ ] R1 — The guide describes the feature.\n\n## Success Criteria",
    );
    fs::write(&prompt, &text).unwrap();
    fs::write(prompt.with_file_name("documentation.md"), &text).unwrap();
    fs::write(
        repo.path().join(".dev/state.md"),
        "| documentation | .dev/plans/documentation.prompt.md |\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "fixture base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-b", "documentation"]);
    fs::write(repo.path().join(document), "Updated guide\n").unwrap();
    git(&["add", document]);
    git(&["commit", "-q", "-m", "update guide"]);
    let head = git(&["rev-parse", "HEAD"]);
    fs::write(
        &prompt,
        text.replace(
            "Task Base Commit: pending",
            &format!("Task Base Commit: {base}"),
        )
        .replace(
            "Task Final Commit: pending",
            &format!("Task Final Commit: {head}"),
        ),
    )
    .unwrap();
    let root = repo.path().join(".dev/pipeline/documentation");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("preflight.receipt.md"),
        "host: none\ndispatch_mode: routed\nrun_id: documentation-run\n",
    )
    .unwrap();
    let content = serde_json::json!({"documentation_binding":{"candidate_head":base,"integration_head":base,"common_base":base,"policy_sha256":pipeline::usage::digest_bytes(&serde_json::to_vec(&policy).unwrap()),"prompt_snapshot":text,"source_snapshot":text}});
    let store = pipeline::report::EvidenceStore::open(&repo.path().join(".git")).unwrap();
    store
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
            content_hash: pipeline::usage::digest_bytes(&serde_json::to_vec(&content).unwrap()),
            content,
        })
        .unwrap();
    (repo, prompt, task)
}

fn accept_documentation_finalize_evidence_with_config(real_config: bool) -> (TempDir, PathBuf) {
    let (repo, prompt, task) = documentation_finalize_fixture(real_config);
    let root = repo.path().join(".dev/pipeline/documentation");
    let test_entry = || {
        common::gal_command!("pipeline")
            .current_dir(repo.path())
            .env("HOME", repo.path().join("home"))
            .env("USERPROFILE", repo.path().join("home"))
            .args([prompt.to_str().unwrap(), "--phase", "test", "--task", &task])
            .output()
            .unwrap()
    };
    let output = test_entry();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let action: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("documentation-action.json")).unwrap()).unwrap();
    let checkpoint = &action["checkpoint"];
    let checks = action["selection"]["commands"].as_array().unwrap().iter().map(|command| {
        let parts = command.as_array().unwrap().iter().map(|part| part.as_str().unwrap()).collect::<Vec<_>>();
        let output = Command::new(parts[0]).current_dir(repo.path()).args(&parts[1..]).output().unwrap();
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        serde_json::json!({"check_id":action["selection"]["checks"][0],"command":command,"exit_code":0,"output":output,"output_sha256":pipeline::usage::digest_bytes(output.as_bytes())})
    }).collect::<Vec<_>>();
    let receipt = serde_json::json!({"receipt_id":"documentation-receipt","checkpoint_id":checkpoint["checkpoint_id"],"revision":checkpoint["revision"],"prompt_sha256":checkpoint["prompt_sha256"],"execution_binding_sha256":checkpoint["execution_binding_sha256"],"commit":checkpoint["commit"],"accepted":true,
        "documentation":{"selection":action["selection"],"checks":checks}});
    fs::write(
        root.join("orchestrator-receipt.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    let output = test_entry();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let task_commit = receipt["commit"].as_str().unwrap();
    let checked = fs::read_to_string(&prompt).unwrap().replace(
        &format!("- [ ] {task} — Update the guide"),
        &format!("- [x] {task} — Update the guide *({task_commit})*"),
    );
    fs::write(&prompt, &checked).unwrap();
    fs::write(prompt.with_file_name("documentation.md"), &checked).unwrap();
    commit_all(repo.path(), "record documentation evidence");
    (repo, prompt)
}

fn accept_documentation_finalize_evidence() -> (TempDir, PathBuf) {
    accept_documentation_finalize_evidence_with_config(false)
}

#[test]
fn finalize_selects_repository_documentation_config() {
    let (repo, prompt) = accept_documentation_finalize_evidence_with_config(true);
    let (_, receipt) = finalize_check(repo.path(), &prompt);
    assert!(receipt.contains("\"route\":\"documentation\""), "{receipt}");
    for command in repository_documentation_policy()["command"]
        .as_array()
        .unwrap()
    {
        let command = command
            .as_array()
            .unwrap()
            .iter()
            .map(|part| part.as_str().unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            receipt.contains(&format!(
                "| authoritative-command | pass | {command} | exit_status=0"
            )),
            "{receipt}"
        );
    }
    assert!(
        !receipt.contains("| authoritative-command | pass | cargo test --workspace"),
        "{receipt}"
    );
}

#[test]
fn finalize_selects_live_documentation_commands_and_reselects_unsafe_changes() {
    let (repo, prompt) = accept_documentation_finalize_evidence();
    let (_, receipt) = finalize_check(repo.path(), &prompt);
    assert!(receipt.contains("\"route\":\"documentation\""), "{receipt}");
    assert!(
        receipt.contains("| authoritative-command | pass | node --version | exit_status=0"),
        "{receipt}"
    );
    assert!(
        receipt
            .find("| authoritative-command | pass | node --version")
            .unwrap()
            < receipt
                .find("| authoritative-command | pass | git --version")
                .unwrap()
    );
    assert!(
        !receipt.contains("| authoritative-command | fail | git --invalid-program-check"),
        "{receipt}"
    );
    assert!(receipt.contains(&full_head(repo.path())), "{receipt}");
    fs::write(
        repo.path().join("docs/guide.rst"),
        "Uncommitted review fix\n",
    )
    .unwrap();
    let (_, receipt) = finalize_check(repo.path(), &prompt);
    assert!(receipt.contains("\"route\":\"program\""), "{receipt}");
    assert!(
        receipt.contains("uncommitted changes require full verification"),
        "{receipt}"
    );
    assert!(
        receipt.contains("| authoritative-command | fail | git --invalid-program-check"),
        "{receipt}"
    );
    git(repo.path(), &["checkout", "--", "docs/guide.rst"]);
    let project = repo.path().join(".dev/project.md");
    fs::write(
        &project,
        format!(
            "{}\n## Constraints\nChanged behavior\n",
            fs::read_to_string(&project).unwrap()
        ),
    )
    .unwrap();
    commit_all(repo.path(), "change project constraints");
    let (_, receipt) = finalize_check(repo.path(), &prompt);
    assert!(receipt.contains("\"route\":\"program\""), "{receipt}");
    assert!(
        receipt.contains("| authoritative-command | fail | git --invalid-program-check"),
        "{receipt}"
    );
}

// One test per case, so each test stays well under the limit of one test unit, also when the
// machine is busy.
#[test]
fn finalize_uses_full_commands_for_mixed_history() {
    check_full_commands_case("mixed");
}

#[test]
fn finalize_uses_full_commands_for_a_tainted_plan() {
    check_full_commands_case("tainted-plan");
}

#[test]
fn finalize_uses_full_commands_for_missing_evidence() {
    check_full_commands_case("missing-evidence");
}

#[test]
fn finalize_uses_full_commands_for_a_missing_base() {
    check_full_commands_case("missing-base");
}

#[test]
fn finalize_uses_full_commands_for_an_index_only_update() {
    check_full_commands_case("index-only");
}

fn check_full_commands_case(change: &str) {
    let (repo, prompt) = accept_documentation_finalize_evidence();
    match change {
        "mixed" => {
            // Split so the caller scan does not read the fixture source as a definition.
            let reader = concat!("fn", " read_guide() {}\n");
            fs::write(repo.path().join("reader.rs"), reader).unwrap();
            commit_all(repo.path(), "add a program reader");
        }
        "tainted-plan" => {
            let text = fs::read_to_string(&prompt)
                .unwrap()
                .replace("Update the guide.", "Change program behavior.");
            fs::write(&prompt, text).unwrap();
            commit_all(repo.path(), "change the bound goal");
        }
        "missing-evidence" => {
            fs::remove_file(
                repo.path()
                    .join(".dev/pipeline/documentation")
                    .join(tid(1))
                    .join("documentation-accepted.json"),
            )
            .unwrap();
        }
        "missing-base" => git(repo.path(), &["branch", "-D", "main"]),
        "index-only" => {
            let project = repo.path().join(".dev/project.md");
            fs::write(
                &project,
                format!(
                    "{}\n## Verified Facts\nUnattributed index update\n",
                    fs::read_to_string(&project).unwrap()
                ),
            )
            .unwrap();
            commit_all(repo.path(), "update an unproven index");
        }
        _ => unreachable!(),
    }
    let (_, receipt) = finalize_check(repo.path(), &prompt);
    assert!(
        receipt.contains("\"route\":\"program\""),
        "{change}: {receipt}"
    );
    assert!(
        receipt.contains("| authoritative-command | fail | git --invalid-program-check"),
        "{change}: {receipt}"
    );
}

#[test]
fn finalize_rechecks_the_plan_contract_after_commands_run() {
    let repo = make_git_repo();
    write_project_fixture(repo.path());
    let prompt = write_plan_and_prompt(repo.path(), "command-change", "");
    fs::write(repo.path().join("change-plan.cjs"),
        "const fs = require('fs'); const path = '.dev/plans/command-change.prompt.md'; fs.appendFileSync(path, '\\n## Changed Contract\\nNew requirement\\n');\n").unwrap();
    let project = repo.path().join(".dev/project.md");
    fs::write(
        &project,
        fs::read_to_string(&project)
            .unwrap()
            .replace("git --version", "node change-plan.cjs"),
    )
    .unwrap();
    fs::write(
        repo.path().join(".gitignore"),
        ".dev/pipeline/\n*.receipt.md\n",
    )
    .unwrap();
    commit_all(repo.path(), "bind the command fixture");
    let (_, receipt) = finalize_check(repo.path(), &prompt);
    assert!(
        receipt.contains("| authoritative-command | pass | node change-plan.cjs"),
        "{receipt}"
    );
    assert!(
        receipt.contains("| verification-selection-current | fail |"),
        "{receipt}"
    );
}

#[test]
fn finalize_review_order_no_route_no_pin_stops() {
    let (repo, prompt) = accept_documentation_finalize_evidence();
    finalize_check(repo.path(), &prompt);
    let output = common::gal_command!("pipeline")
        .current_dir(repo.path())
        .env("HOME", repo.path().join("home"))
        .env("USERPROFILE", repo.path().join("home"))
        .env_remove("GAL_HOME")
        .args([prompt.to_str().unwrap(), "--phase", "finalize-review"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stderr.contains("finalize review runs on a host-subagent pin or the AUDITOR route"),
        "{stderr}"
    );
    assert!(stderr.contains("--dispatch host-subagent"), "{stderr}");
    assert!(stderr.contains("configure an AUDITOR route"), "{stderr}");
    assert!(!stdout.contains("FINALIZE_REVIEW_INPUT:"), "{stdout}");
}

#[test]
fn finalize_review_order_abandon_under_host_pin_with_route() {
    let (repo, prompt) = accept_documentation_finalize_evidence();
    finalize_check(repo.path(), &prompt);
    let slug = prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
        .unwrap();
    let scope = repo.path().join(".dev/pipeline").join(slug);
    fs::create_dir_all(&scope).unwrap();
    let config = repo.path().join("home/.gal/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.json"),
        r#"{"executorRouting":{"executors":{"codex":"fixture"},"pipeline":{"AUDITOR":{"executor":"codex"}}}}"#,
    )
    .unwrap();
    let abandon = |dispatch_mode: &str| {
        fs::write(
            scope.join("preflight.receipt.md"),
            format!("host: claude\ndispatch_mode: {dispatch_mode}\nrun_id: abandon-run\n"),
        )
        .unwrap();
        common::gal_command!("pipeline")
            .current_dir(repo.path())
            .env("HOME", repo.path().join("home"))
            .env("USERPROFILE", repo.path().join("home"))
            .env_remove("GAL_HOME")
            .args([
                prompt.to_str().unwrap(),
                "--phase",
                "finalize-review",
                "--abandon",
                "attempt-1",
            ])
            .output()
            .unwrap()
    };

    let routed = abandon("routed");
    let stderr = String::from_utf8_lossy(&routed.stderr);
    assert!(
        stderr.contains("--abandon requires a host-subagent pin"),
        "the AUDITOR route must be in effect: {stderr}"
    );

    let pinned = abandon("host-subagent");
    let stdout = String::from_utf8_lossy(&pinned.stdout);
    let stderr = String::from_utf8_lossy(&pinned.stderr);
    assert_eq!(pinned.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(stderr.contains("host abandon failed"), "{stdout}\n{stderr}");
}

/// Runs the full gate so the receipt lands where hygiene mode reads it, and returns the
/// recorded selection binding.
fn finalize_l1_gate(repo: &Path, prompt: &Path) -> serde_json::Value {
    run_gal(repo, &["finalize-check", prompt.to_str().unwrap()]);
    let slug = prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
        .unwrap();
    let receipt = fs::read_to_string(
        repo.join(".dev/pipeline")
            .join(slug)
            .join("finalize-check.receipt.md"),
    )
    .unwrap();
    let binding = receipt
        .lines()
        .find_map(|line| {
            line.strip_prefix("| verification-selection | pass | — | ")
                .and_then(|line| line.strip_suffix(" |"))
        })
        .unwrap_or_else(|| panic!("no selection row: {receipt}"));
    serde_json::from_str(binding).unwrap()
}

/// Writes a review whose L1 cell is `l1` and returns the hygiene `finalize-review-shape` row.
fn finalize_l1_shape_row(repo: &Path, prompt: &Path, l1: &str) -> String {
    let text = fs::read_to_string(prompt).unwrap();
    let text = text
        .split(
            "
## Review Results",
        )
        .next()
        .unwrap();
    let location = format!(
        ".dev/plans/{}:1",
        prompt.file_name().unwrap().to_str().unwrap()
    );
    let result = serde_json::json!({"result":"pass","reason":"reviewed","evidence":[location]});
    let l4 = serde_json::json!({"new-trust-boundaries":result,"guard-preservation":result});
    fs::write(
        prompt,
        format!(
            "{text}
## Review Results

### Finalize Review 2026-11-28

             | Requirement | L1 | L2 | L3 | L4 |
| --- | --- | --- | --- | --- |
             | R1 | PASS — {l1} | PASS — file exists | PASS — wired | PASS — {l4} |

             Review Independence: full
"
        ),
    )
    .unwrap();
    let (_, receipt) = finalize_check_hygiene(repo, prompt);
    extract_receipt_line(&receipt, "finalize-review-shape")
        .unwrap_or_else(|| panic!("no finalize-review-shape row: {receipt}"))
        .to_owned()
}

const FINALIZE_L1_COMPLETE: &str =
    "diff docs/guide.rst, output of node --version and git --version";
const FINALIZE_L1_PARTIAL: &str = "diff docs/guide.rst, output of node --version";

/// Gates a documentation route, applies `rewrite` to the project config, and proves that
/// both a complete and an incomplete review keep their shape rows.
fn finalize_l1_rows_survive(rewrite: &str) {
    let (repo, prompt) = accept_documentation_finalize_evidence();
    let binding = finalize_l1_gate(repo.path(), &prompt);
    assert_eq!(
        binding["documentation_commands"],
        serde_json::json!(["node --version", "git --version"]),
        "{binding}"
    );
    let rows = || {
        [FINALIZE_L1_COMPLETE, FINALIZE_L1_PARTIAL]
            .map(|l1| finalize_l1_shape_row(repo.path(), &prompt, l1))
    };
    let before = rows();
    assert!(before[0].contains("| pass |"), "{}", before[0]);
    assert!(before[1].contains("| fail |"), "{}", before[1]);
    fs::write(repo.path().join(".dev/project.md"), rewrite).unwrap();
    assert_eq!(rows(), before);
}

#[test]
fn finalize_l1_uses_selected_commands() {
    finalize_l1_rows_survive("<!-- gal:authoritative-check -->
```json
{\"command\":[\"git --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"doc-extra --check\"]}}
```
");
}

#[test]
fn finalize_l1_survives_a_deleted_documentation_config() {
    finalize_l1_rows_survive(
        "<!-- gal:authoritative-check -->
```json
{\"command\":[\"git --version\"]}
```
",
    );
}

#[test]
fn finalize_l1_program_route_cites_no_program_command() {
    let repo = make_git_repo();
    fs::create_dir_all(repo.path().join(".dev")).unwrap();
    fs::write(repo.path().join(".dev/project.md"), "<!-- gal:authoritative-check -->
```json
{\"command\":[\"cargo clippy\",\"node --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}
```
").unwrap();
    fs::write(
        repo.path().join(".gitignore"),
        ".dev/pipeline/
*.receipt.md
",
    )
    .unwrap();
    let task = tid(1);
    let prompt = write_plan_and_prompt(
        repo.path(),
        "program-route",
        &format!(
            "- [x] {task} — fixture

## Requirements

- [ ] R1 — fixture requirement

## Test Plan

| ID | Type | Description | Covers |
| --- | --- | --- | --- |
| content-check | documentation | Inspect the guide | {task} |
"
        ),
    );
    commit_all(repo.path(), "fixture");
    let binding = finalize_l1_gate(repo.path(), &prompt);
    assert_eq!(binding["route"], "program", "{binding}");
    assert_eq!(
        binding["commands"],
        serde_json::json!(["cargo clippy", "node --version"]),
        "{binding}"
    );
    assert_eq!(
        binding["documentation_commands"],
        serde_json::json!(["node --version"]),
        "{binding}"
    );
    let row = finalize_l1_shape_row(repo.path(), &prompt, FINALIZE_L1_PARTIAL);
    assert!(row.contains("| pass |"), "{row}");
}

fn rev(repo: &Path, revision: &str) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", revision])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A feature branch off `integ` whose plan declares `Integration Branch: integ`.
/// The authoritative command runs while the gate is open, so it can move the
/// integration branch during the gate. Returns the common base with `integ`.
fn integration_fixture(root: &Path, slug: &str, moving_command: &str) -> (PathBuf, String) {
    fs::write(
        root.join(".gitignore"),
        ".dev/pipeline/\nfinalize.receipt.md\n",
    )
    .unwrap();
    let dev = root.join(".dev");
    fs::create_dir_all(&dev).unwrap();
    fs::write(
        dev.join("project.md"),
        format!("<!-- gal:authoritative-check -->\n```json\n{{\n  \"command\": [\"git --version\", \"{moving_command}\"]\n}}\n```\n"),
    )
    .unwrap();
    let prompt = write_plan_and_prompt_with_status(root, slug, "Integration Branch: integ\n", "");
    commit_all(root, "init");
    git(root, &["checkout", "-q", "-b", "integ"]);
    fs::write(root.join("integ.txt"), "integ").unwrap();
    commit_all(root, "integ work");
    let base = full_head(root);
    git(root, &["checkout", "-q", "-b", "integ-next"]);
    fs::write(root.join("next.txt"), "next").unwrap();
    commit_all(root, "later integ work");
    git(root, &["checkout", "-q", "-b", "feature", "integ"]);
    fs::write(root.join("feature.txt"), "feature").unwrap();
    commit_all(root, "feature work");
    (prompt, base)
}

/// The selection binds the declared branch and its common base, not main and
/// not the branch tip. The tip moves during the gate and the gate stays current.
#[test]
fn finalize_binds_the_declared_integration_branch_and_tolerates_a_moving_tip() {
    let tmp = make_git_repo();
    let root = tmp.path();
    let (prompt, base) =
        integration_fixture(root, "integ-target", "git branch -f integ integ-next");
    let (output, receipt) = finalize_check(root, &prompt);
    let selection = extract_receipt_line(&receipt, "verification-selection").unwrap_or_default();
    assert!(
        selection.contains(r#""integration_branch":"integ""#),
        "{selection}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        selection.contains(&format!(r#""diff_base":"{base}""#)),
        "{selection}"
    );
    assert!(selection.contains(r#""tree":""#), "{selection}");
    assert!(!selection.contains("integration_revision"), "{selection}");
    assert_eq!(
        rev(root, "integ"),
        rev(root, "integ-next"),
        "the command moved the tip during the gate"
    );
    assert!(
        receipt.contains("| authoritative-command | pass | git branch -f integ integ-next |"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("verification-selection-current"),
        "a moved integration tip must not invalidate the selection: {receipt}"
    );
}

/// A common base that changes during the gate still invalidates the selection.
#[test]
fn finalize_fails_when_the_common_base_changes_during_the_gate() {
    let tmp = make_git_repo();
    let root = tmp.path();
    let (prompt, _) = integration_fixture(root, "integ-base", "git branch -f integ main");
    let (_, receipt) = finalize_check(root, &prompt);
    assert!(
        receipt.contains("| verification-selection-current | fail |"),
        "{receipt}"
    );
}

/// The merge step reuses the gate when nothing new arrived. After the
/// integration branch moves, it runs only the tests the merge diff affects.
/// A plan without `Integration Branch:` merges `main`.
#[test]
fn finalize_merge_step_reruns_only_the_tests_the_merge_affects() {
    let repo = LaunchRepo::launch_repo_new(
        "merge-step",
        &[("core", None), ("app", Some("core")), ("other", None)],
        "",
    );
    let root = repo.launch_repo_root();
    write_crate_source(
        &root,
        "core",
        &format!(
            "{}pub const CHANGED: u8 = 1;\n",
            launch_source("core", &[("marker", "")])
        ),
    );
    commit_all(&root, "change core");
    let gate = full_head(&root);

    let receipt = repo.launch_repo_merge_step(&gate);
    assert!(
        receipt.contains("| integration-merge | pass |")
            && receipt.contains("nothing new arrived from main"),
        "{receipt}"
    );
    assert!(receipt.contains("mode: integration-merge"), "{receipt}");
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");

    git(&root, &["checkout", "-q", "main"]);
    repo.launch_repo_change("other", &[("marker", ""), ("moved", "")]);
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["merge", "-q", "--no-edit", "main"]);
    let receipt = repo.launch_repo_merge_step(&gate);
    assert_eq!(
        repo.launch_repo_launches(),
        ["other::marker", "other::moved"],
        "{receipt}"
    );
    assert!(
        receipt.contains("| authoritative-command | pass | git --version |"),
        "{receipt}"
    );
    assert!(engine_run_record(&receipt)["units"].is_array());
    assert!(
        receipt.contains("| integration-history | pass |"),
        "{receipt}"
    );
    assert!(receipt.contains("overall: pass"), "{receipt}");

    fs::write(root.join("crates/core/src/extra.rs"), "").unwrap();
    commit_all(&root, "feature work after the gate");
    let receipt = repo.launch_repo_merge_step(&gate);
    assert!(
        receipt.contains("| integration-merge | fail |")
            && receipt.contains("did not come from main"),
        "{receipt}"
    );
}

const EVIDENCE_FINALIZE_SLUG: &str = "evidence-finalize";
const EVIDENCE_FINALIZE_ACCEPTANCE: &str = "cargo test -p evapp --lib tests::app_ok -- --exact";

/// A feature branch with one task whose Acceptance names one counted test.
/// Package evapp depends on package evcore, and the counter file sits outside
/// the repo.
struct EvidenceFinalizeCase {
    temp: TempDir,
    prompt: PathBuf,
    task: String,
}

impl EvidenceFinalizeCase {
    fn evidence_finalize_root(&self) -> PathBuf {
        self.temp.path().join("r")
    }

    fn evidence_finalize_counter(&self) -> PathBuf {
        self.temp.path().join("counter.txt")
    }

    fn evidence_finalize_launches(&self) -> usize {
        fs::read_to_string(self.evidence_finalize_counter())
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn evidence_finalize_gal(&self, args: &[&str]) -> std::process::Output {
        common::gal_command!(args[0])
            .current_dir(self.evidence_finalize_root())
            .env("EV_COUNTER_FILE", self.evidence_finalize_counter())
            .args(&args[1..])
            .output()
            .unwrap()
    }

    /// One engine task run with the pointer that the pipeline TEST phase
    /// writes for it.
    fn evidence_finalize_engine_run(&self) {
        let prompt = format!(".dev/plans/{EVIDENCE_FINALIZE_SLUG}.prompt.md");
        let output = self.evidence_finalize_gal(&[
            "test-run", "--prompt", &prompt, "--mode", "task", "--task", &self.task,
        ]);
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let record = stdout
            .lines()
            .find_map(|line| line.strip_prefix("TEST_RUN: "))
            .unwrap_or_else(|| panic!("no TEST_RUN line: {stdout}"))
            .trim();
        let directory = self
            .evidence_finalize_root()
            .join(".dev/pipeline")
            .join(EVIDENCE_FINALIZE_SLUG)
            .join(&self.task);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("test-run.current.json"),
            serde_json::json!({"run": record, "head": full_head(&self.evidence_finalize_root())})
                .to_string(),
        )
        .unwrap();
        assert_eq!(self.evidence_finalize_launches(), 1, "{stdout}");
    }

    /// The commit after the task, which changes only files under `.dev/plans/`.
    fn evidence_finalize_plans_commit(&self) {
        let repo = self.evidence_finalize_root();
        commit_all(&repo, "record the plan");
        let changed = Command::new("git")
            .current_dir(&repo)
            .args(["diff", "--name-only", "HEAD~1", "HEAD"])
            .output()
            .unwrap();
        let changed = String::from_utf8(changed.stdout).unwrap();
        assert!(
            !changed.is_empty() && changed.lines().all(|path| path.starts_with(".dev/plans/")),
            "{changed}"
        );
    }

    /// Runs finalize-check and returns its receipt and the selection row.
    fn evidence_finalize_receipt(&self) -> (String, String) {
        let receipt_path = self.evidence_finalize_root().join("finalize.receipt.md");
        let output = self.evidence_finalize_gal(&[
            "finalize-check",
            self.prompt.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ]);
        let receipt =
            fs::read_to_string(&receipt_path).unwrap_or_else(|error| panic!("{error}: {output:?}"));
        let selection = extract_receipt_line(&receipt, "verification-selection")
            .unwrap_or_else(|| panic!("no selection row: {receipt}"))
            .to_owned();
        (receipt, selection)
    }

    fn evidence_finalize_assert_rerun(&self, receipt: &str) {
        assert!(
            !receipt.contains("| verification-selection-current |"),
            "the selection must read the same after the commands ran: {receipt}"
        );
        assert!(
            receipt.contains("| authoritative-command | pass | \u{2014} | test engine: "),
            "{receipt}"
        );
    }
}

fn evidence_finalize_core(value: &str) -> String {
    format!("pub {} value() -> u32 {{ {value} }}\n", "fn")
}

fn evidence_finalize_case() -> EvidenceFinalizeCase {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("r");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    write_crate(&repo, "evcore", &evidence_finalize_core("1"));
    let counted = format!(
        "#[cfg(test)]\nmod tests {{\n    #[test]\n    {} app_ok() {{\n        let path = std::env::var(\"EV_COUNTER_FILE\").unwrap();\n        let mut file = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap();\n        std::io::Write::write_all(&mut file, b\"app_ok\\n\").unwrap();\n        assert!(evcore::value() > 0);\n    }}\n}}\n",
        "fn"
    );
    write_crate(&repo, "evapp", &counted);
    let manifest = repo.join("crates/evapp/Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!("{text}\n[dependencies]\nevcore = {{ path = \"../evcore\" }}\n"),
    )
    .unwrap();
    fs::write(
        repo.join(".gitignore"),
        "target/\n.dev/pipeline/\nfinalize.receipt.md\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join(".dev")).unwrap();
    fs::write(
        repo.join(".dev/project.md"),
        "<!-- gal:authoritative-check -->\n```json\n{\n  \"command\": [\"cargo test --workspace\", \"git --version\"]\n}\n```\n",
    )
    .unwrap();
    assert!(Command::new("cargo")
        .current_dir(&repo)
        .args(["generate-lockfile", "--offline"])
        .status()
        .unwrap()
        .success());
    let task = tid(1);
    let tasks = format!(
        "- [x] {task} — Check the app\n  - **Acceptance**: `{EVIDENCE_FINALIZE_ACCEPTANCE}`\n"
    );
    let prompt = write_plan_and_prompt(&repo, EVIDENCE_FINALIZE_SLUG, &tasks);
    commit_all(&repo, "base");
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    // Only the execution prompt changes now, which the task run accepts as
    // uncommitted.
    let head = full_head(&repo);
    let text = fs::read_to_string(&prompt).unwrap();
    let recorded = format!("Task Base Commit: {head}\nTask Final Commit: {head}\n\n## Tasks\n");
    fs::write(&prompt, text.replacen("## Tasks\n", &recorded, 1)).unwrap();
    EvidenceFinalizeCase { temp, prompt, task }
}

#[test]
fn evidence_finalize_plans_only_commit_reuses_the_task_result() {
    let case = evidence_finalize_case();
    case.evidence_finalize_engine_run();
    case.evidence_finalize_plans_commit();
    let (receipt, selection) = case.evidence_finalize_receipt();
    assert!(
        selection.contains(&format!(
            "the task-level evidence query passed on the HEAD tree, for [{}: {EVIDENCE_FINALIZE_ACCEPTANCE}]",
            case.task
        )),
        "{receipt}"
    );
    assert!(
        selection.contains("the query did not pass, for []"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("| cargo test -p evapp"),
        "the reused Acceptance ran: {receipt}"
    );
    assert_eq!(case.evidence_finalize_launches(), 1, "{receipt}");
}

#[test]
fn evidence_finalize_dependency_change_reruns_the_task_and_lists_the_missed_unit() {
    let case = evidence_finalize_case();
    case.evidence_finalize_engine_run();
    case.evidence_finalize_plans_commit();
    let repo = case.evidence_finalize_root();
    write_crate(&repo, "evcore", &evidence_finalize_core("2"));
    commit_all(&repo, "change the dependency");
    let (receipt, selection) = case.evidence_finalize_receipt();
    assert!(
        selection.contains(&format!(
            "the query did not pass, for [{}: unit-miss: unit ",
            case.task
        )),
        "{receipt}"
    );
    assert!(
        selection.contains(" key {")
            && selection.contains("evapp")
            && selection.contains("reason input-changed"),
        "{receipt}"
    );
    case.evidence_finalize_assert_rerun(&receipt);
    assert!(case.evidence_finalize_launches() > 1, "{receipt}");
}

#[test]
fn evidence_finalize_rewritten_index_entry_reruns_the_task_as_record_corrupt() {
    let case = evidence_finalize_case();
    case.evidence_finalize_engine_run();
    case.evidence_finalize_plans_commit();
    let index = case
        .evidence_finalize_root()
        .join(".git/gal/test-evidence/v1");
    let mut rewritten = 0;
    for unit in fs::read_dir(&index).unwrap() {
        for entry in fs::read_dir(unit.unwrap().path()).unwrap() {
            let path = entry.unwrap().path();
            let mut value: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            value["build_id"] = serde_json::json!("rewritten");
            fs::write(&path, value.to_string()).unwrap();
            rewritten += 1;
        }
    }
    assert!(rewritten > 0, "no index entry under {}", index.display());
    let (receipt, selection) = case.evidence_finalize_receipt();
    assert!(
        selection.contains(&format!(
            "the query did not pass, for [{}: unit-miss: unit ",
            case.task
        )) && selection.contains("reason record-corrupt"),
        "{receipt}"
    );
    case.evidence_finalize_assert_rerun(&receipt);
    assert_eq!(case.evidence_finalize_launches(), 2, "{receipt}");
}

#[test]
fn evidence_finalize_task_without_a_run_record_reruns_and_states_the_reason() {
    let case = evidence_finalize_case();
    case.evidence_finalize_plans_commit();
    let (receipt, selection) = case.evidence_finalize_receipt();
    assert!(
        selection.contains(&format!(
            "the query did not pass, for [{}: no-run-record]",
            case.task
        )),
        "{receipt}"
    );
    case.evidence_finalize_assert_rerun(&receipt);
    assert_eq!(case.evidence_finalize_launches(), 1, "{receipt}");
}

#[test]
fn finalize_round_one_lists_every_failure() {
    let repo = LaunchRepo::launch_repo_new(
        "round-failures",
        &[("core", None), ("alpha", None), ("beta", None)],
        "",
    );
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    repo.launch_repo_change("alpha", &[("alpha_broken", "panic!(\"alpha\");")]);
    repo.launch_repo_change("beta", &[("beta_broken", "panic!(\"beta\");")]);
    let receipt = repo.launch_repo_finalize();
    let rows = failed_test_rows(&receipt);
    assert_eq!(rows.len(), 2, "{receipt}");
    for package in ["alpha", "beta"] {
        let command = format!("| cargo test -p {package} --lib |");
        assert_eq!(
            rows.iter().filter(|row| row.contains(&command)).count(),
            1,
            "{receipt}"
        );
    }
    let list = extract_receipt_line(&receipt, "finalize-failure-list").unwrap_or_default();
    assert!(
        list.contains("BLOCKER finalize-scoped-tests-failed: 2 failure(s)")
            && list.contains("cargo test -p alpha --lib")
            && list.contains("cargo test -p beta --lib"),
        "{receipt}"
    );
    assert_eq!(
        repo.launch_repo_launches(),
        [
            "alpha::alpha_broken",
            "beta::beta_broken",
            "core::core_new",
            "core::marker"
        ],
        "a failed case launches exactly once: {receipt}"
    );
    assert!(
        !receipt.contains("| authoritative-command | advisory |"),
        "{receipt}"
    );
}

#[test]
fn finalize_round_one_reports_engine_issues() {
    let task = tid(1);
    let repo = LaunchRepo::launch_repo_new(
        "round-issues",
        &[("core", None), ("alpha", None)],
        &format!("- [x] {task} — Change\n  - **Acceptance**: `cargo test -p core`\n"),
    );
    write_crate_source(
        &repo.launch_repo_root(),
        "alpha",
        "pub const BROKEN: u8 = ;\n",
    );
    commit_all(&repo.launch_repo_root(), "break alpha");
    let receipt = repo.launch_repo_finalize();
    let rows = failed_test_rows(&receipt);
    for kind in ["scope-gap", "build-failed"] {
        assert!(
            rows.iter()
                .any(|row| row.contains("engine issue kind") && row.contains(kind)),
            "{kind}: {receipt}"
        );
    }
    let list = extract_receipt_line(&receipt, "finalize-failure-list").unwrap_or_default();
    assert!(
        list.contains("scope-gap") && list.contains("build-failed"),
        "{receipt}"
    );
    assert!(receipt.contains("build_id "), "{receipt}");
    let record = engine_run_record(&receipt);
    assert!(
        record["issues"]
            .as_array()
            .is_some_and(|issues| !issues.is_empty()),
        "{record}"
    );
}

#[test]
fn finalize_round_one_runs_everything_for_root_manifest_change() {
    let repo = LaunchRepo::launch_repo_new(
        "round-manifest",
        &[("core", None), ("app", Some("core")), ("other", None)],
        "",
    );
    let manifest = repo.launch_repo_root().join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, format!("{text}# changed\n")).unwrap();
    commit_all(&repo.launch_repo_root(), "change the root manifest");
    let receipt = repo.launch_repo_finalize();
    assert_eq!(
        repo.launch_repo_launches(),
        ["app::marker", "core::marker", "other::marker"],
        "{receipt}"
    );
    assert!(
        receipt.contains("workspace manifest or cargo config changed: Cargo.toml"),
        "{receipt}"
    );
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
}

#[test]
fn finalize_round_one_skips_unclassified_paths() {
    let repo = LaunchRepo::launch_repo_new("round-unclassified", &[("core", None)], "");
    fs::write(repo.launch_repo_root().join("notes.txt"), "notes\n").unwrap();
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let receipt = repo.launch_repo_finalize();
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(
        receipt.contains("unclassified paths skipped [notes.txt]"),
        "{receipt}"
    );
    assert_eq!(
        repo.launch_repo_launches(),
        ["core::core_new", "core::marker"]
    );
}

#[test]
fn finalize_selections_share_one_build_per_commit() {
    let task = tid(1);
    let repo = LaunchRepo::launch_repo_new(
        "round-build",
        &[("core", None), ("app", Some("core"))],
        &format!(
            "- [x] {task} — Change\n  - **Acceptance**: `cargo test -p app --lib marker -- --exact`\n"
        ),
    );
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    // Only the execution prompt stays uncommitted, which a task run accepts.
    let head = full_head(&root);
    let text = fs::read_to_string(&repo.prompt).unwrap();
    let base = rev(&root, "main");
    let recorded = format!("Task Base Commit: {base}\nTask Final Commit: {head}\n\n## Tasks\n");
    fs::write(&repo.prompt, text.replacen("## Tasks\n", &recorded, 1)).unwrap();
    let output = repo.launch_repo_gal(
        &root,
        &[
            "test-run",
            "--prompt",
            ".dev/plans/round-build.prompt.md",
            "--mode",
            "task",
            "--task",
            &task,
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let task_run = stdout
        .lines()
        .find_map(|line| line.strip_prefix("TEST_RUN: "))
        .unwrap_or_else(|| panic!("no TEST_RUN line: {output:?}"))
        .trim()
        .to_owned();
    let task_record: serde_json::Value =
        serde_json::from_slice(&fs::read(task_run).unwrap()).unwrap();

    let receipt = repo.launch_repo_finalize();
    let finalize_record = engine_run_record(&receipt);
    assert!(task_record["build_id"].is_string(), "{task_record}");
    assert_eq!(
        finalize_record["build_id"], task_record["build_id"],
        "{receipt}"
    );
    assert_eq!(finalize_record["build_reused"], true, "{finalize_record}");

    // The same target directory with another commit is no reuse.
    git(&root, &["checkout", "-q", "--", ".dev/plans"]);
    repo.launch_repo_change("core", &[("marker", ""), ("core_newer", "")]);
    let receipt = repo.launch_repo_finalize();
    let later = engine_run_record(&receipt);
    assert_ne!(later["build_id"], task_record["build_id"], "{receipt}");
    assert_eq!(later["build_reused"], false, "{later}");
}

#[test]
fn finalize_cites_units_verified_in_another_worktree() {
    let repo =
        LaunchRepo::launch_repo_new("round-cite", &[("core", None), ("app", Some("core"))], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let head = full_head(&root);
    let second = repo.temp.path().join("second");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            second.to_str().unwrap(),
            "HEAD",
        ],
    );
    let output = repo.launch_repo_gal(
        &second,
        &[
            "test-run", "--mode", "affected", "--base", "main", "--head", "HEAD",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let launched = repo.launch_repo_launches();
    assert!(!launched.is_empty());
    let receipt = repo.launch_repo_finalize();
    assert_eq!(repo.launch_repo_launches(), launched, "{receipt}");
    assert!(
        receipt.contains("0 passed, 3 cited")
            && receipt.contains(&format!("originally tested at {head}")),
        "{receipt}"
    );
}

#[test]
fn finalize_merge_step_runs_everything_when_the_merge_hits_the_trigger() {
    let repo = LaunchRepo::launch_repo_new(
        "merge-trigger",
        &[("core", None), ("app", Some("core")), ("other", None)],
        "",
    );
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    fs::write(root.join("feature.txt"), "feature").unwrap();
    commit_all(&root, "feature work");
    let gate = full_head(&root);
    git(&root, &["checkout", "-q", "main"]);
    let manifest = root.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, format!("{text}# changed\n")).unwrap();
    commit_all(&root, "main changes the root manifest");
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["merge", "-q", "--no-edit", "main"]);
    let receipt = repo.launch_repo_merge_step(&gate);
    assert_eq!(
        repo.launch_repo_launches(),
        [
            "app::marker",
            "core::core_new",
            "core::marker",
            "other::marker"
        ],
        "{receipt}"
    );
    assert!(
        receipt.contains("workspace manifest or cargo config changed: Cargo.toml"),
        "{receipt}"
    );
}

const ROUND_CLI_FAIL: &str = "panic!(\"broken\");";
const ROUND_CLI_REQUEST: &str = "GAL_FINALIZE_FULL_SUITE";

impl LaunchRepo {
    /// The round ledger of the plan `slug` under the git common dir.
    fn round_cli_ledger_path(&self, slug: &str) -> PathBuf {
        self.launch_repo_root()
            .join(".git/gal/finalize-rounds")
            .join(format!("{slug}.json"))
    }

    fn round_cli_ledger(&self, slug: &str) -> serde_json::Value {
        let path = self.round_cli_ledger_path(slug);
        serde_json::from_slice(
            &fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
        )
        .unwrap()
    }

    /// Extends a ledger that holds round 1 to `rounds` rounds without running the gate again. Each
    /// added round copies round 1 at the commit that `change` makes for it, so the ledger reads as
    /// if the gate had failed the same way in every round. The unit tests of the round rules cover
    /// how the rounds count, and the CLI tests that call this cover how the gate acts on them.
    fn round_cli_extend_ledger(&self, path: &Path, rounds: usize, change: impl Fn(usize)) {
        let mut ledger: serde_json::Value =
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let first = ledger["rounds"][0].clone();
        for round in 2..=rounds {
            change(round);
            let mut record = first.clone();
            record["round"] = serde_json::json!(round);
            record["head"] = serde_json::json!(full_head(&self.launch_repo_root()));
            ledger["rounds"].as_array_mut().unwrap().push(record);
        }
        fs::write(path, serde_json::to_vec_pretty(&ledger).unwrap()).unwrap();
    }
    fn round_cli_count(&self, slug: &str) -> usize {
        self.round_cli_ledger(slug)["rounds"]
            .as_array()
            .unwrap()
            .len()
    }

    /// Runs the gate with the whole-suite request set.
    fn round_cli_requested(&self) -> String {
        let receipt = self.launch_repo_root().join("finalize.receipt.md");
        let _ = fs::remove_file(&receipt);
        let output = common::gal_command!("finalize-check")
            .current_dir(self.launch_repo_root())
            .env("LAUNCH_LOG", self.launch_repo_log())
            .env(ROUND_CLI_REQUEST, "1")
            .args([
                self.prompt.to_str().unwrap(),
                "--receipt",
                receipt.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        fs::read_to_string(&receipt).unwrap_or_else(|error| panic!("{error}: {output:?}"))
    }

    /// The names of the launched cases. A failed unit and a narrower unit of the fix diff can
    /// both run one case.
    fn round_cli_launched(&self) -> Vec<String> {
        let mut names = self.launch_repo_launches();
        names.dedup();
        names
    }

    /// Clears the launch log, then runs the gate.
    fn round_cli_next(&self) -> String {
        self.launch_repo_clear();
        self.launch_repo_finalize()
    }
}

/// Round 1 of a repo whose diff changes `core`, which fails, and `other`, which passes.
fn round_cli_failed_first(slug: &str) -> (LaunchRepo, String) {
    let repo = LaunchRepo::launch_repo_new(
        slug,
        &[("core", None), ("extra", None), ("other", None)],
        "",
    );
    repo.launch_repo_change("other", &[("marker", ""), ("other_new", "")]);
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL)]);
    let receipt = repo.launch_repo_finalize();
    assert!(!failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert_eq!(
        repo.launch_repo_launches(),
        ["core::broken", "other::marker", "other::other_new"],
        "{receipt}"
    );
    (repo, receipt)
}

/// Round 1 of a repo whose diff changes only `core`, which passes.
fn round_cli_passed_first(slug: &str) -> LaunchRepo {
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let receipt = repo.launch_repo_finalize();
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert_eq!(repo.round_cli_count(slug), 1, "{receipt}");
    repo
}

/// The receipt holds one failed test row that starts with the blocker, and no selection wrapper.
fn round_cli_assert_stop(receipt: &str, blocker: &str, ledger: &Path) {
    let rows = failed_test_rows(receipt);
    assert_eq!(rows.len(), 1, "{receipt}");
    let name = ledger.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        rows[0].contains(&format!("| BLOCKER {blocker}: "))
            && rows[0].contains(&name)
            && rows[0].contains("human intervention is required"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("finalize-test-selection-unavailable"),
        "{receipt}"
    );
}

#[test]
fn finalize_round_two_runs_only_failures_and_fix_impact() {
    let (repo, _) = round_cli_failed_first("round-two-impact");
    repo.launch_repo_change("extra", &[("marker", ""), ("extra_new", "")]);
    let receipt = repo.round_cli_next();
    assert_eq!(
        repo.round_cli_launched(),
        ["core::broken", "extra::extra_new"],
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count("round-two-impact"), 2);
    assert!(receipt.contains("finalize round 2"), "{receipt}");
}

#[test]
fn finalize_round_two_scoped_does_not_reselect_base_range() {
    let (repo, _) = round_cli_failed_first("round-two-scoped");
    repo.launch_repo_change("core", &[("broken", "")]);
    let receipt = repo.round_cli_next();
    assert_eq!(repo.round_cli_launched(), ["core::broken"], "{receipt}");
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
}

#[test]
fn finalize_round_two_ignores_the_full_suite_trigger() {
    // Two crates are enough: a whole-suite run would launch the cases of both, and round 2 must
    // launch only the failure of the first.
    let repo =
        LaunchRepo::launch_repo_new("round-two-trigger", &[("core", None), ("other", None)], "");
    repo.launch_repo_change("other", &[("marker", ""), ("other_new", "")]);
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL)]);
    let first = repo.launch_repo_finalize();
    assert!(!failed_test_rows(&first).is_empty(), "{first}");
    let root = repo.launch_repo_root();
    // A lockfile in any directory is a trigger. No target reads this one.
    fs::create_dir_all(root.join("tools")).unwrap();
    fs::write(root.join("tools/Cargo.lock"), "# changed\n").unwrap();
    repo.launch_repo_change("core", &[("broken", "")]);
    let receipt = repo.round_cli_next();
    assert_eq!(repo.round_cli_launched(), ["core::broken"], "{receipt}");
    assert!(!receipt.contains("whole suite ("), "{receipt}");
}

#[test]
fn finalize_round_two_ignores_the_full_suite_request() {
    let (repo, _) = round_cli_failed_first("round-two-request");
    repo.launch_repo_change("core", &[("broken", "")]);
    repo.launch_repo_clear();
    let receipt = repo.round_cli_requested();
    assert_eq!(repo.round_cli_launched(), ["core::broken"], "{receipt}");
    assert!(
        receipt.contains("GAL_FINALIZE_FULL_SUITE has no effect in round 2"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
}

#[test]
fn finalize_round_two_records_why_impact_covers_every_unit() {
    let slug = "round-two-covers";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    let module = root.join("crates/core/src/gone.rs");
    fs::write(&module, format!("pub {} gone() -> u32 {{ 1 }}\n", "fn")).unwrap();
    let body = format!(
        "{}mod gone;\n",
        launch_source("core", &[("broken", ROUND_CLI_FAIL)])
    );
    write_crate_source(&root, "core", &body);
    commit_all(&root, "add a module and a failing case");
    repo.launch_repo_finalize();
    // The fix diff deletes a module of the target, so the proven impact is the whole target.
    fs::remove_file(&module).unwrap();
    let body = launch_source("core", &[("broken", ""), ("core_new", "")]);
    write_crate_source(&root, "core", &body);
    commit_all(&root, "fix core and delete the module");
    let receipt = repo.round_cli_next();
    assert_eq!(
        repo.round_cli_launched(),
        ["core::broken", "core::core_new"],
        "{receipt}"
    );
    let why = "the proven impact of the fix diff covers every unit, because: [";
    assert!(receipt.contains(why), "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    let reason = ledger["rounds"][1]["reason"].as_str().unwrap();
    assert!(reason.contains(why), "{ledger}");
}

#[test]
fn finalize_round_two_runs_scope_gap_candidates() {
    let slug = "round-two-candidates";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    let word = "fn";
    let source = |value: u32| {
        format!(
            "{}pub trait Shape {{ {word} sides(&self) -> u32; }}\npub struct Square;\nimpl Shape for Square {{\n    {word} sides(&self) -> u32 {{\n        {value}\n    }}\n}}\n#[test]\n{word} shape_case() {{\n    launched(\"core::shape_case\");\n    assert!(Square.sides() > 0);\n}}\n",
            launch_source("core", &[("marker", "")])
        )
    };
    write_crate_source(&root, "core", &source(4));
    commit_all(&root, "add the trait");
    git(&root, &["branch", "-f", "main", "HEAD"]);
    repo.launch_repo_change("other", &[("broken", ROUND_CLI_FAIL)]);
    repo.launch_repo_finalize();
    write_crate_source(&root, "core", &source(5));
    repo.launch_repo_change("other", &[("broken", "")]);
    let receipt = repo.round_cli_next();
    assert!(
        repo.launch_repo_launches()
            .contains(&"core::shape_case".to_owned()),
        "{receipt}"
    );
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(receipt.contains("candidate test unit(s)"), "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    let reason = ledger["rounds"][1]["reason"].as_str().unwrap();
    assert!(reason.contains("candidate test unit(s)"), "{ledger}");
}

#[test]
fn finalize_round_two_fails_on_deleted_previous_failure() {
    let slug = "round-two-deleted";
    let task = tid(1);
    let repo = LaunchRepo::launch_repo_new(
        slug,
        &[("core", None)],
        &format!(
            "- [x] {task} — Change core\n  - **Acceptance**: `cargo test -p core --lib broken`\n"
        ),
    );
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL)]);
    repo.launch_repo_finalize();
    repo.launch_repo_change("core", &[("marker", "")]);
    let receipt = repo.round_cli_next();
    assert!(
        failed_test_rows(&receipt)
            .iter()
            .any(|row| row.contains("scope-gap") && row.contains("no longer exists at head")),
        "{receipt}"
    );
    let ledger = repo.round_cli_ledger(slug);
    assert!(
        ledger["rounds"][1]["failed_units"]
            .to_string()
            .contains("cargo test -p core --lib broken"),
        "{ledger}"
    );
}

#[test]
fn finalize_round_two_selects_from_ledger_after_cleanup() {
    let (repo, _) = round_cli_failed_first("round-two-cleanup");
    fs::remove_dir_all(repo.launch_repo_root().join(".dev/pipeline")).unwrap();
    repo.launch_repo_change("extra", &[("extra_new", "")]);
    let receipt = repo.round_cli_next();
    assert_eq!(
        repo.launch_repo_launches(),
        ["core::broken", "extra::extra_new"],
        "{receipt}"
    );
}

#[test]
fn finalize_round_two_keeps_an_unresolved_unitless_issue() {
    let slug = "round-two-unitless";
    let task = tid(1);
    let repo = LaunchRepo::launch_repo_new(
        slug,
        &[("core", None)],
        &format!("- [x] {task} — Change core\n  - **Acceptance**: `cargo test -p core`\n"),
    );
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let receipt = repo.launch_repo_finalize();
    let rows = failed_test_rows(&receipt);
    assert_eq!(rows.len(), 1, "{receipt}");
    assert!(rows[0].contains("scope-gap"), "{receipt}");
    repo.launch_repo_change("core", &[("marker", "")]);
    let receipt = repo.round_cli_next();
    assert!(
        failed_test_rows(&receipt)
            .iter()
            .any(|row| row.contains("engine issue kind scope-gap")),
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 2);
}

#[test]
fn finalize_round_ledger_lives_in_the_git_common_dir() {
    let slug = "round-ledger-place";
    let (repo, _) = round_cli_failed_first(slug);
    let ledger = repo.round_cli_ledger(slug);
    let round = &ledger["rounds"][0];
    assert_eq!(round["round"], 1, "{ledger}");
    assert_eq!(round["mode"], "scoped");
    assert_eq!(round["head"], full_head(&repo.launch_repo_root()));
    assert_eq!(round["full_request"], false);
    assert!(!round["toolchain"].as_str().unwrap().is_empty());
    assert_eq!(round["units"].as_array().unwrap().len(), 2, "{ledger}");
    assert!(round["reason"]
        .as_str()
        .unwrap()
        .contains("finalize round 1"));
    assert_eq!(round["failed_units"].as_array().unwrap().len(), 1);
    assert!(round["issues"].is_array() && round["run_record"].is_string());
}

#[test]
fn finalize_round_count_survives_cleanup() {
    let slug = "round-count-cleanup";
    let (repo, _) = round_cli_failed_first(slug);
    fs::remove_dir_all(repo.launch_repo_root().join(".dev/pipeline")).unwrap();
    repo.launch_repo_change("core", &[("broken", "")]);
    let receipt = repo.round_cli_next();
    assert_eq!(repo.round_cli_count(slug), 2, "{receipt}");
}

#[test]
fn finalize_round_ledger_survives_worktree_removal() {
    let slug = "round-ledger-worktree";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL)]);
    git(&root, &["checkout", "-q", "main"]);
    let prompt = repo.prompt.strip_prefix(&root).unwrap().to_owned();
    let run = |directory: &Path| {
        let receipt = directory.join("finalize.receipt.md");
        let output = repo.launch_repo_gal(
            directory,
            &[
                "finalize-check",
                directory.join(&prompt).to_str().unwrap(),
                "--receipt",
                receipt.to_str().unwrap(),
            ],
        );
        fs::read_to_string(&receipt).unwrap_or_else(|error| panic!("{error}: {output:?}"))
    };
    let add = |name: &str| {
        let directory = repo.temp.path().join(name);
        let path = directory.to_str().unwrap();
        git(&root, &["worktree", "add", "-q", path, "feature"]);
        directory
    };
    let first = add("first");
    run(&first);
    assert_eq!(repo.round_cli_count(slug), 1);
    write_crate_source(&first, "core", &launch_source("core", &[("broken", "")]));
    commit_all(&first, "fix core");
    let path = first.to_str().unwrap();
    git(&root, &["worktree", "remove", "--force", path]);
    let receipt = run(&add("second"));
    assert_eq!(repo.round_cli_count(slug), 2, "{receipt}");
    assert!(receipt.contains("finalize round 2"), "{receipt}");
}

#[test]
fn finalize_round_ledger_accepts_merged_main() {
    let slug = "round-ledger-merged";
    let repo = round_cli_passed_first(slug);
    let root = repo.launch_repo_root();
    git(&root, &["checkout", "-q", "main"]);
    repo.launch_repo_change("other", &[("marker", ""), ("other_new", "")]);
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["merge", "-q", "--no-edit", "main"]);
    let receipt = repo.round_cli_next();
    assert!(
        !receipt.contains("finalize-rounds-ledger-invalid"),
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 2, "{receipt}");
}

#[test]
fn finalize_round_ledger_corrupt_stops_for_human() {
    let slug = "round-ledger-corrupt";
    let repo = round_cli_passed_first(slug);
    let ledger = repo.round_cli_ledger_path(slug);
    fs::write(&ledger, "{ broken").unwrap();
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &ledger);
    assert_eq!(fs::read_to_string(&ledger).unwrap(), "{ broken");
}

#[test]
fn finalize_round_ledger_foreign_head_stops_for_human() {
    let slug = "round-ledger-foreign";
    let repo = round_cli_passed_first(slug);
    git(
        &repo.launch_repo_root(),
        &["commit", "-q", "--amend", "-m", "rewritten"],
    );
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    let ledger = repo.round_cli_ledger_path(slug);
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &ledger);
}

#[test]
fn finalize_round_ledger_deleted_restarts_at_round_one() {
    let slug = "round-ledger-deleted";
    let (repo, _) = round_cli_failed_first(slug);
    fs::remove_file(repo.round_cli_ledger_path(slug)).unwrap();
    repo.launch_repo_change("core", &[("broken", "")]);
    let receipt = repo.round_cli_next();
    assert!(receipt.contains("finalize round 1"), "{receipt}");
    assert_eq!(repo.round_cli_count(slug), 1);
    // Both units are selected again, and the one that passed before is cited.
    assert_eq!(repo.launch_repo_launches(), ["core::broken"], "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    let units = ledger["rounds"][0]["units"].as_array().unwrap();
    assert_eq!(units.len(), 2, "{ledger}");
}

#[test]
fn finalize_round_ledger_ignores_dev_only_commit() {
    let slug = "round-ledger-dev-only";
    let repo = round_cli_passed_first(slug);
    let root = repo.launch_repo_root();
    let before = fs::read(repo.round_cli_ledger_path(slug)).unwrap();
    fs::write(root.join(".dev/state.md"), "state\n").unwrap();
    commit_all(&root, "state only");
    let receipt = repo.round_cli_next();
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    assert_eq!(fs::read(repo.round_cli_ledger_path(slug)).unwrap(), before);
}

#[test]
fn finalize_round_ledger_ignores_unowned_file_commit() {
    let slug = "round-ledger-unowned";
    let repo = round_cli_passed_first(slug);
    let root = repo.launch_repo_root();
    let before = fs::read(repo.round_cli_ledger_path(slug)).unwrap();
    fs::write(root.join("notes.txt"), "notes\n").unwrap();
    commit_all(&root, "an unowned file");
    let receipt = repo.round_cli_next();
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    assert!(
        receipt.contains("unclassified paths skipped [notes.txt]"),
        "{receipt}"
    );
    assert_eq!(fs::read(repo.round_cli_ledger_path(slug)).unwrap(), before);
}

#[test]
fn finalize_round_ledger_unchanged_after_interrupted_run() {
    let slug = "round-ledger-interrupted";
    let repo = round_cli_passed_first(slug);
    let before = fs::read(repo.round_cli_ledger_path(slug)).unwrap();
    // The case waits for the stop file, so the run is still testing when it is terminated.
    let stop = repo.temp.path().join("stop");
    let wait = format!(
        "for _ in 0..600 {{ if std::path::Path::new({:?}).exists() {{ break; }} std::thread::sleep(std::time::Duration::from_millis(100)); }}",
        stop.to_str().unwrap()
    );
    repo.launch_repo_change("core", &[("slow", wait.as_str())]);
    repo.launch_repo_clear();
    let mut child = common::gal_command!("finalize-check")
        .current_dir(repo.launch_repo_root())
        .env("LAUNCH_LOG", repo.launch_repo_log())
        .env_remove(ROUND_CLI_REQUEST)
        .args([
            repo.prompt.to_str().unwrap(),
            "--receipt",
            "finalize.receipt.md",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while repo.launch_repo_launches().is_empty() {
        assert!(started.elapsed().as_secs() < 200, "no unit launched");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    fs::write(&stop, "").unwrap();
    assert_eq!(fs::read(repo.round_cli_ledger_path(slug)).unwrap(), before);
    // The terminated run can leave its test process, which now ends by itself.
    std::thread::sleep(std::time::Duration::from_secs(2));
}

#[test]
fn finalize_round_replay_same_key_starts_nothing() {
    let slug = "round-replay-same";
    let (repo, first) = round_cli_failed_first(slug);
    let before = fs::read(repo.round_cli_ledger_path(slug)).unwrap();
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    assert_eq!(fs::read(repo.round_cli_ledger_path(slug)).unwrap(), before);
    assert_eq!(
        failed_test_rows(&receipt).len(),
        failed_test_rows(&first).len(),
        "{receipt}"
    );
    assert!(receipt.contains("replay of finalize round 1"), "{receipt}");
    assert!(
        receipt.contains("| authoritative-command | pass | git --version |"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
}

#[test]
fn finalize_round_replay_full_request_reruns_round_one() {
    let slug = "round-replay-request";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL)]);
    let receipt = repo.launch_repo_finalize();
    assert_eq!(repo.launch_repo_launches(), ["core::broken"], "{receipt}");
    repo.launch_repo_clear();
    let receipt = repo.round_cli_requested();
    assert_eq!(
        repo.launch_repo_launches(),
        ["core::broken", "other::marker"],
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 1);
    let ledger = repo.round_cli_ledger(slug);
    assert_eq!(ledger["rounds"][0]["full_request"], true, "{ledger}");
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
}

#[test]
fn finalize_round_replay_dropping_full_request_keeps_failures() {
    let slug = "round-replay-dropped";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("other", &[("broken", ROUND_CLI_FAIL)]);
    git(&root, &["branch", "-f", "main", "HEAD"]);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let receipt = repo.round_cli_requested();
    assert!(!failed_test_rows(&receipt).is_empty(), "{receipt}");
    let before = fs::read(repo.round_cli_ledger_path(slug)).unwrap();
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    assert!(
        failed_test_rows(&receipt)
            .iter()
            .any(|row| row.contains("cargo test -p other --lib")),
        "{receipt}"
    );
    assert_eq!(fs::read(repo.round_cli_ledger_path(slug)).unwrap(), before);
}

#[test]
fn finalize_round_replay_round_two_ignores_full_request() {
    let slug = "round-replay-two";
    let (repo, _) = round_cli_failed_first(slug);
    repo.launch_repo_change("core", &[("broken", "")]);
    repo.round_cli_next();
    repo.launch_repo_clear();
    let receipt = repo.round_cli_requested();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    assert!(receipt.contains("replay of finalize round 2"), "{receipt}");
    assert_eq!(repo.round_cli_count(slug), 2);
}

/// Three rounds of one failing case, each at its own commit.
fn round_cli_three_failures(slug: &str) -> LaunchRepo {
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL), ("passing_1", "")]);
    let receipt = repo.round_cli_next();
    assert!(
        repo.launch_repo_launches()
            .contains(&"core::broken".to_owned()),
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 1, "{receipt}");
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
    // Rounds 2 and 3 are written into the ledger, not run, to keep the test under the time limit.
    repo.round_cli_extend_ledger(&repo.round_cli_ledger_path(slug), 3, |round| {
        let extra = format!("passing_{round}");
        repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL), (extra.as_str(), "")]);
    });
    repo
}

/// A fourth gate on a ledger of three failed rounds stops for a human and launches nothing.
fn round_cli_four_stops(slug: &str, cleaned: bool) {
    let repo = round_cli_three_failures(slug);
    repo.launch_repo_change("core", &[("broken", "")]);
    let ledger = repo.round_cli_ledger_path(slug);
    let before = fs::read(&ledger).unwrap();
    if cleaned {
        fs::remove_dir_all(repo.launch_repo_root().join(".dev/pipeline")).unwrap();
    }
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-exhausted", &ledger);
    assert!(
        receipt.contains("remaining failures: [") && receipt.contains("cargo test -p core --lib"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
    assert_eq!(fs::read(&ledger).unwrap(), before);
}

#[test]
fn finalize_round_four_stops_for_human() {
    round_cli_four_stops("round-four", false);
}

#[test]
fn finalize_round_four_stops_after_the_pipeline_directory_is_removed() {
    round_cli_four_stops("round-four-cleaned", true);
}

#[test]
fn finalize_round_three_failure_on_same_head_stops() {
    let slug = "round-three-same";
    let repo = round_cli_three_failures(slug);
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    let ledger = repo.round_cli_ledger_path(slug);
    round_cli_assert_stop(&receipt, "finalize-rounds-exhausted", &ledger);
}

#[test]
fn finalize_round_three_toolchain_change_reruns_in_place() {
    let slug = "round-three-toolchain";
    let repo = round_cli_three_failures(slug);
    // A recorded identity that differs from the current one stands for a changed toolchain.
    let mut ledger = repo.round_cli_ledger(slug);
    ledger["rounds"][2]["toolchain"] = "earlier-toolchain".into();
    fs::write(repo.round_cli_ledger_path(slug), ledger.to_string()).unwrap();
    let receipt = repo.round_cli_next();
    assert!(
        repo.launch_repo_launches()
            .contains(&"core::broken".to_owned()),
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 3, "{receipt}");
    assert_ne!(
        repo.round_cli_ledger(slug)["rounds"][2]["toolchain"],
        "earlier-toolchain"
    );
}

#[test]
fn finalize_passing_rounds_count_toward_the_limit() {
    let slug = "round-passing-limit";
    let repo = round_cli_passed_first(slug);
    // Rounds 2 and 3 are written into the ledger, not run, to keep the test under the time limit.
    repo.round_cli_extend_ledger(&repo.round_cli_ledger_path(slug), 3, |round| {
        let extra = format!("passing_{round}");
        repo.launch_repo_change("core", &[("marker", ""), (extra.as_str(), "")]);
    });
    repo.launch_repo_change("core", &[("marker", ""), ("passing_4", "")]);
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    let ledger = repo.round_cli_ledger_path(slug);
    round_cli_assert_stop(&receipt, "finalize-rounds-exhausted", &ledger);
    assert!(receipt.contains("no failures remain"), "{receipt}");
}

impl LaunchRepo {
    /// Commits a change on `main`, merges it into `feature` and returns the gate HEAD.
    fn merge_cli_incoming(&self, change: impl FnOnce(&Path)) -> String {
        let root = self.launch_repo_root();
        let gate = full_head(&root);
        git(&root, &["checkout", "-q", "main"]);
        change(&root);
        git(&root, &["checkout", "-q", "feature"]);
        git(&root, &["merge", "-q", "--no-edit", "main"]);
        gate
    }

    /// Clears the launch log, then runs the merge step.
    fn merge_cli_step(&self, gate: &str) -> String {
        self.launch_repo_clear();
        self.launch_repo_merge_step(gate)
    }
}

#[test]
fn finalize_merge_step_counts_toward_rounds() {
    let slug = "merge-round-counts";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL)]);
    repo.launch_repo_finalize();
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("other_broken", ROUND_CLI_FAIL)]);
    });
    let receipt = repo.merge_cli_step(&gate);
    assert_eq!(repo.round_cli_count(slug), 1, "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    let round = &ledger["rounds"][0];
    let merged = full_head(&repo.launch_repo_root());
    assert_eq!(round["head"], merged, "{ledger}");
    assert_eq!(round["merge"]["gate_head"], gate, "{ledger}");
    for (record, package) in [(round, "core"), (&round["merge"], "other")] {
        let command = format!("cargo test -p {package} --lib");
        assert!(
            record["units"].to_string().contains(&command),
            "{package}: {ledger}"
        );
        assert!(
            record["failed_units"].to_string().contains(&command),
            "{package}: {ledger}"
        );
    }
    // The gate on the merged HEAD replays both results of the round.
    let receipt = repo.round_cli_next();
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    let rows = failed_test_rows(&receipt);
    for package in ["core", "other"] {
        let command = format!("cargo test -p {package} --lib");
        assert!(rows.iter().any(|row| row.contains(&command)), "{receipt}");
    }
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
}

#[test]
fn finalize_merge_step_later_round_runs_failures_and_merge_impact() {
    let slug = "merge-round-later";
    let packages = [
        ("core", None),
        ("extra", None),
        ("other", None),
        ("side", None),
    ];
    let repo = LaunchRepo::launch_repo_new(slug, &packages, "");
    repo.launch_repo_change("side", &[("marker", ""), ("side_new", "")]);
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL)]);
    repo.launch_repo_finalize();
    // Round 2 is written into the ledger, not run, to keep the test under the time limit.
    repo.round_cli_extend_ledger(&repo.round_cli_ledger_path(slug), 2, |_| {
        repo.launch_repo_change("extra", &[("marker", ""), ("extra_new", "")]);
    });
    assert_eq!(repo.round_cli_count(slug), 2);
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("marker", ""), ("main_new", "")]);
    });
    let receipt = repo.merge_cli_step(&gate);
    assert_eq!(
        repo.round_cli_launched(),
        ["core::broken", "other::main_new"],
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 2, "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    assert_eq!(
        ledger["rounds"][1]["head"],
        full_head(&repo.launch_repo_root()),
        "{ledger}"
    );
}

#[test]
fn finalize_merge_step_repeated_run_starts_nothing() {
    let slug = "merge-round-repeat";
    let repo = round_cli_passed_first(slug);
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("marker", ""), ("main_new", "")]);
    });
    let receipt = repo.merge_cli_step(&gate);
    assert!(receipt.contains("overall: pass"), "{receipt}");
    let launches = repo.launch_repo_launches();
    assert!(!launches.is_empty(), "{receipt}");
    let before = fs::read(repo.round_cli_ledger_path(slug)).unwrap();
    let receipt = repo.launch_repo_merge_step(&gate);
    assert_eq!(repo.launch_repo_launches(), launches, "{receipt}");
    assert_eq!(fs::read(repo.round_cli_ledger_path(slug)).unwrap(), before);
    assert!(
        receipt.contains("replay of the merge step of finalize round 1")
            && receipt.contains("overall: pass"),
        "{receipt}"
    );
}

#[test]
fn finalize_merge_step_opens_a_round_when_the_gate_recorded_none() {
    let slug = "merge-round-opens";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    fs::write(root.join(".dev/notes.md"), "notes\n").unwrap();
    commit_all(&root, "notes");
    let receipt = repo.launch_repo_finalize();
    assert!(
        !repo.round_cli_ledger_path(slug).exists(),
        "the gate selected nothing: {receipt}"
    );
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("marker", ""), ("main_new", "")]);
    });
    let receipt = repo.merge_cli_step(&gate);
    assert_eq!(
        repo.launch_repo_launches(),
        ["other::main_new", "other::marker"],
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 1, "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    assert_eq!(ledger["rounds"][0]["head"], full_head(&root), "{ledger}");
}

#[test]
fn finalize_merge_step_later_round_ignores_unowned_file_merge() {
    let slug = "merge-round-unowned";
    let repo = round_cli_passed_first(slug);
    repo.launch_repo_change("core", &[("marker", ""), ("passing_2", "")]);
    repo.round_cli_next();
    assert_eq!(repo.round_cli_count(slug), 2);
    let gate = repo.merge_cli_incoming(|root| {
        fs::write(root.join("data.bin"), "data").unwrap();
        commit_all(root, "an unowned file");
    });
    let launches = repo.launch_repo_launches();
    let receipt = repo.launch_repo_merge_step(&gate);
    assert_eq!(repo.launch_repo_launches(), launches, "{receipt}");
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(
        receipt.contains("unclassified paths skipped [data.bin]")
            && receipt.contains("overall: pass"),
        "{receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 2, "{receipt}");
}

const EVIDENCE_SOURCE_PLAN: &str = "# Plan: Evidence\n\n## Goal\n\nLand the change.\n\n## Requirements\n\n- [ ] R1 \u{2014} first requirement\n\n## Success Criteria\n\n- It lands.\n\n## Test Plan\n\n| ID | Type |\n| --- | --- |\n| PROBE-A | unit |\n";

impl LaunchRepo {
    /// Adds the source plan and the review contract that the review dispatch reads.
    fn evidence_view_review_ready(&self, slug: &str) {
        let root = self.launch_repo_root();
        fs::write(
            root.join(format!(".dev/plans/{slug}.md")),
            EVIDENCE_SOURCE_PLAN,
        )
        .unwrap();
        let command = root.join("plugins/gal-core/commands/gal-finalize");
        fs::create_dir_all(&command).unwrap();
        fs::write(
            command.join("SKILL.template.md"),
            format!(
                "Orchestrator text.\n\n{}\n\n**Permitted inputs.** The plan Goal.\n\n{}\n",
                pipeline::task_spec::FINALIZE_REVIEW_CONTRACT_START,
                pipeline::task_spec::FINALIZE_REVIEW_CONTRACT_END
            ),
        )
        .unwrap();
        commit_all(&root, "add the review inputs");
    }

    fn evidence_view_path(&self, slug: &str) -> PathBuf {
        self.launch_repo_root().join(format!(
            ".dev/pipeline/{slug}/finalize-review/evidence-view.md"
        ))
    }

    fn evidence_view_text(&self, slug: &str) -> String {
        let path = self.evidence_view_path(slug);
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    fn evidence_view_home(&self) -> PathBuf {
        self.temp.path().join("home")
    }

    /// Runs the finalize-review dispatch with a home that routes nothing.
    fn evidence_view_dispatch(&self, extra: &[&str]) -> std::process::Output {
        fs::create_dir_all(self.evidence_view_home()).unwrap();
        common::gal_command!("pipeline")
            .current_dir(self.launch_repo_root())
            .env("HOME", self.evidence_view_home())
            .env("USERPROFILE", self.evidence_view_home())
            .arg(&self.prompt)
            .args(["--phase", "finalize-review"])
            .args(extra)
            .output()
            .unwrap()
    }
}

/// The bound selection that a gate receipt records.
fn evidence_view_binding(receipt: &str) -> &str {
    receipt
        .lines()
        .find_map(|line| {
            line.strip_prefix("| verification-selection | pass | \u{2014} | ")
                .and_then(|line| line.strip_suffix(" |"))
        })
        .unwrap_or_else(|| panic!("no selection row: {receipt}"))
}

/// The part of the view from the heading of one entry to the next heading.
fn evidence_view_entry<'a>(view: &'a str, needle: &str) -> &'a str {
    view.split("\n##")
        .find(|entry| entry.contains(needle))
        .unwrap_or_else(|| panic!("no entry with {needle}: {view}"))
}

#[test]
fn finalize_review_spec_cites_evidence_view_without_rerun() {
    let slug = "view-cites";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    repo.evidence_view_review_ready(slug);
    repo.launch_repo_change("core", &[("marker", ""), ("broken", ROUND_CLI_FAIL)]);
    let receipt = repo.launch_repo_finalize();
    let binding = evidence_view_binding(&receipt);
    let view = repo.evidence_view_text(slug);
    fs::write(
        root.join(".dev/pipeline")
            .join(slug)
            .join("preflight.receipt.md"),
        "host: claude\ndispatch_mode: host-subagent\nrun_id: view-cites-run\n",
    )
    .unwrap();

    let output = repo.evidence_view_dispatch(&["--dispatch", "host-subagent"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let attempts = root
        .join(".dev/pipeline")
        .join(slug)
        .join("finalize-review/host-attempts");
    let spec_path = fs::read_dir(&attempts)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().ends_with(".spec.md"))
        .unwrap_or_else(|| panic!("no review spec in {}", attempts.display()));
    let spec = fs::read_to_string(&spec_path).unwrap();
    let sha256 = format!(
        "{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(view.as_bytes())
    );
    let line = format!(
        "Evidence view: path=.dev/pipeline/{slug}/finalize-review/evidence-view.md sha256={sha256} "
    );
    assert!(spec.contains(&line), "{spec}");
    assert!(
        spec.contains(&format!("Selection binding: {binding}")),
        "{spec}"
    );
    for absent in [
        "Run the authoritative command",
        "Run this command once",
        "## Authoritative Command",
    ] {
        assert!(!spec.contains(absent), "{absent}: {spec}");
    }

    let selection: serde_json::Value = serde_json::from_str(binding).unwrap();
    assert!(
        view.contains(&format!("Selection binding: {binding}")),
        "{view}"
    );
    for (label, key) in [
        ("HEAD", "head"),
        ("Tree", "tree"),
        ("Common base", "diff_base"),
    ] {
        let bound = format!("\n{label}: {}\n", selection[key].as_str().unwrap());
        assert!(view.contains(&bound), "{bound}: {view}");
    }
    assert_eq!(rev(&root, "HEAD"), selection["head"].as_str().unwrap());
    let command = evidence_view_entry(&view, "git --version\n");
    for part in ["result: passed", "duration_ms: ", "stdout: ", "sha256 "] {
        assert!(command.contains(part), "{part}: {command}");
    }
    let passed = evidence_view_entry(&view, "case: marker\n");
    for part in ["result: passed", "duration_ms: ", "stdout: ", "sha256 "] {
        assert!(passed.contains(part), "{part}: {passed}");
    }
    assert!(!passed.contains("\n    "), "{passed}");
    let failed = evidence_view_entry(&view, "case: broken\n");
    for part in ["result: failed", "duration_ms: ", "\n    "] {
        assert!(failed.contains(part), "{part}: {failed}");
    }
    assert!(failed.contains("broken"), "{failed}");
    assert!(
        !view.lines().any(|line| line.starts_with("Verdict")),
        "{view}"
    );
}

#[test]
fn finalize_review_rejects_stale_or_missing_evidence_view() {
    let slug = "view-stale";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    repo.evidence_view_review_ready(slug);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let refused = |output: std::process::Output, cause: &str| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            stderr.contains(cause) && stderr.contains("rerun gal finalize-check"),
            "{cause}: {stderr}"
        );
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("FINALIZE_REVIEW_INPUT"),
            "{output:?}"
        );
    };

    repo.launch_repo_finalize();
    fs::remove_file(repo.evidence_view_path(slug)).unwrap();
    refused(repo.evidence_view_dispatch(&[]), "is unavailable");

    repo.launch_repo_finalize();
    repo.launch_repo_change("core", &[("marker", ""), ("core_newer", "")]);
    refused(
        repo.evidence_view_dispatch(&[]),
        "does not hold the binding of the current selection",
    );

    // The bytes change between the spec of a host attempt and its close.
    let scope = root.join(".dev/pipeline").join(slug);
    fs::write(
        scope.join("preflight.receipt.md"),
        "host: claude\ndispatch_mode: host-subagent\nrun_id: run-view\n",
    )
    .unwrap();
    repo.launch_repo_finalize();
    let opened = repo.evidence_view_dispatch(&["--dispatch", "host-subagent"]);
    assert_eq!(opened.status.code(), Some(0), "{opened:?}");
    let manifest = fs::read_dir(scope.join("finalize-review/host-attempts"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let attempt = &envelope["state"];
    let session = repo
        .evidence_view_home()
        .join(".claude/projects/demo/session/subagents");
    fs::create_dir_all(&session).unwrap();
    let user = serde_json::json!({"type":"user", "cwd":root,
        "timestamp":attempt["started_at"], "message":{"content":attempt["attempt_id"]}});
    let assistant = serde_json::json!({"type":"assistant", "message":{
        "model":attempt["model"], "content":[{"type":"tool_use", "name":"Read"}]}});
    fs::write(
        session.join("agent-reviewer.jsonl"),
        format!("{user}\n{assistant}\n"),
    )
    .unwrap();
    fs::write(
        session.join("agent-reviewer.meta.json"),
        r#"{"agentType":"general-purpose"}"#,
    )
    .unwrap();
    fs::write(
        scope.join("finalize-review/finalize-review.receipt.md"),
        "### Finalize Review 2026-11-28\n\nReview Independence: DEGRADED_HOST_SUBAGENT\n",
    )
    .unwrap();
    let view = repo.evidence_view_path(slug);
    let changed = format!("{}\nappended\n", repo.evidence_view_text(slug));
    fs::write(&view, changed).unwrap();
    let prompt = fs::read(&repo.prompt).unwrap();
    let id = attempt["attempt_id"].as_str().unwrap();
    refused(
        repo.evidence_view_dispatch(&["--close", id, "--session", "claude:reviewer"]),
        "changed after the review spec was produced",
    );
    assert_eq!(fs::read(&repo.prompt).unwrap(), prompt);
}

#[test]
fn finalize_review_evidence_view_lists_units_by_round() {
    let slug = "view-rounds";
    let (repo, _) = round_cli_failed_first(slug);
    let first = rev(&repo.launch_repo_root(), "HEAD");
    repo.launch_repo_change("core", &[("broken", "")]);
    let receipt = repo.round_cli_next();
    let second = rev(&repo.launch_repo_root(), "HEAD");
    assert_eq!(repo.round_cli_count(slug), 2, "{receipt}");
    let view = repo.evidence_view_text(slug);
    let heading = |round: u32, head: &str| {
        let heading = format!("## Test Units, round {round} at HEAD {head}\n");
        view.find(&heading)
            .unwrap_or_else(|| panic!("no {heading}: {view}"))
    };
    let (one, two) = (heading(1, &first), heading(2, &second));
    assert!(one < two, "{view}");
    let earlier = evidence_view_entry(&view[one..two], "case: other_new\n");
    for part in [
        format!("passed in round 1 at HEAD {first} and was not rerun after it"),
        "stdout: ".to_owned(),
        "sha256 ".to_owned(),
    ] {
        assert!(earlier.contains(&part), "{part}: {earlier}");
    }
    assert!(!earlier.contains("\n    "), "{earlier}");
    // The failed result of round 1 is replaced by the rerun.
    assert!(!view[one..two].contains("case: broken\n"), "{view}");
    let rerun = evidence_view_entry(&view[two..], "case: broken\n");
    assert!(rerun.contains("result: passed"), "{rerun}");
    assert!(!rerun.contains("was not rerun"), "{rerun}");
}

#[test]
fn finalize_review_evidence_view_cites_a_run_from_another_worktree() {
    let slug = "view-cited";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let head = full_head(&root);
    let other = repo.temp.path().join("second");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            other.to_str().unwrap(),
            "HEAD",
        ],
    );
    let output = repo.launch_repo_gal(
        &other,
        &[
            "test-run", "--mode", "affected", "--base", "main", "--head", "HEAD",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let receipt = repo.launch_repo_finalize();
    assert!(receipt.contains("0 passed, 2 cited"), "{receipt}");
    let view = repo.evidence_view_text(slug);
    let cited = evidence_view_entry(&view, "case: core_new\n");
    for part in [
        format!("cited: original tested commit {head}; original build ID "),
        "recorded output hashes".to_owned(),
        "stdout: ".to_owned(),
        "sha256 ".to_owned(),
        "\n    ".to_owned(),
    ] {
        assert!(cited.contains(&part), "{part}: {cited}");
    }
    assert!(!cited.contains("original build ID unknown"), "{cited}");
}

#[test]
fn finalize_review_evidence_view_keeps_failed_build_and_earlier_listings_in_full() {
    let slug = "view-build-rounds";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("other", &[("marker", ""), ("other_new", "")]);
    repo.launch_repo_change(
        "core",
        &[("broken", "let _: u32 = \"build-broken-literal\";")],
    );
    let first = rev(&root, "HEAD");
    let receipt = repo.launch_repo_finalize();
    assert!(!failed_test_rows(&receipt).is_empty(), "{receipt}");
    repo.launch_repo_change("core", &[("broken", "")]);
    let second = rev(&root, "HEAD");
    let receipt = repo.round_cli_next();
    assert_eq!(repo.round_cli_count(slug), 2, "{receipt}");
    let view = repo.evidence_view_text(slug);
    let start = |heading: String| {
        view.find(&heading)
            .unwrap_or_else(|| panic!("no {heading}: {view}"))
    };
    let stages = start(format!("## Engine Stages, round 1 at HEAD {first}\n"));
    let units = start(format!("## Test Units, round 1 at HEAD {first}\n"));
    let next = start(format!("## Engine Stages, round 2 at HEAD {second}\n"));
    assert!(stages < units && units < next, "{view}");

    // The failed build of round 1 keeps its whole output.
    let build = evidence_view_entry(
        &view[stages..units],
        "command: cargo test --workspace --no-run",
    );
    for part in [
        "result: failed; exit code 101",
        "stdout: ",
        "sha256 ",
        "build-broken-literal",
        "\"reason\":\"build-finished\"",
    ] {
        assert!(build.contains(part), "{part}: {build}");
    }
    // A successful metadata stage keeps only its size and digest.
    let metadata = evidence_view_entry(&view[stages..units], "command: cargo metadata");
    assert!(metadata.contains("result: passed"), "{metadata}");
    assert!(!metadata.contains("\n    "), "{metadata}");
    // The listing of round 1 keeps its whole output after a later round.
    let listing = evidence_view_entry(
        &view[units..next],
        "list-000
",
    );
    for part in [
        format!("passed in round 1 at HEAD {first} and was not rerun after it"),
        "    marker: test\n".to_owned(),
        "    other_new: test\n".to_owned(),
    ] {
        assert!(listing.contains(&part), "{part}: {listing}");
    }
}

#[test]
fn finalize_review_evidence_view_keeps_ignored_listing_and_sysroot_in_full() {
    let slug = "view-ignored";
    let task = tid(1);
    let repo = LaunchRepo::launch_repo_new(
        slug,
        &[("core", None)],
        &format!(
            "- [x] {task} \u{2014} Change core\n  - **Acceptance**: `cargo test -p core --lib -- --ignored`\n"
        ),
    );
    let root = repo.launch_repo_root();
    let mut source = launch_source("core", &[("marker", "")]);
    source.push_str(&format!("#[test] #[ignore] {} slow_case() {{}}\n", "fn"));
    write_crate_source(&root, "core", &source);
    commit_all(&root, "add an ignored case");
    let receipt = repo.launch_repo_finalize();
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    let view = repo.evidence_view_text(slug);

    let listing = evidence_view_entry(&view, "--list --format terse --ignored");
    for part in [
        "result: passed",
        "stdout: ",
        "sha256 ",
        "    slow_case: test\n",
    ] {
        assert!(listing.contains(part), "{part}: {listing}");
    }
    assert!(!listing.contains("marker: test"), "{listing}");
    let output = Command::new("rustc")
        .current_dir(&root)
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let sysroot = evidence_view_entry(&view, "command: rustc --print sysroot");
    for part in [
        "result: passed".to_owned(),
        "stdout: ".to_owned(),
        "sha256 ".to_owned(),
        format!("    {path}\n"),
    ] {
        assert!(sysroot.contains(&part), "{part}: {sysroot}");
    }
}

#[test]
fn finalize_review_evidence_view_excludes_workflow_state() {
    let slug = "view-excluded";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join(".dev/state.md"), "state-only-text\n").unwrap();
    fs::write(root.join(".dev/plans/other.md"), "plan-only-text\n").unwrap();
    fs::write(root.join("docs/state.md"), "guide-only-text\n").unwrap();
    commit_all(&root, "change workflow state and a guide");
    repo.launch_repo_finalize();
    let view = repo.evidence_view_text(slug);
    let recorded = view
        .lines()
        .find_map(|line| line.strip_prefix("excluded_workflow_state: "))
        .unwrap_or_else(|| panic!("{view}"));
    let recorded: Vec<serde_json::Value> = serde_json::from_str(recorded).unwrap();
    let paths: Vec<&str> = recorded
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, [".dev/plans/other.md", ".dev/state.md"], "{view}");
    let (diff, excluded) = view
        .split_once("\n### Excluded Paths\n")
        .unwrap_or_else(|| panic!("{view}"));
    for entry in &recorded {
        let line = format!(
            "- {}: {} B; workflow state is left out of the reviewed diff",
            entry["path"].as_str().unwrap(),
            entry["bytes"].as_u64().unwrap()
        );
        assert!(entry["bytes"].as_u64().unwrap() > 0, "{view}");
        assert!(
            excluded.lines().any(|found| found == line),
            "{line}: {view}"
        );
    }
    assert!(diff.contains("+guide-only-text"), "{view}");
    assert!(diff.contains("+++ b/docs/state.md"), "{view}");
    for hidden in ["state-only-text", "plan-only-text"] {
        assert!(!view.contains(hidden), "{hidden}: {view}");
    }
}

/// A test case body that prints `bytes` bytes and fails, so that the view keeps its output.
fn evidence_view_loud_case(bytes: usize) -> String {
    format!("print!(\"{{}}\", \"x\".repeat({bytes})); panic!(\"loud\");")
}

#[test]
fn finalize_review_evidence_view_over_budget_is_a_named_blocker() {
    let slug = "view-over";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let loud = evidence_view_loud_case(4_300_000);
    repo.launch_repo_change("core", &[("marker", ""), ("loud", &loud)]);
    let receipt = repo.launch_repo_finalize();
    let row = receipt
        .lines()
        .find(|line| {
            line.starts_with(
                "| finalize-review-evidence | fail | \u{2014} | BLOCKER finalize-review-evidence-over-budget: ",
            )
        })
        .unwrap_or_else(|| panic!("{receipt}"));
    // Every command, stage process, listing and case unit has its size in the row.
    let sizes = row
        .split_once("bytes of every stage and unit: [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(sizes, _)| sizes.split("; ").collect::<Vec<_>>())
        .unwrap_or_else(|| panic!("{row}"));
    let record = engine_run_record(&receipt);
    let units = record["units"].as_array().unwrap().len();
    let processes: usize = record["stages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|stage| stage["processes"].as_array())
        .map(Vec::len)
        .sum();
    assert!(processes > 0, "{record}");
    assert_eq!(sizes.len(), units + processes + 1, "{row}");
    assert!(sizes[0].starts_with("git --version="), "{row}");
    assert!(sizes.iter().all(|size| size.ends_with(" B")), "{row}");
    assert!(!repo.evidence_view_path(slug).exists(), "{receipt}");
}

#[test]
fn finalize_review_evidence_view_large_diff_omits_the_diff() {
    let slug = "view-large-diff";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(
        root.join("docs/big.txt"),
        "large-diff-line\n".repeat(150_000),
    )
    .unwrap();
    commit_all(&root, "add a large document");
    let receipt = repo.launch_repo_finalize();
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(!receipt.contains("finalize-review-evidence"), "{receipt}");
    let view = repo.evidence_view_text(slug);
    assert!(!view.contains("large-diff-line"), "diff content");
    let range = format!("{}..{}", rev(&root, "main"), rev(&root, "HEAD"));
    assert!(
        view.contains(&format!("reads the fixed-range diff {range} with git")),
        "{view}"
    );
    for path in ["docs/big.txt", "crates/core/src/lib.rs"] {
        assert!(
            view.lines().any(|line| {
                line.strip_prefix(&format!("- {path}: "))
                    .and_then(|rest| rest.strip_suffix(" B"))
                    .is_some_and(|bytes| bytes.parse::<usize>().is_ok_and(|bytes| bytes > 0))
            }),
            "{path}: {view}"
        );
    }
}

#[test]
fn finalize_review_budget_sized_submission_passes_shape_validator() {
    let slug = "view-budget";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None)], "");
    let root = repo.launch_repo_root();
    repo.evidence_view_review_ready(slug);
    let text = fs::read_to_string(&repo.prompt).unwrap().replacen(
        "## Tasks\n",
        "## Requirements\n\n- [ ] R1 \u{2014} first requirement\n\n## Tasks\n",
        1,
    );
    fs::write(&repo.prompt, text).unwrap();
    commit_all(&root, "state the requirement");
    let loud = evidence_view_loud_case(4_100_000);
    repo.launch_repo_change("core", &[("marker", ""), ("loud", &loud)]);
    let receipt = repo.launch_repo_finalize();
    assert!(!receipt.contains("finalize-review-evidence"), "{receipt}");
    let size = fs::metadata(repo.evidence_view_path(slug)).unwrap().len();
    assert!(size > 4_100_000, "{size}");
    fs::write(
        root.join(".dev/pipeline")
            .join(slug)
            .join("preflight.receipt.md"),
        "host: claude\ndispatch_mode: host-subagent\nrun_id: view-budget-run\n",
    )
    .unwrap();
    let output = repo.evidence_view_dispatch(&["--dispatch", "host-subagent"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let attempts = root
        .join(".dev/pipeline")
        .join(slug)
        .join("finalize-review/host-attempts");
    let spec_path = fs::read_dir(&attempts)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().ends_with(".spec.md"))
        .unwrap_or_else(|| panic!("no review spec in {}", attempts.display()));
    let spec = fs::read_to_string(&spec_path).unwrap();
    assert!(spec.contains("Evidence view: path="), "{spec}");
    assert!(spec.contains("## Review Shape Rules"), "{spec}");
    let row = finalize_l1_shape_row(
        &root,
        &repo.prompt,
        "diff of the change and output of the view",
    );
    assert!(row.contains("| pass |"), "{row}");
}

// Members of a branch and the ledger that they share.

fn multi_plan_ledger_name(scopes: &[&str]) -> String {
    use sha2::Digest;
    let mut sorted = scopes.to_vec();
    sorted.sort_unstable();
    format!(
        "{:x}.json",
        sha2::Sha256::digest(sorted.join("\n").as_bytes())
    )
}

fn multi_plan_shared_dir(repo: &LaunchRepo) -> PathBuf {
    repo.launch_repo_root()
        .join(".git/gal/finalize-rounds/shared")
}

fn multi_plan_prompt(repo: &LaunchRepo, slug: &str) -> PathBuf {
    repo.launch_repo_root()
        .join(".dev/plans")
        .join(format!("{slug}.prompt.md"))
}

/// The first commit of the repository, which the landing branch tip reaches.
fn multi_plan_root_commit(repo: &LaunchRepo) -> String {
    let out = Command::new("git")
        .current_dir(repo.launch_repo_root())
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A checked task line whose note names `commit`.
fn multi_plan_note(commit: &str) -> String {
    format!("- [x] {} — done. *({commit})*", tid(1))
}

/// Adds a checked task line to the prompt of `slug`, as a pipeline run does with its progress.
fn multi_plan_touch(repo: &LaunchRepo, slug: &str) {
    let path = multi_plan_prompt(repo, slug);
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str(&multi_plan_note(&multi_plan_root_commit(repo)));
    text.push('\n');
    fs::write(path, text).unwrap();
}

/// Writes a new prompt of `slug` without a commit. Its one task is checked and noted.
fn multi_plan_add(repo: &LaunchRepo, slug: &str) {
    let note = multi_plan_note(&multi_plan_root_commit(repo));
    write_plan_and_prompt(&repo.launch_repo_root(), slug, &note);
}

/// Writes a prompt of `slug` with the given status lines and tasks, without a commit.
fn multi_plan_write(repo: &LaunchRepo, slug: &str, status: &str, tasks: &str) {
    write_plan_and_prompt_with_status(&repo.launch_repo_root(), slug, status, tasks);
}

/// The gate stopped before any unit with the multi-plan blocker, and the row names every needle.
fn multi_plan_assert_invalid(repo: &LaunchRepo, receipt: &str, needles: &[&str]) {
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    let rows = failed_test_rows(receipt);
    assert_eq!(rows.len(), 1, "{receipt}");
    assert!(
        rows[0].contains("| BLOCKER finalize-multi-plan-invalid: "),
        "{receipt}"
    );
    for needle in needles {
        assert!(rows[0].contains(needle), "{needle}: {receipt}");
    }
}

/// Runs the gate of `prompt` after it cleared the launch log, and returns the receipt.
fn multi_plan_gate(repo: &LaunchRepo, prompt: &Path) -> String {
    repo.launch_repo_clear();
    let receipt = repo.launch_repo_root().join("finalize.receipt.md");
    let _ = fs::remove_file(&receipt);
    let output = repo.launch_repo_gal(
        &repo.launch_repo_root(),
        &[
            "finalize-check",
            prompt.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
        ],
    );
    fs::read_to_string(&receipt).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

/// A feature branch where the prompt `a` of the fixture changed and the prompt `b` is new.
fn multi_plan_two(a: &str, b: &str) -> LaunchRepo {
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    multi_plan_touch(&repo, a);
    multi_plan_add(&repo, b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    repo
}

/// Closes the plan `a` on `main` as a lifecycle close does, and merges `main` into the feature
/// branch.
fn multi_plan_close_on_main(repo: &LaunchRepo, a: &str) {
    let root = repo.launch_repo_root();
    git(&root, &["checkout", "-q", "main"]);
    fs::remove_file(multi_plan_prompt(repo, a)).unwrap();
    fs::remove_file(root.join(".dev/plans").join(format!("{a}.md"))).unwrap();
    commit_all(&root, "close");
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["merge", "-q", "--no-edit", "main"]);
}

/// The single ledger of `slug` exists and no shared ledger does.
fn multi_plan_assert_single(repo: &LaunchRepo, slug: &str) {
    assert!(repo.round_cli_ledger_path(slug).exists(), "{slug}");
    assert!(!multi_plan_shared_dir(repo).exists());
}

#[test]
fn finalize_multi_plan_member_two_prompts_share_one_ledger() {
    let (a, b) = ("mp-share-a", "mp-share-b");
    let repo = multi_plan_two(a, b);
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&first).is_empty(), "{first}");
    assert!(!repo.launch_repo_launches().is_empty(), "{first}");
    let shared = multi_plan_shared_dir(&repo).join(multi_plan_ledger_name(&[a, b]));
    let ledger: serde_json::Value = serde_json::from_slice(
        &fs::read(&shared).unwrap_or_else(|error| panic!("{}: {error}", shared.display())),
    )
    .unwrap();
    assert_eq!(ledger["plans"], serde_json::json!([a, b]), "{ledger}");
    assert_eq!(ledger["rounds"].as_array().unwrap().len(), 1, "{ledger}");
    assert!(!repo.round_cli_ledger_path(a).exists());
    assert!(!repo.round_cli_ledger_path(b).exists());
    // The second plan takes the same ledger and replays the round without a launch.
    let second = multi_plan_gate(&repo, &multi_plan_prompt(&repo, b));
    assert!(repo.launch_repo_launches().is_empty(), "{second}");
    let again: serde_json::Value = serde_json::from_slice(&fs::read(&shared).unwrap()).unwrap();
    assert_eq!(again, ledger);
}

#[test]
fn finalize_multi_plan_member_landed_and_closed_is_no_member() {
    let (a, b) = ("mp-closed-a", "mp-closed-b");
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    multi_plan_add(&repo, b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    multi_plan_close_on_main(&repo, a);
    let receipt = multi_plan_gate(&repo, &multi_plan_prompt(&repo, b));
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    multi_plan_assert_single(&repo, b);
}

#[test]
fn finalize_multi_plan_member_landed_not_closed_is_no_member() {
    let (a, b) = ("mp-landed-a", "mp-landed-b");
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    multi_plan_touch(&repo, a);
    multi_plan_add(&repo, b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    // The plan a landed on main with the same prompt as the branch holds, but is not closed. The
    // prompt differs from the merge base and equals the landing branch tip.
    let root = repo.launch_repo_root();
    git(&root, &["checkout", "-q", "main"]);
    multi_plan_touch(&repo, a);
    commit_all(&root, "land");
    git(&root, &["checkout", "-q", "feature"]);
    let receipt = multi_plan_gate(&repo, &multi_plan_prompt(&repo, b));
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    multi_plan_assert_single(&repo, b);
}

#[test]
fn finalize_multi_plan_member_main_committed_prompts() {
    let (a, b, c) = ("mp-main-a", "mp-main-b", "mp-main-c");
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    // The prompts of b and c are committed on main before the branch starts.
    git(&root, &["checkout", "-q", "main"]);
    multi_plan_add(&repo, b);
    multi_plan_add(&repo, c);
    commit_all(&root, "prompts");
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["reset", "-q", "--hard", "main"]);
    // The branch changes a and b, and not c.
    multi_plan_touch(&repo, a);
    multi_plan_touch(&repo, b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    let shared = multi_plan_shared_dir(&repo);
    assert!(shared.join(multi_plan_ledger_name(&[a, b])).exists());
    assert_eq!(fs::read_dir(&shared).unwrap().count(), 1);
}

#[test]
fn finalize_multi_plan_member_stale_prompt_before_merging_main() {
    let (a, b) = ("mp-stale-a", "mp-stale-b");
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    multi_plan_add(&repo, b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    // The plan a is closed on main, and the branch has not merged main yet.
    git(&root, &["checkout", "-q", "main"]);
    fs::remove_file(multi_plan_prompt(&repo, a)).unwrap();
    fs::remove_file(root.join(".dev/plans").join(format!("{a}.md"))).unwrap();
    commit_all(&root, "close");
    git(&root, &["checkout", "-q", "feature"]);
    assert!(multi_plan_prompt(&repo, a).exists());
    let receipt = multi_plan_gate(&repo, &multi_plan_prompt(&repo, b));
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    multi_plan_assert_single(&repo, b);
}

#[test]
fn finalize_multi_plan_member_on_the_landing_branch_is_only_the_target() {
    let (a, b) = ("mp-landing-a", "mp-landing-b");
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    git(
        &root,
        &["update-ref", "refs/gal/last-good", &full_head(&root)],
    );
    git(&root, &["checkout", "-q", "main"]);
    multi_plan_touch(&repo, a);
    multi_plan_add(&repo, b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    multi_plan_assert_single(&repo, a);
}

#[test]
fn finalize_multi_plan_member_changed_set_stops() {
    let (a, b, c) = ("mp-changed-a", "mp-changed-b", "mp-changed-c");
    let repo = multi_plan_two(a, b);
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&first).is_empty(), "{first}");
    let old = multi_plan_shared_dir(&repo).join(multi_plan_ledger_name(&[a, b]));
    let recorded = fs::read(&old).unwrap();
    // A third plan joins the branch, so the members no longer match the ledger.
    multi_plan_add(&repo, c);
    repo.launch_repo_change("core", &[("marker", ""), ("core_more", "")]);
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &old);
    assert_eq!(fs::read(&old).unwrap(), recorded);
}

#[test]
fn finalize_multi_plan_member_leaving_stops() {
    let (a, b) = ("mp-leaving-a", "mp-leaving-b");
    let repo = multi_plan_two(a, b);
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&first).is_empty(), "{first}");
    let shared = multi_plan_shared_dir(&repo).join(multi_plan_ledger_name(&[a, b]));
    let recorded = fs::read(&shared).unwrap();
    // The plan b leaves the branch, so a is the only member and the ledger lists both.
    let root = repo.launch_repo_root();
    fs::remove_file(multi_plan_prompt(&repo, b)).unwrap();
    fs::remove_file(root.join(".dev/plans").join(format!("{b}.md"))).unwrap();
    repo.launch_repo_change("core", &[("marker", ""), ("core_more", "")]);
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &shared);
    assert_eq!(fs::read(&shared).unwrap(), recorded);
    assert!(!repo.round_cli_ledger_path(a).exists());
}

#[test]
fn finalize_multi_plan_member_single_ledger_stops() {
    let (a, b) = ("mp-single-a", "mp-single-b");
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    multi_plan_touch(&repo, a);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&first).is_empty(), "{first}");
    multi_plan_assert_single(&repo, a);
    // The plan b joins after the plan a took rounds of its own.
    multi_plan_add(&repo, b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_more", "")]);
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(
        &receipt,
        "finalize-rounds-ledger-invalid",
        &repo.round_cli_ledger_path(a),
    );
}

#[test]
fn finalize_multi_plan_member_corrupt_shared_ledger_stops_a_single_plan() {
    let a = "mp-corrupt-a";
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    multi_plan_touch(&repo, a);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let shared = multi_plan_shared_dir(&repo);
    fs::create_dir_all(&shared).unwrap();
    let corrupt = shared.join("0123.json");
    fs::write(&corrupt, "{ broken").unwrap();
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &corrupt);
    assert_eq!(fs::read_to_string(&corrupt).unwrap(), "{ broken");
    // A ledger that parses but has no plans field, or whose plans do not match its name, stops too.
    fs::remove_file(&corrupt).unwrap();
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&first).is_empty(), "{first}");
    let without_plans = shared.join("4567.json");
    fs::copy(repo.round_cli_ledger_path(a), &without_plans).unwrap();
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &without_plans);
    let mut ledger = repo.round_cli_ledger(a);
    ledger["plans"] = serde_json::json!(["other-plan"]);
    fs::write(&without_plans, ledger.to_string()).unwrap();
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &without_plans);
}

// Branches whose plans cannot finalize together.

/// A feature branch where the prompt `a` of the fixture changed. The caller adds the other plan.
fn multi_plan_invalid_repo(a: &str) -> LaunchRepo {
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    multi_plan_touch(&repo, a);
    repo
}

/// Commits the changes, runs the gate of the first plan and returns the receipt.
fn multi_plan_invalid_gate(repo: &LaunchRepo) -> String {
    repo.launch_repo_change("core", &[("marker", ""), ("core_last", "")]);
    multi_plan_gate(repo, &repo.prompt.clone())
}

fn multi_plan_path(slug: &str) -> String {
    format!(".dev/plans/{slug}.prompt.md")
}

#[test]
fn finalize_multi_plan_invalid_unchecked_task() {
    let (a, b) = ("mpi-open-a", "mpi-open-b");
    let repo = multi_plan_invalid_repo(a);
    let tasks = format!(
        "{}\n- [ ] {} — pending",
        multi_plan_note(&multi_plan_root_commit(&repo)),
        tid(2)
    );
    multi_plan_write(&repo, b, "", &tasks);
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(
        &repo,
        &receipt,
        &[&multi_plan_path(b), &tid(2), "unchecked"],
    );
}

#[test]
fn finalize_multi_plan_invalid_landing_differs() {
    let (a, b) = ("mpi-land-a", "mpi-land-b");
    let repo = multi_plan_invalid_repo(a);
    let note = multi_plan_note(&multi_plan_root_commit(&repo));
    multi_plan_write(&repo, b, "Integration Branch: other-landing\n", &note);
    let receipt = multi_plan_invalid_gate(&repo);
    let expected = [a, b, "other-landing", "main", "different landing branches"];
    multi_plan_assert_invalid(&repo, &receipt, &expected);
}

#[test]
fn finalize_multi_plan_invalid_declared_error() {
    let (a, b) = ("mpi-decl-a", "mpi-decl-b");
    let repo = multi_plan_invalid_repo(a);
    let note = multi_plan_note(&multi_plan_root_commit(&repo));
    multi_plan_write(
        &repo,
        b,
        "Integration Branch: one\nIntegration Branch: two\n",
        &note,
    );
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(&repo, &receipt, &[&multi_plan_path(b), "more than once"]);
}

#[test]
fn finalize_multi_plan_invalid_unreadable_prompt() {
    let (a, b) = ("mpi-read-a", "mpi-read-b");
    let repo = multi_plan_invalid_repo(a);
    multi_plan_add(&repo, b);
    // A prompt that is not text cannot be read from the HEAD tree.
    let mut bytes = fs::read(multi_plan_prompt(&repo, b)).unwrap();
    bytes.push(0xff);
    fs::write(multi_plan_prompt(&repo, b), bytes).unwrap();
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(&repo, &receipt, &[&multi_plan_path(b), "cannot be read"]);
}

#[test]
fn finalize_multi_plan_invalid_scope_key_refused() {
    let a = "mpi-scope-a";
    let repo = multi_plan_invalid_repo(a);
    // An eight-digit slug is refused as a plan scope key.
    multi_plan_add(&repo, "20261202");
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(
        &repo,
        &receipt,
        &[&multi_plan_path("20261202"), "no plan scope key"],
    );
}

#[test]
fn finalize_multi_plan_invalid_no_noted_task() {
    let (a, b) = ("mpi-none-a", "mpi-none-b");
    let repo = multi_plan_invalid_repo(a);
    let line = format!("- [x] {} — done without a note", tid(1));
    multi_plan_write(&repo, b, "", &line);
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(
        &repo,
        &receipt,
        &[
            &multi_plan_path(b),
            "no checked task line with a commit note",
        ],
    );
}

#[test]
fn finalize_multi_plan_invalid_unresolvable_note() {
    let (a, b) = ("mpi-bad-a", "mpi-bad-b");
    let repo = multi_plan_invalid_repo(a);
    multi_plan_write(&repo, b, "", &multi_plan_note("deadbeefdeadbeef"));
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(
        &repo,
        &receipt,
        &[&multi_plan_path(b), "deadbeefdeadbeef", "names no commit"],
    );
}

#[test]
fn finalize_multi_plan_invalid_note_not_an_ancestor() {
    let (a, b) = ("mpi-anc-a", "mpi-anc-b");
    let repo = multi_plan_invalid_repo(a);
    let root = repo.launch_repo_root();
    // A commit on another branch exists, and HEAD does not contain it.
    commit_all(&root, "note of a");
    git(&root, &["checkout", "-q", "-b", "side"]);
    repo.launch_repo_change("other", &[("marker", ""), ("side_only", "")]);
    let side = full_head(&root);
    git(&root, &["checkout", "-q", "feature"]);
    multi_plan_write(&repo, b, "", &multi_plan_note(&side));
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(
        &repo,
        &receipt,
        &[&multi_plan_path(b), &side, "no ancestor of HEAD"],
    );
}

#[test]
fn finalize_multi_plan_invalid_stacked_branch() {
    let (a, b) = ("mpi-stack-a", "mpi-stack-b");
    let repo = multi_plan_invalid_repo(a);
    let root = repo.launch_repo_root();
    // The plan a finishes on the branch, and the plan b starts on top of it.
    repo.launch_repo_change("core", &[("marker", ""), ("core_a", "")]);
    let first = full_head(&root);
    multi_plan_write(&repo, a, "", &multi_plan_note(&first));
    repo.launch_repo_change("other", &[("marker", ""), ("other_a", "")]);
    repo.launch_repo_change("core", &[("marker", ""), ("core_b", "")]);
    let second = full_head(&root);
    multi_plan_write(&repo, b, "", &multi_plan_note(&second));
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(
        &repo,
        &receipt,
        &[
            a,
            b,
            &first,
            &second,
            "interleave",
            "land one of the plans first",
        ],
    );
}

#[test]
fn finalize_multi_plan_invalid_partial_cross_merge() {
    let (a, b) = ("mpi-cross-a", "mpi-cross-b");
    let repo = multi_plan_invalid_repo(a);
    let root = repo.launch_repo_root();
    git(&root, &["checkout", "-q", "-b", "a-work"]);
    repo.launch_repo_change("core", &[("marker", ""), ("core_a", "")]);
    let a_note = full_head(&root);
    multi_plan_write(&repo, a, "", &multi_plan_note(&a_note));
    repo.launch_repo_change("core", &[("marker", ""), ("core_a2", "")]);
    // The branch of b merges the branch of a once, before a is complete.
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["checkout", "-q", "-b", "b-work"]);
    repo.launch_repo_change("other", &[("marker", ""), ("other_b", "")]);
    git(&root, &["merge", "-q", "--no-edit", "a-work"]);
    repo.launch_repo_change("other", &[("marker", ""), ("other_b2", "")]);
    let b_note = full_head(&root);
    multi_plan_write(&repo, b, "", &multi_plan_note(&b_note));
    commit_all(&root, "record b");
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["merge", "-q", "--no-edit", "a-work"]);
    git(&root, &["merge", "-q", "--no-edit", "b-work"]);
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(&repo, &receipt, &[a, b, &a_note, &b_note, "interleave"]);
}

#[test]
fn finalize_multi_plan_unnoted_checked_line_does_not_stop() {
    let (a, b) = ("mpi-plain-a", "mpi-plain-b");
    let repo = multi_plan_invalid_repo(a);
    let tasks = format!(
        "{}\n- [x] {} — done without a note",
        multi_plan_note(&multi_plan_root_commit(&repo)),
        tid(2)
    );
    multi_plan_write(&repo, b, "", &tasks);
    let receipt = multi_plan_invalid_gate(&repo);
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    let shared = multi_plan_shared_dir(&repo).join(multi_plan_ledger_name(&[a, b]));
    assert!(shared.exists(), "{receipt}");
}

#[test]
fn finalize_multi_plan_landed_notes_do_not_interleave() {
    let (a, b) = ("mpi-landed-a", "mpi-landed-b");
    let repo = LaunchRepo::launch_repo_new(a, &[("core", None), ("other", None)], "");
    let root = repo.launch_repo_root();
    repo.launch_repo_change("core", &[("marker", ""), ("core_a", "")]);
    let first = full_head(&root);
    repo.launch_repo_change("core", &[("marker", ""), ("core_b", "")]);
    let second = full_head(&root);
    // The landing branch already holds both note commits, and the first is an ancestor of the second.
    git(&root, &["checkout", "-q", "main"]);
    git(&root, &["reset", "-q", "--hard", "feature"]);
    git(&root, &["checkout", "-q", "feature"]);
    multi_plan_write(&repo, a, "", &multi_plan_note(&first));
    multi_plan_write(&repo, b, "", &multi_plan_note(&second));
    let receipt = multi_plan_invalid_gate(&repo);
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(
        !receipt.contains("finalize-multi-plan-invalid"),
        "{receipt}"
    );
    let shared = multi_plan_shared_dir(&repo).join(multi_plan_ledger_name(&[a, b]));
    assert!(shared.exists(), "{receipt}");
}

#[test]
fn finalize_multi_plan_separate_branches_do_not_interleave() {
    let (a, b) = ("mpi-sep-a", "mpi-sep-b");
    let repo = multi_plan_invalid_repo(a);
    let root = repo.launch_repo_root();
    // Each plan finishes its task on its own branch, and neither branch holds the other's note.
    git(&root, &["checkout", "-q", "-b", "a-work"]);
    repo.launch_repo_change("core", &[("marker", ""), ("core_a", "")]);
    multi_plan_write(&repo, a, "", &multi_plan_note(&full_head(&root)));
    commit_all(&root, "record a");
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["checkout", "-q", "-b", "b-work"]);
    repo.launch_repo_change("other", &[("marker", ""), ("other_b", "")]);
    multi_plan_write(&repo, b, "", &multi_plan_note(&full_head(&root)));
    commit_all(&root, "record b");
    git(&root, &["checkout", "-q", "feature"]);
    git(&root, &["merge", "-q", "--no-edit", "a-work"]);
    git(&root, &["merge", "-q", "--no-edit", "b-work"]);
    let receipt = multi_plan_invalid_gate(&repo);
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(
        !receipt.contains("finalize-multi-plan-invalid"),
        "{receipt}"
    );
    let shared = multi_plan_shared_dir(&repo).join(multi_plan_ledger_name(&[a, b]));
    assert!(shared.exists(), "{receipt}");
}

#[test]
fn finalize_multi_plan_invalid_same_scope_key() {
    let a = "mpi-same-a";
    let repo = multi_plan_invalid_repo(a);
    // Both names derive the scope key mpi-same-b, so the two prompts would share one ledger key.
    multi_plan_add(&repo, "mpi-same-b");
    multi_plan_add(&repo, "mpi same-b");
    let receipt = multi_plan_invalid_gate(&repo);
    multi_plan_assert_invalid(
        &repo,
        &receipt,
        &[
            "mpi-same-b.prompt.md",
            "mpi same-b.prompt.md",
            "same plan scope key",
        ],
    );
}

// Rounds of plans that share a ledger.

/// The checked task lines of a plan. Each task holds one Acceptance command, and an empty command
/// leaves the task without Acceptance. Every note names the first commit of the repository.
fn shared_tasks(repo: &LaunchRepo, tasks: &[(&str, &str)]) -> String {
    let root = multi_plan_root_commit(repo);
    let lines: Vec<String> = tasks
        .iter()
        .map(|(task, command)| {
            let acceptance = if command.is_empty() {
                String::new()
            } else {
                format!("\n  - **Acceptance**: `{command}`")
            };
            format!("- [x] {task} — done. *({root})*{acceptance}")
        })
        .collect();
    lines.join("\n")
}

/// The tasks of a plan, each as a task id and one Acceptance command.
type SharedTasks<'a> = &'a [(&'a str, &'a str)];

/// A feature branch with the plans `a` and `b`, which hold the given tasks, and one change of
/// `core` that the Acceptance commands do not name.
fn shared_repo(
    (a, b): (&str, &str),
    packages: &[(&str, Option<&str>)],
    (tasks_a, tasks_b): (SharedTasks, SharedTasks),
) -> LaunchRepo {
    let repo = LaunchRepo::launch_repo_new(a, packages, "");
    let (text_a, text_b) = (shared_tasks(&repo, tasks_a), shared_tasks(&repo, tasks_b));
    multi_plan_write(&repo, a, "", &text_a);
    multi_plan_write(&repo, b, "", &text_b);
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    repo
}

fn shared_ledger_path(repo: &LaunchRepo, (a, b): (&str, &str)) -> PathBuf {
    multi_plan_shared_dir(repo).join(multi_plan_ledger_name(&[a, b]))
}

fn shared_ledger(repo: &LaunchRepo, plans: (&str, &str)) -> serde_json::Value {
    let path = shared_ledger_path(repo, plans);
    serde_json::from_slice(
        &fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .unwrap()
}

/// Runs the merge step of the gate `gate` for the plan `slug` and returns the receipt.
fn shared_merge_step(repo: &LaunchRepo, slug: &str, gate: &str) -> String {
    repo.launch_repo_clear();
    let receipt = repo.launch_repo_root().join("merge.receipt.md");
    let _ = fs::remove_file(&receipt);
    let prompt = multi_plan_prompt(repo, slug);
    let output = repo.launch_repo_gal(
        &repo.launch_repo_root(),
        &[
            "finalize-check",
            prompt.to_str().unwrap(),
            "--integration-merge",
            gate,
            "--receipt",
            receipt.to_str().unwrap(),
        ],
    );
    fs::read_to_string(&receipt).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

const SHARED_PACKAGES: [(&str, Option<&str>); 3] =
    [("core", None), ("extra", None), ("other", None)];

#[test]
fn finalize_shared_round_one_includes_every_member_acceptance() {
    let plans = ("sh-one-a", "sh-one-b");
    let other = "cargo test -p other --lib marker";
    let extra = "cargo test -p extra --lib marker";
    // Both plans name the same command, and the second plan adds another one.
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (&[(&tid(1), other)], &[(&tid(1), other), (&tid(2), extra)]),
    );
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert_eq!(
        repo.launch_repo_launches(),
        [
            "core::core_new",
            "core::marker",
            "extra::marker",
            "other::marker"
        ],
        "{receipt}"
    );
    // The units are merged, deduplicated and numbered by the selection finish.
    let ledger = shared_ledger(&repo, plans);
    let units = ledger["rounds"][0]["units"].as_array().unwrap();
    let commands: Vec<&str> = units
        .iter()
        .map(|unit| unit["command"].as_str().unwrap_or_default())
        .collect();
    // One unit for each package, although the command of `other` is declared twice.
    assert_eq!(units.len(), 3, "{ledger}");
    let expected = [
        "cargo test -p core --lib",
        "cargo test -p other --lib marker",
        "cargo test -p extra --lib marker",
    ];
    assert_eq!(commands, expected, "{ledger}");
    let ids: Vec<&str> = units
        .iter()
        .map(|unit| unit["id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(ids, ["unit-001", "unit-002", "unit-003"], "{ledger}");
}

#[test]
fn finalize_shared_round_one_replays_for_the_second_member() {
    let plans = ("sh-replay-a", "sh-replay-b");
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra --lib marker")],
        ),
    );
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&first).is_empty(), "{first}");
    assert!(!repo.launch_repo_launches().is_empty(), "{first}");
    let recorded = fs::read(shared_ledger_path(&repo, plans)).unwrap();
    let second = multi_plan_gate(&repo, &multi_plan_prompt(&repo, plans.1));
    assert!(repo.launch_repo_launches().is_empty(), "{second}");
    assert!(second.contains("replay of finalize round 1"), "{second}");
    assert!(failed_test_rows(&second).is_empty(), "{second}");
    assert_eq!(
        fs::read(shared_ledger_path(&repo, plans)).unwrap(),
        recorded
    );
}

#[test]
fn finalize_shared_round_two_keeps_another_member_issue() {
    let plans = ("sh-two-a", "sh-two-b");
    // The plan b names a whole crate, which no unit can run, so its issue belongs to no unit.
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra")],
        ),
    );
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    let rows = failed_test_rows(&first);
    assert_eq!(rows.len(), 1, "{first}");
    assert!(rows[0].contains("scope-gap"), "{first}");
    // The fix commit leaves the plan b as it is, and the issue of round 1 must stand in round 2.
    repo.launch_repo_change("core", &[("marker", ""), ("core_fix", "")]);
    let second = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(
        failed_test_rows(&second)
            .iter()
            .any(|row| row.contains("engine issue kind scope-gap")),
        "{second}"
    );
    assert_eq!(
        shared_ledger(&repo, plans)["rounds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn finalize_shared_merge_step_replays_for_the_second_member() {
    let plans = ("sh-merge-a", "sh-merge-b");
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra --lib marker")],
        ),
    );
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&first).is_empty(), "{first}");
    let second = multi_plan_gate(&repo, &multi_plan_prompt(&repo, plans.1));
    assert!(failed_test_rows(&second).is_empty(), "{second}");
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("marker", ""), ("main_new", "")]);
    });
    let step = shared_merge_step(&repo, plans.0, &gate);
    assert!(failed_test_rows(&step).is_empty(), "{step}");
    assert!(!repo.launch_repo_launches().is_empty(), "{step}");
    let recorded = fs::read(shared_ledger_path(&repo, plans)).unwrap();
    // The second plan takes the merge result of the same round and starts no unit.
    let replay = shared_merge_step(&repo, plans.1, &gate);
    assert!(repo.launch_repo_launches().is_empty(), "{replay}");
    assert!(
        replay.contains("replay of the merge step of finalize round 1"),
        "{replay}"
    );
    assert_eq!(
        fs::read(shared_ledger_path(&repo, plans)).unwrap(),
        recorded
    );
}

#[test]
fn finalize_shared_same_task_id_in_two_plans() {
    let plans = ("sh-same-a", "sh-same-b");
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra --lib marker")],
        ),
    );
    // The first task of the plan a has a task run at this commit, so its result is reused.
    let root = repo.launch_repo_root();
    let head = full_head(&root);
    let status = format!("Task Base Commit: {head}\nTask Final Commit: {head}\n");
    let tasks = shared_tasks(&repo, &[(&tid(1), "cargo test -p other --lib marker")]);
    multi_plan_write(&repo, plans.0, &status, &tasks);
    // Only the execution prompt may change, which the task run accepts as uncommitted.
    git(
        &root,
        &["checkout", "--", &format!(".dev/plans/{}.md", plans.0)],
    );
    let prompt = format!(".dev/plans/{}.prompt.md", plans.0);
    let run = repo.launch_repo_gal(
        &root,
        &[
            "test-run",
            "--prompt",
            &prompt,
            "--mode",
            "task",
            "--task",
            &tid(1),
        ],
    );
    assert!(run.status.success(), "{run:?}");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let record = stdout
        .lines()
        .find_map(|line| line.strip_prefix("TEST_RUN: "))
        .unwrap_or_else(|| panic!("no TEST_RUN line: {stdout}"))
        .trim()
        .to_owned();
    let directory = root.join(".dev/pipeline").join(plans.0).join(tid(1));
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("test-run.current.json"),
        serde_json::json!({"run": record, "head": head}).to_string(),
    )
    .unwrap();
    commit_all(&root, "record the plan");
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    // The same task id holds two decisions, one for each scope key, and the selection after the
    // run reads both again. A shared key would make the two selections differ.
    let (reused, rerun) = (
        format!(
            "the task-level evidence query passed on the HEAD tree, for [{}:{}: ",
            plans.0,
            tid(1)
        ),
        format!("the query did not pass, for [{}:{}: ", plans.1, tid(1)),
    );
    assert!(receipt.contains(&reused), "{reused}: {receipt}");
    assert!(receipt.contains(&rerun), "{rerun}: {receipt}");
    assert!(
        !receipt.contains("| verification-selection-current |"),
        "{receipt}"
    );
    let launches = repo.launch_repo_launches();
    assert!(
        launches.contains(&"extra::marker".to_owned()),
        "{launches:?}"
    );
    assert!(
        !launches.contains(&"other::marker".to_owned()),
        "the reused task ran again: {launches:?}"
    );
}

#[test]
fn finalize_shared_merge_step_keeps_another_member_issue() {
    let plans = ("sh-mkeep-a", "sh-mkeep-b");
    // The plan b names a whole crate, which no unit can run, so its issue belongs to no unit.
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra")],
        ),
    );
    let first = multi_plan_gate(&repo, &repo.prompt.clone());
    let rows = failed_test_rows(&first);
    assert_eq!(rows.len(), 1, "{first}");
    assert!(rows[0].contains("scope-gap"), "{first}");
    // A commit after the gate round is the gate HEAD of the merge step, so the merge opens round 2.
    repo.launch_repo_change("core", &[("marker", ""), ("core_fix", "")]);
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("marker", ""), ("main_new", "")]);
    });
    let step = shared_merge_step(&repo, plans.0, &gate);
    assert!(
        failed_test_rows(&step)
            .iter()
            .any(|row| row.contains("engine issue kind scope-gap")),
        "{step}"
    );
    let ledger = shared_ledger(&repo, plans);
    assert_eq!(ledger["rounds"].as_array().unwrap().len(), 2, "{ledger}");
}

#[test]
fn finalize_shared_unreadable_acceptance_stops_the_gate() {
    let plans = ("sh-bad-a", "sh-bad-b");
    // The plan b holds an Acceptance line that does not parse. Its error stops every member.
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra --lib marker --no-such-flag")],
        ),
    );
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    // The selection is unavailable, as for a single plan, and the message names the plan b.
    let blocker = format!(
        "| authoritative-command | not-run | \u{2014} | BLOCKER finalize-test-selection-unavailable: sh-bad-b: {}: invalid Acceptance declaration",
        tid(1)
    );
    assert!(receipt.contains(&blocker), "{receipt}");
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    assert!(!shared_ledger_path(&repo, plans).exists(), "{receipt}");
}

/// The member `member` of a shared ledger with three failed rounds stops on the shared rounds.
fn shared_rounds_exhausted_stops(plans: (&str, &str), member: usize) {
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (&[(&tid(1), "")], &[(&tid(1), "")]),
    );
    repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL), ("passing_1", "")]);
    let receipt = repo.round_cli_next();
    assert_eq!(
        shared_ledger(&repo, plans)["rounds"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{receipt}"
    );
    // Rounds 2 and 3 are written into the shared ledger, not run, to keep the test under the time limit.
    repo.round_cli_extend_ledger(&shared_ledger_path(&repo, plans), 3, |round| {
        let extra = format!("passing_{round}");
        repo.launch_repo_change("core", &[("broken", ROUND_CLI_FAIL), (extra.as_str(), "")]);
    });
    repo.launch_repo_change("core", &[("broken", "")]);
    let ledger = shared_ledger_path(&repo, plans);
    let before = fs::read(&ledger).unwrap();
    // A plan that stops on the shared rounds launches nothing, so the launch log stays empty.
    let slug = [plans.0, plans.1][member];
    let receipt = multi_plan_gate(&repo, &multi_plan_prompt(&repo, slug));
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-exhausted", &ledger);
    assert_eq!(fs::read(&ledger).unwrap(), before);
}

#[test]
fn finalize_shared_rounds_exhausted_stops_the_first_member() {
    shared_rounds_exhausted_stops(("sh-limit-a", "sh-limit-b"), 0);
}

#[test]
fn finalize_shared_rounds_exhausted_stops_the_second_member() {
    shared_rounds_exhausted_stops(("sh-limit-c", "sh-limit-d"), 1);
}

#[test]
fn finalize_shared_gate_is_refused_after_the_first_worktree_archive() {
    let plans = ("sh-arch-a", "sh-arch-b");
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra --lib marker")],
        ),
    );
    let ledger = shared_ledger_path(&repo, plans);
    // The skill archives the first member at the worktree boundary, which closes the worktree.
    let root = repo.launch_repo_root();
    let receipt = root
        .join(".dev/pipeline")
        .join(plans.0)
        .join("preflight.receipt.md");
    fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    fs::write(&receipt, "run_id: sh-arch-run\n").unwrap();
    let prompt = multi_plan_prompt(&repo, plans.0);
    let root_arg = root.to_str().unwrap();
    let archived = repo.launch_repo_gal(
        &root,
        &[
            "finalize-check",
            prompt.to_str().unwrap(),
            "--archive",
            "--run",
            "sh-arch-run",
            "--source-worktree",
            root_arg,
            "--boundary",
            "worktree-remove",
        ],
    );
    assert!(archived.status.success(), "{archived:?}");
    let stdout = String::from_utf8_lossy(&archived.stdout).into_owned();
    let value = |key: &str| {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}: ")))
            .unwrap_or_else(|| panic!("{key}: {stdout}"))
            .to_owned()
    };
    let verified = repo.launch_repo_gal(
        &root,
        &[
            "finalize-check",
            "--verify-archive",
            "--archive-proof",
            &value("archive_proof_id"),
            "--run",
            "sh-arch-run",
            "--source-worktree",
            root_arg,
            "--source-set",
            &value("source_set_id"),
            "--boundary",
            "worktree-remove",
        ],
    );
    assert!(verified.status.success(), "{verified:?}");
    // Every member gate is refused afterwards, and no shared ledger is written.
    repo.launch_repo_clear();
    for slug in [plans.1, plans.0] {
        let prompt = multi_plan_prompt(&repo, slug);
        let refused = repo.launch_repo_gal(&root, &["finalize-check", prompt.to_str().unwrap()]);
        assert_eq!(refused.status.code(), Some(1), "{slug}: {refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr)
                .contains("refused: Closed: source worktree is archived"),
            "{slug}: {refused:?}"
        );
    }
    assert!(repo.launch_repo_launches().is_empty());
    assert!(!ledger.exists());
}

fn git_output(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

// The read-only landing check after the merge step.

/// What `--landing-ready` must leave untouched: the receipts, the ledgers and the launch log.
type LandingState = (Vec<(String, Vec<u8>)>, Vec<String>);

impl LaunchRepo {
    /// Runs `finalize-check <prompt> --landing-ready` against the receipt file `receipt`.
    fn landing_cli_run(
        &self,
        prompt: &Path,
        receipt: &str,
        extra: &[&str],
    ) -> std::process::Output {
        let receipt = self.launch_repo_root().join(receipt);
        let mut args = vec![
            "finalize-check",
            prompt.to_str().unwrap(),
            "--landing-ready",
        ];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["--receipt", receipt.to_str().unwrap()]);
        self.launch_repo_gal(&self.launch_repo_root(), &args)
    }

    /// The receipts, the ledgers and the launches that the check must not change.
    fn landing_cli_state(&self) -> LandingState {
        let root = self.launch_repo_root();
        let mut files = Vec::new();
        for name in ["merge.receipt.md", "finalize.receipt.md"] {
            if let Ok(bytes) = fs::read(root.join(name)) {
                files.push((name.to_owned(), bytes));
            }
        }
        for directory in [
            root.join(".git/gal/finalize-rounds"),
            root.join(".git/gal/finalize-rounds/shared"),
        ] {
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.path().is_file() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    files.push((name, fs::read(entry.path()).unwrap()));
                }
            }
        }
        files.sort();
        (files, self.launch_repo_launches())
    }

    /// The check refuses with the stale blocker, names every needle and changes nothing.
    fn landing_cli_assert_stale(
        &self,
        prompt: &Path,
        receipt: &str,
        extra: &[&str],
        needles: &[&str],
    ) -> String {
        let before = self.landing_cli_state();
        let output = self.landing_cli_run(prompt, receipt, extra);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            stderr.contains("BLOCKER finalize-landing-stale: "),
            "{stderr}"
        );
        for needle in needles {
            assert!(stderr.contains(needle), "{needle}: {stderr}");
        }
        assert!(self.landing_cli_state() == before, "{stderr}");
        stderr
    }

    /// The check passes and changes nothing.
    fn landing_cli_assert_ready(&self, prompt: &Path, receipt: &str) -> String {
        let before = self.landing_cli_state();
        let output = self.landing_cli_run(prompt, receipt, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(
            stdout.contains("landing-ready: landing branch main at "),
            "{stdout}"
        );
        assert!(self.landing_cli_state() == before, "{stdout}");
        stdout
    }

    /// Commits a change on `main` and returns to `feature`, without merging it.
    fn landing_cli_move_landing(&self, name: &str) -> String {
        let root = self.launch_repo_root();
        git(&root, &["checkout", "-q", "main"]);
        fs::write(root.join(name), "moved\n").unwrap();
        let tip = commit_all(&root, name);
        git(&root, &["checkout", "-q", "feature"]);
        tip
    }
}

/// A repo whose merge step passed on a merged HEAD: round 1 passed, one incoming change of
/// `other` was merged, and the merge step ran with the gate HEAD, which the result returns.
fn landing_cli_merged(slug: &str) -> (LaunchRepo, String) {
    let repo = round_cli_passed_first(slug);
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("marker", ""), ("main_new", "")]);
    });
    let receipt = repo.merge_cli_step(&gate);
    assert!(receipt.contains("overall: pass"), "{receipt}");
    (repo, gate)
}

#[test]
fn finalize_landing_ready_passes_when_nothing_moved() {
    let (repo, _) = landing_cli_merged("landing-pass");
    let root = repo.launch_repo_root();
    let receipt = fs::read_to_string(root.join("merge.receipt.md")).unwrap();
    let tip = git_output(&root, &["rev-parse", "refs/heads/main"]);
    let head = full_head(&root);
    assert!(
        receipt.contains(&format!("\nlanding_tip: {tip}\n"))
            && receipt.contains(&format!("\nmerged_head: {head}\n")),
        "{receipt}"
    );
    let stdout = repo.landing_cli_assert_ready(&repo.prompt.clone(), "merge.receipt.md");
    assert!(stdout.contains(&tip) && stdout.contains(&head), "{stdout}");
}

#[test]
fn finalize_landing_ready_nothing_new_receipt_passes() {
    let slug = "landing-nothing-new";
    let repo = round_cli_passed_first(slug);
    let root = repo.launch_repo_root();
    let head = full_head(&root);
    // Both runs use the default receipt path of the merge step.
    let prompt = repo.prompt.to_str().unwrap().to_owned();
    repo.launch_repo_clear();
    let step = repo.launch_repo_gal(
        &root,
        &["finalize-check", &prompt, "--integration-merge", &head],
    );
    assert_eq!(step.status.code(), Some(0), "{step:?}");
    let default = root
        .join(".dev/pipeline")
        .join(slug)
        .join("finalize-check.integration-merge.receipt.md");
    let text = fs::read_to_string(&default).unwrap();
    let tip = git_output(&root, &["rev-parse", "refs/heads/main"]);
    assert!(
        text.contains("nothing new arrived")
            && text.contains(&format!("\nlanding_tip: {tip}\n"))
            && text.contains(&format!("\nmerged_head: {head}\n")),
        "{text}"
    );
    let output = repo.launch_repo_gal(&root, &["finalize-check", &prompt, "--landing-ready"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(repo.launch_repo_launches().is_empty());
    assert_eq!(fs::read_to_string(&default).unwrap(), text);
}

#[test]
fn finalize_landing_ready_landing_moved_prints_merged_head() {
    let (repo, _) = landing_cli_merged("landing-moved");
    let root = repo.launch_repo_root();
    let merged = full_head(&root);
    let recorded = git_output(&root, &["rev-parse", "refs/heads/main"]);
    let moved = repo.landing_cli_move_landing("moved.txt");
    let moved = git_output(&root, &["rev-parse", &moved]);
    let stderr = repo.landing_cli_assert_stale(
        &repo.prompt.clone(),
        "merge.receipt.md",
        &[],
        &[
            &format!("landing tip recorded {recorded}, current {moved}"),
            &format!("merged head recorded {merged}, current {merged}"),
            "Run `git merge main` and then the merge step with the gate HEAD ",
            &format!("the gate HEAD {merged}"),
        ],
    );
    assert!(!stderr.contains("Rerun the full finalize gate"), "{stderr}");
}

#[test]
fn finalize_landing_ready_rerun_with_merged_head_updates_the_round() {
    let slug = "landing-rerun";
    let (repo, _) = landing_cli_merged(slug);
    let root = repo.launch_repo_root();
    let merged = full_head(&root);
    // The landing branch moves again, and the feature branch takes the change as the message says.
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change(
            "other",
            &[("marker", ""), ("main_new", ""), ("main_two", "")],
        );
    });
    assert_eq!(gate, merged);
    let receipt = repo.merge_cli_step(&gate);
    assert!(receipt.contains("overall: pass"), "{receipt}");
    assert!(
        repo.launch_repo_launches()
            .contains(&"other::main_two".to_owned()),
        "{receipt}"
    );
    // The round of the first merge step is updated in place.
    assert_eq!(repo.round_cli_count(slug), 1, "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    assert_eq!(
        ledger["rounds"][0]["merge"]["gate_head"], merged,
        "{ledger}"
    );
    assert_eq!(ledger["rounds"][0]["head"], full_head(&root), "{ledger}");
    repo.landing_cli_assert_ready(&repo.prompt.clone(), "merge.receipt.md");
}

#[test]
fn finalize_landing_ready_rerun_with_the_old_gate_head_is_ledger_invalid() {
    let slug = "landing-old-gate";
    let (repo, old_gate) = landing_cli_merged(slug);
    repo.merge_cli_incoming(|_| {
        repo.launch_repo_change(
            "other",
            &[("marker", ""), ("main_new", ""), ("main_two", "")],
        );
    });
    let ledger = repo.round_cli_ledger_path(slug);
    let before = fs::read(&ledger).unwrap();
    let receipt = repo.merge_cli_step(&old_gate);
    assert!(repo.launch_repo_launches().is_empty(), "{receipt}");
    round_cli_assert_stop(&receipt, "finalize-rounds-ledger-invalid", &ledger);
    assert_eq!(fs::read(&ledger).unwrap(), before);
}

#[test]
fn finalize_landing_ready_shared_merge_step_replays_the_second_member() {
    let plans = ("landing-sh-a", "landing-sh-b");
    let repo = shared_repo(
        plans,
        &SHARED_PACKAGES,
        (
            &[(&tid(1), "cargo test -p other --lib marker")],
            &[(&tid(1), "cargo test -p extra --lib marker")],
        ),
    );
    // Only the first member runs its own gate. The second member's gate is not run, to keep the
    // test under the time limit.
    let receipt = multi_plan_gate(&repo, &repo.prompt.clone());
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    let first = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("marker", ""), ("main_new", "")]);
    });
    let step = shared_merge_step(&repo, plans.0, &first);
    assert!(failed_test_rows(&step).is_empty(), "{step}");
    assert!(!repo.launch_repo_launches().is_empty(), "{step}");
    let ledger = shared_ledger(&repo, plans);
    assert_eq!(ledger["rounds"].as_array().unwrap().len(), 1, "{ledger}");
    assert_eq!(ledger["rounds"][0]["merge"]["gate_head"], first, "{ledger}");
    let recorded = fs::read(shared_ledger_path(&repo, plans)).unwrap();
    // The second member replays the record of the first merge step, so it launches nothing.
    let replay = shared_merge_step(&repo, plans.1, &first);
    assert!(repo.launch_repo_launches().is_empty(), "{replay}");
    assert!(
        replay.contains("replay of the merge step of finalize round 1"),
        "{replay}"
    );
    assert_eq!(
        fs::read(shared_ledger_path(&repo, plans)).unwrap(),
        recorded
    );
}

#[test]
fn finalize_landing_ready_new_feature_commit_needs_the_full_gate() {
    let (repo, _) = landing_cli_merged("landing-feature");
    let merged = full_head(&repo.launch_repo_root());
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", ""), ("late", "")]);
    let stderr = repo.landing_cli_assert_stale(
        &repo.prompt.clone(),
        "merge.receipt.md",
        &[],
        &[
            &format!("merged head recorded {merged}, current "),
            "has work that the merge step did not test",
            "Rerun the full finalize gate from Sequence 1",
        ],
    );
    assert!(!stderr.contains("Run `git merge"), "{stderr}");
}

#[test]
fn finalize_landing_ready_reset_head_needs_the_full_gate() {
    let (repo, gate) = landing_cli_merged("landing-reset");
    let root = repo.launch_repo_root();
    let merged = full_head(&root);
    git(&root, &["reset", "-q", "--hard", &gate]);
    let stderr = repo.landing_cli_assert_stale(
        &repo.prompt.clone(),
        "merge.receipt.md",
        &[],
        &[
            &format!("merged head recorded {merged}, current {gate}"),
            "no longer contains the tested merged head",
            "Rerun the full finalize gate from Sequence 1",
        ],
    );
    assert!(!stderr.contains("Run `git merge"), "{stderr}");
}

#[test]
fn finalize_landing_ready_missing_or_failed_receipt() {
    let repo = round_cli_passed_first("landing-unusable");
    let prompt = repo.prompt.clone();
    // No merge receipt exists yet.
    repo.landing_cli_assert_stale(
        &prompt,
        "merge.receipt.md",
        &[],
        &["no usable merged_head: ", "cannot be read"],
    );
    // A full-gate receipt records no tested pair.
    repo.landing_cli_assert_stale(
        &prompt,
        "finalize.receipt.md",
        &[],
        &["no usable merged_head: "],
    );
    // A failed merge step records the pair too, but its receipt does not pass.
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("other_broken", ROUND_CLI_FAIL)]);
    });
    let receipt = repo.merge_cli_step(&gate);
    assert!(!failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(receipt.contains("\nmerged_head: "), "{receipt}");
    assert!(receipt.contains("overall: fail"), "{receipt}");
    repo.landing_cli_assert_stale(
        &prompt,
        "merge.receipt.md",
        &[],
        &[
            "no usable merged_head: ",
            "does not pass",
            "rerun the merge step with it as the gate HEAD, otherwise rerun the full gate",
        ],
    );
}

#[test]
fn finalize_landing_ready_scope_must_match() {
    let (repo, _) = landing_cli_merged("landing-scope");
    let prompt = repo.prompt.clone();
    repo.landing_cli_assert_ready(&prompt, "merge.receipt.md");
    // The receipt binds the standalone scope, so another scope cannot use it.
    repo.landing_cli_assert_stale(
        &prompt,
        "merge.receipt.md",
        &["--scope", "coordinator:other-scope"],
        &["no usable merged_head: "],
    );
}

#[test]
fn finalize_landing_ready_tampered_envelope() {
    let (repo, _) = landing_cli_merged("landing-tamper");
    let prompt = repo.prompt.clone();
    let path = repo.launch_repo_root().join("merge.receipt.md");
    let text = fs::read_to_string(&path).unwrap();
    let tampered: Vec<String> = text
        .lines()
        .map(|line| {
            if line.starts_with("execution_binding_sha256: ") {
                format!("execution_binding_sha256: {}", "0".repeat(64))
            } else {
                line.to_owned()
            }
        })
        .collect();
    assert_ne!(tampered.join("\n"), text.trim_end());
    fs::write(&path, format!("{}\n", tampered.join("\n"))).unwrap();
    repo.landing_cli_assert_stale(
        &prompt,
        "merge.receipt.md",
        &[],
        &["no usable merged_head: "],
    );
}

#[test]
fn finalize_landing_ready_conflicting_flags_are_usage() {
    let (repo, gate) = landing_cli_merged("landing-flags");
    let prompt = repo.prompt.clone();
    for extra in [
        vec!["--hygiene-only"],
        vec!["--integration-merge", gate.as_str()],
    ] {
        let before = repo.landing_cli_state();
        let output = repo.landing_cli_run(&prompt, "merge.receipt.md", &extra);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(64), "{extra:?}: {output:?}");
        assert!(stderr.contains("mutually exclusive"), "{stderr}");
        assert!(repo.landing_cli_state() == before, "{extra:?}");
    }
}

#[test]
fn finalize_landing_ready_forged_overall_line_in_a_failed_receipt_is_refused() {
    let repo = round_cli_passed_first("landing-forged-overall");
    let prompt = repo.prompt.clone();
    let gate = repo.merge_cli_incoming(|_| {
        repo.launch_repo_change("other", &[("other_broken", ROUND_CLI_FAIL)]);
    });
    let receipt = repo.merge_cli_step(&gate);
    assert!(receipt.contains("overall: fail"), "{receipt}");
    // A later line of the same shape, as a summary text can carry, must not count.
    let path = repo.launch_repo_root().join("merge.receipt.md");
    fs::write(&path, format!("{receipt}\noverall: pass\n")).unwrap();
    repo.landing_cli_assert_stale(
        &prompt,
        "merge.receipt.md",
        &[],
        &["no usable merged_head: ", "does not pass"],
    );
}

#[test]
fn finalize_landing_ready_merging_the_moved_landing_asks_for_the_merge_step_rerun() {
    let (repo, _) = landing_cli_merged("landing-merged-main");
    let root = repo.launch_repo_root();
    let merged = full_head(&root);
    repo.landing_cli_move_landing("moved.txt");
    // The feature branch takes the landing commit, as the message of the moved landing says.
    git(&root, &["merge", "-q", "--no-edit", "main"]);
    let stderr = repo.landing_cli_assert_stale(
        &repo.prompt.clone(),
        "merge.receipt.md",
        &[],
        &[
            &format!("merged head recorded {merged}, current "),
            "Run `git merge main` and then the merge step with the gate HEAD ",
            &format!("the gate HEAD {merged}"),
        ],
    );
    assert!(!stderr.contains("Rerun the full finalize gate"), "{stderr}");
}

#[test]
fn finalize_gate_progress_cli_prints_the_steps_and_the_failed_unit_on_stderr() {
    let repo = LaunchRepo::launch_repo_new("gate-progress", &[("core", None), ("alpha", None)], "");
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    repo.launch_repo_change("alpha", &[("alpha_broken", "assert_eq!(1, 2);")]);
    let root = repo.launch_repo_root();
    let receipt_path = root.join("finalize.receipt.md");
    let output = repo.launch_repo_gal(
        &root,
        &[
            "finalize-check",
            repo.prompt.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let receipt =
        fs::read_to_string(&receipt_path).unwrap_or_else(|error| panic!("{error}: {stderr}"));
    let position = |needle: &str| {
        stderr
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} is missing: {stderr}"))
    };
    let selection_start = position("FINALIZE_PROGRESS: step=verification-selection start");
    let selection_end = position("FINALIZE_PROGRESS: step=verification-selection elapsed_ms=");
    let tests_start = position("FINALIZE_PROGRESS: step=tests start");
    let first_count = position("FINALIZE_PROGRESS: tests 0/");
    let failed = position("FINALIZE_UNIT_FAIL: ");
    let tests_end = position("FINALIZE_PROGRESS: step=tests elapsed_ms=");
    assert!(selection_start < selection_end, "{stderr}");
    assert!(selection_end < tests_start, "{stderr}");
    assert!(tests_start < first_count, "{stderr}");
    assert!(first_count < failed, "{stderr}");
    assert!(
        failed < tests_end,
        "the failed unit line comes while the tests run: {stderr}"
    );
    let fields: Vec<&str> = stderr[failed..]
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    assert_eq!(fields.len(), 3, "{stderr}");
    assert_eq!(fields[2], "case-failed", "{stderr}");
    assert!(
        receipt.contains(fields[1]),
        "the receipt names the same unit: {receipt}"
    );
    assert!(!stdout.contains("FINALIZE_"), "{stdout}");
    assert!(!receipt.contains("FINALIZE_PROGRESS"), "{receipt}");
    assert_eq!(failed_test_rows(&receipt).len(), 1, "{receipt}");
}

/// The record of a started round beside the ledger of `slug`.
fn finalize_gate_receipt_started_record(repo: &LaunchRepo, slug: &str) -> PathBuf {
    let ledger = repo.round_cli_ledger_path(slug);
    let name = format!("{}.started", ledger.file_name().unwrap().to_string_lossy());
    ledger.with_file_name(name)
}

#[test]
fn finalize_gate_receipt_cli_pass_writes_the_result_and_the_round() {
    let slug = "gate-receipt-pass";
    let repo = LaunchRepo::launch_repo_new(slug, &[("core", None), ("other", None)], "");
    repo.launch_repo_change("core", &[("marker", ""), ("core_new", "")]);
    let receipt = repo.launch_repo_finalize();
    assert!(failed_test_rows(&receipt).is_empty(), "{receipt}");
    assert!(!receipt.contains("| gate-run |"), "{receipt}");
    assert!(
        !receipt.contains("finalize-gate-interrupted"),
        "the result replaces the started receipt: {receipt}"
    );
    assert_eq!(repo.round_cli_count(slug), 1, "{receipt}");
    assert!(
        !finalize_gate_receipt_started_record(&repo, slug).exists(),
        "a run that ended leaves no started record: {receipt}"
    );
}

#[test]
fn finalize_gate_receipt_cli_failure_writes_the_result_and_the_round() {
    let slug = "gate-receipt-fail";
    let (repo, receipt) = round_cli_failed_first(slug);
    assert!(receipt.contains("overall: fail"), "{receipt}");
    assert!(!receipt.contains("| gate-run |"), "{receipt}");
    let ledger = repo.round_cli_ledger(slug);
    let failed = ledger["rounds"][0]["failed_units"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{ledger}");
    assert!(
        !finalize_gate_receipt_started_record(&repo, slug).exists(),
        "a run that ended leaves no started record: {receipt}"
    );
}

#[test]
fn finalize_gate_receipt_cli_stopped_run_leaves_a_blocking_receipt_and_a_round_record() {
    let slug = "gate-receipt-stopped";
    let repo = round_cli_passed_first(slug);
    let before = fs::read(repo.round_cli_ledger_path(slug)).unwrap();
    let receipt_path = repo.launch_repo_root().join("finalize.receipt.md");
    // An earlier passing receipt lies at the same path, because the stopped gate must replace it.
    fs::write(&receipt_path, "overall: pass\n").unwrap();
    // The case waits for the stop file, so the run is still testing when it is terminated.
    let stop = repo.temp.path().join("stop");
    let wait = format!(
        "for _ in 0..600 {{ if std::path::Path::new({:?}).exists() {{ break; }} std::thread::sleep(std::time::Duration::from_millis(100)); }}",
        stop.to_str().unwrap()
    );
    repo.launch_repo_change("core", &[("slow", wait.as_str())]);
    repo.launch_repo_clear();
    let mut child = common::gal_command!("finalize-check")
        .current_dir(repo.launch_repo_root())
        .env("LAUNCH_LOG", repo.launch_repo_log())
        .env_remove(ROUND_CLI_REQUEST)
        .args([
            repo.prompt.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while repo.launch_repo_launches().is_empty() {
        assert!(started.elapsed().as_secs() < 200, "no unit launched");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    fs::write(&stop, "").unwrap();

    let stopped = fs::read_to_string(&receipt_path).unwrap();
    assert!(
        stopped.contains("overall: fail") && !stopped.contains("overall: pass"),
        "the earlier pass must not stand for the stopped gate: {stopped}"
    );
    assert!(
        stopped.contains("| gate-run | not-run |")
            && stopped.contains("BLOCKER finalize-gate-interrupted: the gate started at "),
        "{stopped}"
    );
    let record_path = finalize_gate_receipt_started_record(&repo, slug);
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    assert_eq!(record["round"], 2, "{record}");
    assert!(
        record["head"].as_str().is_some_and(|head| !head.is_empty()),
        "{record}"
    );
    assert!(
        record["units"].as_u64().is_some_and(|units| units > 0),
        "{record}"
    );
    assert_eq!(
        fs::read(repo.round_cli_ledger_path(slug)).unwrap(),
        before,
        "a stopped run counts no round"
    );

    // The next gate waits, because the terminated run can leave a test process that ends by itself.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let next = repo.launch_repo_finalize();
    assert!(
        next.contains("| finalize-round-interrupted | advisory |")
            && next.contains("an earlier run of finalize round 2 at HEAD "),
        "{next}"
    );
    assert!(!next.contains("| gate-run |"), "{next}");
    assert!(failed_test_rows(&next).is_empty(), "{next}");
    assert_eq!(repo.round_cli_count(slug), 2, "{next}");
    assert!(!record_path.exists(), "{next}");
}
