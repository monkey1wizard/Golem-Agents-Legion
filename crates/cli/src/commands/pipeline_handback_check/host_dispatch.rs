use super::*;

pub(super) fn host_dispatch_evidence(
    prompt_path: &Path,
    prompt: &str,
    repo: &Path,
) -> Vec<HostDispatchIssue> {
    use crate::commands::run_state::preflight_pin::read_pin;
    use pipeline::preflight_pin::PinError;
    let (pin, invalid_pin) = match read_pin(prompt_path) {
        Ok(pin) => (Some(pin), false),
        Err(PinError::Missing) => (None, false),
        Err(PinError::Unparseable) => (None, true),
    };
    let (history, history_invalid) = match pin
        .as_ref()
        .map(|pin| load_attempt_pin_history(prompt_path, repo, pin))
    {
        Some(Ok(history)) => (history, false),
        Some(Err(_)) => (Vec::new(), true),
        None => (Vec::new(), false),
    };
    let scope = match resolve_log_dir_override(repo, Some(prompt_path), None) {
        Ok(Some(scope)) => scope,
        _ => {
            return vec![host_issue(
                "unknown",
                "unknown",
                HostDispatchReason::UnreadableLogDirectory,
            )];
        }
    };
    let expected_route_binding = coordinator_route_binding(&scope);
    let mut issues = Vec::new();
    if history_invalid {
        issues.push(host_issue(
            "unknown",
            "unknown",
            HostDispatchReason::EvidenceChainInvalid,
        ));
    }
    let (required, required_issues, legacy) = required_attempts(prompt_path, repo, pin.as_ref());
    issues.extend(required_issues);
    let declared = declared_scope_names(prompt, &scope, &required);
    let scope_dirs = match declared_scope_dirs(&scope, &declared, &mut issues) {
        Ok(dirs) => dirs,
        Err(issue) => return vec![issue],
    };
    let independent = host_verification_independence(prompt);
    let mut any_host_attempt = false;
    for (task, task_dir) in scope_dirs {
        let recovered = match crate::commands::implementation_recovery::read_recovery(
            repo,
            prompt_path,
            prompt,
            &task,
        ) {
            Ok(recovered) => recovered.is_some(),
            Err(_) => {
                issues.push(host_issue(
                    &task,
                    "implement",
                    HostDispatchReason::InvalidImplementationRecovery,
                ));
                false
            }
        };
        let scan = scan_plan_log_dir(&task_dir, &task);
        if scan.directory_unreadable.is_some() {
            issues.push(host_issue(
                &task,
                "unknown",
                HostDispatchReason::UnreadableLogDirectory,
            ));
        }
        for file in &scan.malformed_files {
            let phase = log_file_phase(file);
            issues.push(host_issue(&task, phase, HostDispatchReason::MalformedLog));
        }
        for (phase, attempts) in &scan.attempts_by_phase {
            let Ok(dispatch_phase) = dispatch::stage::Phase::from_str(phase) else {
                issues.push(host_issue(
                    &task,
                    &attributable_phase(phase),
                    HostDispatchReason::ModeMismatch,
                ));
                continue;
            };
            // Host evidence is judged per task phase so the issue set never
            // depends on directory iteration order.
            if attempts
                .iter()
                .any(|attempt| !attempt.headers.contains_key("executor"))
            {
                issues.push(host_issue(&task, phase, HostDispatchReason::MalformedLog));
            }
            let phase_has_host = attempts.iter().any(|attempt| {
                attempt.headers.get("executor").map(String::as_str) == Some("host-subagent")
                    || attempt.headers.contains_key("host")
            });
            any_host_attempt |= phase_has_host;
            let effective_idx = match required.get(&(task.clone(), phase.clone())) {
                Some(obligation) => {
                    let matching: Vec<usize> = attempts
                        .iter()
                        .enumerate()
                        .filter(|(_, attempt)| {
                            attempt.headers.get("attempt_id").map(String::as_str)
                                == Some(obligation.attempt_id.as_str())
                        })
                        .map(|(index, _)| index)
                        .collect();
                    match matching.as_slice() {
                        [index] => *index,
                        [] => {
                            issues.push(host_issue(
                                &task,
                                phase,
                                HostDispatchReason::RequiredAttemptMissing,
                            ));
                            continue;
                        }
                        _ => {
                            issues.push(host_issue(&task, phase, HostDispatchReason::MalformedLog));
                            continue;
                        }
                    }
                }
                None => match attempts.len().checked_sub(1) {
                    Some(index) => index,
                    None => continue,
                },
            };
            let effective = &attempts[effective_idx];
            let effective_pin = attempt_pin(&effective.headers, pin.as_ref(), &history);
            let degrade = if phase == "test" {
                let last_pin = attempts
                    .last()
                    .and_then(|attempt| attempt_pin(&attempt.headers, pin.as_ref(), &history));
                test_degrade_reason(attempts, &task, &task_dir, last_pin.as_ref())
            } else {
                None
            };
            if phase_has_host && (effective_pin.is_none() || (!independent && degrade.is_none())) {
                issues.push(host_issue(&task, phase, HostDispatchReason::ModeMismatch));
            }
            // A pinned run requires v2 publication, so an attempt that only a legacy
            // v1 expected record announces carries no required obligation. An attempt
            // that started before the first v2 publication of the plan evidence is
            // legacy evidence of a run that upgraded in the middle.
            if effective_pin.is_some()
                && !required.contains_key(&(task.clone(), phase.clone()))
                && effective
                    .headers
                    .get("attempt_id")
                    .is_some_and(|attempt| legacy.announced.contains(attempt))
                && !legacy.grandfathers(&task, phase, &effective.headers)
            {
                issues.push(host_issue(
                    &task,
                    phase,
                    HostDispatchReason::LegacyExpectedOnly,
                ));
            }
            if let Some(obligation) = required.get(&(task.clone(), phase.clone())) {
                if !obligation.matches_log(&effective.headers) {
                    issues.push(host_issue(&task, phase, HostDispatchReason::ModeMismatch));
                }
            }
            let effective_attempt = std::slice::from_ref(effective);
            let effective_verdict = classify_phase(effective_attempt, true, false);
            if matches!(&effective_verdict, PhaseVerdict::FailClosed(reason)
                if !reason.contains(" is 'no-writeback': phase exited cleanly"))
            {
                issues.push(host_issue(&task, phase, HostDispatchReason::NotCompleted));
            }
            let effective_host =
                effective.headers.get("executor").map(String::as_str) == Some("host-subagent");
            if effective.headers.contains_key("executor")
                && !attempt_matches_pin(&effective.headers, dispatch_phase, effective_pin.as_ref())
            {
                let reason = if effective_pin.as_ref().is_some_and(|pin| {
                    pin.dispatch_mode == pipeline::preflight_pin::DispatchMode::HostSubagent
                }) {
                    HostDispatchReason::ExecutorMismatch
                } else {
                    HostDispatchReason::ModeMismatch
                };
                issues.push(host_issue(&task, phase, reason));
            }
            if !effective_host
                && expected_route_binding.as_ref().is_some_and(
                    |(bound_task, bound_phase, expected)| {
                        bound_task == &task
                            && bound_phase == phase
                            && effective.headers.get("route_digest").map(String::as_str)
                                != Some(expected)
                    },
                )
            {
                issues.push(host_issue(&task, phase, HostDispatchReason::ModeMismatch));
            }
            if effective.headers.get("terminal_state").map(String::as_str) == Some("no-writeback") {
                if !effective_host {
                    let has_witness = attempts[..effective_idx].iter().any(|candidate| {
                        candidate.headers.get("terminal_state").map(String::as_str)
                            == Some("completed")
                            && !candidate.headers.contains_key("host")
                            && has_routed_executor(&candidate.headers)
                            && attempt_matches_pin(
                                &candidate.headers,
                                dispatch_phase,
                                attempt_pin(&candidate.headers, pin.as_ref(), &history).as_ref(),
                            )
                            && (!has_valid_route_digest(&candidate.headers)
                                || expected_route_binding.as_ref().is_none_or(
                                    |(bound_task, bound_phase, expected)| {
                                        bound_task != &task
                                            || bound_phase != phase
                                            || candidate
                                                .headers
                                                .get("route_digest")
                                                .map(String::as_str)
                                                == Some(expected)
                                    },
                                ))
                            && matches!(
                                classify_phase(std::slice::from_ref(candidate), true, false),
                                PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
                            )
                    });
                    if !has_witness && !(phase == "implement" && recovered) {
                        issues.push(host_issue(
                            &task,
                            phase,
                            HostDispatchReason::NoWritebackWithoutWitness,
                        ));
                    }
                } else if matches!(
                    &effective_verdict,
                    PhaseVerdict::FailClosed(reason)
                        if reason.contains(" is 'no-writeback': phase exited cleanly")
                ) {
                    let has_witness = phase == "implement"
                        && crate::commands::converge_check::host_committed_no_writeback_witness(
                            repo,
                            prompt_path,
                            prompt,
                            &task,
                            &scan,
                            effective,
                            &attempts[..effective_idx],
                            |candidate| {
                                attempt_matches_pin(
                                    &candidate.headers,
                                    dispatch_phase,
                                    attempt_pin(&candidate.headers, pin.as_ref(), &history)
                                        .as_ref(),
                                ) && (!has_valid_route_digest(&candidate.headers)
                                    || expected_route_binding.as_ref().is_none_or(
                                        |(bound_task, bound_phase, expected)| {
                                            bound_task != &task
                                                || bound_phase != phase
                                                || candidate
                                                    .headers
                                                    .get("route_digest")
                                                    .map(String::as_str)
                                                    == Some(expected)
                                        },
                                    ))
                            },
                        );
                    if !has_witness && !(phase == "implement" && recovered) {
                        issues.push(host_issue(
                            &task,
                            phase,
                            HostDispatchReason::NoWritebackWithoutWitness,
                        ));
                    }
                }
            }
        }
        for ((scope_id, phase), _) in required.iter() {
            if scope_id == &task && !scan.attempts_by_phase.contains_key(phase) {
                issues.push(host_issue(
                    &task,
                    phase,
                    HostDispatchReason::RequiredAttemptMissing,
                ));
            }
        }
    }
    // A malformed pin is attributed to the host attempts that needed it. With
    // no such attempt, no task or phase can be established.
    if invalid_pin && !any_host_attempt {
        issues.push(host_issue(
            "unknown",
            "unknown",
            HostDispatchReason::ModeMismatch,
        ));
    }
    sort_host_issues(&mut issues);
    issues
}

