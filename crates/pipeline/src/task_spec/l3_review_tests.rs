use super::*;

fn unified_l3_row(id: &str, claim: &str, code: &str, proof: ClaimProof) -> ClaimRow {
    ClaimRow {
        id: id.to_string(),
        document: claims_table::DocumentRange {
            path: "README.md".to_string(),
            start: 1,
            end: 1,
        },
        claim: claim.to_string(),
        code: code.to_string(),
        proof,
    }
}

/// C1 cites a test, C2 has a rationale and C3 cites a test and a directory.
fn unified_l3_rows() -> Vec<ClaimRow> {
    let test = |case: &str| ClaimProof::Test {
        package: "core".to_string(),
        case: case.to_string(),
    };
    vec![
        unified_l3_row(
            "C1",
            "The tool counts rows.",
            "src/count.rs:12-20",
            test("counts"),
        ),
        unified_l3_row(
            "C2",
            "Rows keep a | pipe and a \\| pair.",
            "`crates/core/src/pipe.rs`, split_cells",
            ClaimProof::Rationale("a design reason".to_string()),
        ),
        unified_l3_row(
            "C3",
            "The tool lists reports.",
            "crates/report/",
            test("lists"),
        ),
    ]
}

fn unified_l3_paths(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

fn unified_l3_files() -> BTreeMap<String, BTreeSet<String>> {
    BTreeMap::from([
        (
            "C1".to_string(),
            unified_l3_paths(&["crates/core/tests/count.rs", "crates/core/tests/more.rs"]),
        ),
        (
            "C3".to_string(),
            unified_l3_paths(&["crates/core/tests/list.rs"]),
        ),
    ])
}

fn unified_l3_judged(rows: &[ClaimRow], commit: &str) -> String {
    let fresh: Vec<(String, String, String)> = rows
        .iter()
        .map(|row| (row.id.clone(), "PASS".to_string(), commit.to_string()))
        .collect();
    merge_l3_verdicts(rows, None, &fresh)
}

fn unified_l3_needing(rows: &[ClaimRow], changed: &[&str], prior: &str) -> Vec<String> {
    l3_rows_needing_review(
        rows,
        &unified_l3_paths(changed),
        Some(prior),
        &unified_l3_files(),
    )
}

#[test]
fn unified_l3_every_row_needs_review_without_a_prior_table() {
    let rows = unified_l3_rows();
    let judged = unified_l3_judged(&rows, "abc");
    let fenced = format!("```\n{judged}```\n");
    for prior in [
        None,
        Some("### Finalize Review 2026-12-01\n"),
        Some(fenced.as_str()),
    ] {
        assert_eq!(
            l3_rows_needing_review(&rows, &BTreeSet::new(), prior, &unified_l3_files()),
            ["C1", "C2", "C3"],
            "{prior:?}"
        );
    }
}

#[test]
fn unified_l3_unchanged_rows_are_carried_forward() {
    let rows = unified_l3_rows();
    let prior = unified_l3_judged(&rows, "abc");
    let changed = [
        "crates/core/src/other.rs",
        "crates/core/src/recount.rs",
        "crates/report.rs",
    ];
    assert!(unified_l3_needing(&rows, &changed, &prior).is_empty());
    assert_eq!(merge_l3_verdicts(&rows, Some(&prior), &[]), prior);
}

#[test]
fn unified_l3_changed_claim_or_code_needs_review() {
    let mut rows = unified_l3_rows();
    let prior = unified_l3_judged(&rows, "abc");
    rows[0].claim = "The tool counts every row.".to_string();
    rows[2].code = "crates/report/src/list.rs".to_string();
    rows.push(unified_l3_row(
        "C4",
        "A new claim.",
        "src/new.rs",
        ClaimProof::Rationale("a design reason".to_string()),
    ));
    assert_eq!(unified_l3_needing(&rows, &[], &prior), ["C1", "C3", "C4"]);
}

#[test]
fn unified_l3_changed_code_file_or_test_file_needs_review() {
    let rows = unified_l3_rows();
    let prior = unified_l3_judged(&rows, "abc");
    for (changed, expected) in [
        ("crates/core/src/count.rs", "C1"),
        ("src/count.rs", "C1"),
        ("crates/core/src/pipe.rs", "C2"),
        ("crates/report/src/deep/list.rs", "C3"),
        ("crates/core/tests/more.rs", "C1"),
        ("crates/core/tests/list.rs", "C3"),
    ] {
        assert_eq!(
            unified_l3_needing(&rows, &[changed], &prior),
            [expected],
            "{changed}"
        );
    }
}

#[test]
fn unified_l3_a_code_cell_without_a_tracked_path_needs_review() {
    let mut rows = unified_l3_rows();
    let tracked = unified_l3_paths(&[
        "crates/core/src/count.rs",
        "crates/core/src/pipe.rs",
        "crates/report/src/list.rs",
    ]);
    assert!(l3_rows_without_code_path(&rows, &tracked).is_empty());
    rows[0].code = "split_cells, Type::method".to_string();
    rows[2].code = "the report and/or list".to_string();
    assert_eq!(l3_rows_without_code_path(&rows, &tracked), ["C1", "C3"]);
    assert_eq!(
        l3_rows_without_code_path(&rows, &BTreeSet::new()),
        ["C1", "C2", "C3"]
    );
}

#[test]
fn unified_l3_test_row_without_a_known_test_file_needs_review() {
    let mut rows = unified_l3_rows();
    rows[1].proof = ClaimProof::MissingReference;
    let prior = unified_l3_judged(&rows, "abc");
    let mut files = unified_l3_files();
    files.remove("C1");
    files.insert("C3".to_string(), BTreeSet::new());
    assert_eq!(
        l3_rows_needing_review(&rows, &BTreeSet::new(), Some(&prior), &files),
        ["C1", "C2", "C3"]
    );
}

#[test]
fn unified_l3_incomplete_or_repeated_prior_rows_need_review() {
    let rows = unified_l3_rows();
    let judged = unified_l3_judged(&rows, "abc");
    let unjudged = judged.replacen("| PASS | abc |", "|  |  |", 1);
    assert_ne!(unjudged, judged);
    assert_eq!(unified_l3_needing(&rows, &[], &unjudged), ["C1"]);
    let last = judged.lines().last().unwrap();
    let repeated = format!("{judged}{last}\n");
    assert_eq!(unified_l3_needing(&rows, &[], &repeated), ["C3"]);
}

#[test]
fn unified_l3_merge_holds_every_row_and_prefers_fresh_verdicts() {
    let mut rows = unified_l3_rows();
    let prior = unified_l3_judged(&rows, "abc");
    rows[0].claim = "The tool counts every row.".to_string();
    rows[2].claim = "The tool lists every report.".to_string();
    let fresh = [("C1".to_string(), "FAIL".to_string(), "def".to_string())];
    let merged = merge_l3_verdicts(&rows, Some(&prior), &fresh);
    assert_eq!(
        merged,
        concat!(
            "| ID | Claim | Code | Proof | Verdict | Commit |\n",
            "| --- | --- | --- | --- | --- | --- |\n",
            "| C1 | The tool counts every row. | src/count.rs:12-20 | ",
            "test: core counts | FAIL | def |\n",
            "| C2 | Rows keep a \\| pipe and a \\\\| pair. | ",
            "`crates/core/src/pipe.rs`, split_cells | rationale: a design reason | ",
            "PASS | abc |\n",
            "| C3 | The tool lists every report. | crates/report/ | test: core lists |  |  |\n",
        )
    );
    assert_eq!(unified_l3_needing(&rows, &[], &merged), ["C3"]);
}

#[test]
fn unified_l3_changed_proof_needs_review_and_drops_the_old_verdict() {
    let mut rows = unified_l3_rows();
    let prior = unified_l3_judged(&rows, "abc");
    rows[0].proof = ClaimProof::Rationale("a design reason".to_string());
    rows[2].proof = ClaimProof::Test {
        package: "core".to_string(),
        case: "lists_all".to_string(),
    };
    assert_eq!(unified_l3_needing(&rows, &[], &prior), ["C1", "C3"]);
    let merged = merge_l3_verdicts(&rows, Some(&prior), &[]);
    assert!(
        merged.contains("| rationale: a design reason |  |  |\n"),
        "{merged}"
    );
    assert!(
        merged.contains("| test: core lists_all |  |  |\n"),
        "{merged}"
    );
}

#[test]
fn unified_l3_prior_table_without_a_proof_column_needs_review_of_every_row() {
    let rows = unified_l3_rows();
    let judged = unified_l3_judged(&rows, "abc");
    let mut old =
        String::from("| ID | Claim | Code | Verdict | Commit |\n| --- | --- | --- | --- | --- |\n");
    for row in &rows {
        old.push_str(&format!(
            "| {} | {} | {} | PASS | abc |\n",
            row.id,
            l3_cell_text(&row.claim),
            l3_cell_text(&row.code)
        ));
    }
    assert!(unified_l3_needing(&rows, &[], &judged).is_empty());
    assert_eq!(unified_l3_needing(&rows, &[], &old), ["C1", "C2", "C3"]);
}

#[test]
fn unified_l3_table_is_read_back_from_the_managed_review_block() {
    let rows = unified_l3_rows();
    let table = unified_l3_judged(&rows, "abc");
    let payload = format!(
            "### Finalize Review 2026-12-01\n\n| Requirement | L1 | L2 | L3 | L4 |\n| --- | --- | --- | --- | --- |\n| R1 | pass | pass | pass | pass |\n\n{table}"
        );
    let prompt = "## Review Results\n\n## Debug Log\n";
    let written = render_finalize_review_writeback(prompt.as_bytes(), payload.as_bytes()).unwrap();
    let written = String::from_utf8(written).unwrap();
    assert!(unified_l3_needing(&rows, &[], &written).is_empty());
}
