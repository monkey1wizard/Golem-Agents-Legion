use super::*;

/// True when the latest implement attempt is a host `no-writeback` attempt that the committed
/// task witness accepts, the same rule `gal pipeline-converge-check` applies.
pub(super) fn convergence_accepts_host_no_writeback(
    repo: &Path,
    prompt_path: &Path,
    prompt: &str,
    task: &str,
    scan: &crate::commands::run_state::attempt_log::ScanOutcome,
    attempts: &[pipeline::attempt_evidence::AttemptEvidence],
) -> bool {
    let Some((latest, prior)) = attempts.split_last() else {
        return false;
    };
    pipeline::converge_phase::is_host_attempt(latest)
        && latest.headers.get("terminal_state").map(String::as_str) == Some("no-writeback")
        && crate::commands::converge_check::host_committed_no_writeback_witness(
            repo,
            prompt_path,
            prompt,
            task,
            scan,
            latest,
            prior,
            |_| true,
        )
}

pub(super) fn convergence(prompt_path: &Path, prompt: &str, repo: &Path, task: &str) -> bool {
    if matches!(
        crate::commands::documentation_verification::verified_task(repo, prompt_path, prompt, task),
        Some(Err(_))
    ) {
        return false;
    }
    let surface = check_three_surface_and_task(task, prompt_path, prompt, repo);
    let commit = check_task_commit(task, prompt, repo);
    let cursor = check_cursor_cleared(task, prompt);
    if [surface.state, commit.state, cursor.state]
        .iter()
        .any(|s| *s != CheckState::Pass)
    {
        return false;
    }
    let dir = match resolve_log_dir_override(repo, Some(prompt_path), Some(task)) {
        Ok(Some(dir)) => dir,
        Ok(None) | Err(_) => return false,
    };
    let scan = scan_plan_log_dir(&dir, task);
    if scan.directory_unreadable.is_some() || !scan.malformed_files.is_empty() {
        return false;
    }
    let recovered = match crate::commands::implementation_recovery::read_recovery(
        repo,
        prompt_path,
        prompt,
        task,
    ) {
        Ok(recovered) => recovered.is_some(),
        Err(_) => return false,
    };
    dispatch_phases_for(prompt_path, prompt, task)
        .iter()
        .all(|phase| {
            if *phase == "implement" && recovered {
                return true;
            }
            if *phase == "test" && !scan.attempts_by_phase.contains_key("test") {
                return crate::commands::converge_check::test_without_dispatch(
                    repo,
                    prompt_path,
                    prompt,
                    task,
                )
                .state
                    == CheckState::Pass;
            }
            scan.attempts_by_phase
                .get(*phase)
                .map_or(false, |attempts| {
                    let verdict = if recovered && matches!(*phase, "test" | "audit") {
                        pipeline::converge_phase::recovered_verification_verdict(phase, attempts)
                    } else {
                        let accept_no_writeback = *phase == "implement"
                            && convergence_accepts_host_no_writeback(
                                repo,
                                prompt_path,
                                prompt,
                                task,
                                &scan,
                                attempts,
                            );
                        classify_phase(attempts, true, accept_no_writeback)
                    };
                    matches!(
                        verdict,
                        PhaseVerdict::Outcome(
                            PhaseOutcome::DispatchOffload | PhaseOutcome::RecoveredInConversation
                        )
                    )
                })
        })
}

/// A routed attempt must name an executor other than `host-subagent`. The log
/// header parser drops empty header values, so a present executor is never empty.
pub(super) fn has_routed_executor(headers: &BTreeMap<String, String>) -> bool {
    headers
        .get("executor")
        .is_some_and(|executor| executor != "host-subagent")
}

