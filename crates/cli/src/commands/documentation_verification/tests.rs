use super::*;

const CLAIMS_DOCS_PROMPT: &str = ".dev/plans/documentation.prompt.md";
const CLAIMS_DOCS_TABLE: &str = ".dev/plans/documentation.claims.md";

fn claims_docs_git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "user.name=Fixture",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.hooksPath=no-hooks-here",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn claims_docs_write(repo: &Path, path: &str, text: &str) {
    let path = repo.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An unversioned documentation plan with one open task that declares `files`. `base` holds
/// the files of the base commit beside the plan.
struct ClaimsDocs {
    dir: tempfile::TempDir,
    task: String,
    text: String,
    base: String,
}

impl ClaimsDocs {
    fn claims_docs_open(files: &[&str], base: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let task = trusted_proof_fixture::task_id(1);
        let probe = task.replacen('T', "TP", 1);
        let listed = files
            .iter()
            .map(|file| format!("`{file}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let text = format!(
                "# Documentation fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide describes the feature.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: {listed}\n  - **Change**: Update the guide.\n  - **Acceptance**: `node --version`\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | `node --version` | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
            );
        claims_docs_git(repo, &["init", "-q", "-b", "main"]);
        claims_docs_write(repo, ".gitignore", ".dev/pipeline/\ntarget/\n");
        claims_docs_write(
                repo,
                ".dev/project.md",
                "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n",
            );
        claims_docs_write(repo, CLAIMS_DOCS_PROMPT, &text);
        claims_docs_write(repo, ".dev/plans/documentation.md", &text);
        for (path, content) in base {
            claims_docs_write(repo, path, content);
        }
        if repo.join("Cargo.toml").exists() {
            assert!(std::process::Command::new("cargo")
                .current_dir(repo)
                .args(["generate-lockfile", "--offline"])
                .status()
                .unwrap()
                .success());
        }
        claims_docs_git(repo, &["add", "-A"]);
        claims_docs_git(repo, &["commit", "-q", "-m", "base"]);
        let base = claims_docs_git(repo, &["rev-parse", "HEAD"]);
        claims_docs_git(repo, &["checkout", "-q", "-b", "documentation"]);
        claims_docs_write(
            repo,
            ".dev/pipeline/documentation/preflight.receipt.md",
            "host: none\ndispatch_mode: routed\nrun_id: documentation-run\n",
        );
        let policy = json!({"paths":["docs/"],"command":[["node","--version"]]});
        let content = json!({"documentation_binding":{"candidate_head":base,"integration_head":base,"common_base":base,"policy_sha256":digest(&serde_json::to_vec(&policy).unwrap()),"prompt_snapshot":text,"source_snapshot":text}});
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        store(repo)
            .unwrap()
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: "run".into(),
                operation_id: "fixture".into(),
                run_id: "documentation-run".into(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "pipeline".into(),
                source_kind: "run".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 0,
                content_hash: digest(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
        Self {
            dir,
            task,
            text,
            base,
        }
    }

    fn claims_docs_root(&self) -> &Path {
        self.dir.path()
    }

    fn claims_docs_prompt(&self) -> std::path::PathBuf {
        self.claims_docs_root().join(CLAIMS_DOCS_PROMPT)
    }

    /// Commits `files` and names the new commit as the Task Final Commit.
    fn claims_docs_commit(&self, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            claims_docs_write(self.claims_docs_root(), path, text);
            claims_docs_git(self.claims_docs_root(), &["add", "--", path]);
        }
        claims_docs_git(self.claims_docs_root(), &["commit", "-q", "-m", "change"]);
        let head = claims_docs_git(self.claims_docs_root(), &["rev-parse", "HEAD"]);
        std::fs::write(self.claims_docs_prompt(), self.status_text(&head)).unwrap();
        head
    }

    fn status_text(&self, head: &str) -> String {
        self.text
            .replace(
                "Task Base Commit: pending",
                &format!("Task Base Commit: {}", self.base),
            )
            .replace(
                "Task Final Commit: pending",
                &format!("Task Final Commit: {head}"),
            )
    }

    fn current(&self) -> String {
        std::fs::read_to_string(self.claims_docs_prompt()).unwrap()
    }

    fn claims_docs_eligible(&self) -> bool {
        select_task(
            self.claims_docs_root(),
            &self.claims_docs_prompt(),
            &self.current(),
            &self.task,
        )
        .is_some()
    }

    fn claims_docs_enter(&self) -> Result<bool, String> {
        let custody = super::super::run_state::custody::OperationCustody::acquire(
            self.claims_docs_root(),
            "documentation",
        )
        .unwrap();
        direct_test_entry(
            &custody,
            self.claims_docs_root(),
            &self.claims_docs_prompt(),
            &self.current(),
            &self.task,
        )
    }

    /// Requests the checkpoint, answers it with passing document checks and submits that.
    fn submit(&self) -> Result<bool, String> {
        assert_eq!(self.claims_docs_enter(), Ok(true));
        let root = self.claims_docs_root().join(".dev/pipeline/documentation");
        let action: Value =
            serde_json::from_slice(&std::fs::read(root.join("documentation-action.json")).unwrap())
                .unwrap();
        let checkpoint = &action["checkpoint"];
        let output = "documents checked";
        let receipt = json!({"receipt_id":format!("receipt-{}", checkpoint["revision"]),"checkpoint_id":checkpoint["checkpoint_id"],"revision":checkpoint["revision"],"prompt_sha256":checkpoint["prompt_sha256"],"execution_binding_sha256":checkpoint["execution_binding_sha256"],"commit":checkpoint["commit"],"accepted":true,
                "documentation":{"selection":action["selection"],"checks":[{"check_id":action["selection"]["checks"][0],"command":["node","--version"],"exit_code":0,"output":output,"output_sha256":digest(output.as_bytes())}]}});
        std::fs::write(
            root.join("orchestrator-receipt.json"),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        self.claims_docs_enter()
    }

    fn accepted(&self) -> bool {
        self.claims_docs_root()
            .join(".dev/pipeline/documentation")
            .join(&self.task)
            .join("documentation-accepted.json")
            .exists()
    }

    fn verified(&self) -> Option<Result<String, String>> {
        verified_task(
            self.claims_docs_root(),
            &self.claims_docs_prompt(),
            &self.current(),
            &self.task,
        )
    }
}

/// Runs `body` on a new fixture, inside its directory, and restores the process directory
/// before the fixture is removed.
fn claims_docs_case(files: &[&str], base: &[(&str, &str)], body: impl FnOnce(&ClaimsDocs)) {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let outside = std::env::current_dir().unwrap();
    let plan = ClaimsDocs::claims_docs_open(files, base);
    std::env::set_current_dir(plan.claims_docs_root()).unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&plan)));
    std::env::set_current_dir(outside).unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
fn claims_docs_table(rows: &[(&str, &str, &str, &str)]) -> String {
    let mut table = "| ID | Document | Claim | Code | Proof |\n|---|---|---|---|---|\n".to_owned();
    for (id, range, claim, proof) in rows {
        table.push_str(&format!(
            "| {id} | {range} | {claim} | src/lib.rs | {proof} |\n"
        ));
    }
    table
}

#[test]
fn unified_claims_docs_checkpoint_refuses_every_failed_row_then_accepts_the_repair() {
    let files = ["docs/guide.md", CLAIMS_DOCS_TABLE];
    claims_docs_case(&files, &[("docs/guide.md", "# Guide\n")], |plan| {
        let guide = "# Guide\nIt works.\nIt is fast.\n";
        let table = claims_docs_table(&[(
            "C1",
            "docs/guide.md:2-2",
            "It works.",
            "test: claimed tests::passes",
        )]);
        plan.claims_docs_commit(&[("docs/guide.md", guide), (CLAIMS_DOCS_TABLE, &table)]);
        assert!(plan.claims_docs_eligible());

        assert_eq!(
            plan.submit(),
            Err("documentation claims check failed: \
                     C1: nonexistent test `claimed tests::passes`; \
                     docs/guide.md:3: changed line is not registered"
                .to_owned())
        );
        assert!(!plan.accepted());
        assert!(matches!(plan.verified(), Some(Err(_))));

        let repaired = claims_docs_table(&[
            ("C1", "docs/guide.md:2-2", "It works.", "rationale: design"),
            (
                "C2",
                "docs/guide.md:3-3",
                "It is fast.",
                "rationale: design",
            ),
        ]);
        let head = plan.claims_docs_commit(&[(CLAIMS_DOCS_TABLE, &repaired)]);
        assert!(plan.claims_docs_eligible());
        assert_eq!(plan.submit(), Ok(true));
        assert!(plan.accepted());
        let verified = plan.verified().unwrap().unwrap();
        assert!(verified.ends_with(&head), "{verified}");
    });
}

#[test]
fn unified_claims_docs_only_the_table_of_the_plan_keeps_the_checkpoint() {
    let base = [("docs/guide.md", "# Guide\n")];
    let document = [("docs/guide.md", "# Guide\n\n## More\n")];
    for other in [".dev/plans/other.claims.md", ".dev/notes.md"] {
        // The path changes in the history of the task.
        claims_docs_case(&["docs/guide.md"], &base, |plan| {
            plan.claims_docs_commit(&document);
            assert!(plan.claims_docs_eligible());
            plan.claims_docs_commit(&[(other, "changed\n")]);
            assert!(!plan.claims_docs_eligible(), "{other}");
        });
        // The task declares the path and changes only its document.
        claims_docs_case(&["docs/guide.md", other], &base, |plan| {
            plan.claims_docs_commit(&document);
            assert!(!plan.claims_docs_eligible(), "{other}");
        });
    }
}

#[test]
fn unified_claims_docs_only_english_document_changes_are_checked() {
    // The claims step alone is called, because a submit hashes the test program each time.
    let check = |plan: &ClaimsDocs| {
        let (repo, prompt) = (plan.claims_docs_root(), plan.claims_docs_prompt());
        let selection = select_task(repo, &prompt, &plan.current(), &plan.task).unwrap();
        require_documentation_claims(repo, &prompt, &selection)
    };
    // A failing table does not stop a task that changes no English document.
    let table = claims_docs_table(&[("C1", "docs/guide.md:9-9", "Absent.", "rationale: x")]);
    let base = [("docs/guide.rst", "Guide\n"), (CLAIMS_DOCS_TABLE, &table)];
    claims_docs_case(&["docs/guide.rst"], &base, |plan| {
        plan.claims_docs_commit(&[("docs/guide.rst", "Updated guide\n")]);
        assert_eq!(check(plan), Ok(()));
    });

    // An English change without a table fails each changed line.
    let base = [("docs/guide.md", "# Guide\n")];
    claims_docs_case(&["docs/guide.md"], &base, |plan| {
        plan.claims_docs_commit(&[("docs/guide.md", "# Guide\nIt works.\n")]);
        assert_eq!(
            check(plan),
            Err("documentation claims check failed: \
                     docs/guide.md:2: changed line is not registered"
                .to_owned())
        );
    });
}
#[test]
fn unified_claims_docs_an_earlier_pass_holds_the_cited_row() {
    let lib = [
        "#[cfg(test)]\nmod tests {\n    #[test]\n    ",
        "fn",
        " passes() {}\n}\n",
    ]
    .concat();
    let base = [
            ("docs/guide.md", "# Guide\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"claimed\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            ("src/lib.rs", lib.as_str()),
        ];
    claims_docs_case(&["docs/guide.md", CLAIMS_DOCS_TABLE], &base, |plan| {
        let table = claims_docs_table(&[(
            "C1",
            "docs/guide.md:2-2",
            "It works.",
            "test: claimed tests::passes",
        )]);
        let head = plan.claims_docs_commit(&[
            ("docs/guide.md", "# Guide\nIt works.\n"),
            (CLAIMS_DOCS_TABLE, &table),
        ]);
        let prompt = Path::new(CLAIMS_DOCS_PROMPT);
        // A pass counts for a commit only when the run reads a clean worktree.
        let status = plan.current();
        std::fs::write(plan.claims_docs_prompt(), &plan.text).unwrap();
        let mut selected = super::super::test_engine_selection::Selection::default();
        super::super::test_engine_selection::selection_claims_extend(
            plan.claims_docs_root(),
            Some(prompt),
            &head,
            &mut selected,
        );
        let (_, run) = super::super::test_engine::run_selected(
            plan.claims_docs_root(),
            Some(prompt),
            super::super::test_engine::RunMode::Affected,
            Some(&plan.base),
            Some(&head),
            selected,
            &|_| {},
        )
        .unwrap();
        assert!(run.issues.is_empty(), "{:?}", run.issues);
        std::fs::write(plan.claims_docs_prompt(), status).unwrap();

        assert_eq!(plan.submit(), Ok(true));
        assert!(plan.accepted());
    });
}
#[test]
fn custody_blocks_contender_during_checkpoint_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().to_path_buf();
    let (reached_tx, reached_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let owner_repo = repo.clone();
    let owner = std::thread::spawn(move || {
        let custody =
            super::super::run_state::custody::OperationCustody::acquire(&owner_repo, "guide")
                .unwrap();
        CHECKPOINT_BARRIER.with(|control| *control.borrow_mut() = Some((reached_tx, release_rx)));
        let mut state = CoordinatorState::new_legacy("guide", "prompt", "task", "test");
        state.activate_codex_stop_v1("activation".into()).unwrap();
        state
            .guarded_entry(pipeline::coordinator::ExecutionBinding {
                version: pipeline::coordinator::ExecutionBinding::VERSION,
                binding_scope: "task".into(),
                worktree_root: "worktree".into(),
                executable_path: "executable".into(),
                executable_sha256: "digest".into(),
            })
            .unwrap();
        let selection = DocumentationSelection {
            run_id: "run".into(),
            task_id: "task".into(),
            contract_sha256: "contract".into(),
            task_base: "base".into(),
            task_commit: "head".into(),
            head: "head".into(),
            policy_sha256: "policy".into(),
            checks: vec![],
            commands: vec![],
        };
        create_checkpoint(
            &custody,
            &mut state,
            &owner_repo,
            &owner_repo.join("guide.prompt.md"),
            "task",
            selection,
        )
        .unwrap();
        state.checkpoint.unwrap()
    });
    reached_rx.recv().unwrap();
    assert!(super::super::run_state::custody::OperationCustody::acquire(&repo, "guide").is_err());
    assert!(!repo
        .join(".dev/pipeline/guide/documentation-action.json")
        .exists());
    release_tx.send(()).unwrap();
    let checkpoint = owner.join().unwrap();
    assert!(checkpoint.consumed_receipt_id.is_none());
    assert!(repo
        .join(".dev/pipeline/guide/documentation-action.json")
        .is_file());
    assert!(super::super::run_state::custody::OperationCustody::acquire(&repo, "guide").is_ok());
}

#[test]
fn accepted_documentation_publishes_a_non_model_disposition_and_no_expected() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().to_path_buf();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "fixture@example.invalid"],
        vec!["config", "user.name", "Fixture"],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(&repo)
            .args(&args)
            .status()
            .unwrap()
            .success());
    }
    let task = format!("T-{:02}", 3);
    let text = format!("## Tasks\n- [ ] {task} — docs\n");
    let prompt = repo.join(".dev/plans/docs.prompt.md");
    std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    std::fs::write(&prompt, &text).unwrap();
    let selection = DocumentationSelection {
        run_id: "docs-run".into(),
        task_id: task.clone(),
        contract_sha256: "contract".into(),
        task_base: "base".into(),
        task_commit: "head".into(),
        head: "head".into(),
        policy_sha256: "policy".into(),
        checks: vec![],
        commands: vec![],
    };
    publish(
        &repo,
        &selection,
        "documentation-accepted-fixture",
        "documentation-accepted",
        json!({"accepted": true}),
    )
    .unwrap();
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(&repo, "docs").unwrap();
    let state = CoordinatorState::new_legacy("docs", "prompt", &task, "test");
    publish_documentation_disposition(
        &custody,
        &repo,
        &prompt,
        &text,
        &state,
        &selection,
        "documentation-accepted-fixture",
        &digest(br#"{"accepted":true}"#),
    )
    .unwrap();
    drop(custody);
    let common = pipeline::support::git_dir::git_common_dir_in(&repo).unwrap();
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    let worktree = super::super::usage_capture::evidence_path_text(
        &pipeline::support::worktree_root::resolve_worktree_root(
            &std::fs::canonicalize(&repo).unwrap(),
        ),
    );
    let prompt_text =
        super::super::usage_capture::evidence_path_text(&std::fs::canonicalize(&prompt).unwrap());
    let chains = super::super::usage_capture::read_plan_chains(
        &store,
        "docs-run",
        &worktree,
        &prompt_text,
        &state.plan_scope,
    )
    .unwrap();
    let events = &chains[&(task.clone(), "test".to_string())];
    assert_eq!(events.len(), 1, "no TEST expected record is fabricated");
    assert_eq!(events[0].source_kind, "route-disposition");
    assert_eq!(events[0].content["kind"], "documentation_checkpoint");
    assert_eq!(events[0].content["required"], false);
    assert!(events[0].attempt_id.is_none());
    assert!(events[0].content["expected_event_id"].is_null());
    assert_eq!(
        events[0].content["accepted_evidence_ref"]["event_id"],
        "documentation-accepted-fixture"
    );
    assert!(
        super::super::usage_capture::latest_required(events).is_none(),
        "a documentation disposition is no required model attempt"
    );
}

