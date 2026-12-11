use super::*;
use std::fs;
use tempfile::TempDir;

fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn host_attempt(task: &str, phase: &str, terminal: &str, git_head: &str) -> AttemptEvidence {
    let text = format!(
            "GAL-DISPATCH-LOG v1\ntask_id: {task}\nphase: {phase}\n\
             timestamp_start: 2026-12-07T00:00:00Z\nterminal_state: {terminal}\n\
             executor: host-subagent\nhost: claude\nattempt_id: host_1_1\n\
             session_id: claude:s1\nactual_model: claude-opus-4-6\nactual_effort: high\n\
             tier: standard\ntier_source: standard\nmodel_tier_applied: yes\ngit_head: {git_head}\n---STDOUT---\n"
        );
    let parsed = parse_log_header(&text).unwrap();
    AttemptEvidence {
        file_name: format!("host_1_1-{task}-{phase}.log.md"),
        terminal_state: parsed.terminal_state,
        timestamp_start: parsed.timestamp_start,
        evidence_contract: parsed.evidence_contract.unwrap_or_else(|| "v1".into()),
        evidence_incomplete: parsed.evidence_incomplete,
        headers: parsed.headers,
    }
}

/// A host implement `no-writeback` attempt whose log records the given HEAD observations.
fn host_no_writeback(
    task: &str,
    open_head: Option<&str>,
    close_head: Option<&str>,
) -> AttemptEvidence {
    let mut attempt = host_attempt(task, "implement", "no-writeback", "0000000");
    for (key, value) in [
        (
            dispatch::host_attempt_state::HOST_ATTEMPT_OPEN_HEAD_HEADER,
            open_head,
        ),
        (
            dispatch::host_attempt_state::HOST_ATTEMPT_CLOSE_HEAD_HEADER,
            close_head,
        ),
    ] {
        if let Some(value) = value {
            attempt.headers.insert(key.to_owned(), value.to_owned());
        }
    }
    attempt
}

fn routed_attempt(task: &str, phase: &str, terminal: &str) -> AttemptEvidence {
    let text = format!(
        "GAL-DISPATCH-LOG v1\ntask_id: {task}\nphase: {phase}\n\
             timestamp_start: 2026-12-07T00:00:00Z\nterminal_state: {terminal}\n\
             executor: codex\nattempt_id: 100-1\nsession_id: s1\n---STDOUT---\n"
    );
    let parsed = parse_log_header(&text).unwrap();
    AttemptEvidence {
        file_name: format!("0000000001-000000000-000000-{task}-{phase}-codex.log"),
        terminal_state: parsed.terminal_state,
        timestamp_start: parsed.timestamp_start,
        evidence_contract: parsed.evidence_contract.unwrap_or_else(|| "v1".into()),
        evidence_incomplete: parsed.evidence_incomplete,
        headers: parsed.headers,
    }
}

