use super::*;

pub(super) fn expected_dispatch_route(
    args: &dispatch::cli::DispatchArgs,
    binding: Option<&dispatch::cli::RoutedRouteBinding>,
) -> Option<dispatch::routing::RouteEntry> {
    if let Some(binding) = binding {
        return Some(binding.route().clone());
    }
    let table = args
        .routing_path
        .as_ref()
        .map(dispatch::routing::load_routing)
        .unwrap_or_else(dispatch::routing::load_routing_default);
    args.worker
        .and_then(|worker| table.get(&format!("{}#{worker}", args.phase.role())))
        .or_else(|| table.get(args.phase.role()))
        .cloned()
}

/// Run and plan an attempt is recorded under. The expected publication and the usage
/// capture of one attempt carry the same value, so no later step falls back to a
/// standalone run.
#[derive(Debug, Clone)]
pub(super) struct SelectedIdentity {
    pub(super) run_id: String,
    pub(super) plan_id: String,
}

pub(super) type ExpectedLaunch = (
    dispatch::run::DispatchOutcome,
    Option<dispatch::routing::RouteEntry>,
    Option<SelectedIdentity>,
);

/// Outcome of an attempt that was refused before launch.
pub(super) fn refused_before_launch(reason: &str) -> dispatch::run::DispatchOutcome {
    dispatch::run::DispatchOutcome {
        exit_code: 1,
        terminal_state: None,
        session_id: None,
        log_path: None,
        reason: Some(reason.to_string()),
        evidence: dispatch::dispatch::AttemptEvidence::refused_before_launch(
            dispatch::availability::Availability::Unknown { evidence: vec![] },
            dispatch::dispatch::EvidenceContract::V1,
        ),
        quota: dispatch::dispatch::DispatchQuota::NotAttempted,
        usage: dispatch::dispatch::DispatchUsage::not_attempted(),
    }
}

/// Removes a frozen routing file when the launch that read it is over.
pub(super) struct FrozenRouteFile(pub(super) PathBuf);

impl Drop for FrozenRouteFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Route decision taken once, before publication. The launch uses this value and never
/// reads the configuration again.
pub(super) enum FrozenDecision {
    Provider {
        route: crate::commands::usage_capture::ProviderRoute,
        entry: Option<dispatch::routing::RouteEntry>,
        one_shot: bool,
    },
    Text,
}

pub(super) fn route_sha256(entry: &dispatch::routing::RouteEntry) -> String {
    let mut canonical = b"{\"kind\":\"routed\",\"route\":".to_vec();
    canonical.extend(serde_json::to_vec(entry).unwrap_or_default());
    canonical.push(b'}');
    format!("sha256:{:x}", Sha256::digest(canonical))
}

/// Digest of the host route a host attempt was opened with, in the same canonical form
/// the routed digest uses.
pub(super) fn host_route_sha256(route: &serde_json::Value) -> String {
    let mut canonical = b"{\"kind\":\"host-subagent\",\"route\":".to_vec();
    canonical.extend(serde_json::to_vec(route).unwrap_or_default());
    canonical.push(b'}');
    format!("sha256:{:x}", Sha256::digest(canonical))
}