#[test]
fn legacy_projection_digest_is_judged_mismatched() {
    let task = format!("T-{:02}", 1);
    let text = format!("## Tasks\n- [ ] {task} — guide\n  - **Files**: `docs/guide.rst`\n");
    let current = pipeline::task_spec::immutable_task_digest(&text);
    assert!(current.starts_with("v1:"));
    let legacy = digest(text.as_bytes());
    let make = |contract_sha256: String| DocumentationSelection {
        run_id: "run".into(),
        task_id: "task".into(),
        contract_sha256,
        task_base: "base".into(),
        task_commit: "head".into(),
        head: "head".into(),
        policy_sha256: "policy".into(),
        checks: vec![],
        commands: vec![],
    };
    let err = documentation_selection_matches(&make(current.clone()), &make(legacy))
        .expect_err("an old-format digest is judged mismatched");
    assert_eq!(err, "documentation selection changed");
    assert!(documentation_selection_matches(&make(current.clone()), &make(current)).is_ok());
}

#[test]
fn audit_evidence_reason_gives_the_same_line_for_the_same_reason() {
    let reason = "documentation verification must pass before AUDIT";
    let line = documentation_audit_refusal_line(reason);
    assert_eq!(
            line,
            "gal pipeline: documentation evidence invalid: documentation verification must pass before AUDIT"
        );
    assert_eq!(documentation_audit_refusal_line(reason), line);
}

