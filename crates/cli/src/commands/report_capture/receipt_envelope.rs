use super::super::pipeline_execution::binding_path_text;
use super::*;
use pipeline::coordinator::{ContinuationProfile, CoordinatorState};
use pipeline::receipt::{parse_receipt_envelope, ReceiptEnvelope};
use pipeline::support::worktree_root::resolve_worktree_root;
use sha2::{Digest, Sha256};

/// The envelope of a receipt that the running executable writes now. A coordinator scope whose
/// coordinator was removed refuses a success handoff that a newer generation verified.
pub(crate) fn receipt_envelope(
    scope: Option<&str>,
    plan_path: Option<&Path>,
) -> Result<ReceiptEnvelope, String> {
    receipt_envelope_by(scope, plan_path, Rebind::Refuse)
}

/// [`receipt_envelope`] for a finalize receipt. It accepts a verified rebind to a newer private
/// generation and records it in the envelope.
pub(crate) fn receipt_envelope_for_finalize(
    scope: Option<&str>,
    plan_path: Option<&Path>,
) -> Result<ReceiptEnvelope, String> {
    receipt_envelope_by(scope, plan_path, Rebind::Accept)
}

fn receipt_envelope_by(
    scope: Option<&str>,
    _plan_path: Option<&Path>,
    policy: Rebind,
) -> Result<ReceiptEnvelope, String> {
    let worktree =
        pipeline::support::worktree_root::current_worktree_root().map_err(|e| e.to_string())?;
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let roots = vec![
        worktree.clone(),
        executable
            .parent()
            .ok_or("executable has no parent")?
            .to_path_buf(),
    ];
    let identity = crate::commands::pipeline_execution::identify(&worktree, &executable, &roots)
        .map_err(|e| e.to_string())?;
    let executable_path =
        crate::commands::pipeline_execution::binding_path_text(&identity.executable);
    let worktree_root = crate::commands::pipeline_execution::binding_path_text(&identity.worktree);
    let executable_sha256 = format!(
        "{:x}",
        sha2::Sha256::digest(std::fs::read(&identity.executable).map_err(|e| e.to_string())?)
    );
    let (binding_scope, plan_scope, coordinator_path, success_handoff, rebind) =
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
                    let handoff = archived_handoff_by(&path, policy)?.ok_or(unavailable)?;
                    let state = handoff.archived_coordinator().map_err(|e| e.to_string())?;
                    (state, Some(handoff))
                }
            };
            let binding = state
                .execution_binding
                .as_ref()
                .ok_or("coordinator execution binding missing")?;
            // After a verified rebind the coordinator still names the executable that ended the
            // pipeline, and the running one is the newer generation.
            let rebind = handoff.as_ref().and_then(|handoff| handoff.rebind.clone());
            let bound = crate::commands::report_capture::coordinator_executable(
                (executable_path.as_str(), executable_sha256.as_str()),
                rebind.as_ref(),
            );
            if state.plan_scope != declared
                || binding.binding_scope != scope
                || binding.worktree_root != worktree_root
                || (
                    binding.executable_path.as_str(),
                    binding.executable_sha256.as_str(),
                ) != bound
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
                rebind,
            )
        } else {
            ("standalone".into(), None, None, None, None)
        };
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: binding_scope.clone(),
        worktree_root,
        executable_path: executable_path.clone(),
        executable_sha256: executable_sha256.clone(),
    };
    let execution_binding_sha256 = binding.digest().map_err(|e| e.to_string())?;
    if identity.lane == crate::commands::pipeline_execution::ExecutionLane::Source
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
        rebind,
    })
}

/// Verifies the envelope of `text` against `expected`. A removed coordinator refuses a success
/// handoff that a newer generation verified.
pub(crate) fn verify_receipt_envelope(
    text: &str,
    expected: &ReceiptEnvelope,
) -> Result<(), String> {
    verify_receipt_envelope_by(text, expected, Rebind::Refuse)
}

/// [`verify_receipt_envelope`] for a finalize receipt. It accepts a verified rebind to a newer
/// private generation.
pub(crate) fn verify_receipt_envelope_for_finalize(
    text: &str,
    expected: &ReceiptEnvelope,
) -> Result<(), String> {
    verify_receipt_envelope_by(text, expected, Rebind::Accept)
}

