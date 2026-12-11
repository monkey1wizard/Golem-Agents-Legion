//! The steps that turn a phase request into a task spec: the host abandon branch and the spec
//! assembly for each input kind.

use super::*;
use pipeline::phase_failure::PhaseFailure;

/// What a phase run needs after the task spec is assembled.
pub(super) struct AssembledSpec {
    pub(super) spec: String,
    pub(super) task_id: String,
    pub(super) effective_receipt: Option<String>,
    pub(super) plan_log_source: Option<PathBuf>,
    pub(super) provenance: Option<ContractProvenance>,
    pub(super) affected_paths: Vec<String>,
    pub(super) fix_authority: Option<pipeline::task_spec::FixAuthorityInputs>,
    pub(super) raw_date: Option<String>,
}

/// Abandon one host attempt. The run always ends here.
pub(super) fn run_host_abandon(
    flags: &PhaseFlags,
    paths: &PhasePaths,
    attempt_id: &str,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
) -> PhaseExit {
    let phase = &flags.phase;
    let task_override = &flags.task_override;
    let receipt_path = &flags.receipt_path;
    let recover_missing_leases = flags.recover_missing_leases;
    let workdir = &paths.workdir;
    let raw_workdir = &paths.raw_workdir;
    let input_path = &paths.input_path;
    let raw_input_path = &paths.raw_input_path;
    let input_kind = paths.input_kind;
    // Abandon recovers from a damaged prompt, so it must not assemble a task spec or
    // read the current prompt's task block when `--task` names the task.
    let prompt_path = match input_kind {
        PipelineInput::Prompt => input_path.clone(),
        PipelineInput::SourcePlan => match paired_prompt_path(input_path) {
            Some(prompt) => prompt,
            None => {
                eprintln!(
                    "gal pipeline: cannot derive a prompt path from '{}'",
                    input_path.display()
                );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        },
        PipelineInput::RawSpec => {
            eprintln!("gal pipeline: host abandon requires a plan-scoped prompt");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
    };
    if !prompt_path.exists() {
        eprintln!("gal pipeline: prompt not found: {}", prompt_path.display());
        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
    }
    let task_id = match task_override.clone() {
        Some(task) => task,
        None => match std::fs::read_to_string(&prompt_path)
            .ok()
            .and_then(|body| first_task_id(&body))
        {
            Some(task) => task,
            None => {
                eprintln!("gal pipeline: host abandon requires --task");
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
        },
    };
    let prompt_path = prompt_path.as_path();
    let pin = match read_preflight_pin(workdir, prompt_path) {
        Ok(pin) => pin,
        Err(_) => {
            eprintln!("gal pipeline: host abandon requires a valid canonical preflight receipt");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
    };
    let Some(host) = pin.host.as_deref() else {
        eprintln!("gal pipeline: preflight receipt does not pin a host");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    };
    if recover_missing_leases
        && pin.dispatch_mode != pipeline::preflight_pin::DispatchMode::HostSubagent
    {
        eprintln!(
            "gal pipeline: --recover-missing-leases requires a host-subagent preflight receipt"
        );
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    let scope = match resolve_scope(prompt_path) {
        Ok(scope) => scope,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    };
    let task_scope_dir = workdir.join(".dev/pipeline").join(&scope).join(&task_id);
    let coordinator = workdir
        .join(".dev/pipeline")
        .join(&scope)
        .join("coordinator.json");
    let revision_lock = workdir
        .join(".dev/pipeline")
        .join(&scope)
        .join(".coordinator-revision-lock");
    if coordinator.exists() || (recover_missing_leases && revision_lock.exists()) {
        eprintln!("gal pipeline: legacy abandon cannot consume coordinator-owned host attempts");
        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
    }
    if recover_missing_leases {
        let Ok(manifest_path) = dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
            &task_scope_dir,
            attempt_id,
        ) else {
            eprintln!("gal pipeline: --recover-missing-leases requires a valid attempt id");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        };
        match std::fs::symlink_metadata(&manifest_path) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {}
            _ => {
                eprintln!(
                        "gal pipeline: --recover-missing-leases requires an existing host attempt manifest"
                    );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    }
    let _recover_custody = if recover_missing_leases {
        match acquire_pipeline_entry_custody(workdir, prompt_path, custody) {
            Ok(token) => token,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    } else {
        None
    };
    let hooks = dispatch::run::HostAttemptAbandonHooks::default();
    let result = if receipt_path.is_some() {
        if recover_missing_leases {
            eprintln!("gal pipeline: --recover-missing-leases cannot be combined with --receipt");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        dispatch::run::abandon_host_attempt(
            workdir,
            &task_scope_dir,
            &task_id,
            attempt_id,
            &task_id,
            phase,
            host,
            &hooks,
        )
    } else {
        let raw_prompt = match input_kind {
            PipelineInput::Prompt => raw_input_path.clone(),
            PipelineInput::SourcePlan => match paired_prompt_path(raw_input_path) {
                Some(prompt) => prompt,
                None => return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused),
            },
            PipelineInput::RawSpec => unreachable!(),
        };
        let receipt = match effective_receipt_path(phase, &task_id, None, Some(prompt_path), "") {
            Ok(Some(path)) => workdir.join(path),
            _ => {
                eprintln!("gal pipeline: cannot resolve standard host receipt");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        };
        let request = dispatch::run::OrdinaryHostAbandonRequest::new(
            workdir,
            raw_workdir,
            &task_scope_dir,
            &raw_prompt,
            prompt_path,
            &task_id,
            attempt_id,
            &task_id,
            phase,
            host,
            &receipt,
        );
        let request = if recover_missing_leases {
            request.with_missing_lease_recovery()
        } else {
            request
        };
        dispatch::run::abandon_ordinary_host_attempt(&request, &hooks)
    };
    pre_dispatch_exit(match result {
        Ok(()) => ExitCode::Success,
        Err(error) => {
            eprintln!("gal pipeline: host abandon failed: {error}");
            ExitCode::Error
        }
    })
}

/// Assemble the task spec for the input kind. A prompt run also takes the prompt writer lease.
pub(super) fn assemble_phase_spec(
    flags: &PhaseFlags,
    paths: &PhasePaths,
    attempt_token: &str,
    prompt_lease: &mut PipelinePromptLease,
) -> Result<AssembledSpec, PhaseExit> {
    let phase = &flags.phase;
    let task_override = flags.task_override.clone();
    let receipt_path = &flags.receipt_path;
    let fix_mode = flags.fix_mode;
    let host_dispatch = flags.host_dispatch;
    let close_attempt = &flags.close_attempt;
    let abandon_attempt = &flags.abandon_attempt;
    let workdir = &paths.workdir;
    let input_path = &paths.input_path;
    let input_kind = paths.input_kind;
    let (
        spec,
        task_id,
        effective_receipt,
        plan_log_source,
        provenance,
        affected_paths,
        fix_authority,
        raw_date,
    ) = match input_kind {
        PipelineInput::Prompt => {
            if !input_path.exists() {
                eprintln!("gal pipeline: prompt not found: {}", input_path.display());
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
            let lease_task = match task_override.clone() {
                Some(task) => task,
                None => match std::fs::read_to_string(input_path)
                    .ok()
                    .and_then(|body| first_task_id(&body))
                {
                    Some(task) => task,
                    None => {
                        eprintln!("gal pipeline: no task id found in prompt");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                },
            };
            let lease_receipt = match effective_receipt_path(
                phase,
                &lease_task,
                receipt_path.as_deref(),
                Some(input_path),
                "",
            ) {
                Ok(path) => path.map(|path| {
                    let path = PathBuf::from(path);
                    if path.is_absolute() {
                        path
                    } else {
                        workdir.join(path)
                    }
                }),
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            // Hold the prompt lease before selecting tests. Host open transfers custody
            // to its durable lease only after its immutable spec is prepared.
            if !host_dispatch && close_attempt.is_none() && abandon_attempt.is_none() {
                prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
                    workdir,
                    input_path,
                    lease_receipt.as_deref(),
                    attempt_token,
                ) {
                    Ok(lease) => Some(lease),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                };
            }
            let contract = match resolve_authoritative_contract(workdir, phase) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("gal pipeline: {}", e.message());
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            if matches!(phase.as_str(), "test" | "audit") {
                if let Err(message) =
                    validate_task_final_commit(workdir, &lease_task, Some(input_path), phase)
                {
                    eprintln!("gal pipeline: {message}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            }
            match build_spec_from_prompt(
                input_path,
                workdir,
                phase,
                attempt_token,
                task_override.as_deref(),
                receipt_path.as_deref(),
                Some(&contract.body),
                fix_mode,
            ) {
                Ok((spec, task_id, receipt, affected, authority)) => (
                    spec,
                    task_id,
                    receipt,
                    Some(input_path.clone()),
                    Some(ContractProvenance {
                        path: contract.path,
                        source: contract.source,
                    }),
                    affected,
                    authority,
                    None,
                ),
                Err(e) => {
                    eprintln!("gal pipeline: {e}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            }
        }
        PipelineInput::SourcePlan => {
            // Never dispatch against a source plan directly — switch to its paired
            // execution prompt, or hard-error pointing at the planning commands.
            let Some(prompt) = paired_prompt_path(input_path) else {
                eprintln!(
                    "gal pipeline: cannot derive a prompt path from '{}'",
                    input_path.display()
                );
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            };
            if !prompt.exists() {
                eprintln!(
                    "gal pipeline: source plan '{}' has no paired execution prompt at '{}'.",
                    input_path.display(),
                    prompt.display()
                );
                eprintln!(
                    "  fill ## Tasks and ## Test Plan per the template, pass gal refining-check, then run /plan-to-prompt and re-run gal pipeline against the prompt."
                );
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
            let lease_task = match task_override.clone() {
                Some(task) => task,
                None => match std::fs::read_to_string(&prompt)
                    .ok()
                    .and_then(|body| first_task_id(&body))
                {
                    Some(task) => task,
                    None => {
                        eprintln!("gal pipeline: no task id found in prompt");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                },
            };
            let lease_receipt = match effective_receipt_path(
                phase,
                &lease_task,
                receipt_path.as_deref(),
                Some(&prompt),
                "",
            ) {
                Ok(path) => path.map(|path| {
                    let path = PathBuf::from(path);
                    if path.is_absolute() {
                        path
                    } else {
                        workdir.join(path)
                    }
                }),
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            if !host_dispatch && close_attempt.is_none() && abandon_attempt.is_none() {
                prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
                    workdir,
                    &prompt,
                    lease_receipt.as_deref(),
                    attempt_token,
                ) {
                    Ok(lease) => Some(lease),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                    }
                };
            }
            let contract = match resolve_authoritative_contract(workdir, phase) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("gal pipeline: {}", e.message());
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            if matches!(phase.as_str(), "test" | "audit") {
                if let Err(message) =
                    validate_task_final_commit(workdir, &lease_task, Some(&prompt), phase)
                {
                    eprintln!("gal pipeline: {message}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            }
            match build_spec_from_prompt(
                &prompt,
                workdir,
                phase,
                attempt_token,
                task_override.as_deref(),
                receipt_path.as_deref(),
                Some(&contract.body),
                fix_mode,
            ) {
                Ok((spec, task_id, receipt, affected, authority)) => (
                    spec,
                    task_id,
                    receipt,
                    Some(prompt),
                    Some(ContractProvenance {
                        path: contract.path,
                        source: contract.source,
                    }),
                    affected,
                    authority,
                    None,
                ),
                Err(e) => {
                    eprintln!("gal pipeline: {e}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            }
        }
        PipelineInput::RawSpec => {
            if !input_path.exists() {
                eprintln!(
                    "gal pipeline: task spec not found: {}",
                    input_path.display()
                );
                return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
            }
            let spec = match std::fs::read_to_string(input_path) {
                Ok(value) => value,
                Err(e) => {
                    eprintln!(
                        "gal pipeline: failed to read task spec '{}': {e}",
                        input_path.display()
                    );
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            let task_id = task_override.unwrap_or_else(|| {
                input_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|stem| stem.split('-').take(2).collect::<Vec<_>>().join("-"))
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "T-unknown".to_string())
            });
            // A `.dev/research/<slug>.md` source scopes its receipt and executor-log
            // directory the same way a `.dev/plans/` Prompt/SourcePlan input does;
            // every other RawSpec input (materialized task specs, etc.)
            // keeps the legacy unscoped location untouched. This is fed into
            // `effective_receipt_path` here and into `receipt_log_scope_source`
            // below (for `resolve_log_dir_override`) ONLY — `plan_log_source` stays
            // `None` for every RawSpec input, exactly as before, because that same
            // variable also gates prompt-snapshot/mutation-detection, phase-writeback
            // file mutation, and `--fix` replay-fingerprint gating: none of those
            // apply to a research note, which is not a plan/prompt file.
            let scope_source = research_scope_source(input_path).then(|| input_path.clone());
            let raw_date = scope_source
                .is_none()
                .then(gal_foundation::time::utc_date_compact);
            let receipt = match effective_receipt_path(
                phase,
                &task_id,
                receipt_path.as_deref(),
                scope_source.as_deref(),
                raw_date.as_deref().unwrap_or(""),
            ) {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return Err(PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused));
                }
            };
            (
                spec,
                task_id,
                receipt,
                None,
                None,
                Vec::new(),
                None,
                raw_date,
            )
        }
    };
    Ok(AssembledSpec {
        spec,
        task_id,
        effective_receipt,
        plan_log_source,
        provenance,
        affected_paths,
        fix_authority,
        raw_date,
    })
}
