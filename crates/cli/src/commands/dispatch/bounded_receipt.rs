use super::*;
use pipeline::phase_failure::BoundedReceiptError;
use test_engine::operation_record::{
    operation_sha256, operation_validate_binding, operation_validated_attempts,
};

pub(super) fn fill_bounded_results(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<Vec<u8>, String> {
    let Some(spec) = expected_selection else {
        return Ok(receipt.to_vec());
    };
    if !phase.eq_ignore_ascii_case("test") {
        return Ok(receipt.to_vec());
    }
    let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
    if pipeline::task_spec::acceptance_mode(prompt, task)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Ok(receipt.to_vec());
    }
    let text = std::str::from_utf8(receipt).map_err(|e| e.to_string())?;
    let lines = bounded_visible_line_slices(text)?;
    let visible = lines.join("\n");
    if pipeline::task_spec::test_verdict(&visible).is_err() {
        return Ok(receipt.to_vec());
    }
    let rows: Vec<_> = lines
        .iter()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Acceptance Evidence"))
        .collect();
    if rows.len() != 1 {
        return Ok(receipt.to_vec());
    }
    let mut evidence = match operation_parse_json(rows[0].as_bytes()) {
        Ok(value) => value,
        Err(_) => return Ok(receipt.to_vec()),
    };
    if !matches!(evidence["results"].as_array(), Some(results) if results.is_empty()) {
        return Ok(receipt.to_vec());
    }
    let pointer = bounded_selection_field(text)?;
    if bounded_selection_field(spec)? != pointer {
        return Err("bounded selection differs from the attempt spec".into());
    }
    let manifest = read_bounded_selection_manifest(root, source, task, &pointer)?;
    let units = manifest["units"]
        .as_array()
        .filter(|units| !units.is_empty())
        .ok_or("empty bounded selection")?;
    let results = units
        .iter()
        .map(|unit| {
            unit["result"]
                .as_str()
                .map(str::to_owned)
                .ok_or("missing immutable result path")
        })
        .collect::<Result<Vec<_>, _>>()?;
    evidence["results"] = serde_json::json!(results);
    let replacement = serde_json::to_string(&evidence).map_err(|e| e.to_string())?;
    let start = rows[0].as_ptr() as usize - text.as_ptr() as usize;
    let end = start + rows[0].len();
    let mut filled = Vec::with_capacity(receipt.len() + replacement.len());
    filled.extend_from_slice(&receipt[..start]);
    filled.extend_from_slice(replacement.as_bytes());
    filled.extend_from_slice(&receipt[end..]);
    Ok(filled)
}

