use super::*;
use crate::cli::DispatchArgs;
use crate::stage::Phase;
use std::path::PathBuf;

fn local_entry() -> RouteEntry {
    RouteEntry {
        executor: "claude".to_string(),
        model: "claude-sonnet-4-6".to_string(),
        ssh_target: None,
        remote_workdir: None,
        effort: None,
        timeout_secs: None,
    }
}

fn args() -> DispatchArgs {
    DispatchArgs {
        phase: Phase::Implement,
        task: "example-task".to_string(),
        workdir: PathBuf::from("/tmp/gal-workdir"),
        timeout_secs: 300,
        routing_path: None,
        receipt_path: None,
        ..DispatchArgs::default()
    }
}

#[test]
fn finalize_review_accepts_one_shot_route_before_receipt_gate() {
    let request = crate::routing::OneShotRouteRequest {
        executor: Some("claude".into()),
        model: Some("one-shot-model".into()),
        ..Default::default()
    };
    let binding = match crate::routing::resolve_one_shot_route(
        &request,
        &crate::routing::RoutingTable::default(),
        None,
    )
    .unwrap()
    {
        crate::routing::ResolvedOneShotRoute::Routed(binding) => binding,
        crate::routing::ResolvedOneShotRoute::Host(_) => unreachable!(),
    };
    let mut dispatch_args = args();
    dispatch_args.phase = Phase::FinalizeReview;

    let outcome = run_dispatch_with_context(
        &dispatch_args,
        "review spec",
        Some(&crate::dispatch::AttemptContext::default().with_routed_binding(binding)),
    );

    assert_eq!(outcome.reason.as_deref(), Some("pipeline-receipt-required"));
    assert_eq!(outcome.exit_code, 2);
}

#[test]
fn local_route_spawn_config_uses_configured_executor_not_ssh() {
    let entry = local_entry();
    let cfg = build_local_spawn_config(&entry, &args(), "spec text", &[]);
    assert_eq!(cfg.executor, "claude");
    assert_ne!(cfg.executor, "ssh");
}

#[test]
fn local_route_spawn_config_preserves_task_phase_model_workdir() {
    let entry = local_entry();
    let a = args();
    let cfg = build_local_spawn_config(&entry, &a, "spec text", &[]);
    assert_eq!(cfg.task_id, "example-task");
    assert_eq!(cfg.phase, "implement");
    assert_eq!(cfg.actual_model, "claude-sonnet-4-6");
    assert_eq!(cfg.workdir, PathBuf::from("/tmp/gal-workdir"));
}

#[test]
fn local_route_spawn_config_delivers_spec_on_stdin_for_stdin_adapters() {
    // claude's adapter uses stdin delivery — the spec must appear verbatim on stdin,
    // not folded into executor_args.
    let entry = local_entry();
    let cfg = build_local_spawn_config(&entry, &args(), "the task spec", &[]);
    assert_eq!(cfg.spec, "the task spec");
}

#[test]
fn local_route_spawn_config_sets_default_log_dir_under_workdir() {
    let entry = local_entry();
    let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
    assert_eq!(
        cfg.log_dir,
        PathBuf::from("/tmp/gal-workdir")
            .join(".dev/pipeline")
            .join(gal_foundation::time::utc_date_compact())
            .join("test-direct")
    );
}

#[test]
fn local_route_spawn_config_threads_receipt_path() {
    let entry = local_entry();
    let mut a = args();
    a.receipt_path = Some(PathBuf::from(
        "/tmp/gal-workdir/.dev/pipeline/plan-fixture/example.receipt.md",
    ));
    let cfg = build_local_spawn_config(&entry, &a, "spec", &[]);
    assert_eq!(
        cfg.receipt_path,
        Some(PathBuf::from(
            "/tmp/gal-workdir/.dev/pipeline/plan-fixture/example.receipt.md"
        ))
    );
}