pub(super) fn has_valid_route_digest(headers: &BTreeMap<String, String>) -> bool {
    headers.get("route_digest").is_some_and(|digest| {
        let Some(hex) = digest.strip_prefix("sha256:") else {
            return false;
        };
        hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

pub(super) fn coordinator_route_binding(scope: &Path) -> Option<(String, String, String)> {
    let state: Value =
        serde_json::from_slice(&std::fs::read(scope.join("coordinator.json")).ok()?).ok()?;
    let attempt = state.get("active_attempt").filter(|value| !value.is_null());
    let task = attempt
        .and_then(|value| value.get("task_id"))
        .or_else(|| state.get("task_id"))?
        .as_str()?
        .to_owned();
    let phase = attempt
        .and_then(|value| value.get("phase"))
        .or_else(|| state.get("phase"))?
        .as_str()?
        .to_owned();
    if let Some(digest) = attempt
        .and_then(|value| value.pointer("/route_binding/digest"))
        .and_then(Value::as_str)
    {
        if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Some((task, phase, format!("sha256:{digest}")));
        }
    }
    let evidence = state.get("last_verified_evidence")?.as_str()?;
    let digest = evidence.split("route_digest=").nth(1)?.split(';').next()?;
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| (task, phase, digest.to_owned()))
}

pub(super) fn attempt_matches_pin(
    headers: &BTreeMap<String, String>,
    _phase: dispatch::stage::Phase,
    pin: Option<&pipeline::preflight_pin::PreflightPin>,
) -> bool {
    let routed = !headers.contains_key("host") && has_routed_executor(headers);
    if headers.contains_key("route_digest") && !has_valid_route_digest(headers) {
        return false;
    }
    let pinned_host_attempt = pin.and_then(|pin| pin.host.as_deref()).is_some_and(|host| {
        headers.get("executor").map(String::as_str) == Some("host-subagent")
            && headers.get("host").map(String::as_str) == Some(host)
    });
    routed || pinned_host_attempt
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct HostDispatchIssue {
    pub(super) task: String,
    pub(super) phase: String,
    pub(super) reason: HostDispatchReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum HostDispatchReason {
    ExecutorMismatch,
    ModeMismatch,
    NotCompleted,
    NoWritebackWithoutWitness,
    InvalidImplementationRecovery,
    MalformedLog,
    UnreadableLogDirectory,
    UnexpectedDispatchScope,
    RequiredAttemptMissing,
    EvidenceChainInvalid,
    LegacyExpectedOnly,
}

impl HostDispatchReason {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::ExecutorMismatch => "executor-mismatch",
            Self::ModeMismatch => "mode-mismatch",
            Self::NotCompleted => "not-completed",
            Self::NoWritebackWithoutWitness => "no-writeback-without-witness",
            Self::InvalidImplementationRecovery => "invalid-implementation-recovery",
            Self::MalformedLog => "malformed-log",
            Self::UnreadableLogDirectory => "unreadable-log-directory",
            Self::UnexpectedDispatchScope => "unexpected-dispatch-scope",
            Self::RequiredAttemptMissing => "required-attempt-missing",
            Self::EvidenceChainInvalid => "evidence-chain-invalid",
            Self::LegacyExpectedOnly => "legacy-expected-only",
        }
    }
}

/// Every dispatch phase, longest name first so a hyphenated phase is matched
/// as a whole before any phase whose name it contains.
pub(super) fn dispatch_phase_names_longest_first() -> Vec<&'static str> {
    use dispatch::stage::Phase;
    let mut names: Vec<&'static str> = [
        Phase::Implement,
        Phase::Test,
        Phase::Audit,
        Phase::Investigate,
        Phase::FinalizeReview,
    ]
    .into_iter()
    .map(Phase::as_str)
    .collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    names
}

/// The dispatch phase a log file name carries as a whole `-phase-` token, or
/// `unknown` when the name carries none.
pub(super) fn log_file_phase(file: &str) -> &'static str {
    dispatch_phase_names_longest_first()
        .into_iter()
        .find(|phase| {
            file.contains(&format!("-{phase}-")) || file.ends_with(&format!("-{phase}.log"))
        })
        .unwrap_or("unknown")
}

/// A phase name read from a log keeps its value in the issue line. A byte that
/// cannot stand in one issue token is percent-encoded, so the line grammar
/// holds and the read name stays recoverable. An empty name establishes no
/// phase and is attributed as `unknown`.
pub(super) fn attributable_phase(name: &str) -> String {
    if name.is_empty() {
        return "unknown".to_string();
    }
    let mut token = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            token.push(char::from(byte));
        } else {
            token.push_str(&format!("%{byte:02X}"));
        }
    }
    token
}

/// Order issues by task, phase, then reason text, and drop exact repeats.
pub(super) fn sort_host_issues(issues: &mut Vec<HostDispatchIssue>) {
    issues.sort_by(|left, right| {
        (&left.task, &left.phase, left.reason.as_str()).cmp(&(
            &right.task,
            &right.phase,
            right.reason.as_str(),
        ))
    });
    issues.dedup();
}

