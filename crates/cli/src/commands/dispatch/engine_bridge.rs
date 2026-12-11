use super::*;

pub(super) const ENGINE_RUN_POINTER: &str = "test-run.current.json";
pub(super) const ENGINE_SLOT_POINTER: &str = "test-slot.current.json";

/// The part of one `gal test-run` record that pipeline TEST needs.
pub(super) struct EngineRunSummary {
    pub(super) path: PathBuf,
    pub(super) head: String,
    /// None when the run skipped the build because every unit was cited.
    build_id: Option<String>,
    slot: Option<u64>,
    units: usize,
    pub(super) issues: Vec<String>,
}

pub(super) fn engine_issue_lines(record: &serde_json::Value) -> Vec<String> {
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

pub(super) fn engine_read_summary(path: &Path) -> Result<EngineRunSummary, String> {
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
pub(super) fn engine_attempt_record_path(attempt_dir: &Path) -> Result<PathBuf, String> {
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
    pub(in crate::commands) static ENGINE_STAND_IN_ISSUES: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The record of an earlier TEST run of a task that a retry runs again, with the commit that the
/// record tested.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct EngineRetry {
    pub(super) previous: PathBuf,
    pub(super) base: String,
}

/// The record that the run pointer in `directory` names, when a retry at `commit` can run in
/// failures mode from it. It is a record of the same task, prompt and contract at an ancestor of
/// `commit`, with every issue tied to a unit that a failures run selects again. A scope
/// gap or an unclassified path names a change that no failed unit stands for, and so does an issue
/// without a unit. Such a record, like a missing or unreadable one, leaves the run in task mode.
pub(super) fn engine_retry_previous(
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
    if crate::commands::test_engine_selection::previous_record_incomplete(workdir, &record) {
        return None;
    }
    let same = record["task"] == task && pointer["head"] == base.as_str() && base != commit;
    let decided = record["issues"].as_array()?.iter().all(|issue| {
        !matches!(
            issue["kind"].as_str(),
            Some("scope-gap" | "unclassified-path")
        ) && issue["unit_id"].is_string()
    });
    if !same || !decided || !engine_retry_contract_unchanged(&record, source, task) {
        return None;
    }
    crate::commands::test_engine_selection::previous_failures(
        workdir,
        &previous,
        Some(&base),
        Some(source),
    )
    .ok()?;
    // The fix diff of a failures run starts at the head of the record. A head that is no ancestor
    // of the commit, such as one that a rewind left behind, would select changes that no longer
    // exist, so only an ancestor serves as the base.
    let ancestor = ::test_engine::run::testrun_git_command(workdir)
        .args(["merge-base", "--is-ancestor", &base, commit])
        .output()
        .is_ok_and(|output| output.status.success());
    ancestor.then_some(EngineRetry { previous, base })
}

/// True when the contract that `record` tested is the contract of `task` in the prompt now. A
/// failures run carries the passes of its record only under the same contract, so a record of
/// another contract leaves the run in task mode. The task digest decides when the record has it,
/// and the prompt digest otherwise. A record with neither digest, or an unreadable prompt, counts
/// as changed.
pub(super) fn engine_retry_contract_unchanged(
    record: &serde_json::Value,
    source: &Path,
    task: &str,
) -> bool {
    let Ok(prompt) = std::fs::read_to_string(source) else {
        return false;
    };
    ::test_engine::contract_match::contract_unchanged(record, &prompt, task)
}

/// Runs the engine for one TEST phase: the stand-in under test builds, the in-process run otherwise.
pub(super) fn engine_run_for_phase(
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
pub(super) fn engine_stand_in_record_run(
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
    let directory = crate::commands::test_engine::run_dir_for(workdir, Some(source), &name);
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
pub(super) fn engine_stand_in_evidence_units(
    workdir: &Path,
    record: &Path,
    commit: &str,
) -> Result<Vec<serde_json::Value>, String> {
    use crate::commands::test_evidence::{
        evidence_environment, evidence_identity, EvidenceInput, SCAN_RULE_VERSION,
    };
    use crate::commands::test_evidence_index::{index_dir, index_write, Origin};

    let tree = crate::commands::test_engine_build::ebuild_git(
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
            record_time: &::test_engine::run::utc_rfc3339(std::time::SystemTime::now()),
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
pub(super) fn engine_in_process_task_run(
    workdir: &Path,
    source: &Path,
    task: &str,
    commit: &str,
    retry: Option<&EngineRetry>,
) -> Result<PathBuf, String> {
    let root =
        pipeline::support::worktree_root::current_worktree_root().map_err(|e| e.to_string())?;
    let same = std::fs::canonicalize(&root)
        .and_then(|root| std::fs::canonicalize(workdir).map(|workdir| root == workdir))
        .unwrap_or(false);
    if !same {
        return Err("gal test-run requires the worktree as the current directory".into());
    }
    let runs = crate::commands::test_engine::run_dir_for(&root, Some(source), "");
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
        let _ = crate::commands::test_engine::testrun_retry_task(&args, task);
    } else {
        let _ = crate::commands::test_engine::cmd_test_run(&args);
    }
    let suffix = format!("-{}", std::process::id());
    names(&runs)
        .into_iter()
        .filter(|name| !before.contains(name) && name.ends_with(&suffix))
        .map(|name| runs.join(name).join("run.json"))
        .find(|path| path.is_file())
        .ok_or_else(|| "gal test-run wrote no run record".to_owned())
}

pub(super) fn engine_write_pointers(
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

/// Whether `task` must still open TESTER under `thin`. A criterion of source `test` on a Test Plan
/// row that covers the task opens TESTER when its Type is not `unit` or `integration`, and so does
/// a Criteria cell that does not parse. Rows with source `orchestrator-check` never open TESTER.
pub(in crate::commands) fn thin_test_exception(prompt_text: &str, task: &str) -> bool {
    pipeline::receipt::test_plan_table::scan_test_plan_rows(prompt_text)
        .iter()
        .filter(|row| {
            pipeline::receipt::test_plan_table::covered_task_ids(&row.covers_cell)
                .iter()
                .any(|covered| covered == task)
        })
        .any(
            |row| match pipeline::receipt::test_plan_table::parse_criteria(row) {
                Err(_) => true,
                Ok(None) => false,
                Ok(Some(declarations)) => {
                    !matches!(row.type_cell.as_str(), "unit" | "integration")
                        && declarations.iter().any(|declaration| {
                            declaration.source_kind == pipeline::report::CriterionSource::Test
                        })
                }
            },
        )
}

/// The `thin` shortcut needs a valid host-subagent preflight pin and the `thin` host mode, both from
/// the preflight receipt under `workdir`. A failed receipt can keep the host mode without a valid
/// pin, so the pin is checked first.
pub(super) fn thin_host_pin(workdir: &Path, source: &Path) -> bool {
    read_preflight_pin(workdir, source)
        .is_ok_and(|pin| pin.dispatch_mode == pipeline::preflight_pin::DispatchMode::HostSubagent)
        && workdir_preflight_receipt(workdir, source)
            .ok()
            .and_then(|receipt| std::fs::read_to_string(receipt).ok())
            .is_some_and(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("host_mode: "))
                    == Some("thin")
            })
}

/// Renders the write-back of the `thin` receipt. The task-level evidence query runs first. The
/// write-back asks again, so its result is compared with the plain placement of the PASS receipt.
pub(super) fn thin_render_writeback(
    workdir: &Path,
    source: &Path,
    prompt: &str,
    task: &str,
    receipt: &str,
) -> Result<Vec<u8>, String> {
    crate::commands::converge_check::consumer_task_evidence(workdir, source, prompt, task)
        .map_err(|reason| {
            format!("thin TEST receipt not written, task-level evidence failed: {reason}")
        })?;
    let written = testback_render_writeback(
        workdir,
        source,
        prompt.as_bytes(),
        receipt.as_bytes(),
        "test",
        task,
        None,
    )?;
    let passing = pipeline::task_spec::render_phase_writeback(
        prompt.as_bytes(),
        receipt.as_bytes(),
        "test",
        task,
    )
    .map_err(|e| e.to_string())?;
    thin_writeback_check(&written, &passing, task)?;
    Ok(written)
}

/// Refuses a `thin` write-back whose TEST receipt of `task` is NotRun, or whose bytes differ from
/// the plain placement of the PASS receipt.
pub(super) fn thin_writeback_check(
    written: &[u8],
    passing: &[u8],
    task: &str,
) -> Result<(), String> {
    let text = std::str::from_utf8(written).map_err(|e| e.to_string())?;
    let not_run = latest_test_receipt(text, task)?.lines().any(|line| {
        pipeline::task_spec::receipt_field(line, "Verdict")
            .is_some_and(|verdict| verdict.eq_ignore_ascii_case("NotRun"))
    });
    if not_run {
        return Err("thin TEST receipt not written, the written receipt would be NotRun".into());
    }
    if written != passing {
        return Err(
            "thin TEST receipt not written, the write-back did not keep the PASS receipt".into(),
        );
    }
    Ok(())
}

/// The PASS receipt that the TEST entry writes for a `thin` task in place of TESTER. A bounded task
/// names the selection pointer and the acceptance evidence of the manifest that the pointer names.
pub(super) fn thin_gal_receipt(
    workdir: &Path,
    source: &Path,
    task: &str,
    bounded: bool,
) -> Result<String, String> {
    let compact = gal_foundation::time::utc_date_compact();
    let date = format!("{}-{}-{}", &compact[..4], &compact[4..6], &compact[6..]);
    let mut receipt = format!(
        "### [{task}] {date}\nVerdict: PASS\nProducer: gal-test-entry\nEvidence: gal-test-entry ran the task regressions at Task Final Commit. No TESTER attempt was opened.\n"
    );
    if !bounded {
        return Ok(receipt);
    }
    let selection =
        resolve_receipt_path(Some(source), Some(task), "bounded-selection.current.json")
            .map_err(|e| e.to_string())
            .and_then(|path| {
                std::fs::read_to_string(workdir.join(path)).map_err(|e| e.to_string())
            })?;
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
    let evidence = serde_json::json!({
        "version": 1,
        "mode": "final-only",
        "selected": selected.clone(),
        "completed": selected,
        "failed": [],
        "results": results,
        "differential": null,
    });
    receipt.push_str(&format!(
        "Bounded Selection: {}\nAcceptance Evidence: {}\n",
        serde_json::to_string(&pointer).map_err(|e| e.to_string())?,
        serde_json::to_string(&evidence).map_err(|e| e.to_string())?,
    ));
    Ok(receipt)
}

/// The entry evidence block for the TESTER spec. It is absent when no engine run exists for the
/// task. A record whose head differs from the Task Final Commit, or that has issues, is refused.
pub(in crate::commands) fn engine_entry_evidence(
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
    let sentence = pipeline::retry_handoff::clean_prompt_prose(&format!(
        "gal test-run finished with no issues; {} unit(s) ran on build {}.",
        summary.units,
        summary.build_id.as_deref().unwrap_or("none")
    ));
    Ok(Some(format!(
        "TEST_RUN: `{}`\n\nSummary: {sentence}\n",
        path.display()
    )))
}
