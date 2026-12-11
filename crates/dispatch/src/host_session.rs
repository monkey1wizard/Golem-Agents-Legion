use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

// One list drives the enum, its names and `HostKind::ALL`, so a new host is added in one place.
macro_rules! host_kinds {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum HostKind {
            $($variant),+
        }

        impl HostKind {
            /// Every host kind, in declaration order.
            pub const ALL: &'static [HostKind] = &[$(HostKind::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }
        }
    };
}

host_kinds! {
    Claude => "claude",
    Codex => "codex",
    OpenCode => "opencode",
    Copilot => "copilot",
    Agy => "agy",
}

impl HostKind {
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|kind| kind.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSessionRef {
    pub host: HostKind,
    pub reference: String,
}

impl HostSessionRef {
    pub fn parse(value: &str) -> Result<Self, HostSessionError> {
        let (host, reference) = value.split_once(':').ok_or(HostSessionError::UnknownHost)?;
        let host = HostKind::parse(host).ok_or(HostSessionError::UnknownHost)?;
        if reference.trim().is_empty() {
            return Err(HostSessionError::EmptyRef);
        }
        Ok(Self {
            host,
            reference: reference.to_owned(),
        })
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HostSessionError {
    #[error("unknown host")]
    UnknownHost,
    #[error("empty session reference")]
    EmptyRef,
    #[error("invalid Claude agent identifier")]
    InvalidReference,
    #[error("session record missing")]
    RecordMissing,
    #[error("working directory mismatch: expected {expected}, session started in {found}")]
    CwdMismatch { expected: String, found: String },
    #[error("malformed session record")]
    MalformedRecord,
    #[error("session timestamp predates attempt start")]
    TimestampBeforeStart,
    #[error("session has no tool use")]
    NoToolUse,
    #[error("attempt id absent from user message")]
    AttemptIdNotInUserMessage,
    #[error("agent is orchestrated-only")]
    OrchestratedOnlyAgent,
    #[error("implement session has no write tool")]
    NoWriteTool,
    #[error("Codex rollout reference is invalid")]
    InvalidCodexReference,
    #[error("Codex rollout match is ambiguous")]
    AmbiguousRecord,
    #[error("session has no per-turn model evidence")]
    MissingModelEvidence,
    #[error("observed model does not match expected model")]
    ModelMismatch,
    #[error("observed effort does not match expected effort")]
    EffortMismatch,
}

impl HostSessionError {
    /// A working directory mismatch that names the worktree the attempt expects and the
    /// directory the session recorded.
    pub fn cwd_mismatch(expected: &Path, found: &str) -> Self {
        Self::CwdMismatch {
            expected: canonical(expected).display().to_string(),
            found: found.to_owned(),
        }
    }
}

pub fn epoch_seconds(value: &str) -> Result<u64, HostSessionError> {
    if let Some(raw) = value
        .strip_prefix("epoch+")
        .and_then(|v| v.strip_suffix('s'))
    {
        if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(HostSessionError::MalformedRecord);
        }
        return raw.parse().map_err(|_| HostSessionError::MalformedRecord);
    }
    let b = value.as_bytes();
    let tail_ok = match b.len() {
        24 => b[19] == b'.' && &b[23..] == b"Z",
        20 => b[19] == b'Z',
        _ => return Err(HostSessionError::MalformedRecord),
    };
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || !tail_ok {
        return Err(HostSessionError::MalformedRecord);
    }
    let number = |s: &[u8]| -> Result<u32, HostSessionError> {
        std::str::from_utf8(s)
            .ok()
            .and_then(|x| x.parse().ok())
            .ok_or(HostSessionError::MalformedRecord)
    };
    let (y, m, d, hh, mm, ss) = (
        number(&b[0..4])? as i64,
        number(&b[5..7])?,
        number(&b[8..10])?,
        number(&b[11..13])?,
        number(&b[14..16])?,
        number(&b[17..19])?,
    );
    let leap_year = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap_year => 29,
        2 => 28,
        _ => return Err(HostSessionError::MalformedRecord),
    };
    if d == 0 || d > month_days || hh > 23 || mm > 59 || ss > 59 {
        return Err(HostSessionError::MalformedRecord);
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = m as i64 + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let seconds =
        (era * 146097 + doe - 719468) * 86400 + hh as i64 * 3600 + mm as i64 * 60 + ss as i64;
    u64::try_from(seconds).map_err(|_| HostSessionError::MalformedRecord)
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedHostSession {
    pub session_id: String,
    model_evidence: Vec<ModelEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelEvidence {
    model: String,
    effort: Option<String>,
    claude_family: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedModelPolicy {
    pub model: String,
    pub effort: Option<String>,
}

pub fn observed_model_policy(verified: &VerifiedHostSession) -> Option<ObservedModelPolicy> {
    verified
        .model_evidence
        .first()
        .map(|observation| ObservedModelPolicy {
            model: observation.model.clone(),
            effort: observation.effort.clone(),
        })
}

/// Check every model observation retained by host session verification.
pub fn verify_model_policy(
    verified: &VerifiedHostSession,
    expected_model: &str,
    expected_effort: Option<&str>,
) -> Result<ObservedModelPolicy, HostSessionError> {
    let first = verified
        .model_evidence
        .first()
        .ok_or(HostSessionError::MissingModelEvidence)?;
    for observation in &verified.model_evidence {
        if observation.model.trim().is_empty() {
            return Err(HostSessionError::MissingModelEvidence);
        }
        if !(observation.model == expected_model
            || (observation.claude_family
                && (observation
                    .model
                    .strip_prefix(expected_model)
                    .is_some_and(|suffix| suffix.starts_with('-'))
                    || observation
                        .model
                        .strip_prefix("claude-")
                        .and_then(|model| model.strip_prefix(expected_model))
                        .is_some_and(|suffix| suffix.starts_with('-')))))
        {
            return Err(HostSessionError::ModelMismatch);
        }
        if !observation.claude_family {
            if let Some(expected) = expected_effort {
                if observation.effort.as_deref() != Some(expected) {
                    return Err(HostSessionError::EffortMismatch);
                }
            }
        }
    }
    Ok(ObservedModelPolicy {
        model: first.model.clone(),
        effort: first.effort.clone(),
    })
}

/// Require every retained host observation to match an explicit one-shot route exactly.
pub fn verify_explicit_model_policy(
    verified: &VerifiedHostSession,
    expected_model: &str,
    expected_effort: Option<&str>,
) -> Result<ObservedModelPolicy, HostSessionError> {
    let first = verified
        .model_evidence
        .first()
        .ok_or(HostSessionError::MissingModelEvidence)?;
    for observation in &verified.model_evidence {
        if observation.model.trim().is_empty() {
            return Err(HostSessionError::MissingModelEvidence);
        }
        if observation.model != expected_model {
            return Err(HostSessionError::ModelMismatch);
        }
        if observation.effort.as_deref() != expected_effort {
            return Err(HostSessionError::EffortMismatch);
        }
    }
    Ok(ObservedModelPolicy {
        model: first.model.clone(),
        effort: first.effort.clone(),
    })
}

pub(crate) fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether a session that started in `cwd` belongs to the worktree at `workdir`. The same
/// directory matches. Otherwise `cwd` must exist, and the nearest ancestor of `cwd` that holds a
/// `.git` entry, a file or a directory, must be `workdir`. The walk stops at a nested worktree's
/// own `.git` file, so a session of a nested or sibling worktree never matches its parent.
/// A path prefix test is not used because worktrees live inside the main checkout.
pub fn same_worktree(cwd: &Path, workdir: &Path) -> bool {
    let wanted = canonical(workdir);
    if canonical(cwd) == wanted {
        return true;
    }
    let Ok(start) = fs::canonicalize(cwd) else {
        return false;
    };
    start
        .ancestors()
        .find(|directory| directory.join(".git").exists())
        .is_some_and(|root| root == wanted)
}

/// Locates a top-level Claude session transcript at `projects/<dir>/<session>.jsonl`.
pub fn locate_claude_session(
    home: &Path,
    workdir: &Path,
    session_id: &str,
) -> Result<PathBuf, HostSessionError> {
    validate_claude_reference(session_id)?;
    let projects = home.join(".claude/projects");
    let entries = fs::read_dir(&projects).map_err(|_| HostSessionError::RecordMissing)?;
    let mut malformed_candidate = false;
    let mut mismatched_cwd: Option<String> = None;
    for entry in entries.flatten() {
        let transcript = entry.path().join(format!("{session_id}.jsonl"));
        if !transcript.is_file() {
            continue;
        }
        let Some(cwd) = first_cwd(&transcript) else {
            malformed_candidate = true;
            mismatched_cwd.get_or_insert_with(String::new);
            continue;
        };
        if same_worktree(Path::new(&cwd), workdir) {
            return Ok(transcript);
        }
        mismatched_cwd.get_or_insert(cwd);
    }
    if malformed_candidate {
        Err(HostSessionError::MalformedRecord)
    } else if let Some(cwd) = mismatched_cwd {
        Err(HostSessionError::cwd_mismatch(workdir, &cwd))
    } else {
        Err(HostSessionError::RecordMissing)
    }
}

/// Reads the first working directory recorded near the top of a transcript.
fn first_cwd(transcript: &Path) -> Option<String> {
    let file = fs::File::open(transcript).ok()?;
    std::io::BufRead::lines(std::io::BufReader::new(file))
        .take(256)
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .find_map(|record| record.get("cwd").and_then(Value::as_str).map(str::to_owned))
}

pub fn locate_claude(
    home: &Path,
    workdir: &Path,
    agent_id: &str,
) -> Result<(PathBuf, PathBuf), HostSessionError> {
    validate_claude_reference(agent_id)?;
    let projects = home.join(".claude/projects");
    let entries = fs::read_dir(&projects).map_err(|_| HostSessionError::RecordMissing)?;
    let mut malformed_candidate = false;
    let mut mismatched_cwd: Option<String> = None;
    for a in entries.flatten() {
        if !a.path().is_dir() {
            continue;
        }
        let Ok(children) = fs::read_dir(a.path()) else {
            continue;
        };
        for b in children.flatten() {
            let transcript = b
                .path()
                .join("subagents")
                .join(format!("agent-{agent_id}.jsonl"));
            if !transcript.is_file() {
                continue;
            }
            let record = fs::read_to_string(&transcript)
                .ok()
                .and_then(|contents| contents.lines().next().map(str::to_owned))
                .and_then(|line| serde_json::from_str::<Value>(&line).ok());
            let Some(cwd) = record
                .as_ref()
                .and_then(|record| record.get("cwd"))
                .and_then(Value::as_str)
            else {
                malformed_candidate = true;
                mismatched_cwd.get_or_insert_with(String::new);
                continue;
            };
            if same_worktree(Path::new(cwd), workdir) {
                return Ok((
                    transcript.clone(),
                    transcript.with_file_name(format!("agent-{agent_id}.meta.json")),
                ));
            }
            mismatched_cwd.get_or_insert_with(|| cwd.to_owned());
        }
    }
    if malformed_candidate {
        Err(HostSessionError::MalformedRecord)
    } else if let Some(cwd) = mismatched_cwd {
        Err(HostSessionError::cwd_mismatch(workdir, &cwd))
    } else {
        Err(HostSessionError::RecordMissing)
    }
}

pub fn verify(
    reference: &HostSessionRef,
    workdir: &Path,
    home: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    match reference.host {
        HostKind::Claude => validate_claude_reference(&reference.reference)?,
        HostKind::Codex => {
            let root = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"));
            return verify_codex(
                reference,
                workdir,
                &root,
                attempt_start,
                attempt_id,
                phase,
                orchestrated_only,
            );
        }
        HostKind::OpenCode => {
            return verify_opencode(
                reference,
                workdir,
                attempt_start,
                attempt_id,
                phase,
                orchestrated_only,
            );
        }
        HostKind::Copilot => {
            return verify_copilot(
                reference,
                workdir,
                home,
                attempt_start,
                attempt_id,
                phase,
                orchestrated_only,
            );
        }
        HostKind::Agy => {
            return verify_agy_session(
                reference,
                workdir,
                home,
                attempt_start,
                attempt_id,
                phase,
                orchestrated_only,
            );
        }
    }
    let (transcript, meta_path) = locate_claude(home, workdir, &reference.reference)?;
    let meta: Value =
        serde_json::from_slice(&fs::read(meta_path).map_err(|_| HostSessionError::RecordMissing)?)
            .map_err(|_| HostSessionError::MalformedRecord)?;
    let text = fs::read_to_string(transcript).map_err(|_| HostSessionError::MalformedRecord)?;
    let values: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(|_| HostSessionError::MalformedRecord)?;
    let first_timestamp = values
        .iter()
        .find_map(|v| v.get("timestamp").and_then(Value::as_str))
        .ok_or(HostSessionError::MalformedRecord)?;
    if epoch_seconds(first_timestamp)? < epoch_seconds(attempt_start)? {
        return Err(HostSessionError::TimestampBeforeStart);
    }
    let tools: Vec<&Value> = values
        .iter()
        .flat_map(|v| {
            let direct = (v.get("type").and_then(Value::as_str) == Some("tool_use")).then_some(v);
            let nested = v
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|x| x.get("type").and_then(Value::as_str) == Some("tool_use"));
            direct.into_iter().chain(nested)
        })
        .collect();
    let model_evidence = values
        .iter()
        .filter_map(|value| {
            // Synthetic progress and fixture rows are not host model evidence.
            if value.get("synthetic").and_then(Value::as_bool) == Some(true)
                || value.get("type").and_then(Value::as_str) == Some("synthetic")
            {
                return None;
            }
            if value.get("type").and_then(Value::as_str) != Some("assistant") {
                return None;
            }
            let message = value.get("message")?;
            let model = message.get("model")?.as_str()?.trim();
            if model == "<synthetic>" {
                return None;
            }
            (!model.is_empty()).then(|| ModelEvidence {
                model: model.to_owned(),
                effort: message
                    .get("effort")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                claude_family: true,
            })
        })
        .collect();
    if tools.is_empty() {
        return Err(HostSessionError::NoToolUse);
    }
    if !values.iter().any(|v| {
        if v.get("type").and_then(Value::as_str) != Some("user") {
            return false;
        }
        let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
            return false;
        };
        let texts: Vec<&str> = match content {
            Value::String(s) => vec![s],
            Value::Array(blocks) => blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect(),
            _ => Vec::new(),
        };
        texts.iter().any(|text| contains_token(text, attempt_id))
    }) {
        return Err(HostSessionError::AttemptIdNotInUserMessage);
    }
    let agent_type = meta
        .get("agentType")
        .and_then(Value::as_str)
        .ok_or(HostSessionError::MalformedRecord)?;
    let role = agent_type.rsplit(':').next().unwrap_or(agent_type);
    if orchestrated_only.contains(&role) {
        return Err(HostSessionError::OrchestratedOnlyAgent);
    }
    if phase == "implement"
        && !tools.iter().any(|v| {
            matches!(
                v.get("name").and_then(Value::as_str),
                Some("Write" | "Edit" | "NotebookEdit" | "Bash" | "PowerShell")
            )
        })
    {
        return Err(HostSessionError::NoWriteTool);
    }
    Ok(VerifiedHostSession {
        session_id: reference.reference.clone(),
        model_evidence,
    })
}

/// Verify against an explicit Codex home, primarily for isolated fixture roots.
pub fn verify_at_root(
    reference: &HostSessionRef,
    workdir: &Path,
    codex_home: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    match reference.host {
        HostKind::Codex => verify_codex(
            reference,
            workdir,
            codex_home,
            attempt_start,
            attempt_id,
            phase,
            orchestrated_only,
        ),
        HostKind::Claude => verify(
            reference,
            workdir,
            codex_home,
            attempt_start,
            attempt_id,
            phase,
            orchestrated_only,
        ),
        HostKind::OpenCode => verify_opencode(
            reference,
            workdir,
            attempt_start,
            attempt_id,
            phase,
            orchestrated_only,
        ),
        HostKind::Copilot | HostKind::Agy => verify(
            reference,
            workdir,
            codex_home,
            attempt_start,
            attempt_id,
            phase,
            orchestrated_only,
        ),
    }
}

/// Runs `opencode session export` for one session reference. The reference is validated before
/// any subprocess starts, and the arguments go to the process as an argument array.
pub fn opencode_session_export(reference: &str) -> Result<String, HostSessionError> {
    validate_opencode_reference(reference)?;
    let output = std::process::Command::new("opencode")
        .args(["session", "export", reference])
        .output()
        .map_err(|_| HostSessionError::RecordMissing)?;
    if !output.status.success() {
        return Err(HostSessionError::RecordMissing);
    }
    String::from_utf8(output.stdout).map_err(|_| HostSessionError::MalformedRecord)
}

fn verify_opencode(
    reference: &HostSessionRef,
    workdir: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    let export = opencode_session_export(&reference.reference)?;
    let verified = verify_opencode_export(
        &export,
        workdir,
        attempt_start,
        attempt_id,
        phase,
        orchestrated_only,
    )?;
    if verified.session_id != reference.reference {
        return Err(HostSessionError::MalformedRecord);
    }
    Ok(verified)
}

/// Checks the child session of an opencode export against the Host inventory fields. Every
/// required field must be present and well typed, or verification fails.
pub fn verify_opencode_export(
    export_json: &str,
    workdir: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    let root: Value =
        serde_json::from_str(export_json).map_err(|_| HostSessionError::MalformedRecord)?;
    let info = root
        .get("info")
        .filter(|info| info.is_object())
        .ok_or(HostSessionError::MalformedRecord)?;
    required_opencode_str(info, "parentID")?;
    let session_id = required_opencode_str(info, "id")?;
    let directory = info
        .get("location")
        .and_then(|location| location.get("directory"))
        .and_then(Value::as_str)
        .ok_or(HostSessionError::MalformedRecord)?;
    if !same_worktree(Path::new(directory), workdir) {
        return Err(HostSessionError::cwd_mismatch(workdir, directory));
    }
    let created_ms = info
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(Value::as_u64)
        .ok_or(HostSessionError::MalformedRecord)?;
    if created_ms / 1000 < epoch_seconds(attempt_start)? {
        return Err(HostSessionError::TimestampBeforeStart);
    }
    let messages = root
        .get("messages")
        .and_then(Value::as_array)
        .ok_or(HostSessionError::MalformedRecord)?;
    let mut tool_names: Vec<&str> = Vec::new();
    let mut first_user_texts: Option<Vec<&str>> = None;
    for message in messages {
        let role = match message.get("type").and_then(Value::as_str) {
            Some(kind) => kind,
            None => message
                .get("info")
                .and_then(|info| info.get("role"))
                .and_then(Value::as_str)
                .ok_or(HostSessionError::MalformedRecord)?,
        };
        let mut texts = Vec::new();
        match message.get("content") {
            Some(content) => {
                let content = content
                    .as_array()
                    .ok_or(HostSessionError::MalformedRecord)?;
                for item in content {
                    match item.get("type").and_then(Value::as_str) {
                        Some("tool") => tool_names.push(
                            item.get("name")
                                .or_else(|| item.get("tool"))
                                .and_then(Value::as_str)
                                .ok_or(HostSessionError::MalformedRecord)?,
                        ),
                        Some("text") => {
                            if let Some(text) = item.get("text").and_then(Value::as_str) {
                                texts.push(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            None if matches!(role, "idle" | "system")
                || (role == "user" && message.get("text").is_some()) => {}
            None => return Err(HostSessionError::MalformedRecord),
        }
        let top_level_text = message.get("text").filter(|_| role == "user");
        if let Some(text) = top_level_text {
            texts.push(text.as_str().ok_or(HostSessionError::MalformedRecord)?);
        }
        if role == "user" && first_user_texts.is_none() {
            first_user_texts = Some(texts);
        }
    }
    if tool_names.is_empty() {
        return Err(HostSessionError::NoToolUse);
    }
    let first_user_texts = first_user_texts.unwrap_or_default();
    if !first_user_texts
        .iter()
        .any(|text| contains_token(text, attempt_id))
    {
        return Err(HostSessionError::AttemptIdNotInUserMessage);
    }
    if let Some(agent) = info.get("agent") {
        let agent = agent.as_str().ok_or(HostSessionError::MalformedRecord)?;
        let role = agent.rsplit(':').next().unwrap_or(agent);
        if orchestrated_only.contains(&role) {
            return Err(HostSessionError::OrchestratedOnlyAgent);
        }
    }
    if phase == "implement"
        && !tool_names
            .iter()
            .any(|name| matches!(*name, "write" | "edit" | "patch" | "bash"))
    {
        return Err(HostSessionError::NoWriteTool);
    }
    let model = match info.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(model)) => Some(model.trim().to_owned()),
        Some(Value::Object(model)) => Some(opencode_model_label(model)?),
        Some(_) => return Err(HostSessionError::MalformedRecord),
    };
    let model_evidence = model
        .filter(|model| !model.is_empty())
        .map(|model| ModelEvidence {
            model,
            effort: None,
            claude_family: false,
        })
        .into_iter()
        .collect();
    Ok(VerifiedHostSession {
        session_id: session_id.to_owned(),
        model_evidence,
    })
}

/// Formats a real opencode model object as `<providerID>/<id>`, or as `<id>` when the provider is
/// absent or blank.
pub(crate) fn opencode_model_label(
    model: &serde_json::Map<String, Value>,
) -> Result<String, HostSessionError> {
    let id = model
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or(HostSessionError::MalformedRecord)?;
    match model.get("providerID") {
        None | Some(Value::Null) => Ok(id.to_owned()),
        Some(Value::String(provider)) if provider.trim().is_empty() => Ok(id.to_owned()),
        Some(Value::String(provider)) => Ok(format!("{provider}/{id}")),
        Some(_) => Err(HostSessionError::MalformedRecord),
    }
}

fn required_opencode_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, HostSessionError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or(HostSessionError::MalformedRecord)
}

/// An opencode session reference is `ses_` followed by one or more ASCII alphanumerics.
fn validate_opencode_reference(reference: &str) -> Result<(), HostSessionError> {
    match reference.strip_prefix("ses_") {
        Some(rest) if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()) => Ok(()),
        _ => Err(HostSessionError::InvalidReference),
    }
}

fn verify_copilot(
    reference: &HostSessionRef,
    workdir: &Path,
    home: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    let text = read_copilot_events(home, &reference.reference)?;
    let verified = verify_copilot_events(
        &text,
        workdir,
        attempt_start,
        attempt_id,
        phase,
        orchestrated_only,
    )?;
    Ok(VerifiedHostSession {
        session_id: reference.reference.clone(),
        model_evidence: verified.model_evidence,
    })
}

/// Returns the orchestrator session events file. The reference is checked as a UUID before any
/// path component is built from it.
pub fn copilot_events_path(home: &Path, session_id: &str) -> Result<PathBuf, HostSessionError> {
    validate_uuid_reference(session_id)?;
    Ok(home
        .join(".copilot")
        .join("session-state")
        .join(session_id)
        .join("events.jsonl"))
}

/// Reads the orchestrator session events file for a validated Copilot reference.
pub fn read_copilot_events(home: &Path, session_id: &str) -> Result<String, HostSessionError> {
    let path = copilot_events_path(home, session_id)?;
    fs::read_to_string(path).map_err(|_| HostSessionError::RecordMissing)
}

/// A Copilot session reference and an Antigravity conversation ID are UUIDs in the 8-4-4-4-12
/// hexadecimal form.
pub(crate) fn validate_uuid_reference(reference: &str) -> Result<(), HostSessionError> {
    let well_formed = reference.len() == 36
        && reference
            .bytes()
            .enumerate()
            .all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            });
    if well_formed {
        Ok(())
    } else {
        Err(HostSessionError::InvalidReference)
    }
}

/// Parses every line of a Copilot events file. A line that is not JSON, or an event whose
/// `type` or `agentId` is present with the wrong JSON type, fails the whole file.
pub fn parse_copilot_events(events_text: &str) -> Result<Vec<Value>, HostSessionError> {
    let events = events_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<Value>(line).map_err(|_| HostSessionError::MalformedRecord)
        })
        .collect::<Result<Vec<Value>, _>>()?;
    for event in &events {
        if event.get("type").is_none_or(|kind| !kind.is_string()) {
            return Err(HostSessionError::MalformedRecord);
        }
        if event.get("agentId").is_some_and(|agent| !agent.is_string()) {
            return Err(HostSessionError::MalformedRecord);
        }
    }
    Ok(events)
}

fn copilot_event_is(event: &Value, kind: &str) -> bool {
    event.get("type").and_then(Value::as_str) == Some(kind)
}

fn copilot_event_is_for(event: &Value, agent_id: &str) -> bool {
    event.get("agentId").and_then(Value::as_str) == Some(agent_id)
}

/// Selects the one subagent whose dispatched user message carries the attempt id. Usage reads
/// call this same function, so the usage read and the verification use the same agent.
pub fn copilot_agent_id(events: &[Value], attempt_id: &str) -> Result<String, HostSessionError> {
    let mut agents: Vec<&str> = Vec::new();
    for event in events {
        if !copilot_event_is(event, "user.message") {
            continue;
        }
        let Some(source) = event.pointer("/data/source") else {
            continue;
        };
        let source = source.as_str().ok_or(HostSessionError::MalformedRecord)?;
        if !source.starts_with("agent-") {
            continue;
        }
        let data = event.get("data").ok_or(HostSessionError::MalformedRecord)?;
        if !contains_token(&data.to_string(), attempt_id) {
            continue;
        }
        let agent = event
            .get("agentId")
            .and_then(Value::as_str)
            .ok_or(HostSessionError::MalformedRecord)?;
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    match agents.as_slice() {
        [] => Err(HostSessionError::AttemptIdNotInUserMessage),
        [only] => Ok((*only).to_owned()),
        _ => Err(HostSessionError::AmbiguousRecord),
    }
}

/// Checks a Copilot events file against the Host inventory fields for one attempt. Every
/// required field must be present and well typed, or verification fails.
pub fn verify_copilot_events(
    events_text: &str,
    workdir: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    let events = parse_copilot_events(events_text)?;
    let start = events
        .iter()
        .find(|event| copilot_event_is(event, "session.start"))
        .ok_or(HostSessionError::MalformedRecord)?;
    let cwd = start
        .pointer("/data/context/cwd")
        .and_then(Value::as_str)
        .ok_or(HostSessionError::MalformedRecord)?;
    if !same_worktree(Path::new(cwd), workdir) {
        return Err(HostSessionError::cwd_mismatch(workdir, cwd));
    }
    let agent_id = copilot_agent_id(&events, attempt_id)?;
    let started = events
        .iter()
        .find(|event| {
            copilot_event_is(event, "subagent.started") && copilot_event_is_for(event, &agent_id)
        })
        .ok_or(HostSessionError::MalformedRecord)?;
    let started_at = started
        .get("timestamp")
        .and_then(Value::as_str)
        .ok_or(HostSessionError::MalformedRecord)?;
    if epoch_seconds(started_at)? < epoch_seconds(attempt_start)? {
        return Err(HostSessionError::TimestampBeforeStart);
    }
    if let Some(name) = started.pointer("/data/agentName") {
        let name = name.as_str().ok_or(HostSessionError::MalformedRecord)?;
        let role = name.rsplit(':').next().unwrap_or(name);
        if orchestrated_only.contains(&role) {
            return Err(HostSessionError::OrchestratedOnlyAgent);
        }
    }
    let has_tool_use = events.iter().any(|event| {
        copilot_event_is(event, "tool.execution_start") && copilot_event_is_for(event, &agent_id)
    });
    if !has_tool_use {
        return Err(HostSessionError::NoToolUse);
    }
    if phase == "implement" {
        let mut wrote = false;
        for event in events.iter().filter(|event| {
            copilot_event_is(event, "tool.execution_complete")
                && copilot_event_is_for(event, &agent_id)
        }) {
            if let Some(edits) = event.pointer("/data/fileEdits") {
                let edits = edits.as_array().ok_or(HostSessionError::MalformedRecord)?;
                wrote |= !edits.is_empty();
            }
        }
        if !wrote {
            return Err(HostSessionError::NoWriteTool);
        }
    }
    let mut model_evidence = Vec::new();
    for event in events.iter().filter(|event| {
        copilot_event_is(event, "assistant.message") && copilot_event_is_for(event, &agent_id)
    }) {
        let Some(model) = event.pointer("/data/model") else {
            continue;
        };
        let model = model
            .as_str()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .ok_or(HostSessionError::MalformedRecord)?;
        model_evidence.push(ModelEvidence {
            model: model.to_owned(),
            effort: None,
            claude_family: false,
        });
    }
    Ok(VerifiedHostSession {
        session_id: agent_id,
        model_evidence,
    })
}

/// Largest Antigravity transcript that verification or usage reads.
pub const AGY_TRANSCRIPT_MAX_BYTES: u64 = 64 * 1024 * 1024;

const AGY_CREATION_MARKER: &str = "Created the following subagent:";

/// Antigravity record root: `ANTIGRAVITY_APP_DATA_DIR`, or `~/.gemini/antigravity-cli` when unset.
pub fn agy_root(home: &Path) -> PathBuf {
    std::env::var_os("ANTIGRAVITY_APP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".gemini").join("antigravity-cli"))
}

/// Reads one Antigravity conversation transcript under the record root. The ID is checked as a
/// UUID before any path component is built from it.
pub fn read_agy_transcript(home: &Path, conversation_id: &str) -> Result<String, HostSessionError> {
    read_agy_transcript_under(&agy_root(home), conversation_id)
}

fn read_agy_transcript_under(
    root: &Path,
    conversation_id: &str,
) -> Result<String, HostSessionError> {
    validate_uuid_reference(conversation_id)?;
    let path = root
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let file = fs::File::open(path).map_err(|_| HostSessionError::RecordMissing)?;
    let mut text = String::new();
    std::io::Read::read_to_string(
        &mut std::io::Read::take(file, AGY_TRANSCRIPT_MAX_BYTES + 1),
        &mut text,
    )
    .map_err(|_| HostSessionError::MalformedRecord)?;
    if text.len() as u64 > AGY_TRANSCRIPT_MAX_BYTES {
        return Err(HostSessionError::MalformedRecord);
    }
    Ok(text)
}

/// Parses an Antigravity transcript into rows. Each row must be a JSON object with a string
/// `type`. Other fields are read where they are used.
pub fn parse_agy_rows(transcript: &str) -> Result<Vec<Value>, HostSessionError> {
    transcript
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let row: Value =
                serde_json::from_str(line).map_err(|_| HostSessionError::MalformedRecord)?;
            if row.get("type").and_then(Value::as_str).is_none() {
                return Err(HostSessionError::MalformedRecord);
            }
            Ok(row)
        })
        .collect()
}

fn agy_row_type(row: &Value) -> &str {
    row.get("type").and_then(Value::as_str).unwrap_or("")
}

fn agy_tool_calls(row: &Value) -> Result<&[Value], HostSessionError> {
    match row.get("tool_calls") {
        None => Ok(&[]),
        Some(Value::Array(calls)) => Ok(calls),
        Some(_) => Err(HostSessionError::MalformedRecord),
    }
}

fn agy_call_name(call: &Value) -> Result<&str, HostSessionError> {
    call.get("name")
        .and_then(Value::as_str)
        .ok_or(HostSessionError::MalformedRecord)
}

/// Reads `args.TypeName`. The transcript stores it JSON-quoted, so `"\"file-writer\""` is
/// `file-writer`. A value that is not a JSON string is malformed.
fn agy_type_name(call: &Value) -> Result<String, HostSessionError> {
    let raw = call
        .pointer("/args/TypeName")
        .and_then(Value::as_str)
        .ok_or(HostSessionError::MalformedRecord)?;
    serde_json::from_str::<String>(raw).map_err(|_| HostSessionError::MalformedRecord)
}

fn agy_sender(system_message: &str) -> Result<String, HostSessionError> {
    let tail = system_message
        .split_once("sender=")
        .map(|(_, tail)| tail)
        .ok_or(HostSessionError::RecordMissing)?;
    let sender: String = tail
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if sender.is_empty() {
        return Err(HostSessionError::MalformedRecord);
    }
    Ok(sender)
}

/// Reads the parent conversation ID from the first child `SYSTEM_MESSAGE` that carries the
/// attempt id.
pub fn agy_parent_id(child_transcript: &str, attempt_id: &str) -> Result<String, HostSessionError> {
    let rows = parse_agy_rows(child_transcript)?;
    let message = rows
        .iter()
        .filter(|row| agy_row_type(row) == "SYSTEM_MESSAGE")
        .filter_map(|row| row.get("content"))
        .map(|content| content.as_str().ok_or(HostSessionError::MalformedRecord))
        .collect::<Result<Vec<&str>, _>>()?
        .into_iter()
        .find(|content| contains_token(content, attempt_id))
        .ok_or(HostSessionError::AttemptIdNotInUserMessage)?;
    let sender = agy_sender(message)?;
    validate_uuid_reference(&sender)?;
    Ok(sender)
}

/// The inputs of one Antigravity parent and child pair, as read from disk.
pub struct AgyTranscripts<'a> {
    pub child_id: &'a str,
    pub child_transcript: &'a str,
    pub parent_id: &'a str,
    pub parent_transcript: &'a str,
}