#[test]
fn raw_diff_requires_safe_modes_and_both_paths() {
    let config = DocumentationConfig {
        paths: vec!["docs/".into()],
        commands: vec![vec!["check".into()]],
    };
    for raw in [
        ":100644 100644 a b M\0docs/guide.rst\0",
        ":100644 100644 a b R100\0docs/old.rst\0docs/new.rst\0",
        ":100644 000000 a 0 D\0docs/old.rst\0",
    ] {
        assert!(documentation_diff_is_safe(raw.as_bytes(), &config));
    }
    for raw in [
        ":100644 100644 a b R100\0docs/old.rst\0src/new.rs\0",
        ":100644 120000 a b M\0docs/guide.rst\0",
        ":100644 100755 a b M\0docs/guide.rst\0",
        ":100644 100644 a b M\0docs/guide.rst",
        ":100644 100644 a b R100\0docs/old.rst\0",
        ":100644 100644 a b X\0docs/guide.rst\0",
    ] {
        assert!(!documentation_diff_is_safe(raw.as_bytes(), &config));
    }
}

#[test]
fn raw_diff_rejects_deleted_paths_outside_documentation_scope() {
    let config = DocumentationConfig {
        paths: vec!["docs/".into()],
        commands: vec![vec!["check".into()]],
    };
    assert!(documentation_diff_is_safe(
        b":100644 000000 a 0 D\0docs/old.rst\0",
        &config
    ));
    assert!(!documentation_diff_is_safe(
        b":100644 000000 a 0 D\0src/reader.rs\0",
        &config
    ));
}

