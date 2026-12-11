//! The host-subagent branch of a finalize review: abandon, close and open of a host attempt.

use super::*;

/// Run the host attempt that the preflight pin selects: abandon it, close it or open it.
pub(super) fn run_host_review(run: &ReviewRun<'_>, pin: Option<PreflightPin>) -> ExitCode {
    let req = run.req;
    let workdir = run.req.workdir;
    let phase = FINALIZE_REVIEW_PHASE;
    let scope = &run.setup.scope;
    let Some(pin) = pin else {
        eprintln!("gal pipeline: finalize-review host pin has no host");
        return ExitCode::Error;
    };
    let Some(host) = pin.host.as_deref() else {
        eprintln!("gal pipeline: finalize-review host pin has no host");
        return ExitCode::Error;
    };
    let task_scope_dir = workdir.join(".dev/pipeline").join(scope).join(phase);
    if let Some(attempt_id) = req.abandon_attempt {
        return abandon_host_review(run, &task_scope_dir, host, attempt_id);
    }
    if let Some(attempt_id) = req.close_attempt {
        return close_host_review(run, &task_scope_dir, host, attempt_id);
    }
    open_host_review(run, &task_scope_dir, host, pin.run_id)
}

/// Abandon a host attempt. A coordinator-owned attempt cannot be abandoned here.
fn abandon_host_review(
    run: &ReviewRun<'_>,
    task_scope_dir: &Path,
    host: &str,
    attempt_id: &str,
) -> ExitCode {
    let workdir = run.req.workdir;
    let phase = FINALIZE_REVIEW_PHASE;
    let scope = &run.setup.scope;
    let coordinator = workdir
        .join(".dev/pipeline")
        .join(scope)
        .join("coordinator.json");
    if coordinator.exists() {
        eprintln!("gal pipeline: legacy abandon cannot consume coordinator-owned host attempts");
        return ExitCode::Error;
    }
    match dispatch::run::abandon_host_attempt(
        workdir,
        task_scope_dir,
        phase,
        attempt_id,
        phase,
        phase,
        host,
        &dispatch::run::HostAttemptAbandonHooks::default(),
    ) {
        Ok(()) => ExitCode::Success,
        Err(error) => {
            eprintln!("gal pipeline: host abandon failed: {error}");
            ExitCode::Error
        }
    }
}