pub(super) fn degraded_phases(prompt_path: &Path, repo: &Path) -> Vec<String> {
    let Ok(pin) = crate::commands::run_state::preflight_pin::read_pin(prompt_path) else {
        return Vec::new();
    };
    let Ok(Some(scope)) = resolve_log_dir_override(repo, Some(prompt_path), None) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(scope) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let task = entry.file_name().to_string_lossy().into_owned();
        let scan = scan_plan_log_dir(&entry.path(), &task);
        if scan.directory_unreadable.is_some() || !scan.malformed_files.is_empty() {
            continue;
        }
        if let Some(attempts) = scan.attempts_by_phase.get("test") {
            if let Some(reason) = test_degrade_reason(attempts, &task, &entry.path(), Some(&pin)) {
                lines.push(format!(
                    "degraded_phase: task={task} phase=test reason={reason}"
                ));
            }
        }
    }
    lines.sort();
    lines
}

pub(super) fn host_issue(task: &str, phase: &str, reason: HostDispatchReason) -> HostDispatchIssue {
    HostDispatchIssue {
        task: task.to_string(),
        phase: phase.to_string(),
        reason,
    }
}

pub(super) fn host_verification_independence(prompt: &str) -> bool {
    let markers = prompt
        .lines()
        .filter_map(|line| {
            line.trim()
                .trim_start_matches("- ")
                .strip_prefix("Verification Independence:")
        })
        .collect::<Vec<_>>();
    markers.len() == 1 && markers[0].trim() == "DEGRADED_HOST_SUBAGENT"
}

