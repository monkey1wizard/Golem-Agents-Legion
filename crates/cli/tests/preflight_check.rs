//! `cargo test -p gal-cli --test preflight_check`

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::{tempdir, TempDir};

mod common;

fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("git must be available");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn create_temp_repo() -> TempDir {
    let temp = tempdir().expect("fixture tempdir");
    git(temp.path(), &["init", "-q", "-b", "main"]);
    git(temp.path(), &["config", "core.autocrlf", "false"]);
    git(
        temp.path(),
        &["config", "user.email", "fixture@example.com"],
    );
    git(temp.path(), &["config", "user.name", "CLI Fixture"]);
    git(temp.path(), &["config", "commit.gpgsign", "false"]);
    temp
}

struct PinHistoryFixture {
    repo: TempDir,
    prompt: PathBuf,
    current: PathBuf,
    retained: PathBuf,
}

impl PinHistoryFixture {
    fn new() -> Self {
        let repo = create_temp_repo();
        let (prompt, _) = write_plan_and_state(repo.path(), "pin-recovery", "recovery fixture\n");
        let current = repo
            .path()
            .join(".dev/pipeline/pin-recovery/preflight.receipt.md");
        std::fs::create_dir_all(current.parent().unwrap()).unwrap();
        std::fs::write(
            &current,
            "host: claude\ndispatch_mode: host-subagent\nrun_id: 1794990648-31668\n",
        )
        .unwrap();
        let retained = repo.path().join("retained.md");
        std::fs::write(
            &retained,
            "host: codex\ndispatch_mode: host-subagent\nrun_id: 1794990648-31668\n",
        )
        .unwrap();
        Self {
            repo,
            prompt,
            current,
            retained,
        }
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        common::gal_command!("pipeline-preflight")
            .current_dir(self.repo.path())
            .arg(&self.prompt)
            .args(args)
            .output()
            .unwrap()
    }

    fn record(&self, until: u64) -> std::process::Output {
        self.run(&[
            "--record-prior-pin",
            self.retained.to_str().unwrap(),
            "--effective-until",
            &until.to_string(),
        ])
    }

    fn records(&self) -> Vec<Vec<u8>> {
        fn visit(path: &Path, records: &mut Vec<Vec<u8>>) {
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        visit(&path, records);
                    } else if path.file_name().is_some_and(|name| {
                        let name = name.to_string_lossy();
                        name.starts_with("pinhist-") && name.ends_with(".record.json")
                    }) {
                        records.push(std::fs::read(path).unwrap());
                    }
                }
            }
        }
        let mut records = Vec::new();
        visit(&self.repo.path().join(".git/gal/evidence/v1"), &mut records);
        records.sort();
        records
    }
}

#[test]
fn pin_history_records_retained_receipt_without_changing_current_receipt() {
    let f = PinHistoryFixture::new();
    let current = std::fs::read(&f.current).unwrap();
    let retained = std::fs::read(&f.retained).unwrap();
    let output = f.record(100);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = f.records();
    assert_eq!(records.len(), 1);
    let record: serde_json::Value = serde_json::from_slice(&records[0]).unwrap();
    let content = &record["content"];
    assert_eq!(content["host"], "codex");
    assert_eq!(content["dispatch_mode"], "host-subagent");
    assert_eq!(content["run_id"], "1794990648-31668");
    assert_eq!(content["effective_from_unix"], 0);
    assert_eq!(content["effective_until_unix"], 100);
    assert_eq!(
        content["source_receipt_sha256"],
        pipeline::usage::digest_bytes(&retained)
    );
    assert_eq!(std::fs::read(&f.current).unwrap(), current);
}

#[test]
fn pin_history_refuses_different_run() {
    let f = PinHistoryFixture::new();
    std::fs::write(
        &f.retained,
        "host: codex\ndispatch_mode: host-subagent\nrun_id: different\n",
    )
    .unwrap();
    assert!(!f.record(100).status.success());
    assert!(f.records().is_empty());
}

#[test]
fn pin_history_refuses_missing_effective_until() {
    let f = PinHistoryFixture::new();
    assert!(!f
        .run(&["--record-prior-pin", f.retained.to_str().unwrap()])
        .status
        .success());
    assert!(f.records().is_empty());
}

#[test]
fn pin_history_refuses_future_boundary() {
    let f = PinHistoryFixture::new();
    assert!(!f.record(u64::MAX).status.success());
    assert!(f.records().is_empty());
}

#[test]
fn pin_history_refuses_non_following_boundary() {
    let f = PinHistoryFixture::new();
    assert!(f.record(100).status.success());
    let before = f.records();
    assert_eq!(before.len(), 1);
    assert!(!f.record(100).status.success());
    assert_eq!(f.records(), before);
}

#[test]
fn pin_history_accepts_following_boundary() {
    let f = PinHistoryFixture::new();
    assert!(f.record(100).status.success());
    let result = f.record(200);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let records = f.records();
    assert_eq!(records.len(), 2);
    let entries: Vec<serde_json::Value> = records
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).unwrap())
        .collect();
    assert!(entries
        .iter()
        .any(|entry| entry["content"]["effective_from_unix"] == 100
            && entry["content"]["effective_until_unix"] == 200));
}

#[test]
fn pin_history_refuses_unreadable_retained_receipt() {
    let f = PinHistoryFixture::new();
    std::fs::remove_file(&f.retained).unwrap();
    assert!(!f.record(100).status.success());
    assert!(f.records().is_empty());
}

