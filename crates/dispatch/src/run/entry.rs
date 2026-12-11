use super::*;

/// Run one headless dispatch: load routing → safety gate → adapter → spawn →
/// emit the `--- GAL DISPATCH ---` marker. The spec is the full task spec text.
pub fn run_dispatch(args: &DispatchArgs, spec: &str) -> DispatchOutcome {
    run_dispatch_with_context(args, spec, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingInvalid(pub String);

/// Message for a finalize review that resolved to no dispatchable mode.
pub const FINALIZE_REVIEW_UNROUTED: &str = "finalize review runs on a host-subagent pin or the AUDITOR route; re-run preflight with --dispatch host-subagent, or configure an AUDITOR route";

/// Resolve requested execution mode while preserving invalid-route safety.
pub fn resolve_dispatch_mode(
    phase: Phase,
    selected_route: &SelectedRoute,
    pinned_mode: Option<DispatchMode>,
    pinned_host: Option<&str>,
) -> Result<DispatchMode, RoutingInvalid> {
    match selected_route {
        SelectedRoute::Invalid(detail) => Err(RoutingInvalid(detail.clone())),
        SelectedRoute::Route(_) if pinned_mode == Some(DispatchMode::HostSubagent) => {
            Ok(DispatchMode::HostSubagent)
        }
        SelectedRoute::Route(_) => Ok(DispatchMode::Routed),
        SelectedRoute::Absent if pinned_mode == Some(DispatchMode::HostSubagent) => {
            Ok(DispatchMode::HostSubagent)
        }
        SelectedRoute::Absent
            if phase == Phase::FinalizeReview && pinned_mode == Some(DispatchMode::Routed) =>
        {
            Ok(DispatchMode::Text)
        }
        SelectedRoute::Absent if pinned_host.is_some() => Ok(DispatchMode::HostSubagent),
        SelectedRoute::Absent => Ok(DispatchMode::Text),
    }
}

pub fn run_dispatch_with_context(
    args: &DispatchArgs,
    spec: &str,
    context: Option<&AttemptContext>,
) -> DispatchOutcome {
    let availability_evidence =
        std::cell::RefCell::new(crate::availability::Availability::Unknown { evidence: vec![] });
    let degraded_evidence_with = |provider_started: Option<bool>| AttemptEvidence {
        provider_started,
        availability: availability_evidence.borrow().clone(),
        receipt_snapshot: None,
        cleanup: CleanupDisposition::Unknown,
        evidence_contract: crate::dispatch::EvidenceContract::V1,
        attempt_id: None,
        prompt_sha256: None,
        spec_sha256: None,
        commit: None,
        process: None,
        ownership: crate::dispatch::OwnershipVerdict::Unknown,
        provider_session: None,
        worktree_observation: None,
    };
    let degraded_with =
        |exit_code: u8, reason: &str, provider_started: Option<bool>| DispatchOutcome {
            exit_code,
            terminal_state: None,
            session_id: None,
            log_path: None,
            reason: Some(reason.to_string()),
            evidence: degraded_evidence_with(provider_started),
            quota: DispatchQuota::NotAttempted,
            usage: crate::dispatch::DispatchUsage::not_attempted(),
        };
    // Every exit that calls this one ends before the executor is launched.
    let degraded = |exit_code: u8, reason: &str| degraded_with(exit_code, reason, Some(false));

    // Pre-route-resolution suffix: provenance only, no `effort` field (no route is
    // known yet). Used only by the `no-routing` marker below, which by definition
    // never resolves an entry. Shadowed with the routed variant immediately after
    // route resolution — see the comment there — so every later marker in this run
    // carries the same routed effort and can never drift from
    // `SpawnConfig.contract_provenance`, which is propagated from this same `args` value.
    let marker_suffix = render_dispatch_marker_suffix(&args.contract_provenance);
    let role = args.phase.role();
    // A research dispatch (`args.worker` set) renders the marker's `role=` field
    // as `RESEARCHER#<n>` so a worker fan-out is distinguishable in dispatch logs.
    // Routing lookups (`routing.get(role)`) always use the bare `role` above —
    // routing table keys are never per-worker. Pipeline dispatch (`worker: None`)
    // keeps the bare role name unchanged.
    let role_display: std::borrow::Cow<'static, str> = match args.worker {
        Some(n) => std::borrow::Cow::Owned(format!("{role}#{n}")),
        None => std::borrow::Cow::Borrowed(role),
    };

    let routed_binding = context.and_then(|context| context.one_shot_route.as_ref());
    let selected_route = if let Some(binding) = routed_binding {
        SelectedRoute::Route(binding.route().clone())
    } else {
        match &args.routing_path {
            Some(path) => load_selected_route(path, role),
            None => load_selected_route_default(role),
        }
    };
    let mode = if routed_binding.is_some() {
        DispatchMode::Routed
    } else {
        match resolve_dispatch_mode(
            args.phase,
            &selected_route,
            args.pinned_mode,
            args.pinned_host.as_deref(),
        ) {
            Ok(DispatchMode::Text) if args.phase == Phase::FinalizeReview => {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor=none reason=routing-invalid{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                    ),
                );
                eprintln!("gal dispatch: {FINALIZE_REVIEW_UNROUTED}");
                return degraded(2, "routing-invalid");
            }
            Ok(mode) => mode,
            // Preserve the legacy permissive route loader for ordinary dispatches.
            // Strict invalid-route handling is needed when resolving a pinned request
            // and for finalize-review, whose route safety gate predates mode selection.
            Err(_)
                if args.pinned_mode.is_none()
                    && args.pinned_host.is_none()
                    && args.phase != Phase::FinalizeReview =>
            {
                DispatchMode::Routed
            }
            Err(_) => {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor=none reason=routing-invalid{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                    ),
                );
                eprintln!(
                    "gal dispatch: routing for role {role_display} is present but unusable; refusing to degrade"
                );
                return degraded(2, "routing-invalid");
            }
        }
    };

    if mode == DispatchMode::HostSubagent {
        return open_host_attempt(args, spec, args.host_attempt.as_ref());
    }

    // `finalize-review` delivers only through its receipt, so it requires one with or
    // without contract provenance.
    let receipt_required = args.phase == crate::stage::Phase::FinalizeReview
        || (args.contract_provenance.is_some()
            && matches!(args.phase.as_str(), "test" | "audit" | "implement"));
    if receipt_required && args.receipt_path.is_none() {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor=none reason=pipeline-receipt-required{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
            ),
        );
        eprintln!(
            "gal dispatch: pipeline dispatch requires a receipt path; cannot dispatch without --receipt"
        );
        return degraded(2, "pipeline-receipt-required");
    }

    let mut routing = if args.phase == crate::stage::Phase::FinalizeReview
        && routed_binding.is_none()
    {
        // Strict selected-route loading: a present but unusable route stops the review.
        let selected = match &args.routing_path {
            Some(p) => load_selected_route(p, role),
            None => load_selected_route_default(role),
        };
        match selected {
            SelectedRoute::Absent => RoutingTable::default(),
            SelectedRoute::Route(entry) => {
                let mut table = RoutingTable::default();
                table.entries.insert(role.to_string(), entry);
                table
            }
            SelectedRoute::Invalid(detail) => {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor=none reason=routing-invalid{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                    ),
                );
                eprintln!(
                    "gal dispatch: routing for role {role_display} is present but unusable: {detail}; refusing to degrade"
                );
                return degraded(2, "routing-invalid");
            }
        }
    } else if mode == DispatchMode::Text {
        RoutingTable::default()
    } else {
        match &args.routing_path {
            Some(p) => load_routing(p),
            None => load_routing_default(),
        }
    };
    if let Some(binding) = routed_binding {
        routing
            .entries
            .insert(role.to_string(), binding.route().clone());
    }
    for w in &routing.warnings {
        eprintln!("warning: {w}");
    }

    let no_routing_host_suffix = if mode == DispatchMode::Text {
        " host=none"
    } else {
        ""
    };

    let selected_entry = routed_binding
        .map(|binding| binding.route())
        .or_else(|| routing.get(role));
    let entry = match selected_entry {
        None => {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor=none reason=no-routing{no_routing_host_suffix}{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                ),
            );
            eprintln!(
                "gal dispatch: no executor configured for role {role_display}; falling back to text dispatch"
            );
            return degraded(2, "no-routing");
        }
        Some(e) => e,
    };

    let marker_suffix =
        render_routed_dispatch_marker_suffix(entry.effort.as_deref(), &args.contract_provenance);

    let executor_name = &entry.executor;
    let model = &entry.model;

    if entry.ssh_target.is_some() != entry.remote_workdir.is_some() {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor={} model={} reason=remote-missing-workdir{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
                executor_name,
                model,
            ),
        );
        eprintln!(
            "gal dispatch: role '{role_display}' has sshTarget/remoteWorkdir half-configured; both are required for remote dispatch"
        );
        return degraded(2, "remote-missing-workdir");
    }

    // Remote commands are composed for a POSIX SSH login shell. A drive-letter
    // workdir identifies a Windows remote shell, which cannot execute that command.
    if executor_name == "agy"
        && entry.is_remote()
        && entry
            .remote_workdir
            .as_deref()
            .is_some_and(|workdir| workdir.as_bytes().get(1) == Some(&b':'))
    {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor={} model={} reason=session-evidence-unsupported-shell{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
                executor_name,
                model,
            ),
        );
        return degraded(2, "session-evidence-unsupported-shell");
    }

    // When the route sets `effort`, it must be honorable before we spawn:
    //   (a) the resolved adapter must opt in via `supports_effort()` (fail-closed
    //       default is `false`, so agy / unknown executors reject here), else
    //       `unsupported-effort`;
    //   (b) the value must be a non-empty argv-safe token `[A-Za-z0-9._-]+` (it is
    //       embedded in the Codex TOML override and every native flag), else
    //       `invalid-effort`.
    // Never silently ignore, never warn-and-continue.
    if let Some(effort) = entry.effort.as_deref() {
        let supported = executors::get_adapter(executor_name)
            .map(|a| a.supports_effort())
            .unwrap_or(false);
        if !supported {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor={} model={} reason=unsupported-effort{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                    executor_name,
                    model,
                ),
            );
            eprintln!(
                "gal dispatch: role '{role_display}' sets effort but executor '{executor_name}' cannot honor it; remove `effort` from this route or route it to an executor that supports it"
            );
            return degraded(2, "unsupported-effort");
        }
        if !is_valid_effort(effort) {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor={} model={} reason=invalid-effort{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                    executor_name,
                    model,
                ),
            );
            eprintln!(
                "gal dispatch: role '{role_display}' effort value is not a valid argv-safe token (allowed: [A-Za-z0-9._-]); refusing to embed it in a native flag"
            );
            return degraded(2, "invalid-effort");
        }
    }

    let snapshot_limit = match receipt_snapshot_limit() {
        Ok(limit) => limit,
        Err(error) => {
            eprintln!("gal dispatch: {error}");
            return degraded(2, "receipt-preparation-failed");
        }
    };

    let launch_executable = if entry.is_remote() {
        "ssh"
    } else {
        executor_name
    };
    let resolved_availability = resolve_launch_availability(launch_executable);
    *availability_evidence.borrow_mut() = resolved_availability.clone();
    if !resolved_availability.permits_attempt() {
        emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
        emit_line(
            args.stdout_quiet,
            &format!(
                "Dispatch: phase={} task={} role={} executor={} model={} reason=executor-unavailable{marker_suffix}",
                args.phase.as_str(),
                args.task,
                role_display,
                executor_name,
                model,
            ),
        );
        eprintln!(
            "gal dispatch: executor launch path is missing, denied, or unknown; falling back to text dispatch"
        );
        return degraded(2, "executor-unavailable");
    }

    let mut remote_local_receipt: Option<PreparedReceipt> = None;
    let mut remote_receipt_lease: Option<RemoteReceiptLease> = None;
    let mut cfg = if entry.is_remote() {
        let delivery_is_cliflag = executors::get_adapter(executor_name)
            .map(|a| {
                let input = executors::AdapterInvocationInput {
                    model,
                    workdir: &args.workdir,
                    spec,
                    effort: None,
                    mcp_disable_servers: &[],
                    timeout_secs: None,
                };
                matches!(
                    a.build_invocation(&input).delivery,
                    SpecDelivery::CliFlag(_)
                )
            })
            .unwrap_or(false);
        if delivery_is_cliflag {
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} role={} executor={} model={} reason=remote-cliflag-unsupported{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    role_display,
                    executor_name,
                    model,
                ),
            );
            eprintln!(
                "gal dispatch: executor '{executor_name}' delivers its spec via a CLI flag, which cannot be safely forwarded over ssh; remote dispatch is unsupported for this executor in v1"
            );
            return degraded(2, "remote-cliflag-unsupported");
        }

        // ── receipt mapping: reject an explicit absolute --receipt on a remote
        // route before composing — the control-node absolute path must never reach
        // the remote spec (`remote-absolute-receipt-unsupported`) ──
        if let Some(local_receipt) = &args.receipt_path {
            if derive_receipt_rel_path(local_receipt, &args.workdir).is_none() {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor={} model={} reason=remote-absolute-receipt-unsupported{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                        executor_name,
                        model,
                    ),
                );
                eprintln!(
                    "gal dispatch: an explicit absolute --receipt cannot be mapped to a workdir-relative remote path; pass a receipt under the workdir instead"
                );
                return degraded(2, "remote-absolute-receipt-unsupported");
            }
            remote_local_receipt = match prepare_receipt_path(&args.workdir, local_receipt) {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                    emit_line(
                        args.stdout_quiet,
                        &format!(
                            "Dispatch: phase={} task={} role={} executor={} model={} reason=receipt-preparation-failed{marker_suffix}",
                            args.phase.as_str(),
                            args.task,
                            role_display,
                            executor_name,
                            model,
                        ),
                    );
                    eprintln!("gal dispatch: {error}");
                    return degraded(2, "receipt-preparation-failed");
                }
            };
            remote_receipt_lease =
                derive_receipt_rel_path(local_receipt, &args.workdir).map(RemoteReceiptLease::new);
        }

        // ── pre-run guard: remote checkout must be at the control node's current
        // HEAD and clean before this run starts, so a multi-task remote pipeline never
        // silently stacks task N's leftover diff onto task N+1's fetch ──
        if let (Some(target), Some(remote_workdir)) = (&entry.ssh_target, &entry.remote_workdir) {
            let expected_head = local_git_head(&args.workdir);
            let guard_ok = match expected_head {
                Some(head) => {
                    let guard_cmd = guard_command(remote_workdir, &head);
                    let guard_argv = ssh_args(target, &guard_cmd);
                    match std::process::Command::new("ssh").args(&guard_argv).output() {
                        Ok(out) => {
                            out.status.success()
                                && String::from_utf8_lossy(&out.stdout).contains("PARITY_OK")
                        }
                        Err(_) => false,
                    }
                }
                None => false,
            };
            if !guard_ok {
                let cleanup_error = remote_local_receipt
                    .as_mut()
                    .and_then(|prepared| prepared.release_checked().err());
                let reason = if cleanup_error.is_some() {
                    "remote-guard-failed+receipt-lease-cleanup-failed"
                } else {
                    "remote-guard-failed"
                };
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor={} model={} reason={reason}{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                        executor_name,
                        model,
                    ),
                );
                if let Some(error) = cleanup_error {
                    eprintln!("gal dispatch: {error}");
                } else {
                    eprintln!(
                        "gal dispatch: remote checkout at '{remote_workdir}' is not at the control node's HEAD, is not clean, or the guard could not be evaluated; re-sync the remote checkout before retrying"
                    );
                }
                return degraded(2, reason);
            }
        }

        build_remote_spawn_config_with_lease(entry, args, spec, remote_receipt_lease.as_ref())
    } else {
        match executor_readiness(executor_name) {
            Readiness::Ready => {}
            Readiness::Unauthenticated { hint } => {
                emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
                emit_line(
                    args.stdout_quiet,
                    &format!(
                        "Dispatch: phase={} task={} role={} executor={} model={} reason=executor-unauthenticated-confirmed{marker_suffix}",
                        args.phase.as_str(),
                        args.task,
                        role_display,
                        executor_name,
                        model,
                    ),
                );
                eprintln!(
                    "gal dispatch: executor '{executor_name}' is not authenticated for confirmed headless use; {hint}"
                );
                return degraded(2, "executor-unauthenticated-confirmed");
            }
            Readiness::Unknown { message } => {
                eprintln!("warning: gal dispatch: {message}");
            }
        }

        // Copilot slims its host-loaded MCP servers so a headless prompt-mode run does
        // not overflow before writing the receipt. The disable list is derived from
        // Copilot's own `~/.copilot/mcp-config.json`; other executors get an empty list.
        let mcp_disable: Vec<String> = if executor_name == "copilot" {
            let (names, warn) = copilot_mcp_disable_names(copilot_mcp_config_path());
            if let Some(w) = warn {
                eprintln!("warning: gal dispatch: {w}");
            }
            names
        } else {
            Vec::new()
        };

        build_local_spawn_config(entry, args, spec, &mcp_disable)
    };

    let is_remote_dispatch = entry.is_remote();
    let bound_test_scope = context
        .filter(|context| {
            matches!(
                context.invocation,
                crate::dispatch::InvocationKind::Pipeline
            )
        })
        .filter(|_| args.phase == Phase::Test)
        .and_then(|context| context.canonical_prompt.as_deref())
        .and_then(red_proof_scope);
    if is_remote_dispatch && bound_test_scope.is_some() {
        let workdir = entry.remote_workdir.as_deref().unwrap_or_default();
        let target_prefix = context
            .and_then(|context| context.canonical_prompt.as_deref())
            .and_then(|prompt| remote_target_dir_prefix(workdir, prompt));
        if let (Some(prefix), Some(command)) = (target_prefix, cfg.executor_args.last_mut()) {
            *command = format!("{prefix}{command}");
        }
    }

    let (mut result, mut attempt_evidence) = match spawn_executor_with_context(&cfg, context) {
        Ok(r) => r,
        Err(e) => {
            let cleanup_error = remote_local_receipt
                .as_mut()
                .and_then(|prepared| prepared.release_checked().err());
            let primary_reason = if matches!(
                e,
                DispatchError::ReceiptPrepare(_) | DispatchError::ReceiptPrepareCleanup(_)
            ) {
                "receipt-preparation-failed"
            } else {
                "log-error"
            };
            let cleanup_failed = cleanup_error.is_some()
                || matches!(
                    e,
                    DispatchError::ReceiptCleanup(_) | DispatchError::ReceiptPrepareCleanup(_)
                );
            let reason = if cleanup_failed {
                format!("{primary_reason}+receipt-lease-cleanup-failed")
            } else {
                primary_reason.to_string()
            };
            eprintln!("gal dispatch: {e}");
            if let Some(error) = cleanup_error {
                eprintln!("gal dispatch: {error}");
            }
            emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
            emit_line(
                args.stdout_quiet,
                &format!(
                    "Dispatch: phase={} task={} executor={} model={} reason={reason}{marker_suffix}",
                    args.phase.as_str(),
                    args.task,
                    executor_name,
                    model,
                ),
            );
            // Only a receipt preparation error is built before the launch. Any other error of
            // this arm may follow a provider that ran, so it does not claim that none started.
            let before_launch = matches!(
                e,
                DispatchError::ReceiptPrepare(_) | DispatchError::ReceiptPrepareCleanup(_)
            );
            return degraded_with(2, &reason, before_launch.then_some(false));
        }
    };

    if is_remote_dispatch {
        // The observed child is only the local SSH transport. It does not prove
        // whether the provider process started on the remote host.
        attempt_evidence.provider_started = None;
    }

    let mut post_reason: Option<String> = None;
    if let Some(line) = result
        .stderr
        .lines()
        .find(|line| line.starts_with("red-proof cleanup failed:"))
    {
        post_reason = Some(line.to_owned());
    }
    if result.stderr.contains(RECEIPT_LEASE_CLEANUP_MARKER) {
        append_post_reason(&mut post_reason, "receipt-lease-cleanup-failed");
    }
    let remote_freshness_failed = is_remote_dispatch
        && result.exit_code == Some(REMOTE_RECEIPT_FRESHNESS_EXIT)
        && result.stderr.contains(REMOTE_RECEIPT_FRESHNESS_MARKER);
    if remote_freshness_failed {
        append_post_reason(&mut post_reason, "remote-receipt-freshness-failed");
    }
    let mut remote_red_proof_failed = false;
    if is_remote_dispatch {
        if let (Some(scope), Some(target), Some(remote_workdir)) =
            (bound_test_scope, &entry.ssh_target, &entry.remote_workdir)
        {
            let failure = if result.exit_code.is_none() || result.exit_code == Some(255) {
                Some(format!("{remote_workdir}: writer state unknown"))
            } else {
                let script = r#"import os, subprocess, sys
w, scope, task = sys.argv[1:]
try:
    for part in (scope, task):
        if not part or part in ('.', '..') or '/' in part or '\\' in part:
            raise ValueError(part + ': invalid path component')
    base = os.path.realpath(w)
    root = os.path.realpath(os.path.join(base, '.dev', 'pipeline', scope, task, 'red-proof'))
    if os.path.commonpath((base, root)) != base:
        raise ValueError(root + ': red-proof directory escapes workdir')
    if not os.path.exists(root):
        sys.exit(0)
    def git(*args):
        return subprocess.run(['git', '-C', w, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    listing = git('worktree', 'list', '--porcelain', '-z')
    if listing.returncode:
        raise RuntimeError(w + ': ' + os.fsdecode(listing.stderr).strip())
    for field in listing.stdout.split(b'\0'):
        if not field.startswith(b'worktree '):
            continue
        path = os.fsdecode(field[9:])
        canonical = os.path.realpath(path)
        if os.path.exists(path) and canonical != root and os.path.commonpath((root, canonical)) == root:
            removed = git('worktree', 'remove', '--force', path)
            if removed.returncode:
                raise RuntimeError(path + ': ' + os.fsdecode(removed.stderr).strip())
    prune = git('worktree', 'prune')
    if prune.returncode:
        raise RuntimeError(w + ': ' + os.fsdecode(prune.stderr).strip())
except Exception as error:
    print(str(error), flush=True)
    sys.exit(1)
"#;
                let command = format!(
                    "python3 -c {} {} {} {} 2>&1",
                    shell_quote(script),
                    shell_quote(remote_workdir),
                    shell_quote(scope),
                    shell_quote(&args.task)
                );
                let mut process = std::process::Command::new("ssh");
                process.args(ssh_args(target, &command));
                match bounded_command_output(process, REMOTE_RECEIPT_POST_TIMEOUT) {
                    BoundedCommandOutput::Completed {
                        success: true,
                        stdout_overflowed: false,
                        stdout_read_failed: false,
                        ..
                    } => None,
                    BoundedCommandOutput::Completed { stdout, .. } => Some(format!(
                        "{remote_workdir}: {}",
                        String::from_utf8_lossy(&stdout).trim()
                    )),
                    _ => Some(format!(
                        "{remote_workdir}: remote cleanup could not be confirmed"
                    )),
                }
            };
            if let Some(error) = failure {
                let reason = format!("red-proof cleanup failed: {error}");
                eprintln!("{reason}");
                post_reason = Some(reason);
                result.terminal_state = TerminalState::DisconnectedPartial;
                attempt_evidence.cleanup = CleanupDisposition::Retained;
                if let Some(prepared) = remote_local_receipt.as_mut() {
                    prepared.retain_lease();
                }
                remote_red_proof_failed = true;
            }
        }
    }
    // For a remote dispatch, the receipt (if requested) was written on the *remote*
    // filesystem, never checked by `spawn_executor` (its `SpawnConfig.receipt_path` is always
    // `None` on the remote branch — see `build_remote_spawn_config`). Fetch the remote bytes
    // over ssh into the local receipt path here, then apply the same non-empty-file rule
    // `verify_receipt` uses. Only meaningful when the remote run itself completed cleanly.
    if is_remote_dispatch && result.terminal_state == TerminalState::Completed {
        if let (Some(prepared), Some(configured_receipt), Some(target), Some(remote_workdir)) = (
            &remote_local_receipt,
            &args.receipt_path,
            &entry.ssh_target,
            &entry.remote_workdir,
        ) {
            // Already validated as workdir-relative above; re-derive here rather than
            // threading extra state through `cfg`.
            let receipt_rel =
                derive_receipt_rel_path(configured_receipt, &args.workdir).unwrap_or_default();
            let fetch_cmd = receipt_fetch_command(remote_workdir, &receipt_rel);
            let fetch_argv = ssh_args(target, &fetch_cmd);
            let mut fetch_process = std::process::Command::new("ssh");
            fetch_process.args(&fetch_argv);
            let fetched = fetch_and_snapshot_receipt(
                fetch_process,
                REMOTE_RECEIPT_POST_TIMEOUT,
                snapshot_limit,
                prepared,
                args.workdir.join(configured_receipt),
            );
            attempt_evidence.receipt_snapshot = fetched.snapshot;
            let fetched_ok = attempt_evidence.receipt_snapshot.is_some();
            if let Some(reason) = fetched.failure_reason {
                append_post_reason(&mut post_reason, reason);
            }
            if !fetched_ok {
                result.terminal_state = TerminalState::NoReceipt;
                if !matches!(
                    post_reason.as_deref(),
                    Some(
                        "remote-receipt-fetch-timeout"
                            | "remote-receipt-fetch-timeout-unconfirmed"
                            | "remote-receipt-fetch-failed-unconfirmed"
                            | "remote-receipt-fetch-read-failed"
                            | "remote-receipt-fetch-too-large"
                    )
                ) {
                    append_post_reason(&mut post_reason, "remote-receipt-fetch-failed");
                }
            }
        }
    }

    // The remote lease intentionally outlives the executor SSH process: only
    // release it after the separate receipt-fetch round trip has completed.
    // Owner-token comparison prevents a failed contender from removing the
    // active dispatch's lock. A crash leaves a stale lock and therefore fails
    // later attempts closed until an operator inspects/removes it.
    if is_remote_dispatch
        && !remote_freshness_failed
        && !remote_red_proof_failed
        && result.exit_code.is_some()
    {
        if let (Some(lease), Some(target), Some(remote_workdir)) = (
            &remote_receipt_lease,
            &entry.ssh_target,
            &entry.remote_workdir,
        ) {
            let cleanup_argv = ssh_args(target, &lease.cleanup_command(remote_workdir));
            let mut cleanup_process = std::process::Command::new("ssh");
            cleanup_process.args(&cleanup_argv);
            let cleanup_reason =
                match bounded_command_output(cleanup_process, REMOTE_RECEIPT_POST_TIMEOUT) {
                    BoundedCommandOutput::Completed { success: true, .. } => None,
                    BoundedCommandOutput::TimedOut {
                        cleanup_confirmed: true,
                    } => Some("remote-receipt-lease-cleanup-timeout"),
                    BoundedCommandOutput::TimedOut {
                        cleanup_confirmed: false,
                    } => Some("remote-receipt-lease-cleanup-timeout-unconfirmed"),
                    BoundedCommandOutput::Failed {
                        cleanup_confirmed: false,
                    } => Some("remote-receipt-lease-cleanup-failed-unconfirmed"),
                    _ => Some("remote-receipt-lease-cleanup-failed"),
                };
            if let Some(reason) = cleanup_reason {
                result.terminal_state = TerminalState::DisconnectedPartial;
                append_post_reason(&mut post_reason, reason);
            }
        }
    }

    if let Some(prepared) = remote_local_receipt.as_mut() {
        if let Err(error) = prepared.release_checked() {
            result.terminal_state = TerminalState::DisconnectedPartial;
            let evidence = format!("{RECEIPT_LEASE_CLEANUP_MARKER}: {error}");
            if !result.stderr.is_empty() {
                result.stderr.push('\n');
            }
            result.stderr.push_str(&evidence);
            eprintln!("gal dispatch: {evidence}");
            append_post_reason(&mut post_reason, "receipt-lease-cleanup-failed");
        }
    }

    // File-return: only for the mutating `implement` phase, and only when the remote
    // run itself completed cleanly. Fetch the remote diff as a binary-safe patch, apply it
    // to the control-node workdir, and — only on a successful local apply — clean the remote
    // checkout back to pristine HEAD. Apply failure leaves the remote intact (never cleaned)
    // so the diff can be inspected/retried; the dispatch itself fails loud in that case.
    if is_remote_dispatch
        && args.phase == crate::stage::Phase::Implement
        && result.terminal_state == TerminalState::Completed
    {
        if let (Some(target), Some(remote_workdir)) = (&entry.ssh_target, &entry.remote_workdir) {
            let fetch_argv = ssh_args(target, &diff_fetch_command(remote_workdir));
            match std::process::Command::new("ssh").args(&fetch_argv).output() {
                Ok(out) if out.status.success() => {
                    if !out.stdout.is_empty() {
                        let patch_path = args
                            .workdir
                            .join(".dev")
                            .join("pipeline")
                            .join(format!("{}-remote.patch", args.task));
                        let apply_ok = std::fs::write(&patch_path, &out.stdout).is_ok()
                            && std::process::Command::new("git")
                                .args(["apply", &patch_path.display().to_string()])
                                .current_dir(&args.workdir)
                                .output()
                                .map(|o| o.status.success())
                                .unwrap_or(false);
                        let _ = std::fs::remove_file(&patch_path);
                        if apply_ok {
                            let cleanup_argv = ssh_args(target, &cleanup_command(remote_workdir));
                            let _ = std::process::Command::new("ssh")
                                .args(&cleanup_argv)
                                .output();
                        } else {
                            eprintln!(
                                "gal dispatch: remote diff fetched but `git apply` failed on the control node; remote checkout at '{remote_workdir}' left intact for inspection"
                            );
                            result.terminal_state = TerminalState::DisconnectedPartial;
                        }
                    }
                }
                _ => {
                    eprintln!(
                        "gal dispatch: remote diff-fetch failed; remote checkout at '{remote_workdir}' left intact"
                    );
                    result.terminal_state = TerminalState::DisconnectedPartial;
                }
            }
        }
    }

    // Remote post-processing can downgrade the final dispatch state after `spawn_executor`
    // has already written the ssh-process log. Keep executor-log evidence aligned with
    // the final state that `gal dispatch` returns.
    // Session evidence is resolved below for both local and SSH output. Keep the
    // durable log aligned with the final state and resolved identity.
    let session_id = if let Some(adapter) = executors::get_adapter(executor_name) {
        if executor_name == "agy" {
            match adapter.parse_session_evidence(&result.stdout, None) {
                Ok(Some(session)) => {
                    let session_id = session.session_id;
                    attempt_evidence.provider_session =
                        Some(crate::dispatch::ProviderSessionProvenance {
                            provider: executor_name.clone(),
                            session_id: session_id.clone(),
                        });
                    Some(session_id)
                }
                Ok(None) => {
                    apply_session_evidence_failure(
                        &mut result,
                        &mut post_reason,
                        "session-evidence-missing",
                    );
                    None
                }
                Err(error) => {
                    let reason = session_evidence_failure_token(&error);
                    apply_session_evidence_failure(&mut result, &mut post_reason, reason);
                    None
                }
            }
        } else {
            adapter
                .extract_session_id(&result.stdout)
                .or_else(|| result.session_id.clone())
        }
    } else {
        result.session_id.clone()
    };
    result.session_id = session_id.clone();
    sync_log_postprocessing_with_session(&result.log_path, &result, session_id.as_deref());
    let session_str = session_id.as_deref().unwrap_or("none");
    let reason_suffix = post_reason
        .as_deref()
        .map(|reason| format!(" reason={reason}"))
        .unwrap_or_default();

    emit_line(args.stdout_quiet, "--- GAL DISPATCH ---");
    emit_line(
        args.stdout_quiet,
        &format!(
            "Dispatch: phase={} task={} role={} executor={} model={} state={} session_id={} log={}{}{marker_suffix}",
            args.phase.as_str(),
            args.task,
            role_display,
            executor_name,
            model,
            result.terminal_state,
            session_str,
            result.log_path.display(),
            reason_suffix,
        ),
    );

    let exit_code = match result.terminal_state {
        TerminalState::Completed => 0,
        TerminalState::NoReceipt
        | TerminalState::DisconnectedPartial
        | TerminalState::WorkdirEscape
        | TerminalState::NoWriteback
        | TerminalState::WorkdirChanged => 1,
        TerminalState::Timeout
        | TerminalState::TimeoutNoOutput
        | TerminalState::TimeoutMidrun
        | TerminalState::Unavailable => 2,
    };

    DispatchOutcome {
        exit_code,
        terminal_state: Some(result.terminal_state),
        session_id,
        log_path: Some(result.log_path),
        reason: post_reason,
        evidence: attempt_evidence,
        quota: result.quota,
        usage: result.usage,
    }
}
