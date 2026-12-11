//! The steps of `gal pipeline-preflight` after its arguments parse: input checks, the observed
//! entry, the check set, the run identity and pin, and the receipt write.

use super::*;

/// What the later steps read and never change.
#[derive(Clone, Copy)]
pub(super) struct PreflightInput<'a> {
    pub(super) parsed: &'a Args,
    pub(super) repo_root: &'a Path,
    pub(super) raw: &'a [u8],
    pub(super) prompt_text: &'a str,
}

impl PreflightInput<'_> {
    /// The entry note that a refused or finished preflight records.
    pub(super) fn entry_note(&self) -> crate::commands::report_capture::EntryNote {
        let prompt_sha256 = |bytes: &[u8]| pipeline::usage::digest_bytes(bytes);
        crate::commands::report_capture::EntryNote {
            kind: "preflight",
            prompt_sha256: prompt_sha256(self.raw),
            root: self.parsed.entry_operation.clone(),
            evidence: serde_json::Value::Null,
        }
    }
}

/// The run that this preflight belongs to.
pub(super) struct RunIdentity {
    pub(super) run_association: Option<crate::commands::run_state::run_binding::RunAssociation>,
    pub(super) run_id: String,
}

/// The pin that a preflight replaces and the host mode that the run holds.
pub(super) struct PinState {
    pub(super) prior_pin: Option<PreflightPin>,
    pub(super) pin_changed: bool,
    pub(super) held_mode: Option<HostMode>,
    pub(super) host_mode: Option<HostMode>,
}

/// Parse the arguments. A scope resolution failure is an error, and any other failure is a usage
/// error.
pub(super) fn parse_preflight_args(args: &[String]) -> Result<Args, ExitCode> {
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let parsed = match parse_args(&rest) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("gal pipeline-preflight: {e}");
            return Err(if e.starts_with("receipt scope resolution:") {
                ExitCode::Error
            } else {
                ExitCode::Usage
            });
        }
    };
    Ok(parsed)
}

/// Record a retained prior pin and end the run when the arguments carry one.
pub(super) fn record_prior_pin_only(parsed: &Args) -> Result<(), ExitCode> {
    if let Some((retained, until)) = &parsed.prior_pin {
        return Err(match record_prior_pin(&parsed.prompt, retained, *until) {
            Ok(()) => ExitCode::Success,
            Err(error) => {
                eprintln!("gal pipeline-preflight: cannot record prior pin: {error}");
                ExitCode::Error
            }
        });
    }
    Ok(())
}

/// Classify the input with the shared classifier and refuse a source plan or a missing prompt.
pub(super) fn classify_preflight_input(parsed: &Args) -> Result<PipelineInput, ExitCode> {
    // Classify via the shared classifier (not reimplemented).
    let kind = resolve_pipeline_input(&parsed.prompt);
    match kind {
        PipelineInput::SourcePlan => {
            eprintln!(
                "gal pipeline-preflight: '{}' is a source plan (.dev/plans/). Run on the execution prompt (.dev/plans/*.prompt.md) instead.",
                parsed.prompt.display()
            );
            return Err(ExitCode::Usage);
        }
        PipelineInput::RawSpec => {
            if parsed.terminal_reverify {
                eprintln!(
                    "gal pipeline-preflight: --terminal-reverify requires an execution prompt input, not a raw task spec"
                );
                return Err(ExitCode::Usage);
            }
            // Allow raw specs — they may lack some sections; checks will NotRun appropriately.
        }
        PipelineInput::Prompt => {}
    }

    if !parsed.prompt.exists() {
        eprintln!(
            "gal pipeline-preflight: prompt not found: {}",
            parsed.prompt.display()
        );
        return Err(ExitCode::Usage);
    }
    Ok(kind)
}

/// Print the route line and the routing warnings.
pub(super) fn print_route_line(parsed: &Args) {
    let table = dispatch::routing::load_routing_default();
    println!(
        "{}",
        render_route_line(&table, parsed.host.as_deref(), parsed.dispatch_mode)
    );
    for w in &table.warnings {
        eprintln!("warning: {w}");
    }
}