fn write_plan_and_state(repo: &Path, name: &str, prompt_text: &str) -> (PathBuf, PathBuf) {
    let plans_dir = repo.join(".dev").join("plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    let prompt_path = plans_dir.join(format!("{name}.prompt.md"));
    std::fs::write(&prompt_path, prompt_text).unwrap();
    std::fs::write(
        repo.join(".dev").join("state.md"),
        format!(
            "## Session Continuity\n\n| {name} | .dev/plans/{name}.prompt.md | in progress |\n"
        ),
    )
    .unwrap();
    (
        prompt_path,
        repo.join(format!("{name}.preflight.receipt.md")),
    )
}

fn run_preflight(repo: &Path, prompt_path: &Path, receipt_path: &Path) -> (i32, String) {
    let output = common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .arg(prompt_path)
        .args(["--receipt"])
        .arg(receipt_path)
        .output()
        .expect("failed to execute gal binary");
    (
        output.status.code().expect("process terminated by signal"),
        std::fs::read_to_string(receipt_path).unwrap_or_default(),
    )
}

#[test]
fn canonical_freeze_accepts_contamination_and_rejects_invalid_files() {
    let task = tid(1);
    let plan = format!("# Contract\n\n## Requirements\n\n- [ ] R1 behavior\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\n\n## Tasks\n\n- [ ] {task} behavior\n  - **Verification Impact**: `{{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}`\n  - **Files**: `product.json`: see `helper`\n  - **Change**: Verify behavior.\n  - **Acceptance**: Assertion holds.\n\n## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| probe | unit | Behavior | {task} | [{{\"criterion_id\":\"behavior\",\"requirements\":[\"R1\"],\"gate_id\":\"verification\",\"pass_condition\":\"works\",\"source_kind\":\"test\",\"target\":null,\"security\":null}}] |\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | unit | `cargo test` | pass | TESTER | output |\n\n## Test Results\n\n## Review Results\n\n### Architecture Review\nCLEAR\n### Business Review\nNot requested.\n### Design Review\nNot requested.\n### Engineering Review\nCLEAR\n\n<!-- ENG_REVIEW: CLEAR -->\n");
    let plan = plan
        .replace("| probe | unit", &format!("| TP-{:02} | unit", 1))
        .replace("Verify behavior.", "Verify `unrelated.bin`.");
    for (text, expected) in [
        (plan.clone(), true),
        (
            plan.replace("  - **Files**: `product.json`: see `helper`\n", ""),
            false,
        ),
        (plan.replace("`product.json`", "product.json"), false),
        // A path named only in Change passes freeze and stays out of the manifest.
        (
            plan.replace("Verify `unrelated.bin`.", "Verify `unrelated.json`."),
            true,
        ),
    ] {
        let repo = create_temp_repo();
        std::fs::write(repo.path().join(".gitignore"), ".dev/\n").unwrap();
        std::fs::write(repo.path().join("product.json"), "behavior\n").unwrap();
        let (prompt, receipt) = write_plan_and_state(repo.path(), "contract", &text);
        std::fs::write(repo.path().join(".dev/plans/contract.md"), &text).unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "fixture"]);
        let (code, result) = run_preflight(repo.path(), &prompt, &receipt);
        assert_eq!(code == 0, expected, "{result}");
        assert_eq!(
            result.contains("criterion_manifest_sha256:"),
            expected,
            "{result}"
        );
        if text.contains("Verify `unrelated.json`.") {
            let field = |name: &str| {
                result
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .unwrap_or_else(|| panic!("no {name} line: {result}"))
            };
            let record = pipeline::report::EvidenceStore::open(&repo.path().join(".git"))
                .unwrap()
                .read(
                    field("run_id: "),
                    &format!(
                        "criterion-manifest-{}",
                        field("criterion_manifest_sha256: ")
                    ),
                )
                .unwrap();
            assert_eq!(
                record.content["files"],
                serde_json::json!({ task.clone(): ["product.json"] })
            );
        }
    }
}

fn run_preflight_after_recovery(repo: &Path, prompt_path: &Path, receipt_path: &Path) -> String {
    let output = common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .env("GAL_ENTRY_RECOVERY", "merged")
        .arg(prompt_path)
        .args(["--receipt"])
        .arg(receipt_path)
        .output()
        .expect("failed to execute gal binary");
    assert!(
        output.status.success(),
        "preflight after recovery failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read_to_string(receipt_path).unwrap_or_default()
}

fn run_prompt_check(repo: &Path, prompt_path: &Path) -> std::process::Output {
    common::gal_command!("prompt-check")
        .current_dir(repo)
        .arg(prompt_path)
        .output()
        .expect("failed to execute gal binary")
}

fn task_grammar_prompt(task_line: &str) -> String {
    format!(
        "# Plan Prompt: Task Grammar Fixture\n\n## Goal\n\nCheck task identity.\n\n## Requirements\n\n- [ ] R1 — Use the shared task identity grammar.\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {id}\n\n## Tasks\n\n{task_line}\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {id} | unit | cargo test | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | desc |\n| --- | --- |\n| {id} | task grammar |\n",
        id = tid(1),
    )
}

fn verification_prompt(map_rows: &str) -> String {
    let task = tid(1);
    format!(
        "## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\n\n\
         ## Tasks\n\n- [ ] {task} — verify map enforcement\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":true,\"cross_boundary\":false}}\n\n\
         ## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n{map_rows}\n\n\
         ## Test Plan\n\n| ID | desc |\n| --- | --- |\n| map-test | map enforcement |\n"
    )
}

fn run_preflight_argument(
    repo: &Path,
    prompt_argument: &str,
    receipt_path: &Path,
) -> std::process::Output {
    common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .args([prompt_argument, "--receipt"])
        .arg(receipt_path)
        .output()
        .expect("failed to execute gal binary")
}

fn assert_route_line(stdout: &str) {
    let mut lines = stdout.lines();
    let first = lines.next().unwrap_or_default();
    let segments: Vec<_> = first.split("; ").collect();
    assert!(
        first == "(no executorRouting configured)"
            || (segments.len() == 3
                && ["coder: ", "tester: ", "auditor: "]
                    .iter()
                    .zip(segments)
                    .all(|(prefix, segment)| {
                        segment.starts_with(prefix) && segment.len() > prefix.len()
                    })),
        "preflight stdout line 1 is the route line: {first:?}"
    );
    assert!(lines
        .next()
        .unwrap_or_default()
        .starts_with("gal pipeline-preflight: "));
}

fn assert_route_line_shape(stdout: &str) {
    let first = stdout.lines().next().unwrap_or_default();
    let segments: Vec<_> = first.split("; ").collect();
    assert!(
        first == "(no executorRouting configured)"
            || (segments.len() == 3
                && ["coder: ", "tester: ", "auditor: "]
                    .iter()
                    .zip(segments)
                    .all(|(prefix, segment)| {
                        segment.starts_with(prefix) && segment.len() > prefix.len()
                    })),
        "preflight stdout line 1 is the route line: {first:?}"
    );
}

fn commit_all(repo: &Path, message: &str) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", message]);
}

fn terminal_reverify_receipt_path(repo: &Path, slug: &str) -> PathBuf {
    repo.join(".dev")
        .join("pipeline")
        .join(slug)
        .join("terminal-reverify.receipt.md")
}

fn run_terminal_reverify(repo: &Path, prompt_path: &Path) -> (i32, String) {
    let output = common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .args(["--terminal-reverify"])
        .arg(prompt_path)
        .output()
        .expect("failed to execute gal binary");
    let mut combined = String::from_utf8_lossy(&output.stdout).to_string();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    (
        output.status.code().expect("process terminated by signal"),
        combined,
    )
}

fn run_terminal_reverify_argument(repo: &Path, prompt_argument: &str) -> std::process::Output {
    common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .args(["--terminal-reverify", prompt_argument])
        .output()
        .expect("failed to execute gal binary")
}

fn run_terminal_reverify_output(repo: &Path, prompt_path: &Path) -> std::process::Output {
    common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .args(["--terminal-reverify"])
        .arg(prompt_path)
        .output()
        .expect("failed to execute gal binary")
}

fn terminal_prompt(t1: &str, task_line: &str, handoff: &str) -> String {
    format!(
        "# Plan Prompt: Terminal Reverify Fixture\n\n## Status\n\nWorkflow: DONE\nCurrent Task: —\nTest Retry Count: 0\nReview Retry Count: 0\n\n### Handoff Notes\n{handoff}\n\n## Tasks\n\n{task_line}\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {t1} | unit | cargo test | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | desc |\n| --- | --- |\n| {t1} | test feature |\n"
    )
}