pub(super) fn prepare_bounded_phase_receipt(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<Vec<u8>, BoundedReceiptError> {
    let filled = fill_bounded_results(
        root,
        source,
        prompt_bytes,
        receipt,
        phase,
        task,
        expected_selection,
    )?;
    classify_bounded_phase_receipt(
        root,
        source,
        prompt_bytes,
        &filled,
        phase,
        task,
        expected_selection,
    )?;
    Ok(filled)
}

pub(in crate::commands) fn validate_bounded_phase_receipt(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt_bytes: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<(), String> {
    classify_bounded_phase_receipt(
        root,
        source,
        prompt_bytes,
        receipt_bytes,
        phase,
        task,
        expected_selection,
    )
    .map_err(String::from)
}

/// Validate a bounded TEST receipt. A bad `Verdict` value is a format error.
/// A scope gap and the three binding mismatches are unclassified.
pub(super) fn classify_bounded_phase_receipt(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt_bytes: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<(), BoundedReceiptError> {
    if !phase.eq_ignore_ascii_case("test") {
        return Ok(());
    }
    let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
    if pipeline::task_spec::acceptance_mode(prompt, task)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Ok(());
    }
    let raw_receipt = std::str::from_utf8(receipt_bytes).map_err(|e| e.to_string())?;
    let visible = bounded_visible_lines(raw_receipt)?;
    let receipt = visible.as_str();
    let verdicts: Vec<_> = receipt
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Verdict"))
        .collect();
    if matches!(verdicts.as_slice(), [value] if value.eq_ignore_ascii_case("FAIL") || value.eq_ignore_ascii_case("BLOCKED"))
    {
        return Ok(());
    }
    pipeline::task_spec::test_verdict(receipt)?;
    if pipeline::task_spec::acceptance_mode(prompt, task).map_err(|e| e.to_string())?
        == Some(pipeline::task_spec::AcceptanceMode::Differential)
    {
        return Err(BoundedReceiptError::Unclassified("scope-gap: versioned differential requires paired execution provenance; final-only results cannot establish red-proof".into()));
    }
    let rows: Vec<_> = receipt
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Acceptance Evidence"))
        .collect();
    if rows.len() != 1 {
        return Err(ACCEPTANCE_EVIDENCE_ROWS_HINT.into());
    }
    let evidence = operation_parse_json(rows[0].as_bytes())?;
    let block =
        pipeline::task_spec::extract_plan_task_goal(prompt, task).map_err(|e| e.to_string())?;
    let commit = prompt
        .split_once("## Status")
        .and_then(|(_, status)| {
            status.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("Task Final Commit:")
                    .map(str::trim)
            })
        })
        .ok_or("missing Task Final Commit")?;
    let (run, execution) = regression_identity(root, source)?;
    let binding = serde_json::json!({"version":1,"run_id":run,"execution_binding_sha256":execution,
        "task_id":task,"commit":commit,"contract_sha256":operation_sha256(block.as_bytes())});
    let directory = root.join(resolve_receipt_path(Some(source), Some(task), "")?);
    let pointer = bounded_selection_field(receipt)?;
    if let Some(spec) = expected_selection {
        if bounded_selection_field(spec)? != pointer {
            return Err("bounded selection differs from the attempt spec".into());
        }
    }
    operation_fields(&pointer, &["binding", "manifest", "sha256"])?;
    if pointer["binding"] != binding {
        return Err(BoundedReceiptError::Unclassified("bounded selection pointer binding mismatch: rerun TEST on the current binding before AUDIT".into()));
    }
    let digest = pointer["sha256"]
        .as_str()
        .ok_or("invalid bounded selection digest")?;
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid bounded selection digest".into());
    }
    let name = format!("bounded-selection-{digest}.json");
    if pointer["manifest"] != name {
        return Err("invalid bounded selection path".into());
    }
    let bytes = std::fs::read(directory.join(name))
        .map_err(|e| format!("missing bounded selection: {e}"))?;
    if operation_sha256(&bytes) != digest {
        return Err("bounded selection digest mismatch".into());
    }
    let manifest = operation_parse_json(&bytes)?;
    if let Some(impact) = manifest.get("impact") {
        operation_fields(&manifest, &["binding", "units", "impact"])?;
        operation_fields(
            impact,
            &[
                "base_commit",
                "final_commit",
                "changed_inputs",
                "required_targets",
                "excluded_targets",
                "documents",
                "classification",
            ],
        )?;
        let base_commit = prompt
            .split_once("## Status")
            .and_then(|(_, status)| {
                status
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("Task Base Commit:").map(str::trim))
            })
            .ok_or("missing Task Base Commit")?;
        if impact["base_commit"] != base_commit || impact["final_commit"] != commit {
            return Err(BoundedReceiptError::Unclassified(
                "bounded impact commit binding mismatch".into(),
            ));
        }
        for field in ["changed_inputs", "documents"] {
            if !impact[field].as_array().is_some_and(|paths| {
                paths
                    .iter()
                    .all(|path| path.as_str().is_some_and(|path| !path.is_empty()))
            }) {
                return Err(format!("invalid bounded impact {field}").into());
            }
        }
        let required = impact["required_targets"]
            .as_array()
            .ok_or("invalid bounded impact required targets")?;
        for target in impact["excluded_targets"]
            .as_array()
            .ok_or("invalid bounded impact exclusions")?
        {
            operation_fields(target, &["package", "kind", "target", "reason"])?;
            if !["package", "kind", "target", "reason"].iter().all(|field| {
                target[field]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            }) {
                return Err("invalid bounded impact exclusion".into());
            }
        }
        for target in required {
            operation_fields(target, &["package", "kind", "target", "reasons"])?;
            if !["package", "kind", "target"]
                .iter()
                .all(|field| target[field].as_str().is_some_and(|name| !name.is_empty()))
                || !target["reasons"].as_array().is_some_and(|reasons| {
                    !reasons.is_empty()
                        && reasons.iter().all(|reason| {
                            impact["changed_inputs"]
                                .as_array()
                                .is_some_and(|inputs| inputs.contains(reason))
                        })
                })
            {
                return Err("invalid bounded impact target".into());
            }
        }
        match impact["classification"].as_str() {
            Some("code-tests") => {}
            Some("no-code-tests")
                if required.is_empty()
                    && impact["documents"]
                        .as_array()
                        .is_some_and(|paths| !paths.is_empty()) => {}
            _ => return Err("invalid bounded impact classification".into()),
        }
    } else {
        operation_fields(&manifest, &["binding", "units"])?;
    }
    if manifest["binding"] != binding {
        return Err(BoundedReceiptError::Unclassified(
            "bounded selection binding mismatch".into(),
        ));
    }
    let units = manifest["units"]
        .as_array()
        .filter(|units| !units.is_empty())
        .ok_or("empty bounded selection")?;
    acceptance_selection_diagnostic(&evidence, units)?;
    pipeline::task_spec::validate_acceptance_evidence(prompt, task, raw_receipt)
        .map_err(|e| e.to_string())?;
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let canonical_source = std::fs::canonicalize(source)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let plan_scope = resolve_scope(source)?;
    let mut selected = std::collections::BTreeSet::new();
    let mut results = std::collections::BTreeSet::new();
    let operation_root =
        std::fs::canonicalize(directory.join("operations")).map_err(|e| e.to_string())?;
    for unit in units {
        operation_fields(unit, &["id", "result", "result_sha256", "binding"])?;
        operation_validate_binding(&unit["binding"])?;
        let id = unit["id"].as_str().ok_or("invalid selected case id")?;
        if operation_key(&unit["binding"])? != id || !selected.insert(id.to_owned()) {
            return Err("duplicate or mismatched selected case id".into());
        }
        for (field, expected) in [
            ("run_id", run.as_str()),
            ("execution_binding_sha256", execution.as_str()),
            ("task_id", task),
            ("commit", commit),
            ("canonical_worktree", canonical_root.as_str()),
            ("canonical_prompt_path", canonical_source.as_str()),
            ("plan_scope", plan_scope.as_str()),
            ("phase", "test"),
        ] {
            if unit["binding"][field] != expected {
                return Err(format!("bounded unit {field} mismatch").into());
            }
        }
        if unit["binding"]["authority"]["kind"] != "regression" {
            return Err("bounded unit authority mismatch".into());
        }
        let raw_path = unit["result"]
            .as_str()
            .ok_or("missing immutable result path")?;
        let path = std::fs::canonicalize(raw_path).map_err(|e| e.to_string())?;
        if !path.starts_with(&operation_root)
            || path.file_name().is_none_or(|name| name != "result.json")
        {
            return Err("bounded result is outside task operation custody".into());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        if unit["result_sha256"] != operation_sha256(&bytes) {
            return Err("bounded result digest mismatch".into());
        }
        let operation = path
            .parent()
            .and_then(Path::parent)
            .ok_or("invalid operation path")?;
        if operation != operation_root.join(id) {
            return Err("bounded operation directory mismatch".into());
        }
        // A failed attempt can stay beside the pass as history, so the cited result must be the
        // result of the one passing attempt, not only a result under the same operation.
        let passing = operation_validated_attempts(operation, id, &unit["binding"], true, None)?;
        let cited = path.parent().ok_or("invalid operation path")?;
        let [attempt] = passing.as_slice() else {
            return Err("bounded result is incomplete".into());
        };
        if std::fs::canonicalize(attempt).map_err(|e| e.to_string())? != cited {
            return Err("bounded result is not the passing attempt".into());
        }
        if !results.insert(raw_path.to_owned()) {
            return Err("duplicate bounded result reference".into());
        }
    }
    let strings = |field: &str| -> Result<std::collections::BTreeSet<String>, String> {
        evidence[field]
            .as_array()
            .ok_or_else(|| format!("missing {field}"))?
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("invalid {field}"))
            })
            .collect()
    };
    if strings("selected")? != selected || strings("results")? != results {
        return Err(
            "Acceptance Evidence does not match executed selection and immutable results".into(),
        );
    }
    Ok(())
}

