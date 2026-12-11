use super::*;

fn fixture_task(n: u32) -> String {
    format!("T-{n:02}")
}

#[test]
fn commit_note_hash_extracts_only_hex() {
    let tid = |n: u32| format!("T-{n:02}");
    assert_eq!(
        commit_note_hash(&format!("- [x] {} — do thing. *(ff62d9c)*", tid(1))),
        Some("ff62d9c".to_string())
    );
    assert_eq!(
        commit_note_hash(&format!("- [x] {} — verify. *(verify-only)*", tid(5))),
        None
    );
    assert_eq!(
        commit_note_hash(&format!("- [ ] {} — pending *(ff62d9c)*", tid(2))),
        None
    );
}

fn hashes(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn commit_note_hashes_reads_every_token_of_a_star_group() {
    assert_eq!(
        commit_note_hashes(&format!("- [x] {} — a. *(ff62d9c)*", fixture_task(1))),
        hashes(&["ff62d9c"])
    );
    assert_eq!(
        commit_note_hashes(&format!(
            "- [x] {} — a. *(ff62d9c, 8de46d82a)*",
            fixture_task(1)
        )),
        hashes(&["ff62d9c", "8de46d82a"])
    );
    // Commas with and without whitespace mix in one list.
    assert_eq!(
        commit_note_hashes(&format!(
            "- [x] {} — a. *(ff62d9c,8de46d82a,  0123456789abcdef)*",
            fixture_task(1)
        )),
        hashes(&["ff62d9c", "8de46d82a", "0123456789abcdef"])
    );
    // One bad token makes the group no note. So does a short, long or empty token.
    for note in [
        "*(ff62d9c, verify-only)*",
        "*(ff62d9c, abc12)*",
        "*(ff62d9c, )*",
        "*(ff62d9c,, 8de46d82a)*",
        &format!("*(ff62d9c, {})*", "a".repeat(41)),
    ] {
        assert!(
            commit_note_hashes(&format!("- [x] {} — a. {note}", fixture_task(1))).is_empty(),
            "{note}"
        );
    }
    // A forty-digit id is the longest accepted token.
    let full = "a".repeat(40);
    assert_eq!(
        commit_note_hashes(&format!("- [x] {} — a. *({full})*", fixture_task(1))),
        vec![full]
    );
}

#[test]
fn commit_note_hashes_reads_the_backtick_form() {
    assert_eq!(
        commit_note_hashes(&format!("- [x] {} — a (`55bb5266`)", fixture_task(7))),
        hashes(&["55bb5266"])
    );
    assert_eq!(
        commit_note_hashes(&format!(
            "- [x] {} — a (`55bb5266`, `bdb457b95`)",
            fixture_task(7)
        )),
        hashes(&["55bb5266", "bdb457b95"])
    );
    assert_eq!(
        commit_note_hashes(&format!(
            "- [x] {} — a (`55bb5266`,`bdb457b95`)",
            fixture_task(7)
        )),
        hashes(&["55bb5266", "bdb457b95"])
    );
    // Every token needs its own backticks, and the backtick text has to be hex.
    for note in [
        "(`55bb5266`, bdb457b95)",
        "(`55bb5266, bdb457b95`)",
        "(`55bb5266`, `verify-only`)",
        "(`55bb5266`, ``)",
        "(`55bb5266`",
    ] {
        assert!(
            commit_note_hashes(&format!("- [x] {} — a {note}", fixture_task(7))).is_empty(),
            "{note}"
        );
    }
}

#[test]
fn commit_note_hashes_takes_the_later_group_in_either_order() {
    assert_eq!(
        commit_note_hashes(&format!(
            "- [x] {} — a *(1111111)* (`2222222`)",
            fixture_task(2)
        )),
        hashes(&["2222222"])
    );
    assert_eq!(
        commit_note_hashes(&format!(
            "- [x] {} — a (`1111111`) *(2222222)*",
            fixture_task(2)
        )),
        hashes(&["2222222"])
    );
    // A later group that fails is not replaced by the earlier one.
    assert!(commit_note_hashes(&format!(
        "- [x] {} — a *(1111111)* (`verify-only`)",
        fixture_task(2)
    ))
    .is_empty());
    assert!(commit_note_hashes(&format!(
        "- [x] {} — a (`1111111`) *(verify-only)*",
        fixture_task(2)
    ))
    .is_empty());
}

#[test]
fn commit_note_hashes_ignores_plain_parentheses_and_unchecked_lines() {
    assert!(commit_note_hashes(&format!("- [x] {} — a (verify-only)", fixture_task(3))).is_empty());
    assert!(commit_note_hashes(&format!("- [x] {} — a (ff62d9c)", fixture_task(3))).is_empty());
    assert!(commit_note_hashes(&format!("- [x] {} — a", fixture_task(3))).is_empty());
    assert!(commit_note_hashes(&format!("- [ ] {} — a *(ff62d9c)*", fixture_task(3))).is_empty());
    assert!(commit_note_hashes(&format!("- [ ] {} — a (`ff62d9c`)", fixture_task(3))).is_empty());
    assert!(commit_note_hashes(&format!("{} — a *(ff62d9c)*", fixture_task(3))).is_empty());
    // Plain parentheses after the note do not hide it.
    assert_eq!(
        commit_note_hashes(&format!(
            "- [x] {} — a (see R13) *(ff62d9c)*",
            fixture_task(3)
        )),
        hashes(&["ff62d9c"])
    );
}

fn acceptance_evidence_shape_error(evidence: &str) -> String {
    let task = format!("T-{:02}", 1);
    let prompt = format!(
            "# Plan\n\n## Tasks\n- [ ] {task} — final validation.\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n"
        );
    let receipt =
        format!("### [{task}] 2026-11-18\nVerdict: PASS\nAcceptance Evidence: {evidence}\n");
    match validate_acceptance_evidence(&prompt, &task, &receipt) {
        Err(PipelineError::Dispatch(message)) => message,
        other => panic!("expected a dispatch error, got {other:?}"),
    }
}

#[test]
fn acceptance_evidence_shape_names_field_when_results_is_object() {
    let message = acceptance_evidence_shape_error(
        r#"{"version":1,"mode":"final-only","selected":["case"],"completed":["case"],"failed":[],"results":{"path":"result.json"},"differential":null}"#,
    );
    assert!(message.contains("`results`"), "{message}");
}

#[test]
fn acceptance_evidence_shape_names_field_and_index_when_item_is_object() {
    let message = acceptance_evidence_shape_error(
        r#"{"version":1,"mode":"final-only","selected":["case",{"name":"x"}],"completed":["case"],"failed":[],"results":["result.json"],"differential":null}"#,
    );
    assert!(message.contains("`selected[1]`"), "{message}");
}

#[test]
fn acceptance_evidence_shape_names_field_when_selected_is_not_array() {
    let message = acceptance_evidence_shape_error(
        r#"{"version":1,"mode":"final-only","selected":"case","completed":["case"],"failed":[],"results":["result.json"],"differential":null}"#,
    );
    assert!(message.contains("`selected`"), "{message}");
    assert!(message.contains("array"), "{message}");
}

#[test]
fn acceptance_evidence_shape_names_field_when_array_is_empty() {
    let message = acceptance_evidence_shape_error(
        r#"{"version":1,"mode":"final-only","selected":["case"],"completed":[],"failed":[],"results":["result.json"],"differential":null}"#,
    );
    assert!(message.contains("`completed`"), "{message}");
    assert!(message.contains("must not be empty"), "{message}");
}

#[test]
fn acceptance_evidence_shape_names_unequal_item_and_index() {
    let message = acceptance_evidence_shape_error(
        r#"{"version":1,"mode":"final-only","selected":["a","b"],"completed":["a","c"],"failed":[],"results":["result.json"],"differential":null}"#,
    );
    assert!(message.contains("`selected[1]`"), "{message}");
    assert!(message.contains("`b`"), "{message}");
}

#[test]
fn acceptance_evidence_shape_accepts_valid_input() {
    let task = format!("T-{:02}", 1);
    let prompt = format!(
            "# Plan\n\n## Tasks\n- [ ] {task} — final validation.\n  - **Acceptance Contract**: {{\"version\":1,\"mode\":\"final-only\"}}\n"
        );
    let receipt = format!(
            "### [{task}] 2026-11-18\nVerdict: PASS\nAcceptance Evidence: {{\"version\":1,\"mode\":\"final-only\",\"selected\":[\"case\"],\"completed\":[\"case\"],\"failed\":[],\"results\":[\"result.json\"],\"differential\":null}}\n"
        );
    validate_acceptance_evidence(&prompt, &task, &receipt).unwrap();
}

// Composed task identifiers exercise the real format without leaving stale plan references.
fn tid(n: u32) -> String {
    format!("T-{:03}", n)
}

fn prompt() -> String {
    format!(
        "\
# Plan Prompt

## Files to Create or Modify

- [CREATE] `crates/pipeline/src/lib.rs`: orchestration scaffold.
- [MODIFY] `crates/cli/src/main.rs`: wire `gal pipeline`.
- [MODIFY] `plugins/gal-core/agents/agents.md`: contract surface.

## Tasks

P0
- [x] **{freeze}** — Freeze fixtures.

- [ ] **{orch}** — Port orchestration into `crates/pipeline/src/lib.rs`; parity.
  - sub-detail: compose `dispatch` and do not rebuild stage.
  - also touch `crates/cli/src/main.rs` later.
- [ ] **{spec}** — Port task-spec (`New-TaskSpec`) into `pipeline`.

## Test Plan

| ID | Type |
",
        freeze = tid(1),
        orch = tid(3),
        spec = tid(4),
    )
}

#[test]
fn extracts_multiline_task_block_until_next_task() {
    let goal = extract_task_goal(&prompt(), &tid(3)).unwrap();
    assert!(goal.starts_with(&format!("- [ ] **{}** — Port orchestration", tid(3))));
    assert!(goal.contains("sub-detail: compose `dispatch`"));
    assert!(goal.contains("also touch `crates/cli/src/main.rs` later."));
    assert!(!goal.contains(&tid(4)));
}

#[test]
fn per_task_affected_files_use_backtick_paths_from_block() {
    let files = extract_affected_files(&prompt(), &tid(3));
    assert_eq!(files.len(), 2);
    assert!(files[0].contains("crates/pipeline/src/lib.rs"));
    assert!(files[1].contains("crates/cli/src/main.rs"));
    assert!(files.iter().all(|f| !f.contains("agents.md")));
}

#[test]
fn affected_files_fall_back_to_full_section_when_block_names_none() {
    let prompt = format!(
        "\
## Files to Create or Modify

- `crates/base/src/lib.rs`
- `crates/dispatch/src/lib.rs`

## Tasks

- [ ] **{}** — A task that names no backtick paths at all.
",
        tid(9)
    );
    let files = extract_affected_files(&prompt, &tid(9));
    assert_eq!(files.len(), 2);
    assert!(files[0].contains("crates/base/src/lib.rs"));
    assert!(files[1].contains("crates/dispatch/src/lib.rs"));
}

// template-shape prompt (task-block backtick paths + Files section, no
// `Affected:`, no `## Affected Files`) → non-empty bare-path set.
#[test]
fn extract_affected_file_paths_returns_bare_paths_from_task_block() {
    let paths = extract_affected_file_paths(&prompt(), &tid(3));
    assert!(paths.iter().any(|p| p == "crates/pipeline/src/lib.rs"));
    assert!(paths.iter().any(|p| p == "crates/cli/src/main.rs"));
    assert!(paths
        .iter()
        .all(|p| !p.contains('`') && !p.starts_with('-')));
    assert!(paths.iter().all(|p| !p.contains("agents.md")));
}

#[test]
fn bare_root_level_filenames_with_known_extensions_are_recognized() {
    assert!(looks_like_bare_filename("CLAUDE.md"));
    assert!(looks_like_bare_filename("AGENTS.md"));
    assert!(looks_like_bare_filename("Cargo.toml"));
    assert!(looks_like_bare_filename("structure-map.ndjson"));
}

#[test]
fn bare_tokens_without_a_recognized_extension_are_not_paths() {
    assert!(!looks_like_bare_filename("example.com"));
    assert!(!looks_like_bare_filename("cargo test"));
    assert!(!looks_like_bare_filename("finalize_hygiene"));
    assert!(!looks_like_bare_filename(""));
    assert!(!looks_like_bare_filename(".md"));
}

#[test]
fn backtick_paths_extracts_root_level_bare_filenames() {
    let text = "Targets: `CLAUDE.md`, `AGENTS.md`.";
    let paths = backtick_paths(text);
    assert!(paths.iter().any(|p| p == "CLAUDE.md"));
    assert!(paths.iter().any(|p| p == "AGENTS.md"));
    assert_eq!(paths.len(), 2);
}

#[test]
fn backtick_paths_expands_one_brace_group_into_each_variant() {
    let text = "Files: `crates/cli/src/commands/{boundary_check,converge_check}.rs`";
    let paths = backtick_paths(text);
    assert!(paths
        .iter()
        .any(|p| p == "crates/cli/src/commands/boundary_check.rs"));
    assert!(paths
        .iter()
        .any(|p| p == "crates/cli/src/commands/converge_check.rs"));
    assert_eq!(paths.len(), 2);
}

#[test]
fn backtick_paths_expands_two_sequential_brace_groups_as_cross_product() {
    let text = "Files: `crates/{cli,dispatch}/src/{a,b}.rs`";
    let paths = backtick_paths(text);
    for expected in [
        "crates/cli/src/a.rs",
        "crates/cli/src/b.rs",
        "crates/dispatch/src/a.rs",
        "crates/dispatch/src/b.rs",
    ] {
        assert!(paths.iter().any(|p| p == expected), "missing {expected}");
    }
    assert_eq!(paths.len(), 4);
}

#[test]
fn backtick_paths_treats_unbalanced_brace_group_as_one_literal() {
    let text = "Files: `crates/cli/src/commands/{boundary_check.rs`";
    let paths = backtick_paths(text);
    assert_eq!(paths, vec!["crates/cli/src/commands/{boundary_check.rs"]);
}

#[test]
fn backtick_paths_treats_nested_brace_group_as_one_literal() {
    let text = "Files: `crates/cli/{a,{b,c}}.rs`";
    let paths = backtick_paths(text);
    assert_eq!(paths, vec!["crates/cli/{a,{b,c}}.rs"]);
}

#[test]
fn backtick_paths_treats_empty_brace_group_as_one_literal() {
    let text = "Files: `crates/cli/{}.rs`";
    let paths = backtick_paths(text);
    assert_eq!(paths, vec!["crates/cli/{}.rs"]);
}

#[test]
fn backtick_paths_leaves_brace_free_paths_unaffected() {
    let text = "Files: `crates/cli/src/commands/dispatch.rs`";
    let paths = backtick_paths(text);
    assert_eq!(paths, vec!["crates/cli/src/commands/dispatch.rs"]);
}

#[test]
fn command_span_exclusion_drops_only_the_excluded_span() {
    let text =
        "Edit `crates/a/src/lib.rs` and `crates/a/src/my file.rs`, then run `cargo test -p a/b`.";
    let paths = backtick_paths_excluding(text, &|raw| raw.trim_start().starts_with("cargo "));
    assert_eq!(
        paths,
        vec!["crates/a/src/lib.rs", "crates/a/src/my file.rs"]
    );
}

#[test]
fn command_span_exclusion_drops_every_brace_variant_of_an_excluded_span() {
    let text = "Files: `crates/{cli,dispatch}/src/a.rs` and `tools/{x,y}/run.sh`";
    let paths = backtick_paths_excluding(text, &|raw| raw.starts_with("tools/"));
    assert_eq!(
        paths,
        vec!["crates/cli/src/a.rs", "crates/dispatch/src/a.rs"]
    );
}

#[test]
fn command_span_exclusion_with_no_exclusion_matches_existing_results() {
    let text =
        "Targets: `crates/a/src/lib.rs`, `CLAUDE.md`, `crates/{b,c}/x.rs`, `cargo test -p a/b`.";
    assert_eq!(
        backtick_paths_excluding(text, &|_| false),
        backtick_paths(text)
    );
}

#[test]
fn extract_affected_file_paths_falls_back_to_files_section() {
    let prompt = format!(
        "\
## Files to Create or Modify

- `crates/base/src/lib.rs`
- `crates/dispatch/src/lib.rs`

## Tasks

- [ ] **{}** — A task that names no backtick paths at all.
",
        tid(9)
    );
    let paths = extract_affected_file_paths(&prompt, &tid(9));
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().any(|p| p == "crates/base/src/lib.rs"));
    assert!(paths.iter().any(|p| p == "crates/dispatch/src/lib.rs"));
}

