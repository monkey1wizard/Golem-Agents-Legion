#[test]
fn capture_target_policy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let plans = root.join(".dev/plans");
    let elsewhere = root.join(".dev/pipeline/other");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    for path in [
        plans.join("target.prompt.md"),
        elsewhere.join("preflight.receipt.md"),
    ] {
        std::fs::write(path, "content\n").unwrap();
    }
    assert_eq!(
        super::verified_plan_scope(&root, &plans.join("target.prompt.md")),
        Some("target".into())
    );
    for unverified in [
        elsewhere.join("preflight.receipt.md"),
        plans.join("missing.prompt.md"),
    ] {
        assert_eq!(super::verified_plan_scope(&root, &unverified), None);
    }
}
use super::*;

fn fixture_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_recovery_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let primary = temp.path().join("primary");
    let linked = temp.path().join("linked");
    fs::create_dir_all(&primary).unwrap();
    fixture_git(&primary, &["init", "-q", "-b", "main"]);
    fixture_git(
        &primary,
        &["config", "user.email", "fixture@example.invalid"],
    );
    fixture_git(&primary, &["config", "user.name", "Fixture"]);
    fixture_git(&primary, &["config", "commit.gpgsign", "false"]);
    fs::create_dir_all(primary.join(".dev/plans")).unwrap();
    fs::write(primary.join(".dev/plans/entry.prompt.md"), "prompt\n").unwrap();
    fs::write(primary.join("conflict.txt"), "base\n").unwrap();
    fs::write(primary.join("unrelated.txt"), "unrelated\n").unwrap();
    fixture_git(&primary, &["add", "--all"]);
    fixture_git(&primary, &["commit", "-qm", "base"]);
    fixture_git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            linked.to_str().unwrap(),
        ],
    );
    (temp, primary, linked)
}

#[test]
fn recovery_merges_primary_entry_prompt_before_binding() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(primary.join(".dev/plans/entry.prompt.md"), "new prompt\n").unwrap();
    fixture_git(&primary, &["add", "--", ".dev/plans/entry.prompt.md"]);
    fixture_git(&primary, &["commit", "-qm", "publish prompt"]);

    let prompt = linked.join(".dev/plans/entry.prompt.md");
    assert!(recover_primary_tip(&linked, &prompt).unwrap());
    assert_eq!(
        fs::read_to_string(prompt).unwrap().replace("\r\n", "\n"),
        "new prompt\n"
    );
    assert_eq!(
        fixture_git(&linked, &["rev-parse", "HEAD"]),
        fixture_git(&primary, &["rev-parse", "HEAD"])
    );
}

#[test]
fn recovery_preserves_prompt_committed_only_on_linked_branch() {
    let (_temp, _primary, linked) = init_recovery_fixture();
    fs::write(
        linked.join(".dev/plans/branch-entry.prompt.md"),
        "branch prompt\n",
    )
    .unwrap();
    fixture_git(&linked, &["add", "--", ".dev/plans/branch-entry.prompt.md"]);
    fixture_git(&linked, &["commit", "-qm", "linked-only prompt"]);
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);

    assert!(
        !recover_primary_tip(&linked, &linked.join(".dev/plans/branch-entry.prompt.md")).unwrap()
    );
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        fs::read_to_string(linked.join(".dev/plans/branch-entry.prompt.md")).unwrap(),
        "branch prompt\n"
    );
}

#[test]
fn recovery_ignores_dirty_primary_when_no_merge_is_needed() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(primary.join("unrelated.txt"), "edited in primary\n").unwrap();
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);

    assert!(!recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap());
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
}

#[test]
fn recovery_refuses_dirty_primary_when_merge_is_needed() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(primary.join("conflict.txt"), "primary\n").unwrap();
    fixture_git(&primary, &["add", "--", "conflict.txt"]);
    fixture_git(&primary, &["commit", "-qm", "primary edit"]);
    fs::write(primary.join("unrelated.txt"), "edited in primary\n").unwrap();
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);

    let error =
        recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap_err();
    assert!(error.contains("worktree is dirty"), "{error}");
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
}

fn write_linked_custody(linked: &Path, scope: &str) {
    let root = linked.join(".dev/pipeline").join(scope);
    fs::create_dir_all(root.join(".operation-custody")).unwrap();
    fs::write(root.join(".operation-custody/owner"), "pid=1\nbirth=none\n").unwrap();
    fs::write(root.join(".operation-custody.lock"), "").unwrap();
}

#[test]
fn recovery_merges_while_its_own_custody_files_exist() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(primary.join("conflict.txt"), "primary\n").unwrap();
    fixture_git(&primary, &["add", "--", "conflict.txt"]);
    fixture_git(&primary, &["commit", "-qm", "primary edit"]);
    write_linked_custody(&linked, "entry");

    assert!(recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap());
    assert_eq!(
        fs::read_to_string(linked.join("conflict.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "primary\n"
    );
}

#[test]
fn recovery_still_refuses_other_untracked_files_beside_custody() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(primary.join("conflict.txt"), "primary\n").unwrap();
    fixture_git(&primary, &["add", "--", "conflict.txt"]);
    fixture_git(&primary, &["commit", "-qm", "primary edit"]);
    write_linked_custody(&linked, "entry");
    write_linked_custody(&linked, "other-scope");
    fs::write(linked.join(".dev/pipeline/entry/stray.txt"), "stray\n").unwrap();
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);

    let error =
        recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap_err();
    assert!(error.contains("worktree is dirty"), "{error}");
    assert!(error.contains(".dev/pipeline/entry/stray.txt"), "{error}");
    assert!(
        error.contains(".dev/pipeline/other-scope/.operation-custody"),
        "{error}"
    );
    assert!(
        !error.contains(".dev/pipeline/entry/.operation-custody"),
        "{error}"
    );
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
}

#[test]
fn recovery_ignores_dirty_linked_when_no_merge_is_needed() {
    let (_temp, _primary, linked) = init_recovery_fixture();
    fs::write(linked.join("unrelated.txt"), "edited in linked\n").unwrap();
    fs::write(linked.join("untracked.txt"), "new\n").unwrap();
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);

    assert!(!recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap());
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        fs::read_to_string(linked.join("unrelated.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "edited in linked\n"
    );
}

#[test]
fn recovery_refuses_dirty_linked_when_merge_is_needed() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(primary.join("conflict.txt"), "primary\n").unwrap();
    fixture_git(&primary, &["add", "--", "conflict.txt"]);
    fixture_git(&primary, &["commit", "-qm", "primary edit"]);
    fs::write(linked.join("unrelated.txt"), "edited in linked\n").unwrap();
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);

    let error =
        recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap_err();
    assert!(error.contains("worktree is dirty"), "{error}");
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
}

