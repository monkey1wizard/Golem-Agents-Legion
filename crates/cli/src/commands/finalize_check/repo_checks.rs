use super::*;
use pipeline::working_tree_status::{evaluate_working_tree_status, WorkingTreeStatus};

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

pub(super) fn check_working_tree_clean(repo_root: &Path) -> CheckOutcome {
    let command = "git status --porcelain=v1 --untracked-files=all".to_string();
    evaluate_working_tree_status(read_working_tree_status(repo_root), command)
}

/// naming-gate over the repo tree, run in-process via the gal_engine library.
pub(super) fn check_naming_gate(repo_root: &Path) -> CheckOutcome {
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

pub(super) fn citation_resolves(repo_root: &Path, name: &str) -> bool {
    let crates_dir = repo_root.join("crates");
    grep_exists(&crates_dir, &format!("fn {name}"))
        || grep_exists(&crates_dir, &format!("mod {name}"))
        || rs_file_exists(&crates_dir, name)
        || grep_word_exists(&crates_dir, name)
}

pub(super) fn validate_review_evidence_location(
    repo_root: &Path,
    location: &str,
) -> Result<(), String> {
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

pub(super) fn validate_l4_cell(cell: &str, repo_root: &Path) -> Result<(), String> {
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
pub(super) fn grep_exists(dir: &Path, needle: &str) -> bool {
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
pub(super) fn grep_word_exists(dir: &Path, needle: &str) -> bool {
    grep_word_exists_below(dir, dir, needle)
}

pub(super) fn grep_word_exists_below(root: &Path, dir: &Path, needle: &str) -> bool {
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
            // The finalize_check module is one file plus the files of its own directory.
            if path == root.join("cli/src/commands/finalize_check.rs")
                || path.starts_with(root.join("cli/src/commands/finalize_check"))
            {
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
pub(super) fn rs_file_exists(dir: &Path, stem: &str) -> bool {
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

pub(super) fn has_gal_config_filter(repo_root: &Path, rel_path: &str) -> bool {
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

pub(super) fn analyze_adapter_drift(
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
pub(super) fn check_sync_idempotency(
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
