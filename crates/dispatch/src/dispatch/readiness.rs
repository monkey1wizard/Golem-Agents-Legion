use super::*;

/// Check if an executable is findable in PATH.
pub fn is_available(name: &str) -> bool {
    resolve_executor_availability(name).permits_attempt()
}

pub(super) fn resolve_executor_availability(name: &str) -> crate::availability::Availability {
    let path = std::env::var("PATH").ok();
    #[cfg(windows)]
    let path_ext = std::env::var("PATHEXT").ok();
    #[cfg(not(windows))]
    let path_ext: Option<String> = None;
    let explicit = if Path::new(name).components().count() > 1 {
        vec![PathBuf::from(name)]
    } else {
        Vec::new()
    };
    let spec = crate::availability::SearchSpec {
        operation: "resolve executor launch path",
        name,
        explicit_paths: &explicit,
        path: path.as_deref(),
        path_ext: path_ext.as_deref(),
        windows: cfg_windows(),
    };
    crate::availability::resolve(&spec)
}

pub(super) fn availability_summary(
    availability: &crate::availability::Availability,
) -> &'static str {
    match availability {
        crate::availability::Availability::Available { .. } => "launch path resolved",
        crate::availability::Availability::Denied { .. } => "launch path access was denied",
        crate::availability::Availability::Unknown { .. } => "launch path could not be resolved",
        crate::availability::Availability::Missing { .. } => "launch path was not found",
    }
}

#[cfg(windows)]
pub(super) fn cfg_windows() -> bool {
    true
}
#[cfg(not(windows))]
pub(super) fn cfg_windows() -> bool {
    false
}

pub fn executor_readiness(executor: &str) -> Readiness {
    let known = matches!(
        executor.to_ascii_lowercase().as_str(),
        "copilot" | "claude" | "codex" | "agy" | "opencode"
    );
    if known && !resolve_executor_availability(executor).permits_attempt() {
        return Readiness::Unknown {
            message: "executor launch path is denied, missing, or could not be resolved"
                .to_string(),
        };
    }
    match executor.to_ascii_lowercase().as_str() {
        "copilot" => {
            let has_token = COPILOT_TOKEN_VARS.iter().any(|name| env_var_present(name));
            let has_local_state = copilot_local_state_exists();
            copilot_readiness_from(has_token, has_local_state)
        }
        "claude" => probe_readiness(
            "claude",
            CLAUDE_TOKEN_VARS,
            ".claude",
            "run `claude` then `/login`, or set ANTHROPIC_API_KEY for headless use",
        ),
        "codex" => {
            // Nested Codex needs more than `where codex` success: when `codex exec`
            // cannot clean up its arg0 temp shim or resolve a PATH alias it emits an
            // access-denied warning and the nested run fails, even though the CLI is
            // on PATH. Probe `codex exec --help` and classify that output.
            let has_token = CODEX_TOKEN_VARS.iter().any(|name| env_var_present(name));
            let has_local_state = home_subdir_exists(".codex");
            codex_readiness_from(has_token, has_local_state, &codex_probe_output())
        }
        "agy" => {
            let has_token = AGY_TOKEN_VARS.iter().any(|name| env_var_present(name));
            let has_agy_dir = home_subdir_exists(".agy");
            let has_gemini_antigravity_dir = home_subdir_exists(".gemini/antigravity-cli");
            agy_readiness_from(has_token, has_agy_dir, has_gemini_antigravity_dir)
        }
        "opencode" => probe_readiness(
            "opencode",
            OPENCODE_TOKEN_VARS,
            ".opencode",
            "run `opencode auth login`, or set OPENCODE_API_KEY for headless use",
        ),
        _ => Readiness::Unknown {
            message: format!(
                "executor '{executor}' has no dedicated readiness probe yet; allowing dispatch"
            ),
        },
    }
}

