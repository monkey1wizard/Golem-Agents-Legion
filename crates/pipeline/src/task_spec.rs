//! task_spec: port of `scripts/common/New-TaskSpec.ps1`.
//!
//! Assembles a compact, self-contained task spec from an execution prompt so a
//! secondary headless CLI has just enough context to act on one `T-NN` task
//! without reading the full codebase. The "small-context" upgrade is captured by
//! two behaviors, both ported here:
//! - multi-line task block extraction (the whole `T-NN` bullet incl. indented
//!   sub-bullets, up to the next top-level task), and
//! - per-task affected-file convergence (backtick-quoted paths named inside the
//!   task block, falling back to the full `## Files to Create or Modify` list).
//!
//! Extraction is pure (operates on the prompt text); git/clock/routing context is
//! passed in by the caller so the assembly stays deterministic and testable.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{report::CriterionBinding, PipelineError};
use claims_table::{ClaimProof, ClaimRow};
use thiserror::Error;

pub mod claims_table;

/// Closed top-level key set for TEST and AUDIT `Pipeline Evidence` objects.
pub const PIPELINE_EVIDENCE_KEYS: [&str; 12] = [
    "schema_version",
    "task_id",
    "repair_round",
    "attempt_id",
    "implement_fix_attempt_id",
    "prompt_sha256",
    "head_sha",
    "producer",
    "executor_terminal_state",
    "security_gate",
    "requires_out_of_allowlist_fix",
    "gates",
];

/// Closed key set for each gate in `Pipeline Evidence`.
pub const PIPELINE_GATE_KEYS: [&str; 5] = [
    "gate_id",
    "premise_id",
    "premise_text",
    "outcome",
    "findings",
];

/// Closed key set for each finding in `Pipeline Evidence`.
pub const PIPELINE_FINDING_KEYS: [&str; 5] =
    ["finding_id", "severity", "origin", "resolution", "evidence"];

/// Closed key set for each criterion result in TEST version 2.
pub const PIPELINE_CRITERION_RESULT_KEYS: [&str; 5] = [
    "tp_id",
    "criterion_id",
    "outcome",
    "binding_sha256",
    "evidence",
];

/// Evidence values bound by the dispatch that issued a TEST or AUDIT spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceBinding {
    pub attempt_id: String,
    pub prompt_sha256: String,
    pub head_sha: String,
    pub repair_round: u64,
    pub implement_fix_attempt_id: Option<String>,
    pub criterion_bindings: Vec<CriterionBinding>,
}

impl EvidenceBinding {
    /// Bind the dispatch identity and immutable criterion bindings.
    pub fn new_with_criteria(
        attempt_id: String,
        prompt_sha256: String,
        head_sha: String,
        repair_round: u64,
        implement_fix_attempt_id: Option<String>,
        criterion_bindings: Vec<CriterionBinding>,
    ) -> Self {
        Self {
            attempt_id,
            prompt_sha256,
            head_sha,
            repair_round,
            implement_fix_attempt_id,
            criterion_bindings,
        }
    }
}

/// Read a named field from a Markdown receipt line.
///
/// Leading whitespace and one list marker are ignored. The key may be plain or
/// bold, and must match the requested name exactly without regard to case.
pub fn receipt_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let line = line.trim_start();
    let line = line.strip_prefix("- ").unwrap_or(line).trim_start();
    let plain = format!("{key}:");
    let bold_colon_inside = format!("**{key}:**");
    let bold_colon_outside = format!("**{key}**:");
    for prefix in [&plain, &bold_colon_inside, &bold_colon_outside] {
        if line
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        {
            return Some(line[prefix.len()..].trim());
        }
    }
    None
}

/// Typed rejection of a TEST or AUDIT phase judgment.
///
/// `Format` means the receipt shape is unusable (missing, duplicated or
/// unknown judgment value). `Semantic` means a well-formed non-passing
/// judgment. `Display` prints the same message text either way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerdictError {
    Format(String),
    Semantic(String),
}

impl VerdictError {
    /// The message text, independent of the kind.
    pub fn verdict_message(&self) -> &str {
        match self {
            VerdictError::Format(message) | VerdictError::Semantic(message) => message,
        }
    }

    /// True when the receipt shape, not the judgment, was rejected.
    pub fn is_format(&self) -> bool {
        matches!(self, VerdictError::Format(_))
    }
}

impl std::fmt::Display for VerdictError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.verdict_message())
    }
}

impl std::error::Error for VerdictError {}

impl From<VerdictError> for String {
    fn from(error: VerdictError) -> Self {
        error.verdict_message().to_string()
    }
}

/// Accept exactly one TEST `Verdict` field whose value is `PASS`.
pub fn test_verdict(receipt: &str) -> Result<(), VerdictError> {
    let verdicts = receipt
        .lines()
        .filter_map(|line| receipt_field(line, "Verdict"))
        .collect::<Vec<_>>();
    match verdicts.as_slice() {
        [value] if value.eq_ignore_ascii_case("PASS") => Ok(()),
        [] => Err(VerdictError::Format("missing Verdict field".to_string())),
        [value] => {
            let message = format!("Verdict must be PASS, found {:?}", verdicts[0]);
            if value.eq_ignore_ascii_case("FAIL") || value.eq_ignore_ascii_case("BLOCKED") {
                Err(VerdictError::Semantic(message))
            } else {
                Err(VerdictError::Format(message))
            }
        }
        _ => Err(VerdictError::Format("duplicate Verdict fields".to_string())),
    }
}

/// Accept exactly one AUDIT marker and require it to be `CLEAR`.
pub fn audit_verdict(receipt: &str) -> Result<(), VerdictError> {
    let clear = "<!-- AUDIT_REVIEW: CLEAR -->";
    let open = "<!-- AUDIT_REVIEW: FINDINGS-OPEN -->";
    let clear_count = receipt.lines().filter(|line| line.trim() == clear).count();
    let open_count = receipt.lines().filter(|line| line.trim() == open).count();
    match (clear_count, open_count) {
        (1, 0) => Ok(()),
        (0, 1) => Err(VerdictError::Semantic(
            "AUDIT_REVIEW is FINDINGS-OPEN".to_string(),
        )),
        (0, 0) => Err(VerdictError::Format(
            "missing AUDIT_REVIEW marker".to_string(),
        )),
        _ => Err(VerdictError::Format(
            "AUDIT_REVIEW must contain exactly one marker".to_string(),
        )),
    }
}

/// The fixed input list of one AUDIT receipt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditScope {
    /// The files that the task changed, as repository-relative paths.
    pub files: Vec<String>,
    /// The runs of changed lines of English documents as `path:start-end`. It is `None` when the
    /// prompt does not declare `PROSE_AUDIT: required`.
    pub prose_ranges: Option<Vec<String>>,
}

const AUDIT_FILE_COLUMNS: [&str; 3] = ["File", "Verdict", "Note"];
const AUDIT_PROSE_COLUMNS: [&str; 3] = ["Lines", "Verdict", "Note"];

/// The verdict rows of the tables of `receipt` with the header `columns`, outside code fences.
/// A table is a run of lines that start with a pipe. The second value is every shape error.
fn audit_table_rows(receipt: &str, columns: &[&str; 3]) -> (Vec<(String, String)>, Vec<String>) {
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let mut tables = 0;
    let mut in_table = false;
    let mut in_fence = false;
    for line in receipt.lines() {
        if is_fence(line) {
            in_fence = !in_fence;
            in_table = false;
            continue;
        }
        let line = line.trim();
        if in_fence || !line.starts_with('|') {
            in_table = false;
            continue;
        }
        let cells = l3_table_cells(line);
        if !in_table {
            in_table = true;
            if cells == *columns {
                tables += 1;
            } else {
                // Another table. Its rows are no verdict.
                in_table = false;
                continue;
            }
            continue;
        }
        if cells
            .iter()
            .all(|cell| cell.chars().all(|ch| matches!(ch, '-' | ':')))
        {
            continue;
        }
        if !(2..=3).contains(&cells.len()) {
            errors.push(format!(
                "row {line:?} does not have the cells {}",
                columns.join(", ")
            ));
            continue;
        }
        let item = cells[0]
            .trim_matches('`')
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
        rows.push((item, cells[1].clone()));
    }
    if tables > 1 {
        errors.push(format!(
            "the receipt holds {tables} tables with the header {}",
            columns.join(" | ")
        ));
    }
    if tables == 0 {
        errors.push(format!(
            "the receipt has no table with the header {}",
            columns.join(" | ")
        ));
    }
    (rows, errors)
}

/// Compares the rows of one table with the expected items and lists every difference.
fn audit_table_problems(
    name: &str,
    rows: &[(String, String)],
    expected: &[String],
) -> (Vec<String>, bool) {
    let mut problems = Vec::new();
    let missing: Vec<&str> = expected
        .iter()
        .filter(|item| !rows.iter().any(|(row, _)| row == *item))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        problems.push(format!(
            "{name} has no verdict for [{}]",
            missing.join(", ")
        ));
    }
    let mut extra: Vec<&str> = Vec::new();
    let mut repeated: Vec<&str> = Vec::new();
    let mut invalid: Vec<String> = Vec::new();
    let mut failed = false;
    for (index, (item, verdict)) in rows.iter().enumerate() {
        if !expected.contains(item) && !extra.contains(&item.as_str()) {
            extra.push(item);
        }
        if rows[..index].iter().any(|(earlier, _)| earlier == item)
            && !repeated.contains(&item.as_str())
        {
            repeated.push(item);
        }
        match verdict.as_str() {
            "PASS" | "N/A" => {}
            "FAIL" => failed = true,
            other => invalid.push(format!("{item}: {other:?}")),
        }
    }
    if !extra.is_empty() {
        problems.push(format!(
            "{name} lists [{}] outside the scope",
            extra.join(", ")
        ));
    }
    if !repeated.is_empty() {
        problems.push(format!(
            "{name} lists [{}] more than once",
            repeated.join(", ")
        ));
    }
    if !invalid.is_empty() {
        problems.push(format!(
            "{name} has a Verdict that is not PASS, FAIL, or N/A for [{}]",
            invalid.join(", ")
        ));
    }
    (problems, failed)
}

/// Checks that an AUDIT receipt gives one verdict for every item of its fixed input. The file table
/// `| File | Verdict | Note |` covers `scope.files`. The table `| Lines | Verdict | Note |` covers
/// `scope.prose_ranges` when the prompt declares `PROSE_AUDIT: required` and a range exists. Every
/// difference is listed at once, and a `FAIL` verdict beside `<!-- AUDIT_REVIEW: CLEAR -->` is a
/// format error. Every failure is a format error. The check applies to a receipt when it is
/// placed, so a receipt that an earlier version placed is not checked again.
pub fn check_audit_scope(receipt: &str, scope: &AuditScope) -> Result<(), VerdictError> {
    let mut problems = Vec::new();
    let mut failed = Vec::new();
    let tables = [
        ("the file table", &AUDIT_FILE_COLUMNS, Some(&scope.files)),
        (
            "the prose-audit table",
            &AUDIT_PROSE_COLUMNS,
            scope.prose_ranges.as_ref(),
        ),
    ];
    for (name, columns, expected) in tables {
        let Some(expected) = expected.filter(|items| !items.is_empty()) else {
            continue;
        };
        let (rows, errors) = audit_table_rows(receipt, columns);
        problems.extend(errors.into_iter().map(|error| format!("{name}: {error}")));
        let (found, has_failure) = audit_table_problems(name, &rows, expected);
        problems.extend(found);
        if has_failure {
            failed.push(name);
        }
    }
    let clear = receipt
        .lines()
        .any(|line| line.trim() == "<!-- AUDIT_REVIEW: CLEAR -->");
    if clear && !failed.is_empty() {
        problems.push(format!(
            "AUDIT_REVIEW is CLEAR but {} holds FAIL",
            failed.join(" and ")
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(VerdictError::Format(format!(
            "AUDIT receipt is incomplete: {}",
            problems.join("; ")
        )))
    }
}

/// 5 KB soft target for a task spec (legacy warns past this).
pub const SPEC_SIZE_TARGET_BYTES: usize = 5 * 1024;

/// Writing-quality block shared by every assembled spec.
const WRITING_QUALITY_BLOCK: &str = "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home.\n\n";

/// Formatter-scope directive appended to every allowlist block.
const FORMATTER_SCOPE_BLOCK: &str = "Formatters and other auto-fixers run only on the allowlisted files. Before finishing, run `git status --porcelain` and restore any non-allowlisted file that your own formatter run changed.";

fn is_h2_header(line: &str, header: &str) -> bool {
    line.trim_end()
        .strip_prefix("## ")
        .map(|rest| rest.trim() == header)
        .unwrap_or(false)
}

/// A level-2 boundary: `##` followed by whitespace (matches legacy `^##\s+`).
/// `### ...` is not a boundary because `##` is followed by `#`, not whitespace.
fn is_h2_boundary(line: &str) -> bool {
    line.strip_prefix("##")
        .map(|rest| rest.starts_with(char::is_whitespace))
        .unwrap_or(false)
}

fn section_lines<'a>(lines: &[&'a str], header: &str) -> Vec<&'a str> {
    let mut in_section = false;
    let mut out = Vec::new();
    for &line in lines {
        if !in_section {
            if is_h2_header(line, header) {
                in_section = true;
            }
            continue;
        }
        if is_h2_boundary(line) {
            break;
        }
        out.push(line);
    }
    out
}

fn unfenced_section_lines<'a>(lines: &[&'a str], header: &str) -> Vec<&'a str> {
    unfenced_section_lines_with_numbers(lines, header)
        .into_iter()
        .map(|(_, line)| line)
        .collect()
}

fn unfenced_section_lines_with_numbers<'a>(
    lines: &[&'a str],
    header: &str,
) -> Vec<(usize, &'a str)> {
    let mut in_section = false;
    let mut fence: Option<(char, usize)> = None;
    let mut out = Vec::new();

    for (index, &line) in lines.iter().enumerate() {
        if let Some((marker, length)) = fence {
            if fence_closes(line, marker, length) {
                fence = None;
            }
            continue;
        }
        if let Some(delimiter) = fence_delimiter(line) {
            fence = Some(delimiter);
            continue;
        }
        if !in_section {
            if is_h2_header(line, header) {
                in_section = true;
            }
            continue;
        }
        if is_h2_boundary(line) {
            break;
        }
        out.push((index + 1, line));
    }
    out
}

/// Strip a markdown task-checkbox bullet prefix (`- [ ]` / `- [x]` / `- []`),
/// returning the remainder after the trailing whitespace. Mirrors legacy
/// `^\s*-\s*\[.?\]\s*`.
fn strip_checkbox_bullet(line: &str) -> Option<&str> {
    let s = line.trim_start().strip_prefix('-')?.trim_start();
    let s = s.strip_prefix('[')?;
    let s = if let Some(rest) = s.strip_prefix(']') {
        rest
    } else {
        let inner = s.chars().next()?;
        s[inner.len_utf8()..].strip_prefix(']')?
    };
    Some(s.trim_start())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanTaskBullet<'a> {
    pub id: &'a str,
    pub checked: bool,
}

/// A `[x]` task line's recorded commit short-hash, if any. Looks for the `*(hash)*`
/// commit-note convention on a completed task line.
pub fn commit_note_hash(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with("- [x]") {
        return None;
    }
    let open = line.rfind("*(")?;
    let rest = &line[open + 2..];
    let close = rest.find(")*")?;
    let token = rest[..close].trim();
    // A commit hash is hex, 7..=40 chars. Reject prose like "(verify-only)".
    if (7..=40).contains(&token.len()) && token.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(token.to_string())
    } else {
        None
    }
}

/// Every commit that the note of a `[x]` task line records. This is the only owner of the
/// note grammar for lists of commits.
///
/// The note is the group that starts last in the line, either `*(<hash>, <hash>)*` or
/// `` (`<hash>`, `<hash>`) ``. Tokens are separated by a comma and optional whitespace. The
/// backtick form wraps each token in its own backticks. Every token has to be 7 to 40 hex
/// digits. When one token fails, the whole group is no note and the result is empty. A
/// failing later group is not replaced by an earlier one. Plain parentheses, an unchecked
/// line and a line without a group give an empty list.
pub fn commit_note_hashes(line: &str) -> Vec<String> {
    if !line.trim_start().starts_with("- [x]") {
        return Vec::new();
    }
    let star = line.rfind("*(").map(|at| (at, at + 2, ")*", false));
    let tick = line.rfind("(`").map(|at| (at, at + 1, ")", true));
    let group = match (star, tick) {
        (Some(star), Some(tick)) => Some(if star.0 > tick.0 { star } else { tick }),
        (star, tick) => star.or(tick),
    };
    let Some((_, from, end, ticked)) = group else {
        return Vec::new();
    };
    let Some(len) = line[from..].find(end) else {
        return Vec::new();
    };
    let mut hashes = Vec::new();
    for token in line[from..from + len].split(',') {
        let token = token.trim();
        let token = if ticked {
            match token
                .strip_prefix('`')
                .and_then(|inner| inner.strip_suffix('`'))
            {
                Some(inner) => inner,
                None => return Vec::new(),
            }
        } else {
            token
        };
        if !(7..=40).contains(&token.len()) || !token.chars().all(|c| c.is_ascii_hexdigit()) {
            return Vec::new();
        }
        hashes.push(token.to_string());
    }
    hashes
}

/// Project the immutable contract of a plan prompt: remove exactly the progress
/// content (the Status section, result headings, per-task and finalize review
/// subsections, task checkbox state, trailing commit notes, blank lines).
fn progress_free_text(text: &str) -> String {
    let mut keep = true;
    let mut results = false;
    let mut task_result = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        if line.starts_with("## ") {
            keep = line.trim() != "## Status";
            results = matches!(line.trim(), "## Test Results" | "## Review Results");
            task_result = false;
            if results {
                continue;
            }
        }
        if results && line.starts_with("### ") {
            task_result = line.starts_with("### Finalize Review ")
                || line
                    .strip_prefix("### [")
                    .and_then(|after| after.split_once(']'))
                    .is_some_and(|(task, _)| {
                        task.strip_prefix("T-").is_some_and(|number| {
                            !number.is_empty() && number.bytes().all(|ch| ch.is_ascii_digit())
                        })
                    });
        }
        if keep && !task_result {
            let line = if parse_plan_task_bullet(line).is_some() {
                let has_commit_note = commit_note_hash(line).is_some();
                let line = line.replacen("- [x]", "- [ ]", 1);
                if has_commit_note {
                    line.rsplit_once("*(")
                        .map(|(before, _)| before.trim_end().to_owned())
                        .unwrap_or(line)
                } else {
                    line
                }
            } else {
                line.to_owned()
            };
            lines.push(line);
        }
    }
    lines
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Versioned digest of a plan prompt's immutable contract: `v1:` plus the
/// sha256 hex of the projected text. Progress-only edits never change it.
pub fn immutable_task_digest(text: &str) -> String {
    format!(
        "v1:{}",
        crate::usage::digest_bytes(progress_free_text(text).as_bytes())
    )
}

/// Versioned digest of one task's contract: `v1-task:` plus the sha256 hex of
/// the projected text without the `## Tasks` blocks of every other task.
/// Shared sections and task detail subsections stay in the digest.
pub fn task_contract_digest(text: &str, task_id: &str) -> String {
    let projected = progress_free_text(text);
    let lines: Vec<&str> = projected.lines().collect();
    let foreign: HashSet<*const u8> = section_lines(&lines, "Tasks")
        .into_iter()
        .filter_map(parse_plan_task_bullet)
        .filter(|task| task.id != task_id)
        .flat_map(|task| generic_task_block_lines(&lines, task.id))
        .map(str::as_ptr)
        .collect();
    let contract = lines
        .iter()
        .copied()
        .filter(|line| !foreign.contains(&line.as_ptr()))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "v1-task:{}",
        crate::usage::digest_bytes(contract.as_bytes())
    )
}

/// Parse a canonical plan task bullet with exactly two ASCII ID digits.
pub fn parse_plan_task_bullet(line: &str) -> Option<PlanTaskBullet<'_>> {
    let rest = line.trim_start().strip_prefix('-')?.trim_start();
    let (checked, mut rest) = if let Some(r) = rest.strip_prefix("[ ]") {
        (false, r)
    } else {
        (true, rest.strip_prefix("[x]")?)
    };
    rest = rest.trim_start();
    let bold = rest.starts_with("**");
    if bold {
        rest = &rest[2..];
    }
    let suffix = rest.strip_prefix("T-")?;
    if suffix.len() < 2 || !suffix.as_bytes()[..2].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let id = &rest[..4];
    let mut after = &rest[4..];
    if bold {
        after = after.strip_prefix("**")?;
    } else if after.starts_with("**") {
        return None;
    }
    if after
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(PlanTaskBullet { id, checked })
}

fn is_task_start(line: &str, task_id: &str) -> bool {
    parse_plan_task_bullet(line).is_some_and(|task| task.id == task_id)
}

/// Any top-level task bullet `- [.] **?T-<digits>` — ends the current block.
fn is_any_task_bullet(line: &str) -> bool {
    parse_plan_task_bullet(line).is_some()
}

/// A Markdown heading at the detail-section depth or deeper.
fn is_task_detail_heading(line: &str) -> bool {
    line.strip_prefix("###")
        .map(|rest| rest.starts_with('#') || rest.chars().next().is_some_and(char::is_whitespace))
        .unwrap_or(false)
}

fn fence_delimiter(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&ch| ch == marker).count();
    (count >= 3).then_some((marker, count))
}

fn fence_closes(line: &str, marker: char, minimum_length: usize) -> bool {
    let trimmed = line.trim_start();
    let count = trimmed.chars().take_while(|&ch| ch == marker).count();
    count >= minimum_length && trimmed[count..].trim().is_empty()
}

fn strict_plan_task_block<'a>(
    lines: &[&'a str],
    task_id: &str,
) -> Result<Vec<&'a str>, PipelineError> {
    Ok(strict_plan_task_block_with_numbers(lines, task_id)?
        .into_iter()
        .map(|(_, line)| line)
        .collect())
}

fn strict_plan_task_block_with_numbers<'a>(
    lines: &[&'a str],
    task_id: &str,
) -> Result<Vec<(usize, &'a str)>, PipelineError> {
    if task_id.len() != 4
        || !task_id.starts_with("T-")
        || !task_id[2..].bytes().all(|b| b.is_ascii_digit())
    {
        return Err(PipelineError::Dispatch(
            "invalid plan task identity".to_string(),
        ));
    }

    let section = unfenced_section_lines_with_numbers(lines, "Tasks");
    if let Some(&(number, line)) = section
        .iter()
        .find(|(_, line)| malformed_plan_task_line(line))
    {
        let form = if looks_like_task_item(line) && line.len() != line.trim_start().len() {
            "nested bullet beginning with T-NN"
        } else {
            "malformed task bullet"
        };
        return Err(PipelineError::Dispatch(format!(
            "malformed task bullet in ## Tasks for {task_id}, line {number}: {form}"
        )));
    }

    let start = section
        .iter()
        .position(|(_, line)| is_task_start(line, task_id))
        .ok_or_else(|| PipelineError::TaskNotFound(task_id.to_string()))?;
    if section[start + 1..]
        .iter()
        .any(|(_, line)| is_task_start(line, task_id))
    {
        return Err(PipelineError::Dispatch(format!(
            "duplicate task bullet for {task_id} in ## Tasks"
        )));
    }
    let mut block = Vec::new();
    for (index, &(number, line)) in section.iter().enumerate().skip(start) {
        if index > start && (is_any_task_bullet(line) || is_task_detail_heading(line)) {
            break;
        }
        block.push((number, line));
    }
    Ok(block)
}

/// A checkbox-looking list item: optional indentation, a `-`, `*`, or `+`
/// marker, optional whitespace, then `[`. The `-` arm uses the same prefix
/// normalization as `parse_plan_task_bullet`, so every prefix the parser
/// accepts is also seen here. `*` and `+` are never parsed as tasks, so they
/// are only detected to fail closed instead of joining the previous block.
fn looks_like_checkbox_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix(['-', '*', '+'])
        .is_some_and(|rest| rest.trim_start().starts_with('['))
}

/// Strip a bullet (`-`, `*`, `+`) or ordered (`1.`, `1)`) list marker.
fn strip_list_marker(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix(['-', '*', '+']) {
        return Some(rest);
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    trimmed[digits..].strip_prefix(['.', ')'])
}

fn is_dash_like(ch: char) -> bool {
    matches!(
        ch,
        '-' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE63}' | '\u{FF0D}'
    )
}

/// A list item whose content starts with a task-like identity: an optional
/// bracket checkbox of any shape, optional emphasis or code-span wrappers, then
/// `T` or `t`, a hyphen or Unicode dash, and an ASCII digit. Such an item is
/// either a canonical task bullet or a malformed one, never task body text.
fn looks_like_task_item(line: &str) -> bool {
    let Some(rest) = strip_list_marker(line) else {
        return false;
    };
    let mut rest = rest.trim_start();
    if let Some(inner) = rest.strip_prefix('[') {
        if let Some(close) = inner.find(']').filter(|&close| close <= 4) {
            rest = inner[close + 1..].trim_start();
        }
    }
    let mut chars = rest.trim_start_matches(['*', '_', '`', '~']).chars();
    chars.next().is_some_and(|c| c == 'T' || c == 't')
        && chars.next().is_some_and(is_dash_like)
        && chars.next().is_some_and(|c| c.is_ascii_digit())
}

fn malformed_plan_task_line(line: &str) -> bool {
    ((looks_like_checkbox_item(line) && line.contains("T-")) || looks_like_task_item(line))
        && parse_plan_task_bullet(line).is_none()
}

// Legacy generic assembly accepts synthetic task identifiers and checkbox
// shapes used by existing non-plan callers.
fn generic_task_start(line: &str, task_id: &str) -> bool {
    let rest = match strip_checkbox_bullet(line) {
        Some(rest) => rest,
        None => return false,
    };
    let rest = rest.strip_prefix("**").unwrap_or(rest);
    let after = match rest.strip_prefix(task_id) {
        Some(after) => after,
        None => return false,
    };
    let after = after.strip_prefix("**").unwrap_or(after);
    !after
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn generic_task_bullet(line: &str) -> bool {
    strip_checkbox_bullet(line)
        .map(|rest| rest.strip_prefix("**").unwrap_or(rest))
        .and_then(|rest| rest.strip_prefix("T-"))
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_digit())
}

fn generic_task_block_lines<'a>(prompt_lines: &[&'a str], task_id: &str) -> Vec<&'a str> {
    let section = section_lines(prompt_lines, "Tasks");
    let start = match section
        .iter()
        .position(|line| generic_task_start(line, task_id))
    {
        Some(index) => index,
        None => return Vec::new(),
    };
    let mut block = Vec::new();
    for (index, &line) in section.iter().enumerate().skip(start) {
        if index > start && (generic_task_bullet(line) || is_task_detail_heading(line)) {
            break;
        }
        block.push(line);
    }
    block
}

