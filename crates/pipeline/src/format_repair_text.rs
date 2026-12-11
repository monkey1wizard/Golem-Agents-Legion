//! The pure text helpers of the format repair: the derived payload candidate, the custody scope
//! and dirty-entry filter, the Deviation row insertion and the NUL path list. They hold text and
//! bytes only.

use crate::repair_catalog::{format_disposition_line, supported, RepairId, RepairSupport};
use std::path::Path;

/// The operation-custody scope that entry recovery holds for an execution
/// prompt, or `None` when the path is not an execution prompt.
pub fn custody_scope_of(prompt: &Path) -> Option<String> {
    let scope = prompt.file_name()?.to_str()?.strip_suffix(".prompt.md")?;
    (!scope.is_empty()
        && scope
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    .then(|| scope.to_owned())
}

/// Porcelain status lines that make a checkout dirty. Only untracked files of
/// the held scope's custody are skipped: files under
/// `.dev/pipeline/<scope>/.operation-custody/` and the file
/// `.dev/pipeline/<scope>/.operation-custody.lock`. Every other entry,
/// including a tracked change to those paths, still counts.
pub fn dirty_entries_outside_custody<'a>(porcelain: &'a str, scope: Option<&str>) -> Vec<&'a str> {
    let base = scope.map(|scope| format!(".dev/pipeline/{scope}/.operation-custody"));
    porcelain
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter(|line| {
            let (Some(base), Some(path)) = (base.as_deref(), line.strip_prefix("?? ")) else {
                return true;
            };
            let custody_file = path
                .strip_prefix(base)
                .is_some_and(|rest| rest == ".lock" || (rest.starts_with('/') && rest.len() > 1));
            !custody_file
        })
        .collect()
}

/// Supported pairings the receipt actually nominated for this repair, gate,
/// mode and exact target, in table order.
pub fn declared_supports(
    receipt: &str,
    id: &RepairId,
    gate: &str,
    mode: &str,
    target: &str,
) -> Vec<&'static RepairSupport> {
    supported(gate, mode)
        .filter(|support| support.repair == id.name())
        .filter(|support| {
            let line = format_disposition_line(support.check, support.repair, target);
            receipt.lines().any(|candidate| candidate == line)
        })
        .collect()
}

pub fn insert_deviation_row(text: &str, row: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let heading = lines
        .iter()
        .position(|line| line.trim_end_matches(['\r', '\n']) == "### Deviations")
        .ok_or("planning repair requires the Deviation table")?;
    let header = (heading + 1..lines.len())
        .find(|index| lines[*index].contains("| Step | Plan Said | Actually Did | Why |"))
        .ok_or("planning repair Deviation table has no canonical header")?;
    let separator = header + 1;
    if separator >= lines.len() || !lines[separator].trim_start().starts_with("| ---") {
        return Err("planning repair Deviation table has no separator".into());
    }
    let mut output = String::with_capacity(text.len() + row.len());
    for (index, line) in lines.iter().enumerate() {
        output.push_str(line);
        if index == separator {
            output.push_str(row);
        }
    }
    Ok(output)
}

pub fn nul_paths(bytes: &[u8]) -> Result<Vec<String>, String> {
    if bytes.last().is_some_and(|byte| *byte != 0) {
        return Err("Git returned a malformed NUL-delimited path list".into());
    }
    let mut paths = bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            String::from_utf8(path.to_vec())
                .map_err(|_| "repair path is not valid UTF-8".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    paths.sort_unstable();
    Ok(paths)
}

/// Why `RepairInvocation::candidate` refused a payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairCandidateError {
    /// The two-round format repair budget is used up.
    RoundsExhausted,
    /// The payload has no unique lossless candidate.
    Format(String),
}

impl std::fmt::Display for RepairCandidateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RoundsExhausted => formatter.write_str("format repair round limit exceeded"),
            Self::Format(message) => formatter.write_str(message),
        }
    }
}

impl From<RepairCandidateError> for String {
    fn from(error: RepairCandidateError) -> Self {
        error.to_string()
    }
}

