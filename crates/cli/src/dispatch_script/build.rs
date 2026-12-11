//! Dispatch-block constructors: golem/intent/bound/offload blocks + the entry-point
//! `build_dispatch_block` dispatcher. Composes `super::model`.

use super::model::*;
use crate::commands::pipeline_preflight::{read_host_mode, HostMode};
use crate::commands::run_state::preflight_pin::read_pin;
use dispatch::host_session::HostKind;
use dispatch::routing::{
    resolve_one_shot_route, resolve_worker_route, HostRouteCapability, ResolvedOneShotRoute,
    RoutingTable, SelectedRoute, WorkerRoute,
};
use dispatch::stage::{DispatchMode, Phase};
use pipeline::preflight_pin::{DispatchMode as PinMode, PinError};

/// Returns `(supports_model_selection, supports_effort_selection)` for a host name.
fn host_capability_flags(host: &str) -> (bool, bool) {
    match HostKind::parse(host) {
        Some(HostKind::Claude) => (true, false),
        Some(HostKind::Codex) => (true, true),
        Some(HostKind::OpenCode | HostKind::Copilot | HostKind::Agy) | None => (false, false),
    }
}

/// Build a golem dispatch block for the direct (non-pipeline) case. ACTION mirrors
/// gal.ps1 L950-957: when extra dispatch tokens are present they are echoed (joined);
/// otherwise the awaiting-instruction form. The pipeline-context ACTION + metadata and
/// the OFFLOAD path builders.
pub fn golem_block(golem: &str, mode: &str, dispatch_tokens: &[String]) -> DispatchBlock {
    let action = if dispatch_tokens.is_empty() {
        format!("Invoke {golem} — awaiting user instruction.")
    } else {
        dispatch_tokens.join(" ")
    };
    let mut b = DispatchBlock::new();
    b.push("ROLE", golem)
        .push("MODE", mode)
        .push("ACTION", action)
        .push("ON_COMPLETE", REPORT_TO_USER);
    b
}

/// Base `(ACTION, ON_COMPLETE)` for a subcommand intent (gal.ps1 L887-904), or `None`
/// if `intent` is not one of `init`/`research`/`deep-research`/`pipeline`.
pub fn intent_base(intent: &str) -> Option<(&'static str, &'static str)> {
    match intent {
        "init" => Some((
            "Initialize .dev/ for the target repo, then surface the manual next step.",
            "Tell the user to review .dev/project.md, then invoke /gal status for next steps.",
        )),
        "research" => Some((
            "Dispatch three research workers (WORKER_0/WORKER_1/WORKER_2) in parallel for structured investigation, then have ORCHESTRATOR compare, adjudicate, check, and document their findings.",
            "Synthesize findings and surface RESEARCH_COMPLETE to the user.",
        )),
        "deep-research" => Some((
            "Dispatch three research workers (WORKER_0/WORKER_1/WORKER_2) in parallel for multi-source investigation with cross-review, then have ORCHESTRATOR compare, adjudicate, check, and document their findings with independent reference verification.",
            "Synthesize findings, verify references, and surface RESEARCH_COMPLETE to the user.",
        )),
        "pipeline" => Some((
            "Load and follow the /gal-pipeline procedure (this selects the procedure, NOT immediate phase execution): pass the Entry-Latch preflight, then dispatch each phase with `gal dispatch-script … '#file:<prompt>'` (single-quote the token in PowerShell) to chain implement → test → audit using config.json#executorRouting for multi-vendor AI assignment.",
            "Report the pipeline outcome. After a verified goal the pipeline runs /gal finalize itself, so report the landing only with its finalize evidence. If an Owner Acceptance row or a required gate stops the run, report that exact stop and the next human step instead. Standalone /gal finalize is for explicit entry or recovery.",
        )),
        _ => None,
    }
}

/// Build a subcommand-intent dispatch block (gal.ps1 L910-935) under the zero-config
/// routing baseline (no `config.json#executorRouting` entries). Locked test seam —
/// callers that hold a real `RoutingTable` (`build_dispatch_block`) must use
/// `intent_block_routed` instead so research/deep-research resolve worker actions
/// against the actual routing table rather than the zero-config default.
#[allow(dead_code)] // zero-config convenience wrapper; exercised directly by tests.rs,
                    // production callers go through `intent_block_routed` via `build_dispatch_block`.
pub fn intent_block(intent: &str) -> Option<DispatchBlock> {
    intent_block_routed(intent, &RoutingTable::default())
}

/// One `WORKER_<n>` field's ACTION value: `routed` names the headless CLI dispatch,
/// `subagent` (worker #0 always, or workers #1/#2 with no routed executor) instructs
/// the orchestrator to spawn an isolated native subagent — never the current session
/// researching itself.
fn worker_action(worker: u32, resolved: &WorkerRoute) -> String {
    if resolved.route.is_some() {
        format!("Run: gal research --worker {worker}.")
    } else {
        format!(
            "Spawn an isolated native subagent (worker {worker}) under plugins/gal-core/agents/golem-researcher.agent.md to research independently."
        )
    }
}