#[test]
fn portable_commands_reject_shell_syntax_and_preserve_arguments() {
    assert_eq!(
        portable_command("node  check.mjs\t--required"),
        Some(vec!["node".into(), "check.mjs".into(), "--required".into()])
    );
    for command in [
        "",
        "node 'check.mjs'",
        "node \"check.mjs\"",
        "check > out",
        "check < in",
        "check | other",
        "check && other",
        "check; other",
        "check $HOME",
        "check %TEMP%",
        "check $(other)",
        "check `other`",
        "check docs\\guide",
        "check\nother",
        "check #comment",
        "check &",
        "CHECK_MODE=docs node check.mjs",
        "for item in docs",
        "exit 0",
        "return 0",
        "cd docs",
        ": docs",
        ". check.sh",
        "EXIT 0",
    ] {
        assert!(portable_command(command).is_none(), "{command}");
    }
    assert!(declared_commands("`check docs` > output", false).is_none());
    assert!(declared_commands("`check docs` && `check docs`", false).is_none());
    assert!(declared_commands("`check docs` trailing words", false).is_none());
}

const TRUSTED_PROOF_ARGV: &str = "node tools/writing/check.mjs --required";

fn trusted_proof_repo(commands: &[&str]) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".dev")).unwrap();
    let config = serde_json::json!({"documentation":{"paths":["docs/"], "command": commands}});
    let project = format!("<!-- gal:authoritative-check -->\n```json\n{config}\n```\n");
    std::fs::write(temp.path().join(".dev/project.md"), project).unwrap();
    temp
}

#[test]
fn trusted_proof_command_span_is_stripped_and_plain_line_is_kept() {
    let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
    let predicate = trusted_proof_command_predicate(temp.path());
    assert!(predicate(TRUSTED_PROOF_ARGV));
    let spanned = format!("- Acceptance: `{TRUSTED_PROOF_ARGV}`");
    let plain = format!("- Acceptance: {TRUSTED_PROOF_ARGV}");
    assert_eq!(without_trusted_proof_spans(temp.path(), &spanned), plain);
    assert_eq!(without_trusted_proof_spans(temp.path(), &plain), plain);
    assert!(!without_trusted_proof_spans(temp.path(), &spanned).contains('`'));
}

#[test]
fn trusted_proof_command_mixed_fixture_keeps_normal_and_spaced_paths() {
    let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
    let text = format!(
        "- Files: `crates/a/b.rs`, `docs/my guide.md`, `{TRUSTED_PROOF_ARGV}`\n\
             - Acceptance: `{TRUSTED_PROOF_ARGV}`\n"
    );
    let stripped = without_trusted_proof_spans(temp.path(), &text);
    assert!(stripped.contains("`crates/a/b.rs`"));
    assert!(stripped.contains("`docs/my guide.md`"));
    assert!(!stripped.contains(&format!("`{TRUSTED_PROOF_ARGV}`")));
    assert_eq!(stripped.matches(TRUSTED_PROOF_ARGV).count(), 2);
    assert_eq!(stripped.matches('`').count(), 4);
}

#[test]
fn trusted_proof_command_rejects_untrusted_inputs() {
    let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
    let predicate = trusted_proof_command_predicate(temp.path());
    for untrusted in [
        "node tools/writing/check.mjs --required --extra",
        "node tools/writing/check.mjs --required && node other.mjs",
        "node tools/writing/other.mjs --required",
    ] {
        assert!(!predicate(untrusted), "{untrusted}");
    }
    let missing = tempfile::tempdir().unwrap();
    assert!(!trusted_proof_command_predicate(missing.path())(
        TRUSTED_PROOF_ARGV
    ));
}

#[test]
fn trusted_proof_command_structure_map_stays_protected() {
    let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
    let path = "docs/structure/structure-map.ndjson";
    let text = format!("- Files: `{path}`");
    assert_eq!(without_trusted_proof_spans(temp.path(), &text), text);
    assert!(!documentation_path_matches("docs/", path));
}

#[test]
fn trusted_proof_command_code_task_text_is_unchanged() {
    let temp = trusted_proof_repo(&[TRUSTED_PROOF_ARGV]);
    let text = "- Acceptance: `cargo test -p gal-cli --bin gal` and `cargo test -p gal-cli`\n";
    assert_eq!(without_trusted_proof_spans(temp.path(), text), text);
}

fn declared_from(field: &[&str]) -> Option<Vec<String>> {
    let task = format!("T-{:02}", 1);
    let plan = format!("## Tasks\n- [ ] {task} work\n  {}\n", field.join("\n  "));
    declared_paths(&plan, &task, field)
}

#[test]
fn file_declarations_require_complete_unique_path_spans() {
    assert_eq!(
        declared_from(&["- **Files**:", "  - `docs/guide.rst`, `README.md`"]),
        Some(vec!["docs/guide.rst".into(), "README.md".into()])
    );
    for field in [
        "- **Files**: docs/guide.rst",
        "- **Files**: `docs/guide.rst`, src/main.rs",
        "- **Files**: `docs/guide.rst`, `docs/guide.rst`",
        "- **Files**: `docs/guide.rst",
    ] {
        assert!(declared_from(&[field]).is_none(), "{field}");
    }
}

