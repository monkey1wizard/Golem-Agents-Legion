use super::*;
use std::process::Command;
use tempfile::TempDir;

fn unified_audit_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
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

fn unified_audit_write(root: &Path, path: &str, text: &str) {
    let target = root.join(path);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(target, text).unwrap();
}

/// A task whose commit changes code, a new file, two English documents and a translation.
fn unified_audit_repo(prose: bool) -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    unified_audit_git(root, &["init", "-q"]);
    unified_audit_write(root, "README.md", "one\ntwo\nthree\nfour\nfive\nsix\n");
    unified_audit_write(root, "docs/a.md", "alpha\nbeta\n");
    unified_audit_write(root, "docs/i18n/x.md", "x\n");
    unified_audit_write(root, "src/a.rs", "// a\n");
    unified_audit_git(root, &["add", "-A"]);
    unified_audit_git(root, &["commit", "-q", "-m", "base"]);
    let base = unified_audit_git(root, &["rev-parse", "HEAD"]);
    unified_audit_write(root, "README.md", "one\nTWO\nTHREE\nfour\nFIVE\nsix\n");
    unified_audit_write(root, "docs/a.md", "ALPHA\nbeta\n");
    unified_audit_write(root, "docs/i18n/x.md", "y\n");
    unified_audit_write(root, "src/a.rs", "// changed\n");
    unified_audit_write(root, "src/new.rs", "// new\n");
    unified_audit_git(root, &["add", "-A"]);
    unified_audit_git(root, &["commit", "-q", "-m", "task"]);
    let last = unified_audit_git(root, &["rev-parse", "HEAD"]);
    let header = if prose {
        "PROSE_AUDIT: required\n\n"
    } else {
        ""
    };
    let task = format!("T-{:02}", 1);
    let prompt = format!(
            "{header}## Tasks\n\n- [ ] {task} — Fixture\n\n## Review Results\n\n## Status\n\nCurrent Task: {task}\nTask Base Commit: {base}\nTask Final Commit: {last}\n"
        );
    (dir, prompt)
}

const FILES: [&str; 5] = [
    "README.md",
    "docs/a.md",
    "docs/i18n/x.md",
    "src/a.rs",
    "src/new.rs",
];
const RANGES: [&str; 3] = ["README.md:2-3", "README.md:5-5", "docs/a.md:1-1"];

fn unified_audit_receipt(files: &[&str], ranges: &[&str], marker: &str) -> String {
    let task = format!("T-{:02}", 1);
    let mut text = format!(
            "### [{task}] 2026-12-02\n\n#### Summary\n\nScope.\n\n| File | Verdict | Note |\n| --- | --- | --- |\n"
        );
    for file in files {
        text.push_str(&format!("| {file} | PASS | ok |\n"));
    }
    if !ranges.is_empty() {
        text.push_str("\n| Lines | Verdict | Note |\n| --- | --- | --- |\n");
        for range in ranges {
            text.push_str(&format!("| {range} | PASS | ok |\n"));
        }
    }
    text.push_str(&format!("\n<!-- AUDIT_REVIEW: {marker} -->\n"));
    text
}

fn unified_audit_place(dir: &TempDir, prompt: &str, receipt: &str) -> Result<Vec<u8>, String> {
    crate::commands::converge_check::phase_writeback::testback_render_writeback(
        dir.path(),
        Path::new(".dev/plans/audit.prompt.md"),
        prompt.as_bytes(),
        receipt.as_bytes(),
        "audit",
        &format!("T-{:02}", 1),
        Some(crate::commands::converge_check::phase_writeback::AUDIT_RECEIPT_FORMAT),
    )
}

#[test]
fn unified_audit_scope_lists_the_task_files_and_the_changed_document_runs() {
    let (dir, prompt) = unified_audit_repo(true);
    let scope = audit_scope_for(dir.path(), &prompt).unwrap();
    assert_eq!(scope.files, FILES);
    // The translation is not an English document, and adjacent changed lines are one run.
    assert_eq!(
        scope.prose_ranges.as_deref(),
        Some(&RANGES.map(String::from)[..])
    );
    let (dir, prompt) = unified_audit_repo(false);
    let scope = audit_scope_for(dir.path(), &prompt).unwrap();
    assert_eq!((scope.files.len(), scope.prose_ranges), (5, None));
}

