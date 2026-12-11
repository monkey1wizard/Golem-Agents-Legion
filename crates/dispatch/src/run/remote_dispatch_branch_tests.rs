use super::*;
use crate::cli::DispatchArgs;
use crate::stage::Phase;
use std::path::PathBuf;

fn remote_entry(executor: &str) -> RouteEntry {
    RouteEntry {
        executor: executor.to_string(),
        model: "claude-sonnet-4-6".to_string(),
        ssh_target: Some("user@build-box".to_string()),
        remote_workdir: Some("/home/user/gal-remote".to_string()),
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
fn remote_spawn_config_uses_ssh_as_the_executor() {
    let entry = remote_entry("claude");
    let cfg = build_remote_spawn_config(&entry, &args(), "spec text");
    assert_eq!(cfg.executor, "ssh");
}

#[test]
fn remote_spawn_config_composes_batch_mode_target_and_remote_command() {
    let entry = remote_entry("claude");
    let cfg = build_remote_spawn_config(&entry, &args(), "spec text");
    assert_eq!(cfg.executor_args[0], "-o");
    assert_eq!(cfg.executor_args[1], "BatchMode=yes");
    assert_eq!(cfg.executor_args[2], "user@build-box");
    let remote_cmd = &cfg.executor_args[3];
    assert!(remote_cmd.starts_with("cd '/home/user/gal-remote' && 'claude'"));
}

#[test]
fn remote_spawn_config_places_receipt_freshness_before_executor() {
    let entry = remote_entry("claude");
    let mut dispatch_args = args();
    dispatch_args.receipt_path = Some(PathBuf::from(
        "/tmp/gal-workdir/.dev/pipeline/plan-fixture/plan/current-task-test.receipt.md",
    ));
    let cfg = build_remote_spawn_config(&entry, &dispatch_args, "spec text");
    let remote_cmd = &cfg.executor_args[3];
    let invalidation = remote_cmd.find("rm -f --").unwrap();
    let executor = remote_cmd.find("'claude'").unwrap();
    assert!(invalidation < executor);
    assert!(remote_cmd.contains(REMOTE_RECEIPT_FRESHNESS_MARKER));
    assert!(remote_cmd.contains("mkdir -- '.dev/pipeline/.locks/"));
}

#[test]
fn remote_spawn_config_delivers_spec_on_stdin() {
    let entry = remote_entry("claude");
    let cfg = build_remote_spawn_config(&entry, &args(), "the task spec");
    assert_eq!(cfg.spec, "the task spec");
}

#[test]
fn remote_spawn_config_preserves_task_phase_and_model() {
    let entry = remote_entry("codex");
    let cfg = build_remote_spawn_config(&entry, &args(), "spec");
    assert_eq!(cfg.task_id, "example-task");
    assert_eq!(cfg.phase, "implement");
    assert_eq!(cfg.actual_model, "claude-sonnet-4-6");
}

// Regression: an `agy` route's `--add-dir` must carry the *remote*
// workdir (where agy actually runs, over ssh), not the local control-node
// `args.workdir`. `remote_entry` sets `remote_workdir` to
// "/home/user/gal-remote" while `args()` sets the local `workdir` to
// "/tmp/gal-workdir" — the two differ, so this exercises the divergent
// case. `ssh_args` always returns exactly four elements
// (`-o`, `BatchMode=yes`, target, remote_cmd), and every adapter argument
// — including `--add-dir` and its value — is POSIX-single-quoted inside
// that fourth element by `remote_command`/`shell_quote`, so `--add-dir`
// never appears as a standalone `executor_args` element.
#[test]
fn remote_spawn_config_uses_remote_workdir_for_agy_add_dir() {
    let entry = remote_entry("agy");
    let cfg = build_remote_spawn_config(&entry, &args(), "spec text");
    assert_eq!(cfg.executor_args.len(), 4);
    let remote_cmd = &cfg.executor_args[3];
    assert!(
        remote_cmd.contains("'--add-dir' '/home/user/gal-remote'"),
        "remote spawn config should use remote_workdir not args.workdir"
    );
    assert!(
        !remote_cmd.contains("/tmp/gal-workdir"),
        "remote spawn config should use remote_workdir not args.workdir"
    );
}

fn write_routing(dir: &std::path::Path, json: &str) -> PathBuf {
    let p = dir.join("routing.json");
    std::fs::write(&p, json).unwrap();
    p
}

fn effort_args(routing: PathBuf, workdir: PathBuf) -> DispatchArgs {
    DispatchArgs {
        phase: Phase::Audit, // role AUDITOR
        task: "example-task".to_string(),
        workdir,
        timeout_secs: 5,
        routing_path: Some(routing),
        stdout_quiet: true,
        ..DispatchArgs::default()
    }
}

#[test]
fn copilot_mcp_disable_missing_file_is_empty_no_warning() {
    let tmp = tempfile::TempDir::new().unwrap();
    let missing = tmp.path().join("nope.json");
    let (names, warn) = copilot_mcp_disable_names(Some(missing));
    assert!(names.is_empty());
    assert!(
        warn.is_none(),
        "missing file is a valid empty state, no warning"
    );
    assert_eq!(copilot_mcp_disable_names(None).0.len(), 0);
}

#[test]
fn copilot_mcp_disable_reads_sorted_keys_no_hardcoded_names() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("mcp-config.json");
    std::fs::write(
        &cfg,
        r#"{"mcpServers":{"zeta":{"command":"z"},"alpha":{"command":"a"}}}"#,
    )
    .unwrap();
    let (names, warn) = copilot_mcp_disable_names(Some(cfg));
    assert!(warn.is_none());
    assert_eq!(names, vec!["alpha".to_string(), "zeta".to_string()]);
}

#[test]
fn copilot_mcp_disable_malformed_is_empty_with_warning() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("mcp-config.json");
    std::fs::write(&cfg, "{ not valid json ]]]").unwrap();
    let (names, warn) = copilot_mcp_disable_names(Some(cfg));
    assert!(names.is_empty());
    assert!(
        warn.is_some_and(|w| w.contains("not valid JSON")),
        "malformed config must warn, never silently fall back"
    );
}