/// A handoff block ends at the next peer or enclosing heading, which is any
/// Markdown heading from level one to level four.
pub(super) fn closes_handoff_block(line: &str) -> bool {
    let line = line.trim_start();
    let level = line.bytes().take_while(|byte| *byte == b'#').count();
    (1..=4).contains(&level) && line[level..].starts_with(' ')
}

pub(super) fn retry_ceiling(prompt: &str, task: &str) -> bool {
    let lines: Vec<&str> = prompt.lines().collect();
    let Some(status_start) = lines.iter().position(|line| line.trim() == "## Status") else {
        return false;
    };
    let status_end = lines[status_start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("## "))
        .map(|offset| status_start + 1 + offset)
        .unwrap_or(lines.len());
    let status = &lines[status_start + 1..status_end];
    let current_task = status
        .iter()
        .find_map(|line| line.trim().strip_prefix("Current Task:").map(str::trim));
    if current_task != Some(task) {
        return false;
    }
    let retry_ceiling_reached = ["Test Retry Count", "Review Retry Count"]
        .iter()
        .any(|name| {
            status.iter().find_map(|line| {
                line.trim()
                    .strip_prefix(&format!("{name}:"))
                    .and_then(|value| value.trim().parse::<u32>().ok())
            }) == Some(3)
        });
    if !retry_ceiling_reached {
        return false;
    }
    lines.iter().enumerate().any(|(index, line)| {
        let Some(_phase) = line
            .trim()
            .strip_prefix(&format!("#### Retry Handoff — {task} /"))
            .map(str::trim)
        else {
            return false;
        };
        let end = lines[index + 1..]
            .iter()
            .position(|next| closes_handoff_block(next))
            .map(|offset| index + 1 + offset)
            .unwrap_or(lines.len());
        let block = lines[index..end].join("\n");
        block.lines().any(|entry| {
            let entry = entry.trim();
            entry.eq_ignore_ascii_case("Status: OPEN")
                || entry.eq_ignore_ascii_case("- Status: OPEN")
        })
    })
}

pub(super) fn annotate_host_dispatch_evidence(
    mut receipt: String,
    issues: &[HostDispatchIssue],
) -> String {
    if !issues.is_empty() {
        if !receipt.is_empty() && !receipt.ends_with('\n') {
            receipt.push('\n');
        }
        receipt.push_str("host_dispatch_evidence: fail");
        for issue in issues {
            receipt.push_str(&format!(
                "\nhost_dispatch_evidence_issue: task={} phase={} reason={}",
                issue.task,
                issue.phase,
                issue.reason.as_str()
            ));
        }
    }
    receipt
}
