use super::*;

fn unified_audit_scope(files: &[&str], prose: Option<&[&str]>) -> AuditScope {
    AuditScope {
        files: files.iter().map(|file| file.to_string()).collect(),
        prose_ranges: prose.map(|ranges| ranges.iter().map(|r| r.to_string()).collect()),
    }
}

fn unified_audit_table(header: &str, rows: &[(&str, &str)]) -> String {
    let mut table = format!("| {header} | Verdict | Note |\n| --- | --- | --- |\n");
    for (item, verdict) in rows {
        table.push_str(&format!("| `{item}` | {verdict} | a note |\n"));
    }
    table
}

fn unified_audit_receipt(files: &[(&str, &str)], prose: &[(&str, &str)], marker: &str) -> String {
    let task = format!("T-{:02}", 1);
    let mut receipt = format!("### [{task}] 2026-12-02\n\n#### Summary\n\nScope is fine.\n\n");
    if !files.is_empty() {
        receipt.push_str("#### File Verdicts\n\n");
        receipt.push_str(&unified_audit_table("File", files));
        receipt.push('\n');
    }
    if !prose.is_empty() {
        receipt.push_str("#### Prose-audit Verdicts\n\n");
        receipt.push_str(&unified_audit_table("Lines", prose));
        receipt.push('\n');
    }
    receipt.push_str(&format!("<!-- AUDIT_REVIEW: {marker} -->\n"));
    receipt
}

fn unified_audit_error(receipt: &str, scope: &AuditScope) -> String {
    let error = check_audit_scope(receipt, scope).unwrap_err();
    assert!(error.is_format(), "{error}");
    error.verdict_message().to_string()
}

#[test]
fn unified_audit_scope_a_complete_file_table_is_accepted() {
    let scope = unified_audit_scope(&["a.rs", "b/c.rs"], None);
    let receipt = unified_audit_receipt(&[("a.rs", "PASS"), ("./b/c.rs", "N/A")], &[], "CLEAR");
    assert_eq!(check_audit_scope(&receipt, &scope), Ok(()));
    // The order of the rows does not matter.
    let receipt = unified_audit_receipt(&[("b/c.rs", "PASS"), ("a.rs", "PASS")], &[], "CLEAR");
    assert_eq!(check_audit_scope(&receipt, &scope), Ok(()));
}

#[test]
fn unified_audit_scope_missing_files_are_all_listed() {
    let scope = unified_audit_scope(&["a.rs", "b.rs", "c.rs"], None);
    let one = unified_audit_receipt(&[("a.rs", "PASS"), ("b.rs", "PASS")], &[], "CLEAR");
    let message = unified_audit_error(&one, &scope);
    assert!(message.contains("no verdict for [c.rs]"), "{message}");
    let two = unified_audit_receipt(&[("a.rs", "PASS")], &[], "CLEAR");
    let message = unified_audit_error(&two, &scope);
    assert!(message.contains("no verdict for [b.rs, c.rs]"), "{message}");
    let none = unified_audit_receipt(&[], &[], "CLEAR");
    let message = unified_audit_error(&none, &scope);
    assert!(
        message.contains("no table with the header File | Verdict | Note")
            && message.contains("no verdict for [a.rs, b.rs, c.rs]"),
        "{message}"
    );
}

#[test]
fn unified_audit_scope_extra_repeated_and_invalid_rows_are_rejected() {
    let scope = unified_audit_scope(&["a.rs"], None);
    let rows = [("a.rs", "PASS"), ("z.rs", "PASS"), ("y.rs", "PASS")];
    let message = unified_audit_error(&unified_audit_receipt(&rows, &[], "CLEAR"), &scope);
    assert!(
        message.contains("lists [z.rs, y.rs] outside the scope"),
        "{message}"
    );
    let twice = unified_audit_receipt(&[("a.rs", "PASS"), ("a.rs", "PASS")], &[], "CLEAR");
    let message = unified_audit_error(&twice, &scope);
    assert!(message.contains("lists [a.rs] more than once"), "{message}");
    let invalid = unified_audit_receipt(&[("a.rs", "OK")], &[], "CLEAR");
    let message = unified_audit_error(&invalid, &scope);
    assert!(
        message.contains("not PASS, FAIL, or N/A for [a.rs: \"OK\"]"),
        "{message}"
    );
    let both = format!(
        "{}\n{}",
        unified_audit_receipt(&[("a.rs", "PASS")], &[], "CLEAR"),
        unified_audit_table("File", &[("a.rs", "PASS")])
    );
    let message = unified_audit_error(&both, &scope);
    assert!(message.contains("holds 2 tables"), "{message}");
}

#[test]
fn unified_audit_scope_a_failed_row_needs_findings_open() {
    let scope = unified_audit_scope(&["a.rs", "b.rs"], None);
    let rows = [("a.rs", "FAIL"), ("b.rs", "PASS")];
    let message = unified_audit_error(&unified_audit_receipt(&rows, &[], "CLEAR"), &scope);
    assert!(
        message.contains("CLEAR but the file table holds FAIL"),
        "{message}"
    );
    let open = unified_audit_receipt(&rows, &[], "FINDINGS-OPEN");
    assert_eq!(check_audit_scope(&open, &scope), Ok(()));
    assert!(audit_verdict(&open).is_err());
}