pub(super) fn test_degrade_reason<'a>(
    attempts: &'a [pipeline::attempt_evidence::AttemptEvidence],
    task: &str,
    dir: &Path,
    pin: Option<&pipeline::preflight_pin::PreflightPin>,
) -> Option<&'a str> {
    let pin = pin?;
    if pin.dispatch_mode != pipeline::preflight_pin::DispatchMode::Routed || attempts.len() < 2 {
        return None;
    }
    let host = &attempts.last()?.headers;
    let prior = &attempts[attempts.len() - 2].headers;
    let reason = prior.get("terminal_state")?.as_str();
    if !matches!(reason, "timeout-midrun" | "workdir-changed")
        || !has_routed_executor(prior)
        || prior.contains_key("host")
        || host.get("executor")?.as_str() != "host-subagent"
        || host.get("host")?.as_str() != pin.host.as_deref()?
        || host.get("terminal_state")?.as_str() != "completed"
    {
        return None;
    }
    if attempts
        .iter()
        .filter(|a| a.headers.get("executor").map(String::as_str) == Some("host-subagent"))
        .count()
        != 1
    {
        return None;
    }
    for key in ["task_id", "phase", "git_head"] {
        if prior.get(key).is_none_or(|v| v.is_empty()) || prior.get(key) != host.get(key) {
            return None;
        }
    }
    if prior.get("task_id")?.as_str() != task
        || prior.get("phase")?.as_str() != "test"
        || prior.get("attempt_id").is_none_or(|v| v.is_empty())
        || host.get("attempt_id").is_none_or(|v| v.is_empty())
        || prior.get("attempt_id") == host.get("attempt_id")
    {
        return None;
    }
    let receipt = std::fs::read_to_string(dir.join(format!("{task}-test.receipt.md"))).ok()?;
    if !host_verification_independence(&receipt) {
        return None;
    }
    Some(reason)
}

/// Newest required provider obligation of one scope and phase, taken from the
/// verified evidence chains.
#[derive(Debug, Clone)]
pub(super) struct RequiredAttempt {
    pub(super) attempt_id: String,
    mode: String,
    host_identity: Option<String>,
    route_sha256: Option<String>,
    recorded_at: u64,
}

impl RequiredAttempt {
    /// True when the log that carries the attempt id agrees with the published
    /// disposition. A host obligation matches on mode, executor and host identity.
    /// A routed obligation matches on mode and, where both name one, on the route
    /// digest. A host log is never compared on a route digest.
    pub(super) fn matches_log(&self, headers: &BTreeMap<String, String>) -> bool {
        let host_log = headers.get("executor").map(String::as_str) == Some("host-subagent");
        match self.mode.as_str() {
            "host-subagent" => {
                host_log
                    && self.host_identity.as_deref().is_none_or(|published| {
                        headers
                            .get("host")
                            .is_none_or(|logged| logged.as_str() == published)
                    })
            }
            "routed" => {
                !host_log
                    && !headers.contains_key("host")
                    && match (&self.route_sha256, headers.get("route_digest")) {
                        (Some(published), Some(logged)) => published == logged,
                        _ => true,
                    }
            }
            _ => false,
        }
    }
}

/// Facts that decide whether a v1-only announcement of an attempt is legacy evidence
/// of a run that upgraded in the middle.
#[derive(Debug, Default)]
pub(super) struct LegacyAllowance {
    /// Attempt ids announced by a v1 expected record.
    pub(super) announced: std::collections::BTreeSet<String>,
    /// Whole second of the earliest v2 publication of the plan evidence.
    pub(super) first_v2_secs: Option<u64>,
    /// Scopes and phases whose chain holds a valid documentation checkpoint and no
    /// model obligation.
    documented: std::collections::BTreeSet<(String, String)>,
    /// True when the plan evidence holds no v2 publication at all and the pinned run
    /// was created before the v2 rule landed. Such a run never had a chance to
    /// publish v2 evidence, so its attempts are legacy evidence as a whole.
    pre_v2_pin: bool,
}

/// Committer time, in whole epoch seconds, of commit 6652481fd, which made the
/// handback refuse v1-only attempts of a pinned run. A run pinned before this time
/// ran on a binary without the v2 rule. It was found in the Git history with
/// `git log -S LegacyExpectedOnly` and is 2026-11-18T19:44:01+08:00.
pub(super) const V2_RULE_LANDED_EPOCH_SECS: u64 = 1_795_002_241;

