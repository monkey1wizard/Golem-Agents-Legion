//! The catalog of mechanical format repairs: which repair fits which failed check, how each repair
//! rewrites the target bytes, and the eligibility probe that nominates one.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairId {
    LeadingBom,
    HeadingLevel,
    BulletShape,
    TableShape,
    RetryFieldShape,
}

impl RepairId {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "leading-bom" => Ok(Self::LeadingBom),
            "heading-level" => Ok(Self::HeadingLevel),
            "bullet-shape" => Ok(Self::BulletShape),
            "table-shape" => Ok(Self::TableShape),
            "retry-field-shape" => Ok(Self::RetryFieldShape),
            _ => Err(format!("unsupported repair ID '{value}'")),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::LeadingBom => "leading-bom",
            Self::HeadingLevel => "heading-level",
            Self::BulletShape => "bullet-shape",
            Self::TableShape => "table-shape",
            Self::RetryFieldShape => "retry-field-shape",
        }
    }
}

pub fn lines_with_endings(bytes: &[u8]) -> Result<Vec<String>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "target is not UTF-8")?;
    Ok(text.split_inclusive('\n').map(str::to_owned).collect())
}

pub fn line_content(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

pub fn table_cells(line: &str) -> Option<Vec<&str>> {
    let value = line.trim();
    if value.len() < 2
        || !value.starts_with('|')
        || !value.ends_with('|')
        || value.contains("\\|")
        || value.contains('`')
    {
        return None;
    }
    Some(value[1..value.len() - 1].split('|').collect())
}

pub fn recognized_table_header(cells: &[&str]) -> bool {
    let normalized: Vec<String> = cells
        .iter()
        .map(|cell| cell.trim().to_ascii_lowercase())
        .collect();
    (normalized.iter().any(|cell| cell == "id") && normalized.iter().any(|cell| cell == "covers"))
        || normalized
            == [
                "id",
                "what to check",
                "expected result",
                "pass/fail rule",
                "why not automated",
            ]
        || normalized
            == [
                "id",
                "requirement",
                "check command",
                "expected result",
                "how to satisfy",
            ]
        || normalized == ["requirement", "l1", "l2", "l3", "l4"]
}

pub fn table_shape_candidate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut lines = lines_with_endings(bytes)?;
    let mut repaired = Vec::new();
    for index in 1..lines.len().saturating_sub(1) {
        let Some(header) = table_cells(line_content(&lines[index - 1])) else {
            continue;
        };
        let Some(delimiter) = table_cells(line_content(&lines[index])) else {
            continue;
        };
        let Some(data) = table_cells(line_content(&lines[index + 1])) else {
            continue;
        };
        if header.len() != delimiter.len() || header.len() != data.len() {
            continue;
        }
        if header.iter().any(|cell| cell.trim().is_empty()) || !recognized_table_header(&header) {
            continue;
        }
        let mut changed = false;
        let mut normalized = Vec::with_capacity(delimiter.len());
        let has_hyphen = delimiter.iter().any(|cell| cell.contains('-'));
        if !has_hyphen {
            return Err("table delimiter has no existing hyphen to normalize".into());
        }
        for cell in &delimiter {
            let raw = cell.trim();
            let left = raw.starts_with(':');
            let right = raw.ends_with(':');
            let core = raw.trim_matches(':');
            if !core.bytes().all(|byte| byte == b'-' || byte == b' ') {
                return Err("table delimiter contains unsupported or inferred cell".into());
            }
            let hyphens = core.chars().filter(|ch| *ch == '-').count();
            if hyphens == 0 {
                return Err("delimiter cell has no existing hyphen to normalize".into());
            }
            let body = "---".to_string();
            let cell = format!(
                "{}{}{}",
                if left { ":" } else { "" },
                body,
                if right { ":" } else { "" }
            );
            changed |= cell != raw;
            normalized.push(cell);
        }
        if changed {
            repaired.push(index);
            let newline = &lines[index][line_content(&lines[index]).len()..];
            let replacement = format!("| {} |{}", normalized.join(" | "), newline);
            lines[index] = replacement;
        }
    }
    if repaired.len() != 1 {
        return Err("table repair requires one unambiguous supported delimiter row".into());
    }
    Ok(lines.concat().into_bytes())
}