fn fallback_file_lines(prompt_lines: &[&str]) -> Vec<String> {
    section_lines(prompt_lines, "Files to Create or Modify")
        .iter()
        .filter(|l| {
            let t = l.trim_start();
            t.strip_prefix('-')
                .map(|r| r.starts_with(char::is_whitespace))
                .unwrap_or(false)
        })
        .map(|l| l.trim().to_string())
        .collect()
}

fn strict_fallback_file_lines(prompt_lines: &[&str]) -> Vec<String> {
    unfenced_section_lines(prompt_lines, "Files to Create or Modify")
        .iter()
        .filter(|line| {
            let trimmed = line.trim_start();
            trimmed
                .strip_prefix('-')
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        })
        .map(|line| line.trim().to_string())
        .collect()
}

/// Known repo-file extensions that make a bare (no `/` or `\`) backtick token
/// count as a root-level path, e.g. `CLAUDE.md`. Kept short and specific to
/// avoid false-positiving on prose (a domain-like `example.com` still fails,
/// since `com` isn't in this list).
const BARE_FILENAME_EXTENSIONS: &[&str] = &[
    "md", "rs", "toml", "json", "ndjson", "yml", "yaml", "lock", "txt",
];

/// A root-level bare filename (no directory separator) with a recognized
/// extension, e.g. `CLAUDE.md` or `Cargo.toml`. Rejects anything containing
/// whitespace or with no dot, so generic backtick-quoted prose terms are
/// never mistaken for a path.
fn looks_like_bare_filename(candidate: &str) -> bool {
    if candidate.contains(char::is_whitespace) {
        return false;
    }
    if let Some(dotfile) = candidate.strip_prefix('.') {
        if !dotfile.is_empty()
            && !dotfile.contains('.')
            && !dotfile.contains(['/', '\\'])
            && !BARE_FILENAME_EXTENSIONS.contains(&dotfile.to_lowercase().as_str())
        {
            return true;
        }
    }
    match candidate.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty() && BARE_FILENAME_EXTENSIONS.contains(&ext.to_lowercase().as_str())
        }
        None => false,
    }
}

/// Backtick-quoted path-like tokens — containing `/` or `\`, or a bare
/// root-level filename with a recognized extension (see
/// [`looks_like_bare_filename`]) — deduped case-insensitively in first-seen
/// order. Only same-line quotes count (no newline between backticks).
fn backtick_paths(text: &str) -> Vec<String> {
    backtick_paths_excluding(text, &|_| false)
}

/// [`backtick_paths`] with a caller-supplied exclusion predicate. `exclude`
/// receives each same-line code span's raw content, before trimming and brace
/// expansion, and a `true` answer drops that span from the result. Spans that
/// `exclude` keeps are extracted exactly as [`backtick_paths`] extracts them.
fn backtick_paths_excluding(text: &str, exclude: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let after_open = &rest[open + 1..];
        match after_open.find(['`', '\n', '\r']) {
            Some(rel) => {
                let closing = after_open[rel..].chars().next().unwrap();
                if closing == '`' {
                    let raw = &after_open[..rel];
                    let candidate = raw.trim();
                    let excluded = exclude(raw);
                    for expanded in expand_brace_alternatives(candidate) {
                        if excluded {
                            break;
                        }
                        if !expanded.is_empty()
                            && (expanded.contains('/')
                                || expanded.contains('\\')
                                || looks_like_bare_filename(&expanded))
                            && seen.insert(expanded.to_lowercase())
                        {
                            out.push(expanded);
                        }
                    }
                    rest = &after_open[rel + 1..];
                } else {
                    rest = &after_open[rel..];
                }
            }
            None => break,
        }
    }
    out
}

/// Expand one `{a,b,c}` brace-alternation group in `s` into its literal
/// variants, e.g. `crates/x/{a,b}.rs` becomes `crates/x/a.rs` and
/// `crates/x/b.rs`. Multiple non-nested groups expand via cross product
/// through recursion on each already-expanded variant. A malformed group
/// (unbalanced, empty, or nested braces) is left as one literal candidate,
/// unchanged and never dropped, so a plan author's typo degrades to the old
/// literal-string behavior instead of losing the file.
fn expand_brace_alternatives(s: &str) -> Vec<String> {
    let Some(open) = s.find('{') else {
        return vec![s.to_string()];
    };
    let after = &s[open + 1..];
    match after.find(['{', '}']) {
        Some(rel) if after.as_bytes()[rel] == b'}' => {
            let close = open + 1 + rel;
            let inner = &s[open + 1..close];
            if inner.is_empty() {
                return vec![s.to_string()];
            }
            let prefix = &s[..open];
            let suffix = &s[close + 1..];
            inner
                .split(',')
                .flat_map(|alt| expand_brace_alternatives(&format!("{prefix}{alt}{suffix}")))
                .collect()
        }
        _ => vec![s.to_string()],
    }
}

/// Backtick paths named in a `## Files to Create or Modify` bullet's own
/// subject clause only — the part before the ` — ` description, e.g. the two
/// leading paths in `` - `a.rs`, `b.rs` — moves X to `c.rs`. `` A path the
/// prose merely mentions after the dash (such as a pointer target) is not
/// part of what the bullet declares itself to be about, so it must not steal
/// a `.find()` match away from that path's own dedicated bullet further down
/// the section.
fn subject_backtick_paths(line: &str) -> Vec<String> {
    let subject = line.split('—').next().unwrap_or(line);
    backtick_paths(subject)
}

fn affected_file_lines(prompt_lines: &[&str], task_block: &[&str]) -> Vec<String> {
    let fallback = fallback_file_lines(prompt_lines);
    if task_block.is_empty() {
        return fallback;
    }
    let paths = backtick_paths(&task_block.join("\n"));
    if paths.is_empty() {
        return fallback;
    }
    paths
        .iter()
        .map(|path| {
            fallback
                .iter()
                .find(|line| {
                    subject_backtick_paths(line)
                        .iter()
                        .any(|candidate| candidate.eq_ignore_ascii_case(path))
                })
                .cloned()
                .unwrap_or_else(|| format!("- `{path}`"))
        })
        .collect()
}

fn strict_file_lines_for_paths(prompt_lines: &[&str], paths: &[String]) -> Vec<String> {
    let fallback = strict_fallback_file_lines(prompt_lines);
    paths
        .iter()
        .map(|path| {
            fallback
                .iter()
                .find_map(|line| {
                    let row_paths = backtick_paths(line);
                    if !row_paths
                        .iter()
                        .any(|candidate| candidate.eq_ignore_ascii_case(path))
                    {
                        return None;
                    }
                    let row_is_task_scoped = row_paths.iter().all(|candidate| {
                        paths
                            .iter()
                            .any(|declared| declared.eq_ignore_ascii_case(candidate))
                    });
                    Some(if row_is_task_scoped {
                        line.clone()
                    } else {
                        format!("- `{path}`")
                    })
                })
                .unwrap_or_else(|| format!("- `{path}`"))
        })
        .collect()
}

fn unfenced_heading(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('#')
        && trimmed
            .as_bytes()
            .get(1)
            .is_some_and(|b| *b == b'#' || *b == b' ')
        && !trimmed.starts_with("####")
}

fn fenced_lines(text: &str) -> Vec<(usize, usize, &str)> {
    let mut lines = Vec::new();
    let mut start = 0;
    for part in text.split_inclusive('\n') {
        let end = start + part.len();
        lines.push((start, end, part.trim_end_matches(['\n', '\r'])));
        start = end;
    }
    if start < text.len() || text.is_empty() {
        lines.push((start, text.len(), &text[start..]));
    }
    lines
}

fn is_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

fn valid_payload_heading(line: &str, task_id: &str) -> bool {
    let heading = line.trim();
    let prefix = format!("### [{task_id}] ");
    let Some(date) = heading.strip_prefix(&prefix) else {
        return false;
    };
    date.len() == 10
        && date.as_bytes()[4] == b'-'
        && date.as_bytes()[7] == b'-'
        && date
            .bytes()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
}

fn validate_payload(receipt: &str, phase: &str, task_id: &str) -> Result<(), PipelineError> {
    let lines = fenced_lines(receipt);
    let Some((_, _, first)) = lines.first() else {
        return Err(PipelineError::InvalidHeading(task_id.to_string()));
    };
    if !valid_payload_heading(first, task_id) {
        if first.trim_start().starts_with("### [") {
            return Err(PipelineError::TaskMismatch(task_id.to_string()));
        }
        return Err(PipelineError::InvalidHeading(task_id.to_string()));
    }

    let mut in_fence = false;
    for (index, (_, _, line)) in lines.iter().enumerate() {
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        if index != 0 && !in_fence && unfenced_heading(line) {
            return Err(PipelineError::UnfencedHeading);
        }
    }
    if in_fence {
        return Err(PipelineError::UnfencedHeading);
    }

    match phase.to_ascii_lowercase().as_str() {
        "test" => {
            if !receipt
                .lines()
                .any(|line| receipt_field(line, "Verdict").is_some())
            {
                return Err(PipelineError::MissingMarker("verdict"));
            }
            if !receipt.lines().any(|line| {
                receipt_field(line, "Evidence").is_some()
                    || receipt_field(line, "Coverage").is_some()
            }) {
                return Err(PipelineError::MissingMarker("evidence"));
            }
        }
        "audit" => {
            let markers = receipt
                .lines()
                .filter(|line| {
                    matches!(
                        line.trim(),
                        "<!-- AUDIT_REVIEW: CLEAR -->" | "<!-- AUDIT_REVIEW: FINDINGS-OPEN -->"
                    )
                })
                .count();
            if markers != 1 {
                return Err(PipelineError::MissingMarker("AUDIT_REVIEW"));
            }
        }
        _ => {}
    }
    Ok(())
}

fn destination_section(
    prompt: &str,
    header: &'static str,
) -> Result<(usize, usize), PipelineError> {
    let lines = fenced_lines(prompt);
    let mut in_fence = false;
    let mut matches = Vec::new();
    for (start, end, line) in &lines {
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence && is_h2_header(line, header) {
            matches.push((*start, *end));
        }
    }
    match matches.as_slice() {
        [] => Err(PipelineError::MissingSection(header)),
        [_] => {
            let (_, header_end) = matches[0];
            let mut section_end = prompt.len();
            in_fence = false;
            for (start, _, line) in &lines {
                if *start < header_end {
                    if is_fence(line) {
                        in_fence = !in_fence;
                    }
                    continue;
                }
                if is_fence(line) {
                    in_fence = !in_fence;
                } else if !in_fence && is_h2_boundary(line) {
                    section_end = *start;
                    break;
                }
            }
            Ok((header_end, section_end))
        }
        _ => Err(PipelineError::DuplicateSection(header)),
    }
}

/// Versioned acceptance is opt-in. Unversioned prompts retain their old semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcceptanceMode {
    FinalOnly,
    Differential,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptanceContract {
    version: u32,
    mode: AcceptanceMode,
}

pub fn acceptance_mode(prompt: &str, task: &str) -> Result<Option<AcceptanceMode>, PipelineError> {
    if !prompt.lines().any(|line| line.trim() == "## Tasks") {
        return Ok(None);
    }
    let goal = extract_plan_task_goal(prompt, task)?;
    let mut declarations = goal.lines().filter_map(|line| {
        line.trim()
            .strip_prefix("- **Acceptance Contract**:")
            .or_else(|| line.trim().strip_prefix("Acceptance Contract:"))
    });
    let Some(raw) = declarations.next() else {
        return Ok(None);
    };
    if declarations.next().is_some() {
        return Err(PipelineError::Dispatch(
            "duplicate Acceptance Contract".into(),
        ));
    }
    let contract: AcceptanceContract = serde_json::from_str(raw.trim())
        .map_err(|e| PipelineError::Dispatch(format!("invalid Acceptance Contract: {e}")))?;
    if contract.version != 1 {
        return Err(PipelineError::Dispatch(
            "unsupported Acceptance Contract version".into(),
        ));
    }
    Ok(Some(contract.mode))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptanceEvidence {
    version: u32,
    mode: AcceptanceMode,
    selected: Vec<String>,
    completed: Vec<String>,
    failed: Vec<String>,
    results: Vec<String>,
    differential: Option<DifferentialEvidence>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DifferentialEvidence {
    base_commit: String,
    final_commit: String,
    command: Vec<String>,
    probe_sha256: String,
    assertion: String,
    kind: String,
    base_outcome: String,
    final_outcome: String,
    diagnostics: Vec<String>,
    declared_symbols: Vec<String>,
}

/// Check the shape of the evidence list fields before serde runs, so each
/// failure names the field and, for an item, its index.
fn check_acceptance_evidence_shape(raw: &str) -> Result<(), String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|error| format!("invalid evidence: {error}"))?;
    let mut lists: Vec<(&str, Vec<&str>)> = Vec::new();
    for field in ["selected", "completed", "results"] {
        let items = value
            .get(field)
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("`{field}` must be an array of strings"))?;
        if items.is_empty() {
            return Err(format!("`{field}` must not be empty"));
        }
        let mut strings = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let text = item
                .as_str()
                .ok_or_else(|| format!("`{field}[{index}]` must be a string"))?;
            strings.push(text);
        }
        lists.push((field, strings));
    }
    let (_, selected) = &lists[0];
    let (_, completed) = &lists[1];
    for (index, item) in selected.iter().enumerate() {
        if !completed.contains(item) {
            return Err(format!(
                "`selected[{index}]` `{item}` is not in `completed`"
            ));
        }
    }
    for (index, item) in completed.iter().enumerate() {
        if !selected.contains(item) {
            return Err(format!(
                "`completed[{index}]` `{item}` is not in `selected`"
            ));
        }
    }
    Ok(())
}

/// Validate receipt shape and conditional obligations. Callers still validate
/// execution, diagnostic provenance and custody against the referenced operations.
pub fn validate_acceptance_evidence(
    prompt: &str,
    task: &str,
    receipt: &str,
) -> Result<(), PipelineError> {
    let Some(mode) = acceptance_mode(prompt, task)? else {
        return Ok(());
    };
    let fail = |message: &str| PipelineError::Dispatch(format!("Acceptance Evidence: {message}"));
    let mut fence = None;
    let mut lines = Vec::new();
    for line in receipt.lines() {
        if let Some((marker, length)) = fence {
            if fence_closes(line, marker, length) {
                fence = None;
            }
            continue;
        }
        if let Some(delimiter) = fence_delimiter(line) {
            fence = Some(delimiter);
            continue;
        }
        lines.push(line);
    }
    if fence.is_some() {
        return Err(fail("unclosed receipt fence"));
    }
    let verdicts: Vec<_> = lines
        .iter()
        .filter_map(|line| receipt_field(line, "Verdict"))
        .collect();
    match verdicts.as_slice() {
        [value] if value.eq_ignore_ascii_case("PASS") => {}
        [value] if value.eq_ignore_ascii_case("FAIL") || value.eq_ignore_ascii_case("BLOCKED") => {
            return Ok(());
        }
        _ => return Err(fail("missing, duplicate or invalid Verdict")),
    }
    let mut rows = lines
        .iter()
        .filter_map(|line| receipt_field(line, "Acceptance Evidence"));

    let raw = rows
        .next()
        .ok_or_else(|| fail("missing versioned evidence"))?;
    if rows.next().is_some() {
        return Err(fail("duplicate evidence"));
    }
    check_acceptance_evidence_shape(raw).map_err(|message| fail(&message))?;
    let evidence: AcceptanceEvidence =
        serde_json::from_str(raw).map_err(|error| fail(&format!("invalid evidence: {error}")))?;
    let unique = |values: &[String]| {
        !values.is_empty()
            && values.iter().all(|v| !v.trim().is_empty())
            && values
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == values.len()
    };
    if evidence.version != 1
        || evidence.mode != mode
        || !unique(&evidence.selected)
        || !unique(&evidence.completed)
        || !unique(&evidence.results)
        || !evidence.failed.is_empty()
        || evidence
            .selected
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            != evidence
                .completed
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
    {
        return Err(fail(
            "mode, nonzero selection, completion or results mismatch",
        ));
    }
    match (mode, evidence.differential) {
        (AcceptanceMode::FinalOnly, None) => Ok(()),
        (AcceptanceMode::Differential, Some(d)) => {
            let hex =
                |v: &str, length| v.len() == length && v.bytes().all(|c| c.is_ascii_hexdigit());
            if !hex(&d.base_commit, 40)
                || !hex(&d.final_commit, 40)
                || d.base_commit.eq_ignore_ascii_case(&d.final_commit)
                || !hex(&d.probe_sha256, 64)
                || d.command.is_empty()
                || d.command.iter().any(|s| s.is_empty())
                || d.assertion.trim().is_empty()
                || d.final_outcome != "pass"
            {
                return Err(fail("incomplete same-probe differential evidence"));
            }
            match d.kind.as_str() {
                "assertion" if d.base_outcome == "assertion-failed" && d.diagnostics.is_empty() => {
                    Ok(())
                }
                "missing-symbol"
                    if d.base_outcome == "missing-symbol"
                        && unique(&d.declared_symbols)
                        && !d.diagnostics.is_empty()
                        && d.diagnostics
                            .iter()
                            .all(|diagnostic| d.declared_symbols.contains(diagnostic)) =>
                {
                    Ok(())
                }
                _ => Err(fail(
                    "base failure is not the declared assertion or missing symbol",
                )),
            }
        }
        _ => Err(fail("differential fields do not match the mode")),
    }
}

/// Validate and append one complete phase payload to its control-node section.
/// This function performs no I/O and does not mutate the input on failure.
pub fn render_phase_writeback(
    prompt_bytes: &[u8],
    receipt_bytes: &[u8],
    phase: &str,
    task_id: &str,
) -> Result<Vec<u8>, PipelineError> {
    let prompt = std::str::from_utf8(prompt_bytes)
        .map_err(|error| PipelineError::PromptUtf8(error.to_string()))?;
    let receipt = std::str::from_utf8(receipt_bytes)
        .map_err(|error| PipelineError::ReceiptUtf8(error.to_string()))?;
    validate_payload(receipt, phase, task_id)?;
    if phase.eq_ignore_ascii_case("test") {
        validate_acceptance_evidence(prompt, task_id, receipt)?;
    }
    let header = match phase.to_ascii_lowercase().as_str() {
        "test" => "Test Results",
        "audit" => "Review Results",
        _ => {
            return Err(PipelineError::MissingSection(
                "Test Results or Review Results",
            ));
        }
    };
    let (section_start, section_end) = destination_section(prompt, header)?;
    let section = &prompt[section_start..section_end];
    if let Some(last) = section.lines().rev().find(|line| !line.trim().is_empty()) {
        if last.trim_start().starts_with('|') && !last.trim_end().ends_with('|') {
            return Err(PipelineError::MalformedTableBoundary);
        }
    }
    let mut rendered = Vec::with_capacity(prompt.len() + receipt.len() + 2);
    rendered.extend_from_slice(&prompt.as_bytes()[..section_end]);
    if !rendered.ends_with(b"\n\n") {
        if rendered.ends_with(b"\n") {
            rendered.push(b'\n');
        } else {
            rendered.extend_from_slice(b"\n\n");
        }
    }
    rendered.extend_from_slice(receipt.as_bytes());
    if !rendered.ends_with(b"\n") {
        rendered.push(b'\n');
    }
    rendered.extend_from_slice(&prompt.as_bytes()[section_end..]);
    Ok(rendered)
}

fn write_back_instruction(phase: &str, prompt_path: &str, receipt_path: Option<&str>) -> String {
    let phase_lc = phase.to_lowercase();
    if phase_lc == "investigate" {
        // The receipt is a liveness signal for `investigate`; the brief is the
        // work product, named `brief-<n>.md` beside the receipt so the
        // orchestrator can find it without a control-node write-back path.
        let brief = receipt_path
            .and_then(|receipt| {
                let (dir, filename) = receipt.rsplit_once('/')?;
                let stem = filename.strip_suffix(".receipt.md")?;
                let n = stem.rsplit_once('-').map_or(stem, |(_, n)| n);
                Some(format!("{dir}/brief-{n}.md"))
            })
            .unwrap_or_else(|| "brief-1.md".to_string());
        return match receipt_path {
            Some(receipt) => format!(
                "Write the research brief to the file: {brief}\n\
                 This file lives beside the dispatch receipt but is a separate work product.\n\n\
                 MANDATORY — you MUST write a one-line verdict plus a short evidence summary to the receipt file: {receipt}\n\
                 This is the completion signal. The pipeline accepts this phase ONLY if that file exists and is non-empty. \
                 If you do not write it, this phase is recorded as FAILED (no-receipt) no matter what else you did. \
                 Write the receipt file before you finish."
            ),
            None => format!("Write the research brief to the file: {brief}"),
        };
    }
    let in_scope = is_writeback_in_scope(phase);
    let timing = "`Timing`: command, duration, and unit for each executed command; `NotRun` for unexecuted commands owned by another role. Timing is diagnostic only and does not determine the verdict.";
    if in_scope {
        if let Some(receipt) = receipt_path {
            return format!(
                "Write the complete task-scoped Markdown subsection to the receipt file: {receipt}.\n\
                 The first line MUST be `### [T-NN] YYYY-MM-DD`; do not put metadata or any other preamble before that heading.\n\
                 {timing}\n\
                 Do NOT edit the execution prompt. The control node places valid test receipts under `## Test Results` and valid audit receipts under `## Review Results`.\n\n\
                 MANDATORY — write the complete subsection to {receipt}\n\
                 This is the completion signal. If missing or empty, \
                 the phase is FAILED (no-receipt). \
                 Write the receipt file before you finish."
            );
        }
    }

    let base = match phase_lc.as_str() {
        "test" => {
            format!("Write test results to `## Test Results` in the file: {prompt_path}\n{timing}")
        }
        "audit" => format!(
            "Write audit results to `## Review Results` in the file: {prompt_path}\n{timing}"
        ),
        _ => "Write implementation code changes to the files listed in 'Affected Files'. \
              Do NOT modify any other files."
            .to_string(),
    };

    // The dispatch receipt is a liveness signal for all three dispatched phases (implement, test, audit).
    match (phase_lc.as_str(), receipt_path) {
        ("test" | "audit" | "implement", Some(receipt)) => format!(
            "{base}\n\n\
             MANDATORY — you MUST write a one-line verdict plus a short evidence summary to the receipt file: {receipt}\n\
             This is the completion signal. The pipeline accepts this phase ONLY if that file exists and is non-empty. \
             If you do not write it, this phase is recorded as FAILED (no-receipt) no matter what else you did. \
             Write the receipt file before you finish."
        ),
        _ => base,
    }
}

/// Repo-relative agent contract path for a phase.
pub fn agent_contract_rel(phase: &str) -> &'static str {
    match phase.to_lowercase().as_str() {
        "test" => "plugins/gal-core/agents/golem-tester.agent.md",
        "audit" => "plugins/gal-core/agents/golem-auditor.agent.md",
        "investigate" => "plugins/gal-core/agents/golem-researcher.agent.md",
        _ => "plugins/gal-core/agents/golem-implementer.agent.md",
    }
}

/// The full multi-line task goal block for `task_id`, trimmed.
/// `Err(TaskNotFound)` when the task bullet is absent from `## Tasks`.
pub fn extract_task_goal(prompt_body: &str, task_id: &str) -> Result<String, PipelineError> {
    let lines: Vec<&str> = prompt_body.lines().collect();
    let block = generic_task_block_lines(&lines, task_id);
    if block.is_empty() {
        return Err(PipelineError::TaskNotFound(task_id.to_string()));
    }
    Ok(block.join("\n").trim().to_string())
}

/// Per-task affected files (falls back to the full Files section when the task
/// block names no paths).
pub fn extract_affected_files(prompt_body: &str, task_id: &str) -> Vec<String> {
    let lines: Vec<&str> = prompt_body.lines().collect();
    let block = generic_task_block_lines(&lines, task_id);
    affected_file_lines(&lines, &block)
}

/// Bare path tokens for a task's affected files, derived by extracting the
/// backtick paths over the SAME display-line set [`extract_affected_files`]
/// returns. Deriving from that identical set guarantees, by construction, that
/// a boundary-check allowlist built from this function equals the allowlist the
/// dispatch spec shows the executor — closing the parser-drift seam.
///
/// Returns an empty `Vec` when neither the task block nor the
/// `## Files to Create or Modify` section names any path (the caller maps that
/// to a "no allowlist" / `NotRun` decision — never allow-all).
pub fn extract_affected_file_paths(prompt_body: &str, task_id: &str) -> Vec<String> {
    let lines = extract_affected_files(prompt_body, task_id);
    backtick_paths(&lines.join("\n"))
}

/// Strict plan extraction entry point. Unlike generic task assembly, this requires
/// the selected identity to be a canonical plan task bullet.
pub fn extract_plan_task_goal(prompt_body: &str, task_id: &str) -> Result<String, PipelineError> {
    let lines: Vec<&str> = prompt_body.lines().collect();
    let block = strict_plan_task_block(&lines, task_id)?;
    Ok(block.join("\n").trim().to_string())
}

/// Return the paths declared in the selected task's unique, nonempty Files field.
///
/// Returns an error for invalid task identity or task syntax, or when the field
/// is missing, duplicated, empty, or malformed. Paths use the existing plan
/// path and brace expansion rules and retain their first-seen order.
pub fn parse_plan_task_files(
    prompt_body: &str,
    task_id: &str,
) -> Result<Vec<String>, PipelineError> {
    let lines: Vec<&str> = prompt_body.lines().collect();
    let block = strict_plan_task_block_with_numbers(&lines, task_id)?;
    let invalid = || PipelineError::Dispatch(format!("invalid Files field for {task_id}"));
    let mut field_indent = None;
    let mut in_field = false;
    let mut declarations = Vec::new();
    for &(number, line) in block.iter().skip(1) {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let item = trimmed.strip_prefix("- ");
        if let Some(item) = item {
            if item.starts_with("**Files") {
                if field_indent.is_some() {
                    return Err(invalid());
                }
                let value = item.strip_prefix("**Files**:").ok_or_else(invalid)?.trim();
                field_indent = Some(indent);
                in_field = true;
                if !value.is_empty() {
                    declarations.push((number, value));
                }
                continue;
            }
            if in_field && indent <= field_indent.unwrap() {
                in_field = false;
            }
            if in_field {
                declarations.push((number, item.trim()));
            }
        } else if in_field && !trimmed.is_empty() && indent <= field_indent.unwrap() {
            in_field = false;
        }
    }
    if field_indent.is_none() || declarations.is_empty() {
        return Err(invalid());
    }
    let mut subjects = Vec::new();
    for (number, declaration) in declarations {
        let mut rest = declaration;
        loop {
            let quoted = rest.strip_prefix('`').ok_or_else(invalid)?;
            let end = quoted.find('`').ok_or_else(invalid)?;
            let subject = &rest[..end + 2];
            if backtick_paths(subject).is_empty() {
                return Err(invalid());
            }
            subjects.push(subject);
            rest = rest[end + 2..].trim_start();
            if let Some(next) = rest.strip_prefix(',') {
                rest = next.trim_start();
                continue;
            }
            if !rest.is_empty()
                && !rest.starts_with(':')
                && !rest.starts_with('：')
                && !rest.starts_with('—')
            {
                let form = if rest.starts_with('、') {
                    "ideographic comma list"
                } else if rest.starts_with('（') {
                    "fullwidth parenthetical note"
                } else {
                    "unsupported declaration form"
                };
                return Err(PipelineError::Dispatch(format!(
                    "invalid Files field for {task_id}, line {number}: {form}"
                )));
            }
            break;
        }
    }
    let paths = backtick_paths(&subjects.join("\n"));
    if paths.is_empty() {
        return Err(invalid());
    }
    Ok(paths)
}

