//! Comment gate: checks that Rust comments state reasons instead of restating code.
//!
//! A comment should say what the code cannot say for itself. The gate reports
//! two levels of finding:
//!
//! * **Errors** (`C0`, `C1`, `C2`, `C3`, `C4`) are mechanical and block:
//!   a malformed allow marker, a file header longer than one line, a divider
//!   drawn with a comment, development history, and a pointer to a
//!   specification document.
//! * **Warnings** (`W1`, `W2`, `W3`) are keyword guesses and never block:
//!   a comment with no reason word, a number that the nearby code repeats, and
//!   a trailing comment with no reason word.
//!
//! Doc comments describe an API, so `W1` and `W3` do not apply to them. Tool
//! directives such as `SAFETY:` are skipped. An allow marker on the line
//! before a comment, `comment-lint-allow <rules>: <reason>`, skips the listed
//! rules for that comment.
//!
//! Plan-task IDs are left to the naming gate, which already blocks them.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

/// The marker that starts an allow comment.
pub const ALLOW_MARKER: &str = "comment-lint-allow";

/// Sample files for the reverse tests. They break the rules on purpose, so
/// the tree scan must not report them.
pub const FIXTURE_DIR: &str = "crates/cli/tests/fixtures/comment_gate/";

/// First-line prefixes of comments that a tool reads.
const DIRECTIVES: [&str; 5] = [
    "SAFETY:",
    "cspell:",
    "spell-checker:",
    "#region",
    "#endregion",
];

/// Words that signal a cause or a constraint. Extend this list when a real
/// reason comment is reported by `W1` or `W3`.
const REASON_WORDS: [&str; 34] = [
    "because",
    "so that",
    "so the",
    "otherwise",
    "must",
    "avoid",
    "avoids",
    "never",
    "or else",
    "unless",
    "since",
    "cannot",
    "can't",
    "would",
    "instead",
    "ensure",
    "ensures",
    "prevent",
    "prevents",
    "require",
    "requires",
    "required",
    "need",
    "needs",
    "in order to",
    "rather than",
    "lest",
    "only when",
    "only if",
    "fail closed",
    "fails closed",
    "to keep",
    "to stop",
    "why",
];

const HISTORY_PATTERNS: [&str; 4] = [
    r"\b[0-9]{4}-[0-9]{2}-[0-9]{2}\b",
    r"(?i)\bowner (?:decided|ruled|approved)\b",
    r"(?i)\b(?:for now|until then|strangler)\b",
    r"(?i)\bphase [0-9]+\b",
];

/// A bare document path is not a pointer here, because this code base reads
/// and writes those files and has to name them.
const POINTER_PATTERNS: [&str; 3] = [
    r"(?i)\b(?:see|per|refer to|described in|defined in|documented in)\s+`?(?:docs|\.dev)/\S+",
    r"(?i)\bsection [0-9]+(?:\.[0-9]+)*\b",
    r"§\s*[0-9]",
];

/// `#` is left out because comments here quote Markdown headings such as `###`.
const DIVIDER_CHARS: [char; 5] = ['-', '=', '*', '_', '~'];

/// How many code lines after a comment `W2` compares numbers against.
const NUMBER_WINDOW: usize = 5;

/// Whether a finding blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warning,
}

/// One rule broken by one comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Repository-relative path with `/` separators.
    pub path: String,
    /// 1-based first line of the comment.
    pub line: usize,
    /// 1-based last line of the comment.
    pub end_line: usize,
    /// Rule code such as `C2` or `W1`.
    pub rule: &'static str,
    pub message: String,
}

impl Finding {
    pub fn level(&self) -> Level {
        if self.rule.starts_with('C') {
            Level::Error
        } else {
            Level::Warning
        }
    }
}

/// The findings of one file or one tree, and the number of allow markers seen.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub allows: usize,
}

/// Line ranges that a diff added or changed, keyed by repository-relative path.
pub type ChangedLines = BTreeMap<String, Vec<(usize, usize)>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Line,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Raw {
    start: usize,
    end: usize,
    kind: Kind,
    doc: bool,
}

#[derive(Debug)]
struct Group {
    start: usize,
    start_line: usize,
    end_line: usize,
    kind: Kind,
    doc: bool,
    trailing: bool,
    lines: Vec<String>,
}