#[test]
fn canonical_gate_declared_paths_only_refuse_more_than_the_parser() {
    assert_eq!(
        declared_from(&["- **Files**: `docs/guide.rst`"]),
        Some(vec!["docs/guide.rst".into()])
    );
    for field in [
        "- **Files**: `docs/guide.rst`: the guide",
        "- **Files**: `docs/guide.rst`, `docs/guide.rst`",
        "- **Files**: `docs/guide.rst`, `Docs/Guide.rst`",
        "- **Files**: `docs/{guide,other}.rst`",
        "- **Files**: `docs/{guide}.rst`",
        "- **Files**: `docs/{.rst`",
        "- **Files**: ` docs/guide.rst `",
        "- Files: `docs/guide.rst`",
    ] {
        assert!(declared_from(&[field]).is_none(), "{field}");
    }
}

#[test]
fn documentation_config_does_not_replace_legacy_authoritative_commands() {
    let project = "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test --workspace\",\"cargo clippy --workspace\"],\"documentation\":{\"paths\":[\"README.md\"],\"command\":[\"node check.mjs\"]}}\n```";
    assert_eq!(
        pipeline::doc_config::locate_authoritative_commands(project),
        Some(vec![
            "cargo test --workspace".into(),
            "cargo clippy --workspace".into()
        ])
    );
    assert_eq!(
        parse_documentation_config(project).unwrap().commands,
        vec![vec!["node".to_string(), "check.mjs".to_string()]]
    );
}

/// A guarded documentation run whose one task was accepted through the production checkpoint
/// flow, then ended as a verified goal and archived.
struct ArchivedDocsFixture {
    _repo: tempfile::TempDir,
    root: std::path::PathBuf,
    prompt: std::path::PathBuf,
    scope: std::path::PathBuf,
    text: String,
    base: String,
    task: String,
}

