use super::*;

pub(super) fn session_evidence_failure_token(
    error: &executors::SessionEvidenceError,
) -> &'static str {
    use executors::SessionEvidenceError as Error;
    match error {
        Error::MissingTerminalObject => "session-evidence-missing-terminal",
        Error::DuplicateTerminalObject => "session-evidence-duplicate-terminal",
        Error::MalformedJson => "session-evidence-malformed-json",
        Error::MissingField(_) => "session-evidence-missing-field",
        Error::InvalidField(_) => "session-evidence-invalid-field",
        Error::MismatchedSession => "session-evidence-mismatched-session",
        Error::Truncated => "session-evidence-truncated",
        Error::Oversized => "session-evidence-oversized",
    }
}

pub(super) fn apply_session_evidence_failure(
    result: &mut crate::dispatch::DispatchResult,
    reason: &mut Option<String>,
    token: &str,
) {
    if !matches!(
        result.terminal_state,
        TerminalState::Timeout | TerminalState::TimeoutNoOutput | TerminalState::TimeoutMidrun
    ) {
        result.terminal_state = TerminalState::DisconnectedPartial;
    }
    append_post_reason(reason, token);
    if !result.stderr.is_empty() {
        result.stderr.push('\n');
    }
    result.stderr.push_str(token);
}

/// `true` when `effort` is a non-empty argv-safe token: every char is in
/// `[A-Za-z0-9._-]`. This is the syntactic contract enforced before an `effort`
/// value is embedded in any native flag (notably the Codex `-c` TOML override),
/// so a value can never carry a quote/whitespace/control char that would break it.
pub(super) fn is_valid_effort(effort: &str) -> bool {
    !effort.is_empty()
        && effort
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub(super) fn resolve_launch_availability(executor: &str) -> crate::availability::Availability {
    let path = std::env::var("PATH").ok();
    #[cfg(windows)]
    let path_ext = std::env::var("PATHEXT").ok();
    #[cfg(not(windows))]
    let path_ext: Option<String> = None;
    let explicit = if Path::new(executor).components().count() > 1 {
        vec![PathBuf::from(executor)]
    } else {
        Vec::new()
    };
    crate::availability::resolve(&crate::availability::SearchSpec {
        operation: "resolve dispatch launch path",
        name: executor,
        explicit_paths: &explicit,
        path: path.as_deref(),
        path_ext: path_ext.as_deref(),
        windows: cfg!(windows),
    })
}

/// The Copilot CLI's host MCP config path: `~/.copilot/mcp-config.json`. `None`
/// when the home directory cannot be resolved.
pub(super) fn copilot_mcp_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".copilot").join("mcp-config.json"))
}

/// Resolve the Copilot MCP server names to disable, from the Copilot CLI's own host
/// config (the set Copilot actually loads). Returns `(names, warning)`:
/// - path `None` or file missing → `(empty, None)` — a valid, expected state.
/// - file present but unreadable or not valid JSON → `(empty, Some(warning))` —
///   never silent.
/// - valid JSON → sorted top-level `mcpServers` keys (empty if the key is absent).
///
/// No owner-local server name is ever hardcoded; the list is entirely host-derived.
/// Names are sorted so the resulting argv is deterministic.
pub(super) fn copilot_mcp_disable_names(path: Option<PathBuf>) -> (Vec<String>, Option<String>) {
    let Some(path) = path else {
        return (Vec::new(), None);
    };
    if !path.exists() {
        return (Vec::new(), None);
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            return (
                Vec::new(),
                Some(format!(
                    "copilot mcp config at {} is unreadable ({e}); no MCP servers disabled",
                    path.display()
                )),
            );
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            return (
                Vec::new(),
                Some(format!(
                    "copilot mcp config at {} is not valid JSON ({e}); no MCP servers disabled",
                    path.display()
                )),
            );
        }
    };
    let mut names: Vec<String> = value
        .get("mcpServers")
        .and_then(|v| v.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    (names, None)
}

