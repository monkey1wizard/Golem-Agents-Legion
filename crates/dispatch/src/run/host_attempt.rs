use super::*;

/// The model and effort that the host model policy gives the tier of `decision` for `host`. A host
/// with no model selection inherits the host model. A model map that is missing or invalid is an
/// error.
pub(super) fn resolve_host_policy_model(
    host: &str,
    routing_path: Option<&PathBuf>,
    decision: &crate::model_tier::TierDecision,
) -> Result<crate::model_tier::ModelEffort, ()> {
    match crate::host_session::HostKind::parse(host) {
        Some(
            crate::host_session::HostKind::OpenCode
            | crate::host_session::HostKind::Copilot
            | crate::host_session::HostKind::Agy,
        ) => Ok(crate::model_tier::ModelEffort {
            model: "inherit".into(),
            effort: None,
            inherited: true,
        }),
        Some(crate::host_session::HostKind::Claude | crate::host_session::HostKind::Codex) => {
            let model_map = match routing_path {
                Some(path) => crate::model_tier::HostModelMap::load(path),
                None => crate::model_tier::HostModelMap::load_default(),
            };
            let (model, ignored) = model_map
                .and_then(|map| {
                    let model = map.resolve(host, decision.tier)?;
                    Ok((model, map.ignored_entry(host, decision.tier)))
                })
                .map_err(|_| ())?;
            if let Some(detail) = ignored {
                eprintln!(
                    "{}",
                    host_model_fallback_warning(host, decision.tier.as_str(), &detail, &model)
                );
            }
            Ok(model)
        }
        None => Err(()),
    }
}

