//! The claims table of one plan and its three mechanical checks.
//!
//! A claims table is the first Markdown table whose header is `ID`, `Document`,
//! `Claim`, `Code`, `Proof` in that order. `Document` is `path:start-end` with
//! one-based line numbers. `Proof` is `test: <package> <case>` or
//! `rationale: <reason>`.
//!
//! This module does no I/O. The caller supplies document contents, changed line
//! numbers and proof results.

use std::collections::{BTreeMap, BTreeSet};

const CLAIM_COLUMNS: [&str; 5] = ["ID", "Document", "Claim", "Code", "Proof"];

/// A one-based, inclusive line range of one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentRange {
    pub path: String,
    pub start: usize,
    pub end: usize,
}

/// The proof cell of one claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimProof {
    Test {
        package: String,
        case: String,
    },
    /// `test:` with neither a package nor a case.
    MissingReference,
    /// `rationale:` with its reason, which may be empty.
    Rationale(String),
}

/// One well-formed row of the claims table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRow {
    pub id: String,
    pub document: DocumentRange,
    pub claim: String,
    pub code: String,
    pub proof: ClaimProof,
}

/// Everything read from a claims table: the well-formed rows and every parse error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimScan {
    pub rows: Vec<ClaimRow>,
    pub errors: Vec<String>,
}

/// What the caller knows about one cited test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofOutcome {
    /// Passed in this run.
    Ran,
    /// An earlier pass is still valid.
    Reused,
    Failed,
    /// No such test exists.
    Missing,
}

/// The proof result of one row that cites a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimResult {
    pub id: String,
    pub outcome: ProofOutcome,
}

/// Every proof result and every failure of one check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimsReport {
    pub results: Vec<ClaimResult>,
    /// Parse errors first, then location, proof and coverage failures.
    pub failures: Vec<String>,
}

/// Read the claims table, failing with every parse error when there is any.
pub fn parse_claims(text: &str) -> Result<Vec<ClaimRow>, Vec<String>> {
    let scan = scan_claims(text);
    if scan.errors.is_empty() {
        Ok(scan.rows)
    } else {
        Err(scan.errors)
    }
}

/// Read the claims table, keeping the well-formed rows beside the parse errors.
pub fn scan_claims(text: &str) -> ClaimScan {
    let mut scan = ClaimScan::default();
    let mut seen = BTreeSet::new();
    let mut in_table = false;
    let mut found = false;
    let mut fence = None;
    for (index, line) in text.lines().enumerate() {
        if claim_fence_step(&mut fence, line) || fence.is_some() {
            if found {
                break;
            }
            continue;
        }
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            if in_table {
                break;
            }
            continue;
        }
        let cells = split_claim_cells(trimmed);
        if !in_table {
            in_table = cells == CLAIM_COLUMNS;
            found = in_table;
            continue;
        }
        if claim_separator_line(trimmed) {
            continue;
        }
        let number = index + 1;
        if cells.len() != CLAIM_COLUMNS.len() {
            scan.errors.push(format!(
                "line {number}: expected {} cells, found {}",
                CLAIM_COLUMNS.len(),
                cells.len()
            ));
            continue;
        }
        if !cells[0].is_empty() && !seen.insert(cells[0].clone()) {
            scan.errors
                .push(format!("line {number}: duplicate ID `{}`", cells[0]));
        }
        match parse_claim_cells(number, &cells) {
            Ok(row) => scan.rows.push(row),
            Err(errors) => scan.errors.extend(errors),
        }
    }
    if !found {
        scan.errors.push(format!(
            "no claims table with the header {}",
            CLAIM_COLUMNS.join(", ")
        ));
    }
    scan
}

