use super::*;
use test_engine::operation_record::{operation_reusable, operation_sha256};

pub(in crate::commands) fn run_task_regressions(
    workdir: &Path,
    source: &Path,
    task: &str,
    run_id: &str,
    execution_binding: &str,
    driver: Option<&mut RegressionDriver>,
    successor: Option<&RecoverySuccessor>,
) -> Result<(), String> {
    let body = std::fs::read_to_string(source).map_err(|e| e.to_string())?;
    let block =
        pipeline::task_spec::extract_plan_task_goal(&body, task).map_err(|e| e.to_string())?;
    let versioned = pipeline::task_spec::acceptance_mode(&body, task)
        .map_err(|e| e.to_string())?
        .is_some();
    if versioned {
        if successor.is_some() {
            return Err("scope-gap: versioned recovery requires bounded successor binding".into());
        }
        if run_id == "unpinned" || execution_binding == "unpinned" || execution_binding.len() != 64
        {
            return Err(
                "scope-gap: bounded acceptance requires a pinned run and execution binding".into(),
            );
        }
    }
    let acceptance = ::test_engine::cargo_test_commands::task_commands(&block, "Acceptance");
    if !versioned {
        ::test_engine::cargo_test_commands::parse_acceptance(&acceptance)
            .map_err(|error| format!("invalid regression declaration: {error}"))?;
    }
    let sha = body
        .split_once("## Status")
        .and_then(|(_, status)| {
            status.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("Task Final Commit:")
                    .map(str::trim)
            })
        })
        .ok_or("missing Task Final Commit")?;
    let directory = workdir.join(resolve_receipt_path(Some(source), Some(task), "")?);
    if directory.exists() {
        for entry in std::fs::read_dir(&directory).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(&format!("regression-{sha}-")) && name.ends_with(".txt") {
                let record = std::fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
                let terminal = record.lines().any(|line| line == "status: pass")
                    && record.lines().any(|line| line == "exit: 0")
                    || record.lines().any(|line| line == "status: fail")
                        && record.lines().any(|line| {
                            line.strip_prefix("exit: ")
                                .and_then(|code| code.parse::<i32>().ok())
                                .is_some()
                        });
                if !terminal {
                    return Err(format!(
                        "unfinished regression record: {}",
                        entry.path().display()
                    ));
                }
            }
        }
    }
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let scope_root = workdir.join(
        resolve_receipt_path(Some(source), None, "")?
            .components()
            .collect::<PathBuf>(),
    );
    // Read before the engine runs, because this run replaces the pointer.
    let retry = engine_retry_previous(workdir, &directory, source, task, sha);
    let operation = |mode: &str| -> Result<(Vec<String>, serde_json::Value, String), String> {
        let argv: Vec<String> = ["test-run", "--mode", mode, "--task", task]
            .iter()
            .map(|part| part.to_string())
            .collect();
        let binding = bounded_binding(
            workdir,
            source,
            task,
            &body,
            run_id,
            execution_binding,
            sha,
            &argv,
            &serde_json::json!({"acceptance":acceptance}),
        )?;
        let key = operation_key(&binding)?;
        Ok((argv, binding, key))
    };
    let (mode, other_mode) = if retry.is_some() {
        ("failures", "task")
    } else {
        ("task", "failures")
    };
    let mut chosen = operation(mode)?;
    // A run replaces the pointer that decides the mode. So a rerun or a recovery at one commit
    // keeps the operation that is already recorded for that commit, when that operation has a
    // passing attempt to reuse or an unfinished one to recover. An operation whose attempts all
    // failed decides nothing, so the rerun takes the mode that applies now.
    let operations = scope_root.join(task).join("operations");
    if !operations.join(&chosen.2).exists() {
        let other = operation(other_mode)?;
        let recorded = operations.join(&other.2);
        if recorded.exists()
            && !matches!(operation_reusable(&recorded, &other.2, &other.1), Ok(false))
        {
            chosen = other;
        }
    }
    let (logical_argv, binding, key) = chosen;
    let recovery = successor.filter(|identity| identity.operation_key == key);
    if successor.is_some() && recovery.is_none() {
        return Err("recovery operation is not declared".into());
    }
    let mut engine = |stdout: &std::fs::File, stderr: &std::fs::File| -> Result<i32, String> {
        use std::io::Write;
        let (mut stdout, mut stderr) = (stdout, stderr);
        let summary = engine_run_for_phase(workdir, source, task, sha, retry.as_ref())
            .and_then(|path| engine_read_summary(&path));
        match summary {
            Ok(summary) => {
                writeln!(stdout, "TEST_RUN: {}", summary.path.display())
                    .map_err(|e| e.to_string())?;
                for line in &summary.issues {
                    writeln!(stderr, "{line}").map_err(|e| e.to_string())?;
                }
                Ok(i32::from(!summary.issues.is_empty()))
            }
            Err(error) => {
                writeln!(stderr, "{error}").map_err(|e| e.to_string())?;
                Ok(1)
            }
        }
    };
    let run = execute_operation_core(
        &scope_root,
        task,
        binding.clone(),
        workdir,
        &logical_argv,
        None,
        None,
        driver.map(|driver| driver as &mut dyn OperationDriver),
        recovery,
        RegressionLimits::regression_default_limits(),
        Some(&mut engine),
    )?;
    let summary =
        engine_attempt_record_path(&run.attempt_dir).and_then(|path| engine_read_summary(&path));
    let summary = match summary {
        Ok(summary) => summary,
        Err(error) => {
            let detail =
                std::fs::read_to_string(run.attempt_dir.join("stderr.out")).unwrap_or_default();
            return Err(format!(
                "regression did not succeed: {error}: {}; stderr={}",
                run.outcome_text,
                detail.trim()
            ));
        }
    };
    if summary.head != sha {
        return Err(format!(
            "regression refused: test-run record head {} differs from Task Final Commit {sha}
TEST_RUN: {}",
            summary.head,
            summary.path.display()
        ));
    }
    engine_write_pointers(workdir, source, task, &summary)?;
    if !run.succeeded || !summary.issues.is_empty() {
        return Err(format!(
            "regression did not succeed: {} issue(s), each as kind | unit | path | symbol | detail\nTEST_RUN: {}\n{}",
            summary.issues.len(),
            summary.path.display(),
            summary.issues.join("\n")
        ));
    }
    if versioned {
        let result = run.attempt_dir.join("result.json");
        let manifest_binding = serde_json::json!({"version":1,"run_id":run_id,"execution_binding_sha256":execution_binding,
            "task_id":task,"commit":sha,"contract_sha256":operation_sha256(block.as_bytes())});
        let unit = serde_json::json!({"id":key,"result":result,
            "result_sha256":operation_sha256(&std::fs::read(&result).map_err(|e| e.to_string())?),
            "binding":binding});
        let manifest = serde_json::json!({"binding":manifest_binding,"units":[unit]});
        let bytes = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
        let digest = operation_sha256(&bytes);
        let name = format!("bounded-selection-{digest}.json");
        write_regression_reference(&directory, &name, &bytes)?;
        let pointer =
            serde_json::json!({"binding":manifest_binding,"manifest":name,"sha256":digest});
        atomic_prompt_write(
            &directory.join("bounded-selection.current.json"),
            &serde_json::to_vec(&pointer).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        println!("BOUNDED_SELECTION: {}", directory.join(name).display());
    }
    Ok(())
}

pub(super) fn regression_identity(
    workdir: &Path,
    source: &Path,
) -> Result<(String, String), String> {
    match read_preflight_pin(workdir, source) {
        Ok(pin) => Ok(match read_execution_binding(workdir, source)? {
            Some(digest) => (pin.run_id, digest),
            None => ("unpinned".into(), "unpinned".into()),
        }),
        Err(pipeline::preflight_pin::PinError::Missing) => {
            Ok(("unpinned".into(), "unpinned".into()))
        }
        Err(error) => Err(format!("invalid preflight pin: {error:?}")),
    }
}

pub(super) fn read_execution_binding(
    workdir: &Path,
    source: &Path,
) -> Result<Option<String>, String> {
    let path = workdir.join(resolve_receipt_path(
        Some(source),
        None,
        "preflight.receipt.md",
    )?);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut values = text.lines().filter_map(|line| {
        line.strip_prefix("execution_binding_sha256:")
            .map(str::trim)
    });
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some()
        || value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("invalid execution binding".into());
    }
    Ok(Some(value.to_owned()))
}