pub(super) fn verify_receipt_envelope_by(
    text: &str,
    expected: &ReceiptEnvelope,
    policy: Rebind,
) -> Result<(), String> {
    let actual = parse_receipt_envelope(text)?;
    // The verified success handoff of a removed coordinator. Its rebind is set when the running
    // executable is not the one that ended the pipeline.
    let mut handoff: Option<ArchivedHandoff> = None;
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
                let live = pipeline::support::worktree_root::current_worktree_root()
                    .map_err(|e| e.to_string())?
                    .join(".dev/pipeline")
                    .join(scope)
                    .join("coordinator.json");
                let found = archived_handoff_by(&live, policy)?.ok_or(unavailable)?;
                if found.coordinator_path != actual.coordinator_path {
                    return Err("coordinator path differs from the success handoff".into());
                }
                let state = found.archived_coordinator().map_err(|e| e.to_string())?;
                handoff = Some(found);
                state
            }
        };
        let rebind = handoff.as_ref().and_then(|handoff| handoff.rebind.as_ref());
        let binding = state
            .execution_binding
            .as_ref()
            .ok_or("coordinator execution binding missing")?;
        // A receipt written after a rebind names the newer generation, while the coordinator
        // keeps the executable that the rebind started from.
        let receipt_executable = (
            actual.executable_path.as_str(),
            actual.executable_sha256.as_str(),
        );
        let coordinator_executable =
            crate::commands::report_capture::coordinator_executable(receipt_executable, rebind);
        if state.plan_scope != scope
            || actual.plan_scope.as_deref() != Some(scope)
            || binding.binding_scope != actual.binding_scope
            || (
                binding.executable_path.as_str(),
                binding.executable_sha256.as_str(),
            ) != coordinator_executable
        {
            return Err("coordinator execution binding mismatch".into());
        }
    }
    let cwd =
        pipeline::support::worktree_root::current_worktree_root().map_err(|e| e.to_string())?;
    let common = pipeline::support::git_dir::git_common_dir_in(&cwd).ok();
    let bytes = crate::commands::pipeline_execution::read_bound_executable(
        Path::new(&actual.executable_path),
        &actual.executable_sha256,
        common.as_deref(),
    )
    .map_err(|e| format!("receipt executable unavailable: {e}"))?;
    let executable_sha256 = format!("{:x}", sha2::Sha256::digest(bytes));
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let roots = vec![
        cwd.clone(),
        current_exe
            .parent()
            .ok_or("executable has no parent")?
            .to_path_buf(),
    ];
    let identity = crate::commands::pipeline_execution::identify(&cwd, &current_exe, &roots)
        .map_err(|e| e.to_string())?;
    let running = crate::commands::pipeline_execution::binding_path_text(&identity.executable);
    // Under a rebind, the newer generation also verifies a receipt that the executable which
    // ended the pipeline wrote before the rebind. Such a receipt carries no rebind lines, names
    // the rebind's `from` side, and must agree with the run of the same success handoff. The
    // rebind's `to` side must be the running executable by path and SHA-256.
    let rebound = match handoff.as_ref() {
        Some(handoff) if actual.rebind.is_none() => match handoff.rebind.as_ref() {
            Some(rebind)
                if rebind.to_executable_path == running
                    && rebind.to_executable_sha256
                        == format!(
                            "{:x}",
                            sha2::Sha256::digest(
                                std::fs::read(&identity.executable).map_err(|e| e.to_string())?
                            )
                        )
                    && (
                        rebind.from_executable_path.as_str(),
                        rebind.from_executable_sha256.as_str(),
                    ) == (
                        actual.executable_path.as_str(),
                        actual.executable_sha256.as_str(),
                    ) =>
            {
                handoff.check_receipt("", text).map_err(|e| e.to_string())?;
                true
            }
            _ => false,
        },
        _ => false,
    };
    if running != actual.executable_path && !rebound {
        return Err("receipt executable path mismatch".into());
    }
    let binding = pipeline::coordinator::ExecutionBinding {
        version: pipeline::coordinator::ExecutionBinding::VERSION,
        binding_scope: actual.binding_scope.clone(),
        worktree_root: crate::commands::pipeline_execution::binding_path_text(&identity.worktree),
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
    if rebound {
        expected.executable_path = actual.executable_path.clone();
        expected.executable_sha256 = actual.executable_sha256.clone();
        expected.execution_binding_sha256 = digest;
        expected.rebind = None;
    }
    if actual == expected {
        Ok(())
    } else {
        Err("receipt execution identity mismatch".to_string())
    }
}

