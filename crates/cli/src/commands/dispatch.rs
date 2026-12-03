//! Dispatch-family commands: dispatch / pipeline / dispatch-script.

use dispatch::dispatch::{AttemptContext, ContractProvenance, DispatchQuota, PromptWriterLease};
use gal_engine::ExitCode;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(test)]
thread_local! {
    static PIPELINE_AFTER_DISPATCH_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A phase agent contract resolved from the first available authoritative source
/// tier: the contract bytes (read once), the control-node absolute path they were
/// read from, and the tier label (`workdir`/`ancestor`/`exe-side`/`embedded`).
/// The bytes are inlined into the task spec so one spec serves local and SSH; the
/// path + tier become the dispatch provenance recorded in markers and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedContract {
    pub body: String,
    pub path: PathBuf,
    pub source: String,
}

/// One ordered contract-source candidate: the tier label and the resolved source
/// root, or `None` when that tier produced no root (unavailable). Highest priority
/// first. Passed to [`resolve_contract_from_candidates`], the pure tier-selection +
/// read + error layer, so it is unit-testable without touching the real resolvers
/// or `current_exe()`.
#[derive(Debug, Clone)]
pub(crate) struct ContractCandidate {
    pub tier: &'static str,
    pub root: Option<PathBuf>,
}

/// Failure resolving an authoritative contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContractResolveError {
    /// A higher-priority root was recognized, but its phase contract is missing,
    /// non-UTF-8, or unreadable. Fail loud, never fall through to a lower tier.
    Corrupt {
        tier: &'static str,
        path: PathBuf,
        cause: String,
    },
    /// Embedded source materialization failed after all higher-priority tiers
    /// missed. This is distinct from an absent embedded payload.
    Materialization { path: PathBuf, cause: String },
    /// No source root was available in any tier. List every tier's outcome and
    /// both recovery routes.
    AllMiss { tiers: Vec<(&'static str, String)> },
}

impl ContractResolveError {
    /// Render the guided, operator-facing error message (prefixed by the caller
    /// with `gal pipeline: `). Both variants keep exit code 1.
    pub(crate) fn message(&self) -> String {
        match self {
            ContractResolveError::Corrupt { tier, path, cause } => format!(
                "authoritative agent-contract source (tier `{tier}`) is corrupt: cannot read '{}' ({cause}). \
                 Refusing to silently fall back to a lower-priority source — the winning source root must be repaired. \
                 Fix that source, or reinstall `gal` via its packaging channel, or run from a GAL checkout.",
                path.display()
            ),
            ContractResolveError::Materialization { path, cause } => format!(
                "embedded agent-contract source materialization failed at '{}' ({cause}). \
                 Fix the GAL home or reinstall `gal` via its packaging channel.",
                path.display()
            ),
            ContractResolveError::AllMiss { tiers } => {
                let mut lines = String::from(
                    "no GAL agent-contract source root is available. Tiers tried (highest priority first):\n",
                );
                for (tier, outcome) in tiers {
                    lines.push_str(&format!("  - {tier}: {outcome}\n"));
                }
                lines.push_str(
                    "Recover by either reinstalling `gal` through its packaging channel \
                     (so the embedded source materializes), or running from a GAL source checkout \
                     (so the workdir/ancestor tier resolves).",
                );
                lines
            }
        }
    }
}

/// Pure tier selection + contract read. Walks `candidates` highest-priority first;
/// the first candidate with a resolved root wins. Reads that root's
/// `agents/<golem-*.agent.md>` (the basename from [`pipeline::task_spec::agent_contract_rel`]).
/// A winning root whose contract is missing/non-UTF-8/unreadable is a hard
/// [`ContractResolveError::Corrupt`] — never a fall-through. All candidates
/// unavailable → [`ContractResolveError::AllMiss`]. No filesystem walking or
/// GAL source-layout knowledge lives here — only in the production wrapper.
#[cfg(test)]
pub(crate) fn resolve_contract_from_candidates(
    candidates: &[ContractCandidate],
    phase: &str,
) -> Result<ResolvedContract, ContractResolveError> {
    resolve_source_file_from_candidates(candidates, &agent_contract_source_rel(phase))
}

/// Path of a phase's agent contract inside a source root: `agents/<basename>`.
fn agent_contract_source_rel(phase: &str) -> PathBuf {
    let rel = pipeline::task_spec::agent_contract_rel(phase);
    let contract_file = Path::new(rel)
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(rel));
    Path::new("agents").join(contract_file)
}

/// The canonical finalize command body inside a source root. It is the command
/// template, never an agent contract, so a missing file never falls back to one.
const FINALIZE_COMMAND_REL: &str = "commands/gal-finalize/SKILL.template.md";

/// Tier selection + read for one file at `rel` under the winning source root. This
/// is the shared core of [`resolve_contract_from_candidates`] and the finalize
/// command lookup, so both keep the same precedence and fail-loud corruption rules.
fn resolve_source_file_from_candidates(
    candidates: &[ContractCandidate],
    rel: &Path,
) -> Result<ResolvedContract, ContractResolveError> {
    let mut tier_outcomes: Vec<(&'static str, String)> = Vec::new();
    for cand in candidates {
        match &cand.root {
            None => tier_outcomes.push((cand.tier, "unavailable (no source root)".to_string())),
            Some(root) => {
                let contract_path = root.join(rel);
                match std::fs::read_to_string(&contract_path) {
                    Ok(body) => {
                        return Ok(ResolvedContract {
                            body,
                            path: contract_path,
                            source: cand.tier.to_string(),
                        });
                    }
                    Err(e) => {
                        return Err(ContractResolveError::Corrupt {
                            tier: cand.tier,
                            path: contract_path,
                            cause: e.to_string(),
                        });
                    }
                }
            }
        }
    }
    Err(ContractResolveError::AllMiss {
        tiers: tier_outcomes,
    })
}

/// Build the ordered **higher-priority** (`workdir`/`ancestor`/`exe-side`) contract-source
/// candidates for a `(workdir, current-exe)` pair, classifying the cwd hit as `workdir`
/// (the root is the workdir itself or its direct `plugins/gal-core`) or `ancestor` (a
/// higher level). Canonicalizes both inputs so a relative `--workdir` and a
/// symlinked exe resolve to absolute roots. Pure given its inputs; the production
/// caller supplies the real `current_exe()`.
///
/// Deliberately excludes the `embedded` tier: materializing it is I/O (and, under
/// concurrent `gal` processes, a shared-state write) that must happen only when every
/// higher tier has already missed — see [`resolve_authoritative_contract`], which
/// appends the `embedded` candidate lazily, exactly once, only on that fallback path.
pub(crate) fn build_contract_candidates(
    workdir: &Path,
    current_exe: &Path,
) -> Vec<ContractCandidate> {
    use gal_engine::render::{resolve_source_from_cwd, resolve_source_from_exe_dir};
    let workdir_abs = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());

    // Tiers 1+2 share one resolver (`resolve_source_from_cwd` returns a single root):
    // classify its hit as `workdir` (the workdir itself or its direct `plugins/gal-core`)
    // or `ancestor` (a higher level), and leave the other of the two `None`. Emitting
    // both slots (rather than collapsing to one) means an all-miss error can list every
    // tier even though the cwd walk produces at most one root.
    let (mut workdir_root, mut ancestor_root) = (None, None);
    if let Some(root) = resolve_source_from_cwd(&workdir_abs) {
        let direct_gal_core = workdir_abs.join("plugins").join("gal-core");
        if root == workdir_abs || root == direct_gal_core {
            workdir_root = Some(root);
        } else {
            ancestor_root = Some(root);
        }
    }

    let exe_abs = std::fs::canonicalize(current_exe).unwrap_or_else(|_| current_exe.to_path_buf());
    let exe_root = exe_abs.parent().and_then(resolve_source_from_exe_dir);

    vec![
        ContractCandidate {
            tier: "workdir",
            root: workdir_root,
        },
        ContractCandidate {
            tier: "ancestor",
            root: ancestor_root,
        },
        ContractCandidate {
            tier: "exe-side",
            root: exe_root,
        },
    ]
}

/// Resolve and read the authoritative phase contract for a prompt/source-plan
/// pipeline run: build the higher-priority tier candidates from `workdir` + the
/// running executable, try them first, and only materialize + append the `embedded`
/// candidate — exactly once — when every higher tier missed. A `workdir`/`ancestor`/
/// `exe-side` hit therefore never calls `materialize_embedded_source()` at all; a
/// `Corrupt` result from the higher-priority attempt is returned immediately,
/// never falling through a recognized-but-broken root, preserving the same
/// all-miss tier diagnostics, now computed lazily.
pub(crate) fn resolve_authoritative_contract(
    workdir: &Path,
    phase: &str,
) -> Result<ResolvedContract, ContractResolveError> {
    resolve_authoritative_source_file(workdir, &agent_contract_source_rel(phase))
}

/// Resolve the canonical finalize command body by the same source precedence as
/// [`resolve_authoritative_contract`]: higher tiers first, a corrupt winning root is
/// an error, and the embedded tier is materialized only when every higher tier missed.
pub(crate) fn resolve_authoritative_finalize_command(
    workdir: &Path,
) -> Result<ResolvedContract, ContractResolveError> {
    resolve_authoritative_source_file(workdir, Path::new(FINALIZE_COMMAND_REL))
}

fn resolve_authoritative_source_file(
    workdir: &Path,
    rel: &Path,
) -> Result<ResolvedContract, ContractResolveError> {
    let current_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("gal"));
    let mut candidates = build_contract_candidates(workdir, &current_exe);
    match resolve_source_file_from_candidates(&candidates, rel) {
        Err(ContractResolveError::AllMiss { .. }) => {
            use gal_engine::render::materialize_embedded_source;
            let embedded_root = match materialize_embedded_source() {
                Ok(root) => root,
                Err(error) => {
                    return Err(ContractResolveError::Materialization {
                        path: gal_foundation::paths::gal_home()
                            .unwrap_or_else(|| PathBuf::from("~/.gal")),
                        cause: error.to_string(),
                    });
                }
            };
            candidates.push(ContractCandidate {
                tier: "embedded",
                root: embedded_root,
            });
            resolve_source_file_from_candidates(&candidates, rel)
        }
        other => other,
    }
}

/// Classification of a `gal pipeline <path>` argument. Pure, no I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipelineInput {
    /// An execution prompt (`*.prompt.md`) — read its body, materialize the spec, dispatch.
    Prompt,
    /// A source plan (`.dev/plans/<slug>.md`) — switch to the paired execution prompt.
    SourcePlan,
    /// An already-materialized task spec (or any other/unknown input) — fed as-is.
    RawSpec,
}

/// Classify a `gal pipeline` path argument by its conventional location/suffix.
/// Deterministic and pure: `*.prompt.md` → Prompt; a `.dev/plans/…*.md` → SourcePlan;
/// a `.dev/generated/task-specs/…` path or any other/unknown input → RawSpec (the
/// back-compatible default, so a bare materialized spec keeps working unchanged).
pub(crate) fn resolve_pipeline_input(path: &Path) -> PipelineInput {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.ends_with(".prompt.md") {
        PipelineInput::Prompt
    } else if s.contains(".dev/plans/") && s.ends_with(".md") {
        PipelineInput::SourcePlan
    } else {
        PipelineInput::RawSpec
    }
}

/// A `.dev/research/<slug>.md` dispatch source (RawSpec-classified — see
/// `resolve_pipeline_input`) still needs the same plan-scoped receipt/executor-log
/// directory as a `.dev/plans/` Prompt/SourcePlan input, keyed off `<slug>` via the
/// existing `plan_slug_from_path` + `sanitize_plan_slug` derivation. Detected
/// separately from `resolve_pipeline_input` because RawSpec must keep dispatching the
/// file's raw bytes as-is (unlike Prompt/SourcePlan, which materialize a spec) — only
/// the scope-source path threaded through changes.
fn research_scope_source(path: &Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/");
    s.contains(".dev/research/") && s.ends_with(".md")
}

fn validate_fix_mode(
    fix_mode: bool,
    phase: &str,
    input_kind: PipelineInput,
) -> Result<(), &'static str> {
    if fix_mode && (phase != "implement" || input_kind == PipelineInput::RawSpec) {
        return Err("--fix requires a Prompt or SourcePlan input with --phase implement");
    }
    Ok(())
}

/// `gal pipeline --phase` accepts the three implementation-lane phases (`implement`,
/// `test`, `audit`) and the plan-level `finalize-review`. `investigate` is
/// deliberately excluded — research work has its own dedicated `gal research`
/// command, not a pipeline phase — so it (and any other unrecognized value) is
/// rejected here rather than falling through to a dispatch.
fn validate_pipeline_phase(phase: &str) -> Result<(), String> {
    match phase.to_lowercase().as_str() {
        "implement" | "test" | "audit" | FINALIZE_REVIEW_PHASE => Ok(()),
        "investigate" => Err(
            "phase 'investigate' is not a `gal pipeline` phase; use `gal research` instead"
                .to_string(),
        ),
        other => Err(format!(
            "unknown phase '{other}'; expected one of implement, test, audit, finalize-review \
             (for research, use `gal research`)"
        )),
    }
}

/// The plan-level review phase. It has no task, so its scope token and receipt
/// directory both use this fixed name and never a task id.
const FINALIZE_REVIEW_PHASE: &str = "finalize-review";

/// True when the raw argv selects the finalize-review phase. Used before argument
/// parsing so the guarded task-driver entry can be refused for this phase.
fn requests_finalize_review(args: &[String]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--phase" && pair[1].eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE))
}

pub(crate) fn cmd_dispatch(args: &[String]) -> ExitCode {
    // In-process via the dispatch library — self-contained, no separate
    // `gal-dispatch` executable (which is not in the end-user release artifact).
    // The task spec is read from stdin, matching the gal-dispatch contract.
    let flags: Vec<String> = args.iter().skip(1).cloned().collect();
    if flags.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "gal dispatch --phase <implement|test|audit|investigate> --task <T-NN> [--workdir <p>] [--timeout <s>] [--routing <p>] [--receipt <p>]"
        );
        println!("(pipe the task spec to stdin)");
        return ExitCode::Success;
    }
    let args = match dispatch::cli::parse_args(&flags) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("gal dispatch: {e}");
            return ExitCode::Usage;
        }
    };
    if !matches!(
        args.phase.as_str(),
        "implement" | "test" | "audit" | "investigate"
    ) {
        eprintln!(
            "gal dispatch: unknown phase '{}'; expected one of implement, test, audit",
            args.phase.as_str()
        );
        return ExitCode::Usage;
    }
    let mut spec = String::new();
    use std::io::Read as _;
    if let Err(e) = std::io::stdin().read_to_string(&mut spec) {
        eprintln!("gal dispatch: failed to read spec from stdin: {e}");
        return ExitCode::Usage;
    }
    let attempt_token = new_attempt_token();
    let attempt_context = AttemptContext {
        attempt_token: Some(attempt_token.clone()),
        ..AttemptContext::default()
    };
    let (outcome, route, selected) = run_expected_dispatch(
        &args,
        &spec,
        Some(&attempt_context),
        None,
        &attempt_token,
        None,
    );
    capture_dispatch_usage(
        &args,
        Some(&attempt_context),
        route.as_ref(),
        None,
        &attempt_token,
        &outcome,
        selected.as_ref(),
    );
    match outcome.exit_code {
        0 => ExitCode::Success,
        1 => ExitCode::Error,
        2 => ExitCode::NotWired,
        _ => ExitCode::Error,
    }
}

/// Ensures a research receipt at `receipt_path` carries the mandatory `mode` and
/// `winning_rule` fields after dispatch, merging into whatever a spawned executor
/// wrote (or writing a fresh minimal receipt if the file is absent) rather than
/// clobbering existing content. Idempotent: a no-op when both fields already appear.
/// Exists because `run_dispatch`'s own freshness precondition deletes a pre-written
/// skeleton receipt before spawning a routed, available executor, so a pre-dispatch
/// write alone cannot guarantee these fields land in the final file.
fn ensure_research_receipt_mandatory_fields(
    receipt_path: &str,
    task_id: &str,
    slug: &str,
    mode: &str,
    winning_rule: &str,
) {
    let final_content = std::fs::read_to_string(receipt_path).unwrap_or_default();
    // Line-anchored, not a bare substring scan: an executor's free-form output
    // could otherwise contain an unrelated line ending in e.g. "..._mode:" and
    // falsely satisfy a substring check, skipping the mandatory-field append.
    let has_field = |field: &str| {
        final_content
            .lines()
            .any(|line| line.trim_start().starts_with(field))
    };
    if has_field("mode:") && has_field("winning_rule:") {
        return;
    }
    let mandatory_fields = format!("\nmode: {mode}\nwinning_rule: {winning_rule}\n");
    let merged = if final_content.is_empty() {
        format!("# Research Dispatch Receipt\n\ntask: {task_id}\nslug: {slug}\n{mandatory_fields}")
    } else {
        format!("{final_content}{mandatory_fields}")
    };
    if let Some(parent) = PathBuf::from(receipt_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(receipt_path, merged);
}

/// `gal research <slug> --worker <1|2>` — the dedicated research dispatch lane
/// entry point (`research` is already a registered `CommandKind`; this wires it).
/// Builds a minimal `investigate` task spec via the existing
/// `pipeline::task_spec::assemble_task_spec` machinery (executor-smoke
/// precedent, `crates/cli/src/commands/executor_smoke.rs:220`) and dispatches
/// it in-process via the existing `dispatch::run::run_dispatch` internals,
/// scoping its receipt/executor-log directory under the `.dev/research/<slug>.md`
/// scope already wired for `gal pipeline` (`resolve_receipt_path` /
/// `resolve_log_dir_override`). The dispatched task id is `worker-<n>`.
///
/// Worker `#0` is always a native subagent, never dispatched — rejected here
/// with that explanation rather than silently falling through to a lookup.
/// Any worker other than `1`/`2` is rejected as out of range.
pub(crate) fn cmd_research(args: &[String]) -> ExitCode {
    let flags: Vec<String> = args.iter().skip(1).cloned().collect();
    if flags.iter().any(|a| a == "--help" || a == "-h") {
        println!("gal research <slug> --worker <1|2>");
        return ExitCode::Success;
    }

    let Some(slug) = flags.first().filter(|s| !s.starts_with('-')) else {
        eprintln!("gal research: missing <slug>");
        eprintln!("usage: gal research <slug> --worker <1|2>");
        return ExitCode::Usage;
    };
    let slug = slug.clone();

    let mut worker: Option<u32> = None;
    let mut index = 1usize;
    while index < flags.len() {
        match flags[index].as_str() {
            "--worker" => {
                index += 1;
                let Some(value) = flags.get(index) else {
                    eprintln!("gal research: --worker requires a value");
                    return ExitCode::Usage;
                };
                worker = match value.parse::<u32>() {
                    Ok(v) => Some(v),
                    Err(_) => {
                        eprintln!(
                            "gal research: invalid --worker value '{value}'; expected 1 or 2"
                        );
                        return ExitCode::Usage;
                    }
                };
            }
            other => {
                eprintln!("gal research: unknown argument '{other}'");
                return ExitCode::Usage;
            }
        }
        index += 1;
    }

    let Some(worker) = worker else {
        eprintln!("gal research: --worker is required (1 or 2)");
        return ExitCode::Usage;
    };
    if worker == 0 {
        eprintln!(
            "gal research: --worker 0 cannot be dispatched; worker #0 is always a native \
             subagent, never dispatched"
        );
        return ExitCode::Usage;
    }
    if worker > 2 {
        eprintln!("gal research: --worker {worker} out of range; expected 1 or 2");
        return ExitCode::Usage;
    }

    let workdir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let research_path = PathBuf::from(".dev")
        .join("research")
        .join(format!("{slug}.md"));
    let research_path_disp = research_path.to_string_lossy().replace('\\', "/");
    let task_id = format!("worker-{worker}");

    let receipt = match resolve_receipt_path(
        Some(&research_path),
        Some(&format!("worker-{worker}")),
        format!("investigate-{worker}.receipt.md"),
    ) {
        Ok(path) => path.to_string_lossy().replace('\\', "/"),
        Err(error) => {
            eprintln!("gal research: {error}");
            return ExitCode::Error;
        }
    };

    // Resolve the winning routing rule (`resolve_worker_route`) up front so
    // the receipt can name it, and derive the execution mode from whether that
    // rule produced a dispatch target: `routed` when it did, `subagent` when the
    // resolution fell back to a native subagent. Mode is mandatory on this
    // receipt so a subagent run is never mistaken for a routed run.
    let routing_table = dispatch::routing::load_routing_default();
    let worker_route = dispatch::routing::resolve_worker_route(worker, &routing_table);
    let mode = if worker_route.route.is_some() {
        "routed"
    } else {
        "subagent"
    };

    if let Some(parent) = PathBuf::from(&receipt).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let receipt_skeleton = format!(
        "# Research Dispatch Receipt\n\n\
         task: {task_id}\n\
         slug: {slug}\n\
         mode: {mode}\n\
         winning_rule: {winning_rule}\n\
         status: dispatched\n",
        winning_rule = worker_route.winning_rule,
    );
    let _ = std::fs::write(&receipt, receipt_skeleton);

    let now = gal_foundation::time::now_timestamp();
    let branch = git_current_branch();
    let head = git_head_short();
    let prompt_body = format!(
        "## Tasks\n\n\
         - [ ] {task_id} — Research: {slug} (dispatched worker {worker})\n\
         \x20 - Change: investigate `{slug}` and write findings to the research brief.\n"
    );
    let input = pipeline::task_spec::TaskSpecInput {
        task_scope: &task_id,
        phase: "investigate",
        prompt_path: &research_path_disp,
        prompt_body: &prompt_body,
        generated: &now,
        git_branch: &branch,
        git_head: &head,
        convention_hints: None,
        receipt_path: Some(&receipt),
        agent_contract_body: None,
        fix_mode: false,
    };
    let spec = match pipeline::task_spec::assemble_task_spec(&input) {
        Ok(spec) => spec.markdown,
        Err(e) => {
            eprintln!("gal research: task-spec assembly failed: {e}");
            return ExitCode::Error;
        }
    };

    let dispatch_args = dispatch::cli::DispatchArgs {
        phase: dispatch::stage::Phase::Investigate,
        task: task_id.clone(),
        workdir: workdir.clone(),
        receipt_path: Some(PathBuf::from(&receipt)),
        log_dir_override: match resolve_log_dir_override(
            &workdir,
            Some(&research_path),
            Some(&task_id),
        ) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("gal research: {error}");
                return ExitCode::Error;
            }
        },
        worker: Some(worker),
        ..Default::default()
    };
    if let Some(dir) = &dispatch_args.log_dir_override {
        let _ = std::fs::create_dir_all(dir);
    }

    let attempt_token = new_attempt_token();
    let attempt_context = AttemptContext {
        attempt_token: Some(attempt_token.clone()),
        ..AttemptContext::default()
    };
    let (outcome, route, selected) = run_expected_dispatch(
        &dispatch_args,
        &spec,
        Some(&attempt_context),
        Some(&research_path),
        &attempt_token,
        None,
    );
    capture_dispatch_usage(
        &dispatch_args,
        Some(&attempt_context),
        route.as_ref(),
        Some(&research_path),
        &attempt_token,
        &outcome,
        selected.as_ref(),
    );

    // The pre-dispatch skeleton write above is not the final answer for a routed,
    // available executor: `run_dispatch`'s own freshness precondition deletes any
    // pre-existing file at this managed receipt path before spawning, so the
    // executor's own completion write-back is what actually lands. That write-back
    // is not required to carry `mode`/`winning_rule` (it is free-form executor
    // output), so re-apply both mandatory fields here, after dispatch, merging into
    // whatever the executor wrote rather than clobbering it. This covers every
    // outcome: no-receipt (file absent — write the skeleton fresh), executor wrote
    // its own content without these fields (append them), or a native-subagent /
    // pre-spawn-degrade run that never disturbed the skeleton (fields already
    // present, appending a duplicate second copy is harmless — both readers this
    // repository has treat the field as present, not as unique-per-file).
    ensure_research_receipt_mandatory_fields(
        &receipt,
        &task_id,
        &slug,
        mode,
        worker_route.winning_rule,
    );

    match outcome.exit_code {
        0 => ExitCode::Success,
        1 => ExitCode::Error,
        2 => ExitCode::NotWired,
        _ => ExitCode::Error,
    }
}

pub(crate) fn cmd_pipeline(args: &[String]) -> ExitCode {
    let (args, mut repair) = match super::format_repair::RepairInvocation::parse_optional(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return ExitCode::Usage;
        }
    };
    cmd_pipeline_inner(&args, &mut repair)
}

pub(crate) fn cmd_pipeline_inner(
    args: &[String],
    repair: &mut Option<super::format_repair::RepairInvocation>,
) -> ExitCode {
    cmd_pipeline_inner_with_binding(args, repair, None, None, None)
}

fn acquire_pipeline_entry_custody(
    workdir: &Path,
    input: &Path,
    custody: Option<&super::pipeline_driver::OperationCustody>,
) -> Result<Option<super::pipeline_driver::OperationCustody>, String> {
    if custody.is_some() || resolve_pipeline_input(input) == PipelineInput::RawSpec {
        return Ok(None);
    }
    let scope = resolve_scope(input)?;
    super::pipeline_driver::OperationCustody::acquire(workdir, &scope).map(Some)
}

pub(super) fn cmd_pipeline_inner_with_binding(
    args: &[String],
    repair: &mut Option<super::format_repair::RepairInvocation>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: Option<&super::pipeline_driver::OperationCustody>,
    mut regression_driver: Option<&mut RegressionDriver>,
) -> ExitCode {
    let exit = pipeline_inner_body(
        args,
        repair,
        one_shot_route,
        custody,
        regression_driver.as_deref_mut(),
    );
    let code = exit.code();
    if let Some(driver) = regression_driver {
        driver.failure = exit.failure;
        if let Err(error) = driver.finish_fix_operation(code == ExitCode::Success) {
            eprintln!("gal pipeline: fix operation record failed: {error}");
            return ExitCode::Error;
        }
    }
    code
}

fn pipeline_inner_body(
    args: &[String],
    repair: &mut Option<super::format_repair::RepairInvocation>,
    mut one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: Option<&super::pipeline_driver::OperationCustody>,
    mut regression_driver: Option<&mut RegressionDriver>,
) -> PhaseExit {
    let recovery_requested = args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--recover-attempt" | "--recovery-evidence"));
    if recovery_requested {
        if args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "--executor"
                    | "--model"
                    | "--effort"
                    | "--close"
                    | "--abandon"
                    | "--recover-missing-leases"
            )
        }) {
            eprintln!(
                "gal pipeline: recovery cannot be combined with route overrides, close, or abandon"
            );
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        return pre_dispatch_exit(super::pipeline_driver::cmd_guarded_pipeline_entry_inner(
            args,
            repair,
            one_shot_route,
            custody,
        ));
    }
    let (mut args, route_request) = match extract_pipeline_route_options(args) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
    };
    let mut host_route_request = None;
    if one_shot_route.is_none() {
        if let Some(request) = route_request {
            let existing_host_dispatch = args
                .windows(2)
                .any(|pair| pair[0] == "--dispatch" && pair[1] == "host-subagent");
            if request.executor.is_none()
                && (request.host_subagent.is_some() || existing_host_dispatch)
            {
                if phase_arg(&args).eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE) {
                    eprintln!(
                        "gal pipeline: finalize-review accepts routed one-shot overrides only"
                    );
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                }
                if request.host_subagent.is_some() && !existing_host_dispatch {
                    args.extend(["--dispatch".into(), "host-subagent".into()]);
                }
                host_route_request = Some(request);
            } else {
                let routing = dispatch::routing::load_routing_default();
                let phase_name = phase_arg(&args);
                if phase_name.eq_ignore_ascii_case("converge") {
                    eprintln!("gal pipeline: converge does not accept one-shot route options");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                }
                let phase = match if phase_name.eq_ignore_ascii_case("fix")
                    && args.iter().any(|arg| arg == "--require-codex-stop-v1")
                {
                    Ok(dispatch::stage::Phase::Implement)
                } else {
                    dispatch::stage::Phase::from_str(phase_name)
                } {
                    Ok(phase) => phase,
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                    }
                };
                let mut request = request;
                if request.executor.is_none() {
                    let Some(effective) = routing.get(phase.role()) else {
                        eprintln!(
                            "gal pipeline: no effective executor route for role {}",
                            phase.role()
                        );
                        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                    };
                    request.executor = Some(effective.executor.clone());
                }
                one_shot_route =
                    match dispatch::routing::resolve_one_shot_route(&request, &routing, None) {
                        Ok(dispatch::cli::ResolvedOneShotRoute::Routed(binding)) => Some(binding),
                        Ok(dispatch::cli::ResolvedOneShotRoute::Host(_)) => unreachable!(),
                        Err(error) => {
                            eprintln!("gal pipeline: {error}");
                            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                        }
                    };
            }
        }
    }
    if host_route_request.is_some() && args.iter().any(|arg| arg == "--require-codex-stop-v1") {
        eprintln!(
            "gal pipeline: guarded host routing must be selected through the existing host attempt path"
        );
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if args.iter().any(|arg| arg == "--require-codex-stop-v1") {
        if requests_finalize_review(&args) {
            eprintln!(
                "gal pipeline: --phase finalize-review does not run under the guarded task driver; use the low-level phase path"
            );
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        return pre_dispatch_exit(super::pipeline_driver::cmd_guarded_pipeline_entry_inner(
            &args,
            repair,
            one_shot_route,
            custody,
        ));
    }
    if args.len() < 2 {
        eprintln!("gal pipeline: missing plan / prompt / task-spec path");
        eprintln!(
            "usage: gal pipeline <PromptPath|SourcePlanPath|TaskSpecPath> [--phase <phase>] [--task <T-NN>] [--receipt <path>] [--fix]"
        );
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }

    let raw_input = PathBuf::from(&args[1]);

    let mut phase = String::from("implement");
    let mut task_override: Option<String> = None;
    let mut receipt_path: Option<String> = None;
    let mut workdir_flag: Option<String> = None;
    let mut fix_mode = false;
    let mut host_dispatch = false;
    let mut close_attempt: Option<String> = None;
    let mut abandon_attempt: Option<String> = None;
    let mut recover_missing_leases = false;
    let mut host_session: Option<String> = None;
    let mut tier_override: Option<dispatch::model_tier::ModelTier> = None;
    let mut tier_reason: Option<String> = None;

    let mut index = 2usize;
    while index < args.len() {
        match args[index].as_str() {
            "--phase" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --phase requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                phase = value.clone();
            }
            "--task" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --task requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                task_override = Some(value.clone());
            }
            "--receipt" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --receipt requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                receipt_path = Some(value.clone());
            }
            "--workdir" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --workdir requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                workdir_flag = Some(value.clone());
            }
            "--fix" => fix_mode = true,
            "--dispatch" => {
                index += 1;
                if args.get(index).is_none_or(|value| value != "host-subagent") {
                    eprintln!("gal pipeline: --dispatch requires host-subagent");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                }
                host_dispatch = true;
            }
            "--close" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --close requires an attempt id");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                close_attempt = Some(value.clone());
            }
            "--abandon" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --abandon requires an attempt id");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                abandon_attempt = Some(value.clone());
            }
            "--recover-missing-leases" => recover_missing_leases = true,
            "--session" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("gal pipeline: --session requires a value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                host_session = Some(value.clone());
            }
            "--tier" => {
                index += 1;
                tier_override = match args.get(index).map(String::as_str) {
                    Some("light") => Some(dispatch::model_tier::ModelTier::Light),
                    Some("standard") => Some(dispatch::model_tier::ModelTier::Standard),
                    Some("deep") => Some(dispatch::model_tier::ModelTier::Deep),
                    _ => {
                        eprintln!("gal pipeline: --tier requires light, standard, or deep");
                        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                    }
                };
            }
            "--tier-reason" => {
                index += 1;
                let Some(value) = args.get(index).filter(|v| !v.trim().is_empty()) else {
                    eprintln!("gal pipeline: --tier-reason requires a non-empty value");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                };
                tier_reason = Some(value.clone());
            }
            other => {
                eprintln!("gal pipeline: unknown argument '{other}'");
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
        }
        index += 1;
    }

    if (close_attempt.is_some() != host_session.is_some())
        || (close_attempt.is_some()
            && (host_dispatch || tier_override.is_some() || tier_reason.is_some()))
        || (abandon_attempt.is_some()
            && (close_attempt.is_some()
                || host_session.is_some()
                || host_dispatch
                || tier_override.is_some()
                || tier_reason.is_some()))
        || (tier_override.is_some() != tier_reason.is_some())
    {
        eprintln!(
            "gal pipeline: --close and --session must be paired; tier options apply only to open"
        );
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if (close_attempt.is_some() || abandon_attempt.is_some())
        && (one_shot_route.is_some() || host_route_request.is_some())
    {
        eprintln!(
            "gal pipeline: one-shot route options apply only when opening a pipeline attempt"
        );
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if (tier_override.is_some() || tier_reason.is_some()) && !host_dispatch {
        eprintln!("gal pipeline: tier options require --dispatch host-subagent");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if recover_missing_leases {
        if close_attempt.is_some()
            || host_session.is_some()
            || host_dispatch
            || tier_override.is_some()
            || tier_reason.is_some()
        {
            eprintln!(
                "gal pipeline: --recover-missing-leases cannot be combined with --close, --session, --dispatch, or tier options"
            );
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        if one_shot_route.is_some() || host_route_request.is_some() {
            eprintln!(
                "gal pipeline: --recover-missing-leases cannot be combined with one-shot route options"
            );
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        if fix_mode {
            eprintln!("gal pipeline: --recover-missing-leases cannot be combined with --fix");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        if receipt_path.is_some() {
            eprintln!("gal pipeline: --recover-missing-leases cannot be combined with --receipt");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        if phase.eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE) {
            eprintln!(
                "gal pipeline: --recover-missing-leases does not apply to --phase finalize-review"
            );
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        if abandon_attempt.is_none() {
            eprintln!("gal pipeline: --recover-missing-leases requires --abandon");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
    }

    if let Err(message) = validate_pipeline_phase(&phase) {
        eprintln!("gal pipeline: {message}");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }

    let workdir = workdir_flag
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let raw_workdir = workdir.clone();
    let input_path = if raw_input.is_absolute() {
        raw_input
    } else {
        workdir.join(&raw_input)
    };
    let raw_input_path = input_path.clone();
    let workdir = if host_dispatch || close_attempt.is_some() || abandon_attempt.is_some() {
        match std::fs::canonicalize(&workdir) {
            Ok(path) => PathBuf::from(super::pipeline_execution::binding_path_text(&path)),
            Err(error) => {
                eprintln!("gal pipeline: host worktree unavailable: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    } else {
        workdir
    };
    let input_path = if host_dispatch || close_attempt.is_some() || abandon_attempt.is_some() {
        match std::fs::canonicalize(&input_path) {
            Ok(path) => PathBuf::from(super::pipeline_execution::binding_path_text(&path)),
            Err(error) => {
                eprintln!("gal pipeline: host prompt unavailable: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    } else {
        input_path
    };
    let input_kind = resolve_pipeline_input(&input_path);
    if recover_missing_leases && input_kind == PipelineInput::RawSpec {
        eprintln!("gal pipeline: --recover-missing-leases requires a plan-scoped prompt");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    if phase.eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE) {
        return pre_dispatch_exit(run_finalize_review(&FinalizeReviewRequest {
            input_path: &input_path,
            input_kind,
            workdir: &workdir,
            task_override: task_override.as_deref(),
            receipt_override: receipt_path.as_deref(),
            fix_mode,
            host_dispatch,
            close_attempt: close_attempt.as_deref(),
            abandon_attempt: abandon_attempt.as_deref(),
            host_session: host_session.as_deref(),
            one_shot_route,
            custody,
        }));
    }
    if let Err(message) = validate_fix_mode(fix_mode, &phase, input_kind) {
        eprintln!("gal pipeline: {message}");
        return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
    }
    let owned_custody = if recover_missing_leases {
        None
    } else {
        match acquire_pipeline_entry_custody(&workdir, &input_path, custody) {
            Ok(token) => token,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    };
    let custody = custody.or(owned_custody.as_ref());
    let mut prompt_lease = PipelinePromptLease(None);
    let attempt_token = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );

    if let Some(attempt_id) = abandon_attempt.as_deref() {
        // Abandon recovers from a damaged prompt, so it must not assemble a task spec or
        // read the current prompt's task block when `--task` names the task.
        let prompt_path = match input_kind {
            PipelineInput::Prompt => input_path.clone(),
            PipelineInput::SourcePlan => match paired_prompt_path(&input_path) {
                Some(prompt) => prompt,
                None => {
                    eprintln!(
                        "gal pipeline: cannot derive a prompt path from '{}'",
                        input_path.display()
                    );
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            },
            PipelineInput::RawSpec => {
                eprintln!("gal pipeline: host abandon requires a plan-scoped prompt");
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
        };
        if !prompt_path.exists() {
            eprintln!("gal pipeline: prompt not found: {}", prompt_path.display());
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
        let task_id = match task_override.clone() {
            Some(task) => task,
            None => match std::fs::read_to_string(&prompt_path)
                .ok()
                .and_then(|body| first_task_id(&body))
            {
                Some(task) => task,
                None => {
                    eprintln!("gal pipeline: host abandon requires --task");
                    return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
                }
            },
        };
        let prompt_path = prompt_path.as_path();
        let pin = match read_preflight_pin(&workdir, prompt_path) {
            Ok(pin) => pin,
            Err(_) => {
                eprintln!(
                    "gal pipeline: host abandon requires a valid canonical preflight receipt"
                );
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
        };
        let Some(host) = pin.host.as_deref() else {
            eprintln!("gal pipeline: preflight receipt does not pin a host");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        };
        if recover_missing_leases
            && pin.dispatch_mode != super::pipeline_preflight::DispatchMode::HostSubagent
        {
            eprintln!(
                "gal pipeline: --recover-missing-leases requires a host-subagent preflight receipt"
            );
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        let scope = match resolve_scope(prompt_path) {
            Ok(scope) => scope,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        };
        let task_scope_dir = workdir.join(".dev/pipeline").join(&scope).join(&task_id);
        let coordinator = workdir
            .join(".dev/pipeline")
            .join(&scope)
            .join("coordinator.json");
        let revision_lock = workdir
            .join(".dev/pipeline")
            .join(&scope)
            .join(".coordinator-revision-lock");
        if coordinator.exists() || (recover_missing_leases && revision_lock.exists()) {
            eprintln!(
                "gal pipeline: legacy abandon cannot consume coordinator-owned host attempts"
            );
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
        if recover_missing_leases {
            let Ok(manifest_path) =
                dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
                    &task_scope_dir,
                    attempt_id,
                )
            else {
                eprintln!("gal pipeline: --recover-missing-leases requires a valid attempt id");
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            };
            match std::fs::symlink_metadata(&manifest_path) {
                Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {}
                _ => {
                    eprintln!(
                        "gal pipeline: --recover-missing-leases requires an existing host attempt manifest"
                    );
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            }
        }
        let _recover_custody = if recover_missing_leases {
            match acquire_pipeline_entry_custody(&workdir, prompt_path, custody) {
                Ok(token) => token,
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            }
        } else {
            None
        };
        let hooks = dispatch::run::HostAttemptAbandonHooks::default();
        let result = if receipt_path.is_some() {
            if recover_missing_leases {
                eprintln!(
                    "gal pipeline: --recover-missing-leases cannot be combined with --receipt"
                );
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
            dispatch::run::abandon_host_attempt(
                &workdir,
                &task_scope_dir,
                &task_id,
                attempt_id,
                &task_id,
                &phase,
                host,
                &hooks,
            )
        } else {
            let raw_prompt = match input_kind {
                PipelineInput::Prompt => raw_input_path.clone(),
                PipelineInput::SourcePlan => match paired_prompt_path(&raw_input_path) {
                    Some(prompt) => prompt,
                    None => return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused),
                },
                PipelineInput::RawSpec => unreachable!(),
            };
            let receipt =
                match effective_receipt_path(&phase, &task_id, None, Some(prompt_path), "") {
                    Ok(Some(path)) => workdir.join(path),
                    _ => {
                        eprintln!("gal pipeline: cannot resolve standard host receipt");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                };
            let request = dispatch::run::OrdinaryHostAbandonRequest::new(
                &workdir,
                &raw_workdir,
                &task_scope_dir,
                &raw_prompt,
                prompt_path,
                &task_id,
                attempt_id,
                &task_id,
                &phase,
                host,
                &receipt,
            );
            let request = if recover_missing_leases {
                request.with_missing_lease_recovery()
            } else {
                request
            };
            dispatch::run::abandon_ordinary_host_attempt(&request, &hooks)
        };
        return pre_dispatch_exit(match result {
            Ok(()) => ExitCode::Success,
            Err(error) => {
                eprintln!("gal pipeline: host abandon failed: {error}");
                ExitCode::Error
            }
        });
    }

    let (
        mut spec,
        task_id,
        effective_receipt,
        plan_log_source,
        provenance,
        affected_paths,
        fix_authority,
        raw_date,
    ) = match input_kind {
        PipelineInput::Prompt => {
            if !input_path.exists() {
                eprintln!("gal pipeline: prompt not found: {}", input_path.display());
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
            let lease_task = match task_override.clone() {
                Some(task) => task,
                None => match std::fs::read_to_string(&input_path)
                    .ok()
                    .and_then(|body| first_task_id(&body))
                {
                    Some(task) => task,
                    None => {
                        eprintln!("gal pipeline: no task id found in prompt");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                },
            };
            let lease_receipt = match effective_receipt_path(
                &phase,
                &lease_task,
                receipt_path.as_deref(),
                Some(&input_path),
                "",
            ) {
                Ok(path) => path.map(|path| {
                    let path = PathBuf::from(path);
                    if path.is_absolute() {
                        path
                    } else {
                        workdir.join(path)
                    }
                }),
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            // Hold the prompt lease before selecting tests. Host open transfers custody
            // to its durable lease only after its immutable spec is prepared.
            if !host_dispatch && close_attempt.is_none() && abandon_attempt.is_none() {
                prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
                    &workdir,
                    &input_path,
                    lease_receipt.as_deref(),
                    &attempt_token,
                ) {
                    Ok(lease) => Some(lease),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                };
            }
            let contract = match resolve_authoritative_contract(&workdir, &phase) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("gal pipeline: {}", e.message());
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            if matches!(phase.as_str(), "test" | "audit") {
                if let Err(message) =
                    validate_task_final_commit(&workdir, &lease_task, Some(&input_path), &phase)
                {
                    eprintln!("gal pipeline: {message}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            }
            match build_spec_from_prompt(
                &input_path,
                &workdir,
                &phase,
                &attempt_token,
                task_override.as_deref(),
                receipt_path.as_deref(),
                Some(&contract.body),
                fix_mode,
            ) {
                Ok((spec, task_id, receipt, affected, authority)) => (
                    spec,
                    task_id,
                    receipt,
                    Some(input_path.clone()),
                    Some(ContractProvenance {
                        path: contract.path,
                        source: contract.source,
                    }),
                    affected,
                    authority,
                    None,
                ),
                Err(e) => {
                    eprintln!("gal pipeline: {e}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            }
        }
        PipelineInput::SourcePlan => {
            // Never dispatch against a source plan directly — switch to its paired
            // execution prompt, or hard-error pointing at the planning commands.
            let Some(prompt) = paired_prompt_path(&input_path) else {
                eprintln!(
                    "gal pipeline: cannot derive a prompt path from '{}'",
                    input_path.display()
                );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            };
            if !prompt.exists() {
                eprintln!(
                    "gal pipeline: source plan '{}' has no paired execution prompt at '{}'.",
                    input_path.display(),
                    prompt.display()
                );
                eprintln!(
                    "  fill ## Tasks and ## Test Plan per the template, pass gal refining-check, then run /plan-to-prompt and re-run gal pipeline against the prompt."
                );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
            let lease_task = match task_override.clone() {
                Some(task) => task,
                None => match std::fs::read_to_string(&prompt)
                    .ok()
                    .and_then(|body| first_task_id(&body))
                {
                    Some(task) => task,
                    None => {
                        eprintln!("gal pipeline: no task id found in prompt");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                },
            };
            let lease_receipt = match effective_receipt_path(
                &phase,
                &lease_task,
                receipt_path.as_deref(),
                Some(&prompt),
                "",
            ) {
                Ok(path) => path.map(|path| {
                    let path = PathBuf::from(path);
                    if path.is_absolute() {
                        path
                    } else {
                        workdir.join(path)
                    }
                }),
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            if !host_dispatch && close_attempt.is_none() && abandon_attempt.is_none() {
                prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
                    &workdir,
                    &prompt,
                    lease_receipt.as_deref(),
                    &attempt_token,
                ) {
                    Ok(lease) => Some(lease),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                };
            }
            let contract = match resolve_authoritative_contract(&workdir, &phase) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("gal pipeline: {}", e.message());
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            if matches!(phase.as_str(), "test" | "audit") {
                if let Err(message) =
                    validate_task_final_commit(&workdir, &lease_task, Some(&prompt), &phase)
                {
                    eprintln!("gal pipeline: {message}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            }
            match build_spec_from_prompt(
                &prompt,
                &workdir,
                &phase,
                &attempt_token,
                task_override.as_deref(),
                receipt_path.as_deref(),
                Some(&contract.body),
                fix_mode,
            ) {
                Ok((spec, task_id, receipt, affected, authority)) => (
                    spec,
                    task_id,
                    receipt,
                    Some(prompt),
                    Some(ContractProvenance {
                        path: contract.path,
                        source: contract.source,
                    }),
                    affected,
                    authority,
                    None,
                ),
                Err(e) => {
                    eprintln!("gal pipeline: {e}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            }
        }
        PipelineInput::RawSpec => {
            if !input_path.exists() {
                eprintln!(
                    "gal pipeline: task spec not found: {}",
                    input_path.display()
                );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
            let spec = match std::fs::read_to_string(&input_path) {
                Ok(value) => value,
                Err(e) => {
                    eprintln!(
                        "gal pipeline: failed to read task spec '{}': {e}",
                        input_path.display()
                    );
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            let task_id = task_override.unwrap_or_else(|| {
                input_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|stem| stem.split('-').take(2).collect::<Vec<_>>().join("-"))
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "T-unknown".to_string())
            });
            // A `.dev/research/<slug>.md` source scopes its receipt and executor-log
            // directory the same way a `.dev/plans/` Prompt/SourcePlan input does;
            // every other RawSpec input (materialized task specs, etc.)
            // keeps the legacy unscoped location untouched. This is fed into
            // `effective_receipt_path` here and into `receipt_log_scope_source`
            // below (for `resolve_log_dir_override`) ONLY — `plan_log_source` stays
            // `None` for every RawSpec input, exactly as before, because that same
            // variable also gates prompt-snapshot/mutation-detection, phase-writeback
            // file mutation, and `--fix` replay-fingerprint gating: none of those
            // apply to a research note, which is not a plan/prompt file.
            let scope_source = research_scope_source(&input_path).then(|| input_path.clone());
            let raw_date = scope_source
                .is_none()
                .then(gal_foundation::time::utc_date_compact);
            let receipt = match effective_receipt_path(
                &phase,
                &task_id,
                receipt_path.as_deref(),
                scope_source.as_deref(),
                raw_date.as_deref().unwrap_or(""),
            ) {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            (
                spec,
                task_id,
                receipt,
                None,
                None,
                Vec::new(),
                None,
                raw_date,
            )
        }
    };

    if phase == "test" && close_attempt.is_none() && input_kind != PipelineInput::RawSpec {
        if let Some(source) = plan_log_source.as_deref() {
            let text = std::fs::read_to_string(source).unwrap_or_default();
            let bounded = match pipeline::task_spec::acceptance_mode(&text, &task_id) {
                Ok(Some(pipeline::task_spec::AcceptanceMode::Differential)) => {
                    eprintln!("gal pipeline: scope-gap: versioned differential requires paired execution provenance; final-only results cannot establish red-proof");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
                Ok(mode) => mode.is_some(),
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            if !bounded {
                match super::documentation_verification::direct_test_entry(
                    custody.expect("plan entry holds operation custody"),
                    &workdir,
                    source,
                    &text,
                    &task_id,
                ) {
                    Ok(true) => return PhaseExit::success(ExitCode::Success),
                    Ok(false) => {}
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                }
            }
            if bounded && host_dispatch {
                prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
                    &workdir,
                    source,
                    None,
                    &attempt_token,
                ) {
                    Ok(lease) => Some(lease),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                };
            }
            let identity = regression_identity(&workdir, source);
            let (run_id, execution_binding) = match identity {
                Ok(identity) => identity,
                Err(error) => {
                    eprintln!("gal pipeline: {error}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            };
            if !regression_driver
                .as_ref()
                .is_some_and(|driver| driver.skip_regressions)
            {
                if let Err(error) = run_task_regressions(
                    &workdir,
                    source,
                    &task_id,
                    &run_id,
                    &execution_binding,
                    regression_driver.as_deref_mut(),
                    None,
                ) {
                    eprintln!("gal pipeline: {error}");
                    return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                }
            }
            let final_commit = text
                .split_once("## Status")
                .and_then(|(_, status)| {
                    status.lines().find_map(|line| {
                        line.trim()
                            .strip_prefix("Task Final Commit:")
                            .map(str::trim)
                    })
                })
                .unwrap_or_default()
                .to_owned();
            let entry_evidence =
                match engine_entry_evidence(&workdir, source, &task_id, &final_commit) {
                    Ok(evidence) => evidence.unwrap_or_default(),
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                };
            if !bounded && !entry_evidence.is_empty() {
                spec.push_str(&format!(
                    "
## Executed Acceptance Selection

{entry_evidence}
Cite this completed entry run in the receipt instead of rerunning its units.
"
                ));
            }
            if bounded {
                let selection = resolve_receipt_path(
                    Some(source),
                    Some(&task_id),
                    "bounded-selection.current.json",
                )
                .map_err(|e| e.to_string())
                .and_then(|path| {
                    std::fs::read_to_string(workdir.join(path)).map_err(|e| e.to_string())
                });
                match selection {
                    Ok(selection) => match bounded_spec_arrays(&workdir, source, &task_id, &selection) {
                        Ok(arrays) => spec.push_str(&format!("\n## Executed Acceptance Selection\n\n{entry_evidence}\nBounded Selection: {selection}\n\n{arrays}\n\nReuse the immutable result references in this manifest after independently checking TP coverage. Copy the Bounded Selection field unchanged into the receipt. Set Acceptance Evidence selected and completed to the selected array above. Report concrete missing coverage instead of rerunning valid units.\n")),
                        Err(error) => { eprintln!("gal pipeline: {error}"); return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused); }
                    },
                    Err(error) => { eprintln!("gal pipeline: {error}"); return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused); }
                }
            }
        }
    }

    if phase == "audit" {
        if let Some(source) = plan_log_source.as_deref() {
            let text = std::fs::read_to_string(source).unwrap_or_default();
            let opening = close_attempt.is_none() && abandon_attempt.is_none();
            if let Some(line) = audit_entry_refusal(&workdir, source, &text, &task_id, opening) {
                eprintln!("{line}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    }

    // Agent-contract self-sufficiency guard: a spec's `## Agent Contract`
    // section points the executor at an external contract file. Copilot's
    // `--no-custom-instructions` slimming removes the generated rules context, so
    // the spec + that referenced contract are the whole contract. Verify the
    // referenced path exists and is readable under the workdir before dispatch —
    // never dispatch a spec chasing a dangling contract reference.
    if let Err(msg) = verify_agent_contract(&spec, &workdir) {
        eprintln!("gal pipeline: {msg}");
        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
    }

    // A host close needs no `--fix` and must not consume the fingerprint again.
    if fix_mode && close_attempt.is_none() {
        let Some(plan_source) = plan_log_source.as_deref() else {
            eprintln!("gal pipeline: --fix requires a plan-scoped prompt or source plan");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        };
        let Some(authority) = fix_authority.as_ref() else {
            eprintln!("gal pipeline: fix-mode stable authority inputs were not assembled");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        };
        let fingerprint = stable_fix_authority_fingerprint(authority);
        let replay_path = match resolve_receipt_path(
            Some(plan_source),
            Some(&task_id),
            format!("{task_id}-{phase}.sha256"),
        ) {
            Ok(path) => workdir.join(path),
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        };
        let recovery = regression_driver
            .as_deref()
            .is_some_and(|driver| driver.fix_successor.is_some());
        let recorded = fix_fingerprint_recorded(&replay_path, &fingerprint);
        let released = fix_replay_released(
            regression_driver
                .as_deref()
                .and_then(|driver| driver.fix_release.as_ref()),
            &fingerprint,
            &task_id,
        );
        if let Some(driver) = regression_driver.as_deref_mut() {
            driver.fix_fingerprint = Some(fingerprint.clone());
        }
        if recorded && !recovery && !released {
            eprintln!(
                "gal pipeline: fix-mode replay refused for task {task_id} phase {phase}: stable authority fingerprint is unchanged"
            );
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
        if recovery && !recorded {
            eprintln!(
                "gal pipeline: fix recovery refused for task {task_id} phase {phase}: stable authority fingerprint differs from the predecessor"
            );
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
        if let Some(driver) = regression_driver.as_deref_mut() {
            let claimed = fix_operation_binding(
                &workdir,
                plan_source,
                &task_id,
                driver.attempt_phase(),
                &fingerprint,
                &affected_paths,
            )
            .and_then(|binding| {
                driver.begin_fix_operation(&workdir, plan_source, &task_id, binding, host_dispatch)
            });
            if let Err(error) = claimed {
                eprintln!("gal pipeline: fix operation claim failed: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
        match persist_fix_fingerprint(&replay_path, &fingerprint) {
            Ok(true) if !recovery && !released => {
                eprintln!(
                    "gal pipeline: fix-mode replay refused for task {task_id} phase {phase}: stable authority fingerprint is unchanged"
                );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!(
                    "gal pipeline: failed to persist replay fingerprint '{}': {error}",
                    replay_path.display()
                );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
        #[cfg(test)]
        if let Err(error) = recovery_stage("fix fingerprint saved") {
            eprintln!("gal pipeline: {error}");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        }
    }

    // Run the dispatch in-process via the dispatch library — the single `gal`
    // binary is self-contained and does not depend on a separate `gal-dispatch`
    // executable (which is not in the end-user release artifact). The safety
    // gate lives in `dispatch::run::run_dispatch`.
    let mut raw_args = vec![
        "--phase".to_string(),
        phase,
        "--task".to_string(),
        task_id.clone(),
        "--workdir".to_string(),
        workdir.display().to_string(),
    ];
    if let Some(ref receipt) = effective_receipt {
        // Resolve a relative receipt against workdir so verification matches where the
        // executor (which runs with cwd = workdir) writes it, regardless of gal's own cwd.
        let receipt_resolved = {
            let p = PathBuf::from(&receipt);
            if p.is_absolute() {
                p
            } else {
                workdir.join(&p)
            }
        };
        raw_args.push("--receipt".to_string());
        raw_args.push(receipt_resolved.display().to_string());
    }

    let mut args = match dispatch::cli::parse_args(&raw_args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("gal pipeline: {e}");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
    };

    // A Prompt/SourcePlan pipeline input derives a plan slug and reuses the
    // existing (programmatic-only) `DispatchArgs.log_dir_override` to scope executor
    // logs under that plan. Raw/direct dispatch (`plan_log_source` is `None`) keeps
    // the default unscoped log location unchanged. No new flag.
    //
    // A `.dev/research/<slug>.md` RawSpec input scopes its executor-log directory
    // the same way, but through this dedicated variable rather than `plan_log_source`
    // itself — `plan_log_source` also gates prompt-snapshot/mutation-detection,
    // phase-writeback file mutation, and `--fix` replay-fingerprint gating below,
    // none of which apply to a research note.
    let receipt_log_scope_source =
        if matches!(input_kind, PipelineInput::RawSpec) && research_scope_source(&input_path) {
            Some(input_path.clone())
        } else {
            plan_log_source.clone()
        };
    args.log_dir_override = match raw_date.as_deref() {
        Some(date) => Some(
            workdir
                .join(".dev")
                .join("pipeline")
                .join(date)
                .join("test-direct"),
        ),
        None => match resolve_log_dir_override(
            &workdir,
            receipt_log_scope_source.as_deref(),
            Some(&task_id),
        ) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        },
    };
    // Ensure the scoped executor-log directory exists as soon as it is resolved,
    // not only once a dispatch attempt reaches `write_started_marker`: a dispatch
    // that returns before ever spawning (e.g. `executor-unavailable`) still needs
    // the scope's directory to exist for callers (tests, tooling) that key off its
    // presence. Best-effort — a create failure here is surfaced later by the
    // dispatch itself when it tries to write into the same directory.
    if let Some(dir) = &args.log_dir_override {
        let _ = std::fs::create_dir_all(dir);
    }

    // Carry the resolved contract provenance (path + tier) into dispatch so
    // markers and executor-log headers record which source served the contract.
    // `None` for raw/direct dispatch keeps its byte-compatible marker/log shape.
    args.contract_provenance = provenance;
    let prompt_snapshot = if close_attempt.is_some() {
        None
    } else {
        plan_log_source.as_deref().and_then(|p| {
            if host_dispatch {
                capture_prompt_snapshot(&workdir, p, &task_id, args.phase.as_str())
            } else {
                snapshot_prompt(&workdir, p, &task_id, args.phase.as_str())
            }
        })
    };

    let prompt_path = plan_log_source.as_deref();
    let recovery = if let Some(prompt) =
        prompt_path.filter(|_| matches!(args.phase.as_str(), "test" | "audit"))
    {
        let routed_local = !host_dispatch
            && close_attempt.is_none()
            && owned_custody.is_some()
            && prompt_lease.0.is_some()
            && expected_dispatch_route(&args, one_shot_route.as_ref())
                .is_some_and(|route| route.ssh_target.is_none() && route.remote_workdir.is_none());
        match super::implementation_recovery::admit_verification(
            &workdir,
            prompt,
            &task_id,
            args.phase.as_str(),
            routed_local,
        ) {
            Ok(super::implementation_recovery::VerificationAdmission::Ordinary) => None,
            Ok(super::implementation_recovery::VerificationAdmission::Reuse) => {
                if let Some(lease) = prompt_lease.0.as_mut() {
                    if let Err(error) = lease.release_confirmed() {
                        eprintln!("gal pipeline: {error}");
                        return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
                    }
                }
                println!(
                    "Reused implementation recovery {} evidence",
                    args.phase.as_str()
                );
                return PhaseExit::success(ExitCode::Success);
            }
            Ok(super::implementation_recovery::VerificationAdmission::Candidate(candidate)) => {
                candidate.bind_spec(&mut spec);
                Some(candidate)
            }
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    } else {
        None
    };
    let phase_capture = if close_attempt.is_none() {
        match prompt_path
            .map(|prompt| {
                let expect_workdir_observation = !host_dispatch
                    && matches!(
                        args.phase,
                        dispatch::stage::Phase::Test | dispatch::stage::Phase::Audit
                    )
                    && expected_dispatch_route(&args, one_shot_route.as_ref()).is_some_and(
                        |route| route.ssh_target.is_none() && route.remote_workdir.is_none(),
                    );
                super::pipeline_driver::PhaseEvidenceCapture::prepare(
                    &workdir,
                    prompt,
                    &task_id,
                    args.phase.as_str(),
                    &attempt_token,
                    expect_workdir_observation,
                )
            })
            .transpose()
        {
            Ok(capture) => capture.flatten(),
            Err(error) => {
                eprintln!("gal pipeline: phase evidence binding failed: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    } else {
        None
    };
    if host_dispatch || close_attempt.is_some() {
        let Some(prompt_path) = prompt_path else {
            eprintln!("gal pipeline: host dispatch requires a plan-scoped prompt");
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        };
        let pin = match read_preflight_pin(&workdir, prompt_path) {
            Ok(pin) => pin,
            Err(_) => {
                eprintln!(
                    "gal pipeline: host dispatch requires a valid canonical preflight receipt"
                );
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
        };
        let host = match pin.host.as_deref() {
            Some(host) => host,
            None => {
                eprintln!("gal pipeline: preflight receipt does not pin a host");
                return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
            }
        };
        let scope = match resolve_scope(prompt_path) {
            Ok(scope) => scope,
            Err(error) => {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        };
        let task_scope_dir = workdir.join(".dev/pipeline").join(&scope).join(&task_id);
        if let Some(attempt_id) = close_attempt.as_deref() {
            let coordinator = workdir
                .join(".dev/pipeline")
                .join(&scope)
                .join("coordinator.json");
            if coordinator.exists() {
                eprintln!(
                    "gal pipeline: legacy close cannot consume coordinator-owned host attempts"
                );
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
            let mut placement =
                |bytes: &[u8]| -> Result<(), dispatch::run::HostAttemptPlacementFailure> {
                    // Only test and audit place a receipt in the prompt. Implement delivers its
                    // result as the worktree change, matching the guarded driver close.
                    if !pipeline::task_spec::is_writeback_in_scope(args.phase.as_str()) {
                        return Ok(());
                    }
                    let manifest_path =
                        dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
                            &task_scope_dir,
                            attempt_id,
                        )
                        .map_err(|error| rejected_host_placement(error.to_string()))?;
                    let manifest = dispatch::host_attempt_state::HostAttemptState::load(
                        &manifest_path,
                        attempt_id,
                    )
                    .map_err(|error| rejected_host_placement(error.to_string()))?;
                    let snapshot = std::fs::read(&manifest.snapshot_path)
                        .map_err(|error| rejected_host_placement(error.to_string()))?;
                    if Some(format!("{:x}", Sha256::digest(&snapshot))) != manifest.snapshot_sha256
                    {
                        return Err(rejected_host_placement(
                            "persisted prompt snapshot digest mismatch",
                        ));
                    }
                    let derived = match repair.as_mut() {
                        Some(invocation) => {
                            invocation
                                .candidate(&bytes)
                                .map_err(rejected_host_placement)?
                                .0
                        }
                        None => bytes.to_vec(),
                    };
                    let derived = validate_bounded_host_receipt(&manifest, &snapshot, &derived)
                        .map_err(rejected_host_placement)?;
                    super::pipeline_driver::observe_host_phase(&manifest, bytes)
                        .map_err(rejected_host_placement)?;
                    let rendered = testback_render_writeback(
                        &workdir,
                        prompt_path,
                        &snapshot,
                        &derived,
                        args.phase.as_str(),
                        &task_id,
                        manifest.receipt_format,
                    )
                    .map_err(rejected_host_placement)?;
                    atomic_prompt_write(prompt_path, &rendered)
                        .map_err(|e| uncertain_host_placement(e.to_string()))
                };
            return pre_dispatch_exit(close_legacy_host_attempt(
                &workdir,
                &task_scope_dir,
                &task_id,
                args.phase.as_str(),
                host,
                host_session.as_deref().unwrap_or(""),
                attempt_id,
                &mut placement,
            ));
        }
        if !host_dispatch
            || (pin.dispatch_mode != super::pipeline_preflight::DispatchMode::HostSubagent
                && !(pin.dispatch_mode == super::pipeline_preflight::DispatchMode::Routed
                    && args.phase == dispatch::stage::Phase::Test
                    && eligible_legacy_host_test(&workdir, prompt_path, &task_scope_dir, &task_id)))
        {
            eprintln!(
                "gal pipeline: host open requires --dispatch host-subagent and a host-subagent preflight pin"
            );
            return PhaseExit::failure(ExitCode::Usage, PhaseFailure::Refused);
        }
        let Some(snapshot) = prompt_snapshot.as_ref() else {
            eprintln!("gal pipeline: mandatory prompt backup snapshot could not be created");
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
        };
        if let Some(driver) = regression_driver.as_deref_mut() {
            driver.mark_fix_boundary();
        }
        if let Err(code) = prepare_legacy_host_open(
            &mut args,
            &workdir,
            &task_scope_dir,
            prompt_path,
            &task_id,
            host,
            pin.run_id,
            &attempt_token,
            snapshot,
            &spec,
            effective_receipt.as_deref(),
            tier_override,
            tier_reason,
            host_route_request,
        ) {
            return pre_dispatch_exit(code);
        }
    }

    let attempt_context = AttemptContext {
        attempt_token: Some(attempt_token),
        canonical_prompt: plan_log_source.clone(),
        ..AttemptContext::default()
    };
    let attempt_context = one_shot_route
        .map(|binding| attempt_context.clone().with_routed_binding(binding))
        .unwrap_or(attempt_context);
    let fix_origin = fix_authority
        .as_ref()
        .and_then(|authority| handoff_origin_phase(&authority.handoff_heading))
        .unwrap_or_default();
    let before_affected = fix_mode.then(|| fingerprint_affected_files(&workdir, &affected_paths));
    if host_dispatch {
        if let Some(mut lease) = prompt_lease.0.take() {
            if let Err(error) = lease.release_confirmed() {
                eprintln!("gal pipeline: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Refused);
            }
        }
    }
    if let Some(driver) = regression_driver.as_deref_mut() {
        driver.mark_fix_boundary();
        driver.provider_not_launched = false;
    }
    let (outcome, route, selected) = run_expected_dispatch(
        &args,
        &spec,
        Some(&attempt_context),
        plan_log_source.as_deref(),
        attempt_context.attempt_token.as_deref().unwrap_or_default(),
        custody,
    );
    if let Some(capture) = &phase_capture {
        if let Err(error) = capture.observe_workdir(&outcome) {
            eprintln!("gal pipeline: workdir observation publication failed: {error}");
        }
    }
    capture_dispatch_usage(
        &args,
        Some(&attempt_context),
        route.as_ref(),
        plan_log_source.as_deref(),
        attempt_context.attempt_token.as_deref().unwrap_or_default(),
        &outcome,
        selected.as_ref(),
    );
    // Judgment order: the dispatch result and terminal state come before every
    // payload check, so a failed executor keeps its dispatch kind when a later
    // payload check also rejects.
    let dispatch_failure = dispatch_result_failure(
        outcome.exit_code,
        outcome.terminal_state.as_ref().map(|state| state.as_str()),
        outcome.reason.as_deref(),
        host_dispatch,
    );
    let failed_after = |kind: PhaseFailure| {
        PhaseExit::failure(ExitCode::Error, dispatch_failure.clone().unwrap_or(kind))
    };
    if host_dispatch && outcome.exit_code != 0 {
        eprintln!(
            "gal pipeline: host open failed: {}",
            outcome.reason.as_deref().unwrap_or("unknown")
        );
        let kind = route_unresolvable_reason(outcome.reason.as_deref(), true)
            .map(PhaseFailure::RouteUnresolvable)
            .unwrap_or(PhaseFailure::Unclassified);
        return PhaseExit::failure(ExitCode::Error, kind);
    }
    if host_dispatch && outcome.exit_code == 0 && outcome.terminal_state.is_none() {
        let Some(options) = args.host_attempt.as_ref() else {
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Unclassified);
        };
        let Some(manifest) = options.state.as_ref() else {
            return PhaseExit::failure(ExitCode::Error, PhaseFailure::Unclassified);
        };
        if manifest.profile == "codex_stop_v1" {
            if let Err(error) = super::pipeline_driver::publish_host_checkpoint(
                custody.expect("guarded host entry holds operation custody"),
                manifest,
            ) {
                eprintln!("gal pipeline: host checkpoint publication failed: {error}");
                return PhaseExit::failure(ExitCode::Error, PhaseFailure::Unclassified);
            }
        } else {
            println!(
                "CLOSE: gal pipeline {} --task {} --phase {} --close {} --session <session_ref>",
                manifest.prompt.display(),
                manifest.task,
                manifest.phase,
                manifest.attempt_id
            );
        }
        return PhaseExit::success(ExitCode::Success);
    }
    if let Some(capture) = &phase_capture {
        let raw = outcome
            .evidence
            .receipt_snapshot
            .as_ref()
            .map(|snapshot| snapshot.bytes.as_slice())
            .unwrap_or_default();
        if let Some(source) = plan_log_source.as_deref() {
            let Some(snapshot) = prompt_snapshot.as_ref() else {
                eprintln!("gal pipeline: missing prompt snapshot before phase evidence");
                return failed_after(PhaseFailure::Executor);
            };
            if let Err(error) = prepare_bounded_phase_receipt(
                &workdir,
                source,
                &snapshot.bytes,
                raw,
                args.phase.as_str(),
                &task_id,
                Some(&spec),
            ) {
                eprintln!("gal pipeline: phase evidence rejected: {error}");
                return failed_after(error.phase_failure());
            }
        }
        if let Err(error) = capture.observe(&workdir, raw) {
            eprintln!("gal pipeline: phase evidence rejected: {error}");
            return failed_after(error.kind.clone());
        }
    }
    #[cfg(test)]
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    if !matches!(
        outcome.evidence.cleanup,
        dispatch::dispatch::CleanupDisposition::Confirmed
    ) {
        if let Some(lease) = prompt_lease.0.as_mut() {
            lease.retain();
        }
    }
    if let Some(before) = before_affected.as_deref() {
        let after = fingerprint_affected_files(&workdir, &affected_paths);
        let terminal = outcome.terminal_state.as_ref().map(|state| state.as_str());
        let guard_error = match fix_round_guard(fix_origin, terminal, before, &after) {
            FixRoundGuard::Pass => None,
            FixRoundGuard::FixRoundNoChange => Some((
                "fix-round-no-change: affected implementation files were unchanged".to_string(),
                format!(
                    "gal pipeline: fix-round-no-change for task {task_id}: affected implementation files were unchanged"
                ),
            )),
            FixRoundGuard::BoundaryRepairTouchedScope => Some((
                "boundary-repair-touched-scope: IMPLEMENT boundary repair changed allowlisted files"
                    .to_string(),
                format!(
                    "gal pipeline: boundary-repair-touched-scope for task {task_id}: IMPLEMENT boundary repair changed allowlisted files"
                ),
            )),
        };
        if let Some((msg, stderr_line)) = guard_error {
            let now = gal_foundation::time::now_timestamp();
            let event = pipeline::loop_log::LoopEvent {
                time: now,
                task: task_id.clone(),
                phase: args.phase.as_str().to_string(),
                role: args.phase.role().to_string(),
                kind: "retry".to_string(),
                level: pipeline::loop_log::LoopLevel::Error,
                msg,
                log_ptr: outcome
                    .log_path
                    .as_ref()
                    .map(|path| path.display().to_string()),
            };
            let dir = workdir
                .join(".dev")
                .join("pipeline")
                .join(gal_foundation::time::utc_date_compact());
            let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
            eprintln!("{stderr_line}");
            return failed_after(PhaseFailure::Unclassified);
        }
    }

    // Loop-log the dispatch outcome: one structured event per terminal
    // state, written under the workdir's gitignored loop-log dir. This lives in
    // cli (not dispatch) because the crate DAG forbids `dispatch -> pipeline`.
    if let Some(state) = &outcome.terminal_state {
        let state_str = state.as_str();
        let (kind, level) = pipeline::loop_log::classify_dispatch(state_str);
        let now = gal_foundation::time::now_timestamp();
        let event = pipeline::loop_log::LoopEvent {
            time: now.clone(),
            task: args.task.clone(),
            phase: args.phase.as_str().to_string(),
            role: args.phase.role().to_string(),
            kind: kind.to_string(),
            level,
            msg: format!("dispatch {state_str} (exit {})", outcome.exit_code),
            log_ptr: outcome.log_path.as_ref().map(|p| p.display().to_string()),
        };
        let dir = workdir
            .join(".dev")
            .join("pipeline")
            .join(gal_foundation::time::utc_date_compact());
        let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event); // best-effort forensics
    }

    // A third party changing the execution prompt during a dispatch is invisible
    // to the worktree containment check, which only fires on sibling worktrees.
    // Detect it here and keep the pre-dispatch bytes, so a silent loss becomes a
    // named, recoverable event. Deliberately outside the success guard below: a
    // failed dispatch can leave the file mutated too.
    if let (Some(snap), Some(prompt_path)) = (&prompt_snapshot, plan_log_source.as_deref()) {
        if let Ok(after_bytes) = std::fs::read(prompt_path) {
            if let Some(msg) = prompt_mutation_msg(snap, &after_bytes) {
                let now = gal_foundation::time::now_timestamp();
                let event = pipeline::loop_log::LoopEvent {
                    time: now,
                    task: task_id.clone(),
                    phase: args.phase.as_str().to_string(),
                    role: args.phase.role().to_string(),
                    kind: "prompt-mutated".to_string(),
                    level: pipeline::loop_log::LoopLevel::Error,
                    msg: msg.clone(),
                    log_ptr: outcome.log_path.as_ref().map(|p| p.display().to_string()),
                };
                let dir = workdir
                    .join(".dev")
                    .join("pipeline")
                    .join(gal_foundation::time::utc_date_compact());
                let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
                eprintln!("gal pipeline: task {task_id}: {msg}");
            }
        }
    }

    let mut recovery_placement = None;
    if outcome.exit_code == 0
        && outcome
            .terminal_state
            .as_ref()
            .is_some_and(|state| state.as_str() == "completed")
    {
        if let Some(prompt_path) = plan_log_source.as_deref() {
            let prompt_bytes = match prompt_snapshot.as_ref() {
                Some(snapshot) => snapshot.bytes.clone(),
                None => {
                    let msg = format!(
                        "execution prompt snapshot is unavailable for '{}'",
                        prompt_path.display()
                    );
                    log_semantic_failure(
                        &workdir,
                        &task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return failed_after(PhaseFailure::Executor);
                }
            };
            if pipeline::task_spec::is_writeback_in_scope(args.phase.as_str()) {
                let receipt_resolved = effective_receipt.as_ref().map(|receipt| {
                    let p = PathBuf::from(receipt);
                    if p.is_absolute() {
                        p
                    } else {
                        workdir.join(&p)
                    }
                });
                let Some(receipt_file) = receipt_resolved else {
                    let msg = "no receipt path resolved for in-scope phase".to_string();
                    log_semantic_failure(
                        &workdir,
                        &task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return failed_after(PhaseFailure::Executor);
                };
                let Some(receipt_snapshot) = outcome.evidence.receipt_snapshot.as_ref() else {
                    let msg = format!(
                        "dispatch did not produce an integrity-checked receipt snapshot for '{}'",
                        receipt_file.display()
                    );
                    log_semantic_failure(
                        &workdir,
                        &task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return failed_after(PhaseFailure::Executor);
                };
                let receipt_bytes = match attempt_receipt_bytes(receipt_snapshot, &receipt_file) {
                    Ok(bytes) => bytes,
                    Err(msg) => {
                        // A receipt changed after dispatch captured its evidence. Keep
                        // the prompt lease so a later attempt cannot turn stale evidence
                        // into a successful writeback.
                        if let Some(lease) = prompt_lease.0.as_mut() {
                            lease.retain();
                        }
                        log_semantic_failure(
                            &workdir,
                            &task_id,
                            args.phase.as_str(),
                            args.phase.role(),
                            &msg,
                            outcome.log_path.as_ref(),
                        );
                        eprintln!(
                            "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                        );
                        return failed_after(PhaseFailure::Executor);
                    }
                };
                let derived = match repair.as_mut() {
                    Some(invocation) => match invocation.candidate(receipt_bytes) {
                        Ok((bytes, _)) => bytes,
                        Err(error) => {
                            let kind = match error {
                                super::format_repair::RepairCandidateError::RoundsExhausted => {
                                    PhaseFailure::RepairRoundsExhausted
                                }
                                super::format_repair::RepairCandidateError::Format(_) => {
                                    PhaseFailure::Format
                                }
                            };
                            let msg = error.to_string();
                            log_semantic_failure(
                                &workdir,
                                &task_id,
                                args.phase.as_str(),
                                args.phase.role(),
                                &msg,
                                outcome.log_path.as_ref(),
                            );
                            eprintln!(
                                "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                            );
                            return failed_after(kind);
                        }
                    },
                    None => receipt_bytes.to_vec(),
                };
                let derived = match prepare_bounded_phase_receipt(
                    &workdir,
                    prompt_path,
                    &prompt_bytes,
                    &derived,
                    args.phase.as_str(),
                    &task_id,
                    Some(&spec),
                ) {
                    Ok(derived) => derived,
                    Err(error) => {
                        eprintln!("gal pipeline: {error}");
                        return failed_after(error.phase_failure());
                    }
                };
                let rendered = match testback_render_writeback(
                    &workdir,
                    prompt_path,
                    &prompt_bytes,
                    &derived,
                    args.phase.as_str(),
                    &task_id,
                    Some(AUDIT_RECEIPT_FORMAT),
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        let msg = format!("rendering writeback payload failed: {e}");
                        log_semantic_failure(
                            &workdir,
                            &task_id,
                            args.phase.as_str(),
                            args.phase.role(),
                            &msg,
                            outcome.log_path.as_ref(),
                        );
                        eprintln!(
                            "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                        );
                        return failed_after(PhaseFailure::Format);
                    }
                };

                if recovery.is_some()
                    && std::fs::read(prompt_path).ok().as_deref() != Some(prompt_bytes.as_slice())
                {
                    eprintln!("gal pipeline: recovery verification prompt changed before receipt placement");
                    return failed_after(PhaseFailure::Unclassified);
                }
                if let Some(candidate) = &recovery {
                    let Some(route) = route.as_ref() else {
                        eprintln!("gal pipeline: recovery dispatch route missing");
                        return failed_after(PhaseFailure::Unclassified);
                    };
                    let config = dispatch::run::build_local_spawn_config(route, &args, &spec, &[]);
                    if config.spec != spec
                        && (!config.spec.is_empty() || !config.executor_args.contains(&spec))
                    {
                        eprintln!(
                            "gal pipeline: recovery specification delivery cannot be verified"
                        );
                        return failed_after(PhaseFailure::Unclassified);
                    }
                    let native_spec_sha = format!("{:x}", Sha256::digest(config.spec.as_bytes()));
                    match candidate.prepare_placement(
                        attempt_context.attempt_token.as_deref().unwrap_or_default(),
                        &spec,
                        &native_spec_sha,
                        &prompt_bytes,
                        &rendered,
                        &outcome,
                    ) {
                        Ok(placement) => recovery_placement = Some(placement),
                        Err(error) => {
                            eprintln!(
                                "gal pipeline: recovery placement evidence rejected: {error}"
                            );
                            return failed_after(PhaseFailure::Unclassified);
                        }
                    }
                }
                if let Err(e) = atomic_prompt_write(prompt_path, &rendered) {
                    let msg = format!(
                        "failed to atomically write prompt file '{}': {e}",
                        prompt_path.display()
                    );
                    log_semantic_failure(
                        &workdir,
                        &task_id,
                        args.phase.as_str(),
                        args.phase.role(),
                        &msg,
                        outcome.log_path.as_ref(),
                    );
                    eprintln!(
                        "gal pipeline: phase-writeback semantic failure for task {task_id}: {msg}"
                    );
                    return failed_after(PhaseFailure::Executor);
                }
            }
        }
    }

    if let Some(lease) = prompt_lease.0.as_mut() {
        if let Err(error) = lease.release_confirmed() {
            eprintln!("gal pipeline: prompt lease cleanup remains unconfirmed: {error}");
            return failed_after(PhaseFailure::Unclassified);
        }
    }

    if let Some(candidate) = &recovery {
        let Some(placement) = recovery_placement else {
            eprintln!("gal pipeline: recovery verification did not place its receipt");
            return failed_after(PhaseFailure::Unclassified);
        };
        if let Err(error) = candidate.publish_placement(&placement) {
            eprintln!("gal pipeline: recovery placement evidence rejected: {error}");
            return failed_after(PhaseFailure::Unclassified);
        }
    }

    let code = match outcome.exit_code {
        0 => ExitCode::Success,
        1 => ExitCode::Error,
        2 => ExitCode::NotWired,
        _ => ExitCode::Error,
    };
    match dispatch_failure {
        None => PhaseExit::success(code),
        Some(kind) => PhaseExit::failure(code, kind),
    }
}

fn eligible_legacy_host_test(workdir: &Path, prompt: &Path, task_scope: &Path, task: &str) -> bool {
    let check = || -> Option<bool> {
        // A coordinator owns guarded continuations, never this legacy fallback.
        if task_scope.parent()?.join("coordinator.json").exists() {
            return Some(false);
        }
        let prompt_text = std::fs::read_to_string(prompt).ok()?;
        if !matches!(
            pipeline::task_spec::extract_open_retry_handoff(&prompt_text, task),
            Err(pipeline::task_spec::RetryHandoffError::NotFound { .. })
        ) {
            return Some(false);
        }
        let head = std::process::Command::new("git")
            .current_dir(workdir)
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .ok()?;
        if !head.status.success() {
            return Some(false);
        }
        let head = std::str::from_utf8(&head.stdout).ok()?.trim();
        if head.is_empty() {
            return Some(false);
        }
        let relative_prompt = if prompt.is_absolute() {
            prompt.strip_prefix(workdir).ok()?
        } else {
            prompt
        };
        let excluded_prompt = format!(":(exclude){}", relative_prompt.to_str()?.replace('\\', "/"));
        let status = std::process::Command::new("git")
            .current_dir(workdir)
            .args([
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--",
                ".",
                &excluded_prompt,
            ])
            .output()
            .ok()?;
        if !status.status.success() || !status.stdout.is_empty() {
            return Some(false);
        }
        let mut newest = None;
        for dir in [task_scope.to_path_buf(), task_scope.join("host-attempts")] {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir != task_scope => continue,
                Err(_) => return None,
            };
            for entry in entries {
                let path = entry.ok()?.path();
                if !path.is_file() {
                    continue;
                }
                let Ok(body) = std::fs::read_to_string(path) else {
                    continue;
                };
                if body.lines().next() != Some("GAL-DISPATCH-LOG v1") {
                    continue;
                }
                let header = body.split("---STDOUT---").next()?;
                let field = |name: &str| {
                    header
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find_map(|(key, value)| (key.trim() == name).then_some(value.trim()))
                };
                if field("task_id") != Some(task) || field("phase") != Some("test") {
                    continue;
                }
                if field("executor") == Some("host-subagent") || field("host").is_some() {
                    return Some(false);
                }
                let start =
                    dispatch::host_session::epoch_seconds(field("timestamp_start")?).ok()?;
                let qualified = field("executor")
                    .is_some_and(|executor| !executor.is_empty() && executor != "host-subagent")
                    && matches!(
                        field("terminal_state"),
                        Some("timeout-midrun" | "workdir-changed")
                    )
                    && field("git_head") == Some(head);
                match newest {
                    Some((prior, _)) if start == prior => return Some(false),
                    Some((prior, _)) if start < prior => {}
                    _ => newest = Some((start, qualified)),
                }
            }
        }
        Some(newest.is_some_and(|(_, qualified)| qualified))
    };
    check().unwrap_or(false)
}

fn extract_pipeline_route_options(
    args: &[String],
) -> Result<(Vec<String>, Option<dispatch::cli::OneShotRouteRequest>), String> {
    let mut clean = Vec::with_capacity(args.len());
    let mut route_args = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if matches!(
            args[i].as_str(),
            "--executor" | "--host-subagent" | "--model" | "--effort"
        ) {
            route_args.push(args[i].clone());
            i += 1;
            let value = args
                .get(i)
                .ok_or_else(|| format!("{} requires a value", route_args.last().unwrap()))?;
            route_args.push(value.clone());
        } else {
            clean.push(args[i].clone());
        }
        i += 1;
    }
    if route_args.is_empty() {
        return Ok((clean, None));
    }
    let (request, consumed) = dispatch::cli::parse_one_shot_route_options(&route_args)
        .map_err(|error| error.to_string())?;
    if consumed != route_args.len() {
        return Err("invalid one-shot pipeline route options".into());
    }
    Ok((clean, Some(request)))
}

fn phase_arg(args: &[String]) -> &str {
    args.windows(2)
        .find(|pair| pair[0] == "--phase")
        .map(|pair| pair[1].as_str())
        .unwrap_or("implement")
}

pub(crate) fn host_head(worktree: &Path) -> Result<String, String> {
    let head = git_capture_in(worktree, &["rev-parse", "HEAD"]);
    if head == "unknown" {
        return Err("host HEAD unavailable".into());
    }
    Ok(head)
}

/// Tier evidence read from accepted attempt logs for one task.
///
/// Accepted prerequisites carry forward across runs, so a rerun of preflight after an
/// executor or mode switch keeps the task's committed earlier phases. Failure counts
/// stay scoped to the current run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AcceptedEvidence {
    implement: Option<dispatch::model_tier::PrerequisiteEvidence>,
    test: Option<dispatch::model_tier::PrerequisiteEvidence>,
    /// Count of failed current-run attempts for the requested phase and task.
    failures: usize,
    /// True when any failed current-run attempt for the requested phase used the standard tier.
    prior_standard_failure: bool,
}

fn accepted_pipeline_evidence(
    task_scope: &Path,
    run_id: &str,
    task: &str,
    phase: dispatch::stage::Phase,
    documentation_verified: bool,
    recovery: Option<&super::implementation_recovery::RecoveredImplementation>,
) -> Result<AcceptedEvidence, String> {
    #[derive(Clone)]
    struct Attempt {
        start: u64,
        phase: String,
        task: String,
        terminal: String,
        mode: String,
        tier: Option<dispatch::model_tier::ModelTier>,
    }
    let run_start = run_id
        .split('-')
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let mut attempts = Vec::new();
    // Routed attempt logs sit in the task scope. Host attempt logs sit beside their
    // manifests under `host-attempts/`, so both directories hold accepted evidence.
    let mut log_paths = Vec::new();
    for dir in [task_scope.to_path_buf(), task_scope.join("host-attempts")] {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && dir != task_scope => {
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_file()
            {
                log_paths.push(entry.path());
            }
        }
    }
    for path in log_paths {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        if body.lines().next() != Some("GAL-DISPATCH-LOG v1") {
            continue;
        }
        let field = |key: &str| {
            body.lines().find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| name.trim() == key)
                    .map(|(_, value)| value.trim().to_string())
            })
        };
        let Some(start) = field("timestamp_start")
            .and_then(|value| dispatch::host_session::epoch_seconds(&value).ok())
        else {
            continue;
        };
        let parsed = Attempt {
            start,
            phase: field("phase").unwrap_or_default(),
            task: field("task_id").unwrap_or_default(),
            terminal: field("terminal_state").unwrap_or_default(),
            mode: field("executor").unwrap_or_else(|| "text".into()),
            tier: field("tier").and_then(|v| match v.as_str() {
                "light" => Some(dispatch::model_tier::ModelTier::Light),
                "standard" => Some(dispatch::model_tier::ModelTier::Standard),
                "deep" => Some(dispatch::model_tier::ModelTier::Deep),
                _ => None,
            }),
        };
        if parsed.task == task {
            attempts.push(parsed);
        }
    }
    let evidence = |wanted: &str,
                    after: Option<u64>|
     -> Result<
        Option<(u64, dispatch::model_tier::PrerequisiteEvidence)>,
        String,
    > {
        let mut matching = attempts
            .iter()
            .filter(|a| {
                a.phase == wanted && a.terminal == "completed" && after.is_none_or(|t| a.start > t)
            })
            .collect::<Vec<_>>();
        let Some(latest) = matching.iter().map(|a| a.start).max() else {
            return Ok(None);
        };
        matching.retain(|a| a.start == latest);
        if matching.len() != 1 {
            return Err(format!("ambiguous latest {wanted} attempts"));
        }
        let a = matching[0];
        Ok(Some((
            a.start,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: if a.mode == "host-subagent" {
                    a.mode.clone()
                } else {
                    "routed".into()
                },
                tier: a.tier,
            },
        )))
    };
    let needs_impl = matches!(
        phase,
        dispatch::stage::Phase::Test | dispatch::stage::Phase::Audit
    );
    let needs_test = matches!(phase, dispatch::stage::Phase::Audit);
    let implement = match recovery.filter(|_| needs_impl) {
        Some(recovery) => Some((
            recovery.retry_started,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: "routed".into(),
                tier: None,
            },
        )),
        None => evidence("implement", None)?,
    };
    let test = if let Some(recovery) = recovery.filter(|_| needs_test) {
        Some((
            recovery.test_started,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: "routed".into(),
                tier: recovery.test_tier,
            },
        ))
    } else if needs_test && documentation_verified {
        Some((
            0,
            dispatch::model_tier::PrerequisiteEvidence {
                accepted: true,
                mode: "documentation".into(),
                tier: None,
            },
        ))
    } else {
        evidence("test", implement.as_ref().map(|(start, _)| *start))?
    };
    if needs_impl && implement.is_none() || needs_test && test.is_none() {
        return Err("required accepted prerequisite is missing".into());
    }
    let failed = attempts
        .iter()
        .filter(|a| a.start >= run_start && a.phase == phase.as_str() && a.terminal != "completed")
        .collect::<Vec<_>>();
    Ok(AcceptedEvidence {
        implement: implement.map(|(_, e)| e),
        test: test.map(|(_, e)| e),
        failures: failed.len(),
        prior_standard_failure: failed
            .iter()
            .any(|a| a.tier == Some(dispatch::model_tier::ModelTier::Standard)),
    })
}

#[allow(clippy::too_many_arguments)]
fn close_legacy_host_attempt(
    workdir: &Path,
    task_scope_dir: &Path,
    task: &str,
    phase: &str,
    host: &str,
    session_reference: &str,
    attempt_id: &str,
    placement: &mut dyn FnMut(&[u8]) -> Result<(), dispatch::run::HostAttemptPlacementFailure>,
) -> ExitCode {
    let manifest_path = match dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
        task_scope_dir,
        attempt_id,
    ) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal pipeline: host close failed: {error}");
            return ExitCode::Error;
        }
    };
    let manifest =
        match dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, attempt_id) {
            Ok(manifest) => manifest,
            Err(error) => {
                eprintln!("gal pipeline: host close failed: {error}");
                return ExitCode::Error;
            }
        };
    if manifest.profile != "legacy_interactive"
        || manifest.task != task
        || manifest.phase != phase
        || manifest.host != host
    {
        eprintln!(
            "gal pipeline: host close manifest does not match this legacy task, phase, and host"
        );
        return ExitCode::Usage;
    }
    let session_home = gal_foundation::paths::user_home();
    let result = dispatch::run::close_host_attempt_with_typed_placement(
        workdir,
        task_scope_dir,
        task,
        attempt_id,
        task,
        phase,
        host,
        session_reference,
        &match session_home {
            Some(home) => home,
            None => {
                eprintln!("gal pipeline: cannot resolve the user home directory for host close");
                return ExitCode::Usage;
            }
        },
        projection::ORCHESTRATED_ONLY_GOLEM_NAMES,
        placement,
        &dispatch::run::HostAttemptCloseHooks::default(),
    );
    match result {
        Ok(_) => {
            capture_attempt_usage(
                workdir,
                Some(manifest.prompt.as_path()),
                attempt_id,
                Some(manifest.log_path.as_path()),
                None,
            );
            capture_host_child_usage(
                workdir,
                manifest.prompt.as_path(),
                attempt_id,
                &manifest.task,
                &manifest.phase,
                &manifest.started_at,
                session_reference,
            );
            ExitCode::Success
        }
        Err(error) => {
            eprintln!("gal pipeline: host close failed: {error}");
            if error == dispatch::run::HostAttemptCloseError::Session {
                eprintln!(
                    "gal usage: usage not collected for attempt {attempt_id}: the host session was not verified, so the attempt is left to explicit collection"
                );
            }
            ExitCode::Error
        }
    }
}

/// Remove the last result block of `task` from the result section of `phase`
/// and keep every other byte. Returns `None` when the section has no block for
/// the task. A format resend calls this before it re-enters the phase.
pub(super) fn remove_phase_result_section(prompt: &str, phase: &str, task: &str) -> Option<String> {
    let header = match phase {
        "test" => "## Test Results",
        "audit" => "## Review Results",
        _ => return None,
    };
    let lines: Vec<&str> = prompt.split_inclusive('\n').collect();
    let text = |index: usize| lines[index].trim_end_matches(['\r', '\n']);
    let start = (0..lines.len()).find(|index| text(*index).trim() == header)?;
    let end = (start + 1..lines.len())
        .find(|index| lines[*index].starts_with("## "))
        .unwrap_or(lines.len());
    let heading = format!("### [{task}]");
    let block_start = (start + 1..end).rfind(|index| text(*index).trim().starts_with(&heading))?;
    let block_end = (block_start + 1..end)
        .find(|index| lines[*index].starts_with("### "))
        .unwrap_or(end);
    let mut kept = String::with_capacity(prompt.len());
    lines[..block_start]
        .iter()
        .chain(&lines[block_end..])
        .for_each(|line| kept.push_str(line));
    Some(kept)
}
pub(super) fn rejected_host_placement(
    cause: impl Into<String>,
) -> dispatch::run::HostAttemptPlacementFailure {
    dispatch::run::HostAttemptPlacementFailure {
        cause: cause.into(),
        outcome: dispatch::run::HostAttemptPlacementOutcome::RejectedBeforeWrite,
    }
}

pub(super) fn uncertain_host_placement(
    cause: impl Into<String>,
) -> dispatch::run::HostAttemptPlacementFailure {
    dispatch::run::HostAttemptPlacementFailure {
        cause: cause.into(),
        outcome: dispatch::run::HostAttemptPlacementOutcome::MayHaveWritten,
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_legacy_host_open(
    args: &mut dispatch::cli::DispatchArgs,
    workdir: &Path,
    task_scope_dir: &Path,
    prompt_path: &Path,
    task_id: &str,
    host: &str,
    run_id: String,
    attempt_token: &str,
    snapshot: &PromptSnapshot,
    spec: &str,
    effective_receipt: Option<&str>,
    tier_override: Option<dispatch::model_tier::ModelTier>,
    tier_reason: Option<String>,
    one_shot_route: Option<dispatch::cli::OneShotRouteRequest>,
) -> Result<(), ExitCode> {
    let documentation_verified = if args.phase == dispatch::stage::Phase::Audit {
        let text = std::fs::read_to_string(prompt_path).unwrap_or_default();
        let decision = super::converge_check::audit_requirement_for(workdir, &text, task_id);
        if let Some(reason) = audit_open_refusal(task_id, &decision) {
            eprintln!("gal pipeline: AUDIT refused: {reason}");
            return Err(ExitCode::Error);
        }
        if pipeline::task_spec::acceptance_mode(&text, task_id).is_ok_and(|mode| mode.is_some()) {
            false
        } else {
            match super::documentation_verification::verified_task(
                workdir,
                prompt_path,
                &text,
                task_id,
            ) {
                Some(Ok(_)) => true,
                Some(Err(error)) => {
                    eprintln!(
                        "{}",
                        super::documentation_verification::documentation_audit_refusal_line(&error)
                    );
                    return Err(ExitCode::Error);
                }
                None => false,
            }
        }
    } else {
        false
    };
    let recovery = if matches!(
        args.phase,
        dispatch::stage::Phase::Test | dispatch::stage::Phase::Audit
    ) {
        let prompt_text = std::str::from_utf8(&snapshot.bytes).map_err(|error| {
            eprintln!("gal pipeline: cannot read recovery task contract: {error}");
            ExitCode::Usage
        })?;
        super::implementation_recovery::read_recovery(workdir, prompt_path, prompt_text, task_id)
            .map_err(|error| {
                eprintln!("gal pipeline: implementation recovery evidence invalid: {error}");
                ExitCode::Usage
            })?
    } else {
        None
    };
    let AcceptedEvidence {
        implement,
        test,
        failures,
        prior_standard_failure,
    } = match accepted_pipeline_evidence(
        task_scope_dir,
        &run_id,
        task_id,
        args.phase,
        documentation_verified,
        recovery.as_ref(),
    ) {
        Ok(evidence) => evidence,
        Err(error) => {
            eprintln!("gal pipeline: cannot select accepted model prerequisites: {error}");
            return Err(ExitCode::Usage);
        }
    };
    let signals = dispatch::model_tier::TaskSignals {
        phase: args.phase,
        prior_failed_attempts: failures,
        implement,
        test,
    };
    let task_scope = task_scope_dir.to_path_buf();
    // The attempt ID doubles as the native subagent name. Codex accepts only lowercase
    // letters, digits, and underscores there, so the ID uses no other character.
    let attempt_id = format!(
        "host_{}",
        attempt_token
            .to_ascii_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    );
    let mut state = dispatch::host_attempt_state::HostAttemptState {
        attempt_id: attempt_id.clone(),
        worktree: workdir.to_path_buf(),
        prompt: prompt_path.to_path_buf(),
        task: task_id.to_string(),
        phase: args.phase.as_str().to_string(),
        profile: "legacy_interactive".into(),
        run_id,
        host: host.to_string(),
        mode: "host-subagent".into(),
        spec_path: task_scope
            .join("host-attempts")
            .join(format!("{attempt_id}.spec.md")),
        spec_sha256: format!("{:x}", Sha256::digest(spec.as_bytes())),
        receipt_path: effective_receipt.map(|p| {
            let p = PathBuf::from(p);
            if p.is_absolute() {
                p
            } else {
                workdir.join(p)
            }
        }),
        log_path: task_scope
            .join("host-attempts")
            .join(format!("{attempt_id}.log.md")),
        snapshot_path: snapshot.backup.clone(),
        // Host session verification requires millisecond precision.
        started_at: gal_foundation::time::now_timestamp().replace('Z', ".000Z"),
        model: String::new(),
        effort: None,
        tier: None,
        tier_source: None,
        override_reason: None,
        policy_applied: false,
        model_source: "default".into(),
        route_digest: None,
        prerequisite_refs: Vec::new(),
        failure_history: Vec::new(),
        observed_model: None,
        observed_effort: None,
        prompt_sha256: Some(snapshot.digest.clone()),
        receipt_sha256: None,
        log_sha256: None,
        snapshot_sha256: Some(snapshot.digest.clone()),
        worktree_status_sha256: None,
        worktree_diff_sha256: None,
        receipt_format: Some(AUDIT_RECEIPT_FORMAT),
    };
    let coordinator_path = task_scope_dir.parent().unwrap().join("coordinator.json");
    if coordinator_path.is_file() {
        let bytes = std::fs::read(&coordinator_path).map_err(|_| ExitCode::Error)?;
        let coordinator: pipeline::coordinator::CoordinatorState =
            serde_json::from_slice(&bytes).map_err(|_| ExitCode::Error)?;
        if coordinator.profile != pipeline::coordinator::ContinuationProfile::CodexStopV1
            || coordinator.pinned_mode.as_deref() != Some("host-subagent")
            || coordinator.pinned_host.as_deref() != Some(host)
            || coordinator.task_id != task_id
            || coordinator.phase != args.phase.as_str()
            || coordinator.has_pending_host_checkpoint()
        {
            eprintln!(
                "gal pipeline: guarded host open custody mismatch: profile={:?}, mode={:?}, host={:?}, task={}, phase={}",
                coordinator.profile,
                coordinator.pinned_mode,
                coordinator.pinned_host,
                coordinator.task_id,
                coordinator.phase
            );
            return Err(ExitCode::Error);
        }
        let active = coordinator.active_attempt.as_ref().ok_or_else(|| {
            eprintln!("gal pipeline: guarded host open has no active attempt");
            ExitCode::Error
        })?;
        state.attempt_id = active.attempt_id.clone();
        state.profile = "codex_stop_v1".into();
        state.spec_path = task_scope
            .join("host-attempts")
            .join(format!("{}.spec.md", state.attempt_id));
        state.log_path = task_scope
            .join("host-attempts")
            .join(format!("{}.log.md", state.attempt_id));
    }
    args.pinned_mode = Some(dispatch::stage::DispatchMode::HostSubagent);
    args.pinned_host = Some(host.to_string());
    let mut options = dispatch::cli::HostAttemptOpenOptions {
        state: Some(state),
        prompt_snapshot: Some(snapshot.bytes.clone()),
        task_scope_dir: Some(task_scope),
        tier_override,
        override_reason: tier_reason.clone(),
        task_signals: Some(signals.clone()),
        prior_standard_failure,
        ..Default::default()
    };
    if let Some(request) = one_shot_route {
        let decision = dispatch::model_tier::compute_tier(&signals)
            .and_then(|decision| {
                dispatch::model_tier::apply_override(
                    decision,
                    args.phase,
                    tier_override,
                    tier_reason.as_deref(),
                )
            })
            .map_err(|_| ExitCode::Usage)?;
        let model = dispatch::model_tier::HostModelMap::load_default()
            .and_then(|map| map.resolve(host, decision.tier))
            .map_err(|_| ExitCode::Usage)?;
        options = options.with_one_shot_route(
            request,
            dispatch::cli::HostRouteCapability {
                host: host.to_owned(),
                model: Some(model.model),
                effort: model.effort,
                supports_model_selection: true,
                supports_effort_selection: true,
            },
        );
    }
    args.host_attempt = Some(options);
    Ok(())
}

/// Captures the usage and the account quota of one pipeline attempt into its run's usage store.
///
/// The run identity comes from the preflight pin. When no pin is readable, the capture is
/// skipped and the reason is printed, so no conversation or run is chosen automatically.
/// The quota of the return is stored for the attempt, and its reference or reason is printed.
/// A capture failure is printed on stderr and never changes the attempt outcome.
fn capture_pipeline_usage(
    workdir: &Path,
    prompt_path: Option<&Path>,
    attempt_id: &str,
    log_path: Option<&Path>,
    quota: Option<&DispatchQuota>,
) {
    let Some(prompt_path) = prompt_path else {
        return;
    };
    let Some(plan_id) = plan_slug_from_path(prompt_path) else {
        eprintln!(
            "gal pipeline: usage not captured for attempt {attempt_id}: no plan id in the prompt path"
        );
        return;
    };
    let run_id = match read_preflight_pin(workdir, prompt_path) {
        Ok(pin) => pin.run_id,
        Err(_) => {
            eprintln!(
                "gal pipeline: usage not captured for attempt {attempt_id}: no preflight run identity"
            );
            return;
        }
    };
    capture_run_usage(workdir, &run_id, &plan_id, attempt_id, log_path, quota);
}

/// Plan scope of an attempt that has no preflight pin. No plan is named.
const STANDALONE_PLAN_SCOPE: &str = "standalone";

fn expected_dispatch_route(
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
struct SelectedIdentity {
    run_id: String,
    plan_id: String,
}

type ExpectedLaunch = (
    dispatch::run::DispatchOutcome,
    Option<dispatch::routing::RouteEntry>,
    Option<SelectedIdentity>,
);

/// Outcome of an attempt that was refused before launch.
fn refused_before_launch(reason: &str) -> dispatch::run::DispatchOutcome {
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
struct FrozenRouteFile(PathBuf);

impl Drop for FrozenRouteFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Route decision taken once, before publication. The launch uses this value and never
/// reads the configuration again.
enum FrozenDecision {
    Provider {
        route: super::usage_capture::ProviderRoute,
        entry: Option<dispatch::routing::RouteEntry>,
        one_shot: bool,
    },
    Text,
}

fn route_sha256(entry: &dispatch::routing::RouteEntry) -> String {
    let mut canonical = b"{\"kind\":\"routed\",\"route\":".to_vec();
    canonical.extend(serde_json::to_vec(entry).unwrap_or_default());
    canonical.push(b'}');
    format!("sha256:{:x}", Sha256::digest(canonical))
}

/// Digest of the host route a host attempt was opened with, in the same canonical form
/// the routed digest uses.
fn host_route_sha256(route: &serde_json::Value) -> String {
    let mut canonical = b"{\"kind\":\"host-subagent\",\"route\":".to_vec();
    canonical.extend(serde_json::to_vec(route).unwrap_or_default());
    canonical.push(b'}');
    format!("sha256:{:x}", Sha256::digest(canonical))
}

/// Resolves the route and mode of one required attempt the way the dispatch library
/// will, so the published value and the launched value are the same.
fn freeze_route(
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
                route: super::usage_capture::ProviderRoute {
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
                route: super::usage_capture::ProviderRoute {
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
fn write_frozen_route(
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
    static AFTER_REQUIRED_PUBLICATION_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Chain key, run and facts of one required attempt.
pub(super) struct RequiredScope {
    pub(super) key: super::usage_capture::ChainKey,
    pub(super) facts: super::usage_capture::ChainFacts,
    pub(super) workdir: PathBuf,
}

/// Canonical identity of the plan an attempt belongs to, and the run its required
/// evidence is recorded under. An unpinned plan uses its fixed namespace. A readable pin
/// uses the pinned run after its binding is published. An unreadable pin, or no pin
/// beside existing custody, stops.
pub(super) fn required_scope(
    custody: &super::pipeline_driver::OperationCustody,
    workdir: &Path,
    prompt: &Path,
    scope_kind: &str,
    scope_id: &str,
    phase: &str,
) -> Result<RequiredScope, String> {
    let canonical_workdir = std::fs::canonicalize(workdir).map_err(|error| error.to_string())?;
    let worktree = super::pipeline_execution::resolve_worktree_root(&canonical_workdir);
    let prompt_path = if prompt.is_absolute() {
        prompt.to_path_buf()
    } else {
        worktree.join(prompt)
    };
    let prompt_path = std::fs::canonicalize(&prompt_path).map_err(|error| error.to_string())?;
    let plan_scope = resolve_scope(&prompt_path)?;
    let common_dir = super::usage::git_common_dir_in(&worktree).map_err(|e| e.to_string())?;
    let worktree_text = super::usage_capture::evidence_path_text(&worktree);
    let prompt_text = super::usage_capture::evidence_path_text(&prompt_path);
    let mut key = super::usage_capture::ChainKey {
        common_dir,
        worktree: worktree_text,
        prompt: prompt_text,
        plan_scope: plan_scope.clone(),
        run_id: String::new(),
        scope_kind: scope_kind.into(),
        scope_id: scope_id.into(),
        phase: phase.into(),
    };
    let fixed = super::usage_capture::fixed_chain_run(&key);
    let coordinator = worktree
        .join(".dev/pipeline")
        .join(&plan_scope)
        .join("coordinator.json");
    let profile = std::fs::read(&coordinator)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("profile")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| "legacy".into());
    match read_preflight_pin(&worktree, &prompt_path) {
        Ok(pin) => {
            key.run_id = fixed.clone();
            super::usage_capture::publish_pin_binding(custody, &key, &worktree, &pin.run_id)?;
            key.run_id = pin.run_id;
        }
        Err(super::pipeline_preflight::PinError::Missing) => {
            let store = pipeline::report::EvidenceStore::open(&key.common_dir)
                .map_err(|error| error.to_string())?;
            if !super::usage_capture::read_pin_bindings(
                &store,
                &fixed,
                &key.worktree,
                &key.prompt,
                &key.plan_scope,
            )?
            .is_empty()
            {
                return Err("preflight pin is absent beside an existing run binding".into());
            }
            key.run_id = fixed;
        }
        Err(super::pipeline_preflight::PinError::Unparseable) => {
            return Err("preflight pin is unreadable".into());
        }
    }
    let prompt_bytes = std::fs::read(&prompt_path).map_err(|error| error.to_string())?;
    let commit = git_capture_in(&worktree, &["rev-parse", "HEAD"]);
    Ok(RequiredScope {
        key,
        facts: super::usage_capture::ChainFacts {
            prompt_sha256: format!("{:x}", Sha256::digest(&prompt_bytes)),
            commit,
            profile,
        },
        workdir: worktree,
    })
}

fn result_section(phase: &str) -> &'static str {
    super::usage_capture::text_result_section(phase)
}

fn text_disposition(scope: &RequiredScope) -> super::usage_capture::NonModelDisposition {
    super::usage_capture::NonModelDisposition::Text {
        authority_sha256: super::usage_capture::text_authority_sha256(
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
fn run_expected_dispatch(
    args: &dispatch::cli::DispatchArgs,
    spec: &str,
    context: Option<&AttemptContext>,
    prompt: Option<&Path>,
    attempt_id: &str,
    custody: Option<&super::pipeline_driver::OperationCustody>,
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
            owned_custody =
                match super::pipeline_driver::OperationCustody::acquire(&args.workdir, &scope) {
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
            if let Err(error) = super::usage_capture::publish_non_model_disposition(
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
            let published = super::usage_capture::ProviderRoute {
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
            if let Err(error) = super::usage_capture::publish_provider_attempt(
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
fn run_expected_dispatch_v1_launch(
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

fn run_expected_dispatch_v1(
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
    if let Ok(common_dir) = super::usage::git_common_dir_in(&args.workdir) {
        if let Err(error) = super::usage_capture::expect_attempt(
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

fn capture_dispatch_usage(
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
        .and_then(super::usage_capture::read_host_attempt);
    let attempt_id = published_host
        .as_ref()
        .map_or(attempt_id, |state| state.attempt_id.as_str());
    let (run_id, plan_id) = match selected {
        Some(selected) => (selected.run_id.clone(), selected.plan_id.clone()),
        None => attempt_run_scope(&args.workdir, prompt, attempt_id),
    };
    let common_dir = match super::usage::git_common_dir_in(&args.workdir) {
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
    let mut attribution = super::usage_capture::AttemptAttribution {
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
    if let Err(error) = super::usage_capture::capture_native(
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

fn attempt_run_scope(workdir: &Path, prompt: Option<&Path>, attempt_id: &str) -> (String, String) {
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

/// Captures the usage and quota of one attempt on a path that may have no preflight pin.
///
/// A preflight pin for the prompt names the run, and the attempt is captured as a pipeline attempt.
/// Without a pin, which includes a `None` prompt, the attempt is captured under its standalone run.
/// That run id is printed on stderr so `gal usage report --run` can read the rows. A capture failure
/// is printed and never changes the caller's exit code or receipts.
pub(crate) fn capture_attempt_usage(
    workdir: &Path,
    prompt_path: Option<&Path>,
    attempt_id: &str,
    log_path: Option<&Path>,
    quota: Option<&DispatchQuota>,
) {
    let pinned = prompt_path.is_some_and(|prompt| read_preflight_pin(workdir, prompt).is_ok());
    if pinned {
        capture_pipeline_usage(workdir, prompt_path, attempt_id, log_path, quota);
        return;
    }
    let run_id = format!("standalone-{attempt_id}");
    eprintln!("gal usage: standalone run {run_id} for attempt {attempt_id}");
    capture_run_usage(
        workdir,
        &run_id,
        STANDALONE_PLAN_SCOPE,
        attempt_id,
        log_path,
        quota,
    );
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
    let common_dir = match super::usage::git_common_dir_in(workdir) {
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
    let session = super::usage::ChildSession {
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
    match super::usage::collect_child_attempt(&common_dir, &session) {
        Ok(added) => eprintln!(
            "gal usage: host session usage for attempt {attempt_id} stored under run {run_id}: {added} new observation(s)"
        ),
        Err(message) => {
            eprintln!("gal usage: usage not collected for attempt {attempt_id}: {message}");
        }
    }
}

/// A token that names one dispatch attempt. It is unique within a process run.
pub(crate) fn new_attempt_token() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}

/// Captures the log of one attempt, and then its quota, into the usage store of `run_id`.
///
/// A `None` quota belongs to an attempt that read no account, so only the log is captured. A
/// failure is printed and never returned.
fn capture_run_usage(
    workdir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    log_path: Option<&Path>,
    quota: Option<&DispatchQuota>,
) {
    let common_dir = match super::usage::git_common_dir_in(workdir) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("gal usage: usage not captured for attempt {attempt_id}: {message}");
            return;
        }
    };
    if let Err(error) = super::usage_capture::capture_logged_attempt(
        &common_dir,
        workdir,
        run_id,
        plan_id,
        attempt_id,
        log_path,
        None,
    ) {
        eprintln!("gal usage: usage capture failed for attempt {attempt_id}: {error}");
    }
    if let Some(quota) = quota {
        capture_attempt_quota(workdir, &common_dir, run_id, plan_id, attempt_id, quota);
    }
}

/// Stores the quota of one pipeline return and prints its reference or its reason.
///
/// A missing worktree or store prints the reason and returns. The attempt outcome is unchanged
/// in every case.
fn capture_attempt_quota(
    workdir: &Path,
    common_dir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    quota: &DispatchQuota,
) {
    let canonical_worktree = match canonical_worktree_text(workdir) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("gal usage: quota not recorded for attempt {attempt_id}: {error}");
            return;
        }
    };
    let identity =
        super::usage_capture::pipeline_run_identity(run_id, &canonical_worktree, plan_id);
    let store = match pipeline::usage::UsageStore::open(common_dir) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("gal usage: quota not recorded for attempt {attempt_id}: {error}");
            return;
        }
    };
    let snapshot = super::usage_capture::capture_quota(&store, &identity, Some(attempt_id), quota);
    eprintln!(
        "gal usage: account quota for attempt {attempt_id}: {}",
        super::usage_capture::quota_text(&snapshot, None)
    );
}

/// The canonical worktree root as text, without the Windows verbatim prefix.
fn canonical_worktree_text(workdir: &Path) -> Result<String, std::io::Error> {
    let resolved = std::fs::canonicalize(workdir)?
        .to_string_lossy()
        .into_owned();
    Ok(resolved
        .strip_prefix(r"\\?\")
        .unwrap_or(&resolved)
        .to_owned())
}

pub(super) fn read_preflight_pin(
    workdir: &Path,
    prompt_path: &Path,
) -> Result<super::pipeline_preflight::PreflightPin, super::pipeline_preflight::PinError> {
    // read_pin resolves the canonical receipt relative to the process cwd. Keep that
    // fast path for the usual invocation and resolve against --workdir when the caller
    // dispatches from another directory.
    if std::env::current_dir().ok().as_deref() == Some(workdir) {
        return super::pipeline_preflight::read_pin(prompt_path);
    }
    let relative = resolve_receipt_path(Some(prompt_path), None, "preflight.receipt.md")
        .map_err(|_| super::pipeline_preflight::PinError::Unparseable)?;
    let receipt = if relative.is_absolute() {
        relative
    } else {
        workdir.join(relative)
    };
    let text = std::fs::read_to_string(receipt).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            super::pipeline_preflight::PinError::Missing
        } else {
            super::pipeline_preflight::PinError::Unparseable
        }
    })?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
    };
    let host = match field("host") {
        Some("none") => None,
        Some(host @ ("claude" | "codex")) => Some(host.to_string()),
        _ => return Err(super::pipeline_preflight::PinError::Unparseable),
    };
    let dispatch_mode = match field("dispatch_mode") {
        Some("routed") => super::pipeline_preflight::DispatchMode::Routed,
        Some("host-subagent") => super::pipeline_preflight::DispatchMode::HostSubagent,
        _ => return Err(super::pipeline_preflight::PinError::Unparseable),
    };
    let run_id = field("run_id")
        .filter(|value| {
            !value.is_empty()
                && value
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
        .ok_or(super::pipeline_preflight::PinError::Unparseable)?
        .to_string();
    if dispatch_mode == super::pipeline_preflight::DispatchMode::HostSubagent && host.is_none() {
        return Err(super::pipeline_preflight::PinError::Unparseable);
    }
    Ok(super::pipeline_preflight::PreflightPin {
        host,
        dispatch_mode,
        run_id,
    })
}

/// Inputs of one plan-level review dispatch, as parsed from `gal pipeline`.
struct FinalizeReviewRequest<'a> {
    input_path: &'a Path,
    input_kind: PipelineInput,
    workdir: &'a Path,
    task_override: Option<&'a str>,
    receipt_override: Option<&'a str>,
    fix_mode: bool,
    host_dispatch: bool,
    close_attempt: Option<&'a str>,
    abandon_attempt: Option<&'a str>,
    host_session: Option<&'a str>,
    one_shot_route: Option<dispatch::cli::RoutedRouteBinding>,
    custody: Option<&'a super::pipeline_driver::OperationCustody>,
}

/// The two files a plan-level review reads and writes, resolved from either input form.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlanPair {
    prompt: PathBuf,
    source: PathBuf,
}

/// Resolve the paired execution prompt and source plan for a prompt or source-plan
/// input. Both files must exist: the review reads the source plan and writes the prompt.
fn resolve_plan_pair(input_path: &Path, kind: PipelineInput) -> Result<PlanPair, String> {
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
fn verify_existing_coordinator_binding(workdir: &Path, scope: &str) -> Result<(), String> {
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
    let worktree = std::fs::canonicalize(super::pipeline_execution::resolve_worktree_root(workdir))
        .map_err(|e| format!("worktree unavailable: {e}"))?;
    let executable = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("executable resolution failed: {e}"))?;
    let expected =
        super::pipeline_driver::coordinator_execution_binding(scope, &worktree, &executable)?;
    if *bound != expected {
        return Err("coordinator execution binding mismatch".to_string());
    }
    Ok(())
}

/// `git -C <workdir> <args>` stdout, trimmed, or `unknown`. The spec's git fields are
/// informational, but they must describe the workdir under review, not the process cwd.
fn git_capture_in(workdir: &Path, args: &[&str]) -> String {
    std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// How the review spec line that names the evidence view starts.
const FINALIZE_EVIDENCE_LINE: &str = "Evidence view: path=";

/// Checks the evidence view of the gate against the current selection, and against the digest of
/// a spec when one is given. Returns the path of the view relative to `workdir` and its digest.
fn check_finalize_evidence_view(
    workdir: &Path,
    prompt: &Path,
    binding: &str,
    expected_sha256: Option<&str>,
) -> Result<(String, String), String> {
    let path = super::finalize_check::review_evidence_view_path(workdir, prompt)?;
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
fn recheck_finalize_evidence_view(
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
fn build_finalize_review_spec(
    pair: &PlanPair,
    workdir: &Path,
    scope: &str,
    receipt_rel: &str,
    require_view: bool,
) -> Result<
    (
        String,
        ResolvedContract,
        super::documentation_verification::FinalizeVerificationSelection,
        Option<super::finalize_check::ReviewClaims>,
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
    let selection =
        super::documentation_verification::select_finalize(workdir, &pair.prompt, &prompt_text)?;
    // An abandoned attempt launches nothing, so it needs no view.
    let evidence_view = if require_view {
        let (path, sha256) =
            check_finalize_evidence_view(workdir, &pair.prompt, &selection.binding(), None)?;
        format!("{FINALIZE_EVIDENCE_LINE}{path} sha256={sha256} Read this view first. It holds the commands, unit results, output and fixed-range diff that the gate recorded, so you do not need to rerun a verification command. Check HEAD, tree and common base against the view and the Selection binding line at the start and at the end of the review, and do not approve when the binding does not match.")
    } else {
        "No evidence view: this attempt is abandoned.".to_string()
    };
    // An abandoned attempt places no review, so it reads no claims table.
    let claims = match selection.head.as_deref().filter(|_| require_view) {
        Some(head) => {
            super::finalize_check::review_claims_load(workdir, &pair.prompt, &prompt_text, head)?
        }
        None => None,
    };
    // The commits of the other plans of the branch. An abandoned attempt places no review.
    let excluded = if require_view {
        super::finalize_scope::review_exclusion(workdir, &pair.prompt, &prompt_text)?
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
        .map(super::finalize_check::ReviewClaims::review_claims_instruction)
        .unwrap_or_default();
    let mut contract_body = command.body.clone();
    let contract_end = "<!-- gal:finalize-review-contract:end -->";
    let range = selection.comparison_range().unwrap_or_else(|| "unavailable: full verification required; establish a fixed base before approving review".into());
    let bound_contract = format!(
        "\n**Verified review selection.** Review HEAD {}. Compare the fixed Git range `{range}`. Confirm HEAD, its tree, and the common base still match this binding at the start and at the end of the review and before approving it. If any of them moves, stop and request reselection and fresh verification. The integration branch tip may move. Finalize checks it when it merges that branch.\n\nSelection binding: {}\n{claims_instruction}{excluded_line}\n{contract_end}",
        selection.head.as_deref().unwrap_or("unknown"), selection.binding()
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

/// The spec that an in-process review reads. It compares every claims row and carries none.
fn finalize_review_in_process_spec(
    spec: &str,
    claims: Option<&super::finalize_check::ReviewClaims>,
) -> String {
    match claims {
        Some(claims) => spec.replacen(
            claims.review_claims_instruction().trim(),
            claims.review_claims_in_process().trim(),
            1,
        ),
        None => spec.to_owned(),
    }
}

/// Place a delivered review into the prompt text. The candidate is rendered in memory,
/// judged by the same evaluator the hygiene check uses with the dispatched
/// independence rule, and returned only when it passes. The prompt file is untouched.
/// With a claims table, the receipt must give every requested row a verdict, and the
/// placed review holds the full claims table.
fn render_validated_finalize_review(
    prompt_bytes: &[u8],
    receipt_bytes: &[u8],
    repo_root: &Path,
    independence: super::finalize_check::ReviewIndependenceRule,
    selected: &[String],
    claims: Option<&super::finalize_check::ReviewClaims>,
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
    let verdict = super::finalize_check::evaluate_finalize_review_for_selection(
        candidate,
        repo_root,
        independence,
        Some(selected),
    );
    if verdict.state != super::finalize_check::CheckState::Pass {
        return Err(format!(
            "finalize review failed {}: {}",
            verdict.name, verdict.summary
        ));
    }
    Ok(rendered)
}

/// `gal pipeline <prompt|source-plan> --phase finalize-review`: dispatch the
/// plan-level Sequence 1 review to the AUDITOR route and place its receipt under
/// `## Review Results`. Exit code `NotWired` with `reason=no-routing` is the only allowed
/// degrade signal. Every other stop exits with an error or usage code, so an invalid
/// route is never mistaken for an absent one.
fn run_finalize_review(req: &FinalizeReviewRequest<'_>) -> ExitCode {
    let phase = FINALIZE_REVIEW_PHASE;
    if req.task_override.is_some() {
        eprintln!("gal pipeline: --phase finalize-review is plan-level and takes no --task");
        return ExitCode::Usage;
    }
    if req.fix_mode {
        eprintln!("gal pipeline: --fix does not apply to --phase finalize-review");
        return ExitCode::Usage;
    }
    if req.receipt_override.is_some() {
        eprintln!(
            "gal pipeline: --phase finalize-review writes its designated receipt only and takes no --receipt"
        );
        return ExitCode::Usage;
    }
    if req.input_kind == PipelineInput::RawSpec {
        eprintln!(
            "gal pipeline: --phase finalize-review takes an execution prompt or its paired source plan, not a raw spec"
        );
        return ExitCode::Usage;
    }
    let workdir = req.workdir;
    let pair = match resolve_plan_pair(req.input_path, req.input_kind) {
        Ok(pair) => pair,
        Err(message) => {
            eprintln!("gal pipeline: {message}");
            return ExitCode::Error;
        }
    };
    let scope = match resolve_scope(&pair.prompt) {
        Ok(scope) => scope,
        Err(message) => {
            eprintln!("gal pipeline: {message}");
            return ExitCode::Error;
        }
    };
    let owned_custody = match acquire_pipeline_entry_custody(workdir, &pair.prompt, req.custody) {
        Ok(token) => token,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return ExitCode::Error;
        }
    };
    let effective_custody = req.custody.or(owned_custody.as_ref());
    if let Err(message) = verify_existing_coordinator_binding(workdir, &scope) {
        eprintln!("gal pipeline: finalize-review stops before launch: {message}");
        return ExitCode::Error;
    }
    let receipt_rel = match resolve_receipt_path(
        Some(&pair.prompt),
        Some(phase),
        "finalize-review.receipt.md",
    ) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("gal pipeline: {message}");
            return ExitCode::Error;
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
            return ExitCode::Error;
        }
    };

    let attempt_token = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let selected_route = dispatch::routing::load_selected_route_default("AUDITOR");
    if req.abandon_attempt.is_some()
        && !matches!(selected_route, dispatch::routing::SelectedRoute::Absent)
    {
        eprintln!("gal pipeline: --abandon requires the legacy host route");
        return ExitCode::Usage;
    }
    if matches!(selected_route, dispatch::routing::SelectedRoute::Absent) {
        let pin = read_preflight_pin(workdir, &pair.prompt)
            .ok()
            .filter(|pin| {
                pin.dispatch_mode == super::pipeline_preflight::DispatchMode::HostSubagent
                    && pin.host.is_some()
            });
        let Some(pin) = pin else {
            if let Some(custody) = effective_custody {
                let published = required_scope(
                    custody,
                    workdir,
                    &pair.prompt,
                    "lifecycle",
                    FINALIZE_REVIEW_PHASE,
                    phase,
                )
                .and_then(|scope| {
                    super::usage_capture::publish_non_model_disposition(
                        custody,
                        &scope.key,
                        &scope.facts,
                        &scope.workdir,
                        &attempt_token,
                        &text_disposition(&scope),
                    )
                });
                if let Err(error) = published {
                    eprintln!("gal pipeline: no-routing disposition not published: {error}");
                    return ExitCode::Error;
                }
            }
            eprintln!(
                "gal pipeline: finalize-review reason=no-routing: the AUDITOR route is absent, so Sequence 1 may run in-process as DEGRADED_SAME_RUNTIME"
            );
            println!(
                "FINALIZE_REVIEW_INPUT:\n{}",
                finalize_review_in_process_spec(&spec, claims.as_ref())
            );
            return ExitCode::NotWired;
        };
        let host = pin.host.as_deref().expect("filtered host pin");
        let task_scope_dir = workdir.join(".dev/pipeline").join(&scope).join(phase);
        if let Some(attempt_id) = req.abandon_attempt {
            let coordinator = workdir
                .join(".dev/pipeline")
                .join(&scope)
                .join("coordinator.json");
            if coordinator.exists() {
                eprintln!(
                    "gal pipeline: legacy abandon cannot consume coordinator-owned host attempts"
                );
                return ExitCode::Error;
            }
            return match dispatch::run::abandon_host_attempt(
                workdir,
                &task_scope_dir,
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
            };
        }
        if let Some(attempt_id) = req.close_attempt {
            if workdir
                .join(".dev/pipeline")
                .join(&scope)
                .join("coordinator.json")
                .exists()
            {
                eprintln!(
                    "gal pipeline: legacy close cannot consume coordinator-owned host attempts"
                );
                return ExitCode::Error;
            }
            let mut placement =
                |bytes: &[u8]| -> Result<(), dispatch::run::HostAttemptPlacementFailure> {
                    let path = dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
                        &task_scope_dir,
                        attempt_id,
                    )
                    .map_err(|error| rejected_host_placement(error.to_string()))?;
                    let state =
                        dispatch::host_attempt_state::HostAttemptState::load(&path, attempt_id)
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
                        Some(head) => super::finalize_check::review_claims_load(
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
                        super::finalize_check::ReviewIndependenceRule::MustBeHostSubagent,
                        &selection.documentation_commands,
                        claims.as_ref(),
                    )
                    .map_err(rejected_host_placement)?;
                    super::finalize_check::publish_review_approval(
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
            return close_legacy_host_attempt(
                workdir,
                &task_scope_dir,
                phase,
                phase,
                host,
                req.host_session.unwrap_or(""),
                attempt_id,
                &mut placement,
            );
        }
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
            &task_scope_dir,
            &pair.prompt,
            phase,
            host,
            pin.run_id,
            &attempt_token,
            &snapshot,
            &spec,
            receipt_file.to_str(),
            None,
            None,
            None,
        ) {
            return code;
        }
        let (outcome, route, selected) = run_expected_dispatch(
            &args,
            &spec,
            None,
            Some(&pair.prompt),
            &attempt_token,
            effective_custody,
        );
        capture_dispatch_usage(
            &args,
            None,
            route.as_ref(),
            Some(&pair.prompt),
            &attempt_token,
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
        return ExitCode::Error;
    }
    let mut prompt_lease = PipelinePromptLease(None);
    prompt_lease.0 = match dispatch::dispatch::acquire_prompt_writer_lease(
        workdir,
        &pair.prompt,
        Some(&receipt_file),
        &attempt_token,
    ) {
        Ok(lease) => Some(lease),
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return ExitCode::Error;
        }
    };
    let Some(prompt_snapshot) = snapshot_prompt(workdir, &pair.prompt, phase, phase) else {
        eprintln!(
            "gal pipeline: execution prompt snapshot is unavailable for '{}'; refusing to start a review that cannot be placed",
            pair.prompt.display()
        );
        return ExitCode::Error;
    };

    let raw_args = vec![
        "--phase".to_string(),
        phase.to_string(),
        "--task".to_string(),
        phase.to_string(),
        "--workdir".to_string(),
        workdir.display().to_string(),
        "--receipt".to_string(),
        receipt_file.display().to_string(),
    ];
    let mut args = match dispatch::cli::parse_args(&raw_args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("gal pipeline: {e}");
            return ExitCode::Usage;
        }
    };
    args.log_dir_override = match resolve_log_dir_override(workdir, Some(&pair.prompt), Some(phase))
    {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal pipeline: {error}");
            return ExitCode::Error;
        }
    };
    if let Some(dir) = &args.log_dir_override {
        let _ = std::fs::create_dir_all(dir);
    }
    args.contract_provenance = Some(ContractProvenance {
        path: command.path,
        source: command.source,
    });
    let attempt_context = AttemptContext {
        attempt_token: Some(attempt_token.clone()),
        canonical_prompt: Some(pair.prompt.clone()),
        ..AttemptContext::default()
    };
    let attempt_context = req
        .one_shot_route
        .clone()
        .map(|binding| attempt_context.clone().with_routed_binding(binding))
        .unwrap_or(attempt_context);

    let (outcome, route, selected) = run_expected_dispatch(
        &args,
        &spec,
        Some(&attempt_context),
        Some(&pair.prompt),
        &attempt_token,
        effective_custody,
    );
    capture_dispatch_usage(
        &args,
        Some(&attempt_context),
        route.as_ref(),
        Some(&pair.prompt),
        &attempt_token,
        &outcome,
        selected.as_ref(),
    );
    #[cfg(test)]
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    // A run that never started a provider left nothing to clean up, so its lease is
    // released on return. Any other run without confirmed cleanup keeps the lease.
    let provider_never_started = outcome.evidence.provider_started == Some(false);
    if !provider_never_started
        && !matches!(
            outcome.evidence.cleanup,
            dispatch::dispatch::CleanupDisposition::Confirmed
        )
    {
        if let Some(lease) = prompt_lease.0.as_mut() {
            lease.retain();
        }
    }

    let log_dispatch_event = |kind: &str, level: pipeline::loop_log::LoopLevel, msg: String| {
        let event = pipeline::loop_log::LoopEvent {
            time: gal_foundation::time::now_timestamp(),
            task: phase.to_string(),
            phase: phase.to_string(),
            role: args.phase.role().to_string(),
            kind: kind.to_string(),
            level,
            msg,
            log_ptr: outcome.log_path.as_ref().map(|p| p.display().to_string()),
        };
        let dir = workdir
            .join(".dev")
            .join("pipeline")
            .join(gal_foundation::time::utc_date_compact());
        let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
    };
    if let Some(state) = &outcome.terminal_state {
        let state_str = state.as_str();
        let (kind, level) = pipeline::loop_log::classify_dispatch(state_str);
        log_dispatch_event(
            kind,
            level,
            format!("dispatch {state_str} (exit {})", outcome.exit_code),
        );
    }
    let fail = |msg: String| -> ExitCode {
        log_semantic_failure(
            workdir,
            phase,
            phase,
            args.phase.role(),
            &msg,
            outcome.log_path.as_ref(),
        );
        eprintln!("gal pipeline: finalize-review stops: {msg}");
        ExitCode::Error
    };

    // Only an absent route may degrade. Every other degrade reason, including an
    // invalid route and an unavailable executor, stops the review.
    if outcome.exit_code == 2 {
        let reason = outcome.reason.as_deref().unwrap_or("unknown");
        if reason == "no-routing" {
            eprintln!(
                "gal pipeline: finalize-review reason=no-routing: the AUDITOR route is absent, so Sequence 1 may run in-process as DEGRADED_SAME_RUNTIME"
            );
            println!(
                "FINALIZE_REVIEW_INPUT:\n{}",
                finalize_review_in_process_spec(&spec, claims.as_ref())
            );
            return ExitCode::NotWired;
        }
        return fail(format!(
            "dispatch did not start the review (reason={reason}); there is no same-runtime fallback"
        ));
    }
    let completed = outcome
        .terminal_state
        .as_ref()
        .is_some_and(|state| state.as_str() == "completed");
    if outcome.exit_code != 0 || !completed {
        let state = outcome
            .terminal_state
            .as_ref()
            .map_or("none", |state| state.as_str());
        return fail(format!(
            "dispatch ended in state '{state}' with exit {}",
            outcome.exit_code
        ));
    }

    // A completed attempt must carry its own evidence. Anything missing blocks
    // writeback, because a prompt edit made without it cannot be told from a forgery.
    if !matches!(
        outcome.evidence.cleanup,
        dispatch::dispatch::CleanupDisposition::Confirmed
    ) {
        return fail("attempt cleanup was not confirmed".to_string());
    }
    if outcome.evidence.attempt_id.as_deref() != Some(attempt_token.as_str()) {
        return fail("attempt identity evidence does not match this dispatch".to_string());
    }
    if outcome
        .evidence
        .provider_session
        .as_ref()
        .is_none_or(|session| session.session_id.trim().is_empty())
    {
        return fail("provider session evidence is missing".to_string());
    }
    let expected_log_dir = args
        .log_dir_override
        .as_ref()
        .and_then(|dir| std::fs::canonicalize(dir).ok());
    let actual_log_dir = outcome
        .log_path
        .as_ref()
        .and_then(|path| path.parent())
        .and_then(|dir| std::fs::canonicalize(dir).ok());
    if expected_log_dir.is_none() || expected_log_dir != actual_log_dir {
        return fail("attempt log is missing or outside the finalize-review scope".to_string());
    }

    let prompt_after = match std::fs::read(&pair.prompt) {
        Ok(bytes) => bytes,
        Err(e) => return fail(format!("execution prompt cannot be re-read: {e}")),
    };
    let current_selection = std::str::from_utf8(&prompt_after).ok().and_then(|text| {
        super::documentation_verification::select_finalize(workdir, &pair.prompt, text).ok()
    });
    if current_selection.as_ref() != Some(&selection) {
        return fail("review selection changed; reselect and re-verify before placement".into());
    }
    if let Err(message) =
        recheck_finalize_evidence_view(workdir, &pair.prompt, &selection.binding(), &spec)
    {
        return fail(message);
    }
    if let Some(msg) = prompt_mutation_msg(&prompt_snapshot, &prompt_after) {
        log_dispatch_event(
            "prompt-mutated",
            pipeline::loop_log::LoopLevel::Error,
            msg.clone(),
        );
        return fail(msg);
    }
    let Some(receipt_snapshot) = outcome.evidence.receipt_snapshot.as_ref() else {
        return fail(format!(
            "dispatch did not produce an integrity-checked receipt snapshot for '{}'",
            receipt_file.display()
        ));
    };
    let receipt_bytes = match attempt_receipt_bytes(receipt_snapshot, &receipt_file) {
        Ok(bytes) => bytes,
        Err(msg) => {
            // Keep the prompt lease so a later attempt cannot turn stale evidence
            // into a successful placement.
            if let Some(lease) = prompt_lease.0.as_mut() {
                lease.retain();
            }
            return fail(msg);
        }
    };
    let rendered = match render_validated_finalize_review(
        &prompt_snapshot.bytes,
        receipt_bytes,
        workdir,
        super::finalize_check::ReviewIndependenceRule::MustBeFull,
        &selection.documentation_commands,
        claims.as_ref(),
    ) {
        Ok(rendered) => rendered,
        Err(msg) => return fail(msg),
    };
    if let Err(e) = super::finalize_check::publish_review_approval(
        workdir,
        &pair.prompt,
        &selection.binding(),
        receipt_bytes,
        &String::from_utf8_lossy(&rendered),
    ) {
        return fail(format!("failed to record the review approval: {e}"));
    }
    if let Err(e) = atomic_prompt_write(&pair.prompt, &rendered) {
        return fail(format!(
            "failed to atomically write prompt file '{}': {e}",
            pair.prompt.display()
        ));
    }
    // The ledger moves after the prompt holds the table that it points to.
    if let Some(claims) = &claims {
        if let Err(e) = claims.review_claims_record(&String::from_utf8_lossy(&rendered)) {
            return fail(format!(
                "failed to record the review in the round ledger: {e}"
            ));
        }
    }

    if let Some(lease) = prompt_lease.0.as_mut() {
        if let Err(error) = lease.release_confirmed() {
            eprintln!("gal pipeline: prompt lease cleanup remains unconfirmed: {error}");
            return ExitCode::Error;
        }
    }
    println!(
        "gal pipeline: finalize-review placed '{}' in '{}' (independence: {}); finalize interprets the verdict",
        receipt_text,
        pair.prompt.display(),
        super::finalize_check::DISPATCHED_REVIEW_INDEPENDENCE
    );
    ExitCode::Success
}

/// The execution prompt as it stood immediately before `run_dispatch`: its
/// digest, plus the backup copy holding those exact bytes. A snapshot failure
/// must never block the dispatch it observes, so every fallible step degrades
/// to `None` rather than propagating.
struct PromptSnapshot {
    digest: String,
    backup: PathBuf,
    bytes: Vec<u8>,
}

/// Capture the prompt's pre-dispatch bytes under the gitignored
/// `.dev/pipeline/<slug>/<task>/` so a change made during the dispatch stays
/// recoverable. `None` when the prompt cannot be read or the copy cannot be
/// written — detection is best-effort and never fails the run.
fn snapshot_prompt(
    workdir: &Path,
    prompt_path: &Path,
    task_id: &str,
    phase: &str,
) -> Option<PromptSnapshot> {
    let snapshot = capture_prompt_snapshot(workdir, prompt_path, task_id, phase)?;
    if let Some(parent) = snapshot.backup.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    std::fs::write(&snapshot.backup, &snapshot.bytes).ok()?;
    Some(snapshot)
}

fn capture_prompt_snapshot(
    workdir: &Path,
    prompt_path: &Path,
    task_id: &str,
    phase: &str,
) -> Option<PromptSnapshot> {
    let bytes = std::fs::read(prompt_path).ok()?;
    let backup = workdir.join(
        resolve_receipt_path(
            Some(prompt_path),
            Some(task_id),
            format!("{task_id}-{phase}.prompt.bak"),
        )
        .ok()?,
    );
    Some(PromptSnapshot {
        digest: format!("{:x}", Sha256::digest(&bytes)),
        backup,
        bytes,
    })
}

struct PipelinePromptLease(Option<PromptWriterLease>);

impl Drop for PipelinePromptLease {
    fn drop(&mut self) {
        if let Some(lease) = self.0.as_mut() {
            if let Err(error) = lease.release_confirmed() {
                eprintln!("gal pipeline: prompt lease cleanup remains unconfirmed: {error}");
            }
        }
    }
}

/// Resolve the exact receipt bytes captured and integrity-checked by dispatch.
/// The path comparison is retained as an on-disk identity check, while the
/// returned payload always comes from the immutable attempt evidence.
fn attempt_receipt_bytes<'a>(
    snapshot: &'a dispatch::dispatch::ReceiptSnapshot,
    resolved_path: &Path,
) -> Result<&'a [u8], String> {
    let paths_match = match (
        std::fs::canonicalize(&snapshot.path),
        std::fs::canonicalize(resolved_path),
    ) {
        (Ok(snapshot), Ok(resolved)) => snapshot == resolved,
        _ => false,
    };
    if !paths_match {
        return Err(format!(
            "dispatch receipt snapshot path '{}' does not match resolved receipt '{}'",
            snapshot.path.display(),
            resolved_path.display()
        ));
    }
    let on_disk = std::fs::read(resolved_path).map_err(|error| {
        format!(
            "dispatch receipt '{}' cannot be revalidated before writeback: {error}",
            resolved_path.display()
        )
    })?;
    let on_disk_sha256 = format!("{:x}", Sha256::digest(&on_disk));
    if on_disk != snapshot.bytes || on_disk_sha256 != snapshot.sha256 {
        return Err(format!(
            "dispatch receipt '{}' changed after attempt evidence was captured",
            resolved_path.display()
        ));
    }
    Ok(&snapshot.bytes)
}

/// `Some(msg)` when the prompt changed between the snapshot and `after_bytes`.
/// Pure, so the mutation case is testable without running a dispatch.
fn prompt_mutation_msg(snap: &PromptSnapshot, after_bytes: &[u8]) -> Option<String> {
    let after = format!("{:x}", Sha256::digest(after_bytes));
    (after != snap.digest).then(|| {
        format!(
            "execution prompt changed during dispatch: {} -> {after}; pre-dispatch copy: {}",
            snap.digest,
            snap.backup.display()
        )
    })
}

fn atomic_prompt_write(prompt_path: &Path, rendered: &[u8]) -> std::io::Result<()> {
    let mut temp_name = prompt_path.as_os_str().to_os_string();
    temp_name.push(".tmp");
    let temp_path = PathBuf::from(temp_name);

    if let Err(error) = std::fs::write(&temp_path, rendered) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }

    if let Err(error) = std::fs::rename(&temp_path, prompt_path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }

    Ok(())
}

fn log_semantic_failure(
    workdir: &Path,
    task_id: &str,
    phase: &str,
    role: &str,
    err_msg: &str,
    log_ptr: Option<&PathBuf>,
) {
    let now = gal_foundation::time::now_timestamp();
    let event = pipeline::loop_log::LoopEvent {
        time: now,
        task: task_id.to_string(),
        phase: phase.to_string(),
        role: role.to_string(),
        kind: "failure".to_string(),
        level: pipeline::loop_log::LoopLevel::Error,
        msg: format!("phase-writeback semantic failure: {err_msg}"),
        log_ptr: log_ptr.map(|p| p.display().to_string()),
    };
    let dir = workdir
        .join(".dev")
        .join("pipeline")
        .join(gal_foundation::time::utc_date_compact());
    let _ = pipeline::loop_log::append_event(&dir, "loop-log", &event);
}

/// `gal pipeline-log append --task <t> --phase <p> --kind <k> --level <l> --msg <m>`
/// — pipeline-internal: append one structured loop-log event. This is the
/// in-process append path the orchestrator uses for `gal pipeline` degraded
/// phases (the Rust dispatch path appends directly via `cmd_pipeline`). Writes to
/// `<cwd>/.dev/pipeline/<yyyymmdd>/loop-log.ndjson`. Not a public `/gal` command.
pub fn cmd_pipeline_log(args: &[String]) -> ExitCode {
    if args.get(1).map(String::as_str) != Some("append") {
        eprintln!(
            "gal pipeline-log: usage: gal pipeline-log append --task <t> --phase <p> --kind <k> --level <l> --msg <m>"
        );
        return ExitCode::Usage;
    }
    let mut task = String::new();
    let mut phase = String::new();
    let mut role = String::new();
    let mut kind = String::new();
    let mut level = String::from("error");
    let mut msg = String::new();
    let mut log_ptr: Option<String> = None;
    let mut i = 2usize;
    while i < args.len() {
        let val = args.get(i + 1).cloned();
        match args[i].as_str() {
            "--task" => task = val.unwrap_or_default(),
            "--phase" => phase = val.unwrap_or_default(),
            "--role" => role = val.unwrap_or_default(),
            "--kind" => kind = val.unwrap_or_default(),
            "--level" => level = val.unwrap_or_default(),
            "--msg" => msg = val.unwrap_or_default(),
            "--log-ptr" => log_ptr = val,
            other => {
                eprintln!("gal pipeline-log: unknown argument '{other}'");
                return ExitCode::Usage;
            }
        }
        i += 2;
    }
    let level = match level.to_ascii_lowercase().as_str() {
        "info" => pipeline::loop_log::LoopLevel::Info,
        "warning" | "warn" => pipeline::loop_log::LoopLevel::Warning,
        _ => pipeline::loop_log::LoopLevel::Error,
    };
    let now = gal_foundation::time::now_timestamp();
    let event = pipeline::loop_log::LoopEvent {
        time: now,
        task,
        phase,
        role,
        kind,
        level,
        msg,
        log_ptr,
    };
    let dir = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".dev")
        .join("pipeline")
        .join(gal_foundation::time::utc_date_compact());
    match pipeline::loop_log::append_event(&dir, "loop-log", &event) {
        Ok(_) => ExitCode::Success,
        Err(e) => {
            eprintln!("gal pipeline-log: append failed: {e}");
            ExitCode::Error
        }
    }
}

/// Derive the paired execution-prompt path for a `.dev/plans/<slug>.md` source plan:
/// strip `.md` suffix and append `.prompt.md`. Pure string transform so it works for
/// relative or absolute inputs and on both path separators.
fn paired_prompt_path(source_plan: &Path) -> Option<PathBuf> {
    let s = source_plan.to_string_lossy().replace('\\', "/");
    let stem = s.strip_suffix(".md")?;
    Some(PathBuf::from(format!("{stem}.prompt.md")))
}

/// Derive the plan slug from a Prompt/SourcePlan path: the filename with a
/// trailing `.prompt.md` or `.md` suffix stripped. Pure string transform, no I/O.
/// Returns `None` for a filename that has no usable stem (defensive; the caller
/// then leaves `log_dir_override` unset and dispatch falls back to the default
/// unscoped log location).
fn plan_slug_from_path(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name
        .strip_suffix(".prompt.md")
        .or_else(|| name.strip_suffix(".md"))?;
    if stem.is_empty() {
        None
    } else {
        Some(stem.to_string())
    }
}

pub(crate) fn resolve_scope(path: &Path) -> Result<String, String> {
    dispatch::dispatch::plan_scope_from_prompt(path)
}

pub(crate) fn validate_task_component(task: &str) -> Result<(), String> {
    if task.is_empty() || task.chars().all(|c| c == '.') {
        return Err(format!("refused task component '{task}'"));
    }
    if !task
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!("refused task component '{task}'"));
    }
    Ok(())
}

/// Sanitize a plan slug into a filesystem-safe directory component: alphanumerics,
/// `.`, `_`, `-` pass through; everything else becomes `-`. Mirrors the executor-log
/// filename sanitizer in `dispatch::dispatch` so a plan-scoped log directory can never
/// escape `.dev/pipeline/` via path separators or other unsafe characters.
#[cfg(test)]
fn sanitize_plan_slug(slug: &str) -> String {
    dispatch::dispatch::sanitize_scope_component(slug)
}

fn stable_fix_authority_fingerprint(inputs: &pipeline::task_spec::FixAuthorityInputs) -> String {
    let mut hasher = Sha256::new();
    for field in [
        inputs.task_id.as_bytes(),
        inputs.executor_phase.as_bytes(),
        inputs.handoff_heading.as_bytes(),
        inputs.task_goal.as_bytes(),
        inputs.problem.as_bytes(),
        inputs.next_human_step.as_bytes(),
        inputs.agent_contract.as_bytes(),
    ] {
        hasher.update(field.len().to_le_bytes());
        hasher.update(field);
    }
    hasher.update(inputs.affected_files.len().to_le_bytes());
    for path in &inputs.affected_files {
        hasher.update(path.len().to_le_bytes());
        hasher.update(path.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// Persist a fix authority fingerprint and report whether it is an exact replay.
/// Reading the previous file on every call makes the guard process-independent.
fn persist_fix_fingerprint(path: &Path, fingerprint: &str) -> std::io::Result<bool> {
    if std::fs::read_to_string(path)
        .ok()
        .is_some_and(|previous| previous.trim() == fingerprint)
    {
        return Ok(true);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{fingerprint}\n"))?;
    Ok(false)
}

/// Report whether the saved fingerprint already equals `fingerprint`, without
/// changing the file.
fn fix_fingerprint_recorded(path: &Path, fingerprint: &str) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .is_some_and(|previous| previous.trim() == fingerprint)
}

/// Bind one fix operation to the facts that exist before the provider starts.
/// The baseline covers the commit and the allowlisted file bytes.
fn fix_operation_binding(
    workdir: &Path,
    source: &Path,
    task: &str,
    phase: &str,
    fingerprint: &str,
    affected: &[String],
) -> Result<serde_json::Value, String> {
    let body = std::fs::read(source).map_err(|e| e.to_string())?;
    let (run_id, execution) = regression_identity(workdir, source)?;
    let commit = host_head(workdir)?;
    let baseline = operation_sha256(
        format!(
            "fix-baseline:{commit}:{}",
            fingerprint_affected_files(workdir, affected)
        )
        .as_bytes(),
    );
    Ok(serde_json::json!({"schema_version":1,
        "canonical_worktree":std::fs::canonicalize(workdir).map_err(|e| e.to_string())?.to_string_lossy(),
        "canonical_prompt_path":std::fs::canonicalize(source).map_err(|e| e.to_string())?.to_string_lossy(),
        "plan_scope":resolve_scope(source)?,"run_id":run_id,"task_id":task,"phase":phase,"commit":commit,
        "prompt_sha256":operation_sha256(&body),"execution_binding_sha256":execution,
        "baseline_sha256":baseline,
        "authority":{"kind":"fix","fix_authority_sha256":fingerprint}}))
}

/// Rebuild the fix binding from the current prompt, contract, commit and
/// allowlisted files, for comparison with a predecessor claim.
pub(super) fn recompute_fix_binding(
    workdir: &Path,
    source: &Path,
    task: &str,
    phase: &str,
) -> Result<serde_json::Value, String> {
    let contract = resolve_authoritative_contract(workdir, "implement")
        .map_err(|error| error.message().to_string())?;
    let (_, _, _, affected, authority) = build_spec_from_prompt(
        source,
        workdir,
        "implement",
        "recovery",
        Some(task),
        None,
        Some(&contract.body),
        true,
    )?;
    let authority = authority.ok_or("fix authority inputs are unavailable")?;
    fix_operation_binding(
        workdir,
        source,
        task,
        phase,
        &stable_fix_authority_fingerprint(&authority),
        &affected,
    )
}

/// Origin phase of a fix round, read from the ` / <PHASE>` suffix of its
/// `#### Retry Handoff — <task> / <PHASE>` heading.
fn handoff_origin_phase(heading: &str) -> Option<&str> {
    heading
        .trim()
        .rsplit_once(" / ")
        .map(|(_, phase)| phase.trim())
}

/// Verdict of the fix-round guard after a fix dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixRoundGuard {
    /// No guard error applies.
    Pass,
    /// A `TEST` or `AUDIT` fix round left its allowlisted files unchanged.
    FixRoundNoChange,
    /// An `IMPLEMENT` boundary repair changed allowlisted files.
    BoundaryRepairTouchedScope,
}

/// Decide the fix-round guard verdict. Only a `completed` dispatch is judged.
/// An `IMPLEMENT` origin is inverted: it fails when allowlisted files changed,
/// because a boundary repair that touched scope must not be committed silently.
/// Any other origin fails when allowlisted files stayed unchanged.
fn fix_round_guard(
    origin: &str,
    terminal_state: Option<&str>,
    before: &str,
    after: &str,
) -> FixRoundGuard {
    if terminal_state != Some("completed") {
        return FixRoundGuard::Pass;
    }
    let unchanged = before == after;
    match (origin == "IMPLEMENT", unchanged) {
        (true, false) => FixRoundGuard::BoundaryRepairTouchedScope,
        (true, true) => FixRoundGuard::Pass,
        (false, true) => FixRoundGuard::FixRoundNoChange,
        (false, false) => FixRoundGuard::Pass,
    }
}

fn fingerprint_affected_files(workdir: &Path, paths: &[String]) -> String {
    let mut hasher = Sha256::new();
    for path in paths {
        hasher.update(path.as_bytes());
        match std::fs::read(workdir.join(path)) {
            Ok(bytes) => {
                hasher.update([1]);
                hasher.update(bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => hasher.update([0]),
            Err(error) => {
                hasher.update([2]);
                hasher.update(error.to_string().as_bytes());
            }
        }
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

/// Resolve the plan/task-scoped log directory for `gal pipeline`: `Some(dir)` when
/// the pipeline input has a plan source, under `<workdir>/.dev/pipeline/<scope>/<task>/`.
/// With no task, return the scope root for scope-level evidence. `None` for raw/direct dispatch
/// (`plan_log_source` is `None`), which leaves `DispatchArgs.log_dir_override` unset
/// so `dispatch::run` falls back to `SpawnConfig::default_log_dir` — raw/direct
/// dispatch location/interface stays unchanged.
///
/// `pub(crate)` so `converge_check`'s v2 receipt can resolve the SAME plan-scoped
/// directory this module scopes dispatch logs under, without duplicating the
/// slug-derivation/sanitization logic in a second place that could drift.
pub(crate) fn resolve_log_dir_override(
    workdir: &Path,
    plan_log_source: Option<&Path>,
    task: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let Some(source_path) = plan_log_source else {
        return Ok(None);
    };
    let scope_root = workdir
        .join(".dev")
        .join("pipeline")
        .join(resolve_scope(source_path)?);
    match task {
        Some(task) => {
            validate_task_component(task)?;
            Ok(Some(scope_root.join(task)))
        }
        None => Ok(Some(scope_root)),
    }
}

pub(crate) fn reject_tracked_receipt_path(raw: &str, cwd: &Path) -> Result<(), String> {
    use std::path::Component;
    let input = Path::new(raw);
    #[cfg(windows)]
    if matches!(input.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
        && !input.has_root()
    {
        return Err(format!("--receipt rejected: {raw} is drive-relative. Use an absolute path or a path without a drive prefix."));
    }
    let mut normalized = PathBuf::new();
    let combined = if input.is_absolute() {
        input.to_path_buf()
    } else {
        cwd.join(input)
    };
    for component in combined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let components: Vec<_> = normalized.components().collect();
    let matches_name = |component: Component<'_>, name: &str| {
        let text = component.as_os_str().to_string_lossy();
        if cfg!(windows) {
            text.eq_ignore_ascii_case(name)
        } else {
            text == name
        }
    };
    if components
        .windows(2)
        .any(|pair| matches_name(pair[0], ".dev") && matches_name(pair[1], "plans"))
    {
        return Err(format!("--receipt rejected: {raw} is inside a tracked .dev/plans/ directory. Omit --receipt to write the receipt under .dev/pipeline/."));
    }
    Ok(())
}

/// Resolve a receipt path beneath the shared pipeline root.
/// Plan and prompt inputs share a sanitized scope key; raw/direct inputs (no plan
/// source) return `Err`, since a raw receipt path is built only by
/// `effective_receipt_path`, which has the date root a raw dispatch needs.
pub(crate) fn resolve_receipt_path(
    plan_source: Option<&Path>,
    task: Option<&str>,
    receipt_name: impl AsRef<Path>,
) -> Result<PathBuf, String> {
    let pipeline_root = PathBuf::from(dispatch::dispatch::PIPELINE_ROOT);
    let scoped_root = match plan_source {
        Some(source) => pipeline_root.join(resolve_scope(source)?),
        None => {
            return Err("a raw receipt path is built only by effective_receipt_path".to_string());
        }
    };
    match task {
        Some(task) => {
            validate_task_component(task)?;
            Ok(scoped_root.join(task).join(receipt_name.as_ref()))
        }
        None => Ok(scoped_root.join(receipt_name.as_ref())),
    }
}

/// Read an execution prompt and assemble the per-(task,phase) task spec, scoped to the
/// single task id (explicit `--task` wins, else the first `T-NN` task bullet in the
/// prompt). Returns `(spec_markdown, task_id)`. The spec is scoped to one task — the
/// goal block for `task_id` only, not the whole prompt.
type BuiltPromptSpec = (
    String,
    String,
    Option<String>,
    Vec<String>,
    Option<pipeline::task_spec::FixAuthorityInputs>,
);

pub(crate) fn build_spec_from_prompt(
    prompt_path: &Path,
    workdir: &Path,
    phase: &str,
    attempt_token: &str,
    task_override: Option<&str>,
    explicit_receipt: Option<&str>,
    agent_contract_body: Option<&str>,
    fix_mode: bool,
) -> Result<BuiltPromptSpec, String> {
    let prompt_body = std::fs::read_to_string(prompt_path)
        .map_err(|e| format!("failed to read prompt '{}': {e}", prompt_path.display()))?;
    let task_id = match task_override {
        Some(t) => t.to_string(),
        None => first_task_id(&prompt_body).ok_or_else(|| {
            format!(
                "no --task given and no task bullet found in '{}'",
                prompt_path.display()
            )
        })?,
    };
    let prompt_path_disp = prompt_identity_relative_to_workdir(prompt_path, workdir)?;
    let now = gal_foundation::time::now_timestamp();
    let branch = git_current_branch();
    let head = git_head_short();
    let receipt = effective_receipt_path(phase, &task_id, explicit_receipt, Some(prompt_path), "")?;
    let fix_authority = if fix_mode {
        let contract = agent_contract_body.ok_or_else(|| {
            format!(
                "fix-mode task-spec assembly for prompt '{}' has no resolved agent contract",
                prompt_path.display()
            )
        })?;
        Some(
            pipeline::task_spec::extract_fix_authority_inputs(
                &prompt_body,
                &task_id,
                phase,
                contract,
            )
            .map_err(|error| {
                format!(
                    "task-spec assembly failed for prompt '{}', task {task_id}: {error}",
                    prompt_path.display()
                )
            })?,
        )
    } else {
        None
    };
    let input = pipeline::task_spec::TaskSpecInput {
        task_scope: &task_id,
        phase,
        prompt_path: &prompt_path_disp,
        prompt_body: &prompt_body,
        generated: &now,
        git_branch: &branch,
        git_head: &head,
        convention_hints: None,
        receipt_path: receipt.as_deref(),
        agent_contract_body,
        fix_mode,
    };
    let evidence = if matches!(phase.to_ascii_lowercase().as_str(), "test" | "audit") {
        let membership = load_criterion_membership(workdir, prompt_path, &task_id)?;
        Some(pipeline::task_spec::EvidenceBinding::new_with_criteria(
            attempt_token.to_string(),
            format!("{:x}", Sha256::digest(prompt_body.as_bytes())),
            git_head_full(),
            0,
            None,
            membership.map(|value| value.bindings).unwrap_or_default(),
        ))
    } else {
        None
    };
    let assembly_error = |error: pipeline::PipelineError| {
        format!(
            "task-spec assembly failed for prompt '{}', task {task_id}: {error}",
            prompt_path.display()
        )
    };
    let spec = pipeline::task_spec::assemble_plan_task_spec_with_evidence(&input, evidence)
        .map_err(assembly_error)?;
    let affected = pipeline::task_spec::parse_plan_task_files(&prompt_body, &task_id)
        .map_err(assembly_error)?;
    Ok((spec.markdown, task_id, receipt, affected, fix_authority))
}

#[derive(Clone)]
pub(crate) struct FrozenCriterionMapping {
    pub tp_id: String,
    pub criterion_id: String,
    pub task_id: String,
    pub gate_id: String,
    pub source_kind: Option<pipeline::report::CriterionSource>,
}

#[derive(Clone)]
pub(crate) struct FrozenCriterionMembership {
    pub bindings: Vec<pipeline::report::CriterionBinding>,
    pub mappings: Vec<FrozenCriterionMapping>,
}

impl FrozenCriterionMembership {
    pub(crate) fn parse(content: &serde_json::Value) -> Result<Self, String> {
        let bindings =
            serde_json::from_value(content["bindings"].clone()).map_err(|e| e.to_string())?;
        let mappings = content["mappings"]
            .as_array()
            .ok_or("criterion mappings missing")?
            .iter()
            .map(|row| {
                let text = |key: &str| {
                    row[key]
                        .as_str()
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| format!("criterion {key} missing"))
                };
                let source_kind = row
                    .get("source_kind")
                    .map(|value| serde_json::from_value(value.clone()).map_err(|e| e.to_string()))
                    .transpose()?;
                Ok(FrozenCriterionMapping {
                    tp_id: text("tp_id")?,
                    criterion_id: text("criterion_id")?,
                    task_id: text("task_id")?,
                    gate_id: text("gate_id")?,
                    source_kind,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { bindings, mappings })
    }

    pub(crate) fn value(&self) -> serde_json::Value {
        serde_json::json!({"bindings":self.bindings,"mappings":self.mappings.iter().map(|row| {
            let mut value = serde_json::json!({"tp_id":row.tp_id,"criterion_id":row.criterion_id,"task_id":row.task_id,"gate_id":row.gate_id});
            if let Some(source) = &row.source_kind { value["source_kind"] = serde_json::json!(source); }
            value
        }).collect::<Vec<_>>()})
    }
}

pub(crate) fn load_criterion_membership(
    workdir: &Path,
    prompt: &Path,
    task: &str,
) -> Result<Option<FrozenCriterionMembership>, String> {
    let pin = match read_preflight_pin(workdir, prompt) {
        Ok(pin) => pin,
        Err(super::pipeline_preflight::PinError::Missing) => return Ok(None),
        Err(_) => return Err("criterion membership run identity is malformed".into()),
    };
    let common = super::usage::git_common_dir_in(workdir).map_err(|e| e.to_string())?;
    let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
    let pin_path = workdir.join(resolve_receipt_path(
        Some(prompt),
        None,
        "preflight.receipt.md",
    )?);
    let pin_text = std::fs::read_to_string(pin_path).map_err(|error| error.to_string())?;
    if pin_text
        .lines()
        .any(|line| line.starts_with("criterion_manifest_sha256: "))
    {
        let text = std::fs::read_to_string(prompt).map_err(|error| error.to_string())?;
        let manifest = super::pipeline_preflight::read_criterion_manifest(workdir, prompt, &text)?
            .ok_or("missing frozen criterion manifest")?;
        let mut membership = FrozenCriterionMembership {
            bindings: Vec::new(),
            mappings: Vec::new(),
        };
        for (id, payload) in &manifest.contract.criteria {
            if !payload
                .mappings
                .iter()
                .any(|mapping| mapping.task_id == task)
            {
                continue;
            }
            let paths = payload
                .mappings
                .iter()
                .flat_map(|mapping| manifest.files[&mapping.task_id].iter().cloned())
                .collect::<std::collections::BTreeSet<_>>();
            membership
                .bindings
                .push(pipeline::report::CriterionBinding {
                    criterion_id: id.clone(),
                    spec_sha256: payload.spec_sha256().map_err(|error| error.to_string())?,
                    membership_sha256: manifest.membership_sha256.clone(),
                    artifact_set_sha256: pipeline::usage::digest_bytes(
                        &serde_json::to_vec(&paths).map_err(|error| error.to_string())?,
                    ),
                    artifact_snapshot_sha256: pipeline::report::artifact_snapshot(workdir, &paths)
                        .map_err(|error| error.to_string())?
                        .digest(),
                });
            membership
                .mappings
                .extend(
                    payload
                        .mappings
                        .iter()
                        .map(|mapping| FrozenCriterionMapping {
                            tp_id: mapping.tp_id.clone(),
                            criterion_id: id.clone(),
                            task_id: mapping.task_id.clone(),
                            gate_id: mapping.gate_id.clone(),
                            source_kind: Some(payload.declaration.source_kind.clone()),
                        }),
                );
        }
        return Ok(Some(membership));
    }
    if pin_text
        .lines()
        .any(|line| line == "criterion_membership: legacy-unknown")
    {
        let text = std::fs::read_to_string(prompt).map_err(|error| error.to_string())?;
        if super::test_plan_table::has_criteria_column(&text) {
            return Err("Criteria added after legacy preflight: rerun normal preflight".into());
        }
        return Ok(None);
    }
    let record = match store.read(&pin.run_id, &format!("membership-{task}")) {
        Ok(record) => record,
        Err(pipeline::usage::StoreError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if record.source_kind != "criterion-membership" || record.task_id.as_deref() != Some(task) {
        return Err("criterion membership identity mismatch".into());
    }
    let mut membership = FrozenCriterionMembership::parse(&record.content)?;
    if membership.bindings.is_empty() {
        return Ok(Some(membership));
    }
    let prompt_text = std::fs::read_to_string(prompt).map_err(|e| e.to_string())?;
    for row in super::test_plan_table::scan_test_plan_rows(&prompt_text) {
        let Some(declarations) = super::test_plan_table::parse_criteria(&row)? else {
            continue;
        };
        super::test_plan_table::strict_covered_task_ids(&row.covers_cell)
            .map_err(|error| format!("line {}: {error}", row.line))?;
        for declaration in declarations {
            for mapping in membership.mappings.iter_mut().filter(|mapping| {
                mapping.tp_id == row.id_cell && mapping.criterion_id == declaration.criterion_id
            }) {
                if mapping.gate_id != declaration.gate_id
                    || mapping
                        .source_kind
                        .as_ref()
                        .is_some_and(|source| *source != declaration.source_kind)
                {
                    return Err("criterion declaration differs from frozen mapping".into());
                }
                mapping.source_kind = Some(declaration.source_kind.clone());
            }
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    for binding in &membership.bindings {
        if !ids.insert(&binding.criterion_id) {
            return Err("duplicate criterion binding".into());
        }
    }
    let mut combinations = std::collections::BTreeSet::new();
    for mapping in &membership.mappings {
        if !ids.contains(&mapping.criterion_id)
            || mapping.tp_id.is_empty()
            || mapping.task_id.is_empty()
            || mapping.gate_id.is_empty()
            || !combinations.insert((&mapping.task_id, &mapping.tp_id, &mapping.criterion_id))
        {
            return Err("invalid frozen criterion mapping".into());
        }
    }
    Ok(Some(membership))
}

/// Return the executor-visible prompt identity relative to the dispatch workdir.
/// Control-node paths remain absolute at the call sites that read receipts and logs.
fn prompt_identity_relative_to_workdir(
    prompt_path: &Path,
    workdir: &Path,
) -> Result<String, String> {
    let workdir = std::fs::canonicalize(workdir).map_err(|e| {
        format!(
            "failed to resolve dispatch workdir '{}': {e}",
            workdir.display()
        )
    })?;
    let prompt = std::fs::canonicalize(prompt_path).map_err(|e| {
        format!(
            "failed to resolve authoritative prompt '{}': {e}",
            prompt_path.display()
        )
    })?;
    let relative = prompt.strip_prefix(&workdir).map_err(|_| {
        format!(
            "authoritative prompt '{}' is outside dispatch workdir '{}'",
            prompt_path.display(),
            workdir.display()
        )
    })?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

/// Resolve the effective receipt path for a (phase, task): an explicit `--receipt`
/// always wins; otherwise test/audit/implement get a deterministic per-(task,phase) default
/// beneath their plan scope so the executor writes a verifiable receipt and
/// `verify_receipt` confirms the phase ran (liveness signal).
/// For implement, this dispatch receipt records liveness, while the orchestrator's
/// 2f correctness gate receipt remains the authoritative correctness verdict.
/// Any other phase defaults to no receipt (`None`).
fn effective_receipt_path(
    phase: &str,
    task_id: &str,
    explicit: Option<&str>,
    plan_source: Option<&Path>,
    date: &str,
) -> Result<Option<String>, String> {
    if let Some(e) = explicit {
        return Ok(Some(e.to_string()));
    }
    let phase_lc = phase.to_lowercase();
    match phase_lc.as_str() {
        "test" | "audit" | "implement" => Ok(Some(
            match plan_source {
                Some(source) => resolve_receipt_path(
                    Some(source),
                    Some(task_id),
                    format!("{task_id}-{phase_lc}.receipt.md"),
                )?,
                None => PathBuf::from(dispatch::dispatch::PIPELINE_ROOT)
                    .join(date)
                    .join("test-direct")
                    .join(format!("{task_id}-{phase_lc}.receipt.md")),
            }
            .to_string_lossy()
            .replace('\\', "/"),
        )),
        _ => Ok(None),
    }
}

/// Extract the agent-contract path a spec's `## Agent Contract` section references.
/// The section is emitted by `pipeline::task_spec` as
/// `Follow the instructions in: `<path>``. Returns the backtick-quoted path, or
/// `None` when the spec carries no such reference (e.g. a raw spec).
fn extract_agent_contract_ref(spec: &str) -> Option<String> {
    for line in spec.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Follow the instructions in:") {
            let rest = rest.trim();
            let inner = rest.strip_prefix('`').unwrap_or(rest);
            let inner = inner.strip_suffix('`').unwrap_or(inner);
            let path = inner.trim();
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    None
}

/// Verify the spec's `## Agent Contract` referenced file exists and is readable
/// under `workdir` before dispatch. `Ok(())` when there is no reference (raw spec)
/// or the referenced file reads successfully; `Err(message)` when a referenced
/// contract is missing or unreadable — the caller fails loud and does not dispatch.
fn verify_agent_contract(spec: &str, workdir: &Path) -> Result<(), String> {
    let Some(rel) = extract_agent_contract_ref(spec) else {
        return Ok(());
    };
    let contract_path = {
        let p = PathBuf::from(&rel);
        if p.is_absolute() {
            p
        } else {
            workdir.join(&p)
        }
    };
    std::fs::read_to_string(&contract_path).map(|_| ()).map_err(|e| {
        format!(
            "the spec's `## Agent Contract` references '{}', but it does not exist or is not readable ({e}); refusing to dispatch a spec pointing at a missing contract",
            contract_path.display()
        )
    })
}

/// First `T-<digits>` task id from a `- [ ]` / `- [x]` checklist bullet in the prompt.
fn first_task_id(prompt_body: &str) -> Option<String> {
    let lines: Vec<_> = prompt_body.lines().collect();
    let start = lines.iter().position(|line| line.trim() == "## Tasks")?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("## "))
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());
    let mut fence: Option<(char, usize)> = None;
    for line in &lines[start + 1..end] {
        let trimmed = line.trim_start();
        if let Some(ch) = trimmed.chars().next().filter(|ch| *ch == '`' || *ch == '~') {
            let count = trimmed.chars().take_while(|current| current == &ch).count();
            if count >= 3 {
                match fence {
                    None => fence = Some((ch, count)),
                    Some((open, length)) if open == ch && count >= length => fence = None,
                    _ => {}
                }
                continue;
            }
        }
        if fence.is_none() {
            if let Some(task) = pipeline::task_spec::parse_plan_task_bullet(line) {
                return Some(task.id.to_string());
            }
        }
    }
    None
}

fn validate_task_final_commit(
    workdir: &Path,
    task: &str,
    source: Option<&Path>,
    phase: &str,
) -> Result<(), String> {
    let source = source.ok_or("Task Final Commit is missing (no plan record)")?;
    let status_body = std::fs::read_to_string(source)
        .map_err(|e| format!("cannot read plan record '{}': {e}", source.display()))?;
    let status = status_body
        .split_once("## Status")
        .map(|(_, section)| section)
        .unwrap_or("");
    let recorded = status.lines().find_map(|line| {
        line.trim()
            .strip_prefix("Task Final Commit:")
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "—")
            .map(str::to_string)
    });
    let Some(recorded) = recorded else {
        return Err("Task Final Commit is missing (expected a commit hash, not —)".to_string());
    };

    super::implementation_recovery::guard_verification_commit(workdir, source, &status_body, task)?;

    let object_exists = std::process::Command::new("git")
        .current_dir(workdir)
        .args(["cat-file", "-e", recorded.as_str()])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    if !object_exists {
        return Err(format!(
            "Task Final Commit '{recorded}' is not a valid git object"
        ));
    }

    let head = std::process::Command::new("git")
        .current_dir(workdir)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "cannot determine git rev-parse HEAD for Task Final Commit".to_string())?;
    if recorded != head {
        let drift = format!("Task Final Commit drift: recorded '{recorded}', HEAD is '{head}'");
        // A docs task with a verification record has no engine record to decide the drift with.
        if phase == "audit"
            && super::documentation_verification::verified_task(workdir, source, &status_body, task)
                .is_some()
        {
            return Err(format!("{drift}; run --phase test first"));
        }
        let ancestor = std::process::Command::new("git")
            .current_dir(workdir)
            .args(["merge-base", "--is-ancestor", &recorded, "HEAD"])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !ancestor {
            return Err(drift);
        }
        let files: std::collections::HashSet<String> =
            pipeline::task_spec::parse_plan_task_files(&status_body, task)
                .map_err(|_| drift.clone())?
                .into_iter()
                .collect();
        let range = format!("{recorded}..HEAD");
        let output = std::process::Command::new("git")
            .current_dir(workdir)
            .args(["diff", "--name-status", "-z", "--find-renames", &range])
            .output()
            .map_err(|_| drift.clone())?;
        if !output.status.success() {
            return Err(drift);
        }
        let mut entries = output.stdout.split(|byte| *byte == 0);
        let mut hits = std::collections::BTreeSet::new();
        while let Some(status) = entries.next().filter(|entry| !entry.is_empty()) {
            let count = if matches!(status.first(), Some(b'R' | b'C')) {
                2
            } else {
                1
            };
            for _ in 0..count {
                let path = entries
                    .next()
                    .filter(|entry| !entry.is_empty())
                    .ok_or_else(|| drift.clone())?;
                let path = std::str::from_utf8(path).map_err(|_| drift.clone())?;
                if super::boundary_check::allowlist_contains(&files, path) {
                    hits.insert(path.to_owned());
                }
            }
        }
        if !hits.is_empty() {
            return Err(format!(
                "{drift}; task file hits: {}",
                hits.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        if phase == "audit" {
            audit_drift_require_evidence(workdir, source, task, &head)
                .map_err(|detail| format!("{drift}; {detail}; run --phase test first"))?;
        }
        let updated = accept_task_final_commit_drift(&status_body, task, &recorded, &head, &drift)?;
        atomic_prompt_write(source, updated.as_bytes())
            .map_err(|e| format!("{drift}; failed to update plan record: {e}"))?;
    }
    Ok(())
}

/// Decides the drift of an AUDIT entry on the HEAD tree. The task-level evidence query must
/// pass, and a unit without established input coverage always counts as missed, ahead of the
/// reason order of the query. The error names the query reason and every missed unit.
fn audit_drift_require_evidence(
    workdir: &Path,
    source: &Path,
    task: &str,
    head: &str,
) -> Result<(), String> {
    use super::test_evidence_index::{
        MISS_COVERAGE_UNESTABLISHED, MISS_ENVIRONMENT_CHANGED, MISS_INPUT_CHANGED,
    };
    use super::test_evidence_query::{query_task_evidence, TaskQueryMiss, TaskQueryRequest};

    let request = TaskQueryRequest {
        root: workdir,
        prompt: source,
        task,
        commit: head,
    };
    let refused = |reason: String| format!("task-level evidence query did not pass: {reason}");
    let whole = query_task_evidence(&request);
    if let Err(miss) = &whole {
        if !matches!(miss, TaskQueryMiss::UnitMiss { .. }) {
            return Err(refused(miss.task_miss_reason_text()));
        }
    }
    let read = |path: PathBuf| -> Result<serde_json::Value, String> {
        let bytes = std::fs::read(workdir.join(path)).map_err(|e| refused(e.to_string()))?;
        serde_json::from_slice(&bytes).map_err(|e| refused(e.to_string()))
    };
    let pointer = read(resolve_receipt_path(
        Some(source),
        Some(task),
        ENGINE_RUN_POINTER,
    )?)?;
    let record = read(PathBuf::from(
        pointer["run"].as_str().ok_or("invalid test run pointer")?,
    ))?;
    // The index compares only the variables that its entry holds, so a variable that appeared
    // since TEST is found by comparing the whole recorded set with the current one.
    let environment: std::collections::BTreeSet<(String, String)> =
        super::test_evidence::evidence_environment(std::env::vars())
            .into_iter()
            .map(|(name, value)| (name, format!("set:{value}")))
            .collect();
    let mut missed = Vec::new();
    for unit in record["units"].as_array().into_iter().flatten() {
        let unit_id = unit["unit_id"].as_str().unwrap_or_default();
        // Listing results carry no evidence.
        if unit_id.starts_with("list-") {
            continue;
        }
        let reason = if unit["evidence"]["input_coverage"] != "established" {
            Some(MISS_COVERAGE_UNESTABLISHED)
        } else {
            let queried = match whole {
                Ok(_) => None,
                Err(_) => audit_drift_probe_unit(&request, &record, unit).map_err(refused)?,
            };
            let recorded: std::collections::BTreeSet<(String, String)> = unit["evidence"]["inputs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|input| input["kind"] == "env")
                .filter_map(|input| {
                    Some((
                        input["path"].as_str()?.to_owned(),
                        input["oid"].as_str()?.to_owned(),
                    ))
                })
                .collect();
            match queried {
                None | Some(MISS_INPUT_CHANGED) if recorded != environment => {
                    Some(MISS_ENVIRONMENT_CHANGED)
                }
                other => other,
            }
        };
        if let Some(reason) = reason {
            missed.push(format!(
                "unit {unit_id} key {} reason {reason}",
                unit["evidence"]["unit_key"]
            ));
        }
    }
    if !missed.is_empty() {
        return Err(refused(format!(
            "unit-miss, missed units: {}",
            missed.join(", ")
        )));
    }
    whole
        .map(|_| ())
        .map_err(|miss| refused(miss.task_miss_reason_text()))
}

/// The miss reason of one unit of a run record. The task-level query stops at its first miss, so
/// it is asked about a copy of the record that holds only this unit. The copy lives in a scratch
/// task directory of the plan, which is removed before this returns.
fn audit_drift_probe_unit(
    request: &super::test_evidence_query::TaskQueryRequest,
    record: &serde_json::Value,
    unit: &serde_json::Value,
) -> Result<Option<&'static str>, String> {
    use super::test_evidence_query::{query_task_evidence, TaskQueryMiss, TaskQueryRequest};
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let probe = format!(
        "{}-drift-probe-{}-{}",
        request.task,
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let directory = resolve_receipt_path(Some(request.prompt), Some(&probe), "")?;
    let run = directory.join("run.json");
    let mut single = record.clone();
    single["units"] = serde_json::json!([unit]);
    let scratch = request.root.join(&directory);
    let written = std::fs::create_dir_all(&scratch)
        .and_then(|()| std::fs::write(request.root.join(&run), single.to_string()))
        .and_then(|()| {
            std::fs::write(
                scratch.join(ENGINE_RUN_POINTER),
                serde_json::json!({"run": run}).to_string(),
            )
        });
    let answer = written.map(|()| {
        query_task_evidence(&TaskQueryRequest {
            root: request.root,
            prompt: request.prompt,
            task: &probe,
            commit: request.commit,
        })
    });
    let _ = std::fs::remove_dir_all(&scratch);
    match answer.map_err(|e| e.to_string())? {
        Ok(_) => Ok(None),
        Err(TaskQueryMiss::UnitMiss { reason, .. }) => Ok(Some(reason)),
        Err(miss) => Err(miss.task_miss_reason_text()),
    }
}

/// Write the accepted drift into the `## Status` section of a plan record and
/// return the updated record text. Errors carry the `drift` text unchanged.
fn accept_task_final_commit_drift(
    status_body: &str,
    task: &str,
    recorded: &str,
    head: &str,
    drift: &str,
) -> Result<String, String> {
    let status_start = status_body
        .find("## Status")
        .ok_or_else(|| drift.to_owned())?;
    let status_end = status_body[status_start + 9..]
        .find("\n## ")
        .map(|offset| status_start + 9 + offset)
        .unwrap_or(status_body.len());
    let section = &status_body[status_start..status_end];
    let old_line = section
        .lines()
        .find(|line| line.trim().starts_with("Task Final Commit:"))
        .ok_or_else(|| drift.to_owned())?;
    let mut updated_section = section.replacen(old_line, &format!("Task Final Commit: {head}"), 1);
    let deviation = super::pipeline_driver::clean_prompt_prose(&format!(
        "Accepted Task Final Commit drift for {task}: {recorded} to {head}; task files unchanged."
    ));
    if let Some(start) = updated_section.find("### Deviations") {
        let after = start + "### Deviations".len();
        let end = updated_section[after..]
            .find("\n### ")
            .map(|n| after + n)
            .unwrap_or(updated_section.len());
        let block = &updated_section[after..end];
        let row = if block.lines().any(|line| line.trim_start().starts_with('|')) {
            let next_id = block
                .lines()
                .filter_map(|line| {
                    line.trim()
                        .strip_prefix("| D-")?
                        .split_whitespace()
                        .next()?
                        .parse::<u32>()
                        .ok()
                })
                .max()
                .unwrap_or(0)
                + 1;
            format!("\n| D-{next_id:02} | Applied | {deviation} | git diff {recorded}..{head} |\n")
        } else {
            format!("\n- {deviation}\n")
        };
        updated_section.insert_str(end, &row);
    } else {
        updated_section.push_str(&format!("\n### Deviations\n\n- {deviation}\n"));
    }
    Ok(format!(
        "{}{}{}",
        &status_body[..status_start],
        updated_section,
        &status_body[status_end..]
    ))
}

fn operation_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn operation_key(binding: &serde_json::Value) -> Result<String, String> {
    parse_operation_binding(&serde_json::to_vec(binding).map_err(|e| e.to_string())?)?;
    let mut canonical = binding.clone();
    canonical.sort_all_objects();
    Ok(operation_sha256(
        &serde_json::to_vec(&canonical).map_err(|e| e.to_string())?,
    ))
}

pub(crate) fn operation_fields(value: &serde_json::Value, fields: &[&str]) -> Result<(), String> {
    let object = value.as_object().ok_or("expected object")?;
    if object.len() != fields.len() || fields.iter().any(|field| !object.contains_key(*field)) {
        return Err("unexpected or missing operation field".into());
    }
    Ok(())
}

pub(crate) fn operation_parse_json(raw: &[u8]) -> Result<serde_json::Value, String> {
    let value: serde_json::Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let mut in_string = false;
    let mut escaped = false;
    let mut keys = 0;
    for byte in raw {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
        } else if *byte == b'"' {
            in_string = true;
        } else if *byte == b':' {
            keys += 1;
        }
    }
    fn count_keys(value: &serde_json::Value) -> usize {
        match value {
            serde_json::Value::Object(object) => {
                object.len() + object.values().map(count_keys).sum::<usize>()
            }
            serde_json::Value::Array(array) => array.iter().map(count_keys).sum(),
            _ => 0,
        }
    }
    if keys != count_keys(&value) {
        return Err("duplicate operation field".into());
    }
    Ok(value)
}

fn operation_validate_binding(value: &serde_json::Value) -> Result<(), String> {
    operation_fields(
        value,
        &[
            "schema_version",
            "canonical_worktree",
            "canonical_prompt_path",
            "plan_scope",
            "run_id",
            "task_id",
            "phase",
            "commit",
            "prompt_sha256",
            "execution_binding_sha256",
            "baseline_sha256",
            "authority",
        ],
    )?;
    if value["schema_version"] != 1 {
        return Err("wrong operation schema version".into());
    }
    for field in [
        "canonical_worktree",
        "canonical_prompt_path",
        "plan_scope",
        "run_id",
        "task_id",
        "phase",
        "commit",
        "prompt_sha256",
        "execution_binding_sha256",
        "baseline_sha256",
    ] {
        if !value[field].is_string() {
            return Err(format!("invalid {field}"));
        }
    }
    let authority = &value["authority"];
    match authority["kind"].as_str() {
        Some("regression") => {
            operation_fields(authority, &["kind", "argv", "acceptance_sha256"])?;
            if !authority["argv"]
                .as_array()
                .is_some_and(|a| a.iter().all(|v| v.is_string()))
                || !authority["acceptance_sha256"].is_string()
            {
                return Err("invalid regression authority".into());
            }
        }
        Some("fix") => {
            operation_fields(authority, &["kind", "fix_authority_sha256"])?;
            if !authority["fix_authority_sha256"].is_string() {
                return Err("invalid fix authority".into());
            }
        }
        _ => return Err("invalid operation authority".into()),
    }
    Ok(())
}

fn parse_operation_binding(raw: &[u8]) -> Result<serde_json::Value, String> {
    let value = operation_parse_json(raw)?;
    operation_validate_binding(&value)?;
    Ok(value)
}

fn operation_optional_string(value: &serde_json::Value) -> bool {
    value.is_null() || value.is_string()
}

fn operation_process(value: &serde_json::Value, pid: &str) -> Result<(), String> {
    operation_fields(value, &[pid, "process_birth"])?;
    if value[pid].as_u64().is_none_or(|n| n > u32::MAX as u64)
        || !operation_optional_string(&value["process_birth"])
    {
        return Err("invalid operation process".into());
    }
    Ok(())
}

fn operation_driver(value: &serde_json::Value) -> Result<(), String> {
    let object = value.as_object().ok_or("invalid driver attempt")?;
    let mut fields = vec![
        "attempt_id",
        "task_id",
        "phase",
        "process_id",
        "process_birth",
        "dispatch_claimed",
    ];
    if object.contains_key("route_binding") {
        fields.push("route_binding");
    }
    operation_fields(value, &fields)?;
    if ["attempt_id", "task_id", "phase"]
        .iter()
        .any(|f| !value[*f].is_string())
        || !(value["process_id"].is_null()
            || value["process_id"]
                .as_u64()
                .is_some_and(|n| n <= u32::MAX as u64))
        || !operation_optional_string(&value["process_birth"])
        || !value["dispatch_claimed"].is_boolean()
    {
        return Err("invalid driver attempt".into());
    }
    if let Some(route) = object.get("route_binding") {
        if !route.is_null() {
            operation_fields(route, &["version", "digest"])?;
            if route["version"]
                .as_u64()
                .is_none_or(|n| n > u32::MAX as u64)
                || !route["digest"].is_string()
            {
                return Err("invalid route binding".into());
            }
        }
    }
    Ok(())
}

fn operation_validate_record(value: &serde_json::Value, kind: &str) -> Result<(), String> {
    let mut fields = vec![
        "schema_version",
        "record_kind",
        "binding",
        "operation_key",
        "attempt_id",
        "original_lineage_id",
        "predecessor_attempt_id",
    ];
    fields.extend_from_slice(match kind {
        "claim" => &["owner", "driver_attempt", "coordinator_revision"],
        "started" => &["claim_sha256", "process"],
        "result" => &[
            "claim_sha256",
            "started_sha256",
            "outcome",
            "duration_ms",
            "stdout",
            "stderr",
        ],
        "terminal" => &[
            "claim_sha256",
            "started_sha256",
            "result_sha256",
            "driver_closure",
        ],
        _ => return Err("invalid record kind".into()),
    });
    operation_fields(value, &fields)?;
    if value["schema_version"] != 1 || value["record_kind"].as_str() != Some(kind) {
        return Err("invalid record version or kind".into());
    }
    operation_validate_binding(&value["binding"])?;
    for field in ["operation_key", "attempt_id", "original_lineage_id"] {
        if !value[field].is_string() {
            return Err(format!("invalid {field}"));
        }
    }
    if !operation_optional_string(&value["predecessor_attempt_id"]) {
        return Err("invalid predecessor".into());
    }
    if kind != "claim" && !value["claim_sha256"].is_string() {
        return Err("invalid claim hash".into());
    }
    if matches!(kind, "result" | "terminal") && !operation_optional_string(&value["started_sha256"])
    {
        return Err("invalid started hash".into());
    }
    match kind {
        "claim" => {
            operation_process(&value["owner"], "pid")?;
            if !value["driver_attempt"].is_null() {
                operation_driver(&value["driver_attempt"])?;
            }
            if !(value["coordinator_revision"].is_null()
                || value["coordinator_revision"].as_u64().is_some())
            {
                return Err("invalid revision".into());
            }
        }
        "started" => operation_process(&value["process"], "pid")?,
        "result" => {
            if value["duration_ms"].as_u64().is_none() {
                return Err("invalid duration".into());
            }
            for field in ["stdout", "stderr"] {
                let output = &value[field];
                if !output.is_null() {
                    operation_fields(output, &["path", "sha256"])?;
                    if !output["path"].is_string() || !output["sha256"].is_string() {
                        return Err("invalid output".into());
                    }
                } else if value["binding"]["authority"]["kind"] == "regression" {
                    return Err("missing regression output".into());
                }
            }
            let outcome = &value["outcome"];
            match outcome["kind"].as_str() {
                Some("not_started") => {
                    operation_fields(
                        outcome,
                        &["kind", "stage", "error", "provider_not_launched"],
                    )?;
                    if !matches!(outcome["stage"].as_str(), Some("spawn" | "pre_provider"))
                        || outcome["error"].as_str().is_none_or(str::is_empty)
                        || outcome["provider_not_launched"] != true
                    {
                        return Err("invalid not_started outcome".into());
                    }
                }
                Some("terminated") => {
                    operation_fields(outcome, &["kind", "reason", "cleanup"])?;
                    let cleanup = &outcome["cleanup"];
                    operation_fields(
                        cleanup,
                        &[
                            "owner_pid",
                            "process_birth",
                            "containment",
                            "confirmed_empty",
                        ],
                    )?;
                    if !matches!(
                        outcome["reason"].as_str(),
                        Some(
                            "start_evidence_rejected"
                                | "StartEvidence"
                                | "StartEvidenceRejected"
                                | "Deadline"
                                | "Cancelled"
                                | "Wait"
                        )
                    ) || cleanup["owner_pid"]
                        .as_u64()
                        .is_none_or(|n| n > u32::MAX as u64)
                        || !operation_optional_string(&cleanup["process_birth"])
                        || !matches!(
                            cleanup["containment"].as_str(),
                            Some("windows_job" | "unix_process_group")
                        )
                        || cleanup["confirmed_empty"] != true
                    {
                        return Err("invalid terminated outcome".into());
                    }
                }
                Some("exited") => {
                    operation_fields(outcome, &["kind", "code"])?;
                    if !outcome["code"].is_null()
                        && outcome["code"]
                            .as_i64()
                            .is_none_or(|n| i32::try_from(n).is_err())
                    {
                        return Err("invalid exit code".into());
                    }
                }
                Some("unknown") => {
                    operation_fields(outcome, &["kind", "stage", "error"])?;
                    if !outcome["stage"].is_string()
                        || outcome["error"].as_str().is_none_or(str::is_empty)
                    {
                        return Err("invalid unknown outcome".into());
                    }
                }
                _ => return Err("invalid outcome".into()),
            }
        }
        "terminal" => {
            if !value["result_sha256"].is_string() {
                return Err("invalid result hash".into());
            }
            let closure = &value["driver_closure"];
            if !closure.is_null() {
                operation_fields(
                    closure,
                    &["driver_attempt", "closed_revision", "provider_not_launched"],
                )?;
                operation_driver(&closure["driver_attempt"])?;
                if closure["closed_revision"].as_u64().is_none()
                    || !closure["provider_not_launched"].is_boolean()
                {
                    return Err("invalid driver closure".into());
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

macro_rules! operation_record_functions {
    ($build:ident, $parse:ident, $kind:literal) => {
        fn $build(value: &serde_json::Value) -> Result<Vec<u8>, String> {
            operation_validate_record(value, $kind)?;
            serde_json::to_vec(value).map_err(|e| e.to_string())
        }
        pub(super) fn $parse(raw: &[u8]) -> Result<serde_json::Value, String> {
            let value = operation_parse_json(raw)?;
            operation_validate_record(&value, $kind)?;
            Ok(value)
        }
    };
}
operation_record_functions!(build_operation_claim, parse_operation_claim, "claim");
operation_record_functions!(build_operation_started, parse_operation_started, "started");
operation_record_functions!(build_operation_result, parse_operation_result, "result");
operation_record_functions!(
    build_operation_terminal,
    parse_operation_terminal,
    "terminal"
);

pub(super) fn inspect_recovery_records(directory: &Path) -> Result<(), String> {
    let read = |name: &str| {
        std::fs::read(directory.join(name))
            .map_err(|error| format!("recovery {name} unavailable: {error}"))
    };
    let claim_bytes = read("claim.json")?;
    let claim = parse_operation_claim(&claim_bytes).map_err(|e| format!("invalid claim: {e}"))?;
    let result_bytes = read("result.json")?;
    let result =
        parse_operation_result(&result_bytes).map_err(|e| format!("invalid result: {e}"))?;
    let terminal_bytes = read("terminal.json")?;
    let terminal =
        parse_operation_terminal(&terminal_bytes).map_err(|e| format!("invalid terminal: {e}"))?;
    for record in [&result, &terminal] {
        for field in [
            "binding",
            "operation_key",
            "attempt_id",
            "original_lineage_id",
            "predecessor_attempt_id",
        ] {
            if record[field] != claim[field] {
                return Err(format!("recovery {field} mismatch"));
            }
        }
    }
    let claim_hash = operation_sha256(&claim_bytes);
    if result["claim_sha256"] != claim_hash
        || terminal["claim_sha256"] != claim_hash
        || terminal["result_sha256"] != operation_sha256(&result_bytes)
        || terminal["started_sha256"] != result["started_sha256"]
    {
        return Err("recovery record digest mismatch".into());
    }
    if let Some(hash) = result["started_sha256"].as_str() {
        let bytes = read("started.json")?;
        let started =
            parse_operation_started(&bytes).map_err(|e| format!("invalid started: {e}"))?;
        if operation_sha256(&bytes) != hash || started["claim_sha256"] != claim_hash {
            return Err("recovery started digest mismatch".into());
        }
        for field in [
            "binding",
            "operation_key",
            "attempt_id",
            "original_lineage_id",
            "predecessor_attempt_id",
        ] {
            if started[field] != claim[field] {
                return Err(format!("recovery started {field} mismatch"));
            }
        }
    } else if directory.join("started.json").exists() {
        return Err("unexpected recovery started record".into());
    }
    for name in ["stdout", "stderr"] {
        if !result[name].is_null() {
            let filename = format!("{name}.out");
            if result[name]["path"] != filename
                || result[name]["sha256"] != operation_sha256(&read(&filename)?)
            {
                return Err(format!("recovery {name} digest mismatch"));
            }
        }
    }
    Ok(())
}

pub(super) fn verify_recovery_binding(
    directory: &Path,
    request: &pipeline::coordinator::OperationRecoveryRequest,
    driver: &Option<pipeline::coordinator::ActiveAttempt>,
) -> Result<(), String> {
    inspect_recovery_records(directory)?;
    let claim = parse_operation_claim(
        &std::fs::read(directory.join("claim.json"))
            .map_err(|e| format!("recovery claim unavailable: {e}"))?,
    )?;
    let binding = &claim["binding"];
    let operation = serde_json::to_value(request.operation).map_err(|e| e.to_string())?;
    if binding["authority"]["kind"] != operation {
        return Err("recovery operation mismatch".into());
    }
    for (field, actual, expected) in [
        (
            "operation_key",
            &claim["operation_key"],
            request.operation_key.as_str(),
        ),
        ("task_id", &binding["task_id"], request.task_id.as_str()),
        ("run_id", &binding["run_id"], request.run_id.as_str()),
        (
            "prompt_sha256",
            &binding["prompt_sha256"],
            request.prompt_sha256.as_str(),
        ),
        (
            "execution_binding_sha256",
            &binding["execution_binding_sha256"],
            request.execution_binding_sha256.as_str(),
        ),
        ("commit", &binding["commit"], request.commit.as_str()),
        (
            "predecessor_attempt_id",
            &claim["attempt_id"],
            request.predecessor_attempt_id.as_str(),
        ),
        (
            "plan_scope",
            &binding["plan_scope"],
            request.plan_scope.as_str(),
        ),
        ("phase", &binding["phase"], request.phase.as_str()),
    ] {
        if actual.as_str() != Some(expected) {
            return Err(format!("recovery {field} mismatch"));
        }
    }
    if !claim["predecessor_attempt_id"].is_null()
        || claim["original_lineage_id"] != claim["attempt_id"]
    {
        return Err("recovery original_lineage_id cannot be verified".into());
    }
    if claim["driver_attempt"] != serde_json::to_value(driver).map_err(|e| e.to_string())? {
        return Err("recovery driver_attempt mismatch".into());
    }
    Ok(())
}

pub(super) fn classify_recovery_terminal(
    directory: &Path,
    owner_alive: bool,
) -> Result<pipeline::coordinator::RecoveryTerminalFact, String> {
    use pipeline::coordinator::RecoveryTerminalFact;
    inspect_recovery_records(directory)?;
    if owner_alive {
        return Err("recovery owner is live".into());
    }
    let result = parse_operation_result(
        &std::fs::read(directory.join("result.json"))
            .map_err(|e| format!("recovery result unavailable: {e}"))?,
    )?;
    match result["outcome"]["kind"].as_str() {
        Some("not_started") if result["started_sha256"].is_null() => {
            Ok(RecoveryTerminalFact::NotStarted)
        }
        Some("terminated")
            if result["binding"]["authority"]["kind"] == "regression"
                && result["outcome"]["reason"] == "start_evidence_rejected"
                && result["started_sha256"].is_null() =>
        {
            Ok(RecoveryTerminalFact::RegressionTerminatedAndCleaned)
        }
        _ => Err("recovery terminal outcome is not trusted".into()),
    }
}

fn operation_attempt_path(
    source: &Path,
    task: &str,
    key: &str,
    attempt: &str,
) -> Result<PathBuf, String> {
    validate_task_component(key)?;
    validate_task_component(attempt)?;
    Ok(
        resolve_receipt_path(Some(source), Some(task), "operations")?
            .join(key)
            .join(attempt),
    )
}

fn operation_create_file(directory: &Path, name: &str) -> Result<std::fs::File, String> {
    if !matches!(
        name,
        "claim.json"
            | "started.json"
            | "result.json"
            | "terminal.json"
            | "stdout.out"
            | "stderr.out"
    ) {
        return Err("invalid operation file".into());
    }
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
thread_local! {
    static RECOVERY_STAGE_CONTROL: std::cell::RefCell<Option<(&'static str, std::sync::mpsc::Sender<&'static str>, std::sync::mpsc::Receiver<bool>)>> = const { std::cell::RefCell::new(None) };
    static RECOVERY_CLAIM_WRITE_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn recovery_stage(stage: &'static str) -> Result<(), String> {
    RECOVERY_STAGE_CONTROL.with(|control| {
        let mut control = control.borrow_mut();
        if let Some((target, reached, release)) = control.as_mut() {
            reached.send(stage).map_err(|error| error.to_string())?;
            if *target == stage {
                if release.recv().map_err(|error| error.to_string())? {
                    return Err(format!("injected recovery failure at {stage}"));
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod operation_binding_tests {
    use super::*;

    struct RecoveryFixture {
        dir: tempfile::TempDir,
        task: String,
        attempt: String,
        operation: PathBuf,
        evidence: String,
        owner_alive: bool,
        revision: u64,
    }

    impl RecoveryFixture {
        fn new() -> Self {
            Self::build(false).0
        }

        /// With `guarded` set, the fixture holds the coordinator state of a
        /// guarded test phase that claimed a driver envelope, plus the driver
        /// that still holds its terminal records. The regression records stay
        /// as the real run wrote them until the caller closes the driver.
        fn build(
            guarded: bool,
        ) -> (
            Self,
            Option<RegressionDriver>,
            pipeline::coordinator::CoordinatorState,
        ) {
            use pipeline::coordinator::{ContinuationProfile, CoordinatorState, ExecutionBinding};
            let dir = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(dir.path()).unwrap();
            for args in [
                &["init", "-q"][..],
                &[
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "initial",
                ][..],
            ] {
                assert!(std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success());
            }
            let head = std::process::Command::new("git")
                .current_dir(&root)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            let head = String::from_utf8(head.stdout).unwrap();
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
            std::fs::write(
                root.join("Cargo.toml"),
                "[package]\nname = \"recovery-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .unwrap();
            std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
            let task = format!("{}-{:02}", 'T', 1);
            let source = root.join(".dev/plans/fixture.prompt.md");
            let body = format!("## Status\n\nTask Final Commit: {}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p recovery-fixture --lib`\n", head.trim());
            std::fs::write(&source, &body).unwrap();
            let mut state = CoordinatorState::new_legacy(
                "fixture",
                &operation_sha256(body.as_bytes()),
                &task,
                "test",
            );
            state.profile = ContinuationProfile::CodexStopV1;
            state.activation_digest = Some("fixture-activation".into());
            state.accounting_run = Some(pipeline::usage::binding::RunIdentity {
                version: 1,
                run_id: "run".into(),
                canonical_worktree: root.to_string_lossy().into(),
                plan_scope: "fixture".into(),
                host_session: None,
                host_window: None,
            });
            state.execution_binding = Some(ExecutionBinding {
                version: 1,
                binding_scope: "scope".into(),
                worktree_root: root.to_string_lossy().into(),
                executable_path: "exe".into(),
                executable_sha256: "hash".into(),
            });
            let binding = state.execution_binding.as_ref().unwrap().digest().unwrap();
            let mut driver = None;
            if guarded {
                state.retry.max_attempts = 3;
                state.claim_attempt("driver".into()).unwrap();
                state.bind_process(std::process::id(), None).unwrap();
                driver = Some(RegressionDriver::new(
                    state.active_attempt.clone().unwrap(),
                    state.revision,
                ));
            }
            run_task_regressions(
                &root,
                &source,
                &task,
                "run",
                &binding,
                driver.as_mut(),
                None,
            )
            .unwrap();
            let coordinator = root.join(".dev/pipeline/fixture/coordinator.json");
            std::fs::write(coordinator, serde_json::to_vec(&state).unwrap()).unwrap();
            let operations =
                root.join(resolve_receipt_path(Some(&source), Some(&task), "operations").unwrap());
            let key_dir = std::fs::read_dir(operations)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let operation = std::fs::read_dir(&key_dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let attempt = operation.file_name().unwrap().to_str().unwrap().to_owned();
            let evidence = format!(".dev/pipeline/fixture/{task}/recovery/{attempt}.json");
            let mut fixture = Self {
                dir,
                task,
                attempt,
                operation,
                evidence,
                owner_alive: false,
                revision: state.revision,
            };
            if !guarded {
                fixture.set_outcome(serde_json::json!({"kind":"not_started","stage":"spawn","error":"failed","provider_not_launched":true}));
            }
            (fixture, driver, state)
        }

        fn not_started() -> serde_json::Value {
            serde_json::json!({"kind":"not_started","stage":"spawn","error":"failed","provider_not_launched":true})
        }

        fn set_outcome(&mut self, outcome: serde_json::Value) {
            let read = |name| std::fs::read(self.operation.join(name)).unwrap();
            let mut claim = parse_operation_claim(&read("claim.json")).unwrap();
            claim["owner"] = serde_json::json!({"pid":0,"process_birth":null});
            let claim_bytes = build_operation_claim(&claim).unwrap();
            std::fs::write(self.operation.join("claim.json"), &claim_bytes).unwrap();
            let mut result = parse_operation_result(&read("result.json")).unwrap();
            let mut terminal = parse_operation_terminal(&read("terminal.json")).unwrap();
            for record in [&mut result, &mut terminal] {
                record["claim_sha256"] = operation_sha256(&claim_bytes).into();
                record["started_sha256"] = serde_json::Value::Null;
            }
            result["outcome"] = outcome;
            let bytes = build_operation_result(&result).unwrap();
            std::fs::write(self.operation.join("result.json"), &bytes).unwrap();
            terminal["result_sha256"] = operation_sha256(&bytes).into();
            std::fs::write(
                self.operation.join("terminal.json"),
                build_operation_terminal(&terminal).unwrap(),
            )
            .unwrap();
            let started = self.operation.join("started.json");
            if started.exists() {
                std::fs::remove_file(started).unwrap();
            }
            let key = claim["operation_key"].as_str().unwrap();
            let relative = format!(
                ".dev/pipeline/fixture/{}/operations/{key}/{}/claim.json",
                self.task, self.attempt
            );
            let investigation = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":self.attempt,"expected_revision":self.revision,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":relative,"sha256":operation_sha256(&claim_bytes)}]});
            let path = self.dir.path().join(&self.evidence);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, investigation.to_string()).unwrap();
        }

        fn verify(&self) -> String {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            if self.owner_alive {
                command.env("GAL_TEST_RECOVERY_OWNER_ALIVE", "1");
            }
            let output = command
                .args([
                    "--exact",
                    "commands::dispatch::operation_binding_tests::recovery_verification_child",
                    "--nocapture",
                ])
                .env("GAL_RECOVERY_FIXTURE_ROOT", self.dir.path())
                .env("GAL_RECOVERY_FIXTURE_EVIDENCE", &self.evidence)
                .env("GAL_RECOVERY_FIXTURE_ATTEMPT", &self.attempt)
                .env("GAL_RECOVERY_FIXTURE_TASK", &self.task)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        }
    }

    #[test]
    fn recovery_claim_write_error_retains_successor_and_stops_retry() {
        let fixture = RecoveryFixture::new();
        RECOVERY_CLAIM_WRITE_FAILURE.with(|fault| fault.set(true));
        super::super::pipeline_driver::verify_recovery_fixture(
            &std::fs::canonicalize(fixture.dir.path()).unwrap(),
            &fixture.evidence,
            &fixture.attempt,
            &fixture.task,
        );
        RECOVERY_CLAIM_WRITE_FAILURE.with(|fault| fault.set(false));
        let successor_path = fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .join(&fixture.attempt)
            .join("successor.json");
        let successor: serde_json::Value =
            serde_json::from_slice(&std::fs::read(successor_path).unwrap()).unwrap();
        let attempt = fixture
            .operation
            .parent()
            .unwrap()
            .join(successor["successor_attempt_id"].as_str().unwrap());
        assert_eq!(std::fs::read(attempt.join("claim.json")).unwrap(), b"");
        assert!(fixture
            .verify()
            .contains("recovery successor already exists"));
        let claim =
            parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
                .unwrap();
        let binding = &claim["binding"];
        let root = std::fs::canonicalize(fixture.dir.path()).unwrap();
        assert!(run_task_regressions(
            &root,
            &root.join(".dev/plans/fixture.prompt.md"),
            &fixture.task,
            binding["run_id"].as_str().unwrap(),
            binding["execution_binding_sha256"].as_str().unwrap(),
            None,
            None
        )
        .is_err());
    }

    #[test]
    fn recovery_publication_stages_stop_without_mutating_predecessor() {
        for stage in [
            "successor claim saved",
            "coordinator persisted",
            "attempt claim saved",
            "process spawned",
            "started record saved",
            "output files written",
            "result saved",
            "terminal saved",
        ] {
            let fixture = RecoveryFixture::new();
            let names = [
                "claim.json",
                "result.json",
                "terminal.json",
                "stdout.out",
                "stderr.out",
            ];
            let before: Vec<_> = names
                .iter()
                .map(|name| std::fs::read(fixture.operation.join(name)).unwrap())
                .collect();
            let (reached_tx, reached_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let launches = std::thread::scope(|scope| {
                let fixture = &fixture;
                let owner = scope.spawn(move || {
                    RECOVERY_STAGE_CONTROL.with(|control| {
                        *control.borrow_mut() = Some((stage, reached_tx, release_rx))
                    });
                    super::super::pipeline_driver::verify_recovery_fixture(
                        &std::fs::canonicalize(fixture.dir.path()).unwrap(),
                        &fixture.evidence,
                        &fixture.attempt,
                        &fixture.task,
                    );
                });
                let mut launches = 0;
                loop {
                    let observed = reached_rx
                        .recv_timeout(std::time::Duration::from_secs(120))
                        .unwrap();
                    if observed == "process spawned" {
                        launches += 1;
                    }
                    if observed == stage {
                        break;
                    }
                }
                release_tx.send(true).unwrap();
                owner.join().unwrap();
                launches
            });
            for (name, bytes) in names.iter().zip(before) {
                assert_eq!(std::fs::read(fixture.operation.join(name)).unwrap(), bytes);
            }
            assert!(fixture
                .verify()
                .contains("recovery successor already exists"));
            let successor_path = fixture
                .operation
                .parent()
                .unwrap()
                .join("lineages")
                .join(&fixture.attempt)
                .join("successor.json");
            let successor: serde_json::Value =
                serde_json::from_slice(&std::fs::read(successor_path).unwrap()).unwrap();
            let attempt = fixture
                .operation
                .parent()
                .unwrap()
                .join(successor["successor_attempt_id"].as_str().unwrap());
            let index = [
                "successor claim saved",
                "coordinator persisted",
                "attempt claim saved",
                "process spawned",
                "started record saved",
                "output files written",
                "result saved",
                "terminal saved",
            ]
            .iter()
            .position(|value| *value == stage)
            .unwrap();
            for (name, first_stage) in [
                ("claim.json", 2),
                ("started.json", 4),
                ("result.json", 6),
                ("terminal.json", 7),
            ] {
                assert_eq!(
                    attempt.join(name).exists(),
                    index >= first_stage,
                    "{stage}: {name}"
                );
            }
            let claim = parse_operation_claim(
                &std::fs::read(fixture.operation.join("claim.json")).unwrap(),
            )
            .unwrap();
            let binding = &claim["binding"];
            let root = std::fs::canonicalize(fixture.dir.path()).unwrap();
            let retry = run_task_regressions(
                &root,
                &root.join(".dev/plans/fixture.prompt.md"),
                &fixture.task,
                binding["run_id"].as_str().unwrap(),
                binding["execution_binding_sha256"].as_str().unwrap(),
                None,
                None,
            );
            assert!(retry.is_err(), "ordinary retry must stop at {stage}");
            println!("reached stage: {stage}; spawn callbacks: {launches}; retry stopped");
        }
    }

    /// The state a failed guarded test phase holds in memory before it closes:
    /// the envelope is finished and the retry is recorded.
    fn closing_state(
        state: &pipeline::coordinator::CoordinatorState,
    ) -> pipeline::coordinator::CoordinatorState {
        let mut closing = state.clone();
        closing
            .finish_attempt("driver", Some("test-dispatch:Error;verdict:fail".into()))
            .unwrap();
        closing.record_retry("test-verdict-failed".into());
        closing
    }

    fn read_terminal(fixture: &RecoveryFixture) -> serde_json::Value {
        parse_operation_terminal(&std::fs::read(fixture.operation.join("terminal.json")).unwrap())
            .unwrap()
    }

    #[test]
    fn recovery_state_holds_open_envelope_with_published_terminal() {
        let (mut fixture, driver, state) = RecoveryFixture::build(true);
        let coordinator = std::fs::canonicalize(fixture.dir.path())
            .unwrap()
            .join(".dev/pipeline/fixture/coordinator.json");
        let stored = std::fs::read(&coordinator).unwrap();
        let closing = closing_state(&state);
        assert!(!fixture.operation.join("terminal.json").exists());
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (closing_ref, coordinator_ref) = (&closing, &coordinator);
        let outcome = std::thread::scope(|scope| {
            let owner = scope.spawn(move || {
                RECOVERY_STAGE_CONTROL.with(|control| {
                    *control.borrow_mut() =
                        Some(("regression terminal published", reached_tx, release_rx))
                });
                super::super::pipeline_driver::publish_guarded_close(
                    closing_ref,
                    coordinator_ref,
                    driver.unwrap(),
                    "test",
                )
            });
            let observed = reached_rx
                .recv_timeout(std::time::Duration::from_secs(120))
                .unwrap();
            assert_eq!(observed, "regression terminal published");
            assert_eq!(std::fs::read(&coordinator).unwrap(), stored);
            let terminal = read_terminal(&fixture);
            assert_eq!(
                terminal["driver_closure"],
                serde_json::json!({
                    "driver_attempt": state.active_attempt,
                    "closed_revision": closing.revision,
                    "provider_not_launched": true
                })
            );
            release_tx.send(true).unwrap();
            owner.join().unwrap()
        });
        assert!(outcome.is_err());
        assert_eq!(std::fs::read(&coordinator).unwrap(), stored);
        let on_disk: pipeline::coordinator::CoordinatorState =
            serde_json::from_slice(&stored).unwrap();
        assert_eq!(on_disk.active_attempt, state.active_attempt);
        let claim =
            parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
                .unwrap();
        assert_eq!(
            claim["driver_attempt"],
            serde_json::to_value(&on_disk.active_attempt).unwrap()
        );
        fixture.set_outcome(RecoveryFixture::not_started());
        let output = fixture.verify();
        assert!(output.contains("terminal: NotStarted"), "{output}");
        assert!(output.contains("recovery successor created"), "{output}");
    }

    #[test]
    fn recovery_refuses_the_normally_closed_envelope() {
        let (mut fixture, driver, state) = RecoveryFixture::build(true);
        let coordinator = std::fs::canonicalize(fixture.dir.path())
            .unwrap()
            .join(".dev/pipeline/fixture/coordinator.json");
        let closing = closing_state(&state);
        super::super::pipeline_driver::publish_guarded_close(
            &closing,
            &coordinator,
            driver.unwrap(),
            "test",
        )
        .unwrap();
        let stored: pipeline::coordinator::CoordinatorState =
            serde_json::from_slice(&std::fs::read(&coordinator).unwrap()).unwrap();
        assert!(stored.active_attempt.is_none());
        assert_eq!(stored.revision, closing.revision);
        assert_eq!(
            stored.next_action,
            pipeline::coordinator::NextAction::RetryTask {
                task_id: fixture.task.clone(),
                phase: "test".into(),
                attempt: 1,
            }
        );
        let terminal = read_terminal(&fixture);
        assert_eq!(
            terminal["driver_closure"]["closed_revision"],
            serde_json::json!(stored.revision)
        );
        assert_eq!(
            terminal["driver_closure"]["driver_attempt"],
            serde_json::to_value(&state.active_attempt).unwrap()
        );
        fixture.revision = stored.revision;
        fixture.set_outcome(RecoveryFixture::not_started());
        let output = fixture.verify();
        assert!(
            output.contains("recovery driver_attempt mismatch"),
            "{output}"
        );
        assert!(!output.contains("recovery successor created"), "{output}");
    }

    #[test]
    fn recovery_envelope_stays_open_when_terminal_publication_fails() {
        let (fixture, driver, state) = RecoveryFixture::build(true);
        let coordinator = std::fs::canonicalize(fixture.dir.path())
            .unwrap()
            .join(".dev/pipeline/fixture/coordinator.json");
        let stored = std::fs::read(&coordinator).unwrap();
        std::fs::write(fixture.operation.join("terminal.json"), b"occupied").unwrap();
        let closing = closing_state(&state);
        let error = super::super::pipeline_driver::publish_guarded_close(
            &closing,
            &coordinator,
            driver.unwrap(),
            "test",
        )
        .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(std::fs::read(&coordinator).unwrap(), stored);
    }

    #[test]
    fn recovery_verification_child() {
        if let Ok(root) = std::env::var("GAL_RECOVERY_FIXTURE_ROOT") {
            if std::env::var_os("GAL_TEST_RECOVERY_ENTRY").is_some() {
                std::env::set_current_dir(&root).unwrap();
                let args = vec![
                    "pipeline".into(),
                    ".dev/plans/fixture.prompt.md".into(),
                    "--recover-attempt".into(),
                    std::env::var("GAL_RECOVERY_FIXTURE_ATTEMPT").unwrap(),
                    "--recovery-evidence".into(),
                    std::env::var("GAL_RECOVERY_FIXTURE_EVIDENCE").unwrap(),
                    "--task".into(),
                    std::env::var("GAL_RECOVERY_FIXTURE_TASK").unwrap(),
                    "--phase".into(),
                    "test".into(),
                ];
                assert_eq!(
                    super::super::pipeline_driver::cmd_guarded_pipeline_entry_inner(
                        &args, &mut None, None, None
                    ),
                    ExitCode::Error
                );
                return;
            }
            super::super::pipeline_driver::verify_recovery_fixture(
                &std::fs::canonicalize(root).unwrap(),
                &std::env::var("GAL_RECOVERY_FIXTURE_EVIDENCE").unwrap(),
                &std::env::var("GAL_RECOVERY_FIXTURE_ATTEMPT").unwrap(),
                &std::env::var("GAL_RECOVERY_FIXTURE_TASK").unwrap(),
            );
        }
    }

    #[test]
    fn recovery_verifies_not_started_from_records() {
        let fixture = RecoveryFixture::new();
        let output = fixture.verify();
        assert!(output.contains("terminal: NotStarted"), "{output}");
        assert!(output.contains("recovery successor created"), "{output}");
    }

    #[test]
    fn recovery_versioned_contract_refuses_before_successor_or_coordinator_write() {
        let fixture = RecoveryFixture::new();
        let root = std::fs::canonicalize(fixture.dir.path()).unwrap();
        let source = root.join(".dev/plans/fixture.prompt.md");
        let body = std::fs::read_to_string(&source).unwrap();
        std::fs::write(
            &source,
            body.replace(
                "  - **Acceptance**:",
                "  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n  - **Acceptance**:",
            ),
        )
        .unwrap();
        let coordinator = root.join(".dev/pipeline/fixture/coordinator.json");
        let before = std::fs::read(&coordinator).unwrap();
        let output = fixture.verify();
        assert!(
            output.contains("versioned recovery requires bounded successor binding"),
            "{output}"
        );
        assert!(!output.contains("recovery successor created"), "{output}");
        assert_eq!(std::fs::read(coordinator).unwrap(), before);
        assert!(!fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .exists());

        // A held custody marker proves rejection precedes both custody acquisition
        // and the observation that follows it in the public guarded wrapper.
        let custody = root.join(".dev/pipeline/fixture/.operation-custody");
        std::fs::create_dir(&custody).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::dispatch::operation_binding_tests::recovery_verification_child",
                "--nocapture",
            ])
            .env("GAL_TEST_RECOVERY_ENTRY", "1")
            .env("GAL_RECOVERY_FIXTURE_ROOT", &root)
            .env("GAL_RECOVERY_FIXTURE_EVIDENCE", &fixture.evidence)
            .env("GAL_RECOVERY_FIXTURE_ATTEMPT", &fixture.attempt)
            .env("GAL_RECOVERY_FIXTURE_TASK", &fixture.task)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("versioned recovery requires bounded successor binding"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(custody.is_dir());
        assert_eq!(
            std::fs::read(root.join(".dev/pipeline/fixture/coordinator.json")).unwrap(),
            before
        );
        assert!(!fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .exists());
    }

    #[test]
    fn recovery_deadline_and_cancellation_do_not_expand_legacy_permission() {
        let mut fixture = RecoveryFixture::new();
        for reason in ["Deadline", "Cancelled", "Wait"] {
            fixture.set_outcome(serde_json::json!({"kind":"terminated","reason":reason,"cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":true}}));
            let error = classify_recovery_terminal(&fixture.operation, false).unwrap_err();
            assert!(error.contains("terminal outcome is not trusted"), "{error}");
        }
    }

    #[test]
    fn recovery_runs_regression_without_changing_predecessor() {
        let fixture = RecoveryFixture::new();
        let names = [
            "claim.json",
            "result.json",
            "terminal.json",
            "stdout.out",
            "stderr.out",
        ];
        let before: Vec<_> = names
            .iter()
            .map(|name| std::fs::read(fixture.operation.join(name)).unwrap())
            .collect();
        let output = fixture.verify();
        assert!(output.contains("outcome=Exited"), "{output}");
        for (name, bytes) in names.iter().zip(before) {
            assert_eq!(std::fs::read(fixture.operation.join(name)).unwrap(), bytes);
        }
        assert!(fixture
            .verify()
            .contains("recovery successor already exists"));
    }

    #[test]
    fn recovery_stops_on_failed_regression() {
        let fixture = RecoveryFixture::new();
        std::fs::write(fixture.dir.path().join(".engine-stand-in-issue"), "failure").unwrap();
        let output = fixture.verify();
        assert!(output.contains("regression did not succeed"), "{output}");
    }

    #[test]
    fn recovery_creates_one_lineage_claim_with_evidence_digest() {
        let fixture = RecoveryFixture::new();
        let original = std::fs::read(fixture.operation.join("claim.json")).unwrap();
        let request_digest = super::super::pipeline_driver::recovery_fixture_request_digest(
            &std::fs::canonicalize(fixture.dir.path()).unwrap(),
            &fixture.evidence,
            &fixture.attempt,
            &fixture.task,
        );
        let output = fixture.verify();
        assert!(output.contains("recovery successor created"), "{output}");
        let path = fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .join(&fixture.attempt)
            .join("successor.json");
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let fields = record.as_object().unwrap();
        assert_eq!(fields.len(), 10);
        assert_eq!(record["schema_version"], 1);
        assert_eq!(record["record_kind"], "successor_v1");
        assert_eq!(record["original_lineage_id"], fixture.attempt);
        assert_eq!(record["predecessor_attempt_id"], fixture.attempt);
        assert_eq!(record["request_sha256"], request_digest);
        assert_eq!(
            record["operation_key"],
            serde_json::from_slice::<serde_json::Value>(&original).unwrap()["operation_key"]
        );
        assert!(!record["successor_attempt_id"].as_str().unwrap().is_empty());
        assert_eq!(
            record["investigation_sha256"],
            operation_sha256(&std::fs::read(fixture.dir.path().join(&fixture.evidence)).unwrap())
        );
        assert_eq!(record["old_revision"], 0);
        assert_eq!(record["new_revision"], 1);
        assert_eq!(
            original,
            std::fs::read(fixture.operation.join("claim.json")).unwrap()
        );
        assert!(fixture
            .verify()
            .contains("recovery successor already exists"));
    }

    #[test]
    fn recovery_refuses_successor_attempt_before_original_record_checks() {
        let mut fixture = RecoveryFixture::new();
        assert!(fixture.verify().contains("recovery successor created"));
        let lineage = fixture.attempt.clone();
        let path = fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .join(&lineage)
            .join("successor.json");
        let successor: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let attempt = successor["successor_attempt_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let directory = fixture.operation.parent().unwrap().join(&attempt);
        let bytes = std::fs::read(directory.join("claim.json")).unwrap();
        let claim = parse_operation_claim(&bytes).unwrap();
        fixture.attempt = attempt;
        fixture.evidence = format!(
            ".dev/pipeline/fixture/{}/recovery/{}.json",
            fixture.task, fixture.attempt
        );
        let key = claim["operation_key"].as_str().unwrap();
        let relative = format!(
            ".dev/pipeline/fixture/{}/operations/{key}/{}/claim.json",
            fixture.task, fixture.attempt
        );
        let investigation = serde_json::json!({"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":fixture.attempt,"expected_revision":1,"operation_key":key,"binding_digest":key,"reason":"investigate","refs":[{"kind":"claim","path":relative,"sha256":operation_sha256(&bytes)}]});
        std::fs::write(
            fixture.dir.path().join(&fixture.evidence),
            investigation.to_string(),
        )
        .unwrap();
        let output = fixture.verify();
        assert!(
            output.contains("recovery successor already exists"),
            "{output}"
        );
        assert!(directory.join("result.json").exists());
    }

    #[test]
    fn recovery_refused_transition_preserves_coordinator_bytes() {
        let fixture = RecoveryFixture::new();
        let path = fixture
            .dir
            .path()
            .join(".dev/pipeline/fixture/coordinator.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        state["activation_digest"] = serde_json::Value::Null;
        std::fs::write(&path, state.to_string()).unwrap();
        let before = std::fs::read(&path).unwrap();
        let output = fixture.verify();
        assert!(output.contains("recovery transition refused"), "{output}");
        assert_eq!(before, std::fs::read(&path).unwrap());
        assert!(!fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .exists());
    }

    #[test]
    fn recovery_refuses_live_owner_without_publishing_successor() {
        let mut fixture = RecoveryFixture::new();
        fixture.owner_alive = true;
        let birth = "observed-birth";
        let mut claim =
            parse_operation_claim(&std::fs::read(fixture.operation.join("claim.json")).unwrap())
                .unwrap();
        claim["owner"] = serde_json::json!({"pid":std::process::id(),"process_birth":birth});
        let bytes = build_operation_claim(&claim).unwrap();
        std::fs::write(fixture.operation.join("claim.json"), &bytes).unwrap();
        let mut result =
            parse_operation_result(&std::fs::read(fixture.operation.join("result.json")).unwrap())
                .unwrap();
        result["claim_sha256"] = operation_sha256(&bytes).into();
        let result_bytes = build_operation_result(&result).unwrap();
        std::fs::write(fixture.operation.join("result.json"), &result_bytes).unwrap();
        let mut terminal = parse_operation_terminal(
            &std::fs::read(fixture.operation.join("terminal.json")).unwrap(),
        )
        .unwrap();
        terminal["claim_sha256"] = operation_sha256(&bytes).into();
        terminal["result_sha256"] = operation_sha256(&result_bytes).into();
        std::fs::write(
            fixture.operation.join("terminal.json"),
            build_operation_terminal(&terminal).unwrap(),
        )
        .unwrap();
        let evidence = fixture.dir.path().join(&fixture.evidence);
        let mut investigation: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&evidence).unwrap()).unwrap();
        investigation["refs"][0]["sha256"] = operation_sha256(&bytes).into();
        std::fs::write(evidence, investigation.to_string()).unwrap();
        let state = fixture
            .dir
            .path()
            .join(".dev/pipeline/fixture/coordinator.json");
        let before = std::fs::read(&state).unwrap();
        let output = fixture.verify();
        assert!(output.contains("recovery owner is live"), "{output}");
        assert_eq!(before, std::fs::read(state).unwrap());
        assert!(!fixture
            .operation
            .parent()
            .unwrap()
            .join("lineages")
            .exists());
    }

    #[test]
    fn recovery_verifies_terminated_and_cleaned_from_records() {
        let mut fixture = RecoveryFixture::new();
        fixture.set_outcome(serde_json::json!({"kind":"terminated","reason":"start_evidence_rejected","cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":true}}));
        let output = fixture.verify();
        assert!(
            output.contains("terminal: RegressionTerminatedAndCleaned"),
            "{output}"
        );
        assert!(output.contains("recovery successor created"), "{output}");
    }

    #[test]
    fn recovery_verifies_observed_values_instead_of_investigation_claims() {
        let fixture = RecoveryFixture::new();
        let path = fixture.dir.path().join(&fixture.evidence);
        let mut investigation: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        investigation["expected_revision"] = 1.into();
        std::fs::write(&path, investigation.to_string()).unwrap();
        let output = fixture.verify();
        assert!(
            output.contains("recovery observed binding mismatch"),
            "{output}"
        );
        assert!(!output.contains("verified recovery facts"), "{output}");
        let coordinator = fixture
            .dir
            .path()
            .join(".dev/pipeline/fixture/coordinator.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&coordinator).unwrap()).unwrap();
        state["revision"] = 1.into();
        std::fs::write(coordinator, state.to_string()).unwrap();
        let output = fixture.verify();
        assert!(output.contains("expected_revision: 1"), "{output}");
        assert!(output.contains("terminal: NotStarted"), "{output}");
        assert!(output.contains("recovery successor created"), "{output}");
    }

    #[test]
    fn recovery_regression_driver_records_match_envelope() {
        use pipeline::coordinator::{
            ActiveAttempt, OperationRecoveryRequest, RecoveryOperationKind,
        };
        for guarded in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
            std::fs::write(
                root.join("Cargo.toml"),
                "[package]\nname = \"record-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .unwrap();
            std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
            let source = root.join(".dev/plans/fixture.prompt.md");
            let task = format!("{}-{:02}", 'T', 1);
            std::fs::write(&source, format!("## Status\n\nTask Final Commit: {}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p record-fixture --lib`\n", "a".repeat(40))).unwrap();
            let envelope = ActiveAttempt {
                attempt_id: "driver".into(),
                task_id: task.clone(),
                phase: "test".into(),
                process_id: Some(std::process::id()),
                process_birth: None,
                dispatch_claimed: true,
                route_binding: None,
            };
            let mut driver = guarded.then(|| RegressionDriver::new(envelope.clone(), 7));
            run_task_regressions(
                root,
                &source,
                &task,
                "run",
                "binding",
                driver.as_mut(),
                None,
            )
            .unwrap();
            if let Some(driver) = driver {
                driver.close(8).unwrap();
            }
            let operations =
                root.join(resolve_receipt_path(Some(&source), Some(&task), "operations").unwrap());
            let key = std::fs::read_dir(operations)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let attempt = std::fs::read_dir(key)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let claim =
                parse_operation_claim(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
            let terminal =
                parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap())
                    .unwrap();
            assert_eq!(
                claim["driver_attempt"],
                serde_json::json!(guarded.then_some(&envelope))
            );
            assert_eq!(
                claim["coordinator_revision"],
                serde_json::json!(guarded.then_some(7))
            );
            assert_eq!(
                terminal["driver_closure"],
                if guarded {
                    serde_json::json!({"driver_attempt":envelope,"closed_revision":8,"provider_not_launched":true})
                } else {
                    serde_json::Value::Null
                }
            );
            let binding = &claim["binding"];
            let request = OperationRecoveryRequest {
                expected_revision: 8,
                operation: RecoveryOperationKind::Regression,
                plan_scope: binding["plan_scope"].as_str().unwrap().into(),
                run_id: "run".into(),
                task_id: task,
                phase: "test".into(),
                predecessor_attempt_id: claim["attempt_id"].as_str().unwrap().into(),
                operation_key: claim["operation_key"].as_str().unwrap().into(),
                prompt_sha256: binding["prompt_sha256"].as_str().unwrap().into(),
                execution_binding_sha256: "binding".into(),
                commit: binding["commit"].as_str().unwrap().into(),
                recovery_evidence_sha256: String::new(),
            };
            assert!(
                verify_recovery_binding(&attempt, &request, &guarded.then_some(envelope)).is_ok()
            );
        }
    }

    #[test]
    fn recovery_checks_regression_records() {
        use pipeline::coordinator::{
            OperationRecoveryRequest, RecoveryOperationKind, RecoveryTerminalFact,
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"recovery-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
        let source = root.join(".dev/plans/fixture.prompt.md");
        let task = format!("{}-{:02}", 'T', 1);
        std::fs::write(&source, format!("## Status\n\nTask Final Commit: {}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p recovery-fixture --lib`\n", "a".repeat(40))).unwrap();
        run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
        let operations =
            root.join(resolve_receipt_path(Some(&source), Some(&task), "operations").unwrap());
        let key_dir = std::fs::read_dir(operations)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let attempt = std::fs::read_dir(key_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let claim =
            parse_operation_claim(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
        let binding = &claim["binding"];
        let request = OperationRecoveryRequest {
            expected_revision: 0,
            operation: RecoveryOperationKind::Regression,
            plan_scope: binding["plan_scope"].as_str().unwrap().into(),
            run_id: "run".into(),
            task_id: task,
            phase: "test".into(),
            predecessor_attempt_id: claim["attempt_id"].as_str().unwrap().into(),
            operation_key: claim["operation_key"].as_str().unwrap().into(),
            prompt_sha256: binding["prompt_sha256"].as_str().unwrap().into(),
            execution_binding_sha256: "binding".into(),
            commit: binding["commit"].as_str().unwrap().into(),
            recovery_evidence_sha256: String::new(),
        };
        assert!(verify_recovery_binding(&attempt, &request, &None).is_ok());
        for field in [
            "operation_key",
            "task_id",
            "run_id",
            "prompt_sha256",
            "execution_binding_sha256",
            "commit",
            "predecessor_attempt_id",
        ] {
            let mut value = serde_json::to_value(&request).unwrap();
            value[field] = "different".into();
            let changed: OperationRecoveryRequest = serde_json::from_value(value).unwrap();
            assert!(verify_recovery_binding(&attempt, &changed, &None)
                .unwrap_err()
                .contains(field));
        }
        let claim_bytes = std::fs::read(attempt.join("claim.json")).unwrap();
        let started_bytes = std::fs::read(attempt.join("started.json")).unwrap();
        let result_bytes = std::fs::read(attempt.join("result.json")).unwrap();
        let terminal_bytes = std::fs::read(attempt.join("terminal.json")).unwrap();
        for field in [
            "operation_key",
            "task_id",
            "run_id",
            "prompt_sha256",
            "execution_binding_sha256",
            "commit",
            "attempt_id",
            "original_lineage_id",
        ] {
            let mut altered = claim.clone();
            if matches!(
                field,
                "task_id" | "run_id" | "prompt_sha256" | "execution_binding_sha256" | "commit"
            ) {
                altered["binding"][field] = "different".into();
            } else {
                altered[field] = "different".into();
            }
            let altered_claim = build_operation_claim(&altered).unwrap();
            std::fs::write(attempt.join("claim.json"), &altered_claim).unwrap();
            let claim_hash = operation_sha256(&altered_claim);
            let mut started = parse_operation_started(&started_bytes).unwrap();
            let mut result = parse_operation_result(&result_bytes).unwrap();
            let mut terminal = parse_operation_terminal(&terminal_bytes).unwrap();
            for record in [&mut started, &mut result, &mut terminal] {
                for key in [
                    "binding",
                    "operation_key",
                    "attempt_id",
                    "original_lineage_id",
                    "predecessor_attempt_id",
                ] {
                    record[key] = altered[key].clone();
                }
                record["claim_sha256"] = claim_hash.clone().into();
            }
            let started = build_operation_started(&started).unwrap();
            std::fs::write(attempt.join("started.json"), &started).unwrap();
            let started_hash = operation_sha256(&started);
            result["started_sha256"] = started_hash.clone().into();
            terminal["started_sha256"] = started_hash.into();
            let result = build_operation_result(&result).unwrap();
            std::fs::write(attempt.join("result.json"), &result).unwrap();
            terminal["result_sha256"] = operation_sha256(&result).into();
            std::fs::write(
                attempt.join("terminal.json"),
                build_operation_terminal(&terminal).unwrap(),
            )
            .unwrap();
            assert!(
                verify_recovery_binding(&attempt, &request, &None).is_err(),
                "{field}"
            );
        }
        std::fs::write(attempt.join("claim.json"), &claim_bytes).unwrap();
        std::fs::write(attempt.join("started.json"), started_bytes).unwrap();
        std::fs::write(attempt.join("result.json"), result_bytes).unwrap();
        std::fs::write(attempt.join("terminal.json"), terminal_bytes).unwrap();
        let mut changed_claim = claim.clone();
        changed_claim["original_lineage_id"] = "different".into();
        std::fs::write(
            attempt.join("claim.json"),
            build_operation_claim(&changed_claim).unwrap(),
        )
        .unwrap();
        assert!(verify_recovery_binding(&attempt, &request, &None).is_err());
        changed_claim["schema_version"] = 0.into();
        std::fs::write(
            attempt.join("claim.json"),
            serde_json::to_vec(&changed_claim).unwrap(),
        )
        .unwrap();
        assert!(verify_recovery_binding(&attempt, &request, &None).is_err());
        std::fs::write(attempt.join("claim.json"), claim_bytes).unwrap();
        // This process recorded the claim, so it is the live owner. Only Linux
        // reads a process birth identity, and an owner without one is not alive.
        assert_eq!(claim["owner"]["pid"], u64::from(std::process::id()));
        assert_eq!(
            super::super::pipeline_driver::recovery_owner_alive(&claim["owner"]),
            cfg!(target_os = "linux")
        );
        let mut unknown_owner = claim["owner"].clone();
        unknown_owner["process_birth"] = serde_json::Value::Null;
        assert!(!super::super::pipeline_driver::recovery_owner_alive(
            &unknown_owner
        ));
        assert!(classify_recovery_terminal(&attempt, true).is_err());
        let mut result =
            parse_operation_result(&std::fs::read(attempt.join("result.json")).unwrap()).unwrap();
        let mut terminal =
            parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap())
                .unwrap();
        for outcome in [
            serde_json::json!({"kind":"exited","code":1}),
            serde_json::json!({"kind":"exited","code":null}),
            serde_json::json!({"kind":"unknown","stage":"wait","error":"failed"}),
            serde_json::json!({"kind":"unknown","stage":"parent_death","error":"owner died"}),
            serde_json::json!({"kind":"unknown","stage":"death_observed","error":"process died"}),
            serde_json::json!({"kind":"unknown","stage":"cleanup","error":"unconfirmed"}),
        ] {
            result["outcome"] = outcome;
            let bytes = build_operation_result(&result).unwrap();
            std::fs::write(attempt.join("result.json"), &bytes).unwrap();
            terminal["result_sha256"] = operation_sha256(&bytes).into();
            std::fs::write(
                attempt.join("terminal.json"),
                build_operation_terminal(&terminal).unwrap(),
            )
            .unwrap();
            assert!(classify_recovery_terminal(&attempt, false).is_err());
        }
        std::fs::remove_file(attempt.join("started.json")).unwrap();
        result["started_sha256"] = serde_json::Value::Null;
        terminal["started_sha256"] = serde_json::Value::Null;
        result["outcome"] = serde_json::json!({"kind":"terminated","reason":"start_evidence_rejected","cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":false}});
        let bytes = serde_json::to_vec(&result).unwrap();
        std::fs::write(attempt.join("result.json"), &bytes).unwrap();
        terminal["result_sha256"] = operation_sha256(&bytes).into();
        std::fs::write(
            attempt.join("terminal.json"),
            build_operation_terminal(&terminal).unwrap(),
        )
        .unwrap();
        assert!(classify_recovery_terminal(&attempt, false).is_err());
        for (outcome, expected) in [
            (
                serde_json::json!({"kind":"not_started","stage":"spawn","error":"failed","provider_not_launched":true}),
                RecoveryTerminalFact::NotStarted,
            ),
            (
                serde_json::json!({"kind":"terminated","reason":"start_evidence_rejected","cleanup":{"owner_pid":1,"process_birth":null,"containment":"windows_job","confirmed_empty":true}}),
                RecoveryTerminalFact::RegressionTerminatedAndCleaned,
            ),
        ] {
            result["outcome"] = outcome;
            let bytes = build_operation_result(&result).unwrap();
            std::fs::write(attempt.join("result.json"), &bytes).unwrap();
            terminal["result_sha256"] = operation_sha256(&bytes).into();
            std::fs::write(
                attempt.join("terminal.json"),
                build_operation_terminal(&terminal).unwrap(),
            )
            .unwrap();
            assert_eq!(
                classify_recovery_terminal(&attempt, false).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn recovery_records_refuse_missing_and_malformed_claim() {
        let directory = tempfile::tempdir().unwrap();
        assert!(inspect_recovery_records(directory.path())
            .unwrap_err()
            .contains("claim.json unavailable"));
        std::fs::write(directory.path().join("claim.json"), b"{}").unwrap();
        assert!(inspect_recovery_records(directory.path())
            .unwrap_err()
            .contains("invalid claim"));
    }

    fn binding() -> serde_json::Value {
        serde_json::json!({"schema_version": 1, "canonical_worktree": "/work", "canonical_prompt_path": "/work/plan", "plan_scope": "plan", "run_id": "run", "task_id": "task", "phase": "test", "commit": "commit", "prompt_sha256": "prompt", "execution_binding_sha256": "execution", "baseline_sha256": "baseline", "authority": {"kind": "regression", "argv": ["test"], "acceptance_sha256": "acceptance"}})
    }

    #[test]
    fn operation_records_are_closed() {
        let common = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding(),"operation_key":"key","attempt_id":"attempt","original_lineage_id":"lineage","predecessor_attempt_id":null});
        let cases: &[(
            &str,
            serde_json::Value,
            fn(&serde_json::Value) -> Result<Vec<u8>, String>,
            fn(&[u8]) -> Result<serde_json::Value, String>,
        )] = &[
            (
                "claim",
                serde_json::json!({"owner":{"pid":1,"process_birth":null},"driver_attempt":null,"coordinator_revision":null}),
                build_operation_claim,
                parse_operation_claim,
            ),
            (
                "started",
                serde_json::json!({"claim_sha256":"hash","process":{"pid":1,"process_birth":null}}),
                build_operation_started,
                parse_operation_started,
            ),
            (
                "result",
                serde_json::json!({"claim_sha256":"hash","started_sha256":null,"outcome":{"kind":"exited","code":0},"duration_ms":1,"stdout":{"path":"stdout.out","sha256":"hash"},"stderr":{"path":"stderr.out","sha256":"hash"}}),
                build_operation_result,
                parse_operation_result,
            ),
            (
                "terminal",
                serde_json::json!({"claim_sha256":"hash","started_sha256":null,"result_sha256":"hash","driver_closure":null}),
                build_operation_terminal,
                parse_operation_terminal,
            ),
        ];
        for (kind, extra, build, parse) in cases {
            let mut value = common.clone();
            value["record_kind"] = (*kind).into();
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let bytes = build(&value).unwrap();
            assert_eq!(parse(&bytes).unwrap(), value);
            let duplicate =
                String::from_utf8(bytes)
                    .unwrap()
                    .replacen('{', "{\"schema_version\":1,", 1);
            assert!(parse(duplicate.as_bytes()).is_err());
            value["schema_version"] = 2.into();
            assert!(parse(&serde_json::to_vec(&value).unwrap()).is_err());
        }
    }

    #[test]
    fn operation_path_and_exclusive_files() {
        let source = Path::new(".dev/plans/fix-one.prompt.md");
        let task = format!("{}-{:02}", 'T', 1);
        let path = operation_attempt_path(source, &task, "key", "attempt").unwrap();
        assert_eq!(
            path,
            PathBuf::from(format!(
                ".dev/pipeline/fix-one/{task}/operations/key/attempt"
            ))
        );
        assert!(operation_attempt_path(source, &task, "../key", "attempt").is_err());
        assert!(operation_attempt_path(source, &task, "key", "..\\attempt").is_err());
        let temp = std::env::temp_dir().join(format!(
            "gal-operation-{}-{}",
            std::process::id(),
            gal_foundation::time::now_timestamp().replace(':', "-")
        ));
        for name in [
            "claim.json",
            "started.json",
            "result.json",
            "terminal.json",
            "stdout.out",
            "stderr.out",
        ] {
            drop(operation_create_file(&temp, name).unwrap());
            assert!(operation_create_file(&temp, name).is_err());
        }
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn operation_binding_key_and_closed_fields() {
        let value = binding();
        let key = operation_key(&value).unwrap();
        assert_eq!(key, operation_key(&value).unwrap());
        for field in ["run_id", "task_id", "commit"] {
            let mut changed = value.clone();
            changed[field] = "changed".into();
            assert_ne!(key, operation_key(&changed).unwrap());
        }
        let mut changed = value.clone();
        changed["authority"]["argv"] = serde_json::json!(["test", "--bins"]);
        assert_ne!(key, operation_key(&changed).unwrap());
        changed = value.clone();
        changed["extra"] = true.into();
        assert!(operation_key(&changed).is_err());
        changed = value.clone();
        changed.as_object_mut().unwrap().remove("run_id");
        assert!(operation_key(&changed).is_err());
        changed = value.clone();
        changed["schema_version"] = 2.into();
        assert!(operation_key(&changed).is_err());
        let text = serde_json::to_string(&value).unwrap();
        let duplicate = text.replacen("{", "{\"run_id\":\"duplicate\",", 1);
        assert!(parse_operation_binding(duplicate.as_bytes()).is_err());
    }
}

fn operation_validated_attempts(
    directory: &Path,
    key: &str,
    binding: &serde_json::Value,
    require_success: bool,
    predecessor: Option<&str>,
) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("operation directory: {error}")),
    };
    let mut validated = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if entry.file_name() == "lineages" || predecessor.is_some_and(|id| entry.file_name() == id)
        {
            continue;
        }
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            return Err(format!("invalid operation attempt: {}", path.display()));
        }
        let read = |name: &str| {
            std::fs::read(path.join(name))
                .map_err(|e| format!("operation {name} missing or unreadable: {e}"))
        };
        let claim_bytes = read("claim.json")?;
        let claim =
            parse_operation_claim(&claim_bytes).map_err(|e| format!("invalid claim: {e}"))?;
        let terminal_bytes =
            read("terminal.json").map_err(|e| format!("unfinished operation: {e}"))?;
        let terminal = parse_operation_terminal(&terminal_bytes)
            .map_err(|e| format!("invalid terminal: {e}"))?;
        let result_bytes = read("result.json")?;
        let result =
            parse_operation_result(&result_bytes).map_err(|e| format!("invalid result: {e}"))?;
        let attempt = entry.file_name().to_string_lossy().into_owned();
        for record in [&claim, &result, &terminal] {
            if record["binding"] != *binding
                || record["operation_key"] != key
                || record["attempt_id"] != attempt
                || record["original_lineage_id"] != claim["original_lineage_id"]
                || record["predecessor_attempt_id"] != claim["predecessor_attempt_id"]
            {
                return Err("operation binding or lineage mismatch".into());
            }
        }
        let claim_hash = operation_sha256(&claim_bytes);
        if result["claim_sha256"] != claim_hash
            || terminal["claim_sha256"] != claim_hash
            || terminal["result_sha256"] != operation_sha256(&result_bytes)
            || terminal["started_sha256"] != result["started_sha256"]
        {
            return Err("operation record digest mismatch".into());
        }
        if let Some(started_hash) = result["started_sha256"].as_str() {
            let bytes = read("started.json")?;
            let started =
                parse_operation_started(&bytes).map_err(|e| format!("invalid started: {e}"))?;
            if operation_sha256(&bytes) != started_hash
                || started["claim_sha256"] != claim_hash
                || started["binding"] != *binding
                || started["operation_key"] != key
                || started["attempt_id"] != attempt
                || started["original_lineage_id"] != claim["original_lineage_id"]
                || started["predecessor_attempt_id"] != claim["predecessor_attempt_id"]
            {
                return Err("operation started digest or lineage mismatch".into());
            }
        } else if path.join("started.json").exists() {
            return Err("unexpected operation started record".into());
        }
        for name in ["stdout", "stderr"] {
            let filename = format!("{name}.out");
            if result[name]["path"] != filename
                || result[name]["sha256"] != operation_sha256(&read(&filename)?)
            {
                return Err(format!("operation {name} output hash mismatch"));
            }
        }
        if require_success
            && (result["outcome"]["kind"] != "exited" || result["outcome"]["code"] != 0)
        {
            return Err("operation result has nonzero or unknown exit".into());
        }
        validated.push(path);
    }
    if require_success && validated.len() > 1 {
        return Err("duplicate reusable operation results".into());
    }
    Ok(validated)
}

fn operation_reusable(
    directory: &Path,
    key: &str,
    binding: &serde_json::Value,
) -> Result<bool, String> {
    Ok(operation_validated_attempts(directory, key, binding, true, None)?.len() == 1)
}

fn regression_identity(workdir: &Path, source: &Path) -> Result<(String, String), String> {
    match read_preflight_pin(workdir, source) {
        Ok(pin) => Ok(match read_execution_binding(workdir, source)? {
            Some(digest) => (pin.run_id, digest),
            None => ("unpinned".into(), "unpinned".into()),
        }),
        Err(super::pipeline_preflight::PinError::Missing) => {
            Ok(("unpinned".into(), "unpinned".into()))
        }
        Err(error) => Err(format!("invalid preflight pin: {error:?}")),
    }
}

fn read_execution_binding(workdir: &Path, source: &Path) -> Result<Option<String>, String> {
    let path = workdir.join(resolve_receipt_path(
        Some(source),
        None,
        "preflight.receipt.md",
    )?);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut values = text.lines().filter_map(|line| {
        line.strip_prefix("execution_binding_sha256:")
            .map(str::trim)
    });
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some()
        || value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("invalid execution binding".into());
    }
    Ok(Some(value.to_owned()))
}

#[derive(Debug, Clone)]
pub(super) struct RecoverySuccessor {
    pub operation_key: String,
    pub attempt_id: String,
    pub original_lineage_id: String,
    pub predecessor_attempt_id: String,
}

/// The in-process release of one fix redispatch. Only the driver builds it,
/// the same way as `RegressionDriver.fix_successor`, so a direct command line
/// call of `gal pipeline --phase implement --fix` is never released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FixReplayRelease {
    /// The `fix_fingerprint` of the executor-redispatch record.
    pub fingerprint: String,
    pub task: String,
    pub phase: String,
    /// The record names the last ended attempt of this task and phase, the
    /// evidence of that attempt is not a pass, and HEAD has not moved since
    /// that attempt started.
    pub last_attempt_holds: bool,
    /// `triage` returned a redispatch and the driver created the
    /// `<seq>.released` marker with a create-new write.
    pub marker_created: bool,
}

/// Whether the fix-mode replay check releases this dispatch. The four release
/// conditions must all hold. Without the in-process release it never does.
pub(super) fn fix_replay_released(
    release: Option<&FixReplayRelease>,
    fingerprint: &str,
    task: &str,
) -> bool {
    release.is_some_and(|release| {
        release.fingerprint == fingerprint
            && release.task == task
            && release.phase == "fix"
            && release.last_attempt_holds
            && release.marker_created
    })
}

/// The fix operation of one guarded attempt, from its claim until its result.
struct FixOperation {
    attempt_dir: PathBuf,
    base: serde_json::Value,
    claim_sha256: String,
    started: std::time::Instant,
    crossed: bool,
    host: bool,
}

/// Kind of one failed `pipeline_inner_body` exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PhaseFailure {
    /// Refused before the executor started.
    Refused,
    /// The payload has a format problem.
    Format,
    /// The executor failed or the write-back path failed apart from the payload.
    Executor,
    /// The route could not be resolved. Carries the dispatch reason.
    RouteUnresolvable(String),
    /// Not a triage failure. The current behavior stays.
    Unclassified,
    /// The two-round format repair budget is used up.
    RepairRoundsExhausted,
}

/// Result of `pipeline_inner_body`. A failed exit always carries its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PhaseExit {
    code: ExitCode,
    failure: Option<PhaseFailure>,
}

impl PhaseExit {
    pub(super) fn success(code: ExitCode) -> Self {
        Self {
            code,
            failure: None,
        }
    }

    pub(super) fn failure(code: ExitCode, failure: PhaseFailure) -> Self {
        Self {
            code,
            failure: Some(failure),
        }
    }

    fn code(&self) -> ExitCode {
        self.code
    }
}

/// Exit of a step that ran before the executor started.
fn pre_dispatch_exit(code: ExitCode) -> PhaseExit {
    if code == ExitCode::Success {
        PhaseExit::success(code)
    } else {
        PhaseExit::failure(code, PhaseFailure::Refused)
    }
}

/// Routing reasons that mean the route could not be resolved, per dispatch mode.
/// Host mode opens the host attempt before it reads the routing table, so only
/// `routing-invalid` can happen there.
fn route_unresolvable_reason(reason: Option<&str>, host: bool) -> Option<String> {
    let reason = reason?;
    let unresolvable = if host {
        reason == "routing-invalid"
    } else {
        matches!(reason, "no-routing" | "routing-invalid")
    };
    unresolvable.then(|| reason.to_owned())
}

/// Executor terminal states that allow a same-role redispatch.
pub(super) const REDISPATCHABLE_TERMINAL_STATES: [&str; 7] = [
    "timeout",
    "timeout-no-output",
    "timeout-midrun",
    "disconnected-partial",
    "unavailable",
    "no-receipt",
    "no-writeback",
];

/// Kind of a failed dispatch result, read from its exit, terminal state and
/// reason. Returns `None` when the dispatch itself succeeded.
fn dispatch_result_failure(
    exit_code: u8,
    terminal_state: Option<&str>,
    reason: Option<&str>,
    host: bool,
) -> Option<PhaseFailure> {
    if exit_code == 0 {
        return None;
    }
    Some(match terminal_state {
        Some(state) if REDISPATCHABLE_TERMINAL_STATES.contains(&state) => PhaseFailure::Executor,
        Some(_) => PhaseFailure::Unclassified,
        None => route_unresolvable_reason(reason, host)
            .map(PhaseFailure::RouteUnresolvable)
            .unwrap_or(PhaseFailure::Unclassified),
    })
}

/// Why `prepare_bounded_phase_receipt` refused a receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BoundedReceiptError {
    /// The receipt has a format problem, such as a bad `Verdict` value.
    Format(String),
    /// A scope gap or a binding mismatch. Not a triage failure.
    Unclassified(String),
}

impl BoundedReceiptError {
    pub(super) fn phase_failure(&self) -> PhaseFailure {
        match self {
            Self::Format(_) => PhaseFailure::Format,
            Self::Unclassified(_) => PhaseFailure::Unclassified,
        }
    }
}

impl std::fmt::Display for BoundedReceiptError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Format(message) | Self::Unclassified(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for BoundedReceiptError {
    fn from(message: String) -> Self {
        Self::Format(message)
    }
}

impl From<&str> for BoundedReceiptError {
    fn from(message: &str) -> Self {
        Self::Format(message.to_owned())
    }
}

impl From<pipeline::task_spec::VerdictError> for BoundedReceiptError {
    fn from(error: pipeline::task_spec::VerdictError) -> Self {
        Self::Format(error.verdict_message().to_owned())
    }
}

impl From<BoundedReceiptError> for String {
    fn from(error: BoundedReceiptError) -> Self {
        error.to_string()
    }
}

pub(super) struct RegressionDriver {
    pub skip_regressions: bool,
    attempt: pipeline::coordinator::ActiveAttempt,
    revision: u64,
    provider_not_launched: bool,
    failure: Option<PhaseFailure>,
    pending: Vec<(PathBuf, serde_json::Value)>,
    fix: Option<FixOperation>,
    pub(super) fix_successor: Option<RecoverySuccessor>,
    pub(super) fix_release: Option<FixReplayRelease>,
    fix_fingerprint: Option<String>,
}

impl RegressionDriver {
    pub(super) fn new(attempt: pipeline::coordinator::ActiveAttempt, revision: u64) -> Self {
        Self {
            attempt,
            revision,
            skip_regressions: false,
            provider_not_launched: true,
            failure: None,
            pending: Vec::new(),
            fix: None,
            fix_successor: None,
            fix_release: None,
            fix_fingerprint: None,
        }
    }

    /// The stable authority fingerprint of the last fix dispatch.
    pub(super) fn dispatched_fix_fingerprint(&self) -> Option<&str> {
        self.fix_fingerprint.as_deref()
    }

    /// Kind of the last failed phase exit, or `None` after a success.
    pub(super) fn phase_failure(&self) -> Option<&PhaseFailure> {
        self.failure.as_ref()
    }

    pub(super) fn attempt_phase(&self) -> &str {
        &self.attempt.phase
    }

    /// Claim the fix operation before the authority fingerprint is consumed.
    /// A recovery successor reuses the lineage of its predecessor and must
    /// carry the same operation key.
    fn begin_fix_operation(
        &mut self,
        workdir: &Path,
        source: &Path,
        task: &str,
        binding: serde_json::Value,
        host: bool,
    ) -> Result<(), String> {
        use std::io::Write;
        let key = operation_key(&binding)?;
        let recovery = self.fix_successor.clone();
        if recovery
            .as_ref()
            .is_some_and(|identity| identity.operation_key != key)
        {
            return Err("fix authority or baseline differs from the predecessor operation".into());
        }
        static NEXT_FIX_ATTEMPT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_FIX_ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let attempt = recovery
            .as_ref()
            .map(|identity| identity.attempt_id.clone())
            .unwrap_or_else(|| format!("{}-{stamp}-{sequence}", std::process::id()));
        let attempt_dir = workdir.join(operation_attempt_path(source, task, &key, &attempt)?);
        if recovery.is_some() {
            std::fs::create_dir(&attempt_dir).map_err(|e| e.to_string())?;
        }
        let lineage = recovery
            .as_ref()
            .map(|identity| identity.original_lineage_id.clone())
            .unwrap_or_else(|| attempt.clone());
        let predecessor = recovery
            .as_ref()
            .map(|identity| identity.predecessor_attempt_id.clone());
        let mut common = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":attempt,"original_lineage_id":lineage,"predecessor_attempt_id":predecessor});
        common["owner"] = serde_json::json!({"pid":std::process::id(),"process_birth":dispatch::dispatch::process_birth_identity(std::process::id())});
        common["driver_attempt"] = serde_json::json!(self.attempt);
        common["coordinator_revision"] = serde_json::json!(self.revision);
        let claim = build_operation_claim(&common)?;
        let mut file = operation_create_file(&attempt_dir, "claim.json")?;
        file.write_all(&claim)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        let mut base = common;
        for field in ["owner", "driver_attempt", "coordinator_revision"] {
            base.as_object_mut().unwrap().remove(field);
        }
        self.fix = Some(FixOperation {
            attempt_dir,
            base,
            claim_sha256: operation_sha256(&claim),
            started: std::time::Instant::now(),
            crossed: false,
            host,
        });
        #[cfg(test)]
        recovery_stage("fix claim saved")?;
        Ok(())
    }

    /// Record that the provider launch or the host OPEN begins. From here on
    /// a missing terminal fact never proves that the fix did not start.
    fn mark_fix_boundary(&mut self) {
        if let Some(fix) = self.fix.as_mut() {
            fix.crossed = true;
            self.provider_not_launched = false;
        }
    }

    /// Publish the result of the fix operation. A fix that stopped before the
    /// boundary is the only one recorded as not started.
    fn finish_fix_operation(&mut self, succeeded: bool) -> Result<(), String> {
        use std::io::Write;
        let Some(fix) = self.fix.take() else {
            return Ok(());
        };
        let outcome = match (fix.crossed, succeeded) {
            (false, false) => {
                serde_json::json!({"kind":"not_started","stage":"pre_provider","error":"the fix stopped before the provider boundary","provider_not_launched":true})
            }
            (true, true) if !fix.host => serde_json::json!({"kind":"exited","code":0}),
            (crossed, _) => {
                serde_json::json!({"kind":"unknown","stage":if crossed {"provider_boundary"} else {"pre_provider"},"error":if crossed {"the provider boundary was crossed"} else {"the fix returned without reaching the provider boundary"}})
            }
        };
        let mut record = fix.base.clone();
        record["record_kind"] = "result".into();
        record["claim_sha256"] = fix.claim_sha256.clone().into();
        record["started_sha256"] = serde_json::Value::Null;
        record["outcome"] = outcome;
        record["duration_ms"] = (fix.started.elapsed().as_millis() as u64).into();
        record["stdout"] = serde_json::Value::Null;
        record["stderr"] = serde_json::Value::Null;
        let bytes = build_operation_result(&record)?;
        let mut file = operation_create_file(&fix.attempt_dir, "result.json")?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        #[cfg(test)]
        recovery_stage("fix result saved")?;
        let mut terminal = fix.base;
        terminal["record_kind"] = "terminal".into();
        terminal["claim_sha256"] = fix.claim_sha256.into();
        terminal["started_sha256"] = serde_json::Value::Null;
        terminal["result_sha256"] = operation_sha256(&bytes).into();
        terminal["driver_closure"] = serde_json::Value::Null;
        self.pending.push((fix.attempt_dir, terminal));
        Ok(())
    }

    pub(super) fn close(self, closed_revision: u64) -> Result<(), String> {
        use std::io::Write;
        for (directory, mut terminal) in self.pending {
            terminal["driver_closure"] = serde_json::json!({"driver_attempt":self.attempt,"closed_revision":closed_revision,"provider_not_launched":self.provider_not_launched});
            let bytes = build_operation_terminal(&terminal)?;
            let mut file = operation_create_file(&directory, "terminal.json")?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

pub(super) const REGRESSION_STOP_MS: u64 = 295_000;
pub(super) const REGRESSION_DEADLINE_MS: u64 = 300_000;

#[derive(Clone)]
pub(super) struct TestDemand {
    // Read only by RegressionBudget::validate, which stays because the name validate has other definitions in the workspace, and the caller scan refuses a task diff that deletes a function with a non-unique name.
    #[allow(dead_code)]
    duration_ms: Option<u64>,
    cpu: u64,
    memory_mib: u64,
    heavy: bool,
    conflicts: BTreeSet<String>,
}

impl Default for TestDemand {
    fn default() -> Self {
        Self {
            duration_ms: None,
            cpu: 1,
            memory_mib: 512,
            heavy: false,
            conflicts: BTreeSet::new(),
        }
    }
}

#[derive(Default)]
// Stays because its only function, parse, has a name with other definitions in the workspace, and the caller scan refuses a task diff that deletes a function with a non-unique name.
#[allow(dead_code)]
struct TestResources {
    // Isolated cases must declare conflicts for shared ports and writable paths
    // outside the per-case directories.
    isolated: bool,
    cases: BTreeMap<String, TestDemand>,
    programs: BTreeMap<String, TestDemand>,
}

impl TestResources {
    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn parse(block: &str) -> Result<Self, String> {
        let declaration = super::cargo_test_commands::task_commands(block, "Test Resources");
        let declaration = declaration.join("\n");
        let declaration = declaration.trim();
        if declaration.is_empty() {
            return Ok(Self::default());
        }
        if declaration == "isolated" {
            return Ok(Self {
                isolated: true,
                ..Self::default()
            });
        }
        let invalid = || "scope-gap: invalid Test Resources declaration".to_owned();
        let value = operation_parse_json(declaration.as_bytes()).map_err(|_| invalid())?;
        let fields = value.as_object().ok_or_else(invalid)?;
        if fields
            .keys()
            .any(|key| !matches!(key.as_str(), "isolated" | "cases" | "programs"))
        {
            return Err(invalid());
        }
        let demands = |field, opaque| -> Result<BTreeMap<String, TestDemand>, String> {
            let Some(entries) = fields.get(field) else {
                return Ok(BTreeMap::new());
            };
            entries
                .as_object()
                .ok_or_else(invalid)?
                .iter()
                .map(|(name, value)| Ok((name.clone(), TestDemand::parse(value, opaque)?)))
                .collect()
        };
        Ok(Self {
            isolated: fields
                .get("isolated")
                .map_or(Ok(false), |value| value.as_bool().ok_or_else(invalid))?,
            cases: demands("cases", false)?,
            programs: demands("programs", true)?,
        })
    }
}

impl TestDemand {
    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn parse(value: &serde_json::Value, opaque: bool) -> Result<Self, String> {
        let invalid = || "scope-gap: invalid Test Resources estimate or conflict key".to_owned();
        let fields = value.as_object().ok_or_else(invalid)?;
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "duration_ms" | "cpu" | "memory_mib" | "heavy" | "conflicts"
            )
        }) {
            return Err(invalid());
        }
        let quantity = |key| {
            fields
                .get(key)
                .map(|value| value.as_u64().filter(|n| *n > 0).ok_or_else(invalid))
                .transpose()
        };
        let duration_ms = quantity("duration_ms")?;
        let cpu = quantity("cpu")?;
        let memory_mib = quantity("memory_mib")?;
        let heavy = fields
            .get("heavy")
            .map(|value| value.as_bool().ok_or_else(invalid))
            .transpose()?;
        if opaque
            && (duration_ms.is_none() || cpu.is_none() || memory_mib.is_none() || heavy.is_none())
        {
            return Err(
                "scope-gap: opaque program requires duration, CPU, memory and heavy-test estimates"
                    .into(),
            );
        }
        let conflicts = fields
            .get("conflicts")
            .map(|value| {
                value
                    .as_array()
                    .ok_or_else(invalid)?
                    .iter()
                    .map(|key| {
                        key.as_str()
                            .filter(|key| !key.trim().is_empty() && *key == key.trim())
                            .map(str::to_owned)
                            .ok_or_else(invalid)
                    })
                    .collect::<Result<BTreeSet<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        let defaults = Self::default();
        Ok(Self {
            duration_ms,
            cpu: cpu.unwrap_or(defaults.cpu),
            memory_mib: memory_mib.unwrap_or(defaults.memory_mib),
            heavy: heavy.unwrap_or(defaults.heavy),
            conflicts,
        })
    }
}

pub(super) struct RegressionBudget {
    pub(super) cpu: u64,
    memory_mib: u64,
    _lease: std::fs::File,
}

impl RegressionBudget {
    /// Sizes the capacity of one engine scope from the machine config and the CPU count, then
    /// takes it through `engine_budget_acquire_with`. A malformed config is an error, and no
    /// lock is taken.
    pub(super) fn engine_budget_acquire(
        scope_dir: &Path,
        wait_ms: &std::sync::atomic::AtomicU64,
    ) -> Result<Self, String> {
        let config = super::test_run_capacity::load_test_run_config()?;
        let cpus = std::thread::available_parallelism()
            .ok()
            .map(std::num::NonZeroUsize::get);
        let capacity = super::test_run_capacity::test_run_unit_capacity(cpus, config);
        Self::engine_budget_acquire_with(scope_dir, wait_ms, capacity)
    }

    /// Takes the capacity budget of one engine scope directory, waiting behind any other holder.
    /// Time spent waiting is added to `wait_ms`. When another holder has the budget, a
    /// `TEST_RUN_WAIT: capacity budget` line goes to stderr before the wait blocks. Each acquire
    /// reports its capacity and the source of both values on stderr.
    pub(super) fn engine_budget_acquire_with(
        scope_dir: &Path,
        wait_ms: &std::sync::atomic::AtomicU64,
        capacity: super::test_run_capacity::TestRunCapacity,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(scope_dir).map_err(|e| e.to_string())?;
        let path = scope_dir.join(format!(
            "regression-capacity-{}.lock",
            operation_sha256(b"test-engine")
        ));
        let lease = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| e.to_string())?;
        let started = Instant::now();
        if fs2::FileExt::try_lock_exclusive(&lease).is_err() {
            eprintln!("TEST_RUN_WAIT: capacity budget");
            fs2::FileExt::lock_exclusive(&lease).map_err(|e| e.to_string())?;
        }
        wait_ms.fetch_add(
            started.elapsed().as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        eprintln!(
            "TEST_RUN_CAPACITY: unit_capacity={} unit_capacity_source={} memory_mib={} memory_mib_source={}",
            capacity.cpu, capacity.cpu_source, capacity.memory_mib, capacity.memory_source
        );
        Ok(Self {
            cpu: capacity.cpu,
            memory_mib: capacity.memory_mib,
            _lease: lease,
        })
    }

    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn acquire(root: &Path, source: &Path, run: &str) -> Result<Self, String> {
        let directory = root.join(resolve_receipt_path(Some(source), None, "")?);
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let path = directory.join(format!(
            "regression-capacity-{}.lock",
            operation_sha256(run.as_bytes())
        ));
        let lease = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| e.to_string())?;
        fs2::FileExt::try_lock_exclusive(&lease).map_err(|e| {
            format!("same-run regression capacity is held by another coordinator: {e}")
        })?;
        let cpu = std::thread::available_parallelism().map_or(1, |n| n.get().min(3)) as u64;
        Ok(Self {
            cpu,
            memory_mib: 1536,
            _lease: lease,
        })
    }

    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn validate(&self, unit: &BoundedTestUnit, history: &BTreeSet<String>) -> Result<(), String> {
        let demand = &unit.demand;
        let label = unit.argv.join(" ");
        if demand
            .duration_ms
            .is_some_and(|ms| ms >= REGRESSION_STOP_MS)
            || unit.binding["authority"]["acceptance_sha256"]
                .as_str()
                .is_some_and(|digest| history.contains(digest))
        {
            return Err(format!(
                "scope-gap: test unit reaches the {REGRESSION_STOP_MS} ms stop budget: {label}"
            ));
        }
        if demand.cpu > self.cpu || demand.memory_mib > self.memory_mib {
            return Err(format!(
                "scope-gap: test unit exceeds run capacity: {label}"
            ));
        }
        Ok(())
    }

    fn blocked_by(
        &self,
        unit: &BoundedTestUnit,
        active: &[&BoundedTestUnit],
    ) -> Option<&'static str> {
        if active.is_empty() {
            return None;
        }
        let demand = &unit.demand;
        if !unit.isolated || active.iter().any(|other| !other.isolated) {
            return Some("shared test resources");
        }
        if active
            .iter()
            .any(|other| !demand.conflicts.is_disjoint(&other.demand.conflicts))
        {
            return Some("test resource conflict");
        }
        if demand.heavy && active.iter().any(|other| other.demand.heavy) {
            return Some("heavy-test capacity");
        }
        if demand.cpu + active.iter().map(|other| other.demand.cpu).sum::<u64>() > self.cpu {
            return Some("CPU capacity");
        }
        if demand.memory_mib
            + active
                .iter()
                .map(|other| other.demand.memory_mib)
                .sum::<u64>()
            > self.memory_mib
        {
            return Some("memory capacity");
        }
        None
    }
}

// The engine build still constructs this struct, but the fields program, program_sha256, cwd, environment and case have no reader since the old loop was removed. Dropping them needs an edit to test_engine_build.rs, which is outside this task allowlist.
#[allow(dead_code)]
pub(super) struct BoundedTestUnit {
    pub(super) binding: serde_json::Value,
    pub(super) program: PathBuf,
    pub(super) program_sha256: String,
    pub(super) cwd: PathBuf,
    pub(super) argv: Vec<String>,
    pub(super) environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    pub(super) case: Option<String>,
    pub(super) demand: TestDemand,
    pub(super) isolated: bool,
}

fn set_regression_env(
    environment: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
    name: &str,
    value: impl Into<std::ffi::OsString>,
) {
    environment.retain(|(key, _)| {
        if cfg!(windows) {
            !key.to_string_lossy().eq_ignore_ascii_case(name)
        } else {
            key != name
        }
    });
    environment.push((name.into(), value.into()));
}

fn isolate_regression_case(
    attempt: &Path,
    environment: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
) -> Result<(), String> {
    if let Some(home) = dirs::home_dir() {
        for (name, directory) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
            if !environment
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case(name))
            {
                set_regression_env(environment, name, home.join(directory));
            }
        }
    }
    for (directory, variables) in [
        ("home", &["HOME", "USERPROFILE"][..]),
        ("temp", &["TMP", "TEMP", "TMPDIR"]),
        ("target", &["CARGO_TARGET_DIR"]),
        ("config", &["APPDATA", "XDG_CONFIG_HOME"]),
        ("cache", &["LOCALAPPDATA", "XDG_CACHE_HOME"]),
        ("data", &["XDG_DATA_HOME"]),
        ("state", &["XDG_STATE_HOME"]),
    ] {
        let path = attempt.join(directory);
        std::fs::create_dir(&path).map_err(|e| e.to_string())?;
        for variable in variables {
            set_regression_env(environment, variable, path.as_os_str());
        }
    }
    Ok(())
}

pub(super) fn schedule_regression_units(
    budget: &RegressionBudget,
    units: &[(&str, BoundedTestUnit)],
    // Called on the scheduler thread for each unit, in admission order, before
    // its worker starts.
    mut admit: impl FnMut(usize),
    execute: impl Fn(usize) -> Result<PathBuf, String> + Sync,
) -> Result<Vec<Result<PathBuf, String>>, String> {
    println!(
        "REGRESSION CAPACITY: slots={} estimated_cpu={} estimated_memory_mib={} heavy=1",
        budget.cpu, budget.cpu, budget.memory_mib
    );
    let queued_at = Instant::now();
    std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::channel();
        let mut pending: BTreeSet<_> = (0..units.len()).collect();
        let mut waiting = BTreeSet::new();
        let mut active = BTreeMap::new();
        let mut paths: Vec<Option<Result<PathBuf, String>>> =
            (0..units.len()).map(|_| None).collect();
        while !pending.is_empty() || !active.is_empty() {
            loop {
                let running: Vec<_> = active.values().copied().collect();
                let next = pending.iter().copied().find(|&index| {
                    let unit = &units[index].1;
                    let Some(reason) = budget.blocked_by(unit, &running) else {
                        return true;
                    };
                    if waiting.insert(index) {
                        println!("REGRESSION QUEUED: {} reason={reason}", unit.argv.join(" "));
                    }
                    false
                });
                let Some(index) = next else {
                    break;
                };
                pending.remove(&index);
                let unit = &units[index].1;
                active.insert(index, unit);
                println!(
                    "REGRESSION ADMITTED: {} active={} estimated_cpu={} estimated_memory_mib={} heavy={} queue_ms={}",
                    unit.argv.join(" "),
                    active.len(),
                    active.values().map(|unit| unit.demand.cpu).sum::<u64>(),
                    active.values().map(|unit| unit.demand.memory_mib).sum::<u64>(),
                    active.values().filter(|unit| unit.demand.heavy).count(),
                    queued_at.elapsed().as_millis()
                );
                let send = send.clone();
                let execute = &execute;
                admit(index);
                scope.spawn(move || {
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(index)))
                            .unwrap_or_else(|_| Err("bounded regression worker panicked".into()));
                    let _ = send.send((index, result));
                });
            }
            let (index, result) = receive.recv().map_err(|e| e.to_string())?;
            active.remove(&index);
            paths[index] = Some(result);
        }
        paths
            .into_iter()
            .map(|path| path.ok_or_else(|| "bounded regression unit was not scheduled".into()))
            .collect()
    })
}

fn bounded_binding(
    root: &Path,
    source: &Path,
    task: &str,
    body: &str,
    run: &str,
    execution: &str,
    commit: &str,
    argv: &[String],
    inputs: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({"schema_version":1,
        "canonical_worktree":std::fs::canonicalize(root).map_err(|e| e.to_string())?.to_string_lossy(),
        "canonical_prompt_path":std::fs::canonicalize(source).map_err(|e| e.to_string())?.to_string_lossy(),
        "plan_scope":resolve_scope(source)?,"run_id":run,"task_id":task,"phase":"test","commit":commit,
        "prompt_sha256":operation_sha256(body.as_bytes()),"execution_binding_sha256":execution,
        "baseline_sha256":operation_sha256(commit.as_bytes()),
        "authority":{"kind":"regression","argv":argv,"acceptance_sha256":operation_sha256(&serde_json::to_vec(inputs).map_err(|e| e.to_string())?)}}))
}

/// Same-run baseline reuse references the original immutable owner. It never
/// rewrites the original task binding or manufactures a second execution result.
fn write_regression_reference(directory: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let digest = name
        .strip_prefix("baseline-reference-")
        .or_else(|| name.strip_prefix("bounded-selection-"))
        .and_then(|name| name.strip_suffix(".json"))
        .ok_or("invalid regression reference name")?;
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid regression reference digest".into());
    }
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let path = directory.join(name);
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => file
            .write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::read(path).map_err(|e| e.to_string())? == bytes {
                Ok(())
            } else {
                Err("immutable regression reference changed".into())
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

const BOUNDED_TARGET_PATH_LIMIT: usize = 100;

/// Build slot of a shared bounded regression target. Baseline units run after
/// the Acceptance build, and Cargo names test executables by a hash relative to
/// the workspace root, so the two checkouts need separate targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BoundedTargetSlot {
    Head,
    Base,
}

impl BoundedTargetSlot {
    fn name(self) -> &'static str {
        match self {
            Self::Head => "head",
            Self::Base => "base",
        }
    }

    /// Number of the slot in lock order: slot 0 is Base and slot 1 is Head.
    pub(super) fn slot_number(self) -> usize {
        match self {
            Self::Base => 0,
            Self::Head => 1,
        }
    }
}

/// Cargo target directory for one bounded regression slot. The directory is
/// stable across tested commits, so Cargo fingerprints rebuild only changed
/// crates. The plan pipeline directory is kept while the absolute path stays
/// short enough for the MSVC linker. A longer path moves under the temporary
/// directory at a name derived from the canonical worktree path and the slot.
/// Callers must hold [`lock_regression_target`] for the whole build, test run
/// and cleanup that use the directory.
#[cfg(test)]
pub(super) fn bounded_cargo_target_dir(
    root: &Path,
    _canonical_root: &Path,
    source: &Path,
    slot: BoundedTargetSlot,
    temp_root: &Path,
) -> Result<PathBuf, String> {
    let scope = resolve_scope(source)?;
    Ok(dispatch::dispatch::plan_slot_cargo_target_dir(
        root,
        &scope,
        slot.slot_number(),
        temp_root,
    ))
}

/// Slot directory below an already resolved scope directory, with the same
/// short-path rule as [`bounded_cargo_target_dir`].
pub(super) fn bounded_slot_dir_in_scope(
    scope_dir: &Path,
    canonical_root: &Path,
    slot: BoundedTargetSlot,
    temp_root: &Path,
) -> PathBuf {
    let preferred = scope_dir.join(format!("cargo-target-{}", slot.name()));
    if preferred.as_os_str().to_string_lossy().chars().count() <= BOUNDED_TARGET_PATH_LIMIT {
        return preferred;
    }
    let root_text = canonical_root.to_string_lossy();
    let plain_root = match root_text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => match root_text.strip_prefix(r"\\?\") {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
            _ => root_text.to_string(),
        },
    };
    let digest = operation_sha256(format!("{plain_root}|{}", slot.name()).as_bytes());
    temp_root.join("gal-t").join(&digest[..16])
}

const REGRESSION_TARGET_LOCK: &str = ".gal-regression.lock";

/// Exclusive cross-process lease on one shared bounded regression target.
/// The operating system releases the lock when the owning process exits, so
/// a lock file left by a dead process never blocks a later run. The file
/// itself is never deleted.
#[derive(Debug)]
pub(super) struct RegressionTargetLock {
    _file: std::fs::File,
}

fn open_regression_target_lock(target_dir: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(target_dir).map_err(|e| e.to_string())?;
    let path = target_dir.join(REGRESSION_TARGET_LOCK);
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("open regression target lock {}: {e}", path.display()))
}

/// Take the target lock without waiting. `Ok(None)` means a live process
/// holds it.
fn try_lock_regression_target(target_dir: &Path) -> Result<Option<RegressionTargetLock>, String> {
    let file = open_regression_target_lock(target_dir)?;
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(RegressionTargetLock { _file: file })),
        Err(error) if error.kind() == fs2::lock_contended_error().kind() => Ok(None),
        Err(error) => Err(format!(
            "lock regression target {}: {error}",
            target_dir.display()
        )),
    }
}

/// Take the target lock, queueing behind a live holder instead of failing.
pub(super) fn lock_regression_target(target_dir: &Path) -> Result<RegressionTargetLock, String> {
    if let Some(lock) = try_lock_regression_target(target_dir)? {
        return Ok(lock);
    }
    eprintln!(
        "REGRESSION: waiting for shared Cargo target lock {}",
        target_dir.join(REGRESSION_TARGET_LOCK).display()
    );
    let file = open_regression_target_lock(target_dir)?;
    fs2::FileExt::lock_exclusive(&file)
        .map_err(|e| format!("lock regression target {}: {e}", target_dir.display()))?;
    Ok(RegressionTargetLock { _file: file })
}

fn fill_bounded_results(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<Vec<u8>, String> {
    let Some(spec) = expected_selection else {
        return Ok(receipt.to_vec());
    };
    if !phase.eq_ignore_ascii_case("test") {
        return Ok(receipt.to_vec());
    }
    let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
    if pipeline::task_spec::acceptance_mode(prompt, task)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Ok(receipt.to_vec());
    }
    let text = std::str::from_utf8(receipt).map_err(|e| e.to_string())?;
    let lines = bounded_visible_line_slices(text)?;
    let visible = lines.join("\n");
    if pipeline::task_spec::test_verdict(&visible).is_err() {
        return Ok(receipt.to_vec());
    }
    let rows: Vec<_> = lines
        .iter()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Acceptance Evidence"))
        .collect();
    if rows.len() != 1 {
        return Ok(receipt.to_vec());
    }
    let mut evidence = match operation_parse_json(rows[0].as_bytes()) {
        Ok(value) => value,
        Err(_) => return Ok(receipt.to_vec()),
    };
    if !matches!(evidence["results"].as_array(), Some(results) if results.is_empty()) {
        return Ok(receipt.to_vec());
    }
    let pointer = bounded_selection_field(text)?;
    if bounded_selection_field(spec)? != pointer {
        return Err("bounded selection differs from the attempt spec".into());
    }
    let manifest = read_bounded_selection_manifest(root, source, task, &pointer)?;
    let units = manifest["units"]
        .as_array()
        .filter(|units| !units.is_empty())
        .ok_or("empty bounded selection")?;
    let results = units
        .iter()
        .map(|unit| {
            unit["result"]
                .as_str()
                .map(str::to_owned)
                .ok_or("missing immutable result path")
        })
        .collect::<Result<Vec<_>, _>>()?;
    evidence["results"] = serde_json::json!(results);
    let replacement = serde_json::to_string(&evidence).map_err(|e| e.to_string())?;
    let start = rows[0].as_ptr() as usize - text.as_ptr() as usize;
    let end = start + rows[0].len();
    let mut filled = Vec::with_capacity(receipt.len() + replacement.len());
    filled.extend_from_slice(&receipt[..start]);
    filled.extend_from_slice(replacement.as_bytes());
    filled.extend_from_slice(&receipt[end..]);
    Ok(filled)
}

fn prepare_bounded_phase_receipt(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<Vec<u8>, BoundedReceiptError> {
    let filled = fill_bounded_results(
        root,
        source,
        prompt_bytes,
        receipt,
        phase,
        task,
        expected_selection,
    )?;
    classify_bounded_phase_receipt(
        root,
        source,
        prompt_bytes,
        &filled,
        phase,
        task,
        expected_selection,
    )?;
    Ok(filled)
}

pub(super) fn validate_bounded_phase_receipt(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt_bytes: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<(), String> {
    classify_bounded_phase_receipt(
        root,
        source,
        prompt_bytes,
        receipt_bytes,
        phase,
        task,
        expected_selection,
    )
    .map_err(String::from)
}

/// Validate a bounded TEST receipt. A bad `Verdict` value is a format error.
/// A scope gap and the three binding mismatches are unclassified.
fn classify_bounded_phase_receipt(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt_bytes: &[u8],
    phase: &str,
    task: &str,
    expected_selection: Option<&str>,
) -> Result<(), BoundedReceiptError> {
    if !phase.eq_ignore_ascii_case("test") {
        return Ok(());
    }
    let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
    if pipeline::task_spec::acceptance_mode(prompt, task)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Ok(());
    }
    let raw_receipt = std::str::from_utf8(receipt_bytes).map_err(|e| e.to_string())?;
    let visible = bounded_visible_lines(raw_receipt)?;
    let receipt = visible.as_str();
    let verdicts: Vec<_> = receipt
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Verdict"))
        .collect();
    if matches!(verdicts.as_slice(), [value] if value.eq_ignore_ascii_case("FAIL") || value.eq_ignore_ascii_case("BLOCKED"))
    {
        return Ok(());
    }
    pipeline::task_spec::test_verdict(receipt)?;
    if pipeline::task_spec::acceptance_mode(prompt, task).map_err(|e| e.to_string())?
        == Some(pipeline::task_spec::AcceptanceMode::Differential)
    {
        return Err(BoundedReceiptError::Unclassified("scope-gap: versioned differential requires paired execution provenance; final-only results cannot establish red-proof".into()));
    }
    let rows: Vec<_> = receipt
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Acceptance Evidence"))
        .collect();
    if rows.len() != 1 {
        return Err("ambiguous Acceptance Evidence rows".into());
    }
    let evidence = operation_parse_json(rows[0].as_bytes())?;
    let block =
        pipeline::task_spec::extract_plan_task_goal(prompt, task).map_err(|e| e.to_string())?;
    let commit = prompt
        .split_once("## Status")
        .and_then(|(_, status)| {
            status.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("Task Final Commit:")
                    .map(str::trim)
            })
        })
        .ok_or("missing Task Final Commit")?;
    let (run, execution) = regression_identity(root, source)?;
    let binding = serde_json::json!({"version":1,"run_id":run,"execution_binding_sha256":execution,
        "task_id":task,"commit":commit,"contract_sha256":operation_sha256(block.as_bytes())});
    let directory = root.join(resolve_receipt_path(Some(source), Some(task), "")?);
    let pointer = bounded_selection_field(receipt)?;
    if let Some(spec) = expected_selection {
        if bounded_selection_field(spec)? != pointer {
            return Err("bounded selection differs from the attempt spec".into());
        }
    }
    operation_fields(&pointer, &["binding", "manifest", "sha256"])?;
    if pointer["binding"] != binding {
        return Err(BoundedReceiptError::Unclassified("bounded selection pointer binding mismatch: rerun TEST on the current binding before AUDIT".into()));
    }
    let digest = pointer["sha256"]
        .as_str()
        .ok_or("invalid bounded selection digest")?;
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid bounded selection digest".into());
    }
    let name = format!("bounded-selection-{digest}.json");
    if pointer["manifest"] != name {
        return Err("invalid bounded selection path".into());
    }
    let bytes = std::fs::read(directory.join(name))
        .map_err(|e| format!("missing bounded selection: {e}"))?;
    if operation_sha256(&bytes) != digest {
        return Err("bounded selection digest mismatch".into());
    }
    let manifest = operation_parse_json(&bytes)?;
    if let Some(impact) = manifest.get("impact") {
        operation_fields(&manifest, &["binding", "units", "impact"])?;
        operation_fields(
            impact,
            &[
                "base_commit",
                "final_commit",
                "changed_inputs",
                "required_targets",
                "excluded_targets",
                "documents",
                "classification",
            ],
        )?;
        let base_commit = prompt
            .split_once("## Status")
            .and_then(|(_, status)| {
                status
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("Task Base Commit:").map(str::trim))
            })
            .ok_or("missing Task Base Commit")?;
        if impact["base_commit"] != base_commit || impact["final_commit"] != commit {
            return Err(BoundedReceiptError::Unclassified(
                "bounded impact commit binding mismatch".into(),
            ));
        }
        for field in ["changed_inputs", "documents"] {
            if !impact[field].as_array().is_some_and(|paths| {
                paths
                    .iter()
                    .all(|path| path.as_str().is_some_and(|path| !path.is_empty()))
            }) {
                return Err(format!("invalid bounded impact {field}").into());
            }
        }
        let required = impact["required_targets"]
            .as_array()
            .ok_or("invalid bounded impact required targets")?;
        for target in impact["excluded_targets"]
            .as_array()
            .ok_or("invalid bounded impact exclusions")?
        {
            operation_fields(target, &["package", "kind", "target", "reason"])?;
            if !["package", "kind", "target", "reason"].iter().all(|field| {
                target[field]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            }) {
                return Err("invalid bounded impact exclusion".into());
            }
        }
        for target in required {
            operation_fields(target, &["package", "kind", "target", "reasons"])?;
            if !["package", "kind", "target"]
                .iter()
                .all(|field| target[field].as_str().is_some_and(|name| !name.is_empty()))
                || !target["reasons"].as_array().is_some_and(|reasons| {
                    !reasons.is_empty()
                        && reasons.iter().all(|reason| {
                            impact["changed_inputs"]
                                .as_array()
                                .is_some_and(|inputs| inputs.contains(reason))
                        })
                })
            {
                return Err("invalid bounded impact target".into());
            }
        }
        match impact["classification"].as_str() {
            Some("code-tests") => {}
            Some("no-code-tests")
                if required.is_empty()
                    && impact["documents"]
                        .as_array()
                        .is_some_and(|paths| !paths.is_empty()) => {}
            _ => return Err("invalid bounded impact classification".into()),
        }
    } else {
        operation_fields(&manifest, &["binding", "units"])?;
    }
    if manifest["binding"] != binding {
        return Err(BoundedReceiptError::Unclassified(
            "bounded selection binding mismatch".into(),
        ));
    }
    let units = manifest["units"]
        .as_array()
        .filter(|units| !units.is_empty())
        .ok_or("empty bounded selection")?;
    acceptance_selection_diagnostic(&evidence, units)?;
    pipeline::task_spec::validate_acceptance_evidence(prompt, task, raw_receipt)
        .map_err(|e| e.to_string())?;
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let canonical_source = std::fs::canonicalize(source)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let plan_scope = resolve_scope(source)?;
    let mut selected = std::collections::BTreeSet::new();
    let mut results = std::collections::BTreeSet::new();
    let operation_root =
        std::fs::canonicalize(directory.join("operations")).map_err(|e| e.to_string())?;
    for unit in units {
        operation_fields(unit, &["id", "result", "result_sha256", "binding"])?;
        operation_validate_binding(&unit["binding"])?;
        let id = unit["id"].as_str().ok_or("invalid selected case id")?;
        if operation_key(&unit["binding"])? != id || !selected.insert(id.to_owned()) {
            return Err("duplicate or mismatched selected case id".into());
        }
        for (field, expected) in [
            ("run_id", run.as_str()),
            ("execution_binding_sha256", execution.as_str()),
            ("task_id", task),
            ("commit", commit),
            ("canonical_worktree", canonical_root.as_str()),
            ("canonical_prompt_path", canonical_source.as_str()),
            ("plan_scope", plan_scope.as_str()),
            ("phase", "test"),
        ] {
            if unit["binding"][field] != expected {
                return Err(format!("bounded unit {field} mismatch").into());
            }
        }
        if unit["binding"]["authority"]["kind"] != "regression" {
            return Err("bounded unit authority mismatch".into());
        }
        let raw_path = unit["result"]
            .as_str()
            .ok_or("missing immutable result path")?;
        let path = std::fs::canonicalize(raw_path).map_err(|e| e.to_string())?;
        if !path.starts_with(&operation_root)
            || path.file_name().is_none_or(|name| name != "result.json")
        {
            return Err("bounded result is outside task operation custody".into());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        if unit["result_sha256"] != operation_sha256(&bytes) {
            return Err("bounded result digest mismatch".into());
        }
        let operation = path
            .parent()
            .and_then(Path::parent)
            .ok_or("invalid operation path")?;
        if operation != operation_root.join(id) {
            return Err("bounded operation directory mismatch".into());
        }
        if !operation_reusable(operation, id, &unit["binding"])? {
            return Err("bounded result is incomplete".into());
        }
        if !results.insert(raw_path.to_owned()) {
            return Err("duplicate bounded result reference".into());
        }
    }
    let strings = |field: &str| -> Result<std::collections::BTreeSet<String>, String> {
        evidence[field]
            .as_array()
            .ok_or_else(|| format!("missing {field}"))?
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("invalid {field}"))
            })
            .collect()
    };
    if strings("selected")? != selected || strings("results")? != results {
        return Err(
            "Acceptance Evidence does not match executed selection and immutable results".into(),
        );
    }
    Ok(())
}

/// The receipt format of this binary. Format 2 adds the AUDIT verdict tables.
pub(crate) const AUDIT_RECEIPT_FORMAT: u32 = 2;

/// Starts the error of an AUDIT receipt whose attempt was opened before the verdict tables.
pub(crate) const AUDIT_FORMAT_STALE: &str = "AUDIT receipt format predates the verdict tables";

/// Renders one phase write-back. A TEST receipt that reports PASS for a task without engine
/// evidence is a self-reported result, so it is placed as NotRun with the query reason. An AUDIT
/// receipt is checked against its fixed lists when `receipt_format` is at least
/// `AUDIT_RECEIPT_FORMAT`. An attempt that was opened with an older format, or with none, is not
/// placed, and its error starts with `AUDIT_FORMAT_STALE` so that no format repair starts.
pub(super) fn testback_render_writeback(
    root: &Path,
    source: &Path,
    prompt_bytes: &[u8],
    receipt: &[u8],
    phase: &str,
    task: &str,
    receipt_format: Option<u32>,
) -> Result<Vec<u8>, String> {
    let render = pipeline::task_spec::render_phase_writeback(prompt_bytes, receipt, phase, task);
    let mut rendered = render.map_err(|e| e.to_string())?;
    let text = std::str::from_utf8(receipt).map_err(|e| e.to_string())?;
    // Only a receipt that is placed now is checked, so a receipt that an earlier version placed
    // stays valid when it is read again.
    if phase.eq_ignore_ascii_case("audit") {
        if receipt_format.is_none_or(|format| format < AUDIT_RECEIPT_FORMAT) {
            return Err(format!(
                "{AUDIT_FORMAT_STALE}: this attempt was opened with receipt format {}, and the current format is {AUDIT_RECEIPT_FORMAT}. The receipt is not placed and no format repair starts. Abandon the attempt and open a new AUDIT attempt",
                receipt_format.map_or("none".to_owned(), |format| format.to_string())
            ));
        }
        let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
        let scope = super::converge_check::audit_scope_for(root, prompt)?;
        pipeline::task_spec::check_audit_scope(text, &scope).map_err(|e| e.to_string())?;
    }
    if !phase.eq_ignore_ascii_case("test") || pipeline::task_spec::test_verdict(text).is_err() {
        return Ok(rendered);
    }
    let prompt = std::str::from_utf8(prompt_bytes).map_err(|e| e.to_string())?;
    let Err(reason) = super::converge_check::consumer_task_evidence(root, source, prompt, task)
    else {
        return Ok(rendered);
    };
    let mut downgraded = String::new();
    for line in text.split_inclusive('\n') {
        if pipeline::task_spec::receipt_field(line.trim_end(), "Verdict").is_none() {
            downgraded.push_str(line);
            continue;
        }
        let body = line.trim_end_matches(['\r', '\n']);
        let end = match &line[body.len()..] {
            "" => "\n",
            end => end,
        };
        downgraded.push_str(&format!("Verdict: NotRun{end}NotRun Reason: {reason}{end}"));
    }
    let start = rendered
        .windows(receipt.len())
        .rposition(|window| window == receipt)
        .ok_or("TEST write-back does not hold the receipt")?;
    rendered.splice(start..start + receipt.len(), downgraded.into_bytes());
    eprintln!(
        "gal pipeline: task {task}: {}",
        super::converge_check::consumer_not_run_summary(&reason)
    );
    Ok(rendered)
}

/// Why a task that needs no AUDIT cannot open a new AUDIT attempt.
pub(crate) fn audit_open_refusal(
    task: &str,
    decision: &pipeline::task_spec::AuditRequirement,
) -> Option<String> {
    (!decision.required).then(|| format!("AUDIT is not required for {task}: {}", decision.reason))
}

/// The refusal line of the AUDIT entry, if any. Only a new attempt is refused
/// for a task that needs no AUDIT. Closing or abandoning an open attempt is not.
fn audit_entry_refusal(
    root: &Path,
    source: &Path,
    prompt: &str,
    task: &str,
    opening: bool,
) -> Option<String> {
    let decision = super::converge_check::audit_requirement_for(root, prompt, task);
    if opening {
        if let Some(reason) = audit_open_refusal(task, &decision) {
            return Some(format!("gal pipeline: AUDIT refused: {reason}"));
        }
    }
    if let Err(error) = validate_bounded_audit_entry(root, source, prompt, task) {
        return Some(format!("gal pipeline: {error}"));
    }
    if decision.required
        && pipeline::task_spec::acceptance_mode(prompt, task).is_ok_and(|mode| mode.is_none())
    {
        if let Err(error) =
            super::documentation_verification::require_audit_evidence(root, source, prompt, task)
        {
            return Some(
                super::documentation_verification::documentation_audit_refusal_line(&error),
            );
        }
    }
    if opening {
        if let Err(reason) =
            super::converge_check::consumer_task_evidence(root, source, prompt, task)
        {
            return Some(format!(
                "gal pipeline: AUDIT refused: {}",
                super::converge_check::consumer_not_run_summary(&reason)
            ));
        }
    }
    None
}

fn validate_bounded_audit_entry(
    root: &Path,
    source: &Path,
    prompt: &str,
    task: &str,
) -> Result<(), String> {
    if pipeline::task_spec::acceptance_mode(prompt, task)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Ok(());
    }
    let visible = bounded_visible_lines(prompt)?;
    let lines: Vec<_> = visible.lines().collect();
    let section = lines
        .iter()
        .position(|line| line.trim() == "## Test Results")
        .ok_or("missing Test Results")?
        + 1;
    let end = (section..lines.len())
        .find(|index| lines[*index].starts_with("## "))
        .unwrap_or(lines.len());
    let heading = format!("### [{task}]");
    let start = (section..end)
        .rfind(|index| {
            lines[*index].trim_end() == heading || lines[*index].starts_with(&format!("{heading} "))
        })
        .ok_or("missing versioned TEST receipt before AUDIT")?;
    let end = (start + 1..end)
        .find(|index| lines[*index].starts_with("### "))
        .unwrap_or(end);
    let receipt = lines[start..end].join("\n");
    pipeline::task_spec::test_verdict(&receipt)?;
    let bound = audit_drift_rebound_prompt(root, source, prompt, task, &receipt);
    validate_bounded_phase_receipt(
        root,
        source,
        bound.as_bytes(),
        receipt.as_bytes(),
        "test",
        task,
        None,
    )
}

/// The prompt that the binding compare of the AUDIT entry reads. The bounded selection pointer
/// keeps the commit that TEST ran on. When the task-level evidence query passes on the tree of
/// the current Task Final Commit, the compare reads the pointer commit as that field, so every
/// other binding field still has to be equal. In every other case the prompt is unchanged.
fn audit_drift_rebound_prompt<'a>(
    root: &Path,
    source: &Path,
    prompt: &'a str,
    task: &str,
    receipt: &str,
) -> std::borrow::Cow<'a, str> {
    let rebound = || -> Option<String> {
        let pointer = bounded_selection_field(receipt).ok()?;
        let tested = pointer["binding"]["commit"]
            .as_str()
            .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let mut offset = prompt.find("## Status")?;
        let (line, current) = prompt[offset..].split_inclusive('\n').find_map(|line| {
            let value = line.trim().strip_prefix("Task Final Commit:");
            if value.is_none() {
                offset += line.len();
            }
            value.map(|value| (line, value.trim()))
        })?;
        if current == tested {
            return None;
        }
        let commit = super::test_engine_build::ebuild_git(
            root,
            None,
            &["rev-parse", "--verify", &format!("{current}^{{commit}}")],
        )
        .ok()?;
        super::test_evidence_query::query_task_evidence(
            &super::test_evidence_query::TaskQueryRequest {
                root,
                prompt: source,
                task,
                commit: &commit,
            },
        )
        .ok()?;
        Some(format!(
            "{}Task Final Commit: {tested}\n{}",
            &prompt[..offset],
            &prompt[offset + line.len()..]
        ))
    };
    rebound().map_or(std::borrow::Cow::Borrowed(prompt), std::borrow::Cow::Owned)
}

/// Compare the `selected` and `results` arrays with the manifest before the
/// generic set check. Each failure names the field, and an extra or missing
/// item reports its receipt index or manifest index. Order is not compared.
fn acceptance_selection_diagnostic(
    evidence: &serde_json::Value,
    units: &[serde_json::Value],
) -> Result<(), String> {
    for (field, key) in [("selected", "id"), ("results", "result")] {
        let items = evidence[field]
            .as_array()
            .ok_or_else(|| format!("`{field}` must be an array of strings"))?;
        let mut strings = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            strings.push(
                item.as_str()
                    .ok_or_else(|| format!("`{field}[{index}]` must be a string"))?,
            );
        }
        let mut expected = Vec::with_capacity(units.len());
        for unit in units {
            expected.push(unit[key].as_str().ok_or("invalid bounded selection unit")?);
        }
        for (index, item) in strings.iter().enumerate() {
            if !expected.contains(item) {
                return Err(format!(
                    "extra `{field}` value `{item}` at receipt index {index} is not a manifest value"
                ));
            }
        }
        for (index, value) in expected.iter().enumerate() {
            if !strings.contains(value) {
                return Err(format!(
                    "missing `{field}` value `{value}` at manifest index {index}"
                ));
            }
        }
    }
    Ok(())
}

fn read_bounded_selection_manifest(
    root: &Path,
    source: &Path,
    task: &str,
    pointer: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let digest = pointer["sha256"]
        .as_str()
        .ok_or("invalid bounded selection digest")?;
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid bounded selection digest".into());
    }
    let directory = root.join(resolve_receipt_path(Some(source), Some(task), "")?);
    let bytes = std::fs::read(directory.join(format!("bounded-selection-{digest}.json")))
        .map_err(|e| format!("missing bounded selection: {e}"))?;
    if operation_sha256(&bytes) != digest {
        return Err("bounded selection digest mismatch".into());
    }
    operation_parse_json(&bytes)
}

fn bounded_spec_arrays(
    workdir: &Path,
    source: &Path,
    task: &str,
    selection: &str,
) -> Result<String, String> {
    let pointer = operation_parse_json(selection.as_bytes())?;
    let manifest = read_bounded_selection_manifest(workdir, source, task, &pointer)?;
    let units = manifest["units"]
        .as_array()
        .filter(|units| !units.is_empty())
        .ok_or("empty bounded selection")?;
    let mut selected = Vec::with_capacity(units.len());
    let mut results = Vec::with_capacity(units.len());
    for unit in units {
        selected.push(unit["id"].as_str().ok_or("invalid selected case id")?);
        results.push(
            unit["result"]
                .as_str()
                .ok_or("missing immutable result path")?,
        );
    }
    Ok(format!(
        "Acceptance Evidence selected: {}\nAcceptance Evidence results: {}\nSet Acceptance Evidence results to [] and the runtime fills it from this manifest.",
        serde_json::to_string(&selected).map_err(|e| e.to_string())?,
        serde_json::to_string(&results).map_err(|e| e.to_string())?,
    ))
}

fn bounded_visible_line_slices(text: &str) -> Result<Vec<&str>, String> {
    let mut fence: Option<(char, usize)> = None;
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().unwrap_or(' ');
        let count = trimmed.chars().take_while(|c| *c == marker).count();
        if let Some((open, length)) = fence {
            if marker == open && count >= length && trimmed[count..].trim().is_empty() {
                fence = None;
            }
        } else if matches!(marker, '\u{60}' | '~') && count >= 3 {
            fence = Some((marker, count));
        } else {
            lines.push(line);
        }
    }
    if fence.is_some() {
        return Err("unclosed bounded evidence fence".into());
    }
    Ok(lines)
}

pub(super) fn bounded_visible_lines(text: &str) -> Result<String, String> {
    Ok(bounded_visible_line_slices(text)?.join("\n"))
}

fn bounded_selection_field(text: &str) -> Result<serde_json::Value, String> {
    let visible = bounded_visible_lines(text)?;
    let rows: Vec<_> = visible
        .lines()
        .filter_map(|line| pipeline::task_spec::receipt_field(line, "Bounded Selection"))
        .collect();
    if rows.len() != 1 {
        return Err("missing or ambiguous Bounded Selection".into());
    }
    operation_parse_json(rows[0].as_bytes())
}

pub(super) fn validate_bounded_host_receipt(
    manifest: &dispatch::host_attempt_state::HostAttemptState,
    snapshot: &[u8],
    receipt: &[u8],
) -> Result<Vec<u8>, BoundedReceiptError> {
    let prompt = std::str::from_utf8(snapshot).map_err(|e| e.to_string())?;
    if manifest.phase != "test"
        || pipeline::task_spec::acceptance_mode(prompt, &manifest.task)
            .map_err(|e| e.to_string())?
            .is_none()
    {
        return Ok(receipt.to_vec());
    }
    let spec = std::fs::read_to_string(&manifest.spec_path).map_err(|e| e.to_string())?;
    if operation_sha256(spec.as_bytes()) != manifest.spec_sha256 {
        return Err("bounded attempt spec digest mismatch".into());
    }
    prepare_bounded_phase_receipt(
        &manifest.worktree,
        &manifest.prompt,
        snapshot,
        receipt,
        &manifest.phase,
        &manifest.task,
        Some(&spec),
    )
}

const ENGINE_RUN_POINTER: &str = "test-run.current.json";
const ENGINE_SLOT_POINTER: &str = "test-slot.current.json";

/// The part of one `gal test-run` record that pipeline TEST needs.
struct EngineRunSummary {
    path: PathBuf,
    head: String,
    /// None when the run skipped the build because every unit was cited.
    build_id: Option<String>,
    slot: Option<u64>,
    units: usize,
    issues: Vec<String>,
}

fn engine_issue_lines(record: &serde_json::Value) -> Vec<String> {
    let text = |value: &serde_json::Value| value.as_str().unwrap_or("-").to_owned();
    record["issues"]
        .as_array()
        .map(|issues| {
            issues
                .iter()
                .map(|issue| {
                    format!(
                        "{} | {} | {} | {} | {}",
                        text(&issue["kind"]),
                        text(&issue["unit_id"]),
                        text(&issue["path"]),
                        text(&issue["symbol"]),
                        text(&issue["detail"]).replace('\n', " ")
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn engine_read_summary(path: &Path) -> Result<EngineRunSummary, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let record: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if record["schema_version"] != 1 || !record["issues"].is_array() {
        return Err(format!("{} is not a gal test-run record", path.display()));
    }
    Ok(EngineRunSummary {
        path: path.to_path_buf(),
        head: record["head"].as_str().unwrap_or_default().to_owned(),
        build_id: record["build_id"].as_str().map(str::to_owned),
        slot: record["slot"].as_u64(),
        units: record["units"].as_array().map_or(0, Vec::len),
        issues: engine_issue_lines(&record),
    })
}

/// The `TEST_RUN:` path that one operation attempt printed.
fn engine_attempt_record_path(attempt_dir: &Path) -> Result<PathBuf, String> {
    let output =
        std::fs::read_to_string(attempt_dir.join("stdout.out")).map_err(|e| e.to_string())?;
    output
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("TEST_RUN: "))
        .map(|path| PathBuf::from(path.trim()))
        .ok_or_else(|| {
            format!(
                "gal test-run wrote no TEST_RUN record: {}",
                attempt_dir.display()
            )
        })
}

#[cfg(test)]
thread_local! {
    static ENGINE_STAND_IN_ISSUES: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The record of an earlier TEST run of a task that a retry runs again, with the commit that the
/// record tested.
#[derive(Debug, PartialEq, Eq)]
struct EngineRetry {
    previous: PathBuf,
    base: String,
}

/// The record that the run pointer in `directory` names, when a retry at `commit` can run in
/// failures mode from it. It is a record of the same task and prompt at another commit that this
/// repository holds, with every issue tied to a unit that a failures run selects again. A scope
/// gap or an unclassified path names a change that no failed unit stands for, and so does an issue
/// without a unit. Such a record, like a missing or unreadable one, leaves the run in task mode.
fn engine_retry_previous(
    workdir: &Path,
    directory: &Path,
    source: &Path,
    task: &str,
    commit: &str,
) -> Option<EngineRetry> {
    let read = |path: &Path| -> Option<serde_json::Value> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    };
    let pointer = read(&directory.join(ENGINE_RUN_POINTER))?;
    let previous = PathBuf::from(pointer["run"].as_str()?);
    let record = read(&workdir.join(&previous))?;
    let base = record["head"].as_str()?.to_owned();
    // A run that stopped before its selection leaves failures that no failures run can decide.
    if super::test_engine_selection::previous_record_incomplete(workdir, &record) {
        return None;
    }
    let same = record["task"] == task && pointer["head"] == base.as_str() && base != commit;
    let decided = record["issues"].as_array()?.iter().all(|issue| {
        !matches!(
            issue["kind"].as_str(),
            Some("scope-gap" | "unclassified-path")
        ) && issue["unit_id"].is_string()
    });
    if !same || !decided {
        return None;
    }
    super::test_engine_selection::previous_failures(workdir, &previous, Some(&base), Some(source))
        .ok()?;
    let held = super::test_engine::testrun_git_command(workdir)
        .args(["cat-file", "-e", &format!("{base}^{{commit}}")])
        .output()
        .is_ok_and(|output| output.status.success());
    held.then_some(EngineRetry { previous, base })
}

/// Runs the engine for one TEST phase: the stand-in under test builds, the in-process run otherwise.
fn engine_run_for_phase(
    workdir: &Path,
    source: &Path,
    task: &str,
    commit: &str,
    retry: Option<&EngineRetry>,
) -> Result<PathBuf, String> {
    #[cfg(test)]
    {
        let _ = retry;
        engine_stand_in_record_run(workdir, source, task, commit)
    }
    #[cfg(not(test))]
    {
        engine_in_process_task_run(workdir, source, task, commit, retry)
    }
}

/// Test stand-in for the engine run. It writes a record that carries the issues set for this thread.
#[cfg(test)]
fn engine_stand_in_record_run(
    workdir: &Path,
    source: &Path,
    _task: &str,
    commit: &str,
) -> Result<PathBuf, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = format!(
        "stand-in-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let directory = super::test_engine::run_dir_for(workdir, Some(source), &name);
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let mut pending: Vec<(String, String)> =
        ENGINE_STAND_IN_ISSUES.with(|issues| issues.borrow().clone());
    if let Ok(detail) = std::fs::read_to_string(workdir.join(".engine-stand-in-issue")) {
        pending.push(("case-failed".to_owned(), detail));
    }
    let issues: Vec<_> = pending
        .iter()
        .map(|(kind, detail)| serde_json::json!({"kind":kind,"unit_id":null,"path":null,"symbol":null,"detail":detail}))
        .collect();
    let head = std::fs::read_to_string(workdir.join(".engine-stand-in-head"))
        .map_or_else(|_| commit.to_owned(), |text| text.trim().to_owned());
    let digest = std::fs::read_to_string(source)
        .ok()
        .map(|text| pipeline::task_spec::immutable_task_digest(&text));
    let path = directory.join("run.json");
    let units = engine_stand_in_evidence_units(workdir, &path, commit)?;
    let record = serde_json::json!({"schema_version":1,"run_id":name,"mode":"task","head":head,"build_id":"stand-in-build","slot":0,"units":units,"issues":issues,"contract_digest":digest});
    std::fs::write(
        &path,
        serde_json::to_vec(&record).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(path)
}

/// The one unit of a stand-in record, with its shared index entry. Its inputs are the whole tree
/// of `commit` and the environment, so no toolchain is asked. A workdir without git gets no unit.
#[cfg(test)]
fn engine_stand_in_evidence_units(
    workdir: &Path,
    record: &Path,
    commit: &str,
) -> Result<Vec<serde_json::Value>, String> {
    use super::test_evidence::{
        evidence_environment, evidence_identity, EvidenceInput, SCAN_RULE_VERSION,
    };
    use super::test_evidence_index::{index_dir, index_write, Origin};

    let tree = super::test_engine_build::ebuild_git(
        workdir,
        None,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    );
    let (Some(index), Ok(tree)) = (index_dir(workdir), tree) else {
        return Ok(Vec::new());
    };
    let mut inputs = vec![EvidenceInput {
        kind: "whole-tree".to_owned(),
        path: String::new(),
        oid: tree.clone(),
    }];
    inputs.extend(
        evidence_environment(std::env::vars())
            .into_iter()
            .map(|(name, value)| EvidenceInput {
                kind: "env".to_owned(),
                path: name,
                oid: format!("set:{value}"),
            }),
    );
    let listed: Vec<_> = inputs
        .iter()
        .map(|input| serde_json::json!({"kind":input.kind,"path":input.path,"oid":input.oid}))
        .collect();
    let key = "5".repeat(64);
    let evidence = serde_json::json!({"identity":evidence_identity(&key, &inputs, None),
        "unit_key":{"package":"stand-in"},"unit_key_digest":key,"inputs":listed,
        "input_coverage":"established","commit_bound":false,
        "scan_rule_version":SCAN_RULE_VERSION,"tested_commit":commit,"tested_tree":tree});
    let unit_id = "unit-001";
    index_write(
        &index,
        &evidence,
        "passed",
        &Origin {
            run_record: record,
            unit_id,
            record_time: &super::test_engine::utc_rfc3339(std::time::SystemTime::now()),
            stdout: "",
            stderr: "",
        },
    )?;
    Ok(vec![
        serde_json::json!({"unit_id":unit_id,"status":"passed","evidence":evidence}),
    ])
}

/// Runs `gal test-run` for one task in this process and returns the record it wrote. It runs in
/// task mode, or in failures mode over the fix of a retry.
#[cfg(not(test))]
fn engine_in_process_task_run(
    workdir: &Path,
    source: &Path,
    task: &str,
    commit: &str,
    retry: Option<&EngineRetry>,
) -> Result<PathBuf, String> {
    let root = super::pipeline_execution::current_worktree_root().map_err(|e| e.to_string())?;
    let same = std::fs::canonicalize(&root)
        .and_then(|root| std::fs::canonicalize(workdir).map(|workdir| root == workdir))
        .unwrap_or(false);
    if !same {
        return Err("gal test-run requires the worktree as the current directory".into());
    }
    let runs = super::test_engine::run_dir_for(&root, Some(source), "");
    let names = |directory: &Path| -> std::collections::BTreeSet<String> {
        std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    };
    let before = names(&runs);
    let prompt = source.to_string_lossy();
    let mut args = vec!["test-run", "--prompt", &*prompt, "--mode"];
    let previous = retry.map(|retry| retry.previous.to_string_lossy());
    match (retry, &previous) {
        (Some(retry), Some(previous)) => args.extend([
            "failures",
            "--previous",
            &**previous,
            "--base",
            &retry.base,
            "--head",
            commit,
        ]),
        _ => args.extend(["task", "--task", task]),
    }
    let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
    if retry.is_some() {
        let _ = super::test_engine::testrun_retry_task(&args, task);
    } else {
        let _ = super::test_engine::cmd_test_run(&args);
    }
    let suffix = format!("-{}", std::process::id());
    names(&runs)
        .into_iter()
        .filter(|name| !before.contains(name) && name.ends_with(&suffix))
        .map(|name| runs.join(name).join("run.json"))
        .find(|path| path.is_file())
        .ok_or_else(|| "gal test-run wrote no run record".to_owned())
}

fn engine_write_pointers(
    workdir: &Path,
    source: &Path,
    task: &str,
    summary: &EngineRunSummary,
) -> Result<(), String> {
    let directory = workdir.join(resolve_receipt_path(Some(source), Some(task), "")?);
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let run =
        serde_json::json!({"run":summary.path,"head":summary.head,"build_id":summary.build_id});
    atomic_prompt_write(
        &directory.join(ENGINE_RUN_POINTER),
        &serde_json::to_vec(&run).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let scope = workdir.join(resolve_receipt_path(Some(source), None, "")?);
    let slot_pointer = scope.join(ENGINE_SLOT_POINTER);
    match summary.slot {
        Some(slot) => atomic_prompt_write(
            &slot_pointer,
            &serde_json::to_vec(&serde_json::json!({"slot":slot})).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string()),
        None => match std::fs::remove_file(&slot_pointer) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        },
    }
}

/// The entry evidence block for the TESTER spec. It is absent when no engine run exists for the
/// task. A record whose head differs from the Task Final Commit, or that has issues, is refused.
pub(super) fn engine_entry_evidence(
    workdir: &Path,
    source: &Path,
    task: &str,
    commit: &str,
) -> Result<Option<String>, String> {
    let directory = workdir.join(resolve_receipt_path(Some(source), Some(task), "")?);
    let bytes = match std::fs::read(directory.join(ENGINE_RUN_POINTER)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let pointer: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let path = PathBuf::from(pointer["run"].as_str().ok_or("invalid test run pointer")?);
    let summary = engine_read_summary(&path)?;
    if summary.head != commit || pointer["head"] != commit {
        return Err("test run record head differs from the Task Final Commit".into());
    }
    if !summary.issues.is_empty() {
        return Err(format!(
            "TEST_RUN: {}\ntest run record has {} issue(s)",
            path.display(),
            summary.issues.len()
        ));
    }
    let sentence = super::pipeline_driver::clean_prompt_prose(&format!(
        "gal test-run finished with no issues; {} unit(s) ran on build {}.",
        summary.units,
        summary.build_id.as_deref().unwrap_or("none")
    ));
    Ok(Some(format!(
        "TEST_RUN: `{}`\n\nSummary: {sentence}\n",
        path.display()
    )))
}

pub(super) fn run_task_regressions(
    workdir: &Path,
    source: &Path,
    task: &str,
    run_id: &str,
    execution_binding: &str,
    driver: Option<&mut RegressionDriver>,
    successor: Option<&RecoverySuccessor>,
) -> Result<(), String> {
    let body = std::fs::read_to_string(source).map_err(|e| e.to_string())?;
    let block =
        pipeline::task_spec::extract_plan_task_goal(&body, task).map_err(|e| e.to_string())?;
    let versioned = pipeline::task_spec::acceptance_mode(&body, task)
        .map_err(|e| e.to_string())?
        .is_some();
    if versioned {
        if successor.is_some() {
            return Err("scope-gap: versioned recovery requires bounded successor binding".into());
        }
        if run_id == "unpinned" || execution_binding == "unpinned" || execution_binding.len() != 64
        {
            return Err(
                "scope-gap: bounded acceptance requires a pinned run and execution binding".into(),
            );
        }
    }
    let acceptance = super::cargo_test_commands::task_commands(&block, "Acceptance");
    if !versioned {
        super::cargo_test_commands::parse_acceptance(&acceptance)
            .map_err(|error| format!("invalid regression declaration: {error}"))?;
    }
    let sha = body
        .split_once("## Status")
        .and_then(|(_, status)| {
            status.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("Task Final Commit:")
                    .map(str::trim)
            })
        })
        .ok_or("missing Task Final Commit")?;
    let directory = workdir.join(resolve_receipt_path(Some(source), Some(task), "")?);
    if directory.exists() {
        for entry in std::fs::read_dir(&directory).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(&format!("regression-{sha}-")) && name.ends_with(".txt") {
                let record = std::fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
                let terminal = record.lines().any(|line| line == "status: pass")
                    && record.lines().any(|line| line == "exit: 0")
                    || record.lines().any(|line| line == "status: fail")
                        && record.lines().any(|line| {
                            line.strip_prefix("exit: ")
                                .and_then(|code| code.parse::<i32>().ok())
                                .is_some()
                        });
                if !terminal {
                    return Err(format!(
                        "unfinished regression record: {}",
                        entry.path().display()
                    ));
                }
            }
        }
    }
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let scope_root = workdir.join(
        resolve_receipt_path(Some(source), None, "")?
            .components()
            .collect::<PathBuf>(),
    );
    // Read before the engine runs, because this run replaces the pointer.
    let retry = engine_retry_previous(workdir, &directory, source, task, sha);
    let operation = |mode: &str| -> Result<(Vec<String>, serde_json::Value, String), String> {
        let argv: Vec<String> = ["test-run", "--mode", mode, "--task", task]
            .iter()
            .map(|part| part.to_string())
            .collect();
        let binding = bounded_binding(
            workdir,
            source,
            task,
            &body,
            run_id,
            execution_binding,
            sha,
            &argv,
            &serde_json::json!({"acceptance":acceptance}),
        )?;
        let key = operation_key(&binding)?;
        Ok((argv, binding, key))
    };
    let (mode, other_mode) = if retry.is_some() {
        ("failures", "task")
    } else {
        ("task", "failures")
    };
    let mut chosen = operation(mode)?;
    // A run replaces the pointer that decides the mode. So a rerun or a recovery at one commit
    // keeps the operation that is already recorded for that commit.
    let operations = scope_root.join(task).join("operations");
    if !operations.join(&chosen.2).exists() {
        let other = operation(other_mode)?;
        if operations.join(&other.2).exists() {
            chosen = other;
        }
    }
    let (logical_argv, binding, key) = chosen;
    let recovery = successor.filter(|identity| identity.operation_key == key);
    if successor.is_some() && recovery.is_none() {
        return Err("recovery operation is not declared".into());
    }
    let mut engine = |stdout: &std::fs::File, stderr: &std::fs::File| -> Result<i32, String> {
        use std::io::Write;
        let (mut stdout, mut stderr) = (stdout, stderr);
        let summary = engine_run_for_phase(workdir, source, task, sha, retry.as_ref())
            .and_then(|path| engine_read_summary(&path));
        match summary {
            Ok(summary) => {
                writeln!(stdout, "TEST_RUN: {}", summary.path.display())
                    .map_err(|e| e.to_string())?;
                for line in &summary.issues {
                    writeln!(stderr, "{line}").map_err(|e| e.to_string())?;
                }
                Ok(i32::from(!summary.issues.is_empty()))
            }
            Err(error) => {
                writeln!(stderr, "{error}").map_err(|e| e.to_string())?;
                Ok(1)
            }
        }
    };
    let run = execute_operation_core(
        &scope_root,
        task,
        binding.clone(),
        workdir,
        &logical_argv,
        None,
        None,
        driver,
        recovery,
        RegressionLimits::regression_default_limits(),
        Some(&mut engine),
    )?;
    let summary =
        engine_attempt_record_path(&run.attempt_dir).and_then(|path| engine_read_summary(&path));
    let summary = match summary {
        Ok(summary) => summary,
        Err(error) => {
            let detail =
                std::fs::read_to_string(run.attempt_dir.join("stderr.out")).unwrap_or_default();
            return Err(format!(
                "regression did not succeed: {error}: {}; stderr={}",
                run.outcome_text,
                detail.trim()
            ));
        }
    };
    if summary.head != sha {
        return Err(format!(
            "regression refused: test-run record head {} differs from Task Final Commit {sha}
TEST_RUN: {}",
            summary.head,
            summary.path.display()
        ));
    }
    engine_write_pointers(workdir, source, task, &summary)?;
    if !run.succeeded || !summary.issues.is_empty() {
        return Err(format!(
            "regression did not succeed: {} issue(s), each as kind | unit | path | symbol | detail\nTEST_RUN: {}\n{}",
            summary.issues.len(),
            summary.path.display(),
            summary.issues.join("\n")
        ));
    }
    if versioned {
        let result = run.attempt_dir.join("result.json");
        let manifest_binding = serde_json::json!({"version":1,"run_id":run_id,"execution_binding_sha256":execution_binding,
            "task_id":task,"commit":sha,"contract_sha256":operation_sha256(block.as_bytes())});
        let unit = serde_json::json!({"id":key,"result":result,
            "result_sha256":operation_sha256(&std::fs::read(&result).map_err(|e| e.to_string())?),
            "binding":binding});
        let manifest = serde_json::json!({"binding":manifest_binding,"units":[unit]});
        let bytes = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
        let digest = operation_sha256(&bytes);
        let name = format!("bounded-selection-{digest}.json");
        write_regression_reference(&directory, &name, &bytes)?;
        let pointer =
            serde_json::json!({"binding":manifest_binding,"manifest":name,"sha256":digest});
        atomic_prompt_write(
            &directory.join("bounded-selection.current.json"),
            &serde_json::to_vec(&pointer).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        println!("BOUNDED_SELECTION: {}", directory.join(name).display());
    }
    Ok(())
}

/// Outcome of one regression operation, kept whether or not it succeeded.
pub(super) struct RegressionRun {
    pub(super) attempt_dir: PathBuf,
    pub(super) succeeded: bool,
    pub(super) outcome: serde_json::Value,
    outcome_text: String,
}

/// Stop and cleanup budgets of one regression operation, in milliseconds from its start.
#[derive(Clone, Copy)]
pub(super) struct RegressionLimits {
    pub(super) stop_ms: u64,
    pub(super) deadline_ms: u64,
}

impl RegressionLimits {
    pub(super) fn regression_default_limits() -> Self {
        Self {
            stop_ms: REGRESSION_STOP_MS,
            deadline_ms: REGRESSION_DEADLINE_MS,
        }
    }
}

/// Runs one operation under `scope_root`, the plan scope directory that holds
/// `<task>/operations/<key>/<attempt>`, and returns its recorded outcome.
pub(super) fn execute_regression_in_scope(
    scope_root: &Path,
    task: &str,
    binding: serde_json::Value,
    cwd: &Path,
    argv: &[String],
    bounded: Option<(
        &Path,
        &str,
        &[(std::ffi::OsString, std::ffi::OsString)],
        bool,
    )>,
    expected_case: Option<(&str, bool)>,
    driver: Option<&mut RegressionDriver>,
    recovery: Option<&RecoverySuccessor>,
    limits: RegressionLimits,
) -> Result<RegressionRun, String> {
    execute_operation_core(
        scope_root,
        task,
        binding,
        cwd,
        argv,
        bounded,
        expected_case,
        driver,
        recovery,
        limits,
        None,
    )
}

/// An operation body that runs in this process. It writes its own output to the two files and
/// returns its exit code. The current process is the operation owner.
type InProcessRun<'a> = &'a mut dyn FnMut(&std::fs::File, &std::fs::File) -> Result<i32, String>;

fn execute_operation_core(
    scope_root: &Path,
    task: &str,
    binding: serde_json::Value,
    cwd: &Path,
    argv: &[String],
    bounded: Option<(
        &Path,
        &str,
        &[(std::ffi::OsString, std::ffi::OsString)],
        bool,
    )>,
    expected_case: Option<(&str, bool)>,
    mut driver: Option<&mut RegressionDriver>,
    recovery: Option<&RecoverySuccessor>,
    limits: RegressionLimits,
    mut in_process: Option<InProcessRun>,
) -> Result<RegressionRun, String> {
    let started = Instant::now();
    let key = operation_key(&binding)?;
    validate_task_component(task)?;
    let operation_dir = scope_root.join(task).join("operations").join(&key);
    let validated = operation_validated_attempts(
        &operation_dir,
        &key,
        &binding,
        true,
        recovery.map(|identity| identity.predecessor_attempt_id.as_str()),
    )?;
    if let Some(path) = validated.into_iter().next() {
        println!("REGRESSION: {} result reused", argv.join(" "));
        return Ok(RegressionRun {
            attempt_dir: path,
            succeeded: true,
            outcome: serde_json::json!({"kind":"exited","code":0}),
            outcome_text: "reused".into(),
        });
    }
    static NEXT_OUTPUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = NEXT_OUTPUT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let attempt = recovery
        .map(|identity| identity.attempt_id.clone())
        .unwrap_or_else(|| format!("{}-{stamp}-{sequence}", std::process::id()));
    validate_task_component(&attempt)?;
    let attempt_dir = operation_dir.join(&attempt);
    if recovery.is_some() {
        std::fs::create_dir(&attempt_dir).map_err(|e| e.to_string())?;
    }
    let lineage = recovery
        .map(|identity| identity.original_lineage_id.as_str())
        .unwrap_or(&attempt);
    let predecessor = recovery.map(|identity| identity.predecessor_attempt_id.as_str());
    let mut common = serde_json::json!({"schema_version":1,"record_kind":"claim","binding":binding,"operation_key":key,"attempt_id":attempt,"original_lineage_id":lineage,"predecessor_attempt_id":predecessor});
    common["owner"] = serde_json::json!({"pid":std::process::id(),"process_birth":dispatch::dispatch::process_birth_identity(std::process::id())});
    common["driver_attempt"] = serde_json::json!(driver.as_ref().map(|d| &d.attempt));
    common["coordinator_revision"] = serde_json::json!(driver.as_ref().map(|d| d.revision));
    let claim = build_operation_claim(&common)?;
    use std::io::Write;
    let mut claim_file = operation_create_file(&attempt_dir, "claim.json")?;
    #[cfg(test)]
    if recovery.is_some() && RECOVERY_CLAIM_WRITE_FAILURE.with(|fault| fault.get()) {
        claim_file =
            std::fs::File::open(attempt_dir.join("claim.json")).map_err(|e| e.to_string())?;
    }
    claim_file
        .write_all(&claim)
        .and_then(|_| claim_file.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(test)]
    if recovery.is_some() {
        recovery_stage("attempt claim saved")?;
    }
    let claim_hash = operation_sha256(&claim);
    let isolated_environment = match (bounded, expected_case) {
        (Some((_, _, environment, _)), Some((_, true))) => {
            let mut environment = environment.to_vec();
            isolate_regression_case(&attempt_dir, &mut environment)?;
            Some(environment)
        }
        _ => None,
    };
    let stdout_path = attempt_dir.join("stdout.out");
    let stderr_path = attempt_dir.join("stderr.out");
    let stdout = operation_create_file(&attempt_dir, "stdout.out")?;
    let stderr = operation_create_file(&attempt_dir, "stderr.out")?;
    let mut base = common.clone();
    for field in ["owner", "driver_attempt", "coordinator_revision"] {
        base.as_object_mut().unwrap().remove(field);
    }
    let mut started_hash = None;
    let mut request =
        dispatch::dispatch::RegressionProcessRequest::new(cwd, argv, &stdout, &stderr);
    if let Some((program, hash, environment, deadline)) = bounded {
        request = request.with_environment(isolated_environment.as_deref().unwrap_or(environment));
        if deadline {
            request = request.with_program(program, hash).with_deadlines(
                started,
                started + Duration::from_millis(limits.stop_ms),
                started + Duration::from_millis(limits.deadline_ms),
            );
        }
    }
    #[cfg(test)]
    let mut stage_failure = None;
    let mut in_process_result: Option<(i32, u64)> = None;
    let result = if let Some(body) = in_process.as_mut() {
        #[cfg(test)]
        if recovery.is_some() {
            recovery_stage("process spawned")?;
        }
        let owner = std::process::id();
        let mut record = base.clone();
        record["record_kind"] = "started".into();
        record["claim_sha256"] = claim_hash.clone().into();
        record["process"] = serde_json::json!({"pid":owner,"process_birth":dispatch::dispatch::process_birth_identity(owner)});
        let bytes = build_operation_started(&record)?;
        let mut file = operation_create_file(&attempt_dir, "started.json")?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        started_hash = Some(operation_sha256(&bytes));
        #[cfg(test)]
        if recovery.is_some() {
            recovery_stage("started record saved")?;
        }
        let begun = Instant::now();
        let code = body(&stdout, &stderr)?;
        in_process_result = Some((code, begun.elapsed().as_millis() as u64));
        None
    } else {
        Some(dispatch::dispatch::run_contained_regression(
            &request,
            &mut |identity| {
                #[cfg(test)]
                if recovery.is_some() {
                    if let Err(error) = recovery_stage("process spawned") {
                        stage_failure = Some(error.clone());
                        return Err(std::io::Error::other(error));
                    }
                }
                let mut started = base.clone();
                started["record_kind"] = "started".into();
                started["claim_sha256"] = claim_hash.clone().into();
                started["process"] = serde_json::json!({"pid":identity.pid(),"process_birth":identity.process_birth()});
                let bytes = build_operation_started(&started).map_err(std::io::Error::other)?;
                let mut file = operation_create_file(&attempt_dir, "started.json")
                    .map_err(std::io::Error::other)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
                started_hash = Some(operation_sha256(&bytes));
                #[cfg(test)]
                if recovery.is_some() {
                    if let Err(error) = recovery_stage("started record saved") {
                        stage_failure = Some(error.clone());
                        return Err(std::io::Error::other(error));
                    }
                }
                Ok(())
            },
        ))
    };
    #[cfg(test)]
    if let Some(error) = stage_failure {
        return Err(error);
    }
    stdout.sync_all().map_err(|e| e.to_string())?;
    stderr.sync_all().map_err(|e| e.to_string())?;
    #[cfg(test)]
    if recovery.is_some() {
        recovery_stage("output files written")?;
    }
    use dispatch::dispatch::RegressionProcessOutcome as Outcome;
    let duration_ms = match (&result, in_process_result) {
        (Some(result), _) => result.duration_ms(),
        (None, Some((_, millis))) => millis,
        (None, None) => 0,
    };
    let outcome_text = match (&result, in_process_result) {
        (Some(result), _) => format!("{:?}", result.outcome()),
        (None, Some((code, _))) => format!("Exited {{ code: Some({code}) }}"),
        (None, None) => String::new(),
    };
    let mut outcome = match (&result, in_process_result) {
        (None, Some((code, _))) => serde_json::json!({"kind":"exited","code":code}),
        (None, None) => {
            serde_json::json!({"kind":"unknown","stage":"Wait","error":"no operation body"})
        }
        (Some(result), _) => match result.outcome() {
            Outcome::NotStarted { error } => {
                serde_json::json!({"kind":"not_started","stage":"spawn","error":error,"provider_not_launched":true})
            }
            Outcome::Exited { code } => serde_json::json!({"kind":"exited","code":code}),
            Outcome::Terminated { reason } => {
                if let Some(process) = result.process() {
                    let reason = if bounded.is_none() {
                        "start_evidence_rejected".to_owned()
                    } else {
                        format!("{reason:?}")
                    };
                    serde_json::json!({"kind":"terminated","reason":reason,"cleanup":{"owner_pid":process.pid(),"process_birth":process.process_birth(),"containment":if cfg!(windows) {"windows_job"} else {"unix_process_group"},"confirmed_empty":true}})
                } else {
                    serde_json::json!({"kind":"not_started","stage":"pre_provider","error":super::test_engine_units::UNIT_PRELAUNCH_DEADLINE_ERROR,"provider_not_launched":true})
                }
            }
            Outcome::Unconfirmed { stage, error } => {
                serde_json::json!({"kind":"unknown","stage":format!("{stage:?}"),"error":error})
            }
        },
    };
    if let Some((case, _)) =
        expected_case.filter(|_| outcome["kind"] == "exited" && outcome["code"] == 0)
    {
        let output = std::fs::read_to_string(&stdout_path).map_err(|e| e.to_string())?;
        if output
            .lines()
            .filter(|line| line.starts_with(&format!("test {case} ...")))
            .count()
            != 1
            || output
                .lines()
                .filter(|line| line.starts_with("test result:"))
                .count()
                != 1
            || !output.contains("test result: ok. 1 passed; 0 failed; 0 ignored;")
            || duration_ms > limits.deadline_ms
        {
            outcome = serde_json::json!({"kind":"unknown","stage":"coverage","error":"expected one completed exact case within budget"});
        }
    }
    let succeeded = outcome["kind"] == "exited" && outcome["code"] == 0;
    let outcome_record = outcome.clone();
    let mut record = base.clone();
    record["record_kind"] = "result".into();
    record["claim_sha256"] = claim_hash.clone().into();
    record["started_sha256"] = serde_json::json!(started_hash);
    record["outcome"] = outcome;
    record["duration_ms"] = duration_ms.into();
    record["stdout"] = serde_json::json!({"path":"stdout.out","sha256":operation_sha256(&std::fs::read(&stdout_path).map_err(|e| e.to_string())?)});
    record["stderr"] = serde_json::json!({"path":"stderr.out","sha256":operation_sha256(&std::fs::read(&stderr_path).map_err(|e| e.to_string())?)});
    let bytes = build_operation_result(&record)?;
    let mut file = operation_create_file(&attempt_dir, "result.json")?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(test)]
    if recovery.is_some() {
        recovery_stage("result saved")?;
    }
    let mut terminal = base;
    terminal["record_kind"] = "terminal".into();
    terminal["claim_sha256"] = claim_hash.into();
    terminal["started_sha256"] = serde_json::json!(started_hash);
    terminal["result_sha256"] = operation_sha256(&bytes).into();
    terminal["driver_closure"] = serde_json::Value::Null;
    if let Some(driver) = driver.as_deref_mut() {
        driver.pending.push((attempt_dir.clone(), terminal));
    } else {
        let bytes = build_operation_terminal(&terminal)?;
        let mut file = operation_create_file(&attempt_dir, "terminal.json")?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        #[cfg(test)]
        if recovery.is_some() {
            recovery_stage("terminal saved")?;
        }
    }
    println!(
        "REGRESSION: cargo {} outcome={} stdout={} stderr={}",
        argv.join(" "),
        outcome_text,
        stdout_path.display(),
        stderr_path.display()
    );
    Ok(RegressionRun {
        attempt_dir,
        succeeded,
        outcome: outcome_record,
        outcome_text: outcome_text,
    })
}

#[cfg(test)]
pub(super) fn execute_regression_operation(
    workdir: &Path,
    source: &Path,
    task: &str,
    binding: serde_json::Value,
    cwd: &Path,
    argv: &[String],
    bounded: Option<(
        &Path,
        &str,
        &[(std::ffi::OsString, std::ffi::OsString)],
        bool,
    )>,
    expected_case: Option<(&str, bool)>,
    driver: Option<&mut RegressionDriver>,
    recovery: Option<&RecoverySuccessor>,
) -> Result<PathBuf, String> {
    let relative = resolve_receipt_path(Some(source), None, "")?;
    let scope_root = workdir.join(relative.components().collect::<PathBuf>());
    let run = execute_regression_in_scope(
        &scope_root,
        task,
        binding,
        cwd,
        argv,
        bounded,
        expected_case,
        driver,
        recovery,
        RegressionLimits::regression_default_limits(),
    )?;
    if !run.succeeded {
        return Err(format!(
            "regression did not succeed: cargo {}: {}; stdout={}",
            argv.join(" "),
            run.outcome_text,
            run.attempt_dir.join("stdout.out").display()
        ));
    }
    Ok(run.attempt_dir)
}

fn git_current_branch() -> String {
    git_capture(&["rev-parse", "--abbrev-ref", "HEAD"])
}

fn git_head_short() -> String {
    git_capture(&["rev-parse", "--short", "HEAD"])
}

fn git_head_full() -> String {
    git_capture(&["rev-parse", "HEAD"])
}

/// Capture trimmed stdout of a `git` invocation, falling back to `"unknown"` (the spec's
/// git fields are informational; `run_dispatch` re-derives the authoritative values for
/// the executor log).
fn git_capture(args: &[&str]) -> String {
    std::process::Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// The stderr warning lines `cmd_dispatch_script` emits before the dispatch block.
///
/// Routing diagnostics (retired flat-shape entries, wrong-group / unknown roles,
/// malformed entries) were previously swallowed here — `build_dispatch_block` decides
/// OFFLOAD but never surfaced `routing.warnings`, so a retired flat config degraded
/// silently in-process. This seam makes the emission testable: `cmd_dispatch_script`
/// reads the fixed default config path (not in-process-injectable), so the visibility
/// contract is proven by feeding a `RoutingTable` parsed from a temp config here.
fn dispatch_script_warning_lines(routing: &dispatch::routing::RoutingTable) -> Vec<String> {
    routing
        .warnings
        .iter()
        .map(|w| format!("warning: {w}"))
        .collect()
}

/// `gal dispatch-script <intent> [tokens…]` — the chat-control-plane dispatch block
/// emitter ported from the `scripts/gal.ps1`/`gal.sh` `dispatch` branch
/// (refactor-gal-dispatch-script-rust-port). Reads repo state and executor routing,
/// routes to the right block via `crate::dispatch_script::build_dispatch_block`,
/// and prints it. Always exits 0; the block itself carries any `COMMAND: error`.
pub(crate) fn cmd_dispatch_script(args: &[String]) -> ExitCode {
    let intent = args.get(1).map(String::as_str).unwrap_or("");
    let tokens: Vec<String> = args.iter().skip(2).cloned().collect();

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let repo_root = crate::dispatch_script::get_repo_context_root(&cwd);
    let repo_display = crate::dispatch_script::forward_slash(&repo_root);
    let state = crate::dispatch_script::read_state_context(&repo_root);
    let routing = dispatch::routing::load_routing_default();

    // Surface routing diagnostics to the user before the dispatch block — a retired
    // flat config must warn by name, never degrade silently.
    for line in dispatch_script_warning_lines(&routing) {
        eprintln!("{line}");
    }

    let block = crate::dispatch_script::build_dispatch_block(
        intent,
        &tokens,
        &routing,
        &state,
        &repo_display,
    );
    println!("{}", block.render());
    ExitCode::Success
}

/// `gal consult-script <role> [args...]` selects the in-context consult path.
pub(crate) fn cmd_consult_script(args: &[String]) -> ExitCode {
    let mut dispatch_args = vec!["dispatch-script".to_string(), "consult-script".to_string()];
    dispatch_args.extend(args.iter().skip(1).cloned());
    cmd_dispatch_script(&dispatch_args)
}

/// The path form that the runtime records for a work directory, which differs from a
/// temporary directory path when the runner profile has an 8.3 short name.
#[cfg(test)]
fn recorded_form(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .map(|resolved| super::pipeline_execution::strip_windows_verbatim_prefix(&resolved))
        .unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
pub(super) mod bounded_fill_fixture {
    use super::*;
    pub(crate) struct Fixture {
        pub temp: tempfile::TempDir,
        pub root: PathBuf,
        pub source: PathBuf,
        pub task: String,
        pub prompt: String,
        pub spec: String,
        pub receipt: String,
        pub result: String,
    }
    pub(crate) fn build() -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let source = root.join(".dev/plans/bounded.prompt.md");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        let task = format!("T-{:02}", 1);
        let commit = "b".repeat(40);
        let prompt = format!("## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n\n## Test Results\n\n## Status\n\nTask Final Commit: {commit}\n");
        std::fs::write(&source, &prompt).unwrap();
        let block = pipeline::task_spec::extract_plan_task_goal(&prompt, &task).unwrap();
        let argv = vec!["--version".to_owned()];
        let binding = bounded_binding(
            &root,
            &source,
            &task,
            &block,
            "unpinned",
            "unpinned",
            &commit,
            &argv,
            &serde_json::json!({}),
        )
        .unwrap();
        let locator = if cfg!(windows) { "where" } else { "which" };
        let output = std::process::Command::new(locator)
            .arg("git")
            .output()
            .unwrap();
        let located = String::from_utf8(output.stdout).unwrap();
        let program = std::fs::canonicalize(located.lines().next().unwrap()).unwrap();
        let hash = operation_sha256(&std::fs::read(&program).unwrap());
        let environment: Vec<_> = std::env::vars_os().collect();
        let path = execute_regression_operation(
            &root,
            &source,
            &task,
            binding.clone(),
            &root,
            &argv,
            Some((&program, &hash, &environment, true)),
            None,
            None,
            None,
        )
        .unwrap();
        let result_path = path.join("result.json");
        let result = result_path.to_string_lossy().into_owned();
        let id = operation_key(&binding).unwrap();
        let selection_binding = serde_json::json!({"version":1,"run_id":"unpinned","execution_binding_sha256":"unpinned","task_id":task,"commit":commit,"contract_sha256":operation_sha256(block.as_bytes())});
        let bytes = serde_json::to_vec(&serde_json::json!({"binding":selection_binding,"units":[{"id":id,"result":result,"result_sha256":operation_sha256(&std::fs::read(&result_path).unwrap()),"binding":binding}]})).unwrap();
        let digest = operation_sha256(&bytes);
        let name = format!("bounded-selection-{digest}.json");
        let directory = root.join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::write(directory.join(&name), &bytes).unwrap();
        let pointer =
            serde_json::json!({"binding":selection_binding,"manifest":name,"sha256":digest});
        let spec = format!("Bounded Selection: {pointer}\n");
        let evidence = serde_json::json!({"version":1,"mode":"final-only","selected":[id],"completed":[id],"failed":[],"results":[],"differential":null});
        let receipt = format!("### [{task}] 2026-11-20\nVerdict: PASS\nEvidence: git --version passed\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n");
        Fixture {
            temp,
            root,
            source,
            task,
            prompt,
            spec,
            receipt,
            result,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn carry_compat_finalize_routed_without_inherited_custody_acquires_once() {
        use super::finalize_review_tests::{review_body, ReviewFixture};
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(f.launch_count(), 1);
    }

    fn semicolon_outside_code_span(line: &str) -> bool {
        let mut in_code = false;
        line.chars().any(|ch| match ch {
            '`' => {
                in_code = !in_code;
                false
            }
            ';' | '\u{FF1B}' => !in_code,
            _ => false,
        })
    }

    fn status_body_with_final_commit(task: &str, recorded: &str) -> String {
        format!(
            "# Plan\n\n## Status\n\nWorkflow: TEST\nTask Final Commit: {recorded}\n\n### Deviations\n\n| ID | Decision | Detail | Evidence |\n| --- | --- | --- | --- |\n\n## Tasks\n\n- [ ] {task}\n"
        )
    }

    #[test]
    fn prompt_prose_semicolon_drift_record_has_no_prose_semicolon() {
        let task = format!("T-{:02}", 1);
        let recorded = "1111111";
        let head = "2222222";
        let body = status_body_with_final_commit(&task, recorded);

        let updated = super::accept_task_final_commit_drift(&body, &task, recorded, head, "drift")
            .expect("drift accepted");

        let row = updated
            .lines()
            .find(|line| line.contains("Accepted Task Final Commit drift"))
            .expect("drift row written");
        assert!(!semicolon_outside_code_span(row), "{row}");
        assert!(row.contains(&format!(
            "{task}: {recorded} to {head}. task files unchanged."
        )));
        assert!(row.starts_with("| D-01 | Applied |"), "{row}");
        assert!(row.contains(&format!("git diff {recorded}..{head}")));
        assert!(updated.contains(&format!("Task Final Commit: {head}")));
        assert!(updated.contains("Workflow: TEST"));
    }

    #[test]
    fn prompt_prose_semicolon_drift_record_keeps_code_span_semicolons() {
        let task = format!("T-{:02} `a;b`", 1);
        let recorded = "1111111";
        let head = "2222222";
        let body = status_body_with_final_commit(&task, recorded);

        let updated = super::accept_task_final_commit_drift(&body, &task, recorded, head, "drift")
            .expect("drift accepted");

        let row = updated
            .lines()
            .find(|line| line.contains("Accepted Task Final Commit drift"))
            .expect("drift row written");
        assert!(!semicolon_outside_code_span(row), "{row}");
        assert!(row.contains("`a;b`"), "{row}");
        assert!(row.contains(&format!("{recorded} to {head}. task files unchanged.")));
    }

    fn audit_drift_unit_git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    struct AuditDriftRepo {
        dir: tempfile::TempDir,
        prompt: PathBuf,
        task: String,
        recorded: String,
        head: String,
    }

    /// A repo with one ancestor drift commit over `other.txt`. `files` is the Files field of the
    /// task, and `changed` is the file that the drift commit changes.
    fn audit_drift_unit_repo(files: &str, changed: &str) -> AuditDriftRepo {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        audit_drift_unit_git(root, &["init", "-q"]);
        std::fs::write(root.join("task.txt"), "one\n").unwrap();
        std::fs::write(root.join("other.txt"), "one\n").unwrap();
        audit_drift_unit_git(root, &["add", "task.txt", "other.txt"]);
        audit_drift_unit_git(root, &["commit", "-q", "-m", "base"]);
        let recorded = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join(changed), "two\n").unwrap();
        audit_drift_unit_git(root, &["add", changed]);
        audit_drift_unit_git(root, &["commit", "-q", "-m", "next"]);
        let head = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
        let task = tid(1);
        let prompt = root.join(".dev/plans/drift.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(
            &prompt,
            format!("# Plan\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Files**: {files}\n  - Acceptance: Pass.\n\n## Status\n\nTask Final Commit: {recorded}\n"),
        )
        .unwrap();
        AuditDriftRepo {
            dir,
            prompt,
            task,
            recorded,
            head,
        }
    }

    impl AuditDriftRepo {
        fn audit_drift_message(&self) -> String {
            format!(
                "Task Final Commit drift: recorded '{}', HEAD is '{}'",
                self.recorded, self.head
            )
        }

        /// The AUDIT refusal. The plan record must stay as it was.
        fn audit_drift_refusal(&self) -> String {
            let before = std::fs::read(&self.prompt).unwrap();
            let error = validate_task_final_commit(
                self.dir.path(),
                &self.task,
                Some(&self.prompt),
                "audit",
            )
            .unwrap_err();
            assert_eq!(std::fs::read(&self.prompt).unwrap(), before);
            error
        }
    }

    /// A repository with committed Protected Paths and an active task that
    /// declares `Risk: none` only when `risk` is set.
    fn uad_repo(risk: bool) -> (tempfile::TempDir, PathBuf, String, String) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        audit_drift_unit_git(root, &["init", "-q"]);
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(
            root.join(".dev/project.md"),
            "## Protected Paths\n\n- `plugins/`\n",
        )
        .unwrap();
        audit_drift_unit_git(root, &["add", "-f", ".dev/project.md"]);
        audit_drift_unit_git(root, &["commit", "-q", "-m", "base"]);
        let base = audit_drift_unit_git(root, &["rev-parse", "HEAD"]);
        // The common base resolves: HEAD is the tip of main, so refs/gal/last-good decides.
        audit_drift_unit_git(root, &["branch", "-M", "main"]);
        audit_drift_unit_git(root, &["update-ref", "refs/gal/last-good", &base]);
        let task = tid(1);
        let risk = if risk { "  - **Risk**: none\n" } else { "" };
        let text = format!("# Plan\n\n## Tasks\n\n- [ ] {task} — Fixture\n{risk}  - **Files**: `src/data.txt`\n\n## Status\n\nCurrent Task: {task}\nTask Base Commit: {base}\n");
        let prompt = root.join(".dev/plans/uad.prompt.md");
        std::fs::write(&prompt, &text).unwrap();
        (dir, prompt, text, task)
    }

    #[test]
    fn unified_audit_dispatch_entry_refuses_only_new_attempts_that_need_no_audit() {
        let (dir, prompt, text, task) = uad_repo(true);
        let refused = audit_entry_refusal(dir.path(), &prompt, &text, &task, true).unwrap();
        assert!(
            refused.contains(&format!("AUDIT is not required for {task}: risk-none")),
            "{refused}"
        );
        // An open attempt can still be closed or abandoned.
        assert_eq!(
            audit_entry_refusal(dir.path(), &prompt, &text, &task, false),
            None
        );

        let (dir, prompt, text, task) = uad_repo(false);
        let opening = audit_entry_refusal(dir.path(), &prompt, &text, &task, true);
        assert!(
            !opening.unwrap_or_default().contains("not required"),
            "a task without Risk still needs AUDIT"
        );
        assert_eq!(
            audit_entry_refusal(dir.path(), &prompt, &text, &task, false),
            None
        );
    }

    #[test]
    fn unified_audit_dispatch_legacy_host_open_refuses_an_unrequired_audit() {
        let open = |risk: bool| {
            let (dir, prompt, text, task) = uad_repo(risk);
            let scope = dir.path().join(".dev/pipeline/uad").join(&task);
            let mut args = dispatch::cli::parse_args(&[
                "--phase".into(),
                "audit".into(),
                "--task".into(),
                task.clone(),
                "--workdir".into(),
                dir.path().display().to_string(),
            ])
            .unwrap();
            let snapshot = PromptSnapshot {
                digest: String::new(),
                backup: scope.join("audit.prompt.bak"),
                bytes: text.into_bytes(),
            };
            let result = prepare_legacy_host_open(
                &mut args,
                dir.path(),
                &scope,
                &prompt,
                &task,
                "codex",
                "run".into(),
                "1-1",
                &snapshot,
                "spec",
                None,
                None,
                None,
                None,
            );
            assert!(!scope.join("host-attempts").exists());
            result
        };
        assert_eq!(open(true), Err(ExitCode::Error));
        assert_ne!(open(false), Err(ExitCode::Error));
    }

    #[test]
    fn unified_audit_dispatch_checkpoint_replay_follows_the_task_decision() {
        use pipeline::coordinator::{CheckpointKind, CheckpointReceipt, CoordinatorState};
        for (risk, phase) in [(true, "converge"), (false, "audit")] {
            let (dir, _prompt, text, task) = uad_repo(risk);
            let mut state = CoordinatorState::new_legacy("uad", "prompt", task, "test");
            state.activate_codex_stop_v1("activation".into()).unwrap();
            state
                .guarded_entry(
                    super::super::pipeline_driver::coordinator_execution_binding(
                        "uad",
                        &std::fs::canonicalize(dir.path()).unwrap(),
                        &std::env::current_exe().unwrap(),
                    )
                    .unwrap(),
                )
                .unwrap();
            state
                .checkpoint(
                    "checkpoint".into(),
                    CheckpointKind::DocumentationVerification,
                    Some("commit".into()),
                )
                .unwrap();
            let checkpoint = state.checkpoint.as_ref().unwrap();
            let receipt = CheckpointReceipt {
                receipt_id: "receipt".into(),
                checkpoint_id: checkpoint.checkpoint_id.clone(),
                revision: checkpoint.revision,
                prompt_sha256: checkpoint.prompt_sha256.clone(),
                execution_binding_sha256: checkpoint.execution_binding_sha256.clone(),
                commit: checkpoint.commit.clone(),
                accepted: true,
            };
            // The original transition and the handback replay share this call.
            let mut replayed = state.clone();
            for target in [&mut state, &mut replayed] {
                super::super::documentation_verification::consume_audit_checkpoint(
                    target,
                    dir.path(),
                    &text,
                    receipt.clone(),
                )
                .unwrap();
                assert_eq!(target.phase, phase);
            }
            assert_eq!(state, replayed);
        }
    }

    #[test]
    fn audit_drift_without_a_run_record_names_the_reason_and_asks_for_test() {
        let repo = audit_drift_unit_repo("`task.txt`", "other.txt");
        assert_eq!(
            repo.audit_drift_refusal(),
            format!(
                "{}; task-level evidence query did not pass: no-run-record; run --phase test first",
                repo.audit_drift_message()
            )
        );
    }

    #[test]
    fn audit_drift_from_a_non_ancestor_keeps_the_original_message() {
        let mut repo = audit_drift_unit_repo("`task.txt`", "other.txt");
        audit_drift_unit_git(repo.dir.path(), &["reset", "--hard", "-q", &repo.recorded]);
        let prompt = std::fs::read_to_string(&repo.prompt).unwrap();
        std::fs::write(&repo.prompt, prompt.replace(&repo.recorded, &repo.head)).unwrap();
        std::mem::swap(&mut repo.recorded, &mut repo.head);
        assert_eq!(repo.audit_drift_refusal(), repo.audit_drift_message());
    }

    #[test]
    fn audit_drift_with_empty_files_keeps_the_original_message() {
        let repo = audit_drift_unit_repo("", "other.txt");
        assert_eq!(repo.audit_drift_refusal(), repo.audit_drift_message());
    }

    #[test]
    fn audit_drift_over_a_task_file_keeps_the_original_hit_message() {
        let repo = audit_drift_unit_repo("`task.txt`", "task.txt");
        assert_eq!(
            repo.audit_drift_refusal(),
            format!("{}; task file hits: task.txt", repo.audit_drift_message())
        );
    }

    #[test]
    fn audit_drift_of_a_docs_task_with_a_verification_record_stays_unconditional() {
        // The drift hits a task file, so any later check would answer with another message.
        let repo = audit_drift_unit_repo("`task.txt`", "task.txt");
        let record = repo.dir.path().join(".dev/pipeline/drift").join(&repo.task);
        std::fs::create_dir_all(&record).unwrap();
        std::fs::write(record.join("documentation-accepted.json"), "{}").unwrap();
        assert_eq!(
            repo.audit_drift_refusal(),
            format!("{}; run --phase test first", repo.audit_drift_message())
        );
    }

    #[test]
    fn audit_drift_rebinding_leaves_the_prompt_alone_when_the_query_does_not_pass() {
        let repo = audit_drift_unit_repo("`task.txt`", "other.txt");
        let prompt = std::fs::read_to_string(&repo.prompt).unwrap();
        for tested in [repo.head.as_str(), repo.recorded.as_str()] {
            let receipt = format!("Bounded Selection: {{\"binding\":{{\"commit\":\"{tested}\"}}}}");
            let bound = super::audit_drift_rebound_prompt(
                repo.dir.path(),
                &repo.prompt,
                &prompt,
                &repo.task,
                &receipt,
            );
            assert_eq!(bound, prompt);
        }
    }

    #[test]
    fn bounded_differential_rejects_unproven_execution() {
        let task = tid(1);
        let prompt = format!("## Tasks\n- [ ] {task} — differential\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"differential\"}}\n");
        let evidence = serde_json::json!({"version":1,"mode":"differential","selected":["case"],"completed":["case"],"failed":[],"results":["result"],"differential":{"base_commit":"a".repeat(40),"final_commit":"b".repeat(40),"command":["cargo","test"],"probe_sha256":"c".repeat(64),"assertion":"behavior","kind":"assertion","base_outcome":"assertion-failed","final_outcome":"pass","diagnostics":[],"declared_symbols":[]}});
        let receipt = format!("Verdict: PASS\nAcceptance Evidence: {evidence}\n");
        let error = validate_bounded_phase_receipt(
            Path::new("."),
            Path::new("plan"),
            prompt.as_bytes(),
            receipt.as_bytes(),
            "test",
            &task,
            None,
        )
        .unwrap_err();
        assert!(error.contains("paired execution provenance"), "{error}");
    }

    #[test]
    fn failure_kind_every_failure_exit_has_a_typed_result() {
        assert_eq!(
            super::pre_dispatch_exit(ExitCode::Usage),
            super::PhaseExit::failure(ExitCode::Usage, super::PhaseFailure::Refused)
        );
        assert_eq!(
            super::pre_dispatch_exit(ExitCode::Error),
            super::PhaseExit::failure(ExitCode::Error, super::PhaseFailure::Refused)
        );
        assert_eq!(
            super::pre_dispatch_exit(ExitCode::Success),
            super::PhaseExit::success(ExitCode::Success)
        );
        for host in [false, true] {
            assert_eq!(
                super::dispatch_result_failure(0, Some("completed"), None, host),
                None
            );
            for state in super::REDISPATCHABLE_TERMINAL_STATES {
                assert_eq!(
                    super::dispatch_result_failure(1, Some(state), None, host),
                    Some(super::PhaseFailure::Executor),
                    "{state}"
                );
            }
            for state in ["workdir-escape", "workdir-changed", "completed"] {
                assert_eq!(
                    super::dispatch_result_failure(1, Some(state), None, host),
                    Some(super::PhaseFailure::Unclassified),
                    "{state}"
                );
            }
            assert_eq!(
                super::dispatch_result_failure(1, None, Some("spawn-failed"), host),
                Some(super::PhaseFailure::Unclassified)
            );
        }
        assert_eq!(
            super::BoundedReceiptError::Format("verdict".into()).phase_failure(),
            super::PhaseFailure::Format
        );
        assert_eq!(
            super::BoundedReceiptError::Unclassified("scope-gap".into()).phase_failure(),
            super::PhaseFailure::Unclassified
        );
    }

    #[test]
    fn failure_kind_route_unresolvable_is_judged_per_mode() {
        for reason in ["no-routing", "routing-invalid"] {
            assert_eq!(
                super::dispatch_result_failure(2, None, Some(reason), false),
                Some(super::PhaseFailure::RouteUnresolvable(reason.into()))
            );
        }
        assert_eq!(
            super::dispatch_result_failure(2, None, Some("routing-invalid"), true),
            Some(super::PhaseFailure::RouteUnresolvable(
                "routing-invalid".into()
            ))
        );
        // Host mode opens the host attempt before it reads the routing table.
        assert_eq!(
            super::dispatch_result_failure(2, None, Some("no-routing"), true),
            Some(super::PhaseFailure::Unclassified)
        );
        assert_eq!(
            super::route_unresolvable_reason(Some("no-routing"), true),
            None
        );
        assert_eq!(
            super::route_unresolvable_reason(Some("routing-invalid"), true),
            Some("routing-invalid".into())
        );
        assert_eq!(super::route_unresolvable_reason(None, false), None);
    }

    /// Write one bounded selection manifest and return its pointer, bound to
    /// the binding of `pointer`.
    fn failure_kind_manifest_pointer(
        root: &Path,
        source: &Path,
        task: &str,
        pointer: &str,
        manifest: serde_json::Value,
    ) -> String {
        let binding =
            serde_json::from_str::<serde_json::Value>(pointer).unwrap()["binding"].clone();
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let digest = operation_sha256(&bytes);
        let name = format!("bounded-selection-{digest}.json");
        let directory = root.join(resolve_receipt_path(Some(source), Some(task), "").unwrap());
        std::fs::write(directory.join(&name), &bytes).unwrap();
        serde_json::json!({"binding":binding,"manifest":name,"sha256":digest}).to_string()
    }

    #[test]
    fn failure_kind_bounded_receipt_error_kinds() {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
        let evidence = acceptance_evidence_value(
            serde_json::json!(["case-a"]),
            serde_json::json!(["case-a"]),
            serde_json::json!([]),
        );
        let check = |prompt: &str, receipt: &str| {
            super::classify_bounded_phase_receipt(
                temp.path(),
                &source,
                prompt.as_bytes(),
                receipt.as_bytes(),
                "test",
                &task,
                None,
            )
            .unwrap_err()
        };
        let receipt_with = |selection: &str| {
            format!(
                "Verdict: PASS\nBounded Selection: {selection}\nAcceptance Evidence: {evidence}\n"
            )
        };
        let tail = format!("Bounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n");
        for receipt in [
            tail.clone(),
            format!("Verdict: PASS\nVerdict: PASS\n{tail}"),
            format!("Verdict: MAYBE\n{tail}"),
        ] {
            assert!(
                matches!(
                    check(&prompt, &receipt),
                    super::BoundedReceiptError::Format(_)
                ),
                "{receipt}"
            );
        }

        let differential = prompt.replace("\"final-only\"", "\"differential\"");
        let error = check(&differential, &receipt_with(&pointer));
        assert!(error.to_string().starts_with("scope-gap:"), "{error}");
        assert!(matches!(error, super::BoundedReceiptError::Unclassified(_)));

        let mut foreign: serde_json::Value = serde_json::from_str(&pointer).unwrap();
        foreign["binding"]["commit"] = serde_json::json!("c".repeat(40));
        let error = check(&prompt, &receipt_with(&foreign.to_string()));
        assert!(
            error
                .to_string()
                .starts_with("bounded selection pointer binding mismatch"),
            "{error}"
        );
        assert!(matches!(error, super::BoundedReceiptError::Unclassified(_)));

        let mut stale: serde_json::Value = serde_json::from_str(&pointer).unwrap();
        stale["binding"]["run_id"] = serde_json::json!("other-run");
        let selection = failure_kind_manifest_pointer(
            temp.path(),
            &source,
            &task,
            &pointer,
            serde_json::json!({"binding":stale["binding"],"units":[]}),
        );
        let error = check(&prompt, &receipt_with(&selection));
        assert_eq!(error.to_string(), "bounded selection binding mismatch");
        assert!(matches!(error, super::BoundedReceiptError::Unclassified(_)));

        let based = prompt.replace(
            "Task Final Commit:",
            &format!("Task Base Commit: {}\nTask Final Commit:", "d".repeat(40)),
        );
        let binding =
            serde_json::from_str::<serde_json::Value>(&pointer).unwrap()["binding"].clone();
        let impact = failure_kind_manifest_pointer(
            temp.path(),
            &source,
            &task,
            &pointer,
            serde_json::json!({"binding":binding,"units":[],"impact":{
                "base_commit":"e".repeat(40),"final_commit":"b".repeat(40),"changed_inputs":[],
                "required_targets":[],"excluded_targets":[],"documents":[],
                "classification":"code-tests"}}),
        );
        let error = check(&based, &receipt_with(&impact));
        assert_eq!(error.to_string(), "bounded impact commit binding mismatch");
        assert!(matches!(error, super::BoundedReceiptError::Unclassified(_)));
    }

    #[test]
    fn format_resend_removes_only_the_phase_result_section() {
        let task = tid(1);
        let other = tid(2);
        let plan = |test_results: &str| {
            format!(
                "# Plan\r\n\r\n## Test Plan\r\n\r\n| ID | Criteria |\r\n| --- | --- |\r\n| probe | {{\"criterion_id\":\"c\"}} |\r\n\r\n## Test Results\r\n\r\n### [{other}] 2026-11-27\r\nVerdict: PASS\r\n\r\n{test_results}## Review Results\r\n\r\n### [{task}] 2026-11-28\r\n<!-- AUDIT_REVIEW: CLEAR -->\r\n"
            )
        };
        let placed = plan(&format!(
            "### [{task}] 2026-11-28\r\nVerdict: MAYBE\r\n\r\n"
        ));
        let kept = super::remove_phase_result_section(&placed, "test", &task).unwrap();
        assert_eq!(kept, plan(""));
        assert_eq!(
            super::remove_phase_result_section(&kept, "test", &task),
            None
        );
        // Only the review section of this task changes for the audit phase.
        let without_review = super::remove_phase_result_section(&placed, "audit", &task).unwrap();
        assert!(without_review.ends_with("## Review Results\r\n\r\n"));
        assert!(without_review.starts_with(&placed[..placed.find("## Review Results").unwrap()]));
        assert_eq!(
            super::remove_phase_result_section(&placed, "fix", &task),
            None
        );
    }

    #[test]
    fn executor_redispatch_replay_release_needs_all_four_conditions() {
        let task = tid(1);
        let held = super::FixReplayRelease {
            fingerprint: "a".repeat(64),
            task: task.clone(),
            phase: "fix".into(),
            last_attempt_holds: true,
            marker_created: true,
        };
        let released = |release: Option<&super::FixReplayRelease>| {
            super::fix_replay_released(release, &"a".repeat(64), &task)
        };
        assert!(released(Some(&held)));
        // Without the in-process release nothing is released.
        assert!(!released(None));
        for broken in [
            super::FixReplayRelease {
                fingerprint: "b".repeat(64),
                ..held.clone()
            },
            super::FixReplayRelease {
                task: tid(2),
                ..held.clone()
            },
            super::FixReplayRelease {
                phase: "test".into(),
                ..held.clone()
            },
            super::FixReplayRelease {
                last_attempt_holds: false,
                ..held.clone()
            },
            // The released marker already existed.
            super::FixReplayRelease {
                marker_created: false,
                ..held.clone()
            },
        ] {
            assert!(!released(Some(&broken)), "{broken:?}");
        }
    }
    fn acceptance_evidence_setup(
        root: &Path,
        ids: &[&str],
    ) -> (std::path::PathBuf, String, String, String) {
        let task = tid(1);
        let source = root.join(".dev/plans/bounded.prompt.md");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        let commit = "b".repeat(40);
        let prompt = format!(
            "## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n\n## Status\n\nTask Final Commit: {commit}\n"
        );
        std::fs::write(&source, &prompt).unwrap();
        let block = pipeline::task_spec::extract_plan_task_goal(&prompt, &task).unwrap();
        let binding = serde_json::json!({"version":1,"run_id":"unpinned",
            "execution_binding_sha256":"unpinned","task_id":task,"commit":commit,
            "contract_sha256":operation_sha256(block.as_bytes())});
        let units: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| {
                serde_json::json!({"id":id,"result":format!("results/{id}/result.json"),
                    "result_sha256":"0".repeat(64),"binding":{}})
            })
            .collect();
        let manifest =
            serde_json::to_vec(&serde_json::json!({"binding":binding,"units":units})).unwrap();
        let digest = operation_sha256(&manifest);
        let name = format!("bounded-selection-{digest}.json");
        let directory = root.join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(&name), &manifest).unwrap();
        let pointer = serde_json::json!({"binding":binding,"manifest":name,"sha256":digest});
        (source, task, prompt, pointer.to_string())
    }

    fn acceptance_evidence_value(
        selected: serde_json::Value,
        completed: serde_json::Value,
        results: serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!({"version":1,"mode":"final-only","selected":selected,
            "completed":completed,"failed":[],"results":results,"differential":null})
    }

    #[test]
    fn bounded_results_fill_real_records_prepare_and_render() {
        let f = super::bounded_fill_fixture::build();
        let filled = super::prepare_bounded_phase_receipt(
            &f.root,
            &f.source,
            f.prompt.as_bytes(),
            f.receipt.as_bytes(),
            "test",
            &f.task,
            Some(&f.spec),
        )
        .unwrap();
        let text = std::str::from_utf8(&filled).unwrap();
        let row = text
            .lines()
            .find_map(|line| pipeline::task_spec::receipt_field(line, "Acceptance Evidence"))
            .unwrap();
        let evidence: serde_json::Value = serde_json::from_str(row).unwrap();
        assert_eq!(evidence["results"][0], f.result);
        let operations = f
            .root
            .join(resolve_receipt_path(Some(&f.source), Some(&f.task), "operations").unwrap());
        assert!(std::fs::canonicalize(&f.result)
            .unwrap()
            .starts_with(std::fs::canonicalize(operations).unwrap()));
        assert!(pipeline::task_spec::render_phase_writeback(
            f.prompt.as_bytes(),
            &filled,
            "test",
            &f.task
        )
        .is_ok());
        let error = pipeline::task_spec::render_phase_writeback(
            f.prompt.as_bytes(),
            f.receipt.as_bytes(),
            "test",
            &f.task,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("must not be empty"), "{error}");
        let _ = &f.temp;
    }

    #[test]
    fn bounded_results_fill_order_preserves_other_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, prompt, pointer) =
            acceptance_evidence_setup(temp.path(), &["case-a", "case-b"]);
        let evidence = acceptance_evidence_value(
            serde_json::json!(["case-a", "case-b"]),
            serde_json::json!(["case-a", "case-b"]),
            serde_json::json!([]),
        );
        let receipt = format!("Verdict: PASS\r\nBounded Selection: {pointer}\r\n- **Acceptance Evidence:** {evidence}  \r\nTail\r\n");
        let spec = format!("Bounded Selection: {pointer}");
        let filled = super::fill_bounded_results(
            temp.path(),
            &source,
            prompt.as_bytes(),
            receipt.as_bytes(),
            "test",
            &task,
            Some(&spec),
        )
        .unwrap();
        let expected = evidence.to_string().replace(
            "\"results\":[]",
            "\"results\":[\"results/case-a/result.json\",\"results/case-b/result.json\"]",
        );
        assert_eq!(
            String::from_utf8(filled).unwrap(),
            receipt.replace(&evidence.to_string(), &expected)
        );
        let manifest = super::read_bounded_selection_manifest(
            temp.path(),
            &source,
            &task,
            &serde_json::from_str(&pointer).unwrap(),
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&expected).unwrap();
        super::acceptance_selection_diagnostic(&parsed, manifest["units"].as_array().unwrap())
            .unwrap();
    }

    #[test]
    fn bounded_results_fill_tamper_rejects_pointer_and_digest() {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, prompt, pointer) =
            acceptance_evidence_setup(temp.path(), &["case-a", "case-b"]);
        let spec = format!("Bounded Selection: {pointer}");
        let evidence = acceptance_evidence_value(
            serde_json::json!(["case-a", "case-b"]),
            serde_json::json!(["case-a", "case-b"]),
            serde_json::json!([]),
        );
        let receipt = format!(
            "Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n"
        );
        for (results, expected) in [
            (
                serde_json::json!(["results/case-a/result.json", "results/result.json"]),
                "extra",
            ),
            (
                serde_json::json!(["results/case-a/result.json", "results/other/result.json"]),
                "extra",
            ),
            (serde_json::json!(["results/case-a/result.json"]), "missing"),
        ] {
            let value = acceptance_evidence_value(
                serde_json::json!(["case-a", "case-b"]),
                serde_json::json!(["case-a", "case-b"]),
                results,
            );
            let bad = format!(
                "Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {value}\n"
            );
            let error = super::prepare_bounded_phase_receipt(
                temp.path(),
                &source,
                prompt.as_bytes(),
                bad.as_bytes(),
                "test",
                &task,
                Some(&spec),
            )
            .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        let wrong = format!("Bounded Selection: {{\"sha256\":\"{}\"}}", "0".repeat(64));
        let fill = |spec: &str| {
            super::prepare_bounded_phase_receipt(
                temp.path(),
                &source,
                prompt.as_bytes(),
                receipt.as_bytes(),
                "test",
                &task,
                Some(spec),
            )
        };
        assert_eq!(
            fill(&wrong).unwrap_err().to_string(),
            "bounded selection differs from the attempt spec"
        );
        let value: serde_json::Value = serde_json::from_str(&pointer).unwrap();
        let directory = temp
            .path()
            .join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::write(
            directory.join(value["manifest"].as_str().unwrap()),
            b"tampered",
        )
        .unwrap();
        assert_eq!(
            fill(&spec).unwrap_err().to_string(),
            "bounded selection digest mismatch"
        );
    }

    #[test]
    fn bounded_results_fill_scope_respects_visible_rows() {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
        let evidence = acceptance_evidence_value(
            serde_json::json!(["case-a"]),
            serde_json::json!(["case-a"]),
            serde_json::json!([]),
        );
        let row = format!("Acceptance Evidence: {evidence}");
        let spec = format!("Bounded Selection: {pointer}");
        let receipt = format!("Verdict: PASS\nBounded Selection: {pointer}\n{row}\n");
        let fill = |input: &str, phase: &str, selection: Option<&str>, plan: &str| {
            super::fill_bounded_results(
                temp.path(),
                &source,
                plan.as_bytes(),
                input.as_bytes(),
                phase,
                &task,
                selection,
            )
            .unwrap()
        };
        for input in [
            receipt.replace("PASS", "FAIL"),
            receipt.replace("PASS", "BLOCKED"),
            receipt.replace(&row, ""),
            format!("{receipt}{row}\n"),
        ] {
            assert_eq!(fill(&input, "test", Some(&spec), &prompt), input.as_bytes());
        }
        assert_eq!(
            fill(&receipt, "audit", Some(&spec), &prompt),
            receipt.as_bytes()
        );
        assert_eq!(fill(&receipt, "test", None, &prompt), receipt.as_bytes());
        assert_eq!(
            fill(
                &receipt,
                "test",
                Some(&spec),
                &format!("## Tasks\n- [ ] {task} — Fixture\n")
            ),
            receipt.as_bytes()
        );
        let fenced = format!("{receipt}\x60\x60\x60\n{row}\n\x60\x60\x60\n");
        let filled = String::from_utf8(fill(&fenced, "test", Some(&spec), &prompt)).unwrap();
        assert!(filled.ends_with(&format!("\x60\x60\x60\n{row}\n\x60\x60\x60\n")));
        assert!(filled.contains("results/case-a/result.json"));
    }

    #[test]
    fn bounded_results_fill_spec_checks_manifest_digest() {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, _, pointer) = acceptance_evidence_setup(temp.path(), &["case-a"]);
        let text = super::bounded_spec_arrays(temp.path(), &source, &task, &pointer).unwrap();
        assert!(text.contains(
            "Set Acceptance Evidence results to [] and the runtime fills it from this manifest."
        ));
        assert!(text.contains("results/case-a/result.json"));
        let value: serde_json::Value = serde_json::from_str(&pointer).unwrap();
        let directory = temp
            .path()
            .join(resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::write(
            directory.join(value["manifest"].as_str().unwrap()),
            b"tampered",
        )
        .unwrap();
        assert_eq!(
            super::bounded_spec_arrays(temp.path(), &source, &task, &pointer).unwrap_err(),
            "bounded selection digest mismatch"
        );
    }

    #[test]
    fn acceptance_evidence_write_back_names_field_for_bad_inputs() {
        let two = ["case-a", "case-b"];
        let one = ["case-a"];
        let path_a = "results/case-a/result.json";
        let path_b = "results/case-b/result.json";
        let both = serde_json::json!(["case-a", "case-b"]);
        let cases: Vec<(
            &[&str],
            serde_json::Value,
            serde_json::Value,
            serde_json::Value,
            &str,
        )> = vec![
            (
                two.as_slice(),
                both.clone(),
                both.clone(),
                serde_json::json!({"0": path_a}),
                "`results` must be an array of strings",
            ),
            (
                two.as_slice(),
                both.clone(),
                both.clone(),
                serde_json::json!([{"path": path_a}, path_b]),
                "`results[0]` must be a string",
            ),
            (
                two.as_slice(),
                both.clone(),
                both.clone(),
                serde_json::json!([path_a, "results/rewritten/result.json"]),
                "receipt index 1",
            ),
            (
                two.as_slice(),
                both.clone(),
                both.clone(),
                serde_json::json!([path_a]),
                "missing `results` value `results/case-b/result.json` at manifest index 1",
            ),
            (
                one.as_slice(),
                serde_json::json!(["case-a"]),
                serde_json::json!(["case-a"]),
                serde_json::json!([]),
                "missing `results` value `results/case-a/result.json` at manifest index 0",
            ),
            (
                two.as_slice(),
                both.clone(),
                serde_json::json!(["case-a"]),
                serde_json::json!([path_a, path_b]),
                "`selected[1]` `case-b` is not in `completed`",
            ),
        ];
        for (ids, selected, completed, results, expected) in cases {
            let temp = tempfile::tempdir().unwrap();
            let (source, task, prompt, pointer) = acceptance_evidence_setup(temp.path(), ids);
            let evidence = acceptance_evidence_value(selected, completed, results);
            let receipt = format!(
                "Verdict: PASS\nBounded Selection: {pointer}\nAcceptance Evidence: {evidence}\n"
            );
            let error = validate_bounded_phase_receipt(
                temp.path(),
                &source,
                prompt.as_bytes(),
                receipt.as_bytes(),
                "test",
                &task,
                None,
            )
            .unwrap_err();
            assert!(error.contains(expected), "expected `{expected}` in {error}");
        }
    }

    #[test]
    fn acceptance_evidence_fail_receipt_without_pass_evidence_is_accepted() {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, prompt, _pointer) =
            acceptance_evidence_setup(temp.path(), ["case-a", "case-b"].as_slice());
        validate_bounded_phase_receipt(
            temp.path(),
            &source,
            prompt.as_bytes(),
            b"Verdict: FAIL\n",
            "test",
            &task,
            None,
        )
        .unwrap();
    }

    #[test]
    fn acceptance_evidence_reordered_equal_sets_pass_selection_diagnostic() {
        let units: Vec<serde_json::Value> = ["case-a", "case-b"]
            .iter()
            .map(|id| serde_json::json!({"id":id,"result":format!("results/{id}/result.json")}))
            .collect();
        let evidence = acceptance_evidence_value(
            serde_json::json!(["case-b", "case-a"]),
            serde_json::json!(["case-b", "case-a"]),
            serde_json::json!(["results/case-b/result.json", "results/case-a/result.json"]),
        );
        super::acceptance_selection_diagnostic(&evidence, &units).unwrap();
    }

    #[test]
    fn acceptance_evidence_spec_lists_selected_and_results_in_manifest_order() {
        let temp = tempfile::tempdir().unwrap();
        let (source, task, _prompt, pointer) =
            acceptance_evidence_setup(temp.path(), ["case-a", "case-b"].as_slice());
        let arrays = super::bounded_spec_arrays(temp.path(), &source, &task, &pointer).unwrap();
        assert!(
            arrays.contains(r#"selected: ["case-a","case-b"]"#),
            "{arrays}"
        );
        assert!(
            arrays.contains(
                r#"results: ["results/case-a/result.json","results/case-b/result.json"]"#
            ),
            "{arrays}"
        );
    }

    #[test]
    fn regression_identity_defaults_to_unpinned_without_preflight() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join(".dev/plans/fixture.prompt.md");
        let identity = super::regression_identity(temp.path(), &source).unwrap();
        assert_eq!(identity, ("unpinned".into(), "unpinned".into()));
        let receipt = temp.path().join(
            super::resolve_receipt_path(Some(&source), None, "preflight.receipt.md").unwrap(),
        );
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(
            &receipt,
            "run_id: run-1\nhost: none\ndispatch_mode: routed\n",
        )
        .unwrap();
        assert_eq!(
            super::regression_identity(temp.path(), &source).unwrap(),
            identity
        );
    }

    #[test]
    fn preflight_identity_changes_operation_key() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join(".dev/plans/fixture.prompt.md");
        let unpinned = super::regression_identity(temp.path(), &source).unwrap();
        let receipt = temp.path().join(
            super::resolve_receipt_path(Some(&source), None, "preflight.receipt.md").unwrap(),
        );
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        let digest = "a".repeat(64);
        std::fs::write(&receipt, format!("run_id: run-1\nhost: none\ndispatch_mode: routed\nexecution_binding_sha256: {digest}\n")).unwrap();
        let pinned = super::regression_identity(temp.path(), &source).unwrap();
        assert_eq!(pinned, ("run-1".into(), digest));
        let mut binding = serde_json::json!({"schema_version": 1, "canonical_worktree": "/work", "canonical_prompt_path": "/work/plan", "plan_scope": "plan", "run_id": unpinned.0, "task_id": "task", "phase": "test", "commit": "commit", "prompt_sha256": "prompt", "execution_binding_sha256": unpinned.1, "baseline_sha256": "baseline", "authority": {"kind": "regression", "argv": ["test"], "acceptance_sha256": "acceptance"}});
        let unpinned_key = super::operation_key(&binding).unwrap();
        binding["run_id"] = pinned.0.into();
        binding["execution_binding_sha256"] = pinned.1.into();
        assert_ne!(unpinned_key, super::operation_key(&binding).unwrap());
    }

    #[test]
    fn invalid_regression_group_is_rejected_before_execution() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("fixture.prompt.md");
        let task = format!("{}-{:02}", 'T', 1);
        std::fs::write(
            &source,
            format!("## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p first` and `cargo test -p second --unknown`\n"),
        )
        .unwrap();
        let error =
            super::run_task_regressions(temp.path(), &source, &task, "run", "binding", None, None)
                .unwrap_err();
        assert!(error.contains("invalid regression declaration"), "{error}");
        assert!(!temp.path().join(".dev").exists());
    }

    #[test]
    fn operation_regression_reuses_and_preserves_unfinished_records() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"regression-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "#[test] fn passes() {}\n").unwrap();
        let source = root.join(".dev/plans/fixture.prompt.md");
        let task = format!("{}-{:02}", 'T', 1);
        let prompt = |sha: &str| {
            format!(
                "## Status\n\nTask Final Commit: {sha}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p regression-fixture --lib` and `cargo test -p regression-fixture`\n"
            )
        };
        let first = "a".repeat(40);
        std::fs::write(&source, prompt(&first)).unwrap();
        super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        let operations = directory.join("operations");
        let keys: Vec<_> = std::fs::read_dir(&operations)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(keys.len(), 1);
        for key in &keys {
            let attempt = std::fs::read_dir(key)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let read = |name: &str| std::fs::read(attempt.join(name)).unwrap();
            let claim = read("claim.json");
            let started = read("started.json");
            let result = read("result.json");
            let terminal = read("terminal.json");
            let claim_value = super::parse_operation_claim(&claim).unwrap();
            let started_value = super::parse_operation_started(&started).unwrap();
            let result_value = super::parse_operation_result(&result).unwrap();
            let terminal_value = super::parse_operation_terminal(&terminal).unwrap();
            assert_eq!(
                claim_value["operation_key"],
                key.file_name().unwrap().to_str().unwrap()
            );
            assert_eq!(
                started_value["claim_sha256"],
                super::operation_sha256(&claim)
            );
            assert_eq!(
                result_value["claim_sha256"],
                super::operation_sha256(&claim)
            );
            assert_eq!(
                result_value["started_sha256"],
                super::operation_sha256(&started)
            );
            assert_eq!(
                terminal_value["claim_sha256"],
                super::operation_sha256(&claim)
            );
            assert_eq!(
                terminal_value["started_sha256"],
                super::operation_sha256(&started)
            );
            assert_eq!(
                terminal_value["result_sha256"],
                super::operation_sha256(&result)
            );
            for name in ["stdout", "stderr"] {
                assert_eq!(
                    result_value[name]["sha256"],
                    super::operation_sha256(&read(&format!("{name}.out")))
                );
            }
            assert_eq!(std::fs::read_dir(attempt).unwrap().count(), 6);
        }
        super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
        assert!(keys
            .iter()
            .all(|key| std::fs::read_dir(key).unwrap().count() == 1));
        let attempt = std::fs::read_dir(&keys[0])
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let names = [
            "claim.json",
            "started.json",
            "result.json",
            "terminal.json",
            "stdout.out",
            "stderr.out",
        ];
        let originals: Vec<_> = names
            .iter()
            .map(|name| std::fs::read(attempt.join(name)).unwrap())
            .collect();
        let restore = || {
            for (name, bytes) in names.iter().zip(&originals) {
                std::fs::write(attempt.join(name), bytes).unwrap();
            }
        };
        for mutation in [
            "unfinished",
            "digest",
            "output",
            "unknown",
            "missing",
            "duplicate",
            "version",
            "truncated",
            "nonzero",
            "null-exit",
        ] {
            restore();
            match mutation {
                "unfinished" => std::fs::remove_file(attempt.join("terminal.json")).unwrap(),
                "digest" => std::fs::write(
                    attempt.join("result.json"),
                    [originals[2].as_slice(), b" "].concat(),
                )
                .unwrap(),
                "output" => std::fs::write(attempt.join("stdout.out"), b"corrupt").unwrap(),
                "truncated" => std::fs::write(attempt.join("claim.json"), b"{").unwrap(),
                "duplicate" => std::fs::write(
                    attempt.join("claim.json"),
                    [b"{\"schema_version\":1,".as_slice(), &originals[0][1..]].concat(),
                )
                .unwrap(),
                "unknown" | "missing" | "version" => {
                    let mut claim: serde_json::Value =
                        serde_json::from_slice(&originals[0]).unwrap();
                    match mutation {
                        "unknown" => claim["extra"] = true.into(),
                        "missing" => {
                            claim.as_object_mut().unwrap().remove("owner");
                        }
                        _ => claim["schema_version"] = 2.into(),
                    }
                    std::fs::write(
                        attempt.join("claim.json"),
                        serde_json::to_vec(&claim).unwrap(),
                    )
                    .unwrap();
                }
                _ => {
                    let mut result: serde_json::Value =
                        serde_json::from_slice(&originals[2]).unwrap();
                    result["outcome"]["code"] = if mutation == "nonzero" {
                        1.into()
                    } else {
                        serde_json::Value::Null
                    };
                    let bytes = serde_json::to_vec(&result).unwrap();
                    std::fs::write(attempt.join("result.json"), &bytes).unwrap();
                    let mut terminal: serde_json::Value =
                        serde_json::from_slice(&originals[3]).unwrap();
                    terminal["result_sha256"] = super::operation_sha256(&bytes).into();
                    std::fs::write(
                        attempt.join("terminal.json"),
                        serde_json::to_vec(&terminal).unwrap(),
                    )
                    .unwrap();
                }
            }
            assert!(
                super::run_task_regressions(root, &source, &task, "run", "binding", None, None)
                    .is_err(),
                "accepted {mutation}"
            );
        }
        restore();
        let duplicate = keys[0].join("another-attempt");
        std::fs::create_dir(&duplicate).unwrap();
        for name in ["stdout.out", "stderr.out"] {
            std::fs::copy(attempt.join(name), duplicate.join(name)).unwrap();
        }
        let mut records: Vec<serde_json::Value> = originals[..4]
            .iter()
            .map(|bytes| serde_json::from_slice(bytes).unwrap())
            .collect();
        for record in &mut records {
            record["attempt_id"] = "another-attempt".into();
        }
        let claim = serde_json::to_vec(&records[0]).unwrap();
        records[1]["claim_sha256"] = super::operation_sha256(&claim).into();
        let started = serde_json::to_vec(&records[1]).unwrap();
        records[2]["claim_sha256"] = super::operation_sha256(&claim).into();
        records[2]["started_sha256"] = super::operation_sha256(&started).into();
        let result = serde_json::to_vec(&records[2]).unwrap();
        records[3]["claim_sha256"] = super::operation_sha256(&claim).into();
        records[3]["started_sha256"] = super::operation_sha256(&started).into();
        records[3]["result_sha256"] = super::operation_sha256(&result).into();
        let terminal = serde_json::to_vec(&records[3]).unwrap();
        for (name, bytes) in names[..4].iter().zip([claim, started, result, terminal]) {
            std::fs::write(duplicate.join(name), bytes).unwrap();
        }
        let error = super::run_task_regressions(root, &source, &task, "run", "binding", None, None)
            .unwrap_err();
        assert!(error.contains("duplicate reusable"), "{error}");
        std::fs::remove_dir_all(duplicate).unwrap();
        let second = "b".repeat(40);
        std::fs::write(&source, prompt(&second)).unwrap();
        super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
        assert_eq!(std::fs::read_dir(&operations).unwrap().count(), 2);
        std::fs::write(&source, prompt(&first).replace("--lib", "--lib --offline")).unwrap();
        super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
        assert!(std::fs::read_dir(&operations).unwrap().count() > 2);
        std::fs::write(&source, prompt(&first)).unwrap();
        let unfinished = root.join(
            super::resolve_receipt_path(
                Some(&source),
                Some(&task),
                format!("regression-{first}-regression-fixture.txt"),
            )
            .unwrap(),
        );
        let pending = format!(
            "status: started\ntask: {task}\nsha: {first}\nargv: cargo test -p regression-fixture\n"
        );
        std::fs::write(&unfinished, &pending).unwrap();
        assert!(
            super::run_task_regressions(root, &source, &task, "run", "binding", None, None)
                .is_err()
        );
        assert_eq!(pending, std::fs::read_to_string(unfinished).unwrap());
    }

    fn pointer_fixture_prompt(root: &Path, task: &str, sha: &str) -> PathBuf {
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        let source = root.join(".dev/plans/fixture.prompt.md");
        std::fs::write(
            &source,
            format!(
                "## Status\n\nTask Final Commit: {sha}\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Acceptance**: `cargo test -p regression-fixture --lib`\n"
            ),
        )
        .unwrap();
        source
    }

    #[test]
    fn operation_regression_engine_issues_report_the_record_and_every_issue() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let sha = "c".repeat(40);
        let source = pointer_fixture_prompt(root, &task, &sha);
        ENGINE_STAND_IN_ISSUES.with(|issues| {
            *issues.borrow_mut() = vec![
                ("case-failed".into(), "first declared command failed".into()),
                (
                    "case-failed".into(),
                    "second declared command failed".into(),
                ),
            ]
        });
        let error = super::run_task_regressions(root, &source, &task, "run", "binding", None, None)
            .unwrap_err();
        ENGINE_STAND_IN_ISSUES.with(|issues| issues.borrow_mut().clear());
        assert!(error.contains("\nTEST_RUN: "), "{error}");
        assert!(error.contains("first declared command failed"), "{error}");
        assert!(error.contains("second declared command failed"), "{error}");
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        assert!(directory.join("test-run.current.json").is_file());
        assert!(!directory.join("bounded-selection.current.json").exists());
    }

    #[test]
    fn test_slot_pointer_equals_the_run_record_slot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let sha = "d".repeat(40);
        let source = pointer_fixture_prompt(root, &task, &sha);
        let scope = root.join(super::resolve_receipt_path(Some(&source), None, "").unwrap());
        assert!(!scope.join("test-slot.current.json").exists());
        super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        let pointer: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.join("test-run.current.json")).unwrap(),
        )
        .unwrap();
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(pointer["run"].as_str().unwrap()).unwrap())
                .unwrap();
        let slot: serde_json::Value =
            serde_json::from_slice(&std::fs::read(scope.join("test-slot.current.json")).unwrap())
                .unwrap();
        assert_eq!(slot["slot"], record["slot"]);
        assert_eq!(pointer["head"], sha);
        assert_eq!(pointer["build_id"], record["build_id"]);
    }

    #[test]
    fn test_engine_phase_retry_operation_names_its_mode_and_a_rerun_keeps_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let config = root.join(".dev/pipeline/empty-config");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "").unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &config)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "tested"]);
        let tested = git(&["rev-parse", "HEAD"]);
        let next = "e".repeat(40);
        let source = pointer_fixture_prompt(root, &task, &next);
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::create_dir_all(&directory).unwrap();
        let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
        std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
        let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[],"units":[],
            "issues":[]});
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        std::fs::write(
            directory.join("test-run.current.json"),
            serde_json::json!({"run":record_path,"head":tested,"build_id":"b"}).to_string(),
        )
        .unwrap();
        let run =
            || super::run_task_regressions(root, &source, &task, "run", "binding", None, None);
        let operations = root
            .join(super::resolve_receipt_path(Some(&source), None, "").unwrap())
            .join(&task)
            .join("operations");
        let recorded = || -> Vec<(String, usize)> {
            std::fs::read_dir(&operations)
                .unwrap()
                .map(|key| {
                    let attempts: Vec<PathBuf> = std::fs::read_dir(key.unwrap().path())
                        .unwrap()
                        .map(|attempt| attempt.unwrap().path())
                        .collect();
                    let claim: serde_json::Value = serde_json::from_slice(
                        &std::fs::read(attempts[0].join("claim.json")).unwrap(),
                    )
                    .unwrap();
                    let mode = claim["binding"]["authority"]["argv"][2].as_str().unwrap();
                    (mode.to_owned(), attempts.len())
                })
                .collect()
        };
        run().unwrap();
        assert_eq!(recorded(), [("failures".to_owned(), 1)]);
        // The pointer now names this commit, so no retry applies, and the result is reused.
        run().unwrap();
        assert_eq!(recorded(), [("failures".to_owned(), 1)]);

        // A failed retry stays the operation of its commit, so a rerun is refused.
        let failed = "a".repeat(40);
        pointer_fixture_prompt(root, &task, &failed);
        std::fs::write(
            directory.join("test-run.current.json"),
            serde_json::json!({"run":record_path,"head":tested,"build_id":"b"}).to_string(),
        )
        .unwrap();
        std::fs::remove_dir_all(&operations).unwrap();
        ENGINE_STAND_IN_ISSUES.with(|issues| {
            *issues.borrow_mut() = vec![("case-failed".into(), "retry case failed".into())]
        });
        let first = run();
        ENGINE_STAND_IN_ISSUES.with(|issues| issues.borrow_mut().clear());
        assert!(first.is_err());
        let error = run().unwrap_err();
        assert!(error.contains("nonzero or unknown exit"), "{error}");
        assert_eq!(recorded(), [("failures".to_owned(), 1)]);
    }

    #[test]
    fn test_engine_phase_retry_pointer_skips_a_record_without_a_selection_stage() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let config = root.join(".dev/pipeline/empty-config");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "").unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &config)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "tested"]);
        let tested = git(&["rev-parse", "HEAD"]);
        let next = "f".repeat(40);
        let source = pointer_fixture_prompt(root, &task, &next);
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::create_dir_all(&directory).unwrap();
        let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
        std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
        let unit = serde_json::json!({"id":"unit-001","kind":"test","package":"regression-fixture",
            "selector":"--lib","filter":null,"harness":[],"command":"cargo test -p regression-fixture --lib",
            "bound_commit":null,"reason":"earlier"});
        let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[unit],
            "units":[{"unit_id":"unit-001","status":"failed"}],
            "issues":[{"kind":"case-failed","unit_id":"unit-001"}]});
        let pointer = serde_json::json!({"run":record_path,"head":tested,"build_id":"b"});
        std::fs::write(directory.join("test-run.current.json"), pointer.to_string()).unwrap();
        let retry = |stages: Option<serde_json::Value>| {
            let mut record = record.clone();
            if let Some(stages) = stages {
                record["stages"] = stages;
            }
            std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
            super::engine_retry_previous(root, &directory, &source, &task, &next)
        };
        let expected = Some(super::EngineRetry {
            previous: record_path.clone(),
            base: tested.clone(),
        });
        // A record without a stages field counts as complete.
        assert_eq!(retry(None), expected);
        assert_eq!(
            retry(Some(
                serde_json::json!([{"name":"entry"},{"name":"precheck"},{"name":"selection"}])
            )),
            expected
        );
        // A run that stopped before its selection leaves failures that no failures run can decide.
        assert_eq!(
            retry(Some(
                serde_json::json!([{"name":"entry"},{"name":"precheck"}])
            )),
            None
        );
        assert_eq!(retry(Some(serde_json::json!([]))), None);
    }

    #[test]
    fn test_engine_phase_retry_pointer_names_a_record_that_failures_mode_can_decide() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let config = root.join(".dev/pipeline/empty-config");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "").unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &config)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "tested"]);
        let tested = git(&["rev-parse", "HEAD"]);
        let next = "f".repeat(40);
        let source = pointer_fixture_prompt(root, &task, &next);
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        std::fs::create_dir_all(&directory).unwrap();
        let record_path = root.join(".dev/pipeline/fixture/test-runs/r1/run.json");
        std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
        let outside = root.join("run.json");
        let unit = serde_json::json!({"id":"unit-001","kind":"test","package":"regression-fixture",
            "selector":"--lib","filter":null,"harness":[],"command":"cargo test -p regression-fixture --lib",
            "bound_commit":null,"reason":"earlier"});
        let record = serde_json::json!({"schema_version":1,"mode":"task","task":task,
            "prompt":source.display().to_string(),"head":tested,"selection":[unit],
            "units":[{"unit_id":"unit-001","status":"failed"}],
            "issues":[{"kind":"case-failed","unit_id":"unit-001"}]});
        let pointer = serde_json::json!({"run":record_path,"head":tested,"build_id":"b"});
        let retry = |pointer: &str, record: &serde_json::Value, commit: &str| {
            std::fs::write(directory.join("test-run.current.json"), pointer).unwrap();
            std::fs::write(&record_path, serde_json::to_vec(record).unwrap()).unwrap();
            super::engine_retry_previous(root, &directory, &source, &task, commit)
        };
        let expected = Some(super::EngineRetry {
            previous: record_path.clone(),
            base: tested.clone(),
        });
        let text = pointer.to_string();
        assert!(
            super::engine_retry_previous(root, &directory, &source, &task, &next).is_none(),
            "no pointer"
        );
        assert_eq!(retry(&text, &record, &next), expected);
        // A record without failures, and one of an earlier retry, serve as well.
        let mut passed = record.clone();
        passed["units"] = serde_json::json!([{"unit_id":"unit-001","status":"passed"}]);
        passed["issues"] = serde_json::json!([]);
        passed["mode"] = "failures".into();
        assert_eq!(retry(&text, &passed, &next), expected);
        assert_eq!(retry(&text, &record, &tested), None, "same commit");
        for malformed in ["", "{", "[]", "{\"head\":1}", "{\"run\":7}"] {
            assert_eq!(retry(malformed, &record, &next), None, "{malformed}");
        }
        for (field, value) in [
            ("run", serde_json::json!(root.join("missing/run.json"))),
            ("head", serde_json::json!("e".repeat(40))),
        ] {
            let mut stale = pointer.clone();
            stale[field] = value;
            assert_eq!(retry(&stale.to_string(), &record, &next), None, "{field}");
        }
        std::fs::write(&outside, record.to_string()).unwrap();
        let mut moved = pointer.clone();
        moved["run"] = serde_json::json!(outside);
        assert_eq!(retry(&moved.to_string(), &record, &next), None, "location");
        for (field, value) in [
            ("task", serde_json::json!("other")),
            ("task", serde_json::Value::Null),
            ("prompt", serde_json::json!("other.prompt.md")),
            ("schema_version", serde_json::json!(2)),
            ("head", serde_json::Value::Null),
            ("selection", serde_json::json!([])),
            ("units", serde_json::json!({})),
            // A change or a stopped stage that no failed unit stands for.
            (
                "issues",
                serde_json::json!([{"kind":"scope-gap","unit_id":null,"path":"src/a.rs"}]),
            ),
            (
                "issues",
                serde_json::json!([{"kind":"scope-gap","unit_id":"unit-001"}]),
            ),
            (
                "issues",
                serde_json::json!([{"kind":"unclassified-path","unit_id":null}]),
            ),
            (
                "issues",
                serde_json::json!([{"kind":"build-failed","unit_id":null}]),
            ),
            (
                "issues",
                serde_json::json!([{"kind":"list-failed","unit_id":"list-1"}]),
            ),
        ] {
            let mut other = record.clone();
            other[field] = value.clone();
            assert_eq!(retry(&text, &other, &next), None, "{field} {value}");
        }
        let unknown = "d".repeat(40);
        let mut absent = record.clone();
        absent["head"] = unknown.as_str().into();
        let mut named = pointer.clone();
        named["head"] = unknown.as_str().into();
        assert_eq!(retry(&named.to_string(), &absent, &next), None, "commit");
    }

    fn versioned_pointer_fixture_prompt(root: &Path, task: &str, sha: &str) -> PathBuf {
        let source = pointer_fixture_prompt(root, task, sha);
        let text = std::fs::read_to_string(&source).unwrap().replace(
            "  - **Acceptance**:",
            "  - **Acceptance Contract**: {\"version\":1,\"mode\":\"final-only\"}\n  - **Acceptance**:",
        );
        std::fs::write(&source, text).unwrap();
        source
    }

    #[test]
    fn operation_regression_refuses_manifest_when_record_head_differs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let sha = "1".repeat(40);
        let source = versioned_pointer_fixture_prompt(root, &task, &sha);
        std::fs::write(root.join(".engine-stand-in-head"), "2".repeat(40)).unwrap();
        let error =
            super::run_task_regressions(root, &source, &task, "run", &"b".repeat(64), None, None)
                .unwrap_err();
        assert!(error.contains("differs from Task Final Commit"), "{error}");
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        assert!(!directory.join("bounded-selection.current.json").exists());
        assert!(!directory.join("test-run.current.json").exists());
    }

    #[test]
    fn operation_regression_writes_manifest_when_record_head_matches() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let sha = "3".repeat(40);
        let source = versioned_pointer_fixture_prompt(root, &task, &sha);
        super::run_task_regressions(root, &source, &task, "run", &"b".repeat(64), None, None)
            .unwrap();
        let directory =
            root.join(super::resolve_receipt_path(Some(&source), Some(&task), "").unwrap());
        let pointer: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.join("bounded-selection.current.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(pointer["binding"]["commit"], sha);
        assert!(directory
            .join(pointer["manifest"].as_str().unwrap())
            .is_file());
    }

    #[test]
    fn operation_regression_entry_evidence_cleans_prose_and_refuses_a_stale_head() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = format!("{}-{:02}", 'T', 1);
        let sha = "e".repeat(40);
        let source = pointer_fixture_prompt(root, &task, &sha);
        assert!(super::engine_entry_evidence(root, &source, &task, &sha)
            .unwrap()
            .is_none());
        super::run_task_regressions(root, &source, &task, "run", "binding", None, None).unwrap();
        let block = super::engine_entry_evidence(root, &source, &task, &sha)
            .unwrap()
            .unwrap();
        let outside_spans: String = block.split('`').step_by(2).collect::<Vec<_>>().join("");
        assert!(block.contains("TEST_RUN: `"), "{block}");
        assert!(!outside_spans.contains(';'), "{block}");
        let other = "f".repeat(40);
        let error = super::engine_entry_evidence(root, &source, &task, &other).unwrap_err();
        assert!(error.contains("head differs"), "{error}");
    }
    use super::*;

    fn tid(n: u32) -> String {
        format!("T-{n:02}")
    }

    fn repair_context() -> Option<crate::commands::format_repair::RepairInvocation> {
        Some(crate::commands::format_repair::RepairInvocation {
            invocation_id: "dispatch-probe".into(),
            next_round: 1,
        })
    }

    #[test]
    fn routed_writeback_accepts_derived_payload_and_keeps_original_snapshot_digest() {
        let task = tid(11);
        let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — routed probe\n\n## Test Results\n\n## Review Results\n"
        );
        let original = format!(
            "\u{feff}### [{task}] 2026-10-27\n\nCommand: cargo test\nResult: PASS\n**Verdict:** PASS\n"
        );
        let expected_original = format!("{:x}", Sha256::digest(original.as_bytes()));
        let mut repair = repair_context();
        let derived = repair
            .as_mut()
            .unwrap()
            .candidate(original.as_bytes())
            .unwrap();
        assert_eq!(derived.1.as_deref(), Some("leading-bom+evidence-marker"));
        assert_eq!(
            format!("{:x}", Sha256::digest(original.as_bytes())),
            expected_original
        );
        let rendered = pipeline::task_spec::render_phase_writeback(
            snapshot.as_bytes(),
            &derived.0,
            "test",
            &task,
        );
        assert!(rendered.is_ok(), "{rendered:?}");

        let absent_evidence = b"Command: cargo test\nEvidence: no result\n";
        assert!(repair.as_mut().unwrap().candidate(absent_evidence).is_err());
    }

    #[test]
    fn legacy_host_close_accepts_derived_payload_with_original_snapshot_digest() {
        let task = tid(11);
        let snapshot = format!(
            "# Plan\n\n## Tasks\n\n- [ ] {task} — legacy close probe\n\n## Test Results\n\n## Review Results\n"
        );
        let original = format!(
            "\u{feff}### [{task}] 2026-10-27\r\n\r\nCommand: legacy tester\r\nResult: PASS\r\n**Verdict:** PASS\r\n"
        );
        let expected_original = format!("{:x}", Sha256::digest(original.as_bytes()));
        let mut repair = repair_context();
        let (derived, repair_id) = repair
            .as_mut()
            .unwrap()
            .candidate(original.as_bytes())
            .unwrap();
        assert_eq!(repair_id.as_deref(), Some("leading-bom+evidence-marker"));
        assert_eq!(
            format!("{:x}", Sha256::digest(original.as_bytes())),
            expected_original
        );
        let rendered = pipeline::task_spec::render_phase_writeback(
            snapshot.as_bytes(),
            &derived,
            "test",
            &task,
        );
        assert!(rendered.is_ok(), "{rendered:?}");
    }

    #[test]
    fn pipeline_host_flags_require_close_session_pairing() {
        let base = ["pipeline", "unused.md", "--phase", "implement"];
        let mut close_only: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        close_only.extend(["--close".to_string(), "attempt".to_string()]);
        assert_eq!(cmd_pipeline(&close_only), ExitCode::Usage);

        let mut session_only: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        session_only.extend(["--session".to_string(), "session".to_string()]);
        assert_eq!(cmd_pipeline(&session_only), ExitCode::Usage);
    }

    #[test]
    fn pipeline_host_flags_reject_tier_options_on_close_and_missing_reason() {
        let base = ["pipeline", "unused.md", "--phase", "implement"];
        let mut close_with_tier: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        close_with_tier.extend([
            "--close".to_string(),
            "attempt".to_string(),
            "--session".to_string(),
            "session".to_string(),
            "--tier".to_string(),
            "deep".to_string(),
            "--tier-reason".to_string(),
            "reason".to_string(),
        ]);
        assert_eq!(cmd_pipeline(&close_with_tier), ExitCode::Usage);

        let mut missing_reason: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        missing_reason.extend([
            "--dispatch".to_string(),
            "host-subagent".to_string(),
            "--tier".to_string(),
            "deep".to_string(),
        ]);
        assert_eq!(cmd_pipeline(&missing_reason), ExitCode::Usage);
    }

    mod pipeline_host_flag_cases {
        use super::*;
        use std::process::Command;
        use tempfile::TempDir;

        const PLAN: &str = "host-plan";

        struct Fixture {
            _lock: std::sync::MutexGuard<'static, ()>,
            root: TempDir,
            prompt: PathBuf,
            saved_home: Option<std::ffi::OsString>,
            saved_userprofile: Option<std::ffi::OsString>,
        }

        impl Fixture {
            fn new(pin: Option<(&str, &str)>) -> Self {
                let lock = crate::commands::ENV_GUARD
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let root = TempDir::new().unwrap();
                let home = root.path().join("home");
                std::fs::create_dir_all(&home).unwrap();
                let saved_home = std::env::var_os("HOME");
                let saved_userprofile = std::env::var_os("USERPROFILE");
                std::env::set_var("HOME", &home);
                std::env::set_var("USERPROFILE", &home);
                let prompt = root.path().join(format!(".dev/plans/{PLAN}.prompt.md"));
                std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
                std::fs::write(
                    &prompt,
                    format!(
                        "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n",
                        tid(1)
                    ),
                )
                .unwrap();
                if let Some((host, mode)) = pin {
                    let receipt = root
                        .path()
                        .join(format!(".dev/pipeline/{PLAN}/preflight.receipt.md"));
                    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
                    std::fs::write(
                        receipt,
                        format!("# pipeline-preflight receipt\nrun_id: run-1\nhost: {host}\ndispatch_mode: {mode}\n"),
                    )
                    .unwrap();
                }
                let git = |args: &[&str]| {
                    let output = Command::new("git")
                        .current_dir(root.path())
                        .args(args)
                        .output()
                        .unwrap();
                    assert!(
                        output.status.success(),
                        "git {args:?}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                };
                git(&["init", "-q"]);
                git(&["config", "user.email", "test@example.invalid"]);
                git(&["config", "user.name", "test"]);
                git(&["config", "commit.gpgsign", "false"]);
                // The fixture home holds host session files written after open.
                std::fs::write(root.path().join(".gitignore"), "home/\n").unwrap();
                git(&["add", "."]);
                git(&["commit", "-q", "-m", "fixture"]);
                Self {
                    _lock: lock,
                    root,
                    prompt,
                    saved_home,
                    saved_userprofile,
                }
            }

            fn run(&self, extra: &[&str]) -> ExitCode {
                let mut args = vec![
                    "pipeline".to_string(),
                    self.prompt.display().to_string(),
                    "--phase".to_string(),
                    "implement".to_string(),
                    "--workdir".to_string(),
                    self.root.path().display().to_string(),
                ];
                args.extend(extra.iter().map(|value| value.to_string()));
                cmd_pipeline(&args)
            }

            fn task_scope(&self, task: &str) -> PathBuf {
                self.recorded_root()
                    .join(format!(".dev/pipeline/{PLAN}/{task}"))
            }

            fn recorded_root(&self) -> PathBuf {
                crate::commands::dispatch::recorded_form(self.root.path())
            }

            fn state(
                &self,
                attempt: &str,
                task: &str,
                phase: &str,
                host: &str,
                profile: &str,
            ) -> dispatch::host_attempt_state::HostAttemptState {
                let root = self.recorded_root();
                dispatch::host_attempt_state::HostAttemptState {
                    attempt_id: attempt.into(),
                    worktree: root.clone(),
                    prompt: root.join(format!(".dev/plans/{PLAN}.prompt.md")),
                    task: task.into(),
                    phase: phase.into(),
                    profile: profile.into(),
                    run_id: "run-1".into(),
                    host: host.into(),
                    mode: "host-subagent".into(),
                    spec_path: root.join("spec.md"),
                    spec_sha256: "0".repeat(64),
                    receipt_path: Some(root.join("receipt.md")),
                    log_path: root.join("attempt.log"),
                    snapshot_path: root.join("snapshot.bak"),
                    started_at: "now".into(),
                    model: String::new(),
                    effort: None,
                    tier: None,
                    tier_source: None,
                    override_reason: None,
                    policy_applied: false,
                    model_source: "default".into(),
                    route_digest: None,
                    prerequisite_refs: vec![],
                    failure_history: vec![],
                    observed_model: None,
                    observed_effort: None,
                    prompt_sha256: None,
                    receipt_sha256: None,
                    log_sha256: None,
                    snapshot_sha256: None,
                    worktree_status_sha256: None,
                    worktree_diff_sha256: None,
                    receipt_format: None,
                }
            }

            fn opened_manifest(&self) -> dispatch::host_attempt_state::HostAttemptState {
                assert_eq!(
                    self.run(&["--dispatch", "host-subagent"]),
                    ExitCode::Success
                );
                let dir = self.task_scope(&tid(1)).join("host-attempts");
                let path = std::fs::read_dir(dir)
                    .unwrap()
                    .flatten()
                    .map(|entry| entry.path())
                    .find(|path| path.extension().is_some_and(|ext| ext == "json"))
                    .expect("host open must publish a manifest");
                let attempt_id = path.file_stem().unwrap().to_str().unwrap();
                dispatch::host_attempt_state::HostAttemptState::load(&path, attempt_id).unwrap()
            }

            fn unpublished_attempt(&self) -> String {
                self.unpublished_attempt_for(dispatch::stage::Phase::Implement)
            }

            fn unpublished_attempt_for(&self, phase: dispatch::stage::Phase) -> String {
                let attempt = format!("host_{}_456", std::process::id());
                let worktree = recorded_form(self.root.path());
                let prompt = recorded_form(&self.prompt);
                let task = tid(1);
                let scope = self.task_scope(&task);
                let receipt = scope.join(format!("{task}-{}.receipt.md", phase.as_str()));
                let mut state = self.state(
                    &attempt,
                    &task,
                    phase.as_str(),
                    "codex",
                    "legacy_interactive",
                );
                state.worktree = worktree.clone();
                state.prompt = prompt.clone();
                state.receipt_path = Some(receipt);
                state.snapshot_path = scope.join("blocked-snapshot");
                std::fs::create_dir_all(&state.snapshot_path).unwrap();
                let spec = "fixture spec";
                state.spec_sha256 = format!("{:x}", Sha256::digest(spec.as_bytes()));
                let mut args = dispatch::cli::DispatchArgs::default();
                args.workdir = worktree;
                args.task = task;
                args.phase = phase;
                args.pinned_mode = Some(dispatch::stage::DispatchMode::HostSubagent);
                args.pinned_host = Some("codex".into());
                // An AUDIT attempt needs accepted earlier evidence for its model tier.
                let earlier = dispatch::model_tier::PrerequisiteEvidence {
                    accepted: true,
                    mode: "routed".into(),
                    tier: None,
                };
                args.host_attempt = Some(dispatch::cli::HostAttemptOpenOptions {
                    state: Some(state),
                    prompt_snapshot: Some(std::fs::read(prompt).unwrap()),
                    task_scope_dir: Some(scope),
                    task_signals: Some(dispatch::model_tier::TaskSignals {
                        phase,
                        prior_failed_attempts: 0,
                        implement: Some(earlier.clone()),
                        test: Some(earlier),
                    }),
                    ..Default::default()
                });
                let outcome = dispatch::run::run_dispatch(&args, spec);
                assert_eq!(
                    outcome.reason.as_deref(),
                    Some("host-attempt-open-publication-failed")
                );
                assert_eq!(owned_attempt_leases(self, &attempt), 2);
                attempt
            }

            fn protected_attempt_bytes(
                &self,
                manifest: &dispatch::host_attempt_state::HostAttemptState,
            ) -> Vec<(PathBuf, Option<Vec<u8>>)> {
                let mut paths = vec![
                    self.prompt.clone(),
                    dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
                        &self.task_scope(&tid(1)),
                        &manifest.attempt_id,
                    )
                    .unwrap(),
                    manifest.log_path.clone(),
                    manifest.snapshot_path.clone(),
                    manifest.spec_path.clone(),
                    manifest.receipt_path.clone().unwrap(),
                ];
                let coordinator = self
                    .task_scope(&tid(1))
                    .parent()
                    .unwrap()
                    .join("coordinator.json");
                if coordinator.exists() {
                    paths.push(coordinator);
                }
                let lease_root = self.root.path().join(dispatch::dispatch::LEASE_ROOT);
                let mut owned_leases = Vec::new();
                for lock_dir in [lease_root.clone(), lease_root.join("prompt-writers")] {
                    for entry in std::fs::read_dir(lock_dir).unwrap().flatten() {
                        let path = entry.path();
                        if std::fs::read_to_string(&path).is_ok_and(|contents| {
                            contents.contains(&format!("owner_token={}", manifest.attempt_id))
                        }) {
                            owned_leases.push(path);
                        }
                    }
                }
                assert_eq!(owned_leases.len(), 2, "attempt must own both leases");
                paths.extend(owned_leases);
                paths.sort();
                paths
                    .into_iter()
                    .map(|path| {
                        let bytes = path.exists().then(|| std::fs::read(&path).unwrap());
                        (path, bytes)
                    })
                    .collect()
            }

            fn open_test_attempt(
                &self,
                receipt_contents: &str,
            ) -> dispatch::host_attempt_state::HostAttemptState {
                let implementation = self.opened_manifest();
                let sessions = self
                    .root
                    .path()
                    .join("home/.claude/projects/demo/session/subagents");
                std::fs::create_dir_all(&sessions).unwrap();
                let user = serde_json::json!({"type":"user", "cwd":self.root.path(),
                    "timestamp":implementation.started_at, "message":{"content":implementation.attempt_id}});
                let assistant = serde_json::json!({"type":"assistant", "message":{
                    "model":implementation.model, "content":[{"type":"tool_use", "name":"Write"}]}});
                std::fs::write(
                    sessions.join("agent-implementer.jsonl"),
                    format!("{user}\n{assistant}\n"),
                )
                .unwrap();
                std::fs::write(
                    sessions.join("agent-implementer.meta.json"),
                    r#"{"agentType":"general-purpose"}"#,
                )
                .unwrap();
                std::fs::write(self.root.path().join("change.md"), "changed\n").unwrap();
                let receipt = implementation.receipt_path.clone().unwrap();
                std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
                std::fs::write(&receipt, "PASS: implemented\n").unwrap();
                assert_eq!(
                    self.run(&[
                        "--close",
                        &implementation.attempt_id,
                        "--session",
                        "claude:implementer"
                    ]),
                    ExitCode::Success
                );

                let git = |args: &[&str]| {
                    let output = Command::new("git")
                        .current_dir(self.root.path())
                        .args(args)
                        .output()
                        .unwrap();
                    assert!(output.status.success(), "git {args:?}");
                    String::from_utf8(output.stdout).unwrap()
                };
                git(&["add", "change.md"]);
                git(&["commit", "-q", "-m", "implement"]);
                let head = git(&["rev-parse", "HEAD"]);
                let mut prompt = std::fs::read_to_string(&self.prompt).unwrap();
                prompt.push_str(&format!(
                    "\n## Status\n\nTask Final Commit: {}\n\n## Test Results\n",
                    head.trim()
                ));
                std::fs::write(&self.prompt, prompt).unwrap();
                assert_eq!(
                    cmd_pipeline(&[
                        "pipeline".to_string(),
                        self.prompt.display().to_string(),
                        "--phase".to_string(),
                        "test".to_string(),
                        "--workdir".to_string(),
                        self.root.path().display().to_string(),
                        "--dispatch".to_string(),
                        "host-subagent".to_string(),
                    ]),
                    ExitCode::Success
                );
                let test_manifest =
                    std::fs::read_dir(self.task_scope(&tid(1)).join("host-attempts"))
                        .unwrap()
                        .flatten()
                        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                        .map(|entry| {
                            let path = entry.path();
                            let id = path.file_stem().unwrap().to_str().unwrap();
                            dispatch::host_attempt_state::HostAttemptState::load(&path, id).unwrap()
                        })
                        .find(|manifest| manifest.phase == "test")
                        .expect("host test open must publish a test manifest");

                let user = serde_json::json!({"type":"user", "cwd":self.root.path(),
                    "timestamp":test_manifest.started_at, "message":{"content":test_manifest.attempt_id}});
                let assistant = serde_json::json!({"type":"assistant", "message":{
                    "model":test_manifest.model, "content":[{"type":"tool_use", "name":"Read"}]}});
                std::fs::write(
                    sessions.join("agent-tester.jsonl"),
                    format!("{user}\n{assistant}\n"),
                )
                .unwrap();
                std::fs::write(
                    sessions.join("agent-tester.meta.json"),
                    r#"{"agentType":"general-purpose"}"#,
                )
                .unwrap();
                std::fs::write(
                    test_manifest.receipt_path.as_ref().unwrap(),
                    receipt_contents,
                )
                .unwrap();
                test_manifest
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                match self.saved_home.take() {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
                match self.saved_userprofile.take() {
                    Some(value) => std::env::set_var("USERPROFILE", value),
                    None => std::env::remove_var("USERPROFILE"),
                }
            }
        }

        #[test]
        fn legacy_host_open_started_at_accepts_session_epoch_conversion() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Success);
            let manifests = f.task_scope(&tid(1)).join("host-attempts");
            let manifest_path = std::fs::read_dir(manifests)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.extension().is_some_and(|ext| ext == "json"))
                .expect("host open must publish an attempt manifest");
            let attempt_id = manifest_path.file_stem().unwrap().to_str().unwrap();
            let manifest =
                dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, attempt_id)
                    .unwrap();
            assert_eq!(manifest.phase, "implement");
            // Codex rejects a spawn_agent task_name with any other character.
            assert!(
                manifest
                    .attempt_id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "attempt ID must be a valid native subagent name: {}",
                manifest.attempt_id
            );
            assert_eq!(manifest.started_at.len(), 24);
            assert!(
                dispatch::host_session::epoch_seconds(&manifest.started_at).is_ok(),
                "host session verification must accept started_at: {}",
                manifest.started_at
            );
        }

        #[test]
        fn legacy_host_cli_close_completes_after_cli_open() {
            let f = Fixture::new(Some(("claude", "host-subagent")));
            let test_manifest = f.open_test_attempt(&format!(
                "### [{}] 2026-10-23\n\nEvidence: tests ran\n",
                tid(1)
            ));

            // The fixture closes implement, records its commit, and opens test. Close
            // reattaches the still-owned prompt lease rather than acquiring another.
            assert_eq!(test_manifest.tier.as_deref(), Some("light"));
            let receipt = test_manifest.receipt_path.clone().unwrap();
            let close_test = || {
                cmd_pipeline(&[
                    "pipeline".into(),
                    f.prompt.display().to_string(),
                    "--phase".into(),
                    "test".into(),
                    "--workdir".into(),
                    f.root.path().display().to_string(),
                    "--close".into(),
                    test_manifest.attempt_id.clone(),
                    "--session".into(),
                    "claude:tester".into(),
                ])
            };
            assert_eq!(close_test(), ExitCode::Error);
            let log = std::fs::read_to_string(&test_manifest.log_path).unwrap();
            assert!(log.contains("terminal_state:  started"), "{log}");
            assert!(!log.contains("terminal_state:  completed"), "{log}");
            assert!(!f
                .task_scope(&tid(1))
                .join("host-attempts")
                .join(format!("{}.close-claim", test_manifest.attempt_id))
                .exists());
            assert!(test_manifest.snapshot_path.exists());
            let locks = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
            let receipt_lease_retained = std::fs::read_dir(&locks)
                .unwrap()
                .flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .any(|contents| {
                    contents.contains(&format!("owner_token={}", test_manifest.attempt_id))
                });
            let prompt_lease_retained = std::fs::read_dir(locks.join("prompt-writers"))
                .unwrap()
                .flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .any(|contents| {
                    contents.contains(&format!("owner_token={}", test_manifest.attempt_id))
                });
            assert!(receipt_lease_retained);
            assert!(prompt_lease_retained);

            std::fs::write(
                &receipt,
                format!(
                    "### [{}] 2026-10-23\n\nverdict: PASS\nevidence: tests ran\n",
                    tid(1)
                ),
            )
            .unwrap();
            assert_eq!(close_test(), ExitCode::Success);
            let log = std::fs::read_to_string(&test_manifest.log_path).unwrap();
            assert!(log.contains("terminal_state:  completed"), "{log}");
            for lock_dir in [locks.clone(), locks.join("prompt-writers")] {
                let owned_lease_remains = std::fs::read_dir(lock_dir)
                    .unwrap()
                    .flatten()
                    .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                    .any(|contents| {
                        contents.contains(&format!("owner_token={}", test_manifest.attempt_id))
                    });
                assert!(
                    !owned_lease_remains,
                    "successful retry must release its leases"
                );
            }
        }

        #[test]
        fn legacy_test_close_write_failure_retains_claim_and_leases_releases_mutex() {
            let f = Fixture::new(Some(("claude", "host-subagent")));
            let state = f.open_test_attempt(&format!(
                "### [{}] 2026-10-23\n\nverdict: PASS\nevidence: tests ran\n",
                tid(1)
            ));
            let prompt_before = std::fs::read(&f.prompt).unwrap();
            let write_failure_path = f.prompt.with_extension("md.tmp");
            std::fs::create_dir(&write_failure_path).unwrap();
            let close = || {
                cmd_pipeline(&[
                    "pipeline".into(),
                    f.prompt.display().to_string(),
                    "--phase".into(),
                    "test".into(),
                    "--workdir".into(),
                    f.root.path().display().to_string(),
                    "--close".into(),
                    state.attempt_id.clone(),
                    "--session".into(),
                    "claude:tester".into(),
                ])
            };

            assert_eq!(close(), ExitCode::Error);
            assert_eq!(std::fs::read(&f.prompt).unwrap(), prompt_before);
            let log = std::fs::read_to_string(&state.log_path).unwrap();
            assert!(log.contains("terminal_state:  started"), "{log}");
            let claim = f
                .task_scope(&tid(1))
                .join("host-attempts")
                .join(format!("{}.close-claim", state.attempt_id));
            assert!(claim.exists(), "possible prompt write must retain claim");

            let locks = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
            for lock_dir in [locks.clone(), locks.join("prompt-writers")] {
                let retained = std::fs::read_dir(lock_dir)
                    .unwrap()
                    .flatten()
                    .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                    .any(|contents| {
                        contents.contains(&format!("owner_token={}", state.attempt_id))
                    });
                assert!(retained, "possible prompt write must retain attempt leases");
            }
            let custody_lock = state
                .acquire_custody_lock_at(&f.task_scope(&tid(1)))
                .expect("CLOSE must release its mutex after possible-write failure");
            drop(custody_lock);
            assert!(state.snapshot_path.exists());
            std::fs::remove_dir(&write_failure_path).unwrap();
        }

        #[test]
        fn pipeline_host_flags_open_requires_canonical_preflight_receipt() {
            let f = Fixture::new(None);
            assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Usage);
        }

        #[test]
        fn pipeline_host_flags_open_rejects_routed_pin() {
            let f = Fixture::new(Some(("codex", "routed")));
            assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Usage);
        }

        #[test]
        fn pipeline_host_flags_open_requires_prompt_snapshot() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let backup = f
                .task_scope(&tid(1))
                .join(format!("{0}-implement.prompt.bak", tid(1)));
            std::fs::create_dir_all(&backup).unwrap();
            assert_eq!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Error);
        }

        #[test]
        fn pipeline_host_abandon_requires_attempt_and_is_exclusive_with_close() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            assert_eq!(f.run(&["--abandon"]), ExitCode::Usage);
            assert_eq!(
                f.run(&[
                    "--abandon",
                    "attempt-one",
                    "--close",
                    "attempt-two",
                    "--session",
                    "session"
                ]),
                ExitCode::Usage
            );
        }

        #[test]
        fn pipeline_host_abandon_unpublished_standard_receipt_recovers() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let attempt = f.unpublished_attempt();
            let before = std::fs::read(&f.prompt).unwrap();
            assert_eq!(
                f.run(&["--task", &tid(1), "--abandon", &attempt]),
                ExitCode::Success
            );
            assert_eq!(owned_attempt_leases(&f, &attempt), 0);
            assert_eq!(std::fs::read(&f.prompt).unwrap(), before);
        }

        #[test]
        fn unified_audit_dispatch_abandons_an_open_audit_attempt_that_is_not_required() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let task = tid(1);
            std::fs::write(
                f.root.path().join(".dev/project.md"),
                "## Protected Paths\n\n- `plugins/`\n",
            )
            .unwrap();
            let git = |args: &[&str]| {
                let output = Command::new("git")
                    .current_dir(f.root.path())
                    .args(args)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "git {args:?}");
                String::from_utf8(output.stdout).unwrap().trim().to_owned()
            };
            git(&["add", "-f", ".dev/project.md"]);
            git(&["commit", "-q", "-m", "protected"]);
            let base = git(&["rev-parse", "HEAD"]);
            std::fs::write(
                &f.prompt,
                format!("# Plan\n\n## Tasks\n\n- [ ] {task} — Fixture\n  - **Risk**: none\n  - **Files**: `src/host.txt`\n\n## Status\n\nCurrent Task: {task}\nTask Base Commit: {base}\n"),
            )
            .unwrap();
            let attempt = f.unpublished_attempt_for(dispatch::stage::Phase::Audit);
            let abandon = cmd_pipeline(&[
                "pipeline".into(),
                f.prompt.display().to_string(),
                "--phase".into(),
                "audit".into(),
                "--workdir".into(),
                f.root.path().display().to_string(),
                "--task".into(),
                task,
                "--abandon".into(),
                attempt.clone(),
            ]);
            assert_eq!(abandon, ExitCode::Success);
            assert_eq!(owned_attempt_leases(&f, &attempt), 0);
        }

        #[test]
        fn pipeline_host_abandon_unpublished_refuses_override_and_wrong_identity() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let attempt = f.unpublished_attempt();
            let receipt = f
                .task_scope(&tid(1))
                .join(format!("{}-implement.receipt.md", tid(1)));
            let before = std::fs::read(&f.prompt).unwrap();
            let leases_before = attempt_lease_bytes(&f, &attempt);
            assert_eq!(
                f.run(&[
                    "--task",
                    &tid(1),
                    "--receipt",
                    receipt.to_str().unwrap(),
                    "--abandon",
                    &attempt
                ]),
                ExitCode::Error
            );
            assert_eq!(
                f.run(&["--task", &tid(2), "--abandon", &attempt]),
                ExitCode::Error
            );
            let args = vec![
                "pipeline".into(),
                f.prompt.display().to_string(),
                "--phase".into(),
                "audit".into(),
                "--workdir".into(),
                f.root.path().display().to_string(),
                "--task".into(),
                tid(1),
                "--abandon".into(),
                attempt.clone(),
            ];
            assert_eq!(cmd_pipeline(&args), ExitCode::Error);
            assert_eq!(owned_attempt_leases(&f, &attempt), 2);
            assert_eq!(attempt_lease_bytes(&f, &attempt), leases_before);
            assert_eq!(std::fs::read(&f.prompt).unwrap(), before);
        }

        #[test]
        fn pipeline_host_abandon_competing_open_preserves_backup() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let state = f.opened_manifest();
            std::fs::write(&state.snapshot_path, b"protected backup").unwrap();
            let before = f.protected_attempt_bytes(&state);
            assert_ne!(f.run(&["--dispatch", "host-subagent"]), ExitCode::Success);
            assert_eq!(f.protected_attempt_bytes(&state), before);
        }

        #[test]
        fn pipeline_host_abandon_returns_success_and_publishes_abandoned_terminal() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            assert_eq!(
                f.run(&["--abandon", &manifest.attempt_id]),
                ExitCode::Success
            );
            let log = std::fs::read_to_string(manifest.log_path).unwrap();
            assert!(log.contains("terminal_state:  abandoned"), "{log}");
        }

        #[test]
        fn pipeline_host_abandon_restores_open_snapshot_when_prompt_changed() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            let snapshot = std::fs::read(&manifest.snapshot_path).unwrap();
            std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();

            assert_eq!(
                f.run(&["--abandon", &manifest.attempt_id]),
                ExitCode::Success
            );
            assert_eq!(std::fs::read(&f.prompt).unwrap(), snapshot);
        }

        fn owned_attempt_leases(f: &Fixture, attempt_id: &str) -> usize {
            let lease_root = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
            [lease_root.clone(), lease_root.join("prompt-writers")]
                .into_iter()
                .flat_map(|dir| std::fs::read_dir(dir).unwrap().flatten())
                .filter(|entry| {
                    std::fs::read_to_string(entry.path())
                        .is_ok_and(|text| text.contains(&format!("owner_token={attempt_id}")))
                })
                .count()
        }

        fn attempt_lease_bytes(f: &Fixture, attempt_id: &str) -> Vec<(PathBuf, Vec<u8>)> {
            let root = f.root.path().join(dispatch::dispatch::LEASE_ROOT);
            let mut leases: Vec<_> = [root.clone(), root.join("prompt-writers")]
                .into_iter()
                .flat_map(|dir| std::fs::read_dir(dir).unwrap().flatten())
                .filter_map(|entry| {
                    let path = entry.path();
                    let bytes = std::fs::read(&path).ok()?;
                    String::from_utf8_lossy(&bytes)
                        .contains(&format!("owner_token={attempt_id}"))
                        .then_some((path, bytes))
                })
                .collect();
            leases.sort();
            leases
        }

        #[test]
        fn pipeline_host_abandon_restores_snapshot_when_prompt_task_block_is_removed() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            let snapshot = std::fs::read(&manifest.snapshot_path).unwrap();
            std::fs::write(
                &f.prompt,
                "# Plan

## Tasks

Task block removed.
",
            )
            .unwrap();

            assert_eq!(
                f.run(&["--task", &tid(1), "--abandon", &manifest.attempt_id]),
                ExitCode::Success
            );
            assert_eq!(std::fs::read(&f.prompt).unwrap(), snapshot);
            let log = std::fs::read_to_string(&manifest.log_path).unwrap();
            assert!(log.contains("terminal_state:  abandoned"), "{log}");
            assert!(log.contains("prior_terminal_state: started"), "{log}");
            assert!(!manifest.snapshot_path.exists());
            assert!(!manifest.spec_path.exists());
            assert!(!f
                .task_scope(&tid(1))
                .join("host-attempts")
                .join(format!("{}.close-claim", manifest.attempt_id))
                .exists());
            assert_eq!(owned_attempt_leases(&f, &manifest.attempt_id), 0);
        }

        #[test]
        fn pipeline_host_abandon_cleanup_terminal_works_without_prompt_task_block() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            let log = std::fs::read_to_string(&manifest.log_path).unwrap();
            assert!(log.contains("terminal_state:  started"), "{log}");
            std::fs::write(
                &manifest.log_path,
                log.replacen("terminal_state:  started", "terminal_state:  completed", 1),
            )
            .unwrap();
            let damaged = "# Plan

## Tasks

Task block removed.
";
            std::fs::write(&f.prompt, damaged).unwrap();

            assert_eq!(
                f.run(&["--task", &tid(1), "--abandon", &manifest.attempt_id]),
                ExitCode::Success
            );
            assert_eq!(std::fs::read(&f.prompt).unwrap(), damaged.as_bytes());
            let log = std::fs::read_to_string(&manifest.log_path).unwrap();
            assert!(log.contains("terminal_state:  completed"), "{log}");
            assert!(!manifest.snapshot_path.exists());
            assert!(!manifest.spec_path.exists());
            assert_eq!(owned_attempt_leases(&f, &manifest.attempt_id), 0);
        }

        #[test]
        fn pipeline_host_abandon_refuses_coordinator_without_changing_protected_bytes() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();
            let coordinator = f
                .task_scope(&tid(1))
                .parent()
                .unwrap()
                .join("coordinator.json");
            std::fs::write(&coordinator, b"coordinator protected bytes\n").unwrap();
            let before = f.protected_attempt_bytes(&manifest);
            assert_eq!(f.run(&["--abandon", &manifest.attempt_id]), ExitCode::Error);
            let after = f.protected_attempt_bytes(&manifest);
            assert_eq!(after, before);
        }

        #[test]
        fn pipeline_host_abandon_identity_refusal_preserves_changed_prompt_snapshot() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            let manifest_path = dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
                &f.task_scope(&tid(1)),
                &manifest.attempt_id,
            )
            .unwrap();
            let mut changed_manifest = manifest.clone();
            changed_manifest.task = tid(2);
            std::fs::write(&manifest_path, changed_manifest.encode_immutable().unwrap()).unwrap();
            std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();

            let before = f.protected_attempt_bytes(&manifest);
            assert_eq!(f.run(&["--abandon", &manifest.attempt_id]), ExitCode::Error);
            let after = f.protected_attempt_bytes(&manifest);
            assert_eq!(after, before);
        }

        #[test]
        fn pipeline_host_abandon_mutex_refusal_preserves_changed_prompt_snapshot() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();
            let _custody_lock = manifest
                .acquire_custody_lock_at(&f.task_scope(&tid(1)))
                .unwrap();

            let before = f.protected_attempt_bytes(&manifest);
            assert_eq!(f.run(&["--abandon", &manifest.attempt_id]), ExitCode::Error);
            let after = f.protected_attempt_bytes(&manifest);
            assert_eq!(after, before);
        }

        #[test]
        fn pipeline_host_close_mutex_refusal_preserves_changed_prompt_snapshot() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            std::fs::write(
                &f.prompt,
                format!(
                    "# Plan\n\n## Tasks\n\n- [ ] {} — Implement host dispatch.\n  - **Files**: `host.txt`\n\nChanged prompt bytes.\n",
                    tid(1)
                ),
            )
            .unwrap();
            let _custody_lock = manifest
                .acquire_custody_lock_at(&f.task_scope(&tid(1)))
                .unwrap();
            let before = f.protected_attempt_bytes(&manifest);

            assert_eq!(
                f.run(&["--close", &manifest.attempt_id, "--session", "codex:tester"]),
                ExitCode::Error
            );
            let after = f.protected_attempt_bytes(&manifest);
            assert_eq!(after, before);
        }

        #[test]
        fn unified_audit_scope_an_opened_attempt_stores_the_receipt_format_for_the_close() {
            // The open path is the same for every phase, and an AUDIT attempt needs accepted
            // implement and test evidence, so a real open of an implement attempt stands in.
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let manifest = f.opened_manifest();
            assert_eq!(manifest.receipt_format, Some(AUDIT_RECEIPT_FORMAT));
            let stored = std::fs::read_to_string(
                f.task_scope(&tid(1))
                    .join("host-attempts")
                    .join(format!("{}.json", manifest.attempt_id)),
            )
            .unwrap();
            assert!(stored.contains("\"receipt_format\":2"), "{stored}");

            // The close reads the manifest again and places with the stored format.
            let prompt = format!(
                "{}\n## Review Results\n\n",
                std::fs::read_to_string(&f.prompt).unwrap()
            );
            let receipt = format!(
                "### [{}] 2026-12-02\n\n<!-- AUDIT_REVIEW: CLEAR -->\n",
                tid(1)
            );
            let place = |format: Option<u32>| {
                testback_render_writeback(
                    f.root.path(),
                    &f.prompt,
                    prompt.as_bytes(),
                    receipt.as_bytes(),
                    "audit",
                    &tid(1),
                    format,
                )
                .unwrap_err()
            };
            // The stored format runs the scope check, which finds no task commit in this fixture.
            let error = place(manifest.receipt_format);
            assert!(error.contains("Task Base Commit"), "{error}");
            assert!(!error.starts_with(AUDIT_FORMAT_STALE), "{error}");

            // A manifest that an earlier binary wrote has no format and is not placed.
            let mut old = serde_json::to_value(&manifest).unwrap();
            old.as_object_mut().unwrap().remove("receipt_format");
            let old: dispatch::host_attempt_state::HostAttemptState =
                serde_json::from_value(old).unwrap();
            assert_eq!(old.receipt_format, None);
            assert!(place(old.receipt_format).starts_with(AUDIT_FORMAT_STALE));
        }

        #[test]
        fn pipeline_host_flags_open_persists_custom_receipt_for_close() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let receipt = f.root.path().join("custom/receipt.md");
            let expected = receipt.clone();
            assert_eq!(
                f.run(&[
                    "--dispatch",
                    "host-subagent",
                    "--receipt",
                    receipt.to_str().unwrap()
                ]),
                ExitCode::Success
            );
            let manifests = f.task_scope(&tid(1)).join("host-attempts");
            let manifest = std::fs::read_dir(manifests)
                .unwrap()
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .map(|entry| {
                    dispatch::host_attempt_state::HostAttemptState::load(
                        &entry.path(),
                        entry
                            .file_name()
                            .to_str()
                            .unwrap()
                            .trim_end_matches(".json"),
                    )
                    .unwrap()
                })
                .next()
                .unwrap();
            assert_eq!(manifest.receipt_path, Some(expected));
            // The close command deliberately omits --receipt. It reaches the manifest-backed
            // close path and rejects only because no host session evidence was supplied.
            assert_eq!(
                f.run(&["--close", &manifest.attempt_id, "--session", "session"]),
                ExitCode::Error
            );
        }

        #[test]
        fn pipeline_host_flags_close_rejects_task_phase_and_host_mismatch_without_log_write() {
            assert_close_rejection(
                "task-mismatch",
                &tid(2),
                "implement",
                "codex",
                "legacy_interactive",
            );
            assert_close_rejection(
                "phase-mismatch",
                &tid(1),
                "test",
                "codex",
                "legacy_interactive",
            );
            assert_close_rejection(
                "host-mismatch",
                &tid(1),
                "implement",
                "claude",
                "legacy_interactive",
            );
        }

        #[test]
        fn pipeline_host_flags_close_rejects_nonlegacy_profile_without_log_write() {
            assert_close_rejection(
                "profile-mismatch",
                &tid(1),
                "implement",
                "codex",
                "coordinator",
            );
        }

        fn assert_close_rejection(
            label: &str,
            manifest_task: &str,
            manifest_phase: &str,
            manifest_host: &str,
            manifest_profile: &str,
        ) {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let state = f.state(
                "attempt-one",
                manifest_task,
                manifest_phase,
                manifest_host,
                manifest_profile,
            );
            std::fs::write(&state.spec_path, b"spec\n").unwrap();
            std::fs::write(state.receipt_path.as_ref().unwrap(), b"receipt\n").unwrap();
            std::fs::write(&state.snapshot_path, b"snapshot\n").unwrap();
            let log_bytes = b"\xffunchanged\0 log\n";
            std::fs::write(&state.log_path, log_bytes).unwrap();
            let task_scope = f.task_scope(&tid(1));
            let manifest_path = state.write_once_at(&task_scope).unwrap();
            assert_eq!(
                dispatch::host_attempt_state::HostAttemptState::load(&manifest_path, "attempt-one")
                    .unwrap(),
                state
            );

            println!("CLOSE_REJECTION_CASE: {label}");
            assert_eq!(
                f.run(&[
                    "--task",
                    &tid(1),
                    "--close",
                    "attempt-one",
                    "--session",
                    "session"
                ]),
                ExitCode::Usage
            );
            assert_eq!(std::fs::read(state.log_path).unwrap(), log_bytes);
        }

        #[test]
        fn pipeline_host_flags_each_open_uses_unique_spec_and_log_paths() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            let first_receipt = f.root.path().join("receipts/first.md");
            let second_receipt = f.root.path().join("receipts/second.md");
            assert_eq!(
                f.run(&[
                    "--dispatch",
                    "host-subagent",
                    "--receipt",
                    first_receipt.to_str().unwrap()
                ]),
                ExitCode::Success
            );
            // Model the first attempt reaching its terminal cleanup before opening
            // another attempt for the same task. Its immutable manifest remains.
            let lock_root = f.root.path().join(".dev/pipeline/.locks");
            if lock_root.exists() {
                for entry in std::fs::read_dir(&lock_root).unwrap().flatten() {
                    if entry.path().is_dir() {
                        for lock in std::fs::read_dir(entry.path()).unwrap().flatten() {
                            let _ = std::fs::remove_file(lock.path());
                        }
                    } else {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            assert_eq!(
                f.run(&[
                    "--dispatch",
                    "host-subagent",
                    "--receipt",
                    second_receipt.to_str().unwrap()
                ]),
                ExitCode::Success
            );
            let manifests = f.task_scope(&tid(1)).join("host-attempts");
            let mut specs = Vec::new();
            let mut logs = Vec::new();
            for entry in std::fs::read_dir(manifests).unwrap().flatten() {
                if entry.path().extension().is_some_and(|ext| ext == "json") {
                    let attempt = entry
                        .file_name()
                        .to_string_lossy()
                        .trim_end_matches(".json")
                        .to_string();
                    let state = dispatch::host_attempt_state::HostAttemptState::load(
                        &entry.path(),
                        &attempt,
                    )
                    .unwrap();
                    specs.push(state.spec_path);
                    logs.push(state.log_path);
                }
            }
            assert_eq!(specs.len(), 2);
            assert_ne!(specs[0], specs[1]);
            assert_ne!(logs[0], logs[1]);
        }

        #[test]
        fn pipeline_tier_flags_deep_override_is_recorded() {
            let f = Fixture::new(Some(("codex", "host-subagent")));
            assert_eq!(
                f.run(&[
                    "--dispatch",
                    "host-subagent",
                    "--tier",
                    "deep",
                    "--tier-reason",
                    "complex implementation",
                ]),
                ExitCode::Success
            );
            let manifests = f.task_scope(&tid(1)).join("host-attempts");
            let state = std::fs::read_dir(manifests)
                .unwrap()
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .map(|entry| {
                    dispatch::host_attempt_state::HostAttemptState::load(
                        &entry.path(),
                        entry
                            .file_name()
                            .to_str()
                            .unwrap()
                            .trim_end_matches(".json"),
                    )
                    .unwrap()
                })
                .next()
                .unwrap();
            assert_eq!(state.tier.as_deref(), Some("deep"));
            assert_eq!(
                state.override_reason.as_deref(),
                Some("complex implementation")
            );
        }
    }

    mod pipeline_tier_evidence_cases {
        use super::*;

        fn signals(phase: dispatch::stage::Phase) -> dispatch::model_tier::TaskSignals {
            dispatch::model_tier::TaskSignals {
                phase,
                prior_failed_attempts: 0,
                implement: None,
                test: None,
            }
        }

        fn log(
            dir: &Path,
            file: &str,
            timestamp: &str,
            phase: &str,
            terminal: &str,
            executor: &str,
            tier: &str,
        ) {
            std::fs::write(
                dir.join(file),
                format!(
                    "GAL-DISPATCH-LOG v1\nattempt_id: fixture-{timestamp}\ntimestamp_start: {timestamp}\ntimestamp_end: {timestamp}\nexecutor: {executor}\nphase: {phase}\ntask_id: task-a\nterminal_state: {terminal}\ntier: {tier}\n"
                ),
            )
            .unwrap();
        }

        #[test]
        fn audit_documentation_evidence_preserves_implement_tier_and_requires_implement() {
            let tmp = tempfile::TempDir::new().unwrap();
            assert!(accepted_pipeline_evidence(
                tmp.path(),
                "100-run",
                "task-a",
                dispatch::stage::Phase::Audit,
                true,
                None,
            )
            .is_err());
            for (tier, expected) in [
                ("light", dispatch::model_tier::ModelTier::Standard),
                ("deep", dispatch::model_tier::ModelTier::Deep),
            ] {
                log(
                    tmp.path(),
                    "implement.log",
                    "epoch+101s",
                    "implement",
                    "completed",
                    "host-subagent",
                    tier,
                );
                assert!(accepted_pipeline_evidence(
                    tmp.path(),
                    "100-run",
                    "task-a",
                    dispatch::stage::Phase::Audit,
                    false,
                    None,
                )
                .is_err());
                let evidence = accepted_pipeline_evidence(
                    tmp.path(),
                    "100-run",
                    "task-a",
                    dispatch::stage::Phase::Audit,
                    true,
                    None,
                )
                .unwrap();
                let mut task_signals = signals(dispatch::stage::Phase::Audit);
                task_signals.implement = evidence.implement;
                task_signals.test = evidence.test;
                assert_eq!(task_signals.test.as_ref().unwrap().mode, "documentation");
                assert_eq!(task_signals.test.as_ref().unwrap().tier, None);
                assert_eq!(
                    dispatch::model_tier::compute_tier(&task_signals)
                        .unwrap()
                        .tier,
                    expected
                );
            }
        }

        #[test]
        fn pipeline_tier_flags_accepts_current_iso_logs_and_preserves_mode_and_tier() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-host-subagent.log.md",
                "2026-10-09T06:26:50.274Z",
                "implement",
                "completed",
                "host-subagent",
                "standard",
            );
            let AcceptedEvidence {
                implement,
                test,
                failures,
                ..
            } = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            assert_eq!(test, None);
            assert_eq!(failures, 0);
            let implement = implement.unwrap();
            assert_eq!(implement.mode, "host-subagent");
            assert_eq!(
                implement.tier,
                Some(dispatch::model_tier::ModelTier::Standard)
            );
        }

        #[test]
        fn pipeline_tier_flags_ignores_non_attempt_files_in_task_scope() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "deep",
            );
            std::fs::write(
                tmp.path().join("preflight.receipt.md"),
                "run_id: 1791527210-run\ntask_id: task-a\nphase: implement\nterminal_state: completed\nexecutor: agy\ntier: light\n",
            )
            .unwrap();
            std::fs::write(
                tmp.path().join("task-a-implement.prompt.bak"),
                "run_id: 1791527210-run\ntask_id: task-a\nphase: implement\nterminal_state: completed\nexecutor: agy\ntier: light\n",
            )
            .unwrap();

            let AcceptedEvidence {
                implement,
                failures,
                ..
            } = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            assert_eq!(failures, 0);
            assert_eq!(
                implement.unwrap().tier,
                Some(dispatch::model_tier::ModelTier::Deep)
            );
        }

        #[test]
        fn pipeline_tier_flags_ignores_old_logs_and_counts_current_failures() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "100-task-a-implement-agy.log",
                "epoch+100s",
                "implement",
                "completed",
                "agy",
                "deep",
            );
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "light",
            );
            log(
                tmp.path(),
                "1791527212-task-a-test-agy.log",
                "epoch+1791527212s",
                "test",
                "failed",
                "agy",
                "light",
            );
            let AcceptedEvidence {
                implement,
                failures,
                ..
            } = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            assert_eq!(
                implement.unwrap().tier,
                Some(dispatch::model_tier::ModelTier::Light)
            );
            assert_eq!(failures, 1);
        }

        #[test]
        fn pipeline_tier_flags_rejects_ambiguous_latest_implement_logs() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "light",
            );
            log(
                tmp.path(),
                "1791527211-task-a-implement-host-subagent.log.md",
                "2026-10-09T06:26:51.000Z",
                "implement",
                "completed",
                "host-subagent",
                "standard",
            );
            let error = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap_err();
            assert!(error.contains("ambiguous latest implement"), "{error}");
        }

        #[test]
        fn pipeline_tier_implement_selects_light() {
            let task_signals = signals(dispatch::stage::Phase::Implement);
            let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
            assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Light);
        }

        #[test]
        fn pipeline_tier_flags_host_standard_implement_selects_light_for_test() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-host-subagent.log.md",
                "epoch+1791527211s",
                "implement",
                "completed",
                "host-subagent",
                "standard",
            );
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            let mut task_signals = signals(dispatch::stage::Phase::Test);
            task_signals.implement = evidence.implement;
            assert_eq!(
                dispatch::model_tier::compute_tier(&task_signals)
                    .unwrap()
                    .tier,
                dispatch::model_tier::ModelTier::Light
            );
        }

        #[test]
        fn pipeline_tier_flags_tierless_routed_implement_selects_light_for_test() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "none",
            );
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            let mut task_signals = signals(dispatch::stage::Phase::Test);
            task_signals.implement = evidence.implement;
            let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
            // A tierless routed implement is treated as standard, and test lowers one step.
            assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Light);
            assert_eq!(
                decision.source,
                dispatch::model_tier::TierSource::PrerequisiteTierUnknown
            );
        }

        #[test]
        fn pipeline_tier_flags_carries_prior_run_implement_after_route_switch() {
            // Implement completed under an earlier preflight run. Switching the test route
            // reruns preflight, and the new run must still see that accepted implement.
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-codex.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "codex",
                "standard",
            );
            log(
                tmp.path(),
                "1791527212-task-a-test-codex.log",
                "epoch+1791527212s",
                "test",
                "failed",
                "codex",
                "standard",
            );
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "1791527300-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            let implement = evidence.implement.unwrap();
            assert_eq!(implement.mode, "routed");
            assert_eq!(
                implement.tier,
                Some(dispatch::model_tier::ModelTier::Standard)
            );
            assert_eq!(evidence.failures, 0);
            assert!(!evidence.prior_standard_failure);
        }

        #[test]
        fn pipeline_tier_flags_carries_prior_run_test_for_audit() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-codex.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "codex",
                "standard",
            );
            log(
                tmp.path(),
                "1791527212-task-a-test-host-subagent.log.md",
                "epoch+1791527212s",
                "test",
                "completed",
                "host-subagent",
                "light",
            );
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "1791527300-run",
                "task-a",
                dispatch::stage::Phase::Audit,
                false,
                None,
            )
            .unwrap();
            assert!(evidence.implement.is_some());
            assert_eq!(evidence.test.unwrap().mode, "host-subagent");
        }

        #[test]
        fn pipeline_tier_flags_stale_test_log_cannot_satisfy_audit() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "standard",
            );
            log(
                tmp.path(),
                "100-task-a-test-agy.log",
                "epoch+100s",
                "test",
                "completed",
                "agy",
                "light",
            );
            assert!(accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Audit,
                false,
                None,
            )
            .is_err());
        }

        #[test]
        fn pipeline_tier_flags_current_failure_raises_computed_tier_once() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "standard",
            );
            log(
                tmp.path(),
                "1791527212-task-a-test-agy.log",
                "epoch+1791527212s",
                "test",
                "failed",
                "agy",
                "light",
            );
            let AcceptedEvidence {
                implement,
                failures,
                ..
            } = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            let mut task_signals = signals(dispatch::stage::Phase::Test);
            task_signals.implement = implement;
            task_signals.prior_failed_attempts = failures;
            let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
            assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Standard);
            assert_eq!(decision.source, dispatch::model_tier::TierSource::Retry);
        }

        #[test]
        fn pipeline_tier_flags_prior_standard_failure_counts_current_run_failures() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "light",
            );
            log(
                tmp.path(),
                "1791527212-task-a-test-agy.log",
                "epoch+1791527212s",
                "test",
                "failed",
                "agy",
                "light",
            );
            log(
                tmp.path(),
                "1791527213-task-a-test-agy-retry.log",
                "epoch+1791527213s",
                "test",
                "failed",
                "agy",
                "standard",
            );
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            assert_eq!(evidence.failures, 2);
            assert!(evidence.prior_standard_failure);
            let mut task_signals = signals(dispatch::stage::Phase::Test);
            task_signals.implement = evidence.implement;
            task_signals.prior_failed_attempts = evidence.failures;
            let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
            assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Standard);
            assert_eq!(decision.source, dispatch::model_tier::TierSource::Retry);
        }

        #[test]
        fn pipeline_tier_flags_light_failure_is_not_prior_standard() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "light",
            );
            log(
                tmp.path(),
                "1791527212-task-a-test-agy.log",
                "epoch+1791527212s",
                "test",
                "failed",
                "agy",
                "light",
            );
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            assert_eq!(evidence.failures, 1);
            assert!(!evidence.prior_standard_failure);
        }

        #[test]
        fn pipeline_tier_flags_stale_standard_failure_is_excluded() {
            let tmp = tempfile::TempDir::new().unwrap();
            log(
                tmp.path(),
                "1791527211-task-a-implement-agy.log",
                "epoch+1791527211s",
                "implement",
                "completed",
                "agy",
                "light",
            );
            log(
                tmp.path(),
                "100-task-a-test-agy.log",
                "epoch+100s",
                "test",
                "failed",
                "agy",
                "standard",
            );
            let evidence = accepted_pipeline_evidence(
                tmp.path(),
                "1791527210-run",
                "task-a",
                dispatch::stage::Phase::Test,
                false,
                None,
            )
            .unwrap();
            assert_eq!(evidence.failures, 0);
            assert!(!evidence.prior_standard_failure);
            let mut task_signals = signals(dispatch::stage::Phase::Test);
            task_signals.implement = evidence.implement;
            task_signals.prior_failed_attempts = evidence.failures;
            let decision = dispatch::model_tier::compute_tier(&task_signals).unwrap();
            assert_eq!(decision.tier, dispatch::model_tier::ModelTier::Light);
        }
    }

    mod task_final_commit {
        use super::*;

        #[test]
        fn rejects_missing_commit() {
            let tmp = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(tmp.path(), "## Status\n\nTask Final Commit: —\n").unwrap();
            let task = format!("T-{:02}", 1);
            let error = validate_task_final_commit(Path::new("."), &task, Some(tmp.path()), "test")
                .unwrap_err();

            assert!(error.contains("Task Final Commit is missing"), "{error}");
        }

        #[test]
        fn rejects_commit_that_drifts_from_head() {
            let tmp = tempfile::TempDir::new().unwrap();
            let git = |args: &[&str]| {
                let output = std::process::Command::new("git")
                    .current_dir(tmp.path())
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            };

            git(&["init"]);
            git(&["config", "user.email", "test@example.invalid"]);
            git(&["config", "user.name", "test"]);
            git(&["config", "commit.gpgsign", "false"]);
            std::fs::write(tmp.path().join("file"), "one").unwrap();
            git(&["add", "file"]);
            git(&["commit", "-m", "one"]);
            let recorded = git(&["rev-parse", "HEAD"]);
            std::fs::write(tmp.path().join("file"), "two").unwrap();
            git(&["add", "file"]);
            git(&["commit", "-m", "two"]);

            let status = format!("## Status\n\nTask Final Commit: {recorded}\n");
            let prompt = tmp.path().join("prompt.md");
            std::fs::write(&prompt, status).unwrap();
            let task = format!("T-{:02}", 1);
            let error =
                validate_task_final_commit(tmp.path(), &task, Some(&prompt), "test").unwrap_err();

            assert!(error.contains(&recorded), "{error}");
            assert!(error.contains("HEAD is"), "{error}");
        }
    }

    mod atomic_prompt_write {
        use super::*;

        #[test]
        fn writes_rendered_bytes_and_removes_temp_file() {
            let tmp = tempfile::TempDir::new().unwrap();
            let prompt = tmp.path().join("plan.prompt.md");
            let rendered = b"rendered prompt bytes\n\0";

            atomic_prompt_write(&prompt, rendered).unwrap();

            assert_eq!(std::fs::read(&prompt).unwrap(), rendered);
            assert!(!prompt.with_extension("md.tmp").exists());
        }

        #[test]
        fn rename_failure_keeps_destination_and_removes_temp_file() {
            let tmp = tempfile::TempDir::new().unwrap();
            let prompt = tmp.path().join("plan.prompt.md");
            std::fs::create_dir(&prompt).unwrap();
            let original = prompt.join("original");
            std::fs::write(&original, b"untouched").unwrap();

            let error = atomic_prompt_write(&prompt, b"replacement").unwrap_err();

            assert!(!error.to_string().is_empty());
            assert_eq!(std::fs::read(&original).unwrap(), b"untouched");
            assert!(!prompt.with_extension("md.tmp").exists());
        }
    }

    #[test]
    fn prompt_snapshot_is_silent_when_the_prompt_is_untouched() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workdir = tmp.path();
        let prompt = workdir.join("feat-x.prompt.md");
        let original = b"# Plan\n\n## Status\n\nedited\n";
        std::fs::write(&prompt, original).unwrap();

        let snap = snapshot_prompt(workdir, &prompt, &tid(14), "test").unwrap();
        let after = std::fs::read(&prompt).unwrap();

        assert_eq!(prompt_mutation_msg(&snap, &after), None);
        assert_eq!(std::fs::read(&snap.backup).unwrap(), original);
        assert_eq!(
            snap.backup,
            workdir
                .join(".dev/pipeline/feat-x")
                .join(tid(14))
                .join(format!("{}-test.prompt.bak", tid(14)))
        );
    }

    #[test]
    fn prompt_snapshot_names_the_change_and_keeps_the_lost_bytes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workdir = tmp.path();
        let prompt = workdir.join("feat-x.prompt.md");
        let task = tid(14);
        let original =
            format!("# Plan\n\n## Status\n\nedited\n\n## Review Results\n\n### [{task}]\n")
                .into_bytes();
        std::fs::write(&prompt, &original).unwrap();

        let snap = snapshot_prompt(workdir, &prompt, &task, "test").unwrap();
        // A third party reverts the file, dropping the Status edit and the
        // task-scoped Review Results subsection written by an earlier phase.
        std::fs::write(&prompt, b"# Plan\n\n## Status\n\n## Review Results\n").unwrap();
        let after = std::fs::read(&prompt).unwrap();

        let msg = prompt_mutation_msg(&snap, &after).expect("mutation must be reported");
        assert!(
            msg.contains(&snap.digest),
            "message names the before digest: {msg}"
        );
        assert!(
            msg.contains(&snap.backup.display().to_string()),
            "message names the recovery copy: {msg}"
        );
        // The bytes the dispatch would otherwise have lost are still on disk.
        assert_eq!(std::fs::read(&snap.backup).unwrap(), original);
    }

    #[test]
    fn tp05_prompt_snapshot_uses_the_plan_task_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("fixture.prompt.md");
        std::fs::write(&prompt, b"prompt bytes").unwrap();

        let task = tid(3);
        let snap = snapshot_prompt(tmp.path(), &prompt, &task, "implement").unwrap();

        assert_eq!(
            snap.backup,
            tmp.path()
                .join(".dev/pipeline/fixture")
                .join(&task)
                .join(format!("{task}-implement.prompt.bak"))
        );
        assert_eq!(std::fs::read(&snap.backup).unwrap(), b"prompt bytes");
    }

    #[test]
    fn tp05_date_named_plan_rejects_prompt_snapshot_without_creating_state() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("20260915.md");
        std::fs::write(&prompt, b"prompt bytes").unwrap();

        assert!(snapshot_prompt(tmp.path(), &prompt, &tid(3), "implement").is_none());
        assert!(!tmp.path().join(".dev/pipeline").exists());
    }

    #[test]
    fn dispatch_script_surfaces_retirement_warning_for_flat_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let flat = tmp.path().join("flat.json");
        std::fs::write(
            &flat,
            r#"{"executorRouting":{"CODER":{"executor":"claude","model":"m"}}}"#,
        )
        .unwrap();
        let routing = dispatch::routing::load_routing(&flat);
        let lines = dispatch_script_warning_lines(&routing);
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("warning:") && l.contains("retired") && l.contains("CODER")),
            "flat config must surface a retirement warning line: {lines:?}"
        );
    }

    #[test]
    fn dispatch_script_no_warning_for_migrated_nested_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nested = tmp.path().join("nested.json");
        std::fs::write(
            &nested,
            r#"{"executorRouting":{"pipeline":{"CODER":{"executor":"claude","model":"m"}}}}"#,
        )
        .unwrap();
        let routing = dispatch::routing::load_routing(&nested);
        let lines = dispatch_script_warning_lines(&routing);
        assert!(
            lines.is_empty(),
            "a correctly-migrated nested config must produce no warning lines: {lines:?}"
        );
    }

    #[test]
    fn canonical_execution_build_spec_refuses_missing_or_empty_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("x.prompt.md");
        let task = tid(1);
        for files in ["", "  - **Files**:\n"] {
            // The narrative path alone must not authorize a dispatch.
            let body =
                format!("## Tasks\n\n- [ ] {task} — Touches `crates/a.rs`.\n{files}\n## Status\n");
            std::fs::write(&prompt, &body).unwrap();
            let error = build_spec_from_prompt(
                &prompt,
                tmp.path(),
                "implement",
                "test-attempt",
                Some(&task),
                None,
                None,
                false,
            )
            .map(|_| ())
            .unwrap_err();
            assert!(
                error.contains(&format!("invalid Files field for {task}")),
                "{files:?}: {error}"
            );
        }
    }

    #[test]
    fn canonical_execution_fix_authority_uses_bare_files_paths_only() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("x.prompt.md");
        let task = tid(1);
        let body = format!(
            "## Tasks\n\n- [ ] {task} — Work.\n  - **Files**: `crates/a.rs`: first, see `crates/described.rs`\n  - **Change**: Mentions `crates/narrative.rs`.\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair.\n- Next human step: Update the file.\n"
        );
        std::fs::write(&prompt, &body).unwrap();
        let (spec, _, _, affected, authority) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            Some(&task),
            None,
            Some("# Golem Implementer\n"),
            true,
        )
        .unwrap();
        let expected = vec!["crates/a.rs".to_string()];
        assert_eq!(affected, expected);
        assert_eq!(authority.unwrap().affected_files, expected);
        assert!(spec.contains("- `crates/a.rs`"), "{spec}");
        for outside in ["crates/described.rs", "crates/narrative.rs"] {
            assert!(!spec.contains(&format!("- `{outside}`")), "{spec}");
        }
    }

    #[test]
    fn canonical_worker_freeze_sets_agree_on_one_prompt() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("x.prompt.md");
        let task = tid(1);
        let probe = format!("TP-{:02}", 1);
        let body = format!(
            "## Requirements\n\n- [ ] R1 behavior\n\n## Tasks\n\n- [ ] {task} — Work.\n  - **Files**: `crates/a.rs`, `README.md`: see `crates/described.rs`\n  - **Change**: Mentions `crates/narrative.rs`.\n\n## Test Plan\n\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| {probe} | unit | Behavior | {task} | [{{\"criterion_id\":\"behavior\",\"requirements\":[\"R1\"],\"gate_id\":\"verification\",\"pass_condition\":\"works\",\"source_kind\":\"test\",\"target\":null,\"security\":null}}] |\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair.\n- Next human step: Update the file.\n"
        );
        std::fs::write(&prompt, &body).unwrap();
        let (_, _, _, affected, authority) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            Some(&task),
            None,
            Some("# Golem Implementer\n"),
            true,
        )
        .unwrap();
        let frozen = crate::commands::test_plan_table::parse_criterion_contract(&body)
            .unwrap()
            .unwrap()
            .files(&body)
            .unwrap()
            .remove(&task)
            .unwrap();
        let worker: std::collections::BTreeSet<String> =
            authority.unwrap().affected_files.into_iter().collect();
        assert_eq!(worker, frozen);
        assert_eq!(
            affected
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            frozen
        );
        assert_eq!(
            frozen.into_iter().collect::<Vec<_>>(),
            ["README.md", "crates/a.rs"]
        );
    }

    #[test]
    fn canonical_execution_final_commit_drift_refuses_missing_or_empty_files() {
        for replacement in [
            "  - **Change**: Touches `task.txt`.\n",
            "  - **Files**:\n  - **Change**: Touches `task.txt`.\n",
        ] {
            let repo = audit_drift_unit_repo("`task.txt`", "other.txt");
            let prompt = std::fs::read_to_string(&repo.prompt).unwrap();
            let rewritten = prompt.replace("  - **Files**: `task.txt`\n", replacement);
            assert_ne!(rewritten, prompt);
            std::fs::write(&repo.prompt, rewritten).unwrap();
            for phase in ["test", "audit"] {
                let error = validate_task_final_commit(
                    repo.dir.path(),
                    &repo.task,
                    Some(&repo.prompt),
                    phase,
                );
                assert_eq!(error, Err(repo.audit_drift_message()), "{replacement:?}");
            }
        }
    }

    #[test]
    fn build_spec_from_prompt_scopes_to_single_task() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("x.prompt.md");
        let body = format!(
            "# Plan Prompt\n\n## Tasks\n\n- [ ] {t1} — First task touches `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n- [ ] {t2} — Second task touches `crates/b.rs`.\n  - **Files**: `crates/b.rs`\n\n## Status\n",
            t1 = tid(1),
            t2 = tid(2),
        );
        std::fs::write(&prompt, &body).unwrap();

        let (spec, task_id, _r, _affected, _authority) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            Some(&tid(2)),
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(task_id, tid(2));
        assert!(
            spec.contains("Second task"),
            "spec must carry the scoped task goal:\n{spec}"
        );
        assert!(
            !spec.contains("First task"),
            "spec must NOT leak other tasks (single-task scoping):\n{spec}"
        );

        let (_spec2, auto, _r2, _affected2, _authority2) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(auto, tid(1));
    }

    #[test]
    fn build_spec_from_prompt_uses_strict_task_for_fix_round_allowlist() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("x.prompt.md");
        let task = tid(1);
        let example_path = "crates/example.rs";
        let real_path = "crates/real.rs";
        let body = format!(
            "## Tasks\n\n```markdown\n- [ ] {task} — Example task touches `{example_path}`.\n```\n\n- [ ] {task}: Real task touches `{real_path}`.\n  - **Files**: `{real_path}`\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair the real task.\n- Next human step: Update the real file.\n"
        );
        std::fs::write(&prompt, &body).unwrap();

        let contract = "# Golem Implementer\n";
        let (spec, _, _, affected, authority) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            Some(&task),
            None,
            Some(contract),
            true,
        )
        .unwrap();

        assert_eq!(affected, vec![real_path.to_string()]);
        assert!(spec.contains(real_path));
        assert!(!spec.contains(example_path));
        let authority = authority.unwrap();
        assert_eq!(
            authority.task_goal,
            format!("- [ ] {task}: Real task touches `{real_path}`.\n  - **Files**: `{real_path}`")
        );
        assert_eq!(authority.affected_files, vec![real_path.to_string()]);
        assert!(spec.contains(&format!("- `{real_path}`")));
        assert!(!spec.contains(&format!("- `{example_path}`")));

        for (changed_path, expected) in [
            (real_path, FixRoundGuard::BoundaryRepairTouchedScope),
            (example_path, FixRoundGuard::Pass),
        ] {
            let changed_file = tmp.path().join(changed_path);
            std::fs::create_dir_all(changed_file.parent().unwrap()).unwrap();
            std::fs::write(&changed_file, "before").unwrap();
            let before = fingerprint_affected_files(tmp.path(), &affected);
            std::fs::write(&changed_file, "after").unwrap();
            let after = fingerprint_affected_files(tmp.path(), &affected);
            assert_eq!(
                fix_round_guard("IMPLEMENT", Some("completed"), &before, &after),
                expected,
                "guard result for changed file {changed_path}"
            );
            std::fs::remove_file(changed_file).unwrap();
        }
    }

    #[test]
    fn prompt_identity_is_workdir_relative() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workdir = tmp.path().join("checkout");
        let prompt = workdir.join(".dev").join("plans").join("feature.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&prompt, "prompt").unwrap();

        assert_eq!(
            prompt_identity_relative_to_workdir(&prompt, &workdir).unwrap(),
            ".dev/plans/feature.prompt.md"
        );
        assert!(!prompt_identity_relative_to_workdir(&prompt, &workdir)
            .unwrap()
            .contains('\\'));

        let outside = tmp.path().join("outside.prompt.md");
        std::fs::write(&outside, "prompt").unwrap();
        let error = prompt_identity_relative_to_workdir(&outside, &workdir).unwrap_err();
        assert!(error.contains("outside dispatch workdir"));
    }

    #[test]
    fn source_plan_paired_prompt_uses_the_same_relative_identity() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workdir = tmp.path().join("checkout");
        let source_plan = workdir.join(".dev").join("plans").join("feature.md");
        let prompt = paired_prompt_path(&source_plan).unwrap();
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        let body = format!(
            "## Tasks\n\n- [ ] {} - Paired task.\n  - **Files**: `crates/a.rs`\n",
            tid(3)
        );
        std::fs::write(&source_plan, "source plan").unwrap();
        std::fs::write(&prompt, &body).unwrap();

        assert_eq!(
            resolve_pipeline_input(&source_plan),
            PipelineInput::SourcePlan
        );
        let (source_spec, ..) = build_spec_from_prompt(
            &prompt,
            &workdir,
            "implement",
            "test-attempt",
            Some(&tid(3)),
            None,
            None,
            false,
        )
        .unwrap();
        let (prompt_spec, ..) = build_spec_from_prompt(
            &prompt,
            &workdir,
            "implement",
            "test-attempt",
            Some(&tid(3)),
            None,
            None,
            false,
        )
        .unwrap();

        assert_eq!(
            source_spec
                .lines()
                .find(|line| line.starts_with("Source prompt: ")),
            prompt_spec
                .lines()
                .find(|line| line.starts_with("Source prompt: "))
        );
        assert!(source_spec.contains("Source prompt: .dev/plans/feature.prompt.md"));
    }

    #[test]
    fn raw_spec_route_keeps_legacy_receipt_behavior() {
        let raw_path = PathBuf::from(format!(".dev/generated/task-specs/{}-implement.md", tid(3)));
        assert_eq!(resolve_pipeline_input(&raw_path), PipelineInput::RawSpec);

        let receipt = effective_receipt_path("test", &tid(3), None, None, "20260915").unwrap();
        assert_eq!(
            receipt,
            Some(format!(
                ".dev/pipeline/20260915/test-direct/{}-test.receipt.md",
                tid(3)
            ))
        );
        assert_eq!(
            resolve_receipt_path(None, None, format!("{}-test.receipt.md", tid(3))).unwrap_err(),
            "a raw receipt path is built only by effective_receipt_path"
        );
    }

    #[test]
    fn effective_receipt_path_defaults() {
        let t = tid(8);
        assert_eq!(
            effective_receipt_path("test", &t, None, None, "20260915").unwrap(),
            Some(format!(
                ".dev/pipeline/20260915/test-direct/{t}-test.receipt.md"
            ))
        );
        assert_eq!(
            effective_receipt_path("audit", &t, None, None, "20260915").unwrap(),
            Some(format!(
                ".dev/pipeline/20260915/test-direct/{t}-audit.receipt.md"
            ))
        );
        assert_eq!(
            effective_receipt_path("implement", &t, None, None, "20260915").unwrap(),
            Some(format!(
                ".dev/pipeline/20260915/test-direct/{t}-implement.receipt.md"
            ))
        );
        assert_eq!(
            effective_receipt_path("Implement", &t, None, None, "20260915").unwrap(),
            Some(format!(
                ".dev/pipeline/20260915/test-direct/{t}-implement.receipt.md"
            ))
        );
        assert_eq!(
            effective_receipt_path("unknown", &t, None, None, "20260915").unwrap(),
            None
        );
        assert_eq!(
            effective_receipt_path("test", &t, Some("custom/r.md"), None, "20260915").unwrap(),
            Some("custom/r.md".to_string())
        );
    }

    #[test]
    fn build_spec_from_prompt_embeds_default_receipt_for_test() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("x.prompt.md");
        let body = format!(
            "## Tasks\n\n- [ ] {t} — Touches `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n",
            t = tid(8)
        );
        std::fs::write(&prompt, &body).unwrap();
        let (spec, task_id, receipt, _affected, _authority) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "test",
            "test-attempt",
            Some(&tid(8)),
            None,
            None,
            false,
        )
        .unwrap();
        let expected = format!(".dev/pipeline/x/{}/{}-test.receipt.md", tid(8), tid(8));
        assert_eq!(receipt.as_deref(), Some(expected.as_str()));
        assert!(
            spec.contains(&expected),
            "spec must instruct writing the receipt:\n{spec}"
        );
        assert_eq!(task_id, tid(8));
    }

    #[test]
    fn paired_prompt_path_appends_prompt_suffix() {
        assert_eq!(
            paired_prompt_path(Path::new(".dev/plans/foo.md")).unwrap(),
            PathBuf::from(".dev/plans/foo.prompt.md")
        );
        assert_eq!(
            paired_prompt_path(Path::new("C:/repo/.dev/plans/bar.md")).unwrap(),
            PathBuf::from("C:/repo/.dev/plans/bar.prompt.md")
        );
    }

    #[test]
    fn plan_slug_from_path_strips_prompt_suffix() {
        assert_eq!(
            plan_slug_from_path(Path::new(".dev/plans/fix-foo.prompt.md")).as_deref(),
            Some("fix-foo")
        );
        assert_eq!(
            plan_slug_from_path(Path::new("C:/repo/.dev/plans/feat-bar.prompt.md")).as_deref(),
            Some("feat-bar")
        );
    }

    #[test]
    fn plan_slug_from_path_strips_plain_md_suffix_for_source_plan() {
        assert_eq!(
            plan_slug_from_path(Path::new(".dev/plans/fix-foo.md")).as_deref(),
            Some("fix-foo")
        );
    }

    #[test]
    fn plan_slug_from_path_none_for_dotfile_or_no_stem() {
        assert_eq!(plan_slug_from_path(Path::new(".dev/plans/.md")), None);
    }

    #[test]
    fn sanitize_plan_slug_passes_through_safe_characters() {
        assert_eq!(
            sanitize_plan_slug("fix-executor-log-scan-inprocess-mode"),
            "fix-executor-log-scan-inprocess-mode"
        );
    }

    #[test]
    fn sanitize_plan_slug_replaces_unsafe_characters_and_trims_dashes() {
        assert_eq!(sanitize_plan_slug("../../etc/passwd"), "..-..-etc-passwd");
        assert_eq!(sanitize_plan_slug("weird slug!"), "weird-slug");
    }

    #[test]
    fn sanitize_plan_slug_falls_back_when_fully_stripped() {
        assert_eq!(sanitize_plan_slug("///"), "unknown-plan");
        assert_eq!(sanitize_plan_slug(""), "unknown-plan");
    }

    #[test]
    fn sanitize_plan_slug_rejects_dot_only_traversal_components() {
        // A slug that reduces to "." or ".." must not survive sanitization — once
        // joined onto the log-dir path it would resolve to the current or parent
        // directory, escaping the intended `.dev/pipeline/<scope>/` confinement.
        assert_eq!(sanitize_plan_slug(".."), "unknown-plan");
        assert_eq!(sanitize_plan_slug("."), "unknown-plan");
        assert_eq!(sanitize_plan_slug("..."), "unknown-plan");
    }

    #[test]
    fn resolve_log_dir_override_scopes_under_plan_slug_for_prompt_or_source_plan() {
        let workdir = PathBuf::from("/repo");
        let prompt = Path::new(".dev/plans/fix-foo.prompt.md");
        let source_plan = Path::new(".dev/plans/fix-foo.md");
        let task = tid(1);
        let expected = PathBuf::from(format!("/repo/.dev/pipeline/fix-foo/{task}"));
        assert_eq!(
            resolve_log_dir_override(&workdir, Some(prompt), Some(&task)),
            Ok(Some(expected.clone()))
        );
        assert_eq!(
            resolve_log_dir_override(&workdir, Some(source_plan), Some(&task)),
            Ok(Some(expected))
        );
    }

    #[test]
    fn resolve_log_dir_override_none_for_raw_direct_dispatch() {
        let workdir = PathBuf::from("/repo");
        assert_eq!(resolve_log_dir_override(&workdir, None, None), Ok(None));
    }

    #[test]
    fn tp_04_resolve_log_dir_override_uses_scope_root_without_task() {
        let workdir = PathBuf::from("/repo");
        assert_eq!(
            resolve_log_dir_override(
                &workdir,
                Some(Path::new(".dev/plans/fix-foo.prompt.md")),
                None,
            ),
            Ok(Some(PathBuf::from("/repo/.dev/pipeline/fix-foo")))
        );
    }

    #[test]
    fn bounded_target_dir_keeps_pipeline_location_for_short_worktree() {
        let root = Path::new("/r");
        let source = Path::new(".dev/plans/fix-one.prompt.md");
        for (slot, name) in [
            (BoundedTargetSlot::Head, "cargo-target-head"),
            (BoundedTargetSlot::Base, "cargo-target-base"),
        ] {
            let path =
                bounded_cargo_target_dir(root, root, source, slot, Path::new("/tmp")).unwrap();
            assert_eq!(path, root.join(".dev/pipeline/fix-one").join(name));
        }
    }

    #[test]
    fn bounded_target_dir_moves_long_worktree_under_temp_per_worktree_and_slot() {
        let root = PathBuf::from("/").join("w".repeat(150));
        let source = Path::new(".dev/plans/fix-one.prompt.md");
        let temp = Path::new("/tmp");
        let head = BoundedTargetSlot::Head;
        let path = bounded_cargo_target_dir(&root, &root, source, head, temp).unwrap();
        assert!(path.starts_with(temp.join("gal-t")));
        assert_eq!(path.file_name().unwrap().len(), 16);
        assert!(path.as_os_str().len() <= BOUNDED_TARGET_PATH_LIMIT);
        assert_eq!(
            path,
            bounded_cargo_target_dir(&root, &root, source, head, temp).unwrap()
        );
        assert_ne!(
            path,
            bounded_cargo_target_dir(&root, &root, source, BoundedTargetSlot::Base, temp).unwrap()
        );
        let other_root = PathBuf::from("/").join("x".repeat(150));
        assert_ne!(
            path,
            bounded_cargo_target_dir(&other_root, &other_root, source, head, temp).unwrap()
        );
    }

    #[test]
    fn carry_compat_target_is_not_named_after_commit() {
        let root = Path::new("/r");
        let source = Path::new(".dev/plans/fix-one.prompt.md");
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let path = bounded_cargo_target_dir(
            root,
            root,
            source,
            BoundedTargetSlot::Head,
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(
            path,
            root.join(".dev/pipeline/fix-one").join("cargo-target-head")
        );
        assert!(!path.to_string_lossy().contains(commit));
    }

    #[test]
    fn carry_compat_target_moves_long_root_under_temp_gal_t() {
        let root = PathBuf::from("/").join("w".repeat(BOUNDED_TARGET_PATH_LIMIT + 10));
        let source = Path::new(".dev/plans/fix-one.prompt.md");
        let temp = Path::new("/tmp");
        let path =
            bounded_cargo_target_dir(&root, &root, source, BoundedTargetSlot::Head, temp).unwrap();
        assert!(path.starts_with(temp.join("gal-t")));
        assert_eq!(path.file_name().unwrap().len(), 16);
    }

    #[test]
    fn bounded_target_dir_is_reused_by_a_second_commit() {
        // The tested commit is not an input, so every commit of one worktree
        // builds in the same target and Cargo rebuilds only changed crates.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("w".repeat(150));
        let source = root.join(".dev/plans/fix-one.prompt.md");
        let first =
            bounded_cargo_target_dir(&root, &root, &source, BoundedTargetSlot::Head, temp.path())
                .unwrap();
        let first_lock = lock_regression_target(&first).unwrap();
        std::fs::write(first.join("artifact"), b"first commit build").unwrap();
        drop(first_lock);
        let second =
            bounded_cargo_target_dir(&root, &root, &source, BoundedTargetSlot::Head, temp.path())
                .unwrap();
        assert_eq!(first, second);
        let _second_lock = lock_regression_target(&second).unwrap();
        assert_eq!(
            std::fs::read(second.join("artifact")).unwrap(),
            b"first commit build"
        );
    }

    #[test]
    fn regression_target_lock_serializes_concurrent_runs() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let inside = std::sync::atomic::AtomicUsize::new(0);
        let overlaps = std::sync::atomic::AtomicUsize::new(0);
        let entries = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..5 {
                        let lock = lock_regression_target(&target).unwrap();
                        if inside.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 0 {
                            overlaps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        entries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        inside.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        drop(lock);
                    }
                });
            }
        });
        assert_eq!(entries.load(std::sync::atomic::Ordering::SeqCst), 20);
        assert_eq!(overlaps.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    const LOCK_HOLDER_TARGET: &str = "GAL_TEST_REGRESSION_LOCK_TARGET";

    /// Child-process helper for the live and dead holder test. It does
    /// nothing unless the parent test sets the target variable.
    #[test]
    fn regression_target_lock_child_holder() {
        let Some(target) = std::env::var_os(LOCK_HOLDER_TARGET) else {
            return;
        };
        let target = PathBuf::from(target);
        let _lock = lock_regression_target(&target).unwrap();
        std::fs::write(target.join("holder.ready"), b"ready").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[test]
    fn regression_target_lock_blocks_live_holder_and_recovers_dead_holder() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "regression_target_lock_child_holder",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(LOCK_HOLDER_TARGET, &target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ready = target.join("holder.ready");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !ready.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "holder never took the lock"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // A live holder blocks: the contender gets no lock and does not
        // delete the holder's lock file.
        assert!(try_lock_regression_target(&target).unwrap().is_none());
        assert!(target.join(REGRESSION_TARGET_LOCK).is_file());
        // A queued contender waits until the holder is gone.
        let waiter = {
            let target = target.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let lock = lock_regression_target(&target).unwrap();
                (started.elapsed(), lock)
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !waiter.is_finished(),
            "contender must queue behind a live holder"
        );
        child.kill().unwrap();
        child.wait().unwrap();
        let (waited, lock) = waiter.join().unwrap();
        assert!(waited >= std::time::Duration::from_millis(300));
        drop(lock);
        // The dead holder left its lock file behind. It is stale, not owned.
        assert!(target.join(REGRESSION_TARGET_LOCK).is_file());
        assert!(try_lock_regression_target(&target).unwrap().is_some());
    }

    #[test]
    fn tracked_receipt_path_normalization() {
        let cwd = std::env::current_dir()
            .unwrap()
            .join("receipt-guard-fixture");
        for raw in [
            ".dev/plans/x.md",
            "other/../.dev/plans/x.md",
            "other/.dev/plans/x.md",
        ] {
            assert_eq!(reject_tracked_receipt_path(raw, &cwd).unwrap_err(), format!("--receipt rejected: {raw} is inside a tracked .dev/plans/ directory. Omit --receipt to write the receipt under .dev/pipeline/."));
        }
        for raw in [
            ".dev/pipeline/s/x.md",
            "plans/x.md",
            ".devx/plans/x.md",
            ".dev/plansx/x.md",
            ".dev/plans/../pipeline/x.md",
        ] {
            assert!(reject_tracked_receipt_path(raw, &cwd).is_ok(), "{raw}");
        }
        let inside = cwd.join(".dev/plans/subdir");
        assert!(reject_tracked_receipt_path("../x.md", &inside).is_err());
        assert!(
            reject_tracked_receipt_path(&cwd.join(".dev/plans/x.md").to_string_lossy(), &cwd)
                .is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    fn tracked_receipt_path_windows_drive_and_case() {
        let cwd = Path::new(r"C:\work\sub");
        for raw in [r"C:dir\x.md", "C:", r"D:dir\x.md"] {
            assert_eq!(reject_tracked_receipt_path(raw, cwd).unwrap_err(), format!("--receipt rejected: {raw} is drive-relative. Use an absolute path or a path without a drive prefix."));
        }
        for raw in [r"C:\dir\x.md", r"\dir\x.md"] {
            assert!(reject_tracked_receipt_path(raw, cwd).is_ok());
        }
        for raw in [r"..\.DEV\Plans\x.md", r"\.DEV\Plans\x.md"] {
            assert_eq!(reject_tracked_receipt_path(raw, cwd).unwrap_err(), format!("--receipt rejected: {raw} is inside a tracked .dev/plans/ directory. Omit --receipt to write the receipt under .dev/pipeline/."));
        }
    }

    #[test]
    fn resolve_receipt_path_scopes_plan_inputs_and_preserves_raw_fallback() {
        let receipt = "task-test.receipt.md";
        assert_eq!(
            resolve_receipt_path(
                Some(Path::new(".dev/plans/fix-one.prompt.md")),
                None,
                receipt
            )
            .unwrap(),
            PathBuf::from(".dev/pipeline/fix-one").join(receipt)
        );
        assert_eq!(
            resolve_receipt_path(Some(Path::new(".dev/plans/fix-two.md")), None, receipt).unwrap(),
            PathBuf::from(".dev/pipeline/fix-two").join(receipt)
        );
        assert_eq!(
            resolve_receipt_path(Some(Path::new(".dev/plans/fix-one.md")), None, receipt).unwrap(),
            resolve_receipt_path(
                Some(Path::new(".dev/plans/fix-one.prompt.md")),
                None,
                receipt
            )
            .unwrap()
        );
        assert_eq!(
            resolve_receipt_path(Some(Path::new(".dev/plans/....md")), None, receipt).unwrap(),
            PathBuf::from(".dev/pipeline/unknown-plan").join(receipt)
        );
        assert_eq!(
            resolve_receipt_path(None, None, receipt).unwrap_err(),
            "a raw receipt path is built only by effective_receipt_path"
        );
    }

    #[test]
    fn resolve_receipt_path_scopes_task_and_rejects_invalid_components() {
        let path = resolve_receipt_path(
            Some(Path::new(".dev/plans/fix-one.en.md")),
            Some("worker-01"),
            "check.receipt.md",
        )
        .unwrap();
        assert_eq!(
            path,
            PathBuf::from(".dev/pipeline/fix-one.en/worker-01/check.receipt.md")
        );
        for task in ["", ".", "..", "T/01", "T 01"] {
            assert!(resolve_receipt_path(
                Some(Path::new(".dev/plans/fix-one.md")),
                Some(task),
                "check.receipt.md"
            )
            .is_err());
        }
    }

    #[test]
    fn tp_03_receipt_layout_plan_task_and_research_scopes() {
        let plan_receipt = resolve_receipt_path(
            Some(Path::new(".dev/plans/test-plan.prompt.md")),
            None,
            "planning-check.receipt.md",
        )
        .unwrap();
        assert_eq!(
            plan_receipt,
            PathBuf::from(".dev/pipeline/test-plan/planning-check.receipt.md")
        );

        let task = tid(3);
        let task_receipt = resolve_receipt_path(
            Some(Path::new(".dev/plans/test-plan.prompt.md")),
            Some(&task),
            format!("{task}-implement.receipt.md"),
        )
        .unwrap();
        assert_eq!(
            task_receipt,
            PathBuf::from(format!(
                ".dev/pipeline/test-plan/{task}/{task}-implement.receipt.md"
            ))
        );

        let research_receipt = resolve_receipt_path(
            Some(Path::new(".dev/research/test-plan.md")),
            Some("worker-2"),
            "investigate-2.receipt.md",
        )
        .unwrap();
        assert_eq!(
            research_receipt,
            PathBuf::from(".dev/pipeline/test-plan/worker-2/investigate-2.receipt.md")
        );
    }

    #[test]
    fn resolve_scope_rejects_hidden_and_eight_digit_scopes() {
        assert!(resolve_scope(Path::new(".dev/plans/.hidden.md"))
            .unwrap_err()
            .contains(".hidden"));
        assert!(resolve_scope(Path::new(".dev/plans/12345678.md"))
            .unwrap_err()
            .contains("12345678"));
        assert_eq!(
            resolve_scope(Path::new(".dev/plans/example.en.md")).unwrap(),
            "example.en"
        );
    }

    #[test]
    fn research_scope_resolves_receipt_and_log_directories() {
        // Shared process-global env guard (HOME/USERPROFILE) — same pattern as
        // `all_higher_tier_miss_falls_back_to_embedded_exactly_once`.
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        let home = tempfile::TempDir::new().unwrap();
        let config_dir = home.path().join(".gal").join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        // A minimal routing table: TESTER → a name no test machine has on PATH, so
        // `is_available` returns `false` fast (no real subprocess spawn, no hang) —
        // the executor-log directory is created (`write_started_marker`) before that
        // availability check runs.
        std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-test-first-fixture-no-such-binary"}}}}"#,
        )
        .unwrap();

        #[cfg(windows)]
        let prev = std::env::var_os("USERPROFILE");
        #[cfg(not(windows))]
        let prev = std::env::var_os("HOME");
        #[cfg(windows)]
        std::env::set_var("USERPROFILE", home.path());
        #[cfg(not(windows))]
        std::env::set_var("HOME", home.path());

        let workdir = tempfile::TempDir::new().unwrap();
        let research_dir = workdir.path().join(".dev").join("research");
        std::fs::create_dir_all(&research_dir).unwrap();
        let research_source = research_dir.join("find-flaky-tests.md");
        std::fs::write(
            &research_source,
            "## Task Goal\n\n- [ ] STUB-02 — placeholder\n",
        )
        .unwrap();

        let args = vec![
            "pipeline".to_string(),
            research_source.to_str().unwrap().to_string(),
            "--phase".to_string(),
            "test".to_string(),
            "--task".to_string(),
            "STUB-02".to_string(),
            "--workdir".to_string(),
            workdir.path().to_str().unwrap().to_string(),
        ];
        let _exit = cmd_pipeline(&args);

        #[cfg(windows)]
        match prev {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        #[cfg(not(windows))]
        match prev {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }

        let scoped_log_dir = workdir
            .path()
            .join(".dev")
            .join("pipeline")
            .join("find-flaky-tests")
            .join("STUB-02");
        assert!(
            scoped_log_dir.is_dir(),
            "research scope resolves receipt and log directories: expected scoped \
             executor-log dir '{}' to exist after dispatching a `.dev/research/` \
             source, found only: {:?}",
            scoped_log_dir.display(),
            std::fs::read_dir(workdir.path().join(".dev").join("pipeline"))
                .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
                .unwrap_or_else(|_| Vec::<PathBuf>::new())
        );
    }

    #[test]
    fn tp_06_raw_dispatch_receipt_and_log_dir_share_date_root() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        let home = tempfile::TempDir::new().unwrap();
        let config_dir = home.path().join(".gal").join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-test-first-fixture-no-such-binary"}}}}"#,
        )
        .unwrap();

        #[cfg(windows)]
        let prev = std::env::var_os("USERPROFILE");
        #[cfg(not(windows))]
        let prev = std::env::var_os("HOME");
        #[cfg(windows)]
        std::env::set_var("USERPROFILE", home.path());
        #[cfg(not(windows))]
        std::env::set_var("HOME", home.path());

        let workdir = tempfile::TempDir::new().unwrap();
        let specs_dir = workdir.path().join(".dev").join("task-specs");
        std::fs::create_dir_all(&specs_dir).unwrap();
        let task = tid(6);
        let spec_file = specs_dir.join(format!("{task}-test.md"));
        let date = gal_foundation::time::utc_date_compact();
        let receipt_file = workdir
            .path()
            .join(".dev")
            .join("pipeline")
            .join(&date)
            .join("test-direct")
            .join(format!("{task}-test.receipt.md"));

        std::fs::write(
            &spec_file,
            format!(
                "## Task Goal\n\n- [ ] {task} — raw dispatch test\n\n## Write-Back Instruction\n\nWrite to {}\n",
                receipt_file.display()
            ),
        )
        .unwrap();

        let args = vec![
            "pipeline".to_string(),
            spec_file.to_str().unwrap().to_string(),
            "--phase".to_string(),
            "test".to_string(),
            "--task".to_string(),
            task.clone(),
            "--workdir".to_string(),
            workdir.path().to_str().unwrap().to_string(),
        ];
        let _exit = cmd_pipeline(&args);

        #[cfg(windows)]
        match prev {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        #[cfg(not(windows))]
        match prev {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }

        let expected_raw_dir = workdir
            .path()
            .join(".dev")
            .join("pipeline")
            .join(&date)
            .join("test-direct");

        assert!(
            expected_raw_dir.is_dir(),
            "raw dispatch creates log dir under date root: expected '{}' to exist, found: {:?}",
            expected_raw_dir.display(),
            std::fs::read_dir(workdir.path().join(".dev").join("pipeline"))
                .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
                .unwrap_or_else(|_| Vec::<PathBuf>::new())
        );

        let raw_receipt = effective_receipt_path("test", &task, None, None, &date).unwrap();
        assert_eq!(
            raw_receipt,
            Some(format!(
                ".dev/pipeline/{date}/test-direct/{task}-test.receipt.md"
            ))
        );

        assert_eq!(
            resolve_receipt_path(None, None, format!("{task}-test.receipt.md")).unwrap_err(),
            "a raw receipt path is built only by effective_receipt_path"
        );

        log_semantic_failure(
            workdir.path(),
            &task,
            "test",
            "tester",
            "test-semantic-failure",
            None,
        );

        let loop_log_file = workdir
            .path()
            .join(".dev")
            .join("pipeline")
            .join(&date)
            .join("loop-log.ndjson");
        assert!(
            loop_log_file.is_file(),
            "loop-log should be written under date root: expected '{}' to exist",
            loop_log_file.display()
        );
        let loop_log_content = std::fs::read_to_string(&loop_log_file).unwrap();
        assert!(loop_log_content.contains(&task));
    }

    #[test]
    fn build_spec_from_prompt_plan_slug_round_trip_matches_prompt_stem() {
        let prompt_path = Path::new(".dev/plans/fix-executor-log-scan-inprocess-mode.prompt.md");
        let source_plan_path = Path::new(".dev/plans/fix-executor-log-scan-inprocess-mode.md");
        let slug_from_prompt = plan_slug_from_path(prompt_path).unwrap();
        let slug_from_source = plan_slug_from_path(source_plan_path).unwrap();
        assert_eq!(slug_from_prompt, slug_from_source);
        assert_eq!(
            sanitize_plan_slug(&slug_from_prompt),
            "fix-executor-log-scan-inprocess-mode"
        );
    }

    #[test]
    fn resolve_pipeline_input_classifies_by_location_and_suffix() {
        assert_eq!(
            resolve_pipeline_input(Path::new("a.prompt.md")),
            PipelineInput::Prompt
        );
        assert_eq!(
            resolve_pipeline_input(Path::new(".dev/plans/x.prompt.md")),
            PipelineInput::Prompt
        );
        assert_eq!(
            resolve_pipeline_input(Path::new(".dev/plans/foo.md")),
            PipelineInput::SourcePlan
        );
        assert_eq!(
            resolve_pipeline_input(Path::new(".dev\\plans\\foo.md")),
            PipelineInput::SourcePlan
        );
        // Materialized spec → RawSpec (fed as-is, back-compat).
        assert_eq!(
            resolve_pipeline_input(Path::new(".dev/generated/task-specs/T-NN-implement.md")),
            PipelineInput::RawSpec
        );
        assert_eq!(
            resolve_pipeline_input(Path::new(".dev/plans/foo.en.md")),
            PipelineInput::SourcePlan
        );
        assert_eq!(
            resolve_pipeline_input(Path::new(".dev/plans/foo.equiv.md")),
            PipelineInput::SourcePlan
        );
        assert_eq!(
            resolve_pipeline_input(Path::new(".dev/research/x.md")),
            PipelineInput::RawSpec
        );
    }

    #[test]
    fn extract_agent_contract_ref_parses_backtick_path() {
        let spec = "## Agent Contract\n\nFollow the instructions in: `plugins/gal-core/agents/golem-auditor.agent.md`\n\n## Next\n";
        assert_eq!(
            extract_agent_contract_ref(spec).as_deref(),
            Some("plugins/gal-core/agents/golem-auditor.agent.md")
        );
        assert!(extract_agent_contract_ref("## Goal\n\ndo the thing\n").is_none());
    }

    #[test]
    fn verify_agent_contract_fails_on_missing_passes_on_readable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec_missing =
            "## Agent Contract\n\nFollow the instructions in: `agents/does-not-exist.md`\n";
        assert!(verify_agent_contract(spec_missing, tmp.path()).is_err());

        let rel = "agents/golem-auditor.agent.md";
        let contract = tmp.path().join(rel);
        std::fs::create_dir_all(contract.parent().unwrap()).unwrap();
        std::fs::write(&contract, "be a good auditor").unwrap();
        let spec_ok = format!("## Agent Contract\n\nFollow the instructions in: `{rel}`\n");
        assert!(verify_agent_contract(&spec_ok, tmp.path()).is_ok());

        assert!(verify_agent_contract("## Goal\n\nx\n", tmp.path()).is_ok());
    }

    /// Cross-module visibility — prove pub(crate) exposes the 3 shared primitives
    /// from finalize_check to sibling command modules (compile + call test).
    #[test]
    fn finalize_check_primitives_are_pub_crate_visible() {
        let _ = crate::commands::finalize_check::commit_note_hash("not a task line");
        let _ = crate::commands::finalize_check::checked_task_ids("empty fixture");
        let _ = crate::commands::finalize_check::check_three_surface(
            std::path::Path::new("not-a-prompt.txt"),
            "",
            std::path::Path::new("."),
        );
    }

    fn write_source_root(dir: &Path, phase: &str, body: &str) {
        for sub in ["skills", "agents", "commands"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let rel = pipeline::task_spec::agent_contract_rel(phase);
        let file = Path::new(rel).file_name().unwrap();
        std::fs::write(dir.join("agents").join(file), body).unwrap();
    }

    fn cand(tier: &'static str, root: Option<&Path>) -> ContractCandidate {
        ContractCandidate {
            tier,
            root: root.map(|p| p.to_path_buf()),
        }
    }

    #[test]
    fn resolve_contract_reads_first_available_tier_bytes_exactly() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("root");
        let body = "# Golem Implementer\n\nExact bytes, do not truncate.\n";
        write_source_root(&root, "implement", body);
        let cands = vec![cand("workdir", Some(&root))];
        let got = resolve_contract_from_candidates(&cands, "implement").unwrap();
        assert_eq!(got.source, "workdir");
        assert_eq!(got.body, body, "contract bytes must be read verbatim");
        assert_eq!(
            got.path,
            root.join("agents").join("golem-implementer.agent.md")
        );
    }

    #[test]
    fn resolve_contract_precedence_workdir_over_all_lower_tiers() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (w, a, e, b) = ("w", "a", "e", "b");
        for (name, marker) in [("w", w), ("a", a), ("e", e), ("b", b)] {
            write_source_root(&tmp.path().join(name), "implement", marker);
        }
        let cands = vec![
            cand("workdir", Some(&tmp.path().join("w"))),
            cand("ancestor", Some(&tmp.path().join("a"))),
            cand("exe-side", Some(&tmp.path().join("e"))),
            cand("embedded", Some(&tmp.path().join("b"))),
        ];
        let got = resolve_contract_from_candidates(&cands, "implement").unwrap();
        assert_eq!(got.source, "workdir");
        assert_eq!(got.body, w);
    }

    #[test]
    fn resolve_contract_precedence_ancestor_then_exe_then_embedded() {
        let tmp = tempfile::TempDir::new().unwrap();
        for name in ["a", "e", "b"] {
            write_source_root(&tmp.path().join(name), "implement", name);
        }
        let cands = vec![
            cand("workdir", None),
            cand("ancestor", Some(&tmp.path().join("a"))),
            cand("exe-side", Some(&tmp.path().join("e"))),
            cand("embedded", Some(&tmp.path().join("b"))),
        ];
        assert_eq!(
            resolve_contract_from_candidates(&cands, "implement")
                .unwrap()
                .source,
            "ancestor"
        );
        let cands = vec![
            cand("workdir", None),
            cand("ancestor", None),
            cand("exe-side", Some(&tmp.path().join("e"))),
            cand("embedded", Some(&tmp.path().join("b"))),
        ];
        assert_eq!(
            resolve_contract_from_candidates(&cands, "implement")
                .unwrap()
                .source,
            "exe-side"
        );
    }

    #[test]
    fn resolve_contract_corrupt_winning_root_never_falls_through() {
        let tmp = tempfile::TempDir::new().unwrap();
        let bad = tmp.path().join("bad");
        for sub in ["skills", "agents", "commands"] {
            std::fs::create_dir_all(bad.join(sub)).unwrap();
        }
        let good = tmp.path().join("good");
        write_source_root(&good, "implement", "GOOD BODY");
        let cands = vec![cand("workdir", Some(&bad)), cand("embedded", Some(&good))];
        match resolve_contract_from_candidates(&cands, "implement") {
            Err(ContractResolveError::Corrupt { tier, .. }) => assert_eq!(tier, "workdir"),
            other => panic!("expected Corrupt on the winning root, got {other:?}"),
        }
    }

    #[test]
    fn resolve_contract_all_unavailable_lists_four_tiers_and_both_recoveries() {
        let cands = vec![
            cand("workdir", None),
            cand("ancestor", None),
            cand("exe-side", None),
            cand("embedded", None),
        ];
        let err = resolve_contract_from_candidates(&cands, "implement").unwrap_err();
        assert!(matches!(err, ContractResolveError::AllMiss { .. }));
        let msg = err.message();
        for tier in ["workdir", "ancestor", "exe-side", "embedded"] {
            assert!(
                msg.contains(tier),
                "all-miss must list tier `{tier}`: {msg}"
            );
        }
        assert!(
            msg.contains("reinstall"),
            "must name the reinstall route: {msg}"
        );
        assert!(
            msg.contains("checkout"),
            "must name the checkout route: {msg}"
        );
    }

    #[test]
    fn materialization_failure_message_keeps_path_and_cause() {
        let error = ContractResolveError::Materialization {
            path: PathBuf::from("C:/test/.gal"),
            cause: "create embedded source staging directory 'C:/test/.gal/embedded-src.staging-1': access denied".into(),
        };
        let message = error.message();
        assert!(message.contains("embedded agent-contract source materialization failed"));
        assert!(message.contains("C:/test/.gal"));
        assert!(message.contains("embedded-src.staging-1"));
        assert!(message.contains("access denied"));
    }

    #[test]
    fn resolve_contract_phase_selects_the_right_contract_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("root");
        write_source_root(&root, "audit", "AUDITOR BODY");
        let got =
            resolve_contract_from_candidates(&[cand("workdir", Some(&root))], "audit").unwrap();
        assert!(got.path.ends_with("golem-auditor.agent.md"));
        assert_eq!(got.body, "AUDITOR BODY");
    }

    #[test]
    fn build_candidates_classifies_flat_workdir_root() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_source_root(tmp.path(), "implement", "X");
        let fake_exe = tmp.path().join("nonexistent-gal.exe");
        let cands = build_contract_candidates(tmp.path(), &fake_exe);
        assert_eq!(cands[0].tier, "workdir");
        let want = std::fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(cands[0].root.as_ref().unwrap(), &want);
        assert!(
            cands[1].root.is_none(),
            "ancestor slot empty when workdir wins"
        );
    }

    #[test]
    fn build_candidates_classifies_plugins_gal_core_as_workdir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let gal_core = tmp.path().join("plugins").join("gal-core");
        write_source_root(&gal_core, "implement", "X");
        let fake_exe = tmp.path().join("nonexistent-gal.exe");
        let cands = build_contract_candidates(tmp.path(), &fake_exe);
        assert_eq!(cands[0].tier, "workdir");
        let want = std::fs::canonicalize(&gal_core).unwrap();
        assert_eq!(cands[0].root.as_ref().unwrap(), &want);
    }

    #[test]
    fn build_candidates_classifies_ancestor_root() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_source_root(tmp.path(), "implement", "X");
        let sub = tmp.path().join("workdir-sub");
        std::fs::create_dir_all(&sub).unwrap();
        let fake_exe = tmp.path().join("nonexistent-gal.exe");
        let cands = build_contract_candidates(&sub, &fake_exe);
        assert!(cands[0].root.is_none(), "workdir slot empty");
        assert_eq!(cands[1].tier, "ancestor");
        let want = std::fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(cands[1].root.as_ref().unwrap(), &want);
    }

    #[test]
    fn build_candidates_canonicalizes_relative_workdir_segments() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_source_root(tmp.path(), "implement", "X");
        let sub = tmp.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let noncanon = sub.join("..");
        let fake_exe = tmp.path().join("nonexistent-gal.exe");
        let cands = build_contract_candidates(&noncanon, &fake_exe);
        assert_eq!(cands[0].tier, "workdir");
        let want = std::fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(
            cands[0].root.as_ref().unwrap(),
            &want,
            "`..` segment must canonicalize before resolution"
        );
    }

    #[test]
    fn build_contract_candidates_excludes_embedded_tier() {
        let tmp = tempfile::TempDir::new().unwrap();
        let fake_exe = tmp.path().join("nonexistent-gal.exe");
        let cands = build_contract_candidates(tmp.path(), &fake_exe);
        assert_eq!(cands.len(), 3, "expected exactly workdir/ancestor/exe-side");
        assert!(
            cands.iter().all(|c| c.tier != "embedded"),
            "embedded tier must not be present in the eager candidate list"
        );
    }

    #[test]
    fn workdir_hit_never_reaches_embedded_fallback() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_source_root(tmp.path(), "implement", "X");
        let got = resolve_authoritative_contract(tmp.path(), "implement").unwrap();
        assert_eq!(got.source, "workdir");
    }

    #[test]
    fn all_higher_tier_miss_falls_back_to_embedded_exactly_once() {
        // Shared process-global env guard — serializes every env-mutating test
        // in this binary (matches the pattern in commands::refresh's tests).
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = tempfile::TempDir::new().unwrap();
        #[cfg(windows)]
        let prev = std::env::var_os("USERPROFILE");
        #[cfg(not(windows))]
        let prev = std::env::var_os("HOME");
        #[cfg(windows)]
        std::env::set_var("USERPROFILE", tmp.path());
        #[cfg(not(windows))]
        std::env::set_var("HOME", tmp.path());

        // Neither workdir nor ancestor resolves to anything real; exe-side
        // resolves against the real test-binary path, which also has no
        // sibling gal-core source tree under target/debug.
        let bogus_workdir = tmp.path().join("no-such-workdir");
        let result = resolve_authoritative_contract(&bogus_workdir, "implement");

        #[cfg(windows)]
        match prev {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        #[cfg(not(windows))]
        match prev {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }

        if gal_engine::embedded::is_populated() {
            let got = result.expect("embedded tier should resolve when populated");
            assert_eq!(got.source, "embedded");
        } else {
            let err = result.expect_err("expected AllMiss when embedded is also unavailable");
            let msg = err.message();
            assert!(
                msg.contains("embedded"),
                "AllMiss diagnostics must still list the embedded tier, got: {msg}"
            );
        }
    }

    #[test]
    fn partial_root_missing_agents_dir_is_not_recognized() {
        // A `plugins/gal-core` with skills/ + commands/ but NO agents/ must not be
        // recognized as a source root; resolution continues past it (fail-loud
        // fires only after a root is recognized). Pins the boundary from cli's side.
        let tmp = tempfile::TempDir::new().unwrap();
        let gal_core = tmp.path().join("plugins").join("gal-core");
        std::fs::create_dir_all(gal_core.join("skills")).unwrap();
        std::fs::create_dir_all(gal_core.join("commands")).unwrap();
        // deliberately no agents/
        let resolved = gal_engine::render::resolve_source_from_cwd(tmp.path());
        assert_ne!(
            resolved.as_deref(),
            Some(gal_core.as_path()),
            "a gal-core missing agents/ must not be selected as a source root"
        );
    }

    #[test]
    fn resolve_against_real_repo_returns_workdir_tier_with_exact_bytes() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let contract_file = repo_root
            .join("plugins")
            .join("gal-core")
            .join("agents")
            .join("golem-implementer.agent.md");
        assert!(
            contract_file.exists(),
            "plugins/gal-core must exist in the repo checkout at {}: this test reads the real implementer contract",
            contract_file.display()
        );
        let got = resolve_authoritative_contract(&repo_root, "implement").unwrap();
        assert_eq!(got.source, "workdir");
        let on_disk = std::fs::read_to_string(&contract_file).unwrap();
        assert_eq!(got.body, on_disk, "workdir tier must deliver exact bytes");
    }

    #[test]
    fn build_spec_inlines_contract_and_drops_control_node_reference() {
        // The generated spec is self-contained (transport-independent): the contract
        // bytes appear inline and no `Follow the instructions in:` control-node path
        // remains, so `extract_agent_contract_ref` is None and the same spec serves
        // local + SSH. Covers exact-inline-bytes + SSH parity at the wiring level.
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("x.prompt.md");
        std::fs::write(
            &prompt,
            format!(
                "## Tasks\n\n- [ ] {t} — Touch `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n",
                t = tid(1)
            ),
        )
        .unwrap();
        let body = "# Golem Implementer\n\nWhole contract inline.\n";
        let (spec, _task, _r, _affected, _authority) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            Some(&tid(1)),
            None,
            Some(body),
            false,
        )
        .unwrap();
        assert!(
            spec.contains("Whole contract inline."),
            "body must be inlined"
        );
        assert!(
            !spec.contains("Follow the instructions in:"),
            "no control-node contract path may remain in a generated spec"
        );
        assert!(
            extract_agent_contract_ref(&spec).is_none(),
            "self-contained spec has no external contract reference"
        );
        assert!(verify_agent_contract(&spec, tmp.path()).is_ok());
    }

    #[test]
    fn fix_mode_requires_implement_prompt_or_source_plan() {
        assert!(validate_fix_mode(true, "implement", PipelineInput::Prompt).is_ok());
        assert!(validate_fix_mode(true, "implement", PipelineInput::SourcePlan).is_ok());
        assert!(validate_fix_mode(true, "test", PipelineInput::Prompt).is_err());
        assert!(validate_fix_mode(true, "implement", PipelineInput::RawSpec).is_err());
        assert!(validate_fix_mode(false, "test", PipelineInput::RawSpec).is_ok());
    }

    #[test]
    fn fix_authority_fingerprint_uses_only_r4_fields() {
        let base = pipeline::task_spec::FixAuthorityInputs {
            task_id: tid(3),
            executor_phase: "implement".to_string(),
            handoff_heading: format!("#### Retry Handoff — {} / TEST", tid(3)),
            task_goal: "Repair the retry guard.".to_string(),
            affected_files: vec!["crates/cli/src/commands/dispatch.rs".to_string()],
            problem: "The retry replayed identical authority.".to_string(),
            next_human_step: "Hash only stable inputs.".to_string(),
            agent_contract: "contract bytes".to_string(),
        };
        let expected = stable_fix_authority_fingerprint(&base);
        for changed in [
            pipeline::task_spec::FixAuthorityInputs {
                task_goal: "A substantive task change.".to_string(),
                ..base.clone()
            },
            pipeline::task_spec::FixAuthorityInputs {
                problem: "A substantive handoff change.".to_string(),
                ..base.clone()
            },
            pipeline::task_spec::FixAuthorityInputs {
                agent_contract: "changed contract bytes".to_string(),
                ..base.clone()
            },
        ] {
            assert_ne!(expected, stable_fix_authority_fingerprint(&changed));
        }
    }

    #[test]
    fn fix_replay_fingerprint_persists_between_calls() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join(
            resolve_receipt_path(
                Some(Path::new(".dev/plans/fixture.prompt.md")),
                Some(&tid(3)),
                format!("{}-implement.sha256", tid(3)),
            )
            .unwrap(),
        );
        assert!(!persist_fix_fingerprint(&path, "authority-a").unwrap());
        assert!(path.is_file());
        assert!(persist_fix_fingerprint(&path, "authority-a").unwrap());
        assert!(!persist_fix_fingerprint(&path, "authority-b").unwrap());
    }

    #[test]
    fn tp05_replay_fingerprint_uses_the_plan_task_folder() {
        let task = tid(3);
        let path = resolve_receipt_path(
            Some(Path::new(".dev/plans/fixture.prompt.md")),
            Some(&task),
            format!("{task}-implement.sha256"),
        )
        .unwrap();

        assert_eq!(
            path,
            PathBuf::from(format!(
                ".dev/pipeline/fixture/{task}/{task}-implement.sha256"
            ))
        );
    }

    #[test]
    fn tp05_date_named_plan_rejects_replay_path_without_creating_state() {
        let task = tid(3);
        let path = resolve_receipt_path(
            Some(Path::new(".dev/plans/20260915.md")),
            Some(&task),
            format!("{task}-implement.sha256"),
        );

        assert!(path.is_err());
    }

    #[test]
    fn affected_file_fingerprint_ignores_writeback_and_detects_byte_changes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let affected = "crates/example.rs";
        let affected_path = tmp.path().join(affected);
        std::fs::create_dir_all(affected_path.parent().unwrap()).unwrap();
        std::fs::write(&affected_path, "before").unwrap();
        let paths = vec![affected.to_string()];
        let before = fingerprint_affected_files(tmp.path(), &paths);

        std::fs::create_dir_all(tmp.path().join(".dev/pipeline")).unwrap();
        std::fs::write(tmp.path().join("plan.prompt.md"), "write-back only").unwrap();
        std::fs::write(tmp.path().join(".dev/pipeline/receipt.md"), "pass").unwrap();
        assert_eq!(before, fingerprint_affected_files(tmp.path(), &paths));

        std::fs::write(&affected_path, "after").unwrap();
        let after = fingerprint_affected_files(tmp.path(), &paths);
        assert_ne!(before, after, "a real affected-file edit must be detected");

        std::fs::write(&affected_path, "dirty bytes changed again").unwrap();
        assert_ne!(after, fingerprint_affected_files(tmp.path(), &paths));
    }

    #[test]
    fn tp05_fix_round_guard_is_origin_aware() {
        let same = "fingerprint-a";
        let changed = "fingerprint-b";
        assert_eq!(
            fix_round_guard("IMPLEMENT", Some("completed"), same, same),
            FixRoundGuard::Pass
        );
        assert_eq!(
            fix_round_guard("IMPLEMENT", Some("completed"), same, changed),
            FixRoundGuard::BoundaryRepairTouchedScope
        );
        assert_eq!(
            fix_round_guard("TEST", Some("completed"), same, same),
            FixRoundGuard::FixRoundNoChange
        );
        assert_eq!(
            fix_round_guard("TEST", Some("completed"), same, changed),
            FixRoundGuard::Pass
        );
        assert_eq!(
            fix_round_guard("AUDIT", Some("completed"), same, same),
            FixRoundGuard::FixRoundNoChange
        );
        assert_eq!(
            fix_round_guard("IMPLEMENT", Some("failed"), same, changed),
            FixRoundGuard::Pass
        );
        assert_eq!(
            fix_round_guard("TEST", None, same, same),
            FixRoundGuard::Pass
        );
    }

    #[test]
    fn tp05_handoff_origin_is_read_from_heading_suffix() {
        let task = tid(4);
        assert_eq!(
            handoff_origin_phase(&format!("#### Retry Handoff — {task} / IMPLEMENT")),
            Some("IMPLEMENT")
        );
        assert_eq!(
            handoff_origin_phase(&format!("#### Retry Handoff — {task} / TEST")),
            Some("TEST")
        );
        assert_eq!(handoff_origin_phase("no suffix here"), None);
    }

    struct FixOperationFixture {
        _dir: tempfile::TempDir,
        workdir: PathBuf,
        source: PathBuf,
        task: String,
    }

    impl FixOperationFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let workdir = std::fs::canonicalize(dir.path()).unwrap();
            let git = |args: &[&str]| {
                assert!(std::process::Command::new("git")
                    .current_dir(&workdir)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success());
            };
            git(&["init", "-q"]);
            let source = workdir.join(".dev/plans/fixture.prompt.md");
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::write(&source, "prompt bytes\n").unwrap();
            std::fs::create_dir_all(workdir.join("src")).unwrap();
            std::fs::write(workdir.join("src/a.rs"), "before").unwrap();
            git(&["add", "."]);
            git(&[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "initial",
            ]);
            Self {
                _dir: dir,
                workdir,
                source,
                task: tid(6),
            }
        }

        fn binding(&self, fingerprint: &str) -> serde_json::Value {
            fix_operation_binding(
                &self.workdir,
                &self.source,
                &self.task,
                "fix",
                fingerprint,
                &["src/a.rs".to_string()],
            )
            .unwrap()
        }

        fn driver(&self) -> RegressionDriver {
            RegressionDriver::new(
                pipeline::coordinator::ActiveAttempt {
                    attempt_id: "driver".into(),
                    task_id: self.task.clone(),
                    phase: "fix".into(),
                    process_id: Some(std::process::id()),
                    process_birth: None,
                    dispatch_claimed: true,
                    route_binding: None,
                },
                7,
            )
        }

        fn operation_dir(&self, binding: &serde_json::Value) -> PathBuf {
            self.workdir
                .join(
                    resolve_receipt_path(Some(&self.source), Some(&self.task), "operations")
                        .unwrap(),
                )
                .join(operation_key(binding).unwrap())
        }

        fn attempts(&self, binding: &serde_json::Value) -> Vec<PathBuf> {
            let mut found: Vec<PathBuf> = std::fs::read_dir(self.operation_dir(binding))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.file_name().is_some_and(|name| name != "lineages"))
                .collect();
            found.sort();
            found
        }

        fn begin(&self, driver: &mut RegressionDriver, binding: &serde_json::Value) {
            driver
                .begin_fix_operation(
                    &self.workdir,
                    &self.source,
                    &self.task,
                    binding.clone(),
                    false,
                )
                .unwrap();
        }
    }

    fn fix_snapshot(directory: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn fix_binding_covers_authority_baseline_and_commit() {
        let fixture = FixOperationFixture::new();
        let base = fixture.binding("authority-a");
        assert_eq!(base, fixture.binding("authority-a"));
        assert_eq!(base["authority"]["kind"], "fix");
        assert_eq!(base["authority"]["fix_authority_sha256"], "authority-a");
        assert_ne!(
            operation_key(&base).unwrap(),
            operation_key(&fixture.binding("authority-b")).unwrap()
        );
        std::fs::write(fixture.workdir.join("src/a.rs"), "after").unwrap();
        let changed = fixture.binding("authority-a");
        assert_ne!(base["baseline_sha256"], changed["baseline_sha256"]);
        assert_eq!(base["commit"], changed["commit"]);
        assert_ne!(
            operation_key(&base).unwrap(),
            operation_key(&changed).unwrap()
        );
    }

    #[test]
    fn fix_stopped_before_the_provider_boundary_is_recorded_as_not_started() {
        let fixture = FixOperationFixture::new();
        let binding = fixture.binding("authority-a");
        let mut driver = fixture.driver();
        fixture.begin(&mut driver, &binding);
        driver.finish_fix_operation(false).unwrap();
        driver.close(8).unwrap();
        let attempt = fixture.attempts(&binding).remove(0);
        inspect_recovery_records(&attempt).unwrap();
        assert_eq!(
            classify_recovery_terminal(&attempt, false).unwrap(),
            pipeline::coordinator::RecoveryTerminalFact::NotStarted
        );
        let terminal =
            parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap())
                .unwrap();
        assert_eq!(terminal["driver_closure"]["provider_not_launched"], true);
        let claim =
            parse_operation_claim(&std::fs::read(attempt.join("claim.json")).unwrap()).unwrap();
        assert_eq!(claim["original_lineage_id"], claim["attempt_id"]);
        assert!(claim["predecessor_attempt_id"].is_null());
        assert_eq!(claim["driver_attempt"]["phase"], "fix");
        assert!(!attempt.join("started.json").exists());
        assert!(!attempt.join("stdout.out").exists());
    }

    #[test]
    fn fix_past_the_provider_boundary_never_proves_non_launch() {
        for (succeeded, host) in [(false, false), (true, false), (true, true), (false, true)] {
            let fixture = FixOperationFixture::new();
            let binding = fixture.binding("authority-a");
            let mut driver = fixture.driver();
            driver
                .begin_fix_operation(
                    &fixture.workdir,
                    &fixture.source,
                    &fixture.task,
                    binding.clone(),
                    host,
                )
                .unwrap();
            driver.mark_fix_boundary();
            driver.finish_fix_operation(succeeded).unwrap();
            driver.close(8).unwrap();
            let attempt = fixture.attempts(&binding).remove(0);
            let error = classify_recovery_terminal(&attempt, false).unwrap_err();
            assert!(error.contains("not trusted"), "{error}");
            let terminal =
                parse_operation_terminal(&std::fs::read(attempt.join("terminal.json")).unwrap())
                    .unwrap();
            assert_eq!(terminal["driver_closure"]["provider_not_launched"], false);
        }
    }

    #[test]
    fn fix_bare_death_and_unpublished_terminal_name_the_missing_fact() {
        let fixture = FixOperationFixture::new();
        let binding = fixture.binding("authority-a");
        let mut driver = fixture.driver();
        fixture.begin(&mut driver, &binding);
        let attempt = fixture.attempts(&binding).remove(0);
        let error = classify_recovery_terminal(&attempt, false).unwrap_err();
        assert!(error.contains("result.json unavailable"), "{error}");
        driver.finish_fix_operation(false).unwrap();
        let error = classify_recovery_terminal(&attempt, false).unwrap_err();
        assert!(error.contains("terminal.json unavailable"), "{error}");
        driver.close(8).unwrap();
        assert!(classify_recovery_terminal(&attempt, false).is_ok());
        let error = classify_recovery_terminal(&attempt, true).unwrap_err();
        assert!(error.contains("owner is live"), "{error}");
    }

    #[test]
    fn fix_old_fingerprint_without_operation_records_has_no_claim_to_recover() {
        let fixture = FixOperationFixture::new();
        let binding = fixture.binding("authority-a");
        let path = fixture.workdir.join(
            resolve_receipt_path(
                Some(&fixture.source),
                Some(&fixture.task),
                format!("{}-implement.sha256", fixture.task),
            )
            .unwrap(),
        );
        assert!(!persist_fix_fingerprint(&path, "authority-a").unwrap());
        assert!(fix_fingerprint_recorded(&path, "authority-a"));
        assert!(!fix_fingerprint_recorded(&path, "authority-b"));
        assert!(!fixture.operation_dir(&binding).exists());
        let error =
            inspect_recovery_records(&fixture.operation_dir(&binding).join("any")).unwrap_err();
        assert!(error.contains("claim.json unavailable"), "{error}");
    }

    #[test]
    fn fix_successor_continues_the_original_lineage_and_keeps_old_bytes() {
        let fixture = FixOperationFixture::new();
        let binding = fixture.binding("authority-a");
        let mut original = fixture.driver();
        fixture.begin(&mut original, &binding);
        original.finish_fix_operation(false).unwrap();
        original.close(8).unwrap();
        let predecessor = fixture.attempts(&binding).remove(0);
        let predecessor_id = predecessor
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let before = fix_snapshot(&predecessor);
        let key = operation_key(&binding).unwrap();
        let identity = RecoverySuccessor {
            operation_key: key.clone(),
            attempt_id: "successor".into(),
            original_lineage_id: predecessor_id.clone(),
            predecessor_attempt_id: predecessor_id.clone(),
        };

        let mut other_authority = fixture.driver();
        other_authority.fix_successor = Some(RecoverySuccessor {
            operation_key: operation_key(&fixture.binding("authority-b")).unwrap(),
            ..identity.clone()
        });
        let error = other_authority
            .begin_fix_operation(
                &fixture.workdir,
                &fixture.source,
                &fixture.task,
                binding.clone(),
                false,
            )
            .unwrap_err();
        assert!(error.contains("differs from the predecessor"), "{error}");
        assert_eq!(fixture.attempts(&binding).len(), 1);

        let mut successor = fixture.driver();
        successor.fix_successor = Some(identity.clone());
        fixture.begin(&mut successor, &binding);
        let claim = parse_operation_claim(
            &std::fs::read(fixture.operation_dir(&binding).join("successor/claim.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(claim["original_lineage_id"], predecessor_id.as_str());
        assert_eq!(claim["predecessor_attempt_id"], predecessor_id.as_str());
        assert_eq!(claim["attempt_id"], "successor");
        assert_eq!(fix_snapshot(&predecessor), before);

        let mut again = fixture.driver();
        again.fix_successor = Some(identity);
        assert!(again
            .begin_fix_operation(
                &fixture.workdir,
                &fixture.source,
                &fixture.task,
                binding.clone(),
                false
            )
            .is_err());
        assert_eq!(fix_snapshot(&predecessor), before);
    }

    #[test]
    fn fix_publication_gaps_leave_no_trusted_terminal() {
        for stage in ["fix claim saved", "fix result saved"] {
            let fixture = FixOperationFixture::new();
            let binding = fixture.binding("authority-a");
            let mut driver = fixture.driver();
            let (reached_tx, reached_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            release_tx.send(true).unwrap();
            RECOVERY_STAGE_CONTROL
                .with(|control| *control.borrow_mut() = Some((stage, reached_tx, release_rx)));
            let outcome = driver
                .begin_fix_operation(
                    &fixture.workdir,
                    &fixture.source,
                    &fixture.task,
                    binding.clone(),
                    false,
                )
                .and_then(|()| driver.finish_fix_operation(false));
            RECOVERY_STAGE_CONTROL.with(|control| *control.borrow_mut() = None);
            let error = outcome.unwrap_err();
            assert!(error.contains(stage), "{error}");
            assert_eq!(reached_rx.try_iter().last(), Some(stage));
            let attempt = fixture.attempts(&binding).remove(0);
            assert!(attempt.join("claim.json").is_file());
            assert!(!attempt.join("terminal.json").exists());
            assert!(classify_recovery_terminal(&attempt, false).is_err());
        }
    }

    #[test]
    fn executor_spec_parity_across_five_executors() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt = tmp.path().join("parity.prompt.md");
        std::fs::write(
            &prompt,
            format!(
                "## Tasks\n\n- [ ] {t} — Touch `crates/a.rs`.\n  - **Files**: `crates/a.rs`\n",
                t = tid(5)
            ),
        )
        .unwrap();
        let contract_body = "# Golem Implementer\n\nContract body for parity check.\n";
        let (spec_base, _task_id, _receipt, _affected, _authority) = build_spec_from_prompt(
            &prompt,
            tmp.path(),
            "implement",
            "test-attempt",
            Some(&tid(5)),
            None,
            Some(contract_body),
            false,
        )
        .unwrap();

        let executors = ["claude", "copilot", "gemini", "codex", "opencode"];
        for executor in executors {
            let spawn_cfg = dispatch::dispatch::SpawnConfig {
                workdir: tmp.path().to_path_buf(),
                task_id: tid(5),
                phase: "implement".to_string(),
                executor: executor.to_string(),
                executor_args: vec![],
                spec: spec_base.clone(),
                timeout_secs: 10,
                actual_model: "test-model".to_string(),
                log_dir: tmp.path().join(".dev/pipeline/plan-fixture"),
                receipt_path: None,
                contract_provenance: None,
            };
            assert_eq!(
                spawn_cfg.spec, spec_base,
                "Executor {executor} must receive the identical assembled task spec"
            );
        }
    }

    #[test]
    fn pipeline_phase_writeback_cases() {
        let tmp = tempfile::TempDir::new().unwrap();
        let prompt_path = tmp.path().join("test.prompt.md");
        let initial_prompt = format!(
            "# Plan\n\n## Tasks\n- [ ] {} — Goal\n\n## Test Results\n\n## Review Results\n",
            tid(1)
        );
        std::fs::write(&prompt_path, initial_prompt).unwrap();

        let audit_receipt_path = tmp.path().join(format!("{}-audit.receipt.md", tid(1)));
        let audit_receipt = format!(
            "### [{}] 2026-08-26\n\n**Date:** 2026-08-26\n**Findings:** 0 total\n\n<!-- AUDIT_REVIEW: CLEAR -->\n",
            tid(1)
        );
        std::fs::write(&audit_receipt_path, &audit_receipt).unwrap();

        let prompt_bytes = std::fs::read(&prompt_path).unwrap();
        let receipt_bytes = std::fs::read(&audit_receipt_path).unwrap();
        let rendered = pipeline::task_spec::render_phase_writeback(
            &prompt_bytes,
            &receipt_bytes,
            "audit",
            &tid(1),
        )
        .unwrap();
        std::fs::write(&prompt_path, &rendered).unwrap();

        let updated_prompt = std::fs::read_to_string(&prompt_path).unwrap();
        assert!(
            updated_prompt.contains(&format!("## Review Results\n\n### [{}] 2026-08-26", tid(1)))
        );
        assert!(updated_prompt.contains("<!-- AUDIT_REVIEW: CLEAR -->"));

        let test_receipt_path = tmp.path().join(format!("{}-test.receipt.md", tid(1)));
        let test_receipt = format!(
            "### [{}] 2026-08-26\n\nverdict: PASS\nevidence: test passed 1/1\n",
            tid(1)
        );
        std::fs::write(&test_receipt_path, &test_receipt).unwrap();

        let prompt_bytes = std::fs::read(&prompt_path).unwrap();
        let receipt_bytes = std::fs::read(&test_receipt_path).unwrap();
        let rendered = pipeline::task_spec::render_phase_writeback(
            &prompt_bytes,
            &receipt_bytes,
            "test",
            &tid(1),
        )
        .unwrap();
        std::fs::write(&prompt_path, &rendered).unwrap();

        let updated_prompt = std::fs::read_to_string(&prompt_path).unwrap();
        assert!(updated_prompt.contains(&format!("## Test Results\n\n### [{}] 2026-08-26", tid(1))));

        let retry_receipt = format!(
            "### [{}] 2026-08-27\n\nverdict: PASS\nevidence: retry test passed 2/2\n",
            tid(1)
        );
        let prompt_bytes = std::fs::read(&prompt_path).unwrap();
        let rendered = pipeline::task_spec::render_phase_writeback(
            &prompt_bytes,
            retry_receipt.as_bytes(),
            "test",
            &tid(1),
        )
        .unwrap();
        std::fs::write(&prompt_path, &rendered).unwrap();

        let updated_prompt = std::fs::read_to_string(&prompt_path).unwrap();
        assert!(updated_prompt.contains(&format!("### [{}] 2026-08-26", tid(1))));
        assert!(updated_prompt.contains(&format!("### [{}] 2026-08-27", tid(1))));

        assert!(!pipeline::task_spec::is_writeback_in_scope("implement"));

        let malformed_receipt = format!("### [{}] 2026-08-26\n\nverdict: PASS\n", tid(2));
        let prompt_bytes_before = std::fs::read(&prompt_path).unwrap();
        assert!(pipeline::task_spec::render_phase_writeback(
            &prompt_bytes_before,
            malformed_receipt.as_bytes(),
            "audit",
            &tid(1)
        )
        .is_err());
        let prompt_bytes_after = std::fs::read(&prompt_path).unwrap();
        assert_eq!(prompt_bytes_before, prompt_bytes_after);

        let missing_h2_prompt = "# Plan\n\n## Tasks\n";
        let missing_h2_path = tmp.path().join("missing_h2.prompt.md");
        std::fs::write(&missing_h2_path, missing_h2_prompt).unwrap();
        let prompt_bytes_before = std::fs::read(&missing_h2_path).unwrap();
        assert!(matches!(
            pipeline::task_spec::render_phase_writeback(
                &prompt_bytes_before,
                audit_receipt.as_bytes(),
                "audit",
                &tid(1)
            ),
            Err(pipeline::PipelineError::MissingSection(_))
        ));
        let prompt_bytes_after = std::fs::read(&missing_h2_path).unwrap();
        assert_eq!(prompt_bytes_before, prompt_bytes_after);

        let dup_h2_prompt = "# Plan\n\n## Review Results\n\n## Review Results\n";
        let dup_h2_path = tmp.path().join("dup_h2.prompt.md");
        std::fs::write(&dup_h2_path, dup_h2_prompt).unwrap();
        let prompt_bytes_before = std::fs::read(&dup_h2_path).unwrap();
        assert!(matches!(
            pipeline::task_spec::render_phase_writeback(
                &prompt_bytes_before,
                audit_receipt.as_bytes(),
                "audit",
                &tid(1)
            ),
            Err(pipeline::PipelineError::DuplicateSection(_))
        ));
        let prompt_bytes_after = std::fs::read(&dup_h2_path).unwrap();
        assert_eq!(prompt_bytes_before, prompt_bytes_after);

        let test_log_dir = tmp
            .path()
            .join(".dev/pipeline")
            .join(gal_foundation::time::utc_date_compact());
        log_semantic_failure(
            tmp.path(),
            &tid(1),
            "audit",
            "auditor",
            "receipt-read-failure simulation",
            None,
        );
        assert!(test_log_dir.exists());
        let entries: Vec<_> = std::fs::read_dir(&test_log_dir).unwrap().collect();
        assert!(!entries.is_empty());
        let log_file_path = entries[0].as_ref().unwrap().path();
        assert_eq!(
            log_file_path.file_name().and_then(|s| s.to_str()),
            Some("loop-log.ndjson")
        );
        let log_content = std::fs::read_to_string(&log_file_path).unwrap();
        assert!(log_content
            .contains("phase-writeback semantic failure: receipt-read-failure simulation"));
        assert!(log_content.contains(&tid(1)));
    }

    #[test]
    fn gal_pipeline_rejects_investigate_naming_gal_research() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workdir = tmp.path();
        // A minimal RawSpec task-spec file (no `## Agent Contract` reference, so
        // `verify_agent_contract` is a no-op and does not mask the phase check).
        let spec_path = workdir.join(".dev/generated/task-specs/STUB-01-investigate.md");
        std::fs::create_dir_all(spec_path.parent().unwrap()).unwrap();
        std::fs::write(&spec_path, "## Task Goal\n\n- [ ] STUB-01 — placeholder\n").unwrap();

        let args = vec![
            "pipeline".to_string(),
            spec_path.to_str().unwrap().to_string(),
            "--phase".to_string(),
            "investigate".to_string(),
            "--task".to_string(),
            "STUB-01".to_string(),
        ];
        let exit = cmd_pipeline(&args);

        assert_eq!(
            exit,
            ExitCode::Usage,
            "gal pipeline rejects investigate naming gal research"
        );
    }

    #[test]
    fn compatibility_pipeline_contract_generated_dispatch_argv_round_trips_parser() {
        let task = tid(7);
        let receipt = format!("C:/workspace/.dev/pipeline/plan/{task}/{task}-test.receipt.md");
        let args = vec![
            "--phase".to_string(),
            "test".to_string(),
            "--task".to_string(),
            task.clone(),
            "--workdir".to_string(),
            "C:/workspace".to_string(),
            "--receipt".to_string(),
            receipt.clone(),
        ];
        let parsed = dispatch::cli::parse_args(&args)
            .expect("cmd_pipeline generated argv must be accepted by the real parser");
        assert_eq!(parsed.phase.as_str(), "test");
        assert_eq!(parsed.task, task);
        assert_eq!(parsed.workdir, PathBuf::from("C:/workspace"));
        assert_eq!(parsed.receipt_path.as_deref(), Some(Path::new(&receipt)));
    }

    #[test]
    fn compatibility_pipeline_contract_rejects_from_before_dispatch_and_keeps_defaults() {
        assert_eq!(validate_pipeline_phase("implement"), Ok(()));
        assert_eq!(validate_pipeline_phase("test"), Ok(()));
        assert_eq!(validate_pipeline_phase("audit"), Ok(()));

        let sandbox = tempfile::TempDir::new().unwrap();
        let spec = sandbox.path().join("task.md");
        std::fs::write(&spec, "## Task Goal\n\nFixture.\n").unwrap();
        let exit = cmd_pipeline(&[
            "pipeline".into(),
            spec.display().to_string(),
            "from".into(),
            tid(7),
        ]);
        assert_eq!(
            exit,
            ExitCode::Usage,
            "stale continuation must fail at argument parsing"
        );
        assert!(
            !sandbox.path().join(".dev/pipeline").exists(),
            "rejected continuation must not start a dispatch or create its log scope"
        );
    }

    #[test]
    fn compatibility_pipeline_contract_missing_audit_blocks_pass_without_optional_phases() {
        let phases = crate::commands::converge_check::dispatch_phases_for(
            Path::new("fixture.prompt.md"),
            "",
            &tid(7),
        );
        assert_eq!(phases, ["implement", "test", "audit"]);
        assert!(!phases
            .iter()
            .any(|phase| matches!(*phase, "human" | "live")));
        let (_dir, prompt, text, task) = uad_repo(true);
        assert_eq!(
            crate::commands::converge_check::dispatch_phases_for(&prompt, &text, &task),
            ["implement", "test"]
        );

        let audit = crate::commands::converge_check::classify_phase(&[], true, false);
        assert!(matches!(
            audit,
            crate::commands::converge_check::PhaseVerdict::Outcome(
                crate::commands::converge_check::PhaseOutcome::InConversation
            )
        ));
        assert!(
            !matches!(
                audit,
                crate::commands::converge_check::PhaseVerdict::Outcome(
                    crate::commands::converge_check::PhaseOutcome::DispatchOffload
                        | crate::commands::converge_check::PhaseOutcome::RecoveredInConversation
                )
            ),
            "missing required audit evidence cannot satisfy convergence PASS"
        );
    }

    #[cfg(windows)]
    #[test]
    fn compatibility_pipeline_contract_rejects_audit_before_conflicting_executor_spawn() {
        use std::process::Command;
        use std::time::{Duration, Instant};

        struct EnvironmentRestore(
            Option<std::ffi::OsString>,
            Option<std::ffi::OsString>,
            Option<std::ffi::OsString>,
        );
        impl Drop for EnvironmentRestore {
            fn drop(&mut self) {
                for (name, value) in [
                    ("HOME", self.0.take()),
                    ("USERPROFILE", self.1.take()),
                    ("PATH", self.2.take()),
                ] {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }

        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sandbox = tempfile::TempDir::new().unwrap();
        let home = sandbox.path().join("home");
        let workdir = sandbox.path().join("work");
        let config_dir = home.join(".gal/config");
        let plans_dir = workdir.join(".dev/plans");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&plans_dir).unwrap();

        let task = tid(7);
        let prompt = plans_dir.join("phase-conflict.prompt.md");
        let prompt_body = format!(
            "## Tasks\n\n- [ ] {task} — phase conflict fixture\n  - **Files**: `fixture.txt`\n\n## Test Results\n\n## Status\n\nTask Final Commit: PLACEHOLDER\n"
        );
        std::fs::write(&prompt, &prompt_body).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&workdir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&["init"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        git(&["config", "user.name", "Fixture"]);
        let hooks = sandbox.path().join("empty-hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        git(&["config", "commit.gpgsign", "false"]);
        let initial_prompt = prompt_body.replace("PLACEHOLDER", "pending");
        std::fs::write(&prompt, &initial_prompt).unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "fixture"]);
        let head = git(&["rev-parse", "HEAD"]);
        std::fs::write(&prompt, initial_prompt.replace("pending", &head)).unwrap();

        let launch_count = sandbox.path().join("launch-count.txt");
        let started = sandbox.path().join("test-started.signal");
        let release = sandbox.path().join("release-test.signal");
        let receipt = workdir
            .join(".dev/pipeline/phase-conflict")
            .join(&task)
            .join(format!("{task}-test.receipt.md"));
        let executor = sandbox.path().join("gal-pipeline-phase-conflict.cmd");
        std::fs::write(
            &executor,
            format!(
                "@echo off\r\necho launch>>\"{}\"\r\necho started>\"{}\"\r\n:wait\r\nif exist \"{}\" goto complete\r\nping -n 2 127.0.0.1 >nul\r\ngoto wait\r\n:complete\r\n(\r\necho ### [{task}] 2026-09-25\r\necho.\r\necho verdict: PASS\r\necho evidence: synchronized fake executor completed\r\n) > \"{}\"\r\nexit /b 0\r\n",
                launch_count.display(),
                started.display(),
                release.display(),
                receipt.display(),
            ),
        )
        .unwrap();
        std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-pipeline-phase-conflict.cmd"},"AUDITOR":{"executor":"gal-pipeline-phase-conflict.cmd"}}}}"#,
        )
        .unwrap();

        let _restore = EnvironmentRestore(
            std::env::var_os("HOME"),
            std::env::var_os("USERPROFILE"),
            std::env::var_os("PATH"),
        );
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        let mut path = executor.parent().unwrap().as_os_str().to_os_string();
        path.push(";");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        std::env::set_var("PATH", path);

        let test_prompt = prompt.clone();
        let test_workdir = workdir.clone();
        let test_task = task.clone();
        let test_thread = std::thread::spawn(move || {
            cmd_pipeline(&[
                "pipeline".into(),
                test_prompt.display().to_string(),
                "--phase".into(),
                "test".into(),
                "--task".into(),
                test_task,
                "--workdir".into(),
                test_workdir.display().to_string(),
            ])
        });

        let deadline = Instant::now() + Duration::from_secs(20);
        while !started.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(started.exists(), "TEST fake executor must signal its start");

        let audit_exit = cmd_pipeline(&[
            "pipeline".into(),
            prompt.display().to_string(),
            "--phase".into(),
            "audit".into(),
            "--task".into(),
            task,
            "--workdir".into(),
            workdir.display().to_string(),
        ]);
        assert_eq!(
            audit_exit,
            ExitCode::Error,
            "conflicting AUDIT must be rejected"
        );
        let launches = std::fs::read_to_string(&launch_count).unwrap();
        assert_eq!(
            launches.lines().count(),
            1,
            "AUDIT must be rejected before its executor starts"
        );

        std::fs::write(&release, "release").unwrap();
        let test_exit = test_thread.join().expect("TEST dispatch thread must join");
        assert_eq!(
            test_exit,
            ExitCode::Success,
            "TEST fake executor must complete"
        );
        assert_eq!(
            std::fs::read_to_string(&launch_count)
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    #[test]
    fn compatibility_pipeline_contract_prompt_lease_serializes_same_prompt_and_allows_independent_prompt(
    ) {
        let workdir = tempfile::TempDir::new().unwrap();
        let first = workdir.path().join("first.prompt.md");
        let second = workdir.path().join("second.prompt.md");
        std::fs::write(&first, "first").unwrap();
        std::fs::write(&second, "second").unwrap();

        let first_lease = dispatch::dispatch::acquire_prompt_writer_lease(
            workdir.path(),
            &first,
            Some(&workdir.path().join("first.receipt.md")),
            "attempt-one",
        )
        .unwrap();
        assert!(
            dispatch::dispatch::acquire_prompt_writer_lease(
                workdir.path(),
                &first,
                Some(&workdir.path().join("other.receipt.md")),
                "attempt-conflict",
            )
            .is_err(),
            "same prompt must reject a competing transaction even with a different receipt"
        );
        let independent = dispatch::dispatch::acquire_prompt_writer_lease(
            workdir.path(),
            &second,
            Some(&workdir.path().join("second.receipt.md")),
            "attempt-two",
        )
        .expect("independent prompts can proceed concurrently");
        let lease_root = workdir
            .path()
            .join(dispatch::dispatch::LEASE_ROOT)
            .join("prompt-writers");
        assert!(
            lease_root.is_dir(),
            "lease state must stay under the workdir"
        );
        assert!(!workdir
            .path()
            .join("home")
            .join(dispatch::dispatch::LEASE_ROOT)
            .exists());

        let mut first_lease = first_lease;
        let mut independent = independent;
        first_lease.release_confirmed().unwrap();
        independent.release_confirmed().unwrap();
    }

    #[test]
    fn compatibility_pipeline_contract_unknown_cleanup_retains_prompt_lease() {
        let workdir = tempfile::TempDir::new().unwrap();
        let prompt = workdir.path().join("task.prompt.md");
        std::fs::write(&prompt, "prompt").unwrap();
        let mut lease = dispatch::dispatch::acquire_prompt_writer_lease(
            workdir.path(),
            &prompt,
            Some(&workdir.path().join("task.receipt.md")),
            "attempt-unknown",
        )
        .unwrap();
        let cleanup = dispatch::dispatch::CleanupDisposition::Unknown;
        if !matches!(cleanup, dispatch::dispatch::CleanupDisposition::Confirmed) {
            lease.retain();
        }
        drop(lease);
        assert!(
            dispatch::dispatch::acquire_prompt_writer_lease(
                workdir.path(),
                &prompt,
                None,
                "attempt-must-not-pass",
            )
            .is_err(),
            "unconfirmed owned cleanup must keep the writer lock"
        );
    }

    #[test]
    fn compatibility_pipeline_contract_writeback_uses_attempt_receipt_snapshot() {
        let workdir = tempfile::TempDir::new().unwrap();
        let receipt = workdir.path().join("receipt.md");
        let attempt_bytes = b"attempt one evidence".to_vec();
        std::fs::write(&receipt, &attempt_bytes).unwrap();
        let snapshot = dispatch::dispatch::ReceiptSnapshot {
            path: receipt.clone(),
            sha256: format!("{:x}", Sha256::digest(&attempt_bytes)),
            bytes: attempt_bytes.clone(),
        };
        std::fs::write(&receipt, b"later attempt evidence").unwrap();

        assert!(
            attempt_receipt_bytes(&snapshot, &receipt).is_err(),
            "overwritten receipt must reject writeback from stale attempt evidence"
        );
        assert_eq!(std::fs::read(&receipt).unwrap(), b"later attempt evidence");
    }

    #[cfg(windows)]
    #[test]
    fn compatibility_pipeline_contract_rejects_receipt_overwrite_before_writeback() {
        use std::process::Command;

        struct EnvironmentRestore(
            Option<std::ffi::OsString>,
            Option<std::ffi::OsString>,
            Option<std::ffi::OsString>,
        );
        impl Drop for EnvironmentRestore {
            fn drop(&mut self) {
                for (name, value) in [
                    ("HOME", self.0.take()),
                    ("USERPROFILE", self.1.take()),
                    ("PATH", self.2.take()),
                ] {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }

        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let sandbox = tempfile::TempDir::new().unwrap();
        let home = sandbox.path().join("home");
        let workdir = sandbox.path().join("work");
        let config_dir = home.join(".gal/config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(workdir.join(".dev/plans")).unwrap();

        let prompt = workdir.join(".dev/plans/receipt-overwrite.prompt.md");
        let task = tid(7);
        let initial_prompt = format!(
            "## Tasks\n\n- [ ] {task} — receipt overwrite test\n  - **Files**: `fixture.txt`\n\n## Test Results\n\n## Status\n\nTask Final Commit: PLACEHOLDER\n"
        );
        std::fs::write(&prompt, &initial_prompt).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&workdir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&["init"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        git(&["config", "user.name", "Fixture"]);
        let hooks = sandbox.path().join("empty-hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        git(&["config", "commit.gpgsign", "false"]);
        let placeholder_prompt = initial_prompt.replace("PLACEHOLDER", "pending");
        std::fs::write(&prompt, &placeholder_prompt).unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "fixture"]);
        let head = git(&["rev-parse", "HEAD"]);
        let initial_prompt = placeholder_prompt.replace("pending", &head);
        std::fs::write(&prompt, &initial_prompt).unwrap();

        let receipt = workdir
            .join(".dev/pipeline/receipt-overwrite")
            .join(&task)
            .join(format!("{task}-test.receipt.md"));
        let initial_receipt = format!(
            "### [{task}] 2026-09-25\r\n\r\nverdict: PASS\r\nevidence: fake executor completed\r\n"
        );
        let overwritten_receipt = format!(
            "### [{task}] 2026-09-25\n\nverdict: PASS\nevidence: replaced after dispatch\n"
        );
        let executor = sandbox.path().join("gal-pipeline-receipt-fixture.cmd");
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(
            &executor,
            format!(
                "@echo off\r\n(\r\necho ### [{task}] 2026-09-25\r\necho.\r\necho verdict: PASS\r\necho evidence: fake executor completed\r\n) > \"{}\"\r\nexit /b 0\r\n",
                receipt.display()
            ),
        ).unwrap();
        std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"TESTER":{"executor":"gal-pipeline-receipt-fixture.cmd"}}}}"#,
        ).unwrap();

        let old_home = std::env::var_os("HOME");
        let old_userprofile = std::env::var_os("USERPROFILE");
        let old_path = std::env::var_os("PATH");
        let _restore = EnvironmentRestore(old_home, old_userprofile, old_path);
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        let mut path = executor.parent().unwrap().as_os_str().to_os_string();
        path.push(";");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        std::env::set_var("PATH", path);

        let hook_receipt = receipt.clone();
        let expected_initial = initial_receipt.clone();
        let overwritten = overwritten_receipt.clone();
        PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                assert_eq!(
                    std::fs::read_to_string(&hook_receipt).unwrap(),
                    expected_initial
                );
                std::fs::write(&hook_receipt, overwritten).unwrap();
            }));
        });
        let args = vec![
            "pipeline".to_string(),
            prompt.display().to_string(),
            "--phase".to_string(),
            "test".to_string(),
            "--task".to_string(),
            task.clone(),
            "--receipt".to_string(),
            receipt.display().to_string(),
            "--workdir".to_string(),
            workdir.display().to_string(),
        ];
        let exit = cmd_pipeline(&args);

        assert_eq!(
            exit,
            ExitCode::Error,
            "receipt overwrite must refuse writeback"
        );
        assert_eq!(std::fs::read(&prompt).unwrap(), initial_prompt.as_bytes());
        assert_eq!(
            std::fs::read_to_string(&receipt).unwrap(),
            overwritten_receipt
        );
        assert!(
            dispatch::dispatch::acquire_prompt_writer_lease(
                &workdir,
                &prompt,
                Some(&receipt),
                "attempt-after-overwrite",
            )
            .is_err(),
            "unverified receipt evidence must retain prompt ownership"
        );
    }

    #[cfg(unix)]
    #[test]
    fn compatibility_pipeline_contract_silent_timeout_kills_owned_tree_and_preserves_unrelated_process(
    ) {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let sandbox = tempfile::TempDir::new().unwrap();
        let config_dir = sandbox.path().join(".gal/config");
        let bin_dir = sandbox.path().join("bin");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        let child_pid_file = sandbox.path().join("owned-child.pid");
        let started_file = sandbox.path().join("executor-started");
        let executor = bin_dir.join("gal-pipeline-silent-fixture");
        std::fs::write(
            &executor,
            format!(
                "#!/bin/sh\n: > '{}'\nsleep 30 &\necho $! > '{}'\nwait\n",
                started_file.display(),
                child_pid_file.display()
            ),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&executor).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&executor, permissions).unwrap();
        std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"CODER":{"executor":"gal-pipeline-silent-fixture","timeoutSecs":1}}}}"#,
        )
        .unwrap();

        let old_home = std::env::var_os("HOME");
        let old_path = std::env::var_os("PATH");
        std::env::set_var("HOME", sandbox.path());
        let mut search_path = bin_dir.as_os_str().to_os_string();
        search_path.push(":");
        search_path.push(old_path.as_deref().unwrap_or_default());
        std::env::set_var("PATH", search_path);

        let workdir = sandbox.path().join("work");
        let prompt = workdir.join(".dev/plans/silent-timeout.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        let task = tid(7);
        std::fs::write(
            &prompt,
            format!("## Tasks\n\n- [ ] {task} — timeout fixture\n  - **Files**: `fixture.txt`\n"),
        )
        .unwrap();
        // The command publishes required evidence in the git directory.
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        ] {
            assert!(Command::new("git")
                .current_dir(&workdir)
                .args(args)
                .status()
                .unwrap()
                .success());
        }

        let mut unrelated = Command::new("sh")
            .args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let args = vec![
            "pipeline".to_string(),
            prompt.display().to_string(),
            "--phase".to_string(),
            "implement".to_string(),
            "--task".to_string(),
            task,
            "--workdir".to_string(),
            workdir.display().to_string(),
        ];
        let started = std::time::Instant::now();
        let exit = cmd_pipeline(&args);
        let elapsed = started.elapsed();

        #[cfg(windows)]
        match old_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        #[cfg(not(windows))]
        match old_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        match old_path {
            Some(value) => std::env::set_var("PATH", value),
            None => std::env::remove_var("PATH"),
        }

        assert_eq!(
            exit,
            ExitCode::NotWired,
            "silent fake executor must time out"
        );
        assert!(
            started_file.is_file(),
            "executor must reach the synchronized start"
        );
        assert!(
            child_pid_file.is_file(),
            "executor must start an owned child"
        );
        assert!(elapsed < std::time::Duration::from_secs(12));
        assert!(
            unrelated.try_wait().unwrap().is_none(),
            "dispatch cleanup must not terminate an unrelated process"
        );
        let child_pid = std::fs::read_to_string(&child_pid_file)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        let owned_alive = Command::new("kill")
            .args(["-0", &child_pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(
            !owned_alive,
            "owned descendant must exit within cleanup bound"
        );
        let _ = unrelated.kill();
        let _ = unrelated.wait();
    }

    /// Reads a PID file only once its whole number is on disk. `fs::write`
    /// creates the file before it writes, so a reader can see it empty.
    #[cfg(windows)]
    fn read_published_pid(path: &Path) -> Option<u32> {
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    }

    /// One process pinned by an open handle. The handle is opened while the
    /// process is known to run, so a later process that reuses the PID can
    /// never be mistaken for it.
    #[cfg(windows)]
    struct HeldProcess {
        pid: u32,
        handle: windows_sys::Win32::Foundation::HANDLE,
    }

    // A process handle may be used and closed from any thread.
    #[cfg(windows)]
    unsafe impl Send for HeldProcess {}

    #[cfg(windows)]
    #[derive(Debug, PartialEq, Eq)]
    enum HeldProcessState {
        Alive,
        Exited,
        /// The wait itself failed. This is never read as an exit.
        Unknown(String),
    }

    #[cfg(windows)]
    impl HeldProcess {
        /// Opens `pid` and confirms that it is a running instance of `image`.
        fn open(pid: u32, image: &Path) -> Result<Self, String> {
            use windows_sys::Win32::System::Threading::{
                OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            };
            let handle = unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                return Err(format!(
                    "OpenProcess({pid}) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let held = Self { pid, handle };
            let mut buffer = vec![0u16; 32_768];
            let mut length = buffer.len() as u32;
            if unsafe {
                QueryFullProcessImageNameW(
                    handle,
                    PROCESS_NAME_WIN32,
                    buffer.as_mut_ptr(),
                    &mut length,
                )
            } == 0
            {
                return Err(format!(
                    "QueryFullProcessImageNameW({pid}) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let actual = PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
            match (std::fs::canonicalize(&actual), std::fs::canonicalize(image)) {
                (Ok(actual), Ok(expected)) if actual == expected => {}
                _ => {
                    return Err(format!(
                        "PID {pid} runs {} instead of {}",
                        actual.display(),
                        image.display()
                    ))
                }
            }
            match held.wait_until(std::time::Instant::now()) {
                HeldProcessState::Alive => Ok(held),
                state => Err(format!("PID {pid} was not running when pinned: {state:?}")),
            }
        }

        /// Waits until the process exits or `deadline` passes.
        fn wait_until(&self, deadline: std::time::Instant) -> HeldProcessState {
            use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            let millis = deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
                .min(u128::from(u32::MAX - 1)) as u32;
            match unsafe { WaitForSingleObject(self.handle, millis) } {
                WAIT_OBJECT_0 => HeldProcessState::Exited,
                WAIT_TIMEOUT => HeldProcessState::Alive,
                other => HeldProcessState::Unknown(format!(
                    "WaitForSingleObject for PID {} returned {other}: {}",
                    self.pid,
                    std::io::Error::last_os_error()
                )),
            }
        }
    }

    #[cfg(windows)]
    impl Drop for HeldProcess {
        fn drop(&mut self) {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }

    #[cfg(windows)]
    #[test]
    fn compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence(
    ) {
        use std::process::{Command, Stdio};

        const CHILD_MARKER: &str = "GAL_PIPELINE_CUTOFF_CHILD";
        const CHILD_WORKDIR: &str = "GAL_PIPELINE_CUTOFF_WORKDIR";
        const CHILD_PROMPT: &str = "GAL_PIPELINE_CUTOFF_PROMPT";

        if std::env::var("GAL_TEST_MODE").as_deref() == Ok("descendant") {
            std::fs::write(
                std::env::var_os("GAL_TEST_CHILD_PID").unwrap(),
                std::process::id().to_string(),
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        if std::env::var("GAL_TEST_MODE").as_deref() == Ok("unrelated") {
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        if std::env::var("GAL_TEST_MODE").as_deref() == Ok("executor") {
            for (key, value) in [
                ("GAL_TEST_STARTED", "started"),
                ("GAL_TEST_DIRTY", "dirty"),
                ("GAL_TEST_UNTRACKED", "untracked"),
            ] {
                std::fs::write(std::env::var_os(key).unwrap(), value).unwrap();
            }
            std::fs::write(
                std::env::var_os("GAL_TEST_EXECUTOR_PID").unwrap(),
                std::process::id().to_string(),
            )
            .unwrap();
            let mut descendant = Command::new(std::env::var_os("GAL_TEST_EXE").unwrap())
                .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence", "--nocapture"])
                .env("GAL_TEST_MODE", "descendant")
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file()
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert!(
                PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file(),
                "descendant must report its PID"
            );
            let _ = descendant.wait();
            return;
        }

        // The child uses this exact test as a disposable harness. The parent
        // terminates the harness after the fake executor signals that it started.
        if std::env::var_os(CHILD_MARKER).is_some() {
            let workdir = PathBuf::from(std::env::var_os(CHILD_WORKDIR).unwrap());
            let prompt = PathBuf::from(std::env::var_os(CHILD_PROMPT).unwrap());
            let fixture_root = workdir.parent().unwrap();
            std::env::set_var("GAL_TEST_EXE", std::env::current_exe().unwrap());
            std::env::set_var("GAL_TEST_MODE", "executor");
            std::env::set_var(
                "GAL_TEST_STARTED",
                fixture_root.join("executor-started.signal"),
            );
            std::env::set_var(
                "GAL_TEST_EXECUTOR_PID",
                fixture_root.join("executor-script.pid"),
            );
            std::env::set_var(
                "GAL_TEST_CHILD_PID",
                fixture_root.join("owned-descendant.pid"),
            );
            std::env::set_var("GAL_TEST_DIRTY", workdir.join("dirty-output.txt"));
            std::env::set_var("GAL_TEST_UNTRACKED", workdir.join("untracked-output.txt"));
            let task = tid(7);
            let _ = cmd_pipeline(&[
                "pipeline".to_string(),
                prompt.display().to_string(),
                "--phase".to_string(),
                "implement".to_string(),
                "--task".to_string(),
                task,
                "--workdir".to_string(),
                workdir.display().to_string(),
            ]);
            panic!("cutoff harness returned before the parent terminated it");
        }

        let sandbox = tempfile::TempDir::new().unwrap();
        let home = sandbox.path().join("home");
        let config_dir = home.join(".gal/config");
        let bin_dir = sandbox.path().join("bin");
        let workdir = sandbox.path().join("work");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        let task = tid(7);
        let prompt = workdir.join(".dev/plans/external-cutoff.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(
            &prompt,
            format!("## Tasks\n\n- [ ] {task} — external cutoff fixture\n  - **Files**: `fixture.txt`\n"),
        )
        .unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workdir)
            .status()
            .unwrap()
            .success());
        let started = sandbox.path().join("executor-started.signal");
        let executor_pid_file = sandbox.path().join("executor-script.pid");
        let child_pid_file = sandbox.path().join("owned-descendant.pid");
        let dirty = workdir.join("dirty-output.txt");
        let untracked = workdir.join("untracked-output.txt");
        let executor = bin_dir.join("gal-pipeline-cutoff-fixture.cmd");
        std::fs::write(
            &executor,
            "@echo off\r\n\"%GAL_TEST_EXE%\" --exact commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence --nocapture\r\n",
        )
        .unwrap();
        std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"CODER":{"executor":"gal-pipeline-cutoff-fixture.cmd","timeoutSecs":120}}}}"#,
        )
        .unwrap();

        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut search_path = bin_dir.as_os_str().to_os_string();
        search_path.push(";");
        search_path.push(std::env::var_os("PATH").unwrap_or_default());
        let mut harness = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence",
                "--nocapture",
            ])
            .env(CHILD_MARKER, "child")
            .env(CHILD_WORKDIR, &workdir)
            .env(CHILD_PROMPT, &prompt)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("PATH", search_path)
            .env("PSModuleAnalysisCachePath", sandbox.path().join("module-analysis.cache"))
            .env("GAL_TEST_EXE", std::env::current_exe().unwrap())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let mut unrelated = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_external_cutoff_kills_owned_tree_and_retains_evidence", "--nocapture"])
            .env("GAL_TEST_MODE", "unrelated")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let start_deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while (!started.is_file()
            || read_published_pid(&child_pid_file).is_none()
            || read_published_pid(&executor_pid_file).is_none())
            && std::time::Instant::now() < start_deadline
        {
            assert!(
                harness.try_wait().unwrap().is_none(),
                "child harness exited before executor start"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            started.is_file(),
            "fake executor must signal its synchronized start"
        );
        assert!(
            child_pid_file.is_file(),
            "fake executor must start its descendant"
        );
        let image = std::env::current_exe().unwrap();
        let child_pid = read_published_pid(&child_pid_file).expect("descendant PID");
        let executor_pid = read_published_pid(&executor_pid_file).expect("executor PID");
        // Pin both actors while they run, before the cutoff.
        let descendant = HeldProcess::open(child_pid, &image)
            .unwrap_or_else(|error| panic!("cannot pin the owned descendant: {error}"));
        let executor_process = HeldProcess::open(executor_pid, &image)
            .unwrap_or_else(|error| panic!("cannot pin the fake executor: {error}"));

        let actor = HeldProcess::open(harness.id(), &image);
        harness.kill().unwrap();
        let _ = harness.wait();
        let actor_state = match &actor {
            Ok(held) => held.wait_until(std::time::Instant::now()),
            Err(error) => HeldProcessState::Unknown(error.clone()),
        };
        let cleanup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        assert_eq!(
            descendant.wait_until(cleanup_deadline),
            HeldProcessState::Exited,
            "owned descendant must exit after harness cutoff"
        );
        assert_eq!(
            executor_process.wait_until(cleanup_deadline),
            HeldProcessState::Exited,
            "fake executor process must exit after harness cutoff"
        );
        eprintln!(
            "cutoff-observation stage=after-cleanup executor_state={:?} descendant_state={:?}",
            HeldProcessState::Exited,
            HeldProcessState::Exited
        );
        assert!(
            unrelated.try_wait().unwrap().is_none(),
            "unrelated process must survive cutoff"
        );
        assert_eq!(std::fs::read_to_string(&dirty).unwrap(), "dirty");
        assert_eq!(std::fs::read_to_string(&untracked).unwrap(), "untracked");
        assert!(
            started.is_file(),
            "executor start signal must remain for recovery evidence"
        );
        assert!(
            workdir
                .join(dispatch::dispatch::LEASE_ROOT)
                .join("prompt-writers")
                .is_dir(),
            "cutoff must retain prompt lease evidence under the workdir"
        );
        assert!(
            std::fs::read_dir(
                workdir
                    .join(dispatch::dispatch::LEASE_ROOT)
                    .join("prompt-writers")
            )
            .unwrap()
            .flatten()
            .any(|entry| entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "lock")),
            "cutoff must retain the prompt lock file"
        );
        let logs = workdir.join(".dev/pipeline");
        fn has_started_log(path: &Path) -> bool {
            let Ok(entries) = std::fs::read_dir(path) else {
                return false;
            };
            entries.flatten().any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    has_started_log(&path)
                } else {
                    std::fs::read_to_string(path)
                        .is_ok_and(|text| text.contains("terminal_state:  started"))
                }
            })
        }
        assert!(
            has_started_log(&logs),
            "started attempt log must remain on disk"
        );
        assert!(
            actor_state == HeldProcessState::Exited,
            "cutoff actor harness must exit; observation={actor_state:?}"
        );
        let _ = unrelated.kill();
        let _ = unrelated.wait();
    }

    #[cfg(windows)]
    #[test]
    fn compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process(
    ) {
        use std::process::{Command, Stdio};

        if std::env::var("GAL_TEST_MODE").as_deref() == Ok("descendant") {
            std::fs::write(
                std::env::var_os("GAL_TEST_CHILD_PID").unwrap(),
                std::process::id().to_string(),
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        if std::env::var("GAL_TEST_MODE").as_deref() == Ok("unrelated") {
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        if std::env::var("GAL_TEST_MODE").as_deref() == Ok("executor") {
            for (key, value) in [
                ("GAL_TEST_STARTED", "started"),
                ("GAL_TEST_DIRTY", "dirty"),
                ("GAL_TEST_UNTRACKED", "untracked"),
            ] {
                std::fs::write(std::env::var_os(key).unwrap(), value).unwrap();
            }
            std::fs::write(
                std::env::var_os("GAL_TEST_EXECUTOR_PID").unwrap(),
                std::process::id().to_string(),
            )
            .unwrap();
            let mut descendant = Command::new(std::env::var_os("GAL_TEST_EXE").unwrap())
                .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process", "--nocapture"])
                .env("GAL_TEST_MODE", "descendant")
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file()
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert!(
                PathBuf::from(std::env::var_os("GAL_TEST_CHILD_PID").unwrap()).is_file(),
                "descendant must report its PID"
            );
            let _ = descendant.wait();
            return;
        }

        struct EnvironmentRestore(
            Option<std::ffi::OsString>,
            Option<std::ffi::OsString>,
            Option<std::ffi::OsString>,
            Option<std::ffi::OsString>,
        );
        impl Drop for EnvironmentRestore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
                match self.1.take() {
                    Some(value) => std::env::set_var("PATH", value),
                    None => std::env::remove_var("PATH"),
                }
                match self.2.take() {
                    Some(value) => std::env::set_var("USERPROFILE", value),
                    None => std::env::remove_var("USERPROFILE"),
                }
                match self.3.take() {
                    Some(value) => std::env::set_var("PSModuleAnalysisCachePath", value),
                    None => std::env::remove_var("PSModuleAnalysisCachePath"),
                }
            }
        }

        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let sandbox = tempfile::TempDir::new().unwrap();
        let config_dir = sandbox.path().join(".gal/config");
        let bin_dir = sandbox.path().join("bin");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        let child_pid_file = sandbox.path().join("owned-child.pid");
        let started_file = sandbox.path().join("executor-started");
        let executor_pid_file = sandbox.path().join("executor.pid");
        let dirty_output = sandbox.path().join("work/dirty-output.txt");
        let untracked_output = sandbox.path().join("work/untracked-output.txt");
        let executor = bin_dir.join("gal-pipeline-silent-fixture.cmd");
        let script = "@echo off\r\n\"%GAL_TEST_EXE%\" --exact commands::dispatch::tests::compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process --nocapture\r\n";
        std::fs::write(&executor, script).unwrap();
        std::fs::write(
            config_dir.join("config.json"),
            r#"{"executorRouting":{"executors":{},"pipeline":{"CODER":{"executor":"gal-pipeline-silent-fixture.cmd","timeoutSecs":2}}}}"#,
        )
        .unwrap();

        let old_home = std::env::var_os("HOME");
        let old_path = std::env::var_os("PATH");
        let old_userprofile = std::env::var_os("USERPROFILE");
        let old_module_cache = std::env::var_os("PSModuleAnalysisCachePath");
        let _restore = EnvironmentRestore(old_home, old_path, old_userprofile, old_module_cache);
        std::env::set_var("HOME", sandbox.path());
        std::env::set_var("USERPROFILE", sandbox.path());
        std::env::set_var(
            "PSModuleAnalysisCachePath",
            sandbox.path().join("module-analysis.cache"),
        );
        let mut search_path = bin_dir.as_os_str().to_os_string();
        search_path.push(";");
        search_path.push(std::env::var_os("PATH").unwrap_or_default());
        std::env::set_var("PATH", search_path);
        let old_fixture_env: Vec<_> = [
            "GAL_TEST_EXE",
            "GAL_TEST_MODE",
            "GAL_TEST_STARTED",
            "GAL_TEST_EXECUTOR_PID",
            "GAL_TEST_CHILD_PID",
            "GAL_TEST_DIRTY",
            "GAL_TEST_UNTRACKED",
        ]
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
        struct FixtureEnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for FixtureEnvRestore {
            fn drop(&mut self) {
                for (key, value) in self.0.drain(..) {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
        let _fixture_env_restore = FixtureEnvRestore(old_fixture_env);
        std::env::set_var("GAL_TEST_EXE", std::env::current_exe().unwrap());
        std::env::set_var("GAL_TEST_MODE", "executor");
        std::env::set_var("GAL_TEST_STARTED", &started_file);
        std::env::set_var("GAL_TEST_EXECUTOR_PID", &executor_pid_file);
        std::env::set_var("GAL_TEST_CHILD_PID", &child_pid_file);
        std::env::set_var("GAL_TEST_DIRTY", &dirty_output);
        std::env::set_var("GAL_TEST_UNTRACKED", &untracked_output);

        let workdir = sandbox.path().join("work");
        let prompt = workdir.join(".dev/plans/silent-timeout.prompt.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        let task = tid(7);
        std::fs::write(
            &prompt,
            format!("## Tasks\n\n- [ ] {task} — timeout fixture\n  - **Files**: `fixture.txt`\n"),
        )
        .unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workdir)
            .status()
            .unwrap()
            .success());

        let mut unrelated = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "commands::dispatch::tests::compatibility_pipeline_contract_windows_silent_timeout_kills_owned_tree_and_preserves_unrelated_process", "--nocapture"])
            .env("GAL_TEST_MODE", "unrelated")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let args = vec![
            "pipeline".to_string(),
            prompt.display().to_string(),
            "--phase".to_string(),
            "implement".to_string(),
            "--task".to_string(),
            task,
            "--workdir".to_string(),
            workdir.display().to_string(),
        ];
        // Pin each actor while it runs, so the final check observes exactly
        // these processes and never a later process that reuses a PID.
        let stop_pinning = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pinner = {
            let stop = std::sync::Arc::clone(&stop_pinning);
            let files = [child_pid_file.clone(), executor_pid_file.clone()];
            std::thread::spawn(move || {
                let image = std::env::current_exe().unwrap();
                let mut pinned: [Option<Result<HeldProcess, String>>; 2] = [None, None];
                while pinned.iter().any(Option::is_none)
                    && !stop.load(std::sync::atomic::Ordering::Acquire)
                {
                    for (slot, file) in pinned.iter_mut().zip(&files) {
                        if slot.is_none() {
                            if let Some(pid) = read_published_pid(file) {
                                *slot = Some(HeldProcess::open(pid, &image));
                            }
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                pinned
            })
        };
        let started = std::time::Instant::now();
        let exit = cmd_pipeline(&args);
        let elapsed = started.elapsed();
        stop_pinning.store(true, std::sync::atomic::Ordering::Release);
        let [descendant, executor_process] = pinner.join().unwrap();
        let descendant =
            descendant.expect("the owned descendant never published its PID while running");
        let executor_process =
            executor_process.expect("the executor never published its PID while running");

        assert_eq!(
            exit,
            ExitCode::NotWired,
            "silent fake executor must time out"
        );
        assert!(
            started_file.is_file(),
            "executor reached its synchronized start"
        );
        assert_eq!(std::fs::read_to_string(&dirty_output).unwrap(), "dirty");
        assert_eq!(
            std::fs::read_to_string(&untracked_output).unwrap(),
            "untracked"
        );
        assert!(
            workdir
                .join(".dev/pipeline")
                .join(prompt.file_stem().unwrap())
                .exists()
                || workdir.join(".dev/pipeline").exists(),
            "timeout must retain the workdir recovery area"
        );
        assert!(
            child_pid_file.is_file(),
            "executor recorded its owned child"
        );
        assert!(elapsed < std::time::Duration::from_secs(15));
        assert!(
            unrelated.try_wait().unwrap().is_none(),
            "unrelated process survived cleanup"
        );
        let descendant =
            descendant.unwrap_or_else(|error| panic!("cannot pin the owned descendant: {error}"));
        let executor_process =
            executor_process.unwrap_or_else(|error| panic!("cannot pin the executor: {error}"));
        let cleanup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        assert_eq!(
            descendant.wait_until(cleanup_deadline),
            HeldProcessState::Exited,
            "owned descendant must exit within cleanup bound"
        );
        assert_eq!(
            executor_process.wait_until(cleanup_deadline),
            HeldProcessState::Exited,
            "executor process must exit within cleanup bound"
        );
        eprintln!(
            "timeout-observation stage=after-cleanup executor_state={:?} descendant_state={:?}",
            HeldProcessState::Exited,
            HeldProcessState::Exited
        );
        let _ = unrelated.kill();
        let _ = unrelated.wait();
    }

    #[test]
    fn gal_research_subcommand_rejects_worker_0() {
        let args = vec![
            "research".to_string(),
            "some-slug".to_string(),
            "--worker".to_string(),
            "0".to_string(),
        ];
        let exit = crate::run(&args);

        assert_eq!(
            exit,
            ExitCode::Usage,
            "gal research subcommand rejects --worker 0"
        );
    }

    #[test]
    fn gal_research_receipt_names_mode_and_winning_rule() {
        let _env_guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::TempDir::new().unwrap();
        let original_cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(tmp.path()).unwrap();

        let args = vec![
            "research".to_string(),
            "t10-probe-slug".to_string(),
            "--worker".to_string(),
            "2".to_string(),
        ];
        let _ = cmd_research(&args);

        std::env::set_current_dir(&original_cwd).unwrap();

        let receipt_path = tmp
            .path()
            .join(".dev/pipeline/t10-probe-slug/worker-2/investigate-2.receipt.md");
        let content = std::fs::read_to_string(&receipt_path).unwrap_or_default();
        assert!(
            receipt_path.exists() && content.contains("mode") && content.contains("winning_rule"),
            "routed research receipt names mode and winning rule"
        );
    }

    #[test]
    fn research_receipt_regains_mandatory_fields_after_executor_overwrite() {
        // Reproduces the case `run_dispatch`'s own freshness precondition creates:
        // the pre-dispatch skeleton is gone and a spawned executor has written its
        // own free-form content with no `mode`/`winning_rule`. The post-dispatch
        // merge must restore both fields without erasing the executor's own text.
        let tmp = tempfile::TempDir::new().unwrap();
        let receipt_path = tmp.path().join("investigate-2.receipt.md");
        std::fs::write(&receipt_path, "executor findings: nothing notable\n").unwrap();

        ensure_research_receipt_mandatory_fields(
            receipt_path.to_str().unwrap(),
            "worker-2",
            "some-slug",
            "routed",
            "explicit-research",
        );

        let content = std::fs::read_to_string(&receipt_path).unwrap();
        assert!(
            content.contains("executor findings: nothing notable"),
            "executor's own content must survive the merge, got: {content}"
        );
        assert!(content.contains("mode: routed"));
        assert!(content.contains("winning_rule: explicit-research"));
    }

    #[test]
    fn research_receipt_is_written_fresh_when_dispatch_leaves_no_file() {
        // Reproduces a `no-receipt` / pre-spawn-degrade outcome: the file is
        // entirely absent after `run_dispatch` returns. The merge must still land
        // both mandatory fields.
        let tmp = tempfile::TempDir::new().unwrap();
        let receipt_path = tmp.path().join("investigate-1.receipt.md");
        assert!(!receipt_path.exists());

        ensure_research_receipt_mandatory_fields(
            receipt_path.to_str().unwrap(),
            "worker-1",
            "some-slug",
            "subagent",
            "native-subagent",
        );

        let content = std::fs::read_to_string(&receipt_path).unwrap();
        assert!(content.contains("mode: subagent"));
        assert!(content.contains("winning_rule: native-subagent"));
    }
}

#[cfg(test)]
mod finalize_review_tests {
    //! Production-path fixtures for `gal pipeline --phase finalize-review`. A compiled
    //! fake `agy` executor stands in for the AUDITOR route: it records its stdin and
    //! every launch, then writes the review receipt the test chose. No network, no
    //! real account.
    use super::*;
    use std::ffi::OsString;
    use std::process::Command;
    use std::sync::OnceLock;
    use tempfile::TempDir;

    const PLAN: &str = "demo-plan";

    fn tid(n: u32) -> String {
        format!("T-{n:02}")
    }

    #[test]
    fn unified_review_dispatch_lists_the_rows_to_compare_and_places_the_full_table() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        let first = f.unified_review_claims("// one\n");
        let before = f.prompt_bytes();
        // A review without one requested row is a format error and changes nothing.
        f.executor_writes(&unified_review_verdicts(&[("C1", "PASS", &first)]));
        assert_ne!(f.run(), ExitCode::Success);
        assert_eq!(f.prompt_bytes(), before);
        assert!(f.unified_review_ledger().is_empty());

        f.executor_writes(&unified_review_verdicts(&[
            ("C1", "PASS", &first),
            ("C2", "FAIL", &first),
        ]));
        assert_eq!(f.run(), ExitCode::Success);
        let placed = f.prompt_string();
        assert!(
            placed.contains("| ID | Claim | Code | Proof | Verdict | Commit |")
                && !placed.contains("| ID | Verdict | Commit |"),
            "{placed}"
        );
        let rounds = f.unified_review_ledger();
        assert_eq!(rounds.len(), 1, "{rounds:?}");
        assert_eq!(
            rounds[0]["review"],
            serde_json::json!({"verdict":"REVISE","unresolved":["C2"],"head":first})
        );

        let second = f.unified_review_claims("// two\n");
        f.executor_writes(&unified_review_verdicts(&[("C2", "PASS", &second)]));
        assert_eq!(f.run(), ExitCode::Success);
        let spec = std::fs::read_to_string(f.captured_spec()).unwrap();
        assert!(
            spec.contains("| C2 |") && !spec.contains("| C1 |"),
            "{spec}"
        );
        let placed = f.prompt_string();
        assert!(
            placed.contains(&format!("| PASS | {first} |"))
                && placed.contains(&format!("| PASS | {second} |")),
            "{placed}"
        );
        let rounds = f.unified_review_ledger();
        assert_eq!(rounds.len(), 2, "{rounds:?}");
        assert_eq!(rounds[1]["head"], second.as_str());
        assert_eq!(rounds[1]["review"]["verdict"], "PASS");

        // The spec of an in-process review lists every row and asks for the full table.
        f.review_fixture_write_view();
        let pair = PlanPair {
            prompt: f.prompt(),
            source: f.source(),
        };
        let (spec, _, _, claims) =
            build_finalize_review_spec(&pair, &f.workdir(), PLAN, "receipt.md", true).unwrap();
        assert!(spec.contains("No claims row needs comparison"), "{spec}");
        let spec = finalize_review_in_process_spec(&spec, claims.as_ref());
        assert!(
            spec.contains("| C1 |")
                && spec.contains("| C2 |")
                && spec.contains("Nothing is carried forward")
                && !spec.contains("| ID | Verdict | Commit |"),
            "{spec}"
        );
    }

    #[test]
    fn unified_review_host_close_validates_and_records_the_claims_rows() {
        let f = ReviewFixture::new();
        let head = f.unified_review_claims("// one\n");
        let state = f.open_host();
        let session = f.host_session(&state);
        let verdicts = unified_review_verdicts(&[("C1", "PASS", &head), ("C2", "PASS", &head)])
            .replace(
                "Review Independence: full",
                "Review Independence: DEGRADED_HOST_SUBAGENT",
            );
        std::fs::write(f.receipt(), verdicts).unwrap();
        assert_eq!(
            f.run_with(
                &f.prompt(),
                &["--close", &state.attempt_id, "--session", &session],
            ),
            ExitCode::Success
        );
        assert!(f
            .prompt_string()
            .contains("| ID | Claim | Code | Proof | Verdict | Commit |"));
        assert_eq!(f.unified_review_ledger()[0]["review"]["verdict"], "PASS");
    }

    impl ReviewFixture {
        /// Commits a claims table of two rows and `code` as the file that the first row
        /// cites. Returns the new HEAD.
        fn unified_review_claims(&self, code: &str) -> String {
            let work = self.workdir();
            std::fs::write(
                work.join(format!(".dev/plans/{PLAN}.claims.md")),
                "| ID | Document | Claim | Code | Proof |\n| --- | --- | --- | --- | --- |\n\
                 | C1 | README.md:1-1 | One. | one.txt | rationale: r |\n\
                 | C2 | README.md:2-2 | Two. | two.txt | rationale: r |\n",
            )
            .unwrap();
            // The gate of this fixture runs no test command, so a review opens the round.
            std::fs::write(
                work.join(".dev/project.md"),
                "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\"]}\n```\n",
            )
            .unwrap();
            git_in(&work, &["add", "-f", ".dev/project.md"]);
            std::fs::write(work.join("one.txt"), "fixed\n").unwrap();
            std::fs::write(work.join("two.txt"), code).unwrap();
            git_in(&work, &["add", ".dev/plans", "one.txt", "two.txt"]);
            git_in(&work, &["commit", "-q", "--allow-empty", "-m", "claims"]);
            git_capture_in(&work, &["rev-parse", "HEAD"])
        }

        fn unified_review_ledger(&self) -> Vec<serde_json::Value> {
            super::super::finalize_scope::rounds_ledger_values(&self.workdir(), &self.prompt())
                .unwrap()
        }
    }

    /// A complete review with the claims verdict rows `(ID, Verdict, Commit)`.
    fn unified_review_verdicts(rows: &[(&str, &str, &str)]) -> String {
        let mut table = String::from("| ID | Verdict | Commit |\n| --- | --- | --- |\n");
        for (id, verdict, commit) in rows {
            table.push_str(&format!("| {id} | {verdict} | {commit} |\n"));
        }
        review_body("claims", "full").replace("Findings:", &format!("\n{table}\nFindings:"))
    }

    static DOUBLE_DIR: OnceLock<TempDir> = OnceLock::new();

    fn mock_double_dir() -> &'static Path {
        DOUBLE_DIR
            .get_or_init(|| {
                let tmp = TempDir::new().expect("double dir");
                let src_path = tmp.path().join("mock_double.rs");
                let src = r##"
use std::io::{Read, Write};
fn main() {
    if let Ok(path) = std::env::var("MOCK_LAUNCH_FILE") {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "launch");
        }
    }
    if let Ok(path) = std::env::var("MOCK_CAPTURE_STDIN") {
        let mut input = String::new();
        let _ = std::io::stdin().read_to_string(&mut input);
        let _ = std::fs::write(path, input);
    }
    if let Ok(path) = std::env::var("MOCK_RECEIPT_WRITE_PATH") {
        let body = std::env::var("MOCK_RECEIPT_BODY").unwrap_or_default();
        let _ = std::fs::write(path, body);
    }
    if let Ok(file) = std::env::var("MOCK_PAYLOAD_FILE") {
        if let Ok(content) = std::fs::read(&file) {
            let _ = std::io::stdout().write_all(&content);
            return;
        }
    }
    println!("{{\"conversation_id\":\"5b0f7c1e-3a64-4c1b-9d52-0e8a1f6b7c24\",\"status\":\"SUCCESS\"}}");
}
"##;
                std::fs::write(&src_path, src).unwrap();
                let exe = if cfg!(windows) { "agy.exe" } else { "agy" };
                let status = Command::new("rustc")
                    .arg(&src_path)
                    .arg("-o")
                    .arg(tmp.path().join(exe))
                    .status()
                    .expect("compile the fake executor");
                assert!(status.success(), "rustc must build the fake executor");
                tmp
            })
            .path()
    }

    const ENV_NAMES: [&str; 9] = [
        "HOME",
        "USERPROFILE",
        "PATH",
        "GEMINI_API_KEY",
        "MOCK_LAUNCH_FILE",
        "MOCK_CAPTURE_STDIN",
        "MOCK_RECEIPT_WRITE_PATH",
        "MOCK_RECEIPT_BODY",
        "MOCK_PAYLOAD_FILE",
    ];

    pub(super) struct ReviewFixture {
        _guard: std::sync::MutexGuard<'static, ()>,
        sandbox: TempDir,
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl Drop for ReviewFixture {
        fn drop(&mut self) {
            for (name, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    fn git_in(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The marked reviewer fragment sits between orchestrator-only text on both sides.
    fn finalize_command_body() -> String {
        format!(
            "ORCHESTRATOR-DISPATCH-STEP lives outside the bounds.\n\n{}\n\n\
             REVIEWER-FRAGMENT-SENTINEL\n\n**Permitted inputs.** The plan Goal.\n\n\
             {}\n\nORCHESTRATOR-REPAIR-STEP merges and tags.\n",
            pipeline::task_spec::FINALIZE_REVIEW_CONTRACT_START,
            pipeline::task_spec::FINALIZE_REVIEW_CONTRACT_END
        )
    }

    fn source_plan_text() -> String {
        "# Plan: Demo\n\n\
         ## Approval\n\nSOURCE-APPROVAL-SENTINEL\n\n\
         ## Goal\n\nSOURCE-GOAL-SENTINEL land the demo.\n\n\
         ## Requirements\n\n- [ ] R1 — first requirement\n- [ ] R2 — second requirement\n\n\
         ## Success Criteria\n\n- It lands.\n\n\
         ## Test Plan\n\n| ID | Type |\n| --- | --- |\n| PROBE-A | unit |\n\n\
         ## Review Results\n\nSOURCE-REVIEW-SENTINEL\n"
            .to_string()
    }

    fn prompt_text() -> String {
        let task = tid(1);
        format!(
            "# Plan Prompt: Demo\n\n\
             ## Goal\n\nPROMPT-GOAL-SENTINEL\n\n\
             ## Requirements\n\n- [ ] R1 — first requirement\n- [ ] R2 — second requirement\n\n\
             ## Status\n\nWorkflow: DONE\nPROMPT-STATUS-SENTINEL\n\n\
             ### Handoff Notes\n\nPROMPT-HANDOFF-SENTINEL\n\n\
             ## Tasks\n\n- [x] {task} — finished work\n\n\
             ## Test Results\n\nPROMPT-TEST-RESULT-SENTINEL\n\n\
             ## Review Results\n\n### Architecture Review\n\nPROMPT-ARCH-REVIEW-SENTINEL\n"
        )
    }

    const ROW: &str = "| R2 | PASS — reviewed against the diff | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/demo-plan.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/demo-plan.prompt.md:1\"]}} |\n";

    /// A complete review for the two fixture requirements.
    pub(super) fn review_body(note: &str, independence: &str) -> String {
        let row = ROW.replace("demo-plan", PLAN);
        let first_row = row.replace("| R2 |", "| R1 |");
        format!(
            "### Finalize Review 2026-10-08\n\n\
             | Requirement | L1 | L2 | L3 | L4 |\n\
             | --- | --- | --- | --- | --- |\n\
             {first_row}\
             {row}\
             Findings: {note}\n\n\
             Review Independence: {independence}\n"
        )
    }

    impl ReviewFixture {
        pub(super) fn new() -> Self {
            let guard = crate::commands::ENV_GUARD
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let saved: Vec<(&'static str, Option<OsString>)> = ENV_NAMES
                .iter()
                .map(|name| (*name, std::env::var_os(name)))
                .collect();
            let original_path = saved
                .iter()
                .find(|(name, _)| *name == "PATH")
                .and_then(|(_, value)| value.clone())
                .unwrap_or_default();
            let fixture = Self {
                _guard: guard,
                sandbox: TempDir::new().unwrap(),
                saved,
            };
            let home = fixture.home();
            std::fs::create_dir_all(home.join(".gal/config")).unwrap();
            std::env::set_var("HOME", &home);
            std::env::set_var("USERPROFILE", &home);
            std::env::set_var("GEMINI_API_KEY", "mock-gemini-key");
            let mut paths = vec![mock_double_dir().to_path_buf()];
            paths.extend(std::env::split_paths(&original_path));
            std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
            for name in [
                "MOCK_RECEIPT_WRITE_PATH",
                "MOCK_RECEIPT_BODY",
                "MOCK_PAYLOAD_FILE",
            ] {
                std::env::remove_var(name);
            }
            std::env::set_var("MOCK_LAUNCH_FILE", fixture.launches());
            std::env::set_var("MOCK_CAPTURE_STDIN", fixture.captured_spec());

            let work = fixture.workdir();
            std::fs::create_dir_all(work.join(".dev/plans")).unwrap();
            for dir in ["skills", "agents"] {
                std::fs::create_dir_all(work.join("plugins/gal-core").join(dir)).unwrap();
            }
            let command_dir = work.join("plugins/gal-core/commands/gal-finalize");
            std::fs::create_dir_all(&command_dir).unwrap();
            std::fs::write(
                command_dir.join("SKILL.template.md"),
                finalize_command_body(),
            )
            .unwrap();
            std::fs::write(
                work.join(".dev/project.md"),
                "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test --workspace\"]}\n```\n",
            )
            .unwrap();
            std::fs::write(fixture.source(), source_plan_text()).unwrap();
            std::fs::write(fixture.prompt(), prompt_text()).unwrap();
            git_in(&work, &["init", "-q"]);
            git_in(&work, &["config", "user.email", "fixture@example.invalid"]);
            git_in(&work, &["config", "user.name", "Fixture"]);
            git_in(&work, &["config", "commit.gpgsign", "false"]);
            let hooks = fixture.sandbox.path().join("empty-hooks");
            std::fs::create_dir_all(&hooks).unwrap();
            git_in(
                &work,
                &["config", "core.hooksPath", hooks.to_str().unwrap()],
            );
            git_in(&work, &["add", "."]);
            git_in(&work, &["commit", "-q", "-m", "fixture"]);
            fixture
        }

        fn home(&self) -> PathBuf {
            self.sandbox.path().join("home")
        }
        fn workdir(&self) -> PathBuf {
            self.sandbox.path().join("work")
        }
        fn prompt(&self) -> PathBuf {
            self.workdir().join(format!(".dev/plans/{PLAN}.prompt.md"))
        }
        fn source(&self) -> PathBuf {
            self.workdir().join(format!(".dev/plans/{PLAN}.md"))
        }
        fn coordinator(&self) -> PathBuf {
            self.workdir()
                .join(format!(".dev/pipeline/{PLAN}/coordinator.json"))
        }
        fn receipt(&self) -> PathBuf {
            self.workdir().join(format!(
                ".dev/pipeline/{PLAN}/finalize-review/finalize-review.receipt.md"
            ))
        }
        fn launches(&self) -> PathBuf {
            self.sandbox.path().join("launches.txt")
        }
        fn captured_spec(&self) -> PathBuf {
            self.sandbox.path().join("captured-spec.md")
        }
        pub(super) fn launch_count(&self) -> usize {
            std::fs::read_to_string(self.launches())
                .map(|text| text.lines().count())
                .unwrap_or(0)
        }

        fn set_routing(&self, json: &str) {
            std::fs::write(self.home().join(".gal/config/config.json"), json).unwrap();
        }
        pub(super) fn route_auditor_to_fake(&self) {
            self.set_routing(
                r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"AUDITOR":{"executor":"agy"}}}}"#,
            );
        }
        pub(super) fn executor_writes(&self, body: &str) {
            std::env::set_var("MOCK_RECEIPT_WRITE_PATH", self.receipt());
            std::env::set_var("MOCK_RECEIPT_BODY", body);
        }

        fn run_with(&self, input: &Path, extra: &[&str]) -> ExitCode {
            let mut args = vec![
                "pipeline".to_string(),
                input.display().to_string(),
                "--phase".to_string(),
                "finalize-review".to_string(),
                "--workdir".to_string(),
                self.workdir().display().to_string(),
            ];
            args.extend(extra.iter().map(|s| s.to_string()));
            self.review_fixture_write_view();
            cmd_pipeline(&args)
        }
        /// Stands in for the gate, which writes the view that a review reads. A fixture
        /// state that has no selection writes none.
        fn review_fixture_write_view(&self) {
            let Ok(text) = std::fs::read_to_string(self.prompt()) else {
                return;
            };
            let work = self.workdir();
            // The view itself is untracked in a fixture without ignore rules, so the second
            // pass selects with the view present.
            for _ in 0..2 {
                if let Ok(selection) = super::super::documentation_verification::select_finalize(
                    &work,
                    &self.prompt(),
                    &text,
                ) {
                    super::super::finalize_check::review_evidence_view_write(
                        &work,
                        &self.prompt(),
                        &selection,
                        &[],
                    )
                    .expect("fixture evidence view");
                }
            }
        }
        pub(super) fn run(&self) -> ExitCode {
            self.run_with(&self.prompt(), &[])
        }

        fn prompt_bytes(&self) -> Vec<u8> {
            std::fs::read(self.prompt()).unwrap()
        }
        fn prompt_string(&self) -> String {
            String::from_utf8(self.prompt_bytes()).unwrap()
        }
    }

    impl ReviewFixture {
        fn pin_host(&self) {
            let path = self
                .workdir()
                .join(format!(".dev/pipeline/{PLAN}/preflight.receipt.md"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                "host: claude\ndispatch_mode: host-subagent\nrun_id: run-1\n",
            )
            .unwrap();
        }

        fn open_host(&self) -> dispatch::host_attempt_state::HostAttemptState {
            self.pin_host();
            let before = self.prompt_bytes();
            assert_eq!(
                self.run_with(&self.prompt(), &["--dispatch", "host-subagent"]),
                ExitCode::Success
            );
            assert_eq!(self.prompt_bytes(), before);
            assert_eq!(self.launch_count(), 0);
            let dir = self.workdir().join(format!(
                ".dev/pipeline/{PLAN}/finalize-review/host-attempts"
            ));
            let path = std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .find(|path| path.extension().is_some_and(|ext| ext == "json"))
                .unwrap();
            let id = path.file_stem().unwrap().to_str().unwrap();
            dispatch::host_attempt_state::HostAttemptState::load(&path, id).unwrap()
        }

        fn host_session(&self, state: &dispatch::host_attempt_state::HostAttemptState) -> String {
            let dir = self.home().join(".claude/projects/demo/session/subagents");
            std::fs::create_dir_all(&dir).unwrap();
            let user = serde_json::json!({"type":"user", "cwd":self.workdir(),
                "timestamp":state.started_at, "message":{"content":state.attempt_id}});
            let assistant = serde_json::json!({"type":"assistant", "message":{
                "model":state.model, "content":[{"type":"tool_use", "name":"Read"}]}});
            std::fs::write(
                dir.join("agent-reviewer.jsonl"),
                format!("{user}\n{assistant}\n"),
            )
            .unwrap();
            std::fs::write(
                dir.join("agent-reviewer.meta.json"),
                r#"{"agentType":"general-purpose"}"#,
            )
            .unwrap();
            let reference =
                dispatch::host_session::HostSessionRef::parse("claude:reviewer").unwrap();
            dispatch::host_session::verify(
                &reference,
                &self.workdir(),
                &self.home(),
                &state.started_at,
                &state.attempt_id,
                FINALIZE_REVIEW_PHASE,
                projection::ORCHESTRATED_ONLY_GOLEM_NAMES,
            )
            .expect("valid host session fixture");
            "claude:reviewer".into()
        }

        fn close_host(
            &self,
            state: &dispatch::host_attempt_state::HostAttemptState,
            independence: &str,
        ) -> ExitCode {
            let session = self.host_session(state);
            std::fs::write(self.receipt(), review_body("host review", independence)).unwrap();
            self.run_with(
                &self.prompt(),
                &["--close", &state.attempt_id, "--session", &session],
            )
        }
    }

    #[test]
    fn finalize_review_host_open_preserves_prompt() {
        let f = ReviewFixture::new();
        let state = f.open_host();
        assert_eq!(state.phase, FINALIZE_REVIEW_PHASE);
        assert_eq!(state.task, FINALIZE_REVIEW_PHASE);
        assert_eq!(state.tier.as_deref(), Some("standard"));
        assert!(std::fs::read_to_string(state.log_path)
            .unwrap()
            .contains("terminal_state:  started"));
    }

    #[test]
    fn finalize_review_host_close_places_review_and_completes() {
        let f = ReviewFixture::new();
        let state = f.open_host();
        assert_eq!(
            f.close_host(&state, "DEGRADED_HOST_SUBAGENT"),
            ExitCode::Success
        );
        assert_eq!(block_count(&f.prompt_string()), 1);
        assert!(f
            .prompt_string()
            .contains("Review Independence: DEGRADED_HOST_SUBAGENT"));
        let log = std::fs::read_to_string(&state.log_path).unwrap();
        assert!(log.contains("terminal_state:  completed"), "{log}");
    }

    #[test]
    fn finalize_review_host_close_write_failure_retains_custody_and_releases_mutex() {
        let f = ReviewFixture::new();
        let state = f.open_host();
        let prompt_before = f.prompt_bytes();
        let write_failure_path = state.prompt.with_extension("md.tmp");
        std::fs::create_dir(&write_failure_path).unwrap();

        assert_eq!(
            f.close_host(&state, "DEGRADED_HOST_SUBAGENT"),
            ExitCode::Error
        );
        assert_eq!(f.prompt_bytes(), prompt_before);
        let log = std::fs::read_to_string(&state.log_path).unwrap();
        assert!(log.contains("terminal_state:  started"), "{log}");
        let review_claim = f
            .workdir()
            .join(".dev/pipeline")
            .join(PLAN)
            .join(FINALIZE_REVIEW_PHASE)
            .join("host-attempts")
            .join(format!("{}.close-claim", state.attempt_id));
        assert!(
            review_claim.exists(),
            "a possible prompt write must retain the close claim"
        );

        let task_scope = recorded_form(&f.workdir())
            .join(".dev/pipeline")
            .join(PLAN)
            .join(FINALIZE_REVIEW_PHASE);
        let custody_lock = state
            .acquire_custody_lock_at(&task_scope)
            .expect("CLOSE must release its mutex after possible-write failure");
        drop(custody_lock);

        let locks = f.workdir().join(dispatch::dispatch::LEASE_ROOT);
        for lock_dir in [locks.clone(), locks.join("prompt-writers")] {
            let owned_lease_remains = std::fs::read_dir(lock_dir)
                .unwrap()
                .flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .any(|contents| contents.contains(&format!("owner_token={}", state.attempt_id)));
            assert!(
                owned_lease_remains,
                "possible prompt write must retain attempt leases"
            );
        }
        assert!(state.snapshot_path.exists());
        std::fs::remove_dir(&write_failure_path).unwrap();
    }

    fn reject_host_independence(independence: &str) {
        let f = ReviewFixture::new();
        let state = f.open_host();
        let before = f.prompt_bytes();
        assert_eq!(f.close_host(&state, independence), ExitCode::Error);
        assert_eq!(f.prompt_bytes(), before);
        let log = std::fs::read_to_string(&state.log_path).unwrap();
        assert!(!log.contains("terminal_state:  completed"), "{log}");
        assert!(log.contains("terminal_state:  started"), "{log}");
        assert!(
            !state
                .manifest_path()
                .unwrap()
                .with_extension("close-claim")
                .exists(),
            "rejected placement must release the close claim"
        );
        let locks = f.workdir().join(dispatch::dispatch::LEASE_ROOT);
        let receipt_lease_retained = std::fs::read_dir(&locks)
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .any(|contents| contents.contains(&format!("owner_token={}", state.attempt_id)));
        let prompt_lease_retained = std::fs::read_dir(locks.join("prompt-writers"))
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .any(|contents| contents.contains(&format!("owner_token={}", state.attempt_id)));
        assert!(
            receipt_lease_retained,
            "receipt lease must remain owned by the attempt"
        );
        assert!(
            prompt_lease_retained,
            "prompt lease must remain owned by the attempt"
        );
        assert!(
            state.snapshot_path.exists(),
            "snapshot lease artifact must remain available for retry"
        );
    }

    #[test]
    fn finalize_review_host_close_rejects_full() {
        reject_host_independence("full");
    }

    #[test]
    fn finalize_review_host_close_rejects_same_runtime() {
        reject_host_independence("DEGRADED_SAME_RUNTIME");
    }

    #[test]
    fn finalize_review_host_pin_keeps_auditor_route_full() {
        let f = ReviewFixture::new();
        f.pin_host();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("routed", "full"));
        assert_eq!(
            f.run_with(&f.prompt(), &["--dispatch", "host-subagent"]),
            ExitCode::Success
        );
        assert_eq!(f.launch_count(), 1);
        assert!(f.prompt_string().contains("Review Independence: full"));
        let before = f.prompt_bytes();
        f.executor_writes(&review_body("wrong independence", "DEGRADED_HOST_SUBAGENT"));
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.launch_count(), 2);
        assert_eq!(f.prompt_bytes(), before);
    }

    #[test]
    fn finalize_review_host_absent_route_and_pin_stays_not_wired() {
        let f = ReviewFixture::new();
        let before = f.prompt_bytes();
        assert_eq!(f.run(), ExitCode::NotWired);
        assert_eq!(f.prompt_bytes(), before);
        assert_eq!(f.launch_count(), 0);
    }

    fn block_count(prompt: &str) -> usize {
        prompt.matches("### Finalize Review ").count()
    }

    #[test]
    fn both_input_forms_place_one_scoped_review_and_leave_everything_else() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        let prompt_before = f.prompt_string();
        let source_before = std::fs::read(f.source()).unwrap();

        f.executor_writes(&review_body("first pass", "full"));
        assert_eq!(f.run(), ExitCode::Success);
        let first = f.prompt_string();
        assert_eq!(block_count(&first), 1);
        assert!(first.starts_with(prompt_before.trim_end()), "{first}");
        assert!(first.contains("Findings: first pass"));
        assert!(first.contains("PROMPT-ARCH-REVIEW-SENTINEL"));
        assert_eq!(std::fs::read(f.source()).unwrap(), source_before);
        assert!(
            !f.coordinator().exists(),
            "a review never creates a coordinator"
        );
        assert_eq!(f.launch_count(), 1);

        let log_dir = f
            .workdir()
            .join(format!(".dev/pipeline/{PLAN}/finalize-review"));
        let completed = std::fs::read_dir(&log_dir)
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .any(|text| text.contains("terminal_state:  completed"));
        assert!(
            completed,
            "no completed attempt log under {}",
            log_dir.display()
        );

        f.executor_writes(&review_body("second pass", "full"));
        assert_eq!(f.run_with(&f.source(), &[]), ExitCode::Success);
        let second = f.prompt_string();
        assert_eq!(block_count(&second), 1);
        assert!(second.contains("Findings: second pass"));
        assert!(!second.contains("Findings: first pass"));
        assert!(second.starts_with(prompt_before.trim_end()), "{second}");
        assert!(second.contains("PROMPT-ARCH-REVIEW-SENTINEL"));
        assert_eq!(std::fs::read(f.source()).unwrap(), source_before);
        assert_eq!(f.launch_count(), 2);
    }

    #[test]
    fn executor_input_is_the_bounded_fragment_and_permitted_sections_only() {
        let f = ReviewFixture::new();
        std::fs::write(f.workdir().join(".gitignore"), ".dev/pipeline/\n").unwrap();
        git_in(&f.workdir(), &["add", ".gitignore"]);
        git_in(&f.workdir(), &["commit", "-qm", "ignore review artifacts"]);
        git_in(&f.workdir(), &["branch", "-f", "main", "HEAD"]);
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        assert_eq!(f.run(), ExitCode::Success);

        let spec = std::fs::read_to_string(f.captured_spec()).unwrap();
        let head = git_capture_in(&f.workdir(), &["rev-parse", "HEAD"]);
        assert!(spec.contains(&format!("HEAD: {head}")));
        let contract = spec
            .split_once("## Finalize Review Contract")
            .unwrap()
            .1
            .split("## Write-Back Instruction")
            .next()
            .unwrap();
        assert!(contract.contains(&format!("{head}..{head}")));
        assert!(contract.contains("Selection binding: "));
        for needed in [
            "REVIEWER-FRAGMENT-SENTINEL",
            "SOURCE-GOAL-SENTINEL",
            "R1 — first requirement",
            "It lands.",
            "| PROBE-A | unit |",
            "Evidence view: path=.dev/pipeline/demo-plan/finalize-review/evidence-view.md sha256=",
            "finalize-review.receipt.md",
        ] {
            assert!(spec.contains(needed), "spec lacks {needed}");
        }
        for forbidden in [
            "PROMPT-GOAL-SENTINEL",
            "PROMPT-STATUS-SENTINEL",
            "PROMPT-HANDOFF-SENTINEL",
            "PROMPT-TEST-RESULT-SENTINEL",
            "PROMPT-ARCH-REVIEW-SENTINEL",
            "SOURCE-APPROVAL-SENTINEL",
            "SOURCE-REVIEW-SENTINEL",
            "ORCHESTRATOR-DISPATCH-STEP",
            "ORCHESTRATOR-REPAIR-STEP",
            "Affected Files",
            "Task Goal",
            "golem-auditor",
        ] {
            assert!(!spec.contains(forbidden), "spec leaks {forbidden}");
        }
    }

    #[test]
    fn finalize_review_rejects_revision_move_before_placement() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let before = f.prompt_bytes();
        let work = f.workdir();
        PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                git_in(
                    &work,
                    &["commit", "--allow-empty", "-qm", "integration moved"],
                );
            }));
        });
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.prompt_bytes(), before);
        assert_eq!(f.launch_count(), 1);
    }

    #[test]
    fn finalize_review_rejects_integration_move_with_unchanged_head() {
        let f = ReviewFixture::new();
        git_in(&f.workdir(), &["checkout", "-b", "review-work"]);
        git_in(
            &f.workdir(),
            &["commit", "--allow-empty", "-qm", "review work"],
        );
        git_in(&f.workdir(), &["branch", "-f", "main", "HEAD~1"]);
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let before = f.prompt_bytes();
        let work = f.workdir();
        let head = git_capture_in(&work, &["rev-parse", "HEAD"]);
        PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                // The integration branch takes the reviewed commit, so the common base moves.
                git_in(&work, &["update-ref", "refs/heads/main", "HEAD"]);
            }));
        });
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(git_capture_in(&f.workdir(), &["rev-parse", "HEAD"]), head);
        assert_eq!(f.prompt_bytes(), before);
        assert_eq!(f.launch_count(), 1);
    }

    #[test]
    fn unsupported_arguments_and_missing_pairs_stop_before_launch() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let prompt_before = f.prompt_bytes();
        let task = tid(1);
        let raw_spec = f.workdir().join("raw-task-spec.md");
        std::fs::write(&raw_spec, "## Task Goal\n\nRaw.\n").unwrap();

        assert_eq!(f.run_with(&f.prompt(), &["--task", &task]), ExitCode::Usage);
        assert_eq!(f.run_with(&f.prompt(), &["--fix"]), ExitCode::Usage);
        assert_eq!(
            f.run_with(&f.prompt(), &["--receipt", "elsewhere.md"]),
            ExitCode::Usage
        );
        assert_eq!(f.run_with(&raw_spec, &[]), ExitCode::Usage);
        assert_eq!(
            f.run_with(&f.prompt(), &["--require-codex-stop-v1"]),
            ExitCode::Usage
        );

        let moved_source = f.workdir().join("moved-source.md");
        std::fs::rename(f.source(), &moved_source).unwrap();
        assert_eq!(f.run(), ExitCode::Error);
        std::fs::rename(&moved_source, f.source()).unwrap();
        let moved_prompt = f.workdir().join("moved.prompt.md");
        std::fs::rename(f.prompt(), &moved_prompt).unwrap();
        assert_eq!(f.run_with(&f.source(), &[]), ExitCode::Error);
        std::fs::rename(&moved_prompt, f.prompt()).unwrap();

        assert_eq!(f.launch_count(), 0, "no executor may start");
        assert_eq!(f.prompt_bytes(), prompt_before);
        assert!(!f.coordinator().exists());
    }

    #[test]
    fn phase_validation_accepts_the_new_phase_and_keeps_the_old_ones() {
        assert_eq!(validate_pipeline_phase("finalize-review"), Ok(()));
        assert_eq!(validate_pipeline_phase("Finalize-Review"), Ok(()));
        for phase in ["implement", "test", "audit"] {
            assert_eq!(validate_pipeline_phase(phase), Ok(()));
        }
        assert!(validate_pipeline_phase("investigate").is_err());
        let message = validate_pipeline_phase("review").unwrap_err();
        assert!(message.contains("finalize-review"), "{message}");
        let argv = |phase: &str| -> Vec<String> {
            ["pipeline", "p.prompt.md", "--phase", phase]
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        assert!(requests_finalize_review(&argv("FINALIZE-REVIEW")));
        assert!(!requests_finalize_review(&argv("audit")));
    }

    #[test]
    fn coordinator_binding_is_verified_never_rewritten() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let prompt_before = f.prompt_bytes();

        let worktree = std::fs::canonicalize(
            super::super::pipeline_execution::resolve_worktree_root(&f.workdir()),
        )
        .unwrap();
        let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let good = super::super::pipeline_driver::coordinator_execution_binding(
            PLAN,
            &worktree,
            &executable,
        )
        .unwrap();
        let write_coordinator = |binding: pipeline::coordinator::ExecutionBinding| -> Vec<u8> {
            let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
                PLAN,
                "prompt-hash",
                tid(1),
                "implement",
            );
            state.execution_binding = Some(binding);
            let bytes = serde_json::to_vec_pretty(&state).unwrap();
            std::fs::create_dir_all(f.coordinator().parent().unwrap()).unwrap();
            std::fs::write(f.coordinator(), &bytes).unwrap();
            bytes
        };

        let mut wrong = good.clone();
        wrong.executable_sha256 = "0".repeat(64);
        let wrong_bytes = write_coordinator(wrong);
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.launch_count(), 0);
        assert_eq!(f.prompt_bytes(), prompt_before);
        assert_eq!(std::fs::read(f.coordinator()).unwrap(), wrong_bytes);

        std::fs::write(f.coordinator(), b"{ not json").unwrap();
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.launch_count(), 0);

        let good_bytes = write_coordinator(good);
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(f.launch_count(), 1);
        assert_eq!(std::fs::read(f.coordinator()).unwrap(), good_bytes);
    }

    #[test]
    fn invalid_receipts_never_reach_the_prompt() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        std::fs::create_dir_all(f.workdir().join("crates/fake/src")).unwrap();
        std::fs::write(
            f.workdir().join("crates/fake/src/lib.rs"),
            "fn real_probe() {}\n",
        )
        .unwrap();
        let prompt_before = f.prompt_bytes();
        let good = review_body("none", "full");
        let cases: Vec<(&str, String)> = vec![
            ("empty receipt", String::new()),
            ("no heading first", format!("Preface\n\n{good}")),
            (
                "wrong independence value",
                review_body("none", "DEGRADED_SAME_RUNTIME"),
            ),
            ("blank independence value", review_body("none", "")),
            (
                "duplicate independence line",
                format!("{good}Review Independence: full\n"),
            ),
            (
                "missing independence line",
                good.replace("Review Independence: full\n", ""),
            ),
            (
                "malformed cell",
                good.replacen("PASS — reviewed against the diff", "PASS", 1),
            ),
            ("short table", good.replace(ROW, "")),
            (
                "unresolved citation",
                good.replacen(
                    "PASS — reviewed against the diff",
                    "PASS — `missing_probe_name` proves it",
                    1,
                ),
            ),
            (
                "task heading",
                good.replace(
                    "### Finalize Review 2026-10-08",
                    &format!("### [{}] 2026-10-08", tid(1)),
                ),
            ),
            (
                "heading escape",
                format!("{good}\n## Tasks\n\n- [ ] injected\n"),
            ),
        ];
        let expected_launches = cases.len();
        for (label, body) in cases {
            f.executor_writes(&body);
            assert_ne!(f.run(), ExitCode::Success, "{label} must not succeed");
            assert_eq!(
                f.prompt_bytes(),
                prompt_before,
                "{label} changed the prompt"
            );
        }
        assert_eq!(f.launch_count(), expected_launches);

        f.executor_writes(&good.replacen(
            "PASS — reviewed against the diff",
            "PASS — `real_probe` proves it",
            1,
        ));
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(block_count(&f.prompt_string()), 1);
    }

    #[test]
    fn a_stale_receipt_and_missing_session_evidence_never_place_a_review() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        let prompt_before = f.prompt_bytes();

        // A receipt left by an earlier attempt is removed before launch, so an
        // executor that writes nothing cannot inherit it.
        std::fs::create_dir_all(f.receipt().parent().unwrap()).unwrap();
        std::fs::write(f.receipt(), review_body("stale", "full")).unwrap();
        assert_ne!(f.run(), ExitCode::Success);
        assert_eq!(f.prompt_bytes(), prompt_before);

        f.executor_writes(&review_body("none", "full"));
        let payload = f.sandbox.path().join("payload.txt");
        std::fs::write(&payload, "plain text with no session object\n").unwrap();
        std::env::set_var("MOCK_PAYLOAD_FILE", &payload);
        assert_ne!(f.run(), ExitCode::Success);
        assert_eq!(f.prompt_bytes(), prompt_before);
    }

    #[test]
    fn a_receipt_changed_after_dispatch_is_refused() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("original", "full"));
        let prompt_before = f.prompt_bytes();
        let receipt = f.receipt();
        let tampered = review_body("tampered", "full");
        PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::write(&receipt, tampered).unwrap();
            }));
        });
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.prompt_bytes(), prompt_before);
        assert!(
            dispatch::dispatch::acquire_prompt_writer_lease(
                &f.workdir(),
                &f.prompt(),
                None,
                "attempt-after-tamper"
            )
            .is_err(),
            "unverified receipt evidence must keep prompt ownership"
        );
    }

    #[test]
    fn a_failing_review_is_delivered_without_counting_as_approval() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        let failing = review_body("BLOCKING: R1 is not met", "full").replacen(
            "R1 | PASS — reviewed",
            "R1 | FAIL — not met, reviewed",
            1,
        );
        f.executor_writes(&failing);
        assert_eq!(f.run(), ExitCode::Success);
        let placed = f.prompt_string();
        assert_eq!(block_count(&placed), 1);
        assert!(placed.contains("FAIL — not met"));
        assert!(placed.contains("BLOCKING: R1 is not met"));
        let (head, _) = placed.split_once("### Finalize Review ").unwrap();
        assert!(prompt_text().starts_with(head.trim_end()));
    }

    #[test]
    fn only_an_absent_route_may_degrade() {
        let f = ReviewFixture::new();
        let prompt_before = f.prompt_bytes();

        assert_eq!(f.run(), ExitCode::NotWired);
        f.set_routing(
            r#"{"executorRouting":{"executors":{"agy":"m"},"pipeline":{"CODER":{"executor":"agy"}}}}"#,
        );
        assert_eq!(f.run(), ExitCode::NotWired);

        for (label, json) in [
            ("invalid JSON", "{ not json"),
            (
                "pipeline not an object",
                r#"{"executorRouting":{"pipeline":5}}"#,
            ),
            (
                "selected entry malformed",
                r#"{"executorRouting":{"executors":{},"pipeline":{"AUDITOR":5}}}"#,
            ),
            (
                "executor missing from PATH",
                r#"{"executorRouting":{"executors":{},"pipeline":{"AUDITOR":{"executor":"gal-no-such-review-executor"}}}}"#,
            ),
        ] {
            f.set_routing(json);
            assert_eq!(f.run(), ExitCode::Error, "{label} must stop, not degrade");
        }
        assert_eq!(f.launch_count(), 0);
        assert_eq!(f.prompt_bytes(), prompt_before);
    }

    #[test]
    fn a_review_that_writes_no_receipt_stops_without_fallback() {
        let f = ReviewFixture::new();
        f.set_routing(
            r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"AUDITOR":{"executor":"agy","timeoutSecs":1}}}}"#,
        );
        let prompt_before = f.prompt_bytes();
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.prompt_bytes(), prompt_before);
        assert_eq!(f.launch_count(), 1);
    }

    fn fixed_run_and_chains(
        f: &ReviewFixture,
    ) -> (String, super::super::usage_capture::PlanChains) {
        use super::super::usage_capture as capture;
        let common = super::super::usage::git_common_dir_in(&f.workdir()).unwrap();
        let worktree = super::super::pipeline_execution::resolve_worktree_root(
            &std::fs::canonicalize(f.workdir()).unwrap(),
        );
        let prompt = std::fs::canonicalize(f.prompt()).unwrap();
        let run = capture::plan_evidence_run_id(&common, &worktree, &prompt);
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        let chains = capture::read_plan_chains(
            &store,
            &run,
            &capture::evidence_path_text(&worktree),
            &capture::evidence_path_text(&prompt),
            PLAN,
        )
        .unwrap();
        (run, chains)
    }

    fn record_files(f: &ReviewFixture, prefix: &str) -> Vec<PathBuf> {
        fn walk(dir: &Path, prefix: &str, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, prefix, found);
                } else if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".record.json"))
                {
                    found.push(path);
                }
            }
        }
        let common = super::super::usage::git_common_dir_in(&f.workdir()).unwrap();
        let mut found = Vec::new();
        walk(&common.join("gal/evidence/v1"), prefix, &mut found);
        found
    }

    #[test]
    fn required_finalize_publication_pairs_expected_and_route_before_the_launch() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(f.launch_count(), 1);
        let (run, chains) = fixed_run_and_chains(&f);
        assert!(run.starts_with("plan-evidence-"));
        let events = &chains[&("finalize-review".to_string(), "finalize-review".to_string())];
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].source_kind, "attempt-expected");
        assert_eq!(events[0].source_version, "2");
        assert_eq!(events[0].content["scope_kind"], "lifecycle");
        assert_eq!(events[0].content["required"], true);
        assert!(events[0].content["previous_event_id"].is_null());
        assert_eq!(events[1].source_kind, "route-disposition");
        assert_eq!(events[1].content["kind"], "provider_dispatch");
        assert_eq!(events[1].content["expected_event_id"], events[0].event_id);
        assert_eq!(events[1].content["resolved_mode"], "routed");
        assert_eq!(events[1].content["effective_route"]["executor"], "agy");
        let digest = events[1].content["route_sha256"].as_str().unwrap();
        assert!(digest.starts_with("sha256:") && digest.len() == 71);
        assert!(!f
            .workdir()
            .join(format!(".dev/pipeline/{PLAN}/preflight.receipt.md"))
            .exists());
    }

    #[test]
    fn required_finalize_publication_failure_launches_nothing() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(f.launch_count(), 1);
        let files = record_files(&f, "expected-");
        assert_eq!(files.len(), 1);
        std::fs::write(&files[0], b"{\"corrupt\":true}").unwrap();
        let prompt_before = f.prompt_bytes();
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.launch_count(), 1, "a failed publication must not launch");
        assert_eq!(f.prompt_bytes(), prompt_before);
        assert_eq!(record_files(&f, "expected-").len(), 1);
    }

    #[test]
    fn launch_uses_the_route_frozen_before_publication() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let config = f.home().join(".gal/config/config.json");
        AFTER_REQUIRED_PUBLICATION_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::write(
                    config,
                    r#"{"executorRouting":{"executors":{},"pipeline":{"AUDITOR":{"executor":"gal-no-such-review-executor","model":"x"}}}}"#,
                )
                .unwrap();
            }));
        });
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(f.launch_count(), 1, "the frozen route is the one launched");
        let (_, chains) = fixed_run_and_chains(&f);
        let events = &chains[&("finalize-review".to_string(), "finalize-review".to_string())];
        assert_eq!(events[1].content["effective_route"]["executor"], "agy");
    }

    #[test]
    fn no_routing_finalize_records_a_positive_text_disposition_and_no_expected() {
        let f = ReviewFixture::new();
        assert_eq!(f.run(), ExitCode::NotWired);
        assert_eq!(f.launch_count(), 0);
        let (_, chains) = fixed_run_and_chains(&f);
        let events = &chains[&("finalize-review".to_string(), "finalize-review".to_string())];
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source_kind, "route-disposition");
        assert_eq!(events[0].content["kind"], "text_dispatch");
        assert_eq!(events[0].content["required"], false);
        assert_eq!(events[0].content["reason"], "no-routing");
        assert!(events[0].attempt_id.is_none());
        assert!(events[0].content["expected_event_id"].is_null());
        assert!(events[0].content["effective_route"].is_null());
        assert_eq!(
            events[0].content["authority_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
        assert_eq!(
            events[0].content["result_binding"]["phase"],
            "finalize-review"
        );
        assert_eq!(
            events[0].content["result_binding"]["result_section"],
            "Review Results"
        );
    }

    #[test]
    fn replayed_expected_publication_does_not_authorize_a_launch() {
        use super::super::usage_capture as capture;
        let f = ReviewFixture::new();
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(&f.workdir(), PLAN).unwrap();
        let scope = required_scope(
            &custody,
            &f.workdir(),
            &f.prompt(),
            "lifecycle",
            FINALIZE_REVIEW_PHASE,
            FINALIZE_REVIEW_PHASE,
        )
        .unwrap();
        let route = capture::ProviderRoute {
            resolved_mode: "routed".into(),
            host_identity: None,
            effective_route: None,
            route_sha256: None,
            reason: "configured-route".into(),
        };
        capture::publish_provider_attempt(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "attempt-one",
            &route,
        )
        .unwrap();
        // A second publication of the same attempt id never carries a new sequence, so it
        // cannot replay and cannot authorize a launch.
        assert!(capture::publish_provider_attempt(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            "attempt-one",
            &route,
        )
        .is_err());
    }

    #[test]
    fn host_open_publishes_a_route_digest_under_the_pinned_run() {
        use super::super::usage_capture as capture;
        let f = ReviewFixture::new();
        let state = f.open_host();
        let common = super::super::usage::git_common_dir_in(&f.workdir()).unwrap();
        let worktree = super::super::pipeline_execution::resolve_worktree_root(
            &std::fs::canonicalize(f.workdir()).unwrap(),
        );
        let prompt = std::fs::canonicalize(f.prompt()).unwrap();
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        let chains = capture::read_plan_chains(
            &store,
            "run-1",
            &capture::evidence_path_text(&worktree),
            &capture::evidence_path_text(&prompt),
            PLAN,
        )
        .unwrap();
        let events = &chains[&(
            FINALIZE_REVIEW_PHASE.to_string(),
            FINALIZE_REVIEW_PHASE.to_string(),
        )];
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0].attempt_id.as_deref(),
            Some(state.attempt_id.as_str())
        );
        assert_eq!(events[1].content["resolved_mode"], "host-subagent");
        let digest = events[1].content["route_sha256"].as_str().unwrap();
        let route = &events[1].content["effective_route"];
        assert_eq!(digest, host_route_sha256(route));
        assert!(digest.starts_with("sha256:") && digest.len() == 71);
    }

    #[test]
    fn a_refused_placement_keeps_the_fixed_evidence_identity_and_an_unmoved_control_places() {
        use super::super::usage_capture as capture;
        {
            let f = ReviewFixture::new();
            f.route_auditor_to_fake();
            f.executor_writes(&review_body("none", "full"));
            let before = f.prompt_bytes();
            let work = f.workdir();
            let head = git_capture_in(&work, &["rev-parse", "HEAD"]);
            PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    git_in(&work, &["commit", "--allow-empty", "-qm", "moved"]);
                }));
            });
            assert_eq!(f.run(), ExitCode::Error);
            assert_eq!(f.prompt_bytes(), before);
            let (run, chains) = fixed_run_and_chains(&f);
            assert!(run.starts_with("plan-evidence-"));
            let events = &chains[&(
                FINALIZE_REVIEW_PHASE.to_string(),
                FINALIZE_REVIEW_PHASE.to_string(),
            )];
            assert_eq!(events.len(), 2, "the published pair survives the refusal");
            assert_eq!(events[0].content["commit"], head);
            capture::verify_chain(events).unwrap();
        }
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let head = git_capture_in(&f.workdir(), &["rev-parse", "HEAD"]);
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(block_count(&f.prompt_string()), 1);
        let (run, chains) = fixed_run_and_chains(&f);
        assert!(run.starts_with("plan-evidence-"));
        let events = &chains[&(
            FINALIZE_REVIEW_PHASE.to_string(),
            FINALIZE_REVIEW_PHASE.to_string(),
        )];
        assert_eq!(events[0].content["commit"], head);
    }

    #[test]
    fn publication_holds_custody_against_a_contender_until_the_run_ends() {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let workdir = f.workdir();
        let contender_refused = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = contender_refused.clone();
        AFTER_REQUIRED_PUBLICATION_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                seen.set(Some(
                    super::super::pipeline_driver::OperationCustody::acquire(&workdir, PLAN)
                        .is_err(),
                ));
            }));
        });
        assert_eq!(f.run(), ExitCode::Success);
        assert_eq!(
            contender_refused.get(),
            Some(true),
            "a contender must be refused while the published attempt runs"
        );
        assert!(
            super::super::pipeline_driver::OperationCustody::acquire(&f.workdir(), PLAN).is_ok(),
            "custody is released after the run"
        );
    }

    #[test]
    fn unpinned_manual_finalize_keeps_its_fixed_identity_and_adds_no_pin_or_host_authority() {
        use super::super::usage_capture as capture;
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        assert_eq!(f.run(), ExitCode::Success);
        let (run, chains) = fixed_run_and_chains(&f);
        assert!(chains.contains_key(&(
            FINALIZE_REVIEW_PHASE.to_string(),
            FINALIZE_REVIEW_PHASE.to_string()
        )));
        let scope = f.workdir().join(format!(".dev/pipeline/{PLAN}"));
        assert!(!scope.join("preflight.receipt.md").exists());
        assert!(!scope
            .join(FINALIZE_REVIEW_PHASE)
            .join("host-attempts")
            .exists());
        assert!(record_files(&f, "pinned-").is_empty());
        let common = super::super::usage::git_common_dir_in(&f.workdir()).unwrap();
        let worktree = super::super::pipeline_execution::resolve_worktree_root(
            &std::fs::canonicalize(f.workdir()).unwrap(),
        );
        let prompt = std::fs::canonicalize(f.prompt()).unwrap();
        let store = pipeline::report::EvidenceStore::open(&common).unwrap();
        assert!(capture::read_pin_bindings(
            &store,
            &run,
            &capture::evidence_path_text(&worktree),
            &capture::evidence_path_text(&prompt),
            PLAN
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn fixed_identity_ignores_head_and_prompt_changes() {
        let f = ReviewFixture::new();
        let custody =
            super::super::pipeline_driver::OperationCustody::acquire(&f.workdir(), PLAN).unwrap();
        let first = required_scope(
            &custody,
            &f.workdir(),
            &f.prompt(),
            "lifecycle",
            FINALIZE_REVIEW_PHASE,
            FINALIZE_REVIEW_PHASE,
        )
        .unwrap();
        let mut text = f.prompt_string();
        text.push_str("\nExtra line.\n");
        std::fs::write(f.prompt(), text).unwrap();
        git_in(&f.workdir(), &["add", "."]);
        git_in(&f.workdir(), &["commit", "-q", "-m", "move head"]);
        let second = required_scope(
            &custody,
            &f.workdir(),
            &f.prompt(),
            "lifecycle",
            FINALIZE_REVIEW_PHASE,
            FINALIZE_REVIEW_PHASE,
        )
        .unwrap();
        assert_eq!(first.key.run_id, second.key.run_id);
        assert_ne!(first.facts.commit, second.facts.commit);
        assert_ne!(first.facts.prompt_sha256, second.facts.prompt_sha256);
    }

    // Review exclusion of a branch with two or more plans.

    impl ReviewFixture {
        /// Names the landing branch `main`, which the plans of this fixture declare by default.
        fn exclusion_main(&self) {
            git_in(&self.workdir(), &["branch", "-M", "main"]);
        }

        /// Starts the branch `name` at `main` and checks it out.
        fn exclusion_branch(&self, name: &str) {
            let work = self.workdir();
            git_in(&work, &["checkout", "-q", "main"]);
            git_in(&work, &["checkout", "-q", "-b", name]);
        }

        fn exclusion_commit(&self, message: &str) -> String {
            let work = self.workdir();
            git_in(&work, &["commit", "-q", "--allow-empty", "-m", message]);
            git_capture_in(&work, &["rev-parse", "HEAD"])
        }

        /// Writes the plan `slug` with one checked task for each `(task, note)` and commits it.
        fn exclusion_plan(&self, slug: &str, notes: &[(&str, &str)]) -> String {
            let work = self.workdir();
            let lines: Vec<String> = notes
                .iter()
                .map(|(task, sha)| format!("- [x] {task} — done. *({sha})*"))
                .collect();
            std::fs::write(
                work.join(format!(".dev/plans/{slug}.md")),
                source_plan_text(),
            )
            .unwrap();
            std::fs::write(
                work.join(format!(".dev/plans/{slug}.prompt.md")),
                prompt_text().replace(
                    &format!("- [x] {} — finished work", tid(1)),
                    &lines.join("\n"),
                ),
            )
            .unwrap();
            git_in(&work, &["add", ".dev/plans"]);
            self.exclusion_commit(&format!("record {slug}"))
        }

        fn exclusion_merge(&self, branch: &str) {
            git_in(
                &self.workdir(),
                &[
                    "merge",
                    "--no-ff",
                    "-q",
                    "-m",
                    &format!("merge {branch}"),
                    branch,
                ],
            );
        }

        /// Starts the branch `feature` at `main` and merges the member branches into it.
        fn exclusion_integrate(&self, branches: &[&str]) {
            self.exclusion_branch("feature");
            for branch in branches {
                self.exclusion_merge(branch);
            }
        }

        /// The plans `alpha` and `beta`, each developed on its own branch from `main` with one task
        /// commit and one record commit, and merged into `feature`. Returns the commits of alpha
        /// and of beta, each as the task commit followed by the record commit.
        fn exclusion_two_plans(&self) -> (Vec<String>, Vec<String>) {
            self.exclusion_main();
            self.exclusion_branch("alpha-work");
            let task = self.exclusion_commit("alpha task");
            let record = self.exclusion_plan("alpha", &[(&tid(1), &task)]);
            let alpha = vec![task, record];
            self.exclusion_branch("beta-work");
            let task = self.exclusion_commit("beta task");
            let record = self.exclusion_plan("beta", &[(&tid(1), &task)]);
            let beta = vec![task, record];
            self.exclusion_integrate(&["alpha-work", "beta-work"]);
            (alpha, beta)
        }

        /// The review spec of the plan `slug`, built as the dispatcher builds it.
        fn exclusion_spec(&self, slug: &str) -> Result<String, String> {
            let work = self.workdir();
            let pair = PlanPair {
                prompt: work.join(format!(".dev/plans/{slug}.prompt.md")),
                source: work.join(format!(".dev/plans/{slug}.md")),
            };
            let text = std::fs::read_to_string(&pair.prompt).unwrap();
            // The gate writes the view, which is untracked here, so the second pass sees it.
            for _ in 0..2 {
                if let Ok(selection) = super::super::documentation_verification::select_finalize(
                    &work,
                    &pair.prompt,
                    &text,
                ) {
                    super::super::finalize_check::review_evidence_view_write(
                        &work,
                        &pair.prompt,
                        &selection,
                        &[],
                    )
                    .expect("fixture evidence view");
                }
            }
            build_finalize_review_spec(&pair, &work, slug, "receipt.md", true)
                .map(|(spec, ..)| spec)
        }

        /// The commits that the review spec of `slug` excludes, sorted.
        fn exclusion_excluded(&self, slug: &str) -> Vec<String> {
            let spec = self.exclusion_spec(slug).unwrap();
            let line = spec
                .lines()
                .find_map(|line| line.strip_prefix("Excluded member commits: "))
                .unwrap_or_else(|| panic!("no Excluded member commits line: {spec}"));
            line.split_whitespace()
                .filter(|word| *word != "none")
                .map(str::to_owned)
                .collect()
        }
    }

    fn sorted(commits: &[&Vec<String>]) -> Vec<String> {
        let mut all: Vec<String> = commits
            .iter()
            .flat_map(|part| part.iter().cloned())
            .collect();
        all.sort();
        all
    }

    fn spec_line(spec: &str, prefix: &str) -> String {
        spec.lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix} line: {spec}"))
            .to_owned()
    }

    #[test]
    fn finalize_review_exclusion_holds_other_member_commits() {
        let f = ReviewFixture::new();
        let (alpha, beta) = f.exclusion_two_plans();
        assert_eq!(f.exclusion_excluded("alpha"), sorted(&[&beta]));
        assert_eq!(f.exclusion_excluded("beta"), sorted(&[&alpha]));
    }

    #[test]
    fn finalize_review_exclusion_tail_fix_belongs_to_its_member() {
        let f = ReviewFixture::new();
        f.exclusion_main();
        f.exclusion_branch("alpha-work");
        let task = f.exclusion_commit("alpha task");
        let record = f.exclusion_plan("alpha", &[(&tid(1), &task)]);
        // A fix after the last note, before alpha merges into the landing branch.
        let fix = f.exclusion_commit("alpha fix");
        let alpha = vec![task, record, fix];
        f.exclusion_branch("beta-work");
        let task = f.exclusion_commit("beta task");
        let record = f.exclusion_plan("beta", &[(&tid(1), &task)]);
        let beta = vec![task, record];
        f.exclusion_integrate(&["alpha-work", "beta-work"]);
        // The fix is a commit of alpha only, so beta leaves it to alpha and alpha reviews it.
        assert_eq!(f.exclusion_excluded("beta"), sorted(&[&alpha]));
        assert_eq!(f.exclusion_excluded("alpha"), sorted(&[&beta]));
    }

    #[test]
    fn finalize_review_exclusion_commit_after_both_merges_is_reviewed_by_both() {
        let f = ReviewFixture::new();
        let (alpha, beta) = f.exclusion_two_plans();
        // A commit on the integration branch after both merges has both notes as ancestors.
        let integration = f.exclusion_commit("integration fix");
        for (target, other) in [("alpha", &beta), ("beta", &alpha)] {
            let excluded = f.exclusion_excluded(target);
            assert_eq!(excluded, sorted(&[other]), "{target}");
            assert!(!excluded.contains(&integration), "{target}");
        }
    }

    #[test]
    fn finalize_review_exclusion_out_of_order_tasks() {
        let f = ReviewFixture::new();
        f.exclusion_main();
        // The second task commit sits on a side branch, so it is not an ancestor of the first.
        f.exclusion_branch("side");
        let later = f.exclusion_commit("alpha side task");
        f.exclusion_branch("alpha-work");
        let earlier = f.exclusion_commit("alpha task");
        f.exclusion_merge("side");
        // The last task line of the document names the commit that precedes the other one.
        let record = f.exclusion_plan("alpha", &[(&tid(1), &later), (&tid(2), &earlier)]);
        f.exclusion_branch("beta-work");
        let task = f.exclusion_commit("beta task");
        f.exclusion_plan("beta", &[(&tid(1), &task)]);
        f.exclusion_integrate(&["alpha-work", "beta-work"]);
        let excluded = f.exclusion_excluded("beta");
        for commit in [&later, &earlier, &record] {
            assert!(excluded.contains(commit), "{commit}: {excluded:?}");
        }
    }

    #[test]
    fn finalize_review_exclusion_keeps_merge_commits() {
        let f = ReviewFixture::new();
        f.exclusion_main();
        f.exclusion_branch("side");
        f.exclusion_commit("alpha side task");
        f.exclusion_branch("alpha-work");
        let task = f.exclusion_commit("alpha task");
        f.exclusion_merge("side");
        // A note after the merge reaches the merge commit, so only --no-merges keeps it out.
        let after = f.exclusion_commit("alpha task after the merge");
        f.exclusion_plan("alpha", &[(&tid(1), &task), (&tid(2), &after)]);
        f.exclusion_branch("beta-work");
        let task = f.exclusion_commit("beta task");
        f.exclusion_plan("beta", &[(&tid(1), &task)]);
        f.exclusion_integrate(&["alpha-work", "beta-work"]);
        let merges: Vec<String> = git_capture_in(&f.workdir(), &["rev-list", "--merges", "HEAD"])
            .lines()
            .map(str::to_owned)
            .collect();
        // The merge inside alpha-work and the two merges into the integration branch.
        assert_eq!(merges.len(), 3, "{merges:?}");
        for target in ["alpha", "beta"] {
            let excluded = f.exclusion_excluded(target);
            assert!(!excluded.is_empty(), "{target}");
            assert!(
                merges.iter().all(|merge| !excluded.contains(merge)),
                "{target}: {excluded:?}"
            );
        }
    }

    #[test]
    fn finalize_review_exclusion_unrelated_landing_keeps_the_spec() {
        let f = ReviewFixture::new();
        f.exclusion_two_plans();
        let before = f.exclusion_spec("alpha").unwrap();
        // A commit that has nothing to do with the plans lands on the landing branch.
        let work = f.workdir();
        git_in(&work, &["checkout", "-q", "main"]);
        f.exclusion_commit("unrelated work");
        git_in(&work, &["checkout", "-q", "feature"]);
        let after = f.exclusion_spec("alpha").unwrap();
        for prefix in ["Excluded member commits: ", "Selection binding: "] {
            assert_eq!(spec_line(&before, prefix), spec_line(&after, prefix));
        }
    }

    #[test]
    fn finalize_review_exclusion_member_commit_landing_refuses_placement() {
        let f = ReviewFixture::new();
        f.exclusion_two_plans();
        let before = f.exclusion_spec("beta").unwrap();
        let work = f.workdir();
        // The commits of alpha land on the landing branch while the review runs.
        git_in(&work, &["checkout", "-q", "main"]);
        f.exclusion_merge("alpha-work");
        git_in(&work, &["checkout", "-q", "feature"]);
        let after = f.exclusion_spec("beta").unwrap();
        // Placement compares the Selection binding line of the dispatched spec with a new one and
        // refuses when they differ, so the moved common base is what stops the old review.
        assert_ne!(
            spec_line(&before, "Selection binding: "),
            spec_line(&after, "Selection binding: ")
        );
        // Alpha landed, so beta is the only plan of the branch and its spec has no line.
        assert!(!after.contains("Excluded member commits:"), "{after}");
    }

    #[test]
    fn finalize_review_exclusion_interleaved_history_stops() {
        let f = ReviewFixture::new();
        f.exclusion_main();
        f.exclusion_branch("alpha-work");
        let task = f.exclusion_commit("alpha task");
        f.exclusion_plan("alpha", &[(&tid(1), &task)]);
        // Beta is stacked on alpha, so its note commit has the note of alpha as an ancestor.
        git_in(&f.workdir(), &["checkout", "-q", "-b", "beta-work"]);
        let task = f.exclusion_commit("beta task");
        f.exclusion_plan("beta", &[(&tid(1), &task)]);
        f.exclusion_integrate(&["alpha-work", "beta-work"]);
        for slug in ["alpha", "beta"] {
            let error = f.exclusion_spec(slug).unwrap_err();
            assert!(
                error.contains("BLOCKER finalize-multi-plan-invalid")
                    && error.contains("interleave"),
                "{slug}: {error}"
            );
        }
    }

    #[test]
    fn finalize_review_exclusion_landed_note_claims_no_tail_commit() {
        let f = ReviewFixture::new();
        f.exclusion_main();
        // One task of alpha has already landed, so its note is an ancestor of the whole branch.
        let landed = f.exclusion_commit("alpha task that landed");
        f.exclusion_branch("alpha-work");
        let open = f.exclusion_commit("alpha open task");
        let record = f.exclusion_plan("alpha", &[(&tid(1), &landed), (&tid(2), &open)]);
        let alpha = vec![open, record];
        f.exclusion_branch("beta-work");
        let task = f.exclusion_commit("beta task");
        let record = f.exclusion_plan("beta", &[(&tid(1), &task)]);
        let fix = f.exclusion_commit("beta fix");
        let beta = vec![task, record, fix];
        // A commit on the integration branch before any merge has no open note as an ancestor.
        f.exclusion_branch("feature");
        let before_merges = f.exclusion_commit("integration work before the merges");
        f.exclusion_merge("alpha-work");
        f.exclusion_merge("beta-work");
        // The landed note must not make alpha claim the fix of beta or the commit before the merges.
        let for_alpha = f.exclusion_excluded("alpha");
        assert_eq!(for_alpha, sorted(&[&beta]));
        assert!(!for_alpha.contains(&before_merges));
        // No member claims that commit, so beta reviews it too.
        let for_beta = f.exclusion_excluded("beta");
        assert_eq!(for_beta, sorted(&[&alpha]));
        assert!(!for_beta.contains(&before_merges));
    }

    #[test]
    fn finalize_review_exclusion_single_plan_has_no_line() {
        let f = ReviewFixture::new();
        let spec = f.exclusion_spec(PLAN).unwrap();
        assert!(!spec.contains("Excluded member commits:"), "{spec}");
    }
}