fn write_terminal_fixture(repo: &Path, name: &str, prompt_text: &str) -> PathBuf {
    let plans_dir = repo.join(".dev").join("plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    let prompt_path = plans_dir.join(format!("{name}.prompt.md"));
    std::fs::write(&prompt_path, prompt_text).unwrap();
    std::fs::write(
        repo.join(".dev").join("state.md"),
        format!(
            "## Session Continuity\n\n| {name} | .dev/plans/{name}.prompt.md | in progress |\n"
        ),
    )
    .unwrap();
    prompt_path
}

#[test]
fn terminal_reverify_rejects_non_done_workflow() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let prompt = terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n")
        .replace("Workflow: DONE", "Workflow: IMPLEMENT");
    let path = write_terminal_fixture(temp.path(), "terminal-non-done", &prompt);
    commit_all(temp.path(), "fixture: non-DONE workflow");
    let (code, output) = run_terminal_reverify(temp.path(), &path);
    assert_ne!(code, 0, "output: {output}");
    assert!(output.contains("terminal-reverify"));
    assert!(output.to_lowercase().contains("done"));
    assert!(std::fs::read_to_string(terminal_reverify_receipt_path(
        temp.path(),
        "terminal-non-done"
    ))
    .unwrap()
    .contains("overall: fail"));
}

#[test]
fn terminal_reverify_rejects_unchecked_task() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let path = write_terminal_fixture(
        temp.path(),
        "terminal-unchecked",
        &terminal_prompt(&t1, &format!("- [ ] {t1} — pending."), "\n(none)\n"),
    );
    commit_all(temp.path(), "fixture: unchecked task under DONE");
    let (code, output) = run_terminal_reverify(temp.path(), &path);
    assert_ne!(code, 0, "output: {output}");
    assert!(output.contains("terminal-reverify"));
    assert!(std::fs::read_to_string(terminal_reverify_receipt_path(
        temp.path(),
        "terminal-unchecked"
    ))
    .unwrap()
    .contains("overall: fail"));
}

#[test]
fn terminal_reverify_rejects_open_retry_handoff() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let handoff = format!("\n#### Retry Handoff — {t1} / TEST\n\n- Status: OPEN\n");
    let path = write_terminal_fixture(
        temp.path(),
        "terminal-open-handoff",
        &terminal_prompt(&t1, &format!("- [x] {t1} — complete."), &handoff),
    );
    commit_all(temp.path(), "fixture: open retry handoff");
    let (code, output) = run_terminal_reverify(temp.path(), &path);
    assert_ne!(code, 0, "output: {output}");
    assert!(output.contains("terminal-reverify"));
    assert!(std::fs::read_to_string(terminal_reverify_receipt_path(
        temp.path(),
        "terminal-open-handoff"
    ))
    .unwrap()
    .contains("overall: fail"));
}

#[test]
fn terminal_reverify_rejects_dirty_tree() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let path = write_terminal_fixture(
        temp.path(),
        "terminal-dirty",
        &terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n"),
    );
    commit_all(temp.path(), "fixture: clean baseline");
    std::fs::write(temp.path().join("uncommitted.txt"), "stray change\n").unwrap();
    let (code, output) = run_terminal_reverify(temp.path(), &path);
    assert_ne!(code, 0, "output: {output}");
    assert!(output.contains("terminal-reverify"));
    assert!(std::fs::read_to_string(terminal_reverify_receipt_path(
        temp.path(),
        "terminal-dirty"
    ))
    .unwrap()
    .contains("overall: fail"));
}

#[test]
fn terminal_reverify_accepts_clean_all_checked_terminal_prompt() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let path = write_terminal_fixture(
        temp.path(),
        "terminal-clean",
        &terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n"),
    );
    commit_all(temp.path(), "fixture: clean terminal prompt");
    let (code, output) = run_terminal_reverify(temp.path(), &path);
    let receipt = std::fs::read_to_string(terminal_reverify_receipt_path(
        temp.path(),
        "terminal-clean",
    ))
    .unwrap();
    assert_eq!(code, 0, "output: {output}, receipt: {receipt}");
    assert!(receipt.contains("overall: pass"));
}

#[test]
fn terminal_reverify_reaches_no_dispatch_mutation_or_commit_surface() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let path = write_terminal_fixture(
        temp.path(),
        "terminal-isolation",
        &terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n"),
    );
    commit_all(temp.path(), "fixture: isolation baseline");
    let head = git(temp.path(), &["rev-parse", "HEAD"]);
    let bytes = std::fs::read(&path).unwrap();
    let _ = run_terminal_reverify(temp.path(), &path);
    assert_eq!(head, git(temp.path(), &["rev-parse", "HEAD"]));
    assert_eq!(bytes, std::fs::read(&path).unwrap());
    let scope = temp.path().join(".dev/pipeline/terminal-isolation");
    if scope.is_dir() {
        assert_eq!(std::fs::read_dir(scope).unwrap().count(), 1);
    }
}

#[test]
fn ordinary_preflight_still_rejects_done_workflow() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let (path, receipt_path) = write_plan_and_state(
        temp.path(),
        "ordinary-done",
        &terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n"),
    );
    commit_all(temp.path(), "fixture: ordinary DONE prompt");
    let (code, receipt) = run_preflight(temp.path(), &path, &receipt_path);
    assert_ne!(code, 0);
    assert!(receipt.contains("overall: fail"));
}

#[test]
fn preflight_requires_complete_verification_map_without_pinning_or_running_commands() {
    let task = tid(1);
    let proof_command = "cmd /c echo executed > proof-command-ran.txt";
    let valid_rows = format!(
        "| {task} | unit | {proof_command} | pass | TESTER | test output |\n\
         | {task} | cli | {proof_command} | pass | TESTER | cli output |"
    );
    let undercovered_rows =
        format!("| {task} | unit | {proof_command} | pass | TESTER | test output |");

    for (name, rows, accepted) in [
        ("valid-map", valid_rows.as_str(), true),
        ("missing-map", "", false),
        ("missing-layer", undercovered_rows.as_str(), false),
    ] {
        let temp = create_temp_repo();
        let prompt_text = verification_prompt(rows);
        let (prompt, receipt_path) = write_plan_and_state(temp.path(), name, &prompt_text);
        let (code, receipt) = run_preflight(temp.path(), &prompt, &receipt_path);
        assert_eq!(code == 0, accepted, "{name} receipt:\n{receipt}");
        assert_eq!(
            receipt.contains(&format!("| verification-map-{task} | pass |")),
            accepted,
            "{name} receipt:\n{receipt}"
        );
        if !accepted {
            assert!(receipt.contains("overall: fail"), "{receipt}");
            assert!(
                !receipt.lines().any(|line| line.starts_with("run_id: ")),
                "{receipt}"
            );
            assert!(
                !receipt.lines().any(|line| line.starts_with("host: ")),
                "{receipt}"
            );
            assert!(
                !receipt
                    .lines()
                    .any(|line| line.starts_with("dispatch_mode: ")),
                "{receipt}"
            );
        }
        assert!(
            !temp.path().join("proof-command-ran.txt").exists(),
            "preflight executed the opaque Proof Command for {name}"
        );
    }
}

