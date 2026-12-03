//! `gal finalize-check <plan-or-prompt> --receipt <path>` — finalize-internal,
//! deterministic zero-trust precondition checks.
//!
//! This subcommand is the mechanization lever for `/gal finalize`'s zero-trust
//! contract: the deterministic checks run here (in the binary) and emit a machine
//! `Receipt`, so finalize trusts the receipt rather than "the model ran it".
//! It is **finalize-internal**, not a public `/gal` control-plane command.
//!
//! Skeleton scope: argument parsing, the `Receipt` model, the exit-code contract
//! (any failed check → nonzero), and a deterministic stub receipt with no checks
//! wired yet. The individual deterministic checks land in follow-up tasks.

use super::converge_check::read_validated_bytes;
use super::dispatch::resolve_receipt_path;
use super::finalize_hygiene::{
    check_contract_roster_parity, check_doc_link_resolution, check_project_md_bound,
    check_project_source_doc_existence, check_state_bound, is_gal_source_repo, HygieneMode,
};
use super::test_engine_build::ebuild_run_contained;
use gal_engine::ExitCode;
use pipeline::task_spec::claims_table::{parse_claims, ClaimProof, ClaimRow};
use pipeline::task_spec::{l3_rows_needing_review, l3_rows_without_code_path, merge_l3_verdicts};
use regex::Regex;
use sha2::Digest;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Terminal state of a single check. Advisory checks ran and reported a
/// non-blocking finding, so they do not prevent the receipt from passing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CheckState {
    /// Ran and passed.
    Pass,
    /// Ran and reported a non-blocking finding.
    Advisory,
    /// Ran and failed.
    Fail,
    /// Could not run (e.g. no authoritative command declared); never a silent pass.
    NotRun,
}

impl CheckState {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            CheckState::Pass => "pass",
            CheckState::Advisory => "advisory",
            CheckState::Fail => "fail",
            CheckState::NotRun => "not-run",
        }
    }
}

/// One check's machine-captured outcome.
#[derive(Debug, Clone)]
pub(crate) struct CheckOutcome {
    /// Stable check id, e.g. `authoritative-command`, `commit-existence`.
    pub(crate) name: String,
    /// The command or operation performed (for audit), if any.
    pub(crate) command: Option<String>,
    pub(crate) state: CheckState,
    /// One-line summary or content hash that explains the outcome.
    pub(crate) summary: String,
}

/// The machine receipt finalize reads as its sole pass-basis. Shared by every
/// deterministic check subcommand (`boundary-check`, `converge-check`,
/// `planning-check`, `prompt-check`, `refining-check`, `pipeline-preflight`,
/// `finalize-check`) — this struct stays check-family-agnostic. Finalize's
/// full/hygiene-only mode line is rendered separately by
/// `render_finalize_receipt`, not baked in here.
#[derive(Debug, Clone, Default)]
pub(crate) struct Receipt {
    pub(crate) checks: Vec<CheckOutcome>,
}

/// Identity recorded beside deterministic gate evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReceiptEnvelope {
    pub(crate) binding_scope: String,
    pub(crate) execution_binding_sha256: String,
    pub(crate) executable_path: String,
    pub(crate) executable_sha256: String,
    pub(crate) plan_scope: Option<String>,
    pub(crate) coordinator_path: Option<String>,
    /// The success handoff that stands in for a coordinator whose live scope is gone.
    pub(crate) success_handoff: Option<String>,
}

pub(crate) fn receipt_envelope(
    scope: Option<&str>,
    _plan_path: Option<&Path>,
) -> Result<ReceiptEnvelope, String> {
    let worktree = super::pipeline_execution::current_worktree_root().map_err(|e| e.to_string())?;
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let roots = vec![
        worktree.clone(),
        executable
            .parent()
            .ok_or("executable has no parent")?
            .to_path_buf(),
    ];
    let identity = super::pipeline_execution::identify(&worktree, &executable, &roots)
        .map_err(|e| e.to_string())?;
    let executable_path = super::pipeline_execution::binding_path_text(&identity.executable);
    let worktree_root = super::pipeline_execution::binding_path_text(&identity.worktree);
    let executable_sha256 = format!(
        "{:x}",
        sha2::Sha256::digest(std::fs::read(&identity.executable).map_err(|e| e.to_string())?)
    );
    let (binding_scope, plan_scope, coordinator_path, success_handoff) =
        if let Some(scope) = scope.filter(|s| *s != "standalone") {
            let declared = scope
                .strip_prefix("coordinator:")
                .ok_or("finalize scope must be standalone or coordinator:<plan-scope>")?;
            if declared.is_empty() || declared.contains(['/', '\\']) {
                return Err("invalid coordinator plan scope".into());
            }
            let path = identity
                .worktree
                .join(".dev/pipeline")
                .join(declared)
                .join("coordinator.json");
            let (state, handoff) = match std::fs::read(&path) {
                Ok(bytes) => (
                    serde_json::from_slice::<pipeline::coordinator::CoordinatorState>(&bytes)
                        .map_err(|e| format!("coordinator malformed: {e}"))?,
                    None,
                ),
                Err(error) => {
                    let unavailable = format!("coordinator unavailable: {error}");
                    if error.kind() != std::io::ErrorKind::NotFound {
                        return Err(unavailable);
                    }
                    let handoff =
                        super::report_capture::archived_handoff_for(&path)?.ok_or(unavailable)?;
                    let state = handoff.archived_coordinator().map_err(|e| e.to_string())?;
                    (state, Some(handoff))
                }
            };
            let binding = state
                .execution_binding
                .as_ref()
                .ok_or("coordinator execution binding missing")?;
            if state.plan_scope != declared
                || binding.binding_scope != scope
                || binding.worktree_root != worktree_root
                || binding.executable_path != executable_path
                || binding.executable_sha256 != executable_sha256
            {
                return Err("coordinator execution binding mismatch".into());
            }
            let (coordinator_path, success_handoff) = match handoff {
                Some(handoff) => (
                    handoff
                        .coordinator_path
                        .ok_or("the success handoff names no coordinator path")?,
                    Some(handoff.sha256),
                ),
                None => (
                    path.canonicalize()
                        .map_err(|e| e.to_string())?
                        .to_string_lossy()
                        .replace('\\', "/"),
                    None,
                ),
            };
            (
                scope.to_string(),
                Some(declared.to_string()),
                Some(coordinator_path),
                success_handoff,
            )
        } else {
            ("standalone".into(), None, None, None)
        };
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: binding_scope.clone(),
        worktree_root,
        executable_path: executable_path.clone(),
        executable_sha256: executable_sha256.clone(),
    };
    let execution_binding_sha256 = binding.digest().map_err(|e| e.to_string())?;
    if identity.lane == super::pipeline_execution::ExecutionLane::Source
        && !executable_path.contains("/target/gal-pipeline/bin/")
    {
        return Err("source worktree receipts require its worktree-private GAL executable".into());
    }
    Ok(ReceiptEnvelope {
        binding_scope,
        execution_binding_sha256,
        executable_path,
        executable_sha256,
        plan_scope,
        coordinator_path,
        success_handoff,
    })
}

pub(crate) fn render_receipt_envelope(envelope: &ReceiptEnvelope) -> String {
    let citation = envelope
        .success_handoff
        .as_ref()
        .map(|digest| format!("success_handoff_sha256: {digest}\n"))
        .unwrap_or_default();
    format!(
        "binding_scope: {}\nexecution_binding_sha256: {}\nexecutable_path: {}\nexecutable_sha256: {}\n{}{citation}",
        envelope.binding_scope,
        envelope.execution_binding_sha256,
        envelope.executable_path,
        envelope.executable_sha256,
        match (&envelope.plan_scope, &envelope.coordinator_path) {
            (Some(scope), Some(path)) => format!("plan_scope: {scope}\ncoordinator_path: {path}\n"),
            _ => String::new(),
        }
    )
}

pub(crate) fn bind_receipt(body: String, envelope: &ReceiptEnvelope) -> Result<String, String> {
    let bound = format!("{body}\n{}", render_receipt_envelope(envelope));
    verify_receipt_envelope(&bound, envelope)?;
    Ok(bound)
}

/// Render fail-closed repair authority alongside a gate's existing outcome rows.
/// A format disposition must be supplied only by the later pure eligibility
/// classifier. This renderer deliberately defaults every failure to owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepairTarget {
    pub(crate) path: String,
    pub(crate) sha256: String,
    pub(crate) raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepairContext {
    pub(crate) gate: String,
    pub(crate) mode: String,
    pub(crate) attempt_id: String,
    pub(crate) round: u8,
    pub(crate) active_run_id: Option<String>,
    pub(crate) targets: Vec<RepairTarget>,
    pub(crate) factual_inputs: Vec<String>,
}

static REPAIR_ATTEMPT_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) fn new_repair_context(
    gate: &str,
    mode: &str,
    target_path: &Path,
    target_bytes: &[u8],
    active_run_id: Option<&str>,
) -> Result<RepairContext, String> {
    let root = super::pipeline_execution::current_worktree_root().map_err(|e| e.to_string())?;
    let canonical_root = root.canonicalize().map_err(|e| e.to_string())?;
    let canonical_target = target_path.canonicalize().map_err(|e| e.to_string())?;
    let relative = canonical_target
        .strip_prefix(&canonical_root)
        .map_err(|_| "repair target is outside the canonical worktree")?;
    let current_bytes = std::fs::read(&canonical_target).map_err(|e| e.to_string())?;
    if current_bytes != target_bytes {
        return Err("repair target bytes changed while capturing context".into());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let sequence = REPAIR_ATTEMPT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let attempt_id = format!("{stamp:x}-{}-{sequence:x}", std::process::id());
    let mut targets = vec![RepairTarget {
        path: relative.to_string_lossy().replace('\\', "/"),
        sha256: format!("{:x}", sha2::Sha256::digest(target_bytes)),
        raw_bytes: target_bytes.to_vec(),
    }];
    if let Some(name) = canonical_target.file_name().and_then(|name| name.to_str()) {
        let sibling_name = if let Some(stem) = name.strip_suffix(".prompt.md") {
            Some(format!("{stem}.md"))
        } else if let Some(stem) = name.strip_suffix(".md") {
            Some(format!("{stem}.prompt.md"))
        } else {
            None
        };
        if let Some(sibling_name) = sibling_name {
            let sibling = canonical_target.with_file_name(sibling_name);
            if sibling.exists() {
                let sibling_bytes = std::fs::read(&sibling).map_err(|e| e.to_string())?;
                let sibling_canonical = sibling.canonicalize().map_err(|e| e.to_string())?;
                let sibling_relative = sibling_canonical
                    .strip_prefix(&canonical_root)
                    .map_err(|_| "repair sibling escaped the canonical worktree")?;
                targets.push(RepairTarget {
                    path: sibling_relative.to_string_lossy().replace('\\', "/"),
                    sha256: format!("{:x}", sha2::Sha256::digest(&sibling_bytes)),
                    raw_bytes: sibling_bytes,
                });
            }
        }
    }
    Ok(RepairContext {
        gate: gate.to_string(),
        mode: mode.to_string(),
        attempt_id,
        round: 0,
        active_run_id: active_run_id.map(str::to_owned),
        targets,
        factual_inputs: Vec::new(),
    })
}

pub(crate) fn validate_repair_context(
    context: &RepairContext,
    expected_gate: &str,
    expected_mode: &str,
) -> Result<(), String> {
    if context.gate != expected_gate || context.mode != expected_mode {
        return Err("repair gate or mode mismatch".into());
    }
    if context.attempt_id.trim().is_empty() || context.round > 2 || context.targets.is_empty() {
        return Err("repair invocation or round is invalid".into());
    }
    let root = super::pipeline_execution::current_worktree_root().map_err(|e| e.to_string())?;
    let canonical_root = root.canonicalize().map_err(|e| e.to_string())?;
    for target in &context.targets {
        let rel = Path::new(&target.path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("repair target path is not canonical and repository-relative".into());
        }
        let path = canonical_root.join(rel);
        let canonical = path.canonicalize().map_err(|e| e.to_string())?;
        if canonical.strip_prefix(&canonical_root).is_err() {
            return Err("repair target escaped the canonical worktree".into());
        }
        let bytes = std::fs::read(canonical).map_err(|e| e.to_string())?;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != target.sha256 || bytes != target.raw_bytes {
            return Err("repair target SHA-256 is stale".into());
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn render_repair_dispositions(checks: &[CheckOutcome]) -> String {
    render_repair_dispositions_with_context(checks, None)
}

pub(crate) fn render_repair_dispositions_for_target(
    checks: &[CheckOutcome],
    gate: &str,
    mode: &str,
    target: &Path,
    target_bytes: &[u8],
    active_run_id: Option<&str>,
) -> String {
    let mut context = new_repair_context(gate, mode, target, target_bytes, active_run_id).ok();
    if let Some(context) = context.as_mut() {
        context.factual_inputs = checks
            .iter()
            .map(|check| format!("{}={}", check.name, check.state.as_str()))
            .collect();
    }
    render_repair_dispositions_with_context(checks, context.as_ref().map(|ctx| (ctx, gate, mode)))
}

pub(crate) fn render_repair_dispositions_with_context(
    checks: &[CheckOutcome],
    context: Option<(&RepairContext, &str, &str)>,
) -> String {
    if !checks
        .iter()
        .any(|check| matches!(check.state, CheckState::Fail | CheckState::NotRun))
    {
        return String::new();
    }
    let mut out = String::from("\n## Repair disposition\n\n");
    let valid_context = context
        .and_then(|(ctx, gate, mode)| validate_repair_context(ctx, gate, mode).ok().map(|_| ctx));
    if let Some(ctx) = valid_context {
        out.push_str(&format!("repair_context: bound\nrepair_context_authority: candidate-check-required\ngate: {}\nmode: {}\ngate_attempt_id: {}\nrepair_round: {}\nactive_run_id: {}\n", ctx.gate, ctx.mode, ctx.attempt_id, ctx.round, ctx.active_run_id.as_deref().unwrap_or("none")));
        for target in &ctx.targets {
            out.push_str(&format!(
                "repair_target: {} sha256:{}\n",
                target.path, target.sha256
            ));
        }
        for fact in &ctx.factual_inputs {
            out.push_str(&format!("repair_fact: {fact}\n"));
        }
    } else {
        out.push_str("repair_context: unavailable\nrepair_context_authority: none\ngate: unknown\nmode: unknown\ngate_attempt_id: unavailable\nrepair_round: invalid\nactive_run_id: unavailable\n");
    }
    let repo_root = super::pipeline_execution::current_worktree_root()
        .ok()
        .and_then(|root| root.canonicalize().ok());
    for check in checks {
        if matches!(&check.state, CheckState::Fail | CheckState::NotRun) {
            let nomination = valid_context
                .zip(repo_root.as_deref())
                .and_then(|(ctx, root)| classify_static_repair(ctx, check, root));
            match nomination {
                Some((id, target)) => out.push_str(&format!(
                    "{}\n",
                    super::format_repair::format_disposition_line(&check.name, id, target)
                )),
                None => out.push_str(&format!("- {}: owner (repair_id: none)\n", check.name)),
            }
        }
    }
    out.push_str("\nAdvisory outcomes never trigger repair. Format authority is limited to the static candidate classifier.\n");
    out
}

/// Closed static classifier shared by every receipt producer. It delegates to
/// the catalog table and eligibility probe in `format_repair`, which the
/// helper reruns before publication. Unsupported gates and checks, and every
/// target whose probe fails, remain owner-controlled.
pub(crate) fn classify_static_repair<'a>(
    context: &'a RepairContext,
    check: &CheckOutcome,
    repo_root: &Path,
) -> Option<(&'static str, &'a str)> {
    if !matches!(check.state, CheckState::Fail | CheckState::NotRun) {
        return None;
    }
    context.targets.iter().find_map(|target| {
        super::format_repair::nominate(
            &context.gate,
            &context.mode,
            &check.name,
            &target.path,
            &target.raw_bytes,
            repo_root,
        )
        .map(|id| (id, target.path.as_str()))
    })
}

pub(crate) fn verify_receipt_envelope(
    text: &str,
    expected: &ReceiptEnvelope,
) -> Result<(), String> {
    let actual = parse_receipt_envelope(text)?;
    if actual.binding_scope.starts_with("coordinator:") {
        let scope = actual.binding_scope.strip_prefix("coordinator:").unwrap();
        let path = PathBuf::from(
            actual
                .coordinator_path
                .as_ref()
                .ok_or("coordinator path missing")?,
        );
        let state: pipeline::coordinator::CoordinatorState = match path.canonicalize() {
            Ok(canonical) => {
                if canonical.to_string_lossy().replace('\\', "/")
                    != *actual.coordinator_path.as_ref().unwrap()
                {
                    return Err("coordinator path is not canonical".into());
                }
                serde_json::from_slice(&std::fs::read(&canonical).map_err(|e| e.to_string())?)
                    .map_err(|e| format!("coordinator malformed: {e}"))?
            }
            Err(error) => {
                let unavailable = format!("coordinator unavailable: {error}");
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(unavailable);
                }
                // Only the success handoff of this worktree can answer for a removed file.
                let live = super::pipeline_execution::current_worktree_root()
                    .map_err(|e| e.to_string())?
                    .join(".dev/pipeline")
                    .join(scope)
                    .join("coordinator.json");
                let handoff =
                    super::report_capture::archived_handoff_for(&live)?.ok_or(unavailable)?;
                if handoff.coordinator_path != actual.coordinator_path {
                    return Err("coordinator path differs from the success handoff".into());
                }
                handoff.archived_coordinator().map_err(|e| e.to_string())?
            }
        };
        let binding = state
            .execution_binding
            .as_ref()
            .ok_or("coordinator execution binding missing")?;
        if state.plan_scope != scope
            || actual.plan_scope.as_deref() != Some(scope)
            || binding.binding_scope != actual.binding_scope
            || binding.executable_path != actual.executable_path
            || binding.executable_sha256 != actual.executable_sha256
        {
            return Err("coordinator execution binding mismatch".into());
        }
    }
    let executable = PathBuf::from(&actual.executable_path);
    let bytes =
        std::fs::read(&executable).map_err(|e| format!("receipt executable unavailable: {e}"))?;
    let executable_sha256 = format!("{:x}", sha2::Sha256::digest(bytes));
    let cwd = super::pipeline_execution::current_worktree_root().map_err(|e| e.to_string())?;
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let roots = vec![
        cwd.clone(),
        current_exe
            .parent()
            .ok_or("executable has no parent")?
            .to_path_buf(),
    ];
    let identity = super::pipeline_execution::identify(&cwd, &current_exe, &roots)
        .map_err(|e| e.to_string())?;
    if super::pipeline_execution::binding_path_text(&identity.executable) != actual.executable_path
    {
        return Err("receipt executable path mismatch".into());
    }
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: actual.binding_scope.clone(),
        worktree_root: super::pipeline_execution::binding_path_text(&identity.worktree),
        executable_path: actual.executable_path.clone(),
        executable_sha256: executable_sha256.clone(),
    };
    let digest = binding.digest().map_err(|e| e.to_string())?;
    if executable_sha256 != actual.executable_sha256 || digest != actual.execution_binding_sha256 {
        return Err("receipt execution binding digest or executable hash mismatch".into());
    }
    // A receipt written before the scope was removed cites no handoff.
    let mut expected = expected.clone();
    if actual.success_handoff.is_none() {
        expected.success_handoff = None;
    }
    if actual == expected {
        Ok(())
    } else {
        Err("receipt execution identity mismatch".to_string())
    }
}

pub(crate) fn parse_receipt_envelope(text: &str) -> Result<ReceiptEnvelope, String> {
    let fields: Vec<_> = [
        "binding_scope",
        "execution_binding_sha256",
        "executable_path",
        "executable_sha256",
        "plan_scope",
        "coordinator_path",
        "success_handoff_sha256",
    ]
    .into_iter()
    .map(|key| {
        let values: Vec<_> = text
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{key}: ")).map(str::trim))
            .collect();
        if values.len() > 1 {
            return Err(format!("duplicate receipt field {key}"));
        }
        Ok(values.first().copied())
    })
    .collect::<Result<_, _>>()?;
    let required = |index: usize, name: &str| {
        fields[index]
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("receipt missing or empty {name}"))
    };
    let binding_scope = required(0, "binding_scope")?.to_string();
    let execution_binding_sha256 = required(1, "execution_binding_sha256")?.to_string();
    let executable_path = required(2, "executable_path")?.to_string();
    let executable_sha256 = required(3, "executable_sha256")?.to_string();
    let plan_scope = fields[4].map(str::to_string);
    let coordinator_path = fields[5].map(str::to_string);
    let success_handoff = fields[6].map(str::to_string);
    let coordinator = binding_scope.strip_prefix("coordinator:");
    if binding_scope != "standalone" && coordinator.is_none() {
        return Err("invalid receipt binding scope".into());
    }
    if let Some(scope) = coordinator {
        if scope.is_empty()
            || plan_scope.as_deref() != Some(scope)
            || coordinator_path.as_deref().unwrap_or("").is_empty()
        {
            return Err("malformed receipt scope envelope".into());
        }
    } else if plan_scope.is_some() || coordinator_path.is_some() {
        return Err("standalone receipt has coordinator fields".into());
    }
    if execution_binding_sha256.len() != 64
        || !execution_binding_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || executable_sha256.len() != 64
        || !executable_sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("malformed receipt digest".into());
    }
    Ok(ReceiptEnvelope {
        binding_scope,
        execution_binding_sha256,
        executable_path,
        executable_sha256,
        plan_scope,
        coordinator_path,
        success_handoff,
    })
}

impl Receipt {
    /// A receipt passes when every check passed or reported a non-blocking
    /// advisory. An empty receipt (no checks wired yet) passes vacuously;
    /// `Fail` and `NotRun` never pass.
    pub(crate) fn passed(&self) -> bool {
        self.checks
            .iter()
            .all(|c| matches!(c.state, CheckState::Pass | CheckState::Advisory))
    }

    /// Exit-code contract: any failed or unrun check → `Error`; all other
    /// outcomes, including advisories, → `Success`.
    pub(crate) fn exit_code(&self) -> ExitCode {
        if self.passed() {
            ExitCode::Success
        } else {
            ExitCode::Error
        }
    }
}

/// Parsed `finalize-check` arguments.
struct Args {
    target: PathBuf,
    receipt: PathBuf,
    mode: HygieneMode,
    durable_commit: Option<String>,
    scope: String,
    /// Gate HEAD for the merge step, `--integration-merge <gate-head>`.
    integration_merge: Option<String>,
    /// `--landing-ready`: the read-only check right before the landing merge.
    landing_ready: bool,
}

/// Default receipt location: gitignored `.dev/pipeline/<scope>/` (reuses the area
/// established by the closed `fix-pipeline-verify-role-and-receipt` plan). Full and
/// hygiene-only modes use distinct default filenames so neither run overwrites the
/// other's evidence.
fn default_receipt_path(target: &Path, mode: HygieneMode) -> Result<PathBuf, String> {
    let filename = match mode {
        HygieneMode::Full => "finalize-check.receipt.md",
        HygieneMode::HygieneOnly => "finalize-check.hygiene.receipt.md",
    };
    resolve_receipt_path(Some(target), None, filename)
        .map_err(|error| format!("receipt scope resolution: {error}"))
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut target: Option<PathBuf> = None;
    let mut receipt: Option<PathBuf> = None;
    let mut mode = HygieneMode::Full;
    let mut durable_commit: Option<String> = None;
    let mut scope = "standalone".to_string();
    let mut integration_merge: Option<String> = None;
    let mut landing_ready = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--receipt" => {
                let v = it.next().ok_or("--receipt requires a path")?;
                super::dispatch::reject_tracked_receipt_path(
                    v,
                    &std::env::current_dir().map_err(|e| e.to_string())?,
                )?;
                receipt = Some(PathBuf::from(v));
            }
            "--hygiene-only" => {
                mode = HygieneMode::HygieneOnly;
            }
            "--durable-commit" => {
                let v = it.next().ok_or("--durable-commit requires a hash")?;
                durable_commit = Some(v.clone());
            }
            "--scope" => {
                scope = it
                    .next()
                    .ok_or("--scope requires standalone or coordinator:<plan-scope>")?
                    .clone();
            }
            "--integration-merge" => {
                let v = it
                    .next()
                    .filter(|v| !v.starts_with("--"))
                    .ok_or("--integration-merge requires the gate HEAD commit")?;
                integration_merge = Some(v.clone());
            }
            "--landing-ready" => {
                landing_ready = true;
            }
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            s => {
                if target.is_none() {
                    target = Some(PathBuf::from(s));
                } else {
                    return Err(format!("unexpected extra argument '{s}'"));
                }
            }
        }
    }
    let target = target.ok_or("finalize-check requires a <plan-or-prompt> path")?;
    if integration_merge.is_some() && mode == HygieneMode::HygieneOnly {
        return Err("--integration-merge and --hygiene-only are mutually exclusive".into());
    }
    if landing_ready && (integration_merge.is_some() || mode == HygieneMode::HygieneOnly) {
        return Err(
            "--landing-ready, --integration-merge and --hygiene-only are mutually exclusive".into(),
        );
    }
    let merge_receipt = integration_merge.is_some() || landing_ready;
    let receipt = match (receipt, merge_receipt) {
        (Some(path), _) => path,
        (None, true) => resolve_receipt_path(
            Some(&target),
            None,
            "finalize-check.integration-merge.receipt.md",
        )
        .map_err(|error| format!("receipt scope resolution: {error}"))?,
        (None, false) => default_receipt_path(&target, mode)?,
    };
    Ok(Args {
        target,
        receipt,
        mode,
        durable_commit,
        scope,
        integration_merge,
        landing_ready,
    })
}

/// Locate the authoritative-check command list: the `<!-- gal:authoritative-check -->`
/// marker followed by the next ```json fence. Deterministic structured parse — NOT
/// prose-parse of the Tech-Stack table. Returns `None` when marker/fence/`command`
/// is absent or the fence is not valid JSON.
pub(crate) fn locate_authoritative_commands(project_md: &str) -> Option<Vec<String>> {
    let after_marker = project_md.split_once("<!-- gal:authoritative-check -->")?.1;
    let fence_open = after_marker.find("```json")?;
    let after_open = &after_marker[fence_open + "```json".len()..];
    let fence_close = after_open.find("```")?;
    let json = after_open[..fence_close].trim();
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let arr = value.get("command")?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|c| c.as_str().map(str::to_string))
            .collect(),
    )
}

/// The authoritative checks of `project_md` as the one-line command a dispatched
/// reviewer runs once. Several declared commands join with `&&`, so the first failure
/// stops the run. A missing fence, an empty list, or a command that is empty,
/// multi-line, or holds a backtick is an error: a review never starts without a
/// usable command.
pub(crate) fn authoritative_review_command(project_md: &str) -> Result<String, String> {
    let commands = locate_authoritative_commands(project_md)
        .ok_or("no <!-- gal:authoritative-check --> json fence in .dev/project.md")?;
    if commands.is_empty() {
        return Err("authoritative-check fence has an empty command array".to_string());
    }
    for command in &commands {
        if command.trim().is_empty() || command.chars().any(char::is_control) {
            return Err("authoritative-check command is empty or spans several lines".to_string());
        }
        if command.contains('`') {
            return Err("authoritative-check command holds a backtick".to_string());
        }
    }
    Ok(commands
        .iter()
        .map(|command| command.trim())
        .collect::<Vec<_>>()
        .join(" && "))
}

const MAX_AUTHORITATIVE_STREAM_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
struct BoundedCommandStream {
    text: String,
    original_bytes: usize,
    truncated: bool,
}

/// Capture one command stream without allowing command output to make the receipt
/// unbounded. The byte count is taken before truncation and UTF-8 conversion.
fn capture_command_stream(bytes: &[u8]) -> BoundedCommandStream {
    let original_bytes = bytes.len();
    let truncated = original_bytes > MAX_AUTHORITATIVE_STREAM_BYTES;
    let limit = original_bytes.min(MAX_AUTHORITATIVE_STREAM_BYTES);
    let mut end = limit;
    while end > 0 && std::str::from_utf8(&bytes[..end]).is_err() {
        end -= 1;
    }
    let text = String::from_utf8_lossy(&bytes[..end])
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('"', "\\\"")
        .replace('\r', "\\r")
        .replace('\n', "\\n");
    BoundedCommandStream {
        text,
        original_bytes,
        truncated,
    }
}

fn format_command_stream(label: &str, stream: &BoundedCommandStream) -> String {
    format!(
        "{label}_bytes={}; {label}_truncated={}; {label}=\"{}\"",
        stream.original_bytes, stream.truncated, stream.text
    )
}

/// One non-test command run with its full output.
#[derive(Debug, Clone)]
pub(crate) struct CommandRun {
    command: String,
    passed: bool,
    /// The exit status, or why the command never started.
    status: Result<String, String>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    elapsed_ms: u64,
    /// `None` for a compile command, which has no time limit.
    deadline: Option<Duration>,
    timed_out: bool,
}

/// Time limit of a non-test command that does not compile.
const NON_TEST_COMMAND_LIMIT: Duration = Duration::from_secs(300);

/// `cargo clippy`, `cargo build` and `cargo check`, with or without the `rtk` prefix.
fn is_compile_command(command: &str) -> bool {
    let mut words = command.split_whitespace().peekable();
    words.next_if_eq(&"rtk");
    words.next() == Some("cargo") && matches!(words.next(), Some("clippy" | "build" | "check"))
}

fn command_deadline(command: &str) -> Option<Duration> {
    (!is_compile_command(command)).then_some(NON_TEST_COMMAND_LIMIT)
}

/// Execute one command **verbatim** (whitespace-split argv, no shell interpolation).
/// A nonzero exit, a spawn failure or a passed deadline → not passed. A command that
/// passes its deadline is killed with its whole process tree.
fn capture_command_run(command: &str, deadline: Option<Duration>) -> CommandRun {
    let started = std::time::Instant::now();
    let parts: Vec<&str> = command.split_whitespace().collect();
    let mut run = CommandRun {
        command: command.to_string(),
        passed: false,
        status: Err("empty command".to_string()),
        stdout: Vec::new(),
        stderr: Vec::new(),
        elapsed_ms: 0,
        deadline,
        timed_out: false,
    };
    if let Some((program, rest)) = parts.split_first() {
        let args: Vec<String> = rest.iter().map(|part| (*part).to_string()).collect();
        let output = ebuild_run_contained(
            Path::new(program),
            &args,
            Path::new("."),
            &[],
            deadline.unwrap_or(Duration::MAX),
        );
        run.passed = output.code == Some(0);
        run.status = match output.spawn_error {
            Some(error) => Err(error),
            None => Ok(output
                .code
                .map_or_else(|| "unknown".to_string(), |code| code.to_string())),
        };
        run.stdout = output.stdout;
        run.stderr = output.stderr;
        run.timed_out = output.timed_out;
    }
    run.elapsed_ms = started.elapsed().as_millis() as u64;
    run
}

/// The bounded receipt summary of one command run.
fn command_run_summary(run: &CommandRun) -> String {
    let status = match (&run.status, run.deadline) {
        (_, Some(deadline)) if run.timed_out => format!(
            "timeout: the command exceeded its deadline of {} seconds and its process tree \
             was killed",
            deadline.as_secs()
        ),
        (Ok(status), Some(_)) => format!("exit_status={status}"),
        (Ok(status), None) => format!("exit_status={status}; duration_ms={}", run.elapsed_ms),
        (Err(error), _) => format!("spawn_error={error}"),
    };
    format!(
        "{status}; {}; {}",
        format_command_stream("stdout", &capture_command_stream(&run.stdout)),
        format_command_stream("stderr", &capture_command_stream(&run.stderr))
    )
}

/// Execute one command verbatim and return (passed, summary).
pub(crate) fn run_command_verbatim(command: &str) -> (bool, String) {
    let run = capture_command_run(command, command_deadline(command));
    (run.passed, command_run_summary(&run))
}

/// check(a): read `<repo_root>/.dev/project.md` authoritative commands, run each
/// verbatim, plus a naming-gate scan. Missing declaration → a single `NotRun`
/// outcome (never a silent pass).
#[cfg(test)]
fn check_authoritative(repo_root: &Path) -> Vec<CheckOutcome> {
    let project_md = repo_root.join(".dev").join("project.md");
    let commands = std::fs::read_to_string(&project_md)
        .ok()
        .and_then(|md| locate_authoritative_commands(&md));

    check_selected_commands(repo_root, commands)
}

