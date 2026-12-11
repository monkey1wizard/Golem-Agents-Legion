use super::*;

pub(super) fn unfenced_heading(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('#')
        && trimmed
            .as_bytes()
            .get(1)
            .is_some_and(|b| *b == b'#' || *b == b' ')
        && !trimmed.starts_with("####")
}

pub(super) fn fenced_lines(text: &str) -> Vec<(usize, usize, &str)> {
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

pub(super) fn is_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

pub(super) fn valid_payload_heading(line: &str, task_id: &str) -> bool {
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

pub(super) fn validate_payload(
    receipt: &str,
    phase: &str,
    task_id: &str,
) -> Result<(), PipelineError> {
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

pub(super) fn destination_section(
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
pub(super) struct AcceptanceContract {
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
pub(super) struct AcceptanceEvidence {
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
pub(super) struct DifferentialEvidence {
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
pub(super) fn check_acceptance_evidence_shape(raw: &str) -> Result<(), String> {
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

pub(super) fn write_back_instruction(
    phase: &str,
    prompt_path: &str,
    receipt_path: Option<&str>,
) -> String {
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