#[test]
fn preflight_accepts_bare_and_prefixed_prompt_references() {
    for (label, reference) in [
        ("bare-reference", ".dev/plans/reference.prompt.md"),
        ("file-reference", "#file:.dev/plans/reference.prompt.md"),
        ("at-reference", "@.dev/plans/reference.prompt.md"),
    ] {
        let temp = create_temp_repo();
        let t1 = tid(1);
        let prompt = format!(
            "# Plan Prompt: Reference Fixture\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {t1}\n\n## Tasks\n\n- [ ] {t1} — reference fixture.\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {t1} | unit | cargo test | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | desc |\n| --- | --- |\n| {t1} | reference |\n"
        );
        write_plan_and_state(temp.path(), "reference", &prompt);
        let receipt_path = temp.path().join(format!("{label}.receipt.md"));
        let output = run_preflight_argument(temp.path(), reference, &receipt_path);
        let receipt = std::fs::read_to_string(&receipt_path).unwrap_or_default();
        assert_eq!(
            output.status.code(),
            Some(0),
            "output: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            receipt.contains("prompt: reference.prompt.md"),
            "receipt: {receipt}"
        );
    }
}

#[test]
fn preflight_receipts_record_normalized_prompt_paths() {
    for (label, reference) in [
        ("bare-receipt", ".dev/plans/receipt-reference.prompt.md"),
        (
            "file-receipt",
            "#file:.dev/plans/receipt-reference.prompt.md",
        ),
        ("at-receipt", "@.dev/plans/receipt-reference.prompt.md"),
    ] {
        let temp = create_temp_repo();
        let t1 = tid(1);
        let prompt = terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n");
        write_terminal_fixture(temp.path(), "receipt-reference", &prompt);
        commit_all(temp.path(), "fixture: normalized prompt receipt");
        let output = run_terminal_reverify_argument(temp.path(), reference);
        let receipt_path = terminal_reverify_receipt_path(temp.path(), "receipt-reference");
        let receipt = std::fs::read_to_string(receipt_path).unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "output: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            receipt.contains("prompt_path: .dev/plans/receipt-reference.prompt.md"),
            "{label} receipt: {receipt}"
        );
    }
}

#[test]
fn preflight_rejects_empty_references_without_receipts() {
    for reference in ["#file:", "@"] {
        let temp = create_temp_repo();
        let receipt_path = temp.path().join("empty.receipt.md");
        let output = run_preflight_argument(temp.path(), reference, &receipt_path);
        assert_eq!(
            output.status.code(),
            Some(64),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!receipt_path.exists());
    }
}

#[test]
fn preflight_rejects_prefixed_source_plans_without_receipts() {
    for reference in [
        "#file:.dev/plans/source-plan.md",
        "@.dev/plans/source-plan.md",
    ] {
        let temp = create_temp_repo();
        let receipt_path = temp.path().join("source.receipt.md");
        let output = run_preflight_argument(temp.path(), reference, &receipt_path);
        assert_eq!(
            output.status.code(),
            Some(64),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("is a source plan"));
        assert!(!receipt_path.exists());
    }
}

#[test]
fn terminal_reverify_emits_deterministic_immutable_receipt_fields() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let path = write_terminal_fixture(
        temp.path(),
        "terminal-receipt-fields",
        &terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n"),
    );
    commit_all(temp.path(), "fixture: terminal prompt for receipt fields");
    let _ = run_terminal_reverify(temp.path(), &path);
    let receipt = std::fs::read_to_string(terminal_reverify_receipt_path(
        temp.path(),
        "terminal-receipt-fields",
    ))
    .unwrap();
    assert!(receipt.contains("prompt_path"));
    assert!(receipt.contains("prompt_sha256"));
    assert!(receipt.contains("head:"));
    assert!(receipt.contains("mode: terminal-reverify"));
    assert!(receipt.contains("overall:"));
}

#[test]
fn terminal_reverify_markerless_prompt_no_journal_passes() {
    let temp = create_temp_repo();
    let t1 = tid(1);
    let path = write_terminal_fixture(
        temp.path(),
        "markerless-no-journal",
        &terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n"),
    );
    commit_all(temp.path(), "fixture: clean markerless prompt");
    let (code, output) = run_terminal_reverify(temp.path(), &path);
    let receipt = std::fs::read_to_string(terminal_reverify_receipt_path(
        temp.path(),
        "markerless-no-journal",
    ))
    .unwrap();
    assert_eq!(code, 0, "output: {output}, receipt: {receipt}");
    assert!(receipt.contains("overall: pass"));
}

#[test]
fn preflight_prints_route_line_before_summary_in_both_modes() {
    let passing = create_temp_repo();
    let t1 = tid(1);
    let passing_prompt = format!(
        "# Plan Prompt: Route Line Passing Fixture\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {t1}\n\n## Tasks\n\n- [ ] {t1} — route line fixture.\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {t1} | unit | cargo test | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | desc |\n| --- | --- |\n| {t1} | route line |\n"
    );
    let (path, receipt) = write_plan_and_state(passing.path(), "route-line-pass", &passing_prompt);
    let output = run_preflight_output(passing.path(), &path, &receipt);
    assert_eq!(output.status.code(), Some(0));
    assert_route_line(&String::from_utf8_lossy(&output.stdout));

    let failing = create_temp_repo();
    let failing_prompt = passing_prompt.replace("Workflow: IMPLEMENT", "Workflow: DONE");
    let (path, receipt) = write_plan_and_state(failing.path(), "route-line-fail", &failing_prompt);
    let output = run_preflight_output(failing.path(), &path, &receipt);
    assert_ne!(output.status.code(), Some(0));
    assert_route_line(&String::from_utf8_lossy(&output.stdout));

    let terminal = create_temp_repo();
    let prompt = terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n");
    let path = write_terminal_fixture(terminal.path(), "route-line-terminal", &prompt);
    commit_all(terminal.path(), "fixture: route line terminal");
    let output = run_terminal_reverify_output(terminal.path(), &path);
    assert_route_line_shape(&String::from_utf8_lossy(&output.stdout));
}

#[test]
fn preflight_rejects_retired_marker_but_accepts_in_sentence_mention() {
    let rejected = create_temp_repo();
    let t1 = tid(1);
    let rejected_prompt = format!(
        "# Plan Prompt: Retired Marker Fixture\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {t1}\n\nPipeline Contract: test-first-v1\n\n## Tasks\n\n- [ ] {t1} — reject marker.\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {t1} | unit | cargo test | pass | TESTER | test output |\n\n## Test Plan\n\n| ID | desc |\n| --- | --- |\n| {t1} | retired marker |\n"
    );
    let (rejected_path, rejected_receipt) =
        write_plan_and_state(rejected.path(), "retired-marker", &rejected_prompt);
    let (rejected_code, rejected_output) =
        run_preflight(&rejected.path(), &rejected_path, &rejected_receipt);
    assert_ne!(rejected_code, 0, "output: {rejected_output}");
    let rejected_receipt_text = std::fs::read_to_string(&rejected_receipt).unwrap();
    assert!(rejected_receipt_text.contains(
        "| retired-marker | fail | — | prompt carries a retired contract marker, regenerate with /plan-to-prompt |"
    ));

    let accepted = create_temp_repo();
    let accepted_prompt = rejected_prompt.replace(
        "Pipeline Contract: test-first-v1",
        "The prompt mentions Pipeline Contract: test-first-v1 in this sentence.",
    );
    let (accepted_path, accepted_receipt) =
        write_plan_and_state(accepted.path(), "marker-mention", &accepted_prompt);
    let (accepted_code, accepted_output) =
        run_preflight(&accepted.path(), &accepted_path, &accepted_receipt);
    assert_eq!(accepted_code, 0, "output: {accepted_output}");
    let accepted_receipt_text = std::fs::read_to_string(&accepted_receipt).unwrap();
    assert!(accepted_receipt_text.contains(
        "| retired-marker | pass | — | prompt does not carry a retired contract marker |"
    ));
}