/// The epoch seconds that a run id of the form `<epoch seconds>-<process id>` carries.
/// Any other form, a zero part, or a time outside a plausible range is unreadable, so
/// the caller treats the run as not predating the v2 rule.
pub(super) fn run_id_epoch_secs(run_id: &str) -> Option<u64> {
    let (secs, process) = run_id.split_once('-')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(secs) || !digits(process) || process.parse::<u64>().ok()? == 0 {
        return None;
    }
    let secs: u64 = secs.parse().ok()?;
    // comment-lint-allow C3: the dates name the bounds of the range, not a change history.
    // 2020-01-01 to 2100-01-01 covers every real run and rejects stray numbers.
    (1_577_836_800..4_102_444_800)
        .contains(&secs)
        .then_some(secs)
}

/// True when the pinned run was created before the v2 rule landed.
pub(super) fn pin_predates_v2_rule(run_id: &str) -> bool {
    run_id_epoch_secs(run_id).is_some_and(|created| created < V2_RULE_LANDED_EPOCH_SECS)
}

impl LegacyAllowance {
    /// True when the attempt started before the first v2 publication, or belongs to a
    /// documentation phase that needs no model obligation. An unreadable start time
    /// is never grandfathered.
    pub(super) fn grandfathers(
        &self,
        task: &str,
        phase: &str,
        headers: &BTreeMap<String, String>,
    ) -> bool {
        if self
            .documented
            .contains(&(task.to_owned(), phase.to_owned()))
        {
            return true;
        }
        let started = headers
            .get("timestamp_start")
            .and_then(|value| dispatch::host_session::epoch_seconds(value).ok());
        match self.first_v2_secs {
            Some(first) => matches!(started, Some(start) if start < first),
            // No v2 publication exists. Only a run pinned before the v2 rule landed is
            // legacy, and only an attempt that started before that time with a
            // readable start. Any other run stays refused.
            None => {
                self.pre_v2_pin
                    && matches!(started, Some(start) if start < V2_RULE_LANDED_EPOCH_SECS)
            }
        }
    }
}

pub(super) type RequiredAttempts = BTreeMap<(String, String), RequiredAttempt>;

