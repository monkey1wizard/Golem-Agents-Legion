//! `gal` CLI entry point.
//!
//! Entry switch: the Rust binary is the single entry for the gal workflow
//! command surface. See `gal_engine::CommandKind::ALL` for the full,
//! authoritative subcommand list.

mod commands;
mod dispatch_script;
mod gal;
mod init_repo;

use commands::boundary_check::cmd_boundary_check;
use commands::converge_check::cmd_pipeline_converge_check;
use commands::dispatch::{
    cmd_consult_script, cmd_dispatch, cmd_dispatch_script, cmd_pipeline_log, cmd_research,
};
use commands::doctor::cmd_doctor;
use commands::finalize_check::cmd_finalize_check;
use commands::format_repair::cmd_format_repair;
use commands::invoke::cmd_invoke;
use commands::lifecycle::cmd_update;
use commands::marketplace_snapshot::cmd_marketplace_snapshot;
use commands::pipeline_clean::cmd_pipeline_clean;
use commands::pipeline_driver::cmd_pipeline;
use commands::pipeline_handback_check::cmd_pipeline_handback_check;
use commands::pipeline_host_hook::cmd_pipeline_host_hook;
use commands::pipeline_preflight::cmd_pipeline_preflight;
use commands::planning_check::cmd_planning_check;
use commands::prompt_check::cmd_prompt_check;
use commands::quickfix_check::cmd_quickfix_check;
use commands::quickfix_hook::cmd_quickfix_hook;
use commands::quickfix_run::cmd_quickfix_run;
use commands::refining_check::cmd_refining_check;
use commands::refresh::{cmd_dev_apply, cmd_refresh};
use commands::release::cmd_release;
use commands::release_notes::cmd_release_notes;
use commands::restore::cmd_restore;
use commands::state_merge::cmd_state_merge;
use commands::system::{
    cmd_comment_gate, cmd_commit_msg, cmd_filter_transform, cmd_init, cmd_naming_gate,
    cmd_render_adapters, cmd_translation_freshness,
};
use commands::test_engine::cmd_test_run;
use commands::usage::cmd_usage;
use gal_engine::{classify_args, Action, CommandKind, ExitCode};
use std::process::ExitCode as ProcessExitCode;

const TRUST_BEARING_COMMANDS: [CommandKind; 11] = [
    CommandKind::Pipeline,
    CommandKind::PipelinePreflight,
    CommandKind::BoundaryCheck,
    CommandKind::PipelineConvergeCheck,
    CommandKind::PipelineHandbackCheck,
    CommandKind::PlanningCheck,
    CommandKind::RefiningCheck,
    CommandKind::PromptCheck,
    CommandKind::FinalizeCheck,
    CommandKind::NamingGate,
    CommandKind::TestRun,
];

fn private_fast_path_is_valid(
    current: &std::path::Path,
    private_root: &std::path::Path,
    recovered: bool,
) -> bool {
    current.starts_with(private_root) && !recovered
}

fn handoff_applies(kind: CommandKind, args: &[String]) -> bool {
    TRUST_BEARING_COMMANDS.contains(&kind)
        || kind.as_str() == "format-repair"
        || (kind == CommandKind::Usage && commands::usage::usage_requires_handoff(args))
}

