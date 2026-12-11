use super::*;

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
pub(super) fn agent_contract_source_rel(phase: &str) -> PathBuf {
    let rel = pipeline::task_spec::agent_contract_rel(phase);
    let contract_file = Path::new(rel)
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(rel));
    Path::new("agents").join(contract_file)
}

/// The canonical finalize command body inside a source root. It is the command
/// template, never an agent contract, so a missing file never falls back to one.
pub(super) const FINALIZE_COMMAND_REL: &str = "commands/gal-finalize/SKILL.template.md";

/// Tier selection + read for one file at `rel` under the winning source root. This
/// is the shared core of [`resolve_contract_from_candidates`] and the finalize
/// command lookup, so both keep the same precedence and fail-loud corruption rules.
pub(super) fn resolve_source_file_from_candidates(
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

pub(super) fn resolve_authoritative_source_file(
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

/// A `.dev/research/<slug>.md` dispatch source (RawSpec-classified — see
/// `resolve_pipeline_input`) still needs the same plan-scoped receipt/executor-log
/// directory as a `.dev/plans/` Prompt/SourcePlan input, keyed off `<slug>` via the
/// existing `plan_slug_from_path` + `sanitize_plan_slug` derivation. Detected
/// separately from `resolve_pipeline_input` because RawSpec must keep dispatching the
/// file's raw bytes as-is (unlike Prompt/SourcePlan, which materialize a spec) — only
/// the scope-source path threaded through changes.
pub(super) fn research_scope_source(path: &Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/");
    s.contains(".dev/research/") && s.ends_with(".md")
}

pub(super) fn validate_fix_mode(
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
pub(super) fn validate_pipeline_phase(phase: &str) -> Result<(), String> {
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
pub(super) const FINALIZE_REVIEW_PHASE: &str = "finalize-review";

/// True when the raw argv selects the finalize-review phase. Used before argument
/// parsing so the guarded task-driver entry can be refused for this phase.
pub(super) fn requests_finalize_review(args: &[String]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--phase" && pair[1].eq_ignore_ascii_case(FINALIZE_REVIEW_PHASE))
}
