//! The lines of a prompt or a receipt that sit outside every code fence.

pub fn bounded_visible_line_slices(text: &str) -> Result<Vec<&str>, String> {
    let mut fence: Option<(char, usize)> = None;
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().unwrap_or(' ');
        let count = trimmed.chars().take_while(|c| *c == marker).count();
        if let Some((open, length)) = fence {
            if marker == open && count >= length && trimmed[count..].trim().is_empty() {
                fence = None;
            }
        } else if matches!(marker, '\u{60}' | '~') && count >= 3 {
            fence = Some((marker, count));
        } else {
            lines.push(line);
        }
    }
    if fence.is_some() {
        return Err("unclosed bounded evidence fence".into());
    }
    Ok(lines)
}

pub fn bounded_visible_lines(text: &str) -> Result<String, String> {
    Ok(bounded_visible_line_slices(text)?.join("\n"))
}