/// Selection failed. Run only the non-test authoritative commands and block
/// the test row. Finalize never falls back to the declared whole-suite command.
fn check_unselected(repo_root: &Path, receipt: &Path, error: &str) -> Vec<CheckOutcome> {
    use super::finalize_scope::is_test_command;
    let commands = std::fs::read_to_string(repo_root.join(".dev").join("project.md"))
        .ok()
        .and_then(|md| locate_authoritative_commands(&md));
    let Some(commands) = commands else {
        return check_selected_commands(repo_root, None);
    };
    if !commands.iter().any(|c| is_test_command(c)) {
        return check_selected_commands(repo_root, Some(commands));
    }
    let mut outcomes = vec![test_selection_blocker(error, receipt)];
    let others: Vec<_> = commands
        .into_iter()
        .filter(|c| !is_test_command(c))
        .collect();
    if others.is_empty() {
        outcomes.push(check_naming_gate(repo_root));
    } else {
        outcomes.append(&mut check_selected_commands(repo_root, Some(others)));
    }
    outcomes
}

fn git_value(repo: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The finalize merge step. Finalize merged the declared integration branch
/// into the feature branch with plain `git merge` after the full gate passed
/// at `gate_head`. When nothing new arrived, HEAD still equals `gate_head` and
/// the gate results stand. Otherwise only the checks the merge-induced diff
/// `gate_head..HEAD` affects run, without fail-fast, and the integration side
/// of the two-sided history check runs here on the incoming commits. The tests
/// join the round ledger of the gate, which can replay them or stop the step. `tested` receives
/// the landing branch tip and the HEAD that the step tested, on the two paths that pass the merge
/// checks.
fn check_integration_merge(
    repo: &Path,
    prompt: &Path,
    text: &str,
    gate_head: &str,
    receipt: &Path,
    tested: &mut Option<(String, String)>,
) -> Vec<CheckOutcome> {
    use super::finalize_scope::{is_test_command, merge_tests, run_planned_tests};
    let row = |state, summary: String| CheckOutcome {
        name: "integration-merge".into(),
        command: None,
        state,
        summary,
    };
    let target = match super::integration_branch::resolve(repo, text) {
        Ok(target) => target,
        Err(error) => return vec![row(CheckState::Fail, error)],
    };
    let (branch, tip) = (target.branch, target.tip);
    let commit = |revision: &str| {
        (!revision.starts_with('-'))
            .then(|| {
                git_value(
                    repo,
                    &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
                )
            })
            .flatten()
    };
    let (Some(gate), Some(head)) = (commit(gate_head), commit("HEAD")) else {
        return vec![row(
            CheckState::Fail,
            format!("gate HEAD {gate_head:?} or HEAD is not a commit"),
        )];
    };
    let ancestor = |older: &str, newer: &str| {
        git_value(repo, &["merge-base", "--is-ancestor", older, newer]).is_some()
    };
    if !ancestor(&tip, &head) {
        return vec![row(
            CheckState::Fail,
            format!("integration branch {branch} at {tip} is not merged into HEAD {head}; run `git merge {branch}` and rerun this step"),
        )];
    }
    if head == gate {
        *tested = Some((tip.clone(), head.clone()));
        return vec![row(
            CheckState::Pass,
            format!("nothing new arrived from {branch} at {tip}; the gate results at {gate} stand"),
        )];
    }
    if !ancestor(&gate, &head) {
        return vec![row(
            CheckState::Fail,
            format!(
                "HEAD {head} does not contain the gate HEAD {gate}; rerun the full finalize gate"
            ),
        )];
    }
    let foreign = git_value(
        repo,
        &[
            "rev-list",
            "--no-merges",
            &format!("{gate}..{head}"),
            "--not",
            &format!("refs/heads/{branch}"),
        ],
    );
    if foreign.as_deref() != Some("") {
        return vec![row(
            CheckState::Fail,
            format!("commits after the gate HEAD {gate} did not come from {branch}: {}; rerun the full finalize gate", foreign.unwrap_or_else(|| "unknown".into()).replace('\n', ", ")),
        )];
    }
    *tested = Some((tip.clone(), head.clone()));
    let mut checks = vec![row(
        CheckState::Pass,
        format!("merged {branch} at {tip} into the gate HEAD {gate}; HEAD {head}"),
    )];
    let incoming_base = git_value(repo, &["merge-base", &gate, &tip]).unwrap_or_default();
    let commands = match super::documentation_verification::integration_history_commands(
        repo,
        prompt,
        text,
        &branch,
        &incoming_base,
        &tip,
    ) {
        Ok(commands) => {
            checks.push(CheckOutcome {
                name: "integration-history".into(),
                command: None,
                state: CheckState::Pass,
                summary: format!("incoming {incoming_base}..{tip} is documentation-only; documentation commands rerun"),
            });
            commands
        }
        Err(reason) => {
            checks.push(CheckOutcome {
                name: "integration-history".into(),
                command: None,
                state: CheckState::Pass,
                summary: format!("{reason}; the merge-affected program checks run"),
            });
            std::fs::read_to_string(repo.join(".dev").join("project.md"))
                .ok()
                .and_then(|md| locate_authoritative_commands(&md))
                .unwrap_or_default()
                .into_iter()
                .filter(|command| !is_test_command(command))
                .collect()
        }
    };
    let planned = match merge_tests(repo, prompt, text, &incoming_base, &gate, &head) {
        Ok(planned) => {
            let mut summary = format!(
                "merge diff {gate}..{head} selects packages [{}]",
                planned.summary.packages.join(", ")
            );
            if !planned.summary.skipped_paths.is_empty() {
                let skipped: Vec<&str> = planned
                    .summary
                    .skipped_paths
                    .iter()
                    .map(String::as_str)
                    .collect();
                summary.push_str(&format!(
                    "; unclassified paths skipped [{}]",
                    skipped.join(", ").replace('|', "/")
                ));
            }
            if let Some(trigger) = &planned.trigger {
                summary.push_str(&format!("; whole suite triggered by {trigger}"));
            }
            // A replay and a stop select no unit, so only the reason of the round is stated.
            if planned.launches_nothing() {
                summary = format!("merge diff {gate}..{head}");
            }
            summary.push_str(&format!("; {}", planned.test_reason));
            checks.push(CheckOutcome {
                name: "integration-merge-tests".into(),
                command: None,
                state: CheckState::Pass,
                summary,
            });
            Some(planned)
        }
        Err(error) => {
            checks.push(test_selection_blocker(&error, receipt));
            None
        }
    };
    // A replayed round and a stopped run give their own test rows.
    let tests_selected = planned.as_ref().is_some_and(|planned| {
        planned.launches_nothing()
            || !planned.selection.units.is_empty()
            || !planned.selection.issues.is_empty()
    });
    if !commands.is_empty() {
        checks.append(&mut check_selected_commands(repo, Some(commands)));
    } else if !tests_selected {
        checks.push(CheckOutcome {
            name: "authoritative-command".into(),
            command: None,
            state: CheckState::Pass,
            summary: format!("no command is affected by the merge diff {gate}..{head}"),
        });
    }
    if let Some(planned) = planned {
        checks.extend(run_planned_tests(repo, prompt, planned));
    }
    checks
}

/// Run the merge step and write its receipt.
fn integration_merge_command(
    repo_root: &Path,
    parsed: &Args,
    gate_head: &str,
    target_text: &str,
    target_bytes: &[u8],
) -> ExitCode {
    let mut tested = None;
    let mut checks = check_integration_merge(
        repo_root,
        &parsed.target,
        target_text,
        gate_head,
        &parsed.receipt,
        &mut tested,
    );
    checks.push(check_working_tree_clean(repo_root));
    let receipt = Receipt { checks };
    let mode = "integration-merge";
    // The two lines that `--landing-ready` compares with the branches right before the landing.
    let tested_lines = tested
        .map(|(tip, head)| format!("landing_tip: {tip}\nmerged_head: {head}\n"))
        .unwrap_or_default();
    let rendered = render_finalize_receipt(&receipt, HygieneMode::Full).replacen(
        "mode: full\n",
        &format!("mode: {mode}\n{tested_lines}"),
        1,
    );
    let body =
        match receipt_envelope(Some(&parsed.scope), Some(&parsed.target)).and_then(|envelope| {
            let rendered = format!(
                "{rendered}{}",
                render_repair_dispositions_for_target(
                    &receipt.checks,
                    "finalize",
                    mode,
                    &parsed.target,
                    target_bytes,
                    None
                )
            );
            bind_receipt(rendered, &envelope).map_err(|error| error.to_string())
        }) {
            Ok(body) => body,
            Err(error) => {
                eprintln!("gal finalize-check: cannot bind the merge-step receipt: {error}");
                return ExitCode::Error;
            }
        };
    let write = super::report_capture::write_gate_receipt(
        "finalize",
        mode,
        &parsed.receipt,
        &body,
        super::dispatch::resolve_scope(&parsed.target)
            .ok()
            .as_deref(),
        || {
            if let Some(parent) = parsed.receipt.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&parsed.receipt, &body)
        },
    );
    if let Err(error) = write {
        eprintln!(
            "gal finalize-check: cannot write receipt {}: {error}",
            parsed.receipt.display()
        );
        return ExitCode::Error;
    }
    println!(
        "gal finalize-check: {} ({} check(s)) → {}",
        if receipt.passed() { "pass" } else { "fail" },
        receipt.checks.len(),
        parsed.receipt.display()
    );
    receipt.exit_code()
}

/// The pair that a passing merge-step receipt recorded: the landing branch tip and the HEAD that
/// the step tested. A receipt that cannot give it is refused with the reason. The read and the
/// envelope check are captured like every other receipt verification.
fn landing_pair(parsed: &Args) -> Result<(String, String), String> {
    let plan_scope = super::dispatch::resolve_scope(&parsed.target).ok();
    let mut observation = super::report_capture::ReceiptObservation::start(
        "finalize-landing-ready",
        &parsed.receipt,
        serde_json::json!({"binding_scope":parsed.scope}),
        plan_scope.as_deref(),
    );
    let result = landing_pair_read(parsed, &mut observation);
    observation.finish(&result.as_ref().map(|_| ()).map_err(Clone::clone));
    result
}

fn landing_pair_read(
    parsed: &Args,
    observation: &mut super::report_capture::ReceiptObservation,
) -> Result<(String, String), String> {
    let text = std::fs::read_to_string(&parsed.receipt).map_err(|error| {
        format!(
            "the receipt {} cannot be read: {error}",
            parsed.receipt.display()
        )
    })?;
    observation.receipt(&text);
    let expected = receipt_envelope(Some(&parsed.scope), Some(&parsed.target))?;
    observation.verify(&text, &expected)?;
    // The header line is the first one that starts with `overall:`. A later line of the same shape
    // can sit inside a summary and must not count.
    let overall = text.lines().find(|line| line.starts_with("overall:"));
    if overall != Some("overall: pass") {
        return Err("the receipt does not pass".into());
    }
    if !text.lines().any(|line| line == "mode: integration-merge") {
        return Err("the receipt is not a merge-step receipt".into());
    }
    let field = |key: &str| {
        let values: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{key}: ")))
            .collect();
        match values.as_slice() {
            [value] if !value.is_empty() => Ok((*value).to_owned()),
            _ => Err(format!("the receipt has no single {key} line")),
        }
    };
    Ok((field("landing_tip")?, field("merged_head")?))
}

/// `finalize-check <prompt> --landing-ready`: the read-only check right before the landing merge.
/// It passes when the landing branch tip and HEAD are the pair that the merge step tested. A moved
/// pair is a `finalize-landing-stale` stop that names the next step. It writes no receipt and no
/// ledger and starts no unit.
fn landing_ready_command(repo_root: &Path, parsed: &Args, target_text: &str) -> ExitCode {
    let stale = |message: String| {
        eprintln!("gal finalize-check: BLOCKER finalize-landing-stale: {message}");
        ExitCode::Error
    };
    let target = match super::integration_branch::resolve(repo_root, target_text) {
        Ok(target) => target,
        Err(error) => return stale(format!("the landing branch cannot be resolved: {error}")),
    };
    let (recorded_tip, merged_head) = match landing_pair(parsed) {
        Ok(pair) => pair,
        Err(reason) => {
            return stale(format!(
                "no usable merged_head: {reason}; if the gate HEAD passed the full gate, rerun the merge step with it as the gate HEAD, otherwise rerun the full gate"
            ))
        }
    };
    let Some(head) = git_value(repo_root, &["rev-parse", "--verify", "HEAD^{commit}"]) else {
        return stale("HEAD cannot be resolved to a commit".into());
    };
    if target.tip == recorded_tip && head == merged_head {
        println!(
            "gal finalize-check: landing-ready: landing branch {} at {}, merged head {}",
            target.branch, target.tip, merged_head
        );
        return ExitCode::Success;
    }
    let pairs = format!(
        "landing tip recorded {recorded_tip}, current {}; merged head recorded {merged_head}, current {head}",
        target.tip
    );
    let contained = git_value(
        repo_root,
        &["merge-base", "--is-ancestor", &merged_head, &head],
    )
    .is_some();
    let foreign = contained
        .then(|| {
            git_value(
                repo_root,
                &[
                    "rev-list",
                    "--no-merges",
                    &format!("{merged_head}..{head}"),
                    "--not",
                    &format!("refs/heads/{}", target.branch),
                ],
            )
        })
        .flatten();
    if foreign.as_deref() == Some("") {
        return stale(format!(
            "{pairs}; the feature branch only gained commits of {} since the merge step. Run `git merge {}` and then the merge step with the gate HEAD {merged_head}",
            target.branch, target.branch
        ));
    }
    stale(format!(
        "{pairs}; the feature branch has work that the merge step did not test, or no longer contains the tested merged head. Rerun the full finalize gate from Sequence 1"
    ))
}

fn test_selection_blocker(error: &str, receipt: &Path) -> CheckOutcome {
    CheckOutcome {
        name: "authoritative-command".to_string(),
        command: None,
        state: CheckState::NotRun,
        summary: format!(
            "BLOCKER finalize-test-selection-unavailable: {error}; record={}; next=repair the selection input and run gal finalize-check once more. The whole suite runs only when the owner sets {}=1",
            receipt.display(),
            super::finalize_scope::FULL_SUITE_ENV
        ),
    }
}

fn check_selected_commands(repo_root: &Path, commands: Option<Vec<String>>) -> Vec<CheckOutcome> {
    check_selected_commands_recording(repo_root, commands, &mut Vec::new())
}

/// [`check_selected_commands`] that also keeps the full output of every command in `runs`.
fn check_selected_commands_recording(
    repo_root: &Path,
    commands: Option<Vec<String>>,
    runs: &mut Vec<CommandRun>,
) -> Vec<CheckOutcome> {
    let mut outcomes = Vec::new();
    match commands {
        None => outcomes.push(CheckOutcome {
            name: "authoritative-command".to_string(),
            command: None,
            state: CheckState::NotRun,
            summary: "no <!-- gal:authoritative-check --> json fence in .dev/project.md"
                .to_string(),
        }),
        Some(cmds) if cmds.is_empty() => outcomes.push(CheckOutcome {
            name: "authoritative-command".to_string(),
            command: None,
            state: CheckState::NotRun,
            summary: "authoritative-check fence has an empty command array".to_string(),
        }),
        Some(cmds) => {
            for cmd in cmds {
                let run = capture_command_run(&cmd, command_deadline(&cmd));
                outcomes.push(CheckOutcome {
                    name: "authoritative-command".to_string(),
                    command: Some(cmd),
                    state: if run.passed {
                        CheckState::Pass
                    } else {
                        CheckState::Fail
                    },
                    summary: command_run_summary(&run),
                });
                runs.push(run);
            }
        }
    }

    // naming-gate scan via the library (no self-spawn).
    outcomes.push(check_naming_gate(repo_root));
    outcomes
}

/// check(g): prove that the repository is clean using Git's machine-readable
/// status format. Any inability to obtain or decode the authoritative output
/// fails closed. Both finalize modes call this as their terminal evaluator.
/// Outcome of reading `git status --porcelain=v1 --untracked-files=all`.
/// Shared so the fail-closed ladder exists once. Callers format their own
/// summary, because the finalize and preflight receipts word theirs
/// differently and those strings are contract-visible.
pub(crate) enum WorkingTreeStatus {
    SpawnError(String),
    Undecodable {
        status: String,
        error: String,
    },
    Read {
        success: bool,
        status: String,
        dirty_entries: usize,
        output_bytes: usize,
    },
}

pub(crate) fn read_working_tree_status(repo_root: &Path) -> WorkingTreeStatus {
    let output = match std::process::Command::new("git")
        .current_dir(repo_root)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
    {
        Ok(output) => output,
        Err(error) => return WorkingTreeStatus::SpawnError(error.to_string()),
    };
    let status = output
        .status
        .code()
        .map_or_else(|| "unknown".to_string(), |code| code.to_string());
    let stdout = match String::from_utf8(output.stdout) {
        Ok(stdout) => stdout,
        Err(error) => {
            return WorkingTreeStatus::Undecodable {
                status,
                error: error.to_string(),
            };
        }
    };
    WorkingTreeStatus::Read {
        success: output.status.success(),
        status,
        dirty_entries: stdout.lines().filter(|line| !line.is_empty()).count(),
        output_bytes: stdout.len(),
    }
}

fn check_working_tree_clean(repo_root: &Path) -> CheckOutcome {
    let command = "git status --porcelain=v1 --untracked-files=all".to_string();
    evaluate_working_tree_status(read_working_tree_status(repo_root), command)
}

/// Formats the shared status reading into this receipt's row. The reading and
/// its fail-closed ladder live in `read_working_tree_status`; only the wording
/// is local, because the receipt text is contract-visible.
fn evaluate_working_tree_status(status: WorkingTreeStatus, command: String) -> CheckOutcome {
    let name = "working-tree-clean".to_string();
    match status {
        WorkingTreeStatus::SpawnError(error) => CheckOutcome {
            name,
            command: Some(command),
            state: CheckState::Fail,
            summary: format!("spawn_error={error}; dirty_entries=unknown"),
        },
        WorkingTreeStatus::Undecodable { status, error } => CheckOutcome {
            name,
            command: Some(command),
            state: CheckState::Fail,
            summary: format!(
                "exit_status={status}; undecodable_stdout={error}; dirty_entries=unknown"
            ),
        },
        WorkingTreeStatus::Read {
            success,
            status,
            dirty_entries,
            output_bytes,
        } => CheckOutcome {
            name,
            command: Some(command),
            state: if success && dirty_entries == 0 {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
            summary: format!(
                "exit_status={status}; dirty_entries={dirty_entries}; status_output_bytes={output_bytes}"
            ),
        },
    }
}

/// naming-gate over the repo tree, run in-process via the gal_engine library.
fn check_naming_gate(repo_root: &Path) -> CheckOutcome {
    use crate::gal::naming_gate::{load_retired_terms, NamingGate};
    let retired = load_retired_terms(repo_root);
    match NamingGate::new(&retired) {
        Ok(gate) => match gate.scan_tree(repo_root) {
            Ok(hits) => {
                let total: usize = hits.iter().map(|f| f.violations.len()).sum();
                CheckOutcome {
                    name: "naming-gate".to_string(),
                    command: Some("gal naming-gate".to_string()),
                    state: if total == 0 {
                        CheckState::Pass
                    } else {
                        CheckState::Fail
                    },
                    summary: format!("{total} violation(s) across {} file(s)", hits.len()),
                }
            }
            Err(e) => CheckOutcome {
                name: "naming-gate".to_string(),
                command: Some("gal naming-gate".to_string()),
                state: CheckState::Fail,
                summary: format!("scan failed: {e}"),
            },
        },
        Err(e) => CheckOutcome {
            name: "naming-gate".to_string(),
            command: Some("gal naming-gate".to_string()),
            state: CheckState::Fail,
            summary: format!("scanner build failed: {e}"),
        },
    }
}

pub(crate) use pipeline::task_spec::commit_note_hash;

/// Ordered blocking task ids projected from the real `## Tasks` section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TaskCheckboxProjection {
    pub(crate) checked: Vec<String>,
    pub(crate) unchecked: Vec<String>,
}

/// Parse the blocking task checkbox surface without interpreting prose or
/// checkboxes in other sections. Malformed task lines are ignored.
pub(crate) fn task_checkbox_projection(plan_text: &str) -> TaskCheckboxProjection {
    let lines: Vec<&str> = plan_text.lines().collect();
    let Some(start) = lines.iter().position(|line| line.trim() == "## Tasks") else {
        return TaskCheckboxProjection::default();
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("## "))
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());

    let mut projection = TaskCheckboxProjection::default();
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
        if fence.is_some() {
            continue;
        }
        let Some(task) = pipeline::task_spec::parse_plan_task_bullet(line) else {
            continue;
        };
        if task.checked {
            projection.checked.push(task.id.to_string());
        } else {
            projection.unchecked.push(task.id.to_string());
        }
    }
    projection
}

/// Set of `T-NN` ids that are checked (`[x]`) in the Tasks section.
pub(crate) fn checked_task_ids(plan_text: &str) -> BTreeSet<String> {
    task_checkbox_projection(plan_text)
        .checked
        .into_iter()
        .collect()
}

/// check(c): source plan ↔ execution prompt must agree on which `T-NN` are `[x]`.
/// (`.dev/state.md` carries a continuity row, not per-task checkboxes, so the
/// machine-checkable checkbox surfaces are the source plan and the prompt.)
pub(crate) fn check_three_surface(
    prompt_path: &Path,
    prompt_text: &str,
    repo_root: &Path,
) -> CheckOutcome {
    let name = "three-surface-checkbox".to_string();
    let slug = prompt_path
        .file_name()
        .and_then(|f| f.to_str())
        .and_then(|f| f.strip_suffix(".prompt.md"));
    let Some(slug) = slug else {
        return CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: "target is not a *.prompt.md execution prompt".to_string(),
        };
    };
    let source_rel = Path::new(".dev").join("plans").join(format!("{slug}.md"));
    let source_text = match read_validated_bytes(repo_root, &source_rel) {
        Ok(Some(bytes)) => match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                return CheckOutcome {
                    name,
                    command: None,
                    state: CheckState::Fail,
                    summary: format!("paired source plan is not UTF-8: {}", source_rel.display()),
                };
            }
        },
        Ok(None) => {
            return CheckOutcome {
                name,
                command: None,
                state: CheckState::NotRun,
                summary: format!("paired source plan not found: {}", source_rel.display()),
            };
        }
        Err(error) => {
            return CheckOutcome {
                name,
                command: None,
                state: CheckState::Fail,
                summary: format!("paired source plan validation failed: {error}"),
            };
        }
    };
    let prompt_set = checked_task_ids(prompt_text);
    let source_set = checked_task_ids(&source_text);
    if prompt_set == source_set {
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Pass,
            summary: format!(
                "source plan and prompt agree on {} checked task(s)",
                prompt_set.len()
            ),
        }
    } else {
        let only_prompt: Vec<_> = prompt_set.difference(&source_set).cloned().collect();
        let only_source: Vec<_> = source_set.difference(&prompt_set).cloned().collect();
        CheckOutcome {
            name,
            command: None,
            state: CheckState::Fail,
            summary: format!(
                "checkbox disagreement — prompt-only: [{}], source-only: [{}]",
                only_prompt.join(", "),
                only_source.join(", ")
            ),
        }
    }
}

/// Split a markdown table row into trimmed cell strings, dropping the empty
/// leading/trailing cells produced by the outer `|` delimiters.
pub(crate) fn split_md_row(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    row.split('|').map(|c| c.trim().to_string()).collect()
}

fn citation_resolves(repo_root: &Path, name: &str) -> bool {
    let crates_dir = repo_root.join("crates");
    grep_exists(&crates_dir, &format!("fn {name}"))
        || grep_exists(&crates_dir, &format!("mod {name}"))
        || rs_file_exists(&crates_dir, name)
        || grep_word_exists(&crates_dir, name)
}

fn validate_review_evidence_location(repo_root: &Path, location: &str) -> Result<(), String> {
    let Some((relative, line_text)) = location.rsplit_once(':') else {
        return Err(format!("evidence location must be path:line: {location:?}"));
    };
    let Ok(line_number) = line_text.parse::<usize>() else {
        return Err(format!(
            "evidence location must use a positive line: {location:?}"
        ));
    };
    if relative.is_empty() || line_number == 0 {
        return Err(format!(
            "evidence location must use a positive line: {location:?}"
        ));
    }
    let relative_path = Path::new(relative);
    if relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(format!(
            "evidence path must be repository-relative: {location:?}"
        ));
    }
    let canonical_root = repo_root
        .canonicalize()
        .map_err(|_| "repository root is not available for L4 evidence".to_string())?;
    let path = repo_root.join(relative_path);
    let canonical_path = path
        .canonicalize()
        .map_err(|_| format!("evidence file does not exist: {location:?}"))?;
    if !canonical_path.starts_with(&canonical_root) || !canonical_path.is_file() {
        return Err(format!(
            "evidence file is outside the repository or not a file: {location:?}"
        ));
    }
    let contents = std::fs::read_to_string(&canonical_path)
        .map_err(|_| format!("evidence file is not readable as text: {location:?}"))?;
    if line_number > contents.lines().count() {
        return Err(format!("evidence line does not exist: {location:?}"));
    }
    Ok(())
}

fn validate_l4_cell(cell: &str, repo_root: &Path) -> Result<(), String> {
    let Some((outer_result, json)) = cell.split_once(" — ") else {
        return Err("L4 cell must contain a result and JSON evidence".to_string());
    };
    if json.contains(['\n', '\r'])
        || json.contains("```")
        || json.contains("<!--")
        || json.contains("-->")
    {
        return Err(
            "L4 JSON must be single-line and contain no fence or comment tokens".to_string(),
        );
    }
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|_| "L4 cell must contain valid single-line JSON".to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "L4 JSON must be an object".to_string())?;
    if object.len() != 2
        || !object.contains_key("new-trust-boundaries")
        || !object.contains_key("guard-preservation")
    {
        return Err(
            "L4 JSON must contain exactly new-trust-boundaries and guard-preservation".to_string(),
        );
    }
    let mut not_applicable_count = 0;
    for key in ["new-trust-boundaries", "guard-preservation"] {
        let detail = object
            .get(key)
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| format!("L4 JSON is missing the {key} object"))?;
        if detail.len() != 3
            || !detail.contains_key("result")
            || !detail.contains_key("reason")
            || !detail.contains_key("evidence")
        {
            return Err(format!(
                "{key} must contain exactly result, reason, and evidence"
            ));
        }
        let result = detail
            .get("result")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("{key}.result must be a string"))?;
        match result {
            "pass" => {}
            "not-applicable" => not_applicable_count += 1,
            _ => return Err(format!("{key}.result must be pass or not-applicable")),
        }
        let reason = detail
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("{key}.reason must be a nonempty string"))?;
        if reason.trim().is_empty() {
            return Err(format!("{key}.reason must be a nonempty string"));
        }
        let evidence = detail
            .get("evidence")
            .and_then(serde_json::Value::as_array)
            .filter(|items| !items.is_empty())
            .ok_or_else(|| format!("{key}.evidence must be a nonempty location array"))?;
        let mut seen = std::collections::HashSet::new();
        for item in evidence {
            let location = item
                .as_str()
                .ok_or_else(|| format!("{key}.evidence entries must be path:line strings"))?;
            if !seen.insert(location) {
                return Err(format!(
                    "{key}.evidence contains a duplicate location: {location:?}"
                ));
            }
            validate_review_evidence_location(repo_root, location)?;
        }
    }
    match outer_result {
        "N/A" if not_applicable_count == 2 => Ok(()),
        "N/A" => Err("outer L4 N/A requires both inner results to be not-applicable".to_string()),
        "PASS" if not_applicable_count < 2 => Ok(()),
        "PASS" => Err("outer L4 PASS cannot override two not-applicable results".to_string()),
        "FAIL" => Err("outer L4 FAIL cannot be accepted as valid evidence".to_string()),
        _ => Err(format!("invalid outer L4 result: {outer_result:?}")),
    }
}

/// Recursively check whether any `*.rs` file under `dir` contains `needle`.
///
/// Skip list must stay in sync with its sibling `rs_file_exists`.
fn grep_exists(dir: &Path, needle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("target") {
                continue;
            }
            if grep_exists(&path, needle) {
                return true;
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if content.contains(needle) {
                    return true;
                }
            }
        }
    }
    false
}

/// Recursively check whether any `*.rs` file under `dir` contains `needle` as
/// a whole Rust word, where word characters are ASCII letters, digits, or `_`.
///
/// Keep recursion and the `target` skip in sync with `grep_exists`.
fn grep_word_exists(dir: &Path, needle: &str) -> bool {
    grep_word_exists_below(dir, dir, needle)
}

fn grep_word_exists_below(root: &Path, dir: &Path, needle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("target") {
                continue;
            }
            if grep_word_exists_below(root, &path, needle) {
                return true;
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            if path == root.join("cli/src/commands/finalize_check.rs") {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&path) {
                if content.match_indices(needle).any(|(start, _)| {
                    let end = start + needle.len();
                    let is_word_char = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
                    content.as_bytes()[..start]
                        .last()
                        .is_none_or(|byte| !is_word_char(*byte))
                        && content.as_bytes()[end..]
                            .first()
                            .is_none_or(|byte| !is_word_char(*byte))
                }) {
                    return true;
                }
            }
        }
    }
    false
}

/// Recursively check whether any `*.rs` file under `dir` has file stem `stem`
/// (a file named `<stem>.rs`), independent of its content.
///
/// Skip list must stay in sync with its sibling `grep_exists`.
fn rs_file_exists(dir: &Path, stem: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("target") {
                continue;
            }
            if rs_file_exists(&path, stem) {
                return true;
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs")
            && path.file_stem().and_then(|s| s.to_str()) == Some(stem)
        {
            return true;
        }
    }
    false
}

/// Report-only classification of every rendered adapter candidate against its
/// on-disk counterpart. Drift never fails `sync-idempotency` — mutation
/// authority belongs to the adapter apply path, not to this checker.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AdapterDriftSummary {
    pub in_sync: Vec<String>,
    pub drifted: Vec<String>,
    pub absent_on_disk: Vec<String>,
    pub extra_marker_owned: Vec<String>,
    pub filter_personalized: Vec<String>,
}

fn has_gal_config_filter(repo_root: &Path, rel_path: &str) -> bool {
    let gitattrs_path = repo_root.join(".gitattributes");
    if let Ok(content) = std::fs::read_to_string(&gitattrs_path) {
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            if let Some(pattern) = parts.next() {
                let pattern = pattern.trim_start_matches("./");
                if pattern == rel_path && parts.any(|attr| attr == "filter=gal-config") {
                    return true;
                }
            }
        }
    }
    false
}

fn analyze_adapter_drift(
    repo_root: &Path,
    rendered: &crate::gal::render::RenderedAdapters,
) -> AdapterDriftSummary {
    let mut summary = AdapterDriftSummary::default();

    for candidate in &rendered.root_candidates {
        let p = repo_root.join(&candidate.path);
        if !p.exists() {
            summary.absent_on_disk.push(candidate.path.clone());
        } else if let Ok(disk_bytes) = std::fs::read(&p) {
            let disk_str = String::from_utf8_lossy(&disk_bytes);
            let disk_norm = disk_str.replace("\r\n", "\n");
            let cand_norm = candidate.content.replace("\r\n", "\n");
            if disk_norm == cand_norm {
                summary.in_sync.push(candidate.path.clone());
            } else if has_gal_config_filter(repo_root, &candidate.path) {
                summary.filter_personalized.push(candidate.path.clone());
            } else {
                summary.drifted.push(candidate.path.clone());
            }
        } else {
            summary.absent_on_disk.push(candidate.path.clone());
        }
    }

    if let Some(layers) = &rendered.conditional_layers {
        for candidate in layers {
            let p = repo_root.join(&candidate.path);
            if !p.exists() {
                summary.absent_on_disk.push(candidate.path.clone());
            } else if let Ok(disk_bytes) = std::fs::read(&p) {
                let disk_str = String::from_utf8_lossy(&disk_bytes);
                let disk_norm = disk_str.replace("\r\n", "\n");
                let cand_norm = candidate.content.replace("\r\n", "\n");
                if disk_norm == cand_norm {
                    summary.in_sync.push(candidate.path.clone());
                } else if has_gal_config_filter(repo_root, &candidate.path) {
                    summary.filter_personalized.push(candidate.path.clone());
                } else {
                    summary.drifted.push(candidate.path.clone());
                }
            } else {
                summary.absent_on_disk.push(candidate.path.clone());
            }
        }
    } else {
        for layer_path in crate::gal::render::REPO_ADAPTER_CONDITIONAL_LAYERS {
            let p = repo_root.join(layer_path);
            if p.exists() {
                if let Ok(disk_bytes) = std::fs::read(&p) {
                    let disk_str = String::from_utf8_lossy(&disk_bytes);
                    if disk_str.contains(crate::gal::render::GAL_LAYER_OWNERSHIP_MARKER) {
                        summary.extra_marker_owned.push((*layer_path).to_string());
                    }
                }
            }
        }
    }

    summary
}