#[test]
fn strict_plan_extraction_rejects_malformed_task_without_file_fallback() {
    let id = format!("T-{:02}", 7);
    let prompt = format!(
            "## Files to Create or Modify\n\n- `src/allowed.rs`\n\n## Tasks\n\n- [ ] {id}x malformed `src/leak.rs`\n"
        );
    assert!(extract_plan_task_goal(&prompt, &id).is_err());
    assert!(parse_plan_task_files(&prompt, &id).is_err());
    assert_eq!(
        extract_affected_file_paths(&prompt, &id),
        vec!["src/allowed.rs"]
    );
}

#[test]
fn strict_plan_extraction_rejects_malformed_neighbor_for_every_bullet_prefix() {
    let id = format!("T-{:02}", 1);
    let next = format!("T-{:02}", 2);
    let neighbors = [
        format!("- [ ] {next}x malformed `src/forbidden.rs`"),
        format!("-[ ] {next}x malformed `src/forbidden.rs`"),
        format!("-\t[ ] {next}x malformed `src/forbidden.rs`"),
        format!("-   [ ] {next}x malformed `src/forbidden.rs`"),
        format!("  -[ ] {next}x malformed `src/forbidden.rs`"),
        format!("-[X] {next} uppercase `src/forbidden.rs`"),
        format!("- [X] {next} uppercase `src/forbidden.rs`"),
        format!("* [ ] {next} star bullet `src/forbidden.rs`"),
        format!("+ [ ] {next} plus bullet `src/forbidden.rs`"),
        format!("*[ ] {next} star bullet `src/forbidden.rs`"),
    ];
    for neighbor in &neighbors {
        let prompt = format!(
                "## Files to Create or Modify\n\n- `src/allowed.rs`\n- `src/forbidden.rs`\n\n## Tasks\n\n- [ ] {id} allowed `src/allowed.rs`\n  - **Files**: `src/allowed.rs`\n{neighbor}\n"
            );
        assert!(
            extract_plan_task_goal(&prompt, &id).is_err(),
            "goal accepted: {neighbor:?}"
        );
        assert!(parse_plan_task_files(&prompt, &id).is_err());
        let input = TaskSpecInput {
            task_scope: &id,
            phase: "implement",
            prompt_path: "P",
            prompt_body: &prompt,
            generated: "G",
            git_branch: "main",
            git_head: "deadbee",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        };
        assert!(
            assemble_plan_task_spec(&input).is_err(),
            "assembly accepted: {neighbor:?}"
        );
    }
}

#[test]
fn strict_plan_extraction_keeps_valid_unspaced_and_tab_bullets() {
    let id = format!("T-{:02}", 1);
    let next = format!("T-{:02}", 2);
    for neighbor in [
        format!("-[ ] {next} valid `src/next.rs`"),
        format!("-\t[x] {next} valid `src/next.rs`"),
    ] {
        let prompt = format!(
            "## Tasks\n\n- [ ] {id} allowed\n  - **Files**: `src/allowed.rs`\n{neighbor}\n"
        );
        assert_eq!(
            parse_plan_task_files(&prompt, &id).unwrap(),
            vec!["src/allowed.rs"]
        );
    }
}