/// Refuse a closed scope and an invalid parent chain before any write. Returns the repository
/// root and the scope of the prompt.
pub(super) fn check_entry_preconditions(parsed: &Args) -> Result<(PathBuf, String), ExitCode> {
    let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // An archived source stays unwritable, so a closed scope refuses before any write.
    if let (Ok(common), Ok(scope)) = (
        pipeline::support::git_dir::git_common_dir_in(&repo_root),
        crate::commands::run_state::plan_input::resolve_scope(&parsed.prompt),
    ) {
        if let Err(error) = crate::commands::report_capture::refuse_closed_worktree(
            &common,
            &repo_root,
            Some(&scope),
            None,
        ) {
            eprintln!("gal pipeline-preflight: {error}");
            return Err(ExitCode::Error);
        }
    }
    let entry_scope =
        crate::commands::run_state::plan_input::resolve_scope(&parsed.prompt).unwrap_or_default();
    // An invalid parent chain refuses before any write.
    if let Some(root) = &parsed.entry_operation {
        let checked = pipeline::support::git_dir::git_common_dir_in(&repo_root)
            .map_err(crate::commands::run_state::evidence_record::CaptureError)
            .and_then(|common| {
                crate::commands::report_capture::check_entry_parent(
                    &common,
                    &repo_root,
                    &entry_scope,
                    root,
                )
            });
        if let Err(error) = checked {
            eprintln!("gal pipeline-preflight: {error}");
            return Err(ExitCode::Usage);
        }
    }
    Ok((repo_root, entry_scope))
}

/// A precondition refusal only records what was observed. It writes no receipt, run or pin.
pub(super) fn record_precondition_refusal(
    parsed: &Args,
    repo_root: &Path,
    entry_scope: &str,
) -> Result<(), ExitCode> {
    let prompt_sha256 = |bytes: &[u8]| pipeline::usage::digest_bytes(bytes);
    // A precondition refusal only records what was observed. It writes no receipt, run or pin.
    if let Some(path) = &parsed.precondition_refusal {
        let verified = std::fs::read(&parsed.prompt)
            .and_then(|prompt| Ok((prompt, std::fs::read(path)?)))
            .map_err(|error| error.to_string())
            .and_then(|(prompt, bytes)| {
                let evidence = refusal_evidence(&bytes, &prompt, repo_root, entry_scope)?;
                Ok((prompt_sha256(&prompt), evidence))
            });
        let (digest, evidence) = match verified {
            Ok(verified) => verified,
            Err(error) => {
                eprintln!("gal pipeline-preflight: precondition refusal rejected: {error}");
                return Err(ExitCode::Usage);
            }
        };
        let request = serde_json::json!({"command":"pipeline-preflight", "prompt":parsed.prompt, "precondition_refusal":path});
        let recorded = crate::commands::report_capture::PipelineObservation::start(
            repo_root,
            &parsed.prompt,
            request,
        )
        .is_some_and(|observation| {
            close_entry(
                observation,
                ExitCode::Error,
                serde_json::json!({"outcome":"refused", "reason":"precondition-refusal"}),
                crate::commands::report_capture::EntryNote {
                    kind: "precondition-refusal",
                    prompt_sha256: digest,
                    root: parsed.entry_operation.clone(),
                    evidence,
                },
            )
        });
        if !recorded {
            eprintln!("gal pipeline-preflight: precondition refusal was not recorded");
        }
        return Err(ExitCode::Error);
    }
    Ok(())
}

/// Start the observation of this preflight unless it only re-verifies a terminal plan.
pub(super) fn start_observation(
    parsed: &Args,
    repo_root: &Path,
    entry_association: Option<crate::commands::run_state::run_binding::RunAssociation>,
) -> Option<crate::commands::report_capture::PipelineObservation> {
    let mut observation = (!parsed.terminal_reverify).then(|| {
        crate::commands::report_capture::PipelineObservation::start(repo_root, &parsed.prompt,
            serde_json::json!({"command":"pipeline-preflight", "prompt":parsed.prompt, "receipt":parsed.receipt}))
    }).flatten();
    if let (Some(observation), Some(association)) = (observation.as_mut(), entry_association) {
        observation.run = association;
    }
    observation
}