/// Why a task that needs no AUDIT cannot open a new AUDIT attempt.
pub(crate) fn audit_open_refusal(
    task: &str,
    decision: &pipeline::task_spec::AuditRequirement,
) -> Option<String> {
    (!decision.required).then(|| format!("AUDIT is not required for {task}: {}", decision.reason))
}

/// The refusal line of the AUDIT entry, if any. Only a new attempt is refused
/// for a task that needs no AUDIT. Closing or abandoning an open attempt is not.
pub(super) fn audit_entry_refusal(
    root: &Path,
    source: &Path,
    prompt: &str,
    task: &str,
    opening: bool,
) -> Option<String> {
    let decision =
        crate::commands::run_state::audit_requirement::audit_requirement_for(root, prompt, task);
    if opening {
        if let Some(reason) = audit_open_refusal(task, &decision) {
            return Some(format!("gal pipeline: AUDIT refused: {reason}"));
        }
    }
    if let Err(error) = validate_bounded_audit_entry(root, source, prompt, task) {
        return Some(format!("gal pipeline: {error}"));
    }
    if decision.required
        && pipeline::task_spec::acceptance_mode(prompt, task).is_ok_and(|mode| mode.is_none())
    {
        if let Err(error) = crate::commands::documentation_verification::require_audit_evidence(
            root, source, prompt, task,
        ) {
            return Some(
                crate::commands::documentation_verification::documentation_audit_refusal_line(
                    &error,
                ),
            );
        }
    }
    if opening {
        if let Err(reason) =
            crate::commands::converge_check::consumer_task_evidence(root, source, prompt, task)
        {
            return Some(format!(
                "gal pipeline: AUDIT refused: {}",
                crate::commands::converge_check::consumer_not_run_summary(&reason)
            ));
        }
    }
    None
}