#[test]
fn files_field_names_the_dot_slash_form_for_an_unknown_root_file() {
    let id = format!("T-{:02}", 1);
    let prompt = format!("## Tasks\n\n- [ ] {id} root\n  - **Files**: `go.mod`\n");
    let error = parse_plan_task_files(&prompt, &id).unwrap_err().to_string();
    assert!(
        error.contains(&format!("invalid Files field for {id}")),
        "{error}"
    );
    assert!(error.contains("write it as `./go.mod`"), "{error}");

    let prompt = prompt.replace("`go.mod`", "`./go.mod`, `./main.go`");
    assert_eq!(
        parse_plan_task_files(&prompt, &id).unwrap(),
        vec!["./go.mod", "./main.go"]
    );
}

#[test]
fn strict_plan_extraction_ignores_fenced_task_duplicates_and_files() {
    for (open, close) in [("```rust", "```"), ("~~~rust", "~~~")] {
        let id = format!("T-{:02}", 12);
        let prompt = format!(
                "## Examples\n\n{open}\n## Tasks\n- [ ] {id} — fenced duplicate `src/fenced.rs`\n{close}\n\n## Files to Create or Modify\n\n- `src/fenced.rs`\n- `src/real.rs`\n\n## Tasks\n\n- [ ] {id} — real task\n  - **Files**: `src/real.rs`\n"
            );

        let goal = extract_plan_task_goal(&prompt, &id).unwrap();
        assert!(goal.contains("real task"));
        assert!(!goal.contains("fenced duplicate"));
        assert_eq!(
            parse_plan_task_files(&prompt, &id).unwrap(),
            vec!["src/real.rs"]
        );
    }
}

#[test]
fn strict_plan_extraction_ignores_fenced_only_tasks_and_their_files() {
    for (open, close) in [("```", "```"), ("~~~", "~~~")] {
        let id = format!("T-{:02}", 13);
        let prompt = format!(
                "## Files to Create or Modify\n\n- `src/fenced.rs`\n\n## Tasks\n\n{open}\n- [ ] {id} — fenced only `src/fenced.rs`\n{close}\n"
            );

        assert!(extract_plan_task_goal(&prompt, &id).is_err());
        assert!(parse_plan_task_files(&prompt, &id).is_err());
    }
}

#[test]
fn strict_plan_file_extractors_fail_closed_for_absent_or_invalid_ids() {
    let prompt = format!(
            "## Files to Create or Modify\n\n- `src/allowed.rs`\n\n## Tasks\n\n- [ ] {} — existing task\n  - **Files**: `src/allowed.rs`\n",
            tid(14)
        );

    let absent_id = tid(99);
    let short_id = format!("{}-1", 'T');
    for task_id in [absent_id.as_str(), short_id.as_str(), "invalid"] {
        assert!(parse_plan_task_files(&prompt, task_id).is_err());
    }
}

#[test]
fn strict_file_extraction_filters_unrelated_path_sharing_a_row() {
    let id = format!("T-{:02}", 20);
    let prompt = format!(
            "## Files to Create or Modify\n- `src/real.rs` and `examples/unrelated.rs` — task path plus example path\n\n## Tasks\n- [ ] {id} — Update.\n  - **Files**: `src/real.rs`\n"
        );

    let spec = assemble_plan_task_spec(&strict_input(&prompt, &id)).unwrap();
    assert!(spec.markdown.contains("- `src/real.rs`"));
    assert!(!spec.markdown.contains("examples/unrelated.rs"));
}

#[test]
fn strict_file_extraction_filters_paths_in_row_descriptions() {
    let id = format!("T-{:02}", 22);
    let prompt = format!(
            "## Files to Create or Modify\n- `src/real.rs` — references `src/unrelated.rs`\n\n## Tasks\n- [ ] {id} — Update `src/real.rs`.\n  - **Files**: `src/real.rs`\n"
        );

    let input = TaskSpecInput {
        task_scope: &id,
        phase: "implement",
        prompt_path: "P",
        prompt_body: &prompt,
        generated: "G",
        git_branch: "main",
        git_head: "deadbee",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    };
    let spec = assemble_plan_task_spec(&input).unwrap();
    assert!(spec.markdown.contains("- `src/real.rs`"));
    assert!(!spec.markdown.contains("src/unrelated.rs"));
}

// neither task block nor Files section names a path → empty Vec (pipeline
// half of the "empty allowlist never allow-all" invariant).
#[test]
fn extract_affected_file_paths_empty_when_no_paths_anywhere() {
    let prompt = format!("## Tasks\n\n- [ ] **{}** — A task with no paths.\n", tid(9));
    let paths = extract_affected_file_paths(&prompt, &tid(9));
    assert!(paths.is_empty());
}

#[test]
fn extract_affected_file_paths_includes_multiline_subbullet_path() {
    let paths = extract_affected_file_paths(&prompt(), &tid(3));
    assert!(
        paths.iter().any(|p| p == "crates/cli/src/main.rs"),
        "sub-bullet backtick path must be captured"
    );
}

#[test]
fn strict_declared_paths_exclude_unrelated_file_list_paths() {
    let prompt = format!(
            "## Files to Create or Modify\n\n- `docs/guide.md` and `crates/cli/src/main.rs`\n\n## Tasks\n\n- [ ] **{}** — Update `docs/guide.md`.\n",
            tid(10)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(10)),
        vec!["docs/guide.md", "crates/cli/src/main.rs"]
    );
}

#[test]
fn strict_declared_paths_are_empty_for_pathless_tasks() {
    let prompt = format!(
            "## Files to Create or Modify\n\n- `crates/base/src/lib.rs`\n- `crates/dispatch/src/lib.rs`\n\n## Tasks\n\n- [ ] **{}** — A task with no backtick paths.\n",
            tid(11)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(11)),
        vec!["crates/base/src/lib.rs", "crates/dispatch/src/lib.rs"]
    );
}

#[test]
fn strict_declared_paths_preserve_documentation_only_declarations() {
    let prompt = format!(
            "## Files to Create or Modify\n\n- `docs/architecture.md`\n\n## Tasks\n\n- [ ] **{}** — Document the architecture in `docs/architecture.md`.\n",
            tid(12)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(12)),
        vec!["docs/architecture.md"]
    );
}

#[test]
fn strict_declared_paths_stop_before_two_tier_task_details() {
    let prompt = format!(
            "## Tasks\n\n- [ ] **{}** — First task in `crates/first.rs`.\n- [ ] **{}** — Last task in `crates/last.rs`.\n\n### {}\nDetails for the first task in `crates/first-detail.rs`.\n\n### {}\nDetails for the last task in `crates/last-detail.rs`.\n",
            tid(13),
            tid(14),
            tid(13),
            tid(14)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(14)),
        vec!["crates/last.rs"]
    );
}

#[test]
fn task_block_keeps_rust_attribute_lines() {
    let prompt = format!(
            "## Tasks\n\n- [ ] **{}** — Update the parser.\n#[allow(dead_code)]\nMore detail in `crates/pipeline/src/task_spec.rs`.\n",
            tid(15)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(15)),
        vec!["crates/pipeline/src/task_spec.rs"]
    );
}

#[test]
fn single_tier_task_blocks_keep_their_previous_boundaries() {
    let prompt = format!(
            "## Tasks\n\n- [ ] **{}** — First task in `crates/first.rs`.\n- [ ] **{}** — Second task in `crates/second.rs`.\n",
            tid(16),
            tid(17)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(16)),
        vec!["crates/first.rs"]
    );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(17)),
        vec!["crates/second.rs"]
    );
}

#[test]
fn missing_task_is_task_not_found() {
    let err = extract_task_goal(&prompt(), &tid(999)).unwrap_err();
    assert_eq!(err, PipelineError::TaskNotFound(tid(999)));
}

#[test]
fn write_back_instruction_is_phase_specific() {
    assert!(write_back_instruction("test", "P", None).contains("## Test Results"));
    assert!(write_back_instruction("audit", "P", None).contains("## Review Results"));
    assert!(write_back_instruction("implement", "P", None).contains("Affected Files"));
    assert!(write_back_instruction("verify", "P", None).contains("Affected Files"));
    assert!(write_back_instruction("deploy", "P", None).contains("Affected Files"));
}