/// Read the prompt. A repair attempt that cannot be recorded must not authorize execution.
pub(super) fn read_prompt_for_entry(
    parsed: &Args,
    observation: &Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(Vec<u8>, String), ExitCode> {
    let raw = std::fs::read(&parsed.prompt).unwrap_or_default();
    let prompt_text = String::from_utf8(raw.clone()).unwrap_or_default();
    // A repair attempt that cannot be recorded must not authorize execution.
    if parsed.entry_operation.is_some() && observation.is_none() {
        eprintln!("gal pipeline-preflight: cannot record the entry chain attempt");
        return Err(ExitCode::Error);
    }
    Ok((raw, prompt_text))
}

/// Run every check of the receipt: the common ones, then those of an ordinary or a terminal
/// re-verify preflight.
pub(super) fn collect_preflight_checks(
    input: &PreflightInput<'_>,
    kind: PipelineInput,
) -> Vec<CheckOutcome> {
    let PreflightInput {
        parsed,
        repo_root,
        raw,
        prompt_text,
        ..
    } = *input;

    let retired_marker = check_retired_marker(prompt_text);
    let mut checks = if parsed.terminal_reverify {
        vec![
            retired_marker,
            check_workflow_done(prompt_text),
            check_terminal_tasks_checked(prompt_text),
            check_terminal_cursor_closed(prompt_text),
            check_terminal_working_tree_clean(repo_root),
            check_wrong_plan(&parsed.prompt, repo_root),
        ]
    } else {
        vec![
            retired_marker,
            check_tasks_well_formed(prompt_text),
            check_test_plan_present(prompt_text),
            check_retry_handoff_shape(prompt_text),
            check_no_root_blocking(prompt_text),
            check_workflow_not_done(prompt_text),
            check_wrong_plan(&parsed.prompt, repo_root),
            check_integration_branch(repo_root, prompt_text),
            crate::commands::prompt_check::prompt_size_check(
                raw.len(),
                crate::commands::prompt_check::PROMPT_RUNTIME_LIMIT,
            ),
        ]
    };

    if !parsed.terminal_reverify {
        // Reuse prompt-check's evaluator instead of maintaining another map parser.
        checks.extend(
            crate::commands::support::verification_map::verification_map_checks(prompt_text),
        );
        if let Some(check) =
            crate::commands::prompt_check::criterion_source_parity(prompt_text, &parsed.prompt)
        {
            checks.push(check);
        }
        if let Some(check) =
            check_host_executable(parsed.host.as_deref(), std::env::var_os("PATH").as_deref())
        {
            checks.push(check);
        }
        let agy_signal = std::env::var("ANTIGRAVITY_LS_VERSION").ok();
        if let Some(check) = check_host_agy_signal(parsed.host.as_deref(), agy_signal.as_deref()) {
            checks.push(check);
        }
    } else {
        checks.extend(crate::commands::converge_check::terminal_checks(
            repo_root,
            &parsed.prompt,
            prompt_text,
        ));
        match read_criterion_manifest(repo_root, &parsed.prompt, prompt_text) {
            Ok(None) => {}
            result => checks.push(CheckOutcome {
                name: "criterion-terminal-reverify".into(),
                command: None,
                state: if result.is_ok() {
                    CheckState::Pass
                } else {
                    CheckState::Fail
                },
                summary: result
                    .map(|_| "frozen criterion manifest and prompt match".into())
                    .unwrap_or_else(|error| error),
            }),
        }
    }

    if kind == PipelineInput::Prompt
        && !parsed.terminal_reverify
        && parsed.host.is_none()
        && parsed.host_session.is_none()
        && !preflight_pin_exists(&parsed.prompt)
        && std::env::var("GAL_ENTRY_RECOVERY").as_deref() == Ok("merged")
    {
        checks.extend(post_recovery_checks(repo_root, &parsed.prompt));
    }
    checks
}

/// Create the receipt directory. A refusal closes the entry.
pub(super) fn ensure_receipt_dir(
    input: &PreflightInput<'_>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), ExitCode> {
    let PreflightInput { parsed, .. } = *input;

    if let Some(parent) = parsed.receipt.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!(
                "gal pipeline-preflight: cannot create receipt dir {}: {e}",
                parent.display()
            );
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Error,
                    serde_json::json!({"outcome":"refused", "reason":"receipt-directory-unavailable","error":e.to_string()}),
                    input.entry_note(),
                );
            }
            return Err(ExitCode::Error);
        }
    }
    Ok(())
}