fn trusted_handoff(args: &[String]) -> Option<i32> {
    let Action::NotWired(kind) = classify_args(args) else {
        return None;
    };
    if !handoff_applies(kind, args) {
        return None;
    }
    let start = match std::env::current_dir().and_then(std::fs::canonicalize) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal: cannot resolve worktree: {error}");
            return Some(1);
        }
    };
    // Downstream repositories keep using their installed executable. Identify
    // the source checkout by the CLI package identity in its manifest, from
    // any subdirectory of it.
    let worktree = pipeline::support::worktree_root::resolve_worktree_root(&start);
    let recovery_prompt = match kind {
        CommandKind::PipelinePreflight => commands::pipeline_preflight::fresh_prompt_entry(args),
        CommandKind::Pipeline => commands::pipeline_driver::fresh_entry_prompt(args),
        _ => None,
    }
    .map(|prompt| {
        if prompt.is_absolute() {
            prompt
        } else {
            start.join(prompt)
        }
    });
    let recovered_head = if let Some(prompt) = recovery_prompt {
        match commands::pipeline_driver::recover_entry_worktree(&prompt, &worktree) {
            Ok(changed) => changed,
            Err(error) => {
                eprintln!("gal: linked-worktree recovery refused: {error}");
                return Some(1);
            }
        }
    } else {
        false
    };
    if recovered_head {
        eprintln!("gal recovery: primary branch changes merged before executable binding");
    }

    // Recovery applies to fresh prompt entries in linked checkouts even when
    // the installed CLI owns the executable. Only GAL source checkouts rebuild
    // and hand off to a private generation after a changed HEAD.
    if !pipeline::support::worktree_root::is_gal_source_checkout(&worktree) {
        if recovered_head {
            std::env::set_var("GAL_ENTRY_RECOVERY", "merged");
        }
        return None;
    }

    let current = match std::env::current_exe().and_then(std::fs::canonicalize) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal: cannot resolve running executable: {error}");
            return Some(1);
        }
    };
    let private_root = worktree.join("target/gal-pipeline/bin");
    if private_fast_path_is_valid(&current, &private_root, recovered_head) {
        if let Err(error) = validate_private_executable(&current, |path| std::fs::read(path)) {
            eprintln!("gal: {error}");
            return Some(1);
        }
        return None;
    }

    let manifest = worktree.join("Cargo.toml");
    let child = match commands::pipeline_execution::build_private_generation(&worktree, &manifest) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal: private executable unavailable: {error}");
            return Some(1);
        }
    };
    let child_hash = match std::fs::read(&child) {
        Ok(bytes) => {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(bytes))
        }
        Err(error) => {
            eprintln!(
                "gal: cannot validate bound executable {}: {error}",
                child.display()
            );
            return Some(1);
        }
    };
    if child
        .parent()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        != Some(child_hash.as_str())
    {
        eprintln!("gal: bound executable path/hash mismatch");
        return Some(1);
    }
    let status = match run_bound_child(&child, args, recovered_head) {
        Ok(status) => status,
        Err(error) => {
            eprintln!(
                "gal: cannot launch bound executable {}: {error}",
                child.display()
            );
            return Some(1);
        }
    };
    eprintln!(
        "gal handoff: action={} child_path={} child_sha256={} exit_status={status}",
        args.first().map(String::as_str).unwrap_or_default(),
        child.display(),
        child_hash
    );
    Some(status)
}

/// Runs the bound executable with this process's stdio, so its output reaches the terminal while
/// it runs instead of after it exits, and returns its exit status.
fn run_bound_child(
    child: &std::path::Path,
    args: &[String],
    recovered_head: bool,
) -> std::io::Result<i32> {
    let mut handoff = std::process::Command::new(child);
    handoff.args(args);
    if recovered_head {
        handoff.env("GAL_ENTRY_RECOVERY", "merged");
    }
    Ok(handoff.status()?.code().unwrap_or(1))
}

fn validate_private_executable(
    current: &std::path::Path,
    read: impl FnOnce(&std::path::Path) -> std::io::Result<Vec<u8>>,
) -> Result<(), String> {
    let expected_hash = current
        .parent()
        .and_then(std::path::Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| "bound private executable path has no valid hash directory".to_string())?;
    let bytes = read(current).map_err(|error| {
        format!(
            "cannot read bound private executable {}: {error}",
            current.display()
        )
    })?;
    use sha2::{Digest, Sha256};
    let observed = format!("{:x}", Sha256::digest(bytes));
    if expected_hash != observed {
        return Err("bound private executable hash mismatch".into());
    }
    Ok(())
}

fn print_help() {
    println!("gal — GAL bootstrap CLI");
    println!();
    println!("Usage: gal <command> [options]");
    println!("       gal --version");
    println!("       gal --help");
    println!();
    println!("Commands:");
    for cmd in CommandKind::ALL {
        println!("  {}", cmd.as_str());
    }
    println!();
    println!("Options:");
    println!("  doctor --dry-run                  Read-only health check (no filesystem changes)");
    println!("  init [--blank]                    Initialize GAL in the current repository");
    println!("  render-adapters                   Re-render AGENTS.md from .dev/project.md");
    println!("  translation-freshness            Report docs/i18n translation freshness");
    println!("  refresh                           Machine setup: render ~/.gal/plugins/gal from the installed GAL");
}