#[test]
fn write_back_instruction_names_receipt_for_test_and_audit() {
    let r = ".dev/pipeline/fix-x/T-XX/x.log";
    let test_wb = write_back_instruction("test", "P", Some(r));
    assert!(
        test_wb.contains(r),
        "test write-back must name the receipt path"
    );
    assert!(
        test_wb.contains("complete task-scoped Markdown subsection"),
        "in-scope test instruction demands subsection"
    );
    assert!(test_wb.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
    assert!(test_wb.contains("under `## Test Results`"));
    let audit_wb = write_back_instruction("audit", "P", Some(r));
    assert!(
        audit_wb.contains(r),
        "audit write-back must name the receipt path"
    );
    assert!(
        audit_wb.contains("complete task-scoped Markdown subsection"),
        "in-scope audit instruction demands subsection"
    );
    assert!(audit_wb.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
    assert!(audit_wb.contains("under `## Review Results`"));
    // The orchestrator's 2f correctness receipt stays the correctness authority while the dispatch receipt covers liveness.
    assert!(write_back_instruction("implement", "P", Some(r)).contains(r));
}

#[test]
fn write_back_instruction_in_scope_demands_heading_first_subsection() {
    let r = ".dev/pipeline/fix-x/T-XX/x.log";
    let prompt_path = "path/to/exec.prompt.md";

    let test_wb = write_back_instruction("test", prompt_path, Some(&r));
    assert!(test_wb.contains("complete task-scoped Markdown subsection"));
    assert!(test_wb.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
    assert!(!test_wb.contains(prompt_path));

    let audit_wb_less = write_back_instruction("audit", prompt_path, Some(&r));
    assert!(audit_wb_less.contains("complete task-scoped Markdown subsection"));
    assert!(audit_wb_less.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
    assert!(!audit_wb_less.contains(prompt_path));

    let audit_wb_marked = write_back_instruction("audit", prompt_path, Some(&r));
    assert!(audit_wb_marked.contains("complete task-scoped Markdown subsection"));
    assert!(audit_wb_marked.contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
    assert!(!audit_wb_marked.contains(prompt_path));
}

#[test]
fn write_back_instruction_remaining_out_of_scope_byte_compatibility() {
    let r = ".dev/pipeline/fix-x/T-XX/x.log";
    let prompt_path = "path/to/exec.prompt.md";
    let expected_impl = "Write implementation code changes to the files listed in 'Affected Files'. Do NOT modify any other files.";

    let impl_less = write_back_instruction("implement", prompt_path, Some(&r));
    assert!(impl_less.starts_with(expected_impl));
    assert!(impl_less.contains(&r));

    let impl_marked = write_back_instruction("implement", prompt_path, Some(&r));
    assert!(impl_marked.starts_with(expected_impl));
    assert!(impl_marked.contains(&r));

    let impl_none = write_back_instruction("implement", prompt_path, None);
    assert_eq!(impl_none, expected_impl);

    let ver_wb = write_back_instruction("verify", prompt_path, Some(&r));
    assert_eq!(ver_wb, expected_impl);
}

#[test]
fn writeback_scope_covers_phase_and_marker_combinations() {
    let markerless_prompt = "# Plan\n\n## Tasks\n";
    let cases = [
        ("audit", markerless_prompt, true, "audit"),
        ("test", markerless_prompt, true, "test-markerless"),
        ("implement", markerless_prompt, false, "implement"),
        ("unknown", markerless_prompt, false, "unknown-phase"),
    ];

    for (phase, _prompt_body, expected, case_name) in cases {
        assert_eq!(is_writeback_in_scope(phase), expected, "case {case_name}");
    }
}

#[test]
fn phase_writeback_appends_to_the_matching_section() {
    let task_id = format!("{}-{:02}", 'T', 2);
    let prompt = format!(
            "# Plan\n\n## Test Results\n\nold test\n\n## Review Results\n\nold review\n\n## Tasks\n\n- [ ] **{task_id}** — Task.\n"
        );
    let receipt = format!(
            "### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** 3 tests passed; coverage: complete\n"
        );
    let rendered =
        render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task_id).unwrap();
    let text = String::from_utf8(rendered).unwrap();
    assert!(text.contains(&format!("old test\n\n### [{task_id}] 2026-08-26")));
    assert!(text.contains("## Review Results\n\nold review"));
}

#[test]
fn phase_writeback_accepts_same_task_heading_in_sibling_section() {
    let task_id = tid(2);
    let prompt = format!(
            "# Plan\n\n## Test Results\n\n### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** coverage: complete\n\n## Review Results\n"
        );
    let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
    let rendered =
        render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "audit", &task_id).unwrap();
    assert!(String::from_utf8(rendered).unwrap().ends_with(&format!(
        "## Review Results\n\n### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n"
    )));
}

#[test]
fn receipt_fields_match_exact_keys_and_supported_markdown_forms() {
    for line in [
        "Verdict: PASS",
        "- **Verdict:** PASS",
        "  **Verdict**: PASS",
        "\tverdict: PASS",
    ] {
        assert_eq!(receipt_field(line, "Verdict"), Some("PASS"));
    }
    assert_eq!(receipt_field("Base verdict: PASS", "Verdict"), None);
    assert_eq!(receipt_field("Overall verdict: PASS", "Verdict"), None);
}

#[test]
fn phase_verdicts_fail_closed_on_missing_duplicate_or_nonpass_values() {
    assert!(test_verdict("Verdict: PASS\nFailed: 0\nRed-proof base failure: observed").is_ok());
    for receipt in [
        "Verdict: FAIL",
        "Verdict: BLOCKED",
        "Failed: 0",
        "Verdict: PASS\nVerdict: PASS",
    ] {
        assert!(test_verdict(receipt).is_err(), "accepted {receipt:?}");
    }
    assert!(audit_verdict("no blocking issues\n<!-- AUDIT_REVIEW: CLEAR -->").is_ok());
    for receipt in [
        "<!-- AUDIT_REVIEW: FINDINGS-OPEN -->",
        "<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->",
        "no blocking issues",
    ] {
        assert!(audit_verdict(receipt).is_err(), "accepted {receipt:?}");
    }
}

#[test]
fn verdict_kind_missing_or_duplicate_is_format() {
    for receipt in [
        "Failed: 0",
        "Verdict: PASS\nVerdict: PASS",
        "Verdict: FAIL\nVerdict: PASS",
    ] {
        assert!(
            matches!(test_verdict(receipt), Err(VerdictError::Format(_))),
            "{receipt:?}"
        );
    }
}

#[test]
fn verdict_kind_fail_or_blocked_is_semantic() {
    for receipt in [
        "Verdict: FAIL",
        "Verdict: fail",
        "Verdict: BLOCKED",
        "Verdict: Blocked",
    ] {
        assert!(
            matches!(test_verdict(receipt), Err(VerdictError::Semantic(_))),
            "{receipt:?}"
        );
    }
}

#[test]
fn verdict_kind_unknown_token_is_format() {
    for receipt in ["Verdict: PASSED", "Verdict: OK", "Verdict: FAILURE"] {
        assert!(
            matches!(test_verdict(receipt), Err(VerdictError::Format(_))),
            "{receipt:?}"
        );
    }
}

#[test]
fn verdict_kind_audit_marker_kinds() {
    assert!(matches!(
        audit_verdict("no marker"),
        Err(VerdictError::Format(_))
    ));
    assert!(matches!(
        audit_verdict("<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: CLEAR -->"),
        Err(VerdictError::Format(_))
    ));
    assert!(matches!(
        audit_verdict("<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->"),
        Err(VerdictError::Format(_))
    ));
    assert!(matches!(
        audit_verdict("<!-- AUDIT_REVIEW: FINDINGS-OPEN -->"),
        Err(VerdictError::Semantic(_))
    ));
}

#[test]
fn verdict_kind_display_text_is_unchanged() {
    let cases = [
        (
            test_verdict("Failed: 0"),
            "missing Verdict field".to_string(),
        ),
        (
            test_verdict("Verdict: PASS\nVerdict: PASS"),
            "duplicate Verdict fields".to_string(),
        ),
        (
            test_verdict("Verdict: FAIL"),
            format!("Verdict must be PASS, found {:?}", "FAIL"),
        ),
        (
            test_verdict("Verdict: OK"),
            format!("Verdict must be PASS, found {:?}", "OK"),
        ),
        (
            audit_verdict("<!-- AUDIT_REVIEW: FINDINGS-OPEN -->"),
            "AUDIT_REVIEW is FINDINGS-OPEN".to_string(),
        ),
        (
            audit_verdict("none"),
            "missing AUDIT_REVIEW marker".to_string(),
        ),
        (
            audit_verdict("<!-- AUDIT_REVIEW: CLEAR -->\n<!-- AUDIT_REVIEW: CLEAR -->"),
            "AUDIT_REVIEW must contain exactly one marker".to_string(),
        ),
    ];
    for (result, expected) in cases {
        let error = result.expect_err("rejection");
        assert_eq!(error.to_string(), expected);
        assert_eq!(String::from(error), expected);
    }
}

#[test]
fn test_and_audit_specs_include_receipt_contract_and_dispatch_binding() {
    let id = format!("T-{:02}", 8);
    let body =
        format!("## Tasks\n\n- [ ] {id} — Verify the pipeline.\n  - **Files**: `src/lib.rs`\n");
    let mut input = strict_input(&body, &id);
    input.phase = "test";
    let spec = assemble_plan_task_spec(&input).unwrap().markdown;
    assert!(spec.contains("public input and output data fields existing at the base commit"));
    assert!(
        spec.contains("Never reference private structure or fields added by the task under test")
    );
    for required in [
        "first line MUST be exactly",
        "After line 1, use only `####`",
        "Verdict: PASS",
        "Evidence: cargo test passed",
        "implement_fix_attempt_id",
        "gate_id, premise_id, premise_text, outcome, findings",
    ] {
        assert!(spec.contains(required), "missing {required:?}");
    }
    assert!(spec.contains("<full 40-character git rev-parse HEAD>"));
    let binding = EvidenceBinding {
        attempt_id: "attempt-8".to_string(),
        prompt_sha256: "a".repeat(64),
        head_sha: "b".repeat(40),
        repair_round: 0,
        implement_fix_attempt_id: None,
        criterion_bindings: Vec::new(),
    };
    let bound = assemble_plan_task_spec_with_evidence(&input, Some(binding))
        .unwrap()
        .markdown;
    assert!(bound.contains("\"attempt_id\":\"attempt-8\""));
    assert!(bound.contains(&format!("\"head_sha\":\"{}\"", "b".repeat(40))));

    input.phase = "audit";
    let audit = assemble_plan_task_spec(&input).unwrap().markdown;
    assert!(audit.contains("AUDIT_REVIEW: CLEAR"));
    assert!(audit.contains("AUDIT_REVIEW: FINDINGS-OPEN"));
    for rendered in [&spec, &audit] {
        assert!(rendered.contains("command, duration, and unit for each executed command"));
        assert!(rendered.contains("`NotRun` for unexecuted commands owned by another role"));
        assert!(rendered.contains("Timing is diagnostic only"));
    }
}

#[test]
fn phase_writeback_rejects_invalid_payload_without_changing_input() {
    let task_id = tid(2);
    let prompt = b"# Plan\n\n## Test Results\n\n## Review Results\n";
    let receipt = format!("### [{}] 2026-08-26\n\n**Verdict:** PASS\n", tid(3));
    let error = render_phase_writeback(prompt, receipt.as_bytes(), "test", &task_id).unwrap_err();
    assert_eq!(error, PipelineError::TaskMismatch(task_id));
    assert_eq!(prompt, b"# Plan\n\n## Test Results\n\n## Review Results\n");
}

#[test]
fn phase_writeback_accepts_bold_evidence_and_rejects_annotated_or_shallow_headings() {
    let task_id = tid(7);
    let prompt = b"# Plan\n\n## Test Results\n";
    let valid = format!(
        "### [{task_id}] 2026-10-30\n\nVerdict: PASS\n**Evidence**: cargo test completed\n"
    );
    assert!(render_phase_writeback(prompt, valid.as_bytes(), "test", &task_id).is_ok());

    let annotated =
        format!("### [{task_id}] 2026-10-30 (extra)\n\nVerdict: PASS\nEvidence: present\n");
    assert!(render_phase_writeback(prompt, annotated.as_bytes(), "test", &task_id).is_err());

    let shallow_heading =
        format!("### [{task_id}] 2026-10-30\n\nVerdict: PASS\nEvidence: present\n\n## Details\n");
    assert_eq!(
        render_phase_writeback(prompt, shallow_heading.as_bytes(), "test", &task_id).unwrap_err(),
        PipelineError::UnfencedHeading
    );
}

#[test]
fn phase_writeback_rejects_metadata_before_heading_without_mutation() {
    let task_id = tid(2);
    let prompt = b"# Plan\n\n## Test Results\n\n## Review Results\n";
    let receipt = format!(
        "plan: fix-x\ntask: {task_id}\n\n### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n"
    );
    assert_eq!(
        render_phase_writeback(prompt, receipt.as_bytes(), "test", &task_id).unwrap_err(),
        PipelineError::InvalidHeading(task_id.to_string())
    );
    assert_eq!(prompt, b"# Plan\n\n## Test Results\n\n## Review Results\n");
}

#[test]
fn phase_writeback_rejects_duplicate_destination_sections_and_bad_utf8() {
    let task_id = tid(2);
    let duplicate = b"# Plan\n\n## Review Results\n\n## Review Results\n";
    let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
    assert_eq!(
        render_phase_writeback(duplicate, receipt.as_bytes(), "audit", &task_id).unwrap_err(),
        PipelineError::DuplicateSection("Review Results")
    );
    assert!(matches!(
        render_phase_writeback(b"# Plan\n", &[0xff], "audit", &task_id),
        Err(PipelineError::ReceiptUtf8(_))
    ));
}

#[test]
fn phase_writeback_accepts_valid_audit_payload() {
    let task_id = tid(2);
    let prompt = b"# Plan\n\n## Review Results\n\n## Tasks\n";
    let receipt = format!(
            "### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: FINDINGS-OPEN -->\n\nEvidence: finding recorded\n"
        );
    let rendered = render_phase_writeback(prompt, receipt.as_bytes(), "audit", &task_id).unwrap();
    assert!(String::from_utf8(rendered)
        .unwrap()
        .contains(&format!("## Review Results\n\n### [{task_id}] 2026-08-26")));
}

#[test]
fn phase_writeback_appends_retry_after_existing_attempt() {
    let task_id = format!("{}-{:02}", 'T', 2);
    let prompt = format!(
            "# Plan\n\n## Test Results\n\n### [{task_id}] 2026-08-25\n\n**Verdict:** FAIL\n**Evidence:** first attempt\n\n## Tasks\n\n- [ ] **{task_id}** — Task.\n"
        );
    let receipt =
        format!("### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** retry attempt\n");
    let rendered = String::from_utf8(
        render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task_id).unwrap(),
    )
    .unwrap();
    assert!(rendered.find("first attempt") < rendered.find("retry attempt"));
    assert!(rendered.contains("**Evidence:** retry attempt\n## Tasks\n"));
}

#[test]
fn phase_writeback_accepts_headings_inside_fenced_payload() {
    let task_id = format!("{}-{:02}", 'T', 2);
    let prompt = format!("# Plan\n\n## Test Results\n\n## Tasks\n\n- [ ] **{task_id}** — Task.\n");
    let receipt = format!(
            "### [{task_id}] 2026-08-26\n\n**Verdict:** PASS\n**Evidence:** coverage: complete\n\n```markdown\n## Example\n### Nested example\n```\n"
        );
    assert!(
        render_phase_writeback(prompt.as_bytes(), receipt.as_bytes(), "test", &task_id).is_ok()
    );
}

#[test]
fn phase_writeback_rejects_missing_destination_section() {
    let task_id = tid(2);
    let prompt = b"# Plan\n\n## Test Results\n";
    let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
    assert_eq!(
        render_phase_writeback(prompt, receipt.as_bytes(), "audit", &task_id).unwrap_err(),
        PipelineError::MissingSection("Review Results")
    );
}

#[test]
fn phase_writeback_rejects_malformed_table_boundary_without_mutation() {
    let task_id = tid(2);
    let prompt = b"# Plan\n\n## Review Results\n\n| prior result\n\n## Tasks\n";
    let receipt = format!("### [{task_id}] 2026-08-26\n\n<!-- AUDIT_REVIEW: CLEAR -->\n");
    assert_eq!(
        render_phase_writeback(prompt, receipt.as_bytes(), "audit", &task_id).unwrap_err(),
        PipelineError::MalformedTableBoundary
    );
    assert_eq!(
        prompt,
        b"# Plan\n\n## Review Results\n\n| prior result\n\n## Tasks\n"
    );
}

#[test]
fn agent_contract_maps_audit_to_auditor() {
    assert_eq!(
        agent_contract_rel("audit"),
        "plugins/gal-core/agents/golem-auditor.agent.md"
    );
    assert_eq!(
        agent_contract_rel("implement"),
        "plugins/gal-core/agents/golem-implementer.agent.md"
    );
}

#[test]
fn assemble_produces_self_contained_spec() {
    let body = prompt();
    let scope = tid(3);
    let input = TaskSpecInput {
        task_scope: &scope,
        phase: "implement",
        prompt_path: ".dev/plans/refactor-gal-xmachine-rust-port.prompt.md",
        prompt_body: &body,
        generated: "2026-06-11 12:00",
        git_branch: "main",
        git_head: "deadbee",
        convention_hints: Some("conventions/rust.md; conventions/token-budget.md"),
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    };
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(spec.out_file_name, format!("{}-implement.md", tid(3)));
    assert!(spec
        .markdown
        .starts_with(&format!("# Task Spec: {} (implement)", tid(3))));
    assert!(spec.markdown.contains("## Task Goal"));
    assert!(spec.markdown.contains("Port orchestration"));
    assert!(spec
        .markdown
        .contains("## Affected Files (allowlist — modify ONLY these)"));
    assert!(spec.markdown.contains("crates/pipeline/src/lib.rs"));
    assert!(spec
        .markdown
        .contains("You may modify ONLY the files listed below"));
    assert!(spec.markdown.contains("## Convention Files"));
    assert!(spec.markdown.contains("- conventions/rust.md"));
    assert!(spec.markdown.contains("golem-implementer.agent.md"));
    assert!(spec
        .markdown
        .contains("**DO NOT run `git commit` or `git push`.**"));
    assert!(!spec.exceeds_size_target);
}

#[test]
fn assemble_places_formatter_scope_directive_before_write_back_for_both_allowlist_forms() {
    let scope = tid(3);
    let directive = "Before finishing, run `git status --porcelain` and restore any non-allowlisted file that your own formatter run changed.";
    let empty_body = format!(
        "## Tasks\n\n- [ ] **{}** — Adjust wording only.\n\n## Test Plan\n",
        tid(3)
    );
    let forms = [
        ("non-empty allowlist", prompt()),
        ("empty allowlist", empty_body),
    ];
    for (label, body) in forms {
        let input = TaskSpecInput {
            task_scope: &scope,
            phase: "implement",
            prompt_path: "P",
            prompt_body: &body,
            generated: "G",
            git_branch: "main",
            git_head: "deadbee",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        };
        let spec = assemble_task_spec(&input).unwrap();

        let directive_pos = spec
            .markdown
            .find(directive)
            .unwrap_or_else(|| panic!("{label}: formatter-scope directive missing"));
        let write_back_pos = spec
            .markdown
            .find("## Write-Back Instruction")
            .expect("write-back heading present");
        let allowlist_pos = spec
            .markdown
            .find("## Affected Files (allowlist")
            .expect("allowlist heading present");
        assert!(
            allowlist_pos < directive_pos && directive_pos < write_back_pos,
            "{label}: directive must sit inside the allowlist block"
        );
    }
}

#[test]
fn assemble_forbids_orchestrator_gate_commands_for_every_phase() {
    // A dispatched executor reads the repository `AGENTS.md` and any installed
    // `gal-pipeline` skill, both of which instruct the *orchestrator* to run the
    // Entry Latch before the first implementation edit. Without an explicit
    // counter-instruction in the spec, an executor obeys that higher-precedence
    // text, runs the orchestrator's gates itself, and stalls the phase. The spec
    // must name each gate and override that instruction for all three phases.
    let body = prompt();
    let scope = tid(3);
    for phase in ["implement", "test", "audit"] {
        let input = TaskSpecInput {
            task_scope: &scope,
            phase,
            prompt_path: "P",
            prompt_body: &body,
            generated: "G",
            git_branch: "main",
            git_head: "deadbee",
            convention_hints: None,
            receipt_path: None,
            agent_contract_body: None,
            fix_mode: false,
        };
        let spec = assemble_task_spec(&input).unwrap();

        let boundary_pos = spec
            .markdown
            .find("## IMPORTANT: Orchestrator Gate Boundary")
            .or_else(|| spec.markdown.find("## Dispatched Worker Boundary"))
            .or_else(|| {
                spec.markdown
                    .find("## IMPORTANT: Dispatched Worker Boundary")
            });
        let goal_pos = spec.markdown.find("## Task Goal");

        let boundary_before_goal = match (boundary_pos, goal_pos) {
            (Some(b), Some(g)) => b < g,
            _ => false,
        };
        let bans_skill = spec.markdown.contains("SKILL.md");
        let bans_gal_subcommand = spec.markdown.contains("DO NOT run any `gal` subcommand")
            || spec.markdown.contains("do not run any `gal` subcommand")
            || spec.markdown.contains("DO NOT run any gal subcommand")
            || spec.markdown.contains("do not run any gal subcommand");

        assert!(
                boundary_before_goal && bans_skill && bans_gal_subcommand,
                "{phase} spec: dispatched worker boundary must sit before Task Goal, ban SKILL.md loading, and ban every gal subcommand"
            );
        assert!(
            spec.markdown.contains("overrides any Entry Latch"),
            "{phase} spec must override the Entry Latch instruction the executor reads elsewhere"
        );
        assert!(
            !spec.exceeds_size_target,
            "{phase} spec is {} bytes, over the {SPEC_SIZE_TARGET_BYTES}-byte target",
            spec.byte_len
        );
    }
}

#[test]
fn assemble_omits_convention_block_when_no_hints() {
    let body = prompt();
    let scope = tid(3);
    let input = TaskSpecInput {
        task_scope: &scope,
        phase: "audit",
        prompt_path: "P",
        prompt_body: &body,
        generated: "G",
        git_branch: "main",
        git_head: "h",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    };
    let spec = assemble_task_spec(&input).unwrap();
    assert_eq!(spec.out_file_name, format!("{}-audit.md", tid(3)));
    assert!(!spec.markdown.contains("## Convention Files"));
    assert!(spec.markdown.contains("## Review Results"));
    assert!(spec.markdown.contains("golem-auditor.agent.md"));
}

fn base_input<'a>(body: &'a str, scope: &'a str, phase: &'a str) -> TaskSpecInput<'a> {
    TaskSpecInput {
        task_scope: scope,
        phase,
        prompt_path: "P",
        prompt_body: body,
        generated: "G",
        git_branch: "main",
        git_head: "h",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    }
}