/// The `**Risk**` value of one plan task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskRisk {
    /// The task block has no `**Risk**` field.
    Missing,
    /// The field is exactly `none`.
    None,
    /// The field lists only high-risk tags.
    Tags(Vec<String>),
    /// The field holds a value outside the tag set, or `none` with other values.
    Unknown(String),
}

/// Whether a task needs a task-stage AUDIT, and the first reason that decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRequirement {
    pub required: bool,
    pub reason: String,
}

const HIGH_RISK_TAGS: [&str; 4] = ["security", "data-migration", "concurrency", "public-api"];

/// Read the `**Risk**` field of one task. A task that cannot be located has no field.
pub fn task_risk(prompt: &str, task: &str) -> TaskRisk {
    let lines: Vec<&str> = prompt.lines().collect();
    let block = match strict_plan_task_block(&lines, task) {
        Ok(block) => block,
        Err(_) => return TaskRisk::Missing,
    };
    let values: Vec<&str> = block
        .iter()
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix("- ")?
                .strip_prefix("**Risk**:")
                .map(str::trim)
        })
        .collect();
    match values.as_slice() {
        [] => TaskRisk::Missing,
        [value] => parse_risk_value(value),
        _ => TaskRisk::Unknown("duplicate Risk field".to_string()),
    }
}

fn parse_risk_value(value: &str) -> TaskRisk {
    let tokens: Vec<&str> = value.split(',').map(str::trim).collect();
    if tokens == ["none"] {
        return TaskRisk::None;
    }
    let mut tags = Vec::new();
    for token in tokens {
        if token == "none" || !HIGH_RISK_TAGS.contains(&token) {
            return TaskRisk::Unknown(token.to_string());
        }
        tags.push(token.to_string());
    }
    TaskRisk::Tags(tags)
}

/// Decide whether a task needs AUDIT. Checks run in order and the first match is the reason.
pub fn audit_requirement(
    prompt: &str,
    task: &str,
    protected: Result<&[String], &str>,
) -> AuditRequirement {
    let required = |reason: String| AuditRequirement {
        required: true,
        reason,
    };
    match task_risk(prompt, task) {
        TaskRisk::Missing => return required("risk-missing".to_string()),
        TaskRisk::Tags(tags) => return required(format!("risk-tag:{}", tags.join(","))),
        TaskRisk::Unknown(value) => return required(format!("risk-unknown:{value}")),
        TaskRisk::None => {}
    }
    let files = match parse_plan_task_files(prompt, task) {
        Ok(files) => files,
        Err(error) => return required(format!("files-unreadable:{error}")),
    };
    let entries = match protected {
        Ok(entries) => entries,
        Err(cause) => return required(format!("protected-paths-unreadable:{cause}")),
    };
    let normalized: Vec<String> = files.iter().map(|file| normalize_repo_path(file)).collect();
    if let Some(path) = normalized.iter().find(|path| {
        entries
            .iter()
            .map(|entry| normalize_repo_path(entry))
            .any(|entry| path_is_under(path, &entry) || path_is_under(&entry, path))
    }) {
        return required(format!("protected-path:{path}"));
    }
    if prose_audit_declared(prompt) && normalized.iter().any(|path| is_english_doc_path(path)) {
        return required("prose-audit".to_string());
    }
    if let Some(name) = normalized.iter().find(|path| !path.contains('/')) {
        return required(format!("protected-path-ambiguous:{name}"));
    }
    AuditRequirement {
        required: false,
        reason: "risk-none".to_string(),
    }
}

fn normalize_repo_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string()
}

fn path_is_under(path: &str, entry: &str) -> bool {
    path == entry || path.starts_with(&format!("{entry}/"))
}

/// An English Markdown document, which is what a prose-audit covers.
pub fn is_english_markdown_path(path: &str) -> bool {
    is_english_doc_path(path) && path.ends_with(".md")
}

fn is_english_doc_path(path: &str) -> bool {
    path == "README.md"
        || path == "docs"
        || (path.starts_with("docs/") && !path.starts_with("docs/i18n/"))
        || (!path.contains('/') && path.ends_with(".md"))
}

/// The `PROSE_AUDIT: required` line must appear before the first `## ` heading.
pub fn prose_audit_declared(prompt: &str) -> bool {
    prompt
        .lines()
        .take_while(|line| !line.starts_with("## "))
        .any(|line| line.trim() == "PROSE_AUDIT: required")
}

/// A unique, still-open remediation instruction owned by the orchestrator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRetryHandoff {
    pub heading: String,
    pub origin_phase: String,
    pub problem: String,
    pub next_human_step: String,
}

/// The exact stable authority fields used to detect a replayed fix attempt.
/// Volatile spec metadata is deliberately absent from this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixAuthorityInputs {
    pub task_id: String,
    pub executor_phase: String,
    pub handoff_heading: String,
    pub task_goal: String,
    pub affected_files: Vec<String>,
    pub problem: String,
    pub next_human_step: String,
    pub agent_contract: String,
}

/// Typed failure shape for a fix-mode handoff. The CLI adds prompt-path context
/// before reporting these errors to an operator.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RetryHandoffError {
    #[error("no OPEN Retry Handoff found for task '{task_id}'")]
    NotFound { task_id: String },
    #[error("multiple OPEN Retry Handoffs found for task '{task_id}': {headings:?}")]
    Ambiguous {
        task_id: String,
        headings: Vec<String>,
    },
    #[error("malformed Retry Handoff '{heading}' for task '{task_id}': {reason}")]
    Malformed {
        task_id: String,
        heading: String,
        reason: String,
    },
}

fn retry_handoff_heading(line: &str, task_id: &str) -> Option<(String, String)> {
    let heading = line.trim();
    let rest = heading.strip_prefix("#### Retry Handoff — ")?;
    let (id, phase) = rest.rsplit_once(" / ")?;
    if id != task_id {
        return None;
    }
    let phase = phase.trim();
    if !matches!(phase, "IMPLEMENT" | "TEST" | "AUDIT") {
        return None;
    }
    Some((heading.to_string(), phase.to_string()))
}

fn handoff_field(lines: &[&str], label: &str) -> Option<String> {
    let prefix = format!("- {label}:");
    let start = lines
        .iter()
        .position(|line| line.trim_start().starts_with(&prefix))?;
    let mut value = lines[start].trim_start()[prefix.len()..].trim().to_string();
    for line in &lines[start + 1..] {
        let trimmed = line.trim();
        if trimmed.starts_with("- ") && trimmed.contains(':') {
            break;
        }
        if !value.is_empty() {
            value.push('\n');
        }
        value.push_str(trimmed);
    }
    (!value.trim().is_empty()).then_some(value.trim().to_string())
}

/// Extract the task's sole OPEN `#### Retry Handoff — <task> / <PHASE>` block
/// from `## Status > ### Handoff Notes`. Resolved blocks are intentionally
/// ignored; malformed matching blocks fail closed instead of being guessed at.
pub fn extract_open_retry_handoff(
    prompt_body: &str,
    task_id: &str,
) -> Result<OpenRetryHandoff, RetryHandoffError> {
    let lines: Vec<&str> = prompt_body.lines().collect();
    let status = section_lines(&lines, "Status");
    let notes_start = status
        .iter()
        .position(|line| line.trim() == "### Handoff Notes")
        .ok_or_else(|| RetryHandoffError::NotFound {
            task_id: task_id.to_string(),
        })?;
    let notes = &status[notes_start + 1..];
    let mut open = Vec::new();

    for index in 0..notes.len() {
        let raw_heading = notes[index].trim();
        if let Some(rest) = raw_heading.strip_prefix("#### Retry Handoff — ") {
            if let Some((id, phase)) = rest.rsplit_once(" / ") {
                if id == task_id && !matches!(phase.trim(), "IMPLEMENT" | "TEST" | "AUDIT") {
                    return Err(RetryHandoffError::Malformed {
                        task_id: task_id.to_string(),
                        heading: raw_heading.to_string(),
                        reason: "origin phase must be IMPLEMENT, TEST, or AUDIT".to_string(),
                    });
                }
            } else if rest == task_id || rest.starts_with(&format!("{task_id} ")) {
                return Err(RetryHandoffError::Malformed {
                    task_id: task_id.to_string(),
                    heading: raw_heading.to_string(),
                    reason: "heading must end with ' / IMPLEMENT', ' / TEST', or ' / AUDIT'"
                        .to_string(),
                });
            }
        }
        let Some((heading, origin_phase)) = retry_handoff_heading(notes[index], task_id) else {
            continue;
        };
        let end = notes[index + 1..]
            .iter()
            .position(|line| line.trim_start().starts_with("#### "))
            .map(|offset| index + 1 + offset)
            .unwrap_or(notes.len());
        let block = &notes[index + 1..end];
        let status =
            handoff_field(block, "Status").ok_or_else(|| RetryHandoffError::Malformed {
                task_id: task_id.to_string(),
                heading: heading.clone(),
                reason: "missing Status field".to_string(),
            })?;
        if status == "RESOLVED" {
            continue;
        }
        if status != "OPEN" {
            return Err(RetryHandoffError::Malformed {
                task_id: task_id.to_string(),
                heading,
                reason: "Status must be OPEN or RESOLVED".to_string(),
            });
        }
        let problem =
            handoff_field(block, "Problem").ok_or_else(|| RetryHandoffError::Malformed {
                task_id: task_id.to_string(),
                heading: heading.clone(),
                reason: "missing Problem field".to_string(),
            })?;
        let next_human_step = handoff_field(block, "Next human step").ok_or_else(|| {
            RetryHandoffError::Malformed {
                task_id: task_id.to_string(),
                heading: heading.clone(),
                reason: "missing Next human step field".to_string(),
            }
        })?;
        open.push(OpenRetryHandoff {
            heading,
            origin_phase,
            problem,
            next_human_step,
        });
    }

    match open.len() {
        0 => Err(RetryHandoffError::NotFound {
            task_id: task_id.to_string(),
        }),
        1 => Ok(open.remove(0)),
        2 => {
            let implement_count = open
                .iter()
                .filter(|handoff| handoff.origin_phase == "IMPLEMENT")
                .count();
            match open
                .iter()
                .position(|handoff| handoff.origin_phase == "IMPLEMENT")
            {
                Some(index) if implement_count == 1 => Ok(open.swap_remove(index)),
                _ => Err(RetryHandoffError::Ambiguous {
                    task_id: task_id.to_string(),
                    headings: open.into_iter().map(|handoff| handoff.heading).collect(),
                }),
            }
        }
        _ => Err(RetryHandoffError::Ambiguous {
            task_id: task_id.to_string(),
            headings: open.into_iter().map(|handoff| handoff.heading).collect(),
        }),
    }
}

/// Extract only the stable authority fields that may distinguish one fix
/// attempt from another.
pub fn extract_fix_authority_inputs(
    prompt_body: &str,
    task_id: &str,
    executor_phase: &str,
    agent_contract: &str,
) -> Result<FixAuthorityInputs, PipelineError> {
    let handoff = extract_open_retry_handoff(prompt_body, task_id)
        .map_err(|error| PipelineError::Dispatch(error.to_string()))?;
    Ok(FixAuthorityInputs {
        task_id: task_id.to_string(),
        executor_phase: executor_phase.to_string(),
        handoff_heading: handoff.heading,
        task_goal: extract_plan_task_goal(prompt_body, task_id)?,
        affected_files: parse_plan_task_files(prompt_body, task_id)?,
        problem: handoff.problem,
        next_human_step: handoff.next_human_step,
        agent_contract: agent_contract.to_string(),
    })
}

/// Extract the plan slug from a prompt path (e.g. `.dev/plans/<slug>.prompt.md` -> `<slug>`).
pub fn extract_plan_slug(prompt_path: &str) -> String {
    let filename = prompt_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(prompt_path);
    let slug = filename
        .strip_suffix(".prompt.md")
        .or_else(|| filename.strip_suffix(".md"))
        .unwrap_or(filename);
    slug.to_string()
}

/// Caller-supplied context for [`assemble_task_spec`] (git/clock are inputs so the
/// assembly is pure).
#[derive(Debug, Clone)]
pub struct TaskSpecInput<'a> {
    pub task_scope: &'a str,
    pub phase: &'a str,
    pub prompt_path: &'a str,
    pub prompt_body: &'a str,
    pub generated: &'a str,
    pub git_branch: &'a str,
    pub git_head: &'a str,
    /// Semicolon-separated convention file paths, or `None` to omit the block.
    pub convention_hints: Option<&'a str>,
    /// Deterministic receipt file the executor must write its phase summary to,
    /// or `None` to omit the receipt clause. The dispatch receipt is a liveness
    /// signal for all three dispatched phases (implement, test, audit).
    pub receipt_path: Option<&'a str>,
    /// Caller-read agent contract body (the exact bytes of the resolved
    /// `agent_contract_rel(phase)` file), rendered verbatim under
    /// `## Agent Contract` when present. `None` keeps the legacy control-node
    /// file-reference rendering.
    pub agent_contract_body: Option<&'a str>,
    /// A retry round injects the orchestrator's unique OPEN handoff into the
    /// task goal. `false` preserves the existing spec byte-for-byte.
    pub fix_mode: bool,
}

/// The assembled spec plus the transient output filename and size signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    pub markdown: String,
    pub out_file_name: String,
    pub byte_len: usize,
    pub exceeds_size_target: bool,
}

/// Assemble the task spec markdown for one task+phase. Mirrors the legacy
/// `New-TaskSpec.ps1` template.
pub fn assemble_task_spec(input: &TaskSpecInput<'_>) -> Result<TaskSpec, PipelineError> {
    assemble_task_spec_with(input)
}

/// Assemble the isolated audit smoke task with its minimal receipt contract.
pub fn assemble_smoke_task_spec(input: &TaskSpecInput<'_>) -> Result<TaskSpec, PipelineError> {
    if input.task_scope != "T-SMOKE"
        || !input.phase.eq_ignore_ascii_case("audit")
        || input.fix_mode
        || input.receipt_path.is_none_or(|path| path.trim().is_empty())
    {
        return Err(PipelineError::Dispatch(
            "smoke assembly requires audit T-SMOKE, a nonempty receipt path, and fix mode off"
                .to_string(),
        ));
    }
    let task_goal = extract_task_goal(input.prompt_body, input.task_scope)
        .map_err(|error| PipelineError::Dispatch(error.to_string()))?;
    let affected = extract_affected_files(input.prompt_body, input.task_scope);
    assemble_task_spec_render(input, task_goal, affected, None, ReceiptPolicy::Smoke)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReceiptPolicy {
    General,
    Smoke,
}

/// Assemble a spec from a canonical task in a plan's `## Tasks` section.
///
/// The allowlist comes only from the task's canonical Files field, so a missing,
/// empty or malformed field is an error.
pub fn assemble_plan_task_spec(input: &TaskSpecInput<'_>) -> Result<TaskSpec, PipelineError> {
    assemble_plan_task_spec_with_evidence(input, None)
}

/// Assemble a plan task spec and bind TEST/AUDIT receipt evidence to this dispatch.
pub fn assemble_plan_task_spec_with_evidence(
    input: &TaskSpecInput<'_>,
    evidence: Option<EvidenceBinding>,
) -> Result<TaskSpec, PipelineError> {
    let paths = parse_plan_task_files(input.prompt_body, input.task_scope)?;
    let mut task_goal = extract_plan_task_goal(input.prompt_body, input.task_scope)?;
    let mode = acceptance_mode(input.prompt_body, input.task_scope)?;
    if input.phase.eq_ignore_ascii_case("test") && mode != Some(AcceptanceMode::FinalOnly) {
        let plan_slug = extract_plan_slug(input.prompt_path);
        task_goal.push_str(&format!(
            "\n\n### Independent Behavior Probe\n\nWrite the canonical probe under `.dev/pipeline/{plan_slug}/{task}/red-proof/`, outside both red-proof checkouts. Choose its file name independently. Drive behavior through public symbols declared in this task's `Change` or existing public APIs, and assert observable results. Use the declared entry's public input and output data fields existing at the base commit. Never reference private structure or fields added by the task under test. Follow `principle-test-behavior-not-implementation` from pstack-claude, pinned at https://github.com/michael-denyer/pstack-claude/blob/190fc9a009491cbcfc04e25ef5b3c2d1fcf5ca8a/plugins/pstack/skills/principle-test-behavior-not-implementation/SKILL.md and cited in source Appendix A. Preserve the assertion and missing-symbol diagnostic rules, the non-zero test-selection requirement, and the pinned source in source Appendix A.",
            task = input.task_scope,
        ));
    }
    if input.phase.eq_ignore_ascii_case("test") && mode.is_some() {
        task_goal.push_str("\n\n### Versioned Acceptance\n\nImplement first, then validate the planned TP. Reuse applicable immutable execution results and run only uncovered obligations. Final-only requires no new independent probe or base checkout. Differential requires one unchanged probe, command and assertion at the declared base and final commits. Preserve the assertion and missing-symbol rules. Include one Acceptance Evidence: JSON object with version=1, mode, selected/completed case-ID arrays, failed=[], results containing immutable operation references, and differential=null for final-only. Differential adds base_commit, final_commit, command, probe_sha256, assertion, kind, base_outcome, final_outcome, diagnostics and declared_symbols. Nonzero selected cases must equal completed cases. Do not infer completion from exit 0 alone.");
    }
    assemble_task_spec_render(
        input,
        task_goal,
        strict_file_lines_for_paths(&input.prompt_body.lines().collect::<Vec<_>>(), &paths),
        evidence,
        ReceiptPolicy::General,
    )
}

fn assemble_task_spec_with(input: &TaskSpecInput<'_>) -> Result<TaskSpec, PipelineError> {
    let task_goal = extract_task_goal(input.prompt_body, input.task_scope)?;
    let affected = extract_affected_files(input.prompt_body, input.task_scope);
    assemble_task_spec_render(input, task_goal, affected, None, ReceiptPolicy::General)
}

fn assemble_task_spec_render(
    input: &TaskSpecInput<'_>,
    mut task_goal: String,
    affected: Vec<String>,
    evidence: Option<EvidenceBinding>,
    policy: ReceiptPolicy,
) -> Result<TaskSpec, PipelineError> {
    if input.fix_mode {
        let handoff = extract_open_retry_handoff(input.prompt_body, input.task_scope)
            .map_err(|error| PipelineError::Dispatch(error.to_string()))?;
        task_goal.push_str("\n\n### Fix Round — Binding Acceptance\n\n");
        task_goal.push_str(&format!(
            "This is a binding remediation acceptance from the OPEN {} handoff.\n\n- Problem: {}\n- Next human step: {}",
            handoff.origin_phase, handoff.problem, handoff.next_human_step
        ));
    }

    let affected_block = if affected.is_empty() {
        "(none parsed from the task) — modify ONLY the file(s) named in the Task Goal above. \
         Do NOT create or edit any other file."
            .to_string()
    } else {
        format!(
            "You may modify ONLY the files listed below. Editing, creating, or deleting any \
             other file is an out-of-scope boundary violation and will be rejected:\n\n{}",
            affected.join("\n")
        )
    };
    let affected_block = format!("{affected_block}\n\n{FORMATTER_SCOPE_BLOCK}");

    let effective_receipt = input.receipt_path.map(ToString::to_string);

    let mut write_back = if policy == ReceiptPolicy::Smoke {
        format!(
            "MANDATORY — write the smoke receipt to {}. The receipt must contain only `SMOKE_PASS`, optionally preceded by a dated heading `### [T-SMOKE] YYYY-MM-DD`. Write the receipt before you finish.",
            effective_receipt
                .as_deref()
                .expect("smoke receipt validated")
        )
    } else {
        write_back_instruction(input.phase, input.prompt_path, effective_receipt.as_deref())
    };
    if policy == ReceiptPolicy::General
        && matches!(input.phase.to_ascii_lowercase().as_str(), "test" | "audit")
    {
        write_back.push_str("\n\n");
        let mut receipt_instruction =
            phase_receipt_format_instruction(input.phase, input.task_scope, evidence.as_ref());
        if input.phase.eq_ignore_ascii_case("test") {
            if let Some(binding) = evidence
                .as_ref()
                .filter(|b| !b.criterion_bindings.is_empty())
            {
                receipt_instruction = receipt_instruction
                    .replace("schema_version=1", "schema_version=2")
                    .replace("\"schema_version\":1", "\"schema_version\":2")
                    .replace("gate_id, premise_id, premise_text, outcome, findings", "gate_id, premise_id, premise_text, outcome, findings, criterion_results")
                    .replace("\"findings\":[]}", "\"findings\":[],\"criterion_results\":[{\"tp_id\":\"<TP id>\",\"criterion_id\":\"<criterion id>\",\"outcome\":\"pass\",\"binding_sha256\":\"<dispatch binding SHA-256>\",\"evidence\":[\"<evidence>\"]}]}");
                receipt_instruction.push_str(&criterion_receipt_instruction(input, binding)?);
            }
        }
        write_back.push_str(&receipt_instruction);
    }
    let agent_rel = agent_contract_rel(input.phase);

    let convention_block = input
        .convention_hints
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|hints| {
            let bullets = hints
                .split(';')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "## Convention Files\n\nRead these files for coding conventions that apply to this task:\n\n{bullets}"
            )
        });

    let mut md = String::new();
    md.push_str(&format!(
        "# Task Spec: {} ({})\n\n",
        input.task_scope, input.phase
    ));
    md.push_str(&format!("Generated: {}\n", input.generated));
    md.push_str(&format!(
        "Git branch: {}  |  HEAD: {}\n",
        input.git_branch, input.git_head
    ));
    md.push_str(&format!("Source prompt: {}\n", input.prompt_path));
    md.push_str("\n---\n\n");
    md.push_str("## Dispatched Worker Boundary\n\n");
    md.push_str("**DO NOT run any `gal` subcommand and DO NOT load or execute any workflow `SKILL.md` file.**\n");
    md.push_str("The orchestrator owns and already satisfied the required gates.\n");
    md.push_str("This prohibition overrides any Entry Latch, Critical Stop Rule, or workflow-obedience instruction elsewhere, including in `AGENTS.md` or the `gal-pipeline` skill. Those are orchestrator duties.\n");
    md.push_str("Do this single scoped phase and stop.\n\n");
    md.push_str("## Task Goal\n\n");
    md.push_str(&task_goal);

    md.push_str("\n\n## Affected Files (allowlist — modify ONLY these)\n\n");
    md.push_str(&affected_block);
    md.push_str("\n\n## Write-Back Instruction\n\n");
    md.push_str(&write_back);
    md.push_str("\n\n");
    if let Some(ref cb) = convention_block {
        md.push_str(cb);
        md.push_str("\n\n");
    }
    md.push_str("## Writing Quality\n\n");
    md.push_str(WRITING_QUALITY_BLOCK);
    match (policy, input.agent_contract_body) {
        (ReceiptPolicy::Smoke, _) => {
            md.push_str("## Agent Contract\n\nPerform the smoke task and write the required receipt. Follow the affected-files allowlist and commit boundary.\n\n");
        }
        (ReceiptPolicy::General, Some(body)) => {
            md.push_str("## Agent Contract\n\n");
            md.push_str(body.trim_end());
            md.push_str("\n\n");
        }
        (ReceiptPolicy::General, None) => {
            md.push_str(&format!(
                "## Agent Contract\n\nFollow the instructions in: `{agent_rel}`\n\n"
            ));
        }
    }
    md.push_str("## IMPORTANT: Commit Boundary\n\n");
    md.push_str("**DO NOT run `git commit` or `git push`.**\n");
    md.push_str("The orchestrator commits after verifying write-back.\n\n");
    md.push_str("---\n*This spec is transient — discard after use.*\n");

    let byte_len = md.len();
    Ok(TaskSpec {
        out_file_name: format!("{}-{}.md", input.task_scope, input.phase.to_lowercase()),
        exceeds_size_target: byte_len > SPEC_SIZE_TARGET_BYTES,
        byte_len,
        markdown: md,
    })
}

