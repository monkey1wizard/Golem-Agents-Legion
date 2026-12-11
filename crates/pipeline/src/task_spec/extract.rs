use super::*;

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
                let name = subject.trim_matches('`').trim();
                if !name.is_empty() && !name.contains(char::is_whitespace) {
                    return Err(PipelineError::Dispatch(format!(
                        "invalid Files field for {task_id}, line {number}: unrecognized root file name `{name}`, write it as `./{name}`"
                    )));
                }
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

pub(super) const HIGH_RISK_TAGS: [&str; 4] =
    ["security", "data-migration", "concurrency", "public-api"];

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

pub(super) fn parse_risk_value(value: &str) -> TaskRisk {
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

pub(super) fn normalize_repo_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string()
}

pub(super) fn path_is_under(path: &str, entry: &str) -> bool {
    path == entry || path.starts_with(&format!("{entry}/"))
}

/// An English Markdown document, which is what a prose-audit covers.
pub fn is_english_markdown_path(path: &str) -> bool {
    is_english_doc_path(path) && path.ends_with(".md")
}

pub(super) fn is_english_doc_path(path: &str) -> bool {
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

pub(super) fn retry_handoff_heading(line: &str, task_id: &str) -> Option<(String, String)> {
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

pub(super) fn handoff_field(lines: &[&str], label: &str) -> Option<String> {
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
