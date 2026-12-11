use pipeline::task_spec::{
    agent_contract_rel, assemble_plan_task_spec, assemble_plan_task_spec_with_evidence,
    assemble_smoke_task_spec, assemble_task_spec, extract_fix_authority_inputs, extract_plan_slug,
    extract_plan_task_goal, immutable_task_digest, is_writeback_in_scope, parse_plan_task_files,
    render_phase_writeback, task_contract_digest, validate_repo_path, EvidenceBinding,
    TaskSpecInput,
};

// Composed task identifiers exercise the real format without leaving stale plan references.
fn tid(n: u32) -> String {
    format!("T-{:02}", n)
}

#[test]
fn canonical_files_corpus_accepted_plan_forms() {
    let id = tid(1);
    let body = format!("## Tasks\n- [ ] {id} — task\n  - **Files**:\n    - `crates/dispatch/src/stage.rs`\n    - `crates/pipeline/src/report/design.rs`: add design effectiveness and contribution attribution.\n    - `crates/pipeline/src/report/store.rs`：擴充 FrozenInputs 的 scoped 清單、cutoff 與 verify。\n    - `crates/pipeline/src/report/store.rs` — 固定截止點與原 API 委派。\n");
    assert_eq!(
        parse_plan_task_files(&body, &id).unwrap(),
        [
            "crates/dispatch/src/stage.rs",
            "crates/pipeline/src/report/design.rs",
            "crates/pipeline/src/report/store.rs"
        ]
    );
}

