//! The accepted earlier phases of one task, as the attempt logs of its task scope record them.

use std::path::Path;

/// The phase start times and test tier that implementation recovery hands to the tier evidence read.
pub(in crate::commands) struct RecoveredImplementation {
    pub(in crate::commands) retry_started: u64,
    pub(in crate::commands) test_started: u64,
    pub(in crate::commands) test_tier: Option<dispatch::model_tier::ModelTier>,
}

/// Tier evidence read from accepted attempt logs for one task.
///
/// Accepted prerequisites carry forward across runs, so a rerun of preflight after an
/// executor or mode switch keeps the task's committed earlier phases. Failure counts
/// stay scoped to the current run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::commands) struct AcceptedEvidence {
    pub(in crate::commands) implement: Option<dispatch::model_tier::PrerequisiteEvidence>,
    pub(in crate::commands) test: Option<dispatch::model_tier::PrerequisiteEvidence>,
    /// Count of failed current-run attempts for the requested phase and task.
    pub(in crate::commands) failures: usize,
    /// True when any failed current-run attempt for the requested phase used the standard tier.
    pub(in crate::commands) prior_standard_failure: bool,
}

pub(in crate::commands) fn accepted_pipeline_evidence_inner(
    task_scope: &Path,
    run_id: &str,
    task: &str,
    phase: dispatch::stage::Phase,
    test_accepted_without_attempt: bool,
    recovery: Option<&RecoveredImplementation>,
    committed_host_context: Option<(&Path, &Path, &str)>,
) -> Result<AcceptedEvidence, String> {
    #[derive(Clone)]
    struct Attempt {
        start: u64,
        phase: String,
        task: String,
        terminal: String,
        mode: String,
        tier: Option<dispatch::model_tier::ModelTier>,
        open_head: Option<String>,
        close_head: Option<String>,
    }
    let run_start = run_id
        .split('-')
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let mut attempts = Vec::new();
    // Routed attempt logs sit in the task scope. Host attempt logs sit beside their
    // manifests under `host-attempts/`, so both directories hold accepted evidence.
    let mut log_paths = Vec::new();
    for dir in [task_scope.to_path_buf(), task_scope.join("host-attempts")] {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && dir != task_scope => {
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_file()
            {
                log_paths.push(entry.path());
            }
        }
    }
    for path in log_paths {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        if body.lines().next() != Some("GAL-DISPATCH-LOG v1") {
            continue;
        }
        let field = |key: &str| {
            body.lines().find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| name.trim() == key)
                    .map(|(_, value)| value.trim().to_string())
            })
        };
        let Some(start) = field("timestamp_start")
            .and_then(|value| dispatch::host_session::epoch_seconds(&value).ok())
        else {
            continue;
        };
        let parsed = Attempt {
            start,
            phase: field("phase").unwrap_or_default(),
            task: field("task_id").unwrap_or_default(),
            terminal: field("terminal_state").unwrap_or_default(),
            mode: field("executor").unwrap_or_else(|| "text".into()),
            tier: field("tier").and_then(|v| match v.as_str() {
                "light" => Some(dispatch::model_tier::ModelTier::Light),
                "standard" => Some(dispatch::model_tier::ModelTier::Standard),
                "deep" => Some(dispatch::model_tier::ModelTier::Deep),
                _ => None,
            }),
            open_head: field(dispatch::host_attempt_state::HOST_ATTEMPT_OPEN_HEAD_HEADER),
            close_head: field(dispatch::host_attempt_state::HOST_ATTEMPT_CLOSE_HEAD_HEADER),
        };
        if parsed.task == task {
            attempts.push(parsed);
        }
    }
    let evidence = |wanted: &str,
                    after: Option<u64>|
     -> Result<
        Option<(u64, dispatch::model_tier::PrerequisiteEvidence)>,
        String,
    > {
        let mut matching = attempts
            .iter()
            .filter(|a| {
                a.phase == wanted && a.terminal == "completed" && after.is_none_or(|t| a.start > t)
            })
            .collect::<Vec<_>>();
        let Some(latest) = matching.iter().map(|a| a.start).max() else {
            return Ok(None);
        };
        matching.retain(|a| a.start == latest);
        if matching.len() != 1 {
            return Err(format!("ambiguous latest {wanted} attempts"));
        }
        let a = matching[0];
        Ok(Some((
            a.start,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: if a.mode == "host-subagent" {
                    a.mode.clone()
                } else {
                    "routed".into()
                },
                tier: a.tier,
            },
        )))
    };
    let needs_impl = matches!(
        phase,
        dispatch::stage::Phase::Test | dispatch::stage::Phase::Audit
    );
    let needs_test = matches!(phase, dispatch::stage::Phase::Audit);
    let implement = match recovery.filter(|_| needs_impl) {
        Some(recovery) => Some((
            recovery.retry_started,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: "routed".into(),
                tier: None,
            },
        )),
        None => match evidence("implement", None)? {
            Some(found) => Some(found),
            None if needs_impl => {
                let committed =
                    committed_host_context.is_some_and(|(workdir, prompt_path, text)| {
                        crate::commands::run_state::prompt_status::committed_task_preconditions(
                            workdir,
                            prompt_path,
                            text,
                            task,
                        )
                        .is_some()
                    });
                if committed {
                    let mut matching = attempts
                        .iter()
                        .filter(|a| {
                            a.phase == "implement"
                                && a.mode == "host-subagent"
                                && a.terminal == "no-writeback"
                        })
                        .collect::<Vec<_>>();
                    let latest = matching.iter().map(|a| a.start).max();
                    if let Some(latest) = latest {
                        matching.retain(|a| a.start == latest);
                        if matching.len() != 1 {
                            return Err("ambiguous latest implement attempts".into());
                        }
                        let a = matching[0];
                        // The same rule as the converge-check witness: an attempt that moved
                        // HEAD committed its own edits and is not a no-change attempt.
                        committed_host_context
                            .and_then(|(workdir, prompt_path, text)| {
                                crate::commands::run_state::prompt_status::committed_no_writeback_witness(
                                    workdir,
                                    prompt_path,
                                    text,
                                    task,
                                    a.open_head.as_deref(),
                                    a.close_head.as_deref(),
                                )
                            })
                            .map(|_| {
                            (
                                a.start,
                                dispatch::model_tier::PrerequisiteEvidence {
                                    accepted: true,
                                    mode: a.mode.clone(),
                                    tier: a.tier,
                                },
                            )
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            None => None,
        },
    };
    let test = if let Some(recovery) = recovery.filter(|_| needs_test) {
        Some((
            recovery.test_started,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: "routed".into(),
                tier: recovery.test_tier,
            },
        ))
    } else if needs_test && test_accepted_without_attempt {
        Some((
            0,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: "documentation".into(),
                tier: None,
            },
        ))
    } else {
        evidence("test", implement.as_ref().map(|(start, _)| *start))?
    };
    if needs_impl && implement.is_none() || needs_test && test.is_none() {
        return Err("required accepted prerequisite is missing".into());
    }
    let failed = attempts
        .iter()
        .filter(|a| a.start >= run_start && a.phase == phase.as_str() && a.terminal != "completed")
        .collect::<Vec<_>>();
    Ok(AcceptedEvidence {
        implement: implement.map(|(_, e)| e),
        test: test.map(|(_, e)| e),
        failures: failed.len(),
        prior_standard_failure: failed
            .iter()
            .any(|a| a.tier == Some(dispatch::model_tier::ModelTier::Standard)),
    })
}