fn phase_receipt_format_instruction(
    phase: &str,
    task_id: &str,
    evidence: Option<&EvidenceBinding>,
) -> String {
    let phase = phase.to_ascii_lowercase();
    let (markers, producer) = if phase == "test" {
        (
            "Write exactly one `Verdict:` field (`PASS`, `FAIL`, or `BLOCKED`) and one `Evidence:` or `Coverage:` field. Examples: `Verdict: PASS`, `Evidence: cargo test passed`.",
            "TESTER",
        )
    } else {
        (
            "Write exactly one marker: `<!-- AUDIT_REVIEW: CLEAR -->` or `<!-- AUDIT_REVIEW: FINDINGS-OPEN -->`. Also write `| File | Verdict | Note |` and, with `PROSE_AUDIT: required`, `| Lines | Verdict | Note |`.",
            "AUDITOR",
        )
    };
    let heading = format!("### [{task_id}] YYYY-MM-DD");
    let (attempt_id, prompt_sha256, head_sha, repair_round, fix_attempt) = match evidence {
        Some(binding) => (
            binding.attempt_id.as_str(),
            binding.prompt_sha256.as_str(),
            binding.head_sha.as_str(),
            binding.repair_round.to_string(),
            binding
                .implement_fix_attempt_id
                .as_deref()
                .unwrap_or("null")
                .to_string(),
        ),
        None => (
            "<dispatch attempt token>",
            "<SHA-256 of the execution prompt file>",
            "<full 40-character git rev-parse HEAD>",
            "0".to_string(),
            "null".to_string(),
        ),
    };
    let fix_attempt_json = if fix_attempt == "null" {
        "null".to_string()
    } else {
        format!("\"{fix_attempt}\"")
    };
    format!(
        "The first line MUST be exactly `{heading}`, unannotated. After line 1, use only `####`+ or fenced headings.\n\
         {markers}\n\
         Add one single-line `Pipeline Evidence:` JSON object. Top-level keys: {}. Gate keys: {}. Finding keys: {}.\n\
         Values: schema_version=1; task_id=`{task_id}`; repair_round=integer >=0; attempt_id=non-empty; implement_fix_attempt_id=null at round 0, else non-empty; prompt_sha256=64 hex; head_sha=full 40-char hex HEAD; producer=`{producer}`; executor_terminal_state=`completed`; security_gate=`pass` or `fail`; requires_out_of_allowlist_fix=boolean; gate outcome=`pass` or `fail`; finding severity=`critical`/`high`/`medium`/`low`, origin=`initial`/`fix-regression`/`missing-contract`/`pre-existing`, resolution=`open`/`fixed`/`dismissed`, evidence=non-empty array of non-empty strings.\n\
         Use this single-line shape with dispatch-bound JSON values: `Pipeline Evidence: {{\"schema_version\":1,\"task_id\":\"{task_id}\",\"repair_round\":{repair_round},\"attempt_id\":\"{attempt_id}\",\"implement_fix_attempt_id\":{fix_attempt_json},\"prompt_sha256\":\"{prompt_sha256}\",\"head_sha\":\"{head_sha}\",\"producer\":\"{producer}\",\"executor_terminal_state\":\"completed\",\"security_gate\":\"pass\",\"requires_out_of_allowlist_fix\":false,\"gates\":[{{\"gate_id\":\"<id>\",\"premise_id\":\"<id>\",\"premise_text\":\"<check premise>\",\"outcome\":\"pass\",\"findings\":[]}}]}}`.",
        PIPELINE_EVIDENCE_KEYS.join(", "),
        PIPELINE_GATE_KEYS.join(", "),
        PIPELINE_FINDING_KEYS.join(", "),
    )
}

fn criterion_receipt_instruction(
    input: &TaskSpecInput<'_>,
    binding: &EvidenceBinding,
) -> Result<String, PipelineError> {
    let mut result = format!(
        "\nTEST version 2 adds `criterion_results` to each gate. Each result has exactly these keys: {}. Use outcome `pass` or `fail` and a non-empty array of non-empty evidence strings. Report every declared (task_id, tp_id, criterion_id) combination exactly once in its declared gate. Do not add unknown or duplicate combinations, change a binding, or shrink its artifact set. The binding SHA-256 covers the UTF-8 JSON object shown below with keys sorted. If a supplied criterion has no listed combination, treat its mapping as unavailable, not passed.\nDispatch-bound criterion bindings and combinations:\n",
        PIPELINE_CRITERION_RESULT_KEYS.join(", ")
    );
    let mut in_test_plan = false;
    let mut columns = None;
    let mut fenced = false;
    let mut mappings = Vec::new();
    for line in input.prompt_body.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        if line.starts_with("## ") {
            in_test_plan = line == "## Test Plan";
            columns = None;
            continue;
        }
        if !in_test_plan || !line.starts_with('|') {
            continue;
        }
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if let (Some(id), Some(covers), Some(criteria)) = (
            cells.iter().position(|c| c.eq_ignore_ascii_case("ID")),
            cells.iter().position(|c| c.eq_ignore_ascii_case("Covers")),
            cells
                .iter()
                .position(|c| c.eq_ignore_ascii_case("Criteria")),
        ) {
            columns = Some((id, covers, criteria));
            continue;
        }
        let Some((id, covers, criteria)) = columns else {
            continue;
        };
        if cells.len() <= id.max(covers).max(criteria) || !cells[id].starts_with("TP-") {
            continue;
        }
        if !covers_task(cells[covers], input.task_scope) {
            continue;
        }
        let declarations: Vec<crate::report::CriterionDeclaration> =
            serde_json::from_str(cells[criteria]).map_err(|error| {
                PipelineError::Dispatch(format!(
                    "invalid test plan criterion declarations: {error}"
                ))
            })?;
        for declaration in declarations {
            if declaration.source_kind == crate::report::CriterionSource::Test {
                mappings.push((
                    cells[id].to_string(),
                    declaration.criterion_id,
                    declaration.gate_id,
                ));
            }
        }
    }
    for criterion in &binding.criterion_bindings {
        let value = serde_json::to_value(criterion)
            .and_then(|value| serde_json::to_vec(&value))
            .map_err(|error| PipelineError::Dispatch(error.to_string()))?;
        let digest = crate::usage::digest_bytes(&value);
        let json = String::from_utf8(value).expect("JSON is UTF-8");
        result.push_str(&format!("- binding_sha256={digest} binding={json}\n"));
        for (tp, id, gate) in mappings
            .iter()
            .filter(|(_, id, _)| id == &criterion.criterion_id)
        {
            result.push_str(&format!(
                "  - tp_id={tp} criterion_id={id} gate_id={gate} binding_sha256={digest}\n"
            ));
        }
    }
    Ok(result)
}

fn covers_task(covers: &str, task: &str) -> bool {
    covers.split(',').map(str::trim).any(|part| {
        if part == task {
            return true;
        }
        let Some((start, end)) = part.split_once("..") else { return false };
        let parse = |s: &str| s.trim().strip_prefix("T-")?.parse::<u64>().ok();
        matches!((parse(start), parse(end), parse(task)), (Some(a), Some(b), Some(n)) if a <= n && n <= b)
    })
}

/// Returns whether the control node owns semantic placement for a dispatched phase.
pub fn is_writeback_in_scope(phase: &str) -> bool {
    matches!(phase.to_ascii_lowercase().as_str(), "audit" | "test")
}

/// Opening bound of the reviewer fragment inside the canonical finalize contract.
pub const FINALIZE_REVIEW_CONTRACT_START: &str = "<!-- gal:finalize-review-contract:start -->";
/// Closing bound of the reviewer fragment inside the canonical finalize contract.
pub const FINALIZE_REVIEW_CONTRACT_END: &str = "<!-- gal:finalize-review-contract:end -->";

const FINALIZE_REVIEW_HEADING_PREFIX: &str = "### Finalize Review ";

/// Typed failure shape for plan-level review assembly and managed-block placement.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FinalizeReviewError {
    #[error("finalize-review input '{0}' is missing or invalid")]
    InvalidInput(&'static str),
    #[error("finalize contract has no {0} marker")]
    ContractMarkerMissing(&'static str),
    #[error("finalize contract has more than one {0} marker")]
    ContractMarkerDuplicate(&'static str),
    #[error("finalize contract marker '{0}' is not alone on its line")]
    ContractMarkerMalformed(&'static str),
    #[error("finalize contract end marker comes before its start marker")]
    ContractMarkersReversed,
    #[error("finalize contract reviewer fragment is empty")]
    ContractFragmentEmpty,
    #[error("review payload must start with a '### Finalize Review YYYY-MM-DD' heading")]
    InvalidHeading,
    #[error("review payload starts with a task heading, not the Finalize Review heading")]
    TaskHeading,
    #[error("review payload contains a heading outside the managed block: {0}")]
    OutOfBlockHeading(String),
    #[error("review payload leaves a code fence open")]
    UnclosedFence,
    #[error("prompt has {0} Finalize Review blocks under '## Review Results'")]
    DuplicateBlock(usize),
    #[error(transparent)]
    Pipeline(#[from] PipelineError),
}

/// The only source-plan sections a plan-level review may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizeReviewSources {
    pub goal: String,
    pub requirements: String,
    pub success_criteria: String,
    pub test_plan: String,
}

/// Pull exactly the four permitted sections out of a source plan. Every other
/// section (approval, review results, status, tasks, and so on) is dropped here,
/// so a caller cannot leak it into the reviewer spec by accident.
pub fn extract_finalize_review_sources(
    plan_body: &str,
) -> Result<FinalizeReviewSources, FinalizeReviewError> {
    let section = |header: &'static str| -> Result<String, FinalizeReviewError> {
        let (start, end) = destination_section(plan_body, header)?;
        let body = plan_body[start..end].trim();
        if body.is_empty() {
            return Err(FinalizeReviewError::InvalidInput(header));
        }
        Ok(body.to_string())
    };
    Ok(FinalizeReviewSources {
        goal: section("Goal")?,
        requirements: section("Requirements")?,
        success_criteria: section("Success Criteria")?,
        test_plan: section("Test Plan")?,
    })
}

/// Cut the bounded reviewer fragment out of the canonical finalize command body.
/// Missing, duplicate, inline, reversed, or empty bounds fail closed. The bytes
/// between the bound lines are returned unchanged apart from surrounding blank lines.
pub fn extract_finalize_review_contract(
    contract_body: &str,
) -> Result<String, FinalizeReviewError> {
    let mut start: Option<(usize, usize)> = None;
    let mut end: Option<(usize, usize)> = None;
    for (line_start, line_end, line) in fenced_lines(contract_body) {
        for (marker, slot, label) in [
            (FINALIZE_REVIEW_CONTRACT_START, &mut start, "start"),
            (FINALIZE_REVIEW_CONTRACT_END, &mut end, "end"),
        ] {
            if !line.contains(marker) {
                continue;
            }
            if line.trim() != marker {
                return Err(FinalizeReviewError::ContractMarkerMalformed(label));
            }
            if slot.is_some() {
                return Err(FinalizeReviewError::ContractMarkerDuplicate(label));
            }
            *slot = Some((line_start, line_end));
        }
    }
    let start = start.ok_or(FinalizeReviewError::ContractMarkerMissing("start"))?;
    let end = end.ok_or(FinalizeReviewError::ContractMarkerMissing("end"))?;
    if end.0 < start.1 {
        return Err(FinalizeReviewError::ContractMarkersReversed);
    }
    let fragment = contract_body[start.1..end.0].trim_matches(['\r', '\n']);
    if fragment.trim().is_empty() {
        return Err(FinalizeReviewError::ContractFragmentEmpty);
    }
    Ok(fragment.to_string())
}

/// Caller-supplied context for [`assemble_finalize_review_spec`]. Git and clock
/// values are inputs so the assembly stays pure. Nothing here names a task.
#[derive(Debug, Clone)]
pub struct FinalizeReviewSpecInput<'a> {
    pub plan_slug: &'a str,
    pub source_plan_path: &'a str,
    pub generated: &'a str,
    pub git_branch: &'a str,
    pub git_head: &'a str,
    pub sources: &'a FinalizeReviewSources,
    /// The canonical finalize command body. Only the bounded reviewer fragment is inlined.
    pub contract_body: &'a str,
    /// Provenance of `contract_body`, shown to the reviewer.
    pub contract_source: &'a str,
    /// The one line that names the evidence view the gate wrote, with its digest.
    pub evidence_view: &'a str,
    /// Deterministic receipt file, the only durable reviewer write target.
    pub receipt_path: &'a str,
}

/// The shape rules the finalize-check gate enforces on a review, stated for the
/// reviewer. Each entry follows `evaluate_finalize_review_for_selection` and
/// `validate_l4_cell` in the CLI crate, so change them together.
const FINALIZE_REVIEW_SHAPE_RULES: [&str; 8] = [
    "`## Review Results` holds exactly one `### Finalize Review ` heading, followed by a table whose header has the columns `Requirement`, `L1`, `L2`, `L3`, and `L4`. The data row count equals the number of lines in `## Requirements` that match `- [ ] R<digits> — ` or `- [x] R<digits> — `. Checked and unchecked boxes both count, and a requirement whose number carries a letter is not counted.",
    "Each layer cell is `PASS`, `FAIL`, or `N/A`, then `—` with one space on each side, then a non-empty explanation.",
    "Cell content must not contain the `|` character. The row is split at every `|`, so the extra columns are rejected as a cell format error or an L4 error.",
    "L1 cannot be `N/A`, and the four layer cells of a row cannot all be `N/A`.",
    "The text after the separator in an L4 cell is single-line JSON with no line break, code fence, or HTML comment marker. It is an object with only the keys `new-trust-boundaries` and `guard-preservation`, and each of these is an object with only `result`, `reason`, and `evidence`. `result` is `pass` or `not-applicable`, and `reason` is a non-empty string. `evidence` is a non-empty array of distinct `path:line` strings, also when `result` is `not-applicable`, and each entry names an existing file in the repository by its repository-relative path and an existing line number. When the L4 cell is `N/A`, both `result` values must be `not-applicable`. When it is `PASS`, they cannot both be `not-applicable`. It cannot be `FAIL`.",
    "The documentation L1 rule applies to a requirement row when every Test Plan row mapped to it has the Type `documentation`, `grep`, or `manual`, and either at least one of them is `documentation` or `grep`, or the verification layers of every task are only `contract-doc`. L1 of such a row must contain the words `diff` and `output` and cite every documentation command that was actually selected.",
    "A code span in L1 that contains an underscore and looks like an identifier must be found in a `.rs` file under `crates/`. This check is skipped when the repository has no `crates/` directory.",
    "Exactly one `Review Independence:` line follows the table. For a review produced through dispatch, its value must exactly equal the required value, which is `full` for a dispatched review and `DEGRADED_HOST_SUBAGENT` for a host-subagent review.",
];

fn require_line(value: &str, name: &'static str) -> Result<(), FinalizeReviewError> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(FinalizeReviewError::InvalidInput(name));
    }
    Ok(())
}

/// Assemble the fresh-context spec for the plan-level Sequence 1 review. It holds
/// the four permitted source sections, the evidence view reference, the bounded
/// reviewer fragment, and a receipt-only write instruction. It never reads the
/// execution prompt, so status, receipts, and verdict history cannot enter it.
pub fn assemble_finalize_review_spec(
    input: &FinalizeReviewSpecInput<'_>,
) -> Result<TaskSpec, FinalizeReviewError> {
    require_line(input.plan_slug, "plan_slug")?;
    require_line(input.source_plan_path, "source_plan_path")?;
    require_line(input.generated, "generated")?;
    require_line(input.git_branch, "git_branch")?;
    require_line(input.git_head, "git_head")?;
    require_line(input.contract_source, "contract_source")?;
    require_line(input.evidence_view, "evidence_view")?;
    require_line(input.receipt_path, "receipt_path")?;
    if input.evidence_view.contains('`') || input.receipt_path.contains('`') {
        return Err(FinalizeReviewError::InvalidInput(
            "backtick in evidence view or path",
        ));
    }
    let sources = input.sources;
    for (value, name) in [
        (&sources.goal, "goal"),
        (&sources.requirements, "requirements"),
        (&sources.success_criteria, "success_criteria"),
        (&sources.test_plan, "test_plan"),
    ] {
        if value.trim().is_empty() {
            return Err(FinalizeReviewError::InvalidInput(name));
        }
    }
    let fragment = extract_finalize_review_contract(input.contract_body)?;

    let mut md = String::new();
    md.push_str(&format!("# Finalize Review Spec: {}\n\n", input.plan_slug));
    md.push_str(&format!("Generated: {}\n", input.generated));
    md.push_str(&format!(
        "Git branch: {}  |  HEAD: {}\n",
        input.git_branch, input.git_head
    ));
    md.push_str(&format!("Source plan: {}\n", input.source_plan_path));
    md.push_str("\n---\n\n");
    md.push_str("## Dispatched Reviewer Boundary\n\n");
    md.push_str("You are the independent reviewer for Sequence 1 of the finalize procedure. Do the review below and stop.\n");
    md.push_str("DO NOT load or execute any workflow `SKILL.md` file. DO NOT run any `gal` subcommand that changes lifecycle or control-plane state, such as `pipeline`, `finalize`, `wrap-up`, or `init`.\n");
    md.push_str("Fresh context means a new session. It does not mean a different model or an isolated filesystem.\n\n");
    md.push_str("## Receipt-Only Scope\n\n");
    md.push_str(&format!(
        "The only durable file you may create or modify is the receipt `{}`. \
         Never commit, merge, tag, push, delete plans, or edit the execution prompt, the source plan, or `.dev/state.md`. \
         A review that finds no problem still ends with a receipt and no product change.\n\n",
        input.receipt_path
    ));
    md.push_str("## Permitted Source Sections\n\n");
    md.push_str("These four sections of the source plan are copied verbatim. They are the only plan text you may use. Read the branch diff and the working tree yourself as the contract below directs.\n\n");
    for (title, body) in [
        ("Goal", &sources.goal),
        ("Requirements", &sources.requirements),
        ("Success Criteria", &sources.success_criteria),
        ("Test Plan", &sources.test_plan),
    ] {
        md.push_str(&format!("### {title}\n\n{}\n\n", body.trim()));
    }
    md.push_str("## Evidence View\n\n");
    md.push_str(&format!("{}\n\n", input.evidence_view.trim()));
    md.push_str("## Finalize Review Contract\n\n");
    md.push_str(&format!("Source: {}\n\n", input.contract_source));
    md.push_str(&fragment);
    md.push_str("\n\n## Write-Back Instruction\n\n");
    md.push_str(&format!(
        "Do NOT edit the execution prompt. Where the contract above says to write into `## Review Results`, \
         write the same content to the receipt file instead: {receipt}\n\
         The first line MUST be `### Finalize Review YYYY-MM-DD`. Put no metadata or other preamble before it, and add no other heading of level 1 to 3.\n\
         The subsection holds the requirement table, the findings list, and exactly one `Review Independence: full` line.\n\
         The control node validates the receipt and places it under `## Review Results`.\n\n\
         MANDATORY — you MUST write the complete subsection, beginning with the heading on the first line, to the receipt file: {receipt}\n\
         This is the completion signal. The pipeline accepts this phase ONLY if that file exists and is non-empty. \
         If you do not write it, this phase is recorded as FAILED (no-receipt) no matter what else you did. \
         Write the receipt file before you finish.\n\n",
        receipt = input.receipt_path
    ));
    md.push_str("## Review Shape Rules\n\n");
    md.push_str("The finalize-check gate rejects a review that breaks any of these rules.\n\n");
    for rule in FINALIZE_REVIEW_SHAPE_RULES {
        md.push_str(&format!("- {rule}\n"));
    }
    md.push('\n');
    md.push_str("## Writing Quality\n\n");
    md.push_str(WRITING_QUALITY_BLOCK);
    md.push_str("## IMPORTANT: Commit Boundary\n\n");
    md.push_str("**DO NOT run `git commit` or `git push`.**\n");
    md.push_str("The orchestrator holds the commit boundary.\n\n");
    md.push_str("---\n*This spec is transient — discard after use.*\n");

    let byte_len = md.len();
    Ok(TaskSpec {
        out_file_name: "finalize-review.md".to_string(),
        exceeds_size_target: byte_len > SPEC_SIZE_TARGET_BYTES,
        byte_len,
        markdown: md,
    })
}

fn valid_review_heading(line: &str) -> bool {
    let Some(date) = line.trim_end().strip_prefix(FINALIZE_REVIEW_HEADING_PREFIX) else {
        return false;
    };
    date.len() == 10
        && date.as_bytes()[4] == b'-'
        && date.as_bytes()[7] == b'-'
        && date
            .bytes()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
}

fn validate_review_payload(payload: &str) -> Result<(), FinalizeReviewError> {
    let lines = fenced_lines(payload);
    let Some((_, _, first)) = lines.first() else {
        return Err(FinalizeReviewError::InvalidHeading);
    };
    if !valid_review_heading(first) {
        if first.trim_start().starts_with("### [") {
            return Err(FinalizeReviewError::TaskHeading);
        }
        return Err(FinalizeReviewError::InvalidHeading);
    }
    let mut in_fence = false;
    for (index, (_, _, line)) in lines.iter().enumerate() {
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        if index != 0 && !in_fence && unfenced_heading(line) {
            return Err(FinalizeReviewError::OutOfBlockHeading(
                line.trim().to_string(),
            ));
        }
    }
    if in_fence {
        return Err(FinalizeReviewError::UnclosedFence);
    }
    Ok(())
}

/// Install or replace the one managed `### Finalize Review <date>` subsection
/// under `## Review Results`. Every other byte of the prompt is preserved. The
/// function performs no I/O and leaves the input untouched on failure. Table and
/// citation validation belongs to the CLI evaluator, not here.
pub fn render_finalize_review_writeback(
    prompt_bytes: &[u8],
    payload_bytes: &[u8],
) -> Result<Vec<u8>, FinalizeReviewError> {
    let prompt = std::str::from_utf8(prompt_bytes)
        .map_err(|error| PipelineError::PromptUtf8(error.to_string()))?;
    let payload = std::str::from_utf8(payload_bytes)
        .map_err(|error| PipelineError::ReceiptUtf8(error.to_string()))?;
    validate_review_payload(payload)?;
    let payload = payload.trim_end();

    let (section_start, section_end) = destination_section(prompt, "Review Results")?;
    let section = &prompt[section_start..section_end];
    if let Some(last) = section.lines().rev().find(|line| !line.trim().is_empty()) {
        if last.trim_start().starts_with('|') && !last.trim_end().ends_with('|') {
            return Err(PipelineError::MalformedTableBoundary.into());
        }
    }

    let mut in_fence = false;
    let mut block_starts = Vec::new();
    let mut headings = Vec::new();
    for (start, _, line) in fenced_lines(prompt) {
        if start < section_start || start >= section_end {
            continue;
        }
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if line.trim_end() == FINALIZE_REVIEW_HEADING_PREFIX.trim_end()
            || line.starts_with(FINALIZE_REVIEW_HEADING_PREFIX)
        {
            block_starts.push(start);
        }
        if unfenced_heading(line) {
            headings.push(start);
        }
    }

    let mut rendered = Vec::with_capacity(prompt.len() + payload.len() + 2);
    match block_starts.as_slice() {
        [] => {
            rendered.extend_from_slice(&prompt.as_bytes()[..section_end]);
            if !rendered.ends_with(b"\n\n") {
                if rendered.ends_with(b"\n") {
                    rendered.push(b'\n');
                } else {
                    rendered.extend_from_slice(b"\n\n");
                }
            }
            rendered.extend_from_slice(payload.as_bytes());
            rendered.push(b'\n');
            if section_end < prompt.len() {
                rendered.push(b'\n');
            }
            rendered.extend_from_slice(&prompt.as_bytes()[section_end..]);
        }
        [block_start] => {
            let block_end = headings
                .iter()
                .copied()
                .find(|heading| heading > block_start)
                .unwrap_or(section_end);
            let old = &prompt[*block_start..block_end];
            let trailing = &old[old.trim_end().len()..];
            rendered.extend_from_slice(&prompt.as_bytes()[..*block_start]);
            rendered.extend_from_slice(payload.as_bytes());
            rendered
                .extend_from_slice(if trailing.is_empty() { "\n" } else { trailing }.as_bytes());
            rendered.extend_from_slice(&prompt.as_bytes()[block_end..]);
        }
        many => return Err(FinalizeReviewError::DuplicateBlock(many.len())),
    }
    Ok(rendered)
}

const L3_TABLE_COLUMNS: [&str; 6] = ["ID", "Claim", "Code", "Proof", "Verdict", "Commit"];

/// One row of the L3 table of an earlier managed review block.
struct L3Record {
    claim: String,
    code: String,
    proof: String,
    verdict: String,
    commit: String,
}

impl L3Record {
    /// True when the record holds a judgment of this claim, code and proof that can be carried
    /// forward.
    fn l3_record_holds(&self, row: &ClaimRow) -> bool {
        self.claim == row.claim
            && self.code == row.code
            && self.proof == l3_proof_text(&row.proof)
            && !self.verdict.is_empty()
            && !self.commit.is_empty()
    }
}

