use super::*;

const SENTINELS: [&str; 5] = [
    "SENTINEL-VERDICT-PASS",
    "SENTINEL-STATUS-LINE",
    "SENTINEL-HANDOFF-HISTORY",
    "SENTINEL-TASK-LIST",
    "SENTINEL-APPROVAL",
];

// Task ids are composed at runtime, never written as literals.
fn tid(n: u32) -> String {
    format!("T-{:03}", n)
}

fn source_plan() -> String {
    "# Plan\n\n\
         ## Approval\n\nSENTINEL-APPROVAL\n\n\
         ## Goal\n\nLand the plan.\n\n\
         ## Requirements\n\n- [ ] R1 — Do the thing.\n\n\
         ## Review Results\n\nSENTINEL-VERDICT-PASS\n\n\
         ## Success Criteria\n\n- It lands.\n\n\
         ## Test Plan\n\n| ID | Type |\n| --- | --- |\n| PROBE-A | unit |\n\n\
         ## Status\n\nSENTINEL-STATUS-LINE\n\n### Handoff Notes\n\nSENTINEL-HANDOFF-HISTORY\n\n\
         ## Tasks\n\nSENTINEL-TASK-LIST\n"
        .to_string()
}

fn contract() -> String {
    format!(
        "intro the reviewer must not see\n\n{FINALIZE_REVIEW_CONTRACT_START}\n\n\
             **Permitted inputs.** The plan Goal.\n\n**Forbidden inputs.** Every receipt.\n\n\
             {FINALIZE_REVIEW_CONTRACT_END}\n\ndispatch and repair steps\n"
    )
}

fn assemble_with(contract_body: &str) -> Result<TaskSpec, FinalizeReviewError> {
    let sources = extract_finalize_review_sources(&source_plan())?;
    assemble_finalize_review_spec(&FinalizeReviewSpecInput {
        plan_slug: "demo-plan",
        source_plan_path: ".dev/plans/demo-plan.md",
        generated: "2026-10-08T00:00:00Z",
        git_branch: "feat-demo",
        git_head: "abc1234",
        sources: &sources,
        contract_body,
        contract_source: "plugins/gal-core/commands/gal-finalize/SKILL.template.md",
        evidence_view: "Evidence view: path=demo/evidence-view.md sha256=0f",
        receipt_path: ".dev/pipeline/demo-plan/finalize-review/review.receipt.md",
    })
}

#[test]
fn spec_holds_only_permitted_sections_and_the_bounded_fragment() {
    let spec = assemble_with(&contract()).unwrap().markdown;
    for needed in [
        "Land the plan.",
        "R1 — Do the thing.",
        "It lands.",
        "| PROBE-A | unit |",
        "Evidence view: path=demo/evidence-view.md sha256=0f",
        "**Permitted inputs.** The plan Goal.",
        "**Forbidden inputs.** Every receipt.",
        "review.receipt.md",
    ] {
        assert!(spec.contains(needed), "missing {needed}");
    }
    for sentinel in SENTINELS {
        assert!(!spec.contains(sentinel), "leaked {sentinel}");
    }
    assert!(!spec.contains("intro the reviewer must not see"));
    assert!(!spec.contains("dispatch and repair steps"));
    assert!(!spec.contains("Affected Files"));
    assert!(!spec.contains("Task Goal"));
    assert!(spec.contains("Receipt-Only Scope"));
    assert!(spec.contains("Review Independence: full"));
}