/// check(d): doc-sync candidate render determinism and drift reporting.
/// Runs the injected candidate render action twice in memory; the two candidate
/// sets must be byte-identical (deterministic). Candidate-vs-disk drift is report-only.
fn check_sync_idempotency(
    repo_root: &Path,
    render: impl Fn() -> Result<crate::gal::render::RenderedAdapters, crate::gal::render::AdapterError>,
) -> CheckOutcome {
    let first = match render() {
        Ok(c) => c,
        Err(e) => {
            return CheckOutcome {
                name: "sync-idempotency".to_string(),
                command: Some("adapter render ×2 [in-process]".to_string()),
                state: CheckState::Fail,
                summary: format!("candidate render error: {e}"),
            };
        }
    };
    let second = match render() {
        Ok(c) => c,
        Err(e) => {
            return CheckOutcome {
                name: "sync-idempotency".to_string(),
                command: Some("adapter render ×2 [in-process]".to_string()),
                state: CheckState::Fail,
                summary: format!("candidate render error: {e}"),
            };
        }
    };

    if first != second {
        return CheckOutcome {
            name: "sync-idempotency".to_string(),
            command: Some("adapter render ×2 [in-process]".to_string()),
            state: CheckState::Fail,
            summary:
                "adapter candidate content changed between consecutive renders (non-idempotent)"
                    .to_string(),
        };
    }

    let drift = analyze_adapter_drift(repo_root, &first);
    let summary = format!(
        "candidate render determinism verified: in-sync={}, drifted={}, absent-on-disk={}, extra-marker-owned={}, filter-personalized={}",
        drift.in_sync.len(),
        drift.drifted.len(),
        drift.absent_on_disk.len(),
        drift.extra_marker_owned.len(),
        drift.filter_personalized.len(),
    );

    CheckOutcome {
        name: "sync-idempotency".to_string(),
        command: Some("adapter render ×2 [in-process]".to_string()),
        state: CheckState::Pass,
        summary,
    }
}

// check(f) — finalize-mode detect

/// Run `git -C <repo_root> <args>` and return trimmed stdout on success.
fn git_one_line(repo_root: &Path, args: &[&str]) -> String {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// check(f): mode-detect — purely informational, state is always `Pass`.
/// Injectable for tests: supply the branch name directly.
pub(crate) fn check_finalize_mode_from(branch: &str) -> CheckOutcome {
    let summary = if branch == "main" || branch == "master" {
        "already-on-main".to_string()
    } else if branch.is_empty() {
        "already-on-main (detached HEAD — branch name unavailable)".to_string()
    } else {
        "worktree".to_string()
    };
    CheckOutcome {
        name: "finalize-mode".to_string(),
        command: Some("git branch --show-current".to_string()),
        state: CheckState::Pass,
        summary,
    }
}

fn check_finalize_mode(repo_root: &Path) -> CheckOutcome {
    let branch = git_one_line(repo_root, &["branch", "--show-current"]);
    check_finalize_mode_from(&branch)
}

// check(h) — durable-layer commit-hash gate

/// check(h): durable-layer commit-hash gate.
/// Verifies exactly the hash the orchestrator supplies via `--durable-commit`
/// (Sequence 5 hygiene-only), asserting existence only — receipt summary
/// contains no authorization language. Absent a supplied hash, reports
/// `NotRun`; it never reports `Pass` without one.
fn check_durable_layer_commit(supplied: Option<&str>, repo_root: &Path) -> CheckOutcome {
    let name = "durable-layer-commit".to_string();
    let Some(hash) = supplied else {
        return CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: "not supplied".to_string(),
        };
    };
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("cat-file")
        .arg("-e")
        .arg(format!("{hash}^{{commit}}"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    CheckOutcome {
        name,
        command: Some(format!("git cat-file -e {hash}")),
        state: if ok {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: if ok {
            format!("exists: {hash}")
        } else {
            format!("missing: {hash}")
        },
    }
}

/// Resolve the prompt path `check_finalize_review_shape` reads when
/// `target` already ends in `.prompt.md` it is read as-is, otherwise its
/// sibling `<stem>.prompt.md` in the same directory is read instead (Sequence
/// 5 may pass either the source plan or the execution prompt).
fn resolve_finalize_review_prompt_path(target: &Path) -> PathBuf {
    let is_prompt = target
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.ends_with(".prompt.md"))
        .unwrap_or(false);
    if is_prompt {
        return target.to_path_buf();
    }
    let stem = target.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let dir = target.parent().unwrap_or_else(|| Path::new(""));
    dir.join(format!("{stem}.prompt.md"))
}

/// Extract the body lines of a `## <heading>` (exact-match) section, bounded
/// by the next `## ` heading or end of file. Sibling of
/// `finalize_hygiene::section_body`, kept local because that one is private
/// to its own module.
fn review_section_body<'a>(lines: &'a [&'a str], heading: &str) -> Option<&'a [&'a str]> {
    let idx = lines.iter().position(|l| l.trim() == heading)?;
    let start = idx + 1;
    let end = lines[start..]
        .iter()
        .position(|l| l.starts_with("## "))
        .map(|off| start + off)
        .unwrap_or(lines.len());
    Some(&lines[start..end])
}

/// check(i): `finalize-review-shape` — hygiene-only row.
/// Resolves the execution prompt, then checks: exactly one
/// `### Finalize Review ` heading under `## Review Results`, a first pipe
/// table whose header names `Requirement`, `L1`, `L2`, `L3`, `L4` and whose
/// data-row count matches the `## Requirements` count, every layer cell in
/// `PASS — <text>` / `FAIL — <text>` / `N/A — <text>` form, L4 JSON evidence,
/// no `N/A` L1 cell,
/// no all-`N/A` row, exactly one `Review Independence:` line, and every
/// backticked Rust-identifier-shaped token (containing `_`) inside an L1 cell
/// resolving through `citation_resolves` — skipped, with a pass-summary note,
/// when the repo has no `crates/` tree.
fn check_finalize_review_shape(target: &Path, repo_root: &Path) -> CheckOutcome {
    let prompt_path = resolve_finalize_review_prompt_path(target);
    let Ok(text) = std::fs::read_to_string(&prompt_path) else {
        return CheckOutcome {
            name: FINALIZE_REVIEW_SHAPE_CHECK.to_string(),
            command: None,
            state: CheckState::Fail,
            summary: format!("resolved prompt not found: {}", prompt_path.display()),
        };
    };
    let selected = recorded_selection_commands(repo_root, &prompt_path);
    let shape = evaluate_finalize_review_for_selection(
        &text,
        repo_root,
        ReviewIndependenceRule::Any,
        selected.as_deref(),
    );
    if shape.state != CheckState::Pass {
        return shape;
    }
    if let Err(error) = review_claims_complete(repo_root, &prompt_path, &text) {
        return CheckOutcome {
            name: FINALIZE_REVIEW_SHAPE_CHECK.to_string(),
            command: None,
            state: CheckState::Fail,
            summary: error,
        };
    }
    if let Err(error) = verify_landing_approval(repo_root, &prompt_path, &text) {
        return CheckOutcome {
            name: FINALIZE_REVIEW_SHAPE_CHECK.to_string(),
            command: None,
            state: CheckState::Fail,
            summary: format!("landing approval: {error}"),
        };
    }
    shape
}

/// The claims rows of one dispatched finalize review and those that the reviewer must compare.
pub(crate) struct ReviewClaims {
    rows: Vec<ClaimRow>,
    needing: Vec<String>,
    /// The managed review block that carried verdicts come from.
    prior: Option<String>,
    head: String,
    ledger: PathBuf,
    /// The members of a shared ledger, which it records when a write creates it.
    plans: Option<Vec<String>>,
    /// The plan scope key of the prompt, which owns its review in a shared ledger.
    scope: String,
    repo_root: PathBuf,
    prompt: PathBuf,
    prompt_text: String,
    /// The gate answer for `head`, read once so that the check before the prompt is written and
    /// the ledger record after it cannot disagree.
    gate_answer: std::cell::OnceCell<Result<bool, String>>,
}

/// The claims review of `head`, or none when that commit has no claims table for `prompt`.
///
/// A row is compared again when the changes since the HEAD of the last recorded review select it,
/// or when its earlier verdict is not `PASS`. Without such a HEAD, and after an in-process
/// review, every row is compared.
pub(crate) fn review_claims_load(
    repo_root: &Path,
    prompt: &Path,
    prompt_text: &str,
    head: &str,
) -> Result<Option<ReviewClaims>, String> {
    use super::test_engine_selection::{selection_claims_file, selection_claims_path};
    let path = selection_claims_path(prompt);
    let Some(table) = selection_claims_file(repo_root, head, &path)? else {
        return Ok(None);
    };
    let rows = parse_claims(&table)
        .map_err(|errors| format!("claims table {path} is invalid: {}", errors.join("; ")))?;
    let resolved =
        super::finalize_scope::rounds_ledger_resolve(repo_root, prompt, Some(prompt_text))?;
    let plans = resolved.plans();
    let ledger = resolved.path;
    let scope = super::dispatch::resolve_scope(prompt)?;
    // A shared ledger holds one review for each member, and only the own one counts.
    let reviewed = super::finalize_scope::rounds_values_at(&ledger)?
        .iter()
        .rev()
        .find_map(|round| match &plans {
            Some(_) => round.get("reviews").and_then(|reviews| reviews.get(&scope)),
            None => round.get("review"),
        })
        .and_then(|review| review["head"].as_str().map(str::to_owned));
    let block = finalize_review_block(prompt_text);
    let in_process = block
        .iter()
        .any(|line| line.trim() == "Review Independence: DEGRADED_SAME_RUNTIME");
    let prior = (!in_process && !block.is_empty()).then(|| block.join("\n"));
    let changed = reviewed
        .as_deref()
        .filter(|_| !in_process)
        .and_then(|base| review_claims_changed_paths(repo_root, base, head));
    let needing = match &changed {
        Some(changed) => {
            let proof_files = review_claims_proof_files(repo_root, head, &rows);
            let mut selected =
                l3_rows_needing_review(&rows, changed, prior.as_deref(), &proof_files);
            let tracked = review_claims_tracked_paths(repo_root, head);
            selected.extend(l3_rows_without_code_path(&rows, &tracked));
            let carried = merge_l3_verdicts(&rows, prior.as_deref(), &[]);
            let lines: Vec<&str> = carried.lines().collect();
            let carried = review_claims_table(&lines).map_or_else(Vec::new, |(rows, _)| rows);
            rows.iter()
                .map(|row| row.id.clone())
                .filter(|id| {
                    selected.contains(id)
                        || !carried
                            .iter()
                            .any(|(known, verdict)| known == id && verdict == "PASS")
                })
                .collect()
        }
        None => rows.iter().map(|row| row.id.clone()).collect(),
    };
    Ok(Some(ReviewClaims {
        rows,
        needing,
        prior,
        head: head.to_owned(),
        ledger,
        plans,
        scope,
        repo_root: repo_root.to_path_buf(),
        prompt: prompt.to_path_buf(),
        prompt_text: prompt_text.to_owned(),
        gate_answer: std::cell::OnceCell::new(),
    }))
}

/// The paths that differ between `base` and `head`, or none when git cannot compare them.
fn review_claims_changed_paths(
    repo_root: &Path,
    base: &str,
    head: &str,
) -> Option<BTreeSet<String>> {
    if base.starts_with('-') || head.starts_with('-') {
        return None;
    }
    let output = std::process::Command::new("git")
        .current_dir(repo_root)
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            base,
            head,
            "--",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// The files of the commit `head`, or none when git cannot list them, so every row is compared.
fn review_claims_tracked_paths(repo_root: &Path, head: &str) -> BTreeSet<String> {
    if head.starts_with('-') {
        return BTreeSet::new();
    }
    std::process::Command::new("git")
        .current_dir(repo_root)
        .args(["ls-tree", "-r", "-z", "--full-tree", "--name-only", head])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The files that define the test that each claims row cites, by row ID. A row whose package or
/// test cannot be found has no entry, so the review compares it again.
fn review_claims_proof_files(
    repo_root: &Path,
    head: &str,
    rows: &[ClaimRow],
) -> BTreeMap<String, BTreeSet<String>> {
    let mut files = BTreeMap::new();
    if !rows
        .iter()
        .any(|row| matches!(row.proof, ClaimProof::Test { .. }))
    {
        return files;
    }
    let metadata = std::process::Command::new("cargo")
        .current_dir(repo_root)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice::<serde_json::Value>(&output.stdout).ok());
    let Some(packages) = metadata
        .as_ref()
        .and_then(|value| value["packages"].as_array())
    else {
        return files;
    };
    for row in rows {
        let ClaimProof::Test { package, case } = &row.proof else {
            continue;
        };
        let name = case.rsplit("::").next().unwrap_or_default();
        if name.is_empty() || !name.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
            continue;
        }
        let found: BTreeSet<String> = packages
            .iter()
            .filter(|entry| entry["name"].as_str() == Some(package.as_str()))
            .filter_map(|entry| Path::new(entry["manifest_path"].as_str()?).parent())
            .flat_map(|directory| review_claims_test_files(directory, head, name))
            .collect();
        if !found.is_empty() {
            files.insert(row.id.clone(), found);
        }
    }
    files
}

/// The repository paths under `directory` that define the test `name` at `head`.
fn review_claims_test_files(directory: &Path, head: &str, name: &str) -> Vec<String> {
    if head.starts_with('-') {
        return Vec::new();
    }
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .current_dir(directory)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let pattern = format!("fn[[:space:]]+{name}[[:space:]]*[(<]");
    let search = ["grep", "--full-name", "-l", "-z", "-E", "-e"];
    let mut args = search.to_vec();
    args.extend([pattern.as_str(), head, "--", "*.rs"]);
    git(&args)
        .unwrap_or_default()
        .split('\0')
        .filter_map(|entry| entry.split_once(':').map(|(_, path)| path))
        .filter(|path| {
            git(&["show", &format!("{head}:{path}")])
                .is_some_and(|content| review_claims_defines_test(&content, name))
        })
        .map(str::to_owned)
        .collect()
}

/// True when `content` defines a function `name` that carries a test attribute.
fn review_claims_defines_test(content: &str, name: &str) -> bool {
    let keyword = ["fn", name].join(" ");
    let mut attributed = false;
    for line in content.lines().map(str::trim) {
        if line.starts_with("#[") && line.contains("test") {
            attributed = true;
        }
        let defines = line.match_indices(&keyword).any(|(at, found)| {
            let before = line[..at].chars().next_back();
            let after = line[at + found.len()..].trim_start().chars().next();
            before.is_none_or(|ch| ch.is_whitespace() || ch == ']')
                && matches!(after, Some('(' | '<'))
        });
        if defines && attributed {
            return true;
        }
        if !(line.is_empty() || line.starts_with("#[") || line.starts_with("//")) {
            attributed = false;
        }
    }
    false
}

impl ReviewClaims {
    /// True when the finalize gate records no round for the reviewed HEAD, because it runs no
    /// test command or its selection is empty.
    fn review_claims_gate_opens_no_round(&self) -> Result<bool, String> {
        self.gate_answer
            .get_or_init(|| self.review_claims_gate_select())
            .clone()
    }

    fn review_claims_gate_select(&self) -> Result<bool, String> {
        let (selection, planned) = super::documentation_verification::select_finalize_planned(
            &self.repo_root,
            &self.prompt,
            &self.prompt_text,
            None,
        )?;
        if selection.head.as_deref() != Some(self.head.as_str()) {
            return Err(format!("HEAD moved from the reviewed HEAD {}", self.head));
        }
        if let Some(blocker) = selection.test_blocker {
            return Err(blocker);
        }
        Ok(planned.is_none_or(|planned| planned.opens_no_round()))
    }

    /// The review contract part for a dispatched reviewer. It lists only the rows to compare.
    pub(crate) fn review_claims_instruction(&self) -> String {
        let listed: Vec<ClaimRow> = self
            .rows
            .iter()
            .filter(|row| self.needing.contains(&row.id))
            .cloned()
            .collect();
        let carried = self.rows.len() - listed.len();
        if listed.is_empty() {
            return format!(
                "\n**Claims rows (L3).** No claims row needs comparison. The gal binary carries the verdicts of all {carried} claims row(s), so return no claims table.\n"
            );
        }
        format!(
            "\n**Claims rows (L3).** Compare each row below with the code at the reviewed HEAD. A rationale row that describes executable behavior is FAIL. After the requirements table, leave a blank line and return exactly one table `| ID | Verdict | Commit |` with one row for each listed ID. Verdict is PASS or FAIL. Commit is {}. The gal binary carries the verdicts of the other {carried} claims row(s), so list no other ID.\n\n{}",
            self.head,
            merge_l3_verdicts(&listed, None, &[])
        )
    }

    /// The review contract part for an in-process review, which compares every row.
    pub(crate) fn review_claims_in_process(&self) -> String {
        format!(
            "\n**Claims rows (L3).** Compare every row below with the code at HEAD {}. A rationale row that describes executable behavior is FAIL. Nothing is carried forward. After the requirements table, leave a blank line and write this whole table with the Verdict PASS or FAIL and the Commit of each row.\n\n{}",
            self.head,
            merge_l3_verdicts(&self.rows, None, &[])
        )
    }

    /// Checks the verdict table of a reviewer receipt and returns the receipt with the full
    /// claims table in its place. An error is a format error of the review.
    pub(crate) fn review_claims_payload(&self, receipt: &str) -> Result<String, String> {
        let lines: Vec<&str> = receipt.lines().collect();
        if review_claims_table(&lines).is_some() {
            return Err("the review writes the full claims table, which only gal writes".into());
        }
        let headers: Vec<usize> = (0..lines.len())
            .filter(|&index| split_md_row(lines[index]) == REVIEW_VERDICT_COLUMNS)
            .collect();
        if headers.len() > 1 {
            return Err("the review holds more than one claims verdict table".into());
        }
        let mut fresh: Vec<(String, String, String)> = Vec::new();
        let mut covered = None;
        if let Some(&start) = headers.first() {
            let mut end = start + 1;
            while let Some(line) = lines.get(end).map(|line| line.trim()) {
                if !line.starts_with('|') {
                    break;
                }
                end += 1;
                if is_separator_md_row(line) {
                    continue;
                }
                let Ok([id, verdict, commit]) = <[String; 3]>::try_from(split_md_row(line)) else {
                    return Err(format!(
                        "claims verdict row does not have three cells: {line}"
                    ));
                };
                if !self.needing.contains(&id) {
                    return Err(format!(
                        "{id}: the review was not asked for this claims row"
                    ));
                }
                if fresh.iter().any(|(known, _, _)| *known == id) {
                    return Err(format!("{id}: the review gives two claims verdicts"));
                }
                if !matches!(verdict.as_str(), "PASS" | "FAIL") {
                    return Err(format!(
                        "{id}: claims verdict {verdict:?} is not PASS or FAIL"
                    ));
                }
                if commit != self.head {
                    return Err(format!(
                        "{id}: claims Commit {commit:?} is not the reviewed HEAD {}",
                        self.head
                    ));
                }
                fresh.push((id, verdict, commit));
            }
            covered = Some(start..end);
        }
        let missing: Vec<&str> = self
            .needing
            .iter()
            .filter(|id| !fresh.iter().any(|(known, _, _)| known == *id))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "the review gives no claims verdict for {}",
                missing.join(", ")
            ));
        }
        super::finalize_scope::rounds_review_room(&self.ledger, &self.head, || {
            self.review_claims_gate_opens_no_round()
        })?;
        let table = merge_l3_verdicts(&self.rows, self.prior.as_deref(), &fresh);
        // Without a verdict table the full table follows the requirements table.
        let covered = covered.unwrap_or_else(|| {
            let is_row = |line: &&str| line.trim_start().starts_with('|');
            let first = lines.iter().position(is_row).unwrap_or(lines.len());
            let end = lines[first..]
                .iter()
                .position(|line| !is_row(line))
                .map_or(lines.len(), |length| first + length);
            end..end
        });
        let mut payload: Vec<&str> = lines[..covered.start].to_vec();
        if payload.last().is_some_and(|line| !line.trim().is_empty()) {
            payload.push("");
        }
        payload.extend(table.lines());
        if lines
            .get(covered.end)
            .is_some_and(|line| !line.trim().is_empty())
        {
            payload.push("");
        }
        payload.extend(&lines[covered.end..]);
        Ok(format!("{}\n", payload.join("\n")))
    }

    /// Records the placed review in the round ledger. `rendered` is the prompt that holds it.
    pub(crate) fn review_claims_record(&self, rendered: &str) -> Result<(), String> {
        let block = finalize_review_block(rendered);
        let unresolved: Vec<String> = review_claims_table(&block)
            .ok_or("the placed review holds no claims table")?
            .0
            .into_iter()
            .filter(|(_, verdict)| verdict != "PASS")
            .map(|(id, _)| id)
            .collect();
        let verdict = if review_approves_landing(rendered) {
            "PASS"
        } else {
            "REVISE"
        };
        super::finalize_scope::record_round_review(
            &self.ledger,
            self.plans.as_deref(),
            &self.scope,
            &self.head,
            verdict,
            &unresolved,
            || self.review_claims_gate_opens_no_round(),
        )
    }
}

/// For a plan with a claims table, the placed review holds every claims row with a verdict.
fn review_claims_complete(repo_root: &Path, prompt: &Path, text: &str) -> Result<(), String> {
    let path = super::test_engine_selection::selection_claims_path(prompt);
    let table = match std::fs::read_to_string(repo_root.join(&path)) {
        Ok(table) => table,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("claims table {path} cannot be read: {error}")),
    };
    let rows = parse_claims(&table)
        .map_err(|errors| format!("claims table {path} is invalid: {}", errors.join("; ")))?;
    let block = finalize_review_block(text);
    let judged = review_claims_table(&block).map_or_else(Vec::new, |(rows, _)| rows);
    let missing: Vec<&str> = rows
        .iter()
        .filter(|row| {
            !judged
                .iter()
                .any(|(id, verdict)| *id == row.id && matches!(verdict.as_str(), "PASS" | "FAIL"))
        })
        .map(|row| row.id.as_str())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the claims table of the review has no verdict for {}",
            missing.join(", ")
        ))
    }
}

/// Record the dispatcher writes beside its review receipt.
const REVIEW_APPROVAL_RECORD: &str = "review-approval.json";

/// The text of the managed review block, up to the next heading.
fn finalize_review_block(text: &str) -> Vec<&str> {
    text.lines()
        .skip_while(|line| !line.starts_with("### Finalize Review "))
        .skip(1)
        .take_while(|line| !line.starts_with("## ") && !line.starts_with("### "))
        .collect()
}

/// The header of the table with the verdict of every claims row, which the binary writes.
const REVIEW_CLAIMS_COLUMNS: [&str; 6] = ["ID", "Claim", "Code", "Proof", "Verdict", "Commit"];
/// The header of the table that a dispatched reviewer returns.
const REVIEW_VERDICT_COLUMNS: [&str; 3] = ["ID", "Verdict", "Commit"];

/// The ID and verdict of each row of a claims verdict table, and the lines that it covers.
type ReviewClaimsTable = (Vec<(String, String)>, std::ops::Range<usize>);

/// The first claims verdict table of `lines`. A claim cell can hold a `|`, so the verdict is
/// read from the end of its row.
fn review_claims_table(lines: &[&str]) -> Option<ReviewClaimsTable> {
    let start = lines
        .iter()
        .position(|line| split_md_row(line) == REVIEW_CLAIMS_COLUMNS)?;
    let mut rows = Vec::new();
    let mut end = start + 1;
    while let Some(line) = lines.get(end).map(|line| line.trim()) {
        if !line.starts_with('|') {
            break;
        }
        end += 1;
        if is_separator_md_row(line) {
            continue;
        }
        let inner = line.strip_prefix('|').unwrap_or(line);
        let inner = inner.strip_suffix('|').unwrap_or(inner);
        let id = inner.split('|').next().unwrap_or_default().trim();
        let verdict = inner.rsplit('|').nth(1).unwrap_or_default().trim();
        rows.push((id.to_owned(), verdict.to_owned()));
    }
    Some((rows, start..end))
}

/// A review approves landing when it has no `FAIL` cell, no blocking finding and no claims row
/// without a `PASS` verdict.
fn review_approves_landing(review: &str) -> bool {
    let mut block = finalize_review_block(review);
    if let Some((rows, covered)) = review_claims_table(&block) {
        if rows.iter().any(|(_, verdict)| verdict != "PASS") {
            return false;
        }
        // The claim cells quote documents, so no phrase of them is a finding.
        block.drain(covered);
    }
    !block.iter().any(|line| {
        let plain = line.replace(['*', '`'], "").to_ascii_lowercase();
        plain.contains("blocking: yes")
            || (plain.trim_start().starts_with('|') && plain.contains("| fail — "))
    })
}

fn review_dispatch_path(repo_root: &Path, prompt: &Path, name: &str) -> Result<PathBuf, String> {
    Ok(repo_root.join(super::dispatch::resolve_receipt_path(
        Some(prompt),
        Some("finalize-review"),
        name,
    )?))
}

/// Records the landing decision of one dispatched review, bound to the selection it
/// reviewed. `rendered` is the prompt text that holds the placed review block.
pub(crate) fn publish_review_approval(
    repo_root: &Path,
    prompt: &Path,
    selection_binding: &str,
    review: &[u8],
    rendered: &str,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let path = review_dispatch_path(repo_root, prompt, REVIEW_APPROVAL_RECORD)?;
    let approves = review_approves_landing(rendered);
    let record = serde_json::json!({
        "version": 1,
        "selection_sha256": format!("{:x}", Sha256::digest(selection_binding.as_bytes())),
        "review_sha256": format!("{:x}", Sha256::digest(review)),
        "verdict": if approves { "approve" } else { "revise" },
        "landing_approval": approves,
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(&path, record.to_string())
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// A dispatched review grants landing only through its approving record. An in-process
/// review of an absent route has no dispatcher and therefore no record.
fn verify_landing_approval(repo_root: &Path, prompt: &Path, text: &str) -> Result<(), String> {
    if finalize_review_block(text)
        .iter()
        .any(|line| line.trim() == "Review Independence: DEGRADED_SAME_RUNTIME")
    {
        return Ok(());
    }
    // A prompt outside the canonical plan layout has no dispatch directory.
    let Ok(record) = review_dispatch_path(repo_root, prompt, REVIEW_APPROVAL_RECORD) else {
        return Ok(());
    };
    let receipt = review_dispatch_path(repo_root, prompt, "finalize-review.receipt.md")?;
    let bytes = match std::fs::read(&record) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !receipt.exists() => {
            return Ok(());
        }
        Err(error) => return Err(format!("review approval record unavailable: {error}")),
    };
    let record: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("review approval record is invalid: {error}"))?;
    if record["version"] != 1 {
        return Err("review approval record has an unsupported version".into());
    }
    if record["landing_approval"] != true || record["verdict"] != "approve" {
        return Err("the dispatched review did not approve landing".into());
    }
    Ok(())
}

/// The bounded raw evidence view that the gate writes beside the review receipt.
const REVIEW_EVIDENCE_VIEW: &str = "evidence-view.md";
/// The most bytes of the fixed-range diff that the view embeds.
const REVIEW_DIFF_BUDGET: usize = 2_097_152;
/// The most bytes of raw output that the view keeps.
const REVIEW_OUTPUT_BUDGET: usize = 4_194_304;

/// What produced a pair of output streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewStageKind {
    Build,
    Metadata,
    List,
    ListIgnored,
    Sysroot,
    CaseUnit,
    OtherUnit,
    Command,
}

/// One output stream with the digest recorded for it. A stream whose original output no longer
/// exists has no content.
#[derive(Debug, Clone)]
struct ReviewStream {
    label: &'static str,
    digest: String,
    content: Option<Vec<u8>>,
}

/// One stage, unit or command of the view.
#[derive(Debug, Clone)]
struct ReviewEntry {
    kind: ReviewStageKind,
    /// The heading that groups the entry.
    section: String,
    name: String,
    facts: Vec<String>,
    /// Exit 0 for a stage or command, and a passed result for a unit.
    passed: bool,
    /// Passed in an earlier round and was not rerun in the last one.
    earlier_pass: bool,
    cited: bool,
    streams: Vec<ReviewStream>,
}

/// The kind of a recorded stage process.
fn review_evidence_stage_kind(kind: &str) -> Option<ReviewStageKind> {
    Some(match kind {
        "build" => ReviewStageKind::Build,
        "metadata" => ReviewStageKind::Metadata,
        "list" => ReviewStageKind::List,
        "list-ignored" => ReviewStageKind::ListIgnored,
        "sysroot" => ReviewStageKind::Sysroot,
        _ => return None,
    })
}

/// True when the view shows only the size and digest of the streams of `entry`. A cited unit
/// always has its output attached.
fn review_stream_is_compact(entry: &ReviewEntry) -> bool {
    use ReviewStageKind::{Build, CaseUnit, Command, Metadata};
    use ReviewStageKind::{List, ListIgnored, Sysroot};
    !entry.cited
        && !matches!(entry.kind, List | ListIgnored | Sysroot)
        && (entry.earlier_pass
            || entry.passed && matches!(entry.kind, Build | Metadata | CaseUnit | Command))
}

/// Raw output as an indented block, so that no output line can pose as a line of the view.
fn review_evidence_text(content: &[u8]) -> String {
    String::from_utf8_lossy(content)
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect()
}

/// Renders every entry. Each stream is compared with its recorded digest first, and the kept
/// output has to fit the budget as a whole. Nothing is truncated.
fn review_evidence_streams(entries: &[ReviewEntry]) -> Result<String, String> {
    let mut text = String::new();
    let mut section = "";
    let mut kept = 0usize;
    let mut sizes = Vec::new();
    for entry in entries {
        if entry.section != section {
            section = &entry.section;
            text.push_str(&format!("## {section}\n\n"));
        }
        let compact = review_stream_is_compact(entry);
        text.push_str(&format!("### {}\n\n", entry.name));
        for fact in &entry.facts {
            text.push_str(&format!("- {fact}\n"));
        }
        let mut size = 0usize;
        for stream in &entry.streams {
            let Some(content) = &stream.content else {
                text.push_str(&format!(
                    "- {}: sha256 {}; the original output no longer exists\n",
                    stream.label, stream.digest
                ));
                continue;
            };
            let digest = format!("{:x}", sha2::Sha256::digest(content));
            if digest != stream.digest {
                return Err(format!(
                    "finalize-review-evidence-invalid: the {} of {} has sha256 {digest}, and the recorded digest is {}",
                    stream.label, entry.name, stream.digest
                ));
            }
            size += content.len();
            text.push_str(&format!(
                "- {}: {} B; sha256 {digest}\n",
                stream.label,
                content.len()
            ));
            if !compact {
                kept += content.len();
                // The block stays empty for an empty stream.
                if !content.is_empty() {
                    text.push('\n');
                    text.push_str(&review_evidence_text(content));
                    text.push('\n');
                }
            }
        }
        sizes.push(format!("{}={size} B", entry.name));
        text.push('\n');
    }
    if kept > REVIEW_OUTPUT_BUDGET {
        return Err(format!(
            "finalize-review-evidence-over-budget: the kept raw output is {kept} B and the budget is {REVIEW_OUTPUT_BUDGET} B; bytes of every stage and unit: [{}]; no evidence view was written",
            sizes.join("; ")
        ));
    }
    Ok(text)
}