/// Runs a test body that changes the process directory, under the shared lock, and restores
/// the directory even when the body panics.
fn in_restored_directory(body: impl FnOnce()) {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let original = std::env::current_dir().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
    std::env::set_current_dir(original).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn archived_docs_git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

impl ArchivedDocsFixture {
    fn accepted_run(outcome: &str) -> Self {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        let root =
            std::path::PathBuf::from(super::super::pipeline_execution::binding_path_text(&root));
        let git = |args: &[&str]| archived_docs_git(&root, args);
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "core.autocrlf", "false"]);
        for directory in [".dev/plans", "docs"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        std::fs::write(root.join(".gitignore"), ".dev/pipeline/\n.dev/reports/\n").unwrap();
        std::fs::write(root.join(".dev/project.md"), "<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test\"],\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"node --version\"]}}\n```\n").unwrap();
        std::fs::write(root.join("docs/guide.rst"), "Original guide\n").unwrap();
        let task = format!("T-{:02}", 1);
        let probe = task.replacen('T', "TP", 1);
        let text = format!(
                "# Documentation fixture\n\n## Goal\nUpdate the guide.\n\n## Success Criteria\nThe guide describes the feature.\n\n## Tasks\n\n- [ ] {task} — Update the guide\n  - **Verification Impact**: {{\"contract_docs\":true,\"code_logic\":false,\"cli_surface\":false,\"cross_boundary\":false}}\n  - **Files**: `docs/guide.rst`\n  - **Change**: Update the guide.\n  - **Acceptance**: `node --version`\n\n## Verification Map\n\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task} | contract-doc | `node --version` | pass | ORCHESTRATOR | command output |\n\n## Test Plan\n\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {probe} | documentation | Check the guide | {task} |\n\n## Status\n\nWorkflow: IMPLEMENT\nCurrent Task: {task}\nTask Base Commit: pending\nTask Final Commit: pending\nTest Retry Count: 0\nReview Retry Count: 0\n"
            );
        let prompt = root.join(".dev/plans/documentation.prompt.md");
        std::fs::write(&prompt, &text).unwrap();
        std::fs::write(prompt.with_file_name("documentation.md"), &text).unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "fixture base"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "documentation"]);
        std::fs::write(root.join("docs/guide.rst"), "Updated guide\n").unwrap();
        git(&["add", "docs/guide.rst"]);
        git(&["commit", "-q", "-m", "update guide"]);
        let head = git(&["rev-parse", "HEAD"]);
        let started = text
            .replace(
                "Task Base Commit: pending",
                &format!("Task Base Commit: {base}"),
            )
            .replace(
                "Task Final Commit: pending",
                &format!("Task Final Commit: {head}"),
            );
        std::fs::write(&prompt, &started).unwrap();
        let scope = root.join(".dev/pipeline/documentation");
        std::fs::create_dir_all(&scope).unwrap();
        let preflight = scope.join("preflight.receipt.md");
        std::fs::write(
            &preflight,
            "run_id: docs-run\nhost: none\ndispatch_mode: routed\n",
        )
        .unwrap();
        let policy = json!({"paths":["docs/"],"command":[["node","--version"]]});
        let content = json!({"git_base":base,"documentation_binding":{"candidate_head":base,
                "integration_head":base,"common_base":base,
                "policy_sha256":digest(&serde_json::to_vec(&policy).unwrap()),
                "prompt_snapshot":text,"source_snapshot":text}});
        store(&root)
            .unwrap()
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: "run".into(),
                operation_id: "fixture".into(),
                run_id: "docs-run".into(),
                plan_generation: None,
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "pipeline".into(),
                source_kind: "run".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 0,
                content_hash: digest(&serde_json::to_vec(&content).unwrap()),
                content,
            })
            .unwrap();
        std::env::set_current_dir(&root).unwrap();

        let executable = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .unwrap();
        let binding = super::super::run_state::run_binding::coordinator_execution_binding(
            "documentation",
            &std::fs::canonicalize(&root).unwrap(),
            &executable,
        )
        .unwrap();
        let mut state = CoordinatorState::new_legacy(
            "documentation",
            digest(started.as_bytes()),
            &task,
            "test",
        );
        state.activate_codex_stop_v1("activation".into()).unwrap();
        state.guarded_entry(binding.clone()).unwrap();
        let custody =
            super::super::run_state::custody::OperationCustody::acquire(&root, "documentation")
                .unwrap();
        assert!(request_checkpoint(&custody, &mut state, &root, &prompt, &started, &task).unwrap());
        let checkpoint = state.checkpoint.clone().unwrap();
        let selection = select_task(&root, &prompt, &started, &task).unwrap();
        let checks = selection
            .checks
            .iter()
            .flat_map(|check| {
                selection.commands.iter().map(|command| DocumentationCheck {
                    check_id: check.clone(),
                    command: command.clone(),
                    exit_code: 0,
                    output: "v1".into(),
                    output_sha256: digest(b"v1"),
                })
            })
            .collect();
        let evidence = DocumentationEvidence { selection, checks };
        let receipt = CheckpointReceipt {
            receipt_id: "docs-receipt".into(),
            checkpoint_id: checkpoint.checkpoint_id.clone(),
            revision: checkpoint.revision,
            prompt_sha256: checkpoint.prompt_sha256.clone(),
            execution_binding_sha256: checkpoint.execution_binding_sha256.clone(),
            commit: checkpoint.commit.clone(),
            accepted: true,
        };
        let raw = serde_json::to_vec(&json!({"documentation":evidence.value()})).unwrap();
        submit_checkpoint(&custody, &mut state, &scope, receipt, &raw, &head).unwrap();
        drop(custody);
        std::fs::write(
            scope.join("coordinator.json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();

        let finished = started.replace(
            &format!("- [ ] {task} — Update the guide"),
            &format!("- [x] {task} — Update the guide *({})*", &head[..9]),
        );
        std::fs::write(&prompt, &finished).unwrap();
        git(&["add", ".dev/plans"]);
        git(&["commit", "-q", "-m", "record task"]);
        let verified = git(&["rev-parse", "HEAD"]);
        let coordinator = std::fs::canonicalize(scope.join("coordinator.json")).unwrap();
        let envelope = format!(
                "binding_scope: coordinator:documentation\nexecution_binding_sha256: {}\nexecutable_path: {}\nexecutable_sha256: {}\nplan_scope: documentation\ncoordinator_path: {}\n",
                binding.digest().unwrap(),
                binding.executable_path,
                binding.executable_sha256,
                coordinator.to_string_lossy().replace('\\', "/"),
            );
        std::fs::write(
            &preflight,
            format!("{envelope}run_id: docs-run\nhost: none\ndispatch_mode: routed\n"),
        )
        .unwrap();
        let commit = state
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.commit.clone())
            .unwrap_or_else(|| "none".into());
        std::fs::write(
                scope.join("pipeline-handback-check.receipt.md"),
                format!(
                    "{envelope}decision: goal-verified\nvoluntary_response_authorized: true\nhead: {verified}\ncoordinator_revision: {}\ncoordinator_commit: {commit}\n",
                    state.revision
                ),
            )
            .unwrap();
        super::super::report_capture::associate_run(
            &root.join(".git"),
            &preflight,
            "docs-run",
            "op-docs",
        )
        .unwrap();
        super::super::report_capture::record_pipeline_terminal(&root, &prompt, "docs-run", outcome)
            .unwrap();
        super::super::report_capture::assemble_run_archive(
            &root,
            &super::super::report_capture::ArchiveIdentity::Run("docs-run".into()),
        )
        .unwrap();
        Self {
            _repo: repo,
            root,
            prompt,
            scope,
            text: finished,
            base,
            task,
        }
    }

    /// Everything that a documentation consumer reads about the ended run.
    fn consumer_view(&self) -> Vec<String> {
        let pin = crate::commands::report_capture::read_verification_pin(&self.prompt);
        let selection = select_finalize(&self.root, &self.prompt, &self.text);
        let history = integration_history_commands(
            &self.root,
            &self.prompt,
            &self.text,
            "main",
            &self.base,
            &self.base,
        );
        vec![
            format!("{pin:?}"),
            format!("{selection:?}"),
            format!("{history:?}"),
        ]
    }

    fn envelope(&self) -> Result<pipeline::receipt::ReceiptEnvelope, String> {
        super::super::report_capture::receipt_envelope(Some("coordinator:documentation"), None)
    }

    fn terminal_record_files(&self) -> Vec<std::path::PathBuf> {
        let mut pending = vec![self.root.join(".git/gal/evidence/v1/docs-run")];
        let mut found = Vec::new();
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("pipeline-terminal."))
                {
                    found.push(path);
                }
            }
        }
        found.sort();
        found
    }

    fn assert_custody_refused(&self, reason: &str) {
        let error = self.envelope().expect_err(reason);
        assert!(error.contains(reason), "{reason}: {error}");
        let selection = select_finalize(&self.root, &self.prompt, &self.text);
        assert!(selection.is_err(), "{reason}: {selection:?}");
        assert_eq!(
            crate::commands::report_capture::read_verification_pin(&self.prompt),
            Err(pipeline::preflight_pin::PinError::Unparseable),
            "{reason}"
        );
    }
}

#[test]
fn report_reader_documentation_consumers_agree_after_scope_removal() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        let before = fixture.consumer_view();
        assert!(before[1].contains("route: \"documentation\""), "{before:?}");
        assert!(before[2].starts_with("Ok("), "{before:?}");
        let live = fixture.envelope().unwrap();
        let receipt = std::fs::read_to_string(fixture.scope.join("preflight.receipt.md")).unwrap();
        let identity =
            super::super::report_capture::runtime_receipt_identity(&fixture.prompt, &fixture.root)
                .unwrap();

        std::fs::remove_dir_all(&fixture.scope).unwrap();
        assert_eq!(fixture.consumer_view(), before);
        let archived = fixture.envelope().unwrap();
        let citation = archived.success_handoff.clone().unwrap();
        assert_eq!(live.success_handoff, None);
        assert_eq!(
            pipeline::receipt::ReceiptEnvelope {
                success_handoff: None,
                rebind: None,
                ..archived.clone()
            },
            live
        );
        // The receipt from the live scope and a later bound receipt both verify.
        super::super::report_capture::verify_receipt_envelope(&receipt, &archived).unwrap();
        let later =
            super::super::finalize_check::bind_receipt("later: gate".into(), &archived).unwrap();
        assert!(later.contains(&format!("success_handoff_sha256: {citation}")));
        let forged = later.replace(&citation, &"0".repeat(64));
        assert!(super::super::report_capture::verify_receipt_envelope(&forged, &archived).is_err());
        assert_eq!(
            super::super::report_capture::runtime_receipt_identity(&fixture.prompt, &fixture.root,)
                .unwrap(),
            format!("{identity}success_handoff_sha256: {citation}\n")
        );
        assert!(!fixture.scope.exists());
    });
}

