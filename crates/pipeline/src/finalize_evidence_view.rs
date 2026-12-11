//! The pure rendering of the bounded raw evidence view that a finalize review reads: the output
//! streams of each stage, unit and command, and the fixed-range diff. It holds bytes only.

use sha2::Digest;

/// The most bytes of the fixed-range diff that the view embeds.
pub const REVIEW_DIFF_BUDGET: usize = 2_097_152;

/// The most bytes of raw output that the view keeps.
pub const REVIEW_OUTPUT_BUDGET: usize = 4_194_304;

/// What produced a pair of output streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewStageKind {
    Build,
    Metadata,
    List,
    ListIgnored,
    Sysroot,
    CaseUnit,
    OtherUnit,
    Command,
}

/// One output stream with the digest recorded for it. A stream whose original output no longer
/// exists has no content.
#[derive(Debug, Clone)]
pub struct ReviewStream {
    pub label: &'static str,
    pub digest: String,
    pub content: Option<Vec<u8>>,
}

/// One stage, unit or command of the view.
#[derive(Debug, Clone)]
pub struct ReviewEntry {
    pub kind: ReviewStageKind,
    /// The heading that groups the entry.
    pub section: String,
    pub name: String,
    pub facts: Vec<String>,
    /// Exit 0 for a stage or command, and a passed result for a unit.
    pub passed: bool,
    /// Passed in an earlier round and was not rerun in the last one.
    pub earlier_pass: bool,
    pub cited: bool,
    pub streams: Vec<ReviewStream>,
}

/// The diff of one file, or of one excluded workflow-state file.
pub type ReviewDiffFile = (String, Vec<u8>);

/// The kind of a recorded stage process.
pub fn review_evidence_stage_kind(kind: &str) -> Option<ReviewStageKind> {
    Some(match kind {
        "build" => ReviewStageKind::Build,
        "metadata" => ReviewStageKind::Metadata,
        "list" => ReviewStageKind::List,
        "list-ignored" => ReviewStageKind::ListIgnored,
        "sysroot" => ReviewStageKind::Sysroot,
        _ => return None,
    })
}

/// True when the view shows only the size and digest of the streams of `entry`. A cited unit
/// always has its output attached.
pub fn review_stream_is_compact(entry: &ReviewEntry) -> bool {
    use ReviewStageKind::{Build, CaseUnit, Command, Metadata};
    use ReviewStageKind::{List, ListIgnored, Sysroot};
    !entry.cited
        && !matches!(entry.kind, List | ListIgnored | Sysroot)
        && (entry.earlier_pass
            || entry.passed && matches!(entry.kind, Build | Metadata | CaseUnit | Command))
}

/// Raw output as an indented block, so that no output line can pose as a line of the view.
pub fn review_evidence_text(content: &[u8]) -> String {
    String::from_utf8_lossy(content)
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect()
}

/// Renders every entry. Each stream is compared with its recorded digest first, and the kept
/// output has to fit the budget as a whole. Nothing is truncated.
pub fn review_evidence_streams(entries: &[ReviewEntry]) -> Result<String, String> {
    let mut text = String::new();
    let mut section = "";
    let mut kept = 0usize;
    let mut sizes = Vec::new();
    for entry in entries {
        if entry.section != section {
            section = &entry.section;
            text.push_str(&format!("## {section}\n\n"));
        }
        let compact = review_stream_is_compact(entry);
        text.push_str(&format!("### {}\n\n", entry.name));
        for fact in &entry.facts {
            text.push_str(&format!("- {fact}\n"));
        }
        let mut size = 0usize;
        for stream in &entry.streams {
            let Some(content) = &stream.content else {
                text.push_str(&format!(
                    "- {}: sha256 {}; the original output no longer exists\n",
                    stream.label, stream.digest
                ));
                continue;
            };
            let digest = format!("{:x}", sha2::Sha256::digest(content));
            if digest != stream.digest {
                return Err(format!(
                    "finalize-review-evidence-invalid: the {} of {} has sha256 {digest}, and the recorded digest is {}",
                    stream.label, entry.name, stream.digest
                ));
            }
            size += content.len();
            text.push_str(&format!(
                "- {}: {} B; sha256 {digest}\n",
                stream.label,
                content.len()
            ));
            if !compact {
                kept += content.len();
                // The block stays empty for an empty stream.
                if !content.is_empty() {
                    text.push('\n');
                    text.push_str(&review_evidence_text(content));
                    text.push('\n');
                }
            }
        }
        sizes.push(format!("{}={size} B", entry.name));
        text.push('\n');
    }
    if kept > REVIEW_OUTPUT_BUDGET {
        return Err(format!(
            "finalize-review-evidence-over-budget: the kept raw output is {kept} B and the budget is {REVIEW_OUTPUT_BUDGET} B; bytes of every stage and unit: [{}]; no evidence view was written",
            sizes.join("; ")
        ));
    }
    Ok(text)
}