/// Compose the local `SpawnConfig` for `entry` — the route-to-spawn seam. Pure: builds
/// executor args via the adapter and the log dir path, but performs no I/O and no spawn.
/// `mcp_disable` is the caller-resolved list of MCP server names to disable (host-derived
/// for copilot, empty for every other executor). `entry.timeout_secs`, when set, overrides
/// `args.timeout_secs` (the incoming CLI/dispatch-script default); absent, the incoming
/// value passes through unchanged. A route with `is_remote()` true takes a separate
/// remote-composition path.
pub fn build_local_spawn_config(
    entry: &RouteEntry,
    args: &DispatchArgs,
    spec: &str,
    mcp_disable: &[String],
) -> SpawnConfig {
    let executor_name = &entry.executor;
    let model = &entry.model;

    let (executor_args, stdin_spec) = match executors::get_adapter(executor_name) {
        Some(adapter) => {
            let input = executors::AdapterInvocationInput {
                model,
                workdir: &args.workdir,
                spec,
                effort: entry.effort.as_deref(),
                mcp_disable_servers: mcp_disable,
                timeout_secs: Some(entry.timeout_secs.unwrap_or(args.timeout_secs)),
            };
            let inv = if executor_name == "agy" {
                adapter.build_v2_invocation(&input, None)
            } else {
                adapter.build_invocation(&input)
            };
            let stdin = match inv.delivery {
                SpecDelivery::Stdin => spec.to_string(),
                SpecDelivery::CliFlag(_) => String::new(),
            };
            (inv.args, stdin)
        }
        None => (vec![], spec.to_string()),
    };

    SpawnConfig {
        executor: executor_name.clone(),
        executor_args,
        spec: stdin_spec,
        workdir: args.workdir.clone(),
        timeout_secs: entry.timeout_secs.unwrap_or(args.timeout_secs),
        task_id: args.task.clone(),
        phase: args.phase.as_str().to_string(),
        actual_model: model.clone(),
        log_dir: args
            .log_dir_override
            .clone()
            .unwrap_or_else(|| SpawnConfig::default_log_dir(&args.workdir)),
        receipt_path: args.receipt_path.clone(),
        contract_provenance: args.contract_provenance.clone(),
    }
}

/// Read the control-node's current git HEAD (full SHA) in `workdir`. `None` on any failure
/// (not a git repo, `git` unavailable, etc.) — the caller treats that as guard-unusable.
pub(super) fn local_git_head(workdir: &std::path::Path) -> Option<String> {
    std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(workdir)
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                let head = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if head.is_empty() {
                    None
                } else {
                    Some(head)
                }
            } else {
                None
            }
        })
}

#[cfg(test)]
pub(super) fn sync_log_postprocessing(
    log_path: &std::path::Path,
    result: &crate::dispatch::DispatchResult,
) {
    sync_log_postprocessing_with_session(log_path, result, result.session_id.as_deref());
}

pub(super) fn sync_log_postprocessing_with_session(
    log_path: &std::path::Path,
    result: &crate::dispatch::DispatchResult,
    session_id: Option<&str>,
) {
    let Ok(content) = std::fs::read_to_string(log_path) else {
        return;
    };
    let mut changed = false;
    let mut updated = String::with_capacity(content.len());
    for line in content.lines() {
        if line.starts_with("terminal_state:") {
            updated.push_str(&format!("terminal_state:  {}", result.terminal_state));
            changed = true;
        } else if line.starts_with("session_id:") {
            updated.push_str(&format!(
                "session_id:      {}",
                session_id.unwrap_or("none")
            ));
            changed = true;
        } else if line == "---STDERR---" {
            updated.push_str(line);
            updated.push('\n');
            updated.push_str(&result.stderr);
            if !result.stderr.ends_with('\n') {
                updated.push('\n');
            }
            changed = true;
            break;
        } else {
            updated.push_str(line);
        }
        updated.push('\n');
    }
    if changed {
        let _ = std::fs::write(log_path, updated);
    }
}