/// The diff of one file, or of one excluded workflow-state file.
type ReviewDiffFile = (String, Vec<u8>);

/// Workflow state that the reviewed diff leaves out. The list is closed.
fn review_evidence_is_workflow_state(path: &str) -> bool {
    path == ".dev/state.md" || path.starts_with(".dev/plans/") && path.ends_with(".md")
}

/// The diff of each changed file from `base` to `head`, renames shown as two files.
fn review_evidence_diff(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<ReviewDiffFile>, String> {
    let git = |format: &[&str]| -> Result<Vec<u8>, String> {
        let output = super::test_engine::testrun_git_command(repo)
            .args(["-c", "core.quotepath=false", "diff", "--no-color"])
            .args(["--no-ext-diff", "--no-textconv", "--no-renames"])
            .args(format)
            .args([base, head, "--"])
            .output()
            .map_err(|error| format!("finalize-review-evidence-invalid: git diff: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "finalize-review-evidence-invalid: git diff {base} {head} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(output.stdout)
    };
    let names = git(&["--name-status", "-z"])?;
    let patch = git(&["--patch"])?;
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in patch.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            starts.push(offset);
        }
        offset += line.len();
    }
    let ends = starts.iter().skip(1).copied().chain([patch.len()]);
    let mut chunks = starts.iter().copied().zip(ends);
    let mismatch = || {
        "finalize-review-evidence-invalid: the diff does not match its list of changed files"
            .to_string()
    };
    let mut fields = names.split(|byte| *byte == 0);
    let mut files = Vec::new();
    while let Some(status) = fields.next().filter(|status| !status.is_empty()) {
        let path = String::from_utf8_lossy(fields.next().ok_or_else(mismatch)?).into_owned();
        // A change of the file type is printed as a removal and an addition.
        let parts = if status == b"T" { 2 } else { 1 };
        let mut content = Vec::new();
        for _ in 0..parts {
            let (start, end) = chunks.next().ok_or_else(mismatch)?;
            content.extend_from_slice(&patch[start..end]);
        }
        files.push((path, content));
    }
    if chunks.next().is_some() {
        return Err(mismatch());
    }
    Ok(files)
}

/// The diff part of the view. A diff over its budget is not embedded, and the reviewer reads the
/// fixed range with git. The excluded files follow the diff.
fn review_evidence_diff_section(
    range: &str,
    included: &[ReviewDiffFile],
    excluded: &[ReviewDiffFile],
) -> String {
    let bytes: usize = included.iter().map(|(_, content)| content.len()).sum();
    let mut text = format!("## Diff\n\nRange: {range}\nBytes: {bytes}\n\n");
    if bytes > REVIEW_DIFF_BUDGET {
        text.push_str(&format!(
            "The diff is over the budget of {REVIEW_DIFF_BUDGET} B, so this view does not hold it. The reviewer reads the fixed-range diff {range} with git. Bytes per file:\n\n"
        ));
        for (path, content) in included {
            text.push_str(&format!("- {path}: {} B\n", content.len()));
        }
    } else {
        for (_, content) in included {
            text.push_str(&review_evidence_text(content));
        }
    }
    text.push_str("\n### Excluded Paths\n\n");
    if excluded.is_empty() {
        text.push_str("None.\n");
    }
    for (path, content) in excluded {
        text.push_str(&format!(
            "- {path}: {} B; workflow state is left out of the reviewed diff\n",
            content.len()
        ));
    }
    text
}

/// The digest that the shared evidence index recorded for one stream of a unit result.
fn review_evidence_index_digest(
    repo: &Path,
    unit_key: &str,
    run_record: &str,
    unit_id: &str,
    label: &str,
) -> Result<String, String> {
    let missing = || {
        format!(
            "finalize-review-evidence-invalid: no recorded {label} digest for unit {unit_id} of {run_record}"
        )
    };
    if unit_key.is_empty() || !unit_key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(missing());
    }
    let folder = super::test_evidence_index::index_dir(repo)
        .ok_or_else(missing)?
        .join(unit_key);
    std::fs::read_dir(folder)
        .map_err(|_| missing())?
        .filter_map(|file| std::fs::read(file.ok()?.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find(|entry| entry["run_record"] == run_record && entry["unit_id"] == unit_id)
        .and_then(|entry| {
            entry["output"][format!("{label}_sha256")]
                .as_str()
                .map(str::to_owned)
        })
        .ok_or_else(missing)
}

/// One unit of a run record as a view entry. `earlier` names the round of a result that the last
/// round did not rerun.
fn review_evidence_unit(
    repo: &Path,
    record_path: &str,
    record: &serde_json::Value,
    unit: &serde_json::Value,
    section: &str,
    earlier: Option<&str>,
) -> Result<ReviewEntry, String> {
    let text = |value: &serde_json::Value| value.as_str().unwrap_or("unknown").to_owned();
    let id = text(&unit["unit_id"]);
    let status = text(&unit["status"]);
    let command = record["selection"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry["id"].as_str()?, entry)))
        .filter(|(owner, _)| super::test_engine::testrun_ledger_id_covers(&id, owner))
        .max_by_key(|(owner, _)| owner.len())
        .map(|(_, entry)| text(&entry["command"]));
    let kind = if id.starts_with("list-") {
        ReviewStageKind::List
    } else if unit["case"].is_string() {
        ReviewStageKind::CaseUnit
    } else {
        ReviewStageKind::OtherUnit
    };
    let mut facts = Vec::new();
    if let Some(command) = command {
        facts.push(format!("command: {command}"));
    }
    if let Some(case) = unit["case"].as_str() {
        facts.push(format!("case: {case}"));
    }
    facts.push(format!("result: {status}"));
    facts.push(format!("duration_ms: {}", unit["elapsed_ms"]));
    let earlier_pass = earlier.is_some() && matches!(status.as_str(), "passed" | "skipped");
    if let Some(round) = earlier.filter(|_| earlier_pass) {
        facts.push(format!("passed in {round} and was not rerun after it"));
    }
    let citation = unit.get("citation");
    if let Some(citation) = citation {
        facts.push(format!(
            "cited: original tested commit {}; original build ID {}; original unit {}; the stream sha256 values are the recorded output hashes",
            text(&citation["original_tested_commit"]),
            text(&citation["original_build_id"]),
            text(&citation["original_unit_id"])
        ));
    }
    let unit_key = unit["evidence"]["unit_key_digest"]
        .as_str()
        .unwrap_or_default();
    let mut streams = Vec::new();
    for label in ["stdout", "stderr"] {
        let (digest, path) = match citation {
            Some(citation) => {
                let original = text(&citation["original_run_record"]);
                let original_id = text(&citation["original_unit_id"]);
                let digest =
                    review_evidence_index_digest(repo, unit_key, &original, &original_id, label)?;
                let folder = Path::new(&original)
                    .parent()
                    .map(|run| run.join("units").join(&original_id))
                    .filter(|folder| folder.is_dir());
                (
                    digest,
                    folder.map(|folder| folder.join(format!("{label}.log"))),
                )
            }
            None => {
                let digest = match unit[format!("{label}_sha256")].as_str() {
                    Some(digest) => digest.to_owned(),
                    None => review_evidence_index_digest(repo, unit_key, record_path, &id, label)?,
                };
                let run = Path::new(record_path).parent().unwrap_or(repo);
                (
                    digest,
                    Some(run.join(unit[label].as_str().unwrap_or_default())),
                )
            }
        };
        let content = path
            .map(|path| {
                std::fs::read(&path).map_err(|error| {
                    format!(
                        "finalize-review-evidence-invalid: cannot read {}: {error}",
                        path.display()
                    )
                })
            })
            .transpose()?;
        streams.push(ReviewStream {
            label,
            digest,
            content,
        });
    }
    Ok(ReviewEntry {
        kind,
        section: section.to_owned(),
        name: id,
        facts,
        passed: status == "passed",
        earlier_pass,
        cited: citation.is_some(),
        streams,
    })
}

/// The recorded processes of every stage of one run record as view entries.
fn review_evidence_stages(
    record_path: &str,
    record: &serde_json::Value,
    section: &str,
) -> Result<Vec<ReviewEntry>, String> {
    let invalid = |what: String| format!("finalize-review-evidence-invalid: {what}");
    let run = Path::new(record_path).parent().unwrap_or(Path::new("."));
    let mut entries = Vec::new();
    for stage in record["stages"].as_array().into_iter().flatten() {
        let stage_name = stage["name"].as_str().unwrap_or("unknown");
        let processes = stage["processes"].as_array().into_iter().flatten();
        for (position, process) in processes.enumerate() {
            let run_id = record["run_id"].as_str().unwrap_or("unknown");
            let name = format!("stage {stage_name} process {position} of {run_id}");
            let kind = process["kind"]
                .as_str()
                .and_then(review_evidence_stage_kind)
                .ok_or_else(|| invalid(format!("unknown stage kind of {name}")))?;
            let mut streams = Vec::new();
            for label in ["stdout", "stderr"] {
                let (Some(file), Some(digest)) = (
                    process[label].as_str(),
                    process[format!("{label}_sha256")].as_str(),
                ) else {
                    return Err(invalid(format!("no recorded {label} of {name}")));
                };
                let path = run.join(file);
                let content = std::fs::read(&path)
                    .map_err(|error| invalid(format!("cannot read {}: {error}", path.display())))?;
                streams.push(ReviewStream {
                    label,
                    digest: digest.to_owned(),
                    content: Some(content),
                });
            }
            let passed = process["exit_code"].as_i64() == Some(0);
            let command = process["command"].as_str().unwrap_or("unknown");
            entries.push(ReviewEntry {
                kind,
                section: section.to_owned(),
                name,
                facts: vec![
                    format!("command: {command}"),
                    format!(
                        "result: {}; exit code {}",
                        if passed { "passed" } else { "failed" },
                        process["exit_code"]
                    ),
                ],
                passed,
                earlier_pass: false,
                cited: false,
                streams,
            });
        }
    }
    Ok(entries)
}

/// The test units of every ledger round in round order, each result under the last round that ran
/// it, and the notes about results that have no output to show.
fn review_evidence_rounds(
    repo: &Path,
    prompt: &Path,
) -> Result<(Vec<ReviewEntry>, Vec<String>), String> {
    let rounds = match super::finalize_scope::rounds_ledger_values(repo, prompt) {
        Ok(rounds) => rounds,
        Err(error) => return Ok((Vec::new(), vec![format!("round ledger: {error}")])),
    };
    let mut seen = BTreeSet::new();
    let mut found: Vec<Vec<ReviewEntry>> = Vec::new();
    let mut notes = Vec::new();
    for (index, round) in rounds.iter().enumerate().rev() {
        let head = round["head"].as_str().unwrap_or("unknown");
        let name = format!("round {} at HEAD {head}", round["round"]);
        let earlier = (index + 1 < rounds.len()).then_some(name.as_str());
        // The gate run comes first, then the runs of the merge steps.
        let records = [&round["run_record"]]
            .into_iter()
            .chain(round["folded_run_records"].as_array().into_iter().flatten())
            .chain([&round["merge"]["run_record"]])
            .filter_map(serde_json::Value::as_str);
        let mut entries = Vec::new();
        let mut stages = Vec::new();
        let mut ran = BTreeSet::new();
        for record_path in records.collect::<Vec<_>>().into_iter().rev() {
            if !Path::new(record_path).exists() {
                notes.push(format!(
                    "{name}: the run record {record_path} no longer exists, so the view holds no result or output of it"
                ));
                continue;
            }
            let record: serde_json::Value = std::fs::read(record_path)
                .map_err(|error| error.to_string())
                .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
                .map_err(|error| {
                    format!("finalize-review-evidence-invalid: cannot read {record_path}: {error}")
                })?;
            // The records are read newest first, so each one goes in front.
            let section = format!("Engine Stages, {name}");
            let mut own_stages = review_evidence_stages(record_path, &record, &section)?;
            own_stages.append(&mut stages);
            stages = own_stages;
            let section = format!("Test Units, {name}");
            let mut own = Vec::new();
            for unit in record["units"].as_array().into_iter().flatten() {
                let entry =
                    review_evidence_unit(repo, record_path, &record, unit, &section, earlier)?;
                ran.extend(
                    entry
                        .facts
                        .iter()
                        .filter_map(|fact| fact.strip_prefix("command: "))
                        .map(str::to_owned),
                );
                // A listing belongs to its run, and a later run of a unit replaces this one.
                let key = if entry.kind == ReviewStageKind::List {
                    format!("{record_path}\0{}", entry.name)
                } else if let Some(key) = unit["evidence"]["unit_key_digest"].as_str() {
                    key.to_owned()
                } else {
                    // The first fact of such a unit names its command.
                    format!("{:?}\0{}", entry.facts.first(), unit["case"])
                };
                if seen.insert(key) {
                    own.push(entry);
                }
            }
            own.append(&mut entries);
            entries = own;
        }
        let failed = [&round["failed_units"], &round["merge"]["failed_units"]]
            .into_iter()
            .filter_map(serde_json::Value::as_array)
            .flatten();
        for unit in failed {
            let command = unit["command"].as_str().unwrap_or("unknown");
            if earlier.is_none() && !ran.contains(command) {
                notes.push(format!(
                    "{name}: failed without a result to show: {command}"
                ));
            }
        }
        stages.append(&mut entries);
        found.push(stages);
    }
    found.reverse();
    notes.reverse();
    Ok((found.into_iter().flatten().collect(), notes))
}

/// The path of the evidence view of `prompt`.
pub(crate) fn review_evidence_view_path(
    repo_root: &Path,
    prompt: &Path,
) -> Result<PathBuf, String> {
    review_dispatch_path(repo_root, prompt, REVIEW_EVIDENCE_VIEW)
}

fn review_evidence_view_discard(repo_root: &Path, prompt: &Path) -> Result<(), String> {
    // A prompt outside the canonical plan layout has no dispatch directory.
    let Ok(path) = review_evidence_view_path(repo_root, prompt) else {
        return Ok(());
    };
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(format!(
            "finalize-review-evidence-invalid: cannot remove {}: {error}",
            path.display()
        )),
        _ => Ok(()),
    }
}

/// Writes the evidence view of one gate: the bound selection, the non-test commands, the test
/// units by ledger round and the fixed-range diff. It holds no review result. Nothing is written
/// when a stream differs from its digest or the kept output is over the budget.
pub(crate) fn review_evidence_view_write(
    repo_root: &Path,
    prompt: &Path,
    selection: &super::documentation_verification::FinalizeVerificationSelection,
    commands: &[CommandRun],
) -> Result<PathBuf, String> {
    let path = review_evidence_view_path(repo_root, prompt)?;
    let mut entries: Vec<ReviewEntry> = commands
        .iter()
        .map(|run| {
            let status = match (&run.status, run.deadline) {
                (_, Some(deadline)) if run.timed_out => {
                    format!("timeout after {} seconds", deadline.as_secs())
                }
                (Ok(status), _) => format!("exit status {status}"),
                (Err(error), _) => format!("spawn error {error}"),
            };
            let result = if run.passed { "passed" } else { "failed" };
            let stream = |label, content: &Vec<u8>| ReviewStream {
                label,
                digest: format!("{:x}", sha2::Sha256::digest(content)),
                content: Some(content.clone()),
            };
            ReviewEntry {
                kind: ReviewStageKind::Command,
                section: "Non-Test Commands".into(),
                name: run.command.clone(),
                facts: vec![
                    format!("result: {result}; {status}"),
                    format!("duration_ms: {}", run.elapsed_ms),
                ],
                passed: run.passed,
                earlier_pass: false,
                cited: false,
                streams: vec![stream("stdout", &run.stdout), stream("stderr", &run.stderr)],
            }
        })
        .collect();
    let (units, notes) = review_evidence_rounds(repo_root, prompt)?;
    entries.extend(units);
    let base = selection.diff_base.as_deref();
    let head = selection.head.as_deref();
    let (excluded, included): (Vec<_>, Vec<_>) = match base.zip(head) {
        Some((base, head)) => review_evidence_diff(repo_root, base, head)?
            .into_iter()
            .partition(|(path, _)| review_evidence_is_workflow_state(path)),
        None => Default::default(),
    };
    let excluded_state: Vec<_> = excluded
        .iter()
        .map(|(path, content)| serde_json::json!({"path": path, "bytes": content.len()}))
        .collect();
    let mut text = format!(
        "# Finalize Review Evidence View\n\n## Binding\n\nSelection binding: {}\nHEAD: {}\nTree: {}\nCommon base: {}\nexcluded_workflow_state: {}\n\n",
        selection.binding(),
        head.unwrap_or("unavailable"),
        selection.tree.as_deref().unwrap_or("unavailable"),
        base.unwrap_or("unavailable"),
        serde_json::Value::from(excluded_state)
    );
    text.push_str(&review_evidence_streams(&entries)?);
    if !notes.is_empty() {
        text.push_str("## Round Notes\n\n");
        for note in notes {
            text.push_str(&format!("- {note}\n"));
        }
        text.push('\n');
    }
    match base.zip(head) {
        Some((base, head)) => text.push_str(&review_evidence_diff_section(
            &format!("{base}..{head}"),
            &included,
            &excluded,
        )),
        None => text.push_str(
            "## Diff\n\nNo fixed range is available. Full verification is required before review.\n",
        ),
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    super::pipeline_driver::atomic_write(&path, text.as_bytes()).map_err(|error| {
        format!(
            "finalize-review-evidence-invalid: cannot write {}: {error}",
            path.display()
        )
    })?;
    Ok(path)
}

/// The failed gate row of an evidence view that was not written.
fn review_evidence_row(error: &str) -> CheckOutcome {
    CheckOutcome {
        name: "finalize-review-evidence".into(),
        command: None,
        state: CheckState::Fail,
        summary: format!("BLOCKER {error}; next=repair the cause and rerun gal finalize-check")
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .replace('|', "\\|"),
    }
}

/// The ordered documentation commands that the full-mode receipt's
/// `verification-selection` row bound for this prompt. Hygiene-only mode reads
/// this recorded binding instead of selecting again. A row without the field
/// yields no value.
pub(crate) fn recorded_selection_commands(repo_root: &Path, prompt: &Path) -> Option<Vec<String>> {
    let path = default_receipt_path(prompt, HygieneMode::Full).ok()?;
    let path = if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    };
    let text = std::fs::read_to_string(path).ok()?;
    let binding = text
        .lines()
        .find_map(|line| line.strip_prefix("| verification-selection | pass | — | "))?
        .strip_suffix(" |")?;
    let binding: serde_json::Value = serde_json::from_str(binding).ok()?;
    binding["documentation_commands"]
        .as_array()?
        .iter()
        .map(|command| command.as_str().map(str::to_owned))
        .collect()
}

/// Test entry point that requires every declared documentation command.
#[cfg(test)]
pub(crate) fn evaluate_finalize_review_text(
    text: &str,
    repo_root: &Path,
    independence: ReviewIndependenceRule,
) -> CheckOutcome {
    evaluate_finalize_review_for_selection(text, repo_root, independence, None)
}

/// Check id shared by the hygiene row and the dispatch-time candidate validation.
const FINALIZE_REVIEW_SHAPE_CHECK: &str = "finalize-review-shape";

/// Value the `Review Independence:` line must carry on a dispatched review.
pub(crate) const DISPATCHED_REVIEW_INDEPENDENCE: &str = "full";

/// How strictly the single `Review Independence:` line is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewIndependenceRule {
    /// Hygiene mode: any value passes, because an in-process review writes
    /// `DEGRADED_SAME_RUNTIME`.
    Any,
    /// A dispatched review must carry exactly [`DISPATCHED_REVIEW_INDEPENDENCE`].
    MustBeFull,
    /// A host-subagent review must carry its exact degraded independence marker.
    MustBeHostSubagent,
}

/// The `finalize-review-shape` evaluator over prompt text held in memory. The
/// hygiene check reads the prompt file and calls this. The dispatcher calls it with
/// the candidate prompt before replacing the real file, so both paths accept and
/// reject the same review fixtures.
/// Validate the finalize review shape. `selected` is the ordered documentation
/// command list of the verification selection the review ran under. A
/// documentation row's L1 must cite every command in it, and the project config
/// is not read. `None` requires every documentation command the config declares.
pub(crate) fn evaluate_finalize_review_for_selection(
    text: &str,
    repo_root: &Path,
    independence: ReviewIndependenceRule,
    selected: Option<&[String]>,
) -> CheckOutcome {
    let name = FINALIZE_REVIEW_SHAPE_CHECK.to_string();
    let fail = |summary: String| CheckOutcome {
        name: name.clone(),
        command: None,
        state: CheckState::Fail,
        summary,
    };

    let lines: Vec<&str> = text.lines().collect();

    let Some(requirements_body) = review_section_body(&lines, "## Requirements") else {
        return fail("no ## Requirements section found".to_string());
    };
    let requirement_re = Regex::new(r"^- \[[ xX]\] R\d+ — ").unwrap();
    let requirement_count = requirements_body
        .iter()
        .filter(|l| requirement_re.is_match(l))
        .count();

    let Some(review_body) = review_section_body(&lines, "## Review Results") else {
        return fail("no ## Review Results section found".to_string());
    };

    let heading_positions: Vec<usize> = review_body
        .iter()
        .enumerate()
        .filter(|(_, l)| l.starts_with("### Finalize Review "))
        .map(|(idx, _)| idx)
        .collect();
    match heading_positions.len() {
        0 => {
            return fail(
                "no ### Finalize Review heading found under ## Review Results".to_string(),
            );
        }
        1 => {}
        n => {
            return fail(format!(
                "expected exactly one ### Finalize Review heading, found {n}"
            ));
        }
    }
    let heading_idx = heading_positions[0];
    let sub_start = heading_idx + 1;
    let sub_end = review_body[sub_start..]
        .iter()
        .position(|l| l.starts_with("### "))
        .map(|off| sub_start + off)
        .unwrap_or(review_body.len());
    let subsection = &review_body[sub_start..sub_end];

    let Some(header_idx) = subsection
        .iter()
        .position(|l| l.trim_start().starts_with('|'))
    else {
        return fail("no pipe table found after ### Finalize Review heading".to_string());
    };
    let header_cells = split_md_row(subsection[header_idx]);
    let required_headers = ["Requirement", "L1", "L2", "L3", "L4"];
    let mut column_index = std::collections::HashMap::new();
    for header in required_headers {
        let Some(idx) = header_cells.iter().position(|c| c == header) else {
            return fail(format!("table header missing {header} column"));
        };
        column_index.insert(header, idx);
    }

    let mut row_start = header_idx + 1;
    if let Some(sep_line) = subsection.get(row_start) {
        if is_separator_md_row(sep_line) {
            row_start += 1;
        }
    }
    let mut data_rows: Vec<Vec<String>> = Vec::new();
    let mut idx = row_start;
    while let Some(line) = subsection.get(idx) {
        if !line.trim_start().starts_with('|') {
            break;
        }
        data_rows.push(split_md_row(line));
        idx += 1;
    }
    let table_end = idx;

    if data_rows.len() != requirement_count {
        return fail(format!(
            "table has {} data row(s) against {} ## Requirements entries",
            data_rows.len(),
            requirement_count
        ));
    }

    let cell_re = Regex::new(r"^(PASS|FAIL|N/A) — \S").unwrap();
    let backtick_re = Regex::new(r"`([^`]+)`").unwrap();
    let identifier_re = Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap();
    let has_crates_tree = repo_root.join("crates").is_dir();

    let mut l1_tokens: Vec<(String, String)> = Vec::new(); // (row id, token)
    for row in &data_rows {
        let req_idx = column_index["Requirement"];
        let row_id = row.get(req_idx).cloned().unwrap_or_default();
        let layer_cells: Vec<(&str, &str)> = ["L1", "L2", "L3", "L4"]
            .iter()
            .map(|layer| {
                let idx = column_index[layer];
                (*layer, row.get(idx).map(String::as_str).unwrap_or(""))
            })
            .collect();
        for (layer, cell) in &layer_cells {
            if !cell_re.is_match(cell) {
                return fail(format!(
                    "row {row_id} cell {layer} is not in PASS/FAIL/N/A — <text> form: {cell:?}"
                ));
            }
            if *layer == "L4" {
                if let Err(error) = validate_l4_cell(cell, repo_root) {
                    return fail(format!("row {row_id} cell L4 is invalid: {error}"));
                }
            }
        }
        let l1_cell = layer_cells[0].1;
        if l1_cell.starts_with("N/A") {
            return fail(format!("row {row_id} L1 cell is N/A: {l1_cell:?}"));
        }
        if layer_cells.iter().all(|(_, c)| c.starts_with("N/A")) {
            return fail(format!("row {row_id} has all four layer cells N/A"));
        }
        let test_rows = super::test_plan_table::scan_test_plan_rows(text);
        let documentation_rows: Vec<_> = test_rows
            .iter()
            .filter(|row| {
                row.criteria_cell
                    .as_ref()
                    .and_then(|cell| serde_json::from_str::<serde_json::Value>(cell).ok())
                    .and_then(|criteria| criteria.as_array().cloned())
                    .is_some_and(|criteria| {
                        criteria.iter().any(|criterion| {
                            criterion["requirements"]
                                .as_array()
                                .is_some_and(|requirements| {
                                    requirements.iter().any(|requirement| {
                                        requirement.as_str() == Some(row_id.as_str())
                                    })
                                })
                        })
                    })
                    || (row.criteria_cell.is_none()
                        && test_rows.iter().all(|row| {
                            matches!(row.type_cell.as_str(), "documentation" | "grep" | "manual")
                        }))
            })
            .collect();
        if !documentation_rows.is_empty()
            && documentation_rows
                .iter()
                .all(|row| matches!(row.type_cell.as_str(), "documentation" | "grep" | "manual"))
            && (documentation_rows
                .iter()
                .any(|row| matches!(row.type_cell.as_str(), "documentation" | "grep"))
                || {
                    let declarations = super::prompt_check::verification_declarations(text);
                    !declarations.tasks.is_empty()
                        && declarations.tasks.iter().all(|(_, detail)| {
                            super::prompt_check::required_verification_layers(detail).as_deref()
                                == Some(&["contract-doc"][..])
                        })
                })
        {
            let configured: Option<Vec<String>>;
            let required = match selected {
                Some(selected) => Some(selected),
                None => {
                    configured = std::fs::read_to_string(repo_root.join(".dev/project.md"))
                        .ok()
                        .and_then(|project| {
                            super::documentation_verification::parse_documentation_config(&project)
                        })
                        .map(|config| config.commands.iter().map(|c| c.join(" ")).collect());
                    configured.as_deref()
                }
            };
            if !l1_cell.contains("diff")
                || !l1_cell.contains("output")
                || required.is_none_or(|commands| {
                    commands
                        .iter()
                        .any(|command| !l1_cell.contains(command.as_str()))
                })
            {
                return fail(format!("row {row_id} documentation L1 must cite the current diff and the output in the evidence view of every selected documentation command"));
            }
        }
        for cap in backtick_re.captures_iter(l1_cell) {
            let token = &cap[1];
            if identifier_re.is_match(token) && token.contains('_') {
                l1_tokens.push((row_id.clone(), token.to_string()));
            }
        }
    }

    if has_crates_tree {
        for (row_id, token) in &l1_tokens {
            if !citation_resolves(repo_root, token) {
                return fail(format!(
                    "row {row_id} L1 cell cites unresolvable test name `{token}`"
                ));
            }
        }
    }

    let independence_lines: Vec<&str> = subsection[table_end..]
        .iter()
        .copied()
        .filter(|l| l.trim_start().starts_with("Review Independence:"))
        .collect();
    if independence_lines.len() != 1 {
        return fail(format!(
            "expected exactly one Review Independence: line, found {}",
            independence_lines.len()
        ));
    }
    if independence != ReviewIndependenceRule::Any {
        let value = independence_lines[0]
            .trim_start()
            .trim_start_matches("Review Independence:")
            .trim();
        let expected = match independence {
            ReviewIndependenceRule::MustBeFull => DISPATCHED_REVIEW_INDEPENDENCE,
            ReviewIndependenceRule::MustBeHostSubagent => "DEGRADED_HOST_SUBAGENT",
            ReviewIndependenceRule::Any => unreachable!(),
        };
        if value != expected {
            return fail(format!(
                "review must carry exactly `Review Independence: {expected}`, found {value:?}"
            ));
        }
    }

    CheckOutcome {
        name,
        command: None,
        state: CheckState::Pass,
        summary: if has_crates_tree {
            format!(
                "{} requirement row(s) verified, {} L1 test citation(s) resolved",
                data_rows.len(),
                l1_tokens.len()
            )
        } else {
            format!(
                "{} requirement row(s) verified, skipped: no crates/ tree",
                data_rows.len()
            )
        },
    }
}

/// True when every cell in a split row is a markdown separator cell
/// (`-`/`:`). Sibling of `finalize_hygiene::is_separator_row`, kept local
/// because that one is private to its own module.
pub(crate) fn is_separator_md_row(line: &str) -> bool {
    let cells = split_md_row(line);
    !cells.is_empty()
        && cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':'))
}

/// Render a `finalize-check` receipt with the exact `mode: full|hygiene-only`
/// line the finalize contract checks at each use site. This wraps the shared
/// `Receipt::render()` rather than adding a `mode` field to `Receipt` itself,
/// since that struct is shared verbatim by six other check subcommands
/// (`boundary-check`, `converge-check`, `planning-check`, `prompt-check`,
/// `refining-check`, `pipeline-preflight`) that have no such concept.
fn render_finalize_receipt(receipt: &Receipt, mode: HygieneMode) -> String {
    let mut out = String::from("# finalize-check receipt\n\n");
    out.push_str(&format!(
        "overall: {}\n",
        if receipt.passed() { "pass" } else { "fail" }
    ));
    out.push_str(&format!("mode: {}\n\n", mode.as_str()));
    out.push_str("| check | state | command | summary |\n");
    out.push_str("| --- | --- | --- | --- |\n");
    for c in &receipt.checks {
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            c.name,
            c.state.as_str(),
            c.command.as_deref().unwrap_or("—"),
            c.summary,
        ));
    }
    out
}

/// Returns true if `target_rel` matches `.dev/plans/<slug>.prompt.md`.
fn is_canonical_execution_prompt(target_rel: &Path) -> bool {
    let norm = target_rel.to_string_lossy().replace('\\', "/");
    let rel_str = norm.strip_prefix("./").unwrap_or(&norm);
    if let Some(rest) = rel_str.strip_prefix(".dev/plans/") {
        if let Some(slug) = rest.strip_suffix(".prompt.md") {
            return !slug.is_empty() && !slug.contains('/');
        }
    }
    false
}