/// Read a Retry Handoff field label with an optional `- ` bullet and ASCII
/// label-case or spacing differences before the colon. `Status note` is
/// checked before `Status` so a note line never reads as a second status.
pub fn retry_field_label(content: &str) -> Option<(&'static str, &str)> {
    let trimmed = content.trim_start();
    let body = trimmed.strip_prefix("- ").unwrap_or(trimmed);
    for label in ["Status note", "Status", "Problem", "Next human step"] {
        let Some(head) = body.get(..label.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(label) {
            continue;
        }
        if let Some(value) = body[label.len()..]
            .trim_start_matches(' ')
            .strip_prefix(':')
        {
            return Some((label, value));
        }
    }
    None
}

/// The single Retry Handoff block a repair may touch. When `Current Task`
/// names an active task, only that task's headings count.
pub fn retry_block_range(lines: &[String]) -> Result<(usize, usize), String> {
    let text = lines.concat();
    let active = match crate::prompt_status::current_task_value(&text) {
        crate::prompt_status::CurrentTaskValue::Active(task) => Some(task),
        _ => None,
    };
    let headings: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let rest = line_content(line)
                .trim()
                .strip_prefix("#### Retry Handoff — ")?;
            let (id, phase) = rest.rsplit_once(" / ")?;
            if !matches!(phase, "IMPLEMENT" | "TEST" | "AUDIT") {
                return None;
            }
            if active.as_deref().is_some_and(|task| task != id) {
                return None;
            }
            Some(index)
        })
        .collect();
    if headings.len() != 1 {
        return Err("retry repair requires one recognized Retry Handoff".into());
    }
    let start = headings[0] + 1;
    let end = (start..lines.len())
        .find(|index| {
            let content = line_content(&lines[*index]).trim_start();
            content.starts_with("#### ")
                || content.starts_with("### ")
                || content.starts_with("## ")
        })
        .unwrap_or(lines.len());
    Ok((start, end))
}

pub fn retry_field_candidate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut lines = lines_with_endings(bytes)?;
    let (start, end) = retry_block_range(&lines)?;
    let mut found = std::collections::BTreeSet::new();
    let mut inline_note = false;
    let mut changed = false;
    for line in lines.iter_mut().take(end).skip(start) {
        let content = line_content(line).to_string();
        let Some((label, value)) = retry_field_label(&content) else {
            continue;
        };
        if !found.insert(label) {
            return Err("duplicate Retry Handoff field".into());
        }
        let newline = line[content.len()..].to_string();
        let normalized = match label {
            "Status" => {
                let value = value.trim_start();
                if let Some((status, suffix)) = value.split_once(" — ") {
                    if !matches!(status, "OPEN" | "RESOLVED") || suffix.trim().is_empty() {
                        return Err("unknown or empty Retry Handoff status note".into());
                    }
                    inline_note = true;
                    format!("- Status: {status}{newline}- Status note: — {suffix}{newline}")
                } else if matches!(value, "OPEN" | "RESOLVED") {
                    format!("- Status: {value}{newline}")
                } else {
                    return Err("unknown Retry Handoff status".into());
                }
            }
            "Status note" => format!("- Status note:{value}{newline}"),
            _ => {
                let value = value.strip_prefix(' ').unwrap_or(value);
                format!("- {label}: {value}{newline}")
            }
        };
        if normalized != *line {
            changed = true;
            *line = normalized;
        }
    }
    if inline_note && found.contains("Status note") {
        return Err("duplicate Retry Handoff status note".into());
    }
    if !found.contains("Problem") || !found.contains("Next human step") || !found.contains("Status")
    {
        return Err("Retry Handoff is missing required fields".into());
    }
    if !changed {
        return Err("Retry Handoff already has canonical fields".into());
    }
    Ok(lines.concat().into_bytes())
}

/// Line indices inside one `## <name>` section, excluding fenced regions.
pub fn unfenced_section_indices(lines: &[String], heading: &str) -> Vec<usize> {
    let mut in_section = false;
    let mut fence: Option<&str> = None;
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let content = line_content(line);
        let trimmed = content.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = &trimmed[..3];
            if fence.is_some_and(|active| active == marker) {
                fence = None;
            } else if fence.is_none() {
                fence = Some(marker);
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if content.starts_with("## ") {
            in_section = content == heading;
            continue;
        }
        if in_section {
            out.push(index);
        }
    }
    out
}

