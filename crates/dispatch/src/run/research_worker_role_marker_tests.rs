//! Locked seam: the `role=` field rendering of the `Dispatch:` marker
//! (and its degrade/stderr echoes) in `run_dispatch`. For a research dispatch
//! (`DispatchArgs.worker` set to `Some(n)`), the marker's `role=` field must
//! render `RESEARCHER#<n>`; a pipeline dispatch (`worker: None`) keeps the bare
//! role name (e.g. `CODER`).
//!
//! `run_dispatch` prints the marker with `println!`/`eprintln!` directly.
//! `DispatchOutcome` carries no field with the rendered role text, and this
//! crate has no stdio-capture dev-dependency — adding one is out of this
//! task's allowlist (`Cargo.toml` is not a Test Path, and Production Paths are
//! frozen at the locked seam). To observe the actual printed bytes without
//! touching either, this probe re-invokes the running test binary as a child
//! process (`std::env::current_exe()`, always available to a `cargo test`
//! binary — unlike `CARGO_BIN_EXE_*`, which Cargo sets only for integration
//! tests/benches/examples, never for a lib's own unit-test binary) filtered to
//! one marker-printing test with `--exact --nocapture`, and reads that child's
//! real stdout.
use super::*;
use crate::cli::DispatchArgs;
use crate::stage::Phase;
use std::io::Write;
use std::process::Command;

/// Set only in the child process spawned by `run_role_marker_subprocess`, so
/// the top-level `cargo test` run of this same test body is a no-op.
const SUBPROCESS_ENV: &str = "GAL_ROLE_MARKER_SUBPROCESS";
const WORKER_ENV: &str = "GAL_ROLE_MARKER_WORKER";
const ROUTING_ENV: &str = "GAL_ROLE_MARKER_ROUTING_PATH";

fn no_routing_args(
    phase: Phase,
    routing_path: std::path::PathBuf,
    worker: Option<u32>,
) -> DispatchArgs {
    DispatchArgs {
        phase,
        task: "STUB-03".to_string(),
        workdir: std::env::temp_dir(),
        timeout_secs: 5,
        routing_path: Some(routing_path),
        stdout_quiet: false,
        worker,
        ..DispatchArgs::default()
    }
}

/// The child-process body: runs `run_dispatch` against an empty routing table
/// so it takes the deterministic, network-free `no-routing` degrade branch and
/// prints the `Dispatch:` marker (with its `role=` field) to real stdout. Never
/// asserts — the parent process reads this child's captured stdout instead.
#[test]
fn dispatch_marker_role_field_subprocess_body() {
    let Ok(_) = std::env::var(SUBPROCESS_ENV) else {
        return; // top-level `cargo test` run: not the filtered child, no-op.
    };
    let worker = std::env::var(WORKER_ENV).ok().and_then(|v| v.parse().ok());
    let routing_path = std::env::var(ROUTING_ENV).expect("parent sets routing path env");
    let phase = if worker.is_some() {
        Phase::Investigate
    } else {
        Phase::Implement
    };
    let args = no_routing_args(phase, std::path::PathBuf::from(routing_path), worker);
    let _ = run_dispatch(&args, "spec text");
}

/// Spawns this same test binary, filtered to `dispatch_marker_role_field_subprocess_body`
/// with `worker` threaded through via env, and returns that child's real stdout.
fn run_role_marker_subprocess(worker: Option<u32>) -> String {
    let mut routing = tempfile::NamedTempFile::new().expect("create temp routing file");
    routing
        .write_all(b"{ \"executorRouting\": {} }")
        .expect("write empty routing table");

    let exe = std::env::current_exe().expect("current test binary path");
    let mut cmd = Command::new(exe);
    cmd.arg("--exact")
        .arg("run::research_worker_role_marker_tests::dispatch_marker_role_field_subprocess_body")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env(SUBPROCESS_ENV, "1")
        .env(ROUTING_ENV, routing.path());
    if let Some(w) = worker {
        cmd.env(WORKER_ENV, w.to_string());
    } else {
        cmd.env_remove(WORKER_ENV);
    }
    let output = cmd.output().expect("spawn self as child test process");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn research_dispatch_marker_renders_researcher_hash_worker() {
    let stdout = run_role_marker_subprocess(Some(2));
    assert!(
        stdout.contains("role=RESEARCHER#2"),
        "dispatch marker renders RESEARCHER#2"
    );
}

#[test]
fn pipeline_dispatch_marker_keeps_bare_role_name() {
    let stdout = run_role_marker_subprocess(None);
    assert!(
        stdout.contains("role=CODER") && !stdout.contains("role=CODER#"),
        "pipeline dispatch marker keeps bare role name CODER"
    );
}

#[test]
fn resolve_dispatch_mode_text_marker_reports_absent_host() {
    let stdout = run_role_marker_subprocess(None);
    assert!(stdout.contains("reason=no-routing host=none"), "{stdout}");
}