/// Run `gal finalize-check`. Parse args, run the wired deterministic checks against
/// the repo root, write the receipt, and return the exit code from the receipt's
/// pass-state.
fn write_full_gate_receipt(repo: &Path, parsed: &Args, body: &str) -> std::io::Result<()> {
    use super::report_capture::{
        begin, end, resolve_run, retired_finalize_run, BeginInput, RunAssociation,
    };
    use pipeline::report::{EvidenceRecord, EvidenceStore};
    use pipeline::usage::{digest_bytes, StoreError};
    use serde_json::json;

    let capture = (|| -> Result<_, String> {
        let common = super::usage::git_common_dir_in(repo)?;
        let preflight = resolve_receipt_path(Some(&parsed.target), None, "preflight.receipt.md")?;
        let run = match resolve_run(&common, &repo.join(preflight)) {
            RunAssociation::Bound(run) => run,
            // A retired run is reached through its success handoff, and a broken one is reported.
            RunAssociation::None => match retired_finalize_run(repo, &parsed.target)? {
                Some(run) => run,
                None => return Ok(None),
            },
            RunAssociation::Unknown => return Ok(None),
        };
        let store = EvidenceStore::open(&common).map_err(|e| e.to_string())?;
        let mut operations = BTreeSet::new();
        let mut after = None;
        loop {
            let page = store
                .list_page(&run, after.as_deref(), 256)
                .map_err(|e| e.to_string())?;
            for item in page.entries {
                let record = store
                    .read(&run, &item.record_id)
                    .map_err(|e| e.to_string())?;
                if record.source_kind == "operation-begin" && record.phase == "finalize" {
                    let entry = format!(
                        "entry-{}",
                        record
                            .operation_id
                            .strip_prefix("op-")
                            .ok_or("invalid operation id")?
                    );
                    match store.read(&entry, &format!("{}-end", record.operation_id)) {
                        Ok(_) => {}
                        Err(StoreError::NotFound(_)) => {
                            operations.insert(record.operation_id);
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                }
            }
            after = page.next_after;
            if after.is_none() {
                break;
            }
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let event_suffix = format!("{}-{timestamp}", std::process::id());
        let (operation, event_run, reason, owned) = if operations.len() == 1 {
            let op = operations.into_iter().next().unwrap();
            println!("operation_id: {op}");
            (op, run, None, false)
        } else {
            let reason = if operations.is_empty() {
                "finalize-operation-absent"
            } else {
                "finalize-operation-ambiguous"
            };
            let op = begin(
                &common,
                BeginInput {
                    phase: "gate".into(),
                    invocation_id: event_suffix.clone(),
                    run_id: None,
                    worktree: repo.to_path_buf(),
                    host: "gal".into(),
                    host_session: None,
                    owner_pid: Some(std::process::id()),
                    plan_scope: super::dispatch::resolve_scope(&parsed.target).ok(),
                },
            )
            .map_err(|e| e.to_string())?
            .operation_id;
            let entry = format!(
                "entry-{}",
                op.strip_prefix("op-").ok_or("invalid operation id")?
            );
            (op, entry, Some(reason), true)
        };
        let rows: Vec<_> = body.lines().skip_while(|line| *line != "| check | state | command | summary |").skip(2).take_while(|line| line.starts_with("| ")).map(|line| {
            let fields: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
            json!({"check": fields.first(), "state": fields.get(1), "command": fields.get(2), "summary": fields.get(3)})
        }).collect();
        let publish = |kind: &str, content: serde_json::Value| -> Result<(), String> {
            let bytes = serde_json::to_vec(&content).map_err(|e| e.to_string())?;
            let record = EvidenceRecord {
                schema_version: 1,
                event_id: format!("{operation}-{kind}-{event_suffix}"),
                operation_id: operation.clone(),
                run_id: event_run.clone(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "gate".into(),
                source_kind: kind.into(),
                source_version: "1".into(),
                recorded_at_unix_ms: (timestamp / 1_000_000) as u64,
                content_hash: digest_bytes(&bytes),
                content,
            };
            store.publish(&record).map_err(|e| e.to_string())?;
            Ok(())
        };
        publish(
            "gate-result",
            json!({"gate":"finalize", "mode":"full", "command":std::env::args().collect::<Vec<_>>(), "receipt_path":parsed.receipt, "receipt_text":body, "receipt_sha256":digest_bytes(body.as_bytes()), "results":rows, "reason":reason}),
        )?;
        Ok(Some((common, operation, event_run, event_suffix, owned)))
    })();
    if let Err(error) = &capture {
        eprintln!("gate evidence capture failed: {error}");
    }
    if matches!(capture, Ok(None) | Err(_)) {
        return super::report_capture::write_gate_receipt(
            "finalize",
            "full",
            &parsed.receipt,
            body,
            super::dispatch::resolve_scope(&parsed.target)
                .ok()
                .as_deref(),
            || {
                if let Some(parent) = parsed.receipt.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&parsed.receipt, body)
            },
        );
    }
    let result = (|| {
        if let Some(parent) = parsed.receipt.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&parsed.receipt, body)
    })();
    if let Ok(Some((common, operation, event_run, suffix, owned))) = capture {
        let content = json!({"status": if result.is_ok() { "pass" } else { "fail" }, "error": result.as_ref().err().map(ToString::to_string)});
        let record = EvidenceRecord {
            schema_version: 1,
            event_id: format!("{operation}-receipt-write-{suffix}"),
            operation_id: operation.clone(),
            run_id: event_run,
            plan_generation: None,
            task_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            phase: "gate".into(),
            source_kind: "receipt-write".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap_or_default()),
            content,
        };
        let recorded = EvidenceStore::open(&common).and_then(|store| store.publish(&record));
        if let Err(error) = recorded {
            eprintln!("gate evidence capture failed: {error}");
        }
        if owned {
            if let Err(error) = end(&common, &operation, "completed", None, None) {
                eprintln!("gate evidence capture failed: {error}");
            }
        }
    }
    result
}

/// `finalize-check <plan-or-prompt> --retired-run`: names the retired run of this worktree from
/// its verified success handoff. It writes nothing.
fn retired_run_command(args: &[String]) -> ExitCode {
    let target = match args {
        [target, flag] | [flag, target] if flag == "--retired-run" && !target.starts_with("--") => {
            PathBuf::from(target)
        }
        _ => {
            eprintln!("gal finalize-check: --retired-run takes only the plan or prompt path");
            return ExitCode::Usage;
        }
    };
    let found = super::pipeline_execution::current_worktree_root()
        .map_err(|error| error.to_string())
        .and_then(|root| super::report_capture::retired_finalize_run(&root, &target));
    match found {
        Ok(Some(run)) => println!("run_id: {run}"),
        Ok(None) => println!("retired_run: none"),
        Err(error) => {
            eprintln!("gal finalize-check: refused: {error}");
            return ExitCode::Error;
        }
    }
    ExitCode::Success
}

pub(crate) fn cmd_finalize_check(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "--retired-run") {
        return retired_run_command(&args[1..]);
    }
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--archive" | "--verify-archive"))
    {
        return archive_command(&args[1..]);
    }
    // args[0] is the "finalize-check" command token (dispatch passes full argv).
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let parsed = match parse_args(&rest) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("gal finalize-check: {e}");
            return if e.starts_with("receipt scope resolution:") {
                ExitCode::Error
            } else {
                ExitCode::Usage
            };
        }
    };

    // Checks run against the repo root (where .dev/project.md lives).
    let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let plan_scope = match super::dispatch::resolve_scope(&parsed.target) {
        Ok(scope) => scope,
        Err(error) => {
            eprintln!("gal finalize-check: {error}");
            return ExitCode::Error;
        }
    };
    if let Ok(common) = super::usage::git_common_dir_in(&repo_root) {
        let run = resolve_receipt_path(Some(&parsed.target), None, "preflight.receipt.md")
            .ok()
            .and_then(|receipt| {
                match super::report_capture::resolve_run(&common, &repo_root.join(receipt)) {
                    super::report_capture::RunAssociation::Bound(run) => Some(run),
                    _ => None,
                }
            });
        if let Err(error) = super::report_capture::refuse_closed_worktree(
            &common,
            &repo_root,
            Some(&plan_scope),
            run.as_deref(),
        ) {
            eprintln!("gal finalize-check: refused: {error}");
            return ExitCode::Error;
        }
    }
    let target_rel = parsed
        .target
        .strip_prefix(&repo_root)
        .unwrap_or(parsed.target.as_path());

    if parsed.mode == HygieneMode::Full && !is_canonical_execution_prompt(target_rel) {
        eprintln!(
            "gal finalize-check: target in full mode must be a canonical execution prompt (.dev/plans/<slug>.prompt.md): {}",
            parsed.target.display()
        );
        return ExitCode::Usage;
    }

    let target_bytes = match read_validated_bytes(&repo_root, target_rel) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            eprintln!(
                "gal finalize-check: target not found: {}",
                parsed.target.display()
            );
            return ExitCode::Usage;
        }
        Err(error) => {
            eprintln!("gal finalize-check: target validation failed: {error}");
            return ExitCode::Usage;
        }
    };
    let target_text = match String::from_utf8(target_bytes.clone()) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("gal finalize-check: target is not UTF-8: {error}");
            return ExitCode::Usage;
        }
    };

    if parsed.landing_ready {
        return landing_ready_command(&repo_root, &parsed, &target_text);
    }
    if let Some(gate_head) = &parsed.integration_merge {
        return integration_merge_command(
            &repo_root,
            &parsed,
            gate_head,
            &target_text,
            &target_bytes,
        );
    }

    let mut checks = Vec::new();
    if parsed.mode == HygieneMode::Full {
        // A view of an earlier gate never stands for this one.
        if let Err(error) = review_evidence_view_discard(&repo_root, &parsed.target) {
            checks.push(review_evidence_row(&error));
        }
        let mut command_runs = Vec::new();
        match super::documentation_verification::select_finalize_planned(
            &repo_root,
            &parsed.target,
            &target_text,
            None,
        ) {
            Ok((selection, planned)) => {
                checks.push(CheckOutcome {
                    name: "verification-selection".into(),
                    command: None,
                    state: CheckState::Pass,
                    summary: selection.binding(),
                });
                if let Some(blocker) = &selection.test_blocker {
                    checks.push(test_selection_blocker(blocker, &parsed.receipt));
                }
                // A replayed round and a stopped run give their own test rows.
                let has_test_rows = selection
                    .test_units
                    .as_ref()
                    .is_some_and(|units| units.count > 0)
                    || selection.round.is_some()
                    || selection.test_stop.is_some();
                if selection.commands.is_empty() && has_test_rows {
                    checks.push(check_naming_gate(&repo_root));
                } else {
                    checks.append(&mut check_selected_commands_recording(
                        &repo_root,
                        Some(selection.commands.clone()),
                        &mut command_runs,
                    ));
                }
                let inputs = planned.as_ref().map(|planned| planned.inputs.clone());
                if let Some(planned) = planned {
                    checks.extend(super::finalize_scope::run_planned_tests(
                        &repo_root,
                        &parsed.target,
                        planned,
                    ));
                }
                let current = std::fs::read_to_string(&parsed.target)
                    .map_err(|error| error.to_string())
                    .and_then(|text| {
                        super::documentation_verification::select_finalize_planned(
                            &repo_root,
                            &parsed.target,
                            &text,
                            inputs.as_ref(),
                        )
                        .map(|(selection, _)| selection)
                    });
                if current.as_ref() != Ok(&selection) {
                    checks.push(CheckOutcome {
                        name: "verification-selection-current".into(),
                        command: None,
                        state: CheckState::Fail,
                        summary:
                            "verification inputs changed while commands ran; reselect and re-verify"
                                .into(),
                    });
                } else if let Err(error) = review_evidence_view_write(
                    &repo_root,
                    &parsed.target,
                    &selection,
                    &command_runs,
                ) {
                    checks.push(review_evidence_row(&error));
                }
            }
            Err(error) => checks.append(&mut check_unselected(&repo_root, &parsed.receipt, &error)),
        }
        {
            let root = repo_root.clone();
            checks.push(check_sync_idempotency(&repo_root, move || {
                let opts = crate::gal::render::sync_options_from(root.clone(), false)?;
                crate::gal::render::render_candidates(&opts)
            }));
        }
        checks.push(check_finalize_mode(&repo_root));
    }

    // Repo-hygiene rows (see finalize_hygiene): universal rows run in both
    // modes; GAL-source-repo-scoped rows are emitted only when
    // `plugins/gal-core/` exists at the repo root — a downstream repo never
    // sees them at all (absent, not `NotRun`).
    checks.push(check_project_source_doc_existence(&repo_root));
    checks.push(check_project_md_bound(&repo_root));
    checks.push(check_state_bound(&repo_root, parsed.mode));
    if is_gal_source_repo(&repo_root) {
        checks.push(check_contract_roster_parity(&repo_root));
        checks.push(check_doc_link_resolution(&repo_root));
    }
    if parsed.mode == HygieneMode::HygieneOnly {
        checks.push(check_finalize_review_shape(&parsed.target, &repo_root));
        checks.push(check_durable_layer_commit(
            parsed.durable_commit.as_deref(),
            &repo_root,
        ));
    }
    checks.push(check_working_tree_clean(&repo_root));

    let receipt = Receipt { checks };

    let body = match receipt_envelope(Some(&parsed.scope), Some(&parsed.target)) {
        Ok(envelope) => {
            let mode = parsed.mode.as_str();
            let rendered = format!(
                "{}{}",
                render_finalize_receipt(&receipt, parsed.mode),
                render_repair_dispositions_for_target(
                    &receipt.checks,
                    "finalize",
                    mode,
                    &parsed.target,
                    &target_bytes,
                    None
                )
            );
            match bind_receipt(rendered, &envelope) {
                Ok(body) => body,
                Err(e) => {
                    eprintln!("gal finalize-check: invalid execution binding: {e}");
                    return ExitCode::Error;
                }
            }
        }
        Err(e) => {
            eprintln!("gal finalize-check: cannot establish execution identity: {e}");
            return ExitCode::Error;
        }
    };
    let write_result = if parsed.mode == HygieneMode::Full {
        write_full_gate_receipt(&repo_root, &parsed, &body)
    } else {
        super::report_capture::write_gate_receipt(
            "finalize",
            parsed.mode.as_str(),
            &parsed.receipt,
            &body,
            Some(&plan_scope),
            || {
                if let Some(parent) = parsed.receipt.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        eprintln!(
                            "gal finalize-check: cannot create receipt dir {}: {e}",
                            parent.display()
                        );
                        return Err(e);
                    }
                }
                std::fs::write(&parsed.receipt, &body)
            },
        )
    };
    if let Err(e) = write_result {
        eprintln!(
            "gal finalize-check: cannot write receipt {}: {e}",
            parsed.receipt.display()
        );
        return ExitCode::Error;
    }

    println!(
        "gal finalize-check: {} ({} check(s)) → {}",
        if receipt.passed() { "pass" } else { "fail" },
        receipt.checks.len(),
        parsed.receipt.display()
    );
    receipt.exit_code()
}

/// `--boundary pipeline-terminal`: `--archive` publishes the ZIP of one ended execution and
/// removes its runtime files. `--verify-archive` reads that ZIP and writes nothing.
fn terminal_archive_command(args: &[String]) -> ExitCode {
    use super::report_capture::{
        report_terminal_archive, request_terminal_archive, verify_run_archive, ArchiveIdentity,
    };
    struct TerminalRequest {
        /// The prompt of an `--archive` request. Verification takes none.
        target: Option<PathBuf>,
        worktree: Option<PathBuf>,
        identity: ArchiveIdentity,
        abandon: bool,
    }
    let parsed = (|| -> Result<TerminalRequest, String> {
        let mut values = std::collections::BTreeMap::new();
        let (mut target, mut mode, mut abandon) = (None, None, false);
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--archive" | "--verify-archive" => {
                    if mode.replace(arg.as_str()).is_some() {
                        return Err("finalize-check modes are mutually exclusive".into());
                    }
                }
                "--abandon" if !abandon => abandon = true,
                "--run" | "--entry-operation" | "--source-worktree" | "--boundary" => {
                    let value = it
                        .next()
                        .filter(|value| !value.starts_with("--"))
                        .ok_or_else(|| format!("{arg} requires a value"))?;
                    if values.insert(arg.as_str(), value.clone()).is_some() {
                        return Err(format!("duplicate option {arg}"));
                    }
                }
                other if !other.starts_with("--") && target.is_none() => {
                    target = Some(PathBuf::from(other));
                }
                other => {
                    return Err(format!(
                        "{other} is not valid for the pipeline-terminal boundary"
                    ))
                }
            }
        }
        if values.get("--boundary").map(String::as_str) != Some("pipeline-terminal") {
            return Err("the pipeline-terminal boundary must be given once".into());
        }
        let identity = match (values.remove("--run"), values.remove("--entry-operation")) {
            (Some(run), None) => ArchiveIdentity::Run(run),
            (None, Some(operation)) => ArchiveIdentity::Entry(operation),
            _ => return Err("exactly one of --run or --entry-operation is required".into()),
        };
        let worktree = values.remove("--source-worktree").map(PathBuf::from);
        if worktree.as_ref().is_some_and(|path| !path.is_absolute()) {
            return Err("an absolute source worktree is required".into());
        }
        let valid = match mode {
            Some("--verify-archive") => target.is_none() && !abandon && worktree.is_some(),
            Some(_) => {
                target.is_some() && (!abandon || matches!(identity, ArchiveIdentity::Run(_)))
            }
            None => false,
        };
        if !valid {
            return Err("pipeline-terminal takes --archive <prompt> with --run [--abandon] or --entry-operation, or --verify-archive with an absolute source worktree".into());
        }
        Ok(TerminalRequest {
            target,
            worktree,
            identity,
            abandon,
        })
    })();
    let request = match parsed {
        Ok(request) => request,
        Err(error) => {
            eprintln!("gal finalize-check: {error}");
            return ExitCode::Usage;
        }
    };
    let worktree = match request
        .worktree
        .map(Ok)
        .unwrap_or_else(super::pipeline_execution::current_worktree_root)
    {
        Ok(worktree) => worktree,
        Err(error) => {
            eprintln!("gal finalize-check: refused: worktree unavailable: {error}");
            return ExitCode::Error;
        }
    };
    if let Some(target) = request.target {
        let result =
            request_terminal_archive(&worktree, &target, &request.identity, request.abandon);
        return if report_terminal_archive(&target, &request.identity, result) {
            ExitCode::Success
        } else {
            ExitCode::Error
        };
    }
    match verify_run_archive(&worktree, &request.identity) {
        Ok(archive) => {
            println!("evidence_zip: {}", archive.path.display());
            println!("evidence_zip_sha256: {}", archive.sha256);
            ExitCode::Success
        }
        Err(error) => {
            eprintln!("gal finalize-check: refused: {error}");
            ExitCode::Error
        }
    }
}