/// Routing-aware subcommand-intent block builder. For `research`/`deep-research`, adds
/// one `WORKER_0`/`WORKER_1`/`WORKER_2` field (resolved via `resolve_worker_route`
/// against `routing`) plus an `ORCHESTRATOR` compare/adjudicate/check/document step —
/// replacing the single self-directed skill-activation `ACTION`. Other intents are
/// unaffected.
pub fn intent_block_routed(intent: &str, routing: &RoutingTable) -> Option<DispatchBlock> {
    let (base_action, on_complete) = intent_base(intent)?;
    let mut b = DispatchBlock::new();
    b.push("COMMAND", intent)
        .push("ACTION", base_action.to_string());
    if matches!(intent, "research" | "deep-research") {
        for worker in 0u32..3 {
            let resolved = resolve_worker_route(worker, routing);
            b.push(
                &format!("WORKER_{worker}"),
                worker_action(worker, &resolved),
            );
        }
        b.push(
            "ORCHESTRATOR",
            "Compare, adjudicate, check, and document the findings from all three workers.",
        );
    }
    b.push("ON_COMPLETE", on_complete);
    Some(b)
}
/// `PIPELINE_CONTEXT_FILES` list (gal.ps1 L343-348) — repo `.dev/project.md` +
/// `.dev/state.md` + active plan + source plan, de-duplicated, `; `-joined. Forward
/// slashes (platform-consistent); `repo_root` is forward-slash form.
fn pipeline_context_files(
    repo_root: &str,
    active_plan: Option<&str>,
    source_plan: Option<&str>,
) -> String {
    let mut files: Vec<String> = vec![
        format!("{repo_root}/.dev/project.md"),
        format!("{repo_root}/.dev/state.md"),
    ];
    for p in [active_plan, source_plan].into_iter().flatten() {
        if !p.is_empty() && !files.contains(&p.to_string()) {
            files.push(p.to_string());
        }
    }
    files.join("; ")
}

/// Push the pipeline-phase metadata fields onto `block` (port of
/// `Get-PipelineDispatchMetadata`, gal.ps1 L302-353). Empty/None fields are dropped by
/// `DispatchBlock::push` (Write-Dispatch parity). `repo_root` is forward-slash form.
pub fn push_pipeline_metadata(
    block: &mut DispatchBlock,
    phase: &str,
    context_carry_supported: bool,
    state: &StateContext,
    repo_root: &str,
) {
    let context_mode = if context_carry_supported && phase != "implement" {
        "delta"
    } else {
        "full"
    };
    block
        .push(
            "CONTEXT_CARRY",
            if context_carry_supported {
                "true"
            } else {
                "false"
            },
        )
        .push("PIPELINE_CONTEXT_MODE", context_mode);
    if context_mode == "full" {
        // Plan-derived fields (ACTIVE_EXECUTION_PROMPT/SOURCE_PLAN/STATUS_*/CONVENTION_HINTS)
        // are non-empty only with an active plan; in the idle case they drop out.
        let active = state.active_plan_path.as_deref();
        block.push("ACTIVE_EXECUTION_PROMPT", active.unwrap_or_default());
        block.push(
            "WORKFLOW_STATE",
            state.workflow_state.clone().unwrap_or_default(),
        );
        block.push(
            "PIPELINE_CONTEXT_FILES",
            pipeline_context_files(repo_root, active, None),
        );
    }
}

/// Build a bound (pipeline-phase) golem dispatch block (gal.ps1 L959-982). ACTION =
/// "Invoke {golem} for pipeline phase '{phase}'." when no remaining tokens.
pub fn bound_golem_block(
    golem: &str,
    phase: &str,
    task_scope: &str,
    fix_mode: bool,
    context_carry_supported: bool,
    state: &StateContext,
    repo_root: &str,
) -> DispatchBlock {
    let mut b = DispatchBlock::new();
    b.push("ROLE", golem)
        .push("MODE", "bound")
        .push(
            "ACTION",
            format!("Invoke {golem} for pipeline phase '{phase}'."),
        )
        .push("ON_COMPLETE", REPORT_TO_USER)
        .push("DISPATCH_KIND", "pipeline-phase")
        .push("PIPELINE_PHASE", phase)
        .push("TASK_SCOPE", task_scope);
    if fix_mode {
        b.push("FIX_MODE", "true");
    }
    push_pipeline_metadata(&mut b, phase, context_carry_supported, state, repo_root);
    b
}
const BYPASS_PERMISSION_WARNING: &str = "SECURITY: headless executor runs with --dangerously-skip-permissions or --allow-all. Full trust of secondary CLI filesystem access. Enable only in a trusted local environment.";

fn unreadable_preflight_block() -> DispatchBlock {
    let mut block = error_block("preflight receipt unreadable");
    block.push("ERROR", "preflight receipt unreadable");
    block
}

/// Bounded spawn reference shared by the Codex and Claude SPAWN instructions. The spawned
/// agent reads the whole spec file at `spec_path` itself, so the spawn payload never
/// carries the spec body. Placeholders are filled from the published attempt manifest.
const HOST_SPAWN_REFERENCE: &str = "Bounded reference. spec_path: <published spec_path>. attempt_id: <attempt-id>. phase: <phase>. task: <task>. allowed_files: <allowed files from the published spec>. receipt_path: <receipt path from the published spec>. write_back: write the receipt at receipt_path as the spec instructs. Read the whole spec file at spec_path before acting, and follow it. Final reply: at most 15 lines with the outcome and receipt path, plus the first error with file and line range on failure. Do not include file contents, diffs, or passing-test output.";