#[test]
fn committed_witness_preconditions_and_prior_implement_anchor() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("src.rs"), "pub fn a() {}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "c1"]);
    let c1 = git(root, &["rev-parse", "HEAD"]);
    let short_c1 = &c1[..7];

    fs::write(root.join("src.rs"), "pub fn a() { let _ = 1; }\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "c2"]);
    let c2 = git(root, &["rev-parse", "HEAD"]);

    let task_name = format!("T-{:02}", 1);
    let task = task_name.as_str();
    let prompt = root.join(".dev/plans/witness.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    let checked_prompt = format!(
            "# Plan Prompt: witness\n\n## Status\n\nTask Final Commit: 0000000\n\n## Tasks\n\n- [x] {task} — done *({short_c1})*\n"
        );
    fs::write(&prompt, &checked_prompt).unwrap();

    // Excluded paths (.dev/pipeline/ and prompt) do not block clean check; Status field is ignored.
    let witness_dir = root.join(".dev/pipeline/witness").join(task);
    fs::create_dir_all(&witness_dir).unwrap();
    fs::write(witness_dir.join("extra.log"), "x").unwrap();
    let (resolved, head) =
        committed_task_preconditions(root, &prompt, &checked_prompt, task).unwrap();
    assert_eq!(resolved, c1);
    assert_eq!(head, c2);

    // Unchecked task, missing note, dirty worktree, non-ancestor commit all fail.
    let unchecked = checked_prompt.replace("- [x]", "- [ ]");
    assert!(committed_task_preconditions(root, &prompt, &unchecked, task).is_none());
    let no_note = format!("## Tasks\n\n- [x] {task} — done\n");
    assert!(committed_task_preconditions(root, &prompt, &no_note, task).is_none());
    let bad_commit = format!("## Tasks\n\n- [x] {task} — done *(deadbeef1234)*\n");
    assert!(committed_task_preconditions(root, &prompt, &bad_commit, task).is_none());

    fs::write(root.join("untracked.rs"), "dirty").unwrap();
    assert!(committed_task_preconditions(root, &prompt, &checked_prompt, task).is_none());
    fs::remove_file(root.join("untracked.rs")).unwrap();

    // Prior completed implement (routed or host) witnesses host no-writeback; malformed does not.
    let prior_ok = routed_attempt(task, "implement", "completed");
    let nw = host_attempt(task, "implement", "no-writeback", &c2[..7]);
    let unmoved = host_no_writeback(task, Some(&c2), Some(&c2));
    let scan = ScanOutcome::default();
    assert!(host_committed_no_writeback_witness(
        root,
        &prompt,
        &checked_prompt,
        task,
        &scan,
        &unmoved,
        std::slice::from_ref(&prior_ok),
        |_| true,
    ));
    let mut prior_bad = routed_attempt(task, "implement", "completed");
    prior_bad.evidence_incomplete = true;
    assert!(!host_committed_no_writeback_witness(
        root,
        &prompt,
        &checked_prompt,
        task,
        &scan,
        &unmoved,
        &[prior_bad],
        |_| true,
    ));

    // HEAD moved during the attempt, or a log without both HEAD headers, never holds.
    for (label, attempt) in [
        ("moved", host_no_writeback(task, Some(&c1), Some(&c2))),
        ("no open_head", host_no_writeback(task, None, Some(&c2))),
        ("no close_head", host_no_writeback(task, Some(&c2), None)),
        ("legacy", host_no_writeback(task, None, None)),
        (
            "placeholder",
            host_no_writeback(task, Some("none"), Some("none")),
        ),
    ] {
        assert!(
            !host_committed_no_writeback_witness(
                root,
                &prompt,
                &checked_prompt,
                task,
                &scan,
                &attempt,
                std::slice::from_ref(&prior_ok),
                |_| true,
            ),
            "{label}"
        );
    }

    // classify_phase accepts host no-writeback only when accept_no_writeback is true.
    assert!(matches!(
        classify_phase(std::slice::from_ref(&nw), true, false),
        PhaseVerdict::FailClosed(_)
    ));
    assert!(matches!(
        classify_phase(&[nw], true, true),
        PhaseVerdict::Outcome(PhaseOutcome::DispatchOffload)
    ));
}