#[test]
fn codex_local_spawn_config_bypasses_codex_sandbox_for_each_phase() {
    for phase in ["implement", "test", "audit"] {
        let mut dispatch_args = args();
        dispatch_args.phase = crate::stage::Phase::from_str(phase).unwrap();
        let entry = RouteEntry {
            executor: "codex".to_string(),
            model: "gpt-5".to_string(),
            ssh_target: None,
            remote_workdir: None,
            effort: None,
            timeout_secs: None,
        };
        let config = build_local_spawn_config(&entry, &dispatch_args, "spec", &[]);
        assert!(config
            .executor_args
            .iter()
            .any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox"));
        assert!(!config
            .executor_args
            .iter()
            .any(|arg| arg == "-s" || arg == "--sandbox" || arg == "workspace-write"));
    }
}

#[test]
fn unset_log_dir_override_is_byte_identical_to_default() {
    let entry = local_entry();
    let a = args();
    assert!(a.log_dir_override.is_none());
    let cfg = build_local_spawn_config(&entry, &a, "spec", &[]);
    assert_eq!(
        cfg.log_dir,
        SpawnConfig::default_log_dir(&PathBuf::from("/tmp/gal-workdir")),
        "unset log_dir_override must produce the date-root default log_dir"
    );
}

#[test]
fn log_dir_override_is_honored_in_composed_spawn_config() {
    let entry = local_entry();
    let mut a = args();
    a.log_dir_override = Some(PathBuf::from(
        "/tmp/gal-workdir/.dev/executor-smoke/run-1/logs",
    ));
    let cfg = build_local_spawn_config(&entry, &a, "spec", &[]);
    assert_eq!(
        cfg.log_dir,
        PathBuf::from("/tmp/gal-workdir/.dev/executor-smoke/run-1/logs")
    );
}

#[test]
fn contract_provenance_reaches_local_and_remote_spawn_config_identically() {
    use crate::dispatch::ContractProvenance;

    let provenance = ContractProvenance {
        path: PathBuf::from("/tmp/gal-workdir/plugins/gal-core/agents/golem-implementer.agent.md"),
        source: "workdir".to_string(),
    };

    let mut a = args();
    a.contract_provenance = Some(provenance.clone());

    let local_entry = local_entry();
    let local_cfg = build_local_spawn_config(&local_entry, &a, "spec", &[]);
    assert_eq!(local_cfg.contract_provenance, Some(provenance.clone()));

    let remote_entry = RouteEntry {
        executor: "claude".to_string(),
        model: "claude-sonnet-4-6".to_string(),
        ssh_target: Some("user@build-box".to_string()),
        remote_workdir: Some("/home/user/gal-remote".to_string()),
        effort: None,
        timeout_secs: None,
    };
    let remote_cfg = build_remote_spawn_config(&remote_entry, &a, "spec");
    assert_eq!(remote_cfg.contract_provenance, Some(provenance));
}

#[test]
fn local_spawn_config_preserves_incoming_timeout_when_route_has_none() {
    let entry = local_entry();
    assert_eq!(entry.timeout_secs, None);
    let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
    assert_eq!(cfg.timeout_secs, 300);
}

#[test]
fn local_spawn_config_uses_route_timeout_override_when_set() {
    let mut entry = local_entry();
    entry.timeout_secs = Some(900);
    let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
    assert_eq!(cfg.timeout_secs, 900);
}

#[test]
fn remote_spawn_config_uses_route_timeout_override_when_set() {
    let mut entry = RouteEntry {
        executor: "claude".to_string(),
        model: "claude-sonnet-4-6".to_string(),
        ssh_target: Some("user@build-box".to_string()),
        remote_workdir: Some("/home/user/gal-remote".to_string()),
        effort: None,
        timeout_secs: None,
    };
    let cfg = build_remote_spawn_config(&entry, &args(), "spec");
    assert_eq!(cfg.timeout_secs, 300);

    entry.timeout_secs = Some(120);
    let cfg = build_remote_spawn_config(&entry, &args(), "spec");
    assert_eq!(cfg.timeout_secs, 120);
}
