use super::*;

/// The bounded raw evidence view that the gate writes beside the review receipt.
pub(super) const REVIEW_EVIDENCE_VIEW: &str = "evidence-view.md";

/// Workflow state that the reviewed diff leaves out. The list is closed.
pub(super) fn review_evidence_is_workflow_state(path: &str) -> bool {
    path == ".dev/state.md" || path.starts_with(".dev/plans/") && path.ends_with(".md")
}

/// The diff of each changed file from `base` to `head`, renames shown as two files.
pub(super) fn review_evidence_diff(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<ReviewDiffFile>, String> {
    let git = |format: &[&str]| -> Result<Vec<u8>, String> {
        let output = ::test_engine::run::testrun_git_command(repo)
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

/// The digest that the shared evidence index recorded for one stream of a unit result.
pub(super) fn review_evidence_index_digest(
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
    let folder = crate::commands::test_evidence_index::index_dir(repo)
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
pub(super) fn review_evidence_unit(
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
        .filter(|(owner, _)| ::test_engine::run::testrun_ledger_id_covers(&id, owner))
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
pub(super) fn review_evidence_stages(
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
pub(super) fn review_evidence_rounds(
    repo: &Path,
    prompt: &Path,
) -> Result<(Vec<ReviewEntry>, Vec<String>), String> {
    let rounds = match crate::commands::finalize_scope::rounds_ledger_values(repo, prompt) {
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

pub(super) fn review_evidence_view_discard(repo_root: &Path, prompt: &Path) -> Result<(), String> {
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
    selection: &crate::commands::documentation_verification::FinalizeVerificationSelection,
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
    crate::commands::report_capture::atomic_write(&path, text.as_bytes()).map_err(|error| {
        format!(
            "finalize-review-evidence-invalid: cannot write {}: {error}",
            path.display()
        )
    })?;
    Ok(path)
}

/// The failed gate row of an evidence view that was not written.
pub(super) fn review_evidence_row(error: &str) -> CheckOutcome {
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
/// The full-mode receipt of a run whose worktree is gone, read from the verified worktree-remove
/// archive of that run.
fn archived_full_receipt_text(repo_root: &Path, prompt: &Path) -> Option<String> {
    let scope = crate::commands::run_state::plan_input::resolve_scope(prompt).ok()?;
    let common = pipeline::support::git_dir::git_common_dir_in(repo_root).ok()?;
    // A refusal from the same-root lookup stays a refusal. Only an absent run falls through.
    match crate::commands::report_capture::retired_finalize_run(repo_root, prompt).ok()? {
        Some(run) => crate::commands::report_capture::archived_full_receipt(&common, &run, &scope),
        None => {
            let found = crate::commands::report_capture::retired_worktree_receipt(
                &common, repo_root, &scope,
            )?;
            eprintln!(
                "gal finalize-check: read the selection from run {} through proof {}",
                found.run, found.proof
            );
            Some(found.text)
        }
    }
}

pub(crate) fn recorded_selection_commands(repo_root: &Path, prompt: &Path) -> Option<Vec<String>> {
    let path = default_receipt_path(prompt, HygieneMode::Full).ok()?;
    let path = if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            archived_full_receipt_text(repo_root, prompt)?
        }
        Err(_) => return None,
    };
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