/// Compiled rules. Build once with [`CommentGate::new`], reuse across files.
pub struct CommentGate {
    reason: Regex,
    history: Vec<Regex>,
    pointers: Vec<Regex>,
    allow_full: Regex,
    number: Regex,
}

impl CommentGate {
    pub fn new() -> Result<Self, regex::Error> {
        let words: Vec<String> = REASON_WORDS.iter().map(|w| regex::escape(w)).collect();
        let compile = |patterns: &[&str]| -> Result<Vec<Regex>, regex::Error> {
            patterns.iter().map(|p| Regex::new(p)).collect()
        };
        Ok(Self {
            reason: Regex::new(&format!(r"(?i)\b(?:{})\b", words.join("|")))?,
            history: compile(&HISTORY_PATTERNS)?,
            pointers: compile(&POINTER_PATTERNS)?,
            allow_full: Regex::new(&format!(
                r"^{ALLOW_MARKER}\s+([CW][0-9](?:\s*,\s*[CW][0-9])*)\s*:\s*(\S.*)$"
            ))?,
            number: Regex::new(r"[0-9]+\.[0-9]+|[0-9]{2,}")?,
        })
    }

    /// Check every comment of one Rust source text. `path` is only copied
    /// into the findings.
    pub fn lint_source(&self, path: &str, text: &str) -> Report {
        let (raws, first_code) = rust_comments(text);
        let file_lines: Vec<&str> = text.split('\n').collect();
        let mut report = Report::default();
        let mut allowed: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        let mut header_seen = false;

        for group in group_comments(text, &raws) {
            let first = group.lines.first().map(String::as_str).unwrap_or("");
            if DIRECTIVES.iter().any(|d| first.starts_with(d)) {
                continue;
            }
            let mut local: Vec<(&'static str, String)> = Vec::new();
            if first.starts_with(ALLOW_MARKER) {
                report.allows += 1;
                match self.allow_full.captures(&group.lines.join(" ")) {
                    Some(caps) => {
                        let rules = caps[1].split(',').map(|r| r.trim().to_string()).collect();
                        allowed.insert(group.end_line + 1, rules);
                    }
                    None => report.findings.push(Finding {
                        path: path.to_string(),
                        line: group.start_line,
                        end_line: group.end_line,
                        rule: "C0",
                        message: format!(
                            "write the rule codes and the reason, for example `{ALLOW_MARKER} C4: <reason>`"
                        ),
                    }),
                }
                continue;
            }

            let is_header =
                !header_seen && group.start < first_code && !group.trailing && !group.doc;
            header_seen = true;
            let all = group.lines.join("\n");

            if !group.doc && has_divider(&all) {
                local.push(("C2", "do not draw a divider with a comment".to_string()));
            }
            for re in &self.history {
                if let Some(m) = re.find(&all) {
                    local.push((
                        "C3",
                        format!(
                            "do not record development history in a comment: `{}`",
                            m.as_str()
                        ),
                    ));
                }
            }
            for re in &self.pointers {
                if let Some(m) = re.find(&all) {
                    local.push((
                        "C4",
                        format!(
                            "do not point to a specification document, state the reason here: `{}`",
                            m.as_str()
                        ),
                    ));
                }
            }

            let mut reason_text = all.clone();
            if is_header {
                let blank = group.lines.iter().position(|l| l.is_empty());
                let description = blank.unwrap_or(group.lines.len());
                if description > 1 {
                    local.push((
                        "C1",
                        "keep the file header to one line; add reasons after an empty comment line"
                            .to_string(),
                    ));
                }
                reason_text = match blank {
                    Some(at) => group.lines[at + 1..].join("\n"),
                    None => String::new(),
                };
            }

            let skip = allowed.get(&group.start_line);
            let skipped = |rule: &str| skip.is_some_and(|rules| rules.contains(rule));
            let blocked = local.iter().any(|(rule, _)| !skipped(rule));
            if !blocked {
                if !group.doc
                    && !reason_text.trim().is_empty()
                    && !self.reason.is_match(&reason_text)
                {
                    if group.trailing {
                        local.push((
                            "W3",
                            "this trailing comment gives no reason and may restate the code"
                                .to_string(),
                        ));
                    } else {
                        local.push((
                            "W1",
                            "this comment gives no reason and may restate the code".to_string(),
                        ));
                    }
                }
                if let Some(number) = self.repeated_number(text, &group, &file_lines) {
                    local.push((
                        "W2",
                        format!(
                            "the number {number} also appears in the code next to this comment, so the comment goes stale when the value changes"
                        ),
                    ));
                }
            }

            for (rule, message) in local {
                if skipped(rule) {
                    continue;
                }
                report.findings.push(Finding {
                    path: path.to_string(),
                    line: group.start_line,
                    end_line: group.end_line,
                    rule,
                    message,
                });
            }
        }
        report
    }

    /// A number of `group` that the code next to it writes as a literal.
    fn repeated_number(&self, text: &str, group: &Group, file_lines: &[&str]) -> Option<String> {
        let joined = group.lines.join(" ");
        let code = if group.trailing {
            let line_start = text[..group.start].rfind('\n').map_or(0, |at| at + 1);
            text[line_start..group.start].to_string()
        } else {
            file_lines
                .iter()
                .skip(group.end_line)
                .take(NUMBER_WINDOW)
                .filter(|line| {
                    let t = line.trim_start();
                    !(t.starts_with("//") || t.starts_with("/*") || t.starts_with('*'))
                })
                .copied()
                .collect::<Vec<_>>()
                .join("\n")
        };
        self.number
            .find_iter(&joined)
            .map(|m| m.as_str())
            .find(|number| has_literal(&code, number))
            .map(str::to_string)
    }

    /// Check every tracked `.rs` file under `root` as it is in the working tree.
    ///
    /// The inventory is `git ls-files`, so untracked files and nested
    /// checkouts are out of scope. Fails closed: an inventory or read error
    /// aborts the scan instead of reporting a partial result.
    pub fn scan_tree(&self, root: &Path) -> Result<Report, String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "-z", "--", "*.rs"])
            .output()
            .map_err(|e| format!("git ls-files failed to spawn: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "git ls-files exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let mut report = Report::default();
        for record in output.stdout.split(|&byte| byte == 0) {
            if record.is_empty() {
                continue;
            }
            let rel = std::str::from_utf8(record)
                .map_err(|e| format!("invalid UTF-8 index path: {e}"))?
                .replace('\\', "/");
            if rel.starts_with(FIXTURE_DIR) {
                continue;
            }
            let bytes = fs::read(root.join(&rel))
                .map_err(|e| format!("tracked-file read failed for {rel}: {e}"))?;
            let file = self.lint_source(&rel, &String::from_utf8_lossy(&bytes));
            report.findings.extend(file.findings);
            report.allows += file.allows;
        }
        Ok(report)
    }
}