/// Appended to the implement SPAWN instruction under the `thin` host mode.
const THIN_SELF_CHECK_LOOP: &str = " Thin self-check loop: after the edits, run `cargo check -p <crate> --message-format=short` for each changed crate, then run `gal test-run --mode affected --base <Task Base Commit> --head HEAD`, where the Task Base Commit is the value recorded in the execution prompt Status. Fix any failures and repeat the loop for at most three rounds. Report the final result truthfully, even when a failure remains. Make no commit, no push, and no edit to the execution prompt.";

/// The ACTION text of a host-subagent block.
const HOST_ACTION: &str = "OPEN, then SPAWN with the published spec and accepted model policy in fresh context, wait for final agent completion, then CLOSE. On native tool rejection or unsupported model/effort STOP without substitution or CLOSE. On timeout or unfinished agent STOP and do not CLOSE. Do not role-play the phase or launch an external CLI executor.";

/// Appended to the test ACTION text under the `thin` host mode.
const THIN_TEST_SKIP: &str =
    "When OPEN prints `TEST_RECEIPT: gal-test-entry`, skip SPAWN and CLOSE.";

/// `thin` guidance applies only when the preflight receipt holds a valid host-subagent pin and the
/// `thin` host mode. A failed receipt can keep the host mode without a valid pin, so the pin is
/// checked first.
fn thin_host_mode(prompt: &str, repo_root: &str) -> bool {
    let path = std::path::Path::new(prompt);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::Path::new(repo_root).join(path)
    };
    read_pin(&path).is_ok_and(|pin| pin.dispatch_mode == PinMode::HostSubagent)
        && read_host_mode(&path) == HostMode::Thin
}

