//! `DispatchOutcome.reason` carries the same machine-readable token the `Dispatch:`
//! marker prints, so an in-process caller (the SSH executor-smoke adapter) can classify
//! a degrade without parsing stdout. These exercise deterministic, network-free degrade
//! paths; the remote receipt-fetch-failure reason (`remote-receipt-fetch-failed`) is
//! exercised by the live remote path, not a unit test.
use super::*;
use crate::cli::DispatchArgs;
use crate::stage::Phase;
use std::io::Write;

fn args_with_routing(routing_path: std::path::PathBuf) -> DispatchArgs {
    DispatchArgs {
        phase: Phase::Audit,
        task: "T-SMOKE".to_string(),
        workdir: std::env::temp_dir(),
        timeout_secs: 5,
        routing_path: Some(routing_path),
        stdout_quiet: true,
        ..DispatchArgs::default()
    }
}

#[test]
fn no_routing_entry_reason_is_no_routing() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(b"{ \"executorRouting\": {} }").unwrap();
    let outcome = run_dispatch(&args_with_routing(f.path().to_path_buf()), "spec");
    assert_eq!(outcome.exit_code, 2);
    assert!(outcome.terminal_state.is_none());
    assert_eq!(outcome.reason.as_deref(), Some("no-routing"));
}

#[test]
fn run_outcome_contract_carries_evidence_on_degraded_paths() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(b"{ \"executorRouting\": {} }").unwrap();
    let outcome = run_dispatch(&args_with_routing(f.path().to_path_buf()), "spec");
    assert!(matches!(
        outcome.evidence.availability,
        crate::availability::Availability::Unknown { .. }
    ));
    assert_eq!(outcome.evidence.receipt_snapshot, None);
    assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);
    assert_eq!(outcome.evidence.provider_started, Some(false));

    let mut unavailable = tempfile::NamedTempFile::new().unwrap();
    unavailable
            .write_all(
                br#"{ "executorRouting": { "executors": { "fixture-missing-executor": "model" }, "pipeline": { "AUDITOR": { "executor": "fixture-missing-executor" } } } }"#,
            )
            .unwrap();
    let outcome = run_dispatch(&args_with_routing(unavailable.path().to_path_buf()), "spec");
    assert!(matches!(
        outcome.evidence.availability,
        crate::availability::Availability::Missing { .. }
    ));
    assert_eq!(outcome.evidence.provider_started, Some(false));
    assert_eq!(outcome.evidence.receipt_snapshot, None);
    assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);

    let mut malformed_route = tempfile::NamedTempFile::new().unwrap();
    malformed_route.write_all(
            br#"{ "executorRouting": { "executors": { "claude": "model" }, "pipeline": { "AUDITOR": { "executor": "claude", "effort": "bad value" } } } }"#,
        ).unwrap();
    let outcome = run_dispatch(
        &args_with_routing(malformed_route.path().to_path_buf()),
        "spec",
    );
    assert_eq!(outcome.reason.as_deref(), Some("invalid-effort"));
    assert_eq!(outcome.evidence.provider_started, Some(false));
    assert!(matches!(
        outcome.evidence.availability,
        crate::availability::Availability::Unknown { .. }
    ));
    assert_eq!(outcome.evidence.receipt_snapshot, None);
    assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);

    let mut half_remote = tempfile::NamedTempFile::new().unwrap();
    half_remote.write_all(
            br#"{ "executorRouting": { "executors": { "claude": "model" }, "pipeline": { "AUDITOR": { "executor": "claude", "sshTarget": "user@remote" } } } }"#,
        ).unwrap();
    let outcome = run_dispatch(&args_with_routing(half_remote.path().to_path_buf()), "spec");
    assert_eq!(outcome.reason.as_deref(), Some("remote-missing-workdir"));
    assert_eq!(outcome.evidence.provider_started, Some(false));
    assert_eq!(outcome.evidence.receipt_snapshot, None);
    assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);
}

