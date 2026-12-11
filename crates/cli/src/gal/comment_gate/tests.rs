use super::*;

fn gate() -> CommentGate {
    CommentGate::new().expect("gate compiles")
}

fn rules(text: &str) -> Vec<&'static str> {
    gate()
        .lint_source("x.rs", text)
        .findings
        .iter()
        .map(|f| f.rule)
        .collect()
}

#[test]
fn scanner_ignores_comment_markers_inside_literals() {
    let src = concat!(
        "fn f<'a>(x: &'a str) -> char {\n",
        "    let a = \"// not a comment\";\n",
        "    let b = r#\"/* not \"a\" comment */\"#;\n",
        "    let c = b\"// bytes\";\n",
        "    let d = '\\'';\n",
        "    let e = '/';\n",
        "    'x' // real comment because it must be found\n",
        "}\n",
    );
    let (raws, first_code) = rust_comments(src);
    assert_eq!(first_code, 0);
    assert_eq!(raws.len(), 1, "{raws:?}");
    assert!(src[raws[0].start..raws[0].end].starts_with("// real comment"));
}

#[test]
fn scanner_handles_nested_block_comments_and_doc_kinds() {
    let src = "/* outer /* inner */ still outer */\n/// doc\n//! inner doc\n//// not doc\n/** block doc */\n/*** not doc */\nfn f() {}\n";
    let (raws, first_code) = rust_comments(src);
    let docs: Vec<bool> = raws.iter().map(|r| r.doc).collect();
    assert_eq!(docs, [false, true, true, false, true, false]);
    assert_eq!(raws[0].end, "/* outer /* inner */ still outer */".len());
    assert_eq!(&src[first_code..first_code + 2], "fn");
}

#[test]
fn consecutive_line_comments_merge_but_trailing_and_doc_do_not() {
    let src = "// one\n// two\n/// doc\nlet a = 1; // tail\n// three\n";
    let (raws, _) = rust_comments(src);
    let groups = group_comments(src, &raws);
    let shape: Vec<(usize, usize, bool, bool)> = groups
        .iter()
        .map(|g| (g.start_line, g.end_line, g.doc, g.trailing))
        .collect();
    assert_eq!(
        shape,
        [
            (1, 2, false, false),
            (3, 3, true, false),
            (4, 4, false, true),
            (5, 5, false, false)
        ]
    );
}

#[test]
fn header_allows_one_line_then_reasons_after_a_blank_comment_line() {
    assert_eq!(rules("// Header.\n// Second line.\nfn f() {}\n"), ["C1"]);
    assert!(rules("// Header.\n//\n// It must load first.\nfn f() {}\n").is_empty());
    assert_eq!(
        rules("// Header.\n//\n// It loads things.\nfn f() {}\n"),
        ["W1"]
    );
    assert!(rules("//! Module doc.\n//! Second line.\nfn f() {}\n").is_empty());
}

#[test]
fn divider_rule_skips_doc_comments_and_short_runs() {
    assert_eq!(rules("fn f() {}\n// ===== helpers =====\n"), ["C2"]);
    assert!(rules("fn f() {}\n/// | a | b |\n/// | --- | --- |\nfn g() {}\n").is_empty());
    assert!(rules("fn f() {}\n// Pass --flag because the tool must see it.\n").is_empty());
}

#[test]
fn history_and_pointer_rules_report_the_matched_text() {
    let report = gate().lint_source(
        "x.rs",
        "fn f() {}\n// Kept for now because section 7.6 must hold.\n",
    );
    let found: Vec<(&str, bool)> = report
        .findings
        .iter()
        .map(|f| (f.rule, f.message.contains('`')))
        .collect();
    assert_eq!(found, [("C3", true), ("C4", true)]);
}

#[test]
fn errors_suppress_warnings_on_the_same_comment() {
    assert_eq!(
        rules("fn f() {}\n// ----- part 30 -----\nconst A: u32 = 30;\n"),
        ["C2"]
    );
}

#[test]
fn allow_marker_skips_only_listed_rules_and_needs_a_reason() {
    let allowed = "fn f() {}\n// comment-lint-allow C2: the divider is the subject of this test.\n// ----- kept because the reader must see it -----\n";
    let report = gate().lint_source("x.rs", allowed);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert_eq!(report.allows, 1);

    let other_rule = "fn f() {}\n// comment-lint-allow C3: wrong rule on purpose.\n// ----- kept because the reader must see it -----\n";
    assert_eq!(rules(other_rule), ["C2"]);

    let no_reason = "fn f() {}\n// comment-lint-allow C2\n// ----- x -----\n";
    assert_eq!(rules(no_reason), ["C0", "C2"]);
}