/// Native tool instructions use the immutable attempt published by OPEN as their
/// model-policy source. Values in angle brackets are filled from that output.
#[allow(clippy::too_many_arguments)]
pub(super) fn host_subagent_block(
    golem: &str,
    phase: &str,
    task: &str,
    prompt: &str,
    repo_root: &str,
    host: &str,
    fix: bool,
    tier: Option<&str>,
    tier_reason: Option<&str>,
    one_shot: Option<&dispatch::routing::OneShotRouteRequest>,
) -> Result<DispatchBlock, String> {
    // Reuse the executable argument validation and receipt scope of OFFLOAD.
    let target = OffloadTarget {
        role: golem.into(),
        executor: host.into(),
        model: String::new(),
        effort: None,
    };
    offload_block(&target, phase, task, prompt, repo_root, fix)?;
    let receipt = pipeline::support::receipt_path::resolve_receipt_path(
        Some(std::path::Path::new(prompt)),
        Some(task),
        format!("{task}-{phase}.receipt.md"),
    )?;
    let spec = receipt
        .parent()
        .ok_or("host attempt scope unavailable")?
        .join("host-attempts/<attempt-id>.spec.md");
    let mut command = ExecutableAction {
        executable: "gal.exe".into(),
        args: vec![
            "pipeline".into(),
            prompt.into(),
            "--phase".into(),
            phase.into(),
            "--task".into(),
            task.into(),
            "--workdir".into(),
            repo_root.into(),
        ],
    };
    if fix {
        command.args.push("--fix".into());
    }
    let mut open = command.clone();
    open.args
        .extend(["--dispatch".into(), "host-subagent".into()]);
    let mut host_route_display = None;
    if let Some(request) = one_shot {
        if request.executor.is_some() {
            return Err("one-shot --executor cannot replace a host-subagent dispatch".into());
        }
        let mut request = request.clone();
        if request.host_subagent.is_none() {
            request.host_subagent = Some(host.to_owned());
        }
        let capability = HostRouteCapability {
            host: host.to_owned(),
            model: request.model.clone(),
            effort: request.effort.clone(),
            supports_model_selection: host_capability_flags(host).0,
            supports_effort_selection: host_capability_flags(host).1,
        };
        let resolved =
            resolve_one_shot_route(&request, &RoutingTable::default(), Some(&capability))
                .map_err(|error| error.to_string())?;
        let ResolvedOneShotRoute::Host(binding) = resolved else {
            return Err("host-subagent route did not resolve to a host-native action".into());
        };
        let route = binding.route();
        open.args.extend(["--host-subagent".into(), host.into()]);
        if let Some(model) = request.model.as_deref() {
            open.args.extend(["--model".into(), model.into()]);
        }
        if let Some(effort) = request.effort.as_deref() {
            open.args.extend(["--effort".into(), effort.into()]);
        }
        host_route_display = Some(format!(
            "host={} model={} effort={}",
            route.host,
            route.model,
            route.effort.as_deref().unwrap_or("(default)")
        ));
    }
    if let (Some(tier), Some(reason)) = (tier, tier_reason) {
        if tier.contains(['\r', '\n']) || reason.contains(['\r', '\n']) {
            return Err("host tier override must be a single line".into());
        }
        open.args.extend([
            "--tier".into(),
            tier.into(),
            "--tier-reason".into(),
            reason.into(),
        ]);
    }
    command.args.extend([
        "--close".into(),
        "<attempt-id>".into(),
        "--session".into(),
        format!("{host}:<ref>"),
    ]);
    let guarded = ExecutableAction {
        executable: "gal.exe".into(),
        args: vec![
            "pipeline".into(),
            prompt.into(),
            "--require-codex-stop-v1".into(),
            r#"{"kind":"resume_host_subagent","binding":<exact driver-emitted binding>}"#.into(),
        ],
    };
    let thin = thin_host_mode(prompt, repo_root);
    let mut spawn = match HostKind::parse(host).ok_or("preflight receipt unreadable")? {
        HostKind::Codex => format!(
            r#"Call collaboration.spawn_agent with {{agent_type: "default", task_name: "<attempt-id>", message: "{reference}", fork_turns: "none", model: "<MODEL>", reasoning_effort: "<EFFORT>"}}. Copy model and reasoning_effort from HOST_SUBAGENT_ATTEMPT. Explicit inherit omits model and reasoning_effort overrides. Omit reasoning_effort when effort=none."#,
            reference = HOST_SPAWN_REFERENCE
        ),
        HostKind::Claude => format!(
            r#"Use the Agent tool with subagent_type: "general-purpose", model: "<MODEL>", and prompt: "{reference}". Copy the accepted model from HOST_SUBAGENT_ATTEMPT. Include effort only when supported and configured. Explicit inherit omits model and effort overrides."#,
            reference = HOST_SPAWN_REFERENCE
        ),
        HostKind::OpenCode => format!(
            r#"Use the task tool with subagent_type: "general", and prompt: "{reference}". Take the child sessionID from the task tool result and record it as opencode:<ref> in CLOSE. The model always inherits from the parent session."#,
            reference = HOST_SPAWN_REFERENCE
        ),
        HostKind::Copilot => format!(
            r#"Use the task tool with subagent_type: "general-purpose", mode: "sync", and prompt: "{reference}". Then read COPILOT_AGENT_SESSION_ID in the shell and record it as copilot:<ref> in CLOSE. The model always inherits from the parent session."#,
            reference = HOST_SPAWN_REFERENCE
        ),
        HostKind::Agy => format!(
            r#"Use define_subagent to define a subagent type with TypeName and Role, then call invoke_subagent with that TypeName and prompt: "{reference}". Take the child conversationId from the invoke_subagent result and record it as agy:<ref> in CLOSE. The model always inherits from the parent session."#,
            reference = HOST_SPAWN_REFERENCE
        ),
    };
    if thin && matches!(Phase::from_str(phase), Ok(Phase::Implement)) {
        spawn.push_str(THIN_SELF_CHECK_LOOP);
    }
    let action = if thin && matches!(Phase::from_str(phase), Ok(Phase::Test)) {
        format!("{HOST_ACTION} {THIN_TEST_SKIP}")
    } else {
        HOST_ACTION.to_owned()
    };
    let mut block = DispatchBlock::new();
    block.push("ROLE", golem)
        .push("MODE", "bound")
        .push("HOST_SUBAGENT", "native")
        .push("DISPATCH_MODE", "host-subagent")
        .push("HOST", host)
        .push("ONE_SHOT_ROUTE", host_route_display.unwrap_or_default())
        .push("DISPATCH_KIND", "pipeline-phase")
        .push("PIPELINE_PHASE", phase)
        .push("TASK_SCOPE", task)
        .push("TASK_SPEC", format!("{} (use the published manifest spec_path for this attempt)", forward_slash(&spec)))
        .push("RECEIPT_PATH", forward_slash(&receipt))
        .push("CONTEXT", "fresh")
        .push("TIER", "Copy tier= from HOST_SUBAGENT_ATTEMPT after OPEN.")
        .push("MODEL", "Copy model= from HOST_SUBAGENT_ATTEMPT after OPEN.")
        .push("EFFORT", "Copy effort= from HOST_SUBAGENT_ATTEMPT after OPEN.")
        .push("SPAWN", spawn)
        .push("FORBIDDEN_AGENTS", "golem-implementer, golem-tester, golem-auditor")
        .push("OPEN", format!("Run: {}. Optional --tier <tier> requires --tier-reason <reason>. Read the published attempt ID and spec path plus HOST_SUBAGENT_ATTEMPT before spawning. STOP if OPEN fails or its output is incomplete.", open.render()))
        .push("CLOSE", format!("Require final agent completion before CLOSE. Read profile from the published attempt manifest. For legacy_interactive run: {}. Substitute the exact published attempt ID and returned native session reference. For guarded codex_stop_v1 use: {} with kind resume_host_subagent and the exact binding emitted by the driver after durable checkpoint publication. Never fabricate the binding or use legacy --close/--session for a guarded attempt.", command.render(), guarded.render()))
        .push("ACTION", action)
        .push("ON_COMPLETE", format!("Record Dispatch: phase={phase} task={task} role={} executor=host-subagent host={host} model=<model> tier=<tier> effort=<effort> state=<state> session_id={host}:<ref> log=<path> attempt_id=<attempt-id> using validated CLOSE evidence, preserving all emitted fields. Write Verification Independence: DEGRADED_HOST_SUBAGENT in the execution prompt. Only completed validated evidence permits phase advancement.", Phase::from_str(phase).map_err(|e| e.to_string())?.role()));
    if fix {
        block.push("FIX_MODE", "true");
    }
    Ok(block)
}

/// Resolved OFFLOAD target: the phase role plus the routed executor + model + effort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffloadTarget {
    pub role: String,
    pub executor: String,
    pub model: String,
    pub effort: Option<String>,
}

