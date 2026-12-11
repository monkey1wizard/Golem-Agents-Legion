//! The routed branch of a finalize review: lease, dispatch, attempt checks and placement.

use super::*;

/// A dispatched review attempt that the checks and the placement read.
pub(super) struct DispatchedReview<'a> {
    pub(super) workdir: &'a Path,
    pub(super) args: dispatch::cli::DispatchArgs,
    pub(super) outcome: dispatch::run::DispatchOutcome,
}

impl DispatchedReview<'_> {
    /// Append one event of this dispatch to the loop log. A failed append is ignored.
    fn log_event(&self, kind: &str, level: pipeline::loop_log::LoopLevel, msg: String) {
        let phase = FINALIZE_REVIEW_PHASE;
        let (workdir, args, outcome) = (self.workdir, &self.args, &self.outcome);
        let event = pipeline::loop_log::LoopEvent {
            time: gal_foundation::time::now_timestamp(),
            task: phase.to_string(),
            phase: phase.to_string(),
            role: args.phase.role().to_string(),
            kind: kind.to_string(),
            level,
            msg,
            log_ptr: outcome.log_path.as_ref().map(|p| p.display().to_string()),
        };
        let dir = workdir
            .join(".dev")
            .join("pipeline")
            .join(gal_foundation::time::utc_date_compact());
        let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
    }

    /// Record a semantic failure of this dispatch and stop the review.
    fn stop(&self, msg: String) -> ExitCode {
        let phase = FINALIZE_REVIEW_PHASE;
        let (workdir, args, outcome) = (self.workdir, &self.args, &self.outcome);
        log_semantic_failure(
            workdir,
            phase,
            phase,
            args.phase.role(),
            &msg,
            outcome.log_path.as_ref(),
        );
        eprintln!("gal pipeline: finalize-review stops: {msg}");
        ExitCode::Error
    }
}

/// Take the prompt writer lease and the prompt backup snapshot.
pub(super) fn acquire_review_lease(
    run: &ReviewRun<'_>,
) -> Result<(PipelinePromptLease, PromptSnapshot), ExitCode> {
    let workdir = run.req.workdir;
    let phase = FINALIZE_REVIEW_PHASE;
    let pair = &run.setup.pair;
    let receipt_file = &run.setup.receipt_file;
    let attempt_token = run.attempt_token;
    let mut prompt_lease = PipelinePromptLease(None);
    prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
        workdir,
        &pair.prompt,
        Some(receipt_file),
        attempt_token,
    ) {
        Ok(lease) => Some(lease),
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return Err(ExitCode::Error);
        }
    };
    let Some(prompt_snapshot) = snapshot_prompt(workdir, &pair.prompt, phase, phase) else {
        eprintln!(
            "gal pipeline: execution prompt snapshot is unavailable for '{}'; refusing to start a review that cannot be placed",
            pair.prompt.display()
        );
        return Err(ExitCode::Error);
    };
    Ok((prompt_lease, prompt_snapshot))
}

/// Build the dispatch arguments and the attempt context of the review.
pub(super) fn build_review_dispatch(
    run: &ReviewRun<'_>,
) -> Result<(dispatch::cli::DispatchArgs, AttemptContext), ExitCode> {
    let req = run.req;
    let workdir = run.req.workdir;
    let phase = FINALIZE_REVIEW_PHASE;
    let pair = &run.setup.pair;
    let receipt_file = &run.setup.receipt_file;
    let attempt_token = run.attempt_token;
    let command = &run.setup.command;
    let raw_args = vec![
        "--phase".to_string(),
        phase.to_string(),
        "--task".to_string(),
        phase.to_string(),
        "--workdir".to_string(),
        workdir.display().to_string(),
        "--receipt".to_string(),
        receipt_file.display().to_string(),
    ];
    let mut args = match dispatch::cli::parse_args(&raw_args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("gal pipeline: {e}");
            return Err(ExitCode::Usage);
        }
    };
    args.log_dir_override = match resolve_log_dir_override(workdir, Some(&pair.prompt), Some(phase))
    {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return Err(ExitCode::Error);
        }
    };
    if let Some(dir) = &args.log_dir_override {
        let _ = std::fs::create_dir_all(dir);
    }
    args.contract_provenance = Some(ContractProvenance {
        path: command.path.clone(),
        source: command.source.clone(),
    });
    let attempt_context = AttemptContext {
        attempt_token: Some(attempt_token.to_string()),
        canonical_prompt: Some(pair.prompt.clone()),
        ..AttemptContext::default()
    };
    let attempt_context = req
        .one_shot_route
        .clone()
        .map(|binding| attempt_context.clone().with_routed_binding(binding))
        .unwrap_or(attempt_context);
    Ok((args, attempt_context))
}