/// Decodes `%XX` escapes in a URI path. A malformed escape or invalid UTF-8 is malformed.
fn percent_decode(text: &str) -> Result<String, HostSessionError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let byte = bytes
                .get(index + 1..index + 3)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or(HostSessionError::MalformedRecord)?;
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| HostSessionError::MalformedRecord)
}

/// Reduces a workspace URI to a local path. UNC and host-authority forms return
/// `CwdMismatch` without any resolution, so no network lookup can start.
fn agy_local_path(uri: &str, workdir: &Path) -> Result<String, HostSessionError> {
    let raw = match uri.strip_prefix("file://") {
        Some(rest) => {
            let rest = if cfg!(windows) {
                rest.strip_prefix('/')
                    .ok_or_else(|| HostSessionError::cwd_mismatch(workdir, uri))?
            } else {
                rest
            };
            percent_decode(rest)?
        }
        None => uri.to_owned(),
    };
    if cfg!(windows) {
        let unified = raw.replace('\\', "/");
        let bytes = unified.as_bytes();
        let local_drive = bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'/');
        if local_drive {
            Ok(unified)
        } else {
            Err(HostSessionError::cwd_mismatch(workdir, uri))
        }
    } else if raw.starts_with('/') && !raw.starts_with("//") {
        Ok(raw)
    } else {
        Err(HostSessionError::cwd_mismatch(workdir, uri))
    }
}

