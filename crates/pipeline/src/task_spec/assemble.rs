use super::*;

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
pub(super) enum ReceiptPolicy {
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

pub(super) fn assemble_task_spec_with(
    input: &TaskSpecInput<'_>,
) -> Result<TaskSpec, PipelineError> {
    let task_goal = extract_task_goal(input.prompt_body, input.task_scope)?;
    let affected = extract_affected_files(input.prompt_body, input.task_scope);
    assemble_task_spec_render(input, task_goal, affected, None, ReceiptPolicy::General)
}

pub(super) fn assemble_task_spec_render(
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

pub(super) fn phase_receipt_format_instruction(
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

pub(super) fn criterion_receipt_instruction(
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

pub(super) fn covers_task(covers: &str, task: &str) -> bool {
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