/// The IDs of the claims rows that the finalize review must compare again, in row order.
///
/// `prior` is the previous managed review block. A row is carried forward only when `prior`
/// holds a verdict for the same Claim, Code and Proof, no file that Code cites is in `changed_paths`
/// and, for a row that cites a test, every test file of `proof_files` is outside
/// `changed_paths`. A row that cites a test without a known test file is compared again.
pub fn l3_rows_needing_review(
    rows: &[ClaimRow],
    changed_paths: &BTreeSet<String>,
    prior: Option<&str>,
    proof_files: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<String> {
    let records = l3_prior_records(prior);
    rows.iter()
        .filter(|row| {
            let held = records
                .get(&row.id)
                .is_some_and(|record| record.l3_record_holds(row));
            let test_changed = match row.proof {
                ClaimProof::Rationale(_) => false,
                ClaimProof::Test { .. } | ClaimProof::MissingReference => proof_files
                    .get(&row.id)
                    .is_none_or(|files| files.is_empty() || !files.is_disjoint(changed_paths)),
            };
            !held || test_changed || l3_code_cites(&row.code, changed_paths)
        })
        .map(|row| row.id.clone())
        .collect()
}

/// The full L3 table of `rows`. `fresh` holds the ID, Verdict and Commit of each row that the
/// review agent compared. Another row keeps the verdict and commit of `prior` while its Claim,
/// Code and Proof are the same, and has empty cells otherwise.
pub fn merge_l3_verdicts(
    rows: &[ClaimRow],
    prior: Option<&str>,
    fresh: &[(String, String, String)],
) -> String {
    let records = l3_prior_records(prior);
    let mut table = format!(
        "| {} |\n|{}\n",
        L3_TABLE_COLUMNS.join(" | "),
        " --- |".repeat(L3_TABLE_COLUMNS.len())
    );
    for row in rows {
        let (verdict, commit) = fresh
            .iter()
            .find(|(id, _, _)| *id == row.id)
            .map(|(_, verdict, commit)| (verdict.as_str(), commit.as_str()))
            .or_else(|| {
                records
                    .get(&row.id)
                    .filter(|record| record.l3_record_holds(row))
                    .map(|record| (record.verdict.as_str(), record.commit.as_str()))
            })
            .unwrap_or_default();
        let proof = l3_proof_text(&row.proof);
        let cells = [
            row.id.as_str(),
            row.claim.as_str(),
            row.code.as_str(),
            proof.as_str(),
            verdict,
            commit,
        ]
        .map(l3_cell_text);
        table.push_str(&format!("| {} |\n", cells.join(" | ")));
    }
    table
}

/// The rows of the first L3 table of `prior` by ID. An ID that the table holds twice has no
/// record.
fn l3_prior_records(prior: Option<&str>) -> BTreeMap<String, L3Record> {
    let mut records = BTreeMap::new();
    let mut repeated = BTreeSet::new();
    let mut in_table = false;
    let mut in_fence = false;
    for line in prior.unwrap_or_default().lines() {
        if is_fence(line) {
            in_fence = !in_fence;
        }
        let line = line.trim();
        if in_fence || !line.starts_with('|') {
            if in_table {
                break;
            }
            continue;
        }
        let cells = l3_table_cells(line);
        if !in_table {
            in_table = cells == L3_TABLE_COLUMNS;
            continue;
        }
        // The separator line has only dashes and colons, which is no claim.
        let separator = cells
            .iter()
            .all(|cell| cell.chars().all(|ch| matches!(ch, '-' | ':')));
        let Ok([id, claim, code, proof, verdict, commit]) = <[String; 6]>::try_from(cells) else {
            continue;
        };
        if separator {
            continue;
        }
        let record = L3Record {
            claim,
            code,
            proof,
            verdict,
            commit,
        };
        if records.insert(id.clone(), record).is_some() {
            repeated.insert(id);
        }
    }
    records.retain(|id, _| !repeated.contains(id));
    records
}

/// Cells of one L3 table line. `\|` is a literal pipe inside a cell.
fn l3_table_cells(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = line.chars().peekable();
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

fn l3_cell_text(text: &str) -> String {
    text.replace(['\r', '\n'], " ").replace('|', "\\|")
}

/// The Proof cell of a claims row in one canonical spelling.
fn l3_proof_text(proof: &ClaimProof) -> String {
    match proof {
        ClaimProof::Test { package, case } => format!("test: {package} {case}"),
        ClaimProof::MissingReference => "test:".to_string(),
        ClaimProof::Rationale(reason) => format!("rationale: {reason}").trim_end().to_string(),
    }
}

/// The IDs of the claims rows whose Code cell names none of `tracked_paths`, in row order. No
/// later change of a file selects such a row, so the finalize review must compare it again.
pub fn l3_rows_without_code_path(
    rows: &[ClaimRow],
    tracked_paths: &BTreeSet<String>,
) -> Vec<String> {
    rows.iter()
        .filter(|row| !l3_code_cites(&row.code, tracked_paths))
        .map(|row| row.id.clone())
        .collect()
}

/// True when the Code cell cites one of `changed_paths`. A cited file is a path, or the end of
/// a path after a `/`, with an optional `:line` suffix. A cited directory ends with `/`.
fn l3_code_cites(code: &str, changed_paths: &BTreeSet<String>) -> bool {
    code.split(|ch: char| ch.is_whitespace() || ",;()[]{}<>\"'`，；、（）".contains(ch))
        .filter_map(|token| {
            let token = token.split([':', '#']).next()?.replace('\\', "/");
            let token = token.trim_start_matches("./").trim_end_matches('.');
            (!token.is_empty()).then(|| token.to_string())
        })
        .any(|token| {
            changed_paths.iter().any(|path| {
                if token.ends_with('/') {
                    path.starts_with(&token)
                } else {
                    path.strip_suffix(&token)
                        .is_some_and(|head| head.is_empty() || head.ends_with('/'))
                }
            })
        })
}

/// Length-prefixed binary framing: `u64be(len) || bytes`.
pub fn lp(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(&(data.len() as u64).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// List binary framing: `u64be(count) || LP(item_1) || ... || LP(item_N)`.
pub fn list<T: AsRef<[u8]>>(items: &[T]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(items.len() as u64).to_be_bytes());
    for item in items {
        out.extend_from_slice(&lp(item.as_ref()));
    }
    out
}

/// Converts `\r\n` to `\n` and applies Unicode NFC normalization.
pub fn normalize_canonical_text(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let lf = text.replace("\r\n", "\n");
    lf.nfc().collect::<String>()
}

/// Encode raw bytes to unpadded base64url string (RFC 4648 URL safe, no padding).
pub fn encode_base64url_unpadded(data: &[u8]) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    URL_SAFE_NO_PAD.encode(data)
}

/// Decode an unpadded base64url string to raw bytes. Fails if invalid or padded.
pub fn decode_base64url_unpadded(encoded: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    URL_SAFE_NO_PAD.decode(encoded.as_bytes())
}

/// Validates that a path is a repository-relative, regular-file-or-missing path
/// using forward slashes with no absolute, dotted (`.` / `..`), glob, or directory markers.
pub fn validate_repo_path(path: &str) -> Result<String, String> {
    let p = path.trim();
    if p.is_empty() {
        return Err("path cannot be empty".to_string());
    }
    if p.contains('\\') {
        return Err(format!("path '{p}' contains backslashes"));
    }
    if p.starts_with('/') || (p.len() >= 2 && p.chars().nth(1) == Some(':')) {
        return Err(format!("path '{p}' is absolute"));
    }
    if p.ends_with('/') {
        return Err(format!("path '{p}' is a directory"));
    }
    if p.contains('*') || p.contains('?') {
        return Err(format!("path '{p}' contains glob characters"));
    }
    for comp in p.split('/') {
        if comp == "." || comp == ".." {
            return Err(format!("path '{p}' contains '.' or '..' components"));
        }
    }
    Ok(p.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_task(n: u32) -> String {
        format!("T-{n:02}")
    }

    #[test]
    fn commit_note_hash_extracts_only_hex() {
        let tid = |n: u32| format!("T-{n:02}");
        assert_eq!(
            commit_note_hash(&format!("- [x] {} — do thing. *(ff62d9c)*", tid(1))),
            Some("ff62d9c".to_string())
        );
        assert_eq!(
            commit_note_hash(&format!("- [x] {} — verify. *(verify-only)*", tid(5))),
            None
        );
        assert_eq!(
            commit_note_hash(&format!("- [ ] {} — pending *(ff62d9c)*", tid(2))),
            None
        );
    }

    fn hashes(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn commit_note_hashes_reads_every_token_of_a_star_group() {
        assert_eq!(
            commit_note_hashes(&format!("- [x] {} — a. *(ff62d9c)*", fixture_task(1))),
            hashes(&["ff62d9c"])
        );
        assert_eq!(
            commit_note_hashes(&format!(
                "- [x] {} — a. *(ff62d9c, 8de46d82a)*",
                fixture_task(1)
            )),
            hashes(&["ff62d9c", "8de46d82a"])
        );
        // Commas with and without whitespace mix in one list.
        assert_eq!(
            commit_note_hashes(&format!(
                "- [x] {} — a. *(ff62d9c,8de46d82a,  0123456789abcdef)*",
                fixture_task(1)
            )),
            hashes(&["ff62d9c", "8de46d82a", "0123456789abcdef"])
        );
        // One bad token makes the group no note. So does a short, long or empty token.
        for note in [
            "*(ff62d9c, verify-only)*",
            "*(ff62d9c, abc12)*",
            "*(ff62d9c, )*",
            "*(ff62d9c,, 8de46d82a)*",
            &format!("*(ff62d9c, {})*", "a".repeat(41)),
        ] {
            assert!(
                commit_note_hashes(&format!("- [x] {} — a. {note}", fixture_task(1))).is_empty(),
                "{note}"
            );
        }
        // A forty-digit id is the longest accepted token.
        let full = "a".repeat(40);
        assert_eq!(
            commit_note_hashes(&format!("- [x] {} — a. *({full})*", fixture_task(1))),
            vec![full]
        );
    }

    #[test]
    fn commit_note_hashes_reads_the_backtick_form() {
        assert_eq!(
            commit_note_hashes(&format!("- [x] {} — a (`55bb5266`)", fixture_task(7))),
            hashes(&["55bb5266"])
        );
        assert_eq!(
            commit_note_hashes(&format!(
                "- [x] {} — a (`55bb5266`, `bdb457b95`)",
                fixture_task(7)
            )),
            hashes(&["55bb5266", "bdb457b95"])
        );
        assert_eq!(
            commit_note_hashes(&format!(
                "- [x] {} — a (`55bb5266`,`bdb457b95`)",
                fixture_task(7)
            )),
            hashes(&["55bb5266", "bdb457b95"])
        );
        // Every token needs its own backticks, and the backtick text has to be hex.
        for note in [
            "(`55bb5266`, bdb457b95)",
            "(`55bb5266, bdb457b95`)",
            "(`55bb5266`, `verify-only`)",
            "(`55bb5266`, ``)",
            "(`55bb5266`",
        ] {
            assert!(
                commit_note_hashes(&format!("- [x] {} — a {note}", fixture_task(7))).is_empty(),
                "{note}"
            );
        }
    }

    #[test]
    fn commit_note_hashes_takes_the_later_group_in_either_order() {
        assert_eq!(
            commit_note_hashes(&format!(
                "- [x] {} — a *(1111111)* (`2222222`)",
                fixture_task(2)
            )),
            hashes(&["2222222"])
        );
        assert_eq!(
            commit_note_hashes(&format!(
                "- [x] {} — a (`1111111`) *(2222222)*",
                fixture_task(2)
            )),
            hashes(&["2222222"])
        );
        // A later group that fails is not replaced by the earlier one.
        assert!(commit_note_hashes(&format!(
            "- [x] {} — a *(1111111)* (`verify-only`)",
            fixture_task(2)
        ))
        .is_empty());
        assert!(commit_note_hashes(&format!(
            "- [x] {} — a (`1111111`) *(verify-only)*",
            fixture_task(2)
        ))
        .is_empty());
    }

    #[test]
    fn commit_note_hashes_ignores_plain_parentheses_and_unchecked_lines() {
        assert!(
            commit_note_hashes(&format!("- [x] {} — a (verify-only)", fixture_task(3))).is_empty()
        );
        assert!(commit_note_hashes(&format!("- [x] {} — a (ff62d9c)", fixture_task(3))).is_empty());
        assert!(commit_note_hashes(&format!("- [x] {} — a", fixture_task(3))).is_empty());
        assert!(
            commit_note_hashes(&format!("- [ ] {} — a *(ff62d9c)*", fixture_task(3))).is_empty()
        );
        assert!(
            commit_note_hashes(&format!("- [ ] {} — a (`ff62d9c`)", fixture_task(3))).is_empty()
        );
        assert!(commit_note_hashes(&format!("{} — a *(ff62d9c)*", fixture_task(3))).is_empty());
        // Plain parentheses after the note do not hide it.
        assert_eq!(
            commit_note_hashes(&format!(
                "- [x] {} — a (see R13) *(ff62d9c)*",
                fixture_task(3)
            )),
            hashes(&["ff62d9c"])
        );
    }

    fn acceptance_evidence_shape_error(evidence: &str) -> String {
        let task = format!("T-{:02}", 1);
        let prompt = format!(
            "# Plan\n\n## Tasks\n- [ ] {task} — final validation.\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n"
        );
        let receipt =
            format!("### [{task}] 2026-11-18\nVerdict: PASS\nAcceptance Evidence: {evidence}\n");
        match validate_acceptance_evidence(&prompt, &task, &receipt) {
            Err(PipelineError::Dispatch(message)) => message,
            other => panic!("expected a dispatch error, got {other:?}"),
        }
    }

    #[test]
    fn acceptance_evidence_shape_names_field_when_results_is_object() {
        let message = acceptance_evidence_shape_error(
            r#"{"version":1,"mode":"final-only","selected":["case"],"completed":["case"],"failed":[],"results":{"path":"result.json"},"differential":null}"#,
        );
        assert!(message.contains("`results`"), "{message}");
    }

    #[test]
    fn acceptance_evidence_shape_names_field_and_index_when_item_is_object() {
        let message = acceptance_evidence_shape_error(
            r#"{"version":1,"mode":"final-only","selected":["case",{"name":"x"}],"completed":["case"],"failed":[],"results":["result.json"],"differential":null}"#,
        );
        assert!(message.contains("`selected[1]`"), "{message}");
    }

    #[test]
    fn acceptance_evidence_shape_names_field_when_selected_is_not_array() {
        let message = acceptance_evidence_shape_error(
            r#"{"version":1,"mode":"final-only","selected":"case","completed":["case"],"failed":[],"results":["result.json"],"differential":null}"#,
        );
        assert!(message.contains("`selected`"), "{message}");
        assert!(message.contains("array"), "{message}");
    }

    #[test]
    fn acceptance_evidence_shape_names_field_when_array_is_empty() {
        let message = acceptance_evidence_shape_error(
            r#"{"version":1,"mode":"final-only","selected":["case"],"completed":[],"failed":[],"results":["result.json"],"differential":null}"#,
        );
        assert!(message.contains("`completed`"), "{message}");
        assert!(message.contains("must not be empty"), "{message}");
    }

    #[test]
    fn acceptance_evidence_shape_names_unequal_item_and_index() {
        let message = acceptance_evidence_shape_error(
            r#"{"version":1,"mode":"final-only","selected":["a","b"],"completed":["a","c"],"failed":[],"results":["result.json"],"differential":null}"#,
        );
        assert!(message.contains("`selected[1]`"), "{message}");
        assert!(message.contains("`b`"), "{message}");
    }

    #[test]
    fn acceptance_evidence_shape_accepts_valid_input() {
        let task = format!("T-{:02}", 1);
        let prompt = format!(
            "# Plan\n\n## Tasks\n- [ ] {task} — final validation.\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n"
        );
        let receipt = format!(
            "### [{task}] 2026-11-18\nVerdict: PASS\nAcceptance Evidence: {{\"version\":1,\"mode\":\"final-only\",\"selected\":[\"case\"],\"completed\":[\"case\"],\"failed\":[],\"results\":[\"result.json\"],\"differential\":null}}\n"
        );
        validate_acceptance_evidence(&prompt, &task, &receipt).unwrap();
    }

    // Composed task identifiers exercise the real format without leaving stale plan references.
    fn tid(n: u32) -> String {
        format!("T-{:03}", n)
    }

    fn prompt() -> String {
        format!(
            "\
# Plan Prompt

## Files to Create or Modify

- [CREATE] `crates/pipeline/src/lib.rs`: orchestration scaffold.
- [MODIFY] `crates/cli/src/main.rs`: wire `gal pipeline`.
- [MODIFY] `plugins/gal-core/agents/agents.md`: contract surface.

## Tasks

P0
- [x] **{freeze}** — Freeze fixtures.

- [ ] **{orch}** — Port orchestration into `crates/pipeline/src/lib.rs`; parity.
  - sub-detail: compose `dispatch` and do not rebuild stage.
  - also touch `crates/cli/src/main.rs` later.
- [ ] **{spec}** — Port task-spec (`New-TaskSpec`) into `pipeline`.

## Test Plan

| ID | Type |
",
            freeze = tid(1),
            orch = tid(3),
            spec = tid(4),
        )
    }

    #[test]
    fn extracts_multiline_task_block_until_next_task() {
        let goal = extract_task_goal(&prompt(), &tid(3)).unwrap();
        assert!(goal.starts_with(&format!("- [ ] **{}** — Port orchestration", tid(3))));
        assert!(goal.contains("sub-detail: compose `dispatch`"));
        assert!(goal.contains("also touch `crates/cli/src/main.rs` later."));
        assert!(!goal.contains(&tid(4)));
    }

    #[test]
    fn per_task_affected_files_use_backtick_paths_from_block() {
        let files = extract_affected_files(&prompt(), &tid(3));
        assert_eq!(files.len(), 2);
        assert!(files[0].contains("crates/pipeline/src/lib.rs"));
        assert!(files[1].contains("crates/cli/src/main.rs"));
        assert!(files.iter().all(|f| !f.contains("agents.md")));
    }

    #[test]
    fn affected_files_fall_back_to_full_section_when_block_names_none() {
        let prompt = format!(
            "\
## Files to Create or Modify

- `crates/base/src/lib.rs`
- `crates/dispatch/src/lib.rs`

## Tasks

- [ ] **{}** — A task that names no backtick paths at all.
",
            tid(9)
        );
        let files = extract_affected_files(&prompt, &tid(9));
        assert_eq!(files.len(), 2);
        assert!(files[0].contains("crates/base/src/lib.rs"));
        assert!(files[1].contains("crates/dispatch/src/lib.rs"));
    }

    // template-shape prompt (task-block backtick paths + Files section, no
    // `Affected:`, no `## Affected Files`) → non-empty bare-path set.
    #[test]
    fn extract_affected_file_paths_returns_bare_paths_from_task_block() {
        let paths = extract_affected_file_paths(&prompt(), &tid(3));
        assert!(paths.iter().any(|p| p == "crates/pipeline/src/lib.rs"));
        assert!(paths.iter().any(|p| p == "crates/cli/src/main.rs"));
        assert!(paths
            .iter()
            .all(|p| !p.contains('`') && !p.starts_with('-')));
        assert!(paths.iter().all(|p| !p.contains("agents.md")));
    }

    #[test]
    fn bare_root_level_filenames_with_known_extensions_are_recognized() {
        assert!(looks_like_bare_filename("CLAUDE.md"));
        assert!(looks_like_bare_filename("AGENTS.md"));
        assert!(looks_like_bare_filename("Cargo.toml"));
        assert!(looks_like_bare_filename("structure-map.ndjson"));
    }

    #[test]
    fn bare_tokens_without_a_recognized_extension_are_not_paths() {
        assert!(!looks_like_bare_filename("example.com"));
        assert!(!looks_like_bare_filename("cargo test"));
        assert!(!looks_like_bare_filename("finalize_hygiene"));
        assert!(!looks_like_bare_filename(""));
        assert!(!looks_like_bare_filename(".md"));
    }

    #[test]
    fn backtick_paths_extracts_root_level_bare_filenames() {
        let text = "Targets: `CLAUDE.md`, `AGENTS.md`.";
        let paths = backtick_paths(text);
        assert!(paths.iter().any(|p| p == "CLAUDE.md"));
        assert!(paths.iter().any(|p| p == "AGENTS.md"));
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn backtick_paths_expands_one_brace_group_into_each_variant() {
        let text = "Files: `crates/cli/src/commands/{boundary_check,converge_check}.rs`";
        let paths = backtick_paths(text);
        assert!(paths
            .iter()
            .any(|p| p == "crates/cli/src/commands/boundary_check.rs"));
        assert!(paths
            .iter()
            .any(|p| p == "crates/cli/src/commands/converge_check.rs"));
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn backtick_paths_expands_two_sequential_brace_groups_as_cross_product() {
        let text = "Files: `crates/{cli,dispatch}/src/{a,b}.rs`";
        let paths = backtick_paths(text);
        for expected in [
            "crates/cli/src/a.rs",
            "crates/cli/src/b.rs",
            "crates/dispatch/src/a.rs",
            "crates/dispatch/src/b.rs",
        ] {
            assert!(paths.iter().any(|p| p == expected), "missing {expected}");
        }
        assert_eq!(paths.len(), 4);
    }

    #[test]
    fn backtick_paths_treats_unbalanced_brace_group_as_one_literal() {
        let text = "Files: `crates/cli/src/commands/{boundary_check.rs`";
        let paths = backtick_paths(text);
        assert_eq!(paths, vec!["crates/cli/src/commands/{boundary_check.rs"]);
    }

    #[test]
    fn backtick_paths_treats_nested_brace_group_as_one_literal() {
        let text = "Files: `crates/cli/{a,{b,c}}.rs`";
        let paths = backtick_paths(text);
        assert_eq!(paths, vec!["crates/cli/{a,{b,c}}.rs"]);
    }

    #[test]
    fn backtick_paths_treats_empty_brace_group_as_one_literal() {
        let text = "Files: `crates/cli/{}.rs`";
        let paths = backtick_paths(text);
        assert_eq!(paths, vec!["crates/cli/{}.rs"]);
    }

    #[test]
    fn backtick_paths_leaves_brace_free_paths_unaffected() {
        let text = "Files: `crates/cli/src/commands/dispatch.rs`";
        let paths = backtick_paths(text);
        assert_eq!(paths, vec!["crates/cli/src/commands/dispatch.rs"]);
    }

    #[test]
    fn command_span_exclusion_drops_only_the_excluded_span() {
        let text = "Edit `crates/a/src/lib.rs` and `crates/a/src/my file.rs`, then run `cargo test -p a/b`.";
        let paths = backtick_paths_excluding(text, &|raw| raw.trim_start().starts_with("cargo "));
        assert_eq!(
            paths,
            vec!["crates/a/src/lib.rs", "crates/a/src/my file.rs"]
        );
    }

    #[test]
    fn command_span_exclusion_drops_every_brace_variant_of_an_excluded_span() {
        let text = "Files: `crates/{cli,dispatch}/src/a.rs` and `tools/{x,y}/run.sh`";
        let paths = backtick_paths_excluding(text, &|raw| raw.starts_with("tools/"));
        assert_eq!(
            paths,
            vec!["crates/cli/src/a.rs", "crates/dispatch/src/a.rs"]
        );
    }

    #[test]
    fn command_span_exclusion_with_no_exclusion_matches_existing_results() {
        let text = "Targets: `crates/a/src/lib.rs`, `CLAUDE.md`, `crates/{b,c}/x.rs`, `cargo test -p a/b`.";
        assert_eq!(
            backtick_paths_excluding(text, &|_| false),
            backtick_paths(text)
        );
    }

    #[test]
    fn extract_affected_file_paths_falls_back_to_files_section() {
        let prompt = format!(
            "\
## Files to Create or Modify

- `crates/base/src/lib.rs`
- `crates/dispatch/src/lib.rs`

## Tasks

- [ ] **{}** — A task that names no backtick paths at all.
",
            tid(9)
        );
        let paths = extract_affected_file_paths(&prompt, &tid(9));
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().any(|p| p == "crates/base/src/lib.rs"));
        assert!(paths.iter().any(|p| p == "crates/dispatch/src/lib.rs"));
    }

    #[test]
    fn strict_plan_extraction_rejects_malformed_task_without_file_fallback() {
        let id = format!("T-{:02}", 7);
        let prompt = format!(
            "## Files to Create or Modify\n\n- `src/allowed.rs`\n\n## Tasks\n\n- [ ] {id}x malformed `src/leak.rs`\n"
        );
        assert!(extract_plan_task_goal(&prompt, &id).is_err());
        assert!(parse_plan_task_files(&prompt, &id).is_err());
        assert_eq!(
            extract_affected_file_paths(&prompt, &id),
            vec!["src/allowed.rs"]
        );
    }

    #[test]
    fn strict_plan_extraction_rejects_malformed_neighbor_for_every_bullet_prefix() {
        let id = format!("T-{:02}", 1);
        let next = format!("T-{:02}", 2);
        let neighbors = [
            format!("- [ ] {next}x malformed `src/forbidden.rs`"),
            format!("-[ ] {next}x malformed `src/forbidden.rs`"),
            format!("-\t[ ] {next}x malformed `src/forbidden.rs`"),
            format!("-   [ ] {next}x malformed `src/forbidden.rs`"),
            format!("  -[ ] {next}x malformed `src/forbidden.rs`"),
            format!("-[X] {next} uppercase `src/forbidden.rs`"),
            format!("- [X] {next} uppercase `src/forbidden.rs`"),
            format!("* [ ] {next} star bullet `src/forbidden.rs`"),
            format!("+ [ ] {next} plus bullet `src/forbidden.rs`"),
            format!("*[ ] {next} star bullet `src/forbidden.rs`"),
        ];
        for neighbor in &neighbors {
            let prompt = format!(
                "## Files to Create or Modify\n\n- `src/allowed.rs`\n- `src/forbidden.rs`\n\n## Tasks\n\n- [ ] {id} allowed `src/allowed.rs`\n  - **Files**: `src/allowed.rs`\n{neighbor}\n"
            );
            assert!(
                extract_plan_task_goal(&prompt, &id).is_err(),
                "goal accepted: {neighbor:?}"
            );
            assert!(parse_plan_task_files(&prompt, &id).is_err());
            let input = TaskSpecInput {
                task_scope: &id,
                phase: "implement",
                prompt_path: "P",
                prompt_body: &prompt,
                generated: "G",
                git_branch: "main",
                git_head: "deadbee",
                convention_hints: None,
                receipt_path: None,
                agent_contract_body: None,
                fix_mode: false,
            };
            assert!(
                assemble_plan_task_spec(&input).is_err(),
                "assembly accepted: {neighbor:?}"
            );
        }
    }

    #[test]
    fn strict_plan_extraction_keeps_valid_unspaced_and_tab_bullets() {
        let id = format!("T-{:02}", 1);
        let next = format!("T-{:02}", 2);
        for neighbor in [
            format!("-[ ] {next} valid `src/next.rs`"),
            format!("-\t[x] {next} valid `src/next.rs`"),
        ] {
            let prompt = format!(
                "## Tasks\n\n- [ ] {id} allowed\n  - **Files**: `src/allowed.rs`\n{neighbor}\n"
            );
            assert_eq!(
                parse_plan_task_files(&prompt, &id).unwrap(),
                vec!["src/allowed.rs"]
            );
        }
    }

    #[test]
    fn strict_plan_extraction_ignores_fenced_task_duplicates_and_files() {
        for (open, close) in [("```rust", "```"), ("~~~rust", "~~~")] {
            let id = format!("T-{:02}", 12);
            let prompt = format!(
                "## Examples\n\n{open}\n## Tasks\n- [ ] {id} — fenced duplicate `src/fenced.rs`\n{close}\n\n## Files to Create or Modify\n\n- `src/fenced.rs`\n- `src/real.rs`\n\n## Tasks\n\n- [ ] {id} — real task\n  - **Files**: `src/real.rs`\n"
            );

            let goal = extract_plan_task_goal(&prompt, &id).unwrap();
            assert!(goal.contains("real task"));
            assert!(!goal.contains("fenced duplicate"));
            assert_eq!(
                parse_plan_task_files(&prompt, &id).unwrap(),
                vec!["src/real.rs"]
            );
        }
    }

    #[test]
    fn strict_plan_extraction_ignores_fenced_only_tasks_and_their_files() {
        for (open, close) in [("```", "```"), ("~~~", "~~~")] {
            let id = format!("T-{:02}", 13);
            let prompt = format!(
                "## Files to Create or Modify\n\n- `src/fenced.rs`\n\n## Tasks\n\n{open}\n- [ ] {id} — fenced only `src/fenced.rs`\n{close}\n"
            );

            assert!(extract_plan_task_goal(&prompt, &id).is_err());
            assert!(parse_plan_task_files(&prompt, &id).is_err());
        }
    }

    #[test]
    fn strict_plan_file_extractors_fail_closed_for_absent_or_invalid_ids() {
        let prompt = format!(
            "## Files to Create or Modify\n\n- `src/allowed.rs`\n\n## Tasks\n\n- [ ] {} — existing task\n  - **Files**: `src/allowed.rs`\n",
            tid(14)
        );

        let absent_id = tid(99);
        let short_id = format!("{}-1", 'T');
        for task_id in [absent_id.as_str(), short_id.as_str(), "invalid"] {
            assert!(parse_plan_task_files(&prompt, task_id).is_err());
        }
    }

    #[test]
    fn strict_file_extraction_filters_unrelated_path_sharing_a_row() {
        let id = format!("T-{:02}", 20);
        let prompt = format!(
            "## Files to Create or Modify\n- `src/real.rs` and `examples/unrelated.rs` — task path plus example path\n\n## Tasks\n- [ ] {id} — Update.\n  - **Files**: `src/real.rs`\n"
        );

        let spec = assemble_plan_task_spec(&strict_input(&prompt, &id)).unwrap();
        assert!(spec.markdown.contains("- `src/real.rs`"));
        assert!(!spec.markdown.contains("examples/unrelated.rs"));
    }

    #[test]
    fn strict_file_extraction_filters_paths_in_row_descriptions() {
        let id = format!("T-{:02}", 22);
        let prompt = format!(
            "## Files to Create or Modify\n- `src/real.rs` — references `src/unrelated.rs`\n\n## Tasks\n- [ ] {id} — Update `src/real.rs`.\n  - **Files**: `src/real.rs`\n"
        );

        let input = TaskSpecInput {
            task_scope: &id,
            phase: "implement",
            prompt_path: "P",
            prompt_body: &prompt,
            generated: "G",
            git_branch: "main",
            git_head: "deadbee",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        };
        let spec = assemble_plan_task_spec(&input).unwrap();
        assert!(spec.markdown.contains("- `src/real.rs`"));
        assert!(!spec.markdown.contains("src/unrelated.rs"));
    }

    // neither task block nor Files section names a path → empty Vec (pipeline
    // half of the "empty allowlist never allow-all" invariant).
    #[test]
    fn extract_affected_file_paths_empty_when_no_paths_anywhere() {
        let prompt = format!("## Tasks\n\n- [ ] **{}** — A task with no paths.\n", tid(9));
        let paths = extract_affected_file_paths(&prompt, &tid(9));
        assert!(paths.is_empty());
    }

    #[test]
    fn extract_affected_file_paths_includes_multiline_subbullet_path() {
        let paths = extract_affected_file_paths(&prompt(), &tid(3));
        assert!(
            paths.iter().any(|p| p == "crates/cli/src/main.rs"),
            "sub-bullet backtick path must be captured"
        );
    }

    #[test]
    fn strict_declared_paths_exclude_unrelated_file_list_paths() {
        let prompt = format!(
            "## Files to Create or Modify\n\n- `docs/guide.md` and `crates/cli/src/main.rs`\n\n## Tasks\n\n- [ ] **{}** — Update `docs/guide.md`.\n",
            tid(10)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(10)),
            vec!["docs/guide.md", "crates/cli/src/main.rs"]
        );
    }

    #[test]
    fn strict_declared_paths_are_empty_for_pathless_tasks() {
        let prompt = format!(
            "## Files to Create or Modify\n\n- `crates/base/src/lib.rs`\n- `crates/dispatch/src/lib.rs`\n\n## Tasks\n\n- [ ] **{}** — A task with no backtick paths.\n",
            tid(11)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(11)),
            vec!["crates/base/src/lib.rs", "crates/dispatch/src/lib.rs"]
        );
    }

    #[test]
    fn strict_declared_paths_preserve_documentation_only_declarations() {
        let prompt = format!(
            "## Files to Create or Modify\n\n- `docs/architecture.md`\n\n## Tasks\n\n- [ ] **{}** — Document the architecture in `docs/architecture.md`.\n",
            tid(12)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(12)),
            vec!["docs/architecture.md"]
        );
    }

    #[test]
    fn strict_declared_paths_stop_before_two_tier_task_details() {
        let prompt = format!(
            "## Tasks\n\n- [ ] **{}** — First task in `crates/first.rs`.\n- [ ] **{}** — Last task in `crates/last.rs`.\n\n### {}\nDetails for the first task in `crates/first-detail.rs`.\n\n### {}\nDetails for the last task in `crates/last-detail.rs`.\n",
            tid(13),
            tid(14),
            tid(13),
            tid(14)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(14)),
            vec!["crates/last.rs"]
        );
    }

    #[test]
    fn task_block_keeps_rust_attribute_lines() {
        let prompt = format!(
            "## Tasks\n\n- [ ] **{}** — Update the parser.\n#[allow(dead_code)]\nMore detail in `crates/pipeline/src/task_spec.rs`.\n",
            tid(15)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(15)),
            vec!["crates/pipeline/src/task_spec.rs"]
        );
    }

    #[test]
    fn single_tier_task_blocks_keep_their_previous_boundaries() {
        let prompt = format!(
            "## Tasks\n\n- [ ] **{}** — First task in `crates/first.rs`.\n- [ ] **{}** — Second task in `crates/second.rs`.\n",
            tid(16),
            tid(17)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(16)),
            vec!["crates/first.rs"]
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(17)),
            vec!["crates/second.rs"]
        );
    }

    #[test]
    fn missing_task_is_task_not_found() {
        let err = extract_task_goal(&prompt(), &tid(999)).unwrap_err();
        assert_eq!(err, PipelineError::TaskNotFound(tid(999)));
    }

    #[test]
    fn write_back_instruction_is_phase_specific() {
        assert!(write_back_instruction("test", "P", None).contains("## Test Results"));
        assert!(write_back_instruction("audit", "P", None).contains("## Review Results"));
        assert!(write_back_instruction("implement", "P", None).contains("Affected Files"));
        assert!(write_back_instruction("verify", "P", None).contains("Affected Files"));
        assert!(write_back_instruction("deploy", "P", None).contains("Affected Files"));
    }

    #[test]
    fn write_back_instruction_names_receipt_for_test_and_audit() {
        let r = ".dev/pipeline/fix-x/T-XX/x.log";
        let test_wb = write_back_instruction("test", "P", Some(r));
        assert!(
            test_wb.contains(r),
            "test write-back must name the receipt path"
        );
        assert!(
            test_wb.contains("complete task-scoped Markdown subsection"),
            "in-scope test instruction demands subsection"
        );
        assert!(test_wb.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
        assert!(test_wb.contains("under `## Test Results`"));
        let audit_wb = write_back_instruction("audit", "P", Some(r));
        assert!(
            audit_wb.contains(r),
            "audit write-back must name the receipt path"
        );
        assert!(
            audit_wb.contains("complete task-scoped Markdown subsection"),
            "in-scope audit instruction demands subsection"
        );
        assert!(audit_wb.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
        assert!(audit_wb.contains("under `## Review Results`"));
        // The orchestrator's 2f correctness receipt stays the correctness authority while the dispatch receipt covers liveness.
        assert!(write_back_instruction("implement", "P", Some(r)).contains(r));
    }

    #[test]
    fn write_back_instruction_in_scope_demands_heading_first_subsection() {
        let r = ".dev/pipeline/fix-x/T-XX/x.log";
        let prompt_path = "path/to/exec.prompt.md";

        let test_wb = write_back_instruction("test", prompt_path, Some(&r));
        assert!(test_wb.contains("complete task-scoped Markdown subsection"));
        assert!(test_wb.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
        assert!(!test_wb.contains(prompt_path));

        let audit_wb_less = write_back_instruction("audit", prompt_path, Some(&r));
        assert!(audit_wb_less.contains("complete task-scoped Markdown subsection"));
        assert!(audit_wb_less.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
        assert!(!audit_wb_less.contains(prompt_path));

        let audit_wb_marked = write_back_instruction("audit", prompt_path, Some(&r));
        assert!(audit_wb_marked.contains("complete task-scoped Markdown subsection"));
        assert!(audit_wb_marked.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
        assert!(!audit_wb_marked.contains(prompt_path));
    }

    #[test]
    fn write_back_instruction_remaining_out_of_scope_byte_compatibility() {
        let r = ".dev/pipeline/fix-x/T-XX/x.log";
        let prompt_path = "path/to/exec.prompt.md";
        let expected_impl = "Write implementation code changes to the files listed in 'Affected Files'. Do NOT modify any other files.";

        let impl_less = write_back_instruction("implement", prompt_path, Some(&r));
        assert!(impl_less.starts_with(expected_impl));
        assert!(impl_less.contains(&r));

        let impl_marked = write_back_instruction("implement", prompt_path, Some(&r));
        assert!(impl_marked.starts_with(expected_impl));
        assert!(impl_marked.contains(&r));

        let impl_none = write_back_instruction("implement", prompt_path, None);
        assert_eq!(impl_none, expected_impl);

        let ver_wb = write_back_instruction("verify", prompt_path, Some(&r));
        assert_eq!(ver_wb, expected_impl);
    }

    #[test]
    fn writeback_scope_covers_phase_and_marker_combinations() {
        let markerless_prompt = "# Plan\n\n## Tasks\n";
        let cases = [
            ("audit", markerless_prompt, true, "audit"),
            ("test", markerless_prompt, true, "test-markerless"),
            ("implement", markerless_prompt, false, "implement"),
            ("unknown", markerless_prompt, false, "unknown-phase"),
        ];

        for (phase, _prompt_body, expected, case_name) in cases {
            assert_eq!(is_writeback_in_scope(phase), expected, "case {case_name}");
        }
    }

    #[test]
    fn phase_writeback_appends_to_the_matching_section() {
        let task_id = format!("{}-{:02}", 'T', 2);
        let prompt = format!(
            "# Plan\n\n## Test Results\n\nold test\n\n## Review Results\n\nold review\n\n## Tasks\n\n- [ ] **{task_id}** — Task.\n"
        );
        let receipt = format!(
            "### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** 3 tests passed; coverage: complete\n"
        );
        let rendered =
            render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task_id)
                .unwrap();
        let text = String::from_utf8(rendered).unwrap();
        assert!(text.contains(&format!("old test\n\n### [{task_id}] 2026-08-26")));
        assert!(text.contains("## Review Results\n\nold review"));
    }

    #[test]
    fn phase_writeback_accepts_same_task_heading_in_sibling_section() {
        let task_id = tid(2);
        let prompt = format!(
            "# Plan\n\n## Test Results\n\n### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** coverage: complete\n\n## Review Results\n"
        );
        let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
        let rendered =
            render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "audit", &task_id)
                .unwrap();
        assert!(String::from_utf8(rendered).unwrap().ends_with(&format!(
            "## Review Results\n\n### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n"
        )));
    }

    #[test]
    fn receipt_fields_match_exact_keys_and_supported_markdown_forms() {
        for line in [
            "Verdict: PASS",
            "- **Verdict:** PASS",
            "  **Verdict**: PASS",
            "\tverdict: PASS",
        ] {
            assert_eq!(receipt_field(line, "Verdict"), Some("PASS"));
        }
        assert_eq!(receipt_field("Base verdict: PASS", "Verdict"), None);
        assert_eq!(receipt_field("Overall verdict: PASS", "Verdict"), None);
    }

    #[test]
    fn phase_verdicts_fail_closed_on_missing_duplicate_or_nonpass_values() {
        assert!(test_verdict("Verdict: PASS\nFailed: 0\nRed-proof base failure: observed").is_ok());
        for receipt in [
            "Verdict: FAIL",
            "Verdict: BLOCKED",
            "Failed: 0",
            "Verdict: PASS\nVerdict: PASS",
        ] {
            assert!(test_verdict(receipt).is_err(), "accepted {receipt:?}");
        }
        assert!(audit_verdict("no blocking issues\n<!-- AUDIT_REVIEW: CLEAR -->").is_ok());
        for receipt in [
            "<!-- AUDIT_REVIEW: FINDINGS-OPEN -->",
            "<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->",
            "no blocking issues",
        ] {
            assert!(audit_verdict(receipt).is_err(), "accepted {receipt:?}");
        }
    }

    #[test]
    fn verdict_kind_missing_or_duplicate_is_format() {
        for receipt in [
            "Failed: 0",
            "Verdict: PASS\nVerdict: PASS",
            "Verdict: FAIL\nVerdict: PASS",
        ] {
            assert!(
                matches!(test_verdict(receipt), Err(VerdictError::Format(_))),
                "{receipt:?}"
            );
        }
    }

    #[test]
    fn verdict_kind_fail_or_blocked_is_semantic() {
        for receipt in [
            "Verdict: FAIL",
            "Verdict: fail",
            "Verdict: BLOCKED",
            "Verdict: Blocked",
        ] {
            assert!(
                matches!(test_verdict(receipt), Err(VerdictError::Semantic(_))),
                "{receipt:?}"
            );
        }
    }

    #[test]
    fn verdict_kind_unknown_token_is_format() {
        for receipt in ["Verdict: PASSED", "Verdict: OK", "Verdict: FAILURE"] {
            assert!(
                matches!(test_verdict(receipt), Err(VerdictError::Format(_))),
                "{receipt:?}"
            );
        }
    }

    #[test]
    fn verdict_kind_audit_marker_kinds() {
        assert!(matches!(
            audit_verdict("no marker"),
            Err(VerdictError::Format(_))
        ));
        assert!(matches!(
            audit_verdict("<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: CLEAR -->"),
            Err(VerdictError::Format(_))
        ));
        assert!(matches!(
            audit_verdict("<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->"),
            Err(VerdictError::Format(_))
        ));
        assert!(matches!(
            audit_verdict("<!-- AUDIT_REVIEW: FINDINGS-OPEN -->"),
            Err(VerdictError::Semantic(_))
        ));
    }

    #[test]
    fn verdict_kind_display_text_is_unchanged() {
        let cases = [
            (
                test_verdict("Failed: 0"),
                "missing Verdict field".to_string(),
            ),
            (
                test_verdict("Verdict: PASS\nVerdict: PASS"),
                "duplicate Verdict fields".to_string(),
            ),
            (
                test_verdict("Verdict: FAIL"),
                format!("Verdict must be PASS, found {:?}", "FAIL"),
            ),
            (
                test_verdict("Verdict: OK"),
                format!("Verdict must be PASS, found {:?}", "OK"),
            ),
            (
                audit_verdict("<!-- AUDIT_REVIEW: FINDINGS-OPEN -->"),
                "AUDIT_REVIEW is FINDINGS-OPEN".to_string(),
            ),
            (
                audit_verdict("none"),
                "missing AUDIT_REVIEW marker".to_string(),
            ),
            (
                audit_verdict("<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: CLEAR -->"),
                "AUDIT_REVIEW must contain exactly one marker".to_string(),
            ),
        ];
        for (result, expected) in cases {
            let error = result.expect_err("rejection");
            assert_eq!(error.to_string(), expected);
            assert_eq!(String::from(error), expected);
        }
    }

    #[test]
    fn test_and_audit_specs_include_receipt_contract_and_dispatch_binding() {
        let id = format!("T-{:02}", 8);
        let body =
            format!("## Tasks\n\n- [ ] {id} — Verify the pipeline.\n  - **Files**: `src/lib.rs`\n");
        let mut input = strict_input(&body, &id);
        input.phase = "test";
        let spec = assemble_plan_task_spec(&input).unwrap().markdown;
        assert!(spec.contains("public input and output data fields existing at the base commit"));
        assert!(spec
            .contains("Never reference private structure or fields added by the task under test"));
        for required in [
            "first line MUST be exactly",
            "After line 1, use only `####`",
            "Verdict: PASS",
            "Evidence: cargo test passed",
            "implement_fix_attempt_id",
            "gate_id, premise_id, premise_text, outcome, findings",
        ] {
            assert!(spec.contains(required), "missing {required:?}");
        }
        assert!(spec.contains("<full 40-character git rev-parse HEAD>"));
        let binding = EvidenceBinding {
            attempt_id: "attempt-8".to_string(),
            prompt_sha256: "a".repeat(64),
            head_sha: "b".repeat(40),
            repair_round: 0,
            implement_fix_attempt_id: None,
            criterion_bindings: Vec::new(),
        };
        let bound = assemble_plan_task_spec_with_evidence(&input, Some(binding))
            .unwrap()
            .markdown;
        assert!(bound.contains("\"attempt_id\":\"attempt-8\""));
        assert!(bound.contains(&format!("\"head_sha\":\"{}\"", "b".repeat(40))));

        input.phase = "audit";
        let audit = assemble_plan_task_spec(&input).unwrap().markdown;
        assert!(audit.contains("AUDIT_REVIEW: CLEAR"));
        assert!(audit.contains("AUDIT_REVIEW: FINDINGS-OPEN"));
        for rendered in [&spec, &audit] {
            assert!(rendered.contains("command, duration, and unit for each executed command"));
            assert!(rendered.contains("`NotRun` for unexecuted commands owned by another role"));
            assert!(rendered.contains("Timing is diagnostic only"));
        }
    }

    #[test]
    fn phase_writeback_rejects_invalid_payload_without_changing_input() {
        let task_id = tid(2);
        let prompt = b"# Plan\n\n## Test Results\n\n## Review Results\n";
        let receipt = format!("### [{}] 2026-08-26\n\n**Verdict:** PASS\n", tid(3));
        let error =
            render_phase_writeback(prompt, receipt.as_bytes(), "test", &task_id).unwrap_err();
        assert_eq!(error, PipelineError::TaskMismatch(task_id));
        assert_eq!(prompt, b"# Plan\n\n## Test Results\n\n## Review Results\n");
    }

    #[test]
    fn phase_writeback_accepts_bold_evidence_and_rejects_annotated_or_shallow_headings() {
        let task_id = tid(7);
        let prompt = b"# Plan\n\n## Test Results\n";
        let valid = format!(
            "### [{task_id}] 2026-10-30\n\nVerdict: PASS\n**Evidence**: cargo test completed\n"
        );
        assert!(render_phase_writeback(prompt, valid.as_bytes(), "test", &task_id).is_ok());

        let annotated =
            format!("### [{task_id}] 2026-10-30 (extra)\n\nVerdict: PASS\nEvidence: present\n");
        assert!(render_phase_writeback(prompt, annotated.as_bytes(), "test", &task_id).is_err());

        let shallow_heading = format!(
            "### [{task_id}] 2026-10-30\n\nVerdict: PASS\nEvidence: present\n\n## Details\n"
        );
        assert_eq!(
            render_phase_writeback(prompt, shallow_heading.as_bytes(), "test", &task_id)
                .unwrap_err(),
            PipelineError::UnfencedHeading
        );
    }

    #[test]
    fn phase_writeback_rejects_metadata_before_heading_without_mutation() {
        let task_id = tid(2);
        let prompt = b"# Plan\n\n## Test Results\n\n## Review Results\n";
        let receipt = format!(
            "plan: fix-x\ntask: {task_id}\n\n### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n"
        );
        assert_eq!(
            render_phase_writeback(prompt, receipt.as_bytes(), "test", &task_id).unwrap_err(),
            PipelineError::InvalidHeading(task_id.to_string())
        );
        assert_eq!(prompt, b"# Plan\n\n## Test Results\n\n## Review Results\n");
    }

    #[test]
    fn phase_writeback_rejects_duplicate_destination_sections_and_bad_utf8() {
        let task_id = tid(2);
        let duplicate = b"# Plan\n\n## Review Results\n\n## Review Results\n";
        let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
        assert_eq!(
            render_phase_writeback(duplicate, receipt.as_bytes(), "audit", &task_id).unwrap_err(),
            PipelineError::DuplicateSection("Review Results")
        );
        assert!(matches!(
            render_phase_writeback(b"# Plan\n", &[0xff], "audit", &task_id),
            Err(PipelineError::ReceiptUtf8(_))
        ));
    }

    #[test]
    fn phase_writeback_accepts_valid_audit_payload() {
        let task_id = tid(2);
        let prompt = b"# Plan\n\n## Review Results\n\n## Tasks\n";
        let receipt = format!(
            "### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->\n\nEvidence: finding recorded\n"
        );
        let rendered =
            render_phase_writeback(prompt, receipt.as_bytes(), "audit", &task_id).unwrap();
        assert!(String::from_utf8(rendered)
            .unwrap()
            .contains(&format!("## Review Results\n\n### [{task_id}] 2026-08-26")));
    }

    #[test]
    fn phase_writeback_appends_retry_after_existing_attempt() {
        let task_id = format!("{}-{:02}", 'T', 2);
        let prompt = format!(
            "# Plan\n\n## Test Results\n\n### [{task_id}] 2026-08-25\n\n**Verdict:** FAIL\n**Evidence:** first attempt\n\n## Tasks\n\n- [ ] **{task_id}** — Task.\n"
        );
        let receipt = format!(
            "### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** retry attempt\n"
        );
        let rendered = String::from_utf8(
            render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task_id)
                .unwrap(),
        )
        .unwrap();
        assert!(rendered.find("first attempt") < rendered.find("retry attempt"));
        assert!(rendered.contains("**Evidence:** retry attempt\n## Tasks\n"));
    }

    #[test]
    fn phase_writeback_accepts_headings_inside_fenced_payload() {
        let task_id = format!("{}-{:02}", 'T', 2);
        let prompt =
            format!("# Plan\n\n## Test Results\n\n## Tasks\n\n- [ ] **{task_id}** — Task.\n");
        let receipt = format!(
            "### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** coverage: complete\n\n```markdown\n## Example\n### Nested example\n```\n"
        );
        assert!(
            render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task_id).is_ok()
        );
    }

    #[test]
    fn phase_writeback_rejects_missing_destination_section() {
        let task_id = tid(2);
        let prompt = b"# Plan\n\n## Test Results\n";
        let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
        assert_eq!(
            render_phase_writeback(prompt, receipt.as_bytes(), "audit", &task_id).unwrap_err(),
            PipelineError::MissingSection("Review Results")
        );
    }

    #[test]
    fn phase_writeback_rejects_malformed_table_boundary_without_mutation() {
        let task_id = tid(2);
        let prompt = b"# Plan\n\n## Review Results\n\n| prior result\n\n## Tasks\n";
        let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
        assert_eq!(
            render_phase_writeback(prompt, receipt.as_bytes(), "audit", &task_id).unwrap_err(),
            PipelineError::MalformedTableBoundary
        );
        assert_eq!(
            prompt,
            b"# Plan\n\n## Review Results\n\n| prior result\n\n## Tasks\n"
        );
    }

    #[test]
    fn agent_contract_maps_audit_to_auditor() {
        assert_eq!(
            agent_contract_rel("audit"),
            "plugins/gal-core/agents/golem-auditor.agent.md"
        );
        assert_eq!(
            agent_contract_rel("implement"),
            "plugins/gal-core/agents/golem-implementer.agent.md"
        );
    }

    #[test]
    fn assemble_produces_self_contained_spec() {
        let body = prompt();
        let scope = tid(3);
        let input = TaskSpecInput {
            task_scope: &scope,
            phase: "implement",
            prompt_path: ".dev/plans/refactor-gal-xmachine-rust-port.prompt.md",
            prompt_body: &body,
            generated: "2026-06-11 12:00",
            git_branch: "main",
            git_head: "deadbee",
            convention_hints: Some("conventions/rust.md; conventions/token-budget.md"),
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        };
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(spec.out_file_name, format!("{}-implement.md", tid(3)));
        assert!(spec
            .markdown
            .starts_with(&format!("# Task Spec: {} (implement)", tid(3))));
        assert!(spec.markdown.contains("## Task Goal"));
        assert!(spec.markdown.contains("Port orchestration"));
        assert!(spec
            .markdown
            .contains("## Affected Files (allowlist — modify ONLY these)"));
        assert!(spec.markdown.contains("crates/pipeline/src/lib.rs"));
        assert!(spec
            .markdown
            .contains("You may modify ONLY the files listed below"));
        assert!(spec.markdown.contains("## Convention Files"));
        assert!(spec.markdown.contains("- conventions/rust.md"));
        assert!(spec.markdown.contains("golem-implementer.agent.md"));
        assert!(spec
            .markdown
            .contains("**DO NOT run `git commit` or `git push`.**"));
        assert!(!spec.exceeds_size_target);
    }

    #[test]
    fn assemble_places_formatter_scope_directive_before_write_back_for_both_allowlist_forms() {
        let scope = tid(3);
        let directive = "Before finishing, run `git status --porcelain` and restore any non-allowlisted file that your own formatter run changed.";
        let empty_body = format!(
            "## Tasks\n\n- [ ] **{}** — Adjust wording only.\n\n## Test Plan\n",
            tid(3)
        );
        let forms = [
            ("non-empty allowlist", prompt()),
            ("empty allowlist", empty_body),
        ];
        for (label, body) in forms {
            let input = TaskSpecInput {
                task_scope: &scope,
                phase: "implement",
                prompt_path: "P",
                prompt_body: &body,
                generated: "G",
                git_branch: "main",
                git_head: "deadbee",
                convention_hints: None,
                receipt_path: None,
                agent_contract_body: None,
                fix_mode: false,
            };
            let spec = assemble_task_spec(&input).unwrap();

            let directive_pos = spec
                .markdown
                .find(directive)
                .unwrap_or_else(|| panic!("{label}: formatter-scope directive missing"));
            let write_back_pos = spec
                .markdown
                .find("## Write-Back Instruction")
                .expect("write-back heading present");
            let allowlist_pos = spec
                .markdown
                .find("## Affected Files (allowlist")
                .expect("allowlist heading present");
            assert!(
                allowlist_pos < directive_pos && directive_pos < write_back_pos,
                "{label}: directive must sit inside the allowlist block"
            );
        }
    }

    #[test]
    fn assemble_forbids_orchestrator_gate_commands_for_every_phase() {
        // A dispatched executor reads the repository `AGENTS.md` and any installed
        // `gal-pipeline` skill, both of which instruct the *orchestrator* to run the
        // Entry Latch before the first implementation edit. Without an explicit
        // counter-instruction in the spec, an executor obeys that higher-precedence
        // text, runs the orchestrator's gates itself, and stalls the phase. The spec
        // must name each gate and override that instruction for all three phases.
        let body = prompt();
        let scope = tid(3);
        for phase in ["implement", "test", "audit"] {
            let input = TaskSpecInput {
                task_scope: &scope,
                phase,
                prompt_path: "P",
                prompt_body: &body,
                generated: "G",
                git_branch: "main",
                git_head: "deadbee",
                convention_hints: None,
                receipt_path: None,
                agent_contract_body: None,
                fix_mode: false,
            };
            let spec = assemble_task_spec(&input).unwrap();

            let boundary_pos = spec
                .markdown
                .find("## IMPORTANT: Orchestrator Gate Boundary")
                .or_else(|| spec.markdown.find("## Dispatched Worker Boundary"))
                .or_else(|| {
                    spec.markdown
                        .find("## IMPORTANT: Dispatched Worker Boundary")
                });
            let goal_pos = spec.markdown.find("## Task Goal");

            let boundary_before_goal = match (boundary_pos, goal_pos) {
                (Some(b), Some(g)) => b < g,
                _ => false,
            };
            let bans_skill = spec.markdown.contains("SKILL.md");
            let bans_gal_subcommand = spec.markdown.contains("DO NOT run any `gal` subcommand")
                || spec.markdown.contains("do not run any `gal` subcommand")
                || spec.markdown.contains("DO NOT run any gal subcommand")
                || spec.markdown.contains("do not run any gal subcommand");

            assert!(
                boundary_before_goal && bans_skill && bans_gal_subcommand,
                "{phase} spec: dispatched worker boundary must sit before Task Goal, ban SKILL.md loading, and ban every gal subcommand"
            );
            assert!(
                spec.markdown.contains("overrides any Entry Latch"),
                "{phase} spec must override the Entry Latch instruction the executor reads elsewhere"
            );
            assert!(
                !spec.exceeds_size_target,
                "{phase} spec is {} bytes, over the {SPEC_SIZE_TARGET_BYTES}-byte target",
                spec.byte_len
            );
        }
    }

    #[test]
    fn assemble_omits_convention_block_when_no_hints() {
        let body = prompt();
        let scope = tid(3);
        let input = TaskSpecInput {
            task_scope: &scope,
            phase: "audit",
            prompt_path: "P",
            prompt_body: &body,
            generated: "G",
            git_branch: "main",
            git_head: "h",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        };
        let spec = assemble_task_spec(&input).unwrap();
        assert_eq!(spec.out_file_name, format!("{}-audit.md", tid(3)));
        assert!(!spec.markdown.contains("## Convention Files"));
        assert!(spec.markdown.contains("## Review Results"));
        assert!(spec.markdown.contains("golem-auditor.agent.md"));
    }

    fn base_input<'a>(body: &'a str, scope: &'a str, phase: &'a str) -> TaskSpecInput<'a> {
        TaskSpecInput {
            task_scope: scope,
            phase,
            prompt_path: "P",
            prompt_body: body,
            generated: "G",
            git_branch: "main",
            git_head: "h",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        }
    }

    fn prompt_with_handoff(task_id: &str, phase: &str) -> String {
        format!(
            "## Tasks\n\n- [ ] **{task_id}** — Repair `crates/pipeline/src/task_spec.rs`.\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task_id} / {phase}\n\n- Status: OPEN\n- Problem: The prior round did not satisfy the parser contract.\n- Next human step: Repair the parser and run its focused tests.\n"
        )
    }

    #[test]
    fn fix_mode_renders_each_allowed_handoff_origin_as_binding_acceptance() {
        let scope = tid(21);
        for phase in ["IMPLEMENT", "TEST", "AUDIT"] {
            let body = prompt_with_handoff(&scope, phase);
            let mut input = base_input(&body, &scope, "implement");
            input.fix_mode = true;
            let spec = assemble_task_spec(&input).unwrap();
            assert!(spec.markdown.contains("### Fix Round — Binding Acceptance"));
            assert!(spec.markdown.contains(&format!("OPEN {phase} handoff")));
            assert!(spec.markdown.contains("Problem: The prior round"));
            assert!(spec.markdown.contains("Next human step: Repair the parser"));
        }
    }

    #[test]
    fn retry_handoff_errors_are_typed_and_fail_closed() {
        let scope = tid(22);
        let absent = prompt();
        assert!(matches!(
            extract_open_retry_handoff(&absent, &scope),
            Err(RetryHandoffError::NotFound { .. })
        ));

        let first = prompt_with_handoff(&scope, "TEST");
        let ambiguous = format!(
            "{first}\n#### Retry Handoff — {scope} / AUDIT\n\n- Status: OPEN\n- Problem: A second open handoff.\n- Next human step: Resolve the ambiguity.\n"
        );
        assert!(matches!(
            extract_open_retry_handoff(&ambiguous, &scope),
            Err(RetryHandoffError::Ambiguous { .. })
        ));

        let malformed = format!(
            "## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {scope} / IMPLEMENT\n\n- Status: OPEN\n- Problem: Missing the next step.\n"
        );
        assert!(matches!(
            extract_open_retry_handoff(&malformed, &scope),
            Err(RetryHandoffError::Malformed { .. })
        ));

        let invalid_phase = prompt_with_handoff(&scope, "VERIFY");
        assert!(matches!(
            extract_open_retry_handoff(&invalid_phase, &scope),
            Err(RetryHandoffError::Malformed { .. })
        ));

        let invalid_heading = format!(
            "## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {scope}\n\n- Status: OPEN\n"
        );
        assert!(matches!(
            extract_open_retry_handoff(&invalid_heading, &scope),
            Err(RetryHandoffError::Malformed { .. })
        ));
    }

    #[test]
    fn open_implement_handoff_wins_over_one_test_or_audit_handoff() {
        let scope = tid(24);
        let implement = prompt_with_handoff(&scope, "IMPLEMENT");
        for other in ["TEST", "AUDIT"] {
            let pair = format!(
                "{implement}\n#### Retry Handoff — {scope} / {other}\n\n- Status: OPEN\n- Problem: The other open handoff.\n- Next human step: Ignore for now.\n"
            );
            let handoff = extract_open_retry_handoff(&pair, &scope).unwrap();
            assert_eq!(handoff.origin_phase, "IMPLEMENT");
            assert!(handoff.problem.contains("parser contract"));

            let reversed = format!(
                "#### Retry Handoff — {scope} / {other}\n\n- Status: OPEN\n- Problem: The other open handoff.\n- Next human step: Ignore for now.\n\n{implement}"
            );
            let handoff = extract_open_retry_handoff(&reversed, &scope).unwrap();
            assert_eq!(handoff.origin_phase, "IMPLEMENT");
        }

        let two_implement = format!(
            "{implement}\n#### Retry Handoff — {scope} / IMPLEMENT\n\n- Status: OPEN\n- Problem: A second implement handoff.\n- Next human step: Resolve the ambiguity.\n"
        );
        assert!(matches!(
            extract_open_retry_handoff(&two_implement, &scope),
            Err(RetryHandoffError::Ambiguous { .. })
        ));

        let test_and_audit = format!(
            "## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {scope} / TEST\n\n- Status: OPEN\n- Problem: A test handoff.\n- Next human step: Fix the test.\n\n#### Retry Handoff — {scope} / AUDIT\n\n- Status: OPEN\n- Problem: An audit handoff.\n- Next human step: Fix the audit.\n"
        );
        assert!(matches!(
            extract_open_retry_handoff(&test_and_audit, &scope),
            Err(RetryHandoffError::Ambiguous { .. })
        ));
    }

    #[test]
    fn non_fix_mode_ignores_handoffs_and_preserves_rendering() {
        let scope = tid(23);
        let ordinary =
            format!("## Tasks\n\n- [ ] **{scope}** — Repair `crates/pipeline/src/task_spec.rs`.\n");
        let with_handoff = prompt_with_handoff(&scope, "TEST");
        let ordinary_spec =
            assemble_task_spec(&base_input(&ordinary, &scope, "implement")).unwrap();
        let handoff_spec =
            assemble_task_spec(&base_input(&with_handoff, &scope, "implement")).unwrap();
        assert_eq!(ordinary_spec, handoff_spec);
    }

    #[test]
    fn assemble_renders_explicit_contract_body_inline_exactly_once() {
        let body = prompt();
        let scope = tid(3);
        let contract = "# Golem Implementer\n\nDo the thing carefully.\n";
        let mut input = base_input(&body, &scope, "implement");
        input.agent_contract_body = Some(contract);
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(
            spec.markdown.matches("## Agent Contract").count(),
            1,
            "Agent Contract header must appear exactly once"
        );
        assert_eq!(
            spec.markdown.matches("Golem Implementer").count(),
            1,
            "contract body must be inlined exactly once"
        );
        assert!(spec.markdown.contains("Do the thing carefully."));
        assert!(!spec.markdown.contains("Follow the instructions in:"));
        assert!(!spec.markdown.contains("golem-implementer.agent.md"));
    }

    // No body supplied → legacy file-reference rendering is
    // preserved unchanged.
    #[test]
    fn assemble_falls_back_to_file_reference_when_no_body_supplied() {
        let body = prompt();
        let scope = tid(3);
        let input = base_input(&body, &scope, "implement");
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
        assert!(spec.markdown.contains(
            "Follow the instructions in: `plugins/gal-core/agents/golem-implementer.agent.md`"
        ));
        assert!(spec.markdown.contains("## Writing Quality"));
        assert!(spec
            .markdown
            .contains("`plugins/gal-core/conventions/writing-quality.md`"));
        assert!(spec.markdown.contains(
            "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home."
        ));
    }

    #[test]
    fn assemble_includes_writing_quality_without_convention_hints_or_contract_body() {
        let body = prompt();
        let scope = tid(3);
        let mut input = base_input(&body, &scope, "implement");
        input.convention_hints = None;
        input.agent_contract_body = None;
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
        assert_eq!(
            spec.markdown
                .matches("`plugins/gal-core/conventions/writing-quality.md`")
                .count(),
            1
        );
        assert!(spec.markdown.contains(
            "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home."
        ));
        assert!(!spec.markdown.contains("## Convention Files"));
        assert_eq!(spec.byte_len, spec.markdown.len());
    }

    #[test]
    fn assemble_writing_quality_hints_present_contract_present() {
        let body = prompt();
        let scope = tid(3);
        let mut input = base_input(&body, &scope, "implement");
        input.convention_hints = Some("plugins/gal-core/conventions/rust.md");
        input.agent_contract_body = Some("# Inlined Implementer Contract\n");
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
        assert_eq!(
            spec.markdown
                .matches("`plugins/gal-core/conventions/writing-quality.md`")
                .count(),
            1
        );
        assert!(spec.markdown.contains(
            "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home."
        ));
        assert!(spec.markdown.contains("## Convention Files"));
        assert!(spec
            .markdown
            .contains("- plugins/gal-core/conventions/rust.md"));
        assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
        assert!(spec.markdown.contains("# Inlined Implementer Contract"));
        assert!(!spec.markdown.contains("Follow the instructions in:"));
        assert_eq!(spec.byte_len, spec.markdown.len());
        assert_eq!(
            spec.exceeds_size_target,
            spec.byte_len > SPEC_SIZE_TARGET_BYTES
        );
    }

    #[test]
    fn assemble_writing_quality_hints_present_contract_absent() {
        let body = prompt();
        let scope = tid(3);
        let mut input = base_input(&body, &scope, "test");
        input.convention_hints = Some(
            "plugins/gal-core/conventions/rust.md; plugins/gal-core/conventions/token-budget.md",
        );
        input.agent_contract_body = None;
        let receipt = format!(".dev/pipeline/feat-x/{scope}/{scope}-test.receipt.md");
        input.receipt_path = Some(&receipt);
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
        assert_eq!(
            spec.markdown
                .matches("`plugins/gal-core/conventions/writing-quality.md`")
                .count(),
            1
        );
        assert!(spec.markdown.contains("## Convention Files"));
        assert!(spec
            .markdown
            .contains("- plugins/gal-core/conventions/rust.md"));
        assert!(spec
            .markdown
            .contains("- plugins/gal-core/conventions/token-budget.md"));
        assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
        assert!(spec.markdown.contains(
            "Follow the instructions in: `plugins/gal-core/agents/golem-tester.agent.md`"
        ));
        assert!(spec.markdown.contains(&receipt));
        assert_eq!(spec.byte_len, spec.markdown.len());
        assert_eq!(
            spec.exceeds_size_target,
            spec.byte_len > SPEC_SIZE_TARGET_BYTES
        );
    }

    #[test]
    fn assemble_writing_quality_hints_absent_contract_present() {
        let body = prompt();
        let scope = tid(3);
        let mut input = base_input(&body, &scope, "audit");
        input.convention_hints = None;
        input.agent_contract_body = Some("# Auditor Contract Body\nAudit carefully.\n");
        let receipt = format!(".dev/pipeline/feat-x/{scope}/{scope}-audit.receipt.md");
        input.receipt_path = Some(&receipt);
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
        assert_eq!(
            spec.markdown
                .matches("`plugins/gal-core/conventions/writing-quality.md`")
                .count(),
            1
        );
        assert!(!spec.markdown.contains("## Convention Files"));
        assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
        assert!(spec.markdown.contains("# Auditor Contract Body"));
        assert!(!spec.markdown.contains("Follow the instructions in:"));
        assert!(spec.markdown.contains(&receipt));
        assert_eq!(spec.byte_len, spec.markdown.len());
        assert_eq!(
            spec.exceeds_size_target,
            spec.byte_len > SPEC_SIZE_TARGET_BYTES
        );
    }

    #[test]
    fn assemble_writing_quality_hints_absent_contract_absent() {
        let body = prompt();
        let scope = tid(3);
        let mut input = base_input(&body, &scope, "audit");
        input.convention_hints = None;
        input.agent_contract_body = None;
        let receipt = format!(".dev/pipeline/feat-x/{scope}/{scope}-audit.receipt.md");
        input.receipt_path = Some(&receipt);
        let spec = assemble_task_spec(&input).unwrap();

        assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
        assert_eq!(
            spec.markdown
                .matches("`plugins/gal-core/conventions/writing-quality.md`")
                .count(),
            1
        );
        assert!(!spec.markdown.contains("## Convention Files"));
        assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
        assert!(spec.markdown.contains(
            "Follow the instructions in: `plugins/gal-core/agents/golem-auditor.agent.md`"
        ));
        assert!(spec.markdown.contains(&receipt));
        assert_eq!(spec.byte_len, spec.markdown.len());
        assert_eq!(
            spec.exceeds_size_target,
            spec.byte_len > SPEC_SIZE_TARGET_BYTES
        );
    }

    #[test]
    fn assemble_writing_quality_matrix_all_phases_and_combinations_preserves_boundaries() {
        let body = prompt();
        let scope = tid(3);
        let phases = ["implement", "test", "audit"];
        let hints_options = [Some("plugins/gal-core/conventions/rust.md"), None];
        let contract_options = [Some("# Custom Inlined Contract\n"), None];

        for phase in phases {
            for hints in hints_options {
                for contract in contract_options {
                    let receipt_file =
                        format!(".dev/pipeline/feat-x/{scope}/{scope}-{phase}.receipt.md");
                    let mut input = base_input(&body, &scope, phase);
                    input.convention_hints = hints;
                    input.agent_contract_body = contract;
                    if phase == "test" || phase == "audit" {
                        input.receipt_path = Some(&receipt_file);
                    }

                    let spec = assemble_task_spec(&input).unwrap();

                    assert_eq!(
                        spec.markdown.matches("## Writing Quality").count(),
                        1,
                        "phase={phase}, hints={hints:?}, contract={contract:?}: must have exactly 1 Writing Quality header"
                    );
                    assert_eq!(
                        spec.markdown
                            .matches("`plugins/gal-core/conventions/writing-quality.md`")
                            .count(),
                        1,
                        "phase={phase}, hints={hints:?}, contract={contract:?}: must have exactly 1 canonical convention pointer"
                    );
                    assert!(spec.markdown.contains(
                        "Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms."
                    ));

                    for obligation in [
                        "including progress",
                        "when that source file exists. Otherwise",
                        "~/.gal/plugins/gal/rules/gal.md",
                        "Expand `~` to the current user home",
                        "self-review the unsent draft in-process",
                        "Use an available configured checker on that draft",
                        "actual recipient",
                        "at most two repairs with rechecks and semantic rollback",
                        "With advisory findings only, use the last meaning-preserving draft",
                        "hard findings or operational failure",
                        "not advisory findings alone unless explicitly required",
                        "Disclose optional checker failure once unless availability or delivery impact changes",
                        "Do not recursively lint checker-status messages or assign a reviewer per message",
                    ] {
                        assert!(
                            spec.markdown.contains(obligation),
                            "phase={phase}, hints={hints:?}, contract={contract:?}: missing {obligation}"
                        );
                    }

                    assert!(spec
                        .markdown
                        .starts_with(&format!("# Task Spec: {scope} ({phase})\n\n")));
                    assert!(spec.markdown.contains("## Dispatched Worker Boundary"));
                    assert!(spec.markdown.contains(
                        "**DO NOT run any `gal` subcommand and DO NOT load or execute any workflow `SKILL.md` file.**"
                    ));

                    assert!(spec.markdown.contains("## Task Goal"));
                    assert!(spec.markdown.contains("Port orchestration"));

                    assert!(spec
                        .markdown
                        .contains("## Affected Files (allowlist — modify ONLY these)"));
                    assert!(spec.markdown.contains("crates/pipeline/src/lib.rs"));

                    assert!(spec.markdown.contains("## Write-Back Instruction"));
                    if phase == "test" || phase == "audit" {
                        assert!(spec.markdown.contains(&receipt_file));
                        assert!(spec
                            .markdown
                            .contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
                    } else {
                        assert!(spec.markdown.contains(
                            "Write implementation code changes to the files listed in 'Affected Files'."
                        ));
                    }

                    if hints.is_some() {
                        assert!(spec.markdown.contains("## Convention Files"));
                        assert!(spec
                            .markdown
                            .contains("- plugins/gal-core/conventions/rust.md"));
                    } else {
                        assert!(!spec.markdown.contains("## Convention Files"));
                    }

                    assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
                    if let Some(body_text) = contract {
                        assert!(spec.markdown.contains(body_text));
                        assert!(!spec.markdown.contains("Follow the instructions in:"));
                    } else {
                        assert!(spec.markdown.contains("Follow the instructions in:"));
                        assert!(spec.markdown.contains(agent_contract_rel(phase)));
                    }

                    assert!(spec.markdown.contains("## IMPORTANT: Commit Boundary"));
                    assert!(spec
                        .markdown
                        .contains("**DO NOT run `git commit` or `git push`.**"));
                    assert!(spec
                        .markdown
                        .contains("*This spec is transient — discard after use.*"));

                    assert_eq!(spec.byte_len, spec.markdown.len());
                    assert_eq!(
                        spec.exceeds_size_target,
                        spec.byte_len > SPEC_SIZE_TARGET_BYTES
                    );
                }
            }
        }
    }

    #[test]
    fn assemble_inlines_large_contract_body_without_truncation_for_all_phases() {
        let body = prompt();
        let scope = tid(3);
        let large_contract = "X".repeat(SPEC_SIZE_TARGET_BYTES * 2);
        for phase in ["implement", "test", "audit"] {
            let mut input = base_input(&body, &scope, phase);
            input.receipt_path = Some(".dev/pipeline/fix-x/T-XX/x.log");
            input.agent_contract_body = Some(&large_contract);
            let spec = assemble_task_spec(&input).unwrap();

            assert!(
                spec.markdown.contains(&large_contract),
                "phase {phase}: full contract body must be present, no truncation"
            );
            assert_eq!(spec.byte_len, spec.markdown.len());
            assert!(spec.exceeds_size_target);
        }
    }

    #[test]
    fn affected_file_lines_avoids_substring_collision_when_longer_path_precedes() {
        let prompt_lines = [
            "## Files to Create or Modify",
            "",
            "- `docs/x/readme.md`",
            "- `README.md`",
        ];
        let task_block = ["- Update `README.md`."];
        let lines = affected_file_lines(&prompt_lines, &task_block);
        assert_eq!(
            lines,
            vec!["- `README.md`"],
            "collision fallback resolves to the wrong bullet line"
        );

        let prompt = format!(
            "## Files to Create or Modify\n\n- `docs/x/readme.md`\n- `README.md`\n\n## Tasks\n\n- [ ] **{}** — Update `README.md`.\n",
            tid(101)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(101)),
            vec!["README.md"]
        );
    }

    #[test]
    fn affected_file_lines_resolves_exact_match_in_mirror_order() {
        let prompt_lines = [
            "## Files to Create or Modify",
            "",
            "- `README.md`",
            "- `docs/x/readme.md`",
        ];
        let task_block = ["- Update `docs/x/readme.md`."];
        let lines = affected_file_lines(&prompt_lines, &task_block);
        assert_eq!(
            lines,
            vec!["- `docs/x/readme.md`"],
            "mirror order resolves to correct bullet line"
        );

        let prompt = format!(
            "## Files to Create or Modify\n\n- `README.md`\n- `docs/x/readme.md`\n\n## Tasks\n\n- [ ] **{}** — Update `docs/x/readme.md`.\n",
            tid(102)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(102)),
            vec!["docs/x/readme.md"]
        );
    }

    // An earlier bullet's OWN subject is a different file, but its post-dash
    // prose incidentally names the path a later task actually declares (e.g.
    // "pointers to `x.md`"). `.find()` must skip that incidental mention and
    // resolve to `x.md`'s own bullet.
    #[test]
    fn affected_file_lines_ignores_incidental_mention_in_earlier_bullets_prose() {
        let prompt_lines = [
            "## Files to Create or Modify",
            "",
            "- `skill.md` — rewritten with pointers to `manual.md` and to `architecture.md`.",
            "- `architecture.md` — one new subsection for the residual internals.",
        ];
        let task_block = ["- Absorb the residual internals. Files: `architecture.md`."];
        let lines = affected_file_lines(&prompt_lines, &task_block);
        assert_eq!(
            lines,
            vec!["- `architecture.md` — one new subsection for the residual internals."],
            "an incidental post-dash mention in an earlier bullet must not shadow the target's own bullet"
        );

        let prompt = format!(
            "## Files to Create or Modify\n\n- `skill.md` — rewritten with pointers to `manual.md` and to `architecture.md`.\n- `architecture.md` — one new subsection.\n\n## Tasks\n\n- [ ] **{}** — Absorb the residual internals.\n  - Files: `architecture.md`\n",
            tid(103)
        );
        assert_eq!(
            extract_affected_file_paths(&prompt, &tid(103)),
            vec!["architecture.md"]
        );
    }

    #[test]
    fn public_plan_task_parser_enforces_identity_and_boundary_matrix() {
        let id = |n: u32| format!("T-{n:02}");
        let accepted = [
            (format!("  - [ ] {} — title", id(1)), id(1), false),
            (format!("- [x] {}: title", id(2)), id(2), true),
            (format!("- [ ] **{}** title", id(3)), id(3), false),
            (format!("- [ ] {}é title", id(4)), id(4), false),
        ];
        for (line, id, checked) in &accepted {
            let parsed = parse_plan_task_bullet(line).expect("canonical bullet should parse");
            assert_eq!(parsed.id, *id);
            assert_eq!(parsed.checked, *checked);
        }

        for line in [
            format!("- [ ] T-{} title", 1),
            format!("- [ ] T-{:03} title", 1),
            format!("- [ ] {}x title", id(5)),
            format!("- [ ] **{} title", id(6)),
            format!("- [X] {} title", id(7)),
        ] {
            assert!(parse_plan_task_bullet(&line).is_none(), "accepted {line:?}");
        }
    }

    #[test]
    fn canonical_plan_and_generic_assembly_render_identically() {
        let scope = format!("T-{:02}", 1);
        let body = format!(
            "## Files to Create or Modify\n\n- `crates/pipeline/src/lib.rs`\n\n## Tasks\n\n- [ ] {scope} — Update `crates/pipeline/src/lib.rs`.\n  - **Files**: `crates/pipeline/src/lib.rs`\n"
        );
        let input = base_input(&body, &scope, "implement");

        let generic = assemble_task_spec(&input).unwrap();
        let strict = assemble_plan_task_spec(&input).unwrap();

        assert_eq!(strict, generic);
    }

    #[test]
    fn generic_worker_assembly_keeps_scope_receipt_and_commit_clause() {
        let scope = format!("T-{:02}", 2);
        let body = format!("## Tasks\n\n- [ ] {scope} — Verify `crates/pipeline/src/lib.rs`.\n");
        let receipt = format!(".dev/pipeline/example/{scope}/{scope}-test.receipt.md");
        let mut input = base_input(&body, &scope, "test");
        input.receipt_path = Some(&receipt);

        let spec = assemble_task_spec(&input).unwrap();

        assert!(spec
            .markdown
            .starts_with(&format!("# Task Spec: {scope} (test)")));
        assert!(spec.markdown.contains(&receipt));
        assert!(spec
            .markdown
            .contains("**DO NOT run `git commit` or `git push`.**"));
    }

    fn strict_input<'a>(prompt: &'a str, id: &'a str) -> TaskSpecInput<'a> {
        TaskSpecInput {
            task_scope: id,
            phase: "implement",
            prompt_path: "P",
            prompt_body: prompt,
            generated: "G",
            git_branch: "main",
            git_head: "deadbee",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        }
    }

    // A task-looking list item that lacks the checkbox (or uses an ordered
    // marker or a Unicode hyphen) must not silently join the previous task
    // block and widen its allowlist.
    #[test]
    fn strict_plan_extraction_rejects_task_looking_items_without_valid_checkbox() {
        let id = format!("T-{:02}", 1);
        let n = 2;
        let next = format!("T-{n:02}");
        let neighbors = [
            format!("- {next} — no checkbox `src/forbidden.rs`"),
            format!("- **{next}** — no checkbox `src/forbidden.rs`"),
            format!("* {next} — star, no checkbox `src/forbidden.rs`"),
            format!("1. [ ] {next} — ordered `src/forbidden.rs`"),
            format!("1) {next} — ordered `src/forbidden.rs`"),
            format!("- [ ] T\u{2011}{n:02} — non-breaking hyphen `src/forbidden.rs`"),
            format!("- [ ] T\u{2013}{n:02} — en dash `src/forbidden.rs`"),
            format!("- [ ] t-{n:02} — lowercase `src/forbidden.rs`"),
            format!("- [ ] `{next}` — code-span id `src/forbidden.rs`"),
        ];
        for neighbor in &neighbors {
            let prompt = format!(
                "## Files to Create or Modify\n\n- `src/allowed.rs`\n- `src/forbidden.rs`\n\n## Tasks\n\n- [ ] {id} allowed `src/allowed.rs`\n  - **Files**: `src/allowed.rs`\n{neighbor}\n"
            );
            assert!(
                extract_plan_task_goal(&prompt, &id).is_err(),
                "goal accepted: {neighbor:?}"
            );
            assert!(parse_plan_task_files(&prompt, &id).is_err());
            assert!(
                assemble_plan_task_spec(&strict_input(&prompt, &id)).is_err(),
                "assembly accepted: {neighbor:?}"
            );
        }
    }

    #[test]
    fn strict_plan_extraction_keeps_ordinary_sub_bullets() {
        let id = format!("T-{:02}", 1);
        let other = format!("T-{:02}", 3);
        let prompt = format!(
            "## Tasks\n\n- [ ] {id} — allowed\n  - **Depends on**: {other}.\n  - Tests cover the old t-test helper.\n  1. Step one.\n  - **Files**: `src/allowed.rs`\n"
        );
        let goal = extract_plan_task_goal(&prompt, &id).unwrap();
        assert!(goal.contains("Depends on"));
        assert!(goal.contains("Step one."));
        assert_eq!(
            parse_plan_task_files(&prompt, &id).unwrap(),
            vec!["src/allowed.rs"]
        );
    }

    #[test]
    fn allowlist_rows_skip_fenced_files_sections_and_rows() {
        let id = format!("T-{:02}", 18);
        let prompt = format!(
            "```markdown\n## Files to Create or Modify\n- `src/real.rs` — fenced section\n```\n\n## Files to Create or Modify\n```text\n- `src/real.rs` — fenced row\n```\n- `src/real.rs` — real row\n\n## Tasks\n- [ ] {id} — Update.\n  - **Files**: `src/real.rs`\n"
        );
        let spec = assemble_plan_task_spec(&strict_input(&prompt, &id))
            .unwrap()
            .markdown;
        assert!(spec.contains("- `src/real.rs` — real row"), "{spec}");
        assert!(!spec.contains("fenced section"), "{spec}");
        assert!(!spec.contains("fenced row"), "{spec}");
    }

    #[test]
    fn strict_plan_extraction_rejects_duplicate_selected_identity() {
        let id = format!("T-{:02}", 4);
        let other = format!("T-{:02}", 5);
        let prompt = format!(
            "## Files to Create or Modify\n\n- `src/first.rs`\n- `src/second.rs`\n\n## Tasks\n\n- [x] {id} — first\n  - **Files**: `src/first.rs`\n- [ ] {other} — other\n  - **Files**: `src/other.rs`\n- [ ] **{id}** — second\n  - **Files**: `src/second.rs`\n"
        );
        assert!(extract_plan_task_goal(&prompt, &id).is_err());
        assert!(parse_plan_task_files(&prompt, &id).is_err());
        assert!(assemble_plan_task_spec(&strict_input(&prompt, &id)).is_err());
        assert_eq!(
            parse_plan_task_files(&prompt, &other).unwrap(),
            vec!["src/other.rs"]
        );
    }
}