#[test]
fn report_reader_live_pin_refuses_what_verification_pin_still_reads() {
    use crate::commands::report_capture::read_verification_pin;
    use crate::commands::run_state::preflight_pin::read_pin;
    use pipeline::preflight_pin::PinError;
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        let live = read_pin(&fixture.prompt).unwrap();
        let accepted =
            || verified_task(&fixture.root, &fixture.prompt, &fixture.text, &fixture.task);
        assert!(matches!(accepted(), Some(Ok(_))));

        std::fs::remove_dir_all(&fixture.scope).unwrap();
        assert_eq!(read_pin(&fixture.prompt), Err(PinError::Missing));
        assert_eq!(read_verification_pin(&fixture.prompt), Ok(live));
        // The per-task reader drives AUDIT and TEST, so an ended run gives it nothing.
        assert!(accepted().is_none(), "{:?}", accepted());
        assert!(!fixture.scope.exists());
    });
}

const ARCHIVED_REVIEW_PHASE: &str = "finalize-review";

/// Run identity that `required_scope` gives one dispatch of the fixture plan.
fn archived_required_run(
    fixture: &ArchivedDocsFixture,
    kind: &str,
    id: &str,
    phase: &str,
) -> Result<String, String> {
    let custody = super::super::run_state::custody::OperationCustody::acquire(
        &fixture.root,
        "documentation",
    )?;
    crate::commands::required_scope::required_scope(
        &custody,
        &fixture.root,
        &fixture.prompt,
        kind,
        id,
        phase,
    )
    .map(|scope| scope.key.run_id)
}

fn archived_finalize_review_run(fixture: &ArchivedDocsFixture) -> Result<String, String> {
    archived_required_run(
        fixture,
        "lifecycle",
        ARCHIVED_REVIEW_PHASE,
        ARCHIVED_REVIEW_PHASE,
    )
}

#[test]
fn finalize_review_scope_reads_the_archived_pin_after_cleanup() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        // The live pin publishes the run binding, as the pipeline run did.
        assert_eq!(archived_finalize_review_run(&fixture).unwrap(), "docs-run");

        std::fs::remove_dir_all(&fixture.scope).unwrap();
        assert_eq!(archived_finalize_review_run(&fixture).unwrap(), "docs-run");
        // The route selection reads the same archived pin.
        let pin =
            crate::commands::report_capture::finalize_review_pin(&fixture.root, &fixture.prompt)
                .unwrap();
        assert_eq!(pin.run_id, "docs-run");
    });
}

#[test]
fn task_scope_never_reads_the_archived_pin_after_cleanup() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        assert_eq!(archived_finalize_review_run(&fixture).unwrap(), "docs-run");

        std::fs::remove_dir_all(&fixture.scope).unwrap();
        let error =
            archived_required_run(&fixture, "task", &fixture.task, "implement").unwrap_err();
        assert!(
            error.contains("absent beside an existing run binding"),
            "{error}"
        );
    });
}

#[test]
fn finalize_review_scope_refuses_an_archive_that_fails_verification() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        assert_eq!(archived_finalize_review_run(&fixture).unwrap(), "docs-run");
        let coordinator = std::fs::read(fixture.scope.join("coordinator.json")).unwrap();
        std::fs::remove_dir_all(&fixture.scope).unwrap();

        let mut advanced: CoordinatorState = serde_json::from_slice(&coordinator).unwrap();
        advanced.revision += 1;
        std::fs::create_dir_all(&fixture.scope).unwrap();
        std::fs::write(
            fixture.scope.join("coordinator.json"),
            serde_json::to_vec(&advanced).unwrap(),
        )
        .unwrap();
        let error = archived_finalize_review_run(&fixture).unwrap_err();
        assert!(error.contains("archived preflight pin"), "{error}");
    });
}

#[test]
fn finalize_review_scope_refuses_a_binding_without_an_archived_pin() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        assert_eq!(archived_finalize_review_run(&fixture).unwrap(), "docs-run");
        std::fs::remove_dir_all(&fixture.scope).unwrap();
        let evidences = fixture.root.join(".dev/reports/evidences");
        for entry in std::fs::read_dir(&evidences).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }

        let error = archived_finalize_review_run(&fixture).unwrap_err();
        assert!(error.contains("archived preflight pin"), "{error}");
    });
}

#[test]
fn finalize_review_scope_refuses_an_archived_pin_of_another_run() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        // Only another run is bound to the plan, so the archived pin names an unbound run.
        // The documentation checkpoint of the fixture bound `docs-run`, so its binding
        // manifests are taken out of the listing first.
        let mut pending = vec![fixture.root.join(".git/gal/evidence/v1")];
        let mut removed = 0;
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("pinned-"))
                {
                    std::fs::remove_file(path).unwrap();
                    removed += 1;
                }
            }
        }
        assert!(removed > 0, "the fixture binds its run");
        let preflight = fixture.scope.join("preflight.receipt.md");
        let archived = std::fs::read_to_string(&preflight).unwrap();
        std::fs::write(
            &preflight,
            archived.replace("run_id: docs-run", "run_id: other-run"),
        )
        .unwrap();
        assert_eq!(archived_finalize_review_run(&fixture).unwrap(), "other-run");
        std::fs::remove_dir_all(&fixture.scope).unwrap();

        let error = archived_finalize_review_run(&fixture).unwrap_err();
        assert!(
            error.contains("archived preflight pin does not match the run binding"),
            "{error}"
        );
        assert!(crate::commands::report_capture::finalize_review_pin(
            &fixture.root,
            &fixture.prompt
        )
        .is_none());
    });
}

