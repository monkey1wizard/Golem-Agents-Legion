use super::*;

pub(super) fn validate_task_final_commit(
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

    crate::commands::implementation_recovery::guard_verification_commit(
        workdir,
        source,
        &status_body,
        task,
    )?;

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
            && crate::commands::documentation_verification::verified_task(
                workdir,
                source,
                &status_body,
                task,
            )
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
                if crate::commands::boundary_check::allowlist_contains(&files, path) {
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
pub(super) fn audit_drift_require_evidence(
    workdir: &Path,
    source: &Path,
    task: &str,
    head: &str,
) -> Result<(), String> {
    use crate::commands::test_evidence_index::{
        MISS_COVERAGE_UNESTABLISHED, MISS_ENVIRONMENT_CHANGED, MISS_INPUT_CHANGED,
    };
    use crate::commands::test_evidence_query::{
        query_task_evidence, TaskQueryMiss, TaskQueryRequest,
    };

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
        crate::commands::test_evidence::evidence_environment(std::env::vars())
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
pub(super) fn audit_drift_probe_unit(
    request: &crate::commands::test_evidence_query::TaskQueryRequest,
    record: &serde_json::Value,
    unit: &serde_json::Value,
) -> Result<Option<&'static str>, String> {
    use crate::commands::test_evidence_query::{
        query_task_evidence, TaskQueryMiss, TaskQueryRequest,
    };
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
pub(super) fn accept_task_final_commit_drift(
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
    let deviation = pipeline::retry_handoff::clean_prompt_prose(&format!(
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