#[test]
fn finalize_review_evidence_contract_states_every_shape_rule() {
    let spec = assemble_with(&contract()).unwrap().markdown;
    for sentence in [
            // Rule 1: one heading, the table header, and the row count.
            "`## Review Results` holds exactly one `### Finalize Review ` heading, followed by a table whose header has the columns `Requirement`, `L1`, `L2`, `L3`, and `L4`. The data row count equals the number of lines in `## Requirements` that match `- [ ] R<digits> — ` or `- [x] R<digits> — `. Checked and unchecked boxes both count, and a requirement whose number carries a letter is not counted.",
            // Rule 2: the layer cell format.
            "Each layer cell is `PASS`, `FAIL`, or `N/A`, then `—` with one space on each side, then a non-empty explanation.",
            // Rule 3: no pipe inside a cell.
            "Cell content must not contain the `|` character.",
            // Rule 4: where N/A is refused.
            "L1 cannot be `N/A`, and the four layer cells of a row cannot all be `N/A`.",
            // Rule 5: the L4 JSON.
            "The text after the separator in an L4 cell is single-line JSON with no line break, code fence, or HTML comment marker. It is an object with only the keys `new-trust-boundaries` and `guard-preservation`, and each of these is an object with only `result`, `reason`, and `evidence`. `result` is `pass` or `not-applicable`, and `reason` is a non-empty string. `evidence` is a non-empty array of distinct `path:line` strings, also when `result` is `not-applicable`, and each entry names an existing file in the repository by its repository-relative path and an existing line number. When the L4 cell is `N/A`, both `result` values must be `not-applicable`. When it is `PASS`, they cannot both be `not-applicable`. It cannot be `FAIL`.",
            // Rule 6: documentation L1.
            "The documentation L1 rule applies to a requirement row when every Test Plan row mapped to it has the Type `documentation`, `grep`, or `manual`, and either at least one of them is `documentation` or `grep`, or the verification layers of every task are only `contract-doc`. L1 of such a row must contain the words `diff` and `output` and cite every documentation command that was actually selected.",
            // Rule 7: identifier code spans.
            "A code span in L1 that contains an underscore and looks like an identifier must be found in a `.rs` file under `crates/`. This check is skipped when the repository has no `crates/` directory.",
            // Rule 8: the independence line.
            "Exactly one `Review Independence:` line follows the table. For a review produced through dispatch, its value must exactly equal the required value, which is `full` for a dispatched review and `DEGRADED_HOST_SUBAGENT` for a host-subagent review.",
        ] {
            assert!(spec.contains(sentence), "missing shape rule: {sentence}");
        }
}

#[test]
fn spec_rejects_missing_sources_and_contract_material() {
    let no_goal = source_plan().replace("## Goal\n\nLand the plan.\n\n", "");
    assert_eq!(
        extract_finalize_review_sources(&no_goal),
        Err(FinalizeReviewError::Pipeline(
            PipelineError::MissingSection("Goal")
        ))
    );
    let twice = format!("{}\n## Goal\n\nAgain.\n", source_plan());
    assert_eq!(
        extract_finalize_review_sources(&twice),
        Err(FinalizeReviewError::Pipeline(
            PipelineError::DuplicateSection("Goal")
        ))
    );
    let empty = source_plan().replace("Land the plan.", "");
    assert_eq!(
        extract_finalize_review_sources(&empty),
        Err(FinalizeReviewError::InvalidInput("Goal"))
    );
    assert!(assemble_with("no markers here").is_err());
}

#[test]
fn spec_rejects_blank_receipt_command_and_scope_inputs() {
    let sources = extract_finalize_review_sources(&source_plan()).unwrap();
    let contract = contract();
    let base = FinalizeReviewSpecInput {
        plan_slug: "demo-plan",
        source_plan_path: ".dev/plans/demo-plan.md",
        generated: "now",
        git_branch: "b",
        git_head: "h",
        sources: &sources,
        contract_body: &contract,
        contract_source: "src",
        evidence_view: "Evidence view: path=v.md sha256=0f",
        receipt_path: "r.md",
    };
    assert!(assemble_finalize_review_spec(&base).is_ok());
    let mut blank_receipt = base.clone();
    blank_receipt.receipt_path = "  ";
    assert_eq!(
        assemble_finalize_review_spec(&blank_receipt).unwrap_err(),
        FinalizeReviewError::InvalidInput("receipt_path")
    );
    let mut multiline = base.clone();
    multiline.evidence_view = "Evidence view: path=v.md\nsha256=0f";
    assert!(assemble_finalize_review_spec(&multiline).is_err());
    let mut fenced = base.clone();
    fenced.evidence_view = "Evidence view: ```";
    assert!(assemble_finalize_review_spec(&fenced).is_err());
}