/// Flatten a config/invocation-derived value to one logical line: CR and LF collapse
/// to a space so an embedded newline can never forge an extra `KEY: value` field when
/// interpolated into a dispatch block or marker line.
fn single_line(value: &str) -> String {
    value.replace(['\r', '\n'], " ")
}

/// Decide whether a pipeline-phase dispatch should offload, composing
/// `Phase::role` + the routing table (gal.ps1 L994-999). Returns `None` (→ regular
/// text dispatch, shell-parity fallback) when the phase is invalid or no executor is
/// routed for the role.
pub fn resolve_offload_target(phase: &str, routing: &RoutingTable) -> Option<OffloadTarget> {
    let role = Phase::from_str(phase).ok()?.role();
    let entry = routing.get(role)?;
    if entry.executor.is_empty() {
        return None;
    }
    Some(OffloadTarget {
        role: role.to_string(),
        executor: entry.executor.clone(),
        model: entry.model.clone(),
        effort: entry.effort.clone(),
    })
}

/// Build the headless OFFLOAD dispatch block (self-contained `gal pipeline`
/// with a deterministic receipt contract). `dispatch_target` is the explicit plan/prompt
/// path that `gal pipeline` materializes the per-(task,phase) spec from — it is the
/// single source of truth (the router only emits OFFLOAD when a plan token resolved);
/// `repo_root` is forward-slash form. There is no generated-spec fallback: the dispatch
/// never points at a path GAL has not guaranteed exists.
pub fn offload_block(
    target: &OffloadTarget,
    phase: &str,
    task_scope: &str,
    dispatch_target: &str,
    repo_root: &str,
    fix_mode: bool,
) -> Result<DispatchBlock, String> {
    offload_block_with_route_args(
        target,
        phase,
        task_scope,
        dispatch_target,
        repo_root,
        fix_mode,
        &[],
    )
}

fn offload_block_with_route_args(
    target: &OffloadTarget,
    phase: &str,
    task_scope: &str,
    dispatch_target: &str,
    repo_root: &str,
    fix_mode: bool,
    route_args: &[String],
) -> Result<DispatchBlock, String> {
    let model_display = if target.model.is_empty() {
        "(default)".to_string()
    } else {
        single_line(&target.model)
    };
    let effort_display = match target.effort.as_deref() {
        Some(e) if !e.is_empty() => single_line(e),
        _ => "(default)".to_string(),
    };
    let executor_display = single_line(&target.executor);
    let task_scope_display = single_line(task_scope);
    if dispatch_target.trim().is_empty()
        || !dispatch_target.ends_with(".md")
        || repo_root.trim().is_empty()
        || dispatch_target.contains(['\r', '\n'])
        || repo_root.contains(['\r', '\n'])
        || task_scope.trim().is_empty()
        || task_scope.contains(['\r', '\n'])
        || phase.contains(['\r', '\n'])
    {
        return Err(
            "OFFLOAD requires a Markdown prompt path, valid task and phase, and non-empty workdir"
                .to_string(),
        );
    }
    Phase::from_str(phase).map_err(|_| format!("unsupported OFFLOAD phase '{phase}'"))?;
    let receipt = pipeline::support::receipt_path::resolve_receipt_path(
        Some(std::path::Path::new(dispatch_target)),
        Some(task_scope),
        format!("{task_scope}-{phase}.receipt.md"),
    )?;
    let executable_action = ExecutableAction {
        executable: "gal.exe".to_string(),
        args: [
            "pipeline".to_string(),
            dispatch_target.to_string(),
            "--phase".to_string(),
            phase.to_string(),
            "--task".to_string(),
            task_scope.to_string(),
            "--workdir".to_string(),
            repo_root.to_string(),
            "--receipt".to_string(),
            receipt.to_string_lossy().replace('\\', "/"),
        ]
        .into_iter()
        .chain(if fix_mode {
            vec!["--fix".to_string()]
        } else {
            vec![]
        })
        .chain(route_args.iter().cloned())
        .collect(),
    };
    let action = format!(
        "Run: {}. The single gal binary reads routing, assembles and dispatches the executor in-process with no sibling dispatch executable, and emits a Dispatch: marker line. The explicit receipt path is scoped to this prompt and task. Exit 0 -> completed (write-back verified). Exit 1 -> no-receipt or disconnected-partial. Exit 2 -> unavailable/degraded. Follow the configured degradation rules for exit 2.",
        executable_action.render(),
    );
    let on_complete = format!(
        "Record in the execution prompt the Dispatch: marker line emitted by gal pipeline \
(phase={phase} task={task_scope_display} role={role} executor={executor_display} model={model_display} state=<state> session_id=<id> log=<path>).",
        role = target.role,
    );
    let phase_display = if fix_mode {
        format!("{phase} (fix)")
    } else {
        phase.to_string()
    };
    let report_line = format!(
        "Dispatched: {phase_display} {task_scope_display} - {role} as {executor_display}, model {model_display}, effort {effort_display}",
        role = target.role,
    );
    let mut b = DispatchBlock::new();
    b.push("COMMAND", "offload")
        .push("OFFLOAD", "headless-executor")
        .push("DISPATCH_MODE", "offload")
        .push("EXECUTOR", &executor_display)
        .push("MODEL", model_display)
        .push("EFFORT", effort_display)
        .push("ROLE", &target.role)
        .push("PIPELINE_PHASE", phase)
        .push("TASK_SCOPE", &task_scope_display)
        .push("TASK_SPEC", dispatch_target)
        .push("ACTION", action)
        .push("ON_COMPLETE", on_complete)
        .push("REPORT_LINE", report_line)
        .push("BYPASS_PERMISSION_WARNING", BYPASS_PERMISSION_WARNING);
    Ok(b)
}

