use super::*;

mod host;
mod routed;

use host::run_host_review;
use pipeline::preflight_pin::PreflightPin;
use routed::{
    acquire_review_lease, build_review_dispatch, check_review_attempt, finish_review,
    launch_review, place_review, DispatchedReview,
};

/// Inputs of one plan-level review dispatch, as parsed from `gal pipeline`.
pub(super) struct FinalizeReviewRequest<'a> {
    pub(super) input_path: &'a Path,
    pub(super) input_kind: PipelineInput,
    pub(super) workdir: &'a Path,
    pub(super) task_override: Option<&'a str>,
    pub(super) receipt_override: Option<&'a str>,
    pub(super) fix_mode: bool,
    pub(super) host_dispatch: bool,
    pub(super) close_attempt: Option<&'a str>,
    pub(super) abandon_attempt: Option<&'a str>,
    pub(super) host_session: Option<&'a str>,
    pub(super) one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    pub(super) custody: Option<&'a crate::commands::run_state::custody::OperationCustody>,
}

/// The two files a plan-level review reads and writes, resolved from either input form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlanPair {
    pub(super) prompt: PathBuf,
    pub(super) source: PathBuf,
}

/// Resolve the paired execution prompt and source plan for a prompt or source-plan
/// input. Both files must exist: the review reads the source plan and writes the prompt.
pub(super) fn resolve_plan_pair(
    input_path: &Path,
    kind: PipelineInput,
) -> Result<PlanPair, String> {
    let (prompt, source) = match kind {
        PipelineInput::Prompt => {
            let text = input_path.to_string_lossy().replace('\\', "/");
            let stem = text
                .strip_suffix(".prompt.md")
                .ok_or_else(|| format!("'{}' is not an execution prompt", input_path.display()))?;
            (
                input_path.to_path_buf(),
                PathBuf::from(format!("{stem}.md")),
            )
        }
        PipelineInput::SourcePlan => {
            let prompt = paired_prompt_path(input_path).ok_or_else(|| {
                format!(
                    "cannot derive a prompt path from '{}'",
                    input_path.display()
                )
            })?;
            (prompt, input_path.to_path_buf())
        }
        PipelineInput::RawSpec => {
            return Err("finalize-review takes an execution prompt or its paired source plan, not a raw spec".to_string());
        }
    };
    for (label, path) in [("execution prompt", &prompt), ("source plan", &source)] {
        if !path.is_file() {
            return Err(format!(
                "finalize-review needs the paired {label}, but '{}' does not exist",
                path.display()
            ));
        }
    }
    Ok(PlanPair { prompt, source })
}

/// Verify an existing coordinator execution binding without writing the coordinator.
/// No coordinator, or one that carries no binding, leaves nothing to verify. A
/// coordinator that cannot be read, names another plan, or binds another worktree or
/// executable stops the review before any executor starts. A review never rebinds.
pub(super) fn verify_existing_coordinator_binding(
    workdir: &Path,
    scope: &str,
) -> Result<(), String> {
    let path = workdir
        .join(".dev")
        .join("pipeline")
        .join(scope)
        .join("coordinator.json");
    if !path.exists() {
        return Ok(());
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("coordinator unavailable: {e}"))?;
    let state: pipeline::coordinator::CoordinatorState =
        serde_json::from_slice(&bytes).map_err(|e| format!("coordinator malformed: {e}"))?;
    let Some(bound) = state.execution_binding.as_ref() else {
        return Ok(());
    };
    if state.plan_scope != scope {
        return Err(format!(
            "coordinator names plan scope '{}', not '{scope}'",
            state.plan_scope
        ));
    }
    let worktree = std::fs::canonicalize(pipeline::support::worktree_root::resolve_worktree_root(
        workdir,
    ))
    .map_err(|e| format!("worktree unavailable: {e}"))?;
    let executable = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("executable resolution failed: {e}"))?;
    let expected = crate::commands::run_state::run_binding::coordinator_execution_binding(
        scope,
        &worktree,
        &executable,
    )?;
    if *bound != expected {
        return Err("coordinator execution binding mismatch".to_string());
    }
    Ok(())
}

