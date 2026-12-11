use super::*;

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

pub(super) const AUDIT_FILE_COLUMNS: [&str; 3] = ["File", "Verdict", "Note"];
pub(super) const AUDIT_PROSE_COLUMNS: [&str; 3] = ["Lines", "Verdict", "Note"];

/// The verdict rows of the tables of `receipt` with the header `columns`, outside code fences.
/// A table is a run of lines that start with a pipe. The second value is every shape error.
pub(super) fn audit_table_rows(
    receipt: &str,
    columns: &[&str; 3],
) -> (Vec<(String, String)>, Vec<String>) {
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
pub(super) fn audit_table_problems(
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