#[test]
fn allowing_an_error_lets_the_warnings_run() {
    let src =
        "fn f() {}\n// comment-lint-allow C2: the divider is intended.\n// ----- helpers -----\n";
    assert_eq!(rules(src), ["W1"]);
}

#[test]
fn doc_comments_get_no_reason_warning_but_keep_the_number_warning() {
    assert!(rules("/// Returns the name.\nfn name() {}\n").is_empty());
    assert_eq!(
        rules("/// Waits 30 seconds.\nconst WAIT: u64 = 30;\n"),
        ["W2"]
    );
}

#[test]
fn number_rule_matches_whole_literals_only() {
    assert!(has_literal("const A: u64 = 30;", "30"));
    assert!(!has_literal("const A: u64 = 300;", "30"));
    assert!(!has_literal("const A: f64 = 30.5;", "30"));
    assert!(!has_literal("const A: f64 = 1.30;", "30"));
    assert_eq!(rules("fn f() { let a = 42; // must stay 42\n}\n"), ["W2"]);
    assert!(rules("fn f() {}\n// It must hold 30 items.\nfn g() {}\n").is_empty());
}

#[test]
fn directives_are_skipped() {
    assert!(rules("fn f() {\n    // SAFETY: valid pointer.\n    g();\n}\n").is_empty());
}

#[test]
fn diff_hunks_become_changed_line_ranges() {
    let diff = concat!(
        "diff --git a/src/a.rs b/src/a.rs\n",
        "--- a/src/a.rs\n",
        "+++ b/src/a.rs\n",
        "@@ -3 +3,2 @@ fn f() {\n",
        "+x\n",
        "+y\n",
        "@@ -9,2 +10,0 @@\n",
        "@@ -20 +19 @@\n",
        "--- a/src/gone.rs\n",
        "+++ /dev/null\n",
        "@@ -1,2 +0,0 @@\n",
    );
    let changed = parse_changed_lines(diff);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed["src/a.rs"], [(3, 4), (19, 19)]);
}

#[test]
fn warnings_survive_only_on_changed_lines() {
    let src = "fn f() {}\n// Old note.\nfn g() {}\n// New note.\nfn h() {}\n// ----- x -----\n";
    let mut report = gate().lint_source("src/a.rs", src);
    let mut changed = ChangedLines::new();
    changed.insert("src/a.rs".to_string(), vec![(4, 4)]);
    retain_changed_warnings(&mut report, &changed);
    let kept: Vec<(usize, &str)> = report.findings.iter().map(|f| (f.line, f.rule)).collect();
    assert_eq!(kept, [(4, "W1"), (6, "C2")]);
}

/// Each `bad` sample is named after the rule that must catch it. A `good`
/// sample must produce no finding.
#[test]
fn reverse_samples_match_their_names() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/comment_gate");
    let gate = gate();
    let mut seen = BTreeSet::new();
    for kind in ["bad", "good"] {
        let mut entries: Vec<_> = fs::read_dir(dir.join(kind))
            .expect("sample directory exists")
            .map(|entry| entry.expect("sample entry").path())
            .collect();
        entries.sort();
        for path in entries {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let text = fs::read_to_string(&path).expect("sample is readable");
            let report = gate.lint_source(&name, &text);
            if kind == "bad" {
                let expected = name.split('-').next().unwrap().to_string();
                assert!(
                    report.findings.iter().any(|f| f.rule == expected),
                    "{name}: expected {expected}, got {:?}",
                    report.findings
                );
                seen.insert(expected);
            } else {
                assert!(report.findings.is_empty(), "{name}: {:?}", report.findings);
            }
        }
    }
    let every: BTreeSet<String> = ["C0", "C1", "C2", "C3", "C4", "W1", "W2", "W3"]
        .iter()
        .map(|rule| rule.to_string())
        .collect();
    assert_eq!(seen, every, "every rule needs a bad sample");
}

#[test]
fn scan_tree_fails_closed_outside_git() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert!(gate().scan_tree(tmp.path()).is_err());
}

#[test]
fn changed_lines_in_a_repository_without_a_commit_cover_every_staged_line() {
    let dir = tempfile::TempDir::new().expect("temporary directory");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    assert_eq!(changed_lines(dir.path(), None), Ok(ChangedLines::new()));
    fs::write(dir.path().join("a.rs"), "fn f() {}\nfn g() {}\n").expect("sample is written");
    git(&["add", "a.rs"]);
    let changed = changed_lines(dir.path(), None).expect("an empty repository is not an error");
    assert_eq!(changed["a.rs"], [(1, 2)]);
}