fn archive_command(args: &[String]) -> ExitCode {
    use super::report_capture::{archive_sources, verify_archive, ArchiveRequest};
    if args
        .windows(2)
        .any(|pair| pair[0] == "--boundary" && pair[1] == "pipeline-terminal")
    {
        return terminal_archive_command(args);
    }
    let parsed = (|| -> Result<ArchiveRequest, String> {
        let mut values = std::collections::BTreeMap::new();
        let mut target = None;
        let mut mode = None;
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--archive" | "--verify-archive" => {
                    if mode.replace(arg.as_str()).is_some() {
                        return Err("finalize-check modes are mutually exclusive".into());
                    }
                }
                "--run" | "--source-worktree" | "--boundary" | "--archive-proof"
                | "--source-set" | "--prior-proof" => {
                    let value = it
                        .next()
                        .filter(|value| !value.starts_with("--"))
                        .ok_or_else(|| format!("{arg} requires a value"))?;
                    if values.insert(arg.as_str(), value.clone()).is_some() {
                        return Err(format!("duplicate option {arg}"));
                    }
                }
                arg if arg.starts_with("--") => {
                    return Err(format!("option {arg} is not valid in archive modes"))
                }
                arg => {
                    if target.replace(PathBuf::from(arg)).is_some() {
                        return Err("unexpected extra target".into());
                    }
                }
            }
        }
        let verify = mode == Some("--verify-archive");
        if (verify && (target.is_some() || values.contains_key("--prior-proof")))
            || (!verify
                && (target.is_none()
                    || values.contains_key("--archive-proof")
                    || values.contains_key("--source-set")))
        {
            return Err("archive requires a target; verify-archive requires proof and source set without a target".into());
        }
        let mut required = |key| values.remove(key).ok_or_else(|| format!("missing {key}"));
        let run = required("--run")?;
        let worktree = PathBuf::from(required("--source-worktree")?);
        let boundary = required("--boundary")?;
        if !worktree.is_absolute()
            || !matches!(boundary.as_str(), "worktree-remove" | "pipeline-clean")
        {
            return Err("an absolute source worktree and worktree-remove or pipeline-clean boundary are required".into());
        }
        let proof = if verify {
            Some(required("--archive-proof")?)
        } else {
            None
        };
        let source_set = if verify {
            Some(required("--source-set")?)
        } else {
            None
        };
        Ok(ArchiveRequest {
            target,
            run,
            worktree,
            boundary,
            proof,
            source_set,
            prior_proof: values.remove("--prior-proof"),
        })
    })();
    let request = match parsed {
        Ok(request) => request,
        Err(error) => {
            eprintln!("gal finalize-check: {error}");
            return ExitCode::Usage;
        }
    };
    let result = if request.proof.is_some() {
        verify_archive(&request)
    } else {
        archive_sources(&request)
    };
    match result {
        Ok(output) => {
            for key in ["archive_proof_id", "source_set_id", "terminal_operation_id"] {
                if let Some(value) = output[key].as_str() {
                    println!("{key}: {value}");
                }
            }
            ExitCode::Success
        }
        Err(error) => {
            eprintln!("gal finalize-check: refused: {error}");
            ExitCode::Error
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn prior_proof_validation() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(temp.path())
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        // The removed source worktree stays closed while main holds no association.
        let closures = root.join(".git/gal/archive/v1/closures");
        std::fs::create_dir_all(&closures).unwrap();
        std::fs::write(
            closures.join("prior.json"),
            serde_json::json!({"source_worktree":root.join("removed"),"scope":"closeout",
                "run_id":"closeout-run","boundary":"worktree-remove"})
            .to_string(),
        )
        .unwrap();
        let run = root.join(".git/gal/evidence/v1/closeout-run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join(".closed"), "closed\n").unwrap();
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(&root).unwrap();
        let parsed = parse_args(&[
            ".dev/plans/closeout.prompt.md".into(),
            "--receipt".into(),
            ".dev/pipeline/closeout/finalize-check.receipt.md".into(),
        ])
        .unwrap();
        let written = write_full_gate_receipt(&root, &parsed, "overall: pass\n");
        std::env::set_current_dir(original).unwrap();
        assert!(written.is_ok());
        assert_eq!(std::fs::read_dir(&run).unwrap().count(), 1);
        std::fs::remove_dir_all(&run).unwrap();
        let entries: Vec<_> = std::fs::read_dir(root.join(".git/gal/evidence/v1"))
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.'))
            .collect();
        assert!(!entries.is_empty());
        assert!(
            entries.iter().all(|name| name.starts_with("entry-")),
            "{entries:?}"
        );
    }
    #[test]
    fn gate_scope_uses_resolved_target() {
        let captured =
            crate::commands::report_capture::probe_gate_scope("closed", |scope, receipt| {
                super::cmd_finalize_check(&[
                    "finalize-check".into(),
                    format!(".dev/plans/{scope}.prompt.md"),
                    "--hygiene-only".into(),
                    "--receipt".into(),
                    receipt.into(),
                ]);
            });
        assert_eq!(captured, [false, true]);

        // The command refuses a closed target first, so the merge step is called directly.
        let captured =
            crate::commands::report_capture::probe_gate_scope("closed", |scope, receipt| {
                let head = "a".repeat(40);
                let parsed = super::parse_args(&[
                    format!(".dev/plans/{scope}.prompt.md"),
                    "--integration-merge".into(),
                    head.clone(),
                    "--receipt".into(),
                    receipt.into(),
                ])
                .unwrap();
                let root = std::env::current_dir().unwrap();
                super::integration_merge_command(&root, &parsed, &head, "# Plan\n", b"# Plan\n");
            });
        assert_eq!(captured, [false, true]);
    }

    #[test]
    fn capture_target_policy() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(temp.path())
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let closures = root.join(".git/gal/archive/v1/closures");
        std::fs::create_dir_all(&closures).unwrap();
        std::fs::write(
            closures.join("closed.json"),
            serde_json::json!({"source_worktree":root,"scope":"closed","boundary":"pipeline-clean"})
                .to_string(),
        )
        .unwrap();
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(&root).unwrap();
        // The receipt directory deliberately names another scope than the target.
        let written = ["closed", "open"].map(|scope| {
            let receipt = PathBuf::from(format!(".dev/pipeline/{scope}/preflight.receipt.md"));
            std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
            std::fs::write(&receipt, format!("run_id: {scope}-run\n")).unwrap();
            let parsed = parse_args(&[
                format!(".dev/plans/{scope}.prompt.md"),
                "--receipt".into(),
                format!(".dev/pipeline/elsewhere/{scope}.receipt.md"),
            ])
            .unwrap();
            let written = write_full_gate_receipt(&root, &parsed, "overall: pass\n").is_ok();
            (written, parsed.receipt.is_file())
        });
        std::env::set_current_dir(original).unwrap();
        // Capture refusal for the closed target never changes the receipt write.
        assert_eq!(written, [(true, true), (true, true)]);
        let store = pipeline::report::EvidenceStore::open(&root.join(".git")).unwrap();
        let gates: Vec<_> = std::fs::read_dir(root.join(".git/gal/evidence/v1"))
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with("entry-"))
            .flat_map(|entry| {
                store
                    .list_page(&entry, None, 256)
                    .unwrap()
                    .entries
                    .into_iter()
                    .map(move |item| (entry.clone(), item.record_id))
            })
            .map(|(entry, id)| store.read(&entry, &id).unwrap())
            .filter(|record| record.source_kind == "gate-result")
            .collect();
        assert_eq!(gates.len(), 1);
        assert!(gates[0].content["receipt_path"]
            .as_str()
            .unwrap()
            .ends_with("open.receipt.md"));
    }
    use super::*;
    use tempfile::TempDir;

    fn test_receipt_envelope() -> ReceiptEnvelope {
        use super::super::pipeline_execution::{binding_path_text, current_worktree_root};
        let cwd = current_worktree_root().unwrap();
        let executable = std::env::current_exe().unwrap();
        let roots = vec![cwd.clone(), executable.parent().unwrap().to_path_buf()];
        let identity =
            super::super::pipeline_execution::identify(&cwd, &executable, &roots).unwrap();
        let executable_path = binding_path_text(&identity.executable);
        let executable_sha256 = format!(
            "{:x}",
            sha2::Sha256::digest(std::fs::read(&identity.executable).unwrap())
        );
        let binding = pipeline::coordinator::ExecutionBinding {
            version: pipeline::coordinator::ExecutionBinding::VERSION,
            binding_scope: "standalone".to_string(),
            worktree_root: binding_path_text(&identity.worktree),
            executable_path: executable_path.clone(),
            executable_sha256: executable_sha256.clone(),
        };
        ReceiptEnvelope {
            binding_scope: "standalone".to_string(),
            execution_binding_sha256: binding.digest().unwrap(),
            executable_path,
            executable_sha256,
            plan_scope: None,
            coordinator_path: None,
            success_handoff: None,
        }
    }

    #[test]
    fn receipt_envelope_rejects_real_mismatch_matrix() {
        let _guard = CwdGuard::enter_current();
        let expected = test_receipt_envelope();
        let valid = render_receipt_envelope(&expected);
        assert!(verify_receipt_envelope(&valid, &expected).is_ok());

        let mut cases = Vec::new();
        let mut changed = expected.clone();
        changed.binding_scope = "coordinator:missing-scope".to_string();
        cases.push(("scope", render_receipt_envelope(&changed)));
        let mut changed = expected.clone();
        changed.execution_binding_sha256 = "0".repeat(64);
        cases.push(("execution digest", render_receipt_envelope(&changed)));
        let mut changed = expected.clone();
        changed.executable_path.push_str("-different");
        cases.push(("executable path", render_receipt_envelope(&changed)));
        let mut changed = expected.clone();
        changed.executable_sha256 = "0".repeat(64);
        cases.push(("executable hash", render_receipt_envelope(&changed)));
        cases.push((
            "malformed envelope",
            "binding_scope: standalone\n".to_string(),
        ));

        let mut changed = expected.clone();
        changed.binding_scope = "coordinator:missing-scope".to_string();
        changed.plan_scope = Some("missing-scope".to_string());
        changed.coordinator_path = Some("/path/that/does/not/exist/coordinator.json".to_string());
        cases.push(("missing coordinator", render_receipt_envelope(&changed)));
        let mut changed = expected.clone();
        changed.binding_scope = "coordinator:missing-scope".to_string();
        changed.plan_scope = Some("wrong-scope".to_string());
        changed.coordinator_path = Some("/path/that/does/not/exist/coordinator.json".to_string());
        cases.push((
            "malformed coordinator scope",
            render_receipt_envelope(&changed),
        ));

        let rejected = cases
            .iter()
            .filter(|(_, candidate)| verify_receipt_envelope(candidate, &expected).is_err())
            .count();
        println!(
            "gate receipt fixtures: planning/refining/prompt/finalize; mismatch variants rejected: {rejected} of {}",
            cases.len()
        );
        assert_eq!(
            rejected,
            cases.len(),
            "every production verifier mismatch must fail"
        );
    }

    #[test]
    fn receipt_envelope_is_bound_to_canonical_worktree() {
        let worktree_a = TempDir::new().unwrap();
        let worktree_b = TempDir::new().unwrap();
        let _guard = CwdGuard::enter(worktree_a.path());

        let expected_a = receipt_envelope(None, None).unwrap();
        let receipt = render_receipt_envelope(&expected_a);
        verify_receipt_envelope(&receipt, &expected_a)
            .expect("receipt must verify against the worktree that created it");

        let mut expected_b = expected_a.clone();
        let worktree_b_path = worktree_b.path().canonicalize().unwrap();
        let worktree_b_root = worktree_b_path.to_string_lossy().replace('\\', "/");
        let binding = pipeline::coordinator::ExecutionBinding {
            version: pipeline::coordinator::ExecutionBinding::VERSION,
            binding_scope: expected_b.binding_scope.clone(),
            worktree_root: worktree_b_root,
            executable_path: expected_b.executable_path.clone(),
            executable_sha256: expected_b.executable_sha256.clone(),
        };
        expected_b.execution_binding_sha256 = binding.digest().unwrap();

        assert_ne!(worktree_a.path().canonicalize().unwrap(), worktree_b_path);
        assert!(
            verify_receipt_envelope(&receipt, &expected_b).is_err(),
            "a receipt from worktree A must not verify against worktree B"
        );
    }

    #[test]
    fn coordinator_receipt_verifies_and_rejects_rebind() {
        let temp = TempDir::new().unwrap();
        let _guard = CwdGuard::enter(temp.path());
        let scope = "coordinator:binding-test";
        let worktree = std::env::current_dir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let roots = vec![worktree.clone(), executable.parent().unwrap().to_path_buf()];
        let identity =
            super::super::pipeline_execution::identify(&worktree, &executable, &roots).unwrap();
        let executable_path = identity.executable.to_string_lossy().replace('\\', "/");
        let executable_sha256 = format!(
            "{:x}",
            sha2::Sha256::digest(std::fs::read(&identity.executable).unwrap())
        );
        let make_binding = |hash: String| pipeline::coordinator::ExecutionBinding {
            version: pipeline::coordinator::ExecutionBinding::VERSION,
            binding_scope: scope.to_string(),
            worktree_root: identity.worktree.to_string_lossy().replace('\\', "/"),
            executable_path: executable_path.clone(),
            executable_sha256: hash,
        };
        let coordinator_path = temp
            .path()
            .join(".dev/pipeline/binding-test/coordinator.json");
        std::fs::create_dir_all(coordinator_path.parent().unwrap()).unwrap();
        let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
            "binding-test",
            "prompt",
            "T-EV",
            "implement",
        );
        state.execution_binding = Some(make_binding(executable_sha256.clone()));
        std::fs::write(&coordinator_path, serde_json::to_vec(&state).unwrap()).unwrap();

        let expected = receipt_envelope(Some(scope), None).unwrap();
        assert_eq!(expected.binding_scope, scope);
        assert_eq!(expected.plan_scope.as_deref(), Some("binding-test"));
        assert_eq!(
            expected.coordinator_path.as_deref(),
            Some(
                coordinator_path
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
                    .as_str()
            )
        );
        let receipt = bind_receipt("overall: pass".to_string(), &expected).unwrap();
        let parsed = parse_receipt_envelope(&receipt).unwrap();
        assert_eq!(
            parsed.execution_binding_sha256,
            expected.execution_binding_sha256
        );
        verify_receipt_envelope(&receipt, &expected).unwrap();

        state.execution_binding = Some(make_binding("f".repeat(64)));
        std::fs::write(&coordinator_path, serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(
            verify_receipt_envelope(&receipt, &expected).is_err(),
            "rebound coordinator must invalidate old receipt"
        );
    }

    #[test]
    fn guarded_entry_binding_is_accepted_by_coordinator_receipt_envelope() {
        let temp = TempDir::new().unwrap();
        let _guard = CwdGuard::enter(temp.path());
        // The guarded entry binds canonicalized paths, which carry the Windows
        // verbatim prefix; the receipt envelope must still accept them.
        let worktree = std::fs::canonicalize(temp.path()).unwrap();
        let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let binding = super::super::pipeline_driver::coordinator_execution_binding(
            "entry-binding",
            &worktree,
            &executable,
        )
        .unwrap();
        assert!(!binding.worktree_root.starts_with("//?/"));
        assert!(!binding.executable_path.starts_with("//?/"));
        let coordinator_path = temp
            .path()
            .join(".dev/pipeline/entry-binding/coordinator.json");
        std::fs::create_dir_all(coordinator_path.parent().unwrap()).unwrap();
        let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
            "entry-binding",
            "prompt",
            "task",
            "implement",
        );
        state.execution_binding = Some(binding.clone());
        std::fs::write(&coordinator_path, serde_json::to_vec(&state).unwrap()).unwrap();

        let expected = receipt_envelope(Some("coordinator:entry-binding"), None)
            .expect("coordinator-bound envelope must accept the guarded entry binding");
        assert_eq!(expected.executable_path, binding.executable_path);
        assert_eq!(expected.execution_binding_sha256, binding.digest().unwrap());
        let receipt = bind_receipt("overall: pass".to_string(), &expected).unwrap();
        verify_receipt_envelope(&receipt, &expected).unwrap();
    }

    fn outcome(name: &str, state: CheckState) -> CheckOutcome {
        CheckOutcome {
            name: name.to_string(),
            command: None,
            state,
            summary: String::new(),
        }
    }

    #[test]
    fn working_tree_status_with_undecodable_stdout_fails_closed() {
        let result = evaluate_working_tree_status(
            WorkingTreeStatus::Undecodable {
                status: "0".to_string(),
                error: "invalid utf-8 sequence".to_string(),
            },
            "git status --porcelain=v1 --untracked-files=all".to_string(),
        );

        assert_eq!(result.state, CheckState::Fail);
        assert!(result.summary.contains("undecodable_stdout="));
        assert!(result.summary.contains("dirty_entries=unknown"));
    }

    #[test]
    fn check_naming_gate_fails_closed_outside_git_repo() {
        // No `git init`: scan_tree cannot prove a clean result and must fail
        // the check, not report a false Pass.
        let tmp = TempDir::new().unwrap();
        let result = check_naming_gate(tmp.path());
        assert_eq!(result.state, CheckState::Fail);
        assert!(
            result.summary.contains("scan failed"),
            "{:?}",
            result.summary
        );
    }

    #[test]
    fn empty_receipt_passes_vacuously() {
        let r = Receipt::default();
        assert!(r.passed());
        assert_eq!(r.exit_code(), ExitCode::Success);
    }

    #[test]
    fn all_pass_is_success() {
        let r = Receipt {
            checks: vec![
                outcome("a", CheckState::Pass),
                outcome("b", CheckState::Pass),
            ],
        };
        assert!(r.passed());
        assert_eq!(r.exit_code(), ExitCode::Success);
    }

    #[test]
    fn any_fail_is_nonzero() {
        let r = Receipt {
            checks: vec![
                outcome("a", CheckState::Pass),
                outcome("b", CheckState::Fail),
            ],
        };
        assert!(!r.passed());
        assert_eq!(r.exit_code(), ExitCode::Error);
    }

    #[test]
    fn pass_and_advisory_is_success() {
        let r = Receipt {
            checks: vec![
                outcome("a", CheckState::Pass),
                outcome("b", CheckState::Advisory),
            ],
        };
        assert!(r.passed());
        assert_eq!(r.exit_code(), ExitCode::Success);

        let rendered = render_finalize_receipt(&r, HygieneMode::Full);
        println!("Rendered Pass + Advisory receipt:\n{rendered}");
        assert!(rendered.contains("| b | advisory | — |  |"));
        assert!(rendered.contains("overall: pass"));
    }

    #[test]
    fn fail_plus_advisory_is_fail() {
        let r = Receipt {
            checks: vec![
                outcome("a", CheckState::Fail),
                outcome("b", CheckState::Advisory),
            ],
        };
        assert!(!r.passed());
        assert_eq!(r.exit_code(), ExitCode::Error);

        let rendered = render_finalize_receipt(&r, HygieneMode::Full);
        println!("Rendered Fail + Advisory receipt:\n{rendered}");
        assert!(rendered.contains("overall: fail"));
    }

    fn repair_context_fixture() -> (TempDir, CwdGuard, PathBuf, Vec<u8>, RepairContext) {
        let temp = TempDir::new().unwrap();
        let guard = CwdGuard::enter(temp.path());
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .arg("init")
            .arg("--quiet")
            .status()
            .unwrap();
        assert!(status.success());
        let target = temp.path().join(".dev/plans/sample.prompt.md");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let bytes = b"## Tasks\n\n".to_vec();
        std::fs::write(&target, &bytes).unwrap();
        std::fs::write(target.with_file_name("sample.md"), b"source plan\n").unwrap();
        let context =
            new_repair_context("prompt", "default", &target, &bytes, Some("run-pinned")).unwrap();
        (temp, guard, target, bytes, context)
    }

    #[test]
    fn repair_context_binds_attempt_target_and_preserves_active_run_id() {
        let (_temp, _guard, _target, _bytes, context) = repair_context_fixture();
        assert_ne!(context.attempt_id, "run-pinned");
        assert_eq!(context.active_run_id.as_deref(), Some("run-pinned"));
        assert_eq!(context.targets[0].path, ".dev/plans/sample.prompt.md");
        assert_eq!(context.targets[1].path, ".dev/plans/sample.md");
        validate_repair_context(&context, "prompt", "default").unwrap();
    }

    #[test]
    fn repair_context_rejects_wrong_sha_gate_mode_missing_invocation_and_round() {
        let (_temp, _guard, _target, _bytes, context) = repair_context_fixture();
        assert!(validate_repair_context(&context, "planning", "default").is_err());
        assert!(validate_repair_context(&context, "prompt", "assemble-dry-run").is_err());
        let mut bad = context.clone();
        bad.targets[0].sha256 = "0".repeat(64);
        assert!(validate_repair_context(&bad, "prompt", "default").is_err());
        let mut bad = context.clone();
        bad.attempt_id.clear();
        assert!(validate_repair_context(&bad, "prompt", "default").is_err());
        let mut bad = context.clone();
        bad.round = 3;
        assert!(validate_repair_context(&bad, "prompt", "default").is_err());
    }

    #[test]
    fn static_classifier_maps_only_proven_bom_and_unique_tasks_heading_candidates() {
        let task_id = format!("T-{:02}", 1);
        let check = CheckOutcome {
            name: "tasks-heading".into(),
            command: None,
            state: CheckState::Fail,
            summary: "missing heading".into(),
        };
        let heading = RepairTarget {
            path: "sample.prompt.md".into(),
            sha256: String::new(),
            raw_bytes: format!("# Tasks\n\n- [ ] {task_id}\n").into_bytes(),
        };
        let context = |target: &RepairTarget| RepairContext {
            gate: "prompt".into(),
            mode: "default".into(),
            attempt_id: "attempt".into(),
            round: 0,
            active_run_id: None,
            targets: vec![target.clone()],
            factual_inputs: Vec::new(),
        };
        let root = Path::new(".");
        assert_eq!(
            classify_static_repair(&context(&heading), &check, root),
            Some(("heading-level", "sample.prompt.md"))
        );
        let ambiguous = RepairTarget {
            raw_bytes: b"# Tasks\n## Tasks\n".to_vec(),
            ..heading.clone()
        };
        assert_eq!(
            classify_static_repair(&context(&ambiguous), &check, root),
            None
        );
        let unrelated = CheckOutcome {
            name: "unknown-check".into(),
            ..check
        };
        assert_eq!(
            classify_static_repair(&context(&heading), &unrelated, root),
            None
        );
    }

    #[test]
    fn stale_repair_target_bytes_and_unavailable_context_refuse_authority() {
        let (_temp, _guard, target, _bytes, context) = repair_context_fixture();
        std::fs::write(target, b"## changed\n").unwrap();
        assert!(validate_repair_context(&context, "prompt", "default").is_err());
        let failed = CheckOutcome {
            name: "status-heading".into(),
            command: None,
            state: CheckState::Fail,
            summary: "bad heading".into(),
        };
        let rendered = render_repair_dispositions_with_context(&[failed], None);
        assert!(rendered.contains("status-heading: owner"));
        assert!(rendered.contains("repair_context_authority: none"));
    }

    #[test]
    fn changed_target_after_evaluation_cannot_authorize_repair() {
        let (_temp, _guard, target, evaluated_bytes, _context) = repair_context_fixture();
        let failed = CheckOutcome {
            name: "status-heading".into(),
            command: None,
            state: CheckState::Fail,
            summary: "bad heading".into(),
        };
        std::fs::write(&target, b"## changed after evaluation\n").unwrap();
        let rendered = render_repair_dispositions_for_target(
            &[failed],
            "prompt",
            "default",
            &target,
            &evaluated_bytes,
            Some("run-pinned"),
        );
        assert!(rendered.contains("status-heading: owner"));
        assert!(rendered.contains("repair_context: unavailable"));
    }

    #[test]
    fn stale_sibling_bytes_refuse_repair_context() {
        let (_temp, _guard, target, _bytes, context) = repair_context_fixture();
        std::fs::write(target.with_file_name("sample.md"), b"changed sibling\n").unwrap();
        assert!(validate_repair_context(&context, "prompt", "default").is_err());
    }

    #[test]
    fn invalid_receipt_envelope_remains_a_refusal() {
        let _guard = CwdGuard::enter_current();
        let expected = test_receipt_envelope();
        let mut text = render_receipt_envelope(&expected);
        text = text.replace(&expected.executable_sha256, &"0".repeat(64));
        assert!(verify_receipt_envelope(&text, &expected).is_err());
    }

    #[test]
    fn fail_and_not_run_rows_default_to_owner_without_proven_eligibility() {
        let outcomes = [
            CheckOutcome {
                name: "known-format-candidate".into(),
                command: None,
                state: CheckState::Fail,
                summary: "failed".into(),
            },
            CheckOutcome {
                name: "operational-error".into(),
                command: None,
                state: CheckState::NotRun,
                summary: "not run".into(),
            },
        ];
        let rendered = render_repair_dispositions(&outcomes);
        assert!(rendered.contains("known-format-candidate: owner"));
        assert!(rendered.contains("operational-error: owner"));
        assert!(!rendered.contains("disposition: format"));
    }

    #[test]
    fn advisory_outcomes_never_receive_repair_disposition() {
        let advisory = CheckOutcome {
            name: "bounded-index".into(),
            command: None,
            state: CheckState::Advisory,
            summary: "advice".into(),
        };
        let rendered = render_repair_dispositions(&[advisory]);
        assert!(!rendered.contains("bounded-index: owner"));
        assert!(rendered.is_empty());
    }

    #[test]
    fn not_run_plus_advisory_is_fail() {
        let r = Receipt {
            checks: vec![
                outcome("a", CheckState::NotRun),
                outcome("b", CheckState::Advisory),
            ],
        };
        assert!(!r.passed());
        assert_eq!(r.exit_code(), ExitCode::Error);

        let rendered = render_finalize_receipt(&r, HygieneMode::Full);
        println!("Rendered NotRun + Advisory receipt:\n{rendered}");
        assert!(rendered.contains("overall: fail"));
    }

    #[test]
    fn not_run_never_passes() {
        let r = Receipt {
            checks: vec![outcome("a", CheckState::NotRun)],
        };
        assert!(!r.passed());
        assert_eq!(r.exit_code(), ExitCode::Error);
    }

    #[test]
    fn render_lists_each_check_and_overall() {
        let r = Receipt {
            checks: vec![outcome("commit-existence", CheckState::Pass)],
        };
        let md = render_finalize_receipt(&r, HygieneMode::Full);
        assert!(md.contains("overall: pass"));
        assert!(md.contains("mode: full"));
        assert!(md.contains("commit-existence"));
        assert!(md.contains("| check | state | command | summary |"));
    }

    #[test]
    fn render_finalize_receipt_hygiene_only_mode_line() {
        let r = Receipt {
            checks: vec![outcome("state-bound", CheckState::Fail)],
        };
        let md = render_finalize_receipt(&r, HygieneMode::HygieneOnly);
        assert!(md.contains("overall: fail"));
        assert!(md.contains("mode: hygiene-only"));
    }

    #[test]
    fn parse_requires_target() {
        assert!(parse_args(&[]).is_err());
    }

    #[test]
    fn parse_target_and_receipt() {
        let a = parse_args(&[
            ".dev/plans/x.md".to_string(),
            "--receipt".to_string(),
            "out/r.md".to_string(),
        ])
        .unwrap();
        assert_eq!(a.target, PathBuf::from(".dev/plans/x.md"));
        assert_eq!(a.receipt, PathBuf::from("out/r.md"));
    }

    #[test]
    fn parse_defaults_receipt_under_dev_pipeline_scope() {
        let a = parse_args(&[".dev/plans/x.md".to_string()]).unwrap();
        assert!(a.receipt.ends_with("finalize-check.receipt.md"));
        assert!(a
            .receipt
            .to_string_lossy()
            .replace('\\', "/")
            .contains(".dev/pipeline/x"));
    }

    #[test]
    fn parse_rejects_unknown_option() {
        assert!(parse_args(&["x".to_string(), "--frob".to_string()]).is_err());
    }

    #[test]
    fn parse_defaults_to_full_mode() {
        let a = parse_args(&[".dev/plans/x.md".to_string()]).unwrap();
        assert_eq!(a.mode, HygieneMode::Full);
        assert!(a.receipt.ends_with("finalize-check.receipt.md"));
    }

    #[test]
    fn parse_hygiene_only_flag_switches_mode_and_default_receipt() {
        let a = parse_args(&[".dev/plans/x.md".to_string(), "--hygiene-only".to_string()]).unwrap();
        assert_eq!(a.mode, HygieneMode::HygieneOnly);
        assert!(a.receipt.ends_with("finalize-check.hygiene.receipt.md"));
    }

    #[test]
    fn parse_hygiene_only_with_explicit_receipt_keeps_explicit_path() {
        let a = parse_args(&[
            ".dev/plans/x.md".to_string(),
            "--hygiene-only".to_string(),
            "--receipt".to_string(),
            "out/custom.md".to_string(),
        ])
        .unwrap();
        assert_eq!(a.mode, HygieneMode::HygieneOnly);
        assert_eq!(a.receipt, PathBuf::from("out/custom.md"));
    }

    #[test]
    fn parse_durable_commit_requires_a_value() {
        let result = parse_args(&[
            ".dev/plans/x.md".to_string(),
            "--durable-commit".to_string(),
        ]);
        match result {
            Err(e) => assert!(e.contains("--durable-commit") && e.contains("requires")),
            Ok(_) => panic!("expected an error, mirroring --receipt's missing-value shape"),
        }
    }

    #[test]
    fn parse_durable_commit_populates_args() {
        let a = parse_args(&[
            ".dev/plans/x.md".to_string(),
            "--durable-commit".to_string(),
            "abc123f".to_string(),
        ])
        .unwrap();
        assert_eq!(a.durable_commit, Some("abc123f".to_string()));
    }

    #[test]
    fn full_and_hygiene_only_default_receipt_paths_are_distinct() {
        let target = Path::new(".dev/plans/finalize-scope.prompt.md");
        assert_ne!(
            default_receipt_path(target, HygieneMode::Full),
            default_receipt_path(target, HygieneMode::HygieneOnly)
        );
    }

    #[test]
    fn locate_finds_commands_in_fence() {
        let md = "intro\n\n<!-- gal:authoritative-check -->\n```json\n{ \"command\": [\"cargo test --workspace\", \"cargo clippy --workspace\"] }\n```\n\nmore";
        let cmds = locate_authoritative_commands(md).unwrap();
        assert_eq!(
            cmds,
            vec!["cargo test --workspace", "cargo clippy --workspace"]
        );
    }

    #[test]
    fn locate_returns_none_without_marker() {
        let md = "no marker here\n```json\n{ \"command\": [\"x\"] }\n```\n";
        assert!(locate_authoritative_commands(md).is_none());
    }

    #[test]
    fn locate_returns_none_on_invalid_json() {
        let md = "<!-- gal:authoritative-check -->\n```json\n{ not json }\n```\n";
        assert!(locate_authoritative_commands(md).is_none());
    }

    #[test]
    fn run_command_verbatim_passes_on_exit_zero() {
        let _guard = CwdGuard::enter_current();
        // `cargo --version` exists in the test env, exits 0, and is NOT a nested
        // test run (no `cargo test` recursion).
        let (passed, _summary) = run_command_verbatim("cargo --version");
        assert!(passed);
    }

    #[test]
    fn run_command_verbatim_fails_on_missing_program() {
        let (passed, summary) = run_command_verbatim("definitely-not-a-real-command-xyz123");
        assert!(!passed);
        assert!(summary.contains("spawn_error="));
    }

    #[test]
    fn non_test_command_times_out_as_failure() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("heartbeat-probe"), "").unwrap();
        let program = std::env::current_exe().unwrap().display().to_string();
        assert!(!program.contains(char::is_whitespace), "{program}");
        let command = format!(
            "{program} --exact commands::test_engine_build::tests::heartbeat_probe_beats \
             --nocapture"
        );
        let _guard = CwdGuard::enter(tmp.path());

        let started = std::time::Instant::now();
        let run = capture_command_run(&command, Some(std::time::Duration::from_secs(2)));
        let elapsed = started.elapsed();

        let summary = command_run_summary(&run);
        assert!(!run.passed, "{summary}");
        assert!(elapsed.as_secs() < 10, "{elapsed:?}");
        assert!(summary.starts_with("timeout: "), "{summary}");
        assert!(summary.contains("deadline of 2 seconds"), "{summary}");
        let heartbeat = tmp.path().join("heartbeat");
        let at_return = std::fs::read_to_string(&heartbeat).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert_eq!(std::fs::read_to_string(&heartbeat).unwrap(), at_return);
    }

    #[test]
    fn non_test_command_within_the_deadline_keeps_its_result() {
        let _guard = CwdGuard::enter_current();
        for (command, passes) in [
            ("git --version", true),
            ("git definitely-not-a-subcommand", false),
        ] {
            let mut words = command.split_whitespace();
            let direct = std::process::Command::new(words.next().unwrap())
                .args(words)
                .output()
                .unwrap();
            let code = direct.status.code().unwrap();
            let run = capture_command_run(command, command_deadline(command));
            assert_eq!(run.passed, passes, "{command}");
            assert_eq!(run.stdout, direct.stdout, "{command}");
            assert_eq!(run.stderr, direct.stderr, "{command}");
            assert_eq!(run.status, Ok(code.to_string()), "{command}");
            let summary = command_run_summary(&run);
            let expected = format!("exit_status={code}; stdout_bytes={};", direct.stdout.len());
            assert!(summary.starts_with(&expected), "{summary}");
            let stderr_bytes = format!("stderr_bytes={};", direct.stderr.len());
            assert!(summary.contains(&stderr_bytes), "{summary}");
        }
    }

    #[test]
    fn non_test_command_classifies_compile_commands() {
        for command in [
            "cargo clippy --workspace",
            "cargo build",
            "cargo check -p gal-cli",
            "rtk cargo clippy --workspace",
            "rtk cargo build",
            "rtk cargo check",
        ] {
            assert!(is_compile_command(command), "{command}");
            assert_eq!(command_deadline(command), None, "{command}");
        }
        for command in [
            "cargo fmt --check",
            "rtk cargo fmt --check",
            "node tools/writing/check.mjs --required",
        ] {
            assert!(!is_compile_command(command), "{command}");
            let deadline = command_deadline(command).map(|limit| limit.as_secs());
            assert_eq!(deadline, Some(300), "{command}");
        }
        let _guard = CwdGuard::enter_current();
        // A compile command records its duration. `--help` compiles nothing.
        let (passed, summary) = run_command_verbatim("cargo check --help");
        assert!(passed, "{summary}");
        assert!(summary.contains("; duration_ms="), "{summary}");
    }

    #[test]
    fn check_authoritative_not_run_when_fence_absent() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".dev")).unwrap();
        std::fs::write(
            tmp.path().join(".dev").join("project.md"),
            "# no fence here\n",
        )
        .unwrap();
        let outcomes = check_authoritative(tmp.path());
        let auth = outcomes
            .iter()
            .find(|o| o.name == "authoritative-command")
            .unwrap();
        assert_eq!(auth.state, CheckState::NotRun);
    }

    #[test]
    fn init_template_authoritative_check_fence() {
        // `run_init_repo` resolves the checkout source from the process CWD.
        // Serialize with tests that temporarily change CWD so this assertion
        // does not race with another module's fixture setup.
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = make_git_repo();
        let opts = crate::init_repo::InitRepoOptions {
            target_path: tmp.path().to_path_buf(),
            project_name: Some("test-project".to_string()),
            blank: false,
        };
        crate::init_repo::run_init_repo(&opts).unwrap();
        let project_md_path = tmp.path().join(".dev").join("project.md");
        let project_md = std::fs::read_to_string(&project_md_path).unwrap();

        let cmds = locate_authoritative_commands(&project_md)
            .expect("init template authoritative-check fence parses to one bracketed placeholder");
        assert_eq!(
            cmds.len(),
            1,
            "init template authoritative-check fence parses to one bracketed placeholder"
        );

        let cmd = &cmds[0];
        let first_token = cmd
            .split_whitespace()
            .next()
            .expect("authoritative check command must have at least one whitespace token");
        assert!(
            first_token.starts_with('['),
            "first whitespace token of authoritative check placeholder command must start with '[': {cmd}"
        );

        let outcomes = check_authoritative(tmp.path());
        let auth = outcomes
            .iter()
            .find(|o| o.name == "authoritative-command")
            .expect("authoritative-command outcome missing");

        assert_eq!(
            auth.state,
            CheckState::Fail,
            "authoritative check placeholder command must fail execution"
        );
        assert!(
            auth.summary.starts_with("spawn_error="),
            "authoritative check summary must start with spawn_error=: {}",
            auth.summary
        );
        assert_eq!(
            auth.command.as_deref(),
            Some(cmd.as_str()),
            "authoritative check outcome command must carry placeholder verbatim"
        );
    }

    // Compose plan-task IDs at runtime — never hardcode `T-NN` literals in source
    // (naming-gate provenance rule: plan-task IDs belong only in .dev).
    fn tid(n: u32) -> String {
        format!("T-{n:02}")
    }

    #[test]
    fn checked_task_ids_collects_x_only() {
        let txt = format!(
            "## Tasks\n\n- [x] {} — a\n- [ ] {} — b\n- [x] {} — c *(abc)*\n\n## Test Plan\n",
            tid(1),
            tid(2),
            tid(3)
        );
        let ids = checked_task_ids(&txt);
        assert!(ids.contains(&tid(1)) && ids.contains(&tid(3)) && !ids.contains(&tid(2)));
    }

    #[test]
    fn task_checkbox_projection_preserves_checked_ids_and_orders_unchecked_ids() {
        let txt = format!(
            "## Notes\n- [x] {} — out of section\n\n## Tasks\n\n- [x] {} — done\n- [ ] {} — next\n- [x] malformed\n- [ ] **{}** — later\n- [ ] T-nope — malformed\n\n## Test Plan\n- [ ] {} — out of section\n",
            tid(9),
            tid(1),
            tid(2),
            tid(3),
            tid(8),
        );
        assert_eq!(
            task_checkbox_projection(&txt),
            TaskCheckboxProjection {
                checked: vec![tid(1)],
                unchecked: vec![tid(2), tid(3)],
            }
        );
    }

    #[test]
    fn task_checkbox_projection_requires_tasks_section() {
        let txt = format!("- [x] {} — prose\n- [ ] {} — prose\n", tid(1), tid(2));
        assert_eq!(
            task_checkbox_projection(&txt),
            TaskCheckboxProjection::default()
        );
    }

    #[test]
    fn three_surface_fails_on_disagreement() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".dev").join("plans")).unwrap();
        std::fs::write(
            tmp.path().join(".dev").join("plans").join("demo.md"),
            format!("## Tasks\n\n- [x] {} — a\n- [ ] {} — b\n", tid(1), tid(2)),
        )
        .unwrap();
        let prompt_path = tmp.path().join("demo.prompt.md");
        // second id checked in prompt but not source → disagreement
        let prompt_text = format!("## Tasks\n\n- [x] {} — a\n- [x] {} — b\n", tid(1), tid(2));
        let out = check_three_surface(&prompt_path, &prompt_text, tmp.path());
        assert_eq!(out.state, CheckState::Fail);
        assert!(out.summary.contains(&tid(2)));
    }

    #[test]
    fn sync_idempotency_passes_when_adapters_stable() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("CLAUDE.md"), "stable content\n").unwrap();
        let out = check_sync_idempotency(tmp.path(), || {
            Ok(crate::gal::render::RenderedAdapters {
                root_candidates: vec![crate::gal::render::AdapterCandidate {
                    path: "CLAUDE.md".to_string(),
                    content: "stable content\n".to_string(),
                }],
                conditional_layers: None,
            })
        });
        assert_eq!(out.state, CheckState::Pass);
        assert!(out.summary.contains("in-sync=1"));
    }

    #[test]
    fn sync_idempotency_fails_when_adapter_changes_between_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let counter = std::cell::Cell::new(0u32);
        // candidate render nondeterminism: returns different candidate on second render
        let out = check_sync_idempotency(tmp.path(), || {
            let n = counter.get();
            counter.set(n + 1);
            Ok(crate::gal::render::RenderedAdapters {
                root_candidates: vec![crate::gal::render::AdapterCandidate {
                    path: "CLAUDE.md".to_string(),
                    content: format!("v{n}\n"),
                }],
                conditional_layers: None,
            })
        });
        assert_eq!(out.state, CheckState::Fail);
        assert!(out.summary.contains("non-idempotent"));
    }

    #[test]
    fn sync_idempotency_no_adapters_is_benign() {
        let tmp = tempfile::tempdir().unwrap();
        // Candidate returns roots but disk is empty -> reported as absent-on-disk, check passes
        let out = check_sync_idempotency(tmp.path(), || {
            Ok(crate::gal::render::RenderedAdapters {
                root_candidates: vec![crate::gal::render::AdapterCandidate {
                    path: "CLAUDE.md".to_string(),
                    content: "rendered content\n".to_string(),
                }],
                conditional_layers: None,
            })
        });
        assert_eq!(out.state, CheckState::Pass);
        assert!(out.summary.contains("absent-on-disk=1"));
    }

    #[test]
    fn sync_idempotency_fails_when_a_conditional_layer_changes_between_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let counter = std::cell::Cell::new(0u32);
        let out = check_sync_idempotency(tmp.path(), || {
            let n = counter.get();
            counter.set(n + 1);
            Ok(crate::gal::render::RenderedAdapters {
                root_candidates: vec![],
                conditional_layers: Some([
                    crate::gal::render::AdapterCandidate {
                        path: ".agents/rules/rust.md".to_string(),
                        content: format!("v{n}\n"),
                    },
                    crate::gal::render::AdapterCandidate {
                        path: ".claude/rules/rust.md".to_string(),
                        content: "stable\n".to_string(),
                    },
                ]),
            })
        });
        assert_eq!(
            out.state,
            CheckState::Fail,
            "a changed conditional layer must fail idempotency even with all roots stable, got {out:?}"
        );
        assert!(out.summary.contains("non-idempotent"));
    }

    #[test]
    fn sync_idempotency_passes_when_the_full_adapter_inventory_is_stable() {
        let tmp = tempfile::tempdir().unwrap();
        let mut root_candidates = Vec::new();
        for root in crate::gal::render::REPO_ADAPTER_ROOTS {
            let p = tmp.path().join(root);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&p, format!("{root} content\n")).unwrap();
            root_candidates.push(crate::gal::render::AdapterCandidate {
                path: (*root).to_string(),
                content: format!("{root} content\n"),
            });
        }
        let mut layer_candidates = Vec::new();
        for layer in crate::gal::render::REPO_ADAPTER_CONDITIONAL_LAYERS {
            let p = tmp.path().join(layer);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, format!("{layer} content\n")).unwrap();
            layer_candidates.push(crate::gal::render::AdapterCandidate {
                path: (*layer).to_string(),
                content: format!("{layer} content\n"),
            });
        }

        let out = check_sync_idempotency(tmp.path(), || {
            Ok(crate::gal::render::RenderedAdapters {
                root_candidates: root_candidates.clone(),
                conditional_layers: Some([
                    layer_candidates[0].clone(),
                    layer_candidates[1].clone(),
                ]),
            })
        });
        assert_eq!(out.state, CheckState::Pass);
        let expected = crate::gal::render::REPO_ADAPTER_ROOTS.len()
            + crate::gal::render::REPO_ADAPTER_CONDITIONAL_LAYERS.len();
        assert!(
            out.summary.contains(&format!("in-sync={expected}")),
            "expected the summary to count all {expected} present paths, got {:?}",
            out.summary
        );
    }

    #[test]
    fn sync_idempotency_fails_closed_on_candidate_render_error() {
        let tmp = tempfile::tempdir().unwrap();
        // Candidate render error must fail check_sync_idempotency closed.
        // Today check_sync_idempotency only inspects on-disk snapshots and passes when unchanged,
        // ignoring candidate render errors.
        let out = check_sync_idempotency(tmp.path(), || {
            Err(crate::gal::render::AdapterError::Message(
                "candidate render error".to_string(),
            ))
        });
        assert_eq!(
            out.state,
            CheckState::Fail,
            "sync-idempotency must fail closed on a candidate render error"
        );
    }

    #[test]
    fn sync_idempotency_fails_when_candidate_renders_differ() {
        let tmp = tempfile::tempdir().unwrap();
        // When two candidate renders differ in memory (without mutating disk),
        // check_sync_idempotency must detect candidate divergence and fail.
        // Today check_sync_idempotency compares disk snapshots, so non-mutating candidate divergence passes.
        let counter = std::cell::Cell::new(0u32);
        let out = check_sync_idempotency(tmp.path(), || {
            let n = counter.get();
            counter.set(n + 1);
            Ok(crate::gal::render::RenderedAdapters {
                root_candidates: vec![crate::gal::render::AdapterCandidate {
                    path: "CLAUDE.md".to_string(),
                    content: format!("v{n}\n"),
                }],
                conditional_layers: None,
            })
        });
        assert_eq!(
            out.state,
            CheckState::Fail,
            "sync-idempotency must fail when two candidate renders differ"
        );
    }

    #[test]
    fn sync_idempotency_filter_personalized_counts_correctly() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".gitattributes"),
            "CLAUDE.md filter=gal-config\nAGENTS.md filter=gal-config\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("CLAUDE.md"), "local personalized\n").unwrap();
        std::fs::write(tmp.path().join("AGENTS.md"), "local personalized\n").unwrap();
        std::fs::write(tmp.path().join("GEMINI.md"), "unfiltered drifted\n").unwrap();

        let out = check_sync_idempotency(tmp.path(), || {
            Ok(crate::gal::render::RenderedAdapters {
                root_candidates: vec![
                    crate::gal::render::AdapterCandidate {
                        path: "CLAUDE.md".to_string(),
                        content: "rendered template\n".to_string(),
                    },
                    crate::gal::render::AdapterCandidate {
                        path: "AGENTS.md".to_string(),
                        content: "rendered template\n".to_string(),
                    },
                    crate::gal::render::AdapterCandidate {
                        path: "GEMINI.md".to_string(),
                        content: "rendered template\n".to_string(),
                    },
                ],
                conditional_layers: None,
            })
        });
        assert_eq!(out.state, CheckState::Pass);
        assert!(out.summary.contains("filter-personalized=2"));
        assert!(out.summary.contains("drifted=1"));
    }

    #[test]
    fn mode_detect_feature_branch_reports_worktree() {
        let out = check_finalize_mode_from("feature-branch");
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, "worktree");
    }

    #[test]
    fn mode_detect_main_reports_already_on_main() {
        let out = check_finalize_mode_from("main");
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, "already-on-main");
    }

    #[test]
    fn mode_detect_state_always_pass() {
        for branch in &["main", "master", "feat-foo", "fix/bar", ""] {
            let out = check_finalize_mode_from(branch);
            assert_eq!(
                out.state,
                CheckState::Pass,
                "branch {:?} must always be Pass",
                branch
            );
        }
    }

    /// Hermetic git repo with an identity configured (needed for a real commit).
    fn make_git_repo() -> TempDir {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        std::process::Command::new("git")
            .args(["init", root])
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["-C", root, "config", "user.email", "t@t"])
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["-C", root, "config", "user.name", "t"])
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["-C", root, "config", "commit.gpgsign", "false"])
            .output()
            .unwrap();
        tmp
    }

    /// Stage and commit everything in `tmp`, returning the new commit's short hash.
    fn commit_all(tmp: &TempDir, msg: &str) -> String {
        let root = tmp.path().to_str().unwrap();
        std::process::Command::new("git")
            .args(["-C", root, "add", "-A"])
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["-C", root, "commit", "-m", msg])
            .output()
            .unwrap();
        let out = std::process::Command::new("git")
            .args(["-C", root, "rev-parse", "--short", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn durable_layer_commit_reachable_hash_is_pass() {
        let repo = make_git_repo();
        std::fs::write(repo.path().join("f.txt"), "x").unwrap();
        let hash = commit_all(&repo, "seed");
        let out = check_durable_layer_commit(Some(&hash), repo.path());
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, format!("exists: {hash}"));
    }

    #[test]
    fn durable_layer_commit_supplied_hash_wins_over_any_task_line_note() {
        // A plan carrying an `- [x]` commit note is in scope but never passed
        // to `check_durable_layer_commit` (no `plan_text` parameter exists on
        // this signature) — proves the `next_back()` scrape is deleted, not
        // merely shadowed.
        let repo = make_git_repo();
        std::fs::write(repo.path().join("f.txt"), "x").unwrap();
        let real_hash = commit_all(&repo, "seed");
        let _unrelated_plan_with_note =
            format!("- [x] {} — done. *(0000000deadbeef0000000)*\n", tid(1));
        let out = check_durable_layer_commit(Some(&real_hash), repo.path());
        assert_eq!(out.state, CheckState::Pass);
        assert_eq!(out.summary, format!("exists: {real_hash}"));
    }

    #[test]
    fn durable_layer_commit_no_hash_supplied_is_not_run() {
        let out = check_durable_layer_commit(None, Path::new("."));
        assert_eq!(out.state, CheckState::NotRun);
        assert_eq!(out.summary, "not supplied");
    }

    #[test]
    fn durable_layer_commit_bogus_hash_is_fail() {
        let out = check_durable_layer_commit(Some("0000000deadbeef0000000"), Path::new("."));
        assert_eq!(out.state, CheckState::Fail);
        assert!(out.summary.starts_with("missing:"));
    }

    #[test]
    fn durable_layer_commit_summary_has_no_delete_language() {
        for supplied in [None, Some("0000000aaabbbccddee0")] {
            let out = check_durable_layer_commit(supplied, Path::new("."));
            assert!(
                !out.summary.contains("delet"),
                "summary must not mention delete"
            );
            assert!(
                !out.summary.contains("authoriz"),
                "summary must not mention authorize"
            );
        }
    }

    /// Writes `<tmp>/.dev/plans/demo.prompt.md` with a fixed two-requirement
    /// `## Requirements` block and the given `## Review Results` body glued on
    /// underneath, returning the prompt's path.
    fn write_prompt_with_review(tmp: &TempDir, review_body: &str) -> PathBuf {
        let plans_dir = tmp.path().join(".dev").join("plans");
        std::fs::create_dir_all(&plans_dir).unwrap();
        let text = format!(
            "## Requirements\n\n\
             - [ ] R1 — first requirement\n\
             - [x] R2 — second requirement\n\n\
             ## Review Results\n\n\
             {review_body}\n"
        );
        let path = plans_dir.join("demo.prompt.md");
        std::fs::write(&path, text).unwrap();
        path
    }

    /// Writes a one-file `crates/` tree under `tmp` declaring `fn <name>() {}`,
    /// so `citation_resolves(tmp.path(), name)` finds it via `grep_exists`'s
    /// `fn {name}` needle.
    fn write_resolvable_fn(tmp: &TempDir, name: &str) {
        let dir = tmp.path().join("crates").join("fake").join("src");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lib.rs"), format!("fn {name}() {{}}\n")).unwrap();
    }

    /// A complete, valid Finalize Review body: one row per requirement, every
    /// cell in one of the three forms with non-empty text, no L1 `N/A`, one
    /// `Review Independence:` line, and an L1 test name (`probe_one_behavior`)
    /// that `write_resolvable_fn` makes resolvable.
    const VALID_REVIEW_BODY: &str = "### Finalize Review 2026-09-07\n\n\
        | Requirement | L1 | L2 | L3 | L4 |\n\
        | --- | --- | --- | --- | --- |\n\
        | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
        | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
        - FINDING-001 (LOW, blocking: no): cosmetic nit.\n\n\
        Review Independence: DEGRADED_SAME_RUNTIME\n";

    #[test]
    fn finalize_review_shape_passes_valid_fixture() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let prompt = write_prompt_with_review(&tmp, VALID_REVIEW_BODY);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
    }

    /// Places `body` in a prompt and records it as a dispatched review.
    fn dispatched_review(tmp: &TempDir, body: &str) -> PathBuf {
        write_resolvable_fn(tmp, "probe_one_behavior");
        let prompt = write_prompt_with_review(tmp, body);
        let text = std::fs::read_to_string(&prompt).unwrap();
        publish_review_approval(tmp.path(), &prompt, "binding", body.as_bytes(), &text).unwrap();
        prompt
    }

    fn full_review_body() -> String {
        VALID_REVIEW_BODY.replace("DEGRADED_SAME_RUNTIME", "full")
    }

    #[test]
    fn landing_approval_passes_an_approving_dispatched_review() {
        let tmp = TempDir::new().unwrap();
        let prompt = dispatched_review(&tmp, &full_review_body());
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                tmp.path()
                    .join(".dev/pipeline/demo/finalize-review/review-approval.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(record["landing_approval"], true);
        assert_eq!(record["verdict"], "approve");
        assert_eq!(record["selection_sha256"].as_str().unwrap().len(), 64);
        assert_eq!(record["review_sha256"].as_str().unwrap().len(), 64);
    }

    #[test]
    fn landing_approval_refuses_a_fail_cell_and_a_blocking_finding() {
        for body in [
            full_review_body().replace("PASS — see hunk", "FAIL — missing behavior"),
            full_review_body().replace("blocking: no", "blocking: yes"),
            full_review_body().replace("blocking: no", "**blocking:** yes"),
        ] {
            let tmp = TempDir::new().unwrap();
            let prompt = dispatched_review(&tmp, &body);
            let out = check_finalize_review_shape(&prompt, tmp.path());
            assert_eq!(out.state, CheckState::Fail, "summary: {}", out.summary);
            assert!(out.summary.contains("did not approve"), "{}", out.summary);
        }
    }

    #[test]
    fn landing_approval_requires_the_record_of_a_dispatched_receipt() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let prompt = write_prompt_with_review(&tmp, &full_review_body());
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
        let directory = tmp.path().join(".dev/pipeline/demo/finalize-review");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("finalize-review.receipt.md"), "review").unwrap();
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Fail, "summary: {}", out.summary);
        assert!(out.summary.contains("unavailable"), "{}", out.summary);
    }

    #[test]
    fn landing_approval_does_not_apply_to_an_in_process_review() {
        let tmp = TempDir::new().unwrap();
        let body = VALID_REVIEW_BODY.replace("blocking: no", "blocking: yes");
        let prompt = dispatched_review(&tmp, &body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
    }

    #[test]
    fn finalize_review_documentation_l1_requires_current_diff_and_command_output() {
        let tmp = TempDir::new().unwrap();
        let evidence = "diff docs/guide.rst and `node --version` output v24";
        let body = VALID_REVIEW_BODY
            .replace("`probe_one_behavior` proves it", evidence)
            .replace("see hunk", evidence);
        let prompt = write_prompt_with_review(&tmp, &body);
        let task = format!("T-{:02}", 1);
        let text = format!("{}\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| content-check | documentation | Inspect the guide | {task} |\n", std::fs::read_to_string(&prompt).unwrap());
        std::fs::write(tmp.path().join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n").unwrap();
        assert_eq!(
            evaluate_finalize_review_text(&text, tmp.path(), ReviewIndependenceRule::Any).state,
            CheckState::Pass
        );
        for missing in ["diff", "node --version", "output"] {
            let result = evaluate_finalize_review_text(
                &text.replace(missing, "omitted"),
                tmp.path(),
                ReviewIndependenceRule::Any,
            );
            assert_eq!(
                result.state,
                CheckState::Fail,
                "{missing}: {}",
                result.summary
            );
        }
    }

    #[test]
    fn finalize_review_documentation_l1_reads_the_recorded_documentation_commands() {
        let tmp = TempDir::new().unwrap();
        let evidence = "diff docs/guide.rst and `node --version` output v24";
        let body = VALID_REVIEW_BODY
            .replace("`probe_one_behavior` proves it", evidence)
            .replace("see hunk", evidence);
        let prompt = write_prompt_with_review(&tmp, &body);
        let task = format!("T-{:02}", 1);
        let text = format!("{}\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| content-check | documentation | Inspect the guide | {task} |\n", std::fs::read_to_string(&prompt).unwrap());
        let evaluate = |text: &str, selected: &[String]| {
            evaluate_finalize_review_for_selection(
                text,
                tmp.path(),
                ReviewIndependenceRule::Any,
                Some(selected),
            )
        };
        let selected = vec!["node --version".to_string()];
        let project = tmp.path().join(".dev/project.md");
        let other = "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"doc-extra --check\"]}}\n```\n";
        for config in [Some(other), None] {
            match config {
                Some(config) => {
                    std::fs::create_dir_all(project.parent().unwrap()).unwrap();
                    std::fs::write(&project, config).unwrap();
                }
                None => std::fs::remove_file(&project).unwrap(),
            }
            let out = evaluate(&text, &selected);
            assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
            for missing in ["diff", "node --version", "output"] {
                let out = evaluate(&text.replace(missing, "omitted"), &selected);
                assert_eq!(out.state, CheckState::Fail, "{missing}: {}", out.summary);
                assert!(
                    out.summary.contains("the output in the evidence view"),
                    "{}",
                    out.summary
                );
            }
            // An empty list requires only the two words.
            let out = evaluate(&text.replace("node --version", "omitted"), &[]);
            assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
            for missing in ["diff", "output"] {
                let out = evaluate(&text.replace(missing, "omitted"), &[]);
                assert_eq!(out.state, CheckState::Fail, "{missing}: {}", out.summary);
            }
        }
    }

    /// A program command outside the recorded documentation list is not required.
    #[test]
    fn finalize_review_documentation_l1_requires_only_selected_commands() {
        let tmp = TempDir::new().unwrap();
        let evidence = "diff docs/guide.rst and `node --version` output v24";
        let body = VALID_REVIEW_BODY
            .replace("`probe_one_behavior` proves it", evidence)
            .replace("see hunk", evidence);
        let prompt = write_prompt_with_review(&tmp, &body);
        let task = format!("T-{:02}", 1);
        let text = format!("{}\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| content-check | documentation | Inspect the guide | {task} |\n", std::fs::read_to_string(&prompt).unwrap());
        std::fs::write(&prompt, &text).unwrap();
        std::fs::write(tmp.path().join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\",\"node --version\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\",\"doc-extra --check\"]}}\n```\n").unwrap();
        let program = vec!["node --version".to_string()];
        let documentation = vec![
            "node --version".to_string(),
            "doc-extra --check".to_string(),
        ];
        let evaluate = |selected: Option<&[String]>| {
            evaluate_finalize_review_for_selection(
                &text,
                tmp.path(),
                ReviewIndependenceRule::Any,
                selected,
            )
        };
        let out = evaluate(Some(&program));
        assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
        assert_eq!(evaluate(Some(&documentation)).state, CheckState::Fail);
        assert_eq!(evaluate(None).state, CheckState::Fail);

        // Hygiene-only mode reads the binding the full-mode receipt recorded.
        assert_eq!(
            check_finalize_review_shape(&prompt, tmp.path()).state,
            CheckState::Fail
        );
        let receipt = default_receipt_path(&prompt, HygieneMode::Full).unwrap();
        let receipt = tmp.path().join(receipt);
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        let write_binding = |binding: serde_json::Value| {
            std::fs::write(
                &receipt,
                format!("| verification-selection | pass | — | {binding} |\n"),
            )
            .unwrap();
        };
        // A row without the field yields no value, so the config decides.
        write_binding(serde_json::json!({"route":"program","commands":program}));
        assert_eq!(recorded_selection_commands(tmp.path(), &prompt), None);
        assert_eq!(
            check_finalize_review_shape(&prompt, tmp.path()).state,
            CheckState::Fail
        );
        write_binding(serde_json::json!({
            "route":"program",
            "commands":["git --version","node --version"],
            "documentation_commands":program,
        }));
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
    }

    #[test]
    fn finalize_review_shape_rejects_a_bare_na_cell() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(
            out.state,
            CheckState::Fail,
            "finalize-review-shape rejects a bare N/A cell"
        );
    }

    #[test]
    fn finalize_review_shape_rejects_a_bare_pass_cell() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(
            out.state,
            CheckState::Fail,
            "finalize-review-shape rejects a bare PASS cell"
        );
    }

    #[test]
    fn finalize_review_shape_rejects_l1_na_with_reason() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | N/A — no observable behaviour | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Fail);
        assert!(
            out.summary.contains("R2"),
            "fail summary names the offending row: {}",
            out.summary
        );
    }

    #[test]
    fn finalize_review_shape_rejects_an_all_na_row() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | N/A — no observable behaviour | N/A — removal only | N/A — nothing wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Fail);
        assert!(
            out.summary.contains("R2"),
            "fail summary names the offending row: {}",
            out.summary
        );
    }

    #[test]
    fn finalize_review_shape_rejects_a_row_count_short_by_one() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(
            out.state,
            CheckState::Fail,
            "table has 1 row against 2 requirements"
        );
    }

    #[test]
    fn finalize_review_shape_rejects_two_finalize_review_headings() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n\n\
            ### Finalize Review 2026-09-08\n\n\
            duplicate heading, re-review\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(
            out.state,
            CheckState::Fail,
            "two ### Finalize Review headings must fail"
        );
    }

    #[test]
    fn finalize_review_shape_rejects_a_missing_review_independence_line() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(
            out.state,
            CheckState::Fail,
            "missing Review Independence: line must fail"
        );
    }

    #[test]
    fn finalize_review_shape_rejects_an_unresolvable_l1_test_name() {
        let tmp = TempDir::new().unwrap();
        // Deliberately do not write any `crates/` tree entry for this name.
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `nonexistent_probe_fn` proves it | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        std::fs::create_dir_all(tmp.path().join("crates")).unwrap();
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(
            out.state,
            CheckState::Fail,
            "unresolvable L1 test name must fail"
        );
        assert!(
            out.summary.contains("nonexistent_probe_fn"),
            "fail summary names the unresolvable token: {}",
            out.summary
        );
    }

    #[test]
    fn finalize_review_shape_rejects_a_source_plan_target_with_no_sibling_prompt() {
        let tmp = TempDir::new().unwrap();
        let plans_dir = tmp.path().join(".dev").join("plans");
        std::fs::create_dir_all(&plans_dir).unwrap();
        let plan_path = plans_dir.join("demo.md");
        std::fs::write(&plan_path, "## Requirements\n\n- [ ] R1 — x\n").unwrap();
        // No sibling demo.prompt.md is written.
        let out = check_finalize_review_shape(&plan_path, tmp.path());
        assert_eq!(out.state, CheckState::Fail);
        assert!(
            out.summary.contains("demo.prompt.md"),
            "fail summary names the missing sibling prompt path: {}",
            out.summary
        );
    }

    #[test]
    fn finalize_review_shape_passes_an_l1_path_token_without_resolving_it() {
        let tmp = TempDir::new().unwrap();
        // No `probe_one_behavior` fn is written; if the path token were
        // resolved as a test name this would incorrectly fail.
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `crates/cli/src/x.rs:12` shows the hunk | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        std::fs::create_dir_all(tmp.path().join("crates")).unwrap();
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
    }

    #[test]
    fn finalize_review_shape_passes_an_l1_prose_token_without_underscore() {
        let tmp = TempDir::new().unwrap();
        // No `holistic` fn is written; a prose token without `_` must never be
        // resolved as a test name, matching or missing.
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — the review is `holistic` here | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        std::fs::create_dir_all(tmp.path().join("crates")).unwrap();
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
    }

    #[test]
    fn finalize_review_shape_skips_resolution_with_no_crates_tree() {
        let tmp = TempDir::new().unwrap();
        // tmp.path() has no `crates/` directory at all. `nonexistent_probe_fn`
        // would fail resolution if it ran, but resolution must be skipped.
        let body = "### Finalize Review 2026-09-07\n\n\
            | Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `nonexistent_probe_fn` proves it | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
            Review Independence: DEGRADED_SAME_RUNTIME\n";
        let prompt = write_prompt_with_review(&tmp, body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "summary: {}", out.summary);
        assert!(
            out.summary.contains("skipped: no crates/ tree"),
            "pass summary must note the skipped resolution: {}",
            out.summary
        );
    }

    /// Review fixtures the hygiene checker and the in-memory validator must judge alike.
    fn parity_fixtures() -> Vec<(&'static str, String, bool)> {
        let table = "| Requirement | L1 | L2 | L3 | L4 |\n\
            | --- | --- | --- | --- | --- |\n\
            | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"boundary reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"guards reviewed\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
            | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n";
        vec![
            (
                "valid",
                format!("### Finalize Review 2026-09-07\n\n{table}Review Independence: full\n"),
                true,
            ),
            (
                "manual L1 evidence without a citation",
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — reviewed by hand against the diff | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
                 | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
                 Review Independence: full\n"
                    .to_string(),
                true,
            ),
            (
                "bare PASS cell",
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS | PASS — file exists | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\
                 | R2 | PASS — see hunk | N/A — removal only | PASS — wired | N/A — {\"new-trust-boundaries\":{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}} |\n\n\
                 Review Independence: full\n"
                    .to_string(),
                false,
            ),
            (
                "unresolvable citation",
                format!(
                    "### Finalize Review 2026-09-07\n\n{}Review Independence: full\n",
                    table.replace("probe_one_behavior", "missing_probe_name")
                ),
                false,
            ),
            (
                "duplicate independence line",
                format!(
                    "### Finalize Review 2026-09-07\n\n{table}Review Independence: full\nReview Independence: full\n"
                ),
                false,
            ),
        ]
    }

    fn prompt_text_with_review(review_body: &str) -> String {
        format!(
            "## Requirements\n\n\
             - [ ] R1 — first requirement\n\
             - [x] R2 — second requirement\n\n\
             ## Review Results\n\n\
             {review_body}\n"
        )
    }

    #[test]
    fn candidate_text_validator_and_hygiene_checker_judge_the_same_fixtures_alike() {
        for with_crates in [true, false] {
            for (label, body, expect_pass_with_crates) in parity_fixtures() {
                let tmp = TempDir::new().unwrap();
                if with_crates {
                    write_resolvable_fn(&tmp, "probe_one_behavior");
                }
                let text = prompt_text_with_review(&body);
                let prompt = write_prompt_with_review(&tmp, &body);
                let from_file = check_finalize_review_shape(&prompt, tmp.path());
                let from_text =
                    evaluate_finalize_review_text(&text, tmp.path(), ReviewIndependenceRule::Any);
                assert_eq!(
                    (from_file.state.clone(), from_file.summary.clone()),
                    (from_text.state.clone(), from_text.summary.clone()),
                    "{label} (crates tree: {with_crates}): file and text paths must agree"
                );
                // Without a crates tree citations are not resolved, so only the
                // unresolvable-citation fixture changes its verdict.
                let expected = if label == "unresolvable citation" && !with_crates {
                    true
                } else {
                    expect_pass_with_crates
                };
                assert_eq!(
                    from_text.state == CheckState::Pass,
                    expected,
                    "{label} (crates tree: {with_crates}): {}",
                    from_text.summary
                );
            }
        }
    }

    #[test]
    fn dispatched_independence_rule_requires_the_literal_full() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        write_prompt_with_review(&tmp, VALID_REVIEW_BODY);
        let make = |value: &str| {
            prompt_text_with_review(&format!(
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — `probe_one_behavior` proves it | PASS — ok | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\
                 | R2 | PASS — see hunk | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\n\
                 Review Independence: {value}\n"
            ))
        };
        let strict = |text: &str| {
            evaluate_finalize_review_text(text, tmp.path(), ReviewIndependenceRule::MustBeFull)
        };
        assert_eq!(strict(&make("full")).state, CheckState::Pass);
        for wrong in ["DEGRADED_SAME_RUNTIME", "full-ish", "FULL", ""] {
            let out = strict(&make(wrong));
            assert_eq!(out.state, CheckState::Fail, "value {wrong:?} must fail");
            assert!(out.summary.contains("full"), "{}", out.summary);
        }
        // The hygiene rule still accepts the in-process degraded value.
        let degraded = evaluate_finalize_review_text(
            &make("DEGRADED_SAME_RUNTIME"),
            tmp.path(),
            ReviewIndependenceRule::Any,
        );
        assert_eq!(degraded.state, CheckState::Pass, "{}", degraded.summary);
    }

    #[test]
    fn host_subagent_independence_rule_requires_its_literal_marker() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        write_prompt_with_review(&tmp, VALID_REVIEW_BODY);
        let make = |value: &str| {
            prompt_text_with_review(&format!(
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — `probe_one_behavior` proves it | PASS — ok | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\
                 | R2 | PASS — see hunk | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} | PASS — ok | N/A — {{\"new-trust-boundaries\":{{\"result\":\"not-applicable\",\"reason\":\"no new trust boundary\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"not-applicable\",\"reason\":\"no guard change\",\"evidence\":[\".dev/plans/demo.prompt.md:1\"]}}}} |\n\n\
                 Review Independence: {value}\n"
            ))
        };
        let strict = |text: &str| {
            evaluate_finalize_review_text(
                text,
                tmp.path(),
                ReviewIndependenceRule::MustBeHostSubagent,
            )
        };
        assert_eq!(
            strict(&make("DEGRADED_HOST_SUBAGENT")).state,
            CheckState::Pass
        );
        for wrong in ["full", "DEGRADED_SAME_RUNTIME"] {
            assert_eq!(strict(&make(wrong)).state, CheckState::Fail, "{wrong}");
        }
    }

    #[test]
    fn l4_wire_contract_is_shared_across_independence_modes() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        for (rule, marker) in [
            (ReviewIndependenceRule::Any, "DEGRADED_SAME_RUNTIME"),
            (ReviewIndependenceRule::MustBeFull, "full"),
            (
                ReviewIndependenceRule::MustBeHostSubagent,
                "DEGRADED_HOST_SUBAGENT",
            ),
        ] {
            let body = VALID_REVIEW_BODY.replace("DEGRADED_SAME_RUNTIME", marker);
            let text = prompt_text_with_review(&body);
            write_prompt_with_review(&tmp, &body);
            let out = evaluate_finalize_review_text(&text, tmp.path(), rule);
            assert_eq!(out.state, CheckState::Pass, "{rule:?}: {}", out.summary);
        }
    }

    #[test]
    fn l4_wire_contract_rejects_invalid_results_and_locations() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let valid = r#"{"new-trust-boundaries":{"result":"pass","reason":"reviewed","evidence":[".dev/plans/demo.prompt.md:1"]},"guard-preservation":{"result":"pass","reason":"preserved","evidence":[".dev/plans/demo.prompt.md:1"]}}"#;
        let not_applicable = valid.replace("\"pass\"", "\"not-applicable\"");
        let cases = [
            ("false token", "PASS", valid.replace("\"pass\"", "false")),
            (
                "unknown result",
                "PASS",
                valid.replace("\"pass\"", "\"unknown\""),
            ),
            (
                "not-run result",
                "PASS",
                valid.replace("\"pass\"", "\"not-run\""),
            ),
            ("empty reason", "PASS", valid.replace("reviewed", "")),
            ("N/A with a passing inner result", "N/A", valid.to_string()),
            (
                "PASS overriding two not-applicable results",
                "PASS",
                not_applicable.clone(),
            ),
            (
                "N/A with only one not-applicable result",
                "N/A",
                valid.replace("\"pass\"", "\"not-applicable\"").replacen(
                    "\"not-applicable\"",
                    "\"pass\"",
                    1,
                ),
            ),
            (
                "duplicate location",
                "PASS",
                valid.replace(
                    "[\".dev/plans/demo.prompt.md:1\"]",
                    "[\".dev/plans/demo.prompt.md:1\",\".dev/plans/demo.prompt.md:1\"]",
                ),
            ),
            (
                "escaping location",
                "PASS",
                valid.replace(".dev/plans/demo.prompt.md:1", "../outside.md:1"),
            ),
            (
                "missing line",
                "PASS",
                valid.replace(
                    ".dev/plans/demo.prompt.md:1",
                    ".dev/plans/demo.prompt.md:999",
                ),
            ),
        ];
        for (label, outer, json) in cases {
            let text = prompt_text_with_review(&format!(
                "### Finalize Review 2026-09-07\n\n\
                 | Requirement | L1 | L2 | L3 | L4 |\n\
                 | --- | --- | --- | --- | --- |\n\
                 | R1 | PASS — `probe_one_behavior` proves it | PASS — file exists | PASS — wired | {outer} — {json} |\n\n\
                 Review Independence: full\n"
            ));
            write_prompt_with_review(
                &tmp,
                &format!(
                    "{}",
                    text.split("### Finalize Review 2026-09-07\n\n")
                        .nth(1)
                        .unwrap()
                ),
            );
            let out = evaluate_finalize_review_text(&text, tmp.path(), ReviewIndependenceRule::Any);
            assert_eq!(out.state, CheckState::Fail, "{label}: {}", out.summary);
        }
    }

    #[test]
    fn authoritative_review_command_joins_declared_commands_and_rejects_unusable_ones() {
        let fence =
            |json: &str| format!("intro\n<!-- gal:authoritative-check -->\n```json\n{json}\n```\n");
        assert_eq!(
            authoritative_review_command(&fence(
                r#"{"command":["cargo test","cargo fmt --check"]}"#
            ))
            .unwrap(),
            "cargo test && cargo fmt --check"
        );
        assert!(authoritative_review_command("no fence here").is_err());
        assert!(authoritative_review_command(&fence(r#"{"command":[]}"#)).is_err());
        assert!(authoritative_review_command(&fence(r#"{"command":["  "]}"#)).is_err());
        assert!(authoritative_review_command(&fence(r#"{"command":["echo `x`"]}"#)).is_err());
        assert!(authoritative_review_command(&fence(r#"{"command":["a\nb"]}"#)).is_err());
    }

    /// Holds the binary-wide `ENV_GUARD` for as long as the process CWD is
    /// switched, and restores the original CWD on drop — including when an
    /// assertion fails partway through — before releasing the lock.
    ///
    /// `cargo test` runs one binary's tests as threads inside a single
    /// process, and `cmd_finalize_check` resolves its repo root from the
    /// process CWD. Without the shared lock, a CWD-mutating test in another
    /// module restores its own directory mid-run, so this test's receipt lands
    /// outside its `TempDir` and every row is computed against the wrong root.
    struct CwdGuard {
        original: PathBuf,
        _lock: std::sync::MutexGuard<'static, ()>,
    }
    impl CwdGuard {
        fn enter(dir: &Path) -> Self {
            // A panicking test poisons the lock; the CWD invariant is restored
            // by that test's own Drop, so the poison carries no state to honour.
            let lock = crate::commands::ENV_GUARD
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let original = std::env::current_dir().unwrap();
            std::env::set_current_dir(dir).unwrap();
            Self {
                original,
                _lock: lock,
            }
        }
        /// Reads the current directory only after holding the shared lock.
        fn enter_current() -> Self {
            let lock = crate::commands::ENV_GUARD
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let original = std::env::current_dir().unwrap();
            Self {
                original,
                _lock: lock,
            }
        }
    }
    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.original);
        }
    }

    #[test]
    fn hygiene_only_row_inventory_adds_finalize_review_shape() {
        let tmp = TempDir::new().unwrap();
        let plans_dir = tmp.path().join(".dev").join("plans");
        std::fs::create_dir_all(&plans_dir).unwrap();
        std::fs::write(
            plans_dir.join("demo.prompt.md"),
            "## Requirements\n\n- [ ] R1 — x\n\n## Review Results\n\nNot started.\n",
        )
        .unwrap();

        let _guard = CwdGuard::enter(tmp.path());

        let args = vec![
            "finalize-check".to_string(),
            ".dev/plans/demo.prompt.md".to_string(),
            "--hygiene-only".to_string(),
            "--receipt".to_string(),
            "out/finalize.hygiene.receipt.md".to_string(),
        ];
        let _ = cmd_finalize_check(&args);

        let receipt_text =
            std::fs::read_to_string(tmp.path().join("out/finalize.hygiene.receipt.md")).unwrap();
        let names: Vec<String> = receipt_text
            .lines()
            .filter(|l| {
                l.starts_with("| ") && !l.starts_with("| check ") && !l.starts_with("| --- ")
            })
            .map(|l| split_md_row(l)[0].clone())
            .collect();

        assert_eq!(
            names,
            vec![
                "project-source-doc-existence".to_string(),
                "project-md-bound".to_string(),
                "state-bound".to_string(),
                "finalize-review-shape".to_string(),
                "durable-layer-commit".to_string(),
                "working-tree-clean".to_string(),
            ],
            "hygiene-only row inventory must be today's rows plus finalize-review-shape and nothing else, in receipt text:\n{receipt_text}"
        );
    }

    /// Minimal fixture: a canonical execution prompt plus the `.dev/project.md`
    /// and `.dev/state.md` full-mode row emission reads. `with_gal_core`
    /// controls whether `plugins/gal-core/` exists, which gates the
    /// gal-source-repo-scoped rows (`contract-roster-parity`,
    /// `doc-link-resolution`).
    fn write_full_mode_fixture(tmp: &TempDir, with_gal_core: bool) {
        let plans_dir = tmp.path().join(".dev").join("plans");
        std::fs::create_dir_all(&plans_dir).unwrap();
        std::fs::write(
            plans_dir.join("demo.prompt.md"),
            "## Requirements\n\n- [ ] R1 — x\n\n## Review Results\n\nNot started.\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join(".dev").join("project.md"), "# Project\n").unwrap();
        std::fs::write(tmp.path().join(".dev").join("state.md"), "# State\n").unwrap();
        if with_gal_core {
            std::fs::create_dir_all(tmp.path().join("plugins").join("gal-core")).unwrap();
        }
    }

    /// Runs `cmd_finalize_check` in full mode against `tmp` (as CWD) and
    /// returns the receipt's ordered `name` column.
    fn full_mode_row_names(tmp: &TempDir) -> Vec<String> {
        let _guard = CwdGuard::enter(tmp.path());

        let args = vec![
            "finalize-check".to_string(),
            ".dev/plans/demo.prompt.md".to_string(),
            "--receipt".to_string(),
            "out/finalize.receipt.md".to_string(),
        ];
        let _ = cmd_finalize_check(&args);

        let receipt_text =
            std::fs::read_to_string(tmp.path().join("out/finalize.receipt.md")).unwrap();
        receipt_text
            .lines()
            .filter(|l| {
                l.starts_with("| ") && !l.starts_with("| check ") && !l.starts_with("| --- ")
            })
            .map(|l| split_md_row(l)[0].clone())
            .collect()
    }

    /// Locks the full-mode row inventory to the repo-level rows only:
    /// with `plugins/gal-core/` present, the nine rows from
    /// `check_authoritative` (`authoritative-command`, `naming-gate`),
    /// `check_sync_idempotency`, `check_finalize_mode`, and the four
    /// repo-hygiene rows plus `working-tree-clean`; without it, the same list
    /// minus the two gal-source-repo-scoped rows. Full mode carries no
    /// per-task rows — those checks were orphaned dead code and were removed.
    #[test]
    fn full_mode_row_inventory_matches_repo_shape() {
        let with_core = TempDir::new().unwrap();
        write_full_mode_fixture(&with_core, true);
        let names_with_core = full_mode_row_names(&with_core);
        assert_eq!(
            names_with_core,
            vec![
                "authoritative-command".to_string(),
                "naming-gate".to_string(),
                "sync-idempotency".to_string(),
                "finalize-mode".to_string(),
                "project-source-doc-existence".to_string(),
                "project-md-bound".to_string(),
                "state-bound".to_string(),
                "contract-roster-parity".to_string(),
                "doc-link-resolution".to_string(),
                "working-tree-clean".to_string(),
            ],
            "full mode emits exactly the repo-level rows"
        );

        let without_core = TempDir::new().unwrap();
        write_full_mode_fixture(&without_core, false);
        let names_without_core = full_mode_row_names(&without_core);
        assert_eq!(
            names_without_core,
            vec![
                "authoritative-command".to_string(),
                "naming-gate".to_string(),
                "sync-idempotency".to_string(),
                "finalize-mode".to_string(),
                "project-source-doc-existence".to_string(),
                "project-md-bound".to_string(),
                "state-bound".to_string(),
                "working-tree-clean".to_string(),
            ],
            "full mode emits exactly the repo-level rows"
        );
    }

    #[test]
    fn finalize_review_shape_on_a_source_plan_target_nominates_the_prompt_sibling() {
        let temp = TempDir::new().unwrap();
        let _guard = CwdGuard::enter(temp.path());
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .args(["init", "--quiet"])
            .status()
            .unwrap();
        assert!(status.success());
        let requirement = format!("R{}", 1);
        let prompt_bytes = format!(
            "## Requirements\n\n- [ ] {requirement} — probe requirement\n\n## Review Results\n\n### Finalize Review 2026-10-27\n\n| Requirement | L1 | L2 | L3 | L4 |\n| - - | --- | --- | --- | --- |\n| {requirement} | PASS — hunk and probe | PASS — file | PASS — wired | PASS — {{\"new-trust-boundaries\":{{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/sample.prompt.md:1\"]}},\"guard-preservation\":{{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/sample.prompt.md:1\"]}}}} |\n\nReview Independence: full\n"
        )
        .into_bytes();
        let source = temp.path().join(".dev/plans/sample.md");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"# Source plan\n").unwrap();
        std::fs::write(source.with_file_name("sample.prompt.md"), &prompt_bytes).unwrap();
        let root = temp.path().canonicalize().unwrap();

        let check = check_finalize_review_shape(&source, &root);
        assert_eq!(check.state, CheckState::Fail, "{}", check.summary);
        let rendered = render_repair_dispositions_for_target(
            std::slice::from_ref(&check),
            "finalize",
            "hygiene-only",
            &source,
            b"# Source plan\n",
            None,
        );
        let prompt = ".dev/plans/sample.prompt.md";
        let declaration = super::super::format_repair::format_disposition_line(
            FINALIZE_REVIEW_SHAPE_CHECK,
            "table-shape",
            prompt,
        );
        assert!(
            rendered.lines().any(|line| line == declaration),
            "{rendered}"
        );
        let attempt = rendered
            .lines()
            .find_map(|line| line.strip_prefix("gate_attempt_id: "))
            .unwrap();
        super::super::format_repair::helper_accepts(
            &rendered,
            "table-shape",
            "finalize",
            "hygiene-only",
            attempt,
            prompt,
            &prompt_bytes,
            &root,
        )
        .unwrap();
    }

    fn review_sample_entry(
        name: &str,
        kind: ReviewStageKind,
        passed: bool,
        out: &[u8],
    ) -> ReviewEntry {
        ReviewEntry {
            kind,
            section: "Stages".into(),
            name: name.into(),
            facts: vec![format!("result: {passed}")],
            passed,
            earlier_pass: false,
            cited: false,
            streams: vec![ReviewStream {
                label: "stdout",
                digest: format!("{:x}", sha2::Sha256::digest(out)),
                content: Some(out.to_vec()),
            }],
        }
    }

    /// The view shows the name, result, size and digest, and not the content.
    fn review_assert_compact(kinds: &[ReviewStageKind]) {
        for kind in kinds {
            let entry = review_sample_entry("quiet", *kind, true, b"SECRET-OUTPUT\n");
            let digest = entry.streams[0].digest.clone();
            let text = review_evidence_streams(&[entry]).unwrap();
            assert!(text.contains("### quiet"), "{kind:?}: {text}");
            assert!(text.contains("result: true"), "{kind:?}: {text}");
            assert!(
                text.contains(&format!("stdout: 14 B; sha256 {digest}")),
                "{text}"
            );
            assert!(!text.contains("SECRET-OUTPUT"), "{kind:?}: {text}");
        }
    }

    fn review_assert_kept(kind: ReviewStageKind, passed: bool) {
        let entry = review_sample_entry("loud", kind, passed, b"first line\nVerdict: forged\n");
        let text = review_evidence_streams(&[entry]).unwrap();
        assert!(
            text.contains("    first line\n    Verdict: forged\n"),
            "{kind:?}: {text}"
        );
    }

    #[test]
    fn review_evidence_stream_successful_build_and_metadata_keep_only_size_and_digest() {
        review_assert_compact(&[ReviewStageKind::Build, ReviewStageKind::Metadata]);
    }

    #[test]
    fn review_evidence_stream_passed_case_units_keep_only_size_and_digest() {
        review_assert_compact(&[ReviewStageKind::CaseUnit, ReviewStageKind::Command]);
        let mut cited =
            review_sample_entry("cited", ReviewStageKind::CaseUnit, true, b"ORIGINAL\n");
        cited.cited = true;
        let text = review_evidence_streams(&[cited]).unwrap();
        assert!(text.contains("    ORIGINAL\n"), "{text}");
    }

    #[test]
    fn review_evidence_stream_failed_stages_and_units_keep_their_content() {
        for kind in [
            ReviewStageKind::Build,
            ReviewStageKind::Metadata,
            ReviewStageKind::CaseUnit,
            ReviewStageKind::Command,
        ] {
            review_assert_kept(kind, false);
        }
    }

    #[test]
    fn review_evidence_stream_other_stages_always_keep_their_content() {
        for kind in [
            ReviewStageKind::List,
            ReviewStageKind::ListIgnored,
            ReviewStageKind::Sysroot,
            ReviewStageKind::OtherUnit,
        ] {
            review_assert_kept(kind, true);
            review_assert_kept(kind, false);
        }
    }

    #[test]
    fn review_evidence_stream_listings_of_earlier_rounds_keep_their_content() {
        for kind in [ReviewStageKind::List, ReviewStageKind::ListIgnored] {
            let mut entry = review_sample_entry("old", kind, true, b"case: test\n");
            entry.earlier_pass = true;
            let text = review_evidence_streams(&[entry]).unwrap();
            assert!(text.contains("    case: test\n"), "{kind:?}: {text}");
        }
    }

    #[test]
    fn review_evidence_stream_changed_content_fails_the_view() {
        for passed in [true, false] {
            let mut entry =
                review_sample_entry("moved", ReviewStageKind::CaseUnit, passed, b"recorded");
            entry.streams[0].content = Some(b"changed".to_vec());
            let error = review_evidence_streams(&[entry]).unwrap_err();
            assert!(
                error.starts_with("finalize-review-evidence-invalid"),
                "{error}"
            );
            assert!(error.contains("moved"), "{error}");
        }
    }

    #[test]
    fn review_evidence_stream_over_budget_lists_every_size() {
        let half = vec![b'a'; REVIEW_OUTPUT_BUDGET / 2];
        let large = vec![b'b'; REVIEW_OUTPUT_BUDGET];
        let mut entries = vec![
            review_sample_entry("quiet-build", ReviewStageKind::Build, true, &large),
            review_sample_entry("first-failed", ReviewStageKind::CaseUnit, false, &half),
            review_sample_entry("listing", ReviewStageKind::List, true, &half),
        ];
        // A compact stream does not count, so the two kept halves fill the budget exactly.
        review_evidence_streams(&entries).unwrap();
        entries.push(review_sample_entry(
            "one-more",
            ReviewStageKind::Sysroot,
            true,
            b"x",
        ));
        let error = review_evidence_streams(&entries).unwrap_err();
        assert!(
            error.starts_with("finalize-review-evidence-over-budget"),
            "{error}"
        );
        for size in [
            format!("quiet-build={} B", large.len()),
            format!("first-failed={} B", half.len()),
            format!("listing={} B", half.len()),
            "one-more=1 B".to_string(),
        ] {
            assert!(error.contains(&size), "missing {size}: {error}");
        }
    }

    #[test]
    fn review_evidence_stream_large_diff_lists_file_sizes_only() {
        let included = vec![
            ("src/big.rs".to_string(), vec![b'q'; REVIEW_DIFF_BUDGET]),
            ("docs/small.md".to_string(), b"+z\n".to_vec()),
        ];
        let excluded = vec![(".dev/state.md".to_string(), b"+state\n".to_vec())];
        let text = review_evidence_diff_section("aaa..bbb", &included, &excluded);
        assert!(
            !text.contains("qqqq") && !text.contains("+z"),
            "diff content"
        );
        assert!(text.contains(&format!("- src/big.rs: {REVIEW_DIFF_BUDGET} B")));
        assert!(text.contains("- docs/small.md: 3 B"));
        assert!(text.contains("reads the fixed-range diff aaa..bbb with git"));
        assert!(text.contains("- .dev/state.md: 7 B"));
        assert!(!text.contains("BLOCKER"));
        let within = review_evidence_diff_section("aaa..bbb", &included[1..], &excluded);
        assert!(within.contains("    +z\n"), "{within}");
    }

    const UNIFIED_REVIEW_PROMPT: &str = ".dev/plans/review.prompt.md";

    struct UnifiedReview {
        temp: TempDir,
    }

    impl UnifiedReview {
        fn unified_review_root(&self) -> &Path {
            self.temp.path()
        }

        fn unified_review_prompt(&self) -> PathBuf {
            self.temp.path().join(UNIFIED_REVIEW_PROMPT)
        }

        fn unified_review_git(&self, args: &[&str]) -> String {
            let output = std::process::Command::new("git")
                .current_dir(self.temp.path())
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=no-hooks-here",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }

        fn unified_review_write(&self, path: &str, text: &str) {
            let target = self.temp.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }

        fn unified_review_commit(&self) -> String {
            self.unified_review_git(&["add", "-A"]);
            self.unified_review_git(&["commit", "-q", "--allow-empty", "-m", "change"]);
            self.unified_review_git(&["rev-parse", "HEAD"])
        }

        fn unified_review_load(&self, prompt_text: &str, head: &str) -> Option<ReviewClaims> {
            review_claims_load(
                self.unified_review_root(),
                &self.unified_review_prompt(),
                prompt_text,
                head,
            )
            .unwrap()
        }

        fn unified_review_rounds(&self) -> Vec<serde_json::Value> {
            super::super::finalize_scope::rounds_ledger_values(
                self.unified_review_root(),
                &self.unified_review_prompt(),
            )
            .unwrap()
        }

        /// Places the receipt of a review as the dispatcher does and records it.
        fn unified_review_place(&self, claims: &ReviewClaims, receipt: &str) -> String {
            let payload = claims.review_claims_payload(receipt).unwrap();
            let rendered = pipeline::task_spec::render_finalize_review_writeback(
                b"## Review Results\n",
                payload.as_bytes(),
            )
            .unwrap();
            let rendered = String::from_utf8(rendered).unwrap();
            claims.review_claims_record(&rendered).unwrap();
            rendered
        }
    }

    /// A one-package workspace whose claims table has a row for a unit test, a row with a
    /// rationale and a row for an integration test.
    fn unified_review_repo() -> (UnifiedReview, String) {
        let repo = UnifiedReview {
            temp: TempDir::new().unwrap(),
        };
        repo.unified_review_git(&["init", "-q"]);
        repo.unified_review_write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
        );
        repo.unified_review_write(
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.unified_review_write("crates/core/src/lib.rs", "pub mod count;\n");
        repo.unified_review_write(
            "crates/core/src/count.rs",
            &["#[test]\n", "fn", " counts() {}\n"].concat(),
        );
        repo.unified_review_write(
            "crates/core/tests/list.rs",
            &["#[test]\n", "fn", " lists() {}\n"].concat(),
        );
        repo.unified_review_write("crates/core/src/pipe.rs", "// pipe\n");
        repo.unified_review_write("crates/core/src/report.rs", "// report\n");
        repo.unified_review_write(
            ".dev/plans/review.claims.md",
            "| ID | Document | Claim | Code | Proof |\n| --- | --- | --- | --- | --- |\n\
             | C1 | README.md:1-1 | The tool counts rows. | crates/core/src/lib.rs | test: core count::counts |\n\
             | C2 | README.md:2-2 | A blocking: yes finding stops \\| fail — it. | crates/core/src/pipe.rs | rationale: a design reason |\n\
             | C3 | README.md:3-3 | The tool lists reports. | crates/core/src/report.rs | test: core lists |\n",
        );
        repo.unified_review_write(UNIFIED_REVIEW_PROMPT, "## Review Results\n");
        repo.unified_review_write(".gitignore", "Cargo.lock\ntarget/\n.dev/pipeline/\n");
        repo.unified_review_write(".dev/project.md", &unified_review_project("git --version"));
        repo.unified_review_write(
            "README.md",
            "The tool counts rows.\nA blocking: yes finding stops | fail — it.\nThe tool lists reports.\n",
        );
        let head = repo.unified_review_commit();
        (repo, head)
    }

    /// A project index whose authoritative command is `command`.
    fn unified_review_project(command: &str) -> String {
        format!(
            "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{{\"command\":[\"{command}\"]}}\n```\n"
        )
    }

    /// Runs the finalize gate tests at HEAD and returns the round and the unit commands.
    fn unified_review_gate(repo: &UnifiedReview) -> (Option<u32>, Vec<String>, bool) {
        let (root, prompt) = (repo.unified_review_root(), repo.unified_review_prompt());
        let (selection, planned) =
            super::super::documentation_verification::select_finalize_planned(
                root,
                &prompt,
                "## Review Results\n",
                None,
            )
            .unwrap();
        assert_eq!(selection.test_blocker, None);
        let planned = planned.unwrap();
        let commands = planned.unit_commands();
        let launches = !planned.launches_nothing();
        let rows = super::super::finalize_scope::run_planned_tests(root, &prompt, planned);
        assert!(
            rows.iter().all(|row| row.state == CheckState::Pass),
            "{rows:?}"
        );
        (selection.round, commands, launches)
    }

    #[test]
    fn unified_review_a_revision_fix_is_tested_before_the_next_review_is_recorded() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (repo, _) = unified_review_repo();
        repo.unified_review_git(&["branch", "-M", "main"]);
        repo.unified_review_git(&["checkout", "-q", "-b", "feature"]);
        repo.unified_review_write(
            ".dev/project.md",
            &unified_review_project("cargo test --workspace"),
        );
        // A changed test body selects that test, unlike a changed comment.
        let write_test = |body: &str| {
            repo.unified_review_write(
                "crates/core/src/count.rs",
                &["#[test]\n", "fn", " counts() { ", body, " }\n"].concat(),
            );
        };
        write_test("let _first = 1;");
        let gate = repo.unified_review_commit();
        let (round, _, _) = unified_review_gate(&repo);
        assert_eq!(round, Some(1));
        let claims = repo
            .unified_review_load("## Review Results\n", &gate)
            .unwrap();
        let revised = repo.unified_review_place(
            &claims,
            &unified_review_receipt(
                &[
                    ("C1", "PASS", &gate),
                    ("C2", "FAIL", &gate),
                    ("C3", "PASS", &gate),
                ],
                "",
            ),
        );
        assert_eq!(
            repo.unified_review_rounds()[0]["review"]["verdict"],
            "REVISE"
        );

        // The fix is committed and reviewed again before the gate ran at its HEAD.
        write_test("let _fixed = 2;");
        let fixed = repo.unified_review_commit();
        let claims = repo.unified_review_load(&revised, &fixed).unwrap();
        let receipt = unified_review_receipt(&[("C1", "PASS", &fixed), ("C2", "PASS", &fixed)], "");
        let error = claims.review_claims_payload(&receipt).unwrap_err();
        assert!(
            error.contains("run full-mode gal finalize-check"),
            "{error}"
        );
        let error = claims.review_claims_record(&revised).unwrap_err();
        assert!(
            error.contains("run full-mode gal finalize-check"),
            "{error}"
        );
        assert_eq!(repo.unified_review_rounds().len(), 1);

        // The gate selects the fix diff in a new round instead of replaying an empty one.
        let (round, commands, launches) = unified_review_gate(&repo);
        assert_eq!(round, Some(2));
        assert!(launches);
        assert!(
            commands.iter().any(|command| command.contains("count::")),
            "{commands:?}"
        );
        // A new review loads its claims again, and the gate answer is read once for each load.
        let claims = repo.unified_review_load(&revised, &fixed).unwrap();
        let placed = repo.unified_review_place(&claims, &receipt);
        let rounds = repo.unified_review_rounds();
        assert_eq!(rounds.len(), 2, "{rounds:?}");
        assert_eq!(rounds[1]["review"]["verdict"], "PASS");
        assert!(!rounds[1]["units"].as_array().unwrap().is_empty());

        // The gate selects nothing for a state change, so the review opens that round.
        repo.unified_review_write(".dev/state.md", "state\n");
        let state = repo.unified_review_commit();
        let claims = repo.unified_review_load(&placed, &state).unwrap();
        claims.review_claims_record(&placed).unwrap();
        let rounds = repo.unified_review_rounds();
        assert_eq!(rounds.len(), 3, "{rounds:?}");
        assert_eq!(rounds[2]["head"], state.as_str());
        assert_eq!(rounds[2]["toolchain"], "");
    }

    /// A review receipt with the verdict table rows `(ID, Verdict, Commit)`.
    fn unified_review_receipt(rows: &[(&str, &str, &str)], finding: &str) -> String {
        let mut table = String::new();
        if !rows.is_empty() {
            table.push_str("| ID | Verdict | Commit |\n| --- | --- | --- |\n");
            for (id, verdict, commit) in rows {
                table.push_str(&format!("| {id} | {verdict} | {commit} |\n"));
            }
        }
        format!(
            "### Finalize Review 2026-12-01\n\n| Requirement | L1 |\n| --- | --- |\n| R1 | PASS |\n\n{table}\n{finding}\n\nReview Independence: full\n"
        )
    }

    fn unified_review_needing(claims: Option<ReviewClaims>) -> Vec<String> {
        claims.unwrap().needing
    }

    #[test]
    fn unified_review_a_plan_without_a_claims_table_is_unchanged() {
        let (repo, _) = unified_review_repo();
        std::fs::remove_file(
            repo.unified_review_root()
                .join(".dev/plans/review.claims.md"),
        )
        .unwrap();
        let head = repo.unified_review_commit();
        assert!(repo.unified_review_load("", &head).is_none());
        let complete = review_claims_complete(
            repo.unified_review_root(),
            &repo.unified_review_prompt(),
            "",
        );
        assert_eq!(complete, Ok(()));
    }

    #[test]
    fn unified_review_changed_paths_start_at_the_last_reviewed_round() {
        let (repo, first) = unified_review_repo();
        let claims = repo.unified_review_load("", &first).unwrap();
        assert_eq!(claims.needing, ["C1", "C2", "C3"]);
        let instruction = claims.review_claims_instruction();
        assert!(
            instruction.contains("| C1 |")
                && instruction.contains("| C3 |")
                && instruction.contains(&first),
            "{instruction}"
        );
        let placed = repo.unified_review_place(
            &claims,
            &unified_review_receipt(
                &[
                    ("C1", "PASS", &first),
                    ("C2", "PASS", &first),
                    ("C3", "PASS", &first),
                ],
                "",
            ),
        );
        assert!(
            !placed.contains("| ID | Verdict | Commit |")
                && placed.contains("| ID | Claim | Code | Proof | Verdict | Commit |"),
            "{placed}"
        );
        let rounds = repo.unified_review_rounds();
        assert_eq!(rounds.len(), 1, "{rounds:?}");
        assert_eq!(rounds[0]["head"], first.as_str());
        assert_eq!(rounds[0]["review"]["verdict"], "PASS");

        // A test file changes before a round without a review, and nothing changes after it.
        repo.unified_review_write(
            "crates/core/tests/list.rs",
            &["#[test]\n", "fn", " lists() { }\n"].concat(),
        );
        let second = repo.unified_review_commit();
        let third = repo.unified_review_commit();
        let ledger = super::super::finalize_scope::rounds_ledger_resolve(
            repo.unified_review_root(),
            &repo.unified_review_prompt(),
            None,
        )
        .unwrap()
        .path;
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
        let mut unreviewed = value["rounds"][0].clone();
        unreviewed.as_object_mut().unwrap().remove("review");
        unreviewed["round"] = 2.into();
        unreviewed["head"] = second.clone().into();
        value["rounds"].as_array_mut().unwrap().push(unreviewed);
        std::fs::write(&ledger, value.to_string()).unwrap();
        let claims = repo.unified_review_load(&placed, &third).unwrap();
        assert_eq!(claims.needing, ["C3"]);
        let instruction = claims.review_claims_instruction();
        assert!(
            instruction.contains("| C3 |")
                && !instruction.contains("| C1 |")
                && !instruction.contains("| C2 |")
                && !instruction.contains("PASS |")
                && instruction.contains("other 2 claims row(s)"),
            "{instruction}"
        );
        let replaced = repo.unified_review_place(
            &claims,
            &unified_review_receipt(&[("C3", "PASS", &third)], ""),
        );
        assert!(
            replaced.contains(&format!("| PASS | {first} |"))
                && replaced.contains(&format!("| PASS | {third} |")),
            "{replaced}"
        );

        // A changed code file and a changed unit test file select their rows.
        repo.unified_review_write("crates/core/src/pipe.rs", "// changed\n");
        repo.unified_review_write(
            "crates/core/src/count.rs",
            &["#[test]\n", "fn", " counts() { }\n"].concat(),
        );
        let fourth = repo.unified_review_commit();
        assert_eq!(
            unified_review_needing(repo.unified_review_load(&replaced, &fourth)),
            ["C1", "C2"]
        );
        let in_process = replaced.replace(
            "Review Independence: full",
            "Review Independence: DEGRADED_SAME_RUNTIME",
        );
        let claims = repo.unified_review_load(&in_process, &fourth).unwrap();
        assert_eq!(claims.needing, ["C1", "C2", "C3"]);
        let whole = claims.review_claims_in_process();
        assert!(
            whole.contains("| ID | Claim | Code | Proof | Verdict | Commit |")
                && whole.contains("Nothing is carried forward"),
            "{whole}"
        );
    }

    #[test]
    fn unified_review_a_row_whose_code_names_no_file_is_compared_again() {
        let (repo, _) = unified_review_repo();
        let table = std::fs::read_to_string(
            repo.unified_review_root()
                .join(".dev/plans/review.claims.md"),
        )
        .unwrap()
        .replace("| crates/core/src/report.rs |", "| the report list |");
        repo.unified_review_write(".dev/plans/review.claims.md", &table);
        let first = repo.unified_review_commit();
        let claims = repo.unified_review_load("", &first).unwrap();
        let placed = repo.unified_review_place(
            &claims,
            &unified_review_receipt(
                &[
                    ("C1", "PASS", &first),
                    ("C2", "PASS", &first),
                    ("C3", "PASS", &first),
                ],
                "",
            ),
        );
        let later = repo.unified_review_commit();
        assert_eq!(
            unified_review_needing(repo.unified_review_load(&placed, &later)),
            ["C3"]
        );
    }

    #[test]
    fn unified_review_a_failed_row_stays_in_the_spec_and_in_the_ledger() {
        let (repo, first) = unified_review_repo();
        let claims = repo.unified_review_load("", &first).unwrap();
        let placed = repo.unified_review_place(
            &claims,
            &unified_review_receipt(
                &[
                    ("C1", "PASS", &first),
                    ("C2", "FAIL", &first),
                    ("C3", "PASS", &first),
                ],
                "",
            ),
        );
        assert!(!review_approves_landing(&placed), "{placed}");
        let rounds = repo.unified_review_rounds();
        assert_eq!(
            rounds[0]["review"],
            serde_json::json!({"verdict":"REVISE","unresolved":["C2"],"head":first})
        );
        let second = repo.unified_review_commit();
        let claims = repo.unified_review_load(&placed, &second).unwrap();
        assert_eq!(claims.needing, ["C2"]);
        // A passing table does not approve a blocking finding.
        let blocked = repo.unified_review_place(
            &claims,
            &unified_review_receipt(
                &[("C2", "PASS", &second)],
                "- FINDING-001 (HIGH, blocking: yes): broken.",
            ),
        );
        assert!(!review_approves_landing(&blocked), "{blocked}");
        let rounds = repo.unified_review_rounds();
        assert_eq!(rounds.len(), 2, "{rounds:?}");
        assert_eq!(
            rounds[1]["review"],
            serde_json::json!({"verdict":"REVISE","unresolved":[],"head":second})
        );
        // The phrases that a claim quotes are no finding.
        let approved = blocked.replace("blocking: yes): broken", "blocking: no): fixed");
        assert!(review_approves_landing(&approved), "{approved}");
    }

    #[test]
    fn unified_review_a_missing_or_wrong_row_is_a_format_error() {
        let (repo, head) = unified_review_repo();
        let claims = repo.unified_review_load("", &head).unwrap();
        let full = [
            ("C1", "PASS", head.as_str()),
            ("C2", "PASS", head.as_str()),
            ("C3", "PASS", head.as_str()),
        ];
        let with = |row: usize, value: (&'static str, &'static str, &str)| {
            let mut rows: Vec<(&str, &str, &str)> = full.to_vec();
            rows[row] = value;
            unified_review_receipt(&rows, "")
        };
        let twice = unified_review_receipt(&full, "| ID | Verdict | Commit |");
        let written =
            unified_review_receipt(&full, "| ID | Claim | Code | Proof | Verdict | Commit |");
        for (receipt, expected) in [
            (unified_review_receipt(&full[..2], ""), "verdict for C3"),
            (unified_review_receipt(&[], ""), "verdict for C1, C2, C3"),
            (with(1, ("C2", "N/A", &head)), "not PASS or FAIL"),
            (with(1, ("C2", "pass", &head)), "not PASS or FAIL"),
            (with(2, ("C3", "PASS", "abc")), "not the reviewed HEAD"),
            (with(2, ("C9", "PASS", &head)), "not asked for"),
            (with(2, ("C1", "PASS", &head)), "two claims verdicts"),
            (twice, "more than one claims verdict table"),
            (written, "only gal writes"),
        ] {
            let error = claims.review_claims_payload(&receipt).unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        }
        assert!(repo.unified_review_rounds().is_empty());
    }

    #[test]
    fn unified_review_a_merge_step_keeps_the_comparison_start_at_the_reviewed_head() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (repo, first) = unified_review_repo();
        let claims = repo.unified_review_load("", &first).unwrap();
        let placed = repo.unified_review_place(
            &claims,
            &unified_review_receipt(
                &[
                    ("C1", "PASS", &first),
                    ("C2", "PASS", &first),
                    ("C3", "PASS", &first),
                ],
                "",
            ),
        );
        // The integration branch brings in a change of the file that C2 cites.
        repo.unified_review_write("crates/core/src/pipe.rs", "// merged\n");
        let merged = repo.unified_review_commit();
        let (root, prompt) = (repo.unified_review_root(), repo.unified_review_prompt());
        let planned =
            super::super::finalize_scope::merge_tests(root, &prompt, "", &first, &first, &merged)
                .unwrap();
        let rows = super::super::finalize_scope::run_planned_tests(root, &prompt, planned);
        assert!(
            rows.iter().all(|row| row.state == CheckState::Pass),
            "{rows:?}"
        );
        let rounds = repo.unified_review_rounds();
        assert_eq!(rounds.len(), 1, "{rounds:?}");
        assert_eq!(rounds[0]["head"], merged.as_str());
        assert_eq!(rounds[0]["review"]["head"], first.as_str());
        assert_eq!(
            unified_review_needing(repo.unified_review_load(&placed, &merged)),
            ["C2"]
        );
        // A record without a reviewed HEAD compares every row.
        let ledger = super::super::finalize_scope::rounds_ledger_resolve(root, &prompt, None)
            .unwrap()
            .path;
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
        value["rounds"][0]["review"]
            .as_object_mut()
            .unwrap()
            .remove("head");
        std::fs::write(&ledger, value.to_string()).unwrap();
        assert_eq!(
            unified_review_needing(repo.unified_review_load(&placed, &merged)),
            ["C1", "C2", "C3"]
        );
    }

    #[test]
    fn review_claims_load_starts_at_the_own_member_review() {
        let _guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (repo, first) = unified_review_repo();
        // A feature branch with two plans, which share one ledger.
        repo.unified_review_git(&["branch", "-m", "main"]);
        repo.unified_review_git(&["checkout", "-q", "-b", "feature"]);
        let prompt = format!(
            "## Tasks\n\n- [x] {} \u{2014} done. *({first})*\n\n## Review Results\n",
            tid(1)
        );
        repo.unified_review_write(UNIFIED_REVIEW_PROMPT, &prompt);
        repo.unified_review_write(".dev/plans/other.prompt.md", &prompt);
        let head = repo.unified_review_commit();
        let claims = repo.unified_review_load("", &head).unwrap();
        let plans = vec!["other".to_owned(), "review".to_owned()];
        assert_eq!(claims.plans.as_deref(), Some(plans.as_slice()));
        let placed = repo.unified_review_place(
            &claims,
            &unified_review_receipt(
                &[
                    ("C1", "PASS", &head),
                    ("C2", "PASS", &head),
                    ("C3", "PASS", &head),
                ],
                "",
            ),
        );
        // The other plan is reviewed at a later commit, which changes the file that C2 cites.
        repo.unified_review_write("crates/core/src/pipe.rs", "// changed\n");
        let second = repo.unified_review_commit();
        super::super::finalize_scope::record_round_review(
            &claims.ledger,
            Some(&plans),
            "other",
            &second,
            "PASS",
            &[],
            || Ok(true),
        )
        .unwrap();
        let rounds = repo.unified_review_rounds();
        assert_eq!(rounds[0]["reviews"]["review"]["head"], head.as_str());
        assert_eq!(rounds[1]["reviews"]["other"]["head"], second.as_str());
        assert!(rounds[0].get("review").is_none(), "{rounds:?}");
        // The comparison starts at the own review, so the change since then is found.
        assert_eq!(
            unified_review_needing(repo.unified_review_load(&placed, &second)),
            ["C2"]
        );
    }

    #[test]
    fn unified_review_a_full_ledger_refuses_the_review_before_placement() {
        let (repo, head) = unified_review_repo();
        let claims = repo.unified_review_load("", &head).unwrap();
        for round in ["one", "two", "three"] {
            super::super::finalize_scope::record_round_review(
                &claims.ledger,
                None,
                "plan",
                round,
                "PASS",
                &[],
                || Ok(true),
            )
            .unwrap();
        }
        let receipt = unified_review_receipt(
            &[
                ("C1", "PASS", &head),
                ("C2", "PASS", &head),
                ("C3", "PASS", &head),
            ],
            "",
        );
        let error = claims.review_claims_payload(&receipt).unwrap_err();
        assert!(error.contains("cannot open another one"), "{error}");
    }

    #[test]
    fn unified_review_the_shape_check_needs_every_claims_row() {
        let tmp = TempDir::new().unwrap();
        write_resolvable_fn(&tmp, "probe_one_behavior");
        let table = "| ID | Document | Claim | Code | Proof |\n| --- | --- | --- | --- | --- |\n\
             | C1 | README.md:1-1 | One. | a.rs | rationale: r |\n\
             | C2 | README.md:2-2 | Two. | b.rs | rationale: r |\n";
        let header = "| ID | Claim | Code | Proof | Verdict | Commit |\n| --- | --- | --- | --- | --- | --- |\n";
        let one = "| C1 | One. | a.rs | rationale: r | PASS | abc |\n";
        let two = "| C2 | Two. | b.rs | rationale: r | FAIL | abc |\n";
        let empty = "| C2 | Two. | b.rs | rationale: r |  |  |\n";
        std::fs::create_dir_all(tmp.path().join(".dev/plans")).unwrap();
        std::fs::write(tmp.path().join(".dev/plans/demo.claims.md"), table).unwrap();
        for rows in [
            String::new(),
            format!("{header}{one}"),
            format!("{header}{one}{empty}"),
        ] {
            let body = format!("{VALID_REVIEW_BODY}\n{rows}");
            let prompt = write_prompt_with_review(&tmp, &body);
            let out = check_finalize_review_shape(&prompt, tmp.path());
            assert_eq!(out.state, CheckState::Fail, "{rows}");
            assert!(out.summary.contains("no verdict for"), "{}", out.summary);
        }
        let body = format!("{VALID_REVIEW_BODY}\n{header}{one}{two}");
        let prompt = write_prompt_with_review(&tmp, &body);
        let out = check_finalize_review_shape(&prompt, tmp.path());
        assert_eq!(out.state, CheckState::Pass, "{}", out.summary);
    }
}