fn prompt_with_handoff(task_id: &str, phase: &str) -> String {
    format!(
            "## Tasks\n\n- [ ] **{task_id}** — Repair `crates/pipeline/src/task_spec.rs`.\n\n## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {task_id} / {phase}\n\n- Status: OPEN\n- Problem: The prior round did not satisfy the parser contract.\n- Next human step: Repair the parser and run its focused tests.\n"
        )
}

#[test]
fn fix_mode_renders_each_allowed_handoff_origin_as_binding_acceptance() {
    let scope = tid(21);
    for phase in ["IMPLEMENT", "TEST", "AUDIT"] {
        let body = prompt_with_handoff(&scope, phase);
        let mut input = base_input(&body, &scope, "implement");
        input.fix_mode = true;
        let spec = assemble_task_spec(&input).unwrap();
        assert!(spec.markdown.contains("### Fix Round — Binding Acceptance"));
        assert!(spec.markdown.contains(&format!("OPEN {phase} handoff")));
        assert!(spec.markdown.contains("Problem: The prior round"));
        assert!(spec.markdown.contains("Next human step: Repair the parser"));
    }
}

#[test]
fn retry_handoff_errors_are_typed_and_fail_closed() {
    let scope = tid(22);
    let absent = prompt();
    assert!(matches!(
        extract_open_retry_handoff(&absent, &scope),
        Err(RetryHandoffError::NotFound { .. })
    ));

    let first = prompt_with_handoff(&scope, "TEST");
    let ambiguous = format!(
            "{first}\n#### Retry Handoff — {scope} / AUDIT\n\n- Status: OPEN\n- Problem: A second open handoff.\n- Next human step: Resolve the ambiguity.\n"
        );
    assert!(matches!(
        extract_open_retry_handoff(&ambiguous, &scope),
        Err(RetryHandoffError::Ambiguous { .. })
    ));

    let malformed = format!(
            "## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {scope} / IMPLEMENT\n\n- Status: OPEN\n- Problem: Missing the next step.\n"
        );
    assert!(matches!(
        extract_open_retry_handoff(&malformed, &scope),
        Err(RetryHandoffError::Malformed { .. })
    ));

    let invalid_phase = prompt_with_handoff(&scope, "VERIFY");
    assert!(matches!(
        extract_open_retry_handoff(&invalid_phase, &scope),
        Err(RetryHandoffError::Malformed { .. })
    ));

    let invalid_heading = format!(
        "## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {scope}\n\n- Status: OPEN\n"
    );
    assert!(matches!(
        extract_open_retry_handoff(&invalid_heading, &scope),
        Err(RetryHandoffError::Malformed { .. })
    ));
}