fn run_preflight_output(
    repo: &Path,
    prompt_path: &Path,
    receipt_path: &Path,
) -> std::process::Output {
    common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .arg(prompt_path)
        .args(["--receipt"])
        .arg(receipt_path)
        .output()
        .expect("failed to execute gal binary")
}

#[test]
fn colon_task_identity_is_shared_by_prompt_check_and_preflight() {
    let temp = create_temp_repo();
    let prompt = task_grammar_prompt(&format!("- [ ] {}: valid colon task.", tid(1)));
    let (path, receipt_path) = write_plan_and_state(temp.path(), "colon-task", &prompt);

    let prompt_output = run_prompt_check(temp.path(), &path);
    let prompt_receipt = std::fs::read_to_string(
        temp.path()
            .join(".dev/pipeline/colon-task/prompt-check.receipt.md"),
    )
    .unwrap_or_default();
    assert!(
        prompt_receipt.contains("| unchecked-task-anchor | pass |"),
        "prompt-check output: {}\nreceipt: {}",
        String::from_utf8_lossy(&prompt_output.stdout),
        prompt_receipt,
    );

    let (preflight_code, receipt) = run_preflight(temp.path(), &path, &receipt_path);
    assert_eq!(preflight_code, 0, "preflight receipt: {receipt}");
    assert!(
        receipt.contains("| tasks-well-formed | pass |"),
        "{receipt}"
    );
}

#[test]
fn fenced_and_malformed_task_examples_do_not_count_for_prompt_or_preflight() {
    for (slug, task_line) in [
        (
            "fenced-task",
            format!("```markdown\n- [ ] {} — fenced example.\n```", tid(1)),
        ),
        ("malformed-task", format!("- [ ] T-{} — one digit.", 1)),
    ] {
        let temp = create_temp_repo();
        let prompt = task_grammar_prompt(&task_line);
        let (path, receipt_path) = write_plan_and_state(temp.path(), slug, &prompt);

        let prompt_output = run_prompt_check(temp.path(), &path);
        let prompt_receipt = std::fs::read_to_string(
            temp.path()
                .join(format!(".dev/pipeline/{slug}/prompt-check.receipt.md")),
        )
        .unwrap_or_default();
        assert!(
            prompt_receipt.contains("| unchecked-task-anchor | fail |"),
            "{slug} prompt-check output: {}\nreceipt: {}",
            String::from_utf8_lossy(&prompt_output.stdout),
            prompt_receipt,
        );

        let (preflight_code, receipt) = run_preflight(temp.path(), &path, &receipt_path);
        assert_ne!(preflight_code, 0, "{slug} unexpectedly passed preflight");
        assert!(
            receipt.contains("| tasks-well-formed | fail |"),
            "{slug} receipt: {receipt}"
        );
    }
}

#[test]
fn post_recovery_worktree_checks_are_recorded_in_preflight_receipt() {
    let temp = create_temp_repo();
    let prompt = task_grammar_prompt(&format!("- [ ] {}: tracked prompt", tid(1)));
    let (path, receipt_path) = write_plan_and_state(temp.path(), "recovery-record", &prompt);
    git(temp.path(), &["add", "--all"]);
    git(temp.path(), &["commit", "-qm", "fixture prompt"]);

    let receipt = run_preflight_after_recovery(temp.path(), &path, &receipt_path);
    assert!(
        receipt.contains("| entry-recovery-worktree-clean | pass |"),
        "{receipt}"
    );
    assert!(
        receipt.contains("| entry-recovery-prompt-tracked | pass |"),
        "{receipt}"
    );
}

fn create_linked_worktree(primary: &Path, checkout: &Path) {
    git(
        primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "fixture-linked",
            checkout.to_str().unwrap(),
            "HEAD",
        ],
    );
}

#[test]
fn fresh_preflight_merges_prompt_from_primary_before_checking_it() {
    let primary = create_temp_repo();
    std::fs::write(primary.path().join("base.txt"), "base\n").unwrap();
    commit_all(primary.path(), "fixture base");

    let linked_root = tempdir().expect("linked worktree parent");
    let linked = linked_root.path().join("checkout");
    create_linked_worktree(primary.path(), &linked);

    let prompt = task_grammar_prompt(&format!("- [ ] {}: supplied by primary", tid(1)));
    let (primary_prompt, _) = write_plan_and_state(primary.path(), "primary-prompt", &prompt);
    commit_all(primary.path(), "fixture primary prompt");
    let before = git(&linked, &["rev-parse", "HEAD"]);
    let linked_prompt = linked.join(".dev/plans/primary-prompt.prompt.md");
    let receipt = primary.path().join("fresh-entry.receipt.md");

    let output = run_preflight_output(&linked, &linked_prompt, &receipt);

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(git(&linked, &["rev-parse", "HEAD"]), before);
    assert!(linked_prompt.is_file(), "primary prompt was not merged");
    let receipt_text = std::fs::read_to_string(receipt).unwrap_or_default();
    assert!(
        receipt_text.contains("| entry-recovery-prompt-tracked | pass |"),
        "{receipt_text}"
    );
    assert!(
        receipt_text.contains("| entry-recovery-worktree-clean | pass |"),
        "{receipt_text}"
    );
    assert!(primary_prompt.is_file());
}