/// How the review spec line that names the evidence view starts.
pub(super) const FINALIZE_EVIDENCE_LINE: &str = "Evidence view: path=";

/// Checks the evidence view of the gate against the current selection, and against the digest of
/// a spec when one is given. Returns the path of the view relative to `workdir` and its digest.
pub(super) fn check_finalize_evidence_view(
    workdir: &Path,
    prompt: &Path,
    binding: &str,
    expected_sha256: Option<&str>,
) -> Result<(String, String), String> {
    let path = crate::commands::finalize_check::review_evidence_view_path(workdir, prompt)?;
    let relative = path
        .strip_prefix(workdir)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    let rerun = |cause: &str| {
        format!(
            "finalize review evidence view {relative} {cause}; rerun gal finalize-check before review"
        )
    };
    let bytes =
        std::fs::read(&path).map_err(|error| rerun(&format!("is unavailable ({error})")))?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    if expected_sha256.is_some_and(|expected| expected != sha256) {
        return Err(rerun("changed after the review spec was produced"));
    }
    let recorded = std::str::from_utf8(&bytes).ok().and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("Selection binding: "))
    });
    if recorded != Some(binding) {
        return Err(rerun("does not hold the binding of the current selection"));
    }
    Ok((relative, sha256))
}

/// Checks the view again before a review is placed, with the digest that its spec names.
pub(super) fn recheck_finalize_evidence_view(
    workdir: &Path,
    prompt: &Path,
    binding: &str,
    spec: &str,
) -> Result<(), String> {
    let expected = spec
        .lines()
        .find_map(|line| line.strip_prefix(FINALIZE_EVIDENCE_LINE))
        .and_then(|line| line.split_once(" sha256="))
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .ok_or("the review spec names no evidence view; rerun gal finalize-check before review")?;
    check_finalize_evidence_view(workdir, prompt, binding, Some(expected)).map(|_| ())
}

/// Assemble the fresh-context review spec. Returns the spec markdown and the finalize
/// command source it was cut from. Every missing or malformed input is an error here,
/// before any lease or executor exists.
pub(super) fn build_finalize_review_spec(
    pair: &PlanPair,
    workdir: &Path,
    scope: &str,
    receipt_rel: &str,
    require_view: bool,
) -> Result<
    (
        String,
        ResolvedContract,
        crate::commands::documentation_verification::FinalizeVerificationSelection,
        Option<crate::commands::finalize_check::ReviewClaims>,
    ),
    String,