#[test]
fn open_implement_handoff_wins_over_one_test_or_audit_handoff() {
    let scope = tid(24);
    let implement = prompt_with_handoff(&scope, "IMPLEMENT");
    for other in ["TEST", "AUDIT"] {
        let pair = format!(
                "{implement}\n#### Retry Handoff — {scope} / {other}\n\n- Status: OPEN\n- Problem: The other open handoff.\n- Next human step: Ignore for now.\n"
            );
        let handoff = extract_open_retry_handoff(&pair, &scope).unwrap();
        assert_eq!(handoff.origin_phase, "IMPLEMENT");
        assert!(handoff.problem.contains("parser contract"));

        let reversed = format!(
                "#### Retry Handoff — {scope} / {other}\n\n- Status: OPEN\n- Problem: The other open handoff.\n- Next human step: Ignore for now.\n\n{implement}"
            );
        let handoff = extract_open_retry_handoff(&reversed, &scope).unwrap();
        assert_eq!(handoff.origin_phase, "IMPLEMENT");
    }

    let two_implement = format!(
            "{implement}\n#### Retry Handoff — {scope} / IMPLEMENT\n\n- Status: OPEN\n- Problem: A second implement handoff.\n- Next human step: Resolve the ambiguity.\n"
        );
    assert!(matches!(
        extract_open_retry_handoff(&two_implement, &scope),
        Err(RetryHandoffError::Ambiguous { .. })
    ));

    let test_and_audit = format!(
            "## Status\n\n### Handoff Notes\n\n#### Retry Handoff — {scope} / TEST\n\n- Status: OPEN\n- Problem: A test handoff.\n- Next human step: Fix the test.\n\n#### Retry Handoff — {scope} / AUDIT\n\n- Status: OPEN\n- Problem: An audit handoff.\n- Next human step: Fix the audit.\n"
        );
    assert!(matches!(
        extract_open_retry_handoff(&test_and_audit, &scope),
        Err(RetryHandoffError::Ambiguous { .. })
    ));
}

#[test]
fn non_fix_mode_ignores_handoffs_and_preserves_rendering() {
    let scope = tid(23);
    let ordinary =
        format!("## Tasks\n\n- [ ] **{scope}** — Repair `crates/pipeline/src/task_spec.rs`.\n");
    let with_handoff = prompt_with_handoff(&scope, "TEST");
    let ordinary_spec = assemble_task_spec(&base_input(&ordinary, &scope, "implement")).unwrap();
    let handoff_spec = assemble_task_spec(&base_input(&with_handoff, &scope, "implement")).unwrap();
    assert_eq!(ordinary_spec, handoff_spec);
}

#[test]
fn assemble_renders_explicit_contract_body_inline_exactly_once() {
    let body = prompt();
    let scope = tid(3);
    let contract = "# Golem Implementer\n\nDo the thing carefully.\n";
    let mut input = base_input(&body, &scope, "implement");
    input.agent_contract_body = Some(contract);
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(
        spec.markdown.matches("## Agent Contract").count(),
        1,
        "Agent Contract header must appear exactly once"
    );
    assert_eq!(
        spec.markdown.matches("Golem Implementer").count(),
        1,
        "contract body must be inlined exactly once"
    );
    assert!(spec.markdown.contains("Do the thing carefully."));
    assert!(!spec.markdown.contains("Follow the instructions in:"));
    assert!(!spec.markdown.contains("golem-implementer.agent.md"));
}

// No body supplied → legacy file-reference rendering is
// preserved unchanged.
#[test]
fn assemble_falls_back_to_file_reference_when_no_body_supplied() {
    let body = prompt();
    let scope = tid(3);
    let input = base_input(&body, &scope, "implement");
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
    assert!(spec.markdown.contains(
        "Follow the instructions in: `plugins/gal-core/agents/golem-implementer.agent.md`"
    ));
    assert!(spec.markdown.contains("## Writing Quality"));
    assert!(spec
        .markdown
        .contains("`plugins/gal-core/conventions/writing-quality.md`"));
    assert!(spec.markdown.contains(
            "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home."
        ));
}

#[test]
fn assemble_includes_writing_quality_without_convention_hints_or_contract_body() {
    let body = prompt();
    let scope = tid(3);
    let mut input = base_input(&body, &scope, "implement");
    input.convention_hints = None;
    input.agent_contract_body = None;
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
    assert_eq!(
        spec.markdown
            .matches("`plugins/gal-core/conventions/writing-quality.md`")
            .count(),
        1
    );
    assert!(spec.markdown.contains(
            "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home."
        ));
    assert!(!spec.markdown.contains("## Convention Files"));
    assert_eq!(spec.byte_len, spec.markdown.len());
}

#[test]
fn assemble_writing_quality_hints_present_contract_present() {
    let body = prompt();
    let scope = tid(3);
    let mut input = base_input(&body, &scope, "implement");
    input.convention_hints = Some("plugins/gal-core/conventions/rust.md");
    input.agent_contract_body = Some("# Inlined Implementer Contract\n");
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
    assert_eq!(
        spec.markdown
            .matches("`plugins/gal-core/conventions/writing-quality.md`")
            .count(),
        1
    );
    assert!(spec.markdown.contains(
            "For every human-facing message and durable prose, including progress, self-review the unsent draft in-process for accuracy and readability. Use an available configured checker on that draft. Write for the actual recipient and retain needed background. Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms. Put accuracy before clarity and clarity before brevity. Allow at most two repairs with rechecks and semantic rollback. With advisory findings only, use the last meaning-preserving draft. Required gates block on hard findings or operational failure, not advisory findings alone unless explicitly required. Disclose optional checker failure once unless availability or delivery impact changes. Do not recursively lint checker-status messages or assign a reviewer per message. Read `plugins/gal-core/conventions/writing-quality.md` when that source file exists. Otherwise read the writing-quality.md section in `~/.gal/plugins/gal/rules/gal.md` for the full neutral contract. Expand `~` to the current user home."
        ));
    assert!(spec.markdown.contains("## Convention Files"));
    assert!(spec
        .markdown
        .contains("- plugins/gal-core/conventions/rust.md"));
    assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
    assert!(spec.markdown.contains("# Inlined Implementer Contract"));
    assert!(!spec.markdown.contains("Follow the instructions in:"));
    assert_eq!(spec.byte_len, spec.markdown.len());
    assert_eq!(
        spec.exceeds_size_target,
        spec.byte_len > SPEC_SIZE_TARGET_BYTES
    );
}