#[test]
fn report_reader_refuses_each_broken_custody_without_downgrade() {
    in_restored_directory(|| {
        use super::super::report_capture::read_archived_handoff;
        let fixture = ArchivedDocsFixture::accepted_run("goal-verified");
        let read = |name: &str| std::fs::read_to_string(fixture.scope.join(name)).unwrap();
        let preflight = read("preflight.receipt.md");
        let handback = read("pipeline-handback-check.receipt.md");
        let coordinator = std::fs::read(fixture.scope.join("coordinator.json")).unwrap();
        std::fs::remove_dir_all(&fixture.scope).unwrap();
        let handoff = read_archived_handoff(&fixture.root, "documentation")
            .unwrap()
            .unwrap();
        let name = "pipeline-handback-check.receipt.md";
        handoff.check_receipt(name, &handback).unwrap();
        handoff
            .check_receipt("preflight.receipt.md", &preflight)
            .unwrap();
        for (field, value) in [
            ("head: ", "0000000"),
            ("coordinator_revision: ", "999"),
            ("coordinator_commit: ", "0000000"),
        ] {
            let altered: String = handback
                .lines()
                .map(|line| match line.strip_prefix(field) {
                    Some(_) => format!("{field}{value}\n"),
                    None => format!("{line}\n"),
                })
                .collect();
            assert!(handoff.check_receipt(name, &altered).is_err(), "{field}");
            assert!(
                handoff.check_receipt("later.receipt.md", &altered).is_err(),
                "{field}"
            );
        }
        let other_run = preflight.replace("run_id: docs-run", "run_id: other-run");
        assert!(handoff
            .check_receipt("later.receipt.md", &other_run)
            .is_err());
        // Another scope has no retired run, so nothing stands in for its files.
        assert!(read_archived_handoff(&fixture.root, "other")
            .unwrap()
            .is_none());

        let mut advanced: CoordinatorState = serde_json::from_slice(&coordinator).unwrap();
        advanced.revision += 1;
        std::fs::create_dir_all(&fixture.scope).unwrap();
        std::fs::write(
            fixture.scope.join("coordinator.json"),
            serde_json::to_vec(&advanced).unwrap(),
        )
        .unwrap();
        let error = read_archived_handoff(&fixture.root, "documentation")
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("coordinator advanced"), "{error}");
        std::fs::remove_dir_all(&fixture.scope).unwrap();

        let branch = archived_docs_git(&fixture.root, &["rev-parse", "--abbrev-ref", "HEAD"]);
        archived_docs_git(&fixture.root, &["checkout", "-q", "main"]);
        let error = fixture.envelope().unwrap_err();
        assert!(error.contains("commit mismatch"), "{error}");
        archived_docs_git(&fixture.root, &["checkout", "-q", &branch]);

        let evidences = fixture.root.join(".dev/reports/evidences");
        let archive = std::fs::read_dir(&evidences)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let intact = std::fs::read(&archive).unwrap();
        std::fs::write(&archive, &intact[..intact.len() / 2]).unwrap();
        fixture.assert_custody_refused("ZIP read");
        std::fs::remove_file(&archive).unwrap();
        fixture.assert_custody_refused("archive unavailable");
        std::fs::write(&archive, &intact).unwrap();
        fixture.envelope().unwrap();

        let files = fixture.terminal_record_files();
        let stored: Vec<_> = files
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect();
        let record = files
            .iter()
            .position(|path| path.to_string_lossy().ends_with(".record.json"))
            .unwrap();
        let altered = String::from_utf8(stored[record].clone()).unwrap();
        std::fs::write(&files[record], altered.replacen("docs-run", "docs-ran", 3)).unwrap();
        assert!(fixture.envelope().is_err());
        assert!(select_finalize(&fixture.root, &fixture.prompt, &fixture.text).is_err());
        for path in &files {
            std::fs::remove_file(path).unwrap();
        }
        fixture.assert_custody_refused("success handoff is missing");
        for (path, bytes) in files.iter().zip(&stored) {
            std::fs::write(path, bytes).unwrap();
        }
        fixture.envelope().unwrap();

        // A preflight creates the scope directory before it associates its run.
        std::fs::create_dir_all(&fixture.scope).unwrap();
        super::super::report_capture::associate_run(
            &fixture.root.join(".git"),
            &fixture.scope.join("preflight.receipt.md"),
            "docs-run-two",
            "op-two",
        )
        .unwrap();
        fixture.assert_custody_refused("newer run generation");
        assert!(!fixture.scope.join("coordinator.json").exists());
    });
}

#[test]
fn report_reader_never_accepts_a_failed_handoff() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("design-defect");
        std::fs::remove_dir_all(&fixture.scope).unwrap();
        fixture.assert_custody_refused("no success handoff");
    });
}

#[test]
fn superseded_generation_runtime_identity_falls_back_while_corrupt_fails() {
    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("design-defect");
        std::fs::remove_dir_all(&fixture.scope).unwrap();
        std::fs::create_dir_all(&fixture.scope).unwrap();
        super::super::report_capture::associate_run(
            &fixture.root.join(".git"),
            &fixture.scope.join("preflight.receipt.md"),
            "docs-run-two",
            "op-two",
        )
        .unwrap();
        assert!(!fixture.scope.join("coordinator.json").exists());
        let identity =
            super::super::report_capture::runtime_receipt_identity(&fixture.prompt, &fixture.root)
                .unwrap();
        assert!(identity.contains("binding_scope: standalone"), "{identity}");
    });

    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("design-defect");
        std::fs::remove_dir_all(&fixture.scope).unwrap();
        let zip = std::fs::read_dir(fixture.root.join(".dev/reports/evidences"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::write(zip, b"not a zip").unwrap();
        let err =
            super::super::report_capture::runtime_receipt_identity(&fixture.prompt, &fixture.root)
                .unwrap_err();
        assert!(err.contains("coordinator unreadable"), "{err}");
    });
}

#[test]
fn scope_file_classification_is_typed_and_other_never_reads_as_superseded() {
    use super::super::report_capture::{read_scope_file_classified, ScopeFileError};

    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("design-defect");
        std::fs::remove_dir_all(&fixture.scope).unwrap();
        std::fs::create_dir_all(&fixture.scope).unwrap();
        super::super::report_capture::associate_run(
            &fixture.root.join(".git"),
            &fixture.scope.join("preflight.receipt.md"),
            "docs-run-two",
            "op-two",
        )
        .unwrap();
        let error =
            read_scope_file_classified(&fixture.scope.join("coordinator.json")).unwrap_err();
        assert!(matches!(error, ScopeFileError::Superseded(_)), "{error:?}");
    });

    in_restored_directory(|| {
        let fixture = ArchivedDocsFixture::accepted_run("design-defect");
        std::fs::remove_dir_all(&fixture.scope).unwrap();
        let zip = std::fs::read_dir(fixture.root.join(".dev/reports/evidences"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::write(zip, b"not a zip").unwrap();
        let error =
            read_scope_file_classified(&fixture.scope.join("coordinator.json")).unwrap_err();
        assert!(matches!(error, ScopeFileError::Other(_)), "{error:?}");
        let identity =
            super::super::report_capture::runtime_receipt_identity(&fixture.prompt, &fixture.root);
        assert!(
            identity.is_err(),
            "an `Other` refusal must not fall back to a standalone binding: {identity:?}"
        );
    });
}