#[test]
fn copilot_mcp_disable_absent_key_is_empty() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("mcp-config.json");
    std::fs::write(&cfg, r#"{"other":1}"#).unwrap();
    let (names, warn) = copilot_mcp_disable_names(Some(cfg));
    assert!(names.is_empty());
    assert!(warn.is_none());
}

#[test]
fn effort_syntactic_contract() {
    assert!(is_valid_effort("high"));
    assert!(is_valid_effort("x-high"));
    assert!(is_valid_effort("gpt.5_mini-2"));
    assert!(!is_valid_effort("")); // empty
    assert!(!is_valid_effort("has space"));
    assert!(!is_valid_effort("quote\"d"));
    assert!(!is_valid_effort("new\nline"));
    assert!(!is_valid_effort("semi;colon"));
}

#[test]
fn effort_on_unsupporting_executor_degrades_unsupported() {
    let tmp = tempfile::TempDir::new().unwrap();
    let routing = write_routing(
        tmp.path(),
        r#"{"executorRouting":{"executors":{"unregistered":"some-model"},"pipeline":{"AUDITOR":{"executor":"unregistered","effort":"high"}}}}"#,
    );
    let out = run_dispatch(&effort_args(routing, tmp.path().to_path_buf()), "spec");
    assert_eq!(out.reason.as_deref(), Some("unsupported-effort"));
    assert_eq!(out.exit_code, 2);
    assert!(out.log_path.is_none(), "must not spawn / write a log");
}

#[test]
fn invalid_effort_on_supporting_executor_degrades_invalid() {
    let tmp = tempfile::TempDir::new().unwrap();
    let routing = write_routing(
        tmp.path(),
        r#"{"executorRouting":{"executors":{"claude":"claude-sonnet-4-6"},"pipeline":{"AUDITOR":{"executor":"claude","effort":"bad value"}}}}"#,
    );
    let out = run_dispatch(&effort_args(routing, tmp.path().to_path_buf()), "spec");
    assert_eq!(out.reason.as_deref(), Some("invalid-effort"));
    assert_eq!(out.exit_code, 2);
    assert!(out.log_path.is_none(), "must not spawn / write a log");
}

#[test]
fn local_route_never_composes_ssh_argv() {
    let entry = RouteEntry {
        executor: "claude".to_string(),
        model: "claude-sonnet-4-6".to_string(),
        ssh_target: None,
        remote_workdir: None,
        effort: None,
        timeout_secs: None,
    };
    let cfg = build_local_spawn_config(&entry, &args(), "spec", &[]);
    assert_ne!(cfg.executor, "ssh");
}