#[test]
fn canonical_files_corpus_ideographic_comma_list() {
    let id = tid(1);
    let body = format!("# Plan\nPreamble\n## Tasks\n- [ ] {id} — task\n  - **Files**:\n    ```\n    ignored\n    ```\n    - `docs/architecture.md`、`docs/i18n/zh-Hant/architecture.zh-Hant.md`、`docs/i18n/ja/architecture.ja.md`：同步輸入與原始 store 的責任。\n");
    match parse_plan_task_files(&body, &id) {
        Err(pipeline::PipelineError::Dispatch(message)) => assert_eq!(
            message,
            format!("invalid Files field for {id}, line 9: ideographic comma list")
        ),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn canonical_files_corpus_fullwidth_parenthetical_note() {
    let id = tid(1);
    let body = format!("# Plan\nPreamble\n## Tasks\n- [ ] {id} — task\n  - **Files**:\n    ```\n    ignored\n    ```\n    - `crates/pipeline/src/task_graph.rs`（由本任務新增）\n");
    match parse_plan_task_files(&body, &id) {
        Err(pipeline::PipelineError::Dispatch(message)) => assert_eq!(
            message,
            format!("invalid Files field for {id}, line 9: fullwidth parenthetical note")
        ),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn canonical_files_corpus_nested_task_bullet() {
    let id = tid(2);
    let body = format!("# Plan\nPreamble\n```\nignored\n```\n## Tasks\n- [ ] {id} — task\n  - **Files**: `src/main.rs`\n  ```\n  ignored\n  ```\n    - @FIRST@ 至 @LAST@ 經同一真實 CLI 增加政策、資格、傳輸及來源紀錄。@EXECUTOR@ 再接入 executor-choice。先前的公開指令保留原行為。\n")
        .replace("@FIRST@", &tid(3)).replace("@LAST@", &tid(6)).replace("@EXECUTOR@", &tid(18));
    match parse_plan_task_files(&body, &id) {
        Err(pipeline::PipelineError::Dispatch(message)) => assert_eq!(message, format!("malformed task bullet in ## Tasks for {id}, line 12: nested bullet beginning with T-NN")),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn canonical_files_only_field_subjects_and_path_rules() {
    let id = tid(1);
    let body = "## Tasks\n- [ ] @ID@ — `prose/out.rs`\n  - **Files**:\n    - `src/{one,two}.rs`: see `reference/file.rs:22`\n    - `README.md`\n    - `src/ONE.rs`\n  - **Change**: `change/out.rs`\n  - **Acceptance**: `accept/out.rs`\n  ```\n  - `fence/out.rs`\n  ```\n".replace("@ID@", &id);
    assert_eq!(
        parse_plan_task_files(&body, &id).unwrap(),
        ["src/one.rs", "src/two.rs", "README.md"]
    );
    let inline =
        "## Tasks\n- [ ] @ID@ — task\n  - **Files**: `one.rs`, `two.rs`\n".replace("@ID@", &id);
    assert_eq!(
        parse_plan_task_files(&inline, &id).unwrap(),
        ["one.rs", "two.rs"]
    );
}

#[test]
fn canonical_files_only_accepts_fullwidth_colon_in_chinese_description() {
    let id = tid(1);
    let body = format!("## Tasks\n- [ ] {id} — task\n  - **Files**:\n    - `src/main.rs`：主要程式，參考 `src/other.rs`\n    - `README.md` — 說明文件\n");
    assert_eq!(
        parse_plan_task_files(&body, &id).unwrap(),
        ["src/main.rs", "README.md"]
    );
}

#[test]
fn canonical_files_err_invalid_fields_and_duplicate_tasks() {
    let id = tid(1);
    for field in [
        "  - **Change**: `src/a.rs`\n",
        "  - **Files**:\n",
        "  - **Files**:\n    ```\n    `src/a.rs`\n    ```\n",
        "  - **Files**: `src/a.rs`\n  - **Files**: `src/b.rs`\n",
        "  - **Files** `src/a.rs`\n",
        "  - **Files**: `src/a.rs\n",
        "  - **Files**:\n    - prose `src/a.rs`\n",
        "  - **Files**: `not-a-path`\n",
    ] {
        let body = format!("## Tasks\n- [ ] {id} — task\n{field}");
        assert!(parse_plan_task_files(&body, &id).is_err(), "{field}");
    }
    let duplicate = format!("## Tasks\n- [ ] {id} — one\n  - **Files**: `a.rs`\n- [ ] {id} — two\n  - **Files**: `b.rs`\n");
    assert!(parse_plan_task_files(&duplicate, &id).is_err());
}

#[test]
fn canonical_files_bridge_preserves_rendering_and_evidence() {
    let id = tid(1);
    let clean = format!("## Files to Create or Modify\n- `src/a.rs` — description\n## Tasks\n- [ ] {id} — task\n  - **Files**: `src/a.rs`\n");
    let contaminated = format!("## Files to Create or Modify\n- `src/a.rs` — description\n## Tasks\n- [ ] {id} — task `other/b.rs`\n  - **Files**: `src/a.rs`\n");
    let input = TaskSpecInput {
        task_scope: &id,
        phase: "test",
        prompt_path: "plan.prompt.md",
        prompt_body: &clean,
        generated: "now",
        git_branch: "main",
        git_head: "head",
        convention_hints: None,
        receipt_path: Some("receipt.md"),
        agent_contract_body: None,
        fix_mode: false,
    };
    let evidence = EvidenceBinding::new_with_criteria(
        "attempt".into(),
        "prompt".into(),
        "head".into(),
        0,
        None,
        vec![],
    );
    for phase in ["test", "audit"] {
        for body in [&clean, &contaminated] {
            let input = TaskSpecInput {
                phase,
                prompt_body: body,
                ..input.clone()
            };
            let spec = assemble_plan_task_spec_with_evidence(&input, Some(evidence.clone()))
                .unwrap()
                .markdown;
            assert_eq!(
                allowlist_rows(&spec),
                ["- `src/a.rs` — description"],
                "{spec}"
            );
            assert!(spec.contains("Pipeline Evidence"), "{spec}");
        }
    }
}

/// The bullet rows under the allowlist heading of an assembled spec.
fn allowlist_rows(spec: &str) -> Vec<&str> {
    spec.lines()
        .skip_while(|line| !line.starts_with("## Affected Files"))
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with("- "))
        .collect()
}

#[test]
fn canonical_wrapper_formal_entries_refuse_unusable_files() {
    let id = tid(1);
    for files in ["", "  - **Files**:\n", "  - **Files**: src/a.rs\n"] {
        // A path named only in Change must not stand in for the Files field.
        let body = format!(
            "## Tasks\n- [ ] {id} — task\n{files}  - **Change**: `src/a.rs`\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {id} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair.\n- Next human step: Update.\n"
        );
        let input = TaskSpecInput {
            task_scope: &id,
            phase: "implement",
            prompt_path: "plan.prompt.md",
            prompt_body: &body,
            generated: "now",
            git_branch: "main",
            git_head: "head",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        };
        let expected = parse_plan_task_files(&body, &id).unwrap_err();
        assert_eq!(
            assemble_plan_task_spec(&input).unwrap_err(),
            expected,
            "{files:?}"
        );
        assert_eq!(
            assemble_plan_task_spec_with_evidence(&input, None).unwrap_err(),
            expected,
            "{files:?}"
        );
        assert_eq!(
            extract_fix_authority_inputs(&body, &id, "implement", "contract").unwrap_err(),
            expected,
            "{files:?}"
        );
    }
}

#[test]
fn canonical_wrapper_fix_authority_uses_the_plan_goal_and_bare_paths() {
    let id = tid(1);
    let body = format!(
        "## Tasks\n- [ ] {id} — task\n  - **Files**: `src/a.rs`: see `other/b.rs`\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {id} / IMPLEMENT\n- Status: OPEN\n- Problem: Repair.\n- Next human step: Update.\n"
    );
    let authority = extract_fix_authority_inputs(&body, &id, "implement", "contract").unwrap();
    assert_eq!(authority.affected_files, ["src/a.rs"]);
    assert_eq!(
        authority.task_goal,
        extract_plan_task_goal(&body, &id).unwrap()
    );
}

#[test]
fn smoke_entry_limits_receipt_instructions_and_preserves_boundaries() {
    let body = "## Tasks\n\n- [ ] T-SMOKE — Check dispatch.\n  - `src/example.rs`\n";
    let input = TaskSpecInput {
        task_scope: "T-SMOKE",
        phase: "audit",
        prompt_path: "plan.md",
        prompt_body: body,
        generated: "now",
        git_branch: "main",
        git_head: "head",
        convention_hints: None,
        receipt_path: Some("receipt.md"),
        agent_contract_body: Some("FULL AUDITOR CONTRACT"),
        fix_mode: false,
    };
    let smoke = assemble_smoke_task_spec(&input).unwrap().markdown;
    for expected in [
        "receipt.md",
        "SMOKE_PASS",
        "optionally preceded",
        "### [T-SMOKE] YYYY-MM-DD",
        "src/example.rs",
        "Writing Quality",
        "DO NOT run `git commit`",
    ] {
        assert!(smoke.contains(expected), "missing {expected}");
    }
    for absent in [
        "FULL AUDITOR CONTRACT",
        "Timing",
        "Pipeline Evidence",
        "complete task-scoped Markdown subsection",
        "AUDIT_VERDICT",
    ] {
        assert!(!smoke.contains(absent), "unexpected {absent}");
    }
    let general = assemble_task_spec(&input).unwrap().markdown;
    assert!(general.contains("complete task-scoped Markdown subsection"));
    assert!(general.contains("Timing"));
    assert!(general.contains("FULL AUDITOR CONTRACT"));
    assert!(!general.contains("SMOKE_PASS"));
}

#[test]
fn smoke_entry_rejects_invalid_dispatch_inputs() {
    let invalid_task = task_id(1);
    let input = TaskSpecInput {
        task_scope: "T-SMOKE",
        phase: "audit",
        prompt_path: "plan.md",
        prompt_body: "## Tasks\n\n- [ ] T-SMOKE — Check dispatch.\n",
        generated: "now",
        git_branch: "main",
        git_head: "head",
        convention_hints: None,
        receipt_path: Some("receipt.md"),
        agent_contract_body: None,
        fix_mode: false,
    };
    for invalid in [
        TaskSpecInput {
            task_scope: &invalid_task,
            ..input.clone()
        },
        TaskSpecInput {
            phase: "test",
            ..input.clone()
        },
        TaskSpecInput {
            receipt_path: None,
            ..input.clone()
        },
        TaskSpecInput {
            receipt_path: Some("  "),
            ..input.clone()
        },
        TaskSpecInput {
            fix_mode: true,
            ..input.clone()
        },
        TaskSpecInput {
            prompt_body: "## Tasks\n",
            ..input.clone()
        },
    ] {
        assert!(matches!(
            assemble_smoke_task_spec(&invalid),
            Err(pipeline::PipelineError::Dispatch(_))
        ));
    }
}

#[test]
fn plan_test_spec_designates_independent_public_entry_probe() {
    let task = task_id(1);
    let body = format!(
        "# Plan\n\n## Files to Create or Modify\n\n- `crates/pipeline/src/task_spec.rs`\n\n## Tasks\n\n- [ ] **{task}** — Change is observable via `pipeline::task_spec::assemble_plan_task_spec`.\n  - **Files**: `crates/pipeline/src/task_spec.rs`\n"
    );
    let input = TaskSpecInput {
        task_scope: &task,
        phase: "test",
        prompt_path: ".dev/plans/fix-pipeline-test-phase-runtime.prompt.md",
        prompt_body: &body,
        generated: "now",
        git_branch: "main",
        git_head: "head",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    };
    let test_spec = assemble_plan_task_spec(&input).unwrap().markdown;
    assert!(test_spec.contains(&format!(
        ".dev/pipeline/fix-pipeline-test-phase-runtime/{task}/red-proof/"
    )));
    assert!(test_spec.contains("public symbols declared in this task's `Change`"));
    assert!(test_spec.contains("principle-test-behavior-not-implementation"));
    assert!(test_spec.contains("non-zero test-selection requirement"));

    let implement_spec = assemble_plan_task_spec(&TaskSpecInput {
        phase: "implement",
        ..input
    })
    .unwrap()
    .markdown;
    assert!(!implement_spec.contains("Independent Behavior Probe"));
    assert!(!implement_spec.contains("/red-proof/"));
}

fn task_id(n: u32) -> String {
    format!("T-{n:02}")
}

fn tp_id(n: u32) -> String {
    format!("TP-{n:02}")
}

fn prompt() -> String {
    format!(
        "# Plan\n\n## Files to Create or Modify\n\n- `crates/pipeline/src/task_spec.rs`\n\n## Tasks\n\n- [ ] {} — Update task-spec rendering.\n\n## Test Plan\n\n| ID | Type | Description | Tasks |\n| --- | --- | --- | --- |\n| {} | unit | Render the task spec | {} |\n",
        task_id(1),
        tp_id(1),
        task_id(1)
    )
}

#[test]
fn affected_files_and_task_goal_are_rendered() {
    let body = prompt();
    let spec = assemble_task_spec(&TaskSpecInput {
        task_scope: &task_id(1),
        phase: "implement",
        prompt_path: ".dev/plans/example.prompt.md",
        prompt_body: &body,
        generated: "2026-09-14T00:00:00Z",
        git_branch: "main",
        git_head: "abc123",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    })
    .unwrap();
    assert!(spec.markdown.contains("Update task-spec rendering"));
    assert!(spec.markdown.contains("crates/pipeline/src/task_spec.rs"));
    assert!(!spec.markdown.contains("Test-first:"));
    assert!(!spec.markdown.contains("Pipeline Contract: test-first-v1"));
}

#[test]
fn explicit_agent_contract_is_inlined() {
    let body = prompt();
    let contract = "agent contract body";
    let spec = assemble_task_spec(&TaskSpecInput {
        task_scope: &task_id(1),
        phase: "audit",
        prompt_path: "example.prompt.md",
        prompt_body: &body,
        generated: "now",
        git_branch: "main",
        git_head: "head",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: Some(contract),
        fix_mode: false,
    })
    .unwrap();
    assert_eq!(spec.markdown.matches(contract).count(), 1);
}

#[test]
fn plan_slug_parsing_strips_prompt_suffix() {
    assert_eq!(extract_plan_slug(".dev/plans/fix-foo.prompt.md"), "fix-foo");
    assert_eq!(
        extract_plan_slug("C:/repo/.dev/plans/feat-bar.md"),
        "feat-bar"
    );
}

#[test]
fn repository_path_validation_rejects_non_repo_paths() {
    assert_eq!(
        validate_repo_path("crates/pipeline/src/task_spec.rs").unwrap(),
        "crates/pipeline/src/task_spec.rs"
    );
    assert!(validate_repo_path("/absolute/path.rs").is_err());
    assert!(validate_repo_path("crates/../pipeline/src/task_spec.rs").is_err());
}

#[test]
fn agent_contract_paths_follow_phase_roles() {
    assert!(agent_contract_rel("test").ends_with("golem-tester.agent.md"));
    assert!(agent_contract_rel("audit").ends_with("golem-auditor.agent.md"));
    assert!(agent_contract_rel("investigate").ends_with("golem-researcher.agent.md"));
    assert!(agent_contract_rel("implement").ends_with("golem-implementer.agent.md"));
}

#[test]
fn investigate_stays_out_of_writeback_scope() {
    assert!(!is_writeback_in_scope("investigate"));
}

#[test]
fn metadata_first_test_receipt_is_rejected_without_prompt_mutation() {
    let task = task_id(1);
    let prompt = format!(
        "# Plan\n\n## Test Results\n\nunchanged sentinel\n\n## Status\n\nCurrent Task: {task}\n"
    );
    let original = prompt.clone();
    let receipt = format!(
        "Pipeline Contract: test-first-v1\n### [{task}] 2026-09-23\nVerdict: PASS\nEvidence: focused test\n"
    );

    let error =
        render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task).unwrap_err();
    assert!(error
        .to_string()
        .contains("must start with exactly one task heading"));
    assert_eq!(prompt, original);
}

#[test]
fn heading_first_test_receipt_writes_to_test_results() {
    let task = task_id(1);
    let prompt = format!("# Plan\n\n## Test Results\n\n## Status\n\nCurrent Task: {task}\n");
    let receipt = format!("### [{task}] 2026-09-23\nVerdict: PASS\nEvidence: focused test\n");

    let rendered =
        render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task).unwrap();
    let rendered = String::from_utf8(rendered).unwrap();
    let test_results = rendered.find("## Test Results").unwrap();
    let receipt_position = rendered.find(&format!("### [{task}] 2026-09-23")).unwrap();
    let status = rendered.find("## Status").unwrap();
    assert!(test_results < receipt_position && receipt_position < status);
    assert!(rendered.contains("Verdict: PASS\nEvidence: focused test"));
}

#[test]
fn final_only_contract_omits_probe_and_rejects_missing_mode() {
    use pipeline::task_spec::{acceptance_mode, AcceptanceMode};
    let task = task_id(1);
    let body = format!("# Plan\n\n## Tasks\n- [ ] {task} — validate final behavior.\n  - **Files**: `src/a.rs`\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n");
    let input = TaskSpecInput {
        task_scope: &task,
        phase: "test",
        prompt_path: ".dev/plans/example.prompt.md",
        prompt_body: &body,
        generated: "now",
        git_branch: "main",
        git_head: "head",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    };
    assert_eq!(
        acceptance_mode(&body, &task).unwrap(),
        Some(AcceptanceMode::FinalOnly)
    );
    let spec = assemble_plan_task_spec(&input).unwrap().markdown;
    assert!(!spec.contains("Independent Behavior Probe"));
    assert!(!spec.contains("/red-proof/"));
    assert!(spec.contains("Reuse applicable immutable execution results"));
    for contract in [
        r#"{"version":1}"#,
        r#"{"version":2,"mode":"final-only"}"#,
        r#"{"version":1,"mode":"unknown"}"#,
    ] {
        let invalid = body.replace(r#"{"version":1,"mode":"final-only"}"#, contract);
        assert!(acceptance_mode(&invalid, &task).is_err());
    }
}

#[test]
fn versioned_writeback_requires_exact_nonzero_completion_and_matching_mode() {
    let task = task_id(1);
    let prompt = format!("# Plan\n\n## Tasks\n- [ ] {task} — final validation.\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n\n## Test Results\n\n## Status\n");
    let evidence = serde_json::json!({"version":1,"mode":"final-only","selected":["case"],"completed":["case"],"failed":[],"results":["operations/key/attempt/result.json"],"differential":null});
    let receipt = |value: &serde_json::Value| {
        format!("### [{task}] 2026-11-18\nVerdict: PASS\nEvidence: immutable operation output\nAcceptance Evidence: {value}\n")
    };
    render_phase_writeback(
        prompt.as_bytes(),
        receipt(&evidence).as_bytes(),
        "test",
        &task,
    )
    .unwrap();
    for field in ["selected", "completed", "results"] {
        let mut bad = evidence.clone();
        bad[field] = serde_json::json!([]);
        assert!(
            render_phase_writeback(prompt.as_bytes(), receipt(&bad).as_bytes(), "test", &task)
                .is_err()
        );
    }
    let mut bad = evidence.clone();
    bad["mode"] = "differential".into();
    assert!(
        render_phase_writeback(prompt.as_bytes(), receipt(&bad).as_bytes(), "test", &task).is_err()
    );
    let mut bad = evidence;
    bad["failed"] = serde_json::json!(["case"]);
    assert!(
        render_phase_writeback(prompt.as_bytes(), receipt(&bad).as_bytes(), "test", &task).is_err()
    );
}

#[test]
fn differential_contract_preserves_base_failure_rules() {
    use pipeline::task_spec::validate_acceptance_evidence;
    let task = task_id(1);
    let prompt = format!("## Tasks\n- [ ] {task} — differential validation.\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"differential\"}}\n");
    let mut evidence = serde_json::json!({"version":1,"mode":"differential","selected":["case"],"completed":["case"],"failed":[],"results":["result"],"differential":{
        "base_commit":"a".repeat(40),"final_commit":"b".repeat(40),"command":["test","case"],"probe_sha256":"c".repeat(64),"assertion":"value equals expected",
        "kind":"assertion","base_outcome":"assertion-failed","final_outcome":"pass","diagnostics":[],"declared_symbols":[]}});
    let receipt = |value: &serde_json::Value| {
        format!(
            "Verdict: PASS\nEvidence: immutable operation output\nAcceptance Evidence: {value}\n"
        )
    };
    assert!(validate_acceptance_evidence(&prompt, &task, &receipt(&evidence)).is_ok());
    evidence["differential"]["base_outcome"] = "setup-failed".into();
    assert!(validate_acceptance_evidence(&prompt, &task, &receipt(&evidence)).is_err());
    evidence["differential"]["kind"] = "missing-symbol".into();
    evidence["differential"]["base_outcome"] = "missing-symbol".into();
    evidence["differential"]["declared_symbols"] = serde_json::json!(["new_api"]);
    evidence["differential"]["diagnostics"] = serde_json::json!(["other_api"]);
    assert!(validate_acceptance_evidence(&prompt, &task, &receipt(&evidence)).is_err());
    evidence["differential"]["diagnostics"] = serde_json::json!(["new_api"]);
    assert!(validate_acceptance_evidence(&prompt, &task, &receipt(&evidence)).is_ok());
}

#[test]
fn versioned_receipt_rejects_example_evidence_and_conflicting_verdicts() {
    use pipeline::task_spec::validate_acceptance_evidence;
    let task = task_id(1);
    let prompt = format!("## Tasks\n- [ ] {task} — final validation.\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n");
    let row = r#"Acceptance Evidence: {"version":1,"mode":"final-only","selected":["case"],"completed":["case"],"failed":[],"results":["result"],"differential":null}"#;
    let fence = "\x60".repeat(4);
    let short = "\x60".repeat(3);
    for receipt in [
        format!("Verdict: PASS\n{fence}\n{short}\n{row}\n{short}\n{fence}\n"),
        format!("Verdict: PASS\nVerdict: FAIL\n{row}\n"),
        format!("Verdict: PASS\n{row}\n{fence}\n"),
    ] {
        assert!(validate_acceptance_evidence(&prompt, &task, &receipt).is_err());
    }
    assert!(validate_acceptance_evidence(&prompt, &task, "Verdict: FAIL\n").is_ok());
}

#[test]
fn immutable_task_digest_ignores_progress_and_tracks_contract() {
    let task = tid(1);
    let before = format!(
        "## Tasks\n- [ ] {task} — guide\n  - **Files**: `docs/guide.rst`\n  - **Depends**: none\n\n## Status\nWorkflow: IMPLEMENT\n"
    );
    let after = before
        .replace("- [ ]", "- [x]")
        .replace("— guide", "— guide *(abcdef012345)*")
        .replace("Workflow: IMPLEMENT", "Workflow: DONE");
    let digest = immutable_task_digest(&before);
    assert!(digest.starts_with("v1:"));
    assert_eq!(digest, immutable_task_digest(&after));
    let reviewed = format!(
        "{after}\n## Review Results\n### Finalize Review 2026-11-16\nLive review output\n### [{task}] 2026-11-16\nVerdict: PASS\n"
    );
    assert_eq!(digest, immutable_task_digest(&reviewed));
    for changed in [
        after.replace("guide.rst", "other.rst"),
        after.replace("none", &tid(2)),
        after.replace("— guide", "— guide changed"),
        after.replace(
            "\n\n## Status",
            "\n  - **Unknown Field**: value\n\n## Status",
        ),
    ] {
        assert_ne!(digest, immutable_task_digest(&changed));
    }
}

fn contract_fixture(task: &str) -> String {
    let tp = format!("TP-{:02}", 1);
    format!(
        "## Requirements\n- R1 keep the guide current\n\n## Tasks\n- [ ] {task} — guide\n  - **Files**: `docs/guide.rst`\n\n## Test Plan\n\n| ID | Type | Description | Criteria | Tasks |\n| --- | --- | --- | --- | --- |\n| {tp} | unit | guide | guide renders | {task} |\n\n## Acceptance Contract\n{{\"version\":1,\"mode\":\"final-only\"}}\n"
    )
}

#[test]
fn immutable_task_digest_changes_with_requirement_line() {
    let base = contract_fixture(&tid(1));
    let changed = base.replace("keep the guide current", "keep the guide fresh");
    assert_ne!(
        immutable_task_digest(&base),
        immutable_task_digest(&changed)
    );
}

#[test]
fn immutable_task_digest_changes_with_tp_criteria() {
    let base = contract_fixture(&tid(1));
    let changed = base.replace("guide renders", "guide renders twice");
    assert_ne!(
        immutable_task_digest(&base),
        immutable_task_digest(&changed)
    );
}

#[test]
fn immutable_task_digest_changes_with_acceptance_mode() {
    let base = contract_fixture(&tid(1));
    let changed = base.replace("final-only", "per-task");
    assert_ne!(
        immutable_task_digest(&base),
        immutable_task_digest(&changed)
    );
}

#[test]
fn immutable_task_digest_ignores_added_test_results_subsection() {
    let task = tid(1);
    let base = format!("{}\n## Test Results\n", contract_fixture(&task));
    let added = format!("{base}### [{task}] 2026-11-27\nVerdict: PASS\n");
    assert_eq!(immutable_task_digest(&base), immutable_task_digest(&added));
}

fn two_task_contract_prompt() -> String {
    let first = tid(1);
    let second = tid(2);
    format!(
        "## Requirements\n\n- keep the guide current\n\n## Status\n\nWorkflow: IMPLEMENT\n\n## Tasks\n\n- [ ] {first} — guide\n  - **Files**: `docs/guide.rst`\n  - **Kept**: shared wording\n\n- [ ] {second} — index\n  - **Files**: `docs/index.rst`\n  - **Kept**: shared wording\n\n### {first} details\n\nguide detail\n\n## Verification Map\n\n| Task | Expected |\n| --- | --- |\n| {first} | guide renders |\n\n## Test Plan\n\nindex renders\n"
    )
}

fn assert_task_digest_tracks(task: &str, from: &str, to: &str) {
    let base = two_task_contract_prompt();
    let changed = base.replacen(from, to, 1);
    assert_ne!(base, changed);
    assert_ne!(
        task_contract_digest(&base, task),
        task_contract_digest(&changed, task)
    );
}

#[test]
fn task_contract_digest_ignores_other_task_block() {
    let base = two_task_contract_prompt();
    for (task, from, to) in [
        (tid(1), "docs/index.rst", "docs/other.rst"),
        (
            tid(1),
            "index.rst`\n  - **Kept**: shared wording",
            "index.rst`\n  - **Kept**: other wording",
        ),
        (tid(2), "docs/guide.rst", "docs/other.rst"),
        (tid(2), "shared wording", "other wording"),
    ] {
        let changed = base.replacen(from, to, 1);
        assert_ne!(base, changed);
        assert_eq!(
            task_contract_digest(&base, &task),
            task_contract_digest(&changed, &task)
        );
    }
}

#[test]
fn task_contract_digest_changes_with_own_task_block() {
    assert_task_digest_tracks(&tid(1), "docs/guide.rst", "docs/other.rst");
    assert_task_digest_tracks(&tid(1), "shared wording", "other wording");
    assert_task_digest_tracks(&tid(2), "docs/index.rst", "docs/other.rst");
    assert_task_digest_tracks(
        &tid(2),
        "index.rst`\n  - **Kept**: shared wording",
        "index.rst`\n  - **Kept**: other wording",
    );
}

#[test]
fn task_contract_digest_changes_with_requirements() {
    for task in [tid(1), tid(2)] {
        assert_task_digest_tracks(&task, "keep the guide current", "keep the guide fresh");
        assert_task_digest_tracks(&task, "guide detail", "guide detail changed");
        assert_task_digest_tracks(&task, "guide renders", "guide renders twice");
        assert_task_digest_tracks(&task, "index renders", "index renders twice");
    }
}

#[test]
fn task_contract_digest_ignores_progress_content() {
    let task = tid(1);
    let base = two_task_contract_prompt();
    let progressed = format!(
        "{}\n## Review Results\n\n### [{task}] 2026-11-27\n\nVerdict: PASS\n",
        base.replace("- [ ]", "- [x]")
            .replace("— guide", "— guide *(abcdef012345)*")
            .replace("— index", "— index *(123456abcdef)*")
            .replace("Workflow: IMPLEMENT", "Workflow: DONE")
    );
    for task in [tid(1), tid(2)] {
        assert_eq!(
            task_contract_digest(&base, &task),
            task_contract_digest(&progressed, &task)
        );
    }
}

#[test]
fn task_contract_digest_ignores_text_added_at_the_top_of_a_results_section() {
    let base = format!(
        "{}\n## Test Results\n\n## Review Results\n",
        two_task_contract_prompt()
    );
    for heading in ["## Test Results\n", "## Review Results\n"] {
        let added = base.replacen(
            heading,
            &format!("{heading}\nA free sentence about the run.\n"),
            1,
        );
        assert_ne!(base, added);
        for task in [tid(1), tid(2)] {
            assert_eq!(
                task_contract_digest(&base, &task),
                task_contract_digest(&added, &task),
                "{heading}"
            );
        }
    }
}

#[test]
fn task_contract_digest_carries_version_prefix() {
    let digest = task_contract_digest(&two_task_contract_prompt(), &tid(1));
    let hex = digest.strip_prefix("v2-task:").expect("version prefix");
    assert_eq!(hex.len(), 64);
    assert!(hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

const DECISIONS_PROMPT: &str = "# Plan\n\n## Status\n\nCurrent Task: task-one\n\n## Tasks\n\n- [ ] task-one — build it\n\n### Decisions\n\n- D-1 first decision\n\n### Notes\n\nkept note\n\n## Test Results\n\nnothing yet\n";

#[test]
fn the_prompt_contract_digest_ignores_a_decisions_row_a_status_line_and_a_results_line() {
    let base = pipeline::task_spec::prompt_contract_digest(DECISIONS_PROMPT.as_bytes()).unwrap();
    assert!(base.starts_with("v1-prompt-contract:"), "{base}");
    for edited in [
        DECISIONS_PROMPT.replace("- D-1 first decision", "- D-1 first decision\n- D-2 later"),
        DECISIONS_PROMPT.replace("Current Task: task-one", "Current Task: task-two"),
        DECISIONS_PROMPT.replace("nothing yet", "nothing yet\nnew line"),
    ] {
        assert_eq!(
            pipeline::task_spec::prompt_contract_digest(edited.as_bytes()).unwrap(),
            base
        );
    }
}

#[test]
fn the_prompt_contract_digest_changes_with_a_task_block_or_a_sibling_section() {
    let base = pipeline::task_spec::prompt_contract_digest(DECISIONS_PROMPT.as_bytes()).unwrap();
    for edited in [
        DECISIONS_PROMPT.replace("build it", "build it differently"),
        DECISIONS_PROMPT.replace("kept note", "changed note"),
    ] {
        assert_ne!(
            pipeline::task_spec::prompt_contract_digest(edited.as_bytes()).unwrap(),
            base
        );
    }
    assert_eq!(
        pipeline::task_spec::prompt_contract_digest(&[0xff, 0xfe]),
        None
    );
}

#[test]
fn the_immutable_contract_text_keeps_the_decisions_subsection() {
    assert!(
        pipeline::task_spec::immutable_contract_text(DECISIONS_PROMPT)
            .contains("D-1 first decision")
    );
    assert!(
        !pipeline::task_spec::prompt_contract_text(DECISIONS_PROMPT).contains("D-1 first decision")
    );
}
