use super::*;

/// Opening bound of the reviewer fragment inside the canonical finalize contract.
pub const FINALIZE_REVIEW_CONTRACT_START: &str = "<!-- gal:finalize-review-contract:start -->";
/// Closing bound of the reviewer fragment inside the canonical finalize contract.
pub const FINALIZE_REVIEW_CONTRACT_END: &str = "<!-- gal:finalize-review-contract:end -->";

pub(super) const FINALIZE_REVIEW_HEADING_PREFIX: &str = "### Finalize Review ";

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
pub(super) const FINALIZE_REVIEW_SHAPE_RULES: [&str; 8] = [
    "`## Review Results` holds exactly one `### Finalize Review ` heading, followed by a table whose header has the columns `Requirement`, `L1`, `L2`, `L3`, and `L4`. The data row count equals the number of lines in `## Requirements` that match `- [ ] R<digits> — ` or `- [x] R<digits> — `. Checked and unchecked boxes both count, and a requirement whose number carries a letter is not counted.",
    "Each layer cell is `PASS`, `FAIL`, or `N/A`, then `—` with one space on each side, then a non-empty explanation.",
    "Cell content must not contain the `|` character. The row is split at every `|`, so the extra columns are rejected as a cell format error or an L4 error.",
    "L1 cannot be `N/A`, and the four layer cells of a row cannot all be `N/A`.",
    "The text after the separator in an L4 cell is single-line JSON with no line break, code fence, or HTML comment marker. It is an object with only the keys `new-trust-boundaries` and `guard-preservation`, and each of these is an object with only `result`, `reason`, and `evidence`. `result` is `pass` or `not-applicable`, and `reason` is a non-empty string. `evidence` is a non-empty array of distinct `path:line` strings, also when `result` is `not-applicable`, and each entry names an existing file in the repository by its repository-relative path and an existing line number. When the L4 cell is `N/A`, both `result` values must be `not-applicable`. When it is `PASS`, they cannot both be `not-applicable`. It cannot be `FAIL`.",
    "The documentation L1 rule applies to a requirement row when every Test Plan row mapped to it has the Type `documentation`, `grep`, or `manual`, and either at least one of them is `documentation` or `grep`, or the verification layers of every task are only `contract-doc`. L1 of such a row must contain the words `diff` and `output` and cite every documentation command that was actually selected.",
    "A code span in L1 that contains an underscore and looks like an identifier must be found in a `.rs` file under `crates/`. This check is skipped when the repository has no `crates/` directory.",
    "Exactly one `Review Independence:` line follows the table. For a review produced through dispatch, its value must exactly equal the required value, which is `full` for a dispatched review and `DEGRADED_HOST_SUBAGENT` for a host-subagent review.",
];

pub(super) fn require_line(value: &str, name: &'static str) -> Result<(), FinalizeReviewError> {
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

pub(super) fn valid_review_heading(line: &str) -> bool {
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

pub(super) fn validate_review_payload(payload: &str) -> Result<(), FinalizeReviewError> {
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