/// Resolve the runtime identity of the standalone gal. A refusal closes the entry.
pub(super) fn resolve_runtime_identity(
    input: &PreflightInput<'_>,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<String, ExitCode> {
    let PreflightInput {
        parsed, repo_root, ..
    } = *input;

    let runtime_identity = match standalone_runtime_identity(&parsed.prompt, repo_root) {
        Ok(identity) => identity,
        Err(error) => {
            eprintln!("gal pipeline-preflight: {error}");
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Error,
                    serde_json::json!({"outcome":"refused", "reason":"runtime-identity-unavailable","error":error}),
                    input.entry_note(),
                );
            }
            return Err(ExitCode::Error);
        }
    };
    Ok(runtime_identity)
}

/// Resolve the run that the preflight belongs to: the bound run, the run of a resumable pin, or
/// a new run.
pub(super) fn resolve_run_identity(
    input: &PreflightInput<'_>,
    observation: &Option<crate::commands::report_capture::PipelineObservation>,
    resume_pin: Option<PreflightPin>,
) -> RunIdentity {
    let PreflightInput {
        parsed, repo_root, ..
    } = *input;

    let run_association = observation
        .as_ref()
        .map(|observation| observation.association())
        .or_else(|| {
            let common = pipeline::support::git_dir::git_common_dir_in(repo_root).ok()?;
            let canonical_receipt = repo_root.join(default_receipt_path(&parsed.prompt).ok()?);
            Some(crate::commands::run_state::run_binding::resolve_run(
                &common,
                &canonical_receipt,
            ))
        });
    let run_id = match &run_association {
        Some(crate::commands::run_state::run_binding::RunAssociation::Bound(run)) => run.clone(),
        Some(crate::commands::run_state::run_binding::RunAssociation::Unknown) => String::new(),
        // A retired run is never revived by its remaining pin.
        _ => resume_pin
            .map(|pin| pin.run_id)
            .filter(|run| {
                pipeline::support::git_dir::git_common_dir_in(repo_root).map_or(true, |common| {
                    crate::commands::report_capture::refuse_retired_run(&common, run).is_ok()
                })
            })
            .unwrap_or_else(new_run_id),
    };
    RunIdentity {
        run_association,
        run_id,
    }
}

/// Read the pin that the preflight replaces and the host mode that the run holds. A host mode
/// switch needs a new run and refuses here.
pub(super) fn resolve_pin_state(
    input: &PreflightInput<'_>,
    run_id: &str,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<PinState, ExitCode> {
    let PreflightInput { parsed, .. } = *input;

    let prior_pin = (!parsed.terminal_reverify)
        .then(|| read_pin(&parsed.prompt).ok())
        .flatten();
    let pin_changed = prior_pin.as_ref().is_some_and(|pin| {
        pin.run_id == run_id
            && (pin.host != parsed.host || pin.dispatch_mode != parsed.dispatch_mode)
    });
    // Read before any write below replaces the receipt.
    let held_mode = (parsed.dispatch_mode == DispatchMode::HostSubagent)
        .then(|| held_host_mode(&parsed.prompt, run_id))
        .flatten();
    let host_mode = (parsed.dispatch_mode == DispatchMode::HostSubagent).then(|| {
        parsed
            .host_mode_flag
            .or(held_mode)
            .unwrap_or_else(|| HostMode::default_for_host(parsed.host.as_deref()))
    });
    let switched = held_mode.is_some_and(|held| host_mode != Some(held));
    // An inherited `thin` must not follow a run to a host that lacks it.
    let unsupported = host_mode == Some(HostMode::Thin) && parsed.host.as_deref() != Some("claude");
    if switched || unsupported {
        eprintln!(
            "gal pipeline-preflight: host mode switch needs a new run_id and a fresh preflight (existing run {run_id})"
        );
        if let Some(observation) = observation.take() {
            close_entry(
                observation,
                ExitCode::Usage,
                serde_json::json!({"outcome":"refused", "reason":"host-mode-switch-refused"}),
                input.entry_note(),
            );
        }
        return Err(ExitCode::Usage);
    }
    Ok(PinState {
        prior_pin,
        pin_changed,
        held_mode,
        host_mode,
    })
}

/// Refuse a pin switch that the run does not allow.
pub(super) fn refuse_pin_switch(
    input: &PreflightInput<'_>,
    kind: PipelineInput,
    run_id: &str,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), ExitCode> {
    let PreflightInput {
        parsed, repo_root, ..
    } = *input;

    if !parsed.terminal_reverify && !run_id.is_empty() && kind == PipelineInput::Prompt {
        if let Some(reason) = pin_switch_refusal(
            repo_root,
            &parsed.prompt,
            parsed.host.as_deref(),
            parsed.dispatch_mode,
            run_id,
        ) {
            eprintln!("gal pipeline-preflight: {reason}");
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Usage,
                    serde_json::json!({"outcome":"refused", "reason":"pin-switch-refused"}),
                    input.entry_note(),
                );
            }
            return Err(ExitCode::Usage);
        }
    }
    Ok(())
}