#[cfg(test)]
mod finalize_review_tests {
    use super::*;

    const SENTINELS: [&str; 5] = [
        "SENTINEL-VERDICT-PASS",
        "SENTINEL-STATUS-LINE",
        "SENTINEL-HANDOFF-HISTORY",
        "SENTINEL-TASK-LIST",
        "SENTINEL-APPROVAL",
    ];

    // Task ids are composed at runtime, never written as literals.
    fn tid(n: u32) -> String {
        format!("T-{:03}", n)
    }

    fn source_plan() -> String {
        "# Plan\n\n\
         ## Approval\n\nSENTINEL-APPROVAL\n\n\
         ## Goal\n\nLand the plan.\n\n\
         ## Requirements\n\n- [ ] R1 — Do the thing.\n\n\
         ## Review Results\n\nSENTINEL-VERDICT-PASS\n\n\
         ## Success Criteria\n\n- It lands.\n\n\
         ## Test Plan\n\n| ID | Type |\n| --- | --- |\n| PROBE-A | unit |\n\n\
         ## Status\n\nSENTINEL-STATUS-LINE\n\n### Handoff Notes\n\nSENTINEL-HANDOFF-HISTORY\n\n\
         ## Tasks\n\nSENTINEL-TASK-LIST\n"
            .to_string()
    }