#[test]
fn assemble_writing_quality_hints_present_contract_absent() {
    let body = prompt();
    let scope = tid(3);
    let mut input = base_input(&body, &scope, "test");
    input.convention_hints =
        Some("plugins/gal-core/conventions/rust.md; plugins/gal-core/conventions/token-budget.md");
    input.agent_contract_body = None;
    let receipt = format!(".dev/pipeline/feat-x/{scope}/{scope}-test.receipt.md");
    input.receipt_path = Some(&receipt);
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
    assert_eq!(
        spec.markdown
            .matches("`plugins/gal-core/conventions/writing-quality.md`")
            .count(),
        1
    );
    assert!(spec.markdown.contains("## Convention Files"));
    assert!(spec
        .markdown
        .contains("- plugins/gal-core/conventions/rust.md"));
    assert!(spec
        .markdown
        .contains("- plugins/gal-core/conventions/token-budget.md"));
    assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
    assert!(spec
        .markdown
        .contains("Follow the instructions in: `plugins/gal-core/agents/golem-tester.agent.md`"));
    assert!(spec.markdown.contains(&receipt));
    assert_eq!(spec.byte_len, spec.markdown.len());
    assert_eq!(
        spec.exceeds_size_target,
        spec.byte_len > SPEC_SIZE_TARGET_BYTES
    );
}

#[test]
fn assemble_writing_quality_hints_absent_contract_present() {
    let body = prompt();
    let scope = tid(3);
    let mut input = base_input(&body, &scope, "audit");
    input.convention_hints = None;
    input.agent_contract_body = Some("# Auditor Contract Body\nAudit carefully.\n");
    let receipt = format!(".dev/pipeline/feat-x/{scope}/{scope}-audit.receipt.md");
    input.receipt_path = Some(&receipt);
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
    assert_eq!(
        spec.markdown
            .matches("`plugins/gal-core/conventions/writing-quality.md`")
            .count(),
        1
    );
    assert!(!spec.markdown.contains("## Convention Files"));
    assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
    assert!(spec.markdown.contains("# Auditor Contract Body"));
    assert!(!spec.markdown.contains("Follow the instructions in:"));
    assert!(spec.markdown.contains(&receipt));
    assert_eq!(spec.byte_len, spec.markdown.len());
    assert_eq!(
        spec.exceeds_size_target,
        spec.byte_len > SPEC_SIZE_TARGET_BYTES
    );
}

#[test]
fn assemble_writing_quality_hints_absent_contract_absent() {
    let body = prompt();
    let scope = tid(3);
    let mut input = base_input(&body, &scope, "audit");
    input.convention_hints = None;
    input.agent_contract_body = None;
    let receipt = format!(".dev/pipeline/feat-x/{scope}/{scope}-audit.receipt.md");
    input.receipt_path = Some(&receipt);
    let spec = assemble_task_spec(&input).unwrap();

    assert_eq!(spec.markdown.matches("## Writing Quality").count(), 1);
    assert_eq!(
        spec.markdown
            .matches("`plugins/gal-core/conventions/writing-quality.md`")
            .count(),
        1
    );
    assert!(!spec.markdown.contains("## Convention Files"));
    assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
    assert!(spec
        .markdown
        .contains("Follow the instructions in: `plugins/gal-core/agents/golem-auditor.agent.md`"));
    assert!(spec.markdown.contains(&receipt));
    assert_eq!(spec.byte_len, spec.markdown.len());
    assert_eq!(
        spec.exceeds_size_target,
        spec.byte_len > SPEC_SIZE_TARGET_BYTES
    );
}

#[test]
fn assemble_writing_quality_matrix_all_phases_and_combinations_preserves_boundaries() {
    let body = prompt();
    let scope = tid(3);
    let phases = ["implement", "test", "audit"];
    let hints_options = [Some("plugins/gal-core/conventions/rust.md"), None];
    let contract_options = [Some("# Custom Inlined Contract\n"), None];

    for phase in phases {
        for hints in hints_options {
            for contract in contract_options {
                let receipt_file =
                    format!(".dev/pipeline/feat-x/{scope}/{scope}-{phase}.receipt.md");
                let mut input = base_input(&body, &scope, phase);
                input.convention_hints = hints;
                input.agent_contract_body = contract;
                if phase == "test" || phase == "audit" {
                    input.receipt_path = Some(&receipt_file);
                }

                let spec = assemble_task_spec(&input).unwrap();

                assert_eq!(
                        spec.markdown.matches("## Writing Quality").count(),
                        1,
                        "phase={phase}, hints={hints:?}, contract={contract:?}: must have exactly 1 Writing Quality header"
                    );
                assert_eq!(
                        spec.markdown
                            .matches("`plugins/gal-core/conventions/writing-quality.md`")
                            .count(),
                        1,
                        "phase={phase}, hints={hints:?}, contract={contract:?}: must have exactly 1 canonical convention pointer"
                    );
                assert!(spec.markdown.contains(
                        "Ground facts in the prompt, supplied materials, or actual task tool observations. Compare each material factual assertion in the unsent draft with specific available support; remove or qualify unsupported claims. Missing completion evidence does not mean work never started. Honor artifact-only requests unless a higher-priority host instruction requires otherwise. Distinguish inference, assumptions, suggestions, placeholders, and future commitments. Preserve meaning, protected spans, and project terms."
                    ));

                for obligation in [
                        "including progress",
                        "when that source file exists. Otherwise",
                        "~/.gal/plugins/gal/rules/gal.md",
                        "Expand `~` to the current user home",
                        "self-review the unsent draft in-process",
                        "Use an available configured checker on that draft",
                        "actual recipient",
                        "at most two repairs with rechecks and semantic rollback",
                        "With advisory findings only, use the last meaning-preserving draft",
                        "hard findings or operational failure",
                        "not advisory findings alone unless explicitly required",
                        "Disclose optional checker failure once unless availability or delivery impact changes",
                        "Do not recursively lint checker-status messages or assign a reviewer per message",
                    ] {
                        assert!(
                            spec.markdown.contains(obligation),
                            "phase={phase}, hints={hints:?}, contract={contract:?}: missing {obligation}"
                        );
                    }

                assert!(spec
                    .markdown
                    .starts_with(&format!("# Task Spec: {scope} ({phase})\n\n")));
                assert!(spec.markdown.contains("## Dispatched Worker Boundary"));
                assert!(spec.markdown.contains(
                        "**DO NOT run any `gal` subcommand and DO NOT load or execute any workflow `SKILL.md` file.**"
                    ));

                assert!(spec.markdown.contains("## Task Goal"));
                assert!(spec.markdown.contains("Port orchestration"));

                assert!(spec
                    .markdown
                    .contains("## Affected Files (allowlist — modify ONLY these)"));
                assert!(spec.markdown.contains("crates/pipeline/src/lib.rs"));

                assert!(spec.markdown.contains("## Write-Back Instruction"));
                if phase == "test" || phase == "audit" {
                    assert!(spec.markdown.contains(&receipt_file));
                    assert!(spec
                        .markdown
                        .contains("first line MUST be `### [T-NN] YYYY-MM-DD`"));
                } else {
                    assert!(spec.markdown.contains(
                            "Write implementation code changes to the files listed in 'Affected Files'."
                        ));
                }

                if hints.is_some() {
                    assert!(spec.markdown.contains("## Convention Files"));
                    assert!(spec
                        .markdown
                        .contains("- plugins/gal-core/conventions/rust.md"));
                } else {
                    assert!(!spec.markdown.contains("## Convention Files"));
                }

                assert_eq!(spec.markdown.matches("## Agent Contract").count(), 1);
                if let Some(body_text) = contract {
                    assert!(spec.markdown.contains(body_text));
                    assert!(!spec.markdown.contains("Follow the instructions in:"));
                } else {
                    assert!(spec.markdown.contains("Follow the instructions in:"));
                    assert!(spec.markdown.contains(agent_contract_rel(phase)));
                }

                assert!(spec.markdown.contains("## IMPORTANT: Commit Boundary"));
                assert!(spec
                    .markdown
                    .contains("**DO NOT run `git commit` or `git push`.**"));
                assert!(spec
                    .markdown
                    .contains("*This spec is transient — discard after use.*"));

                assert_eq!(spec.byte_len, spec.markdown.len());
                assert_eq!(
                    spec.exceeds_size_target,
                    spec.byte_len > SPEC_SIZE_TARGET_BYTES
                );
            }
        }
    }
}

#[test]
fn assemble_inlines_large_contract_body_without_truncation_for_all_phases() {
    let body = prompt();
    let scope = tid(3);
    let large_contract = "X".repeat(SPEC_SIZE_TARGET_BYTES * 2);
    for phase in ["implement", "test", "audit"] {
        let mut input = base_input(&body, &scope, phase);
        input.receipt_path = Some(".dev/pipeline/fix-x/T-XX/x.log");
        input.agent_contract_body = Some(&large_contract);
        let spec = assemble_task_spec(&input).unwrap();

        assert!(
            spec.markdown.contains(&large_contract),
            "phase {phase}: full contract body must be present, no truncation"
        );
        assert_eq!(spec.byte_len, spec.markdown.len());
        assert!(spec.exceeds_size_target);
    }
}