/// Launch the review dispatch and record its usage. A run that never started a provider releases
/// its lease on return, and any other run without confirmed cleanup keeps it.
pub(super) fn launch_review(
    run: &ReviewRun<'_>,
    args: &dispatch::cli::DispatchArgs,
    attempt_context: &AttemptContext,
    prompt_lease: &mut PipelinePromptLease,
) -> dispatch::run::DispatchOutcome {
    let pair = &run.setup.pair;
    let spec = &run.setup.spec;
    let attempt_token = run.attempt_token;
    let effective_custody = run.custody;
    let (outcome, route, selected) = run_expected_dispatch(
        args,
        spec,
        Some(attempt_context),
        Some(&pair.prompt),
        attempt_token,
        effective_custody,
    );
    capture_dispatch_usage(
        args,
        Some(attempt_context),
        route.as_ref(),
        Some(&pair.prompt),
        attempt_token,
        &outcome,
        selected.as_ref(),
    );
    #[cfg(test)]
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    // A run that never started a provider left nothing to clean up, so its lease is
    // released on return. Any other run without confirmed cleanup keeps the lease.
    let provider_never_started = outcome.evidence.provider_started == Some(false);
    if !provider_never_started
        && !matches!(
            outcome.evidence.cleanup,
            dispatch::dispatch::CleanupDisposition::Confirmed
        )
    {
        if let Some(lease) = prompt_lease.0.as_mut() {
            lease.retain();
        }
    }
    outcome
}

/// Check that the attempt completed and carries its own evidence.
pub(super) fn check_review_attempt(
    run: &ReviewRun<'_>,
    attempt: &DispatchedReview<'_>,
) -> Result<(), ExitCode> {
    let attempt_token = run.attempt_token;
    let args = &attempt.args;
    let outcome = &attempt.outcome;
    if let Some(state) = &outcome.terminal_state {
        let state_str = state.as_str();
        let (kind, level) = pipeline::loop_log::classify_dispatch(state_str);
        attempt.log_event(
            kind,
            level,
            format!("dispatch {state_str} (exit {})", outcome.exit_code),
        );
    }
    // Every degrade reason, including an invalid route and an unavailable executor,
    // stops the review. Finalize review has no same-runtime fallback.
    if outcome.exit_code == 2 {
        let reason = outcome.reason.as_deref().unwrap_or("unknown");
        return Err(attempt.stop(format!(
            "dispatch did not start the review (reason={reason}); there is no same-runtime fallback"
        )));
    }
    let completed = outcome
        .terminal_state
        .as_ref()
        .is_some_and(|state| state.as_str() == "completed");
    if outcome.exit_code != 0 || !completed {
        let state = outcome
            .terminal_state
            .as_ref()
            .map_or("none", |state| state.as_str());
        return Err(attempt.stop(format!(
            "dispatch ended in state '{state}' with exit {}",
            outcome.exit_code
        )));
    }

    // A completed attempt must carry its own evidence. Anything missing blocks
    // writeback, because a prompt edit made without it cannot be told from a forgery.
    if !matches!(
        outcome.evidence.cleanup,
        dispatch::dispatch::CleanupDisposition::Confirmed
    ) {
        return Err(attempt.stop("attempt cleanup was not confirmed".to_string()));
    }
    if outcome.evidence.attempt_id.as_deref() != Some(attempt_token) {
        return Err(
            attempt.stop("attempt identity evidence does not match this dispatch".to_string())
        );
    }
    if outcome
        .evidence
        .provider_session
        .as_ref()
        .is_none_or(|session| session.session_id.trim().is_empty())
    {
        return Err(attempt.stop("provider session evidence is missing".to_string()));
    }
    let expected_log_dir = args
        .log_dir_override
        .as_ref()
        .and_then(|dir| std::fs::canonicalize(dir).ok());
    let actual_log_dir = outcome
        .log_path
        .as_ref()
        .and_then(|path| path.parent())
        .and_then(|dir| std::fs::canonicalize(dir).ok());
    if expected_log_dir.is_none() || expected_log_dir != actual_log_dir {
        return Err(
            attempt.stop("attempt log is missing or outside the finalize-review scope".to_string())
        );
    }
    Ok(())
}