pub(super) fn validate_bounded_audit_entry(
    root: &Path,
    source: &Path,
    prompt: &str,
    task: &str,
) -> Result<(), String> {
    if pipeline::task_spec::acceptance_mode(prompt, task)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Ok(());
    }
    let receipt = latest_test_receipt(prompt, task)?;
    pipeline::task_spec::test_verdict(&receipt)?;
    let bound = audit_drift_rebound_prompt(root, source, prompt, task, &receipt);
    validate_bounded_phase_receipt(
        root,
        source,
        bound.as_bytes(),
        receipt.as_bytes(),
        "test",
        task,
        None,
    )
}

/// The last `## Test Results` subsection of `task`, without fenced lines.
pub(super) fn latest_test_receipt(prompt: &str, task: &str) -> Result<String, String> {
    let visible = bounded_visible_lines(prompt)?;
    let lines: Vec<_> = visible.lines().collect();
    let section = lines
        .iter()
        .position(|line| line.trim() == "## Test Results")
        .ok_or("missing Test Results")?
        + 1;
    let end = (section..lines.len())
        .find(|index| lines[*index].starts_with("## "))
        .unwrap_or(lines.len());
    let heading = format!("### [{task}]");
    let start = (section..end)
        .rfind(|index| {
            lines[*index].trim_end() == heading || lines[*index].starts_with(&format!("{heading} "))
        })
        .ok_or("missing versioned TEST receipt before AUDIT")?;
    let end = (start + 1..end)
        .find(|index| lines[*index].starts_with("### "))
        .unwrap_or(end);
    Ok(lines[start..end].join("\n"))
}

/// Whether the TEST result of `task` is the PASS receipt that the TEST entry wrote under `thin`.
/// The conditions that let the entry write it must still hold.
pub(super) fn thin_gal_test_accepted(
    workdir: &Path,
    source: &Path,
    prompt: &str,
    task: &str,
) -> bool {
    thin_host_pin(workdir, source)
        && !thin_test_exception(prompt, task)
        && latest_test_receipt(prompt, task).is_ok_and(|receipt| {
            pipeline::task_spec::test_verdict(&receipt).is_ok()
                && receipt.lines().any(|line| {
                    pipeline::task_spec::receipt_field(line, "Producer") == Some("gal-test-entry")
                })
        })
}