/// Resolves the route and mode of one required attempt the way the dispatch library
/// will, so the published value and the launched value are the same.
pub(super) fn freeze_route(
    args: &dispatch::cli::DispatchArgs,
    context: Option<&AttemptContext>,
) -> Result<FrozenDecision, String> {
    use dispatch::routing::SelectedRoute;
    use dispatch::stage::DispatchMode;
    let role = args.phase.role();
    let bound = context.and_then(|context| context.one_shot_route.as_ref());
    let selected = match &args.routing_path {
        Some(path) => dispatch::routing::load_selected_route(path, role),
        None => dispatch::routing::load_selected_route_default(role),
    };
    let mut permissive = false;
    let mode = if bound.is_some() {
        DispatchMode::Routed
    } else {
        match dispatch::run::resolve_dispatch_mode(
            args.phase,
            &selected,
            args.pinned_mode,
            args.pinned_host.as_deref(),
        ) {
            Ok(DispatchMode::Text) if args.phase == dispatch::stage::Phase::FinalizeReview => {
                return Err(format!(
                    "routing-invalid: {}",
                    dispatch::run::FINALIZE_REVIEW_UNROUTED
                ));
            }
            Ok(mode) => mode,
            // An ordinary dispatch with no pin keeps the legacy permissive route the
            // library applies. Everything else with an unusable route stops.
            Err(_)
                if args.pinned_mode.is_none()
                    && args.pinned_host.is_none()
                    && args.phase != dispatch::stage::Phase::FinalizeReview =>
            {
                permissive = true;
                DispatchMode::Routed
            }
            Err(error) => return Err(format!("routing-invalid: {error:?}")),
        }
    };
    match mode {
        DispatchMode::Text => {
            if args.host_attempt.is_some() {
                return Err("no-routing with a host attempt is not a text attempt".into());
            }
            Ok(FrozenDecision::Text)
        }
        DispatchMode::HostSubagent => {
            let state = args
                .host_attempt
                .as_ref()
                .and_then(|options| options.state.as_ref());
            let host = state
                .map(|state| state.host.clone())
                .or_else(|| args.pinned_host.clone());
            let route = state.map(|state| {
                serde_json::json!({
                    "host": state.host, "model": state.model, "effort": state.effort
                })
            });
            let digest = route.as_ref().map(host_route_sha256);
            Ok(FrozenDecision::Provider {
                route: crate::commands::usage_capture::ProviderRoute {
                    resolved_mode: "host-subagent".into(),
                    host_identity: host,
                    effective_route: route,
                    route_sha256: digest,
                    reason: String::new(),
                },
                entry: None,
                one_shot: false,
            })
        }
        DispatchMode::Routed => {
            let (entry, one_shot) = match (bound, selected) {
                (Some(binding), _) => (binding.route().clone(), true),
                (None, SelectedRoute::Route(entry)) => (entry, false),
                (None, _) if permissive => {
                    let table = match &args.routing_path {
                        Some(path) => dispatch::routing::load_routing(path),
                        None => dispatch::routing::load_routing_default(),
                    };
                    match table.get(role) {
                        Some(entry) => (entry.clone(), true),
                        None => return Err("routing-invalid: no route for a routed attempt".into()),
                    }
                }
                _ => return Err("routing-invalid: no complete route for a routed attempt".into()),
            };
            Ok(FrozenDecision::Provider {
                route: crate::commands::usage_capture::ProviderRoute {
                    resolved_mode: "routed".into(),
                    host_identity: None,
                    effective_route: serde_json::to_value(&entry).ok(),
                    route_sha256: Some(route_sha256(&entry)),
                    reason: String::new(),
                },
                entry: Some(entry),
                one_shot,
            })
        }
    }
}

