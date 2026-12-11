//! Internal, fail-closed document format repair helper.

use super::finalize_check::validate_repair_context;
use super::report_capture::receipt_envelope;
use gal_engine::ExitCode;
use pipeline::format_repair_text::{
    custody_scope_of, declared_supports, derived_payload_candidate, dirty_entries_outside_custody,
    insert_deviation_row, nul_paths, RepairCandidateError,
};
use pipeline::receipt::parse_receipt_envelope;
#[cfg(test)]
use pipeline::repair_catalog::{
    candidate, ensure_protected_records_unchanged, format_disposition_line, protected_projection,
    retry_field_candidate, table_cells, table_shape_candidate, PREFLIGHT_ORDINARY_MODE,
};
use pipeline::repair_catalog::{eligible_candidate, RepairId, RepairSupport, PREFLIGHT_GATE};
use pipeline::repair_catalog::{RepairContext, RepairTarget};
use sha2::{Digest, Sha256};
use std::process::Command;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Bring a linked checkout forward to the primary checkout's captured branch tip
/// before an eligible pipeline entry binds its executable.
pub(crate) fn recover_primary_tip(root: &Path, prompt: &Path) -> Result<bool, String> {
    recover_primary_tip_inner(
        root,
        prompt,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
struct RecoveryTestHooks<'a> {
    after_tip_captured: &'a dyn Fn(&Path, &str),
    abort_failure: Option<&'a str>,
}

fn recover_primary_tip_inner(
    root: &Path,
    prompt: &Path,
    #[cfg(test)] hooks: Option<&RecoveryTestHooks<'_>>,
) -> Result<bool, String> {
    let root = fs::canonicalize(root)
        .map_err(|error| format!("cannot resolve linked worktree: {error}"))?;
    let run = |cwd: &Path, args: &[&str]| -> Result<String, String> {
        let output = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .map_err(|error| format!("cannot run git {}: {error}", args.join(" ")))?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let git_path = |arg: &str| -> Result<PathBuf, String> {
        let value = run(&root, &["rev-parse", arg])?;
        let path = PathBuf::from(value);
        fs::canonicalize(if path.is_absolute() {
            path
        } else {
            root.join(path)
        })
        .map_err(|error| format!("cannot resolve git directory: {error}"))
    };
    if git_path("--absolute-git-dir")? == git_path("--git-common-dir")? {
        return Ok(false);
    }
    let prompt = if prompt.exists() {
        fs::canonicalize(prompt).map_err(|error| format!("cannot resolve entry prompt: {error}"))?
    } else {
        let mut ancestor = prompt;
        let mut suffix = Vec::new();
        while !ancestor.exists() {
            suffix.push(
                ancestor
                    .file_name()
                    .ok_or("entry prompt has no file name")?
                    .to_os_string(),
            );
            ancestor = ancestor
                .parent()
                .ok_or("entry prompt has no existing parent")?;
        }
        let canonical_parent = fs::canonicalize(ancestor)
            .map_err(|error| format!("cannot resolve entry prompt parent: {error}"))?;
        if !canonical_parent.starts_with(&root) {
            return Err("entry prompt parent resolves outside the linked worktree".into());
        }
        suffix
            .into_iter()
            .rev()
            .fold(canonical_parent, |path, part| path.join(part))
    };
    // Entry recovery runs while it holds the scope's operation custody, so the
    // linked checkout's own custody files are excluded from its clean check.
    // The primary checkout keeps the strict check.
    let custody_scope = custody_scope_of(&prompt);
    let status = |cwd: &Path| -> Result<(), String> {
        let output = Command::new("git")
            .current_dir(cwd)
            .args(["status", "--porcelain", "--untracked-files=all"])
            .output()
            .map_err(|error| format!("cannot inspect git worktree: {error}"))?;
        if !output.status.success() {
            return Err("cannot inspect git worktree status".into());
        }
        let scope = if cwd == root.as_path() {
            custody_scope.as_deref()
        } else {
            None
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let dirty = dirty_entries_outside_custody(&text, scope);
        if !dirty.is_empty() {
            return Err(format!("worktree is dirty: {}", dirty.join("\n")));
        }
        Ok(())
    };

    let head = run(&root, &["rev-parse", "HEAD"])?;
    let original_index = run(&root, &["write-tree"])?;
    let common = run(&root, &["rev-parse", "--git-common-dir"])?;
    let common = fs::canonicalize(root.join(common))
        .map_err(|error| format!("cannot resolve common git directory: {error}"))?;
    let primary = common
        .parent()
        .ok_or("common git directory has no checkout parent")?;
    let branch = run(primary, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map_err(|_| "primary checkout is detached or has no branch".to_string())?;
    let ref_name = format!("refs/heads/{branch}");
    let tip = run(primary, &["rev-parse", &ref_name])?;
    #[cfg(test)]
    if let Some(hooks) = hooks {
        (hooks.after_tip_captured)(primary, &ref_name);
    }
    if run(primary, &["rev-parse", &ref_name])? != tip {
        return Err("primary branch tip moved during recovery".into());
    }

    let relative = prompt
        .strip_prefix(&root)
        .map_err(|_| "entry prompt is outside the linked worktree")?;
    if relative.components().any(|part| {
        matches!(
            part,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return Err("entry prompt path is not a safe worktree-relative path".into());
    }
    let prompt_name = relative.to_string_lossy().replace('\\', "/");
    let primary_tracks_prompt = Command::new("git")
        .current_dir(primary)
        .stderr(std::process::Stdio::null())
        .args(["cat-file", "-e"])
        .arg(format!("{tip}:{prompt_name}"))
        .status()
        .map_err(|error| format!("cannot check prompt at primary tip: {error}"))?
        .success();
    let current_tracks_prompt = Command::new("git")
        .current_dir(&root)
        .stderr(std::process::Stdio::null())
        .args(["cat-file", "-e"])
        .arg(format!("{head}:{prompt_name}"))
        .status()
        .map_err(|error| format!("cannot check prompt at linked tip: {error}"))?
        .success();
    // A linked-branch-only prompt remains valid, but does not exempt the
    // checkout from merging an advanced primary tip.
    if !primary_tracks_prompt && !current_tracks_prompt {
        return Err("prompt is absent from both the primary tip and linked HEAD".into());
    }
    if head == tip {
        return Ok(false);
    }
    let is_ancestor = |ancestor: &str, descendant: &str| -> Result<bool, String> {
        let output = Command::new("git")
            .current_dir(&root)
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .status()
            .map_err(|error| format!("cannot verify primary-tip ancestry: {error}"))?;
        Ok(output.success())
    };
    if is_ancestor(&tip, &head)? {
        return Ok(false);
    }
    if !is_ancestor(&head, &tip)? {
        let common_ancestor = Command::new("git")
            .current_dir(&root)
            .args(["merge-base", &head, &tip])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|error| format!("cannot verify shared history: {error}"))?;
        if !common_ancestor.success() {
            return Err("primary tip and linked HEAD do not share history".into());
        }
    }
    // The primary checkout only has to be clean when its tip is actually
    // merged; an unrelated edit there must not block an entry that needs no merge.
    status(&root)?;
    status(primary)?;
    if run(primary, &["rev-parse", &ref_name])? != tip {
        return Err("primary branch tip moved during recovery".into());
    }
    let merge = Command::new("git")
        .current_dir(&root)
        .args(["merge", "--no-edit", &tip])
        .output()
        .map_err(|error| format!("cannot merge captured primary tip: {error}"))?;
    if !merge.status.success() {
        let conflicts = run(&root, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
        #[cfg(test)]
        let abort_result = if let Some(message) = hooks.and_then(|hooks| hooks.abort_failure) {
            Err(message.to_string())
        } else {
            Command::new("git")
                .current_dir(&root)
                .args(["merge", "--abort"])
                .output()
                .map(|output| output.status.success())
                .map_err(|error| error.to_string())
                .and_then(|success| {
                    success
                        .then_some(())
                        .ok_or_else(|| "git merge --abort failed".into())
                })
        };
        #[cfg(not(test))]
        let abort_result = Command::new("git")
            .current_dir(&root)
            .args(["merge", "--abort"])
            .output()
            .map(|output| output.status.success())
            .map_err(|error| error.to_string())
            .and_then(|success| {
                success
                    .then_some(())
                    .ok_or_else(|| "git merge --abort failed".into())
            });
        let restored = abort_result.is_ok()
            && run(&root, &["rev-parse", "HEAD"]).is_ok_and(|value| value == head)
            && run(&root, &["write-tree"]).is_ok_and(|value| value == original_index)
            && status(&root).is_ok();
        if restored {
            return Err(format!(
                "primary-tip merge conflicted and was aborted; conflicted paths: {}",
                if conflicts.is_empty() {
                    "unknown"
                } else {
                    &conflicts
                }
            ));
        }
        let residual = run(&root, &["status", "--porcelain", "--untracked-files=all"])
            .unwrap_or_else(|_| "status unavailable".into());
        return Err(format!(
            "primary-tip merge failed and restoration is unproven; conflicted paths: {}; residual paths: {}",
            if conflicts.is_empty() {
                "unknown"
            } else {
                &conflicts
            },
            if residual.is_empty() {
                "none"
            } else {
                &residual
            }
        ));
    }
    let merged_head = run(&root, &["rev-parse", "HEAD"])?;
    let ancestry = Command::new("git")
        .current_dir(&root)
        .args(["merge-base", "--is-ancestor", &tip, &merged_head])
        .status()
        .map_err(|error| format!("cannot verify merged ancestry: {error}"))?;
    if !ancestry.success()
        || !run(&root, &["cat-file", "-e", &format!("HEAD:{prompt_name}")]).is_ok()
    {
        return Err("post-merge ancestry or prompt tracking check failed".into());
    }
    status(&root)?;
    Ok(merged_head != head)
}

/// Rerun the failed check's existing pure validator on candidate bytes.
/// Test entry point without a target. A finalize review then requires every
/// declared documentation command.
#[cfg(test)]
fn check_passes(gate: &str, check: &str, bytes: &[u8], repo_root: &Path) -> bool {
    check_passes_at(gate, check, bytes, repo_root, None)
}

/// Run the failed check's own validator on `bytes`. `target` is the
/// repo-relative path the bytes belong to. A finalize review reads the
/// command selection that the full-mode receipt recorded for that target.
fn check_passes_at(
    gate: &str,
    check: &str,
    bytes: &[u8],
    repo_root: &Path,
    target: Option<&str>,
) -> bool {
    match gate {
        "planning" => super::planning_check::repair_check_passes(check, bytes),
        "prompt" => super::prompt_check::repair_check_passes(check, bytes),
        "refining" => super::refining_check::repair_check_passes(check, bytes),
        PREFLIGHT_GATE => super::pipeline_preflight::repair_check_passes(check, bytes),
        "finalize" => super::finalize_check::repair_check_passes(check, bytes, repo_root, target),
        _ => false,
    }
}

/// The static classifier the receipt renderers apply, for tests that probe a gate's nomination.
#[cfg(test)]
pub(crate) fn classify_static_repair<'a>(
    context: &'a RepairContext,
    check: &pipeline::receipt::CheckOutcome,
    repo_root: &Path,
) -> Option<(&'static str, &'a str)> {
    super::finalize_check::classify_repair_with(
        context,
        check,
        repo_root,
        Some(&|check, bytes, target| {
            check_passes_at(&context.gate, check, bytes, repo_root, target)
        }),
    )
}

fn parse_args(
    args: &[String],
) -> Result<(PathBuf, PathBuf, RepairId, String, String, String, u8), String> {
    let mut target = None;
    let mut receipt = None;
    let mut id = None;
    let mut gate = None;
    let mut mode = None;
    let mut attempt = None;
    let mut round = None;
    let mut index = 1;
    while index < args.len() {
        let value = args
            .get(index + 1)
            .ok_or("missing format-repair option value")?;
        let slot = match args[index].as_str() {
            "--target" => &mut target,
            "--receipt" => &mut receipt,
            "--repair-id" => &mut id,
            "--gate" => &mut gate,
            "--mode" => &mut mode,
            "--attempt" => &mut attempt,
            "--round" => &mut round,
            option => return Err(format!("unknown format-repair option '{option}'")),
        };
        if slot.replace(value.clone()).is_some() {
            return Err(format!("duplicate format-repair option '{}'", args[index]));
        }
        index += 2;
    }
    let round = round
        .ok_or("missing --round")?
        .parse::<u8>()
        .map_err(|_| "invalid --round")?;
    Ok((
        target.ok_or("missing --target")?.into(),
        receipt.ok_or("missing --receipt")?.into(),
        RepairId::parse(&id.ok_or("missing --repair-id")?)?,
        gate.ok_or("missing --gate")?,
        mode.ok_or("missing --mode")?,
        attempt.ok_or("missing --attempt")?,
        round,
    ))
}

/// Require the receipt's bound repair context to name exactly this gate,
/// mode, gate attempt and repair round.
fn ensure_receipt_context(
    receipt: &str,
    gate: &str,
    mode: &str,
    attempt: &str,
    round: u8,
) -> Result<(), String> {
    let round_text = round.to_string();
    for (field, expected) in [
        ("gate", gate),
        ("mode", mode),
        ("gate_attempt_id", attempt),
        ("repair_round", round_text.as_str()),
    ] {
        if !receipt
            .lines()
            .any(|line| line == format!("{field}: {expected}"))
        {
            return Err(format!("receipt repair context does not match {field}"));
        }
    }
    Ok(())
}

/// Accept only a nomination the receipt declares for this exact target, then
/// rerun the same eligibility probe the receipt classifier ran on the bytes
/// the receipt bound. Every declared check must pass on the candidate.
fn authorize_nomination(
    receipt: &str,
    id: &RepairId,
    gate: &str,
    mode: &str,
    target: &str,
    original: &[u8],
    repo_root: &Path,
) -> Result<(Vec<&'static RepairSupport>, Vec<u8>), String> {
    if receipt_has_owner_row(receipt) {
        return Err("receipt has an owner row, so the whole repair set is refused".into());
    }
    let declared = declared_supports(receipt, id, gate, mode, target);
    let Some(first) = declared.first() else {
        return Err("receipt does not declare this format repair".into());
    };
    let candidate = eligible_candidate(first, target, original, &|check, bytes, target| {
        check_passes_at(first.gate, check, bytes, repo_root, target)
    })?;
    if !declared.iter().all(|support| {
        check_passes_at(
            support.gate,
            support.check,
            &candidate,
            repo_root,
            Some(target),
        )
    }) {
        return Err("candidate does not pass every declared check validator".into());
    }
    Ok((declared, candidate))
}

/// Whether the receipt declares any `owner` disposition row. One `owner` row
/// refuses every `format` row in the same receipt.
fn receipt_has_owner_row(receipt: &str) -> bool {
    receipt
        .lines()
        .any(|line| line.starts_with("- ") && line.ends_with(": owner (repair_id: none)"))
}

/// The helper's receipt-context and nomination acceptance without the
/// executable envelope or publication, for probes in other gate modules.
#[cfg(test)]
pub(crate) fn helper_accepts(
    receipt: &str,
    repair: &str,
    gate: &str,
    mode: &str,
    attempt: &str,
    target: &str,
    original: &[u8],
    repo_root: &Path,
) -> Result<Vec<u8>, String> {
    ensure_receipt_context(receipt, gate, mode, attempt, 0)?;
    let id = RepairId::parse(repair)?;
    authorize_nomination(receipt, &id, gate, mode, target, original, repo_root)
        .map(|(_, candidate)| candidate)
}

/// The plan scope of a target that resolves to a file in the plans directory of this worktree.
fn verified_plan_scope(root: &Path, target: &Path) -> Option<String> {
    let target = canonical_inside(root, target).ok()?;
    if target.parent() != Some(root.join(".dev/plans").as_path()) {
        return None;
    }
    crate::commands::run_state::plan_input::resolve_scope(&target).ok()
}

fn execute(args: &[String]) -> Result<(), String> {
    let (target, receipt_path, id, gate, mode, attempt, round) = parse_args(args)?;
    let plan_scope = pipeline::support::worktree_root::current_worktree_root()
        .ok()
        .and_then(|root| root.canonicalize().ok())
        .and_then(|root| verified_plan_scope(&root, &target));
    let mut observation = super::report_capture::ReceiptObservation::start(
        "format-repair",
        &receipt_path,
        serde_json::json!({"target":target,"gate":gate,"mode":mode,"attempt":attempt,"round":round}),
        plan_scope.as_deref(),
    );
    let result = (|| {
        let receipt = std::fs::read_to_string(&receipt_path)
            .map_err(|e| format!("cannot read receipt: {e}"))?;
        observation.receipt(&receipt);
        ensure_receipt_context(&receipt, &gate, &mode, &attempt, round)?;
        let envelope = parse_receipt_envelope(&receipt)?;
        let expected = receipt_envelope(
            Some(&envelope.binding_scope),
            envelope.plan_scope.as_deref().map(|_| target.as_path()),
        )?;
        observation.verify(&receipt, &expected)?;
        let root = pipeline::support::worktree_root::current_worktree_root()
            .map_err(|e| e.to_string())?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let target = canonical_inside(&root, &target)?;
        let target_relative = relative_text(&root, &target)?;
        let targets = parse_receipt_targets(&receipt, &root)?;
        let bound = targets
            .iter()
            .find(|(relative, _, _)| relative == &target_relative)
            .ok_or("receipt does not bind the requested target")?;
        let original = bound.2.clone();
        let context = RepairContext {
            gate: gate.clone(),
            mode: mode.clone(),
            attempt_id: attempt.clone(),
            round,
            active_run_id: None,
            targets: targets
                .iter()
                .map(|(path, hash, bytes)| RepairTarget {
                    path: path.clone(),
                    sha256: hash.clone(),
                    raw_bytes: bytes.clone(),
                })
                .collect(),
            factual_inputs: Vec::new(),
        };
        validate_repair_context(&context, &gate, &mode)?;
        let repair_name = id.name();
        let (declared, mut candidate) = authorize_nomination(
            &receipt,
            &id,
            &gate,
            &mode,
            &target_relative,
            &original,
            &root,
        )?;
        let first = declared[0];
        candidate = append_repair_deviation_row(&candidate, repair_name, first.check)?;
        // Every declared check must still pass on the final published bytes.
        if !declared.iter().all(|support| {
            check_passes_at(
                support.gate,
                support.check,
                &candidate,
                &root,
                Some(&target_relative),
            )
        }) {
            return Err("candidate does not pass its existing check validator".into());
        }
        let mut leases = acquire_leases(&root, &targets, &attempt)?;
        let operation = (|| {
            for (relative, expected_hash, expected_bytes) in &targets {
                let path = root.join(relative);
                let actual = std::fs::read(&path).map_err(|e| e.to_string())?;
                let hash = format!("{:x}", sha2::Sha256::digest(&actual));
                if hash != *expected_hash || actual != *expected_bytes {
                    return Err(format!(
                        "target became stale before publication: {relative}"
                    ));
                }
            }
            ensure_clean_target_and_index(&root, &target_relative)?;
            publish_and_commit(
                &root,
                &target,
                &target_relative,
                &original,
                &candidate,
                &gate,
                &leases,
            )
        })();
        let cleanup = release_leases(&mut leases);
        match (operation, cleanup) {
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(error)) => Err(format!(
                "repair committed, but lease release failed: {error}"
            )),
            (Err(error), Err(cleanup)) => Err(format!("{error}; lease cleanup failed: {cleanup}")),
            (Ok(()), Ok(())) => Ok(()),
        }
    })();
    observation.finish(&result);
    result
}

fn canonical_inside(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize repair path: {e}"))?;
    if canonical.strip_prefix(root).is_err() {
        return Err("repair target is outside the worktree".into());
    }
    Ok(canonical)
}

fn relative_text(root: &Path, path: &Path) -> Result<String, String> {
    Ok(path
        .strip_prefix(root)
        .map_err(|_| "repair target is outside the worktree")?
        .to_string_lossy()
        .replace('\\', "/"))
}

fn parse_receipt_targets(
    receipt: &str,
    root: &Path,
) -> Result<Vec<(String, String, Vec<u8>)>, String> {
    let mut targets = Vec::new();
    for line in receipt
        .lines()
        .filter(|line| line.starts_with("repair_target: "))
    {
        let value = line.strip_prefix("repair_target: ").unwrap();
        let (relative, hash) = value
            .split_once(" sha256:")
            .ok_or("malformed repair target binding")?;
        let rel = Path::new(relative);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("repair target path is not canonical and repository-relative".into());
        }
        let path = canonical_inside(root, &root.join(rel))?;
        if relative_text(root, &path)? != relative {
            return Err("repair target path is not canonical".into());
        }
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("cannot read repair target '{relative}': {e}"))?;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != hash {
            return Err(format!("receipt target bytes are stale: {relative}"));
        }
        if targets.iter().any(|(existing, _, _)| existing == relative) {
            return Err("duplicate repair target binding".into());
        }
        targets.push((relative.to_string(), hash.to_string(), bytes));
    }
    if targets.is_empty() {
        return Err("receipt has no repair target bindings".into());
    }
    targets.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(targets)
}

fn acquire_leases(
    root: &Path,
    targets: &[(String, String, Vec<u8>)],
    token: &str,
) -> Result<Vec<dispatch::dispatch::PromptWriterLease>, String> {
    let mut leases = Vec::new();
    for (relative, _, _) in targets {
        let path = root.join(relative);
        match dispatch::dispatch::acquire_prompt_writer_lease(root, &path, None, token) {
            Ok(lease) => leases.push(lease),
            Err(error) => {
                let cleanup = release_leases(&mut leases);
                return Err(match cleanup {
                    Ok(()) => format!("lease conflict for '{relative}': {error}"),
                    Err(cleanup) => format!(
                        "lease conflict for '{relative}': {error}; prior lease cleanup failed: {cleanup}"
                    ),
                });
            }
        }
    }
    Ok(leases)
}

fn release_leases(leases: &mut [dispatch::dispatch::PromptWriterLease]) -> Result<(), String> {
    let mut failures = Vec::new();
    for lease in leases {
        if let Err(error) = lease.release_confirmed() {
            failures.push(error.to_string());
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

fn git(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    crate::commands::support::git::build_git_in(root)
        .arg("--literal-pathspecs")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))
}

/// Recover a prior byte version whose planning hash matches the stored value.
/// The bounded history is deliberately fail-closed when no matching record is
/// reachable or matching commits disagree semantically.

/// Append the deterministic Deviation audit row to a target that carries the
/// canonical `### Deviations` table. A target without that heading has no
/// Deviation surface, so the helper's own commit is its audit record. A
/// present but malformed table refuses the repair.
fn append_repair_deviation_row(
    candidate: &[u8],
    repair_name: &str,
    check: &str,
) -> Result<Vec<u8>, String> {
    let text = std::str::from_utf8(candidate).map_err(|_| "repair target is not UTF-8")?;
    if !text.lines().any(|line| line.trim_end() == "### Deviations") {
        return Ok(candidate.to_vec());
    }
    let step = match pipeline::prompt_status::current_task_value(text) {
        pipeline::prompt_status::CurrentTaskValue::Active(task)
            if pipeline::task_spec::parse_plan_task_bullet(&format!("- [ ] {task}"))
                .is_some_and(|bullet| bullet.id == task) =>
        {
            task
        }
        _ => "—".to_string(),
    };
    let row = format!(
        "| {step} | Formatting-only repair | Applied {repair_name} for {check} | Protected records matched and the {check} validator passed |\n"
    );
    insert_deviation_row(text, &row).map(String::into_bytes)
}

fn ensure_clean_target_and_index(root: &Path, target: &str) -> Result<(), String> {
    ensure_index_clean(root)?;
    let diff = git(root, &["diff", "--quiet", "--", target])?;
    if diff.status.code() == Some(1) {
        return Err(format!("dirty repair target refuses publication: {target}"));
    }
    if !diff.status.success() {
        return Err("cannot verify repair target worktree status".into());
    }
    let untracked = git(
        root,
        &["ls-files", "--others", "--exclude-standard", "--", target],
    )?;
    if !untracked.status.success() {
        return Err("cannot verify repair target tracking status".into());
    }
    if !untracked.stdout.is_empty() {
        return Err(format!(
            "untracked repair target refuses publication: {target}"
        ));
    }
    Ok(())
}

fn ensure_index_clean(root: &Path) -> Result<(), String> {
    let output = git(root, &["diff", "--cached", "--quiet"])?;
    if output.status.success() {
        Ok(())
    } else if output.status.code() == Some(1) {
        Err("preexisting staged entries refuse format repair".into())
    } else {
        Err("cannot verify staged index before repair publication".into())
    }
}

fn publish_and_commit(
    root: &Path,
    target: &Path,
    relative: &str,
    original: &[u8],
    candidate: &[u8],
    gate: &str,
    leases: &[dispatch::dispatch::PromptWriterLease],
) -> Result<(), String> {
    publish_and_commit_with(
        root,
        target,
        relative,
        original,
        candidate,
        gate,
        leases,
        || Ok(()),
    )
}

fn publish_and_commit_with<F>(
    root: &Path,
    target: &Path,
    relative: &str,
    original: &[u8],
    candidate: &[u8],
    gate: &str,
    _leases: &[dispatch::dispatch::PromptWriterLease],
    before_commit: F,
) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    if std::fs::read(target).ok().as_deref() != Some(original) {
        return Err(format!(
            "target became stale immediately before publication: {relative}"
        ));
    }
    if let Err(error) = std::fs::write(target, candidate) {
        let mut residual = Vec::new();
        if std::fs::read(target).ok().as_deref() == Some(candidate) {
            if let Err(restore_error) = std::fs::write(target, original) {
                residual.push(format!("{} ({restore_error})", target.display()));
            }
        } else if std::fs::read(target).ok().as_deref() != Some(original) {
            residual.push(target.display().to_string());
        }
        if residual.is_empty() && std::fs::read(target).ok().as_deref() == Some(original) {
            return Err(format!(
                "cannot publish repair candidate: {error}; original bytes restored"
            ));
        }
        return Err(format!(
            "cannot publish repair candidate: {error}; restoration unverified, residual paths: {}",
            residual.join(", ")
        ));
    }
    let result = (|| {
        ensure_index_clean(root)?;
        let add = git(root, &["add", "--", relative])?;
        if !add.status.success() {
            return Err(format!(
                "git add failed: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            ));
        }
        ensure_exact_paths(root, &[relative], "staged")?;
        ensure_exact_paths(root, &[relative], "staged before commit")?;
        let tree = git(root, &["write-tree"])?;
        if !tree.status.success() {
            return Err(format!(
                "cannot write verified repair tree: {}",
                String::from_utf8_lossy(&tree.stderr).trim()
            ));
        }
        let previous_head = git(root, &["rev-parse", "HEAD"])?;
        if !previous_head.status.success() {
            return Err("cannot record HEAD before repair commit".into());
        }
        let previous_head = String::from_utf8_lossy(&previous_head.stdout)
            .trim()
            .to_string();
        let tree = String::from_utf8_lossy(&tree.stdout).trim().to_string();
        let commit = git(
            root,
            &[
                "commit-tree",
                &tree,
                "-p",
                &previous_head,
                "-m",
                &format!("docs: repair {gate} formatting"),
            ],
        )?;
        if !commit.status.success() {
            return Err(format!(
                "cannot create repair commit object: {}",
                String::from_utf8_lossy(&commit.stderr).trim()
            ));
        }
        let new_commit = String::from_utf8_lossy(&commit.stdout).trim().to_string();
        let committed = git(
            root,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-z",
                &previous_head,
                &new_commit,
            ],
        )?;
        if !committed.status.success() {
            return Err("cannot verify committed repair paths".into());
        }
        let paths = nul_paths(&committed.stdout)?;
        if paths != [relative] {
            return Err(format!(
                "commit object {new_commit} path set differs from declared repair path: {paths:?}"
            ));
        }
        before_commit()?;
        ensure_exact_paths(root, &[relative], "staged before branch update")?;
        let update = git(root, &["update-ref", "HEAD", &new_commit, &previous_head])?;
        if !update.status.success() {
            let observed = git(root, &["rev-parse", "HEAD"])
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
                .unwrap_or_else(|| "unavailable".into());
            return Err(format!(
                "repair branch update refused: previous {previous_head}, repair {new_commit}, observed {observed}; {}",
                String::from_utf8_lossy(&update.stderr).trim()
            ));
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut residual = Vec::new();
        if std::fs::read(target).ok().as_deref() == Some(candidate) {
            if let Err(e) = std::fs::write(target, original) {
                residual.push(format!("{} ({e})", target.display()));
            }
        } else if std::fs::read(target).ok().as_deref() != Some(original) {
            residual.push(target.display().to_string());
        }
        let staged = git(root, &["show", &format!(":{relative}")]);
        match staged {
            Ok(output) if output.status.success() && output.stdout == candidate => {
                let reset = git(root, &["reset", "--", relative]);
                if !matches!(reset, Ok(output) if output.status.success()) {
                    residual.push(format!("index:{relative}"));
                }
            }
            Ok(output) if !output.status.success() => {}
            _ => residual.push(format!("index:{relative}")),
        }
        if std::fs::read(target).ok().as_deref() != Some(original) {
            residual.push(target.display().to_string());
        }
        if residual.is_empty() {
            Err(format!("{error}; original bytes and index restored"))
        } else {
            Err(format!(
                "{error}; restoration unverified, residual paths: {}",
                residual.join(", ")
            ))
        }
    } else {
        Ok(())
    }
}

fn ensure_exact_paths(root: &Path, expected: &[&str], label: &str) -> Result<(), String> {
    let output = git(root, &["diff", "--cached", "--name-only", "-z"])?;
    if !output.status.success() {
        return Err(format!("cannot verify {label} repair paths"));
    }
    let paths = nul_paths(&output.stdout)?;
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    if paths.iter().map(String::as_str).collect::<Vec<_>>() != expected {
        return Err(format!(
            "{label} path set differs from declared repair paths: {paths:?}"
        ));
    }
    Ok(())
}

pub(crate) fn cmd_format_repair(args: &[String]) -> ExitCode {
    match execute(args) {
        Ok(()) => ExitCode::Success,
        Err(error) => {
            eprintln!("gal format-repair: {error}");
            ExitCode::Error
        }
    }
}

/// Invocation-local payload repair budget carried by the pipeline writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepairInvocation {
    pub invocation_id: String,
    pub next_round: u8,
}

impl RepairInvocation {
    pub(crate) fn parse_optional(args: &[String]) -> Result<(Vec<String>, Option<Self>), String> {
        let mut forwarded = Vec::with_capacity(args.len());
        let mut context = None;
        let mut index = 0;
        while index < args.len() {
            if args[index] == "--format-repair-context" {
                if context.is_some() {
                    return Err("duplicate --format-repair-context".into());
                }
                index += 1;
                let raw = args
                    .get(index)
                    .ok_or("--format-repair-context requires JSON")?;
                let value: serde_json::Value = serde_json::from_str(raw)
                    .map_err(|error| format!("invalid format repair context: {error}"))?;
                let object = value
                    .as_object()
                    .ok_or("format repair context must be an object")?;
                if object.len() != 2 {
                    return Err(
                        "format repair context must contain only invocation_id and round".into(),
                    );
                }
                let invocation_id = object
                    .get("invocation_id")
                    .and_then(|v| v.as_str())
                    .filter(|value| !value.is_empty())
                    .ok_or("format repair context requires invocation_id")?;
                let round = object
                    .get("round")
                    .and_then(|v| v.as_u64())
                    .filter(|value| (1..=2).contains(value))
                    .ok_or("format repair context round must be 1 or 2")?;
                context = Some(Self {
                    invocation_id: invocation_id.to_string(),
                    next_round: round as u8,
                });
            } else {
                forwarded.push(args[index].clone());
            }
            index += 1;
        }
        Ok((forwarded, context))
    }

    /// Normalize only a uniquely evidenced derived payload. The caller retains the sealed bytes.
    pub(crate) fn candidate(
        &mut self,
        original: &[u8],
    ) -> Result<(Vec<u8>, Option<String>), RepairCandidateError> {
        let (candidate, repair_id) =
            derived_payload_candidate(original).map_err(RepairCandidateError::Format)?;
        let Some(repair_id) = repair_id else {
            return Ok((original.to_vec(), None));
        };
        if self.next_round > 2 {
            return Err(RepairCandidateError::RoundsExhausted);
        }
        let round = self.next_round;
        self.next_round += 1;
        eprintln!(
            "FORMAT_REPAIR invocation_id={} round={} repair_id={} original_sha256={} derived_sha256={}",
            self.invocation_id,
            round,
            repair_id,
            format!("{:x}", Sha256::digest(original)),
            format!("{:x}", Sha256::digest(&candidate))
        );
        Ok((candidate, Some(repair_id)))
    }
}

#[cfg(test)]
mod tests;