type Handler = fn(&[String]) -> ExitCode;

/// Maps a registered subcommand name, as given by `CommandKind::as_str`, to its
/// handler. `classify_args` decides which names are registered. A name with no
/// entry here returns `None`.
fn handler_for(name: &str) -> Option<Handler> {
    let handler: Handler = match name {
        "update" => cmd_update,
        "dispatch" => cmd_dispatch,
        "pipeline" => cmd_pipeline,
        "doctor" => cmd_doctor,
        "commit-msg" => cmd_commit_msg,
        // wired git clean/smudge filters
        "clean" => |args| cmd_filter_transform(args, false),
        "smudge" => |args| cmd_filter_transform(args, true),
        "init" => cmd_init,
        "render-adapters" => cmd_render_adapters,
        "translation-freshness" => |_| cmd_translation_freshness(),
        "dispatch-script" => cmd_dispatch_script,
        "consult-script" => cmd_consult_script,
        "naming-gate" => cmd_naming_gate,
        "comment-gate" => cmd_comment_gate,
        "finalize-check" => cmd_finalize_check,
        "format-repair" => cmd_format_repair,
        "pipeline-log" => cmd_pipeline_log,
        "pipeline-clean" => cmd_pipeline_clean,
        "release" => cmd_release,
        "release-notes" => cmd_release_notes,
        "refresh" => cmd_refresh,
        "pipeline-converge-check" => cmd_pipeline_converge_check,
        "pipeline-handback-check" => cmd_pipeline_handback_check,
        "boundary-check" => cmd_boundary_check,
        "pipeline-preflight" => cmd_pipeline_preflight,
        "planning-check" => cmd_planning_check,
        "prompt-check" => cmd_prompt_check,
        "refining-check" => cmd_refining_check,
        "restore" => cmd_restore,
        "marketplace-snapshot" => cmd_marketplace_snapshot,
        "state-merge" => cmd_state_merge,
        "pipeline-host-hook" => |args| cmd_pipeline_host_hook(&args[1..]),
        "research" => cmd_research,
        "usage" => cmd_usage,
        "invoke" => cmd_invoke,
        "quickfix-check" => cmd_quickfix_check,
        "quickfix-run" => cmd_quickfix_run,
        "quickfix-hook" => cmd_quickfix_hook,
        "test-run" => cmd_test_run,
        _ => return None,
    };
    Some(handler)
}

/// Runs a classified subcommand. A registered name with no handler reports
/// `NotWired`.
fn dispatch_registered(name: &str, args: &[String]) -> ExitCode {
    match handler_for(name) {
        Some(handler) => handler(args),
        None => ExitCode::NotWired,
    }
}

fn run(args: &[String]) -> ExitCode {
    if !cfg!(test) {
        if let Some(code) = trusted_handoff(args) {
            return match code {
                0 => ExitCode::Success,
                64 => ExitCode::Usage,
                _ => ExitCode::Error,
            };
        }
    }
    match classify_args(args) {
        Action::Version => {
            // GAL_GIT_STAMP is baked by build.rs; empty on a packaged build with no git.
            let stamp = env!("GAL_GIT_STAMP");
            if stamp.is_empty() {
                println!("gal {}", env!("CARGO_PKG_VERSION"));
            } else {
                println!("gal {} ({})", env!("CARGO_PKG_VERSION"), stamp);
            }
            ExitCode::Success
        }
        Action::Help => {
            print_help();
            ExitCode::Success
        }
        Action::MissingCommand => {
            // Bare `gal` (no args) prints help and exits 0. winget validation
            // bare-executes the installed exe (both Packages\… and WinGet\Links\
            // paths) and records the exit code; a non-zero here is treated as an
            // install failure. An unknown subcommand still exits Usage(64) below.
            print_help();
            ExitCode::Success
        }
        Action::NotWired(kind) => dispatch_registered(kind.as_str(), args),
        Action::UnknownCommand(cmd) => {
            // Keep compatibility with Codex manifests rendered before the
            // canonical `gal pipeline-host-hook <event>` command was adopted.
            if cmd == "hook" {
                return cmd_pipeline_host_hook(&args[1..]);
            }
            if cmd == "dev-apply" {
                return cmd_dev_apply(args);
            }
            eprintln!("gal: unknown command '{cmd}'. Run `gal --help`.");
            ExitCode::Usage
        }
    }
}