/// Refuse to re-pin while a host attempt is unresolved.
pub(super) fn refuse_unresolved_host_attempt(
    input: &PreflightInput<'_>,
    pins: &PinState,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), ExitCode> {
    let pin_changed = pins.pin_changed;
    let PreflightInput {
        parsed, repo_root, ..
    } = *input;

    if !parsed.terminal_reverify && (parsed.host.is_some() || pin_changed) {
        match unresolved_host_attempt(&parsed.prompt) {
            Ok(Some(attempt_id)) => {
                eprintln!(
                    "gal pipeline-preflight: unresolved host attempt {attempt_id}; refusing to re-pin"
                );
                if let Some(mut observation) = observation.take() {
                    if let crate::commands::run_state::run_binding::RunAssociation::Bound(run) =
                        observation.association()
                    {
                        match observation.pipeline_operation(
                            &run,
                            repo_root,
                            parsed.host.as_deref(),
                            parsed.host_session.as_deref(),
                        ) {
                            Ok(operation) => println!("operation_id: {operation}"),
                            Err(error) => eprintln!("pipeline evidence capture failed: {error}"),
                        }
                    }
                    close_entry(
                        observation,
                        ExitCode::Usage,
                        serde_json::json!({"outcome":"refused", "reason":"unresolved-host-attempt", "attempt_id":attempt_id}),
                        input.entry_note(),
                    );
                }
                return Err(ExitCode::Usage);
            }
            Err(error) => {
                eprintln!("gal pipeline-preflight: {error}");
                if let Some(observation) = observation.take() {
                    close_entry(
                        observation,
                        ExitCode::Error,
                        serde_json::json!({"outcome":"refused", "reason":"host-attempt-unavailable", "error":error}),
                        input.entry_note(),
                    );
                }
                return Err(ExitCode::Error);
            }
            Ok(None) => {}
        }
    }
    Ok(())
}

/// Freeze the criterion manifest when every check passed. A failed freeze adds a failed check.
pub(super) fn freeze_manifest(
    input: &PreflightInput<'_>,
    run_id: &str,
    checks: &mut Vec<CheckOutcome>,
) -> Option<String> {
    let PreflightInput {
        parsed,
        repo_root,
        prompt_text,
        ..
    } = *input;

    let mut manifest_digest = None;
    let failed_parity = checks.iter().find(|check| {
        check.name == "criterion-source-parity" && matches!(check.state, CheckState::Fail)
    });
    if let Some(parity) = failed_parity.filter(|_| !parsed.terminal_reverify) {
        if let Ok(Some(contract)) =
            pipeline::receipt::test_plan_table::parse_criterion_contract(prompt_text)
        {
            let rows = files_failure_rows(parity, &contract.files(prompt_text));
            checks.extend(rows);
        }
    }
    if !parsed.terminal_reverify
        && checks
            .iter()
            .all(|check| matches!(check.state, CheckState::Pass | CheckState::Advisory))
    {
        match freeze_criterion_manifest(repo_root, &parsed.prompt, prompt_text, run_id) {
            Ok(digest) => manifest_digest = digest,
            Err(error) => checks.push(CheckOutcome {
                name: "criterion-membership-freeze".into(),
                command: None,
                state: CheckState::Fail,
                summary: error,
            }),
        }
    }
    manifest_digest
}