#[test]
fn fresh_preflight_refuses_untracked_custody_without_merging() {
    let primary = create_temp_repo();
    std::fs::write(primary.path().join("base.txt"), "base\n").unwrap();
    commit_all(primary.path(), "fixture base");

    let linked_root = tempdir().expect("linked worktree parent");
    let linked = linked_root.path().join("checkout");
    create_linked_worktree(primary.path(), &linked);
    let prompt = task_grammar_prompt(&format!("- [ ] {}: primary prompt", tid(1)));
    write_plan_and_state(primary.path(), "custody-prompt", &prompt);
    commit_all(primary.path(), "fixture primary prompt");

    let custody = linked.join("untracked-custody.txt");
    std::fs::write(&custody, "owned by caller\n").unwrap();
    let before = git(&linked, &["rev-parse", "HEAD"]);
    let receipt = primary.path().join("custody-entry.receipt.md");
    let prompt_path = linked.join(".dev/plans/custody-prompt.prompt.md");

    let (code, output) = run_preflight(&linked, &prompt_path, &receipt);

    assert_ne!(code, 0, "dirty custody unexpectedly passed: {output}");
    assert_eq!(git(&linked, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        std::fs::read_to_string(custody).unwrap(),
        "owned by caller\n"
    );
    assert!(
        !prompt_path.exists(),
        "refused preflight changed the worktree"
    );
}

#[test]
fn fresh_preflight_preserves_branch_only_prompt_while_merging_primary_tip() {
    let primary = create_temp_repo();
    std::fs::write(primary.path().join("base.txt"), "base\n").unwrap();
    commit_all(primary.path(), "fixture base");

    let linked_root = tempdir().expect("linked worktree parent");
    let linked = linked_root.path().join("checkout");
    create_linked_worktree(primary.path(), &linked);
    let prompt = task_grammar_prompt(&format!("- [ ] {}: branch-only prompt", tid(1)));
    let linked_prompt = linked.join(".dev/plans/branch-only.prompt.md");
    std::fs::create_dir_all(linked_prompt.parent().unwrap()).unwrap();
    std::fs::write(&linked_prompt, prompt).unwrap();
    std::fs::write(
        linked.join(".dev/state.md"),
        format!(
            "## Session Continuity\n\n| branch-only | .dev/plans/branch-only.prompt.md | in progress |\n"
        ),
    )
    .unwrap();
    commit_all(&linked, "fixture branch-only prompt");

    std::fs::write(primary.path().join("primary.txt"), "primary\n").unwrap();
    commit_all(primary.path(), "fixture primary advance");
    let before = git(&linked, &["rev-parse", "HEAD"]);
    let receipt = primary.path().join("branch-only-entry.receipt.md");

    let output = run_preflight_output(&linked, &linked_prompt, &receipt);

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(git(&linked, &["rev-parse", "HEAD"]), before);
    assert!(linked_prompt.is_file(), "branch-only prompt was lost");
    assert_eq!(
        std::fs::read_to_string(linked.join("primary.txt")).unwrap(),
        "primary\n"
    );
}

#[test]
fn fresh_preflight_merges_non_conflicting_ancestry_drift() {
    let primary = create_temp_repo();
    std::fs::write(primary.path().join("base.txt"), "base\n").unwrap();
    commit_all(primary.path(), "fixture base");

    let linked_root = tempdir().expect("linked worktree parent");
    let linked = linked_root.path().join("checkout");
    create_linked_worktree(primary.path(), &linked);
    let prompt = task_grammar_prompt(&format!("- [ ] {}: ancestry drift", tid(1)));
    let (primary_prompt, _) = write_plan_and_state(primary.path(), "ancestry-drift", &prompt);
    commit_all(primary.path(), "fixture primary prompt");

    std::fs::write(linked.join("linked-change.txt"), "linked\n").unwrap();
    commit_all(&linked, "fixture linked advance");
    let before = git(&linked, &["rev-parse", "HEAD"]);
    let primary_tip = git(primary.path(), &["rev-parse", "HEAD"]);
    let receipt = linked_root.path().join("ancestry-drift.receipt.md");
    let linked_prompt = linked.join(".dev/plans/ancestry-drift.prompt.md");

    let output = run_preflight_output(&linked, &linked_prompt, &receipt);

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let merged = git(&linked, &["rev-parse", "HEAD"]);
    assert_ne!(merged, before);
    assert_eq!(git(&linked, &["rev-parse", "HEAD^2"]), primary_tip);
    assert!(linked_prompt.is_file(), "primary prompt was not merged");
    assert!(primary_prompt.is_file());
    assert!(linked.join("linked-change.txt").is_file());
    assert!(receipt.is_file(), "fresh-entry receipt was not written");
}

#[test]
fn terminal_reverify_does_not_merge_a_new_primary_tip() {
    let primary = create_temp_repo();
    std::fs::write(primary.path().join("base.txt"), "base\n").unwrap();
    commit_all(primary.path(), "fixture base");

    let linked_root = tempdir().expect("linked worktree parent");
    let linked = linked_root.path().join("checkout");
    create_linked_worktree(primary.path(), &linked);
    let t1 = tid(1);
    let terminal = terminal_prompt(&t1, &format!("- [x] {t1} — complete."), "\n(none)\n");
    let prompt_path = write_terminal_fixture(&linked, "terminal-bypass", &terminal);
    commit_all(&linked, "fixture terminal prompt");

    std::fs::write(primary.path().join("primary.txt"), "primary\n").unwrap();
    commit_all(primary.path(), "fixture primary advance");
    let before = git(&linked, &["rev-parse", "HEAD"]);

    let (code, output) = run_terminal_reverify(&linked, &prompt_path);

    assert_eq!(code, 0, "terminal reverify output: {output}");
    assert_eq!(git(&linked, &["rev-parse", "HEAD"]), before);
    assert!(!linked.join("primary.txt").exists());
}

#[test]
fn merge_conflict_aborts_and_restores_linked_worktree_state() {
    let primary = create_temp_repo();
    std::fs::write(primary.path().join("base.txt"), "base\n").unwrap();
    commit_all(primary.path(), "fixture base");

    let linked_root = tempdir().expect("linked worktree parent");
    let linked = linked_root.path().join("checkout");
    create_linked_worktree(primary.path(), &linked);
    std::fs::write(linked.join("shared.txt"), "linked value\n").unwrap();
    commit_all(&linked, "fixture linked conflict");

    let prompt = task_grammar_prompt(&format!("- [ ] {}: primary prompt", tid(1)));
    write_plan_and_state(primary.path(), "conflict-prompt", &prompt);
    std::fs::write(primary.path().join("shared.txt"), "primary value\n").unwrap();
    commit_all(primary.path(), "fixture primary conflict");
    let before_head = git(&linked, &["rev-parse", "HEAD"]);
    let before_status = git(&linked, &["status", "--porcelain"]);
    let receipt = primary.path().join("conflict-entry.receipt.md");
    let prompt_path = linked.join(".dev/plans/conflict-prompt.prompt.md");

    let (code, output) = run_preflight(&linked, &prompt_path, &receipt);

    assert_ne!(code, 0, "conflicting merge unexpectedly passed: {output}");
    assert_eq!(git(&linked, &["rev-parse", "HEAD"]), before_head);
    assert_eq!(git(&linked, &["status", "--porcelain"]), before_status);
    assert_eq!(
        std::fs::read_to_string(linked.join("shared.txt")).unwrap(),
        "linked value\n"
    );
    assert!(!prompt_path.exists());
}

fn host_mode_plan() -> String {
    let task = tid(1);
    let test_plan = format!("TP-{:02}", 1);
    format!(
        "# Contract\n\n## Requirements\n\n- [ ] R1 behavior\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\n\n## Tasks\n\n- [ ] {task} behavior\n  - **Verification Impact**: `{{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}`\n  - **Files**: `product.json`: see `helper`\n  - **Change**: Verify `unrelated.json`.\n  - **Acceptance**: Assertion holds.\n\n## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {test_plan} | unit | Behavior | {task} | [{{\"criterion_id\":\"behavior\",\"requirements\":[\"R1\"],\"gate_id\":\"verification\",\"pass_condition\":\"works\",\"source_kind\":\"test\",\"target\":null,\"security\":null}}] |\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | unit | `cargo test` | pass | TESTER | output |\n\n## Test Results\n\n## Review Results\n\n### Architecture Review\nCLEAR\n### Business Review\nNot requested.\n### Design Review\nNot requested.\n### Engineering Review\nCLEAR\n\n<!-- ENG_REVIEW: CLEAR -->\n"
    )
}

fn host_mode_repo(plan: &str) -> (TempDir, PathBuf) {
    let repo = create_temp_repo();
    std::fs::write(repo.path().join(".gitignore"), ".dev/\n").unwrap();
    std::fs::write(repo.path().join("product.json"), "behavior\n").unwrap();
    let (prompt, _) = write_plan_and_state(repo.path(), "host-mode", plan);
    std::fs::write(repo.path().join(".dev/plans/host-mode.md"), plan).unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-qm", "fixture"]);
    (repo, prompt)
}

fn run_host_preflight(repo: &Path, prompt: &Path, args: &[&str]) -> std::process::Output {
    common::gal_command!("pipeline-preflight")
        .current_dir(repo)
        .arg(prompt)
        .args(args)
        .output()
        .expect("failed to execute gal binary")
}

fn canonical_host_receipt(repo: &Path) -> PathBuf {
    repo.join(".dev/pipeline/host-mode/preflight.receipt.md")
}

#[test]
fn host_mode_defaults_follow_host() {
    let cases: [(&str, &[&str], &str); 3] = [
        ("claude", &[], "thin"),
        ("codex", &[], "strict"),
        ("claude", &["--host-mode", "strict"], "strict"),
    ];
    for (host, extra, expected) in cases {
        let (repo, prompt) = host_mode_repo(&host_mode_plan());
        let mut args = vec!["--host", host, "--dispatch", "host-subagent"];
        args.extend_from_slice(extra);
        let output = run_host_preflight(repo.path(), &prompt, &args);
        assert!(
            output.status.success(),
            "{host} {extra:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt = std::fs::read_to_string(canonical_host_receipt(repo.path())).unwrap();
        assert!(
            receipt
                .lines()
                .any(|line| line == format!("host_mode: {expected}")),
            "{host} {extra:?}: {receipt}"
        );
    }
}

#[test]
fn host_mode_usage_errors() {
    let (repo, prompt) = host_mode_repo(&host_mode_plan());
    let usage = Some(64);
    let output = run_host_preflight(
        repo.path(),
        &prompt,
        &["--host", "claude", "--host-mode", "thin"],
    );
    assert_eq!(output.status.code(), usage);
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("--host-mode requires --dispatch host-subagent"));

    let output = run_host_preflight(
        repo.path(),
        &prompt,
        &[
            "--host",
            "codex",
            "--dispatch",
            "host-subagent",
            "--host-mode",
            "thin",
        ],
    );
    assert_eq!(output.status.code(), usage);
    assert!(String::from_utf8_lossy(&output.stderr).contains("supported only for --host claude"));

    std::fs::create_dir_all(canonical_host_receipt(repo.path()).parent().unwrap()).unwrap();
    std::fs::write(
        canonical_host_receipt(repo.path()),
        "host: claude\ndispatch_mode: host-subagent\nrun_id: 1794990648-31668\nhost_mode: thin\n",
    )
    .unwrap();
    let output = run_host_preflight(
        repo.path(),
        &prompt,
        &[
            "--host",
            "claude",
            "--dispatch",
            "host-subagent",
            "--host-mode",
            "strict",
        ],
    );
    assert_eq!(output.status.code(), usage);
    assert!(String::from_utf8_lossy(&output.stderr).contains("host mode switch"));
}

#[test]
fn failed_preflight_strips_host_mode() {
    let (repo, prompt) = host_mode_repo("# Plan\n\nNo tasks yet.\n");
    let _ = run_host_preflight(
        repo.path(),
        &prompt,
        &["--host", "claude", "--dispatch", "host-subagent"],
    );
    let receipt = std::fs::read_to_string(canonical_host_receipt(repo.path())).unwrap();
    assert!(
        !receipt.lines().any(|line| line.starts_with("host_mode: ")),
        "{receipt}"
    );
}

const HOST_MODE_SWITCH: &str = "host mode switch needs a new run_id and a fresh preflight";

fn preflight_host_mode(
    repo: &Path,
    prompt: &Path,
    host: &str,
    extra: &[&str],
) -> std::process::Output {
    let mut args = vec!["--host", host, "--dispatch", "host-subagent"];
    args.extend_from_slice(extra);
    run_host_preflight(repo, prompt, &args)
}

fn assert_preflight_passes(output: &std::process::Output) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_switch_refused(output: &std::process::Output) {
    assert_eq!(output.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&output.stderr).contains(HOST_MODE_SWITCH));
}