> {
    let plan_body = std::fs::read_to_string(&pair.source).map_err(|e| {
        format!(
            "failed to read source plan '{}': {e}",
            pair.source.display()
        )
    })?;
    let sources = pipeline::task_spec::extract_finalize_review_sources(&plan_body)
        .map_err(|e| format!("source plan '{}': {e}", pair.source.display()))?;
    let command = resolve_authoritative_finalize_command(workdir).map_err(|e| e.message())?;
    let prompt_text = std::fs::read_to_string(&pair.prompt).map_err(|error| error.to_string())?;
    let selection = crate::commands::documentation_verification::select_finalize(
        workdir,
        &pair.prompt,
        &prompt_text,
    )?;
    // An abandoned attempt launches nothing, so it needs no view.
    let evidence_view = if require_view {
        let (path, sha256) =
            check_finalize_evidence_view(workdir, &pair.prompt, &selection.binding(), None)?;
        format!(
            "{FINALIZE_EVIDENCE_LINE}{path} sha256={sha256} Read this view first. It holds the commands, unit results, output and fixed-range diff that the gate recorded, so you do not need to rerun a verification command. Check HEAD, tree and common base against the view and the Selection binding line at the start and at the end of the review, and do not approve when the binding does not match."
        )
    } else {
        "No evidence view: this attempt is abandoned.".to_string()
    };
    // An abandoned attempt places no review, so it reads no claims table.
    let claims = match selection.head.as_deref().filter(|_| require_view) {
        Some(head) => crate::commands::finalize_check::review_claims_load(
            workdir,
            &pair.prompt,
            &prompt_text,
            head,
        )?,
        None => None,
    };
    // The commits of the other plans of the branch. An abandoned attempt places no review.
    let excluded = if require_view {
        crate::commands::finalize_scope::review_exclusion(workdir, &pair.prompt, &prompt_text)?
    } else {
        None
    };
    let excluded_line = excluded
        .map(|commits| {
            let listed = if commits.is_empty() {
                "none".to_string()
            } else {
                commits.join(" ")
            };
            format!("\nExcluded member commits: {listed}\n")
        })
        .unwrap_or_default();
    let claims_instruction = claims
        .as_ref()
        .map(crate::commands::finalize_check::ReviewClaims::review_claims_instruction)
        .unwrap_or_default();
    let mut contract_body = command.body.clone();
    let contract_end = "<!-- gal:finalize-review-contract:end -->";
    let range = selection.comparison_range().unwrap_or_else(|| "unavailable: full verification required; establish a fixed base before approving review".into());
    let bound_contract = format!(
        "\n**Verified review selection.** Review HEAD {}. Compare the fixed Git range `{range}`. Confirm HEAD, its tree, and the common base still match this binding at the start and at the end of the review and before approving it. If any of them moves, stop and request reselection and fresh verification. The integration branch tip may move. Finalize checks it when it merges that branch.\n\nSelection binding: {}\n{claims_instruction}{excluded_line}\n{contract_end}",
        selection.head.as_deref().unwrap_or("unknown"),
        selection.binding()
    );
    contract_body = contract_body.replacen(contract_end, &bound_contract, 1);
    let source_rel = prompt_identity_relative_to_workdir(&pair.source, workdir)?;
    let slug = plan_slug_from_path(&pair.prompt).unwrap_or_else(|| scope.to_string());
    let generated = gal_foundation::time::now_timestamp();
    let branch = git_capture_in(workdir, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let head = git_capture_in(workdir, &["rev-parse", "--verify", "HEAD^{commit}"]);
    let contract_source = format!("{} ({} tier)", command.path.display(), command.source);
    let spec = pipeline::task_spec::assemble_finalize_review_spec(
        &pipeline::task_spec::FinalizeReviewSpecInput {
            plan_slug: &slug,
            source_plan_path: &source_rel,
            generated: &generated,
            git_branch: &branch,
            git_head: &head,
            sources: &sources,
            contract_body: &contract_body,
            contract_source: &contract_source,
            evidence_view: &evidence_view,
            receipt_path: receipt_rel,
        },
    )
    .map_err(|e| format!("finalize-review spec assembly failed: {e}"))?;
    Ok((spec.markdown, command, selection, claims))
}

/// Place a delivered review into the prompt text. The candidate is rendered in memory,
/// judged by the same evaluator the hygiene check uses with the dispatched
/// independence rule, and returned only when it passes. The prompt file is untouched.
/// With a claims table, the receipt must give every requested row a verdict, and the
/// placed review holds the full claims table.
pub(super) fn render_validated_finalize_review(
    prompt_bytes: &[u8],
    receipt_bytes: &[u8],
    repo_root: &Path,
    independence: pipeline::finalize_review::ReviewIndependenceRule,
    selected: &[String],
    claims: Option<&crate::commands::finalize_check::ReviewClaims>,
) -> Result<Vec<u8>, String> {
    let payload = match claims {
        Some(claims) => std::str::from_utf8(receipt_bytes)
            .map_err(|error| format!("review receipt is not valid UTF-8: {error}"))
            .and_then(|receipt| claims.review_claims_payload(receipt))
            .map_err(|error| format!("finalize review claims format error: {error}"))?
            .into_bytes(),
        None => receipt_bytes.to_vec(),
    };
    let rendered = pipeline::task_spec::render_finalize_review_writeback(prompt_bytes, &payload)
        .map_err(|e| format!("rendering finalize review failed: {e}"))?;
    let candidate = std::str::from_utf8(&rendered)
        .map_err(|e| format!("rendered prompt is not valid UTF-8: {e}"))?;
    let verdict = crate::commands::finalize_check::evaluate_finalize_review_for_selection(
        candidate,
        repo_root,
        independence,
        Some(selected),
    );
    if verdict.state != pipeline::receipt::CheckState::Pass {
        return Err(format!(
            "finalize review failed {}: {}",
            verdict.name, verdict.summary
        ));
    }
    Ok(rendered)
}

/// `gal pipeline <prompt|source-plan> --phase finalize-review`: dispatch the
/// plan-level Sequence 1 review to the AUDITOR route and place its receipt under
/// `## Review Results`. A host-subagent preflight pin opens a host attempt instead.
/// Every stop exits with an error or usage code, and no stop allows an in-session review.
pub(super) fn run_finalize_review(req: &FinalizeReviewRequest<'_>) -> ExitCode {
    match review_phase(req) {
        Ok(code) | Err(code) => code,
    }
}

/// What a prepared review reads and never changes.
pub(super) struct ReviewSetup {
    pub(super) pair: PlanPair,
    pub(super) scope: String,
    pub(super) owned_custody: Option<crate::commands::run_state::custody::OperationCustody>,
    pub(super) receipt_text: String,
    pub(super) receipt_file: PathBuf,
    pub(super) spec: String,
    pub(super) command: ResolvedContract,
    pub(super) selection:
        crate::commands::documentation_verification::FinalizeVerificationSelection,
    pub(super) claims: Option<crate::commands::finalize_check::ReviewClaims>,
}

/// A prepared review with the values that name this attempt.
pub(super) struct ReviewRun<'a> {
    pub(super) req: &'a FinalizeReviewRequest<'a>,
    pub(super) setup: &'a ReviewSetup,
    pub(super) attempt_token: &'a str,
    pub(super) custody: Option<&'a crate::commands::run_state::custody::OperationCustody>,
}