#[test]
fn recovery_refuses_detached_primary_without_changing_linked_head() {
    let (_temp, primary, linked) = init_recovery_fixture();
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);
    let primary_head = fixture_git(&primary, &["rev-parse", "HEAD"]);
    fixture_git(
        &primary,
        &["update-ref", "--no-deref", "HEAD", &primary_head],
    );

    let error =
        recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap_err();
    assert!(error.contains("detached or has no branch"), "{error}");
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
    assert!(fixture_git(&linked, &["status", "--porcelain"]).is_empty());
}

#[test]
fn recovery_aborts_conflict_and_restores_linked_state() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(linked.join("conflict.txt"), "linked\n").unwrap();
    fixture_git(&linked, &["add", "--", "conflict.txt"]);
    fixture_git(&linked, &["commit", "-qm", "linked edit"]);
    fs::write(primary.join("conflict.txt"), "primary\n").unwrap();
    fixture_git(&primary, &["add", "--", "conflict.txt"]);
    fixture_git(&primary, &["commit", "-qm", "primary edit"]);
    let before = fixture_git(&linked, &["rev-parse", "HEAD"]);

    let error =
        recover_primary_tip(&linked, &linked.join(".dev/plans/entry.prompt.md")).unwrap_err();
    assert!(
        error.contains("merge conflicted and was aborted"),
        "{error}"
    );
    assert!(error.contains("conflict.txt"), "{error}");
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before);
    assert!(fixture_git(&linked, &["status", "--porcelain", "--untracked-files=all"]).is_empty());
    assert_eq!(
        fs::read_to_string(linked.join("conflict.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "linked\n"
    );
}

#[test]
fn recovery_refuses_when_primary_tip_moves_after_capture() {
    let (_temp, _primary, linked) = init_recovery_fixture();
    let before_head = fixture_git(&linked, &["rev-parse", "HEAD"]);
    let before_index = fixture_git(&linked, &["write-tree"]);
    let before_status = fixture_git(&linked, &["status", "--porcelain", "--untracked-files=all"]);
    let advance_primary = |primary: &Path, _ref_name: &str| {
        fs::write(primary.join("primary-moved.txt"), "moved\n").unwrap();
        fixture_git(primary, &["add", "--", "primary-moved.txt"]);
        fixture_git(primary, &["commit", "-qm", "move primary tip"]);
    };
    let hooks = RecoveryTestHooks {
        after_tip_captured: &advance_primary,
        abort_failure: None,
    };

    let error = recover_primary_tip_inner(
        &linked,
        &linked.join(".dev/plans/entry.prompt.md"),
        Some(&hooks),
    )
    .unwrap_err();

    assert!(
        error.contains("primary branch tip moved during recovery"),
        "{error}"
    );
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before_head);
    assert_eq!(fixture_git(&linked, &["write-tree"]), before_index);
    assert_eq!(
        fixture_git(&linked, &["status", "--porcelain", "--untracked-files=all"]),
        before_status
    );
    assert!(!linked.join("primary-moved.txt").exists());
}