/// Place the delivered review into the prompt and record the approval and the round ledger.
pub(super) fn place_review(
    run: &ReviewRun<'_>,
    attempt: &DispatchedReview<'_>,
    prompt_snapshot: &PromptSnapshot,
    prompt_lease: &mut PipelinePromptLease,
) -> Result<(), ExitCode> {
    let workdir = run.req.workdir;
    let pair = &run.setup.pair;
    let spec = &run.setup.spec;
    let selection = &run.setup.selection;
    let claims = &run.setup.claims;
    let receipt_file = &run.setup.receipt_file;
    let outcome = &attempt.outcome;
    let prompt_after = match std::fs::read(&pair.prompt) {
        Ok(bytes) => bytes,
        Err(e) => return Err(attempt.stop(format!("execution prompt cannot be re-read: {e}"))),
    };
    let current_selection = std::str::from_utf8(&prompt_after).ok().and_then(|text| {
        crate::commands::documentation_verification::select_finalize(workdir, &pair.prompt, text)
            .ok()
    });
    if current_selection.as_ref() != Some(selection) {
        return Err(attempt
            .stop("review selection changed; reselect and re-verify before placement".into()));
    }
    if let Err(message) =
        recheck_finalize_evidence_view(workdir, &pair.prompt, &selection.binding(), spec)
    {
        return Err(attempt.stop(message));
    }
    if let Some(msg) = prompt_mutation_msg(prompt_snapshot, &prompt_after) {
        attempt.log_event(
            "prompt-mutated",
            pipeline::loop_log::LoopLevel::Error,
            msg.clone(),
        );
        return Err(attempt.stop(msg));
    }
    let Some(receipt_snapshot) = outcome.evidence.receipt_snapshot.as_ref() else {
        return Err(attempt.stop(format!(
            "dispatch did not produce an integrity-checked receipt snapshot for '{}'",
            receipt_file.display()
        )));
    };
    let receipt_bytes = match attempt_receipt_bytes(receipt_snapshot, receipt_file) {
        Ok(bytes) => bytes,
        Err(msg) => {
            // Keep the prompt lease so a later attempt cannot turn stale evidence
            // into a successful placement.
            if let Some(lease) = prompt_lease.0.as_mut() {
                lease.retain();
            }
            return Err(attempt.stop(msg));
        }
    };
    let rendered = match render_validated_finalize_review(
        &prompt_snapshot.bytes,
        receipt_bytes,
        workdir,
        pipeline::finalize_review::ReviewIndependenceRule::MustBeFull,
        &selection.documentation_commands,
        claims.as_ref(),
    ) {
        Ok(rendered) => rendered,
        Err(msg) => return Err(attempt.stop(msg)),
    };
    if let Err(e) = crate::commands::finalize_check::publish_review_approval(
        workdir,
        &pair.prompt,
        &selection.binding(),
        receipt_bytes,
        &String::from_utf8_lossy(&rendered),
    ) {
        return Err(attempt.stop(format!("failed to record the review approval: {e}")));
    }
    if let Err(e) = atomic_prompt_write(&pair.prompt, &rendered) {
        return Err(attempt.stop(format!(
            "failed to atomically write prompt file '{}': {e}",
            pair.prompt.display()
        )));
    }
    // The ledger moves after the prompt holds the table that it points to.
    if let Some(claims) = &claims {
        if let Err(e) = claims.review_claims_record(&String::from_utf8_lossy(&rendered)) {
            return Err(attempt.stop(format!(
                "failed to record the review in the round ledger: {e}"
            )));
        }
    }
    Ok(())
}

/// Release the prompt lease and report the placement.
pub(super) fn finish_review(
    run: &ReviewRun<'_>,
    prompt_lease: &mut PipelinePromptLease,
) -> ExitCode {
    let pair = &run.setup.pair;
    let receipt_text = &run.setup.receipt_text;
    if let Some(lease) = prompt_lease.0.as_mut() {
        if let Err(error) = lease.release_confirmed() {
            eprintln!("gal pipeline: prompt lease cleanup remains unconfirmed: {error}");
            return ExitCode::Error;
        }
    }
    println!(
        "gal pipeline: finalize-review placed '{}' in '{}' (independence: {}); finalize interprets the verdict",
        receipt_text,
        pair.prompt.display(),
        pipeline::finalize_review::DISPATCHED_REVIEW_INDEPENDENCE
    );
    ExitCode::Success
}