#[test]
fn affected_file_lines_avoids_substring_collision_when_longer_path_precedes() {
    let prompt_lines = [
        "## Files to Create or Modify",
        "",
        "- `docs/x/readme.md`",
        "- `README.md`",
    ];
    let task_block = ["- Update `README.md`."];
    let lines = affected_file_lines(&prompt_lines, &task_block);
    assert_eq!(
        lines,
        vec!["- `README.md`"],
        "collision fallback resolves to the wrong bullet line"
    );

    let prompt = format!(
            "## Files to Create or Modify\n\n- `docs/x/readme.md`\n- `README.md`\n\n## Tasks\n\n- [ ] **{}** — Update `README.md`.\n",
            tid(101)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(101)),
        vec!["README.md"]
    );
}

#[test]
fn affected_file_lines_resolves_exact_match_in_mirror_order() {
    let prompt_lines = [
        "## Files to Create or Modify",
        "",
        "- `README.md`",
        "- `docs/x/readme.md`",
    ];
    let task_block = ["- Update `docs/x/readme.md`."];
    let lines = affected_file_lines(&prompt_lines, &task_block);
    assert_eq!(
        lines,
        vec!["- `docs/x/readme.md`"],
        "mirror order resolves to correct bullet line"
    );

    let prompt = format!(
            "## Files to Create or Modify\n\n- `README.md`\n- `docs/x/readme.md`\n\n## Tasks\n\n- [ ] **{}** — Update `docs/x/readme.md`.\n",
            tid(102)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(102)),
        vec!["docs/x/readme.md"]
    );
}

// An earlier bullet's OWN subject is a different file, but its post-dash
// prose incidentally names the path a later task actually declares (e.g.
// "pointers to `x.md`"). `.find()` must skip that incidental mention and
// resolve to `x.md`'s own bullet.
#[test]
fn affected_file_lines_ignores_incidental_mention_in_earlier_bullets_prose() {
    let prompt_lines = [
        "## Files to Create or Modify",
        "",
        "- `skill.md` — rewritten with pointers to `manual.md` and to `architecture.md`.",
        "- `architecture.md` — one new subsection for the residual internals.",
    ];
    let task_block = ["- Absorb the residual internals. Files: `architecture.md`."];
    let lines = affected_file_lines(&prompt_lines, &task_block);
    assert_eq!(
            lines,
            vec!["- `architecture.md` — one new subsection for the residual internals."],
            "an incidental post-dash mention in an earlier bullet must not shadow the target's own bullet"
        );

    let prompt = format!(
            "## Files to Create or Modify\n\n- `skill.md` — rewritten with pointers to `manual.md` and to `architecture.md`.\n- `architecture.md` — one new subsection.\n\n## Tasks\n\n- [ ] **{}** — Absorb the residual internals.\n  - Files: `architecture.md`\n",
            tid(103)
        );
    assert_eq!(
        extract_affected_file_paths(&prompt, &tid(103)),
        vec!["architecture.md"]
    );
}

#[test]
fn public_plan_task_parser_enforces_identity_and_boundary_matrix() {
    let id = |n: u32| format!("T-{n:02}");
    let accepted = [
        (format!("  - [ ] {} — title", id(1)), id(1), false),
        (format!("- [x] {}: title", id(2)), id(2), true),
        (format!("- [ ] **{}** title", id(3)), id(3), false),
        (format!("- [ ] {}é title", id(4)), id(4), false),
    ];
    for (line, id, checked) in &accepted {
        let parsed = parse_plan_task_bullet(line).expect("canonical bullet should parse");
        assert_eq!(parsed.id, *id);
        assert_eq!(parsed.checked, *checked);
    }

    for line in [
        format!("- [ ] T-{} title", 1),
        format!("- [ ] T-{:03} title", 1),
        format!("- [ ] {}x title", id(5)),
        format!("- [ ] **{} title", id(6)),
        format!("- [X] {} title", id(7)),
    ] {
        assert!(parse_plan_task_bullet(&line).is_none(), "accepted {line:?}");
    }
}

#[test]
fn canonical_plan_and_generic_assembly_render_identically() {
    let scope = format!("T-{:02}", 1);
    let body = format!(
            "## Files to Create or Modify\n\n- `crates/pipeline/src/lib.rs`\n\n## Tasks\n\n- [ ] {scope} — Update `crates/pipeline/src/lib.rs`.\n  - **Files**: `crates/pipeline/src/lib.rs`\n"
        );
    let input = base_input(&body, &scope, "implement");

    let generic = assemble_task_spec(&input).unwrap();
    let strict = assemble_plan_task_spec(&input).unwrap();

    assert_eq!(strict, generic);
}

#[test]
fn generic_worker_assembly_keeps_scope_receipt_and_commit_clause() {
    let scope = format!("T-{:02}", 2);
    let body = format!("## Tasks\n\n- [ ] {scope} — Verify `crates/pipeline/src/lib.rs`.\n");
    let receipt = format!(".dev/pipeline/example/{scope}/{scope}-test.receipt.md");
    let mut input = base_input(&body, &scope, "test");
    input.receipt_path = Some(&receipt);

    let spec = assemble_task_spec(&input).unwrap();

    assert!(spec
        .markdown
        .starts_with(&format!("# Task Spec: {scope} (test)")));
    assert!(spec.markdown.contains(&receipt));
    assert!(spec
        .markdown
        .contains("**DO NOT run `git commit` or `git push`.**"));
}

fn strict_input<'a>(prompt: &'a str, id: &'a str) -> TaskSpecInput<'a> {
    TaskSpecInput {
        task_scope: id,
        phase: "implement",
        prompt_path: "P",
        prompt_body: prompt,
        generated: "G",
        git_branch: "main",
        git_head: "deadbee",
        convention_hints: None,
        receipt_path: None,
        agent_contract_body: None,
        fix_mode: false,
    }
}

// A task-looking list item that lacks the checkbox (or uses an ordered
// marker or a Unicode hyphen) must not silently join the previous task
// block and widen its allowlist.
#[test]
fn strict_plan_extraction_rejects_task_looking_items_without_valid_checkbox() {
    let id = format!("T-{:02}", 1);
    let n = 2;
    let next = format!("T-{n:02}");
    let neighbors = [
        format!("- {next} — no checkbox `src/forbidden.rs`"),
        format!("- **{next}** — no checkbox `src/forbidden.rs`"),
        format!("* {next} — star, no checkbox `src/forbidden.rs`"),
        format!("1. [ ] {next} — ordered `src/forbidden.rs`"),
        format!("1) {next} — ordered `src/forbidden.rs`"),
        format!("- [ ] T\u{2011}{n:02} — non-breaking hyphen `src/forbidden.rs`"),
        format!("- [ ] T\u{2013}{n:02} — en dash `src/forbidden.rs`"),
        format!("- [ ] t-{n:02} — lowercase `src/forbidden.rs`"),
        format!("- [ ] `{next}` — code-span id `src/forbidden.rs`"),
    ];
    for neighbor in &neighbors {
        let prompt = format!(
                "## Files to Create or Modify\n\n- `src/allowed.rs`\n- `src/forbidden.rs`\n\n## Tasks\n\n- [ ] {id} allowed `src/allowed.rs`\n  - **Files**: `src/allowed.rs`\n{neighbor}\n"
            );
        assert!(
            extract_plan_task_goal(&prompt, &id).is_err(),
            "goal accepted: {neighbor:?}"
        );
        assert!(parse_plan_task_files(&prompt, &id).is_err());
        assert!(
            assemble_plan_task_spec(&strict_input(&prompt, &id)).is_err(),
            "assembly accepted: {neighbor:?}"
        );
    }
}

#[test]
fn strict_plan_extraction_keeps_ordinary_sub_bullets() {
    let id = format!("T-{:02}", 1);
    let other = format!("T-{:02}", 3);
    let prompt = format!(
            "## Tasks\n\n- [ ] {id} — allowed\n  - **Depends on**: {other}.\n  - Tests cover the old t-test helper.\n  1. Step one.\n  - **Files**: `src/allowed.rs`\n"
        );
    let goal = extract_plan_task_goal(&prompt, &id).unwrap();
    assert!(goal.contains("Depends on"));
    assert!(goal.contains("Step one."));
    assert_eq!(
        parse_plan_task_files(&prompt, &id).unwrap(),
        vec!["src/allowed.rs"]
    );
}

#[test]
fn allowlist_rows_skip_fenced_files_sections_and_rows() {
    let id = format!("T-{:02}", 18);
    let prompt = format!(
            "```markdown\n## Files to Create or Modify\n- `src/real.rs` — fenced section\n```\n\n## Files to Create or Modify\n```text\n- `src/real.rs` — fenced row\n```\n- `src/real.rs` — real row\n\n## Tasks\n- [ ] {id} — Update.\n  - **Files**: `src/real.rs`\n"
        );
    let spec = assemble_plan_task_spec(&strict_input(&prompt, &id))
        .unwrap()
        .markdown;
    assert!(spec.contains("- `src/real.rs` — real row"), "{spec}");
    assert!(!spec.contains("fenced section"), "{spec}");
    assert!(!spec.contains("fenced row"), "{spec}");
}

#[test]
fn strict_plan_extraction_rejects_duplicate_selected_identity() {
    let id = format!("T-{:02}", 4);
    let other = format!("T-{:02}", 5);
    let prompt = format!(
            "## Files to Create or Modify\n\n- `src/first.rs`\n- `src/second.rs`\n\n## Tasks\n\n- [x] {id} — first\n  - **Files**: `src/first.rs`\n- [ ] {other} — other\n  - **Files**: `src/other.rs`\n- [ ] **{id}** — second\n  - **Files**: `src/second.rs`\n"
        );
    assert!(extract_plan_task_goal(&prompt, &id).is_err());
    assert!(parse_plan_task_files(&prompt, &id).is_err());
    assert!(assemble_plan_task_spec(&strict_input(&prompt, &id)).is_err());
    assert_eq!(
        parse_plan_task_files(&prompt, &other).unwrap(),
        vec!["src/other.rs"]
    );
}