/// Reads the verified required evidence of the plan and returns the newest required
/// provider obligation of every scope and phase. Unreadable or inconsistent evidence
/// becomes an issue and never an empty answer. An unreadable store location means no
/// evidence was ever published.
pub(super) fn required_attempts(
    prompt_path: &Path,
    repo: &Path,
    pin: Option<&pipeline::preflight_pin::PreflightPin>,
) -> (RequiredAttempts, Vec<HostDispatchIssue>, LegacyAllowance) {
    use crate::commands::usage_capture as capture;
    let mut issues = Vec::new();
    let mut required = RequiredAttempts::new();
    let mut legacy = LegacyAllowance::default();
    let invalid = |issues: &mut Vec<HostDispatchIssue>, task: &str, phase: &str| {
        issues.push(host_issue(
            task,
            phase,
            HostDispatchReason::EvidenceChainInvalid,
        ));
    };
    let Ok(common_dir) = pipeline::support::git_dir::git_common_dir_in(repo) else {
        return (required, issues, legacy);
    };
    let Ok(store) = pipeline::report::EvidenceStore::open(&common_dir) else {
        return (required, issues, legacy);
    };
    let Ok(prompt) = std::fs::canonicalize(prompt_path) else {
        return (required, issues, legacy);
    };
    let Ok(plan_scope) = crate::commands::run_state::plan_input::resolve_scope(&prompt) else {
        return (required, issues, legacy);
    };
    let worktree = capture::evidence_path_text(
        &std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf()),
    );
    let prompt_text = capture::evidence_path_text(&prompt);
    let fixed = capture::plan_evidence_run_id(&common_dir, Path::new(&worktree), &prompt);
    let mut runs = vec![fixed.clone()];
    match capture::read_pin_bindings(&store, &fixed, &worktree, &prompt_text, &plan_scope) {
        Ok(bound) => runs.extend(bound),
        Err(_) => invalid(&mut issues, "unknown", "unknown"),
    }
    if let Some(pin) = pin {
        runs.push(pin.run_id.clone());
    }
    runs.sort();
    runs.dedup();
    for run in runs {
        match capture::legacy_expected_attempts(&store, &run) {
            Ok(found) => legacy.announced.extend(found),
            Err(_) => invalid(&mut issues, "unknown", "unknown"),
        }
        let chains =
            match capture::read_plan_chains(&store, &run, &worktree, &prompt_text, &plan_scope) {
                Ok(chains) => chains,
                Err(_) => {
                    invalid(&mut issues, "unknown", "unknown");
                    continue;
                }
            };
        for ((scope_id, phase), events) in &chains {
            let mut valid_checkpoint = false;
            for event in events {
                let first_secs = event.recorded_at_unix_ms / 1000;
                legacy.first_v2_secs = Some(
                    legacy
                        .first_v2_secs
                        .map_or(first_secs, |known| known.min(first_secs)),
                );
                let content = &event.content;
                if content["kind"] != "documentation_checkpoint" {
                    continue;
                }
                let reference = &content["accepted_evidence_ref"];
                let accepted = reference["run_id"]
                    .as_str()
                    .zip(reference["event_id"].as_str());
                let valid = accepted.is_some_and(|(run_id, event_id)| {
                    store.read(run_id, event_id).is_ok_and(|record| {
                        record.source_kind == "documentation-accepted"
                            && record.task_id.as_deref() == Some(scope_id.as_str())
                            && reference["sha256"].as_str() == Some(record.content_hash.as_str())
                    })
                });
                if !valid {
                    invalid(&mut issues, scope_id, phase);
                } else {
                    valid_checkpoint = true;
                }
            }
            let Some((expected, disposition)) = capture::latest_required(events) else {
                if valid_checkpoint {
                    legacy.documented.insert((scope_id.clone(), phase.clone()));
                }
                continue;
            };
            let Some(disposition) = disposition else {
                issues.push(host_issue(
                    scope_id,
                    phase,
                    HostDispatchReason::RequiredAttemptMissing,
                ));
                continue;
            };
            let candidate = RequiredAttempt {
                attempt_id: expected.attempt_id.clone().unwrap_or_default(),
                mode: disposition.content["resolved_mode"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                host_identity: expected.content["host_identity"]
                    .as_str()
                    .map(str::to_owned),
                route_sha256: disposition.content["route_sha256"]
                    .as_str()
                    .map(str::to_owned),
                recorded_at: expected.recorded_at_unix_ms,
            };
            let slot = required.entry((scope_id.clone(), phase.clone()));
            match slot {
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    vacant.insert(candidate);
                }
                std::collections::btree_map::Entry::Occupied(mut occupied) => {
                    if candidate.recorded_at >= occupied.get().recorded_at {
                        occupied.insert(candidate);
                    }
                }
            }
        }
    }
    if legacy.first_v2_secs.is_none() {
        legacy.pre_v2_pin = pin.is_some_and(|pin| pin_predates_v2_rule(&pin.run_id));
    }
    (required, issues, legacy)
}

/// Scope names a handback judges: declared tasks, the finalize-review lifecycle
/// scope when it exists or carries evidence, and every scope with required evidence.
pub(super) fn declared_scope_names(
    prompt: &str,
    scope: &Path,
    required: &RequiredAttempts,
) -> std::collections::BTreeSet<String> {
    let mut names: std::collections::BTreeSet<String> = checked_task_ids(prompt);
    names.extend(pipeline::receipt::task_checkbox_projection(prompt).unchecked);
    names.extend(required.keys().map(|(scope_id, _)| scope_id.clone()));
    if scope
        .join(dispatch::stage::Phase::FinalizeReview.as_str())
        .is_dir()
    {
        names.insert(dispatch::stage::Phase::FinalizeReview.as_str().to_owned());
    }
    names
}

/// True when a directory holds a formal dispatch log, a GAL log header or a host
/// attempt manifest directory. A plain auxiliary log carries none of them.
pub(super) fn auxiliary_dispatch_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if name == "host-attempts" {
                return true;
            }
            continue;
        }
        if !name.ends_with(".log") {
            continue;
        }
        let mut parts = name.split('-');
        let numbered = (0..3).all(|_| {
            parts
                .next()
                .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        });
        if numbered && log_file_phase(&name) != "unknown" {
            return true;
        }
        if let Ok(bytes) = std::fs::read(entry.path()) {
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
            if head.contains("--- GAL DISPATCH ---")
                || (head.lines().any(|line| line.starts_with("attempt_id:"))
                    && head.lines().any(|line| line.starts_with("executor:")))
            {
                return true;
            }
        }
    }
    false
}