/// Close a host attempt and place its review. A coordinator-owned attempt cannot be closed here.
fn close_host_review(
    run: &ReviewRun<'_>,
    task_scope_dir: &Path,
    host: &str,
    attempt_id: &str,
) -> ExitCode {
    let req = run.req;
    let workdir = run.req.workdir;
    let phase = FINALIZE_REVIEW_PHASE;
    let pair = &run.setup.pair;
    let scope = &run.setup.scope;
    let selection = &run.setup.selection;
    if workdir
        .join(".dev/pipeline")
        .join(scope)
        .join("coordinator.json")
        .exists()
    {
        eprintln!("gal pipeline: legacy close cannot consume coordinator-owned host attempts");
        return ExitCode::Error;
    }
    let mut placement = |bytes: &[u8]| -> Result<(), dispatch::run::HostAttemptPlacementFailure> {
        let path = dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
            task_scope_dir,
            attempt_id,
        )
        .map_err(|error| rejected_host_placement(error.to_string()))?;
        let state = dispatch::host_attempt_state::HostAttemptState::load(&path, attempt_id)
            .map_err(|error| rejected_host_placement(error.to_string()))?;
        let snapshot = std::fs::read(&state.snapshot_path)
            .map_err(|error| rejected_host_placement(error.to_string()))?;
        if Some(format!("{:x}", Sha256::digest(&snapshot))) != state.snapshot_sha256 {
            return Err(rejected_host_placement(
                "persisted prompt snapshot digest mismatch",
            ));
        }
        let original_spec = std::fs::read(&state.spec_path)
            .map_err(|error| rejected_host_placement(error.to_string()))?;
        if format!("{:x}", Sha256::digest(&original_spec)) != state.spec_sha256
            || std::str::from_utf8(&original_spec).ok().and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("Selection binding: "))
            }) != Some(selection.binding().as_str())
        {
            return Err(rejected_host_placement(
                "review selection changed; reselect and re-verify",
            ));
        }
        recheck_finalize_evidence_view(
            workdir,
            &pair.prompt,
            &selection.binding(),
            &String::from_utf8_lossy(&original_spec),
        )
        .map_err(rejected_host_placement)?;
        let snapshot_text = String::from_utf8_lossy(&snapshot);
        let claims = match selection.head.as_deref() {
            Some(head) => crate::commands::finalize_check::review_claims_load(
                workdir,
                &pair.prompt,
                &snapshot_text,
                head,
            )
            .map_err(rejected_host_placement)?,
            None => None,
        };
        let rendered = render_validated_finalize_review(
            &snapshot,
            bytes,
            workdir,
            pipeline::finalize_review::ReviewIndependenceRule::MustBeHostSubagent,
            &selection.documentation_commands,
            claims.as_ref(),
        )
        .map_err(rejected_host_placement)?;
        crate::commands::finalize_check::publish_review_approval(
            workdir,
            &pair.prompt,
            &selection.binding(),
            bytes,
            &String::from_utf8_lossy(&rendered),
        )
        .map_err(rejected_host_placement)?;
        atomic_prompt_write(&pair.prompt, &rendered)
            .map_err(|error| uncertain_host_placement(error.to_string()))?;
        // The ledger moves after the prompt holds the table that it points to.
        match &claims {
            Some(claims) => claims
                .review_claims_record(&String::from_utf8_lossy(&rendered))
                .map_err(uncertain_host_placement),
            None => Ok(()),
        }
    };
    close_legacy_host_attempt(
        workdir,
        task_scope_dir,
        phase,
        phase,
        host,
        req.host_session.unwrap_or(""),
        attempt_id,
        &mut placement,
    )
}

/// Open a host attempt. The host runs the review and closes the attempt later.
fn open_host_review(
    run: &ReviewRun<'_>,
    task_scope_dir: &Path,
    host: &str,
    run_id: String,
) -> ExitCode {
    let req = run.req;
    let workdir = run.req.workdir;
    let phase = FINALIZE_REVIEW_PHASE;
    let pair = &run.setup.pair;
    let spec = &run.setup.spec;
    let receipt_file = &run.setup.receipt_file;
    let attempt_token = run.attempt_token;
    let effective_custody = run.custody;
    if !req.host_dispatch {
        eprintln!(
                "gal pipeline: host open requires --dispatch host-subagent and a host-subagent preflight pin"
            );
        return ExitCode::Usage;
    }
    let Some(snapshot) = snapshot_prompt(workdir, &pair.prompt, phase, phase) else {
        eprintln!("gal pipeline: mandatory prompt backup snapshot could not be created");
        return ExitCode::Error;
    };
    let raw_args = vec![
        "--phase".into(),
        phase.into(),
        "--task".into(),
        phase.into(),
        "--workdir".into(),
        workdir.display().to_string(),
        "--receipt".into(),
        receipt_file.display().to_string(),
    ];
    let mut args = match dispatch::cli::parse_args(&raw_args) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return ExitCode::Usage;
        }
    };
    if let Err(code) = prepare_legacy_host_open(
        &mut args,
        workdir,
        task_scope_dir,
        &pair.prompt,
        phase,
        host,
        run_id,
        attempt_token,
        &snapshot,
        spec,
        receipt_file.to_str(),
        None,
        None,
        None,
    ) {
        return code;
    }
    let (outcome, route, selected) = run_expected_dispatch(
        &args,
        spec,
        None,
        Some(&pair.prompt),
        attempt_token,
        effective_custody,
    );
    capture_dispatch_usage(
        &args,
        None,
        route.as_ref(),
        Some(&pair.prompt),
        attempt_token,
        &outcome,
        selected.as_ref(),
    );
    if outcome.exit_code == 0 {
        return ExitCode::Success;
    }
    eprintln!(
        "gal pipeline: host open failed: {}",
        outcome.reason.as_deref().unwrap_or("unknown")
    );
    ExitCode::Error
}
