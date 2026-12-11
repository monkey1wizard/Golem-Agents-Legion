use super::*;

/// 5 KB soft target for a task spec (legacy warns past this).
pub const SPEC_SIZE_TARGET_BYTES: usize = 5 * 1024;

/// Writing-quality block shared by every assembled spec.
pub(super) const WRITING_QUALITY_BLOCK: &str = "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home.\n\n";

/// Formatter-scope directive appended to every allowlist block.
pub(super) const FORMATTER_SCOPE_BLOCK: &str = "Formatters and other auto-fixers run only on the allowlisted files. Before finishing, run `git status --porcelain` and restore any non-allowlisted file that your own formatter run changed.";

pub(super) fn is_h2_header(line: &str, header: &str) -> bool {
    line.trim_end()
        .strip_prefix("## ")
        .map(|rest| rest.trim() == header)
        .unwrap_or(false)
}

/// A level-2 boundary: `##` followed by whitespace (matches legacy `^##\s+`).
/// `### ...` is not a boundary because `##` is followed by `#`, not whitespace.
pub(super) fn is_h2_boundary(line: &str) -> bool {
    line.strip_prefix("##")
        .map(|rest| rest.starts_with(char::is_whitespace))
        .unwrap_or(false)
}

pub(super) fn section_lines<'a>(lines: &[&'a str], header: &str) -> Vec<&'a str> {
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

pub(super) fn unfenced_section_lines<'a>(lines: &[&'a str], header: &str) -> Vec<&'a str> {
    unfenced_section_lines_with_numbers(lines, header)
        .into_iter()
        .map(|(_, line)| line)
        .collect()
}

pub(super) fn unfenced_section_lines_with_numbers<'a>(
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
pub(super) fn strip_checkbox_bullet(line: &str) -> Option<&str> {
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
pub(super) fn progress_free_text(text: &str) -> String {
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

/// The immutable contract text of a plan prompt: the progress-free text without the whole of
/// `## Test Results` and `## Review Results`, each from its heading to the next `## ` heading.
/// This is the single definition of the text that a task contract covers, so a sentence added
/// anywhere inside those two sections never changes the contract.
pub fn immutable_contract_text(text: &str) -> String {
    contract_text(text, false)
}

/// The text that a host attempt compares between open and close: the immutable contract text
/// without any `### Decisions` subsection, which the orchestrator appends to while an attempt
/// is open. A task block edit still changes it.
pub fn prompt_contract_text(text: &str) -> String {
    contract_text(text, true)
}

/// Versioned digest of [`prompt_contract_text`]: `v1-prompt-contract:` plus the sha256 hex.
/// `None` when the prompt is not UTF-8.
pub fn prompt_contract_digest(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(format!(
        "v1-prompt-contract:{}",
        crate::usage::digest_bytes(prompt_contract_text(text).as_bytes())
    ))
}

/// The one walker behind both texts. `drop_decisions` also drops each `### Decisions`
/// subsection from its heading to the next `## ` or `### ` heading.
fn contract_text(text: &str, drop_decisions: bool) -> String {
    let mut results = false;
    let mut decisions = false;
    let mut kept = Vec::new();
    for line in text.lines() {
        if line.starts_with("## ") {
            results = matches!(line.trim(), "## Test Results" | "## Review Results");
            decisions = false;
        } else if line.starts_with("### ") {
            decisions = drop_decisions && line.trim() == "### Decisions";
        }
        if !results && !decisions {
            kept.push(line);
        }
    }
    progress_free_text(&kept.join("\n"))
}

/// Versioned digest of one task's contract: `v2-task:` plus the sha256 hex of
/// the immutable contract text without the `## Tasks` blocks of every other task.
/// Shared sections and task detail subsections stay in the digest.
pub fn task_contract_digest(text: &str, task_id: &str) -> String {
    let projected = immutable_contract_text(text);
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
        "v2-task:{}",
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

pub(super) fn is_task_start(line: &str, task_id: &str) -> bool {
    parse_plan_task_bullet(line).is_some_and(|task| task.id == task_id)
}

/// Any top-level task bullet `- [.] **?T-<digits>` — ends the current block.
pub(super) fn is_any_task_bullet(line: &str) -> bool {
    parse_plan_task_bullet(line).is_some()
}

/// A Markdown heading at the detail-section depth or deeper.
pub(super) fn is_task_detail_heading(line: &str) -> bool {
    line.strip_prefix("###")
        .map(|rest| rest.starts_with('#') || rest.chars().next().is_some_and(char::is_whitespace))
        .unwrap_or(false)
}

pub(super) fn fence_delimiter(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&ch| ch == marker).count();
    (count >= 3).then_some((marker, count))
}

pub(super) fn fence_closes(line: &str, marker: char, minimum_length: usize) -> bool {
    let trimmed = line.trim_start();
    let count = trimmed.chars().take_while(|&ch| ch == marker).count();
    count >= minimum_length && trimmed[count..].trim().is_empty()
}

pub(super) fn strict_plan_task_block<'a>(
    lines: &[&'a str],
    task_id: &str,
) -> Result<Vec<&'a str>, PipelineError> {
    Ok(strict_plan_task_block_with_numbers(lines, task_id)?
        .into_iter()
        .map(|(_, line)| line)
        .collect())
}

pub(super) fn strict_plan_task_block_with_numbers<'a>(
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
pub(super) fn looks_like_checkbox_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix(['-', '*', '+'])
        .is_some_and(|rest| rest.trim_start().starts_with('['))
}