/// A task-looking bullet the bullet-shape repair recognizes. Spacing around
/// the dash, checkbox and optional bold wrapper is presentation. The ID's
/// numeric value, checkbox state, wrapper and everything after the ID are
/// protected.
pub struct TaskBulletShape<'a> {
    indent: &'a str,
    checkbox: &'a str,
    bold: bool,
    digits: &'a str,
    rest: &'a str,
}

impl TaskBulletShape<'_> {
    fn number(&self) -> Result<u32, String> {
        self.digits
            .parse()
            .map_err(|_| "invalid task ID digits".to_string())
    }

    fn canonical(&self) -> Result<String, String> {
        let wrap = if self.bold { "**" } else { "" };
        Ok(format!(
            "{}- {} {wrap}T-{:02}{wrap}{}",
            self.indent,
            self.checkbox,
            self.number()?,
            self.rest
        ))
    }
}

pub fn task_bullet_shape(content: &str) -> Result<Option<TaskBulletShape<'_>>, String> {
    let indent_len = content.len() - content.trim_start_matches(' ').len();
    let (indent, after_indent) = content.split_at(indent_len);
    let Some(after_dash) = after_indent.strip_prefix('-') else {
        return Ok(None);
    };
    let after_dash = after_dash.trim_start_matches(' ');
    let checkbox = if after_dash.starts_with("[ ]") {
        "[ ]"
    } else if after_dash.starts_with("[x]") {
        "[x]"
    } else {
        return Ok(None);
    };
    let tail = after_dash[3..].trim_start_matches(' ');
    let (bold, body) = match tail.strip_prefix("**") {
        Some(body) => (true, body),
        None => (false, tail),
    };
    let Some(number) = body.strip_prefix("T-") else {
        return Ok(None);
    };
    let digit_len = number.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len == 0 {
        return Ok(None);
    }
    let digits = &number[..digit_len];
    let mut rest = &number[digit_len..];
    if bold {
        rest = rest
            .strip_prefix("**")
            .ok_or("unmatched bold task wrapper")?;
    } else if rest.starts_with("**") {
        return Err("unmatched bold task wrapper".into());
    }
    if rest
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return Err("task ID has a word suffix".into());
    }
    if digits.len() > 2 {
        return Err("unsupported task ID width".into());
    }
    Ok(Some(TaskBulletShape {
        indent,
        checkbox,
        bold,
        digits,
        rest,
    }))
}

/// Boundary-delimited `T-<digits>` tokens as `(start, end, digits)`.
pub fn task_tokens(text: &str) -> Vec<(usize, usize, &str)> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("T-") {
        let start = from + offset;
        from = start + 2;
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            continue;
        }
        let digits = text[start + 2..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let end = start + 2 + digits;
        if digits == 0
            || bytes
                .get(end)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            continue;
        }
        tokens.push((start, end, &text[start + 2..end]));
        from = end;
    }
    tokens
}

pub fn rewrite_task_references(
    cell: &str,
    defined: &std::collections::BTreeSet<u32>,
) -> Result<String, String> {
    let mut out = String::with_capacity(cell.len() + 2);
    let mut last = 0;
    for (start, end, digits) in task_tokens(cell) {
        if digits.len() > 2 {
            return Err("unsupported task reference width".into());
        }
        let number: u32 = digits
            .parse()
            .map_err(|_| "invalid task reference digits")?;
        if !defined.contains(&number) {
            return Err("unresolved task reference prevents numeric normalization".into());
        }
        out.push_str(&cell[last..start]);
        out.push_str(&format!("T-{number:02}"));
        last = end;
    }
    out.push_str(&cell[last..]);
    Ok(out)
}