fn receipt_line(repo: &Path, prefix: &str) -> Option<String> {
    std::fs::read_to_string(canonical_host_receipt(repo))
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix(prefix).map(str::to_owned))
}

fn started_host_mode_run(extra: &[&str]) -> (TempDir, PathBuf, String) {
    let (repo, prompt) = host_mode_repo(&host_mode_plan());
    assert_preflight_passes(&preflight_host_mode(repo.path(), &prompt, "claude", extra));
    let run = receipt_line(repo.path(), "run_id: ").expect("run_id");
    (repo, prompt, run)
}

/// Turns a real strict receipt into the shape written before `host_mode` existed.
fn drop_host_mode_line(repo: &Path) {
    let path = canonical_host_receipt(repo);
    let text = std::fs::read_to_string(&path).unwrap();
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with("host_mode: "))
        .collect();
    std::fs::write(path, kept.join("\n") + "\n").unwrap();
    assert_eq!(receipt_line(repo, "host_mode: "), None);
}

fn assert_resumed_as(repo: &Path, run: &str, mode: &str) {
    assert_eq!(receipt_line(repo, "run_id: ").as_deref(), Some(run));
    assert_eq!(receipt_line(repo, "host_mode: ").as_deref(), Some(mode));
}

#[test]
fn host_mode_flagless_resume_of_a_legacy_receipt_stays_strict() {
    let (repo, prompt, run) = started_host_mode_run(&["--host-mode", "strict"]);
    drop_host_mode_line(repo.path());
    assert_preflight_passes(&preflight_host_mode(repo.path(), &prompt, "claude", &[]));
    assert_resumed_as(repo.path(), &run, "strict");
}

#[test]
fn host_mode_flagless_resume_keeps_an_explicit_strict_pin() {
    let (repo, prompt, run) = started_host_mode_run(&["--host-mode", "strict"]);
    for _ in 0..2 {
        assert_preflight_passes(&preflight_host_mode(repo.path(), &prompt, "claude", &[]));
        assert_resumed_as(repo.path(), &run, "strict");
    }
}

#[test]
fn host_mode_explicit_flag_equal_to_the_receipt_is_accepted() {
    for mode in ["thin", "strict"] {
        let flag = ["--host-mode", mode];
        let (repo, prompt, run) = started_host_mode_run(&flag);
        assert_preflight_passes(&preflight_host_mode(repo.path(), &prompt, "claude", &flag));
        assert_resumed_as(repo.path(), &run, mode);
    }
}