pub(super) fn env_var_present(name: &str) -> bool {
    std::env::var(name)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

pub(super) fn copilot_local_state_exists() -> bool {
    home_subdir_exists(".copilot")
}

pub(super) fn home_subdir_exists(name: &str) -> bool {
    dirs::home_dir()
        .map(|home| home.join(name).exists())
        .unwrap_or(false)
}

/// Generic per-executor readiness probe (mirrors [`copilot_readiness_from`]):
/// a present auth token env var → `Ready`; a local state dir present but
/// headless auth unconfirmable without a dedicated status command → `Unknown`
/// (allow dispatch); neither → `Unauthenticated` with a fix hint. This gives
/// each executor a distinct fail-fast `Unauthenticated` signal before spawn
/// instead of discovering the failure as a timeout.
pub(super) fn probe_readiness(
    executor: &str,
    token_vars: &[&str],
    state_dir: &str,
    hint: &str,
) -> Readiness {
    if token_vars.iter().any(|name| env_var_present(name)) {
        return Readiness::Ready;
    }
    if home_subdir_exists(state_dir) {
        return Readiness::Unknown {
            message: format!(
                "{executor} has local state under ~/{state_dir} but headless authentication \
                 could not be confirmed without a dedicated status command; allowing dispatch"
            ),
        };
    }
    Readiness::Unauthenticated {
        hint: hint.to_string(),
    }
}

/// `true` when a `codex exec` probe output carries an access-denied signal —
/// an arg0 temp-shim cleanup failure or a PATH-alias resolution denial. These
/// mean the nested executor will fail to launch even though `codex` is on PATH.
pub(super) fn codex_probe_shows_access_denied(probe_output: &str) -> bool {
    let lower = probe_output.to_ascii_lowercase();
    const DENIAL_MARKERS: &[&str] = &[
        "access is denied",
        "permission denied",
        "operation not permitted",
        "os error 5",
    ];
    DENIAL_MARKERS.iter().any(|m| lower.contains(m))
}

/// Codex-specific readiness classifier (pure): an access-denied probe warning
/// (arg0 cleanup / PATH alias) yields a degraded readiness even when a token or
/// local state is present, because the nested executor will fail to launch.
/// Otherwise it falls back to the standard token → `Ready`, local-state →
/// `Unknown` (allow), neither → `Unauthenticated` ladder.
pub(super) fn codex_readiness_from(
    has_token: bool,
    has_local_state: bool,
    probe_output: &str,
) -> Readiness {
    if probe_output.starts_with("probe failed:") {
        return Readiness::Unknown {
            message: "codex readiness probe could not be completed; allowing dispatch".to_string(),
        };
    }
    if codex_probe_shows_access_denied(probe_output) {
        return Readiness::Unknown {
            message: "codex nested-executor readiness DEGRADED: the `codex exec` probe reported an \
                      access-denied warning (arg0 temp-shim cleanup or PATH-alias resolution). The \
                      nested executor may fail to launch even though `codex` is on PATH. Remediation: \
                      ensure the temp directory is writable and PATH resolves the real `codex` binary \
                      (not a restricted alias), or run codex with write approval outside the sandbox"
                .to_string(),
        };
    }
    if has_token {
        return Readiness::Ready;
    }
    if has_local_state {
        return Readiness::Unknown {
            message:
                "codex has local state under ~/.codex but headless authentication could not be \
                      confirmed without a dedicated status command; allowing dispatch"
                    .to_string(),
        };
    }
    Readiness::Unauthenticated {
        hint: "run `codex login`, or set OPENAI_API_KEY for headless use".to_string(),
    }
}

/// Run `codex exec --help` and return the combined stdout+stderr or a failure
/// marker. A failed probe must not be treated as authentication evidence.
pub(super) fn codex_probe_output() -> String {
    bounded_probe("codex", &["exec", "--help"])
        .unwrap_or_else(|error| format!("probe failed: {error}"))
}

pub(super) fn bounded_probe(executable: &str, args: &[&str]) -> Result<String, String> {
    let path = match resolve_executor_availability(executable) {
        crate::availability::Availability::Available { path, .. } => path,
        _ => return Err("executable is not resolvable".into()),
    };
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    bounded_probe_command(build_command(&path, &args), READINESS_PROBE_TIMEOUT)
}

pub(super) fn bounded_probe_command(
    mut command: Command,
    timeout: Duration,
) -> Result<String, String> {
    use std::io::Read;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, termination) =
        spawn_contained(&mut command).map_err(|e| format!("probe launch failed: {e}"))?;
    let mut pipes: Vec<Box<dyn Read + Send>> = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        pipes.push(Box::new(pipe));
    }
    if let Some(pipe) = child.stderr.take() {
        pipes.push(Box::new(pipe));
    }
    let pipe_count = pipes.len();
    let (tx, rx) = mpsc::channel();
    for pipe in pipes {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut pipe = pipe;
            let result = pipe.read_to_end(&mut bytes);
            let _ = tx.send((bytes, result));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| {
            let _ = child.kill();
            format!("probe wait failed: {e}")
        })? {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            None => {
                termination.terminate(child.id());
                let _ = child.kill();
                let _ = child.try_wait();
                return Err("probe timed out".into());
            }
        }
    };
    let mut output = Vec::new();
    let mut drained = 0;
    while drained < pipe_count {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            termination.terminate(child.id());
            return Err("probe pipe drain timed out".into());
        };
        match rx.recv_timeout(remaining) {
            Ok((bytes, Ok(_))) => {
                output.extend(bytes);
                drained += 1;
            }
            Ok((_, Err(e))) => return Err(format!("probe pipe read failed: {e}")),
            Err(_) => {
                termination.terminate(child.id());
                return Err("probe pipe drain timed out".into());
            }
        }
    }
    if !status.success() {
        return Err(format!(
            "probe exited with status {}",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// agy-specific readiness: recognises both `~/.agy/` (Linux/macOS) and
/// `~/.gemini/antigravity-cli/` (Windows OAuth state) as valid local auth.
/// Mirrors `copilot_readiness_from` — pure fn, injected booleans, no real fs.
pub(super) fn agy_readiness_from(
    has_token: bool,
    has_agy_dir: bool,
    has_gemini_antigravity_dir: bool,
) -> Readiness {
    if has_token {
        return Readiness::Ready;
    }
    if has_agy_dir || has_gemini_antigravity_dir {
        return Readiness::Unknown {
            message: "agy has local auth state but headless authentication could not be confirmed \
                      without a dedicated status command; allowing dispatch"
                .to_string(),
        };
    }
    Readiness::Unauthenticated {
        hint: "authenticate the Antigravity/Gemini CLI (`agy auth login`), or set \
               GEMINI_API_KEY for headless use"
            .to_string(),
    }
}

pub(super) fn copilot_readiness_from(has_token: bool, has_local_state: bool) -> Readiness {
    if has_token {
        return Readiness::Ready;
    }

    if has_local_state {
        return Readiness::Unknown {
            message: "copilot has local state under ~/.copilot but headless authentication could not be confirmed without a dedicated status command; allowing dispatch".to_string(),
        };
    }

    Readiness::Unauthenticated {
        hint: "run `copilot login` or set `COPILOT_GITHUB_TOKEN` / `GH_TOKEN` for headless use"
            .to_string(),
    }
}

/// Build a [`Command`] for `executor`, resolving Windows script shims that
/// `CreateProcess` cannot launch directly.
///
/// On Windows, an executor installed as a `.cmd`/`.bat`/`.ps1` shim (e.g.
/// npm's `codex.cmd`) cannot be spawned by `Command::new("codex")`, because
/// `CreateProcess` only appends `.exe` when no extension is given. This caused
/// `spawn failed: program not found` even though `where codex` succeeded.
///
/// This helper resolves the full path (preferring `.exe`, then `.cmd`/`.bat`,
/// then `.ps1`) and wraps shim scripts through their interpreter so stdin is
/// still piped through to the underlying tool. On non-Windows it is a direct
/// `Command::new(executor)`.
/// Converts a Windows verbatim path text to its plain absolute form.
/// `\\?\C:\x` becomes `C:\x`, `\\?\UNC\srv\share` becomes `\\srv\share`, other text is unchanged.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn plain_windows_path_text(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_string();
        }
    }
    text.to_string()
}