#[test]
fn unified_audit_scope_the_prose_table_covers_every_range() {
    let ranges = ["README.md:3-5", "docs/a.md:9-9", "docs/b.md:1-2"];
    let scope = unified_audit_scope(&["README.md"], Some(&ranges));
    let files = [("README.md", "PASS")];
    let full = [
        ("README.md:3-5", "PASS"),
        ("docs/a.md:9-9", "N/A"),
        ("docs/b.md:1-2", "PASS"),
    ];
    let receipt = unified_audit_receipt(&files, &full, "CLEAR");
    assert_eq!(check_audit_scope(&receipt, &scope), Ok(()));

    let missing = unified_audit_receipt(&files, &full[..1], "CLEAR");
    let message = unified_audit_error(&missing, &scope);
    assert!(
        message.contains("the prose-audit table has no verdict for [docs/a.md:9-9, docs/b.md:1-2]"),
        "{message}"
    );
    let none = unified_audit_receipt(&files, &[], "CLEAR");
    let message = unified_audit_error(&none, &scope);
    assert!(
        message.contains("no table with the header Lines | Verdict | Note"),
        "{message}"
    );

    let extra = [full[0], full[1], full[2], ("docs/c.md:1-1", "PASS")];
    let message = unified_audit_error(&unified_audit_receipt(&files, &extra, "CLEAR"), &scope);
    assert!(
        message.contains("lists [docs/c.md:1-1] outside the scope"),
        "{message}"
    );
    let twice = [full[0], full[1], full[2], full[0]];
    let message = unified_audit_error(&unified_audit_receipt(&files, &twice, "CLEAR"), &scope);
    assert!(
        message.contains("lists [README.md:3-5] more than once"),
        "{message}"
    );
    let failed = [("README.md:3-5", "FAIL"), full[1], full[2]];
    let message = unified_audit_error(&unified_audit_receipt(&files, &failed, "CLEAR"), &scope);
    assert!(
        message.contains("CLEAR but the prose-audit table holds FAIL"),
        "{message}"
    );
    let open = unified_audit_receipt(&files, &failed, "FINDINGS-OPEN");
    assert_eq!(check_audit_scope(&open, &scope), Ok(()));
}

#[test]
fn unified_audit_scope_a_crlf_receipt_and_backslash_paths_are_read() {
    let scope = unified_audit_scope(&["src/a.rs", "b/c.rs"], Some(&["docs/x.md:1-2"]));
    let receipt = unified_audit_receipt(
        &[("src\\a.rs", "PASS"), (".\\b\\c.rs", "N/A")],
        &[("docs/x.md:1-2", "PASS")],
        "CLEAR",
    )
    .replace('\n', "\r\n");
    assert!(receipt.contains("\r\n"));
    assert_eq!(check_audit_scope(&receipt, &scope), Ok(()));
    let failed = receipt.replace("PASS", "FAIL");
    let message = unified_audit_error(&failed, &scope);
    assert!(message.contains("CLEAR but"), "{message}");
}

#[test]
fn unified_audit_scope_each_table_reports_its_own_problems_together() {
    let ranges = ["README.md:1-1", "README.md:4-4"];
    let scope = unified_audit_scope(&["a.rs", "b.rs"], Some(&ranges));
    let receipt = unified_audit_receipt(&[("a.rs", "PASS")], &[("README.md:1-1", "PASS")], "CLEAR");
    let message = unified_audit_error(&receipt, &scope);
    assert!(
        message.contains("the file table has no verdict for [b.rs]")
            && message.contains("the prose-audit table has no verdict for [README.md:4-4]"),
        "{message}"
    );
}

#[test]
fn unified_audit_scope_an_absent_requirement_checks_nothing() {
    let receipt = unified_audit_receipt(&[], &[], "CLEAR");
    assert_eq!(check_audit_scope(&receipt, &AuditScope::default()), Ok(()));
    // No prose-audit declaration, and a declaration with no changed run, need no table.
    let files = unified_audit_scope(&["a.rs"], None);
    let with_files = unified_audit_receipt(&[("a.rs", "PASS")], &[], "CLEAR");
    assert_eq!(check_audit_scope(&with_files, &files), Ok(()));
    let empty = unified_audit_scope(&["a.rs"], Some(&[]));
    assert_eq!(check_audit_scope(&with_files, &empty), Ok(()));
    // The table of a code fence is no verdict.
    let task = format!("T-{:02}", 1);
    let fenced = format!(
        "### [{task}] 2026-12-02\n\n```\n{}```\n<!-- AUDIT_REVIEW: CLEAR -->\n",
        unified_audit_table("File", &[("a.rs", "PASS")])
    );
    assert!(check_audit_scope(&fenced, &files).is_err());
}

#[test]
fn unified_audit_scope_the_prose_predicate_is_english_markdown_only() {
    for path in [
        "README.md",
        "CONTRIBUTING.md",
        "docs/a.md",
        "docs/deep/b.md",
    ] {
        assert!(is_english_markdown_path(path), "{path}");
    }
    for path in [
        "docs/i18n/x.md",
        "docs/a.rst",
        "src/a.md",
        "src/a.rs",
        "docs",
    ] {
        assert!(!is_english_markdown_path(path), "{path}");
    }
}

#[test]
fn unified_audit_scope_a_receipt_placed_by_an_earlier_version_still_renders() {
    // The pure write-back does not look at the tables, so a receipt without them stays valid
    // wherever it is read again. Only the cli placement applies the scope.
    let task = format!("T-{:02}", 1);
    let receipt = format!("### [{task}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
    let prompt = "## Review Results\n\n";
    let rendered = render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "audit", &task);
    assert!(rendered.is_ok());
}
