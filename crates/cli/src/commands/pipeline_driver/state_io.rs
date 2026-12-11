use super::*;

pub(super) fn digest(bytes: &[u8]) -> String {
    pipeline::usage::digest_bytes(bytes)
}
pub(super) fn fail(message: impl AsRef<str>) -> ExitCode {
    eprintln!("gal pipeline: {}", message.as_ref());
    ExitCode::Error
}

/// Reconcile an existing attempt before the entry path can consume a grant or
/// start any later work. Unknown ownership is deliberately read-only.
pub(super) fn reconcile_attempt(
    root: &Path,
    coordinator_path: &Path,
    state: &mut CoordinatorState,
    holds_custody: bool,
) -> Option<ExitCode> {
    if state.has_pending_host_checkpoint() {
        println!("{}", state.bounded_status());
        return Some(ExitCode::Success);
    }
    let attempt = state.active_attempt.clone()?;
    let (verdict, observed_pid, observed_birth) = match attempt.process_id {
        Some(pid) => {
            let birth = dispatch::dispatch::process_birth_identity(pid);
            match birth {
                Some(identity) if Some(identity.clone()) == attempt.process_birth => {
                    (AttemptOwnership::Live, Some(pid), Some(identity))
                }
                Some(_) => (AttemptOwnership::Unknown, Some(pid), birth),
                None if process_is_running(pid) => (AttemptOwnership::Unknown, Some(pid), None),
                None => (AttemptOwnership::Dead, Some(pid), None),
            }
        }
        None => (AttemptOwnership::Unknown, None, None),
    };
    let mut candidate = state.clone();
    let ownership = match candidate.recover_owner(OwnerObservation {
        verdict,
        observed_pid,
        observed_birth,
    }) {
        Ok(value) => value,
        Err(error) => return Some(fail(format!("attempt recovery failed: {error}"))),
    };
    match ownership {
        AttemptOwnership::Unknown => Some(fail(
            "attempt-owner-unknown: refusing kill, reclaim, or redispatch",
        )),
        AttemptOwnership::Live => {
            if let Err(error) = atomic_write(
                coordinator_path,
                &serde_json::to_vec_pretty(&candidate).unwrap_or_default(),
            ) {
                return Some(fail(format!(
                    "attempt wait transition persistence failed: {error}"
                )));
            }
            *state = candidate;
            println!(
                "gal pipeline: attempt={} ownership=live action=wait",
                attempt.attempt_id
            );
            Some(ExitCode::Success)
        }
        AttemptOwnership::Dead => {
            let terminal = find_terminal_attempt_log(root, &attempt.attempt_id);
            let completed = terminal.as_ref().is_some_and(|(_, log)| {
                log.lines().any(|line| {
                    line.strip_prefix("terminal_state:")
                        .is_some_and(|value| value.trim() == "completed")
                })
            });
            let has_record = attempt_has_record(
                coordinator_path,
                &state.task_id,
                &attempt.phase,
                state.retry.attempt,
                &attempt.attempt_id,
            );
            let host = state.pinned_mode.as_deref() == Some("host-subagent");
            if backfill_applies(AttemptOwnership::Dead, has_record, host, completed) {
                let outcome = backfill_dead_attempt(
                    coordinator_path,
                    &mut candidate,
                    &attempt,
                    terminal
                        .as_ref()
                        .map(|(path, log)| (path.as_path(), log.as_str())),
                    holds_custody,
                    cfg!(target_os = "windows"),
                );
                return Some(match outcome {
                    Ok(BackfillOutcome::Redispatch { record }) => {
                        *state = candidate;
                        println!(
                            "gal pipeline: attempt={} ownership=dead action=backfilled record={}",
                            attempt.attempt_id,
                            record.display()
                        );
                        ExitCode::Success
                    }
                    Ok(BackfillOutcome::Stop) => {
                        *state = candidate;
                        fail(format!(
                            "executor-failure:{}: the redispatch budget is exhausted",
                            attempt.phase
                        ))
                    }
                    Err(error) => fail(error),
                });
            }
            let Some((log_path, log)) = terminal else {
                return Some(fail(
                    "attempt-owner-unknown: no terminal attempt log proves completion",
                ));
            };
            let verified = format!(
                "attempt-log:{}:{}",
                log_path.display(),
                digest(log.as_bytes())
            );
            if candidate
                .finish_attempt(&attempt.attempt_id, Some(verified))
                .is_err()
            {
                return Some(fail("attempt terminal transition failed"));
            }
            if let Err(error) = atomic_write(
                coordinator_path,
                &serde_json::to_vec_pretty(&candidate).unwrap_or_default(),
            ) {
                return Some(fail(format!(
                    "attempt terminal transition persistence failed: {error}"
                )));
            }
            *state = candidate;
            println!(
                "gal pipeline: attempt={} ownership=dead action=attached log={}",
                attempt.attempt_id,
                log_path.display()
            );
            Some(ExitCode::Success)
        }
        AttemptOwnership::NotApplicable => {
            Some(fail("attempt recovery observation is not applicable"))
        }
    }
}

pub(super) fn find_terminal_attempt_log(
    root: &Path,
    attempt_id: &str,
) -> Option<(PathBuf, String)> {
    for entry in fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(log) = fs::read_to_string(&path) else {
            continue;
        };
        if log
            .lines()
            .any(|line| line.trim() == format!("attempt_id:       {attempt_id}"))
            && log
                .lines()
                .any(|line| line.starts_with("terminal_state:") && !line.ends_with("started"))
        {
            return Some((path, log));
        }
    }
    None
}

pub(super) fn completed_bound_attempt(
    root: &Path,
    attempt_id: &str,
    task: &str,
    phases: &[&str],
) -> bool {
    let Some((_, log)) = find_terminal_attempt_log(root, attempt_id) else {
        return false;
    };
    let field = |name: &str| {
        log.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}:")))
            .map(str::trim)
    };
    field("task_id") == Some(task)
        && field("phase").is_some_and(|phase| phases.contains(&phase))
        && field("terminal_state") == Some("completed")
}

pub(super) fn task_result(prompt: &str, section: &str, task: &str) -> Option<String> {
    let lines: Vec<_> = prompt.lines().collect();
    let section_start = lines
        .iter()
        .position(|line| line.trim() == format!("## {section}"))?;
    let section_end = lines[section_start + 1..]
        .iter()
        .position(|line| line.starts_with("## "))
        .map(|offset| section_start + 1 + offset)
        .unwrap_or(lines.len());
    let task_heading = format!("### [{task}]");
    let task_start = (section_start + 1..section_end)
        .rfind(|index| lines[*index].trim().starts_with(&task_heading))?;
    let task_end = (task_start + 1..section_end)
        .find(|index| lines[*index].starts_with("### "))
        .unwrap_or(section_end);
    Some(lines[task_start..task_end].join("\n"))
}