/// Build an error dispatch block (`COMMAND: error` + `ACTION`).
pub fn error_block(action: &str) -> DispatchBlock {
    let mut b = DispatchBlock::new();
    b.push("COMMAND", "error").push("ACTION", action);
    b
}

fn routed_role_block(
    role: &str,
    mode: &str,
    request: &dispatch::routing::OneShotRouteRequest,
    routing: &RoutingTable,
    review_role: Option<&str>,
    remaining: &[String],
) -> Result<DispatchBlock, String> {
    let host_capability = request
        .host_subagent
        .as_deref()
        .map(|host| HostRouteCapability {
            host: host.to_owned(),
            model: None,
            effort: None,
            supports_model_selection: host_capability_flags(host).0,
            supports_effort_selection: host_capability_flags(host).1,
        });
    let resolved = resolve_one_shot_route(request, routing, host_capability.as_ref())
        .map_err(|error| error.to_string())?;
    let (action_kind, route, directive) = match &resolved {
        ResolvedOneShotRoute::Routed(binding) => {
            let route = binding.route();
            (
                "routed",
                format!(
                    "executor={} model={} effort={}",
                    route.executor,
                    route.model,
                    route.effort.as_deref().unwrap_or("(default)")
                ),
                format!(
                    "Dispatch {role} through executor '{}' with model '{}' and effort '{}'.",
                    route.executor,
                    route.model,
                    route.effort.as_deref().unwrap_or("(default)")
                ),
            )
        }
        ResolvedOneShotRoute::Host(binding) => {
            let route = binding.route();
            (
                "host-native",
                format!(
                    "host={} model={} effort={}",
                    route.host,
                    route.model,
                    route.effort.as_deref().unwrap_or("(default)")
                ),
                format!(
                    "Spawn {role} as a native {host} subagent with model '{model}' and effort '{effort}', then wait for final completion. On timeout or unfinished work, preserve the attempt and do not start a replacement.",
                    host = route.host,
                    model = route.model,
                    effort = route.effort.as_deref().unwrap_or("(default)")
                ),
            )
        }
    };
    let formal = review_role.is_some();
    let command = if formal {
        "formal-review"
    } else if role == "golem-architect" {
        "advisory-direct"
    } else {
        action_kind
    };
    let directive = if formal {
        format!(
            "Run the formal {role} review under its existing role contract and source snapshot. The orchestrator alone validates the verdict and applies planning changes. {directive}"
        )
    } else if role == "golem-architect" {
        format!(
            "Treat the architect result as advisory. It cannot write the plan or set CLEAR. {directive}"
        )
    } else {
        directive
    };
    let mut block = golem_block(role, mode, remaining);
    block
        .push("COMMAND", command)
        .push("ONE_SHOT_ROUTE", route)
        .push("ACTION", directive);
    if let Some(review_role) = review_role {
        block.push("REVIEW_ROLE", review_role);
    }
    Ok(block)
}

fn parse_review_role(tokens: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut review_role = None;
    let mut remaining = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        if tokens[index] == "--review-role" {
            if review_role.is_some() {
                return Err("duplicate --review-role".into());
            }
            let value = tokens
                .get(index + 1)
                .filter(|value| !value.is_empty() && !value.starts_with('-'))
                .ok_or("--review-role requires a value")?;
            review_role = Some(value.clone());
            index += 2;
        } else {
            remaining.push(tokens[index].clone());
            index += 1;
        }
    }
    Ok((review_role, remaining))
}