/// Writes the frozen route as a one role routing file in the existing config format.
pub(super) fn write_frozen_route(
    role: &str,
    entry: &dispatch::routing::RouteEntry,
    attempt_id: &str,
) -> Result<FrozenRouteFile, String> {
    let mut role_entry = serde_json::json!({"executor": entry.executor, "model": entry.model});
    if let Some(value) = &entry.effort {
        role_entry["effort"] = value.clone().into();
    }
    if let Some(value) = &entry.ssh_target {
        role_entry["sshTarget"] = value.clone().into();
    }
    if let Some(value) = &entry.remote_workdir {
        role_entry["remoteWorkdir"] = value.clone().into();
    }
    if let Some(value) = entry.timeout_secs {
        role_entry["timeoutSecs"] = value.into();
    }
    let config = serde_json::json!({"executorRouting": {"pipeline": {role: role_entry}}});
    let name: String = attempt_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let path = std::env::temp_dir().join(format!("gal-frozen-route-{name}.json"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| format!("frozen route file unavailable: {error}"))?;
    std::io::Write::write_all(
        &mut file,
        &serde_json::to_vec(&config).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("frozen route file unwritable: {error}"))?;
    Ok(FrozenRouteFile(path))
}

#[cfg(test)]
thread_local! {
    pub(in crate::commands) static AFTER_REQUIRED_PUBLICATION_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn result_section(phase: &str) -> &'static str {
    crate::commands::usage_capture::text_result_section(phase)
}

pub(super) fn text_disposition(
    scope: &RequiredScope,
) -> crate::commands::usage_capture::NonModelDisposition {
    crate::commands::usage_capture::NonModelDisposition::Text {
        authority_sha256: crate::commands::usage_capture::text_authority_sha256(
            &scope.facts.prompt_sha256,
            &scope.key.scope_id,
            &scope.key.phase,
            &scope.facts.commit,
        ),
        result_binding: serde_json::json!({
            "task_id": scope.key.scope_id, "phase": scope.key.phase,
            "commit": scope.facts.commit, "result_section": result_section(&scope.key.phase)
        }),
    }
}

/// Publishes the required evidence of one attempt and launches only after it succeeded.
/// A failed publication, a replayed expected record, or an invalid route launches nothing.
pub(super) fn run_expected_dispatch(
    args: &dispatch::cli::DispatchArgs,
    spec: &str,
    context: Option<&AttemptContext>,
    prompt: Option<&Path>,
    attempt_id: &str,
    custody: Option<&crate::commands::run_state::custody::OperationCustody>,
) -> ExpectedLaunch {
    let Some(prompt) = prompt.filter(|_| args.worker.is_none()) else {
        let (outcome, route) = run_expected_dispatch_v1(args, spec, context, prompt, attempt_id);
        return (outcome, route, None);
    };
    let attempt_id = args
        .host_attempt
        .as_ref()
        .and_then(|options| options.state.as_ref())
        .map_or(attempt_id, |state| state.attempt_id.as_str());
    let refuse = |reason: String| -> ExpectedLaunch {
        eprintln!("gal pipeline: required evidence not published for {attempt_id}: {reason}");
        (
            refused_before_launch("required-evidence-unpublished"),
            None,
            None,
        )
    };
    let owned_custody;
    let custody = match custody {
        Some(custody) => custody,
        None => {
            let scope = match resolve_scope(prompt) {
                Ok(scope) => scope,
                Err(error) => return refuse(error),
            };
            owned_custody = match crate::commands::run_state::custody::OperationCustody::acquire(
                &args.workdir,
                &scope,
            ) {
                Ok(custody) => custody,
                Err(error) => return refuse(error),
            };
            &owned_custody
        }
    };
    let (scope_kind, scope_id) = if args.phase == dispatch::stage::Phase::FinalizeReview {
        ("lifecycle", FINALIZE_REVIEW_PHASE.to_string())
    } else {
        ("task", args.task.clone())
    };
    let scope = match required_scope(
        custody,
        &args.workdir,
        prompt,
        scope_kind,
        &scope_id,
        args.phase.as_str(),
    ) {
        Ok(scope) => scope,
        Err(error) => return refuse(error),
    };
    let identity = SelectedIdentity {
        run_id: scope.key.run_id.clone(),
        plan_id: scope.key.plan_scope.clone(),
    };
    let decision = match freeze_route(args, context) {
        Ok(decision) => decision,
        // An unusable route keeps its own reason, so the caller can tell it
        // from a failed publication and stop at once.
        Err(error) if error.starts_with("routing-invalid") => {
            let (mut outcome, route, identity) = refuse(error);
            outcome.reason = Some("routing-invalid".into());
            return (outcome, route, identity);
        }
        Err(error) => return refuse(error),
    };
    let mut published_host_digest: Option<String> = None;
    let (entry, one_shot) = match decision {
        FrozenDecision::Text => {
            if let Err(error) = crate::commands::usage_capture::publish_non_model_disposition(
                custody,
                &scope.key,
                &scope.facts,
                &scope.workdir,
                attempt_id,
                &text_disposition(&scope),
            ) {
                return refuse(error);
            }
            let (outcome, route) = run_expected_dispatch_v1_launch(args, spec, context);
            return (outcome, route, Some(identity));
        }
        FrozenDecision::Provider {
            route,
            entry,
            one_shot,
        } => {
            let published = crate::commands::usage_capture::ProviderRoute {
                resolved_mode: route.resolved_mode,
                host_identity: route.host_identity,
                effective_route: route.effective_route,
                route_sha256: route.route_sha256,
                reason: if context.is_some_and(|c| c.one_shot_route.is_some()) {
                    "one-shot-route".into()
                } else {
                    "configured-route".into()
                },
            };
            if let Err(error) = crate::commands::usage_capture::publish_provider_attempt(
                custody,
                &scope.key,
                &scope.facts,
                &scope.workdir,
                attempt_id,
                &published,
            ) {
                return refuse(error);
            }
            if published.resolved_mode == "host-subagent" {
                published_host_digest = published.route_sha256.clone();
            }
            (entry, one_shot)
        }
    };
    #[cfg(test)]
    AFTER_REQUIRED_PUBLICATION_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    // A host launch resolves its route again and must find the published digest.
    if let Some(published) = &published_host_digest {
        let again = match freeze_route(args, context) {
            Ok(FrozenDecision::Provider { route, .. }) => route.route_sha256,
            _ => None,
        };
        if again.as_ref() != Some(published) {
            return refuse("host route changed after publication".into());
        }
    }
    let frozen_file;
    let mut launch_args;
    let launch = match (&entry, one_shot) {
        (Some(entry), false) => {
            frozen_file = match write_frozen_route(args.phase.role(), entry, attempt_id) {
                Ok(file) => file,
                Err(error) => return refuse(error),
            };
            launch_args = args.clone();
            launch_args.routing_path = Some(frozen_file.0.clone());
            &launch_args
        }
        _ => args,
    };
    let outcome = dispatch::run::run_dispatch_with_context(launch, spec, context);
    (outcome, entry, Some(identity))
}

/// Launch of a text attempt, which the dispatch library degrades with no-routing.
pub(super) fn run_expected_dispatch_v1_launch(
    args: &dispatch::cli::DispatchArgs,
    spec: &str,
    context: Option<&AttemptContext>,
) -> (
    dispatch::run::DispatchOutcome,
    Option<dispatch::routing::RouteEntry>,
) {
    (
        dispatch::run::run_dispatch_with_context(args, spec, context),
        None,
    )
}

pub(super) fn run_expected_dispatch_v1(
    args: &dispatch::cli::DispatchArgs,
    spec: &str,
    context: Option<&AttemptContext>,
    prompt: Option<&Path>,
    attempt_id: &str,
) -> (
    dispatch::run::DispatchOutcome,
    Option<dispatch::routing::RouteEntry>,
) {
    let attempt_id = args
        .host_attempt
        .as_ref()
        .and_then(|options| options.state.as_ref())
        .map_or(attempt_id, |state| state.attempt_id.as_str());
    let pin = prompt.and_then(|prompt| read_preflight_pin(&args.workdir, prompt).ok());
    let plan_id = pin
        .as_ref()
        .and_then(|_| prompt.and_then(plan_slug_from_path))
        .unwrap_or_else(|| STANDALONE_PLAN_SCOPE.into());
    let run_id = pin
        .map(|pin| pin.run_id)
        .unwrap_or_else(|| format!("standalone-{attempt_id}"));
    if let Ok(common_dir) = pipeline::support::git_dir::git_common_dir_in(&args.workdir) {
        if let Err(error) = crate::commands::usage_capture::expect_attempt(
            &common_dir,
            &args.workdir,
            &run_id,
            &plan_id,
            attempt_id,
            args.phase.as_str(),
            prompt,
        ) {
            eprintln!("gal usage: expected attempt not stored for {attempt_id}: {error}");
        }
    }
    let route = expected_dispatch_route(
        args,
        context.and_then(|context| context.one_shot_route.as_ref()),
    );
    (
        dispatch::run::run_dispatch_with_context(args, spec, context),
        route,
    )
}