/// The steps of a finalize review. An `Err` ends the review with that exit code.
fn review_phase(req: &FinalizeReviewRequest<'_>) -> Result<ExitCode, ExitCode> {
    check_review_flags(req)?;
    let setup = prepare_review(req)?;
    let attempt_token = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let run = ReviewRun {
        req,
        setup: &setup,
        attempt_token: &attempt_token,
        custody: req.custody.or(setup.owned_custody.as_ref()),
    };
    let (resolved, pin) = resolve_review_dispatch(&run)?;
    if resolved == dispatch::stage::DispatchMode::HostSubagent {
        return Ok(run_host_review(&run, pin));
    }
    let (mut prompt_lease, prompt_snapshot) = acquire_review_lease(&run)?;
    let (args, attempt_context) = build_review_dispatch(&run)?;
    let outcome = launch_review(&run, &args, &attempt_context, &mut prompt_lease);
    let attempt = DispatchedReview {
        workdir: req.workdir,
        args,
        outcome,
    };
    check_review_attempt(&run, &attempt)?;
    place_review(&run, &attempt, &prompt_snapshot, &mut prompt_lease)?;
    Ok(finish_review(&run, &mut prompt_lease))
}

/// Refuse the flags that a plan-level review does not take.
fn check_review_flags(req: &FinalizeReviewRequest<'_>) -> Result<(), ExitCode> {
    if req.task_override.is_some() {
        eprintln!("gal pipeline: --phase finalize-review is plan-level and takes no --task");
        return Err(ExitCode::Usage);
    }
    if req.fix_mode {
        eprintln!("gal pipeline: --fix does not apply to --phase finalize-review");
        return Err(ExitCode::Usage);
    }
    if req.receipt_override.is_some() {
        eprintln!(
            "gal pipeline: --phase finalize-review writes its designated receipt only and takes no --receipt"
        );
        return Err(ExitCode::Usage);
    }
    if req.input_kind == PipelineInput::RawSpec {
        eprintln!(
            "gal pipeline: --phase finalize-review takes an execution prompt or its paired source plan, not a raw spec"
        );
        return Err(ExitCode::Usage);
    }
    Ok(())
}