/// The entry-point dispatcher: route `intent`/tokens to the right block, composing all
/// the block builders (port of the `dispatch` branch, gal.ps1 L858-1054 — the
/// live block kinds; the dead auto-detect suggest path is intentionally omitted).
///
/// `routing` + `state` drive the OFFLOAD decision: OFFLOAD fires only with a routed
/// executor for the phase role AND an active plan to assemble the spec from; otherwise
/// the bound block is emitted (shell-parity fallback). In the idle repo state (no active
/// plan), bound is the live result.
pub fn build_dispatch_block(
    intent: &str,
    tokens: &[String],
    routing: &RoutingTable,
    state: &StateContext,
    repo_root: &str,
) -> DispatchBlock {
    if intent.eq_ignore_ascii_case("discuss") {
        return error_block(&removed_discuss_recovery(
            tokens
                .first()
                .map(String::as_str)
                .filter(|role| !role.is_empty()),
        ));
    }
    if resolve_golem(intent).is_some()
        && tokens
            .first()
            .is_some_and(|token| token.eq_ignore_ascii_case("discuss"))
    {
        return error_block(&removed_discuss_recovery(Some(intent)));
    }
    let pipeline = parse_pipeline_context(tokens);
    let finalize_branch_audit = tokens.iter().any(|t| t == "--finalize-branch-audit");

    if let Some(err) = &pipeline.error {
        return error_block(err);
    }

    let (review_role, role_tokens) = match parse_review_role(&pipeline.remaining) {
        Ok(parsed) => parsed,
        Err(error) => return error_block(&error),
    };
    if let Some(review_role) = review_role.as_deref() {
        if !matches!(
            review_role,
            "architect" | "analyst" | "designer" | "steward"
        ) {
            return error_block("--review-role must be architect, analyst, designer, or steward");
        }
        if resolve_golem(review_role).as_deref() != resolve_golem(intent).as_deref() {
            return error_block(
                "--review-role must match the dispatched role; refusing to consume an unused conditional route",
            );
        }
    }
    let route_context = if role_tokens.first().is_some_and(|token| {
        matches!(
            token.as_str(),
            "--executor" | "--host-subagent" | "--model" | "--effort" | "--"
        )
    }) {
        match parse_one_shot_dispatch_context(&role_tokens) {
            Ok(context) => context,
            Err(error) => return error_block(&error.to_string()),
        }
    } else {
        None
    };

    // Subcommand intents.
    if intent_base(intent).is_some() {
        let mut b = intent_block_routed(intent, routing).expect("intent_base matched");
        if let Some(f) = &pipeline.from {
            b.push("FROM", f);
        }
        if let Some(s) = &pipeline.stop_at {
            b.push("STOP_AT", s);
        }
        return b;
    }

    if intent == "consult-script" {
        if route_context.is_some() {
            return error_block(
                "one-shot routing cannot change the model of an in-context consult; use an isolated role call instead",
            );
        }
        let Some(role) = pipeline
            .remaining
            .first()
            .and_then(|role| resolve_golem(role))
        else {
            return error_block(
                "gal consult-script requires one of architect, analyst, designer, or releaser.",
            );
        };
        if !is_consult_capable(&role) {
            return error_block(
                "gal consult-script supports architect, analyst, designer, and releaser.",
            );
        }
        let mut block = golem_block(&role, "direct", &pipeline.remaining[1..]);
        block.push("CONSULT_MODE", "in-context");
        return block;
    }

    // Golem dispatch.
    if let Some(golem) = resolve_golem(intent) {
        let mode = golem_mode(&golem, pipeline.requested, finalize_branch_audit);
        if mode == "orchestrated-only" {
            return error_block(&format!(
                "'{golem}' is an orchestrated-only role and cannot be invoked directly. \
                 Use /gal pipeline (implementer/tester/auditor) or /gal research (researcher) instead."
            ));
        }
        if finalize_branch_audit && golem == "golem-auditor" {
            return error_block(
                "Whole-branch audit is not dispatchable through dispatch-script. \
                 Finalize dispatches its top-down review with `gal pipeline <execution-prompt> \
                 --phase finalize-review`. Finalize review runs on a host-subagent pin or the \
                 AUDITOR route.",
            );
        }
        if mode == "bound" {
            let phase = pipeline.phase.as_deref().unwrap_or("implement");
            let task_scope = pipeline.task_scope.as_deref().unwrap_or("");
            let prompt = pipeline
                .plan_path
                .as_deref()
                .or(state.active_plan_path.as_deref());
            let pin = match prompt {
                Some(prompt) => {
                    let path = std::path::Path::new(prompt);
                    let path = if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        std::path::Path::new(repo_root).join(path)
                    };
                    match read_pin(&path) {
                        Ok(pin) => Some(pin),
                        Err(PinError::Missing) => None,
                        Err(PinError::Unparseable) => return unreadable_preflight_block(),
                    }
                }
                None => None,
            };
            let parsed_phase = match Phase::from_str(phase) {
                Ok(phase) => phase,
                Err(error) => return error_block(&error.to_string()),
            };
            let selected_route = routing
                .get(parsed_phase.role())
                .filter(|route| !route.executor.is_empty())
                .cloned()
                .map(SelectedRoute::Route)
                .unwrap_or(SelectedRoute::Absent);
            let resolved = match dispatch::run::resolve_dispatch_mode(
                parsed_phase,
                &selected_route,
                pin.as_ref().map(|pin| match pin.dispatch_mode {
                    PinMode::Routed => DispatchMode::Routed,
                    PinMode::HostSubagent => DispatchMode::HostSubagent,
                }),
                pin.as_ref().and_then(|pin| pin.host.as_deref()),
            ) {
                Ok(DispatchMode::Text) if parsed_phase == Phase::FinalizeReview => {
                    return error_block(dispatch::run::FINALIZE_REVIEW_UNROUTED);
                }
                Ok(mode) => mode,
                Err(error) => return error_block(&error.0),
            };
            if resolved == DispatchMode::HostSubagent {
                let Some(prompt) = prompt else {
                    return error_block("HOST_SUBAGENT requires a plan/prompt path");
                };
                let host = pin
                    .as_ref()
                    .and_then(|pin| pin.host.as_deref())
                    .unwrap_or("");
                let mut block = host_subagent_block(
                    &golem,
                    phase,
                    task_scope,
                    prompt,
                    repo_root,
                    host,
                    pipeline.fix_mode,
                    pipeline.tier.as_deref(),
                    pipeline.tier_reason.as_deref(),
                    route_context.as_ref().map(|context| &context.request),
                )
                .unwrap_or_else(|error| error_block(&error));
                if let Some(stop_at) = &pipeline.stop_at {
                    block.push("STOP_AT", stop_at);
                }
                return block;
            }
            // OFFLOAD when a routed executor exists for the phase role. Pipeline context is
            // proven by mode==bound + a non-empty task_scope; the active-plan signal is NOT
            // re-derived from `.dev/state.md` (that narrow header-table parser made OFFLOAD
            // dormant whenever state.md used a bullet list, degrading every phase to
            // in-process role-play). The real safety gate (routing + is_available +
            // executor_readiness) lives downstream in `dispatch::run::run_dispatch`, so
            // widening this emit-gate does not weaken safety.
            if !task_scope.is_empty() {
                let base_target = resolve_offload_target(phase, routing);
                let (target, route_args, one_shot_route) = if let Some(context) =
                    route_context.as_ref()
                {
                    let Some(base) = base_target.as_ref() else {
                        return error_block(
                            "one-shot model or effort override requires an effective routed phase route",
                        );
                    };
                    if context.request.host_subagent.is_some() {
                        return error_block(
                            "host-subagent route cannot replace a routed phase route",
                        );
                    }
                    let mut request = context.request.clone();
                    if request.executor.is_none() {
                        request.executor = Some(base.executor.clone());
                    }
                    match resolve_one_shot_route(&request, routing, None) {
                        Ok(ResolvedOneShotRoute::Routed(binding)) => {
                            let route = binding.route();
                            let target = OffloadTarget {
                                role: base.role.clone(),
                                executor: route.executor.clone(),
                                model: route.model.clone(),
                                effort: route.effort.clone(),
                            };
                            let mut args = Vec::new();
                            for (name, value) in [
                                ("--executor", context.request.executor.as_deref()),
                                ("--model", context.request.model.as_deref()),
                                ("--effort", context.request.effort.as_deref()),
                            ] {
                                if let Some(value) = value {
                                    args.extend([name.to_string(), value.to_string()]);
                                }
                            }
                            let route_display = format!(
                                "executor={} model={} effort={}",
                                route.executor,
                                route.model,
                                route.effort.as_deref().unwrap_or("(default)")
                            );
                            (Some(target), args, Some(route_display))
                        }
                        Ok(ResolvedOneShotRoute::Host(_)) => {
                            return error_block(
                                "routed phase request resolved to host-native action",
                            );
                        }
                        Err(error) => return error_block(&error.to_string()),
                    }
                } else {
                    (base_target, Vec::new(), None)
                };
                if let Some(target) = target {
                    // the dispatch target must be a plan/prompt path `gal pipeline`
                    // can materialize. The pipeline phase dispatch commands thread it
                    // explicitly (SKILL); we never fall back to a generated-spec path
                    // GAL has not written. No plan token resolved → error, not a phantom.
                    match pipeline.plan_path.as_deref() {
                        Some(plan_path) => {
                            let mut block = offload_block_with_route_args(
                                &target,
                                phase,
                                task_scope,
                                plan_path,
                                repo_root,
                                pipeline.fix_mode,
                                &route_args,
                            )
                            .unwrap_or_else(|error| error_block(&error));
                            if let Some(route) = one_shot_route {
                                block.push("ONE_SHOT_ROUTE", route);
                            }
                            if let Some(stop_at) = &pipeline.stop_at {
                                block.push("STOP_AT", stop_at);
                            }
                            return block;
                        }
                        None => {
                            return error_block(
                                "OFFLOAD requires a resolvable plan/prompt path: pass the execution prompt via `'#file:<prompt>'` (single-quote it in PowerShell — a bare `#` starts a comment there and strips the token before gal sees it) or `@<prompt>` so `gal pipeline` can materialize the task spec. Refusing to emit a dispatch pointing at an unmaterialized generated-spec path.",
                            );
                        }
                    }
                }
            }
            let mut block = bound_golem_block(
                &golem,
                phase,
                task_scope,
                pipeline.fix_mode,
                true,
                state,
                repo_root,
            );
            if resolved == DispatchMode::Text {
                block.push("DISPATCH_MODE", "text")
                    .push("REPORT_LINE", format!("Dispatch: phase={phase} task={task_scope} role={} executor=none state=degraded reason=no-routing host=none", parsed_phase.role()));
            }
            return block;
        }
        // direct
        let mut b = if let Some(context) = route_context.as_ref() {
            match routed_role_block(
                &golem,
                mode,
                &context.request,
                routing,
                review_role.as_deref(),
                &context.remaining,
            ) {
                Ok(block) => block,
                Err(error) => return error_block(&error),
            }
        } else {
            golem_block(&golem, mode, &role_tokens)
        };
        if is_consult_capable(&golem) {
            b.push("ROUTING_SCOPE", "codex-native-projection-only");
            b.push(
                "ROUTING_NOTE",
                "Planning configuration feeds Codex native-agent projection only. No executor is launched. The host decides the actual model.",
            );
        }
        if let Some(source) = pipeline.plan_path.as_deref() {
            let source = source
                .strip_suffix(".prompt.md")
                .map(|stem| format!("{stem}.md"))
                .unwrap_or_else(|| source.to_owned());
            b.push("SOURCE_PLAN", &source);
            b.push("USAGE_PLAN", source);
            b.push("USAGE_BINDING", "Pass this explicit source plan to gal invoke --plan when launching the review executor. Keep this binding on every retry.");
        }
        return b;
    }

    // Unknown intent.
    error_block(&format!(
        "Unknown argument: '{intent}'. Use a subcommand (init/research/deep-research/pipeline) or a golem name."
    ))
}