/// A repository from `base` files, then a task commit that applies `change`. A change with
/// no text deletes the file, and a change that starts with `mv:` renames the file.
fn unified_audit_custom(
    base: &[(&str, &str)],
    change: &[(&str, Option<&str>)],
    header: &str,
) -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    unified_audit_git(root, &["init", "-q"]);
    for (path, text) in base {
        unified_audit_write(root, path, text);
    }
    unified_audit_git(root, &["add", "-A"]);
    unified_audit_git(root, &["commit", "-q", "-m", "base"]);
    let first = unified_audit_git(root, &["rev-parse", "HEAD"]);
    for (path, text) in change {
        match text {
            None => std::fs::remove_file(root.join(path)).unwrap(),
            Some(text) => match text.strip_prefix("mv:") {
                Some(target) => {
                    unified_audit_git(root, &["mv", path, target]);
                }
                None => unified_audit_write(root, path, text),
            },
        }
    }
    unified_audit_git(root, &["add", "-A"]);
    unified_audit_git(root, &["commit", "-q", "-m", "task"]);
    let last = unified_audit_git(root, &["rev-parse", "HEAD"]);
    let task = format!("T-{:02}", 1);
    let prompt = format!(
            "{header}## Tasks\n\n- [ ] {task} — Fixture\n\n## Review Results\n\n## Status\n\nCurrent Task: {task}\nTask Base Commit: {first}\nTask Final Commit: {last}\n"
        );
    (dir, prompt)
}

#[test]
fn unified_audit_scope_a_root_markdown_document_needs_the_prose_table() {
    let (dir, prompt) = unified_audit_custom(
        &[("CONTRIBUTING.md", "one\ntwo\n"), ("src/a.rs", "// a\n")],
        &[("CONTRIBUTING.md", Some("one\nTWO\nthree\n"))],
        "PROSE_AUDIT: required\n\n",
    );
    let scope = audit_scope_for(dir.path(), &prompt).unwrap();
    assert_eq!(scope.files, ["CONTRIBUTING.md"]);
    assert_eq!(
        scope.prose_ranges.as_deref(),
        Some(&["CONTRIBUTING.md:2-3".to_string()][..])
    );
    let without = unified_audit_receipt(&["CONTRIBUTING.md"], &[], "CLEAR");
    let error = unified_audit_place(&dir, &prompt, &without).unwrap_err();
    assert!(
        error.contains("no table with the header Lines | Verdict | Note")
            && error.contains("no verdict for [CONTRIBUTING.md:2-3]"),
        "{error}"
    );
    let with = unified_audit_receipt(&["CONTRIBUTING.md"], &["CONTRIBUTING.md:2-3"], "CLEAR");
    assert!(unified_audit_place(&dir, &prompt, &with).is_ok());
}

#[test]
fn unified_audit_scope_a_rename_lists_the_old_and_the_new_path() {
    let (dir, prompt) = unified_audit_custom(
        &[("src/old.rs", "// one\n// two\n// three\n// four\n")],
        &[("src/old.rs", Some("mv:src/new.rs"))],
        "",
    );
    let scope = audit_scope_for(dir.path(), &prompt).unwrap();
    assert_eq!(scope.files, ["src/new.rs", "src/old.rs"]);
    let one = unified_audit_receipt(&["src/new.rs"], &[], "CLEAR");
    let error = unified_audit_place(&dir, &prompt, &one).unwrap_err();
    assert!(error.contains("no verdict for [src/old.rs]"), "{error}");
    let both = unified_audit_receipt(&["src/new.rs", "src/old.rs"], &[], "CLEAR");
    assert!(unified_audit_place(&dir, &prompt, &both).is_ok());
}

#[test]
fn unified_audit_scope_a_deleted_file_has_a_row_and_a_pure_deletion_has_no_range() {
    let (dir, prompt) = unified_audit_custom(
        &[
            ("gone.rs", "// gone\n"),
            ("README.md", "one\ntwo\nthree\nfour\n"),
            ("docs/gone.md", "text\n"),
        ],
        &[
            ("gone.rs", None),
            ("README.md", Some("one\nfour\n")),
            ("docs/gone.md", None),
        ],
        "PROSE_AUDIT: required\n\n",
    );
    let scope = audit_scope_for(dir.path(), &prompt).unwrap();
    assert_eq!(scope.files, ["README.md", "docs/gone.md", "gone.rs"]);
    // Both documents only lose lines, so no line of the new side changed.
    assert_eq!(scope.prose_ranges, Some(Vec::new()));
    let receipt = unified_audit_receipt(&["README.md", "docs/gone.md", "gone.rs"], &[], "CLEAR");
    assert!(unified_audit_place(&dir, &prompt, &receipt).is_ok());
    let missing = unified_audit_receipt(&["README.md"], &[], "CLEAR");
    let error = unified_audit_place(&dir, &prompt, &missing).unwrap_err();
    assert!(
        error.contains("no verdict for [docs/gone.md, gone.rs]"),
        "{error}"
    );
}

