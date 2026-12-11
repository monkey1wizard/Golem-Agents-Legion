//! The pure judgments of a finalize review: the independence rule, the managed review block, the
//! claims verdict table and the landing approval. They read text only.

use crate::receipt::split_md_row;

/// Value the `Review Independence:` line must carry on a dispatched review.
pub const DISPATCHED_REVIEW_INDEPENDENCE: &str = "full";

/// Retired value that no review may carry any longer.
pub const RETIRED_SAME_RUNTIME_INDEPENDENCE: &str = "DEGRADED_SAME_RUNTIME";

/// How strictly the single `Review Independence:` line is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewIndependenceRule {
    /// Hygiene mode: any value passes except the retired `DEGRADED_SAME_RUNTIME`.
    Any,
    /// A dispatched review must carry exactly [`DISPATCHED_REVIEW_INDEPENDENCE`].
    MustBeFull,
    /// A host-subagent review must carry its exact degraded independence marker.
    MustBeHostSubagent,
}

/// True when every cell in a split row is a markdown separator cell
/// (`-`/`:`). Sibling of `finalize_hygiene::is_separator_row`, kept local
/// because that one is private to its own module.
pub fn is_separator_md_row(line: &str) -> bool {
    let cells = split_md_row(line);
    !cells.is_empty()
        && cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':'))
}

/// True when `content` defines a function `name` that carries a test attribute.
pub fn review_claims_defines_test(content: &str, name: &str) -> bool {
    let keyword = ["fn", name].join(" ");
    let mut attributed = false;
    for line in content.lines().map(str::trim) {
        if line.starts_with("#[") && line.contains("test") {
            attributed = true;
        }
        let defines = line.match_indices(&keyword).any(|(at, found)| {
            let before = line[..at].chars().next_back();
            let after = line[at + found.len()..].trim_start().chars().next();
            before.is_none_or(|ch| ch.is_whitespace() || ch == ']')
                && matches!(after, Some('(' | '<'))
        });
        if defines && attributed {
            return true;
        }
        if !(line.is_empty() || line.starts_with("#[") || line.starts_with("//")) {
            attributed = false;
        }
    }
    false
}

/// The text of the managed review block, up to the next heading.
pub fn finalize_review_block(text: &str) -> Vec<&str> {
    text.lines()
        .skip_while(|line| !line.starts_with("### Finalize Review "))
        .skip(1)
        .take_while(|line| !line.starts_with("## ") && !line.starts_with("### "))
        .collect()
}

/// The header of the table with the verdict of every claims row, which the binary writes.
pub const REVIEW_CLAIMS_COLUMNS: [&str; 6] = ["ID", "Claim", "Code", "Proof", "Verdict", "Commit"];

/// The header of the table that a dispatched reviewer returns.
pub const REVIEW_VERDICT_COLUMNS: [&str; 3] = ["ID", "Verdict", "Commit"];

/// The ID and verdict of each row of a claims verdict table, and the lines that it covers.
pub type ReviewClaimsTable = (Vec<(String, String)>, std::ops::Range<usize>);

/// The first claims verdict table of `lines`. A claim cell can hold a `|`, so the verdict is
/// read from the end of its row.
pub fn review_claims_table(lines: &[&str]) -> Option<ReviewClaimsTable> {
    let start = lines
        .iter()
        .position(|line| split_md_row(line) == REVIEW_CLAIMS_COLUMNS)?;
    let mut rows = Vec::new();
    let mut end = start + 1;
    while let Some(line) = lines.get(end).map(|line| line.trim()) {
        if !line.starts_with('|') {
            break;
        }
        end += 1;
        if is_separator_md_row(line) {
            continue;
        }
        let inner = line.strip_prefix('|').unwrap_or(line);
        let inner = inner.strip_suffix('|').unwrap_or(inner);
        let id = inner.split('|').next().unwrap_or_default().trim();
        let verdict = inner.rsplit('|').nth(1).unwrap_or_default().trim();
        rows.push((id.to_owned(), verdict.to_owned()));
    }
    Some((rows, start..end))
}

/// A review approves landing when it has no `FAIL` cell, no blocking finding and no claims row
/// without a `PASS` verdict.
pub fn review_approves_landing(review: &str) -> bool {
    let mut block = finalize_review_block(review);
    if let Some((rows, covered)) = review_claims_table(&block) {
        if rows.iter().any(|(_, verdict)| verdict != "PASS") {
            return false;
        }
        // The claim cells quote documents, so no phrase of them is a finding.
        block.drain(covered);
    }
    !block.iter().any(|line| {
        let plain = line.replace(['*', '`'], "").to_ascii_lowercase();
        plain.contains("blocking: yes")
            || (plain.trim_start().starts_with('|') && plain.contains("| fail — "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REVIEW: &str = "## Review Results\n\n### Finalize Review r1\n\n\
| ID | Claim | Code | Proof | Verdict | Commit |\n| --- | --- | --- | --- | --- | --- |\n\
| C1 | a \\| b | x | y | PASS | abc |\n| C2 | c | x | y | PASS | abc |\n\n## Next\n";

    #[test]
    fn the_review_block_stops_at_the_next_heading() {
        let block = finalize_review_block(REVIEW);
        assert!(block.iter().any(|line| line.contains("| C1 |")));
        assert!(!block.iter().any(|line| line.contains("## Next")));
    }

    #[test]
    fn the_claims_table_reads_the_verdict_from_the_end_of_each_row() {
        let block = finalize_review_block(REVIEW);
        let (rows, _) = review_claims_table(&block).expect("table");
        assert_eq!(
            rows,
            [
                ("C1".to_owned(), "PASS".to_owned()),
                ("C2".to_owned(), "PASS".to_owned())
            ]
        );
    }

    #[test]
    fn a_review_approves_landing_only_without_failed_rows_or_blocking_findings() {
        assert!(review_approves_landing(REVIEW));
        let failed = REVIEW.replace("| C2 | c | x | y | PASS", "| C2 | c | x | y | FAIL");
        assert!(!review_approves_landing(&failed));
        let blocked = REVIEW.replace(
            "## Next",
            "- FINDING-001 (HIGH, blocking: yes): broken.\n\n## Next",
        );
        assert!(!review_approves_landing(&blocked));
    }

    #[test]
    fn a_test_attribute_must_precede_the_defined_function() {
        assert!(review_claims_defines_test(
            "#[test]\nfn works() {}\n",
            "works"
        ));
        assert!(!review_claims_defines_test("fn works() {}\n", "works"));
    }

    #[test]
    fn a_separator_row_holds_only_dashes_and_colons() {
        assert!(is_separator_md_row("| --- | :-: |"));
        assert!(!is_separator_md_row("| a | --- |"));
    }
}
