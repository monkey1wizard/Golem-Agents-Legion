use super::*;

pub(super) fn capture_dispatch_usage(
    args: &dispatch::cli::DispatchArgs,
    context: Option<&AttemptContext>,
    route: Option<&dispatch::routing::RouteEntry>,
    prompt: Option<&Path>,
    attempt_id: &str,
    outcome: &dispatch::run::DispatchOutcome,
    selected: Option<&SelectedIdentity>,
) {
    let published_host = outcome
        .log_path
        .as_deref()
        .and_then(crate::commands::usage_capture::read_host_attempt);
    let attempt_id = published_host
        .as_ref()
        .map_or(attempt_id, |state| state.attempt_id.as_str());
    let (run_id, plan_id) = match selected {
        Some(selected) => (selected.run_id.clone(), selected.plan_id.clone()),
        None => attempt_run_scope(&args.workdir, prompt, attempt_id),
    };
    let common_dir = match pipeline::support::git_dir::git_common_dir_in(&args.workdir) {
        Ok(path) => path,
        Err(error) => {
            eprintln!(
                "gal usage: no-common-dir for {attempt_id}: {error}; local log: {:?}",
                outcome.log_path
            );
            return;
        }
    };
    let binding = context.and_then(|context| context.one_shot_route.as_ref());
    let host_state = published_host.as_ref().or_else(|| {
        args.host_attempt
            .as_ref()
            .and_then(|options| options.state.as_ref())
    });
    let host_override = args
        .host_attempt
        .as_ref()
        .is_some_and(|options| options.one_shot_route.is_some());
    let mut attribution = crate::commands::usage_capture::AttemptAttribution {
        configured_model: route.map(|route| route.model.clone()),
        effort: route.and_then(|route| route.effort.clone()),
        role: Some(args.phase.role().into()),
        phase: args.phase.as_str().into(),
        task_id: (args.worker.is_none() && args.phase != dispatch::stage::Phase::FinalizeReview)
            .then(|| args.task.clone())
            .filter(|task| !task.is_empty()),
        session_id: outcome.session_id.clone(),
        route_source: Some(
            if binding.is_some() {
                "one-shot"
            } else if args.routing_path.is_some() {
                "routing-file"
            } else {
                "executor-routing"
            }
            .into(),
        ),
        one_shot_override: Some(binding.is_some() || host_override),
        source_plan: prompt.map(Path::to_path_buf),
        ..Default::default()
    };
    if let Some(state) = host_state {
        attribution.configured_model = Some(state.model.clone());
        attribution.effort = state.effort.clone();
        attribution.observed_model = state.observed_model.clone();
        attribution.observed_effort = state.observed_effort.clone();
        attribution.route_source = Some(
            if host_override {
                "explicit-one-shot"
            } else {
                &state.model_source
            }
            .into(),
        );
    }
    if let Err(error) = crate::commands::usage_capture::capture_native(
        &common_dir,
        &args.workdir,
        &run_id,
        &plan_id,
        attempt_id,
        &attribution,
        &outcome.usage,
    ) {
        eprintln!("gal usage: usage capture failed for attempt {attempt_id}: {error}");
    }
    capture_attempt_quota(
        &args.workdir,
        &common_dir,
        &run_id,
        &plan_id,
        attempt_id,
        &outcome.quota,
    );
}

pub(super) fn attempt_run_scope(
    workdir: &Path,
    prompt: Option<&Path>,
    attempt_id: &str,
) -> (String, String) {
    if let Some(prompt) = prompt {
        if let (Ok(pin), Some(plan_id)) = (
            read_preflight_pin(workdir, prompt),
            plan_slug_from_path(prompt),
        ) {
            return (pin.run_id, plan_id);
        }
    }
    let run_id = format!("standalone-{attempt_id}");
    eprintln!("gal usage: standalone run {run_id} for attempt {attempt_id}");
    (run_id, STANDALONE_PLAN_SCOPE.into())
}

/// Stores the bounded usage of one verified host child session under the attempt's run.
///
/// The run comes from the prompt's preflight pin, or from the standalone run of the attempt when
/// no pin is readable. The caller passes only a close that verified its session. The stored run
/// and count are printed on stderr. A failure is printed and never changes the close outcome.
pub(crate) fn capture_host_child_usage(
    workdir: &Path,
    prompt_path: &Path,
    attempt_id: &str,
    task_id: &str,
    phase: &str,
    started_at: &str,
    session_reference: &str,
) {
    let (run_id, plan_scope) = match read_preflight_pin(workdir, prompt_path) {
        Ok(pin) => match plan_slug_from_path(prompt_path) {
            Some(plan_id) => (pin.run_id, plan_id),
            None => {
                eprintln!(
                    "gal usage: usage not collected for attempt {attempt_id}: no plan id in the prompt path"
                );
                return;
            }
        },
        Err(_) => (
            format!("standalone-{attempt_id}"),
            STANDALONE_PLAN_SCOPE.to_owned(),
        ),
    };
    let common_dir = match pipeline::support::git_dir::git_common_dir_in(workdir) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("gal usage: usage not collected for attempt {attempt_id}: {message}");
            return;
        }
    };
    let canonical_worktree = match canonical_worktree_text(workdir) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("gal usage: usage not collected for attempt {attempt_id}: {error}");
            return;
        }
    };
    let Some(home) = gal_foundation::paths::user_home() else {
        eprintln!(
            "gal usage: usage not collected for attempt {attempt_id}: the home directory is unknown"
        );
        return;
    };
    let session = crate::commands::usage::ChildSession {
        run_id: &run_id,
        plan_scope: &plan_scope,
        canonical_worktree: &canonical_worktree,
        attempt_id,
        task_id,
        phase,
        started_at,
        session_reference,
        home: &home,
    };
    match crate::commands::usage::collect_child_attempt(&common_dir, &session) {
        Ok(added) => eprintln!(
            "gal usage: host session usage for attempt {attempt_id} stored under run {run_id}: {added} new observation(s)"
        ),
        Err(message) => {
            eprintln!("gal usage: usage not collected for attempt {attempt_id}: {message}");
        }
    }
}