pub(super) fn open_host_attempt(
    args: &DispatchArgs,
    spec: &str,
    options: Option<&HostAttemptOpenOptions>,
) -> DispatchOutcome {
    let fail = |reason: &str| DispatchOutcome {
        exit_code: 2,
        terminal_state: None,
        session_id: None,
        log_path: None,
        reason: Some(reason.to_owned()),
        evidence: AttemptEvidence {
            provider_started: Some(false),
            availability: crate::availability::Availability::Unknown { evidence: vec![] },
            receipt_snapshot: None,
            cleanup: CleanupDisposition::Retained,
            evidence_contract: crate::dispatch::EvidenceContract::V1,
            attempt_id: None,
            prompt_sha256: None,
            spec_sha256: None,
            commit: None,
            process: None,
            ownership: crate::dispatch::OwnershipVerdict::Unknown,
            provider_session: None,
            worktree_observation: None,
        },
        quota: DispatchQuota::NotAttempted,
        usage: crate::dispatch::DispatchUsage::not_attempted(),
    };
    let Some(options) = options else {
        return fail("host-attempt-context-missing");
    };
    let (Some(mut state), Some(snapshot), Some(task_scope_dir)) = (
        options.state.clone(),
        options.prompt_snapshot.as_ref(),
        options.task_scope_dir.as_deref(),
    ) else {
        return fail("host-attempt-context-missing");
    };
    let mut signals = options
        .task_signals
        .clone()
        .unwrap_or(crate::model_tier::TaskSignals {
            phase: args.phase,
            prior_failed_attempts: 0,
            implement: None,
            test: None,
        });
    signals.phase = args.phase;
    signals.prior_failed_attempts = signals
        .prior_failed_attempts
        .max(options.failure_history.len());
    let decision = match crate::model_tier::compute_tier(&signals).and_then(|decision| {
        crate::model_tier::apply_override(
            decision,
            args.phase,
            options.tier_override,
            options.override_reason.as_deref(),
        )
    }) {
        Ok(decision) => decision,
        Err(_) => return fail("host-attempt-model-policy-invalid"),
    };
    // An unoverridden finalize-review inherits the host model and never reads the model map,
    // so a missing or malformed map cannot block it.
    let explicit_route = if let Some(request) = options.one_shot_route.as_ref() {
        let Some(capability) = options.host_route_capability.as_ref() else {
            return fail("host-attempt-model-policy-invalid");
        };
        if capability.host != state.host {
            return fail("host-attempt-model-policy-invalid");
        }
        match crate::routing::resolve_one_shot_route(
            request,
            &crate::routing::RoutingTable::default(),
            Some(capability),
        ) {
            Ok(crate::routing::ResolvedOneShotRoute::Host(binding)) => Some(binding),
            _ => return fail("host-attempt-model-policy-invalid"),
        }
    } else {
        None
    };
    let inherits_finalize_review =
        args.phase == Phase::FinalizeReview && options.tier_override.is_none();
    let model = if let Some(binding) = explicit_route.as_ref() {
        crate::model_tier::ModelEffort {
            model: binding.route().model.clone(),
            effort: binding.route().effort.clone(),
            inherited: false,
        }
    } else if inherits_finalize_review {
        crate::model_tier::ModelEffort {
            model: "inherit".into(),
            effort: None,
            inherited: true,
        }
    } else {
        match resolve_host_policy_model(&state.host, args.routing_path.as_ref(), &decision) {
            Ok(model) => model,
            Err(()) => return fail("host-attempt-model-policy-invalid"),
        }
    };
    state.tier = Some(decision.tier.as_str().to_owned());
    state.tier_source = Some(decision.source.as_str().to_owned());
    state.override_reason = decision.override_reason;
    state.model = model.model;
    state.effort = model.effort;
    state.policy_applied = !model.inherited;
    if let Some(binding) = explicit_route.as_ref() {
        state.model_source = "explicit-one-shot".to_owned();
        state.route_digest = Some(binding.digest().to_owned());
    }
    state.prerequisite_refs = options.prerequisite_refs.clone();
    state.failure_history = options.failure_history.clone();
    if state.worktree != args.workdir
        || state.task != args.task
        || state.phase != args.phase.as_str()
        || state.spec_sha256 != format!("{:x}", sha2::Sha256::digest(spec.as_bytes()))
        || state
            .prompt_sha256
            .as_deref()
            .is_some_and(|hash| hash != format!("{:x}", sha2::Sha256::digest(snapshot)))
    {
        return fail("host-attempt-identity-invalid");
    }
    let Some((status_hash, diff_hash)) = host_worktree_fingerprint(&state.worktree, &state.prompt)
    else {
        return fail("host-attempt-open-publication-failed");
    };
    state.worktree_status_sha256 = Some(status_hash);
    state.worktree_diff_sha256 = Some(diff_hash);
    let Some(open_head) = host_worktree_head(&state.worktree) else {
        return fail("host-attempt-open-publication-failed");
    };
    state.open_head = Some(open_head);

    let _custody = match state.acquire_custody_lock_at(task_scope_dir) {
        Ok(lock) => lock,
        Err(_) => return fail("host-attempt-custody-mutex-failed"),
    };
    let owner = state.attempt_id.clone();
    let mut receipt = match state.receipt_path.as_deref() {
        Some(path) => {
            match crate::dispatch::prepare_receipt_path_with_owner(&state.worktree, path, &owner) {
                Ok(lease) => Some(lease),
                Err(_) => return fail("host-attempt-receipt-lease-failed"),
            }
        }
        None => return fail("host-attempt-receipt-required"),
    };
    let mut prompt_lease = match crate::dispatch::acquire_prompt_writer_lease(
        &state.worktree,
        &state.prompt,
        state.receipt_path.as_deref(),
        &owner,
    ) {
        Ok(lease) => lease,
        Err(_) => {
            let cleanup_failed = receipt
                .as_mut()
                .is_some_and(|lease| lease.release_checked().is_err());
            return fail(if cleanup_failed {
                "host-attempt-prompt-lease-failed+receipt-lease-cleanup-failed"
            } else {
                "host-attempt-prompt-lease-failed"
            });
        }
    };
    if let Some(lease) = receipt.as_mut() {
        lease.retain_lease();
    }
    prompt_lease.retain();

    let result = (|| -> Result<(), String> {
        atomic_host_write(&state.snapshot_path, snapshot)?;
        let spec_path = &state.spec_path;
        atomic_host_write(spec_path, spec.as_bytes())?;
        state.prompt_sha256 = Some(format!("{:x}", sha2::Sha256::digest(snapshot)));
        state.spec_sha256 = format!("{:x}", sha2::Sha256::digest(spec.as_bytes()));
        state.snapshot_sha256 = state.prompt_sha256.clone();
        state.log_path.parent().ok_or("invalid log path")?;
        state
            .write_once_at(task_scope_dir)
            .map_err(|e| e.to_string())?;
        let log = crate::dispatch::host_attempt_log_header(&state, "started", None);
        atomic_host_write(&state.log_path, log.as_bytes())?;
        Ok(())
    })();
    if result.is_err() {
        return fail("host-attempt-open-publication-failed");
    }
    for line in host_open_lines(
        &owner,
        state.tier.as_deref().unwrap_or("unknown"),
        &state.model,
        state.effort.as_deref(),
        options.prior_standard_failure,
    ) {
        emit_line(args.stdout_quiet, &line);
    }
    eprintln!("{}", host_workdir_line(&owner, &state.worktree));
    DispatchOutcome {
        exit_code: 0,
        terminal_state: None,
        session_id: None,
        log_path: Some(state.log_path),
        reason: None,
        evidence: AttemptEvidence {
            provider_started: Some(false),
            availability: crate::availability::Availability::Unknown { evidence: vec![] },
            receipt_snapshot: None,
            cleanup: CleanupDisposition::Retained,
            evidence_contract: crate::dispatch::EvidenceContract::V1,
            attempt_id: Some(owner),
            prompt_sha256: state.prompt_sha256,
            spec_sha256: Some(state.spec_sha256),
            commit: None,
            process: None,
            ownership: crate::dispatch::OwnershipVerdict::Owned,
            provider_session: None,
            worktree_observation: None,
        },
        quota: DispatchQuota::NotAttempted,
        usage: crate::dispatch::DispatchUsage::not_attempted(),
    }
}