/// Run the location, proof and coverage checks and list every failure at once.
///
/// `documents` maps a repository path to its content. `changed_lines` maps a
/// repository path to its new or changed one-based line numbers. `proof` is
/// called with the package and case of each row that cites a test.
pub fn check_claims(
    rows: &ClaimScan,
    documents: &BTreeMap<String, String>,
    changed_lines: &BTreeMap<String, BTreeSet<usize>>,
    mut proof: impl FnMut(&str, &str) -> ProofOutcome,
) -> ClaimsReport {
    let mut report = ClaimsReport {
        results: Vec::new(),
        failures: rows.errors.clone(),
    };
    for row in &rows.rows {
        let range = &row.document;
        let place = format!("{}:{}-{}", range.path, range.start, range.end);
        match documents.get(&range.path) {
            None => report.failures.push(format!(
                "{}: no content for document `{}`",
                row.id, range.path
            )),
            Some(content) => {
                let lines: Vec<&str> = content.lines().collect();
                let held = lines.get(range.start - 1..range.end).is_some_and(|span| {
                    collapse_claim_spaces(&span.join(" "))
                        .contains(&collapse_claim_spaces(&row.claim))
                });
                if !held {
                    report
                        .failures
                        .push(format!("{}: Claim text is not in {place}", row.id));
                }
            }
        }
        match &row.proof {
            ClaimProof::Rationale(reason) => {
                if reason.is_empty() {
                    report.failures.push(format!("{}: empty rationale", row.id));
                }
            }
            ClaimProof::MissingReference => report
                .failures
                .push(format!("{}: missing test reference", row.id)),
            ClaimProof::Test { package, case } => {
                let outcome = proof(package, case);
                let problem = match outcome {
                    ProofOutcome::Ran | ProofOutcome::Reused => None,
                    ProofOutcome::Failed => Some("failed test"),
                    ProofOutcome::Missing => Some("nonexistent test"),
                };
                if let Some(problem) = problem {
                    report
                        .failures
                        .push(format!("{}: {problem} `{package} {case}`", row.id));
                }
                report.results.push(ClaimResult {
                    id: row.id.clone(),
                    outcome,
                });
            }
        }
    }
    for (path, numbers) in changed_lines {
        if !claim_coverage_applies(path) {
            continue;
        }
        let Some(content) = documents.get(path) else {
            report
                .failures
                .push(format!("{path}: no content for a changed document"));
            continue;
        };
        let required = claim_required_lines(content);
        let line_count = content.lines().count();
        for &number in numbers {
            let exempt = (1..=line_count).contains(&number) && !required.contains(&number);
            let registered = rows.rows.iter().any(|row| {
                row.document.path == *path
                    && (row.document.start..=row.document.end).contains(&number)
            });
            if !exempt && !registered {
                report
                    .failures
                    .push(format!("{path}:{number}: changed line is not registered"));
            }
        }
    }
    report
}

/// Cells of one table line. `\|` is a literal pipe inside a cell.
fn split_claim_cells(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = line.trim().chars().peekable();
    chars.next_if_eq(&'|');
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'|') => cell.extend(chars.next()),
            '|' => cells.push(std::mem::take(&mut cell).trim().to_string()),
            other => cell.push(other),
        }
    }
    if !cell.trim().is_empty() {
        cells.push(cell.trim().to_string());
    }
    cells
}

fn parse_claim_cells(number: usize, cells: &[String]) -> Result<ClaimRow, Vec<String>> {
    let mut errors: Vec<String> = CLAIM_COLUMNS
        .iter()
        .zip(cells)
        .filter(|(_, cell)| cell.is_empty())
        .map(|(column, _)| format!("line {number}: empty {column} cell"))
        .collect();
    let document = parse_claim_range(&cells[1]);
    if document.is_none() && !cells[1].is_empty() {
        errors.push(format!("line {number}: malformed Document `{}`", cells[1]));
    }
    let proof = parse_claim_proof(&cells[4]);
    if proof.is_none() && !cells[4].is_empty() {
        errors.push(format!("line {number}: unknown Proof form `{}`", cells[4]));
    }
    match (document, proof) {
        (Some(document), Some(proof)) if errors.is_empty() => Ok(ClaimRow {
            id: cells[0].clone(),
            document,
            claim: cells[2].clone(),
            code: cells[3].clone(),
            proof,
        }),
        _ => Err(errors),
    }
}

fn parse_claim_range(cell: &str) -> Option<DocumentRange> {
    let (path, span) = cell.rsplit_once(':')?;
    let (start, end) = span.split_once('-')?;
    let line_number = |text: &str| {
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse::<usize>().ok())
            .flatten()
    };
    let (start, end) = (line_number(start)?, line_number(end)?);
    (!path.is_empty() && start >= 1 && start <= end).then(|| DocumentRange {
        path: path.to_string(),
        start,
        end,
    })
}