#[test]
fn invalid_effort_with_provenance_still_degrades_cleanly() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(
        br#"{ "executorRouting": {
                "executors": { "claude": "claude-sonnet-4-6" },
                "pipeline": { "AUDITOR": { "executor": "claude", "effort": "not valid!" } }
            } }"#,
    )
    .unwrap();
    let mut args = args_with_routing(f.path().to_path_buf());
    args.contract_provenance = Some(crate::dispatch::ContractProvenance {
        path: std::path::PathBuf::from("/repo/plan.prompt.md"),
        source: "workdir".to_string(),
    });
    args.receipt_path = Some(std::path::PathBuf::from("receipt.md"));
    let outcome = run_dispatch(&args, "spec");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.reason.as_deref(), Some("invalid-effort"));
}

#[test]
fn half_configured_remote_route_reason_is_remote_missing_workdir() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(
        br#"{ "executorRouting": {
                "executors": { "claude": "claude-sonnet-4-6" },
                "pipeline": { "AUDITOR": { "executor": "claude", "sshTarget": "user@remote" } }
            } }"#,
    )
    .unwrap();
    let outcome = run_dispatch(&args_with_routing(f.path().to_path_buf()), "spec");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.reason.as_deref(), Some("remote-missing-workdir"));
}

#[test]
fn pipeline_dispatch_without_receipt_is_rejected() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(b"{ \"executorRouting\": {} }").unwrap();
    let mut args = args_with_routing(f.path().to_path_buf());
    args.contract_provenance = Some(crate::dispatch::ContractProvenance {
        path: std::path::PathBuf::from("/repo/plan.prompt.md"),
        source: "workdir".to_string(),
    });
    args.receipt_path = None;
    let outcome = run_dispatch(&args, "spec");
    assert_eq!(
        outcome.reason.as_deref(),
        Some("pipeline-receipt-required"),
        "pipeline dispatch without a receipt must be rejected"
    );
    assert_eq!(
        outcome.exit_code, 2,
        "pipeline dispatch without a receipt must be rejected"
    );
    assert_eq!(outcome.evidence.provider_started, Some(false));
    assert_eq!(outcome.evidence.receipt_snapshot, None);
    assert_eq!(outcome.evidence.cleanup, CleanupDisposition::Unknown);
}

#[test]
fn run_outcome_contract_mocked_ssh_receipt_output_obeys_exact_snapshot_cap() {
    let root = tempfile::tempdir().unwrap();
    let receipt_rel = PathBuf::from(".dev/pipeline/task.receipt.md");
    let output_file = root.path().join("mock-output");
    for (payload, overflows) in [(b"123".as_slice(), false), (b"1234".as_slice(), true)] {
        std::fs::write(&output_file, payload).unwrap();
        let mut prepared = prepare_receipt_path(root.path(), &receipt_rel).unwrap();
        #[cfg(unix)]
        let mut command = {
            let mut command = std::process::Command::new("cat");
            command.arg(&output_file);
            command
        };
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "type"]).arg(&output_file);
            command
        };
        // Keep the command disposable and deterministic while exercising the same
        // fetch, write_fetched, and snapshot path used by run_dispatch.
        command.env_clear();
        let fetched = fetch_and_snapshot_receipt(
            command,
            Duration::from_secs(2),
            3,
            &prepared,
            root.path().join(&receipt_rel),
        );
        if overflows {
            assert_eq!(
                fetched.failure_reason,
                Some("remote-receipt-fetch-too-large")
            );
            assert!(fetched.snapshot.is_none());
            assert!(!prepared.path().exists());
        } else {
            let snapshot = fetched.snapshot.expect("exact-limit receipt snapshot");
            assert_eq!(std::fs::read(prepared.path()).unwrap(), payload);
            assert_eq!(snapshot.bytes, payload);
            assert_eq!(
                snapshot.sha256,
                format!("{:x}", sha2::Sha256::digest(payload))
            );
            assert_eq!(snapshot.path, root.path().join(&receipt_rel));
        }
        prepared.release_checked().unwrap();
    }
}