#[test]
fn recovery_reports_residual_state_when_abort_fails() {
    let (_temp, primary, linked) = init_recovery_fixture();
    fs::write(linked.join("conflict.txt"), "linked\n").unwrap();
    fixture_git(&linked, &["add", "--", "conflict.txt"]);
    fixture_git(&linked, &["commit", "-qm", "linked edit"]);
    fs::write(primary.join("conflict.txt"), "primary\n").unwrap();
    fixture_git(&primary, &["add", "--", "conflict.txt"]);
    fixture_git(&primary, &["commit", "-qm", "primary edit"]);
    let before_head = fixture_git(&linked, &["rev-parse", "HEAD"]);
    let no_tip_change = |_primary: &Path, _ref_name: &str| {};
    let hooks = RecoveryTestHooks {
        after_tip_captured: &no_tip_change,
        abort_failure: Some("injected abort failure"),
    };

    let error = recover_primary_tip_inner(
        &linked,
        &linked.join(".dev/plans/entry.prompt.md"),
        Some(&hooks),
    )
    .unwrap_err();
    let residual = fixture_git(&linked, &["status", "--porcelain", "--untracked-files=all"]);

    assert!(error.contains("restoration is unproven"), "{error}");
    assert!(error.contains("conflict.txt"), "{error}");
    assert!(error.contains("residual paths:"), "{error}");
    assert!(
        !residual.is_empty(),
        "the unresolved merge must remain visible"
    );
    assert_eq!(fixture_git(&linked, &["rev-parse", "HEAD"]), before_head);
    assert_eq!(
        fs::read_to_string(linked.join("unrelated.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "unrelated\n"
    );
}

#[test]
fn derived_payload_repair_preserves_original_and_requires_unique_evidence_pair() {
    let mut invocation = RepairInvocation {
        invocation_id: "invoke-1".into(),
        next_round: 1,
    };
    let original = b"\xef\xbb\xbfCommand: cargo test\r\nResult: PASS\r\n";
    let (derived, repair_id) = invocation.candidate(original).unwrap();
    assert_eq!(repair_id.as_deref(), Some("leading-bom+evidence-marker"));
    assert_eq!(
        derived,
        b"Command: cargo test\r\nResult: PASS\r\nEvidence:\r\n"
    );
    assert!(original.starts_with(&[0xef, 0xbb, 0xbf]));
    assert_eq!(invocation.next_round, 2);

    let ambiguous = b"Command: one\nResult: PASS\nCommand: two\nResult: PASS\n";
    assert!(invocation.candidate(ambiguous).is_err());
    let evidence_present = b"Command: one\nResult: PASS\nEvidence: supplied\n";
    assert_eq!(invocation.candidate(evidence_present).unwrap().1, None);
    assert!(invocation
        .candidate(b"Command: one\nEvidence: missing result\n")
        .is_err());
}

#[test]
fn failure_kind_round_exhaustion_is_recognizable() {
    let mut invocation = RepairInvocation {
        invocation_id: "invoke-1".into(),
        next_round: 3,
    };
    let repairable = b"\xef\xbb\xbfCommand: cargo test\r\nResult: PASS\r\n";
    assert_eq!(
        invocation.candidate(repairable),
        Err(RepairCandidateError::RoundsExhausted)
    );
    assert_eq!(
        String::from(RepairCandidateError::RoundsExhausted),
        "format repair round limit exceeded"
    );
    for other in [
        &b"Command: one\nResult: PASS\nCommand: two\nResult: PASS\n"[..],
        &b"\xff\xfe"[..],
    ] {
        let error = invocation.candidate(other).unwrap_err();
        assert!(matches!(error, RepairCandidateError::Format(_)), "{error}");
    }
    // A payload that needs no repair passes even after the budget is used up.
    let evidence_present = b"Command: one\nResult: PASS\nEvidence: supplied\n";
    assert_eq!(invocation.candidate(evidence_present).unwrap().1, None);
}

#[test]
fn repair_context_is_removed_once_and_rejects_duplicate_or_malformed_values() {
    let args = vec![
        "pipeline".into(),
        "prompt.md".into(),
        "--format-repair-context".into(),
        r#"{"invocation_id":"run-1","round":1}"#.into(),
    ];
    let (forwarded, context) = RepairInvocation::parse_optional(&args).unwrap();
    assert_eq!(forwarded, ["pipeline", "prompt.md"]);
    assert_eq!(context.unwrap().next_round, 1);
    let duplicated = [args.clone(), args[2..].to_vec()].concat();
    assert!(RepairInvocation::parse_optional(&duplicated).is_err());
    let malformed = vec![
        "pipeline".into(),
        "--format-repair-context".into(),
        "{}".into(),
    ];
    assert!(RepairInvocation::parse_optional(&malformed).is_err());
}

#[test]
fn candidate_repairs_only_a_unique_known_heading_or_bom() {
    assert_eq!(
        candidate(&RepairId::LeadingBom, b"\xef\xbb\xbf## Tasks\n").unwrap(),
        b"## Tasks\n"
    );
    assert_eq!(
        candidate(&RepairId::HeadingLevel, b"# Tasks\r\nbody\n").unwrap(),
        b"## Tasks\r\nbody\n"
    );
    assert!(candidate(&RepairId::HeadingLevel, b"# Tasks\n# Tasks\n").is_err());
    assert!(candidate(&RepairId::LeadingBom, b"plain\n").is_err());
    let source = b"# Tasks\r\n- [ ] task\r\n";
    let repaired = candidate(&RepairId::HeadingLevel, source).unwrap();
    assert_eq!(
        protected_projection(&RepairId::HeadingLevel, source).unwrap(),
        protected_projection(&RepairId::HeadingLevel, &repaired).unwrap()
    );
}

#[test]
fn added_document_shapes_are_lossless_and_idempotent() {
    let task = format!("T-{}", 1);
    let canonical = format!("T-{:02}", 1);
    let bullet = format!(
            "## Tasks\n-   [ ]   **{task}** — keep  literal  spaces\n\n## Test Plan\n| ID | Description | Covers |\n| :-- | --- | :--- |\n| TP-1 | PASS | {task} |\n"
        );
    let fixed = candidate(&RepairId::BulletShape, bullet.as_bytes()).unwrap();
    let expected = format!(
            "## Tasks\n- [ ] **{canonical}** — keep  literal  spaces\n\n## Test Plan\n| ID | Description | Covers |\n| :-- | --- | :--- |\n| TP-1 | PASS | {canonical} |\n"
        );
    assert_eq!(fixed, expected.as_bytes());
    assert!(candidate(&RepairId::BulletShape, &fixed).is_err());
    let table = b"| ID | Description | Covers |\n| :-- | --- | :--- |\n| TP-1 | PASS | task |\n";
    let table_fixed = candidate(&RepairId::TableShape, table).unwrap();
    assert_eq!(
        table_fixed,
        b"| ID | Description | Covers |\n| :--- | --- | :--- |\n| TP-1 | PASS | task |\n"
    );
    assert!(candidate(&RepairId::TableShape, &table_fixed).is_err());
    let retry = format!(
            "#### Retry Handoff — {canonical} / IMPLEMENT\nStatus: OPEN — note stays exact\nProblem: issue\nNext human step: action\n"
        );
    let retry_fixed = candidate(&RepairId::RetryFieldShape, retry.as_bytes()).unwrap();
    assert!(String::from_utf8_lossy(&retry_fixed).contains("- Status note: — note stays exact\n"));
    assert!(String::from_utf8_lossy(&retry_fixed)
        .contains("- Problem: issue\n- Next human step: action\n"));
    assert!(candidate(&RepairId::RetryFieldShape, &retry_fixed).is_err());
}

#[test]
fn document_shape_refusals_do_not_produce_candidates() {
    let id = format!("T-{}", 1);
    let collision = format!("## Tasks\n- [ ] {id} one\n- [ ] {id} duplicate\n");
    assert!(candidate(&RepairId::BulletShape, collision.as_bytes()).is_err());
    let canonical_collision = format!("## Tasks\n- [ ] {id} one\n- [ ] T-{:02} duplicate\n", 1);
    assert!(candidate(&RepairId::BulletShape, canonical_collision.as_bytes()).is_err());
    let invalid = format!("## Tasks\n- [ ] T-{} invalid\n", 100);
    assert!(candidate(&RepairId::BulletShape, invalid.as_bytes()).is_err());
    let unknown_reference = format!("T-{}", 99);
    let unresolved = format!(
            "## Tasks\n- [ ] {id} task\n\n## Test Plan\n| ID | Description | Covers |\n| --- | --- | --- |\n| TP-1 | PASS | {unknown_reference} |\n"
        );
    assert!(candidate(&RepairId::BulletShape, unresolved.as_bytes()).is_err());
    let inferred = b"| ID | Description | Covers |\n| -- | --- | |\n| TP-1 | PASS | inferred |\n";
    assert!(candidate(&RepairId::TableShape, inferred).is_err());
    let covered = format!("T-{:02}", 1);
    let escaped_delimiter = format!(
        "| ID | Description | Covers |\n| \\| | --- | --- |\n| TP-1 | PASS | {covered} |\n"
    );
    assert!(candidate(&RepairId::TableShape, escaped_delimiter.as_bytes()).is_err());
    let id = format!("T-{:02}", 1);
    let unknown = format!(
            "#### Retry Handoff — {id} / IMPLEMENT\nStatus: UNKNOWN — note\nProblem: issue\nNext human step: action\n"
        );
    assert!(candidate(&RepairId::RetryFieldShape, unknown.as_bytes()).is_err());
    let missing = format!("#### Retry Handoff — {id} / IMPLEMENT\nStatus: OPEN\nProblem: issue\n");
    assert!(candidate(&RepairId::RetryFieldShape, missing.as_bytes()).is_err());
    assert!(RepairId::parse("index-presentation").is_err());
    for (repair, bytes) in [
        (RepairId::BulletShape, collision.into_bytes()),
        (RepairId::BulletShape, canonical_collision.into_bytes()),
        (RepairId::BulletShape, unresolved.into_bytes()),
        (RepairId::TableShape, inferred.to_vec()),
        (RepairId::RetryFieldShape, unknown.into_bytes()),
    ] {
        let before = bytes.clone();
        assert!(candidate(&repair, &bytes).is_err());
        assert_eq!(bytes, before);
    }
}

#[test]
fn helper_requires_explicit_context_fields_and_rejects_duplicate_flags() {
    let required = vec![
        "format-repair",
        "--target",
        "x",
        "--receipt",
        "r",
        "--repair-id",
        "leading-bom",
        "--gate",
        "prompt",
        "--mode",
        "default",
        "--attempt",
        "a",
        "--round",
        "1",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    assert!(parse_args(&required).is_ok());
    let mut duplicate = required;
    duplicate.extend(["--round".to_string(), "2".to_string()]);
    assert!(parse_args(&duplicate).is_err());
}

#[test]
fn failed_publication_restores_only_its_bytes_and_index_entry() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    let target = root.join("doc.md");
    let original = b"original\n";
    let candidate = b"repaired\n";
    std::fs::write(&target, original).unwrap();
    assert!(git(root, &["init"]).unwrap().status.success());
    assert!(
        git(root, &["config", "user.email", "repair@example.invalid"])
            .unwrap()
            .status
            .success()
    );
    assert!(git(root, &["config", "user.name", "Repair Probe"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["add", "--", "doc.md"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["commit", "-m", "baseline"])
        .unwrap()
        .status
        .success());
    let error = publish_and_commit_with(
        root,
        &target,
        "doc.md",
        original,
        candidate,
        "prompt",
        &[],
        || Err("injected failure".into()),
    )
    .unwrap_err();
    assert!(error.contains("original bytes and index restored"));
    assert_eq!(std::fs::read(&target).unwrap(), original);
    let status = git(root, &["status", "--porcelain=v1"]).unwrap();
    assert!(status.stdout.is_empty());
}

#[test]
fn bracket_target_stages_literally_and_preserves_unrelated_staged_entry() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    let relative = "[ab].prompt.md";
    let target = root.join(relative);
    let original = b"original\n";
    let candidate = b"repaired\n";
    std::fs::write(&target, original).unwrap();
    std::fs::write(root.join("a.prompt.md"), b"a baseline\n").unwrap();
    std::fs::write(root.join("b.prompt.md"), b"b baseline\n").unwrap();
    assert!(git(root, &["init"]).unwrap().status.success());
    assert!(
        git(root, &["config", "user.email", "repair@example.invalid"])
            .unwrap()
            .status
            .success()
    );
    assert!(git(root, &["config", "user.name", "Repair Probe"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["add", "-A"]).unwrap().status.success());
    assert!(git(root, &["commit", "-m", "baseline"])
        .unwrap()
        .status
        .success());

    let error = publish_and_commit_with(
        root,
        &target,
        relative,
        original,
        candidate,
        "prompt",
        &[],
        || {
            std::fs::write(root.join("a.prompt.md"), b"staged unrelated\n")
                .map_err(|e| e.to_string())?;
            let staged = git(root, &["add", "--", "a.prompt.md"])?;
            if !staged.status.success() {
                return Err("could not stage unrelated probe path".into());
            }
            std::fs::write(root.join("b.prompt.md"), b"concurrent edit\n")
                .map_err(|e| e.to_string())?;
            Ok(())
        },
    )
    .unwrap_err();

    assert!(
        error.contains("path set differs from declared repair paths"),
        "{error}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert_eq!(
        std::fs::read(root.join("a.prompt.md")).unwrap(),
        b"staged unrelated\n"
    );
    assert_eq!(
        std::fs::read(root.join("b.prompt.md")).unwrap(),
        b"concurrent edit\n"
    );
    assert!(ensure_exact_paths(root, &["a.prompt.md"], "remaining staged").is_ok());
    let committed = git(
        root,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            "HEAD",
        ],
    )
    .unwrap();
    assert!(nul_paths(&committed.stdout).unwrap().is_empty());
    let target_staged = git(root, &["diff", "--cached", "--quiet", "--", relative]).unwrap();
    assert!(target_staged.status.success());
}

#[test]
fn branch_race_refuses_and_preserves_unrelated_commit_and_clean_index() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    let target = root.join("doc.md");
    let unrelated = root.join("unrelated.md");
    let original = b"original\n";
    let candidate = b"repaired\n";
    std::fs::write(&target, original).unwrap();
    std::fs::write(&unrelated, b"baseline unrelated\n").unwrap();
    assert!(git(root, &["init"]).unwrap().status.success());
    assert!(
        git(root, &["config", "user.email", "repair@example.invalid"])
            .unwrap()
            .status
            .success()
    );
    assert!(git(root, &["config", "user.name", "Repair Probe"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["add", "-A"]).unwrap().status.success());
    assert!(git(root, &["commit", "-m", "baseline"])
        .unwrap()
        .status
        .success());
    let previous_head = String::from_utf8(git(root, &["rev-parse", "HEAD"]).unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();

    let error = publish_and_commit_with(
        root,
        &target,
        "doc.md",
        original,
        candidate,
        "prompt",
        &[],
        || {
            std::fs::write(&unrelated, b"unrelated commit bytes\n")
                .map_err(|error| error.to_string())?;
            let target_blob = String::from_utf8(
                git(root, &["rev-parse", &format!("{previous_head}:doc.md")])?.stdout,
            )
            .map_err(|error| error.to_string())?
            .trim()
            .to_string();
            let unrelated_blob =
                String::from_utf8(git(root, &["hash-object", "-w", "unrelated.md"])?.stdout)
                    .map_err(|error| error.to_string())?
                    .trim()
                    .to_string();
            let tree_input = format!(
                "100644 blob {target_blob}\tdoc.md\n100644 blob {unrelated_blob}\tunrelated.md\n"
            );
            let mut tree_command = Command::new("git")
                .current_dir(root)
                .arg("mktree")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| error.to_string())?;
            use std::io::Write;
            let mut tree_input_pipe = tree_command
                .stdin
                .take()
                .ok_or("could not open tree input")?;
            tree_input_pipe
                .write_all(tree_input.as_bytes())
                .map_err(|error| error.to_string())?;
            drop(tree_input_pipe);
            let tree_output = tree_command
                .wait_with_output()
                .map_err(|error| error.to_string())?;
            if !tree_output.status.success() {
                return Err(format!(
                    "could not create unrelated race tree: {}",
                    String::from_utf8_lossy(&tree_output.stderr).trim()
                ));
            }
            let tree = String::from_utf8_lossy(&tree_output.stdout)
                .trim()
                .to_string();
            let commit = git(
                root,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &previous_head,
                    "-m",
                    "unrelated concurrent commit",
                ],
            )?;
            if !commit.status.success() {
                return Err("could not create unrelated race commit".into());
            }
            let concurrent_head = String::from_utf8_lossy(&commit.stdout).trim().to_string();
            let moved = git(
                root,
                &["update-ref", "HEAD", &concurrent_head, &previous_head],
            )?;
            if !moved.status.success() {
                return Err("could not advance branch in race probe".into());
            }
            let refreshed = git(root, &["read-tree", &concurrent_head])?;
            if !refreshed.status.success() {
                return Err("could not refresh index for unrelated commit".into());
            }
            let staged_repair = git(root, &["add", "--", "doc.md"])?;
            if !staged_repair.status.success() {
                return Err("could not retain only the repair index entry".into());
            }
            Ok(())
        },
    )
    .unwrap_err();

    let observed_head = String::from_utf8(git(root, &["rev-parse", "HEAD"]).unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(observed_head, previous_head);
    assert!(error.contains("repair branch update refused"), "{error}");
    assert!(error.contains(&observed_head), "{error}");
    let unrelated_paths = git(
        root,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            &previous_head,
            &observed_head,
        ],
    )
    .unwrap();
    assert_eq!(
        nul_paths(&unrelated_paths.stdout).unwrap(),
        ["unrelated.md"]
    );
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert_eq!(
        std::fs::read(&unrelated).unwrap(),
        b"unrelated commit bytes\n"
    );
    assert!(git(root, &["diff", "--cached", "--quiet"])
        .unwrap()
        .status
        .success());
}

#[test]
fn dirty_target_and_staged_index_refuse_publication() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    let target = root.join("doc.md");
    std::fs::write(&target, b"clean\n").unwrap();
    assert!(git(root, &["init"]).unwrap().status.success());
    assert!(
        git(root, &["config", "user.email", "repair@example.invalid"])
            .unwrap()
            .status
            .success()
    );
    assert!(git(root, &["config", "user.name", "Repair Probe"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["add", "--", "doc.md"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["commit", "-m", "baseline"])
        .unwrap()
        .status
        .success());
    std::fs::write(&target, b"dirty\n").unwrap();
    assert!(ensure_clean_target_and_index(root, "doc.md")
        .unwrap_err()
        .contains("dirty repair target"));
    assert_eq!(std::fs::read(&target).unwrap(), b"dirty\n");
    std::fs::write(&target, b"staged\n").unwrap();
    assert!(git(root, &["add", "--", "doc.md"])
        .unwrap()
        .status
        .success());
    std::fs::write(&target, b"clean\n").unwrap();
    assert!(ensure_clean_target_and_index(root, "doc.md")
        .unwrap_err()
        .contains("staged entries"));
}

#[test]
fn stale_receipt_target_refuses_without_writing() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("doc.md");
    let original = b"current bytes\n";
    std::fs::write(&target, original).unwrap();
    let receipt = format!("repair_target: doc.md sha256:{}\n", "0".repeat(64));
    let root = temp.path().canonicalize().unwrap();
    assert!(parse_receipt_targets(&receipt, &root)
        .unwrap_err()
        .contains("stale"));
    assert_eq!(std::fs::read(&target).unwrap(), original);
}

#[test]
fn lease_conflict_releases_previously_acquired_targets() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    let first = root.join("a.md");
    let second = root.join("b.md");
    std::fs::write(&first, b"a").unwrap();
    std::fs::write(&second, b"b").unwrap();
    let mut occupied =
        dispatch::dispatch::acquire_prompt_writer_lease(root, &second, None, "held").unwrap();
    let targets = vec![
        ("a.md".into(), String::new(), vec![b'a']),
        ("b.md".into(), String::new(), vec![b'b']),
    ];
    assert!(acquire_leases(root, &targets, "attempt")
        .err()
        .unwrap()
        .contains("lease conflict"));
    let first_lease = dispatch::dispatch::acquire_prompt_writer_lease(root, &first, None, "retry");
    assert!(first_lease.is_ok());
    let mut first_lease = first_lease.unwrap();
    first_lease.release_confirmed().unwrap();
    occupied.release_confirmed().unwrap();
    let mut second_lease =
        dispatch::dispatch::acquire_prompt_writer_lease(root, &second, None, "retry").unwrap();
    second_lease.release_confirmed().unwrap();
}

#[test]
fn mapped_bom_repair_commits_once_while_all_target_leases_are_held() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    let target = root.join("doc.md");
    let sibling = root.join("plan.md");
    let original = b"\xef\xbb\xbf## Tasks\n- [ ] example task\n";
    std::fs::write(&target, original).unwrap();
    std::fs::write(&sibling, b"sibling\n").unwrap();
    assert!(git(root, &["init"]).unwrap().status.success());
    assert!(
        git(root, &["config", "user.email", "repair@example.invalid"])
            .unwrap()
            .status
            .success()
    );
    assert!(git(root, &["config", "user.name", "Repair Probe"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["add", "--", "doc.md", "plan.md"])
        .unwrap()
        .status
        .success());
    assert!(git(root, &["commit", "-m", "baseline"])
        .unwrap()
        .status
        .success());

    let targets = vec![
        (
            "doc.md".to_string(),
            format!("{:x}", sha2::Sha256::digest(original)),
            original.to_vec(),
        ),
        (
            "plan.md".to_string(),
            format!("{:x}", sha2::Sha256::digest(b"sibling\n")),
            b"sibling\n".to_vec(),
        ),
    ];
    let commit_count_before = git(root, &["rev-list", "--count", "HEAD"]).unwrap();
    let commit_count_before = String::from_utf8(commit_count_before.stdout)
        .unwrap()
        .trim()
        .parse::<usize>()
        .unwrap();
    let leases = acquire_leases(root, &targets, "repair-attempt").unwrap();
    let repaired = candidate(&RepairId::LeadingBom, original).unwrap();
    publish_and_commit_with(
        root,
        &target,
        "doc.md",
        original,
        &repaired,
        "prompt",
        &leases,
        || {
            for relative in ["doc.md", "plan.md"] {
                assert!(dispatch::dispatch::acquire_prompt_writer_lease(
                    root,
                    &root.join(relative),
                    None,
                    "competing-writer",
                )
                .is_err());
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), repaired);
    let changed = git(
        root,
        &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
    )
    .unwrap();
    assert_eq!(String::from_utf8(changed.stdout).unwrap().trim(), "doc.md");
    let commit_count_after = git(root, &["rev-list", "--count", "HEAD"]).unwrap();
    assert_eq!(
        String::from_utf8(commit_count_after.stdout)
            .unwrap()
            .trim()
            .parse::<usize>()
            .unwrap(),
        commit_count_before + 1
    );
    let mut leases = leases;
    release_leases(&mut leases).unwrap();
    for (relative, _, _) in &targets {
        let mut lease = dispatch::dispatch::acquire_prompt_writer_lease(
            root,
            &root.join(relative),
            None,
            "after-release",
        )
        .unwrap();
        lease.release_confirmed().unwrap();
    }
    assert!(candidate(&RepairId::LeadingBom, &repaired).is_err());
}

#[test]
fn protected_record_changes_are_rejected_and_deviation_rows_stay_identical() {
    let original = b"## Requirements\n- [ ] requirement-alpha\n\n## Approval\nAPPROVE\n\n## Review Results\nVerdict: CLEAR\n\n## Tasks\n- [ ] task-alpha\n- [ ] task-beta\n\n## Test Plan\n| test-alpha | command: cargo test | crates/a.rs |\n\n## Deviations\n| deviation-alpha | existing row |\n\nUnknown prose.\n";
    let baseline = protected_projection(&RepairId::HeadingLevel, original).unwrap();
    let deviation_rows = b"| deviation-alpha | existing row |";
    assert!(baseline
        .windows(deviation_rows.len())
        .any(|window| window == deviation_rows));
    let changes: [&[u8]; 8] = [
        b"requirement-alpha",
        b"APPROVE",
        b"Verdict: CLEAR",
        b"- [ ] task-alpha\n- [ ] task-beta",
        b"test-alpha | command: cargo test",
        b"crates/a.rs",
        b"Unknown prose.",
        b"command: cargo test",
    ];
    for marker in changes {
        let mut candidate = original.to_vec();
        let position = candidate
            .windows(marker.len())
            .position(|window| window == marker)
            .unwrap();
        if marker.starts_with(b"- [ ] task-alpha") {
            let replacement = b"- [ ] task-beta\n- [ ] task-alpha";
            candidate.splice(
                position..position + marker.len(),
                replacement.iter().copied(),
            );
        } else if marker == b"command: cargo test" {
            candidate.splice(
                position..position + marker.len(),
                b"command:cargo test".iter().copied(),
            );
        } else {
            candidate[position..position + marker.len()].fill(b'X');
        }
        assert!(
            ensure_protected_records_unchanged(&RepairId::HeadingLevel, original, &candidate)
                .is_err(),
            "protected change was accepted: {}",
            String::from_utf8_lossy(marker)
        );
        assert!(candidate
            .windows(deviation_rows.len())
            .any(|window| window == deviation_rows));
    }
}

const PROBE_ATTEMPT: &str = "probe-attempt";
const ALL_REPAIRS: [&str; 5] = [
    "leading-bom",
    "heading-level",
    "bullet-shape",
    "table-shape",
    "retry-field-shape",
];
const PROMPT_PATH: &str = ".dev/plans/probe.prompt.md";
const SOURCE_PATH: &str = ".dev/plans/probe.md";

fn failed(check: &str) -> pipeline::receipt::CheckOutcome {
    pipeline::receipt::CheckOutcome {
        name: check.into(),
        command: None,
        state: pipeline::receipt::CheckState::Fail,
        summary: "failed".into(),
    }
}

fn probe_context(gate: &str, mode: &str, path: &str, bytes: &[u8]) -> RepairContext {
    RepairContext {
        gate: gate.into(),
        mode: mode.into(),
        attempt_id: PROBE_ATTEMPT.into(),
        round: 0,
        active_run_id: None,
        targets: vec![RepairTarget {
            path: path.into(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
            raw_bytes: bytes.to_vec(),
        }],
        factual_inputs: Vec::new(),
    }
}

fn probe_receipt(gate: &str, mode: &str, line: &str) -> String {
    format!(
            "repair_context: bound\ngate: {gate}\nmode: {mode}\ngate_attempt_id: {PROBE_ATTEMPT}\nrepair_round: 0\n{line}\n"
        )
}

/// Nominate through the shared receipt classifier, render its declaration
/// into a receipt, and run the helper's own acceptance on the same bytes.
fn nominate_and_accept(
    gate: &str,
    mode: &str,
    check: &str,
    path: &str,
    bytes: &[u8],
) -> (&'static str, Vec<u8>) {
    let root = tempfile::tempdir().unwrap();
    if check == "finalize-review-shape" {
        let evidence_path = root.path().join(PROMPT_PATH);
        std::fs::create_dir_all(evidence_path.parent().unwrap()).unwrap();
        std::fs::write(evidence_path, "fixture evidence\n").unwrap();
    }
    assert!(
        !check_passes(gate, check, bytes, root.path()),
        "fixture must fail {check} before repair"
    );
    let context = probe_context(gate, mode, path, bytes);
    let (repair, target) = super::classify_static_repair(&context, &failed(check), root.path())
        .expect("an eligible target must be nominated");
    assert_eq!(target, path);
    let receipt = probe_receipt(gate, mode, &format_disposition_line(check, repair, target));
    let candidate = helper_accepts(
        &receipt,
        repair,
        gate,
        mode,
        PROBE_ATTEMPT,
        target,
        bytes,
        root.path(),
    )
    .expect("the helper must accept the receipt's nomination");
    assert!(check_passes(gate, check, &candidate, root.path()));
    (repair, candidate)
}

/// No repair is nominated, and the helper refuses even a forged
/// declaration of every catalogued repair for this target.
fn stays_owner(gate: &str, mode: &str, check: &str, path: &str, bytes: &[u8]) {
    let root = tempfile::tempdir().unwrap();
    let context = probe_context(gate, mode, path, bytes);
    assert_eq!(
        super::classify_static_repair(&context, &failed(check), root.path()),
        None
    );
    for repair in ALL_REPAIRS {
        let receipt = probe_receipt(gate, mode, &format_disposition_line(check, repair, path));
        assert!(
            helper_accepts(
                &receipt,
                repair,
                gate,
                mode,
                PROBE_ATTEMPT,
                path,
                bytes,
                root.path()
            )
            .is_err(),
            "forged {repair} declaration was accepted"
        );
    }
}

#[test]
fn leading_bom_is_nominated_for_prompt_tasks_heading_and_accepted() {
    let task = format!("T-{:02}", 1);
    let bytes = format!("\u{feff}## Tasks\n- [ ] {task} probe\n").into_bytes();
    let (repair, candidate) =
        nominate_and_accept("prompt", "default", "tasks-heading", PROMPT_PATH, &bytes);
    assert_eq!(repair, "leading-bom");
    assert_eq!(candidate, &bytes[3..]);
}

#[test]
fn leading_bom_without_a_bom_or_heading_stays_owner() {
    stays_owner(
        "prompt",
        "default",
        "tasks-heading",
        PROMPT_PATH,
        b"## Status\n\nno tasks heading\n",
    );
}

#[test]
fn heading_level_is_nominated_for_prompt_tasks_heading_and_accepted() {
    let task = format!("T-{:02}", 1);
    let bytes = format!("# Tasks\n- [ ] {task} probe\n").into_bytes();
    let (repair, candidate) =
        nominate_and_accept("prompt", "default", "tasks-heading", PROMPT_PATH, &bytes);
    assert_eq!(repair, "heading-level");
    assert_eq!(
        candidate,
        format!("## Tasks\n- [ ] {task} probe\n").as_bytes()
    );
}

#[test]
fn heading_level_with_duplicate_headings_stays_owner() {
    let task = format!("T-{:02}", 1);
    let bytes = format!("# Tasks\n# Tasks\n- [ ] {task} probe\n").into_bytes();
    stays_owner("prompt", "default", "tasks-heading", PROMPT_PATH, &bytes);
}

#[test]
fn bullet_shape_is_nominated_for_preflight_tasks_well_formed_and_accepted() {
    let short = format!("T-{}", 1);
    let canonical = format!("T-{:02}", 1);
    let test_id = format!("TP-{:02}", 1);
    let bytes = format!(
            "## Status\n\nCurrent Task: {canonical}\n\n## Tasks\n\n-  [ ]  {short}: colon task stays exact\n\n## Test Plan\n\n| ID | Description | Covers |\n| --- | --- | --- |\n| {test_id} | probe | {short} |\n"
        )
        .into_bytes();
    let (repair, candidate) = nominate_and_accept(
        PREFLIGHT_GATE,
        PREFLIGHT_ORDINARY_MODE,
        "tasks-well-formed",
        PROMPT_PATH,
        &bytes,
    );
    assert_eq!(repair, "bullet-shape");
    let text = String::from_utf8(candidate).unwrap();
    assert!(text.contains(&format!("- [ ] {canonical}: colon task stays exact\n")));
    assert!(text.contains(&format!("| {test_id} | probe | {canonical} |\n")));
}

#[test]
fn bullet_shape_with_unrecognized_or_colliding_references_stays_owner() {
    let short = format!("T-{}", 1);
    let canonical = format!("T-{:02}", 1);
    let prose_reference =
        format!("## Status\n\nCurrent Task: {short}\n\n## Tasks\n\n- [ ] {short} probe\n");
    stays_owner(
        PREFLIGHT_GATE,
        PREFLIGHT_ORDINARY_MODE,
        "tasks-well-formed",
        PROMPT_PATH,
        prose_reference.as_bytes(),
    );
    let collision = format!("## Tasks\n\n- [ ] {short} one\n- [ ] {canonical} two\n");
    stays_owner(
        "refining",
        "default",
        "id-well-formed",
        SOURCE_PATH,
        collision.as_bytes(),
    );
}

#[test]
fn table_shape_is_nominated_for_refining_coverage_and_accepted() {
    let task = format!("T-{:02}", 1);
    let test_id = format!("TP-{:02}", 1);
    let bytes = format!(
            "## Tasks\n\n- [ ] {task} probe\n\n## Test Plan\n\n| ID | Description | Covers |\n| - - | :-- | --- |\n| {test_id} | probe | {task} |\n"
        )
        .into_bytes();
    let (repair, candidate) = nominate_and_accept(
        "refining",
        "default",
        "test-plan-coverage",
        SOURCE_PATH,
        &bytes,
    );
    assert_eq!(repair, "table-shape");
    assert!(String::from_utf8(candidate)
        .unwrap()
        .contains("| --- | :--- | --- |\n"));
}

#[test]
fn table_shape_is_nominated_for_finalize_review_shape_on_the_prompt() {
    let requirement = format!("R{}", 1);
    let evidence = format!("{PROMPT_PATH}:1");
    let bytes = format!(
            "## Requirements\n\n- [ ] {requirement} — probe requirement\n\n## Review Results\n\n### Finalize Review 2026-10-27\n\n| Requirement | L1 | L2 | L3 | L4 |\n| - - | --- | --- | --- | --- |\n| {requirement} | PASS — hunk and probe | PASS — file | PASS — wired | PASS — {{\"new-trust-boundaries\":{{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\"{evidence}\"]}},\"guard-preservation\":{{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\"{evidence}\"]}}}} |\n\nReview Independence: full\n"
        )
        .into_bytes();
    let (repair, _) = nominate_and_accept(
        "finalize",
        "hygiene-only",
        "finalize-review-shape",
        PROMPT_PATH,
        &bytes,
    );
    assert_eq!(repair, "table-shape");
    stays_owner(
        "finalize",
        "full",
        "finalize-review-shape",
        PROMPT_PATH,
        &bytes,
    );
    stays_owner(
        "finalize",
        "hygiene-only",
        "finalize-review-shape",
        SOURCE_PATH,
        &bytes,
    );
}

#[test]
fn table_shape_with_an_inferred_delimiter_cell_stays_owner() {
    let task = format!("T-{:02}", 1);
    let test_id = format!("TP-{:02}", 1);
    let bytes = format!(
            "## Tasks\n\n- [ ] {task} probe\n\n## Test Plan\n\n| ID | Description | Covers |\n| -- | --- | |\n| {test_id} | probe | {task} |\n"
        );
    stays_owner(
        "refining",
        "default",
        "test-plan-coverage",
        SOURCE_PATH,
        bytes.as_bytes(),
    );
}

fn retry_fixture(status_line: &str) -> String {
    let task = format!("T-{:02}", 6);
    format!(
            "## Status\n\nCurrent Task: {task}\n\n### Handoff Notes\n\n#### Retry Handoff — {task} / IMPLEMENT\n\n{status_line}\n- Problem: issue\n- Next human step: action\n\n### Deviations\n\n| Step | Plan Said | Actually Did | Why |\n| --- | --- | --- | --- |\n\n## Tasks\n\n- [ ] {task} probe\n"
        )
}

#[test]
fn retry_field_shape_is_nominated_for_preflight_retry_handoff_and_accepted() {
    let bytes = retry_fixture("- Status: OPEN — waiting on the owner").into_bytes();
    let (repair, candidate) = nominate_and_accept(
        PREFLIGHT_GATE,
        PREFLIGHT_ORDINARY_MODE,
        "retry-handoff-shape",
        PROMPT_PATH,
        &bytes,
    );
    assert_eq!(repair, "retry-field-shape");
    assert!(String::from_utf8(candidate)
        .unwrap()
        .contains("- Status: OPEN\n- Status note: — waiting on the owner\n- Problem: issue\n"));
}

#[test]
fn retry_field_shape_with_an_unknown_status_stays_owner() {
    let bytes = retry_fixture("- Status: PENDING — waiting on the owner").into_bytes();
    stays_owner(
        PREFLIGHT_GATE,
        PREFLIGHT_ORDINARY_MODE,
        "retry-handoff-shape",
        PROMPT_PATH,
        &bytes,
    );
}

#[test]
fn terminal_reverify_preflight_never_nominates_a_repair() {
    let bytes = retry_fixture("- Status: OPEN — waiting on the owner").into_bytes();
    stays_owner(
        PREFLIGHT_GATE,
        "terminal-reverify",
        "retry-handoff-shape",
        PROMPT_PATH,
        &bytes,
    );
}

#[test]
fn non_metadata_repair_appends_one_deviation_row_after_the_equality_proof() {
    let bytes = retry_fixture("- Status: OPEN — waiting on the owner");
    let task = format!("T-{:02}", 6);
    let repaired = retry_field_candidate(bytes.as_bytes()).unwrap();
    let with_row =
        append_repair_deviation_row(&repaired, "retry-field-shape", "retry-handoff-shape").unwrap();
    let text = String::from_utf8(with_row).unwrap();
    assert_eq!(text.matches("| Formatting-only repair |").count(), 1);
    assert!(text.contains(&format!(
        "| {task} | Formatting-only repair | Applied retry-field-shape for retry-handoff-shape |"
    )));
    let without_table = format!("## Tasks\n\n- [ ] {task} probe\n");
    assert_eq!(
        append_repair_deviation_row(without_table.as_bytes(), "bullet-shape", "x").unwrap(),
        without_table.as_bytes()
    );
}

#[test]
fn repair_preserves_legacy_comment_without_draft() {
    let repo = tempfile::tempdir().unwrap();
    let comment = "<!-- gal:planning-authority\nsemantic-draft: missing.en.md\nplanLanguage: zh-TW\ndraft-hash: stale\nrendered-source-hash: stale\nprompt-hash: none\nequivalence-verdict: pending\n-->\n";
    let original = format!(
            "\u{feff}## Goal\n## Requirements\n## Approach\n## Open Questions\n## Approval\n## Review Results\n{comment}"
        );
    assert!(!repo.path().join("missing.en.md").exists());
    let repaired = candidate(&RepairId::LeadingBom, original.as_bytes()).unwrap();
    ensure_protected_records_unchanged(&RepairId::LeadingBom, original.as_bytes(), &repaired)
        .unwrap();
    let repaired =
        append_repair_deviation_row(&repaired, "leading-bom", "required-sections").unwrap();
    assert!(check_passes(
        "planning",
        "required-sections",
        &repaired,
        repo.path()
    ));
    assert_eq!(repaired, original.trim_start_matches('\u{feff}').as_bytes());
    assert!(!repo.path().join("missing.en.md").exists());
}

#[test]
fn shape_projections_reject_protected_value_changes() {
    let short = format!("T-{}", 1);
    let canonical = format!("T-{:02}", 1);
    let other = format!("T-{:02}", 2);
    let bullet = format!("## Tasks\n- [ ] {short} keep\n");
    for changed in [
        format!("## Tasks\n- [x] {canonical} keep\n"),
        format!("## Tasks\n- [ ] {other} keep\n"),
        format!("## Tasks\n- [ ] {canonical}  keep\n"),
    ] {
        assert!(ensure_protected_records_unchanged(
            &RepairId::BulletShape,
            bullet.as_bytes(),
            changed.as_bytes()
        )
        .is_err());
    }
    let table = "| ID | Covers |\n| - - | :-- |\n| a | b |\n";
    for changed in [
        "| ID | Covers |\n| --- | --- |\n| a | b |\n",
        "| ID | Covers |\n| --- | :--- |\n| a | c |\n",
    ] {
        assert!(ensure_protected_records_unchanged(
            &RepairId::TableShape,
            table.as_bytes(),
            changed.as_bytes()
        )
        .is_err());
    }
    let retry = retry_fixture("- Status: OPEN — note");
    let changed = retry.replace(
        "- Status: OPEN — note",
        "- Status: RESOLVED\n- Status note: — note",
    );
    assert!(ensure_protected_records_unchanged(
        &RepairId::RetryFieldShape,
        retry.as_bytes(),
        changed.as_bytes()
    )
    .is_err());
}

#[test]
fn helper_refuses_a_format_row_when_the_same_receipt_has_an_owner_row() {
    let short = format!("T-{}", 1);
    let bytes = format!("## Tasks\n\n-  [ ]  {short} probe\n").into_bytes();
    let root = tempfile::tempdir().unwrap();
    let declaration = format_disposition_line("tasks-well-formed", "bullet-shape", PROMPT_PATH);
    let clean = probe_receipt(PREFLIGHT_GATE, PREFLIGHT_ORDINARY_MODE, &declaration);
    let accept = |receipt: &str| {
        helper_accepts(
            receipt,
            "bullet-shape",
            PREFLIGHT_GATE,
            PREFLIGHT_ORDINARY_MODE,
            PROBE_ATTEMPT,
            PROMPT_PATH,
            &bytes,
            root.path(),
        )
    };
    assert!(accept(&clean).is_ok());
    let mixed = format!("{clean}- retry-handoff-shape: owner (repair_id: none)\n");
    let error = accept(&mixed).unwrap_err();
    assert!(error.contains("owner row"), "{error}");
}

#[test]
fn bullet_projection_protects_test_plan_cells_outside_covers() {
    let short = format!("T-{}", 1);
    let canonical = format!("T-{:02}", 1);
    let test_id = format!("TP-{:02}", 1);
    let header = "## Test Plan\n\n| ID | Description | Covers |\n| --- | --- | --- |\n";
    let original = format!(
        "## Tasks\n\n- [ ] {short} probe\n\n{header}| {test_id} | see {short} | {short} |\n"
    );
    let covers_only = format!(
            "## Tasks\n\n- [ ] {canonical} probe\n\n{header}| {test_id} | see {short} | {canonical} |\n"
        );
    ensure_protected_records_unchanged(
        &RepairId::BulletShape,
        original.as_bytes(),
        covers_only.as_bytes(),
    )
    .unwrap();
    let description_changed = format!(
            "## Tasks\n\n- [ ] {canonical} probe\n\n{header}| {test_id} | see {canonical} | {canonical} |\n"
        );
    assert!(ensure_protected_records_unchanged(
        &RepairId::BulletShape,
        original.as_bytes(),
        description_changed.as_bytes()
    )
    .is_err());
}
#[test]
fn repairs_preserve_criteria_cell_bytes() {
    let criteria = r#"[{"criterion_id":"behavior","pass_condition":"a\u007cb\\c\"d"}]"#;
    let task = format!("T-{:02}", 1);
    let bytes = format!(
            "## Tasks\n-   [ ]   {task} behavior\n\n## Test Plan\n| ID | Type | Description | Covers | Criteria |\n| --- | --- | --- | --- | --- |\n| probe | integration | Behavior | {task} | {criteria} |\n"
        );
    let repaired = candidate(&RepairId::BulletShape, bytes.as_bytes()).unwrap();
    let rows = pipeline::receipt::test_plan_table::scan_test_plan_rows(
        std::str::from_utf8(&repaired).unwrap(),
    );
    assert_eq!(rows[0].criteria_cell.as_deref(), Some(criteria));
    assert_eq!(rows[0].type_cell, "integration");
    assert_eq!(rows[0].covers_cell, task);
}

#[test]
fn table_cells_rejects_lone_pipe_line() {
    assert_eq!(table_cells("|"), None);
    assert_eq!(table_cells("  |  "), None);
    assert_eq!(table_cells("| a | b |"), Some(vec![" a ", " b "]));
}

#[test]
fn table_shape_candidate_tolerates_lone_pipe_lines() {
    // The lone pipe takes the header, delimiter, and data positions in turn.
    let bytes = b"| a |\n| - |\n  |  \n| - |\n| b |\n|\n";
    assert_eq!(
        table_shape_candidate(bytes),
        Err("table repair requires one unambiguous supported delimiter row".to_string())
    );
}
