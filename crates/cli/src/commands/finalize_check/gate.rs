use super::*;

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
pub(super) const FINALIZE_REVIEW_SHAPE_CHECK: &str = "finalize-review-shape";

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
        let test_rows = pipeline::receipt::test_plan_table::scan_test_plan_rows(text);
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
                    let declarations =
                        crate::commands::support::verification_map::verification_declarations(text);
                    !declarations.tasks.is_empty()
                        && declarations.tasks.iter().all(|(_, detail)| {
                            crate::commands::support::verification_map::required_verification_layers(detail)
                                .as_deref()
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
                            pipeline::doc_config::parse_documentation_config(&project)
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
    let value = independence_lines[0]
        .trim_start()
        .trim_start_matches("Review Independence:")
        .trim();
    if independence == ReviewIndependenceRule::Any {
        if value == RETIRED_SAME_RUNTIME_INDEPENDENCE {
            return fail(format!(
                "`Review Independence: {RETIRED_SAME_RUNTIME_INDEPENDENCE}` is retired, re-run the review with `Review Independence: full`"
            ));
        }
    } else {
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

/// Render a `finalize-check` receipt with the exact `mode: full|hygiene-only`
/// line the finalize contract checks at each use site. This wraps the shared
/// `Receipt::render()` rather than adding a `mode` field to `Receipt` itself,
/// since that struct is shared verbatim by six other check subcommands
/// (`boundary-check`, `converge-check`, `planning-check`, `prompt-check`,
/// `refining-check`, `pipeline-preflight`) that have no such concept.
pub(super) fn render_finalize_receipt(receipt: &Receipt, mode: HygieneMode) -> String {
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
pub(super) fn is_canonical_execution_prompt(target_rel: &Path) -> bool {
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
pub(super) fn write_full_gate_receipt(
    repo: &Path,
    parsed: &Args,
    body: &str,
) -> std::io::Result<()> {
    use crate::commands::report_capture::{begin, end, retired_finalize_run, BeginInput};
    use crate::commands::run_state::run_binding::{resolve_run, RunAssociation};
    use pipeline::report::{EvidenceRecord, EvidenceStore};
    use pipeline::usage::{digest_bytes, StoreError};
    use serde_json::json;

    let capture = (|| -> Result<_, String> {
        let common = pipeline::support::git_dir::git_common_dir_in(repo)?;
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
                    plan_scope: crate::commands::run_state::plan_input::resolve_scope(
                        &parsed.target,
                    )
                    .ok(),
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
        return crate::commands::report_capture::write_gate_receipt(
            "finalize",
            "full",
            &parsed.receipt,
            body,
            crate::commands::run_state::plan_input::resolve_scope(&parsed.target)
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
pub(super) fn retired_run_command(args: &[String]) -> ExitCode {
    let target = match args {
        [target, flag] | [flag, target] if flag == "--retired-run" && !target.starts_with("--") => {
            PathBuf::from(target)
        }
        _ => {
            eprintln!("gal finalize-check: --retired-run takes only the plan or prompt path");
            return ExitCode::Usage;
        }
    };
    let found = pipeline::support::worktree_root::current_worktree_root()
        .map_err(|error| error.to_string())
        .and_then(|root| crate::commands::report_capture::retired_finalize_run(&root, &target));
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
    let plan_scope = match crate::commands::run_state::plan_input::resolve_scope(&parsed.target) {
        Ok(scope) => scope,
        Err(error) => {
            eprintln!("gal finalize-check: {error}");
            return ExitCode::Error;
        }
    };
    if let Ok(common) = pipeline::support::git_dir::git_common_dir_in(&repo_root) {
        let run = resolve_receipt_path(Some(&parsed.target), None, "preflight.receipt.md")
            .ok()
            .and_then(|receipt| {
                match crate::commands::run_state::run_binding::resolve_run(
                    &common,
                    &repo_root.join(receipt),
                ) {
                    crate::commands::run_state::run_binding::RunAssociation::Bound(run) => {
                        Some(run)
                    }
                    _ => None,
                }
            });
        if let Err(error) = crate::commands::report_capture::refuse_closed_worktree(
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

    let render_body = |receipt: &Receipt| -> Result<String, String> {
        let envelope = crate::commands::report_capture::receipt_envelope_for_finalize(
            Some(&parsed.scope),
            Some(&parsed.target),
        )
        .map_err(|e| format!("cannot establish execution identity: {e}"))?;
        let rendered = format!(
            "{}{}",
            render_finalize_receipt(receipt, parsed.mode),
            render_repair_dispositions_for_target(
                &receipt.checks,
                "finalize",
                parsed.mode.as_str(),
                &parsed.target,
                &target_bytes,
                None
            )
        );
        bind_receipt_for_finalize(rendered, &envelope)
            .map_err(|e| format!("invalid execution binding: {e}"))
    };

    let mut checks = Vec::new();
    if parsed.mode == HygieneMode::Full {
        let started = Receipt {
            checks: vec![finalize_gate_receipt_started_row(
                &::test_engine::run::utc_rfc3339(SystemTime::now()),
                std::process::id(),
            )],
        };
        let written = render_body(&started).and_then(|body| {
            finalize_gate_receipt_started_write(&parsed.receipt, &body)
                .map_err(|e| format!("cannot write receipt {}: {e}", parsed.receipt.display()))
        });
        if let Err(error) = written {
            eprintln!("gal finalize-check: {error}");
            return ExitCode::Error;
        }
        // A view of an earlier gate never stands for this one.
        if let Err(error) = review_evidence_view_discard(&repo_root, &parsed.target) {
            checks.push(review_evidence_row(&error));
        }
        let mut command_runs = Vec::new();
        match finalize_gate_progress_step("verification-selection", || {
            crate::commands::documentation_verification::select_finalize_planned(
                &repo_root,
                &parsed.target,
                &target_text,
                None,
            )
        }) {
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
                finalize_gate_progress_step("selected-commands", || {
                    if selection.commands.is_empty() && has_test_rows {
                        checks.push(check_naming_gate(&repo_root));
                    } else {
                        checks.append(&mut check_selected_commands_recording(
                            &repo_root,
                            Some(selection.commands.clone()),
                            &mut command_runs,
                        ));
                    }
                });
                let inputs = planned.as_ref().map(|planned| planned.inputs.clone());
                if let Some(planned) = planned {
                    checks.extend(finalize_gate_progress_step("tests", || {
                        crate::commands::finalize_scope::run_planned_tests(
                            &repo_root,
                            &parsed.target,
                            planned,
                        )
                    }));
                }
                let current = finalize_gate_progress_step("verification-reselection", || {
                    std::fs::read_to_string(&parsed.target)
                        .map_err(|error| error.to_string())
                        .and_then(|text| {
                            crate::commands::documentation_verification::select_finalize_planned(
                                &repo_root,
                                &parsed.target,
                                &text,
                                inputs.as_ref(),
                            )
                            .map(|(selection, _)| selection)
                        })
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
            checks.push(finalize_gate_progress_step("sync-idempotency", || {
                check_sync_idempotency(&repo_root, move || {
                    let opts = crate::gal::render::sync_options_from(root.clone(), false)?;
                    crate::gal::render::render_candidates(&opts)
                })
            }));
        }
        checks.push(finalize_gate_progress_step("finalize-mode", || {
            check_finalize_mode(&repo_root)
        }));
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
    if parsed.mode == HygieneMode::Full {
        finalize_gate_receipt_started_withdraw(&repo_root, &parsed.receipt);
    }
    checks.push(check_working_tree_clean(&repo_root));

    let receipt = Receipt { checks };

    let body = match render_body(&receipt) {
        Ok(body) => body,
        Err(error) => {
            eprintln!("gal finalize-check: {error}");
            return ExitCode::Error;
        }
    };
    let write_result = if parsed.mode == HygieneMode::Full {
        write_full_gate_receipt(&repo_root, &parsed, &body)
    } else {
        crate::commands::report_capture::write_gate_receipt(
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
pub(super) fn terminal_archive_command(args: &[String]) -> ExitCode {
    use crate::commands::report_capture::{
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
        .unwrap_or_else(pipeline::support::worktree_root::current_worktree_root)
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

pub(super) fn archive_command(args: &[String]) -> ExitCode {
    use crate::commands::report_capture::{archive_sources, verify_archive, ArchiveRequest};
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