/// Text form of a path for comparison when canonicalization does not resolve it. The verbatim
/// prefix is removed, separators are unified, and Windows comparison ignores case.
fn agy_path_text_key(path: &str) -> String {
    let unprefixed = path.strip_prefix(r"\\?\").unwrap_or(path);
    let key = unprefixed.replace('\\', "/");
    let key = key.trim_end_matches('/');
    if cfg!(windows) {
        key.to_ascii_lowercase()
    } else {
        key.to_owned()
    }
}

/// Whether one of the transcript's workspace URIs names the working directory exactly. A sibling
/// path that shares a prefix does not match, and any UNC or host-authority URI is a mismatch.
fn agy_workspace_matches(uris: &[&str], workdir: &Path) -> Result<bool, HostSessionError> {
    let wanted = canonical(workdir);
    let wanted_key = agy_path_text_key(&wanted.to_string_lossy());
    let mut matched = false;
    for uri in uris {
        let local = agy_local_path(uri, workdir)?;
        let same_path = canonical(Path::new(&local)) == wanted;
        matched |= same_path || agy_path_text_key(&local) == wanted_key;
    }
    Ok(matched)
}

/// Finds the JSON object that a creation row embeds after the creation marker.
fn agy_creation_payload(row: &Value) -> Result<Option<Value>, HostSessionError> {
    let Some(content) = row.get("content").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(index) = content.find(AGY_CREATION_MARKER) else {
        return Ok(None);
    };
    let rest = content[index + AGY_CREATION_MARKER.len()..].trim_start();
    let payload = serde_json::Deserializer::from_str(rest)
        .into_iter::<Value>()
        .next()
        .ok_or(HostSessionError::MalformedRecord)?
        .map_err(|_| HostSessionError::MalformedRecord)?;
    if !payload.is_object() {
        return Err(HostSessionError::MalformedRecord);
    }
    Ok(Some(payload))
}

/// Checks one Antigravity parent and child pair against the `agy 1.5.22` transcript layout.
///
/// The child's first `SYSTEM_MESSAGE` with the attempt id must name the parent. The parent's
/// creation result row must name the child and its workspace. The `invoke_subagent` call in the
/// step before that row supplies the role, and any other call in the same step makes the
/// invocation ambiguous.
pub fn verify_agy_transcripts(
    transcripts: &AgyTranscripts<'_>,
    workdir: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    validate_uuid_reference(transcripts.child_id)?;
    validate_uuid_reference(transcripts.parent_id)?;
    if agy_parent_id(transcripts.child_transcript, attempt_id)? != transcripts.parent_id {
        return Err(HostSessionError::RecordMissing);
    }
    let child = parse_agy_rows(transcripts.child_transcript)?;
    let parent = parse_agy_rows(transcripts.parent_transcript)?;

    let created = child
        .iter()
        .find_map(|row| row.get("created_at").and_then(Value::as_str))
        .ok_or(HostSessionError::MalformedRecord)?;
    if epoch_seconds(created)? < epoch_seconds(attempt_start)? {
        return Err(HostSessionError::TimestampBeforeStart);
    }

    let mut tool_names = Vec::new();
    let mut model_evidence = Vec::new();
    for row in child
        .iter()
        .filter(|row| agy_row_type(row) == "PLANNER_RESPONSE")
    {
        for call in agy_tool_calls(row)? {
            tool_names.push(agy_call_name(call)?);
        }
        if let Some(model) = row.get("model") {
            let model = model
                .as_str()
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .ok_or(HostSessionError::MalformedRecord)?;
            model_evidence.push(ModelEvidence {
                model: model.to_owned(),
                effort: None,
                claude_family: false,
            });
        }
    }
    if tool_names.is_empty() {
        return Err(HostSessionError::NoToolUse);
    }
    if phase == "implement"
        && !tool_names
            .iter()
            .any(|name| matches!(*name, "write_file" | "edit_file" | "run_command"))
    {
        return Err(HostSessionError::NoWriteTool);
    }

    let mut creations = Vec::new();
    for (index, row) in parent.iter().enumerate() {
        if let Some(payload) = agy_creation_payload(row)? {
            let conversation = payload
                .get("conversationId")
                .and_then(Value::as_str)
                .ok_or(HostSessionError::MalformedRecord)?;
            if conversation.eq_ignore_ascii_case(transcripts.child_id) {
                creations.push((index, payload));
            }
        }
    }
    let (creation_index, payload) = match creations.len() {
        0 => return Err(HostSessionError::RecordMissing),
        1 => creations.remove(0),
        _ => return Err(HostSessionError::AmbiguousRecord),
    };
    let uris = payload
        .get("workspaceUris")
        .and_then(Value::as_array)
        .ok_or(HostSessionError::MalformedRecord)?
        .iter()
        .map(|uri| uri.as_str().ok_or(HostSessionError::MalformedRecord))
        .collect::<Result<Vec<&str>, _>>()?;
    if !agy_workspace_matches(&uris, workdir)? {
        return Err(HostSessionError::cwd_mismatch(workdir, &uris.join(", ")));
    }

    let step = parent[..creation_index]
        .iter()
        .rposition(|row| agy_row_type(row) == "PLANNER_RESPONSE")
        .ok_or(HostSessionError::MalformedRecord)?;
    let calls: Vec<&Value> = agy_tool_calls(&parent[step])?
        .iter()
        .filter(|call| call.get("name").and_then(Value::as_str) == Some("invoke_subagent"))
        .collect();
    if calls.is_empty() {
        return Err(HostSessionError::MalformedRecord);
    }
    let mut roles = Vec::with_capacity(calls.len());
    for call in &calls {
        roles.push(agy_type_name(call)?);
    }
    if roles
        .iter()
        .any(|role| orchestrated_only.contains(&role.as_str()))
    {
        return Err(HostSessionError::OrchestratedOnlyAgent);
    }
    if calls.len() > 1 {
        return Err(HostSessionError::AmbiguousRecord);
    }

    Ok(VerifiedHostSession {
        session_id: transcripts.child_id.to_owned(),
        model_evidence,
    })
}

/// Reads the parent and child transcripts for one Antigravity attempt and verifies them.
pub fn verify_agy_session(
    reference: &HostSessionRef,
    workdir: &Path,
    home: &Path,
    attempt_start: &str,
    attempt_id: &str,
    phase: &str,
    orchestrated_only: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    let child_transcript = read_agy_transcript(home, &reference.reference)?;
    let parent_id = agy_parent_id(&child_transcript, attempt_id)?;
    let parent_transcript = read_agy_transcript(home, &parent_id)?;
    verify_agy_transcripts(
        &AgyTranscripts {
            child_id: &reference.reference,
            child_transcript: &child_transcript,
            parent_id: &parent_id,
            parent_transcript: &parent_transcript,
        },
        workdir,
        attempt_start,
        attempt_id,
        phase,
        orchestrated_only,
    )
}

/// Locate and verify a Codex rollout. `root` may be either CODEX_HOME or an
/// injected directory containing date-partitioned rollouts.
pub fn locate_codex(
    root: &Path,
    workdir: &Path,
    reference: &str,
    attempt_start: &str,
) -> Result<PathBuf, HostSessionError> {
    // A reference is either a rollout ID or the agent path that `spawn_agent` returns,
    // such as `/root/<task_name>`. Agent path segments are lowercase names.
    let by_agent_path = reference.starts_with('/');
    let valid = if by_agent_path {
        reference.len() > 1
            && reference[1..].split('/').all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
    } else {
        !reference.is_empty()
            && reference
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if !valid {
        return Err(HostSessionError::InvalidCodexReference);
    }
    let start_day = epoch_seconds(attempt_start)? / 86_400;
    let sessions = if root.join("sessions").is_dir() {
        root.join("sessions")
    } else {
        root.to_path_buf()
    };
    let mut found = Vec::new();
    let mut malformed = false;
    let mut cwd_mismatch: Option<String> = None;
    let mut stack = vec![sessions.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Ok(rel) = path.strip_prefix(&sessions) {
                    let parts: Vec<_> = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    if parts.len() >= 3 {
                        let partition_day = parts[0]
                            .parse::<u32>()
                            .ok()
                            .zip(parts[1].parse::<u32>().ok())
                            .zip(parts[2].parse::<u32>().ok())
                            .and_then(|((year, month), day)| {
                                let date = format!("{year:04}-{month:02}-{day:02}T00:00:00.000Z");
                                epoch_seconds(&date).ok().map(|seconds| seconds / 86_400)
                            });
                        if partition_day.is_some_and(|day| day < start_day) {
                            continue;
                        }
                    }
                }
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            let mut reader = std::io::BufReader::new(file);
            let mut line = String::new();
            if std::io::BufRead::read_line(&mut reader, &mut line).is_err() {
                continue;
            }
            let Ok(first) = serde_json::from_str::<Value>(&line) else {
                if path
                    .file_name()
                    .and_then(|x| x.to_str())
                    .is_some_and(|name| name.ends_with(&format!("-{reference}.jsonl")))
                {
                    malformed = true;
                }
                continue;
            };
            let meta = (first.get("type").and_then(Value::as_str) == Some("session_meta"))
                .then_some(&first);
            let exact_id = meta
                .and_then(|v| v.get("payload"))
                .and_then(|p| p.get("id"))
                .and_then(Value::as_str)
                == Some(reference);
            let filename_id = !by_agent_path
                && path
                    .file_name()
                    .and_then(|x| x.to_str())
                    .is_some_and(|name| name.ends_with(&format!("-{reference}.jsonl")));
            let agent_path_match = by_agent_path
                && meta
                    .and_then(|v| v.get("payload"))
                    .and_then(|p| p.get("source"))
                    .and_then(|s| s.get("subagent"))
                    .and_then(|s| s.get("thread_spawn"))
                    .and_then(|s| s.get("agent_path"))
                    .and_then(Value::as_str)
                    == Some(reference);
            if !exact_id && !filename_id && !agent_path_match {
                continue;
            }
            let Some(meta) = meta else {
                malformed = true;
                continue;
            };
            let Some(cwd) = meta
                .get("payload")
                .and_then(|p| p.get("cwd"))
                .and_then(Value::as_str)
            else {
                malformed = true;
                continue;
            };
            if !same_worktree(Path::new(cwd), workdir) {
                cwd_mismatch.get_or_insert_with(|| cwd.to_owned());
                continue;
            }
            found.push(path);
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        n if n > 1 => Err(HostSessionError::AmbiguousRecord),
        _ if malformed => Err(HostSessionError::MalformedRecord),
        _ if cwd_mismatch.is_some() => Err(HostSessionError::cwd_mismatch(
            workdir,
            cwd_mismatch.as_deref().unwrap_or_default(),
        )),
        _ => Err(HostSessionError::RecordMissing),
    }
}

fn verify_codex(
    reference: &HostSessionRef,
    workdir: &Path,
    root: &Path,
    start: &str,
    attempt: &str,
    phase: &str,
    blocked: &[&str],
) -> Result<VerifiedHostSession, HostSessionError> {
    let path = locate_codex(root, workdir, &reference.reference, start)?;
    let text = fs::read_to_string(path).map_err(|_| HostSessionError::MalformedRecord)?;
    let records: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(|_| HostSessionError::MalformedRecord)?;
    let meta = records
        .iter()
        .find(|v| v.get("type").and_then(Value::as_str) == Some("session_meta"))
        .ok_or(HostSessionError::MalformedRecord)?;
    let payload = meta
        .get("payload")
        .ok_or(HostSessionError::MalformedRecord)?;
    if payload.get("thread_source").and_then(Value::as_str) != Some("subagent") {
        return Err(HostSessionError::OrchestratedOnlyAgent);
    }
    let spawn = payload
        .get("source")
        .and_then(|s| s.get("subagent"))
        .and_then(|s| s.get("thread_spawn"))
        .ok_or(HostSessionError::MalformedRecord)?;
    let agent_path = spawn
        .get("agent_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(HostSessionError::MalformedRecord)?;
    let parent = spawn.get("parent_thread_id").and_then(Value::as_str);
    if parent.is_some_and(str::is_empty) {
        return Err(HostSessionError::MalformedRecord);
    }
    if let Some(role) = spawn.get("agent_role").and_then(Value::as_str) {
        if blocked.contains(&role.rsplit(':').next().unwrap_or(role)) {
            return Err(HostSessionError::OrchestratedOnlyAgent);
        }
    }
    let mut first_timestamp = None;
    let mut bound_attempt = false;
    let mut tools = Vec::new();
    let mut model_evidence = Vec::new();
    for row in &records {
        if let Some(ts) = row.get("timestamp").and_then(Value::as_str) {
            first_timestamp.get_or_insert(ts);
        }
        if row.get("type").and_then(Value::as_str) == Some("turn_context") {
            let context = row
                .get("payload")
                .ok_or(HostSessionError::MalformedRecord)?;
            let model = context
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or(HostSessionError::MalformedRecord)?;
            let effort = context
                .get("effort")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or(HostSessionError::MalformedRecord)?;
            model_evidence.push(ModelEvidence {
                model: model.to_owned(),
                effort: Some(effort.to_owned()),
                claude_family: false,
            });
        }
        let p = row.get("payload").unwrap_or(row);
        let kind = p.get("type").and_then(Value::as_str).unwrap_or("");
        // A spawned Codex subagent receives its task as an agent message addressed to
        // its own agent path, not as a user message.
        let user_message =
            kind == "message" && p.get("role").and_then(Value::as_str) == Some("user");
        let task_message = kind == "agent_message"
            && p.get("recipient").and_then(Value::as_str) == Some(agent_path);
        if row.get("type").and_then(Value::as_str) == Some("response_item")
            && (user_message || task_message)
        {
            if let Some(blocks) = p.get("content").and_then(Value::as_array) {
                bound_attempt |= blocks
                    .iter()
                    .filter(|b| {
                        matches!(
                            b.get("type").and_then(Value::as_str),
                            Some("input_text" | "text")
                        )
                    })
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .any(|s| contains_token(s, attempt));
            }
        }
        if matches!(kind, "function_call" | "custom_tool_call") {
            tools.push(p.get("name").and_then(Value::as_str).unwrap_or(""));
        }
    }
    let first = first_timestamp.ok_or(HostSessionError::MalformedRecord)?;
    if epoch_seconds(first)? < epoch_seconds(start)? {
        return Err(HostSessionError::TimestampBeforeStart);
    }
    if !bound_attempt {
        return Err(HostSessionError::AttemptIdNotInUserMessage);
    }
    if tools.is_empty() {
        return Err(HostSessionError::NoToolUse);
    }
    if phase == "implement"
        && !tools.iter().any(|n| {
            matches!(
                *n,
                "Write" | "Edit" | "Bash" | "PowerShell" | "exec" | "shell" | "apply_patch"
            )
        })
    {
        return Err(HostSessionError::NoWriteTool);
    }
    let rollout_id = payload
        .get("id")
        .and_then(Value::as_str)
        .ok_or(HostSessionError::MalformedRecord)?;
    Ok(VerifiedHostSession {
        session_id: rollout_id.to_owned(),
        model_evidence,
    })
}

fn validate_claude_reference(reference: &str) -> Result<(), HostSessionError> {
    if !reference.is_empty()
        && reference
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err(HostSessionError::InvalidReference)
    }
}

pub(crate) fn contains_token(text: &str, token: &str) -> bool {
    text.match_indices(token).any(|(start, matched)| {
        let end = start + matched.len();
        let is_token_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_token_char(c));
        let after_ok = text[end..].chars().next().is_none_or(|c| !is_token_char(c));
        before_ok && after_ok
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_lists_every_host_kind_once_in_declaration_order() {
        let names: Vec<&str> = HostKind::ALL.iter().map(|kind| kind.as_str()).collect();
        assert_eq!(names, ["claude", "codex", "opencode", "copilot", "agy"]);
    }

    #[test]
    fn every_host_kind_round_trips_through_its_name() {
        for kind in HostKind::ALL {
            assert_eq!(HostKind::parse(kind.as_str()), Some(*kind));
        }
        assert_eq!(HostKind::parse("unknown"), None);
    }

    /// A main checkout with a `.git` directory, a subdirectory, a nested worktree that holds a
    /// `.git` file, and a second repository beside it.
    struct Checkouts {
        _root: tempfile::TempDir,
        main: PathBuf,
        sub: PathBuf,
        nested: PathBuf,
        other: PathBuf,
    }

    fn checkouts() -> Checkouts {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("main");
        let sub = main.join("crates/a");
        let nested = main.join(".dev/worktree/nested");
        let other = root.path().join("other");
        fs::create_dir_all(main.join(".git")).unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(nested.join("src")).unwrap();
        fs::write(
            nested.join(".git"),
            "gitdir: ../../../.git/worktrees/nested\n",
        )
        .unwrap();
        fs::create_dir_all(other.join(".git")).unwrap();
        fs::create_dir_all(other.join("src")).unwrap();
        Checkouts {
            _root: root,
            main,
            sub,
            nested,
            other,
        }
    }

    #[test]
    fn same_worktree_accepts_the_root_and_a_subdirectory() {
        let c = checkouts();
        assert!(same_worktree(&c.main, &c.main));
        assert!(same_worktree(&c.sub, &c.main));
        assert!(same_worktree(&c.nested.join("src"), &c.nested));
    }

    #[test]
    fn same_worktree_refuses_every_other_directory() {
        let c = checkouts();
        // A nested worktree is not a session of the main checkout that holds it.
        assert!(!same_worktree(&c.nested.join("src"), &c.main));
        assert!(!same_worktree(&c.nested, &c.main));
        // The main checkout is not a session of the nested worktree.
        assert!(!same_worktree(&c.sub, &c.nested));
        // Another repository.
        assert!(!same_worktree(&c.other.join("src"), &c.main));
        // A directory that no longer exists, below the worktree.
        assert!(!same_worktree(&c.main.join("gone/deeper"), &c.main));
        // No `.git` entry above the directory.
        let bare = tempfile::tempdir().unwrap();
        fs::create_dir_all(bare.path().join("a/b")).unwrap();
        assert!(!same_worktree(&bare.path().join("a/b"), bare.path()));
        assert!(!same_worktree(&bare.path().join("a/b"), &c.main));
    }

    #[test]
    fn cwd_mismatch_names_both_paths() {
        let c = checkouts();
        let error = HostSessionError::cwd_mismatch(&c.main, "/elsewhere/other");
        let text = error.to_string();
        assert!(
            text.starts_with("working directory mismatch: expected "),
            "{text}"
        );
        assert!(
            text.ends_with(", session started in /elsewhere/other"),
            "{text}"
        );
        assert!(
            text.contains(&canonical(&c.main).display().to_string()),
            "{text}"
        );
    }

    #[test]
    fn opencode_export_from_a_subdirectory_of_the_worktree_verifies() {
        let c = checkouts();
        let verified = verify_opencode_value(&opencode_export(&c.sub), &c.main, "implement")
            .expect("a session started below the worktree root verifies");
        assert_eq!(verified.session_id, "ses_child01");
        assert_eq!(
            verify_opencode_value(&opencode_export(&c.nested), &c.main, "implement").err(),
            Some(HostSessionError::cwd_mismatch(
                &c.main,
                &c.nested.display().to_string()
            ))
        );
    }

    #[test]
    fn copilot_events_from_a_subdirectory_of_the_worktree_verify() {
        let c = checkouts();
        verify_copilot_value(&copilot_events(&c.sub), &c.main, "implement")
            .expect("a session started below the worktree root verifies");
        assert!(matches!(
            verify_copilot_value(&copilot_events(&c.other.join("src")), &c.main, "implement").err(),
            Some(HostSessionError::CwdMismatch { .. })
        ));
    }

    #[test]
    fn claude_session_from_a_subdirectory_of_the_worktree_is_located() {
        let c = checkouts();
        let home = tempfile::tempdir().unwrap();
        let session = "11111111-2222-3333-4444-555555555555";
        let directory = home.path().join(".claude/projects/hash");
        fs::create_dir_all(&directory).unwrap();
        let write = |cwd: &Path| {
            fs::write(
                directory.join(format!("{session}.jsonl")),
                format!(
                    "{}\n",
                    serde_json::json!({"cwd": cwd.display().to_string()})
                ),
            )
            .unwrap();
        };
        write(&c.sub);
        assert!(locate_claude_session(home.path(), &c.main, session).is_ok());
        write(&c.nested.join("src"));
        assert!(matches!(
            locate_claude_session(home.path(), &c.main, session),
            Err(HostSessionError::CwdMismatch { .. })
        ));
        write(&c.main.join("gone"));
        assert!(matches!(
            locate_claude_session(home.path(), &c.main, session),
            Err(HostSessionError::CwdMismatch { .. })
        ));
    }

    #[test]
    fn host_session_ref_parses_claude() {
        assert_eq!(
            HostSessionRef::parse("claude:abc").unwrap().host,
            HostKind::Claude
        );
    }
    #[test]
    fn host_session_ref_parses_codex() {
        assert_eq!(
            HostSessionRef::parse("codex:C:/x").unwrap().reference,
            "C:/x"
        );
    }
    #[test]
    fn host_session_ref_rejects_unknown() {
        assert_eq!(
            HostSessionRef::parse("other:x"),
            Err(HostSessionError::UnknownHost)
        );
    }
    #[test]
    fn host_session_ref_rejects_empty() {
        assert_eq!(
            HostSessionRef::parse("claude:"),
            Err(HostSessionError::EmptyRef)
        );
    }
    #[test]
    fn host_kind_parse_round_trips_as_str() {
        for kind in [
            HostKind::Claude,
            HostKind::Codex,
            HostKind::OpenCode,
            HostKind::Copilot,
            HostKind::Agy,
        ] {
            assert_eq!(HostKind::parse(kind.as_str()), Some(kind));
        }
    }

    const OPENCODE_ATTEMPT: &str = "2026-12-03T11:52:56.045Z";
    const OPENCODE_ORCHESTRATED: &[&str] = &["golem-implementer", "golem-tester", "golem-auditor"];

    fn opencode_export(workdir: &Path) -> Value {
        serde_json::json!({
            "info": {
                "id": "ses_child01",
                "parentID": "ses_parent01",
                "agent": "general",
                "model": "anthropic/claude-haiku-5-5",
                "location": {"directory": workdir.to_string_lossy()},
                "time": {"created": 1_796_355_776_045_u64}
            },
            "messages": [
                {
                    "info": {"role": "user"},
                    "content": [{"type": "text", "text": "write attempt-7f30 to the file"}]
                },
                {
                    "info": {"role": "assistant"},
                    "content": [{"type": "tool", "tool": "write"}]
                }
            ]
        })
    }

    fn verify_opencode_value(
        export: &Value,
        workdir: &Path,
        phase: &str,
    ) -> Result<VerifiedHostSession, HostSessionError> {
        verify_opencode_export(
            &export.to_string(),
            workdir,
            OPENCODE_ATTEMPT,
            "attempt-7f30",
            phase,
            OPENCODE_ORCHESTRATED,
        )
    }

    #[test]
    fn opencode_export_verifies_inventory_shape() {
        let workdir = tempfile::tempdir().unwrap();
        let verified = verify_opencode_value(
            &opencode_export(workdir.path()),
            workdir.path(),
            "implement",
        )
        .expect("inventory-shaped export verifies");
        assert_eq!(verified.session_id, "ses_child01");
        assert_eq!(
            observed_model_policy(&verified).map(|policy| policy.model),
            Some("anthropic/claude-haiku-5-5".to_owned())
        );
    }

    #[test]
    fn opencode_export_rejects_each_required_check() {
        let workdir = tempfile::tempdir().unwrap();
        type Mutation = fn(&mut Value);
        let cases: Vec<(&str, Mutation, HostSessionError)> = vec![
            (
                "parentID absent",
                |v| {
                    v["info"].as_object_mut().unwrap().remove("parentID");
                },
                HostSessionError::MalformedRecord,
            ),
            (
                "parentID wrongly typed",
                |v| v["info"]["parentID"] = serde_json::json!(7),
                HostSessionError::MalformedRecord,
            ),
            (
                "directory elsewhere",
                |v| v["info"]["location"]["directory"] = serde_json::json!("/elsewhere/other"),
                HostSessionError::cwd_mismatch(workdir.path(), "/elsewhere/other"),
            ),
            (
                "created before attempt",
                |v| v["info"]["time"]["created"] = serde_json::json!(1_000_u64),
                HostSessionError::TimestampBeforeStart,
            ),
            (
                "created as text",
                |v| v["info"]["time"]["created"] = serde_json::json!("2026-12-03T11:52:56.045Z"),
                HostSessionError::MalformedRecord,
            ),
            (
                "no tool content",
                |v| v["messages"][1]["content"] = serde_json::json!([]),
                HostSessionError::NoToolUse,
            ),
            (
                "tool name wrongly typed",
                |v| v["messages"][1]["content"][0]["tool"] = serde_json::json!(3),
                HostSessionError::MalformedRecord,
            ),
            (
                "attempt id absent from first user message",
                |v| v["messages"][0]["content"][0]["text"] = serde_json::json!("no token here"),
                HostSessionError::AttemptIdNotInUserMessage,
            ),
            (
                "attempt id only in a later user message",
                |v| v["messages"] = serde_json::json!([{"info": {"role": "user"}, "content": [{"type": "text", "text": "hi"}]}, {"info": {"role": "user"}, "content": [{"type": "text", "text": "attempt-7f30"}]}, {"info": {"role": "assistant"}, "content": [{"type": "tool", "tool": "write"}]}]),
                HostSessionError::AttemptIdNotInUserMessage,
            ),
            (
                "orchestrated-only agent",
                |v| v["info"]["agent"] = serde_json::json!("golem-implementer"),
                HostSessionError::OrchestratedOnlyAgent,
            ),
            (
                "agent wrongly typed",
                |v| v["info"]["agent"] = serde_json::json!(true),
                HostSessionError::MalformedRecord,
            ),
            (
                "messages absent",
                |v| {
                    v.as_object_mut().unwrap().remove("messages");
                },
                HostSessionError::MalformedRecord,
            ),
        ];
        for (name, mutate, expected) in cases {
            let mut export = opencode_export(workdir.path());
            mutate(&mut export);
            assert_eq!(
                verify_opencode_value(&export, workdir.path(), "implement").err(),
                Some(expected),
                "{name}"
            );
        }
        let mut read_only = opencode_export(workdir.path());
        read_only["messages"][1]["content"][0]["tool"] = serde_json::json!("read");
        assert_eq!(
            verify_opencode_value(&read_only, workdir.path(), "implement").err(),
            Some(HostSessionError::NoWriteTool),
            "implement without a write tool"
        );
        assert!(
            verify_opencode_value(&read_only, workdir.path(), "test").is_ok(),
            "a read-only test phase needs no write tool"
        );
        let mut no_agent = opencode_export(workdir.path());
        no_agent["info"].as_object_mut().unwrap().remove("agent");
        assert!(
            verify_opencode_value(&no_agent, workdir.path(), "implement").is_ok(),
            "an absent agent field is not an orchestrated-only role"
        );
    }

    fn opencode_real_export(workdir: &Path) -> Value {
        serde_json::json!({
            "info": {
                "id": "ses_child01",
                "parentID": "ses_parent01",
                "agent": "general",
                "model": {"id": "claude-haiku-5-5", "providerID": "anthropic", "variant": "default"},
                "location": {"directory": workdir.to_string_lossy()},
                "time": {"created": 1_796_355_776_045_u64}
            },
            "messages": [
                {"type": "user", "text": "write attempt-7f30 to the file"},
                {"type": "assistant", "content": [{"type": "tool", "name": "write"}]},
                {"type": "idle"},
                {"type": "system"}
            ]
        })
    }

    #[test]
    fn opencode_real_v2_export_verifies() {
        let workdir = tempfile::tempdir().unwrap();
        let verified = verify_opencode_value(
            &opencode_real_export(workdir.path()),
            workdir.path(),
            "implement",
        )
        .expect("real opencode v2.4.4 export verifies");
        assert_eq!(verified.session_id, "ses_child01");
        assert_eq!(
            observed_model_policy(&verified).map(|policy| policy.model),
            Some("anthropic/claude-haiku-5-5".to_owned())
        );
    }

    #[test]
    fn opencode_real_v2_model_forms_are_accepted_or_rejected() {
        let workdir = tempfile::tempdir().unwrap();
        let mut bare_id = opencode_real_export(workdir.path());
        bare_id["info"]["model"] = serde_json::json!({"id": "claude-haiku-5-5"});
        let verified = verify_opencode_value(&bare_id, workdir.path(), "implement")
            .expect("model object without providerID verifies");
        assert_eq!(
            observed_model_policy(&verified).map(|policy| policy.model),
            Some("claude-haiku-5-5".to_owned())
        );
        let mut null_model = opencode_real_export(workdir.path());
        null_model["info"]["model"] = Value::Null;
        let verified = verify_opencode_value(&null_model, workdir.path(), "implement")
            .expect("null model verifies");
        assert!(verified.model_evidence.is_empty());
    }

    #[test]
    fn opencode_real_v2_export_rejects_malformed_rows() {
        let workdir = tempfile::tempdir().unwrap();
        type Mutation = fn(&mut Value);
        let cases: Vec<(&str, Mutation, HostSessionError)> = vec![
            (
                "user row without text or content",
                |v| v["messages"][0] = serde_json::json!({"type": "user"}),
                HostSessionError::MalformedRecord,
            ),
            (
                "user text wrongly typed",
                |v| v["messages"][0]["text"] = serde_json::json!(3),
                HostSessionError::MalformedRecord,
            ),
            (
                "assistant row without content",
                |v| v["messages"][1] = serde_json::json!({"type": "assistant"}),
                HostSessionError::MalformedRecord,
            ),
            (
                "idle row with wrongly typed content",
                |v| v["messages"][2]["content"] = serde_json::json!("x"),
                HostSessionError::MalformedRecord,
            ),
            (
                "tool name wrongly typed",
                |v| v["messages"][1]["content"][0]["name"] = serde_json::json!(3),
                HostSessionError::MalformedRecord,
            ),
            (
                "model wrongly typed",
                |v| v["info"]["model"] = serde_json::json!(7),
                HostSessionError::MalformedRecord,
            ),
            (
                "model object without id",
                |v| v["info"]["model"] = serde_json::json!({"providerID": "anthropic"}),
                HostSessionError::MalformedRecord,
            ),
            (
                "orchestrated-only agent",
                |v| v["info"]["agent"] = serde_json::json!("golem-tester"),
                HostSessionError::OrchestratedOnlyAgent,
            ),
            (
                "missing write tool on the real shape",
                |v| v["messages"][1]["content"][0]["name"] = serde_json::json!("read"),
                HostSessionError::NoWriteTool,
            ),
            (
                "attempt id absent from the top-level user text",
                |v| v["messages"][0]["text"] = serde_json::json!("write the file"),
                HostSessionError::AttemptIdNotInUserMessage,
            ),
        ];
        for (name, mutate, expected) in cases {
            let mut export = opencode_real_export(workdir.path());
            mutate(&mut export);
            assert_eq!(
                verify_opencode_value(&export, workdir.path(), "implement").err(),
                Some(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn opencode_ref_rejects_non_ses_before_spawn() {
        let workdir = tempfile::tempdir().unwrap();
        for reference in [
            "",
            "ses_",
            "ses-abc",
            "SES_abc",
            "abc123",
            " ses_abc",
            "ses_abc def",
            "ses_abc;rm",
            "ses_../x",
            "../ses_abc",
            "ses_abc/..",
            "ses_abc\n",
        ] {
            let session = HostSessionRef {
                host: HostKind::OpenCode,
                reference: reference.to_owned(),
            };
            assert_eq!(
                verify(
                    &session,
                    workdir.path(),
                    workdir.path(),
                    OPENCODE_ATTEMPT,
                    "attempt-7f30",
                    "implement",
                    OPENCODE_ORCHESTRATED
                ),
                Err(HostSessionError::InvalidReference),
                "{reference:?} must be rejected before any subprocess starts"
            );
        }
        assert!(validate_opencode_reference("ses_abc123").is_ok());
    }

    #[test]
    fn host_kind_parse_rejects_unknown_and_case_variants() {
        for value in ["", "other", "Claude", "CODEX", " codex", "codex "] {
            assert_eq!(HostKind::parse(value), None);
        }
    }

    #[test]
    fn host_session_ref_parses_epoch() {
        assert_eq!(epoch_seconds("epoch+123s").unwrap(), 123);
    }
    #[test]
    fn host_session_ref_parses_iso() {
        assert_eq!(epoch_seconds("1970-01-01T00:00:01.123Z").unwrap(), 1);
    }

    #[test]
    fn epoch_seconds_accepts_iso_without_millis() {
        assert_eq!(epoch_seconds("1970-01-01T00:00:01Z").unwrap(), 1);
        assert_eq!(
            epoch_seconds("2026-10-09T06:26:50Z").unwrap(),
            epoch_seconds("2026-10-09T06:26:50.000Z").unwrap()
        );
        assert_eq!(epoch_seconds("2024-02-29T23:59:59Z"), Ok(1_709_251_199));
        for value in [
            "2026-02-30T09:22:20Z",
            "2026-13-01T00:00:00Z",
            "2026-10-09T24:00:00Z",
            "2026-10-09T06:60:00Z",
            "2026-10-09T06:26:60Z",
            "2026-10-09T06:26:50Y",
            "2026-10-09 06:26:50Z",
            "2026-10-09T06-26-50Z",
            "2026-10-09T06:26:50+",
        ] {
            assert_eq!(
                epoch_seconds(value),
                Err(HostSessionError::MalformedRecord),
                "{value}"
            );
        }
    }

    #[test]
    fn host_session_ref_compares_epoch_and_iso_seconds() {
        assert_eq!(
            epoch_seconds("epoch+1791527210s").unwrap(),
            epoch_seconds("2026-10-09T06:26:50.274Z").unwrap()
        );
    }

    #[test]
    fn host_session_ref_rejects_malformed_timestamp() {
        assert_eq!(
            epoch_seconds("2026-10-09T06:26:50Y"),
            Err(HostSessionError::MalformedRecord)
        );
    }

    #[test]
    fn host_session_ref_rejects_invalid_calendar_date() {
        assert_eq!(
            epoch_seconds("2026-02-30T09:22:20.123Z"),
            Err(HostSessionError::MalformedRecord)
        );
    }

    #[test]
    fn host_session_ref_rejects_signed_epoch_seconds() {
        assert_eq!(
            epoch_seconds("epoch++123s"),
            Err(HostSessionError::MalformedRecord)
        );
    }

    #[test]
    fn host_session_ref_claude_identifier_allows_ascii_identifier_characters() {
        assert_eq!(validate_claude_reference("Agent_01-x"), Ok(()));
    }

    #[test]
    fn host_session_ref_claude_identifier_rejects_other_characters() {
        for value in ["", "../agent", "a/b", "a\\b", "a:b", "é"] {
            assert_eq!(
                validate_claude_reference(value),
                Err(HostSessionError::InvalidReference)
            );
        }
    }

    const COPILOT_ATTEMPT: &str = "2026-12-03T11:52:56.045Z";
    const COPILOT_ATTEMPT_ID: &str = "host_7f30";
    const COPILOT_ORCHESTRATED: &[&str] = &["golem-implementer", "golem-tester", "golem-auditor"];
    const COPILOT_REF: &str = "0b5c1d2e-3f4a-4b5c-8d6e-7f8091a2b3c4";

    fn copilot_events(workdir: &Path) -> Vec<Value> {
        vec![
            serde_json::json!({"type": "session.start", "timestamp": "2026-12-03T11:52:50.000Z",
                "data": {"context": {"cwd": workdir.to_string_lossy()}}}),
            serde_json::json!({"type": "user.message", "timestamp": "2026-12-03T11:52:57.000Z",
                "agentId": "agent-7f30",
                "data": {"source": format!("agent-{COPILOT_REF}"),
                    "content": "write host_7f30 to the file"}}),
            serde_json::json!({"type": "subagent.started", "timestamp": "2026-12-03T11:52:57.500Z",
                "agentId": "agent-7f30",
                "data": {"agentName": "general-purpose", "agentType": "general-purpose"}}),
            serde_json::json!({"type": "assistant.message", "timestamp": "2026-12-03T11:52:58.000Z",
                "agentId": "agent-7f30", "data": {"model": "claude-haiku-5-5"}}),
            serde_json::json!({"type": "tool.execution_start", "timestamp": "2026-12-03T11:52:58.500Z",
                "agentId": "agent-7f30", "data": {"toolName": "apply_patch"}}),
            serde_json::json!({"type": "tool.execution_complete", "timestamp": "2026-12-03T11:52:59.000Z",
                "agentId": "agent-7f30", "data": {"fileEdits": [{"path": "out.txt"}]}}),
        ]
    }

    fn copilot_text(events: &[Value]) -> String {
        events
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn verify_copilot_value(
        events: &[Value],
        workdir: &Path,
        phase: &str,
    ) -> Result<VerifiedHostSession, HostSessionError> {
        verify_copilot_events(
            &copilot_text(events),
            workdir,
            COPILOT_ATTEMPT,
            COPILOT_ATTEMPT_ID,
            phase,
            COPILOT_ORCHESTRATED,
        )
    }

    #[test]
    fn copilot_events_verify_inventory_shape() {
        let workdir = tempfile::tempdir().unwrap();
        let verified =
            verify_copilot_value(&copilot_events(workdir.path()), workdir.path(), "implement")
                .expect("inventory-shaped events verify");
        assert_eq!(verified.session_id, "agent-7f30");
        assert_eq!(
            observed_model_policy(&verified).map(|policy| policy.model),
            Some("claude-haiku-5-5".to_owned())
        );
    }

    #[test]
    fn copilot_events_reject_each_required_check() {
        let workdir = tempfile::tempdir().unwrap();
        type Mutation = fn(&mut Vec<Value>);
        let cases: Vec<(&str, Mutation, HostSessionError)> = vec![
            (
                "attempt id absent from the dispatched message",
                |e| e[1]["data"]["content"] = serde_json::json!("write other"),
                HostSessionError::AttemptIdNotInUserMessage,
            ),
            (
                "session.start absent",
                |e| e.retain(|v| v["type"] != "session.start"),
                HostSessionError::MalformedRecord,
            ),
            (
                "cwd elsewhere",
                |e| e[0]["data"]["context"]["cwd"] = serde_json::json!("/elsewhere/other"),
                HostSessionError::cwd_mismatch(workdir.path(), "/elsewhere/other"),
            ),
            (
                "cwd wrongly typed",
                |e| e[0]["data"]["context"]["cwd"] = serde_json::json!(7),
                HostSessionError::MalformedRecord,
            ),
            (
                "subagent started before attempt",
                |e| e[2]["timestamp"] = serde_json::json!("2026-12-03T11:00:00.000Z"),
                HostSessionError::TimestampBeforeStart,
            ),
            (
                "subagent timestamp absent",
                |e| {
                    e[2].as_object_mut().unwrap().remove("timestamp");
                },
                HostSessionError::MalformedRecord,
            ),
            (
                "subagent never started",
                |e| e.retain(|v| v["type"] != "subagent.started"),
                HostSessionError::MalformedRecord,
            ),
            (
                "no tool use",
                |e| e.retain(|v| v["type"] != "tool.execution_start"),
                HostSessionError::NoToolUse,
            ),
            (
                "orchestrated-only agent name",
                |e| e[2]["data"]["agentName"] = serde_json::json!("golem-implementer"),
                HostSessionError::OrchestratedOnlyAgent,
            ),
            (
                "agent name wrongly typed",
                |e| e[2]["data"]["agentName"] = serde_json::json!(7),
                HostSessionError::MalformedRecord,
            ),
            (
                "implement without a file edit",
                |e| e[5]["data"]["fileEdits"] = serde_json::json!([]),
                HostSessionError::NoWriteTool,
            ),
            (
                "attempt id only in a message whose source is not an agent",
                |e| e[1]["data"]["source"] = serde_json::json!("user"),
                HostSessionError::AttemptIdNotInUserMessage,
            ),
            (
                "implement without a tool completion event",
                |e| e.retain(|v| v["type"] != "tool.execution_complete"),
                HostSessionError::NoWriteTool,
            ),
            (
                "implement with the file edits field absent",
                |e| {
                    e[5]["data"].as_object_mut().unwrap().remove("fileEdits");
                },
                HostSessionError::NoWriteTool,
            ),
            (
                "file edits wrongly typed",
                |e| e[5]["data"]["fileEdits"] = serde_json::json!("out.txt"),
                HostSessionError::MalformedRecord,
            ),
            (
                "agent id wrongly typed",
                |e| e[2]["agentId"] = serde_json::json!(5),
                HostSessionError::MalformedRecord,
            ),
            (
                "event type wrongly typed",
                |e| e[4]["type"] = serde_json::json!(3),
                HostSessionError::MalformedRecord,
            ),
        ];
        for (name, mutate, expected) in cases {
            let mut events = copilot_events(workdir.path());
            mutate(&mut events);
            assert_eq!(
                verify_copilot_value(&events, workdir.path(), "implement").err(),
                Some(expected),
                "case: {name}"
            );
        }
    }

    #[test]
    fn copilot_events_reject_two_agents_with_attempt_id() {
        let workdir = tempfile::tempdir().unwrap();
        let mut events = copilot_events(workdir.path());
        events.push(serde_json::json!({"type": "user.message",
            "timestamp": "2026-12-03T11:52:57.000Z", "agentId": "agent-2222",
            "data": {"source": format!("agent-{COPILOT_REF}"),
                "content": "write host_7f30 to the file"}}));
        assert_eq!(
            verify_copilot_value(&events, workdir.path(), "implement").err(),
            Some(HostSessionError::AmbiguousRecord)
        );
    }

    #[test]
    fn copilot_ref_rejects_non_uuid_before_path() {
        let home = tempfile::tempdir().unwrap();
        let workdir = tempfile::tempdir().unwrap();
        // A traversal reference would name this file if the path were built from it.
        let escaped = home.path().join(".copilot").join("x");
        std::fs::create_dir_all(&escaped).unwrap();
        let events = copilot_events(workdir.path());
        std::fs::write(escaped.join("events.jsonl"), copilot_text(&events)).unwrap();
        for bad in [
            "../x",
            "agent-1",
            "0b5c1d2e3f4a4b5c8d6e7f8091a2b3c4",
            "0b5c1d2e-3f4a-4b5c-8d6e-7f8091a2b3c4/..",
            "0b5c1d2e-3f4a-4b5c-8d6e-7f8091a2b3cz",
            "0b5c1d2e-3f4a-4b5c-8d6e-7f8091a2b3c",
        ] {
            let reference = HostSessionRef::parse(&format!("copilot:{bad}")).unwrap();
            assert_eq!(
                verify(
                    &reference,
                    workdir.path(),
                    home.path(),
                    COPILOT_ATTEMPT,
                    COPILOT_ATTEMPT_ID,
                    "implement",
                    COPILOT_ORCHESTRATED,
                )
                .err(),
                Some(HostSessionError::InvalidReference),
                "reference: {bad}"
            );
        }
        assert!(copilot_events_path(home.path(), COPILOT_REF).is_ok());
    }

    const AGY_ATTEMPT: &str = "2026-12-03T11:52:56Z";
    const AGY_ATTEMPT_ID: &str = "attempt-7f30";
    const AGY_CHILD: &str = "43bcbd1b-0000-4000-8000-000000000001";
    const AGY_PARENT: &str = "85eb4fa8-0000-4000-8000-000000000002";
    const AGY_ORCHESTRATED: &[&str] = &["golem-implementer", "golem-tester", "golem-auditor"];

    /// The workspace URI form that an Antigravity creation row records for `workdir`.
    fn agy_file_uri(workdir: &Path) -> String {
        let path = workdir.to_string_lossy().replace('\\', "/");
        format!("file:///{}", path.trim_start_matches('/'))
    }

    /// Child and parent rows in the `agy 1.5.22` layout: the parent pairs a `PLANNER_RESPONSE`
    /// `invoke_subagent` call with the following `GENERIC` creation row.
    struct AgyFixture {
        child: Vec<Value>,
        parent: Vec<Value>,
    }

    impl AgyFixture {
        fn new(workdir: &Path) -> Self {
            let child = vec![
                serde_json::json!({
                    "type": "SYSTEM_MESSAGE",
                    "content": format!("attempt_id: {AGY_ATTEMPT_ID} sender={AGY_PARENT}"),
                    "created_at": "2026-12-03T11:53:35Z"
                }),
                serde_json::json!({
                    "type": "PLANNER_RESPONSE",
                    "model": "claude-haiku-5-5",
                    "input_tokens": 120,
                    "output_tokens": 30,
                    "tool_calls": [{"name": "write_file", "args": {"path": "out.txt"}}]
                }),
            ];
            let creation = format!(
                "Created the following subagent: {}",
                serde_json::json!({
                    "conversationId": AGY_CHILD,
                    "logAbsoluteUri": "file:///unused",
                    "workspaceUris": [agy_file_uri(workdir)]
                })
            );
            let parent = vec![
                serde_json::json!({
                    "type": "PLANNER_RESPONSE",
                    "model": "claude-haiku-5-5",
                    "tool_calls": [{
                        "name": "invoke_subagent",
                        "args": {"TypeName": "\"file-writer\"", "Role": "\"writer\""}
                    }]
                }),
                serde_json::json!({"type": "GENERIC", "content": creation}),
            ];
            Self { child, parent }
        }

        fn verify(
            &self,
            workdir: &Path,
            phase: &str,
        ) -> Result<VerifiedHostSession, HostSessionError> {
            let text = |rows: &[Value]| {
                rows.iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let child = text(&self.child);
            let parent = text(&self.parent);
            verify_agy_transcripts(
                &AgyTranscripts {
                    child_id: AGY_CHILD,
                    child_transcript: &child,
                    parent_id: AGY_PARENT,
                    parent_transcript: &parent,
                },
                workdir,
                AGY_ATTEMPT,
                AGY_ATTEMPT_ID,
                phase,
                AGY_ORCHESTRATED,
            )
        }
    }

    #[test]
    fn agy_transcripts_verify_inventory_shape() {
        let workdir = tempfile::tempdir().unwrap();
        let fixture = AgyFixture::new(workdir.path());
        let verified = fixture
            .verify(workdir.path(), "implement")
            .expect("inventory-shaped agy pair verifies");
        assert_eq!(verified.session_id, AGY_CHILD);
        assert_eq!(
            observed_model_policy(&verified).map(|policy| policy.model),
            Some("claude-haiku-5-5".to_owned())
        );
    }

    #[test]
    fn agy_transcripts_reject_each_required_check() {
        let workdir = tempfile::tempdir().unwrap();
        type Mutation = fn(&mut AgyFixture);
        let cases: Vec<(&str, Mutation, HostSessionError)> = vec![
            (
                "child created before attempt",
                |f| f.child[0]["created_at"] = serde_json::json!("2026-12-03T11:00:00Z"),
                HostSessionError::TimestampBeforeStart,
            ),
            (
                "child created_at absent",
                |f| {
                    f.child[0].as_object_mut().unwrap().remove("created_at");
                },
                HostSessionError::MalformedRecord,
            ),
            (
                "attempt id absent",
                |f| {
                    f.child[0]["content"] = serde_json::json!(format!("sender={AGY_PARENT}"));
                },
                HostSessionError::AttemptIdNotInUserMessage,
            ),
            (
                "sender names another parent",
                |f| {
                    f.child[0]["content"] = serde_json::json!(format!(
                        "attempt_id: {AGY_ATTEMPT_ID} sender=00000000-0000-4000-8000-0000000000ff"
                    ));
                },
                HostSessionError::RecordMissing,
            ),
            (
                "no tool calls",
                |f| f.child[1]["tool_calls"] = serde_json::json!([]),
                HostSessionError::NoToolUse,
            ),
            (
                "read-only tool in implement",
                |f| f.child[1]["tool_calls"] = serde_json::json!([{"name": "view_file"}]),
                HostSessionError::NoWriteTool,
            ),
            (
                "creation row absent",
                |f| {
                    f.parent.remove(1);
                },
                HostSessionError::RecordMissing,
            ),
            (
                "creation row names another child",
                |f| {
                    f.parent[1]["content"] = serde_json::json!(
                        "Created the following subagent: {\"conversationId\":\"00000000-0000-4000-8000-0000000000ee\",\"workspaceUris\":[]}"
                    );
                },
                HostSessionError::RecordMissing,
            ),
            (
                "two creation rows for the child",
                |f| f.parent.push(f.parent[1].clone()),
                HostSessionError::AmbiguousRecord,
            ),
            (
                "invoke call split from creation row",
                |f| f.parent[0]["tool_calls"] = serde_json::json!([]),
                HostSessionError::MalformedRecord,
            ),
            (
                "TypeName not JSON-quoted",
                |f| {
                    f.parent[0]["tool_calls"][0]["args"]["TypeName"] =
                        serde_json::json!("file-writer")
                },
                HostSessionError::MalformedRecord,
            ),
            (
                "TypeName absent",
                |f| {
                    f.parent[0]["tool_calls"][0]["args"]
                        .as_object_mut()
                        .unwrap()
                        .remove("TypeName");
                },
                HostSessionError::MalformedRecord,
            ),
            (
                "orchestrated-only role",
                |f| {
                    f.parent[0]["tool_calls"][0]["args"]["TypeName"] =
                        serde_json::json!("\"golem-implementer\"")
                },
                HostSessionError::OrchestratedOnlyAgent,
            ),
            (
                "workspace names another directory",
                |f| {
                    f.parent[1]["content"] = serde_json::json!(format!(
                        "Created the following subagent: {}",
                        serde_json::json!({"conversationId": AGY_CHILD, "workspaceUris": ["file:///nowhere/else"]})
                    ))
                },
                HostSessionError::cwd_mismatch(workdir.path(), "file:///nowhere/else"),
            ),
        ];
        for (name, mutate, expected) in cases {
            let mut fixture = AgyFixture::new(workdir.path());
            mutate(&mut fixture);
            assert_eq!(
                fixture.verify(workdir.path(), "implement").err(),
                Some(expected),
                "{name}"
            );
        }
        let fixture = AgyFixture::new(workdir.path());
        assert!(
            fixture.verify(workdir.path(), "test").is_ok(),
            "a read-only test phase needs no write tool"
        );
    }

    #[test]
    fn agy_ref_rejects_non_uuid_before_path() {
        let workdir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        for bad in [
            "../../escape",
            "agy-child",
            "43bcbd1b-0000-4000-8000-00000000000z",
        ] {
            let reference = HostSessionRef::parse(&format!("agy:{bad}")).unwrap();
            assert_eq!(
                verify(
                    &reference,
                    workdir.path(),
                    home.path(),
                    AGY_ATTEMPT,
                    AGY_ATTEMPT_ID,
                    "implement",
                    AGY_ORCHESTRATED,
                )
                .err(),
                Some(HostSessionError::InvalidReference),
                "reference: {bad}"
            );
        }
        assert!(!home.path().join(".gemini").exists());
    }

    #[test]
    fn agy_sibling_workspace_does_not_satisfy_child() {
        let workdir = tempfile::tempdir().unwrap();
        let mut fixture = AgyFixture::new(workdir.path());
        let sibling = format!("{}-sibling", agy_file_uri(workdir.path()));
        fixture.parent[1]["content"] = serde_json::json!(format!(
            "Created the following subagent: {}",
            serde_json::json!({"conversationId": AGY_CHILD, "workspaceUris": [sibling]})
        ));
        assert_eq!(
            fixture.verify(workdir.path(), "implement").err(),
            Some(HostSessionError::cwd_mismatch(workdir.path(), &sibling))
        );
    }

    #[test]
    fn agy_orchestrated_only_role_cannot_hide_outside_the_creation_row() {
        let workdir = tempfile::tempdir().unwrap();
        let mut fixture = AgyFixture::new(workdir.path());
        fixture.parent[0]["tool_calls"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": "invoke_subagent",
                "args": {"TypeName": "\"golem-tester\"", "Role": "\"tester\""}
            }));
        assert_eq!(
            fixture.verify(workdir.path(), "implement").err(),
            Some(HostSessionError::OrchestratedOnlyAgent)
        );
        let mut concurrent = AgyFixture::new(workdir.path());
        concurrent.parent[0]["tool_calls"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": "invoke_subagent",
                "args": {"TypeName": "\"file-reader\"", "Role": "\"reader\""}
            }));
        assert_eq!(
            concurrent.verify(workdir.path(), "implement").err(),
            Some(HostSessionError::AmbiguousRecord)
        );
    }

    #[test]
    fn agy_transcript_exceeding_size_limit_is_malformed() {
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join("brain")
            .join(AGY_CHILD)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&path).unwrap();
        let file = std::fs::File::create(path.join("transcript.jsonl")).unwrap();
        file.set_len(AGY_TRANSCRIPT_MAX_BYTES + 1).unwrap();
        assert_eq!(
            read_agy_transcript_under(root.path(), AGY_CHILD).err(),
            Some(HostSessionError::MalformedRecord)
        );
    }

    #[test]
    fn agy_host_authority_workspace_uri_is_a_mismatch() {
        let workdir = tempfile::tempdir().unwrap();
        for uri in [
            "file://server/share/work",
            "file:////server/share/work",
            "//server/share/work",
        ] {
            let mut fixture = AgyFixture::new(workdir.path());
            fixture.parent[1]["content"] = serde_json::json!(format!(
                "Created the following subagent: {}",
                serde_json::json!({"conversationId": AGY_CHILD, "workspaceUris": [uri]})
            ));
            assert_eq!(
                fixture.verify(workdir.path(), "implement").err(),
                Some(HostSessionError::cwd_mismatch(workdir.path(), uri)),
                "uri: {uri}"
            );
        }
    }

    #[test]
    fn agy_workdir_matches_every_textual_uri_form() {
        let workdir = tempfile::tempdir().unwrap();
        let base = workdir.path().to_string_lossy().replace('\\', "/");
        let unrooted = base.trim_start_matches('/').to_owned();
        let mut forms = vec![
            format!("file:///{unrooted}"),
            format!("file:///{unrooted}/"),
        ];
        if cfg!(windows) {
            forms.push(format!("file:///{}", unrooted.replacen(':', "%3A", 1)));
            forms.push(format!(
                "file:///{}{}",
                unrooted[..1].to_ascii_lowercase(),
                &unrooted[1..]
            ));
            forms.push(workdir.path().to_string_lossy().into_owned());
        }
        for uri in forms {
            let mut fixture = AgyFixture::new(workdir.path());
            fixture.parent[1]["content"] = serde_json::json!(format!(
                "Created the following subagent: {}",
                serde_json::json!({"conversationId": AGY_CHILD, "workspaceUris": [uri]})
            ));
            assert!(
                fixture.verify(workdir.path(), "implement").is_ok(),
                "uri form must match: {uri}"
            );
        }
    }
}