fn parse_claim_proof(cell: &str) -> Option<ClaimProof> {
    if let Some(reason) = cell.strip_prefix("rationale:") {
        return Some(ClaimProof::Rationale(reason.trim().to_string()));
    }
    let tokens: Vec<&str> = cell.strip_prefix("test:")?.split_whitespace().collect();
    match tokens.as_slice() {
        [] => Some(ClaimProof::MissingReference),
        [package, case] => Some(ClaimProof::Test {
            package: package.to_string(),
            case: case.to_string(),
        }),
        _ => None,
    }
}

fn collapse_claim_spaces(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Coverage applies to `README.md` and to English Markdown files under `docs/`.
fn claim_coverage_applies(path: &str) -> bool {
    path == "README.md"
        || (path.starts_with("docs/") && !path.starts_with("docs/i18n/") && path.ends_with(".md"))
}

/// Advance the open code fence. Returns whether the line is a fence marker.
fn claim_fence_step(fence: &mut Option<(char, usize)>, line: &str) -> bool {
    let text = line.trim_start();
    let Some(mark) = text.chars().next().filter(|ch| matches!(ch, '`' | '~')) else {
        return false;
    };
    let length = text.chars().take_while(|ch| *ch == mark).count();
    if length < 3 {
        return false;
    }
    match *fence {
        None => {
            *fence = Some((mark, length));
            true
        }
        Some((open, minimum))
            if open == mark && length >= minimum && text[length..].trim().is_empty() =>
        {
            *fence = None;
            true
        }
        Some(_) => false,
    }
}

fn claim_separator_line(line: &str) -> bool {
    let cells = split_claim_cells(line);
    line.contains('|')
        && !cells.is_empty()
        && cells.iter().all(|cell| {
            let dashes = cell.strip_prefix(':').unwrap_or(cell);
            let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
            !dashes.is_empty() && dashes.chars().all(|ch| ch == '-')
        })
}

fn claim_heading_line(line: &str) -> bool {
    let text = line.trim_start();
    let level = text.chars().take_while(|ch| *ch == '#').count();
    (1..=6).contains(&level) && text[level..].chars().next().is_none_or(char::is_whitespace)
}

/// One-based numbers of the lines that need a claim row when they change.
///
/// Blank lines, code fence markers, and heading and table separator lines
/// outside a code block need none.
fn claim_required_lines(content: &str) -> BTreeSet<usize> {
    let mut fence = None;
    let mut required = BTreeSet::new();
    for (index, line) in content.lines().enumerate() {
        if claim_fence_step(&mut fence, line) || line.trim().is_empty() {
            continue;
        }
        if fence.is_none() && (claim_heading_line(line) || claim_separator_line(line)) {
            continue;
        }
        required.insert(index + 1);
    }
    required
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str =
        "| ID | Document | Claim | Code | Proof |\n| --- | :---: | --- | ---: | --- |\n";

    fn claims_table_text(rows: &[[&str; 3]]) -> String {
        let body: String = rows
            .iter()
            .map(|[id, document, proof]| {
                format!("| {id} | {document} | alpha claim | src/lib.rs:1 | {proof} |\n")
            })
            .collect();
        format!("# Claims\n\n{HEADER}{body}")
    }

    fn claims_documents(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(path, content)| (path.to_string(), content.to_string()))
            .collect()
    }

    fn claims_changed(entries: &[(&str, &[usize])]) -> BTreeMap<String, BTreeSet<usize>> {
        entries
            .iter()
            .map(|(path, numbers)| (path.to_string(), numbers.iter().copied().collect()))
            .collect()
    }

    fn claims_proof_stub(_package: &str, case: &str) -> ProofOutcome {
        match case {
            "ran" => ProofOutcome::Ran,
            "reused" => ProofOutcome::Reused,
            "failed" => ProofOutcome::Failed,
            _ => ProofOutcome::Missing,
        }
    }

    #[test]
    fn unified_claims_table_parses_the_first_matching_table() {
        let text = format!(
            "```text\n{HEADER}| X | docs/x.md:1-1 | no | no | test: p ran |\n```\n\n| ID | Other |\n| --- | --- |\n| A | B |\n\n{HEADER}| C1 | docs/a.md:2-3 | a \\| b | `lib` | test: pipeline m::tests::ran |\n| C2 | README.md:5-5 | why | none | rationale: design |\n\n{HEADER}| C3 | docs/b.md:1-1 | later | none | rationale: ignored |\n"
        );
        let rows = parse_claims(&text).expect("well-formed table");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].claim, "a | b");
        assert_eq!(
            rows[0].document,
            DocumentRange {
                path: "docs/a.md".to_string(),
                start: 2,
                end: 3
            }
        );
        assert_eq!(
            rows[0].proof,
            ClaimProof::Test {
                package: "pipeline".to_string(),
                case: "m::tests::ran".to_string()
            }
        );
        assert_eq!(rows[1].proof, ClaimProof::Rationale("design".to_string()));
    }

    #[test]
    fn unified_claims_table_refuses_a_text_without_the_table() {
        let errors = parse_claims("| ID | Claim | Document | Code | Proof |\n").unwrap_err();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("no claims table"), "{errors:?}");
        assert_eq!(parse_claims(HEADER), Ok(Vec::new()));
    }

    #[test]
    fn unified_claims_table_lists_every_malformed_cell_together() {
        let mut rows = vec![
            ["C1", "docs/a.md:1-1", "rationale: ok"],
            ["C1", "docs/a.md:1-1", "rationale: ok"],
            ["", "", ""],
        ];
        let documents = [
            "docs/a.md",
            "docs/a.md:5",
            "docs/a.md:0-1",
            "docs/a.md:3-2",
            "docs/a.md:1-x",
            "docs/a.md:+1-2",
            ":1-2",
        ];
        for (id, document) in ["D1", "D2", "D3", "D4", "D5", "D6", "D7"]
            .iter()
            .zip(documents)
        {
            rows.push([id, document, "rationale: ok"]);
        }
        let proofs = ["test: pipeline", "test: a b c", "manual", "rationale"];
        for (id, proof) in ["P1", "P2", "P3", "P4"].iter().zip(proofs) {
            rows.push([id, "docs/a.md:1-1", proof]);
        }
        let text = format!("{}| short |\n", claims_table_text(&rows));
        let errors = parse_claims(&text).unwrap_err();
        let joined = errors.join("\n");
        assert!(joined.contains("duplicate ID `C1`"), "{joined}");
        for column in ["ID", "Document", "Proof"] {
            assert!(joined.contains(&format!("empty {column} cell")), "{joined}");
        }
        for document in documents {
            assert!(
                joined.contains(&format!("malformed Document `{document}`")),
                "{joined}"
            );
        }
        for proof in proofs {
            assert!(
                joined.contains(&format!("unknown Proof form `{proof}`")),
                "{joined}"
            );
        }
        assert!(joined.contains("expected 5 cells, found 1"), "{joined}");
        assert_eq!(errors.len(), 1 + 3 + documents.len() + proofs.len() + 1);
        assert_eq!(scan_claims(&text).rows.len(), 2);
    }

    #[test]
    fn unified_claims_table_reports_all_ten_failures_in_one_report() {
        let text = claims_table_text(&[
            ["Outside", "docs/a.md:2-2", "test: pkg ran"],
            ["NoReference", "docs/a.md:1-1", "test:"],
            ["Nonexistent", "docs/a.md:1-1", "test: pkg gone"],
            ["Broken", "docs/a.md:1-1", "test: pkg failed"],
            ["NoReason", "docs/a.md:1-1", "rationale:  "],
            ["Twice", "docs/a.md:1-1", "rationale: ok"],
            ["Twice", "docs/a.md:1-1", "rationale: ok"],
            ["BadRange", "docs/a.md", "rationale: ok"],
            ["BadProof", "docs/a.md:1-1", "trust me"],
            ["Blank", "docs/a.md:1-1", ""],
        ]);
        let report = check_claims(
            &scan_claims(&text),
            &claims_documents(&[("docs/a.md", "alpha claim\nother\nunregistered\n")]),
            &claims_changed(&[("docs/a.md", &[1, 3])]),
            claims_proof_stub,
        );
        let expected = [
            "Outside: Claim text is not in docs/a.md:2-2",
            "docs/a.md:3: changed line is not registered",
            "NoReference: missing test reference",
            "Nonexistent: nonexistent test `pkg gone`",
            "Broken: failed test `pkg failed`",
            "NoReason: empty rationale",
            "duplicate ID `Twice`",
            "malformed Document `docs/a.md`",
            "unknown Proof form `trust me`",
            "empty Proof cell",
        ];
        for failure in expected {
            assert!(
                report.failures.iter().any(|line| line.contains(failure)),
                "{failure}: {:#?}",
                report.failures
            );
        }
        assert_eq!(report.failures.len(), expected.len(), "{report:#?}");
    }

    #[test]
    fn unified_claims_table_marks_run_now_and_reused_rows_apart() {
        let text = claims_table_text(&[
            ["Now", "docs/a.md:1-1", "test: pkg ran"],
            ["Before", "docs/a.md:1-1", "test: pkg reused"],
            ["Reason", "docs/a.md:1-1", "rationale: design"],
        ]);
        let mut asked = Vec::new();
        let report = check_claims(
            &scan_claims(&text),
            &claims_documents(&[("docs/a.md", "alpha claim\n")]),
            &BTreeMap::new(),
            |package, case| {
                asked.push(format!("{package} {case}"));
                claims_proof_stub(package, case)
            },
        );
        assert_eq!(report.failures, Vec::<String>::new());
        assert_eq!(asked, ["pkg ran", "pkg reused"]);
        assert_eq!(
            report.results,
            [
                ClaimResult {
                    id: "Now".to_string(),
                    outcome: ProofOutcome::Ran
                },
                ClaimResult {
                    id: "Before".to_string(),
                    outcome: ProofOutcome::Reused
                },
            ]
        );
    }

    #[test]
    fn unified_claims_table_location_joins_range_lines_and_keeps_markdown_marks() {
        let row = |id: &str, document: &str, claim: &str| {
            format!("| {id} | {document} | {claim} | none | rationale: ok |\n")
        };
        let text = format!(
            "{HEADER}{}{}{}{}",
            row("Wrapped", "docs/a.md:1-2", "the  `gal` command writes"),
            row("Unmarked", "docs/a.md:1-2", "the gal command writes"),
            row("Beyond", "docs/a.md:2-9", "writes"),
            row("Absent", "docs/gone.md:1-1", "writes"),
        );
        let report = check_claims(
            &scan_claims(&text),
            &claims_documents(&[("docs/a.md", "- the `gal`\n  command   writes\n")]),
            &BTreeMap::new(),
            claims_proof_stub,
        );
        assert_eq!(
            report.failures,
            [
                "Unmarked: Claim text is not in docs/a.md:1-2",
                "Beyond: Claim text is not in docs/a.md:2-9",
                "Absent: no content for document `docs/gone.md`",
            ]
        );
    }

    #[test]
    fn unified_claims_table_coverage_skips_only_the_exempt_lines() {
        let content =
            "# Title\n\n| A | B |\n| --- | :-: |\n```sh\n# comment\n~~~\n```\n###### Deep\n#tag\n";
        let numbers: Vec<usize> = (1..=10).collect();
        let report = check_claims(
            &scan_claims(HEADER),
            &claims_documents(&[("README.md", content)]),
            &claims_changed(&[("README.md", &numbers)]),
            claims_proof_stub,
        );
        let expected: Vec<String> = [3, 6, 7, 10]
            .iter()
            .map(|number| format!("README.md:{number}: changed line is not registered"))
            .collect();
        assert_eq!(report.failures, expected);
    }

    #[test]
    fn unified_claims_table_coverage_applies_to_english_markdown_only() {
        let report = check_claims(
            &scan_claims(HEADER),
            &claims_documents(&[("docs/guide/a.md", "text\n")]),
            &claims_changed(&[
                ("docs/guide/a.md", &[1, 7]),
                ("docs/i18n/ja/a.ja.md", &[1]),
                ("docs/structure/map.ndjson", &[1]),
                ("notes/a.md", &[1]),
                ("docs/unread.md", &[1]),
            ]),
            claims_proof_stub,
        );
        assert_eq!(
            report.failures,
            [
                "docs/guide/a.md:1: changed line is not registered",
                "docs/guide/a.md:7: changed line is not registered",
                "docs/unread.md: no content for a changed document",
            ]
        );
    }
}