/// Strip a bullet (`-`, `*`, `+`) or ordered (`1.`, `1)`) list marker.
pub(super) fn strip_list_marker(line: &str) -> Option<&str> {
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

pub(super) fn is_dash_like(ch: char) -> bool {
    matches!(
        ch,
        '-' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE63}' | '\u{FF0D}'
    )
}

/// A list item whose content starts with a task-like identity: an optional
/// bracket checkbox of any shape, optional emphasis or code-span wrappers, then
/// `T` or `t`, a hyphen or Unicode dash, and an ASCII digit. Such an item is
/// either a canonical task bullet or a malformed one, never task body text.
pub(super) fn looks_like_task_item(line: &str) -> bool {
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

pub(super) fn malformed_plan_task_line(line: &str) -> bool {
    ((looks_like_checkbox_item(line) && line.contains("T-")) || looks_like_task_item(line))
        && parse_plan_task_bullet(line).is_none()
}

// Legacy generic assembly accepts synthetic task identifiers and checkbox
// shapes used by existing non-plan callers.
pub(super) fn generic_task_start(line: &str, task_id: &str) -> bool {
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

pub(super) fn generic_task_bullet(line: &str) -> bool {
    strip_checkbox_bullet(line)
        .map(|rest| rest.strip_prefix("**").unwrap_or(rest))
        .and_then(|rest| rest.strip_prefix("T-"))
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_digit())
}

pub(super) fn generic_task_block_lines<'a>(
    prompt_lines: &[&'a str],
    task_id: &str,
) -> Vec<&'a str> {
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

pub(super) fn fallback_file_lines(prompt_lines: &[&str]) -> Vec<String> {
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

pub(super) fn strict_fallback_file_lines(prompt_lines: &[&str]) -> Vec<String> {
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
pub(super) const BARE_FILENAME_EXTENSIONS: &[&str] = &[
    "md", "rs", "toml", "json", "ndjson", "yml", "yaml", "lock", "txt",
];

/// A root-level bare filename (no directory separator) with a recognized
/// extension, e.g. `CLAUDE.md` or `Cargo.toml`. Rejects anything containing
/// whitespace or with no dot, so generic backtick-quoted prose terms are
/// never mistaken for a path.
pub(super) fn looks_like_bare_filename(candidate: &str) -> bool {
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
pub(super) fn backtick_paths(text: &str) -> Vec<String> {
    backtick_paths_excluding(text, &|_| false)
}

/// [`backtick_paths`] with a caller-supplied exclusion predicate. `exclude`
/// receives each same-line code span's raw content, before trimming and brace
/// expansion, and a `true` answer drops that span from the result. Spans that
/// `exclude` keeps are extracted exactly as [`backtick_paths`] extracts them.
pub(super) fn backtick_paths_excluding(text: &str, exclude: &dyn Fn(&str) -> bool) -> Vec<String> {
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
pub(super) fn expand_brace_alternatives(s: &str) -> Vec<String> {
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
pub(super) fn subject_backtick_paths(line: &str) -> Vec<String> {
    let subject = line.split('—').next().unwrap_or(line);
    backtick_paths(subject)
}

pub(super) fn affected_file_lines(prompt_lines: &[&str], task_block: &[&str]) -> Vec<String> {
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

pub(super) fn strict_file_lines_for_paths(prompt_lines: &[&str], paths: &[String]) -> Vec<String> {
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

/// First `T-<digits>` task id from a `- [ ]` / `- [x]` checklist bullet in the prompt.
pub fn first_task_id(prompt_body: &str) -> Option<String> {
    let lines: Vec<_> = prompt_body.lines().collect();
    let start = lines.iter().position(|line| line.trim() == "## Tasks")?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("## "))
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());
    let mut fence: Option<(char, usize)> = None;
    for line in &lines[start + 1..end] {
        let trimmed = line.trim_start();
        if let Some(ch) = trimmed.chars().next().filter(|ch| *ch == '`' || *ch == '~') {
            let count = trimmed.chars().take_while(|current| current == &ch).count();
            if count >= 3 {
                match fence {
                    None => fence = Some((ch, count)),
                    Some((open, length)) if open == ch && count >= length => fence = None,
                    _ => {}
                }
                continue;
            }
        }
        if fence.is_none() {
            if let Some(task) = parse_plan_task_bullet(line) {
                return Some(task.id.to_string());
            }
        }
    }
    None
}
