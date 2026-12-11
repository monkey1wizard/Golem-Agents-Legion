//! The orchestrator session that a preflight receipt binds to its run, how it is written into the
//! receipt, and how it is read back.

use dispatch::host_session::{locate_claude_session, locate_codex, HostKind, HostSessionRef};
use dispatch::host_usage::HostRoots;
use std::path::Path;

/// Orchestrator binding that a preflight receipt records. A bound record names the host
/// session, the window start, and the run identity that `gal usage collect` reads. An
/// unavailable record names the reason no session is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OrchestratorRecord {
    Bound(OrchestratorBinding),
    Unavailable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrchestratorBinding {
    /// Host session reference such as `codex:<session>`.
    pub host_session: String,
    /// Window start as an epoch-second reference that the session verifier reads.
    pub window_started_at: String,
    pub canonical_worktree: String,
    pub plan_scope: String,
}

impl OrchestratorRecord {
    /// Trailing receipt section. It sits after the check table, so the pass or fail
    /// result above it never depends on the binding.
    pub(crate) fn render(&self) -> String {
        match self {
            Self::Bound(binding) => format!(
                "\n## Orchestrator\n\norchestrator: bound\norchestrator_session: {}\norchestrator_window_started_at: {}\norchestrator_worktree: {}\norchestrator_plan_scope: {}\n",
                binding.host_session,
                binding.window_started_at,
                binding.canonical_worktree,
                binding.plan_scope,
            ),
            Self::Unavailable { reason } => format!(
                "\n## Orchestrator\n\norchestrator: unavailable\norchestrator_reason: {}\n",
                reason.replace(['\r', '\n'], " "),
            ),
        }
    }
}

/// Binds the named orchestrator session at preflight time. Only the session the caller names is
/// checked, so preflight never selects a conversation by itself. Every failure becomes an
/// unavailable record with its reason.
///
/// Preflight has no attempt yet, so this runs the session's record check: the record exists, its
/// working directory matches, and it is unambiguous. The attempt-token and tool-use checks wait
/// for the attempt that the orchestrator later launches.
pub(crate) fn bind_orchestrator(
    host: Option<&str>,
    host_session: Option<&str>,
    repo_root: &Path,
    plan_scope: &str,
    started_seconds: u64,
) -> OrchestratorRecord {
    let unavailable = |reason: String| OrchestratorRecord::Unavailable { reason };
    let Some(session) = host_session else {
        return unavailable("no --host-session was given".to_owned());
    };
    let Some(host) = host else {
        return unavailable(
            "no host is pinned, so the host session has no host to verify against".to_owned(),
        );
    };
    let reference = match HostSessionRef::parse(session) {
        Ok(reference) => reference,
        Err(error) => return unavailable(format!("host session `{session}` is invalid: {error}")),
    };
    if reference.host.as_str() != host {
        return unavailable(format!(
            "host session `{session}` is a {} session, but the pinned host is {host}",
            reference.host.as_str()
        ));
    }
    let Some(home) = dirs::home_dir() else {
        return unavailable("the home directory is unknown".to_owned());
    };
    let window_started_at = format!("epoch+{started_seconds}s");
    let located = match reference.host {
        HostKind::Claude => {
            locate_claude_session(&home, repo_root, &reference.reference).map(|_| ())
        }
        HostKind::Codex => locate_codex(
            &HostRoots::from_env(&home).codex_root,
            repo_root,
            &reference.reference,
            &window_started_at,
        )
        .map(|_| ()),
        HostKind::OpenCode | HostKind::Copilot | HostKind::Agy => {
            return unavailable(format!(
                "the {} session is verified at attempt close, not at preflight",
                reference.host.as_str()
            ))
        }
    };
    if let Err(error) = located {
        return unavailable(format!("host session `{session}` did not verify: {error}"));
    }
    OrchestratorRecord::Bound(OrchestratorBinding {
        host_session: session.to_owned(),
        window_started_at,
        canonical_worktree: std::fs::canonicalize(repo_root)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| repo_root.to_string_lossy().into_owned()),
        plan_scope: plan_scope.to_owned(),
    })
}

/// Reads the orchestrator record of the one preflight receipt that names `run_id`. The search
/// covers every plan scope under the pipeline root. A run with no receipt returns `None`.
pub(crate) fn read_orchestrator_record(run_id: &str) -> Result<Option<OrchestratorRecord>, String> {
    let root = Path::new(dispatch::dispatch::PIPELINE_ROOT);
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", root.display())),
    };
    let wanted = format!("run_id: {run_id}");
    let mut matching = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read pipeline entry: {error}"))?;
        let Ok(text) = std::fs::read_to_string(entry.path().join("preflight.receipt.md")) else {
            continue;
        };
        if text.lines().any(|line| line == wanted) {
            matching.push(text);
        }
    }
    match matching.as_slice() {
        [] => Ok(None),
        [text] => Ok(Some(parse_orchestrator_record(text))),
        _ => Err(format!("run `{run_id}` names several preflight receipts")),
    }
}

/// Parses the trailing orchestrator section of a receipt. A receipt written before binding
/// existed, or one with an incomplete section, reads as unavailable with its reason.
pub(crate) fn parse_orchestrator_record(text: &str) -> OrchestratorRecord {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
    };
    match field("orchestrator") {
        Some("bound") => match (
            field("orchestrator_session"),
            field("orchestrator_window_started_at"),
            field("orchestrator_worktree"),
            field("orchestrator_plan_scope"),
        ) {
            (Some(session), Some(started), Some(worktree), Some(scope)) => {
                OrchestratorRecord::Bound(OrchestratorBinding {
                    host_session: session.to_owned(),
                    window_started_at: started.to_owned(),
                    canonical_worktree: worktree.to_owned(),
                    plan_scope: scope.to_owned(),
                })
            }
            _ => OrchestratorRecord::Unavailable {
                reason: "the recorded orchestrator binding is incomplete".to_owned(),
            },
        },
        Some("unavailable") => OrchestratorRecord::Unavailable {
            reason: field("orchestrator_reason")
                .unwrap_or("the recorded reason is missing")
                .to_owned(),
        },
        _ => OrchestratorRecord::Unavailable {
            reason: "the preflight receipt predates orchestrator binding".to_owned(),
        },
    }
}