/// Resolves the judged scope directories under the plan log root. A linked, escaping or
/// non-directory scope path is an issue. A directory that is not a declared scope is
/// ignored unless it carries dispatch markers.
pub(super) fn declared_scope_dirs(
    scope: &Path,
    declared: &std::collections::BTreeSet<String>,
    issues: &mut Vec<HostDispatchIssue>,
) -> Result<Vec<(String, PathBuf)>, HostDispatchIssue> {
    let unreadable =
        |name: &str| host_issue(name, "unknown", HostDispatchReason::UnreadableLogDirectory);
    match std::fs::symlink_metadata(scope) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(unreadable("unknown"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(unreadable("unknown")),
    }
    let canonical_scope = std::fs::canonicalize(scope).ok();
    let mut dirs = Vec::new();
    for name in declared {
        let component_ok = !name.is_empty()
            && !name.bytes().all(|b| b == b'.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !component_ok {
            issues.push(unreadable(name));
            continue;
        }
        let path = scope.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                let escaped = canonical_scope.as_ref().is_none_or(|root| {
                    std::fs::canonicalize(&path).is_ok_and(|real| {
                        !crate::commands::usage_capture::evidence_path_text(&real)
                            .eq_ignore_ascii_case(
                                &crate::commands::usage_capture::evidence_path_text(
                                    &root.join(name),
                                ),
                            )
                    })
                });
                if meta.file_type().is_symlink() || !meta.is_dir() || escaped {
                    issues.push(unreadable(name));
                    continue;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                issues.push(unreadable(name));
                continue;
            }
        }
        dirs.push((name.clone(), path));
    }
    if let Ok(entries) = std::fs::read_dir(scope) {
        for entry in entries {
            let Ok(entry) = entry else {
                issues.push(unreadable("unknown"));
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                issues.push(unreadable(&name));
                continue;
            };
            if kind.is_dir()
                && !declared.contains(&name)
                && auxiliary_dispatch_marker(&entry.path())
            {
                issues.push(host_issue(
                    &name,
                    "unknown",
                    HostDispatchReason::UnexpectedDispatchScope,
                ));
            }
        }
    }
    Ok(dirs)
}

pub(super) fn attempt_pin(
    headers: &BTreeMap<String, String>,
    current: Option<&pipeline::preflight_pin::PreflightPin>,
    history: &[crate::commands::usage_capture::PinHistory],
) -> Option<pipeline::preflight_pin::PreflightPin> {
    if history.is_empty() {
        return current.cloned();
    }
    let start = dispatch::host_session::epoch_seconds(headers.get("timestamp_start")?).ok()?;
    if let Some(record) = history
        .iter()
        .find(|record| record.effective_from_unix <= start && start < record.effective_until_unix)
    {
        return Some(pipeline::preflight_pin::PreflightPin {
            host: (record.host != "none").then(|| record.host.clone()),
            dispatch_mode: if record.dispatch_mode == "routed" {
                pipeline::preflight_pin::DispatchMode::Routed
            } else {
                pipeline::preflight_pin::DispatchMode::HostSubagent
            },
            run_id: record.run_id.clone(),
        });
    }
    current.cloned()
}

pub(super) fn load_attempt_pin_history(
    prompt_path: &Path,
    repo: &Path,
    pin: &pipeline::preflight_pin::PreflightPin,
) -> Result<Vec<crate::commands::usage_capture::PinHistory>, String> {
    use crate::commands::usage_capture as capture;
    let Ok(common) = pipeline::support::git_dir::git_common_dir_in(repo) else {
        return Ok(Vec::new());
    };
    let worktree = std::fs::canonicalize(repo).map_err(|e| e.to_string())?;
    let prompt = std::fs::canonicalize(prompt_path).map_err(|e| e.to_string())?;
    let scope = crate::commands::run_state::plan_input::resolve_scope(&prompt)?;
    let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
    capture::read_pin_history(
        &store,
        &capture::plan_evidence_run_id(&common, &worktree, &prompt),
        &capture::evidence_path_text(&worktree),
        &capture::evidence_path_text(&prompt),
        &scope,
        &pin.run_id,
    )
}