/// Keep every error, and keep a warning only when its comment touches a
/// changed line. Old comments would otherwise bury the warnings of new ones.
pub fn retain_changed_warnings(report: &mut Report, changed: &ChangedLines) {
    report.findings.retain(|finding| {
        finding.level() == Level::Error
            || changed.get(&finding.path).is_some_and(|ranges| {
                ranges
                    .iter()
                    .any(|&(from, to)| from <= finding.end_line && finding.line <= to)
            })
    });
}

/// The lines of tracked `.rs` files that differ from `base` in the working tree.
///
/// With no `base`, the base is the merge base of `main` and `HEAD`. A
/// repository with no `main` falls back to `HEAD`, which leaves only the
/// uncommitted lines. A repository with no commit has neither, so every line
/// of its tracked files counts as changed.
pub fn changed_lines(root: &Path, base: Option<&str>) -> Result<ChangedLines, String> {
    let git = |args: &[&str]| -> Result<std::process::Output, String> {
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .map_err(|e| format!("git {} failed to spawn: {e}", args[0]))
    };
    let base = match base {
        Some(rev) => rev.to_string(),
        None => {
            let merge_base = git(&["merge-base", "main", "HEAD"])?;
            if merge_base.status.success() {
                String::from_utf8_lossy(&merge_base.stdout)
                    .trim()
                    .to_string()
            } else if git(&["rev-parse", "--verify", "--quiet", "HEAD"])?
                .status
                .success()
            {
                "HEAD".to_string()
            } else {
                // A repository with no commit has no HEAD to diff against, so the base is the
                // empty tree and every line counts as changed.
                let empty = Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(["hash-object", "-t", "tree", "--stdin"])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|e| format!("git hash-object failed to spawn: {e}"))?;
                if !empty.status.success() {
                    return Err(format!(
                        "git hash-object exited with {}: {}",
                        empty.status,
                        String::from_utf8_lossy(&empty.stderr)
                    ));
                }
                String::from_utf8_lossy(&empty.stdout).trim().to_string()
            }
        }
    };
    let diff = git(&[
        "-c",
        "core.quotepath=off",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "-U0",
        &base,
        "--",
        "*.rs",
    ])?;
    if !diff.status.success() {
        return Err(format!(
            "git diff against {base} exited with {}: {}",
            diff.status,
            String::from_utf8_lossy(&diff.stderr)
        ));
    }
    Ok(parse_changed_lines(&String::from_utf8_lossy(&diff.stdout)))
}