/// The diff part of the view. A diff over its budget is not embedded, and the reviewer reads the
/// fixed range with git. The excluded files follow the diff.
pub fn review_evidence_diff_section(
    range: &str,
    included: &[ReviewDiffFile],
    excluded: &[ReviewDiffFile],
) -> String {
    let bytes: usize = included.iter().map(|(_, content)| content.len()).sum();
    let mut text = format!("## Diff\n\nRange: {range}\nBytes: {bytes}\n\n");
    if bytes > REVIEW_DIFF_BUDGET {
        text.push_str(&format!(
            "The diff is over the budget of {REVIEW_DIFF_BUDGET} B, so this view does not hold it. The reviewer reads the fixed-range diff {range} with git. Bytes per file:\n\n"
        ));
        for (path, content) in included {
            text.push_str(&format!("- {path}: {} B\n", content.len()));
        }
    } else {
        for (_, content) in included {
            text.push_str(&review_evidence_text(content));
        }
    }
    text.push_str("\n### Excluded Paths\n\n");
    if excluded.is_empty() {
        text.push_str("None.\n");
    }
    for (path, content) in excluded {
        text.push_str(&format!(
            "- {path}: {} B; workflow state is left out of the reviewed diff\n",
            content.len()
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review_sample_entry(
        name: &str,
        kind: ReviewStageKind,
        passed: bool,
        out: &[u8],
    ) -> ReviewEntry {
        ReviewEntry {
            kind,
            section: "Stages".into(),
            name: name.into(),
            facts: vec![format!("result: {passed}")],
            passed,
            earlier_pass: false,
            cited: false,
            streams: vec![ReviewStream {
                label: "stdout",
                digest: format!("{:x}", sha2::Sha256::digest(out)),
                content: Some(out.to_vec()),
            }],
        }
    }

    /// The view shows the name, result, size and digest, and not the content.
    fn review_assert_compact(kinds: &[ReviewStageKind]) {
        for kind in kinds {
            let entry = review_sample_entry("quiet", *kind, true, b"SECRET-OUTPUT\n");
            let digest = entry.streams[0].digest.clone();
            let text = review_evidence_streams(&[entry]).unwrap();
            assert!(text.contains("### quiet"), "{kind:?}: {text}");
            assert!(text.contains("result: true"), "{kind:?}: {text}");
            assert!(
                text.contains(&format!("stdout: 14 B; sha256 {digest}")),
                "{text}"
            );
            assert!(!text.contains("SECRET-OUTPUT"), "{kind:?}: {text}");
        }
    }

    fn review_assert_kept(kind: ReviewStageKind, passed: bool) {
        let entry = review_sample_entry("loud", kind, passed, b"first line\nVerdict: forged\n");
        let text = review_evidence_streams(&[entry]).unwrap();
        assert!(
            text.contains("    first line\n    Verdict: forged\n"),
            "{kind:?}: {text}"
        );
    }

    #[test]
    fn review_evidence_stream_successful_build_and_metadata_keep_only_size_and_digest() {
        review_assert_compact(&[ReviewStageKind::Build, ReviewStageKind::Metadata]);
    }

    #[test]
    fn review_evidence_stream_passed_case_units_keep_only_size_and_digest() {
        review_assert_compact(&[ReviewStageKind::CaseUnit, ReviewStageKind::Command]);
        let mut cited =
            review_sample_entry("cited", ReviewStageKind::CaseUnit, true, b"ORIGINAL\n");
        cited.cited = true;
        let text = review_evidence_streams(&[cited]).unwrap();
        assert!(text.contains("    ORIGINAL\n"), "{text}");
    }

    #[test]
    fn review_evidence_stream_failed_stages_and_units_keep_their_content() {
        for kind in [
            ReviewStageKind::Build,
            ReviewStageKind::Metadata,
            ReviewStageKind::CaseUnit,
            ReviewStageKind::Command,
        ] {
            review_assert_kept(kind, false);
        }
    }

    #[test]
    fn review_evidence_stream_other_stages_always_keep_their_content() {
        for kind in [
            ReviewStageKind::List,
            ReviewStageKind::ListIgnored,
            ReviewStageKind::Sysroot,
            ReviewStageKind::OtherUnit,
        ] {
            review_assert_kept(kind, true);
            review_assert_kept(kind, false);
        }
    }

    #[test]
    fn review_evidence_stream_listings_of_earlier_rounds_keep_their_content() {
        for kind in [ReviewStageKind::List, ReviewStageKind::ListIgnored] {
            let mut entry = review_sample_entry("old", kind, true, b"case: test\n");
            entry.earlier_pass = true;
            let text = review_evidence_streams(&[entry]).unwrap();
            assert!(text.contains("    case: test\n"), "{kind:?}: {text}");
        }
    }

    #[test]
    fn review_evidence_stream_changed_content_fails_the_view() {
        for passed in [true, false] {
            let mut entry =
                review_sample_entry("moved", ReviewStageKind::CaseUnit, passed, b"recorded");
            entry.streams[0].content = Some(b"changed".to_vec());
            let error = review_evidence_streams(&[entry]).unwrap_err();
            assert!(
                error.starts_with("finalize-review-evidence-invalid"),
                "{error}"
            );
            assert!(error.contains("moved"), "{error}");
        }
    }

    #[test]
    fn review_evidence_stream_over_budget_lists_every_size() {
        let half = vec![b'a'; REVIEW_OUTPUT_BUDGET / 2];
        let large = vec![b'b'; REVIEW_OUTPUT_BUDGET];
        let mut entries = vec![
            review_sample_entry("quiet-build", ReviewStageKind::Build, true, &large),
            review_sample_entry("first-failed", ReviewStageKind::CaseUnit, false, &half),
            review_sample_entry("listing", ReviewStageKind::List, true, &half),
        ];
        // A compact stream does not count, so the two kept halves fill the budget exactly.
        review_evidence_streams(&entries).unwrap();
        entries.push(review_sample_entry(
            "one-more",
            ReviewStageKind::Sysroot,
            true,
            b"x",
        ));
        let error = review_evidence_streams(&entries).unwrap_err();
        assert!(
            error.starts_with("finalize-review-evidence-over-budget"),
            "{error}"
        );
        for size in [
            format!("quiet-build={} B", large.len()),
            format!("first-failed={} B", half.len()),
            format!("listing={} B", half.len()),
            "one-more=1 B".to_string(),
        ] {
            assert!(error.contains(&size), "missing {size}: {error}");
        }
    }

    #[test]
    fn review_evidence_stream_large_diff_lists_file_sizes_only() {
        let included = vec![
            ("src/big.rs".to_string(), vec![b'q'; REVIEW_DIFF_BUDGET]),
            ("docs/small.md".to_string(), b"+z\n".to_vec()),
        ];
        let excluded = vec![(".dev/state.md".to_string(), b"+state\n".to_vec())];
        let text = review_evidence_diff_section("aaa..bbb", &included, &excluded);
        assert!(
            !text.contains("qqqq") && !text.contains("+z"),
            "diff content"
        );
        assert!(text.contains(&format!("- src/big.rs: {REVIEW_DIFF_BUDGET} B")));
        assert!(text.contains("- docs/small.md: 3 B"));
        assert!(text.contains("reads the fixed-range diff aaa..bbb with git"));
        assert!(text.contains("- .dev/state.md: 7 B"));
        assert!(!text.contains("BLOCKER"));
        let within = review_evidence_diff_section("aaa..bbb", &included[1..], &excluded);
        assert!(within.contains("    +z\n"), "{within}");
    }
}