#[test]
fn host_mode_explicit_differing_flag_is_refused() {
    for (started, requested) in [("thin", "strict"), ("strict", "thin")] {
        let (repo, prompt, _) = started_host_mode_run(&["--host-mode", started]);
        let before = std::fs::read(canonical_host_receipt(repo.path())).unwrap();
        assert_switch_refused(&preflight_host_mode(
            repo.path(),
            &prompt,
            "claude",
            &["--host-mode", requested],
        ));
        assert_eq!(
            std::fs::read(canonical_host_receipt(repo.path())).unwrap(),
            before
        );
    }
}

#[test]
fn host_mode_inherited_thin_does_not_follow_a_host_change() {
    let (repo, prompt, _) = started_host_mode_run(&[]);
    assert_switch_refused(&preflight_host_mode(repo.path(), &prompt, "codex", &[]));
    assert_eq!(
        receipt_line(repo.path(), "host: ").as_deref(),
        Some("claude")
    );
}

#[test]
fn host_mode_new_run_without_the_flag_takes_the_host_default() {
    let (repo, prompt) = host_mode_repo(&host_mode_plan());
    std::fs::create_dir_all(canonical_host_receipt(repo.path()).parent().unwrap()).unwrap();
    assert!(!canonical_host_receipt(repo.path()).exists());
    assert_preflight_passes(&preflight_host_mode(repo.path(), &prompt, "claude", &[]));
    assert_eq!(
        receipt_line(repo.path(), "host_mode: ").as_deref(),
        Some("thin")
    );
}

#[test]
fn host_mode_survives_a_failed_preflight_of_the_same_run() {
    for legacy in [false, true] {
        let (repo, prompt, run) = started_host_mode_run(&["--host-mode", "strict"]);
        if legacy {
            drop_host_mode_line(repo.path());
        }
        let valid = std::fs::read_to_string(&prompt).unwrap();
        std::fs::write(
            &prompt,
            valid.replace("## Verification Map", "## Removed Map"),
        )
        .unwrap();
        for _ in 0..2 {
            let failed = preflight_host_mode(repo.path(), &prompt, "claude", &[]);
            assert_eq!(failed.status.code(), Some(1));
            assert_eq!(receipt_line(repo.path(), "dispatch_mode: "), None);
            assert_resumed_as(repo.path(), &run, "strict");
        }
        assert_switch_refused(&preflight_host_mode(
            repo.path(),
            &prompt,
            "claude",
            &["--host-mode", "thin"],
        ));
        std::fs::write(&prompt, valid).unwrap();
        assert_preflight_passes(&preflight_host_mode(repo.path(), &prompt, "claude", &[]));
        assert_resumed_as(repo.path(), &run, "strict");
    }
}

#[test]
fn host_mode_terminal_reverify_keeps_the_receipt_mode() {
    for legacy in [false, true] {
        let (repo, prompt, _) = started_host_mode_run(&["--host-mode", "strict"]);
        if legacy {
            drop_host_mode_line(repo.path());
        }
        let before = std::fs::read(canonical_host_receipt(repo.path())).unwrap();
        let task = tid(1);
        let done = std::fs::read_to_string(&prompt)
            .unwrap()
            .replace("Workflow: IMPLEMENT", "Workflow: DONE")
            .replace(&format!("Current Task: {task}"), "Current Task: \u{2014}")
            .replace(&format!("- [ ] {task}"), &format!("- [x] {task}"));
        std::fs::write(&prompt, done).unwrap();
        let reverify = |extra: &[&str]| {
            let mut args = vec!["--terminal-reverify"];
            args.extend_from_slice(extra);
            preflight_host_mode(repo.path(), &prompt, "claude", &args)
        };
        assert_preflight_passes(&reverify(&[]));
        assert_preflight_passes(&reverify(&["--host-mode", "strict"]));
        assert_switch_refused(&reverify(&["--host-mode", "thin"]));
        assert_eq!(
            std::fs::read(canonical_host_receipt(repo.path())).unwrap(),
            before
        );
    }
}

/// PATH with every directory that holds `name` removed, so the host check cannot find it.
fn path_without(name: &str) -> std::ffi::OsString {
    let original = std::env::var_os("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> = std::env::split_paths(&original)
        .filter(|dir| !dir.join(name).is_file() && !dir.join(format!("{name}.exe")).is_file())
        .collect();
    std::env::join_paths(kept).unwrap()
}

/// PATH with a directory holding a stand-in `name` executable placed first.
fn path_with_stub(name: &str, stub_dir: &Path) -> std::ffi::OsString {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    std::fs::write(stub_dir.join(file), b"").unwrap();
    let mut dirs = vec![stub_dir.to_path_buf()];
    dirs.extend(std::env::split_paths(&path_without(name)));
    std::env::join_paths(dirs).unwrap()
}

fn run_host_check_preflight(
    repo: &Path,
    prompt: &Path,
    host: &str,
    path: &std::ffi::OsStr,
    agy_signal: Option<&str>,
) -> (Option<i32>, String) {
    let mut command = common::gal_command!("pipeline-preflight");
    command
        .current_dir(repo)
        .arg(prompt)
        .args(["--host", host, "--dispatch", "host-subagent"])
        .env("PATH", path)
        .env_remove("ANTIGRAVITY_LS_VERSION");
    if let Some(signal) = agy_signal {
        command.env("ANTIGRAVITY_LS_VERSION", signal);
    }
    let output = command.output().expect("failed to execute gal binary");
    let receipt = std::fs::read_to_string(canonical_host_receipt(repo)).unwrap_or_default();
    (output.status.code(), receipt)
}

#[test]
fn preflight_agy_signal_gate_runs_through_the_command() {
    for (signal, expected) in [
        (None, "fail"),
        (Some("app-1"), "fail"),
        (Some("cli-1.5.22"), "pass"),
    ] {
        let (repo, prompt) = host_mode_repo(&host_mode_plan());
        let stubs = tempdir().unwrap();
        let path = path_with_stub("agy", stubs.path());
        let (code, receipt) = run_host_check_preflight(repo.path(), &prompt, "agy", &path, signal);
        assert!(
            receipt.contains(&format!("| host-agy-signal | {expected} |")),
            "{signal:?}: {receipt}"
        );
        assert!(
            receipt.contains("| host-executable | pass |"),
            "{signal:?}: {receipt}"
        );
        assert_eq!(code == Some(0), expected == "pass", "{signal:?}: {receipt}");
    }
}

#[test]
fn preflight_host_executable_gate_runs_through_the_command() {
    let (repo, prompt) = host_mode_repo(&host_mode_plan());
    let path = path_without("opencode");
    let (code, receipt) = run_host_check_preflight(repo.path(), &prompt, "opencode", &path, None);
    assert!(receipt.contains("| host-executable | fail |"), "{receipt}");
    assert_ne!(code, Some(0), "{receipt}");

    let (repo, prompt) = host_mode_repo(&host_mode_plan());
    let stubs = tempdir().unwrap();
    let path = path_with_stub("opencode", stubs.path());
    let (code, receipt) = run_host_check_preflight(repo.path(), &prompt, "opencode", &path, None);
    assert!(receipt.contains("| host-executable | pass |"), "{receipt}");
    assert_eq!(code, Some(0), "{receipt}");
}