pub fn bullet_shape_candidate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut lines = lines_with_endings(bytes)?;
    let mut defined = std::collections::BTreeSet::new();
    let mut padded = false;
    let mut edits = Vec::new();
    for index in unfenced_section_indices(&lines, "## Tasks") {
        let content = line_content(&lines[index]);
        let Some(shape) = task_bullet_shape(content)? else {
            continue;
        };
        if !defined.insert(shape.number()?) {
            return Err("duplicate task IDs prevent numeric normalization".into());
        }
        padded |= shape.digits.len() == 1;
        let canonical = shape.canonical()?;
        if canonical != content {
            edits.push((index, canonical));
        }
    }
    if edits.is_empty() {
        return Err("no supported task bullet shape found".into());
    }
    for (index, replacement) in edits {
        let ending = lines[index][line_content(&lines[index]).len()..].to_string();
        lines[index] = format!("{replacement}{ending}");
    }

    let mut covers_column = None;
    for index in unfenced_section_indices(&lines, "## Test Plan") {
        let line = &lines[index];
        let content = line_content(line).to_string();
        let Some(cells) = table_cells(&content) else {
            continue;
        };
        let normalized: Vec<String> = cells
            .iter()
            .map(|cell| cell.trim().to_ascii_lowercase())
            .collect();
        if normalized.iter().any(|cell| cell == "id")
            && normalized.iter().any(|cell| cell == "covers")
        {
            covers_column = normalized.iter().position(|cell| cell == "covers");
            continue;
        }
        let Some(column) = covers_column else {
            continue;
        };
        let Some(covers) = cells.get(column) else {
            return Err("Test Plan row has no recognized Covers cell".into());
        };
        let rewritten = rewrite_task_references(covers, &defined)?;
        if rewritten != *covers {
            let mut cells = cells.into_iter().map(str::to_owned).collect::<Vec<_>>();
            cells[column] = rewritten;
            let leading = content.len() - content.trim_start().len();
            let trailing = content.len() - content.trim_end().len();
            let newline = line[content.len()..].to_string();
            lines[index] = format!(
                "{}|{}|{}{}",
                &content[..leading],
                cells.join("|"),
                &content[content.len() - trailing..],
                newline
            );
        }
    }
    let repaired = lines.concat();
    if padded
        && task_tokens(&repaired)
            .iter()
            .any(|(_, _, digits)| digits.len() == 1)
    {
        return Err(
            "one-digit task reference outside recognized fields prevents numeric normalization"
                .into(),
        );
    }
    Ok(repaired.into_bytes())
}

pub fn candidate(id: &RepairId, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let repaired = match id {
        RepairId::LeadingBom if bytes.starts_with(&[0xef, 0xbb, 0xbf]) => Ok(bytes[3..].to_vec()),
        RepairId::HeadingLevel => {
            let text = std::str::from_utf8(bytes).map_err(|_| "target is not UTF-8")?;
            let lines: Vec<&str> = text.split_inclusive('\n').collect();
            let matches: Vec<_> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.trim_end_matches(['\r', '\n']) == "# Tasks")
                .collect();
            if matches.len() != 1 {
                return Err("heading repair requires one exact '# Tasks' line".into());
            }
            let (index, line) = matches[0];
            let replacement = line.replacen("# Tasks", "## Tasks", 1);
            let mut result = Vec::with_capacity(bytes.len() + 1);
            for (line_index, original) in lines.iter().enumerate() {
                result.extend_from_slice(if line_index == index {
                    replacement.as_bytes()
                } else {
                    original.as_bytes()
                });
            }
            Ok(result)
        }
        RepairId::BulletShape => bullet_shape_candidate(bytes),
        RepairId::TableShape => table_shape_candidate(bytes),
        RepairId::RetryFieldShape => retry_field_candidate(bytes),
        _ => Err("repair ID does not match the captured defect".into()),
    }?;
    let criteria_cells = |input: &[u8]| {
        crate::receipt::test_plan_table::scan_test_plan_rows(&String::from_utf8_lossy(input))
            .into_iter()
            .filter_map(|row| row.criteria_cell)
            .collect::<Vec<_>>()
    };
    if criteria_cells(bytes) != criteria_cells(&repaired) {
        return Err("format repair must preserve Criteria cells verbatim".into());
    }
    Ok(repaired)
}