/// Purely derive a lossless candidate from immutable receipt or snapshot bytes.
pub fn derived_payload_candidate(original: &[u8]) -> Result<(Vec<u8>, Option<String>), String> {
    let mut candidate = original.to_vec();
    let mut repair_id = Vec::new();
    if candidate.starts_with(&[0xef, 0xbb, 0xbf]) {
        candidate.drain(..3);
        repair_id.push("leading-bom");
    }
    let text = std::str::from_utf8(&candidate).map_err(|_| "derived payload is not UTF-8")?;
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    fn marker_text(line: &str) -> &str {
        line.trim_end_matches(['\r', '\n']).trim_start()
    }
    let pairs: Vec<_> = lines
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| {
            marker_text(pair[0]).starts_with("Command:")
                && marker_text(pair[1]).starts_with("Result:")
        })
        .map(|(i, _)| i)
        .collect();
    let markers = lines
        .iter()
        .filter(|line| marker_text(line).starts_with("Evidence:"))
        .count();
    let command_or_result = lines.iter().any(|line| {
        let line = marker_text(line);
        line.starts_with("Command:") || line.starts_with("Result:")
    });
    if pairs.len() == 1 && markers == 0 {
        let result_line = lines[pairs[0] + 1];
        let insert_at = lines
            .iter()
            .take(pairs[0] + 2)
            .map(|line| line.len())
            .sum::<usize>();
        let newline = if result_line.ends_with("\r\n") {
            b"\r\n".as_slice()
        } else {
            b"\n".as_slice()
        };
        let needs_separator = !result_line.ends_with('\n');
        let mut inserted = Vec::with_capacity(candidate.len() + 12);
        inserted.extend_from_slice(&candidate[..insert_at]);
        if needs_separator {
            inserted.extend_from_slice(newline);
        }
        inserted.extend_from_slice(b"Evidence:");
        inserted.extend_from_slice(newline);
        inserted.extend_from_slice(&candidate[insert_at..]);
        candidate = inserted;
        repair_id.push("evidence-marker");
    } else if pairs.len() > 1 || markers > 1 || (command_or_result && pairs.is_empty()) {
        return Err("derived payload evidence markers are ambiguous".into());
    }
    if repair_id.is_empty() {
        return Ok((candidate, None));
    }
    let repair_id = repair_id.join("+");
    Ok((candidate, Some(repair_id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custody_exclusion_skips_only_untracked_files_of_the_held_scope() {
        let porcelain = "?? .dev/pipeline/s/.operation-custody/owner\n\
                 ?? .dev/pipeline/s/.operation-custody.lock\n\
                 ?? .dev/pipeline/s/.operation-custody-other\n\
                 ?? .dev/pipeline/t/.operation-custody/owner\n\
                 ?? untracked-custody.txt\n\
                 M  .dev/pipeline/s/.operation-custody/owner\n";
        assert_eq!(
            dirty_entries_outside_custody(porcelain, Some("s")),
            vec![
                "?? .dev/pipeline/s/.operation-custody-other",
                "?? .dev/pipeline/t/.operation-custody/owner",
                "?? untracked-custody.txt",
                "M  .dev/pipeline/s/.operation-custody/owner",
            ]
        );
        assert_eq!(dirty_entries_outside_custody(porcelain, None).len(), 6);
        assert_eq!(
            custody_scope_of(Path::new("a/b/entry.prompt.md")).as_deref(),
            Some("entry")
        );
        assert_eq!(custody_scope_of(Path::new("a/b/entry.md")), None);
    }

    #[test]
    fn a_nul_delimited_path_list_is_sorted_and_must_end_with_a_nul() {
        assert_eq!(
            nul_paths(b"b.rs\0a.rs\0").expect("paths"),
            ["a.rs".to_owned(), "b.rs".to_owned()]
        );
        assert!(nul_paths(b"a.rs").is_err());
        assert!(nul_paths(b"\xff\0").is_err());
    }

    #[test]
    fn a_deviation_row_goes_below_the_table_separator() {
        let text = "### Deviations\n\n| Step | Plan Said | Actually Did | Why |\n| --- | --- | --- | --- |\n| 1 | a | b | c |\n";
        let output = insert_deviation_row(text, "| 2 | d | e | f |\n").expect("row");
        assert!(output.contains("| --- | --- | --- | --- |\n| 2 | d | e | f |\n| 1 |"));
        assert!(insert_deviation_row("no table\n", "| row |\n").is_err());
    }

    #[test]
    fn a_derived_payload_candidate_strips_a_bom_and_adds_the_missing_evidence_marker() {
        let (bytes, id) =
            derived_payload_candidate(b"\xef\xbb\xbfCommand: cargo test\r\nResult: PASS\r\n")
                .expect("candidate");
        assert_eq!(id.as_deref(), Some("leading-bom+evidence-marker"));
        assert_eq!(
            bytes,
            b"Command: cargo test\r\nResult: PASS\r\nEvidence:\r\n"
        );
        assert_eq!(
            derived_payload_candidate(b"Command: a\nResult: PASS\nEvidence: x\n")
                .expect("candidate")
                .1,
            None
        );
    }
}