#[test]
fn contract_bounds_fail_closed() {
    let (s, e) = (FINALIZE_REVIEW_CONTRACT_START, FINALIZE_REVIEW_CONTRACT_END);
    assert_eq!(
        extract_finalize_review_contract(&format!("body\n{e}\n")),
        Err(FinalizeReviewError::ContractMarkerMissing("start"))
    );
    assert_eq!(
        extract_finalize_review_contract(&format!("{s}\nbody\n")),
        Err(FinalizeReviewError::ContractMarkerMissing("end"))
    );
    assert_eq!(
        extract_finalize_review_contract(&format!("{s}\na\n{e}\n{s}\nb\n{e}\n")),
        Err(FinalizeReviewError::ContractMarkerDuplicate("start"))
    );
    assert_eq!(
        extract_finalize_review_contract(&format!("{e}\na\n{s}\n")),
        Err(FinalizeReviewError::ContractMarkersReversed)
    );
    assert_eq!(
        extract_finalize_review_contract(&format!("text {s} more\na\n{e}\n")),
        Err(FinalizeReviewError::ContractMarkerMalformed("start"))
    );
    assert_eq!(
        extract_finalize_review_contract(&format!("{s}\n\n  \n{e}\n")),
        Err(FinalizeReviewError::ContractFragmentEmpty)
    );
    assert_eq!(
        extract_finalize_review_contract(&format!("x\n{s}\nline one\n\nline two\n{e}\ny\n"))
            .unwrap(),
        "line one\n\nline two"
    );
}

fn prompt_with(review_results: &str) -> String {
    format!(
            "# Prompt\n\n## Test Results\n\nrow\n\n## Review Results\n\n{review_results}## Status\n\nkeep me\n"
        )
}

fn payload(date: &str, extra: &str) -> String {
    format!(
            "### Finalize Review {date}\n\n| Requirement | L1 | L2 | L3 | L4 |\n| --- | --- | --- | --- | --- |\n| R1 | a | b | c | d |\n\n{extra}Review Independence: full\n"
        )
}

fn render(prompt: &str, payload: &str) -> Result<String, FinalizeReviewError> {
    render_finalize_review_writeback(prompt.as_bytes(), payload.as_bytes())
        .map(|bytes| String::from_utf8(bytes).unwrap())
}

#[test]
fn writeback_installs_then_replaces_exactly_one_block() {
    let before = format!("### [{}] 2026-01-01\n\nunrelated audit row\n\n", tid(1));
    let prompt = prompt_with(&before);
    let first = render(&prompt, &payload("2026-10-08", "")).unwrap();
    assert!(first.starts_with("# Prompt\n\n## Test Results\n\nrow\n\n## Review Results\n\n"));
    assert!(first.contains(&before));
    assert!(first.ends_with("\n## Status\n\nkeep me\n"));
    assert_eq!(first.matches("### Finalize Review ").count(), 1);

    let second = render(&first, &payload("2026-10-09", "- finding\n")).unwrap();
    assert_eq!(second.matches("### Finalize Review ").count(), 1);
    assert!(second.contains("### Finalize Review 2026-10-09"));
    assert!(!second.contains("2026-10-08"));
    assert!(second.contains(&before));
    assert!(second.ends_with("\n## Status\n\nkeep me\n"));

    let again = render(&second, &payload("2026-10-09", "- finding\n")).unwrap();
    assert_eq!(again, second, "re-placing the same payload is a no-op");
}

#[test]
fn writeback_replace_keeps_blocks_around_it() {
    let prompt = prompt_with(&format!(
            "### [{a}] 2026-01-01\n\nbefore\n\n### Finalize Review 2026-01-01\n\nold body\n\n#### Sub\n\nstill old\n\n### [{b}] 2026-02-02\n\nafter\n\n",
            a = tid(1),
            b = tid(2)
        ));
    let out = render(&prompt, &payload("2026-10-08", "")).unwrap();
    assert!(out.contains(&format!(
        "### [{}] 2026-01-01\n\nbefore\n\n### Finalize Review 2026-10-08",
        tid(1)
    )));
    assert!(out.contains(&format!(
        "Review Independence: full\n\n### [{}] 2026-02-02\n\nafter\n\n## Status",
        tid(2)
    )));
    assert!(!out.contains("old body"));
    assert!(!out.contains("still old"));
}

#[test]
fn writeback_installs_when_review_results_is_the_last_section() {
    let prompt = "# P\n\n## Review Results\n\nnone yet\n".to_string();
    let out = render(&prompt, &payload("2026-10-08", "")).unwrap();
    assert!(
        out.starts_with("# P\n\n## Review Results\n\nnone yet\n\n### Finalize Review 2026-10-08")
    );
    assert!(out.ends_with("Review Independence: full\n"));
}