fn main() -> ProcessExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = trusted_handoff(&args) {
        return ProcessExitCode::from(code.clamp(0, 255) as u8);
    }
    run(&args).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_applies_to_valid_usage_writes_and_existing_commands() {
        let end = [
            "usage",
            "end",
            "--operation",
            "op-0123456789abcdef",
            "--status",
            "completed",
        ]
        .map(str::to_owned);
        let report = ["usage", "report"].map(str::to_owned);
        assert!(handoff_applies(CommandKind::Usage, &end));
        assert!(!handoff_applies(CommandKind::Usage, &report));
        for kind in TRUST_BEARING_COMMANDS {
            assert!(handoff_applies(kind, &[]));
        }
        assert!(handoff_applies(CommandKind::FormatRepair, &[]));
    }

    const HANDOFF_PROBE: &str = "GAL_HANDOFF_STREAM_PROBE";
    const HANDOFF_RELEASE: &str = "GAL_HANDOFF_STREAM_RELEASE";
    const HANDOFF_EARLY_LINE: &str = "handoff-stream-probe-early-line";

    fn probe_args() -> Vec<String> {
        [
            "--exact",
            "tests::handoff_stream_probe",
            "--nocapture",
            "--include-ignored",
            "--test-threads=1",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// Process roles of the streaming test. As `parent` it hands off to a copy of itself in the
    /// `child` role. As `child` it prints one line, then waits for the release file.
    #[test]
    #[ignore = "runs only as a subprocess of the handoff streaming test"]
    fn handoff_stream_probe() {
        let release = std::env::var_os(HANDOFF_RELEASE).map(std::path::PathBuf::from);
        match std::env::var(HANDOFF_PROBE).as_deref() {
            Ok("parent") => {
                std::env::set_var(HANDOFF_PROBE, "child");
                let exe = std::env::current_exe().unwrap();
                assert_eq!(run_bound_child(&exe, &probe_args(), false).unwrap(), 0);
            }
            Ok("child") => {
                use std::io::Write;
                let mut out = std::io::stdout();
                writeln!(out, "{HANDOFF_EARLY_LINE}").unwrap();
                out.flush().unwrap();
                let release = release.unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
                while !release.exists() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            _ => {}
        }
    }

    #[test]
    fn bound_child_output_reaches_the_terminal_while_the_child_runs() {
        let temp = tempfile::TempDir::new().unwrap();
        let release = temp.path().join("release");
        let captured = temp.path().join("stdout.txt");
        let mut parent = std::process::Command::new(std::env::current_exe().unwrap())
            .args(probe_args())
            .env(HANDOFF_PROBE, "parent")
            .env(HANDOFF_RELEASE, &release)
            .stdout(std::fs::File::create(&captured).unwrap())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut streamed = false;
        while std::time::Instant::now() < deadline {
            if std::fs::read_to_string(&captured)
                .unwrap_or_default()
                .contains(HANDOFF_EARLY_LINE)
            {
                streamed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::fs::write(&release, "").unwrap();
        let status = parent.wait().unwrap();
        assert!(status.success(), "probe parent failed: {status}");
        assert!(
            streamed,
            "the child's first line appeared only after the child exited"
        );
    }

    #[test]
    fn test_run_is_trust_bearing() {
        assert!(TRUST_BEARING_COMMANDS.contains(&CommandKind::TestRun));
        assert_eq!(TRUST_BEARING_COMMANDS.len(), 11);
        assert!(handoff_applies(CommandKind::TestRun, &[]));
    }

    #[test]
    fn recovery_forces_rebinding_from_an_existing_private_executable() {
        let root = std::path::Path::new("C:/fixture/target/gal-pipeline/bin");
        let current = root.join("generation/gal.exe");
        assert!(private_fast_path_is_valid(&current, root, false));
        assert!(!private_fast_path_is_valid(&current, root, true));
    }
    use crate::commands::doctor::RoutedExecutorHealthCheck;
    use gal_foundation::health::{HealthCheck, Severity};
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn version_flag_succeeds() {
        assert_eq!(run(&["--version".to_string()]), ExitCode::Success);
    }

    #[test]
    fn help_flag_succeeds() {
        assert_eq!(run(&["--help".to_string()]), ExitCode::Success);
    }

    #[test]
    fn no_args_prints_help_and_exits_success() {
        // Bare `gal` must exit 0 (winget sandbox bare-executes the binary).
        assert_eq!(run(&[]), ExitCode::Success);
    }

    #[test]
    fn unknown_command_is_usage() {
        assert_eq!(run(&["frobnicate".to_string()]), ExitCode::Usage);
    }

    #[test]
    fn update_is_wired_not_not_wired() {
        let result = run(&["update".to_string()]);
        assert_ne!(result, ExitCode::NotWired, "update must be wired");
    }

    #[test]
    fn dispatch_is_wired_not_not_wired() {
        let result = run(&["dispatch".to_string(), "--help".to_string()]);
        assert_ne!(result, ExitCode::NotWired, "dispatch must be wired");
    }

    #[test]
    fn pipeline_without_task_spec_is_usage_not_not_wired() {
        let result = run(&["pipeline".to_string()]);
        assert_eq!(
            result,
            ExitCode::Usage,
            "pipeline without a task spec should be a usage error"
        );
    }

    #[test]
    fn xmachine_is_retired_unknown_command() {
        // xmachine was retired (replaced by the SSH dispatch lane) — `gal xmachine`
        // is now simply an unrecognized command, not a special-cased usage error.
        let result = run(&["xmachine".to_string()]);
        assert_eq!(
            result,
            ExitCode::Usage,
            "xmachine should be classified as an unknown command"
        );
    }

    // doctor is wired
    #[test]
    fn doctor_is_wired_not_not_wired() {
        let result = run(&["doctor".to_string()]);
        assert_ne!(result, ExitCode::NotWired, "doctor must be wired");
    }

    #[test]
    fn doctor_dry_run_is_wired() {
        let result = run(&["doctor".to_string(), "--dry-run".to_string()]);
        assert_ne!(result, ExitCode::NotWired, "doctor --dry-run must be wired");
    }

    #[test]
    fn doctor_command_remains_wired_after_domain_health_aggregation() {
        let result = run(&["doctor".to_string()]);
        assert_ne!(
            result,
            ExitCode::NotWired,
            "doctor must stay wired after aggregation"
        );
    }

    #[test]
    fn routed_executor_healthcheck_warns_when_routing_file_missing() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("missing-routing.json");

        let findings = RoutedExecutorHealthCheck::with_path(missing).check();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::Warning);
        assert!(findings[0]
            .message
            .contains("skipping routed-executor readiness check"));
    }

    #[test]
    fn routed_executor_healthcheck_warns_for_indeterminate_executor() {
        let tmp = TempDir::new().unwrap();
        let routing = tmp.path().join("config.json");
        fs::write(
            &routing,
            "{\n  \"executorRouting\": {\n    \"executors\": { \"codex\": \"test-codex-model\" },\n    \"pipeline\": { \"CODER\": { \"executor\": \"codex\" } }\n  }\n}\n",
        )
        .unwrap();

        // Inject the probes so the result does not depend on the host's PATH,
        // file permissions or `codex` authentication state.
        let findings = RoutedExecutorHealthCheck::with_path(routing).check_with(
            &|_| dispatch::availability::Availability::Available {
                path: std::path::PathBuf::from("codex"),
                evidence: Vec::new(),
            },
            &|_| dispatch::dispatch::Readiness::Unknown {
                message: "authentication could not be confirmed".to_string(),
            },
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::Warning);
        assert!(findings[0]
            .message
            .contains("routed executor 'codex' readiness indeterminate"));
    }

    #[test]
    fn routed_executor_healthcheck_reports_denied_launch_path_without_indeterminate_wording() {
        let tmp = TempDir::new().unwrap();
        let routing = tmp.path().join("config.json");
        fs::write(
            &routing,
            "{\n  \"executorRouting\": {\n    \"executors\": { \"codex\": \"test-codex-model\" },\n    \"pipeline\": { \"CODER\": { \"executor\": \"codex\" } }\n  }\n}\n",
        )
        .unwrap();

        // A sandbox that cannot read a PATH entry yields `Denied`, which has its
        // own message and must not be reported as a missing executor.
        let findings = RoutedExecutorHealthCheck::with_path(routing).check_with(
            &|_| dispatch::availability::Availability::Denied {
                evidence: Vec::new(),
            },
            &|_| dispatch::dispatch::Readiness::Ready,
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::Warning);
        assert!(findings[0]
            .message
            .contains("routed executor 'codex' launch path access was denied"));
        assert!(!findings[0].message.contains("readiness indeterminate"));
        assert!(!findings[0].message.contains("not found"));
    }

    #[test]
    fn commit_msg_without_arg_returns_usage() {
        let result = run(&["commit-msg".to_string()]);
        assert_eq!(
            result,
            ExitCode::Usage,
            "commit-msg with no file arg should be Usage"
        );
    }

    #[test]
    fn dispatch_script_is_wired() {
        // dispatch-script is now wired — it emits a dispatch block and exits 0,
        // never NotWired. (Bare invocation → unknown-intent error block, still exit 0.)
        let result = run(&["dispatch-script".to_string()]);
        assert_eq!(
            result,
            ExitCode::Success,
            "dispatch-script must be wired and exit 0"
        );
    }

    #[test]
    fn dispatch_script_direct_golem_emits_role_block() {
        // A directly callable role with no pipeline context → direct block (run via the
        // entry point, exercising the real FS readers against this repo's state).
        // Emits ROLE: golem-architect and MODE: direct (see dispatch_script::model::golem_mode).
        let result = run(&["dispatch-script".to_string(), "golem-architect".to_string()]);
        assert_eq!(result, ExitCode::Success);
    }

    #[test]
    fn registered_commands_have_handlers() {
        for kind in CommandKind::ALL {
            assert!(
                handler_for(kind.as_str()).is_some(),
                "{} must have a handler",
                kind.as_str()
            );
        }
    }

    #[test]
    fn unregistered_name_has_no_handler_and_reports_not_wired() {
        assert!(handler_for("frobnicate").is_none());
        assert_eq!(dispatch_registered("frobnicate", &[]), ExitCode::NotWired);
    }

    #[test]
    fn registered_name_routes_through_classification() {
        // classify_args stays authoritative: an unregistered string never reaches
        // a handler and remains an unknown command (64).
        assert_eq!(
            classify_args(&["frobnicate".to_string()]),
            Action::UnknownCommand("frobnicate".to_string())
        );
        assert_eq!(run(&["frobnicate".to_string()]), ExitCode::Usage);
    }

    #[test]
    fn usage_report_registry_routing() {
        // Exposure follows the engine registry. The handler is registered
        // internally either way, so a registered name reaches it.
        let exposed = CommandKind::ALL.iter().any(|kind| kind.as_str() == "usage");
        let report: Vec<String> = ["usage", "report", "--run", "run-a"]
            .iter()
            .map(|item| item.to_string())
            .collect();

        assert!(handler_for("usage").is_some());
        assert_eq!(
            dispatch_registered("usage", &["usage".to_string(), "report".to_string()]),
            ExitCode::Usage,
            "the report handler is reached and rejects a missing --run"
        );
        if exposed {
            assert_ne!(run(&report), ExitCode::NotWired);
        } else {
            assert_eq!(
                run(&report),
                ExitCode::Usage,
                "usage stays an unknown command until the engine registry lists it"
            );
        }
        assert_eq!(run(&["frobnicate".to_string()]), ExitCode::Usage);
    }

    #[test]
    fn exit_code_values_are_correct() {
        assert_eq!(ExitCode::Success as u8, 0);
        assert_eq!(ExitCode::Error as u8, 1);
        assert_eq!(ExitCode::NotWired as u8, 2);
        assert_eq!(ExitCode::Usage as u8, 64);
    }

    #[test]
    fn private_executable_read_failure_is_rejected() {
        let path = std::path::Path::new("target/gal-pipeline/bin/hash/gal");
        let result = validate_private_executable(path, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            ))
        });
        assert!(result
            .unwrap_err()
            .contains("cannot read bound private executable"));
    }

    #[test]
    fn invalid_private_hash_directory_is_rejected() {
        #[cfg(windows)]
        let path = {
            use std::os::windows::ffi::OsStringExt;
            let mut path = std::ffi::OsString::from("target/gal-pipeline/bin/");
            path.push(std::ffi::OsString::from_wide(&[0xD800]));
            path.push("/gal");
            std::path::PathBuf::from(path)
        };
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStringExt;
            let mut path = std::ffi::OsString::from("target/gal-pipeline/bin/");
            path.push(std::ffi::OsString::from_vec(b"invalid-\xff".to_vec()));
            path.push("/gal");
            std::path::PathBuf::from(path)
        };
        #[cfg(not(any(windows, unix)))]
        let path = std::path::PathBuf::from("target/gal-pipeline/bin/invalid/gal");
        let result = validate_private_executable(&path, |_| Ok(Vec::new()));
        assert!(result.unwrap_err().contains("no valid hash directory"));
    }

    /// The subcommand names and handler modules read from the source of `handler_for` and
    /// from the `use commands::...` lines above it.
    fn handler_for_arms() -> std::collections::BTreeMap<String, String> {
        let source = include_str!("main.rs");
        let start = source
            .find("\nfn handler_for(")
            .expect("handler_for is defined in main.rs");
        let end = start
            + source[start..]
                .find("_ => return None")
                .expect("handler_for ends with a catch-all arm");
        let mut module_of = std::collections::BTreeMap::new();
        for statement in source[..start].split("use commands::").skip(1) {
            let statement = statement.split(';').next().unwrap();
            let (module, items) = statement.split_once("::").unwrap();
            for item in items
                .trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace())
                .split(',')
            {
                let item = item.trim();
                if !item.is_empty() {
                    module_of.insert(item.to_owned(), module.trim().to_owned());
                }
            }
        }
        let mut arms = std::collections::BTreeMap::new();
        for line in source[start..end].lines() {
            let line = line.trim_start();
            let Some(rest) = line.strip_prefix('"') else {
                continue;
            };
            let Some((name, handler)) = rest.split_once("\" =>") else {
                continue;
            };
            let function: String = handler
                .trim_start()
                .chars()
                .skip_while(|c| !c.is_alphabetic() && *c != '_')
                .collect::<String>()
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .find(|word| word.starts_with("cmd_"))
                .expect("every handler_for arm names a cmd_ function")
                .to_owned();
            let module = module_of
                .get(&function)
                .unwrap_or_else(|| panic!("`{function}` is not imported from commands::<module>"));
            arms.insert(name.to_owned(), module.clone());
        }
        arms
    }

    #[test]
    fn command_registry_subcommands_equal_handler_for_arms() {
        let registry: serde_json::Value =
            serde_json::from_str(include_str!("../tests/command-families.json"))
                .expect("crates/cli/tests/command-families.json is valid JSON");
        let registered: std::collections::BTreeMap<String, String> = registry["subcommands"]
            .as_object()
            .expect("subcommands is an object")
            .iter()
            .map(|(name, module)| (name.clone(), module.as_str().unwrap().to_owned()))
            .collect();
        assert_eq!(
            registered,
            handler_for_arms(),
            "crates/cli/tests/command-families.json `subcommands` must map each handler_for arm to \
             the commands/ module of its handler"
        );
        for name in registered.keys() {
            assert!(handler_for(name).is_some(), "`{name}` has no handler");
        }
        for kind in CommandKind::ALL {
            assert_eq!(
                handler_for(kind.as_str()).is_some(),
                registered.contains_key(kind.as_str()),
                "`{}` differs between CommandKind::ALL and the registry",
                kind.as_str()
            );
        }
    }
}