/// The prompt that the binding compare of the AUDIT entry reads. The bounded selection pointer
/// keeps the commit that TEST ran on. When the task-level evidence query passes on the tree of
/// the current Task Final Commit, the compare reads the pointer commit as that field, so every
/// other binding field still has to be equal. In every other case the prompt is unchanged.
pub(super) fn audit_drift_rebound_prompt<'a>(
    root: &Path,
    source: &Path,
    prompt: &'a str,
    task: &str,
    receipt: &str,
) -> std::borrow::Cow<'a, str> {
    let rebound = || -> Option<String> {
        let pointer = bounded_selection_field(receipt).ok()?;
        let tested = pointer["binding"]["commit"]
            .as_str()
            .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let mut offset = prompt.find("## Status")?;
        let (line, current) = prompt[offset..].split_inclusive('\n').find_map(|line| {
            let value = line.trim().strip_prefix("Task Final Commit:");
            if value.is_none() {
                offset += line.len();
            }
            value.map(|value| (line, value.trim()))
        })?;
        if current == tested {
            return None;
        }
        let commit = crate::commands::test_engine_build::ebuild_git(
            root,
            None,
            &["rev-parse", "--verify", &format!("{current}^{{commit}}")],
        )
        .ok()?;
        crate::commands::test_evidence_query::query_task_evidence(
            &crate::commands::test_evidence_query::TaskQueryRequest {
                root,
                prompt: source,
                task,
                commit: &commit,
            },
        )
        .ok()?;
        Some(format!(
            "{}Task Final Commit: {tested}\n{}",
            &prompt[..offset],
            &prompt[offset + line.len()..]
        ))
    };
    rebound().map_or(std::borrow::Cow::Borrowed(prompt), std::borrow::Cow::Owned)
}