#[test]
fn writeback_rejects_bad_payloads_without_mutation() {
    let prompt = prompt_with("");
    let task_heading = format!("### [{}] 2026-10-08\n\nbody\n", tid(1));
    assert_eq!(
        render(&prompt, &task_heading),
        Err(FinalizeReviewError::TaskHeading)
    );
    assert_eq!(
        render(&prompt, ""),
        Err(FinalizeReviewError::InvalidHeading)
    );
    assert_eq!(
        render(&prompt, "preamble\n### Finalize Review 2026-10-08\n"),
        Err(FinalizeReviewError::InvalidHeading)
    );
    assert_eq!(
        render(&prompt, "### Finalize Review 20261008\n"),
        Err(FinalizeReviewError::InvalidHeading)
    );
    let escaped = format!("{}\n## Status\n\nowned\n", payload("2026-10-08", ""));
    assert!(matches!(
        render(&prompt, &escaped),
        Err(FinalizeReviewError::OutOfBlockHeading(_))
    ));
    let indented = format!("{}   ## Status\n", payload("2026-10-08", ""));
    assert!(matches!(
        render(&prompt, &indented),
        Err(FinalizeReviewError::OutOfBlockHeading(_))
    ));
    let duplicate = format!(
        "{}\n{}",
        payload("2026-10-08", ""),
        payload("2026-10-09", "")
    );
    assert!(matches!(
        render(&prompt, &duplicate),
        Err(FinalizeReviewError::OutOfBlockHeading(_))
    ));
    let open_fence = format!("{}```\n## hidden\n", payload("2026-10-08", ""));
    assert_eq!(
        render(&prompt, &open_fence),
        Err(FinalizeReviewError::UnclosedFence)
    );
}

#[test]
fn writeback_allows_headings_inside_a_closed_fence_and_deeper_levels() {
    let prompt = prompt_with("");
    let body = payload("2026-10-08", "#### Findings\n\n```\n## quoted\n```\n");
    assert!(render(&prompt, &body).is_ok());
}

#[test]
fn writeback_rejects_bad_prompts_without_mutation() {
    let two = format!("{}\n## Review Results\n\nagain\n", prompt_with(""));
    assert_eq!(
        render(&two, &payload("2026-10-08", "")),
        Err(FinalizeReviewError::Pipeline(
            PipelineError::DuplicateSection("Review Results")
        ))
    );
    assert_eq!(
        render("# P\n\n## Status\n\nx\n", &payload("2026-10-08", "")),
        Err(FinalizeReviewError::Pipeline(
            PipelineError::MissingSection("Review Results")
        ))
    );
    let dup_blocks = prompt_with(
        "### Finalize Review 2026-01-01\n\na\n\n### Finalize Review 2026-01-02\n\nb\n\n",
    );
    assert_eq!(
        render(&dup_blocks, &payload("2026-10-08", "")),
        Err(FinalizeReviewError::DuplicateBlock(2))
    );
    let fenced_block = prompt_with("```\n### Finalize Review 2026-01-01\n```\n\n");
    let out = render(&fenced_block, &payload("2026-10-08", "")).unwrap();
    assert!(out.contains("```\n### Finalize Review 2026-01-01\n```"));
    assert!(out.contains("### Finalize Review 2026-10-08"));
    assert!(matches!(
        render_finalize_review_writeback(&[0xff, 0xfe], b"### Finalize Review 2026-10-08\n"),
        Err(FinalizeReviewError::Pipeline(PipelineError::PromptUtf8(_)))
    ));
}

// Plan-task identities are four characters wide, so compose them at runtime.
fn risk_tid(n: u32) -> String {
    format!("T-{:02}", n)
}

fn risk_prompt(risk_field: Option<&str>, files_block: &str, header: bool) -> String {
    let mut out = String::new();
    if header {
        out.push_str("PROSE_AUDIT: required\n\n");
    }
    out.push_str(&format!("## Tasks\n\n- [ ] {} — Change.\n", risk_tid(2)));
    if let Some(risk) = risk_field {
        out.push_str(&format!("  - **Risk**: {risk}\n"));
    }
    out.push_str(files_block);
    out
}