fn parse_changed_lines(diff: &str) -> ChangedLines {
    let mut changed = ChangedLines::new();
    let mut current: Option<String> = None;
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("+++ ") {
            current = path.strip_prefix("b/").map(str::to_string);
        } else if let (Some(path), Some(hunk)) = (&current, line.strip_prefix("@@ ")) {
            let added = hunk
                .split(' ')
                .find_map(|part| part.strip_prefix('+'))
                .unwrap_or("");
            let mut numbers = added.split(',').map(|n| n.parse::<usize>().ok());
            let Some(Some(start)) = numbers.next() else {
                continue;
            };
            let count = numbers.next().flatten().unwrap_or(1);
            if count > 0 {
                changed
                    .entry(path.clone())
                    .or_default()
                    .push((start, start + count - 1));
            }
        }
    }
    changed
}

/// Three or more of the same divider character in a row.
fn has_divider(text: &str) -> bool {
    let mut previous = None;
    let mut run = 0;
    for ch in text.chars() {
        if DIVIDER_CHARS.contains(&ch) && previous == Some(ch) {
            run += 1;
            if run >= 3 {
                return true;
            }
        } else {
            run = 1;
        }
        previous = Some(ch);
    }
    false
}

/// True when `code` holds `number` as a whole numeric literal.
fn has_literal(code: &str, number: &str) -> bool {
    let bytes = code.as_bytes();
    code.match_indices(number).any(|(at, _)| {
        let end = at + number.len();
        let before_ok = at == 0 || !(bytes[at - 1].is_ascii_digit() || bytes[at - 1] == b'.');
        let after_digit = bytes.get(end).is_some_and(u8::is_ascii_digit);
        let after_fraction =
            bytes.get(end) == Some(&b'.') && bytes.get(end + 1).is_some_and(u8::is_ascii_digit);
        before_ok && !after_digit && !after_fraction
    })
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Every comment of a Rust source text, and the offset of its first code token.
///
/// The scanner only tells comments, strings, and characters apart, because a
/// comment marker inside a string literal is not a comment.
fn rust_comments(src: &str) -> (Vec<Raw>, usize) {
    let b = src.as_bytes();
    let mut raws = Vec::new();
    let mut first_code = b.len();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let end = src[i..].find('\n').map_or(b.len(), |at| i + at);
            let third = b.get(i + 2).copied();
            let doc = third == Some(b'!') || (third == Some(b'/') && b.get(i + 3) != Some(&b'/'));
            raws.push(Raw {
                start: i,
                end,
                kind: Kind::Line,
                doc,
            });
            i = end;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let third = b.get(i + 2).copied();
            let doc = third == Some(b'!')
                || (third == Some(b'*') && !matches!(b.get(i + 3), Some(&b'*') | Some(&b'/')));
            let mut depth = 1;
            let mut j = i + 2;
            while j < b.len() && depth > 0 {
                if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            raws.push(Raw {
                start: i,
                end: j,
                kind: Kind::Block,
                doc,
            });
            i = j;
            continue;
        }
        first_code = first_code.min(i);
        if c == b'"' {
            i = skip_string(b, i);
        } else if c == b'\'' {
            i = skip_char_or_lifetime(src, i);
        } else if is_ident_byte(c) {
            let mut end = i;
            while end < b.len() && is_ident_byte(b[end]) {
                end += 1;
            }
            let ident = &src[i..end];
            if matches!(ident, "r" | "br" | "cr") {
                let mut hashes = 0;
                while b.get(end + hashes) == Some(&b'#') {
                    hashes += 1;
                }
                if b.get(end + hashes) == Some(&b'"') {
                    i = skip_raw_string(b, end + hashes, hashes);
                    continue;
                }
            }
            if matches!(ident, "b" | "c") && b.get(end) == Some(&b'"') {
                i = skip_string(b, end);
                continue;
            }
            i = end;
        } else {
            i += 1;
        }
    }
    (raws, first_code)
}