/// Close a persisted host attempt after validating its identity and evidence.
#[allow(clippy::too_many_arguments)]
pub fn close_host_attempt(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    session_reference: &str,
    home: &Path,
    orchestrated_only: &[&str],
    placement: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    hooks: &HostAttemptCloseHooks,
) -> Result<String, HostAttemptCloseError> {
    let mut conservative =
        |bytes: &[u8]| placement(bytes).map_err(HostAttemptPlacementFailure::from);
    close_host_attempt_with_typed_placement(
        worktree,
        task_scope_dir,
        task_scope,
        attempt_id,
        expected_task,
        phase,
        host,
        session_reference,
        home,
        orchestrated_only,
        &mut conservative,
        hooks,
    )
}

pub fn close_host_attempt_with_typed_placement<E: Into<HostAttemptPlacementFailure>>(
    worktree: &Path,
    task_scope_dir: &Path,
    task_scope: &str,
    attempt_id: &str,
    expected_task: &str,
    phase: &str,
    host: &str,
    session_reference: &str,
    home: &Path,
    orchestrated_only: &[&str],
    placement: &mut dyn FnMut(&[u8]) -> Result<(), E>,
    hooks: &HostAttemptCloseHooks,
) -> Result<String, HostAttemptCloseError> {
    use crate::host_attempt_state::HostAttemptState;
    let expected_scope = worktree.join(".dev/pipeline");
    if !task_scope_dir.starts_with(&expected_scope)
        || task_scope_dir
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(HostAttemptCloseError::Manifest);
    }
    let manifest_path = HostAttemptState::manifest_path_for(task_scope_dir, attempt_id)
        .map_err(|_| HostAttemptCloseError::Manifest)?;
    let mut state = HostAttemptState::load(&manifest_path, attempt_id)
        .map_err(|_| HostAttemptCloseError::Manifest)?;
    state
        .matches_identity(worktree, expected_task, phase, host)
        .map_err(|_| HostAttemptCloseError::Identity)?;
    if state.task != task_scope {
        return Err(HostAttemptCloseError::Identity);
    }
    let custody = state
        .acquire_custody_lock_at(task_scope_dir)
        .map_err(|_| HostAttemptCloseError::Mutex)?;
    let claim = state
        .claim_close_at(task_scope_dir)
        .map_err(|_| HostAttemptCloseError::Claim)?;
    let mut placement_called = false;
    let mut cleanup_complete = false;
    let mut attached_receipt: Option<PreparedReceipt> = None;
    let mut attached_prompt: Option<crate::dispatch::PromptWriterLease> = None;
    let result = (|| {
        let receipt_path = state
            .receipt_path
            .as_deref()
            .ok_or(HostAttemptCloseError::Receipt)?;
        attached_receipt = Some(
            PreparedReceipt::reattach(worktree, receipt_path, attempt_id)
                .map_err(|_| HostAttemptCloseError::Lease)?,
        );
        attached_prompt = Some(
            crate::dispatch::PromptWriterLease::reattach(worktree, &state.prompt, attempt_id)
                .map_err(|_| HostAttemptCloseError::Lease)?,
        );
        let log =
            std::fs::read_to_string(&state.log_path).map_err(|_| HostAttemptCloseError::Log)?;
        if !log.lines().any(|line| line == "terminal_state:  started") {
            return Err(HostAttemptCloseError::Log);
        }
        // The typed cause is reported so an owner can repair a rejected close without
        // reading the host session record.
        let session_failure = |error: crate::host_session::HostSessionError| {
            eprintln!("gal pipeline: host session verification: {error}");
            HostAttemptCloseError::Session
        };
        let reference = crate::host_session::HostSessionRef::parse(session_reference)
            .map_err(session_failure)?;
        let verified = crate::host_session::verify(
            &reference,
            worktree,
            home,
            &state.started_at,
            attempt_id,
            phase,
            orchestrated_only,
        )
        .map_err(session_failure)?;
        if phase == "test" {
            let scope = red_proof_scope(&state.prompt).ok_or(HostAttemptCloseError::Cleanup)?;
            remove_red_proof_worktrees(worktree, scope, expected_task).map_err(|error| {
                eprintln!("red-proof cleanup failed: {error}");
                HostAttemptCloseError::Cleanup
            })?;
        }
        let prompt = std::fs::read(&state.prompt).map_err(|_| HostAttemptCloseError::Prompt)?;
        let prompt_unchanged = match state.prompt_contract_sha256.as_deref() {
            Some(stored) => hooks
                .prompt_contract_digest
                .and_then(|digest| digest(&prompt))
                .is_some_and(|current| current == stored),
            None => Some(format!("{:x}", sha2::Sha256::digest(&prompt))) == state.prompt_sha256,
        };
        if !prompt_unchanged {
            return Err(HostAttemptCloseError::Prompt);
        }
        let fingerprint_after = host_worktree_fingerprint(worktree, &state.prompt);
        if matches!(phase, "test" | "audit") {
            let changed = fingerprint_after
                .as_ref()
                .is_none_or(|(status_after, diff_after)| {
                    !crate::host_attempt_state::workdir_unchanged(
                        state.worktree_status_sha256.as_deref(),
                        Some(status_after),
                        state.worktree_diff_sha256.as_deref(),
                        Some(diff_after),
                    )
                });
            if changed {
                let changes = worktree_change_set(worktree, Some(&state.prompt));
                let text = crate::dispatch::host_attempt_log_header(
                    &state,
                    "workdir-changed",
                    Some(&verified.session_id),
                );
                let evidence = changes.map_or_else(
                    || "unavailable".to_owned(),
                    |paths| {
                        if paths.is_empty() {
                            "no changed paths available".to_owned()
                        } else {
                            paths.into_iter().collect::<Vec<_>>().join("\n")
                        }
                    },
                );
                let text = format!("{text}{evidence}\n");
                let _ = (hooks.publish_terminal)(&state.log_path, text.as_bytes());
                return Err(HostAttemptCloseError::WorkdirChanged);
            }
        }
        let (status_after, diff_after) =
            fingerprint_after.ok_or(HostAttemptCloseError::NoWriteback)?;
        let is_no_writeback = phase == "implement"
            && crate::host_attempt_state::workdir_unchanged(
                state.worktree_status_sha256.as_deref(),
                Some(&status_after),
                state.worktree_diff_sha256.as_deref(),
                Some(&diff_after),
            );
        if is_no_writeback && !hooks.publish_no_writeback {
            return Err(HostAttemptCloseError::NoWriteback);
        }
        let metadata =
            std::fs::metadata(receipt_path).map_err(|_| HostAttemptCloseError::Receipt)?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(HostAttemptCloseError::Receipt);
        }
        let receipt_bytes =
            std::fs::read(receipt_path).map_err(|_| HostAttemptCloseError::Receipt)?;
        let observed = crate::host_session::observed_model_policy(&verified);
        state.observed_model = observed.as_ref().map(|value| value.model.clone());
        state.observed_effort = observed.and_then(|value| value.effort);
        if state.policy_applied {
            let verification = if state.model_source == "explicit-one-shot" {
                crate::host_session::verify_explicit_model_policy(
                    &verified,
                    &state.model,
                    state.effort.as_deref(),
                )
            } else {
                crate::host_session::verify_model_policy(
                    &verified,
                    &state.model,
                    state.effort.as_deref(),
                )
            };
            if let Err(error) = verification {
                let (terminal, close_error) = match error {
                    crate::host_session::HostSessionError::MissingModelEvidence => (
                        "host-session-invalid",
                        HostAttemptCloseError::ModelEvidenceMissing,
                    ),
                    crate::host_session::HostSessionError::ModelMismatch
                    | crate::host_session::HostSessionError::EffortMismatch => (
                        "model-tier-mismatch",
                        HostAttemptCloseError::ModelTierMismatch,
                    ),
                    _ => ("host-session-invalid", HostAttemptCloseError::Session),
                };
                let text = crate::dispatch::host_attempt_log_header(
                    &state,
                    terminal,
                    Some(&verified.session_id),
                );
                let _ = (hooks.publish_terminal)(&state.log_path, text.as_bytes());
                return Err(close_error);
            }
        }
        if !is_no_writeback {
            (hooks.boundary)(HostAttemptCloseBoundary::Placement);
            placement_called = true;
            placement(&receipt_bytes).map_err(|failure| {
                let failure = failure.into();
                eprintln!("gal pipeline: host receipt placement: {}", failure.cause);
                placement_called = failure.outcome == HostAttemptPlacementOutcome::MayHaveWritten;
                HostAttemptCloseError::Placement(failure)
            })?;
        }
        let terminal_state = if is_no_writeback {
            "no-writeback"
        } else {
            "completed"
        };
        let terminal = if is_no_writeback {
            // A clean worktree alone does not prove that nothing changed: the subagent may have
            // committed its edits. Both HEAD observations let readers reject that attempt.
            let close_head = host_worktree_head(worktree);
            crate::dispatch::host_attempt_log_header_with(
                &state,
                terminal_state,
                Some(&verified.session_id),
                &[
                    (
                        crate::host_attempt_state::HOST_ATTEMPT_OPEN_HEAD_HEADER,
                        state.open_head.as_deref().unwrap_or("none"),
                    ),
                    (
                        crate::host_attempt_state::HOST_ATTEMPT_CLOSE_HEAD_HEADER,
                        close_head.as_deref().unwrap_or("none"),
                    ),
                ],
            )
        } else {
            crate::dispatch::host_attempt_log_header(
                &state,
                terminal_state,
                Some(&verified.session_id),
            )
        };
        (hooks.boundary)(HostAttemptCloseBoundary::Publication);
        (hooks.publish_terminal)(&state.log_path, terminal.as_bytes())
            .map_err(|_| HostAttemptCloseError::PlacedNotPublished)?;
        (hooks.boundary)(HostAttemptCloseBoundary::PreCleanup);
        (hooks.before_cleanup)().map_err(|_| HostAttemptCloseError::Cleanup)?;
        attached_receipt
            .as_mut()
            .expect("reattached above")
            .release_reattached_checked()
            .map_err(|_| HostAttemptCloseError::Cleanup)?;
        attached_prompt
            .as_mut()
            .expect("reattached above")
            .release_confirmed()
            .map_err(|_| HostAttemptCloseError::Cleanup)?;
        for artifact in [&state.snapshot_path, &state.spec_path] {
            match std::fs::remove_file(artifact) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(HostAttemptCloseError::Cleanup),
            }
        }
        cleanup_complete = true;
        if is_no_writeback {
            Err(HostAttemptCloseError::NoWriteback)
        } else {
            Ok(verified.session_id)
        }
    })();
    if cleanup_complete || !placement_called {
        let _ = std::fs::remove_dir(claim);
    }
    drop(custody);
    result
}