fn risk_files(paths: &[&str]) -> String {
    let mut out = String::from("  - **Files**:\n");
    for path in paths {
        out.push_str(&format!("    - `{path}`\n"));
    }
    out
}

#[test]
fn unified_risk_task_risk_parses_none_alone() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/a.rs"]), false);
    assert_eq!(task_risk(&prompt, &risk_tid(2)), TaskRisk::None);
}

#[test]
fn unified_risk_task_risk_parses_trimmed_tags() {
    let prompt = risk_prompt(
        Some("security ,  public-api"),
        &risk_files(&["src/a.rs"]),
        false,
    );
    assert_eq!(
        task_risk(&prompt, &risk_tid(2)),
        TaskRisk::Tags(vec!["security".to_string(), "public-api".to_string()])
    );
}

#[test]
fn unified_risk_none_with_other_values_is_unknown() {
    for value in ["none, security", "security, none"] {
        let prompt = risk_prompt(Some(value), &risk_files(&["src/a.rs"]), false);
        assert_eq!(
            task_risk(&prompt, &risk_tid(2)),
            TaskRisk::Unknown("none".to_string()),
            "value {value}"
        );
    }
}

#[test]
fn unified_risk_unknown_tag_is_unknown() {
    let prompt = risk_prompt(Some("ui"), &risk_files(&["src/a.rs"]), false);
    assert_eq!(
        task_risk(&prompt, &risk_tid(2)),
        TaskRisk::Unknown("ui".to_string())
    );
    let mixed = risk_prompt(Some("security, ui"), &risk_files(&["src/a.rs"]), false);
    assert_eq!(
        task_risk(&mixed, &risk_tid(2)),
        TaskRisk::Unknown("ui".to_string())
    );
}

#[test]
fn unified_risk_missing_or_misspelled_field_is_missing() {
    let absent = risk_prompt(None, &risk_files(&["src/a.rs"]), false);
    assert_eq!(task_risk(&absent, &risk_tid(2)), TaskRisk::Missing);
    let misspelled = format!(
        "## Tasks\n\n- [ ] {} — Change.\n  - **Risks**: none\n  - **Files**: `src/a.rs`\n",
        risk_tid(2)
    );
    assert_eq!(task_risk(&misspelled, &risk_tid(2)), TaskRisk::Missing);
    assert_eq!(task_risk(&absent, &risk_tid(99)), TaskRisk::Missing);
}

#[test]
fn unified_risk_audit_missing_risk_requires_audit() {
    let prompt = risk_prompt(None, &risk_files(&["src/a.rs"]), false);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
        AuditRequirement {
            required: true,
            reason: "risk-missing".to_string(),
        }
    );
}

#[test]
fn unified_risk_audit_each_high_risk_tag_requires_audit() {
    for tag in ["security", "data-migration", "concurrency", "public-api"] {
        let prompt = risk_prompt(Some(tag), &risk_files(&["src/a.rs"]), false);
        let decision = audit_requirement(&prompt, &risk_tid(2), Ok(&[]));
        assert!(decision.required, "tag {tag}");
        assert_eq!(decision.reason, format!("risk-tag:{tag}"));
    }
}

#[test]
fn unified_risk_audit_unknown_value_requires_audit() {
    let prompt = risk_prompt(Some("ui"), &risk_files(&["src/a.rs"]), false);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
        AuditRequirement {
            required: true,
            reason: "risk-unknown:ui".to_string(),
        }
    );
    let none_mixed = risk_prompt(Some("none, security"), &risk_files(&["src/a.rs"]), false);
    assert_eq!(
        audit_requirement(&none_mixed, &risk_tid(2), Ok(&[])).reason,
        "risk-unknown:none"
    );
}

#[test]
fn unified_risk_audit_files_parse_failure_requires_audit() {
    let prompt = risk_prompt(Some("none"), "  - **Files**: src/a.rs\n", false);
    let cause = parse_plan_task_files(&prompt, &risk_tid(2)).unwrap_err();
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
        AuditRequirement {
            required: true,
            reason: format!("files-unreadable:{cause}"),
        }
    );
}

#[test]
fn unified_risk_audit_protected_err_requires_audit_even_for_none() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/a.rs"]), false);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Err("no heading")),
        AuditRequirement {
            required: true,
            reason: "protected-paths-unreadable:no heading".to_string(),
        }
    );
}