/// Resolve the plan, the custody, the receipt path and the review spec before any lease exists.
fn prepare_review(req: &FinalizeReviewRequest<'_>) -> Result<ReviewSetup, ExitCode> {
    let phase = FINALIZE_REVIEW_PHASE;
    let workdir = req.workdir;
    let pair = match resolve_plan_pair(req.input_path, req.input_kind) {
        Ok(pair) => pair,
        Err(message) => {
            eprintln!("gal pipeline: {message}");
            return Err(ExitCode::Error);
        }
    };
    let scope = match resolve_scope(&pair.prompt) {
        Ok(scope) => scope,
        Err(message) => {
            eprintln!("gal pipeline: {message}");
            return Err(ExitCode::Error);
        }
    };
    let owned_custody = match acquire_pipeline_entry_custody(workdir, &pair.prompt, req.custody) {
        Ok(token) => token,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return Err(ExitCode::Error);
        }
    };
    if let Err(message) = verify_existing_coordinator_binding(workdir, &scope) {
        eprintln!("gal pipeline: finalize-review stops before launch: {message}");
        return Err(ExitCode::Error);
    }
    let receipt_rel = match resolve_receipt_path(
        Some(&pair.prompt),
        Some(phase),
        "finalize-review.receipt.md",
    ) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("gal pipeline: {message}");
            return Err(ExitCode::Error);
        }
    };
    let receipt_text = receipt_rel.to_string_lossy().replace('\\', "/");
    let receipt_file = workdir.join(&receipt_rel);
    let (spec, command, selection, claims) = match build_finalize_review_spec(
        &pair,
        workdir,
        &scope,
        &receipt_text,
        req.abandon_attempt.is_none(),
    ) {
        Ok(built) => built,
        Err(message) => {
            eprintln!("gal pipeline: {message}");
            return Err(ExitCode::Error);
        }
    };
    Ok(ReviewSetup {
        pair,
        scope,
        owned_custody,
        receipt_text,
        receipt_file,
        spec,
        command,
        selection,
        claims,
    })
}

/// Resolve how the review dispatches: routed or through a host-subagent pin.
/// The refusal for a host attempt flag under a routed review, which has no host attempt to close
/// or abandon.
pub(super) fn routed_flag_refusal(
    abandon_attempt: Option<&str>,
    close_attempt: Option<&str>,
) -> Option<&'static str> {
    if abandon_attempt.is_some() {
        Some("--abandon requires a host-subagent pin")
    } else if close_attempt.is_some() {
        Some("--close requires a host-subagent pin")
    } else {
        None
    }
}

fn resolve_review_dispatch(
    run: &ReviewRun<'_>,
) -> Result<
    (
        dispatch::stage::DispatchMode,
        Option<pipeline::preflight_pin::PreflightPin>,
    ),
    ExitCode,
> {
    let req = run.req;
    let workdir = run.req.workdir;
    let pair = &run.setup.pair;
    let selected_route = dispatch::routing::load_selected_route_default("AUDITOR");
    let pin = finalize_review_pin(workdir, &pair.prompt);
    let pinned_mode = pin.as_ref().map(|pin| match pin.dispatch_mode {
        pipeline::preflight_pin::DispatchMode::Routed => dispatch::stage::DispatchMode::Routed,
        pipeline::preflight_pin::DispatchMode::HostSubagent => {
            dispatch::stage::DispatchMode::HostSubagent
        }
    });
    let pinned_host = pin.as_ref().and_then(|pin| pin.host.as_deref());
    let resolved = match dispatch::run::resolve_dispatch_mode(
        dispatch::stage::Phase::FinalizeReview,
        &selected_route,
        pinned_mode,
        pinned_host,
    ) {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!(
                "gal pipeline: finalize-review stops: routing-invalid: {}",
                error.0
            );
            return Err(ExitCode::Error);
        }
    };
    match resolved {
        dispatch::stage::DispatchMode::Text => {
            eprintln!(
                "gal pipeline: finalize-review stops: {}",
                dispatch::run::FINALIZE_REVIEW_UNROUTED
            );
            return Err(ExitCode::Error);
        }
        dispatch::stage::DispatchMode::Routed => {
            if let Some(message) = routed_flag_refusal(req.abandon_attempt, req.close_attempt) {
                eprintln!("gal pipeline: {message}");
                return Err(ExitCode::Usage);
            }
        }
        dispatch::stage::DispatchMode::HostSubagent if req.one_shot_route.is_some() => {
            eprintln!(
                "gal pipeline: finalize-review under a host-subagent pin does not accept routed one-shot overrides"
            );
            return Err(ExitCode::Usage);
        }
        dispatch::stage::DispatchMode::HostSubagent => {}
    }
    Ok((resolved, pin))
}