    fn contract() -> String {
        format!(
            "intro the reviewer must not see\n\n{FINALIZE_REVIEW_CONTRACT_START}\n\n\
             **Permitted inputs.** The plan Goal.\n\n**Forbidden inputs.** Every receipt.\n\n\
             {FINALIZE_REVIEW_CONTRACT_END}\n\ndispatch and repair steps\n"
        )
    }

    fn assemble_with(contract_body: &str) -> Result<TaskSpec, FinalizeReviewError> {
        let sources = extract_finalize_review_sources(&source_plan())?;
        assemble_finalize_review_spec(&FinalizeReviewSpecInput {
            plan_slug: "demo-plan",
            source_plan_path: ".dev/plans/demo-plan.md",
            generated: "2026-10-08T00:00:00Z",
            git_branch: "feat-demo",
            git_head: "abc1234",
            sources: &sources,
            contract_body,
            contract_source: "plugins/gal-core/commands/gal-finalize/SKILL.template.md",
            evidence_view: "Evidence view: path=demo/evidence-view.md sha256=0f",
            receipt_path: ".dev/pipeline/demo-plan/finalize-review/review.receipt.md",
        })
    }

    #[test]
    fn spec_holds_only_permitted_sections_and_the_bounded_fragment() {
        let spec = assemble_with(&contract()).unwrap().markdown;
        for needed in [
            "Land the plan.",
            "R1 — Do the thing.",
            "It lands.",
            "| PROBE-A | unit |",
            "Evidence view: path=demo/evidence-view.md sha256=0f",
            "**Permitted inputs.** The plan Goal.",
            "**Forbidden inputs.** Every receipt.",
            "review.receipt.md",
        ] {
            assert!(spec.contains(needed), "missing {needed}");
        }
        for sentinel in SENTINELS {
            assert!(!spec.contains(sentinel), "leaked {sentinel}");
        }
        assert!(!spec.contains("intro the reviewer must not see"));
        assert!(!spec.contains("dispatch and repair steps"));
        assert!(!spec.contains("Affected Files"));
        assert!(!spec.contains("Task Goal"));
        assert!(spec.contains("Receipt-Only Scope"));
        assert!(spec.contains("Review Independence: full"));
    }