#[test]
fn unified_risk_audit_protected_equal_path_requires_audit() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/core.rs"]), false);
    let entries = vec!["src/core.rs".to_string()];
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&entries)),
        AuditRequirement {
            required: true,
            reason: "protected-path:src/core.rs".to_string(),
        }
    );
}

#[test]
fn unified_risk_audit_protected_prefix_with_slash_requires_audit() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/core/mod.rs"]), false);
    let entries = vec!["src/core/".to_string()];
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&entries)).reason,
        "protected-path:src/core/mod.rs"
    );
}

#[test]
fn unified_risk_audit_protected_string_prefix_without_slash_is_not_protected() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/core.rs"]), false);
    let entries = vec!["src/core".to_string()];
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&entries)),
        AuditRequirement {
            required: false,
            reason: "risk-none".to_string(),
        }
    );
}

#[test]
fn unified_risk_audit_prose_english_docs_requires_audit() {
    for path in ["docs/guide.md", "README.md"] {
        let prompt = risk_prompt(Some("none"), &risk_files(&[path]), true);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
            AuditRequirement {
                required: true,
                reason: "prose-audit".to_string(),
            },
            "path {path}"
        );
    }
}

#[test]
fn unified_risk_audit_prose_header_without_english_docs_is_not_required() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/lib.rs"]), true);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
        "risk-none"
    );
}

#[test]
fn unified_risk_audit_english_docs_without_header_is_not_required() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["docs/guide.md"]), false);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
        "risk-none"
    );
}

#[test]
fn unified_risk_audit_i18n_docs_do_not_trigger_prose_audit() {
    let prompt = risk_prompt(
        Some("none"),
        &risk_files(&["docs/i18n/zh-TW/guide.zh-TW.md"]),
        true,
    );
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
        AuditRequirement {
            required: false,
            reason: "risk-none".to_string(),
        }
    );
}

#[test]
fn unified_risk_audit_header_after_first_heading_is_ignored() {
    let prompt = format!(
        "## Tasks\n\nPROSE_AUDIT: required\n\n- [ ] {} — Change.\n  - **Risk**: none\n{}",
        risk_tid(2),
        risk_files(&["docs/guide.md"])
    );
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
        "risk-none"
    );
}

#[test]
fn unified_risk_audit_ancestor_directory_in_files_requires_audit() {
    let entries = vec!["plugins/gal-core/commands".to_string()];
    for dir in ["plugins/gal-core/", "plugins/"] {
        let prompt = risk_prompt(Some("none"), &risk_files(&[dir]), false);
        let decision = audit_requirement(&prompt, &risk_tid(2), Ok(&entries));
        assert!(decision.required, "dir {dir}");
        assert!(decision.reason.starts_with("protected-path:"), "dir {dir}");
    }
}

#[test]
fn unified_risk_audit_bare_basename_in_files_requires_audit() {
    let entries = vec!["crates/cli/Cargo.toml".to_string()];
    let prompt = risk_prompt(Some("none"), &risk_files(&["Cargo.toml"]), false);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&entries)),
        AuditRequirement {
            required: true,
            reason: "protected-path-ambiguous:Cargo.toml".to_string(),
        }
    );
}

#[test]
fn unified_risk_audit_prose_docs_ancestor_requires_audit() {
    for dir in ["docs/"] {
        let prompt = risk_prompt(Some("none"), &risk_files(&[dir]), true);
        assert_eq!(
            audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
            "prose-audit",
            "dir {dir}"
        );
    }
}

#[test]
fn unified_risk_audit_prose_bare_markdown_basename_requires_audit() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["CHANGELOG.md"]), true);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])).reason,
        "prose-audit"
    );
}

#[test]
fn unified_risk_audit_shared_string_prefix_does_not_intersect_ancestor() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/co"]), false);
    let entries = vec!["src/core/mod.rs".to_string()];
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&entries)).reason,
        "risk-none"
    );
}

#[test]
fn unified_risk_audit_risk_none_is_not_required() {
    let prompt = risk_prompt(Some("none"), &risk_files(&["src/a.rs"]), false);
    assert_eq!(
        audit_requirement(&prompt, &risk_tid(2), Ok(&[])),
        AuditRequirement {
            required: false,
            reason: "risk-none".to_string(),
        }
    );
}