/// Compare the `selected` and `results` arrays with the manifest before the
/// generic set check. Each failure names the field, and an extra or missing
/// item reports its receipt index or manifest index. Order is not compared.
pub(super) fn acceptance_selection_diagnostic(
    evidence: &serde_json::Value,
    units: &[serde_json::Value],
) -> Result<(), String> {
    for (field, key) in [("selected", "id"), ("results", "result")] {
        let items = evidence[field]
            .as_array()
            .ok_or_else(|| format!("`{field}` must be an array of strings"))?;
        let mut strings = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            strings.push(
                item.as_str()
                    .ok_or_else(|| format!("`{field}[{index}]` must be a string"))?,
            );
        }
        let mut expected = Vec::with_capacity(units.len());
        for unit in units {
            expected.push(unit[key].as_str().ok_or("invalid bounded selection unit")?);
        }
        for (index, item) in strings.iter().enumerate() {
            if !expected.contains(item) {
                return Err(format!(
                    "extra `{field}` value `{item}` at receipt index {index} is not a manifest value"
                ));
            }
        }
        for (index, value) in expected.iter().enumerate() {
            if !strings.contains(value) {
                return Err(format!(
                    "missing `{field}` value `{value}` at manifest index {index}"
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn read_bounded_selection_manifest(
    root: &Path,
    source: &Path,
    task: &str,
    pointer: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let digest = pointer["sha256"]
        .as_str()
        .ok_or("invalid bounded selection digest")?;
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid bounded selection digest".into());
    }
    let directory = root.join(resolve_receipt_path(Some(source), Some(task), "")?);
    let bytes = std::fs::read(directory.join(format!("bounded-selection-{digest}.json")))
        .map_err(|e| format!("missing bounded selection: {e}"))?;
    if operation_sha256(&bytes) != digest {
        return Err("bounded selection digest mismatch".into());
    }
    operation_parse_json(&bytes)
}

pub(super) fn bounded_spec_arrays(
    workdir: &Path,
    source: &Path,
    task: &str,
    selection: &str,
) -> Result<String, String> {
    let pointer = operation_parse_json(selection.as_bytes())?;
    let manifest = read_bounded_selection_manifest(workdir, source, task, &pointer)?;
    let units = manifest["units"]
        .as_array()
        .filter(|units| !units.is_empty())
        .ok_or("empty bounded selection")?;
    let mut selected = Vec::with_capacity(units.len());
    let mut results = Vec::with_capacity(units.len());
    for unit in units {
        selected.push(unit["id"].as_str().ok_or("invalid selected case id")?);
        results.push(
            unit["result"]
                .as_str()
                .ok_or("missing immutable result path")?,
        );
    }
    Ok(format!(
        "Acceptance Evidence selected: {}\nAcceptance Evidence results: {}\nSet Acceptance Evidence results to [] and the runtime fills it from this manifest. Write Acceptance Evidence as one `Acceptance Evidence: {{...}}` line with the JSON on the same line, not as a heading with the JSON below it.",
        serde_json::to_string(&selected).map_err(|e| e.to_string())?,
        serde_json::to_string(&results).map_err(|e| e.to_string())?,
    ))
}

const ACCEPTANCE_EVIDENCE_ROWS_HINT: &str = "ambiguous Acceptance Evidence rows: write exactly one `Acceptance Evidence: {...}` line with the JSON on the same line, not a heading with the JSON below it";

const BOUNDED_SELECTION_HEADING_HINT: &str = "Bounded Selection heading body is not one JSON object; text inside a code fence is not read, write the object unfenced or as a single-line field";

pub(super) fn bounded_selection_field(text: &str) -> Result<serde_json::Value, String> {
    let visible = bounded_visible_lines(text)?;
    let rows: Vec<_> = visible
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Bounded Selection"))
        .collect();
    let headings = bounded_selection_heading_bodies(&visible);
    match (rows.len(), headings.len()) {
        (1, 0) => operation_parse_json(rows[0].as_bytes()),
        (0, 1) => {
            let body = headings[0].trim();
            let object = body
                .starts_with('{')
                .then(|| operation_parse_json(body.as_bytes()).ok())
                .flatten()
                .filter(serde_json::Value::is_object);
            object.ok_or_else(|| BOUNDED_SELECTION_HEADING_HINT.to_string())
        }
        _ => Err("missing or ambiguous Bounded Selection".into()),
    }
}

/// Bodies of every heading named `Bounded Selection`, at any level. A body ends at the next heading.
fn bounded_selection_heading_bodies(visible: &str) -> Vec<String> {
    let is_heading = |line: &str| {
        let trimmed = line.trim();
        let marks = trimmed.chars().take_while(|c| *c == '#').count();
        (1..=6).contains(&marks) && trimmed[marks..].starts_with(char::is_whitespace)
    };
    let mut bodies = Vec::new();
    let mut lines = visible.lines().peekable();
    while let Some(line) = lines.next() {
        if !is_heading(line) || line.trim().trim_start_matches('#').trim() != "Bounded Selection" {
            continue;
        }
        let mut body = Vec::new();
        while let Some(next) = lines.peek() {
            if is_heading(next) {
                break;
            }
            body.push(*next);
            lines.next();
        }
        bodies.push(body.join("\n"));
    }
    bodies
}

pub(in crate::commands) fn validate_bounded_host_receipt(
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    snapshot: &[u8],
    receipt: &[u8],
) -> Result<Vec<u8>, BoundedReceiptError> {
    let prompt = std::str::from_utf8(snapshot).map_err(|e| e.to_string())?;
    if manifest.phase != "test"
        || pipeline::task_spec::acceptance_mode(prompt, &manifest.task)
            .map_err(|e| e.to_string())?
            .is_none()
    {
        return Ok(receipt.to_vec());
    }
    let spec = std::fs::read_to_string(&manifest.spec_path).map_err(|e| e.to_string())?;
    if operation_sha256(spec.as_bytes()) != manifest.spec_sha256 {
        return Err("bounded attempt spec digest mismatch".into());
    }
    prepare_bounded_phase_receipt(
        &manifest.worktree,
        &manifest.prompt,
        snapshot,
        receipt,
        &manifest.phase,
        &manifest.task,
        Some(&spec),
    )
}
