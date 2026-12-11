use super::*;
use pipeline::repair_catalog::{RepairContext, RepairTarget};

pub(crate) fn bind_receipt(body: String, envelope: &ReceiptEnvelope) -> Result<String, String> {
    let bound = format!("{body}\n{}", render_receipt_envelope(envelope));
    super::super::report_capture::verify_receipt_envelope(&bound, envelope)?;
    Ok(bound)
}

/// [`bind_receipt`] for a finalize receipt, which accepts a verified rebind. Only finalize-check
/// calls it.
pub(crate) fn bind_receipt_for_finalize(
    body: String,
    envelope: &ReceiptEnvelope,
) -> Result<String, String> {
    let bound = format!("{body}\n{}", render_receipt_envelope(envelope));
    super::super::report_capture::verify_receipt_envelope_for_finalize(&bound, envelope)?;
    Ok(bound)
}

pub(super) static REPAIR_ATTEMPT_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) fn new_repair_context(
    gate: &str,
    mode: &str,
    target_path: &Path,
    target_bytes: &[u8],
    active_run_id: Option<&str>,
) -> Result<RepairContext, String> {
    let root =
        pipeline::support::worktree_root::current_worktree_root().map_err(|e| e.to_string())?;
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
    let root =
        pipeline::support::worktree_root::current_worktree_root().map_err(|e| e.to_string())?;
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
    render_repair_dispositions_for_target_with(
        checks,
        gate,
        mode,
        target,
        target_bytes,
        active_run_id,
        None,
    )
}

/// `render_repair_dispositions_for_target` with the failed checks rerun by `validate`. `None` uses
/// the finalize validator. A gate that has no row in the repair catalog never reaches the validator.
pub(crate) fn render_repair_dispositions_for_target_with(
    checks: &[CheckOutcome],
    gate: &str,
    mode: &str,
    target: &Path,
    target_bytes: &[u8],
    active_run_id: Option<&str>,
    validate: Option<CheckValidator<'_>>,
) -> String {
    let mut context = new_repair_context(gate, mode, target, target_bytes, active_run_id).ok();
    if let Some(context) = context.as_mut() {
        context.factual_inputs = checks
            .iter()
            .map(|check| format!("{}={}", check.name, check.state.as_str()))
            .collect();
    }
    render_repair_dispositions_checked(
        checks,
        context.as_ref().map(|ctx| (ctx, gate, mode)),
        validate,
    )
}

#[cfg(test)]
pub(crate) fn render_repair_dispositions_with_context(
    checks: &[CheckOutcome],
    context: Option<(&RepairContext, &str, &str)>,
) -> String {
    render_repair_dispositions_checked(checks, context, None)
}

/// Render fail-closed repair authority alongside a gate's existing outcome rows.
/// A format disposition must be supplied only by the later pure eligibility
/// classifier. This renderer deliberately defaults every failure to owner.
fn render_repair_dispositions_checked(
    checks: &[CheckOutcome],
    context: Option<(&RepairContext, &str, &str)>,
    validate: Option<CheckValidator<'_>>,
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
    let repo_root = pipeline::support::worktree_root::current_worktree_root()
        .ok()
        .and_then(|root| root.canonicalize().ok());
    for check in checks {
        if matches!(&check.state, CheckState::Fail | CheckState::NotRun) {
            let nomination = valid_context
                .zip(repo_root.as_deref())
                .and_then(|(ctx, root)| classify_repair_with(ctx, check, root, validate));
            match nomination {
                Some((id, target)) => out.push_str(&format!(
                    "{}\n",
                    format_disposition_line(&check.name, id, target)
                )),
                None => out.push_str(&format!("- {}: owner (repair_id: none)\n", check.name)),
            }
        }
    }
    out.push_str("\nAdvisory outcomes never trigger repair. Format authority is limited to the static candidate classifier.\n");
    out
}

/// Closed static classifier shared by every receipt producer. It delegates to
/// the catalog table and eligibility probe in `repair_catalog`, which the
/// helper reruns before publication. Unsupported gates and checks, and every
/// target whose probe fails, remain owner-controlled.
pub(crate) fn classify_repair_with<'a>(
    context: &'a RepairContext,
    check: &CheckOutcome,
    repo_root: &Path,
    validate: Option<CheckValidator<'_>>,
) -> Option<(&'static str, &'a str)> {
    if !matches!(check.state, CheckState::Fail | CheckState::NotRun) {
        return None;
    }
    let finalize = |check: &str, bytes: &[u8], target: Option<&str>| {
        repair_check_passes(check, bytes, repo_root, target)
    };
    let validate: CheckValidator<'_> = validate.unwrap_or(&finalize);
    context.targets.iter().find_map(|target| {
        nominate_with(
            &context.gate,
            &context.mode,
            &check.name,
            &target.path,
            &target.raw_bytes,
            validate,
        )
        .map(|id| (id, target.path.as_str()))
    })
}

/// The exit code of a receipt. It is a trait because `Receipt` lives in `pipeline`, which
/// does not know the exit codes of the command line.
pub(crate) trait ReceiptExitCode {
    /// Exit-code contract: any failed or unrun check → `Error`; all other
    /// outcomes, including advisories, → `Success`.
    fn exit_code(&self) -> ExitCode;
}

impl ReceiptExitCode for Receipt {
    fn exit_code(&self) -> ExitCode {
        if self.passed() {
            ExitCode::Success
        } else {
            ExitCode::Error
        }
    }
}