/// Add the run lines and the operation line to the receipt text. Returns the operation id.
pub(super) fn bind_run_to_receipt(
    input: &PreflightInput<'_>,
    receipt: &Receipt,
    run: &RunIdentity,
    pins: &PinState,
    bound: bool,
    content: &mut String,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Option<String> {
    let run_id = &run.run_id;
    let run_association = &run.run_association;
    let (held_mode, host_mode) = (pins.held_mode, pins.host_mode);
    let PreflightInput {
        parsed,
        repo_root,
        raw,
        ..
    } = *input;

    let mut pipeline_operation_id = None;
    if !parsed.terminal_reverify && !run_id.is_empty() && (receipt.passed() || bound) {
        if !content.lines().any(|line| line.starts_with("run_id: ")) {
            content.push_str(&format!("\nrun_id: {run_id}\n"));
        }
        // A failed receipt without pin lines still has to hold the mode of its run.
        if let Some(mode) = held_mode.and(host_mode) {
            if !content.lines().any(|line| line.starts_with("host_mode: ")) {
                content.push_str(&format!("\nhost_mode: {}\n", mode.as_str()));
            }
        }
        if let Some(observation) = observation.as_mut() {
            match observation.pipeline_operation(
                run_id,
                repo_root,
                parsed.host.as_deref(),
                parsed.host_session.as_deref(),
            ) {
                Ok(operation) => {
                    content.push_str(&format!("\noperation_id: {operation}\n"));
                    if let Err(error) =
                        record_pipeline_run(repo_root, &parsed.prompt, raw, run_id, &operation)
                    {
                        eprintln!("pipeline evidence capture failed: {error}");
                    }
                    pipeline_operation_id = Some(operation);
                }
                Err(error) => eprintln!("pipeline evidence capture failed: {error}"),
            }
        }
    } else if !parsed.terminal_reverify {
        *content = content
            .lines()
            .filter(|line| {
                !["run_id: ", "host: ", "dispatch_mode: ", "host_mode: "]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        if matches!(
            run_association,
            Some(crate::commands::run_state::run_binding::RunAssociation::Unknown)
        ) {
            content.push_str("run_association: run-association-unknown\n");
        }
    }
    pipeline_operation_id
}

/// Add the manifest, the membership and the orchestrator lines to the receipt text.
pub(super) fn append_manifest_lines(
    input: &PreflightInput<'_>,
    manifest_digest: Option<String>,
    content: &mut String,
) {
    let PreflightInput {
        parsed,
        repo_root,
        prompt_text,
        ..
    } = *input;

    if let Some(digest) = manifest_digest {
        content.push_str(&format!("\ncriterion_manifest_sha256: {digest}\n"));
    } else if !parsed.terminal_reverify
        && !pipeline::receipt::test_plan_table::has_criteria_column(prompt_text)
    {
        content.push_str("\ncriterion_membership: legacy-unknown\n");
    }
    if !parsed.terminal_reverify {
        let orchestrator = bind_orchestrator(
            parsed.host.as_deref(),
            parsed.host_session.as_deref(),
            repo_root,
            &plan_scope_of(&parsed.prompt),
            unix_seconds_now(),
        );
        content.push_str(&orchestrator.render());
    }
}

/// Publish the pin history when a pin changed. A refusal closes the entry.
pub(super) fn publish_changed_pin_history(
    input: &PreflightInput<'_>,
    receipt: &Receipt,
    run: &RunIdentity,
    pins: &PinState,
    bound: bool,
    content: &str,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<(), ExitCode> {
    let run_id = &run.run_id;
    let (pin_changed, prior_pin) = (pins.pin_changed, &pins.prior_pin);
    let PreflightInput {
        parsed, repo_root, ..
    } = *input;

    if pin_changed
        && !run_id.is_empty()
        && (receipt.passed() || bound)
        && content.lines().any(|line| line.starts_with("host: "))
    {
        let result = (|| -> Result<(), String> {
            use crate::commands::usage_capture as capture;
            let common = pipeline::support::git_dir::git_common_dir_in(repo_root)?;
            let worktree = std::fs::canonicalize(repo_root).map_err(|e| e.to_string())?;
            let prompt =
                std::fs::canonicalize(repo_root.join(&parsed.prompt)).map_err(|e| e.to_string())?;
            let scope = crate::commands::run_state::plan_input::resolve_scope(&prompt)?;
            let worktree_text = capture::evidence_path_text(&worktree);
            let prompt_text = capture::evidence_path_text(&prompt);
            let fixed = capture::plan_evidence_run_id(&common, &worktree, &prompt);
            let store =
                pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
            #[cfg(test)]
            super::tests::run_pin_history_test_hook();
            let history = capture::read_pin_history(
                &store,
                &fixed,
                &worktree_text,
                &prompt_text,
                &scope,
                run_id,
            )?;
            let pin = prior_pin.as_ref().expect("changed pin exists");
            let host = pin.host.as_deref().unwrap_or("none");
            let mode = pin.dispatch_mode.as_str();
            let start = match history.last() {
                Some(last) if last.host == host && last.dispatch_mode == mode => {
                    last.effective_from_unix
                }
                Some(last) => last.effective_until_unix,
                None => 0,
            };
            capture::publish_pin_history(
                &common,
                &worktree,
                capture::PinHistory {
                    canonical_worktree: worktree_text,
                    canonical_prompt_path: prompt_text,
                    plan_scope: scope,
                    run_id: run_id.clone(),
                    host: host.into(),
                    dispatch_mode: mode.into(),
                    effective_from_unix: start,
                    effective_until_unix: unix_seconds_now(),
                    source_receipt_sha256: None,
                },
            )?;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("gal pipeline-preflight: cannot publish pin history: {error}");
            if let Some(observation) = observation.take() {
                close_entry(
                    observation,
                    ExitCode::Error,
                    serde_json::json!({"outcome":"refused", "reason":"pin-history-unavailable", "error":error}),
                    input.entry_note(),
                );
            }
            return Err(ExitCode::Error);
        }
    }
    Ok(())
}

/// Record the entry before the receipt write. Returns the entry operation line to print.
pub(super) fn finish_entry_record(
    input: &PreflightInput<'_>,
    receipt: &Receipt,
    content: &str,
    observation: &mut Option<crate::commands::report_capture::PipelineObservation>,
) -> Result<Option<String>, ExitCode> {
    let PreflightInput { parsed, .. } = *input;

    // Record before the receipt write, and print the id after the summary lines.
    let mut entry_line = None;
    if let Some(observation) = observation.take() {
        match observation.finish_entry(
            receipt.exit_code(),
            serde_json::json!({"outcome":if receipt.passed() { "pass" } else { "refused" }, "receipt_text":content, "receipt_sha256":pipeline::usage::digest_bytes(content.as_bytes())}),
            input.entry_note(),
        ) {
            Ok(operation) => entry_line = Some(format!("entry_operation_id: {operation}")),
            Err(error) => {
                eprintln!("pipeline evidence capture failed: {error}");
                if parsed.entry_operation.is_some() {
                    return Err(ExitCode::Error);
                }
            }
        }
    }
    Ok(entry_line)
}

/// Write the receipt and print the summary lines. Returns the exit code of the receipt.
pub(super) fn write_receipt_and_report(
    parsed: &Args,
    receipt: &Receipt,
    cursor: &str,
    content: &str,
    entry_line: Option<String>,
    pipeline_operation_id: Option<String>,
) -> ExitCode {
    if let Err(e) = std::fs::write(&parsed.receipt, content) {
        eprintln!(
            "gal pipeline-preflight: cannot write receipt {}: {e}",
            parsed.receipt.display()
        );
        if let Some(line) = entry_line {
            println!("{line}");
        }
        return ExitCode::Error;
    }

    println!(
        "gal pipeline-preflight: {} ({} check(s)) cursor={} → {}",
        if receipt.passed() { "pass" } else { "fail" },
        receipt.checks.len(),
        cursor,
        parsed.receipt.display()
    );
    if let Some(operation) = pipeline_operation_id {
        println!("operation_id: {operation}");
    }
    if let Some(line) = entry_line {
        println!("{line}");
    }
    receipt.exit_code()
}