#[test]
fn unified_audit_scope_a_user_git_configuration_does_not_change_the_lines() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    unified_audit_git(root, &["init", "-q"]);
    // Colored output puts escape codes before every hunk header.
    for (key, value) in [("color.ui", "always"), ("color.diff", "always")] {
        unified_audit_git(root, &["config", key, value]);
    }
    unified_audit_write(root, "README.md", "one\ntwo\nthree\n");
    unified_audit_git(root, &["add", "-A"]);
    unified_audit_git(root, &["commit", "-q", "-m", "base"]);
    let base = unified_audit_git(root, &["rev-parse", "HEAD"]);
    unified_audit_write(root, "README.md", "one\nTWO\nthree\nfour\n");
    unified_audit_git(root, &["add", "-A"]);
    unified_audit_git(root, &["commit", "-q", "-m", "task"]);
    let last = unified_audit_git(root, &["rev-parse", "HEAD"]);
    // The configuration is in effect, so a plain diff has no line that starts a hunk header.
    let plain = unified_audit_git(root, &["diff", "-U0", &base, &last, "--", "README.md"]);
    assert!(plain.contains('\u{1b}') && !plain.lines().any(|l| l.starts_with("@@ ")));
    let runs = audit_document_runs(root, &base, &last, "README.md").unwrap();
    assert_eq!(runs, ["README.md:2-2", "README.md:4-4"]);
    let prompt = format!(
            "PROSE_AUDIT: required\n\n## Review Results\n\n## Status\n\nTask Base Commit: {base}\nTask Final Commit: {last}\n"
        );
    let scope = audit_scope_for(root, &prompt).unwrap();
    assert_eq!(scope.files, ["README.md"]);
    assert_eq!(
        scope.prose_ranges,
        Some(vec![
            "README.md:2-2".to_string(),
            "README.md:4-4".to_string()
        ])
    );
}

#[test]
fn unified_audit_scope_the_status_scan_holds_to_its_section() {
    let (dir, prompt) = unified_audit_repo(false);
    // A deeper heading, a longer heading and a later section name other commits.
    let wrong = "0123456789abcdef0123456789abcdef01234567";
    let noisy = prompt.replace(
            "## Tasks",
            &format!(
                "### Status\n\nTask Base Commit: {wrong}\nTask Final Commit: {wrong}\n\n## Status Notes\n\nTask Final Commit: {wrong}\n\n## Tasks"
            ),
        );
    let scope = audit_scope_for(dir.path(), &noisy).unwrap();
    assert_eq!(scope.files, FILES);
    let later = prompt.replace("Task Final Commit: ", "Note: ")
        + &format!("\n## Other\n\nTask Final Commit: {wrong}\n");
    let error = audit_scope_for(dir.path(), &later).unwrap_err();
    assert!(error.contains("Task Final Commit"), "{error}");
}

#[test]
fn unified_audit_scope_an_attempt_without_the_receipt_format_is_not_placed() {
    let (dir, prompt) = unified_audit_repo(false);
    let task = format!("T-{:02}", 1);
    let receipt = unified_audit_receipt(&FILES, &[], "CLEAR");
    for format in [None, Some(1)] {
        let error = crate::commands::converge_check::phase_writeback::testback_render_writeback(
            dir.path(),
            Path::new(".dev/plans/audit.prompt.md"),
            prompt.as_bytes(),
            receipt.as_bytes(),
            "audit",
            &task,
            format,
        )
        .unwrap_err();
        assert!(
            error.starts_with(crate::commands::converge_check::phase_writeback::AUDIT_FORMAT_STALE),
            "{error}"
        );
    }
    // A TEST receipt does not depend on the audit format.
    let test = format!("### [{task}] 2026-12-02\n\nVerdict: PASS\nEvidence: ran\n");
    let placed = crate::commands::converge_check::phase_writeback::testback_render_writeback(
        dir.path(),
        Path::new(".dev/plans/audit.prompt.md"),
        prompt
            .replace("## Review Results", "## Test Results")
            .as_bytes(),
        test.as_bytes(),
        "test",
        &task,
        None,
    );
    assert!(
        !placed.as_ref().is_err_and(|error| error
            .starts_with(crate::commands::converge_check::phase_writeback::AUDIT_FORMAT_STALE)),
        "{placed:?}"
    );
}