/// Resolve the runtime receipt identity shared by pipeline evidence commands.
/// A coordinator becomes authoritative only when it carries activation evidence.
pub(crate) fn runtime_receipt_identity(prompt: &Path, repo: &Path) -> Result<String, String> {
    let scope = prompt
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".prompt.md"))
        .ok_or("invalid prompt scope")?;
    let repo = resolve_worktree_root(repo);
    let coordinator = repo
        .join(".dev/pipeline")
        .join(scope)
        .join("coordinator.json");
    let state = match read_scope_file_classified(&coordinator) {
        Ok(bytes) => bytes,
        Err(ScopeFileError::Superseded(_)) => None,
        Err(ScopeFileError::Other(e)) => {
            return Err(format!("coordinator unreadable: {e}"));
        }
    }
    .map(|bytes| {
        serde_json::from_slice::<CoordinatorState>(&bytes).map_err(|_| "coordinator malformed")
    })
    .transpose()?;
    let guarded = state.as_ref().is_some_and(|state| {
        state
            .activation_digest
            .as_deref()
            .is_some_and(|digest| !digest.trim().is_empty())
    });
    let executable = std::fs::canonicalize(
        std::env::current_exe().map_err(|e| format!("executable unavailable: {e}"))?,
    )
    .map_err(|e| format!("executable path unavailable: {e}"))?;
    let executable_path = binding_path_text(&executable);
    let executable_sha256 = format!(
        "{:x}",
        Sha256::digest(
            std::fs::read(&executable).map_err(|e| format!("executable unreadable: {e}"))?
        )
    );
    let prompt_sha256 = format!(
        "{:x}",
        Sha256::digest(std::fs::read(prompt).map_err(|e| format!("prompt unreadable: {e}"))?)
    );
    if !guarded {
        let fields = [
            "standalone",
            executable_path.as_str(),
            executable_sha256.as_str(),
            prompt_sha256.as_str(),
        ];
        let mut input = Vec::new();
        for field in fields {
            input.extend_from_slice(&(field.len() as u64).to_be_bytes());
            input.extend_from_slice(field.as_bytes());
        }
        let digest = format!("{:x}", Sha256::digest(input));
        let envelope = receipt_envelope(Some("standalone"), Some(prompt))?;
        return Ok(format!(
            "binding_scope: standalone\nexecution_digest: {digest}\nexecution_binding_sha256: {}\nprompt_sha256: {prompt_sha256}\nexecutable_path: {executable_path}\nexecutable_sha256: {executable_sha256}\n",
            envelope.execution_binding_sha256
        ));
    }
    let state = state.expect("guarded coordinator state");
    if state.profile != ContinuationProfile::CodexStopV1 {
        return Err("coordinator is not guarded".into());
    }
    let binding = state
        .execution_binding
        .as_ref()
        .ok_or("coordinator binding missing")?;
    let root = std::fs::canonicalize(&repo).map_err(|e| e.to_string())?;
    if binding.binding_scope != format!("coordinator:{scope}")
        || binding.worktree_root != binding_path_text(&root)
        || binding.executable_path != executable_path
        || binding.executable_sha256 != executable_sha256
    {
        return Err("coordinator execution identity mismatch".into());
    }
    let digest = binding.digest().map_err(|e| e.to_string())?;
    let (coordinator, citation) = match std::fs::canonicalize(&coordinator) {
        Ok(path) => (path.to_string_lossy().replace('\\', "/"), String::new()),
        Err(error) => {
            let handoff = crate::commands::report_capture::archived_handoff_for(&coordinator)?
                .ok_or_else(|| error.to_string())?;
            let citation = format!("success_handoff_sha256: {}\n", handoff.sha256);
            let path = handoff
                .coordinator_path
                .ok_or("the success handoff names no coordinator path")?;
            (path, citation)
        }
    };
    Ok(format!(
        "binding_scope: coordinator:{scope}\nplan_scope: {scope}\ncoordinator_path: {}\nexecution_digest: {digest}\nexecution_binding_sha256: {digest}\nprompt_sha256: {prompt_sha256}\nexecutable_path: {executable_path}\nexecutable_sha256: {executable_sha256}\n{citation}",
        coordinator
    ))
}
