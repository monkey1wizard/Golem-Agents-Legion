use super::*;

/// A host implement `no-writeback` close succeeds only when the committed-task witness
/// holds. Otherwise its exit code and message stay as they were before the witness check.
#[test]
fn host_no_writeback_close_exit_follows_the_committed_task_witness() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(root).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(root.join("lib.rs"), "pub fn x() {}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "done"]);
    let head = git(&["rev-parse", "HEAD"]);
    let task = format!("T-{:02}", 1);
    let prompt_path = root.join(".dev/plans/close.prompt.md");
    std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
    std::fs::write(
        &prompt_path,
        format!("## Tasks\n- [x] {task} — fixture *({head})*\n  - **Files**: `lib.rs`\n"),
    )
    .unwrap();
    let host_dir = root
        .join(".dev/pipeline/close")
        .join(&task)
        .join("host-attempts");
    std::fs::create_dir_all(&host_dir).unwrap();
    // A prior completed implement attempt anchors the witness.
    std::fs::write(
            host_dir.join(format!("host_1-{task}-implement.log.md")),
            format!("GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00.000Z\nterminal_state: completed\nattempt_id: host_1\nsession_id: s1\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"),
        )
        .unwrap();
    let latest = host_dir.join(format!("host_2-{task}-implement.log.md"));
    let error = dispatch::run::HostAttemptCloseError::NoWriteback;
    let unchanged = (
        ExitCode::Error,
        format!("gal pipeline: host close recorded no-writeback: {error}"),
    );
    let passed = (
            ExitCode::Success,
            format!(
                "gal pipeline: host close passed on the committed-task witness: implement made no change to committed task {task}"
            ),
        );
    let moved = "f".repeat(40);
    let cases = [
        (
            "unmoved",
            "implement",
            Some(head.as_str()),
            Some(head.as_str()),
            &passed,
        ),
        (
            "moved",
            "implement",
            Some(head.as_str()),
            Some(moved.as_str()),
            &unchanged,
        ),
        ("legacy", "implement", None, None, &unchanged),
        (
            "test phase",
            "test",
            Some(head.as_str()),
            Some(head.as_str()),
            &unchanged,
        ),
    ];
    let mut results = Vec::new();
    for (label, phase, open_head, close_head, expected) in cases {
        let mut heads = String::new();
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
                heads.push_str(&format!("{key}: {value}\n"));
            }
        }
        std::fs::write(
                &latest,
                format!("GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00.000Z\nterminal_state: no-writeback\nattempt_id: host_2\nsession_id: s2\n{heads}---STDOUT---\n"),
            )
            .unwrap();
        let outcome = host_no_writeback_close_outcome(root, &prompt_path, &task, phase, &error);
        results.push((label, outcome, expected.clone()));
    }
    // The last case left an unmoved-HEAD log, so the witness alone would hold. A recovery
    // mirror without its immutable record makes `read_recovery` return `Err`, which
    // converge-check fails closed on, so the close must keep its old outcome too.
    assert_eq!(
        host_no_writeback_close_outcome(root, &prompt_path, &task, "implement", &error),
        passed,
        "witness holds before the recovery evidence appears"
    );
    let recovery_dir = root
        .join(".dev/pipeline/close")
        .join(&task)
        .join("implementation-recovery");
    std::fs::create_dir_all(&recovery_dir).unwrap();
    std::fs::write(recovery_dir.join("record.json"), "{}").unwrap();
    let prompt_text = std::fs::read_to_string(&prompt_path).unwrap();
    let recovery = super::super::implementation_recovery::read_recovery(
        root,
        &prompt_path,
        &prompt_text,
        &task,
    );
    let invalid_recovery =
        host_no_writeback_close_outcome(root, &prompt_path, &task, "implement", &error);
    std::env::set_current_dir(&original).unwrap();

    assert!(recovery.is_err(), "{:?}", recovery.map(|r| r.is_some()));
    assert_eq!(invalid_recovery, unchanged, "invalid recovery");

    for (label, outcome, expected) in results {
        assert_eq!(outcome, expected, "{label}");
    }
}