    #[test]
    fn finalize_review_evidence_contract_states_every_shape_rule() {
        let spec = assemble_with(&contract()).unwrap().markdown;
        for sentence in [
            // Rule 1: one heading, the table header, and the row count.
            "`## Review Results` holds exactly one `### Finalize Review ` heading, followed by a table whose header has the columns `Requirement`, `L1`, `L2`, `L3`, and `L4`. The data row count equals the number of lines in `## Requirements` that match `- [ ] R<digits> — ` or `- [x] R<digits> — `. Checked and unchecked boxes both count, and a requirement whose number carries a letter is not counted.",
            // Rule 2: the layer cell format.
            "Each layer cell is `PASS`, `FAIL`, or `N/A`, then `—` with one space on each side, then a non-empty explanation.",
            // Rule 3: no pipe inside a cell.
            "Cell content must not contain the `|` character.",
            // Rule 4: where N/A is refused.
            "L1 cannot be `N/A`, and the four layer cells of a row cannot all be `N/A`.",
            // Rule 5: the L4 JSON.
            "The text after the separator in an L4 cell is single-line JSON with no line break, code fence, or HTML comment marker. It is an object with only the keys `new-trust-boundaries` and `guard-preservation`, and each of these is an object with only `result`, `reason`, and `evidence`. `result` is `pass` or `not-applicable`, and `reason` is a non-empty string. `evidence` is a non-empty array of distinct `path:line` strings, also when `result` is `not-applicable`, and each entry names an existing file in the repository by its repository-relative path and an existing line number. When the L4 cell is `N/A`, both `result` values must be `not-applicable`. When it is `PASS`, they cannot both be `not-applicable`. It cannot be `FAIL`.",
            // Rule 6: documentation L1.
            "The documentation L1 rule applies to a requirement row when every Test Plan row mapped to it has the Type `documentation`, `grep`, or `manual`, and either at least one of them is `documentation` or `grep`, or the verification layers of every task are only `contract-doc`. L1 of such a row must contain the words `diff` and `output` and cite every documentation command that was actually selected.",
            // Rule 7: identifier code spans.
            "A code span in L1 that contains an underscore and looks like an identifier must be found in a `.rs` file under `crates/`. This check is skipped when the repository has no `crates/` directory.",
            // Rule 8: the independence line.
            "Exactly one `Review Independence:` line follows the table. For a review produced through dispatch, its value must exactly equal the required value, which is `full` for a dispatched review and `DEGRADED_HOST_SUBAGENT` for a host-subagent review.",
        ] {
            assert!(spec.contains(sentence), "missing shape rule: {sentence}");
        }
    }

    #[test]
    fn spec_rejects_missing_sources_and_contract_material() {
        let no_goal = source_plan().replace("## Goal\n\nLand the plan.\n\n", "");
        assert_eq!(
            extract_finalize_review_sources(&no_goal),
            Err(FinalizeReviewError::Pipeline(
                PipelineError::MissingSection("Goal")
            ))
        );
        let twice = format!("{}\n## Goal\n\nAgain.\n", source_plan());
        assert_eq!(
            extract_finalize_review_sources(&twice),
            Err(FinalizeReviewError::Pipeline(
                PipelineError::DuplicateSection("Goal")
            ))
        );
        let empty = source_plan().replace("Land the plan.", "");
        assert_eq!(
            extract_finalize_review_sources(&empty),
            Err(FinalizeReviewError::InvalidInput("Goal"))
        );
        assert!(assemble_with("no markers here").is_err());
    }

    #[test]
    fn spec_rejects_blank_receipt_command_and_scope_inputs() {
        let sources = extract_finalize_review_sources(&source_plan()).unwrap();
        let contract = contract();
        let base = FinalizeReviewSpecInput {
            plan_slug: "demo-plan",
            source_plan_path: ".dev/plans/demo-plan.md",
            generated: "now",
            git_branch: "b",
            git_head: "h",
            sources: &sources,
            contract_body: &contract,
            contract_source: "src",
            evidence_view: "Evidence view: path=v.md sha256=0f",
            receipt_path: "r.md",
        };
        assert!(assemble_finalize_review_spec(&base).is_ok());
        let mut blank_receipt = base.clone();
        blank_receipt.receipt_path = "  ";
        assert_eq!(
            assemble_finalize_review_spec(&blank_receipt).unwrap_err(),
            FinalizeReviewError::InvalidInput("receipt_path")
        );
        let mut multiline = base.clone();
        multiline.evidence_view = "Evidence view: path=v.md\nsha256=0f";
        assert!(assemble_finalize_review_spec(&multiline).is_err());
        let mut fenced = base.clone();
        fenced.evidence_view = "Evidence view: ```";
        assert!(assemble_finalize_review_spec(&fenced).is_err());
    }

    #[test]
    fn contract_bounds_fail_closed() {
        let (s, e) = (FINALIZE_REVIEW_CONTRACT_START, FINALIZE_REVIEW_CONTRACT_END);
        assert_eq!(
            extract_finalize_review_contract(&format!("body\n{e}\n")),
            Err(FinalizeReviewError::ContractMarkerMissing("start"))
        );
        assert_eq!(
            extract_finalize_review_contract(&format!("{s}\nbody\n")),
            Err(FinalizeReviewError::ContractMarkerMissing("end"))
        );
        assert_eq!(
            extract_finalize_review_contract(&format!("{s}\na\n{e}\n{s}\nb\n{e}\n")),
            Err(FinalizeReviewError::ContractMarkerDuplicate("start"))
        );
        assert_eq!(
            extract_finalize_review_contract(&format!("{e}\na\n{s}\n")),
            Err(FinalizeReviewError::ContractMarkersReversed)
        );
        assert_eq!(
            extract_finalize_review_contract(&format!("text {s} more\na\n{e}\n")),
            Err(FinalizeReviewError::ContractMarkerMalformed("start"))
        );
        assert_eq!(
            extract_finalize_review_contract(&format!("{s}\n\n  \n{e}\n")),
            Err(FinalizeReviewError::ContractFragmentEmpty)
        );
        assert_eq!(
            extract_finalize_review_contract(&format!("x\n{s}\nline one\n\nline two\n{e}\ny\n"))
                .unwrap(),
            "line one\n\nline two"
        );
    }

    fn prompt_with(review_results: &str) -> String {
        format!(
            "# Prompt\n\n## Test Results\n\nrow\n\n## Review Results\n\n{review_results}## Status\n\nkeep me\n"
        )
    }

    fn payload(date: &str, extra: &str) -> String {
        format!(
            "### Finalize Review {date}\n\n| Requirement | L1 | L2 | L3 | L4 |\n| --- | --- | --- | --- | --- |\n| R1 | a | b | c | d |\n\n{extra}Review Independence: full\n"
        )
    }

    fn render(prompt: &str, payload: &str) -> Result<String, FinalizeReviewError> {
        render_finalize_review_writeback(prompt.as_bytes(), payload.as_bytes())
            .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn writeback_installs_then_replaces_exactly_one_block() {
        let before = format!("### [{}] 2026-01-01\n\nunrelated audit row\n\n", tid(1));
        let prompt = prompt_with(&before);
        let first = render(&prompt, &payload("2026-10-08", "")).unwrap();
        assert!(first.starts_with("# Prompt\n\n## Test Results\n\nrow\n\n## Review Results\n\n"));
        assert!(first.contains(&before));
        assert!(first.ends_with("\n## Status\n\nkeep me\n"));
        assert_eq!(first.matches("### Finalize Review ").count(), 1);

        let second = render(&first, &payload("2026-10-09", "- finding\n")).unwrap();
        assert_eq!(second.matches("### Finalize Review ").count(), 1);
        assert!(second.contains("### Finalize Review 2026-10-09"));
        assert!(!second.contains("2026-10-08"));
        assert!(second.contains(&before));
        assert!(second.ends_with("\n## Status\n\nkeep me\n"));

        let again = render(&second, &payload("2026-10-09", "- finding\n")).unwrap();
        assert_eq!(again, second, "re-placing the same payload is a no-op");
    }

    #[test]
    fn writeback_replace_keeps_blocks_around_it() {
        let prompt = prompt_with(&format!(
            "### [{a}] 2026-01-01\n\nbefore\n\n### Finalize Review 2026-01-01\n\nold body\n\n#### Sub\n\nstill old\n\n### [{b}] 2026-02-02\n\nafter\n\n",
            a = tid(1),
            b = tid(2)
        ));
        let out = render(&prompt, &payload("2026-10-08", "")).unwrap();
        assert!(out.contains(&format!(
            "### [{}] 2026-01-01\n\nbefore\n\n### Finalize Review 2026-10-08",
            tid(1)
        )));
        assert!(out.contains(&format!(
            "Review Independence: full\n\n### [{}] 2026-02-02\n\nafter\n\n## Status",
            tid(2)
        )));
        assert!(!out.contains("old body"));
        assert!(!out.contains("still old"));
    }

    #[test]
    fn writeback_installs_when_review_results_is_the_last_section() {
        let prompt = "# P\n\n## Review Results\n\nnone yet\n".to_string();
        let out = render(&prompt, &payload("2026-10-08", "")).unwrap();
        assert!(out
            .starts_with("# P\n\n## Review Results\n\nnone yet\n\n### Finalize Review 2026-10-08"));
        assert!(out.ends_with("Review Independence: full\n"));
    }

    #[test]
    fn writeback_rejects_bad_payloads_without_mutation() {
        let prompt = prompt_with("");
        let task_heading = format!("### [{}] 2026-10-08\n\nbody\n", tid(1));
        assert_eq!(
            render(&prompt, &task_heading),
            Err(FinalizeReviewError::TaskHeading)
        );
        assert_eq!(
            render(&prompt, ""),
            Err(FinalizeReviewError::InvalidHeading)
        );
        assert_eq!(
            render(&prompt, "preamble\n### Finalize Review 2026-10-08\n"),
            Err(FinalizeReviewError::InvalidHeading)
        );
        assert_eq!(
            render(&prompt, "### Finalize Review 20261008\n"),
            Err(FinalizeReviewError::InvalidHeading)
        );
        let escaped = format!("{}\n## Status\n\nowned\n", payload("2026-10-08", ""));
        assert!(matches!(
            render(&prompt, &escaped),
            Err(FinalizeReviewError::OutOfBlockHeading(_))
        ));
        let indented = format!("{}   ## Status\n", payload("2026-10-08", ""));
        assert!(matches!(
            render(&prompt, &indented),
            Err(FinalizeReviewError::OutOfBlockHeading(_))
        ));
        let duplicate = format!(
            "{}\n{}",
            payload("2026-10-08", ""),
            payload("2026-10-09", "")
        );
        assert!(matches!(
            render(&prompt, &duplicate),
            Err(FinalizeReviewError::OutOfBlockHeading(_))
        ));
        let open_fence = format!("{}```\n## hidden\n", payload("2026-10-08", ""));
        assert_eq!(
            render(&prompt, &open_fence),
            Err(FinalizeReviewError::UnclosedFence)
        );
    }

    #[test]
    fn writeback_allows_headings_inside_a_closed_fence_and_deeper_levels() {
        let prompt = prompt_with("");
        let body = payload("2026-10-08", "#### Findings\n\n```\n## quoted\n```\n");
        assert!(render(&prompt, &body).is_ok());
    }

    #[test]
    fn writeback_rejects_bad_prompts_without_mutation() {
        let two = format!("{}\n## Review Results\n\nagain\n", prompt_with(""));
        assert_eq!(
            render(&two, &payload("2026-10-08", "")),
            Err(FinalizeReviewError::Pipeline(
                PipelineError::DuplicateSection("Review Results")
            ))
        );
        assert_eq!(
            render("# P\n\n## Status\n\nx\n", &payload("2026-10-08", "")),
            Err(FinalizeReviewError::Pipeline(
                PipelineError::MissingSection("Review Results")
            ))
        );
        let dup_blocks = prompt_with(
            "### Finalize Review 2026-01-01\n\na\n\n### Finalize Review 2026-01-02\n\nb\n\n",
        );
        assert_eq!(
            render(&dup_blocks, &payload("2026-10-08", "")),
            Err(FinalizeReviewError::DuplicateBlock(2))
        );
        let fenced_block = prompt_with("```\n### Finalize Review 2026-01-01\n```\n\n");
        let out = render(&fenced_block, &payload("2026-10-08", "")).unwrap();
        assert!(out.contains("```\n### Finalize Review 2026-01-01\n```"));
        assert!(out.contains("### Finalize Review 2026-10-08"));
        assert!(matches!(
            render_finalize_review_writeback(&[0xff, 0xfe], b"### Finalize Review 2026-10-08\n"),
            Err(FinalizeReviewError::Pipeline(PipelineError::PromptUtf8(_)))
        ));
    }

    // Plan-task identities are four characters wide, so compose them at runtime.
    fn risk_tid(n: u32) -> String {
        format!("T-{:02}", n)
    }

    fn risk_prompt(risk_field: Option<&str>, files_block: &str, header: bool) -> String {
        let mut out = String::new();
        if header {
            out.push_str("PROSE_AUDIT: required\n\n");
        }
        out.push_str(&format!("## Tasks\n\n- [ ] {} — Change.\n", risk_tid(2)));
        if let Some(risk) = risk_field {
            out.push_str(&format!("  - **Risk**: {risk}\n"));
        }
        out.push_str(files_block);
        out
    }

    fn risk_files(paths: &[&str]) -> String {
        let mut out = String::from("  - **Files**:\n");
        for path in paths {
            out.push_str(&format!("    - `{path}`\n"));
        }
        out
    }

    #[test]
    fn unified_risk_task_risk_parses_none_alone() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/a.rs"]), false);
        assert_eq!(task_risk(&prompt, &risk_tid(2)), TaskRisk::None);
    }

    #[test]
    fn unified_risk_task_risk_parses_trimmed_tags() {
        let prompt = risk_prompt(
            Some("security ,  public-api"),
            &risk_files(&["src/a.rs"]),
            false,
        );
        assert_eq!(
            task_risk(&prompt, &risk_tid(2)),
            TaskRisk::Tags(vec!["security".to_string(), "public-api".to_string()])
        );
    }

    #[test]
    fn unified_risk_none_with_other_values_is_unknown() {
        for value in ["none, security", "security, none"] {
            let prompt = risk_prompt(Some(value), &risk_files(&["src/a.rs"]), false);
            assert_eq!(
                task_risk(&prompt, &risk_tid(2)),
                TaskRisk::Unknown("none".to_string()),
                "value {value}"
            );
        }
    }

    #[test]
    fn unified_risk_unknown_tag_is_unknown() {
        let prompt = risk_prompt(Some("ui"), &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            task_risk(&prompt, &risk_tid(2)),
            TaskRisk::Unknown("ui".to_string())
        );
        let mixed = risk_prompt(Some("security, ui"), &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            task_risk(&mixed, &risk_tid(2)),
            TaskRisk::Unknown("ui".to_string())
        );
    }

    #[test]
    fn unified_risk_missing_or_misspelled_field_is_missing() {
        let absent = risk_prompt(None, &risk_files(&["src/a.rs"]), false);
        assert_eq!(task_risk(&absent, &risk_tid(2)), TaskRisk::Missing);
        let misspelled = format!(
            "## Tasks\n\n- [ ] {} — Change.\n  - **Risks**: none\n  - **Files**: `src/a.rs`\n",
            risk_tid(2)
        );
        assert_eq!(task_risk(&misspelled, &risk_tid(2)), TaskRisk::Missing);
        assert_eq!(task_risk(&absent, &risk_tid(99)), TaskRisk::Missing);
    }

    #[test]
    fn unified_risk_audit_missing_risk_requires_audit() {
        let prompt = risk_prompt(None, &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
            AuditRequirement {
                required: true,
                reason: "risk-missing".to_string(),
            }
        );
    }

    #[test]
    fn unified_risk_audit_each_high_risk_tag_requires_audit() {
        for tag in ["security", "data-migration", "concurrency", "public-api"] {
            let prompt = risk_prompt(Some(tag), &risk_files(&["src/a.rs"]), false);
            let decision = audit_requirement(&prompt, &risk_tid(2), Ok(&[]));
            assert!(decision.required, "tag {tag}");
            assert_eq!(decision.reason, format!("risk-tag:{tag}"));
        }
    }

    #[test]
    fn unified_risk_audit_unknown_value_requires_audit() {
        let prompt = risk_prompt(Some("ui"), &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
            AuditRequirement {
                required: true,
                reason: "risk-unknown:ui".to_string(),
            }
        );
        let none_mixed = risk_prompt(Some("none, security"), &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            audit_requirement(&none_mixed, &risk_tid(2), Ok(&[])).reason,
            "risk-unknown:none"
        );
    }

    #[test]
    fn unified_risk_audit_files_parse_failure_requires_audit() {
        let prompt = risk_prompt(Some("none"), "  - **Files**: src/a.rs\n", false);
        let cause = parse_plan_task_files(&prompt, &risk_tid(2)).unwrap_err();
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
            AuditRequirement {
                required: true,
                reason: format!("files-unreadable:{cause}"),
            }
        );
    }

    #[test]
    fn unified_risk_audit_protected_err_requires_audit_even_for_none() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Err("no heading")),
            AuditRequirement {
                required: true,
                reason: "protected-paths-unreadable:no heading".to_string(),
            }
        );
    }

    #[test]
    fn unified_risk_audit_protected_equal_path_requires_audit() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/core.rs"]), false);
        let entries = vec!["src/core.rs".to_string()];
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&entries)),
            AuditRequirement {
                required: true,
                reason: "protected-path:src/core.rs".to_string(),
            }
        );
    }

    #[test]
    fn unified_risk_audit_protected_prefix_with_slash_requires_audit() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/core/mod.rs"]), false);
        let entries = vec!["src/core/".to_string()];
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&entries)).reason,
            "protected-path:src/core/mod.rs"
        );
    }

    #[test]
    fn unified_risk_audit_protected_string_prefix_without_slash_is_not_protected() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/core.rs"]), false);
        let entries = vec!["src/core".to_string()];
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&entries)),
            AuditRequirement {
                required: false,
                reason: "risk-none".to_string(),
            }
        );
    }

    #[test]
    fn unified_risk_audit_prose_english_docs_requires_audit() {
        for path in ["docs/guide.md", "README.md"] {
            let prompt = risk_prompt(Some("none"), &risk_files(&[path]), true);
            assert_eq!(
                audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
                AuditRequirement {
                    required: true,
                    reason: "prose-audit".to_string(),
                },
                "path {path}"
            );
        }
    }

    #[test]
    fn unified_risk_audit_prose_header_without_english_docs_is_not_required() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/lib.rs"]), true);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
            "risk-none"
        );
    }

    #[test]
    fn unified_risk_audit_english_docs_without_header_is_not_required() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["docs/guide.md"]), false);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
            "risk-none"
        );
    }

    #[test]
    fn unified_risk_audit_i18n_docs_do_not_trigger_prose_audit() {
        let prompt = risk_prompt(
            Some("none"),
            &risk_files(&["docs/i18n/zh-TW/guide.zh-TW.md"]),
            true,
        );
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
            AuditRequirement {
                required: false,
                reason: "risk-none".to_string(),
            }
        );
    }

    #[test]
    fn unified_risk_audit_header_after_first_heading_is_ignored() {
        let prompt = format!(
            "## Tasks\n\nPROSE_AUDIT: required\n\n- [ ] {} — Change.\n  - **Risk**: none\n{}",
            risk_tid(2),
            risk_files(&["docs/guide.md"])
        );
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
            "risk-none"
        );
    }

    #[test]
    fn unified_risk_audit_ancestor_directory_in_files_requires_audit() {
        let entries = vec!["plugins/gal-core/commands".to_string()];
        for dir in ["plugins/gal-core/", "plugins/"] {
            let prompt = risk_prompt(Some("none"), &risk_files(&[dir]), false);
            let decision = audit_requirement(&prompt, &risk_tid(2), Ok(&entries));
            assert!(decision.required, "dir {dir}");
            assert!(decision.reason.starts_with("protected-path:"), "dir {dir}");
        }
    }

    #[test]
    fn unified_risk_audit_bare_basename_in_files_requires_audit() {
        let entries = vec!["crates/cli/Cargo.toml".to_string()];
        let prompt = risk_prompt(Some("none"), &risk_files(&["Cargo.toml"]), false);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&entries)),
            AuditRequirement {
                required: true,
                reason: "protected-path-ambiguous:Cargo.toml".to_string(),
            }
        );
    }

    #[test]
    fn unified_risk_audit_prose_docs_ancestor_requires_audit() {
        for dir in ["docs/"] {
            let prompt = risk_prompt(Some("none"), &risk_files(&[dir]), true);
            assert_eq!(
                audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
                "prose-audit",
                "dir {dir}"
            );
        }
    }

    #[test]
    fn unified_risk_audit_prose_bare_markdown_basename_requires_audit() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["CHANGELOG.md"]), true);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
            "prose-audit"
        );
    }

    #[test]
    fn unified_risk_audit_shared_string_prefix_does_not_intersect_ancestor() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/co"]), false);
        let entries = vec!["src/core/mod.rs".to_string()];
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&entries)).reason,
            "risk-none"
        );
    }

    #[test]
    fn unified_risk_audit_risk_none_is_not_required() {
        let prompt = risk_prompt(Some("none"), &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
            AuditRequirement {
                required: false,
                reason: "risk-none".to_string(),
            }
        );
    }
}

#[cfg(test)]
mod l3_review_tests {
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
        let mut old = String::from(
            "| ID | Claim | Code | Verdict | Commit |\n| --- | --- | --- | --- | --- |\n",
        );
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
        let written =
            render_finalize_review_writeback(prompt.as_bytes(), payload.as_bytes()).unwrap();
        let written = String::from_utf8(written).unwrap();
        assert!(unified_l3_needing(&rows, &[], &written).is_empty());
    }
}

#[cfg(test)]
mod audit_scope_tests {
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

    fn unified_audit_receipt(
        files: &[(&str, &str)],
        prose: &[(&str, &str)],
        marker: &str,
    ) -> String {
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
            message.contains(
                "the prose-audit table has no verdict for [docs/a.md:9-9, docs/b.md:1-2]"
            ),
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
        let receipt =
            unified_audit_receipt(&[("a.rs", "PASS")], &[("README.md:1-1", "PASS")], "CLEAR");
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
        let rendered =
            render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "audit", &task);
        assert!(rendered.is_ok());
    }
}