/// Replace each boundary-delimited task token with its numeric identity.
pub fn normalize_task_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (start, end, digits) in task_tokens(text) {
        out.push_str(&text[last..start]);
        match digits.parse::<u32>() {
            Ok(number) => out.push_str(&format!("<T#{number}>")),
            Err(_) => out.push_str(&text[start..end]),
        }
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

/// Semantic record for bullet-shape: task bullets keep indent, checkbox,
/// wrapper, numeric identity and their exact remainder. Test Plan rows keep
/// every byte except the width of task-ID tokens in the recognized Covers
/// column, the only cell the candidate rewrites. All other lines are exact.
pub fn bullet_projection(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let lines = lines_with_endings(bytes)?;
    let tasks: std::collections::BTreeSet<usize> = unfenced_section_indices(&lines, "## Tasks")
        .into_iter()
        .collect();
    let plan: std::collections::BTreeSet<usize> = unfenced_section_indices(&lines, "## Test Plan")
        .into_iter()
        .collect();
    let mut covers_column = None;
    let mut out = String::with_capacity(bytes.len());
    for (index, line) in lines.iter().enumerate() {
        let content = line_content(line);
        let newline = &line[content.len()..];
        if tasks.contains(&index) {
            if let Ok(Some(shape)) = task_bullet_shape(content) {
                if let Ok(number) = shape.number() {
                    out.push_str(&format!(
                        "<TASK indent={} checkbox={} bold={} id={number}>{}{newline}",
                        shape.indent.len(),
                        shape.checkbox,
                        shape.bold,
                        shape.rest
                    ));
                    continue;
                }
            }
        } else if plan.contains(&index) {
            if let Some(cells) = table_cells(content) {
                let normalized: Vec<String> = cells
                    .iter()
                    .map(|cell| cell.trim().to_ascii_lowercase())
                    .collect();
                if normalized.iter().any(|cell| cell == "id")
                    && normalized.iter().any(|cell| cell == "covers")
                {
                    covers_column = normalized.iter().position(|cell| cell == "covers");
                } else if let Some(column) = covers_column.filter(|column| *column < cells.len()) {
                    let mut cells: Vec<String> = cells.into_iter().map(str::to_owned).collect();
                    cells[column] = normalize_task_tokens(&cells[column]);
                    let lead = &content[..content.len() - content.trim_start().len()];
                    let trail = &content[content.trim_end().len()..];
                    out.push_str(&format!("<ROW>{lead}|{}|{trail}{newline}", cells.join("|")));
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    Ok(out.into_bytes())
}

/// Semantic record for table-shape: a delimiter row keeps only its arity and
/// per-cell alignment. All other lines are exact.
pub fn table_projection(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let lines = lines_with_endings(bytes)?;
    let mut out = String::with_capacity(bytes.len());
    for line in &lines {
        let content = line_content(line);
        let signature = table_cells(content).and_then(|cells| {
            let mut signature = String::from("<DELIMITER");
            for cell in cells {
                let raw = cell.trim();
                let core = raw.trim_matches(':');
                if !core.contains('-') || !core.bytes().all(|byte| byte == b'-' || byte == b' ') {
                    return None;
                }
                signature.push(' ');
                signature.push(if raw.starts_with(':') { 'L' } else { '-' });
                signature.push(if raw.ends_with(':') { 'R' } else { '-' });
            }
            signature.push('>');
            Some(signature)
        });
        match signature {
            Some(signature) => {
                out.push_str(&signature);
                out.push_str(&line[content.len()..]);
            }
            None => out.push_str(line),
        }
    }
    Ok(out.into_bytes())
}

/// Semantic record for retry-field-shape: inside the selected Retry Handoff
/// block, known fields keep their label identity and value, and an inline
/// status note equals a separate `Status note` line with the same suffix.
pub fn retry_projection(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let lines = lines_with_endings(bytes)?;
    let Ok((start, end)) = retry_block_range(&lines) else {
        return Ok(bytes.to_vec());
    };
    let mut out = String::with_capacity(bytes.len());
    for (index, line) in lines.iter().enumerate() {
        let content = line_content(line);
        let newline = &line[content.len()..];
        if index < start || index >= end {
            out.push_str(line);
            continue;
        }
        match retry_field_label(content) {
            Some(("Status", value)) => {
                let value = value.trim_start();
                match value.split_once(" — ") {
                    Some((status, suffix)) => out.push_str(&format!(
                        "<STATUS>{status}{newline}<STATUS-NOTE> — {suffix}{newline}"
                    )),
                    None => out.push_str(&format!("<STATUS>{value}{newline}")),
                }
            }
            Some(("Status note", value)) => {
                out.push_str(&format!("<STATUS-NOTE>{value}{newline}"));
            }
            Some((label, value)) => out.push_str(&format!(
                "<FIELD {label}>{}{newline}",
                value.strip_prefix(' ').unwrap_or(value)
            )),
            None => out.push_str(line),
        }
    }
    Ok(out.into_bytes())
}

pub fn protected_projection(id: &RepairId, bytes: &[u8]) -> Result<Vec<u8>, String> {
    match id {
        RepairId::LeadingBom => Ok(bytes
            .strip_prefix(&[0xef, 0xbb, 0xbf])
            .unwrap_or(bytes)
            .to_vec()),
        RepairId::HeadingLevel => {
            let text = std::str::from_utf8(bytes).map_err(|_| "target is not UTF-8")?;
            let lines: Vec<&str> = text.split_inclusive('\n').collect();
            let matching: Vec<_> = lines
                .iter()
                .filter(|line| {
                    let content = line.trim_end_matches(['\r', '\n']);
                    content == "# Tasks" || content == "## Tasks"
                })
                .collect();
            if matching.len() != 1 {
                return Err("protected-record comparison requires one Tasks heading".into());
            }
            let mut projection = Vec::with_capacity(bytes.len());
            for line in lines {
                let content = line.trim_end_matches(['\r', '\n']);
                if content == "# Tasks" || content == "## Tasks" {
                    projection.extend_from_slice(b"<TASKS-HEADING>");
                    projection.extend_from_slice(&line[content.len()..].as_bytes());
                } else {
                    projection.extend_from_slice(line.as_bytes());
                }
            }
            Ok(projection)
        }
        RepairId::BulletShape => bullet_projection(bytes),
        RepairId::TableShape => table_projection(bytes),
        RepairId::RetryFieldShape => retry_projection(bytes),
    }
}

pub fn ensure_protected_records_unchanged(
    id: &RepairId,
    original: &[u8],
    candidate: &[u8],
) -> Result<(), String> {
    if protected_projection(id, original)? != protected_projection(id, candidate)? {
        Err("repair candidate changes protected records".into())
    } else {
        Ok(())
    }
}

/// Which bound target a supported check reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// A source plan: `.md` that is not an execution prompt.
    Source,
    /// An execution prompt: `.prompt.md`.
    Prompt,
}

impl TargetKind {
    fn matches(self, path: &str) -> bool {
        match self {
            TargetKind::Prompt => path.ends_with(".prompt.md"),
            TargetKind::Source => path.ends_with(".md") && !path.ends_with(".prompt.md"),
        }
    }
}

/// One supported `(repair, gate, mode, check)` pairing. The receipt
/// classifier and the helper read this single table, so a nomination and
/// its acceptance cannot drift apart.
pub struct RepairSupport {
    pub repair: &'static str,
    pub gate: &'static str,
    pub mode: Option<&'static str>,
    pub check: &'static str,
    pub target: TargetKind,
}

/// Gate name every pipeline-preflight receipt binds in its repair context.
pub const PREFLIGHT_GATE: &str = "preflight";
/// The only preflight mode eligible for catalog repair. Terminal-reverify
/// stays read-only, so its receipts never nominate a repair.
pub const PREFLIGHT_ORDINARY_MODE: &str = "ordinary";

/// Closed nomination table. A failed check outside it stays `owner`. The
/// boundary, converge, handback and quickfix gates are absent on purpose:
/// their failures are not single-target presentation defects, or their
/// validator reads surfaces the single-target probe does not hold.
pub const REPAIR_SUPPORT: &[RepairSupport] = &[
    RepairSupport {
        repair: "leading-bom",
        gate: "planning",
        mode: None,
        check: "required-sections",
        target: TargetKind::Source,
    },
    RepairSupport {
        repair: "leading-bom",
        gate: "prompt",
        mode: None,
        check: "tasks-heading",
        target: TargetKind::Prompt,
    },
    RepairSupport {
        repair: "heading-level",
        gate: "prompt",
        mode: None,
        check: "tasks-heading",
        target: TargetKind::Prompt,
    },
    RepairSupport {
        repair: "bullet-shape",
        gate: "refining",
        mode: None,
        check: "id-well-formed",
        target: TargetKind::Source,
    },
    RepairSupport {
        repair: "bullet-shape",
        gate: "prompt",
        mode: None,
        check: "unchecked-task-anchor",
        target: TargetKind::Prompt,
    },
    RepairSupport {
        repair: "bullet-shape",
        gate: PREFLIGHT_GATE,
        mode: Some(PREFLIGHT_ORDINARY_MODE),
        check: "tasks-well-formed",
        target: TargetKind::Prompt,
    },
    RepairSupport {
        repair: "table-shape",
        gate: "refining",
        mode: None,
        check: "test-plan-coverage",
        target: TargetKind::Source,
    },
    RepairSupport {
        repair: "table-shape",
        gate: "refining",
        mode: None,
        check: "owner-acceptance",
        target: TargetKind::Source,
    },
    RepairSupport {
        repair: "table-shape",
        gate: "refining",
        mode: None,
        check: "preconditions",
        target: TargetKind::Source,
    },
    RepairSupport {
        repair: "table-shape",
        gate: "finalize",
        mode: Some("hygiene-only"),
        check: "finalize-review-shape",
        target: TargetKind::Prompt,
    },
    RepairSupport {
        repair: "retry-field-shape",
        gate: PREFLIGHT_GATE,
        mode: Some(PREFLIGHT_ORDINARY_MODE),
        check: "retry-handoff-shape",
        target: TargetKind::Prompt,
    },
];

pub fn supported<'a>(
    gate: &'a str,
    mode: &'a str,
) -> impl Iterator<Item = &'static RepairSupport> + 'a {
    REPAIR_SUPPORT
        .iter()
        .filter(move |support| support.gate == gate && support.mode.is_none_or(|m| m == mode))
}

/// A gate's own validator: the failed check name, the candidate bytes and the repo-relative target
/// path. It reports whether the check passes on those bytes.
pub type CheckValidator<'a> = &'a dyn Fn(&str, &[u8], Option<&str>) -> bool;

/// The eligibility probe shared by nomination and the helper. It builds the
/// in-memory candidate, proves protected-record equality and idempotence, and
/// requires the failed check's own validator to pass on the candidate.
pub fn eligible_candidate(
    support: &RepairSupport,
    path: &str,
    bytes: &[u8],
    validate: CheckValidator<'_>,
) -> Result<Vec<u8>, String> {
    if !support.target.matches(path) {
        return Err("repair target kind does not match the failed check".into());
    }
    let id = RepairId::parse(support.repair)?;
    let repaired = candidate(&id, bytes)?;
    if repaired == bytes {
        return Err("repair candidate did not change bytes".into());
    }
    ensure_protected_records_unchanged(&id, bytes, &repaired)?;
    if candidate(&id, &repaired).is_ok() {
        return Err("repair candidate is not idempotent".into());
    }
    if !validate(support.check, &repaired, Some(path)) {
        return Err("candidate does not pass the failed check's validator".into());
    }
    Ok(repaired)
}

/// `nominate` with the failed check's validator supplied by the caller.
pub fn nominate_with(
    gate: &str,
    mode: &str,
    check: &str,
    path: &str,
    bytes: &[u8],
    validate: CheckValidator<'_>,
) -> Option<&'static str> {
    supported(gate, mode)
        .filter(|support| support.check == check)
        .find(|support| eligible_candidate(support, path, bytes, validate).is_ok())
        .map(|support| support.repair)
}

/// The exact disposition line a receipt renders for a nominated repair.
pub fn format_disposition_line(check: &str, repair: &str, target: &str) -> String {
    format!("- {check}: format (repair_id: {repair}, target: {target})")
}

/// One file that a repair may rewrite, with the bytes that were read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairTarget {
    pub path: String,
    pub sha256: String,
    pub raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairContext {
    pub gate: String,
    pub mode: String,
    pub attempt_id: String,
    pub round: u8,
    pub active_run_id: Option<String>,
    pub targets: Vec<RepairTarget>,
    pub factual_inputs: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repair_id_round_trips_through_its_name() {
        for name in [
            "leading-bom",
            "heading-level",
            "bullet-shape",
            "table-shape",
            "retry-field-shape",
        ] {
            assert_eq!(RepairId::parse(name).expect("known id").name(), name);
        }
        assert!(RepairId::parse("unknown").is_err());
    }

    #[test]
    fn the_disposition_line_names_the_check_repair_and_target() {
        assert_eq!(
            format_disposition_line("c", "leading-bom", "plan.md"),
            "- c: format (repair_id: leading-bom, target: plan.md)"
        );
    }

    #[test]
    fn lines_keep_their_line_endings() {
        assert_eq!(
            lines_with_endings(b"a\r\nb").expect("utf8"),
            ["a\r\n".to_owned(), "b".to_owned()]
        );
        assert!(lines_with_endings(&[0xff]).is_err());
    }

    #[test]
    fn every_supported_repair_names_a_known_gate_entry() {
        assert!(supported(PREFLIGHT_GATE, PREFLIGHT_ORDINARY_MODE).count() > 0);
        assert_eq!(supported("no-such-gate", "x").count(), 0);
    }
}