/// The offset after the string whose opening quote is at `quote`.
fn skip_string(b: &[u8], quote: usize) -> usize {
    let mut i = quote + 1;
    while i < b.len() && b[i] != b'"' {
        i += if b[i] == b'\\' { 2 } else { 1 };
    }
    (i + 1).min(b.len())
}

/// The offset after the raw string whose opening quote is at `quote`.
fn skip_raw_string(b: &[u8], quote: usize, hashes: usize) -> usize {
    let mut i = quote + 1;
    while i < b.len() {
        if b[i] == b'"' && (0..hashes).all(|h| b.get(i + 1 + h) == Some(&b'#')) {
            return i + 1 + hashes;
        }
        i += 1;
    }
    b.len()
}

/// The offset after a character literal, or after the quote of a lifetime.
fn skip_char_or_lifetime(src: &str, quote: usize) -> usize {
    let b = src.as_bytes();
    if b.get(quote + 1) == Some(&b'\\') {
        let mut i = quote + 3;
        while i < b.len() && b[i] != b'\'' {
            i += 1;
        }
        return (i + 1).min(b.len());
    }
    let Some(ch) = src[quote + 1..].chars().next() else {
        return b.len();
    };
    let after = quote + 1 + ch.len_utf8();
    if b.get(after) == Some(&b'\'') {
        after + 1
    } else {
        quote + 1
    }
}

/// The text of one comment, one entry per line, without the comment markers.
fn text_lines(raw: &str, kind: Kind) -> Vec<String> {
    let mut lines: Vec<String> = match kind {
        Kind::Line => {
            let body = raw
                .strip_prefix("///")
                .or_else(|| raw.strip_prefix("//!"))
                .or_else(|| raw.strip_prefix("//"))
                .unwrap_or(raw);
            vec![body.trim().to_string()]
        }
        Kind::Block => {
            let body = raw
                .strip_prefix("/**")
                .or_else(|| raw.strip_prefix("/*!"))
                .or_else(|| raw.strip_prefix("/*"))
                .unwrap_or(raw);
            let body = body.strip_suffix("*/").unwrap_or(body);
            body.split('\n')
                .map(|line| {
                    let line = line.trim();
                    line.strip_prefix('*').unwrap_or(line).trim().to_string()
                })
                .collect()
        }
    };
    while lines.len() > 1 && lines[0].is_empty() {
        lines.remove(0);
    }
    while lines.len() > 1 && lines[lines.len() - 1].is_empty() {
        lines.pop();
    }
    lines
}

/// Merge consecutive own-line line comments of the same kind into one group.
fn group_comments(text: &str, raws: &[Raw]) -> Vec<Group> {
    let mut line_starts = vec![0];
    line_starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    let line_of = |pos: usize| line_starts.partition_point(|&start| start <= pos);

    let mut groups: Vec<Group> = Vec::new();
    for raw in raws {
        let start_line = line_of(raw.start);
        let trailing = !text[line_starts[start_line - 1]..raw.start]
            .trim()
            .is_empty();
        let lines = text_lines(&text[raw.start..raw.end], raw.kind);
        let end_line = line_of(raw.end.saturating_sub(1).max(raw.start));
        let is_allow = lines.first().is_some_and(|l| l.starts_with(ALLOW_MARKER));
        if let Some(previous) = groups.last_mut() {
            let previous_allow = previous
                .lines
                .first()
                .is_some_and(|l| l.starts_with(ALLOW_MARKER));
            let mergeable = previous.kind == Kind::Line
                && raw.kind == Kind::Line
                && previous.doc == raw.doc
                && !previous.trailing
                && !trailing
                && previous.end_line + 1 == start_line
                && !previous_allow
                && !is_allow;
            if mergeable {
                previous.end_line = end_line;
                previous.lines.extend(lines);
                continue;
            }
        }
        groups.push(Group {
            start: raw.start,
            start_line,
            end_line,
            kind: raw.kind,
            doc: raw.doc,
            trailing,
            lines,
        });
    }
    groups
}

#[cfg(test)]
mod tests;