#[test]
fn committed_witness_oq12_test_and_required_audit() {
    use crate::commands::test_evidence::{
        evidence_environment, evidence_identity, EvidenceInput, SCAN_RULE_VERSION,
    };
    use crate::commands::test_evidence_index::{index_dir, index_write, Origin};

    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(root.join(".dev")).unwrap();
    fs::write(
        root.join(".dev/project.md"),
        "# Project\n\n## Protected Paths\n\n- `protected/`\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".dev/pipeline/\n.dev/plans/\n").unwrap();
    fs::write(root.join("init.txt"), "init\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "init"]);
    let init_sha = git(root, &["rev-parse", "HEAD"]);
    git(root, &["update-ref", "refs/gal/last-good", &init_sha]);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/data.txt"), "one\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let commit = git(root, &["rev-parse", "HEAD"]);
    let tree = git(root, &["rev-parse", "HEAD^{tree}"]);
    let task_name = format!("T-{:02}", 1);
    let task = task_name.as_str();
    let prompt = root.join(".dev/plans/oq12.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    let no_audit_prompt = format!(
            "# Plan Prompt: oq12\n\n## Tasks\n\n- [x] {task} — task *({commit})*\n  - **Risk**: none\n  - **Files**: `src/data.txt`\n\n## Test Results\n\n### [{task}]\n\nVerdict: PASS\n"
        );
    fs::write(&prompt, &no_audit_prompt).unwrap();
    let audit_check = prompt_audit_requirement(&prompt, &no_audit_prompt, task);
    assert!(!audit_check.required, "{}", audit_check.reason);

    let scan = ScanOutcome::default();
    let unmoved = host_no_writeback(task, Some(&commit), Some(&commit));
    // Prompt Test Results alone never counts as witness without engine record.
    assert!(!host_committed_no_writeback_witness(
        root,
        &prompt,
        &no_audit_prompt,
        task,
        &scan,
        &unmoved,
        &[],
        |_| true,
    ));

    // Seed engine evidence for commit tree.
    let toolchain = crate::commands::finalize_scope::read_toolchain_identity(root)
        .unwrap()
        .digest;
    let mut inputs = vec![EvidenceInput {
        kind: "whole-tree".to_owned(),
        path: String::new(),
        oid: tree.clone(),
    }];
    for (name, value) in evidence_environment(std::env::vars()) {
        inputs.push(EvidenceInput {
            kind: "env".to_owned(),
            path: name,
            oid: format!("set:{value}"),
        });
    }
    let key = "ab12".repeat(16);
    let listed: Vec<_> = inputs
        .iter()
        .map(|input| serde_json::json!({"kind": input.kind, "path": input.path, "oid": input.oid}))
        .collect();
    let evidence = serde_json::json!({
        "identity": evidence_identity(&key, &inputs, None),
        "unit_key": {"package": "oq12"},
        "unit_key_digest": key,
        "inputs": listed,
        "exclusions": [],
        "input_coverage": "established",
        "commit_bound": false,
        "scan_rule_version": SCAN_RULE_VERSION,
        "tested_commit": commit,
        "tested_tree": tree,
        "build_id": "build-one",
        "binary_hash": "binary-one",
        "toolchain_identity": toolchain,
    });
    let origin_record = root.join("origin.json");
    let origin = Origin {
        run_record: &origin_record,
        unit_id: "u-1",
        record_time: "2026-01-01T00:00:00.000Z",
        stdout: "",
        stderr: "",
    };
    index_write(&index_dir(root).unwrap(), &evidence, "passed", &origin).unwrap();
    let contract = pipeline::task_spec::immutable_task_digest(&no_audit_prompt);
    let directory = root.join(".dev/pipeline/oq12").join(task);
    fs::create_dir_all(&directory).unwrap();
    let record = directory.join("engine-run.json");
    let units = serde_json::json!([{"unit_id": "u-1", "status": "passed", "evidence": evidence}]);
    fs::write(
        &record,
        serde_json::json!({"contract_digest": contract, "issues": [], "units": units}).to_string(),
    )
    .unwrap();
    fs::write(
        directory.join("test-run.current.json"),
        serde_json::json!({"run": record}).to_string(),
    )
    .unwrap();

    // Without AUDIT requirement, engine TEST passes witness.
    assert!(
        committed_task_preconditions(root, &prompt, &no_audit_prompt, task).is_some(),
        "committed preconditions failed"
    );
    consumer_task_evidence(root, &prompt, &no_audit_prompt, task).unwrap();
    assert!(host_committed_no_writeback_witness(
        root,
        &prompt,
        &no_audit_prompt,
        task,
        &scan,
        &unmoved,
        &[],
        |_| true,
    ));

    // With AUDIT required (`Risk: public-api`), missing audit log/receipt fails witness.
    let audit_prompt = format!(
            "# Plan Prompt: oq12\n\n## Tasks\n\n- [x] {task} — task *({commit})*\n  - **Risk**: public-api\n\n## Test Results\n\n### [{task}]\n\nVerdict: PASS\n"
        );
    fs::write(&prompt, &audit_prompt).unwrap();
    let audit_contract = pipeline::task_spec::immutable_task_digest(&audit_prompt);
    fs::write(
        &record,
        serde_json::json!({"contract_digest": audit_contract, "issues": [], "units": units})
            .to_string(),
    )
    .unwrap();
    assert!(!host_committed_no_writeback_witness(
        root,
        &prompt,
        &audit_prompt,
        task,
        &scan,
        &unmoved,
        &[],
        |_| true,
    ));

    // Add CLEAR audit receipt + completed host audit bound to Task Final Commit.
    let audit_dir = root.join(".dev/pipeline/oq12").join(task);
    fs::create_dir_all(&audit_dir).unwrap();
    fs::write(
        audit_dir.join(format!("{task}-audit.receipt.md")),
        format!("### [{task}] 2026-12-07\n\n<!-- AUDIT_REVIEW: CLEAR -->\n"),
    )
    .unwrap();
    let mut scan_with_audit = ScanOutcome::default();
    scan_with_audit.attempts_by_phase.insert(
        "audit".into(),
        vec![host_attempt(task, "audit", "completed", &commit[..7])],
    );
    assert!(host_committed_no_writeback_witness(
        root,
        &prompt,
        &audit_prompt,
        task,
        &scan_with_audit,
        &unmoved,
        &[],
        |_| true,
    ));

    // Wrong git_head on host audit fails witness.
    let mut wrong_head_scan = ScanOutcome::default();
    wrong_head_scan.attempts_by_phase.insert(
        "audit".into(),
        vec![host_attempt(task, "audit", "completed", "0000000")],
    );
    assert!(!host_committed_no_writeback_witness(
        root,
        &prompt,
        &audit_prompt,
        task,
        &wrong_head_scan,
        &unmoved,
        &[],
        |_| true,
    ));
}

#[test]
fn classify_abandoned_routed_attempt_fails_closed() {
    let task_name = format!("T-{:02}", 1);
    let task = task_name.as_str();
    let abandoned = routed_attempt(task, "implement", "abandoned");
    assert!(matches!(
        classify_phase(std::slice::from_ref(&abandoned), true, false),
        PhaseVerdict::FailClosed(ref reason) if reason.contains("abandoned")
    ));
    assert!(matches!(
        classify_phase(&[abandoned], false, false),
        PhaseVerdict::FailClosed(ref reason) if reason.contains("abandoned")
    ));
}