#[test]
fn unified_audit_scope_an_unresolvable_commit_is_an_error() {
    let (dir, prompt) = unified_audit_repo(false);
    let absent = prompt.replace("Task Final Commit: ", "Task Final Commit: 0123456789");
    let error = audit_scope_for(dir.path(), &absent).unwrap_err();
    assert!(error.contains("Task Final Commit"), "{error}");
    let pending = prompt.replace("Task Base Commit: ", "Task Base Commit: pending ");
    assert!(audit_scope_for(dir.path(), &pending).is_err());
}

#[test]
fn unified_audit_scope_placement_accepts_a_complete_receipt() {
    let (dir, prompt) = unified_audit_repo(true);
    let receipt = unified_audit_receipt(&FILES, &RANGES, "CLEAR");
    let rendered = unified_audit_place(&dir, &prompt, &receipt).unwrap();
    assert!(String::from_utf8(rendered).unwrap().contains(&receipt));
    // Without the declaration the prose table is not needed.
    let (dir, prompt) = unified_audit_repo(false);
    let receipt = unified_audit_receipt(&FILES, &[], "CLEAR");
    assert!(unified_audit_place(&dir, &prompt, &receipt).is_ok());
}

#[test]
fn unified_audit_scope_placement_lists_every_missing_item() {
    let (dir, prompt) = unified_audit_repo(true);
    let one = unified_audit_receipt(&FILES[..4], &RANGES, "CLEAR");
    let error = unified_audit_place(&dir, &prompt, &one).unwrap_err();
    assert!(error.contains("no verdict for [src/new.rs]"), "{error}");
    let two = unified_audit_receipt(&FILES[..3], &RANGES[..2], "CLEAR");
    let error = unified_audit_place(&dir, &prompt, &two).unwrap_err();
    assert!(
        error.contains("no verdict for [src/a.rs, src/new.rs]")
            && error.contains("no verdict for [docs/a.md:1-1]"),
        "{error}"
    );
}

#[test]
fn unified_audit_scope_placement_refuses_extra_repeated_and_failed_rows() {
    let (dir, prompt) = unified_audit_repo(true);
    let mut extra = FILES.to_vec();
    extra.push("src/other.rs");
    let error = unified_audit_place(
        &dir,
        &prompt,
        &unified_audit_receipt(&extra, &RANGES, "CLEAR"),
    )
    .unwrap_err();
    assert!(
        error.contains("[src/other.rs] outside the scope"),
        "{error}"
    );
    let mut twice = FILES.to_vec();
    twice.push("README.md");
    let error = unified_audit_place(
        &dir,
        &prompt,
        &unified_audit_receipt(&twice, &RANGES, "CLEAR"),
    )
    .unwrap_err();
    assert!(error.contains("[README.md] more than once"), "{error}");
    let failed = unified_audit_receipt(&FILES, &RANGES, "CLEAR").replacen("PASS", "FAIL", 1);
    let error = unified_audit_place(&dir, &prompt, &failed).unwrap_err();
    assert!(
        error.contains("CLEAR but the file table holds FAIL"),
        "{error}"
    );
    let open = failed.replace("CLEAR", "FINDINGS-OPEN");
    assert!(unified_audit_place(&dir, &prompt, &open).is_ok());
}

#[test]
fn unified_audit_scope_placement_refuses_a_receipt_without_the_tables() {
    let (dir, prompt) = unified_audit_repo(false);
    let task = format!("T-{:02}", 1);
    let receipt = format!("### [{task}] 2026-12-02\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
    let error = unified_audit_place(&dir, &prompt, &receipt).unwrap_err();
    assert!(
        error.contains("no table with the header File | Verdict | Note")
            && error.contains(
                "no verdict for [README.md, docs/a.md, docs/i18n/x.md, src/a.rs, src/new.rs]"
            ),
        "{error}"
    );
}
