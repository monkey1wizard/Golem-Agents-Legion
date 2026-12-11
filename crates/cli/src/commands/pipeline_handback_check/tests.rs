#[test]
fn log_file_phase_covers_every_dispatch_phase() {
    use dispatch::stage::Phase;
    for phase in [
        Phase::Implement,
        Phase::Test,
        Phase::Audit,
        Phase::Investigate,
        Phase::FinalizeReview,
    ] {
        // Adding a variant breaks this exhaustive match until the list is updated.
        match phase {
            Phase::Implement
            | Phase::Test
            | Phase::Audit
            | Phase::Investigate
            | Phase::FinalizeReview => {}
        }
        let name = phase.as_str();
        assert!(super::dispatch_phase_names_longest_first().contains(&name));
        assert_eq!(
            super::log_file_phase(&format!("000001-000001-000001-task-{name}.log")),
            name
        );
        assert_eq!(
            super::log_file_phase(&format!("000001-000001-000001-task-{name}-codex.log")),
            name
        );
    }
    assert_eq!(super::dispatch_phase_names_longest_first().len(), 5);
    assert_eq!(super::log_file_phase("garbled.log"), "unknown");
}

use super::*;
use tempfile::tempdir;

#[test]
fn pipeline_terminal_decisions() {
    let decided = |decision: &str, reason: &str| {
        let tuple = HandbackTuple::from((decision, reason, true, super::NO_CONTINUE_ACTION));
        super::handback_termination(&tuple).map(|stop| stop.map(str::to_owned))
    };
    assert_eq!(decided("goal-verified", "none"), Some(None));
    for reason in HUMAN_REASONS {
        assert_eq!(
            decided("human-required", reason),
            Some(Some(reason.to_owned()))
        );
    }
    assert_eq!(decided("human-required", "unverified"), None);
    for decision in ["retry-ceiling", "stop-at", "design-defect", "gal-defect"] {
        assert_eq!(
            decided(decision, "executor-failure"),
            Some(Some(decision.to_owned()))
        );
        assert!(pipeline::stop_reason::is_stop_reason(decision));
    }
    let open: Vec<_> = super::DECISIONS
        .into_iter()
        .filter(|decision| decided(decision, "head-drift").is_none())
        .collect();
    assert_eq!(open, ["continue", "format-repair"]);
}

#[test]
fn coordinator_route_binding_recovers_persisted_attempt_digest() {
    let root = tempdir().unwrap();
    let digest = "a".repeat(64);
    std::fs::write(
            root.path().join("coordinator.json"),
            serde_json::json!({
                "task_id": "task-a",
                "phase": "implement",
                "last_verified_evidence": format!("implement-dispatch:Success;route_digest=sha256:{digest}")
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        super::coordinator_route_binding(root.path()),
        Some((
            "task-a".into(),
            "implement".into(),
            format!("sha256:{digest}")
        ))
    );
}

fn host_pin(mode: pipeline::preflight_pin::DispatchMode) -> pipeline::preflight_pin::PreflightPin {
    pipeline::preflight_pin::PreflightPin {
        host: Some("codex".into()),
        dispatch_mode: mode,
        run_id: "fixture-run".into(),
    }
}

fn host_headers() -> BTreeMap<String, String> {
    [("executor", "host-subagent"), ("host", "codex")]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect()
}

fn routed_headers() -> BTreeMap<String, String> {
    [("executor".to_string(), "codex".to_string())]
        .into_iter()
        .collect()
}

const ALL_PHASES: [dispatch::stage::Phase; 5] = [
    dispatch::stage::Phase::Implement,
    dispatch::stage::Phase::Test,
    dispatch::stage::Phase::Audit,
    dispatch::stage::Phase::Investigate,
    dispatch::stage::Phase::FinalizeReview,
];

/// Dispatch turns an absent route into a host-subagent attempt when the
/// routed pin names a host, so that host attempt is valid evidence.
#[test]
fn handback_host_resolves_absent_route_despite_raw_routed_pin() {
    let pin = host_pin(pipeline::preflight_pin::DispatchMode::Routed);
    for phase in ALL_PHASES {
        assert!(attempt_matches_pin(&host_headers(), phase, Some(&pin)));
        assert!(!attempt_matches_pin(&host_headers(), phase, None));
    }
}

#[test]
fn handback_routed_pin_rejects_host_attempts_that_do_not_match_the_pinned_host() {
    let pin = host_pin(pipeline::preflight_pin::DispatchMode::Routed);
    let unpinned = pipeline::preflight_pin::PreflightPin {
        host: None,
        ..host_pin(pipeline::preflight_pin::DispatchMode::Routed)
    };
    for phase in ALL_PHASES {
        // A routed pin without a host cannot own a host attempt.
        assert!(!attempt_matches_pin(
            &host_headers(),
            phase,
            Some(&unpinned)
        ));
        // The host header must equal the pinned host.
        for host in [None, Some("claude"), Some("unknown")] {
            let mut headers = host_headers();
            headers.remove("host");
            if let Some(host) = host {
                headers.insert("host".into(), host.into());
            }
            assert!(!attempt_matches_pin(&headers, phase, Some(&pin)));
        }
        // A host header on a routed executor contradicts the routed pin.
        let mut routed_with_host = routed_headers();
        routed_with_host.insert("host".into(), "codex".into());
        assert!(!attempt_matches_pin(&routed_with_host, phase, Some(&pin)));
        assert!(attempt_matches_pin(&routed_headers(), phase, Some(&pin)));
    }
}

#[test]
fn handback_host_pin_accepts_routed_attempts_in_every_phase() {
    let requested = host_pin(pipeline::preflight_pin::DispatchMode::HostSubagent);
    for phase in ALL_PHASES {
        assert!(attempt_matches_pin(
            &host_headers(),
            phase,
            Some(&requested)
        ));
        let mut routed_override = routed_headers();
        routed_override.insert("route_digest".into(), format!("sha256:{}", "a".repeat(64)));
        assert_eq!(
            attempt_matches_pin(&routed_override, phase, Some(&requested)),
            true,
            "routed attempt in {}",
            phase.as_str()
        );
        let mut malformed_override = routed_headers();
        malformed_override.insert("route_digest".into(), "sha256:bad".into());
        assert!(!attempt_matches_pin(
            &malformed_override,
            phase,
            Some(&requested)
        ));
        assert_eq!(
            attempt_matches_pin(&routed_headers(), phase, Some(&requested)),
            true,
            "configured routed attempt in {}",
            phase.as_str()
        );
        let mut other_host = host_headers();
        other_host.insert("host".into(), "claude".into());
        assert!(!attempt_matches_pin(&other_host, phase, Some(&requested)));
    }
    let finalize = dispatch::stage::Phase::FinalizeReview;
    let mut routed_with_host = routed_headers();
    routed_with_host.insert("host".into(), "codex".into());
    assert!(!attempt_matches_pin(
        &routed_with_host,
        finalize,
        Some(&requested)
    ));
    let mut host_executor_only = host_headers();
    host_executor_only.remove("host");
    assert!(!attempt_matches_pin(
        &host_executor_only,
        finalize,
        Some(&requested)
    ));
    assert!(!attempt_matches_pin(
        &BTreeMap::new(),
        finalize,
        Some(&requested)
    ));
}

#[test]
fn handback_without_a_pin_accepts_only_routed_attempts() {
    for phase in ALL_PHASES {
        assert!(attempt_matches_pin(&routed_headers(), phase, None));
        assert!(!attempt_matches_pin(&host_headers(), phase, None));
        assert!(!attempt_matches_pin(&BTreeMap::new(), phase, None));
    }
}

#[test]
fn phase_names_attribute_only_as_one_issue_token() {
    assert_eq!(attributable_phase("scaffold"), "scaffold");
    assert_eq!(attributable_phase("finalize-review"), "finalize-review");
    assert_eq!(attributable_phase(""), "unknown");
    for (name, token) in [
        ("two words", "two%20words"),
        ("phase=x", "phase%3Dx"),
        ("tab\tname", "tab%09name"),
        ("newline\nname", "newline%0Aname"),
        ("100%", "100%25"),
    ] {
        assert_eq!(attributable_phase(name), token, "{name:?}");
    }
}

#[test]
fn handback_host_requires_exact_verification_independence_separately_from_review() {
    let valid = "Verification Independence: DEGRADED_HOST_SUBAGENT\nReview Independence: full\n";
    assert!(host_verification_independence(valid));
    for invalid in [
        "",
        "Review Independence: DEGRADED_HOST_SUBAGENT",
        "Verification Independence: full",
        "Verification Independence: DEGRADED_BUNDLED",
        "Verification Independence: DEGRADED_SAME_RUNTIME",
        "Verification Independence: DEGRADED_HOST_SUBAGENT extra",
    ] {
        assert!(!host_verification_independence(invalid));
    }
    assert!(!host_verification_independence(&format!("{valid}{valid}")));
}

#[test]
fn handback_host_scan_rejects_failed_evidence_even_with_passing_convergence() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().unwrap();
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();
    let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
    std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
    std::fs::write(&prompt_path, "fixture").unwrap();
    let scope = dir.path().join(".dev/pipeline/fixture");
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(
        scope.join("preflight.receipt.md"),
        "host: codex\ndispatch_mode: host-subagent\nrun_id: fixture-run\n",
    )
    .unwrap();
    let task = tid(1);
    let task_dir = scope.join(&task);
    std::fs::create_dir_all(&task_dir).unwrap();
    let log = task_dir.join(format!("000002-000001-000001-{task}-implement.log"));
    let valid_prompt = &format!(
            "Verification Independence: DEGRADED_HOST_SUBAGENT\nReview Independence: full\n## Tasks\n- [x] {task} — fixture\n"
        );
    std::fs::write(
            task_dir.join(format!("000001-000001-000001-{task}-implement.log")),
            format!("GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00Z\nterminal_state: completed\nattempt_id: routed-attempt\nsession_id: routed-session\n---STDOUT---\n"),
        )
        .unwrap();
    for terminal in [
        "completed",
        "started",
        "host-session-invalid",
        "model-tier-mismatch",
        "no-writeback",
    ] {
        std::fs::write(&log, format!("GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: {terminal}\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n")).unwrap();
        assert_eq!(
            host_dispatch_evidence(&prompt_path, valid_prompt, dir.path()).is_empty(),
            terminal == "completed",
            "{terminal}"
        );
        assert!(!host_dispatch_evidence(
            &prompt_path,
            &format!("Review Independence: full\n## Tasks\n- [x] {task} — fixture\n"),
            dir.path(),
        )
        .is_empty());
    }
    let valid_attempt = format!(
            "GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: completed\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
        );
    for invalid_field in [
        "session_id: fixture-session\n",
        "actual_model: gpt-6.1-sol\n",
        "tier: standard\n",
        "model_tier_applied: yes\n",
    ] {
        std::fs::write(&log, valid_attempt.replace(invalid_field, "")).unwrap();
        assert!(
            !host_dispatch_evidence(&prompt_path, valid_prompt, dir.path()).is_empty(),
            "host completion missing {invalid_field:?} must fail closed"
        );
    }
    std::fs::write(&log, valid_attempt).unwrap();
    assert!(host_dispatch_evidence(&prompt_path, valid_prompt, dir.path()).is_empty());
    std::env::set_current_dir(original).unwrap();
}

#[test]
fn handback_host_header_in_superseded_attempt_requires_pin() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().unwrap();
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();
    let task = tid(1);
    let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
    std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
    std::fs::write(&prompt_path, "fixture").unwrap();
    let scope = dir.path().join(".dev/pipeline/fixture");
    let task_dir = scope.join(&task);
    std::fs::create_dir_all(&task_dir).unwrap();
    let first = task_dir.join(format!("000001-000001-000001-{task}-implement.log"));
    let latest = task_dir.join(format!("000002-000001-000001-{task}-implement.log"));
    std::fs::write(
            &first,
            format!("GAL-DISPATCH-LOG v1\nexecutor: codex\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00Z\nterminal_state: completed\nattempt_id: host-header-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"),
        )
        .unwrap();
    std::fs::write(
            &latest,
            format!("GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: completed\nattempt_id: routed-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"),
        )
        .unwrap();

    let passed = host_dispatch_evidence(
        &prompt_path,
        &format!("## Tasks\n- [x] {task} — fixture\n"),
        dir.path(),
    )
    .is_empty();
    std::env::set_current_dir(original).unwrap();
    assert!(
        !passed,
        "a retained host header must require a pin even when the latest attempt is routed"
    );
}

#[test]
fn host_evidence_issue_set_is_independent_of_directory_order() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let original = std::env::current_dir().unwrap();
    let attempt = |executor: &str, host: &str, task: &str| {
        format!(
                "GAL-DISPATCH-LOG v1\nexecutor: {executor}\n{host}task_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: completed\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
            )
    };
    // Directory listings are usually name-ordered, so placing the host task
    // first and then last covers both visiting orders.
    for host_position in [1, 3] {
        let dir = tempdir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
        std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
        std::fs::write(&prompt_path, "fixture").unwrap();
        let scope = dir.path().join(".dev/pipeline/fixture");
        for number in 1..=3 {
            let task = tid(number);
            std::fs::create_dir_all(scope.join(&task)).unwrap();
            let log = if number == host_position {
                attempt("host-subagent", "host: codex\n", &task)
            } else {
                attempt("codex", "", &task)
            };
            std::fs::write(
                scope
                    .join(&task)
                    .join(format!("000001-000001-000001-{task}-implement.log")),
                log,
            )
            .unwrap();
        }
        let declared: String = (1..=3)
            .map(|number| format!("- [x] {} — fixture\n", tid(number)))
            .collect();
        let issues =
            host_dispatch_evidence(&prompt_path, &format!("## Tasks\n{declared}"), dir.path());
        std::env::set_current_dir(&original).unwrap();
        assert_eq!(
            issues,
            vec![host_issue(
                &tid(host_position),
                "implement",
                HostDispatchReason::ModeMismatch
            )],
            "host task at position {host_position}"
        );
    }
}

// Task ids are composed at runtime, never written as digit literals in source
// (a stale `T-<digits>` literal is just dead data; the naming gate enforces this).
fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

fn tuple(decision: &str, reason: &str, authorized: bool, action: &str) -> HandbackTuple {
    (decision, reason, authorized, action).into()
}

fn prompt(tasks: &str, status: &str, extra: &str) -> String {
    format!("# fixture\n\n## Tasks\n{tasks}\n\n## Status\nCurrent Task: {status}\n\n{extra}\n")
}

fn prompt_file(text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempdir().expect("fixture directory");
    let path = dir.path().join("fixture.prompt.md");
    std::fs::write(&path, text).expect("fixture prompt");
    (dir, path)
}

fn host_evidence_fixture(root: &Path, task: &str, phase: &str, terminal_state: &str) {
    let scope = root.join(".dev/pipeline/fixture");
    std::fs::create_dir_all(scope.join(task)).unwrap();
    std::fs::write(
        scope.join("preflight.receipt.md"),
        "host: codex\ndispatch_mode: host-subagent\nrun_id: fixture-run\n",
    )
    .unwrap();
    let log = scope
        .join(task)
        .join(format!("000001-000001-000001-{task}-{phase}.log"));
    std::fs::write(
            log,
            format!(
                "GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: {phase}\ntimestamp_start: 2026-10-15T00:00:00Z\nterminal_state: {terminal_state}\nattempt_id: fixture-attempt\nsession_id: fixture-session\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
            ),
        )
        .unwrap();
}

fn bound_goal_receipt(prompt_path: &Path, prompt: &str, head: &str) -> String {
    format!(
            "prompt_path: {}\nprompt_sha256: {:x}\nhead: {head}\nchecked_tasks: {}\ncurrent_task: —\nmust_have_1: expected\ncommand: cargo test -p gal-cli pipeline_handback_check\nverdict: VERIFIED\n",
            prompt_path.to_string_lossy().replace('\\', "/"),
            Sha256::digest(prompt.as_bytes()),
            checked_projection(prompt)
        )
}

fn initialize_fixture_repo(root: &Path) {
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "user.email", "fixture@example.invalid"],
        vec!["config", "user.name", "Fixture"],
        vec!["commit", "--quiet", "--allow-empty", "-m", "fixture"],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
}

/// Reads the test repository's HEAD through the process CWD. Every caller
/// must already hold the binary-wide `ENV_GUARD` for its whole body, since
/// the code under test resolves the repo from the CWD too — taking the lock
/// here instead would leave that second read unprotected, and would
/// deadlock against a caller that already holds it.
fn current_head() -> String {
    git_head(Path::new(".")).expect("test repository HEAD")
}

fn handback(reason: &str, task: &str, phase: &str, head: &str) -> String {
    let drift = if reason == "head-drift" {
        format!(
            "Baseline HEAD: {}\nObserved HEAD: {head}\n",
            "0123456789abcdef0123456789abcdef01234567"
        )
    } else {
        String::new()
    };
    format!(
            "#### Human Handback — {reason}\nStatus: OPEN\nReason: {reason}\nTask: {task}\nPhase: {phase}\nProducer: {}\nProducer state: blocked\nNext human step: await the required decision\nWhat to check: the blocked task output\nExpected result: the output matches the task goal\nPass/fail rule: pass when every goal item is met\nGit HEAD: {head}\n{drift}",
            expected_producer(reason)
        )
}

#[test]
fn pipeline_handback_check_table_covers_all_decisions_reasons_and_collisions() {
    // The code under test resolves the repo from the process CWD, so this
    // test must hold the binary-wide lock every CWD-mutating test takes.
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let head = current_head();
    let (t1, t2, t99) = (tid(1), tid(2), tid(99));
    let checked = format!("- [x] {t1} — complete *({head})*");
    let unchecked = format!("- [x] {t1} — complete *({head})*\n- [ ] {t2} — pending");

    let mut cases: Vec<(&str, HandbackTuple)> = vec![
        (
            "T1 checked/T2 unchecked",
            tuple(
                "continue",
                "none",
                false,
                &format!("/gal pipeline <prompt> from {t2}"),
            ),
        ),
        (
            "all checked without goal",
            tuple("continue", "none", false, RUN_GOAL_BACKWARD_VERIFICATION),
        ),
        (
            "retry below ceiling",
            tuple("continue", "none", false, RUN_GOAL_BACKWARD_VERIFICATION),
        ),
        (
            "retry at ceiling",
            tuple("retry-ceiling", "none", true, NO_CONTINUE_ACTION),
        ),
        (
            "fresh bound goal",
            tuple("goal-verified", "none", true, NO_CONTINUE_ACTION),
        ),
        (
            "proven stop-at",
            tuple("stop-at", "none", true, NO_CONTINUE_ACTION),
        ),
        (
            "stop-at nonexistent",
            tuple(
                "continue",
                "none",
                false,
                &format!("repair-stop-at-target {t99}"),
            ),
        ),
        (
            "stop-at unchecked",
            tuple(
                "continue",
                "none",
                false,
                &format!("/gal pipeline <prompt> from {t2} stop-at {t2}"),
            ),
        ),
        (
            "stop-at wrong target",
            tuple(
                "continue",
                "none",
                false,
                &format!("/gal pipeline <prompt> from {t2} stop-at {t2}"),
            ),
        ),
        (
            "stop-at stale convergence",
            tuple(
                "continue",
                "none",
                false,
                &format!("repair-stop-at-convergence {t1}"),
            ),
        ),
    ];

    for reason in HUMAN_REASONS {
        cases.push((
            reason,
            tuple("human-required", reason, true, NO_CONTINUE_ACTION),
        ));
    }

    for collision in [
        "human handback missing",
        "human handback duplicate",
        "human handback wrong reason",
        "human handback wrong task",
        "human handback wrong phase",
        "human handback stale HEAD",
        "head-drift missing baseline",
        "head-drift equal baseline",
        "foreign goal",
        "earlier HEAD goal",
        "changed prompt goal",
        "malformed goal",
        "forged VERIFIED prose",
        "incomplete phase evidence",
        "invented interruption marker",
        "malformed pin evidence",
    ] {
        cases.push((
            collision,
            tuple("continue", "none", false, RUN_GOAL_BACKWARD_VERIFICATION),
        ));
    }

    cases.push((
        "design-defect stop",
        tuple(
            "design-defect",
            "same-premise-gate-repair",
            true,
            NO_CONTINUE_ACTION,
        ),
    ));
    cases.push((
        "format-repair stop",
        tuple("format-repair", "none", false, NO_CONTINUE_ACTION),
    ));
    cases.push((
        "gal-defect stop",
        tuple("gal-defect", "executor-failure", true, NO_CONTINUE_ACTION),
    ));
    assert_eq!(cases.len(), 35, "fixture inventory changed without review");
    assert!(DECISIONS.iter().all(|decision| {
        cases
            .iter()
            .any(|(_, expected)| expected.decision == *decision)
    }));

    let (dir, path) = prompt_file(&prompt(&unchecked, "—", ""));
    let (actual, _) = classify(
        &path,
        &std::fs::read_to_string(&path).unwrap(),
        Path::new("."),
        None,
        "",
        "",
    );
    assert_eq!(actual, cases[0].1, "case: {}", cases[0].0);
    drop(dir);

    let (dir, path) = prompt_file(&prompt(&checked, "—", ""));
    let text = std::fs::read_to_string(&path).unwrap();
    let (actual, _) = classify(&path, &text, Path::new("."), None, "", "");
    assert_eq!(actual, cases[1].1, "case: {}", cases[1].0);
    drop(dir);

    let retry =
        format!("Test Retry Count: 3\n#### Retry Handoff — {t1} / IMPLEMENT\nStatus: OPEN\n");
    let (dir, path) = prompt_file(&prompt(&checked, &t1, &retry));
    let text = std::fs::read_to_string(&path).unwrap();
    let (actual, _) = classify(&path, &text, Path::new("."), None, "", "");
    assert_eq!(actual, cases[3].1, "case: {}", cases[3].0);
    drop(dir);

    for (index, reason) in HUMAN_REASONS.iter().enumerate() {
        let phase = match *reason {
            "security-protected-path" => "AUDIT",
            "goal-gaps-blocked" => "VERIFY",
            "head-drift" => "CONVERGE",
            "boundary-scope-decision" => "BOUNDARY",
            _ => "CONVERGE",
        };
        let text = prompt(&checked, "—", &handback(reason, &t1, phase, &head));
        let (dir, path) = prompt_file(&text);
        let (actual, _) = classify(&path, &text, Path::new("."), None, "", "");
        assert_eq!(actual, cases[10 + index].1, "case: {}", cases[10 + index].0);
        drop(dir);
    }
}

struct HostPairsCwd(PathBuf);

impl Drop for HostPairsCwd {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

#[test]
fn host_evidence_pairs_preserve_human_and_unchecked_routing() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let original = std::env::current_dir().unwrap();
    let root = tempdir().unwrap();
    initialize_fixture_repo(root.path());
    std::env::set_current_dir(root.path()).unwrap();
    // Restores the directory before `root` is removed, also when an assertion
    // fails. A removed process directory breaks every later test.
    let _cwd = HostPairsCwd(original);
    // The command passes an absolute repository root.
    let repo = root.path();
    std::fs::create_dir_all(root.path().join(".dev/plans")).unwrap();
    let (t1, t2) = (tid(1), tid(2));
    let head = current_head();
    let tasks = format!("- [x] {t1}\n- [ ] {t2}");
    let handback_text = prompt(
        &tasks,
        "—",
        &format!(
            "{}\nVerification Independence: DEGRADED_HOST_SUBAGENT\n",
            handback("goal-gaps-blocked", &t1, "VERIFY", &head)
        ),
    );
    let prompt_path = root.path().join(".dev/plans/fixture.prompt.md");
    std::fs::write(&prompt_path, &handback_text).unwrap();

    host_evidence_fixture(root.path(), &t1, "implement", "completed");
    let passing = classify(&prompt_path, &handback_text, repo, None, "", "");
    assert_eq!(passing.0.decision, "human-required");
    assert_eq!(passing.0.continue_action, NO_CONTINUE_ACTION);
    assert!(!passing.1.contains("host_dispatch_evidence: fail"));

    host_evidence_fixture(root.path(), &t1, "implement", "started");
    let failing = classify(&prompt_path, &handback_text, repo, None, "", "");
    assert_eq!(failing.0, passing.0);
    assert_eq!(failing.0.continue_action, NO_CONTINUE_ACTION);
    assert!(failing.1.contains("host_dispatch_evidence: fail"));

    let unchecked_text = prompt(
        &tasks,
        "—",
        "Verification Independence: DEGRADED_HOST_SUBAGENT\n",
    );
    std::fs::write(&prompt_path, &unchecked_text).unwrap();
    host_evidence_fixture(root.path(), &t1, "implement", "completed");
    let passing = classify(&prompt_path, &unchecked_text, repo, None, "", "");
    assert_eq!(passing.0.decision, "continue");
    assert_eq!(
        passing.0.continue_action,
        format!("/gal pipeline <prompt> from {t2}")
    );
    assert!(!passing.1.contains("host_dispatch_evidence: fail"));

    host_evidence_fixture(root.path(), &t1, "implement", "started");
    let failing = classify(&prompt_path, &unchecked_text, repo, None, "", "");
    assert_eq!(failing.0, passing.0);
    assert_eq!(failing.0.continue_action, passing.0.continue_action);
    assert!(!failing
        .0
        .continue_action
        .contains(RUN_GOAL_BACKWARD_VERIFICATION));
    assert!(failing.1.contains("host_dispatch_evidence: fail"));
}

#[test]
fn failed_host_evidence_blocks_fresh_goal_and_annotates_terminal_receipts() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let original = std::env::current_dir().unwrap();
    let root = tempdir().unwrap();
    initialize_fixture_repo(root.path());
    std::env::set_current_dir(root.path()).unwrap();
    std::fs::create_dir_all(root.path().join(".dev/plans")).unwrap();
    let task = tid(1);
    let head = current_head();
    let tasks = format!("- [x] {task}");
    let goal_text = prompt(
        &tasks,
        "—",
        "Verification Independence: DEGRADED_HOST_SUBAGENT\n",
    );
    let prompt_path = root.path().join(".dev/plans/fixture.prompt.md");
    std::fs::write(&prompt_path, &goal_text).unwrap();
    let scope = root.path().join(".dev/pipeline/fixture");
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(
        scope.join("goal-verification.receipt.md"),
        bound_goal_receipt(&prompt_path, &goal_text, &head),
    )
    .unwrap();

    host_evidence_fixture(root.path(), &task, "implement", "completed");
    assert!(host_dispatch_evidence(
        &prompt_path,
        &format!(
            "Verification Independence: DEGRADED_HOST_SUBAGENT\n## Tasks\n- [x] {task} — fixture\n"
        ),
        root.path()
    )
    .is_empty());
    host_evidence_fixture(root.path(), &task, "implement", "started");
    let (tuple, receipt) = classify(&prompt_path, &goal_text, Path::new("."), None, "", "");
    assert_eq!(tuple.decision, "continue");
    assert_eq!(tuple.continue_action, RUN_GOAL_BACKWARD_VERIFICATION);
    assert_ne!(tuple.decision, "goal-verified");
    assert!(receipt.contains("host_dispatch_evidence: fail"));

    let retry =
        format!("Test Retry Count: 3\n#### Retry Handoff — {task} / IMPLEMENT\nStatus: OPEN\n");
    let retry_text = prompt(&tasks, &task, &retry);
    std::fs::write(&prompt_path, &retry_text).unwrap();
    let (retry_tuple, retry_receipt) =
        classify(&prompt_path, &retry_text, Path::new("."), None, "", "");
    assert_eq!(retry_tuple.decision, "retry-ceiling");
    assert!(retry_receipt.contains("host_dispatch_evidence: fail"));

    let stop_at_text = prompt(&format!("- [x] {task} — complete *({head})*"), "—", "");
    std::fs::write(&prompt_path, &stop_at_text).unwrap();
    std::fs::write(root.path().join(".dev/plans/fixture.md"), &stop_at_text).unwrap();
    for phase in ["implement", "test", "audit"] {
        host_evidence_fixture(root.path(), &task, phase, "completed");
    }
    std::fs::write(scope.join("preflight.receipt.md"), "invalid pin\n").unwrap();
    let surface = check_three_surface_and_task(&task, &prompt_path, &stop_at_text, root.path());
    assert_eq!(surface.state, CheckState::Pass, "{}", surface.summary);
    assert_eq!(
        check_task_commit(&task, &stop_at_text, root.path()).state,
        CheckState::Pass
    );
    assert_eq!(
        check_cursor_cleared(&task, &stop_at_text).state,
        CheckState::Pass
    );
    assert!(convergence(&prompt_path, &stop_at_text, root.path(), &task));
    let (stop_tuple, stop_receipt) = classify(
        &prompt_path,
        &stop_at_text,
        root.path(),
        Some(&task),
        "",
        "",
    );
    assert_eq!(stop_tuple.decision, "stop-at");
    assert!(stop_receipt.contains("host_dispatch_evidence: fail"));
    std::env::set_current_dir(original).unwrap();
}

#[test]
fn human_handback_collisions_fail_closed() {
    // The code under test resolves the repo from the process CWD, so this
    // test must hold the binary-wide lock every CWD-mutating test takes.
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let head = current_head();
    let (t1, t2) = (tid(1), tid(2));
    let valid = handback("goal-gaps-blocked", &t1, "VERIFY", &head);
    assert!(valid_human(
        &valid,
        "goal-gaps-blocked",
        &t1,
        "VERIFY",
        &head
    ));
    assert!(!valid_human("", "goal-gaps-blocked", &t1, "VERIFY", &head));
    assert!(!valid_human(
        &format!("{valid}\n{valid}"),
        "goal-gaps-blocked",
        &t1,
        "VERIFY",
        &head
    ));
    let resolved = valid.replace("Status: OPEN", "Status: RESOLVED");
    assert!(valid_human(
        &format!("{resolved}\n{valid}"),
        "goal-gaps-blocked",
        &t1,
        "VERIFY",
        &head
    ));
    assert!(!valid_human(
        &valid.replace(
            "Reason: goal-gaps-blocked",
            "Reason: security-protected-path"
        ),
        "goal-gaps-blocked",
        &t1,
        "VERIFY",
        &head
    ));
    assert!(!valid_human(
        &valid,
        "goal-gaps-blocked",
        &t2,
        "VERIFY",
        &head
    ));
    assert!(!valid_human(
        &valid,
        "goal-gaps-blocked",
        &t1,
        "AUDIT",
        &head
    ));
    assert!(!valid_human(
        &valid,
        "goal-gaps-blocked",
        &t1,
        "VERIFY",
        "0".repeat(40).as_str()
    ));
}

#[test]
fn retry_ceiling_open_status_ignores_ascii_case_and_needs_the_current_task() {
    let task = tid(9);
    let text = |current: &str, status: &str| {
        prompt(
            &format!("- [ ] {task}"),
            current,
            &format!("Test Retry Count: 3\n#### Retry Handoff — {task} / TEST\n{status}\n"),
        )
    };
    for status in [
        "Status: OPEN",
        "- Status: OPEN",
        "status: open",
        "- STATUS: Open",
    ] {
        assert!(retry_ceiling(&text(&task, status), &task), "{status}");
    }
    for status in ["Status: RESOLVED", "Status: OPENED", "- Status:"] {
        assert!(!retry_ceiling(&text(&task, status), &task), "{status}");
    }
    // A cleared cursor never names the task, so it never triggers the rule.
    assert!(!retry_ceiling(&text("—", "Status: OPEN"), &task));
}

#[test]
fn tp_04_binding_evidence_stays_at_scope_root() {
    let workdir = Path::new("/repo");
    let prompt = Path::new(".dev/plans/fix-foo.prompt.md");
    assert_eq!(
        resolve_log_dir_override(workdir, Some(prompt), None).unwrap(),
        Some(PathBuf::from("/repo/.dev/pipeline/fix-foo"))
    );
}

#[test]
fn host_dispatch_issue_receipt_lines_are_sorted_and_keep_summary() {
    let mut issues = vec![
        host_issue("task-b", "test", HostDispatchReason::NotCompleted),
        host_issue(
            "task-a",
            "test",
            HostDispatchReason::NoWritebackWithoutWitness,
        ),
        host_issue("task-a", "implement", HostDispatchReason::MalformedLog),
        host_issue("task-a", "implement", HostDispatchReason::ModeMismatch),
        host_issue("task-a", "audit", HostDispatchReason::ExecutorMismatch),
        host_issue(
            "unknown",
            "unknown",
            HostDispatchReason::UnreadableLogDirectory,
        ),
        host_issue("task-a", "implement", HostDispatchReason::ModeMismatch),
    ];
    // The production sort orders by reason text, not by enum declaration order.
    sort_host_issues(&mut issues);
    assert_eq!(issues.len(), 6, "an exact repeat is dropped");
    let receipt = annotate_host_dispatch_evidence("receipt".into(), &issues);
    assert!(receipt.starts_with("receipt\nhost_dispatch_evidence: fail\n"));
    assert!(receipt.contains("host_dispatch_evidence_issue: task=task-a phase=audit reason=executor-mismatch\nhost_dispatch_evidence_issue: task=task-a phase=implement reason=malformed-log\nhost_dispatch_evidence_issue: task=task-a phase=implement reason=mode-mismatch\nhost_dispatch_evidence_issue: task=task-a phase=test reason=no-writeback-without-witness\nhost_dispatch_evidence_issue: task=task-b phase=test reason=not-completed\nhost_dispatch_evidence_issue: task=unknown phase=unknown reason=unreadable-log-directory"));
    assert_eq!(
        annotate_host_dispatch_evidence("receipt".into(), &[]),
        "receipt"
    );
}

#[test]
fn terminal_decisions_emit_no_continue_action() {
    for decision in [
        "goal-verified",
        "human-required",
        "retry-ceiling",
        "stop-at",
    ] {
        let tuple = tuple(decision, "none", true, NO_CONTINUE_ACTION);
        assert_eq!(
            tuple.continue_action, NO_CONTINUE_ACTION,
            "decision: {decision}"
        );
        assert!(annotate_host_dispatch_evidence(
            "receipt".into(),
            &[host_issue(
                "unknown",
                "unknown",
                HostDispatchReason::ModeMismatch
            )]
        )
        .contains("host_dispatch_evidence: fail"));
    }
}

#[test]
fn command_removes_stale_receipt_before_rejection_or_prompt_resolution() {
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let original = std::env::current_dir().expect("current directory");
    let fixture = tempdir().expect("fixture directory");
    std::env::set_current_dir(fixture.path()).expect("fixture cwd");

    let prompt_path = fixture.path().join("fixture.prompt.md");
    let receipt = fixture.path().join("receipt.md");
    std::fs::write(&prompt_path, prompt(&format!("- [x] {}", tid(1)), "—", ""))
        .expect("fixture prompt");
    std::fs::write(&receipt, "stale").expect("stale receipt");
    assert_eq!(
        cmd_pipeline_handback_check(&[
            "pipeline-handback-check".into(),
            prompt_path.to_string_lossy().into_owned(),
            "--receipt".into(),
            receipt.to_string_lossy().into_owned(),
            "--stop-at".into(),
            "foo".into(),
        ]),
        ExitCode::Error
    );
    assert!(!receipt.exists());

    std::fs::write(&receipt, "stale").expect("stale receipt");
    let missing = fixture.path().join("missing.prompt.md");
    assert_eq!(
        cmd_pipeline_handback_check(&[
            "pipeline-handback-check".into(),
            missing.to_string_lossy().into_owned(),
            "--receipt".into(),
            receipt.to_string_lossy().into_owned(),
        ]),
        ExitCode::Usage
    );
    assert!(!receipt.exists());

    std::env::set_current_dir(original).expect("restore current directory");
    drop(fixture);
}

#[test]
fn pending_stop_at_does_not_suppress_retry_or_human_handback() {
    // The code under test resolves the repo from the process CWD, so this
    // test must hold the binary-wide lock every CWD-mutating test takes.
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let head = current_head();
    let t1 = tid(1);
    let t2 = tid(2);
    let retry =
        format!("Test Retry Count: 3\n\n#### Retry Handoff — {t1} / IMPLEMENT\nStatus: OPEN\n");
    let (dir, path) = prompt_file(&prompt(&format!("- [x] {t1}\n- [ ] {t2}"), &t1, &retry));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        classify(&path, &text, Path::new("."), Some(&t2), "", "")
            .0
            .decision,
        "retry-ceiling"
    );
    drop(dir);

    let handback = handback("goal-gaps-blocked", &t1, "VERIFY", &head);
    let (dir, path) = prompt_file(&prompt(&format!("- [x] {t1}\n- [ ] {t2}"), "—", &handback));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        classify(&path, &text, Path::new("."), Some(&t2), "", "")
            .0
            .decision,
        "human-required"
    );
    drop(dir);
}

#[test]
fn continuation_actions_advance_preserve_stop_target_and_select_verification() {
    // The code under test resolves the repo from the process CWD, so this
    // test must hold the binary-wide lock every CWD-mutating test takes.
    let _env_guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let head = current_head();
    let (t1, t2, t99) = (tid(1), tid(2), tid(99));
    let tasks = format!("- [x] {t1} — complete *({head})*\n- [ ] {t2} — pending");
    let (dir, path) = prompt_file(&prompt(&tasks, "—", ""));
    let text = std::fs::read_to_string(&path).unwrap();

    let pending = classify(&path, &text, Path::new("."), Some(&t2), "", "").0;
    assert_eq!(pending.decision, "continue");
    assert_eq!(
        pending.continue_action,
        format!("/gal pipeline <prompt> from {t2} stop-at {t2}")
    );

    let invalid = classify(&path, &text, Path::new("."), Some(&t99), "", "").0;
    assert_eq!(
        invalid.continue_action,
        format!("repair-stop-at-target {t99}")
    );
    drop(dir);

    let (dir, path) = prompt_file(&prompt(&format!("- [x] {t1}"), "—", ""));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        classify(&path, &text, Path::new("."), None, "", "")
            .0
            .continue_action,
        RUN_GOAL_BACKWARD_VERIFICATION
    );
    assert_eq!(
        classify(&path, &text, Path::new("."), Some(&t1), "", "")
            .0
            .continue_action,
        format!("repair-stop-at-convergence {t1}")
    );
    drop(dir);
}

#[test]
fn parser_and_binding_primitives_reject_malformed_or_foreign_records() {
    let (t1, t2) = (tid(1), tid(2));
    assert_eq!(
        parse_args(&[]).unwrap_err(),
        "pipeline-handback-check requires a <prompt> path"
    );
    assert_eq!(
        parse_args(&["--unknown".into(), "x.md".into()]).unwrap_err(),
        "unknown option '--unknown'"
    );
    assert!(task_id(&t1));
    assert!(!task_id("T-x"));
    assert!(valid_head("0123456789abcdef0123456789abcdef01234567"));
    assert!(!valid_head("foreign"));
    assert!(valid_continue_action(
        "continue",
        RUN_GOAL_BACKWARD_VERIFICATION
    ));
    assert!(valid_continue_action(
        "continue",
        &format!("/gal pipeline <prompt> from {t1} stop-at {t2}")
    ));
    assert!(!valid_continue_action(
        "continue",
        &format!("gal.exe pipeline <prompt> from {t1} stop-at {t2}")
    ));
    assert!(!valid_continue_action(
        "continue",
        "gal.exe pipeline-handback-check <prompt>"
    ));
    assert_eq!(
        checked_projection(&format!("## Tasks\n- [x] {t2}\n- [x] {t1}")),
        format!("{t1},{t2}")
    );

    let record = parse_key_values(
            "prompt_path: foreign\nprompt_sha256: deadbeef\nhead: foreign\nverdict: VERIFIED\nevidence: advisory\ncommand: fake",
        );
    assert_ne!(value(&record, &["prompt_path"]), Some("current"));
    assert_eq!(value(&record, &["verdict"]), Some("VERIFIED"));
    assert_eq!(record.generic_evidence.len(), 1);
    assert!(!complete_must_haves(&record));
    assert_eq!(record.commands.len(), 1);

    let complete = parse_key_values("must_have_1: first\nmust_have_2: second");
    assert!(complete_must_haves(&complete));
    for malformed in [
        "must_have_2: gap",
        "must_have_1: first\nmust_have_1: duplicate",
        "must_have_x: malformed",
        "must_have_0: zero",
        "must_have_01: non-canonical",
        "MUST_HAVE_1: wrong-case",
        "must-have-1: wrong-separator",
        "must_have_1:",
    ] {
        assert!(
            !complete_must_haves(&parse_key_values(malformed)),
            "malformed must-have schema passed: {malformed}"
        );
    }
}

#[test]
fn goal_binding_predicate_projection_is_ordered() {
    let mut result = GoalBindingResult {
        prompt_path: true,
        prompt_hash: true,
        head: true,
        checked_task_projection: true,
        cursor: true,
        must_haves: true,
        commands: true,
        verdict: true,
    };
    assert_eq!(
        result.predicate_states().collect::<Vec<_>>(),
        vec![
            ("prompt-path", Some(true)),
            ("prompt-hash", Some(true)),
            ("head", Some(true)),
            ("checked-task-projection", Some(true)),
            ("cursor", Some(true)),
            ("must-haves", Some(true)),
            ("commands", Some(true)),
            ("verdict", Some(true)),
        ]
    );
    assert!(result.passed());
    assert!(result.failed_predicates().is_empty());

    result.prompt_hash = false;
    assert!(!result.passed());
    assert_eq!(result.failed_predicates(), vec!["prompt-hash"]);
}

/// A repository with one declared task, real required evidence published through the
/// producer, and the process directory set to it for the whole test.
struct ChainFixture {
    _guard: std::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    original: PathBuf,
    prompt_path: PathBuf,
    prompt_text: String,
}

impl Drop for ChainFixture {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original);
    }
}

impl ChainFixture {
    fn new() -> Self {
        let guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let original = std::env::current_dir().unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "fixture@example.invalid"],
            vec!["config", "user.name", "Fixture"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            assert!(std::process::Command::new("git")
                .current_dir(dir.path())
                .args(&args)
                .status()
                .unwrap()
                .success());
        }
        let prompt_path = dir.path().join(".dev/plans/fixture.prompt.md");
        std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
        let prompt_text = format!(
            "## Tasks\n- [x] {} — first\n- [x] {} — second\n",
            tid(1),
            tid(2)
        );
        std::fs::write(&prompt_path, &prompt_text).unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let prompt_path = std::fs::canonicalize(prompt_path).unwrap();
        Self {
            _guard: guard,
            dir,
            original,
            prompt_path,
            prompt_text,
        }
    }

    fn scope_dir(&self) -> PathBuf {
        self.dir.path().join(".dev/pipeline/fixture")
    }

    fn publish_as(&self, kind: &str, id: &str, phase: &str, attempt: &str) -> Result<(), String> {
        use super::super::usage_capture as capture;
        let custody = super::super::run_state::custody::OperationCustody::acquire(
            self.dir.path(),
            "fixture",
        )?;
        let scope = crate::commands::required_scope::required_scope(
            &custody,
            self.dir.path(),
            &self.prompt_path,
            kind,
            id,
            phase,
        )?;
        capture::publish_provider_attempt(
            &custody,
            &scope.key,
            &scope.facts,
            &scope.workdir,
            attempt,
            &capture::ProviderRoute {
                resolved_mode: "routed".into(),
                host_identity: None,
                effective_route: None,
                route_sha256: None,
                reason: "configured-route".into(),
            },
        )
    }

    fn publish(&self, task: &str, attempt: &str) {
        self.publish_as("task", task, "implement", attempt).unwrap();
    }

    fn write_log(&self, task: &str, order: u32, attempt: &str, terminal: &str) -> PathBuf {
        let dir = self.scope_dir().join(task);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{order:06}-000001-000001-{task}-implement.log"));
        std::fs::write(
                &path,
                format!("GAL-DISPATCH-LOG v1\nexecutor: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00Z\nterminal_state: {terminal}\nattempt_id: {attempt}\nsession_id: fixture-session\n---STDOUT---\n"),
            )
            .unwrap();
        path
    }

    fn issues(&self) -> Vec<HostDispatchIssue> {
        host_dispatch_evidence(&self.prompt_path, &self.prompt_text, self.dir.path())
    }

    fn reasons(&self) -> Vec<(String, String, &'static str)> {
        self.issues()
            .into_iter()
            .map(|issue| (issue.task, issue.phase, issue.reason.as_str()))
            .collect()
    }
}

#[test]
fn required_chain_keeps_a_newer_failed_or_missing_attempt_visible() {
    let fixture = ChainFixture::new();
    let task = tid(1);
    fixture.publish(&task, "attempt-a");
    fixture.write_log(&task, 1, "attempt-a", "completed");
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    fixture.publish(&task, "attempt-b");
    let newest = fixture.write_log(&task, 2, "attempt-b", "started");
    assert!(fixture
        .reasons()
        .contains(&(task.clone(), "implement".into(), "not-completed")));
    std::fs::remove_file(&newest).unwrap();
    assert_eq!(
        fixture.reasons(),
        vec![(task.clone(), "implement".into(), "required-attempt-missing")],
        "a surviving older success must not hide the newer obligation"
    );
    std::fs::remove_dir_all(fixture.scope_dir().join(&task)).unwrap();
    assert_eq!(
        fixture.reasons(),
        vec![(task.clone(), "implement".into(), "required-attempt-missing")]
    );
    fixture.write_log(&task, 3, "attempt-b", "completed");
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn duplicate_logs_for_one_required_attempt_are_refused() {
    let fixture = ChainFixture::new();
    let task = tid(1);
    fixture.publish(&task, "attempt-a");
    fixture.write_log(&task, 1, "attempt-a", "completed");
    fixture.write_log(&task, 2, "attempt-a", "completed");
    assert!(fixture
        .reasons()
        .contains(&(task, "implement".into(), "malformed-log")));
}

#[test]
fn auxiliary_directories_form_no_task_but_dispatch_markers_do_not_pass() {
    let fixture = ChainFixture::new();
    let scope = fixture.scope_dir();
    for (dir, file) in [("goal-verification", "run.log"), ("test", "test.log")] {
        std::fs::create_dir_all(scope.join(dir)).unwrap();
        std::fs::write(
            scope.join(dir).join(file),
            "plain output, no dispatch header",
        )
        .unwrap();
    }
    std::fs::write(scope.join("goal-verification.receipt.md"), "receipt").unwrap();
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());

    let stray = tid(9);
    std::fs::create_dir_all(scope.join(&stray)).unwrap();
    std::fs::write(
        scope
            .join(&stray)
            .join(format!("1700000001-000000001-000001-{stray}-implement.log")),
        "not a real log at all",
    )
    .unwrap();
    assert_eq!(
        fixture.reasons(),
        vec![(stray.clone(), "unknown".into(), "unexpected-dispatch-scope")]
    );
    std::fs::remove_dir_all(scope.join(&stray)).unwrap();
    std::fs::create_dir_all(scope.join("notes").join("host-attempts")).unwrap();
    assert_eq!(
        fixture.reasons(),
        vec![(
            "notes".into(),
            "unknown".into(),
            "unexpected-dispatch-scope"
        )]
    );
    // A declared task keeps the strict scanner.
    std::fs::remove_dir_all(scope.join("notes")).unwrap();
    let task = tid(1);
    std::fs::create_dir_all(scope.join(&task)).unwrap();
    std::fs::write(
        scope
            .join(&task)
            .join(format!("1700000001-000000001-000001-{task}-implement.log")),
        "not a real log at all",
    )
    .unwrap();
    assert_eq!(
        fixture.reasons(),
        vec![(task, "implement".into(), "malformed-log")]
    );
}

#[test]
fn chain_verification_refuses_gaps_forks_and_wrong_links() {
    use super::super::usage_capture as capture;
    let fixture = ChainFixture::new();
    let task = tid(1);
    fixture.publish(&task, "attempt-a");
    fixture.publish(&task, "attempt-b");
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    let worktree = capture::evidence_path_text(&std::fs::canonicalize(fixture.dir.path()).unwrap());
    let prompt = capture::evidence_path_text(&fixture.prompt_path);
    let run = capture::plan_evidence_run_id(&common, Path::new(&worktree), &fixture.prompt_path);
    let chains = capture::read_plan_chains(&store, &run, &worktree, &prompt, "fixture").unwrap();
    let events = chains[&(task.clone(), "implement".to_string())].clone();
    assert_eq!(events.len(), 4);
    capture::verify_chain(&events).unwrap();
    assert_eq!(
        capture::latest_required(&events)
            .unwrap()
            .0
            .attempt_id
            .as_deref(),
        Some("attempt-b")
    );
    let mutated = |change: &dyn Fn(&mut Vec<pipeline::report::EvidenceRecord>)| {
        let mut copy = events.clone();
        change(&mut copy);
        capture::verify_chain(&copy)
    };
    assert!(
        mutated(&|e| {
            e.remove(1);
        })
        .is_err(),
        "a gap"
    );
    assert!(
        mutated(&|e| e[2].content["sequence"] = 2.into()).is_err(),
        "a duplicate sequence"
    );
    assert!(
        mutated(&|e| e[1].content["previous_event_id"] = "other".into()).is_err(),
        "wrong predecessor"
    );
    assert!(
        mutated(&|e| e[2].content["previous_expected_event_id"] = serde_json::Value::Null).is_err(),
        "wrong expected predecessor"
    );
    assert!(
        mutated(&|e| e[3].content["expected_event_id"] = e[0].event_id.clone().into()).is_err(),
        "disposition pairs the wrong expected"
    );
    assert!(
        mutated(&|e| e[1].content["expected_event_id"] = serde_json::Value::Null).is_err(),
        "provider disposition without expected"
    );
    assert!(
        mutated(&|e| e[0].content["required"] = false.into()).is_err(),
        "expected not required"
    );
    assert!(
        mutated(&|e| e[2].content["scope_id"] = tid(99).into()).is_err(),
        "mixed scopes"
    );
}

#[test]
fn corrupt_or_foreign_evidence_is_refused() {
    let fixture = ChainFixture::new();
    let task = tid(1);
    fixture.publish(&task, "attempt-a");
    fixture.write_log(&task, 1, "attempt-a", "completed");
    assert!(fixture.issues().is_empty());
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    let mut record = None;
    let mut stack = vec![common.join("gal/evidence/v1")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .to_string_lossy()
                .contains("expected-attempt-a.record.json")
            {
                record = Some(path);
            }
        }
    }
    let record = record.expect("published expected record");
    let original = std::fs::read(&record).unwrap();
    std::fs::write(&record, b"corrupt").unwrap();
    assert!(fixture.reasons().contains(&(
        "unknown".into(),
        "unknown".into(),
        "evidence-chain-invalid"
    )));
    std::fs::write(&record, &original).unwrap();
    assert!(fixture.issues().is_empty());
}

#[test]
fn non_model_dispositions_never_stand_in_for_a_required_attempt() {
    use super::super::usage_capture as capture;
    let fixture = ChainFixture::new();
    let (first, second) = (tid(1), tid(2));
    fixture.publish(&first, "attempt-a");
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(fixture.dir.path(), "fixture")
            .unwrap();
    let scope = crate::commands::required_scope::required_scope(
        &custody,
        fixture.dir.path(),
        &fixture.prompt_path,
        "task",
        &first,
        "implement",
    )
    .unwrap();
    capture::publish_non_model_disposition(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "text-one",
        &capture::NonModelDisposition::Text {
            authority_sha256: capture::text_authority_sha256(
                &scope.facts.prompt_sha256,
                &first,
                "implement",
                &scope.facts.commit,
            ),
            result_binding: serde_json::json!({"task_id": first, "phase": "implement",
                    "commit": scope.facts.commit, "result_section": "Status"}),
        },
    )
    .unwrap();
    drop(custody);
    assert_eq!(
        fixture.reasons(),
        vec![(
            first.clone(),
            "implement".into(),
            "required-attempt-missing"
        )],
        "a text disposition must not hide the earlier required attempt"
    );
    // A text phase with no earlier obligation records its disposition and needs no log.
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(fixture.dir.path(), "fixture")
            .unwrap();
    let scope = crate::commands::required_scope::required_scope(
        &custody,
        fixture.dir.path(),
        &fixture.prompt_path,
        "task",
        &second,
        "implement",
    )
    .unwrap();
    capture::publish_non_model_disposition(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "text-two",
        &capture::NonModelDisposition::Text {
            authority_sha256: capture::text_authority_sha256(
                &scope.facts.prompt_sha256,
                &second,
                "implement",
                &scope.facts.commit,
            ),
            result_binding: serde_json::json!({"task_id": second, "phase": "implement",
                    "commit": scope.facts.commit, "result_section": "Status"}),
        },
    )
    .unwrap();
    // A documentation disposition must reference real accepted evidence.
    capture::publish_non_model_disposition(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "documentation-one",
        &capture::NonModelDisposition::Documentation {
            accepted_evidence_ref: serde_json::json!({
                "run_id": scope.key.run_id, "event_id": "absent", "sha256": "2".repeat(64)
            }),
        },
    )
    .unwrap();
    drop(custody);
    let reasons = fixture.reasons();
    assert!(reasons.contains(&(second, "implement".into(), "evidence-chain-invalid")));
}

#[test]
fn more_than_one_page_of_events_is_read_and_the_newest_obligation_wins() {
    let fixture = ChainFixture::new();
    let task = tid(1);
    let attempts = 130u32;
    for number in 0..attempts {
        fixture.publish(&task, &format!("attempt-{number:04}"));
    }
    for number in 0..attempts - 1 {
        fixture.write_log(
            &task,
            number + 1,
            &format!("attempt-{number:04}"),
            "completed",
        );
    }
    assert_eq!(
        fixture.reasons(),
        vec![(task.clone(), "implement".into(), "required-attempt-missing")]
    );
    fixture.write_log(
        &task,
        attempts,
        &format!("attempt-{:04}", attempts - 1),
        "completed",
    );
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn chain_reader_refuses_a_manifest_list_beyond_its_bound_and_foreign_bindings() {
    use super::super::usage_capture as capture;
    let fixture = ChainFixture::new();
    let task = tid(1);
    fixture.publish(&task, "attempt-a");
    fixture.publish(&task, "attempt-b");
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    let worktree = capture::evidence_path_text(&std::fs::canonicalize(fixture.dir.path()).unwrap());
    let prompt = capture::evidence_path_text(&fixture.prompt_path);
    let run = capture::plan_evidence_run_id(&common, Path::new(&worktree), &fixture.prompt_path);
    let mut total = 0usize;
    let mut after: Option<String> = None;
    loop {
        let page = store
            .list_page(
                &run,
                after.as_deref(),
                pipeline::usage::store::MAX_PAGE_LIMIT,
            )
            .unwrap();
        total += page.entries.len();
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert!(total >= 4, "two attempts publish four chain records");
    assert!(
        capture::read_plan_chains_bounded(&store, &run, &worktree, &prompt, "fixture", total)
            .is_ok(),
        "a list exactly at the bound is read"
    );
    let overflow =
        capture::read_plan_chains_bounded(&store, &run, &worktree, &prompt, "fixture", total - 1)
            .unwrap_err();
    assert!(overflow.contains("overflow"), "{overflow}");
    let foreign = capture::read_plan_chains(&store, &run, &worktree, "/other/prompt.md", "fixture")
        .unwrap_err();
    assert!(foreign.contains("another plan or run"), "{foreign}");
    let other_scope =
        capture::read_plan_chains(&store, &run, &worktree, &prompt, "other").unwrap_err();
    assert!(other_scope.contains("another plan or run"), "{other_scope}");
}

#[test]
fn a_pinned_gate_refuses_an_attempt_that_only_a_legacy_expected_record_announces() {
    use super::super::usage_capture as capture;
    let fixture = ChainFixture::new();
    let task = tid(1);
    fixture.write_log(&task, 1, "attempt-v1", "completed");
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    capture::expect_attempt(
        &common,
        fixture.dir.path(),
        "pin-run-legacy",
        "fixture",
        "attempt-v1",
        "implement",
        Some(&fixture.prompt_path),
    )
    .unwrap();
    // Without a pin the legacy profile stays valid.
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    std::fs::create_dir_all(fixture.scope_dir()).unwrap();
    std::fs::write(
        fixture.scope_dir().join("preflight.receipt.md"),
        "host: none\ndispatch_mode: routed\nrun_id: pin-run-legacy\n",
    )
    .unwrap();
    assert_eq!(
        fixture.reasons(),
        vec![(task, "implement".into(), "legacy-expected-only")]
    );
}

const HOST_HEADERS: &str = "executor: host-subagent\nhost: claude\nactual_model: claude-sonnet-5-5\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n";

fn write_pin_receipt(fixture: &ChainFixture, host: &str, mode: &str, run: &str) {
    std::fs::create_dir_all(fixture.scope_dir()).unwrap();
    std::fs::write(
        fixture.scope_dir().join("preflight.receipt.md"),
        format!("host: {host}\ndispatch_mode: {mode}\nrun_id: {run}\n"),
    )
    .unwrap();
}

fn announce_v1(fixture: &ChainFixture, run: &str, attempt: &str) {
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    super::super::usage_capture::expect_attempt(
        &common,
        fixture.dir.path(),
        run,
        "fixture",
        attempt,
        "implement",
        Some(&fixture.prompt_path),
    )
    .unwrap();
}

/// Writes one attempt log. A host log goes under `host-attempts`, a routed log
/// beside the other task logs. Rewriting the same name replaces the log.
#[allow(clippy::too_many_arguments)]
fn write_attempt_log(
    fixture: &ChainFixture,
    task: &str,
    attempt: &str,
    start: &str,
    terminal: &str,
    headers: &str,
    host_log: bool,
) {
    let dir = fixture.scope_dir().join(task);
    let (dir, name) = if host_log {
        (dir.join("host-attempts"), format!("{attempt}.log.md"))
    } else {
        (dir, format!("{attempt}-000001-000001-{task}-implement.log"))
    };
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
            dir.join(name),
            format!("GAL-DISPATCH-LOG v1\n{headers}task_id: {task}\nphase: implement\ntimestamp_start: {start}\nterminal_state: {terminal}\nattempt_id: {attempt}\nsession_id: fixture-session\n---STDOUT---\n"),
        )
        .unwrap();
}

fn publish_route(
    fixture: &ChainFixture,
    task: &str,
    attempt: &str,
    route: super::super::usage_capture::ProviderRoute,
) {
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(fixture.dir.path(), "fixture")
            .unwrap();
    let scope = crate::commands::required_scope::required_scope(
        &custody,
        fixture.dir.path(),
        &fixture.prompt_path,
        "task",
        task,
        "implement",
    )
    .unwrap();
    super::super::usage_capture::publish_provider_attempt(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        attempt,
        &route,
    )
    .unwrap();
}

fn history_record(fixture: &ChainFixture, run: &str, host: &str, mode: &str, until: u64) {
    use super::super::usage_capture as capture;
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    let worktree = std::fs::canonicalize(fixture.dir.path()).unwrap();
    capture::publish_pin_history(
        &common,
        &worktree,
        capture::PinHistory {
            canonical_worktree: capture::evidence_path_text(&worktree),
            canonical_prompt_path: capture::evidence_path_text(&fixture.prompt_path),
            plan_scope: "fixture".into(),
            run_id: run.into(),
            host: host.into(),
            dispatch_mode: mode.into(),
            effective_from_unix: 0,
            effective_until_unix: until,
            source_receipt_sha256: None,
        },
    )
    .unwrap();
}

fn history_fixture() -> ChainFixture {
    let mut fixture = ChainFixture::new();
    fixture
        .prompt_text
        .push_str("Verification Independence: DEGRADED_HOST_SUBAGENT\n");
    std::fs::write(&fixture.prompt_path, &fixture.prompt_text).unwrap();
    write_pin_receipt(&fixture, "claude", "host-subagent", "history-run");
    fixture
}

fn history_host(fixture: &ChainFixture, task: &str, host: &str, start: &str) {
    write_attempt_log(
        fixture,
        task,
        "history-attempt",
        start,
        "completed",
        &HOST_HEADERS.replace("host: claude", &format!("host: {host}")),
        true,
    );
}

#[test]
fn pin_history_checker_switched_hosts_pass() {
    let fixture = history_fixture();
    history_record(
        &fixture,
        "history-run",
        "codex",
        "host-subagent",
        1000000000,
    );
    history_host(&fixture, &tid(1), "codex", "epoch+999999999s");
    history_host(&fixture, &tid(2), "claude", "epoch+1000000001s");
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn pin_history_checker_unrecorded_host_fails() {
    let fixture = history_fixture();
    history_record(
        &fixture,
        "history-run",
        "codex",
        "host-subagent",
        1000000000,
    );
    history_host(&fixture, &tid(1), "claude", "epoch+999999999s");
    assert!(fixture
        .reasons()
        .contains(&(tid(1), "implement".into(), "executor-mismatch")));
}

#[test]
fn pin_history_checker_other_run_is_ignored() {
    let fixture = history_fixture();
    history_record(&fixture, "other-run", "codex", "host-subagent", 1000000000);
    history_host(&fixture, &tid(1), "claude", "epoch+999999999s");
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn pin_history_checker_switch_second_uses_new_pin() {
    let fixture = history_fixture();
    history_record(
        &fixture,
        "history-run",
        "codex",
        "host-subagent",
        1000000000,
    );
    history_host(&fixture, &tid(1), "claude", "epoch+1000000000s");
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn pin_history_checker_unreadable_start_fails() {
    let fixture = history_fixture();
    history_record(
        &fixture,
        "history-run",
        "codex",
        "host-subagent",
        1000000000,
    );
    history_host(&fixture, &tid(1), "claude", "bad-time");
    assert!(!fixture.issues().is_empty());
}

#[test]
fn pin_history_checker_witness_uses_its_own_pin() {
    let fixture = history_fixture();
    write_pin_receipt(&fixture, "claude", "host-subagent", "history-run");
    history_record(&fixture, "history-run", "none", "routed", 1000000000);
    let task = tid(1);
    write_attempt_log(
        &fixture,
        &task,
        "000001",
        "epoch+999999999s",
        "completed",
        "executor: codex\n",
        false,
    );
    write_attempt_log(
        &fixture,
        &task,
        "000002",
        "epoch+1000000000s",
        "no-writeback",
        "executor: codex\n",
        false,
    );
    assert!(
        !fixture
            .reasons()
            .contains(&(task, "implement".into(), "no-writeback-without-witness")),
        "{:?}",
        fixture.reasons()
    );
}

#[test]
fn pin_history_checker_invalid_history_falls_back() {
    let fixture = history_fixture();
    history_record(
        &fixture,
        "history-run",
        "codex",
        "host-subagent",
        1000000000,
    );
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    fn damage(dir: &Path) -> bool {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() && damage(&path) {
                return true;
            }
            if path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("pinhist-")
                    && name.to_string_lossy().ends_with(".record.json")
            }) {
                std::fs::write(path, []).unwrap();
                return true;
            }
        }
        false
    }
    assert!(damage(&common.join("gal/evidence/v1")));
    history_host(&fixture, &tid(1), "claude", "epoch+999999999s");
    assert_eq!(
        fixture.reasons(),
        vec![("unknown".into(), "unknown".into(), "evidence-chain-invalid")]
    );
}

fn first_v2_second(fixture: &ChainFixture) -> u64 {
    let pin = crate::commands::run_state::preflight_pin::read_pin(&fixture.prompt_path).unwrap();
    required_attempts(&fixture.prompt_path, fixture.dir.path(), Some(&pin))
        .2
        .first_v2_secs
        .expect("a v2 record was published")
}

#[test]
fn a_v1_only_attempt_before_the_first_v2_publication_is_valid_legacy_evidence() {
    let fixture = ChainFixture::new();
    let (early, late) = (tid(1), tid(2));
    announce_v1(&fixture, "pin-run-legacy", "attempt-early");
    write_attempt_log(
        &fixture,
        &early,
        "attempt-early",
        "epoch+1000000000s",
        "completed",
        "executor: codex\n",
        false,
    );
    fixture.publish(&late, "attempt-late");
    fixture.write_log(&late, 1, "attempt-late", "completed");
    write_pin_receipt(&fixture, "none", "routed", "pin-run-legacy");
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    // The legacy checks still judge the grandfathered attempt.
    write_attempt_log(
        &fixture,
        &early,
        "attempt-early",
        "epoch+1000000000s",
        "started",
        "executor: codex\n",
        false,
    );
    assert!(
        fixture
            .reasons()
            .contains(&(early.clone(), "implement".into(), "not-completed")),
        "{:?}",
        fixture.reasons()
    );
}

/// A pinned run with a v1 expected record and no v2 publication. The log start and
/// the pinned run id are the inputs under test.
fn legacy_only_fixture(run_id: &str, start: &str) -> ChainFixture {
    let fixture = ChainFixture::new();
    let early = tid(1);
    announce_v1(&fixture, run_id, "attempt-early");
    write_attempt_log(
        &fixture,
        &early,
        "attempt-early",
        start,
        "completed",
        "executor: codex\n",
        false,
    );
    write_pin_receipt(&fixture, "none", "routed", run_id);
    fixture
}

#[test]
fn a_run_pinned_before_the_v2_rule_without_v2_publication_is_legacy_evidence() {
    let before = V2_RULE_LANDED_EPOCH_SECS - 86_400;
    let fixture = legacy_only_fixture(
        &format!("{before}-4242"),
        &format!("epoch+{}s", before + 60),
    );
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn a_run_pinned_after_the_v2_rule_without_v2_publication_stays_refused() {
    let early = tid(1);
    let refused = vec![(early, "implement".to_string(), "legacy-expected-only")];
    let at = V2_RULE_LANDED_EPOCH_SECS;
    for run_start in [at, at + 3600] {
        let fixture = legacy_only_fixture(
            &format!("{run_start}-4242"),
            &format!("epoch+{}s", run_start + 60),
        );
        assert_eq!(fixture.reasons(), refused, "run {run_start}");
    }
    // A run pinned before the rule still refuses an attempt that started after it,
    // and one whose start time cannot be read.
    let before = at - 86_400;
    for start in [format!("epoch+{at}s"), "not a time".to_string()] {
        let fixture = legacy_only_fixture(&format!("{before}-4242"), &start);
        assert_eq!(fixture.reasons(), refused, "start {start}");
    }
}

#[test]
fn a_v2_publication_keeps_the_original_rule_for_a_run_pinned_before_the_v2_rule() {
    let before = V2_RULE_LANDED_EPOCH_SECS - 86_400;
    let fixture = ChainFixture::new();
    let (early, late) = (tid(1), tid(2));
    let run = format!("{before}-4242");
    announce_v1(&fixture, &run, "attempt-early");
    fixture.publish(&late, "attempt-late");
    fixture.write_log(&late, 1, "attempt-late", "completed");
    write_pin_receipt(&fixture, "none", "routed", &run);
    let first = first_v2_second(&fixture);
    let refused = vec![(
        early.clone(),
        "implement".to_string(),
        "legacy-expected-only",
    )];
    // A v2 record exists, so the pin time is ignored and the original rule judges
    // the start against the first v2 record.
    for (start, valid) in [(first + 3600, false), (first, false), (first - 1, true)] {
        write_attempt_log(
            &fixture,
            &early,
            "attempt-early",
            &format!("epoch+{start}s"),
            "completed",
            "executor: codex\n",
            false,
        );
        if valid {
            assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
        } else {
            assert_eq!(fixture.reasons(), refused, "start {start}");
        }
    }
}

#[test]
fn a_malformed_pinned_run_id_is_never_legacy_evidence() {
    let before = V2_RULE_LANDED_EPOCH_SECS - 86_400;
    let early = tid(1);
    let refused = vec![(early, "implement".to_string(), "legacy-expected-only")];
    // Run ids that the evidence store accepts, so the gate sees an announcement.
    for run_id in [
        "pin-run-legacy".to_string(),
        format!("{before}"),
        format!("{before}-0"),
        format!("{before}-12a"),
        format!("{before}-4242-1"),
        "0-4242".to_string(),
        "123-4242".to_string(),
        "99999999999999999999999-4242".to_string(),
    ] {
        let fixture = legacy_only_fixture(&run_id, &format!("epoch+{}s", before + 60));
        assert_eq!(fixture.reasons(), refused, "run id {run_id}");
    }
    // Forms that the store itself refuses, and the reader on its own.
    for run_id in [
        format!("{before}-"),
        format!("-{before}"),
        format!("+{before}-4242"),
        format!("{before}-4242-"),
        String::new(),
        "-".to_string(),
    ] {
        assert!(!pin_predates_v2_rule(&run_id), "run id {run_id:?}");
    }
    assert_eq!(run_id_epoch_secs(&format!("{before}-4242")), Some(before));
    assert!(pin_predates_v2_rule(&format!("{before}-4242")));
    assert!(!pin_predates_v2_rule(&format!(
        "{}-4242",
        V2_RULE_LANDED_EPOCH_SECS
    )));
}
#[test]
fn a_v1_only_attempt_at_or_after_the_first_v2_publication_stays_refused() {
    let fixture = ChainFixture::new();
    let (early, late) = (tid(1), tid(2));
    announce_v1(&fixture, "pin-run-legacy", "attempt-early");
    fixture.publish(&late, "attempt-late");
    fixture.write_log(&late, 1, "attempt-late", "completed");
    write_pin_receipt(&fixture, "none", "routed", "pin-run-legacy");
    let first = first_v2_second(&fixture);
    let refused = vec![(
        early.clone(),
        "implement".to_string(),
        "legacy-expected-only",
    )];
    for start in [
        format!("epoch+{first}s"),
        format!("epoch+{}s", first + 3600),
        "2100-01-01T00:00:00Z".to_string(),
        "2026-10-14T00:00:00Y".to_string(),
    ] {
        write_attempt_log(
            &fixture,
            &early,
            "attempt-early",
            &start,
            "completed",
            "executor: codex\n",
            false,
        );
        assert_eq!(fixture.reasons(), refused, "start {start}");
    }
    write_attempt_log(
        &fixture,
        &early,
        "attempt-early",
        &format!("epoch+{}s", first - 1),
        "completed",
        "executor: codex\n",
        false,
    );
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    write_attempt_log(
        &fixture,
        &early,
        "attempt-early",
        "2000-01-01T00:00:00Z",
        "completed",
        "executor: codex\n",
        false,
    );
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn a_host_attempt_without_a_route_digest_header_matches_its_obligation() {
    use super::super::usage_capture as capture;
    let mut fixture = ChainFixture::new();
    fixture
        .prompt_text
        .push_str("Verification Independence: DEGRADED_HOST_SUBAGENT\n");
    std::fs::write(&fixture.prompt_path, &fixture.prompt_text).unwrap();
    let task = tid(1);
    write_pin_receipt(&fixture, "claude", "host-subagent", "pin-run-host");
    write_attempt_log(
        &fixture,
        &task,
        "host_old_abandoned",
        "2026-11-17T18:40:58.000Z",
        "abandoned",
        &format!("{HOST_HEADERS}prior_terminal_state: started\n"),
        true,
    );
    publish_route(
        &fixture,
        &task,
        "host_new_completed",
        capture::ProviderRoute {
            resolved_mode: "host-subagent".into(),
            host_identity: Some("claude".into()),
            effective_route: Some(serde_json::json!({"host": "claude"})),
            route_sha256: Some(format!("sha256:{}", "a".repeat(64))),
            reason: String::new(),
        },
    );
    write_attempt_log(
        &fixture,
        &task,
        "host_new_completed",
        "2026-11-17T19:34:48.000Z",
        "completed",
        HOST_HEADERS,
        true,
    );
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    // A bound coordinator route digest is never compared on a host log.
    std::fs::write(
        fixture.scope_dir().join("coordinator.json"),
        serde_json::json!({"task_id": task, "phase": "implement",
                "active_attempt": {"task_id": task, "phase": "implement",
                    "route_binding": {"digest": "c".repeat(64)}}})
        .to_string(),
    )
    .unwrap();
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    // Another host identity still fails.
    write_attempt_log(
        &fixture,
        &task,
        "host_new_completed",
        "2026-11-17T19:34:48.000Z",
        "completed",
        &HOST_HEADERS.replace("host: claude", "host: codex"),
        true,
    );
    assert!(
        fixture
            .reasons()
            .contains(&(task.clone(), "implement".into(), "mode-mismatch")),
        "{:?}",
        fixture.reasons()
    );
    // A routed log cannot stand in for a host obligation.
    std::fs::remove_file(
        fixture
            .scope_dir()
            .join(&task)
            .join("host-attempts/host_new_completed.log.md"),
    )
    .unwrap();
    write_attempt_log(
        &fixture,
        &task,
        "host_new_completed",
        "2026-11-17T19:34:48.000Z",
        "completed",
        "executor: codex\n",
        false,
    );
    assert!(
        fixture
            .reasons()
            .contains(&(task, "implement".into(), "mode-mismatch")),
        "{:?}",
        fixture.reasons()
    );
}

#[test]
fn a_routed_attempt_with_a_wrong_route_digest_still_fails() {
    use super::super::usage_capture as capture;
    let fixture = ChainFixture::new();
    let task = tid(1);
    write_pin_receipt(&fixture, "none", "routed", "pin-run-routed");
    let published = format!("sha256:{}", "a".repeat(64));
    publish_route(
        &fixture,
        &task,
        "attempt-routed",
        capture::ProviderRoute {
            resolved_mode: "routed".into(),
            host_identity: None,
            effective_route: Some(serde_json::json!({"executor": "codex"})),
            route_sha256: Some(published.clone()),
            reason: "configured-route".into(),
        },
    );
    write_attempt_log(
        &fixture,
        &task,
        "attempt-routed",
        "epoch+1795000000s",
        "completed",
        &format!("executor: codex\nroute_digest: {published}\n"),
        false,
    );
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    write_attempt_log(
        &fixture,
        &task,
        "attempt-routed",
        "epoch+1795000000s",
        "completed",
        &format!("executor: codex\nroute_digest: sha256:{}\n", "b".repeat(64)),
        false,
    );
    assert_eq!(
        fixture.reasons(),
        vec![(task, "implement".into(), "mode-mismatch")]
    );
}

#[test]
fn a_phase_with_a_documentation_checkpoint_and_no_model_obligation_keeps_legacy_attempts() {
    use super::super::usage_capture as capture;
    use sha2::{Digest, Sha256};
    let fixture = ChainFixture::new();
    let task = tid(1);
    announce_v1(&fixture, "pin-run-doc", "attempt-doc");
    write_attempt_log(
        &fixture,
        &task,
        "attempt-doc",
        "2099-01-01T00:00:00.000Z",
        "completed",
        "executor: codex\n",
        false,
    );
    write_pin_receipt(&fixture, "none", "routed", "pin-run-doc");
    assert_eq!(
        fixture.reasons(),
        vec![(task.clone(), "implement".into(), "legacy-expected-only")],
        "no documentation checkpoint and no v2 record yet"
    );
    let common = pipeline::support::git_dir::git_common_dir_in(fixture.dir.path()).unwrap();
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(fixture.dir.path(), "fixture")
            .unwrap();
    let scope = crate::commands::required_scope::required_scope(
        &custody,
        fixture.dir.path(),
        &fixture.prompt_path,
        "task",
        &task,
        "implement",
    )
    .unwrap();
    let accepted_content = serde_json::json!({"accepted": true});
    let accepted_hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&accepted_content).unwrap())
    );
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    store
        .publish(&pipeline::report::EvidenceRecord {
            schema_version: 1,
            event_id: "documentation-accepted-fixture".into(),
            operation_id: "documentation-accepted-fixture".into(),
            run_id: scope.key.run_id.clone(),
            plan_generation: Some(scope.key.plan_scope.clone()),
            task_id: Some(task.clone()),
            attempt_id: None,
            parent_attempt_id: None,
            phase: "implement".into(),
            source_kind: "documentation-accepted".into(),
            source_version: "1".into(),
            recorded_at_unix_ms: 1,
            content_hash: accepted_hash.clone(),
            content: accepted_content,
        })
        .unwrap();
    capture::publish_non_model_disposition(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "documentation-fixture",
        &capture::NonModelDisposition::Documentation {
            accepted_evidence_ref: serde_json::json!({
                "run_id": scope.key.run_id,
                "event_id": "documentation-accepted-fixture",
                "sha256": accepted_hash,
            }),
        },
    )
    .unwrap();
    drop(custody);
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
}

#[test]
fn a_positive_text_disposition_must_carry_the_authority_its_facts_derive() {
    use super::super::usage_capture as capture;
    let fixture = ChainFixture::new();
    let task = tid(1);
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(fixture.dir.path(), "fixture")
            .unwrap();
    let scope = crate::commands::required_scope::required_scope(
        &custody,
        fixture.dir.path(),
        &fixture.prompt_path,
        "task",
        &task,
        "implement",
    )
    .unwrap();
    let binding = serde_json::json!({"task_id": task, "phase": "implement",
            "commit": scope.facts.commit, "result_section": "Status"});
    capture::publish_non_model_disposition(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "text-forged",
        &capture::NonModelDisposition::Text {
            authority_sha256: "f".repeat(64),
            result_binding: binding.clone(),
        },
    )
    .unwrap();
    drop(custody);
    assert!(fixture.reasons().contains(&(
        "unknown".into(),
        "unknown".into(),
        "evidence-chain-invalid"
    )));
}

#[test]
fn a_text_disposition_with_a_foreign_result_binding_is_refused() {
    use super::super::usage_capture as capture;
    let fixture = ChainFixture::new();
    let task = tid(1);
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(fixture.dir.path(), "fixture")
            .unwrap();
    let scope = crate::commands::required_scope::required_scope(
        &custody,
        fixture.dir.path(),
        &fixture.prompt_path,
        "task",
        &task,
        "implement",
    )
    .unwrap();
    capture::publish_non_model_disposition(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "text-foreign",
        &capture::NonModelDisposition::Text {
            authority_sha256: capture::text_authority_sha256(
                &scope.facts.prompt_sha256,
                &task,
                "implement",
                &scope.facts.commit,
            ),
            result_binding: serde_json::json!({"task_id": tid(7), "phase": "implement",
                    "commit": scope.facts.commit, "result_section": "Status"}),
        },
    )
    .unwrap();
    drop(custody);
    assert!(fixture.reasons().contains(&(
        "unknown".into(),
        "unknown".into(),
        "evidence-chain-invalid"
    )));
}

#[test]
fn pinned_run_chain_stays_visible_through_its_binding_after_the_pin_is_removed() {
    let fixture = ChainFixture::new();
    let task = tid(1);
    let pin = fixture.scope_dir().join("preflight.receipt.md");
    std::fs::create_dir_all(fixture.scope_dir()).unwrap();
    std::fs::write(
        &pin,
        "host: none\ndispatch_mode: routed\nrun_id: pin-run-1\n",
    )
    .unwrap();
    fixture.publish(&task, "attempt-a");
    fixture.write_log(&task, 1, "attempt-a", "completed");
    assert!(fixture.issues().is_empty(), "{:?}", fixture.reasons());
    std::fs::remove_dir_all(fixture.scope_dir().join(&task)).unwrap();
    std::fs::remove_file(&pin).unwrap();
    assert_eq!(
        fixture.reasons(),
        vec![(task.clone(), "implement".into(), "required-attempt-missing")],
        "removing the pin must not hide the bound run"
    );
    let refused = fixture.publish_as("task", &task, "implement", "attempt-b");
    assert!(
        refused
            .unwrap_err()
            .contains("absent beside an existing run binding"),
        "no manual fallback beside an existing binding"
    );
}

#[test]
fn finalize_review_refuses_a_removed_pin_before_the_run_is_archived() {
    let fixture = ChainFixture::new();
    let task = tid(1);
    let pin = fixture.scope_dir().join("preflight.receipt.md");
    std::fs::create_dir_all(fixture.scope_dir()).unwrap();
    std::fs::write(
        &pin,
        "host: none\ndispatch_mode: routed\nrun_id: pin-run-1\n",
    )
    .unwrap();
    fixture.publish(&task, "attempt-a");
    std::fs::remove_file(&pin).unwrap();
    // No success handoff archives the run, so nothing may stand in for the pin.
    let refused = fixture.publish_as(
        "lifecycle",
        "finalize-review",
        "finalize-review",
        "attempt-review",
    );
    assert!(
        refused
            .unwrap_err()
            .contains("absent beside an existing run binding"),
        "an unarchived run keeps the removed-pin refusal"
    );
}

#[test]
fn committed_witness_handback_accepts_witnessed_host_no_writeback_and_rejects_unwitnessed() {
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
    std::fs::write(root.join("init.txt"), "init\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "init"]);
    let init_sha = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/gal/last-good", &init_sha]);
    std::fs::write(root.join("lib.rs"), "pub fn x() {}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "done"]);
    let head = git(&["rev-parse", "HEAD"]);
    let task = tid(1);
    let prompt_path = root.join(".dev/plans/hb.prompt.md");
    std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
    let prompt = format!(
            "Verification Independence: DEGRADED_HOST_SUBAGENT\nReview Independence: full\n## Tasks\n- [x] {task} — fixture *({head})*\n  - **Risk**: none\n  - **Files**: `lib.rs`\n"
        );
    std::fs::write(&prompt_path, &prompt).unwrap();
    let scope_dir = root.join(".dev/pipeline/hb");
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::fs::write(
        scope_dir.join("preflight.receipt.md"),
        "host: codex\ndispatch_mode: host-subagent\nrun_id: fixture-run\n",
    )
    .unwrap();
    let task_dir = scope_dir.join(&task);
    let host_dir = task_dir.join("host-attempts");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::write(
            host_dir.join(format!("host_1-{task}-implement.log.md")),
            format!(
                "GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00Z\nterminal_state: completed\nattempt_id: host_1\nsession_id: s1\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
            ),
        )
        .unwrap();
    std::fs::write(
        host_dir.join(format!("host_2-{task}-implement.log.md")),
        no_writeback_log(&task, Some(&head), Some(&head)),
    )
    .unwrap();
    let first = host_dispatch_evidence(&prompt_path, &prompt, root);
    std::fs::remove_file(host_dir.join(format!("host_1-{task}-implement.log.md"))).unwrap();
    let issues = host_dispatch_evidence(&prompt_path, &prompt, root);
    std::env::set_current_dir(&original).unwrap();

    assert!(first.is_empty(), "{first:?}");
    assert!(
        issues
            .iter()
            .any(|i| i.reason == HostDispatchReason::NoWritebackWithoutWitness),
        "{issues:?}"
    );
}

/// A host implement `no-writeback` log with optional HEAD observations.
fn no_writeback_log(task: &str, open_head: Option<&str>, close_head: Option<&str>) -> String {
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
    format!(
            "GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-15T00:00:00.000Z\nterminal_state: no-writeback\nattempt_id: host_2\nsession_id: s2\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n{heads}---STDOUT---\n"
        )
}

/// Converge-check, both handback-check call sites, and the test/audit open fallback must
/// make the same decision about one host `no-writeback` log: it is accepted only when HEAD
/// stayed on one commit for the whole attempt.
#[test]
fn committed_witness_head_rule_agrees_across_converge_handback_and_open_fallback() {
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
    std::fs::write(root.join("init.txt"), "init\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "init"]);
    let init_sha = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/gal/last-good", &init_sha]);
    std::fs::write(root.join("lib.rs"), "pub fn x() {}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "done"]);
    let head = git(&["rev-parse", "HEAD"]);
    let task = tid(1);
    let prompt_path = root.join(".dev/plans/hb.prompt.md");
    std::fs::create_dir_all(prompt_path.parent().unwrap()).unwrap();
    let prompt = format!(
            "Verification Independence: DEGRADED_HOST_SUBAGENT\nReview Independence: full\n## Tasks\n- [x] {task} — fixture *({head})*\n  - **Risk**: none\n  - **Files**: `lib.rs`\n"
        );
    std::fs::write(&prompt_path, &prompt).unwrap();
    let scope_dir = root.join(".dev/pipeline/hb");
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::fs::write(
        scope_dir.join("preflight.receipt.md"),
        "host: codex\ndispatch_mode: host-subagent\nrun_id: fixture-run\n",
    )
    .unwrap();
    let task_dir = scope_dir.join(&task);
    let host_dir = task_dir.join("host-attempts");
    std::fs::create_dir_all(&host_dir).unwrap();
    let prior = host_dir.join(format!("host_1-{task}-implement.log.md"));
    let prior_log = format!(
            "GAL-DISPATCH-LOG v1\nexecutor: host-subagent\nhost: codex\ntask_id: {task}\nphase: implement\ntimestamp_start: 2026-10-14T00:00:00.000Z\nterminal_state: completed\nattempt_id: host_1\nsession_id: s1\nactual_model: gpt-6.1-sol\nactual_effort: high\ntier: standard\ntier_source: standard\nmodel_tier_applied: yes\n---STDOUT---\n"
        );
    let latest = host_dir.join(format!("host_2-{task}-implement.log.md"));
    // A commit id that differs from HEAD stands in for the HEAD a subagent commit left.
    let moved = "f".repeat(40);
    let cases = [
        ("unmoved", Some(head.as_str()), Some(head.as_str()), true),
        ("moved", Some(head.as_str()), Some(moved.as_str()), false),
        ("no open_head", None, Some(head.as_str()), false),
        ("legacy", None, None, false),
    ];
    let mut results = Vec::new();
    for (label, open_head, close_head, expected) in cases {
        std::fs::write(&latest, no_writeback_log(&task, open_head, close_head)).unwrap();

        // Converge-check and the two handback-check call sites, with a prior completed
        // implement attempt as the anchor.
        std::fs::write(&prior, &prior_log).unwrap();
        let scan = scan_plan_log_dir(&task_dir, &task);
        let attempts = &scan.attempts_by_phase["implement"];
        let converge = crate::commands::converge_check::host_committed_no_writeback_witness(
            root,
            &prompt_path,
            &prompt,
            &task,
            &scan,
            &attempts[attempts.len() - 1],
            &attempts[..attempts.len() - 1],
            |_| true,
        );
        let handback_convergence = convergence_accepts_host_no_writeback(
            root,
            &prompt_path,
            &prompt,
            &task,
            &scan,
            attempts,
        );
        let handback_evidence = host_dispatch_evidence(&prompt_path, &prompt, root)
            .iter()
            .all(|issue| issue.reason != HostDispatchReason::NoWritebackWithoutWitness);

        // The open fallback runs only when no completed implement attempt exists.
        std::fs::remove_file(&prior).unwrap();
        let fallback =
            crate::commands::run_state::accepted_evidence::accepted_pipeline_evidence_inner(
                &task_dir,
                "1-fixture",
                &task,
                dispatch::stage::Phase::Test,
                false,
                None,
                Some((root, &prompt_path, &prompt)),
            )
            .map(|evidence| evidence.implement.is_some());
        results.push((
            label,
            expected,
            converge,
            handback_convergence,
            handback_evidence,
            fallback,
        ));
    }
    std::env::set_current_dir(&original).unwrap();

    for (label, expected, converge, convergence, evidence, fallback) in results {
        assert_eq!(converge, expected, "converge-check witness: {label}");
        assert_eq!(convergence, expected, "handback convergence: {label}");
        assert_eq!(evidence, expected, "handback dispatch evidence: {label}");
        // A refused fallback leaves the required implement prerequisite missing.
        let expected_fallback = if expected {
            Ok(true)
        } else {
            Err("required accepted prerequisite is missing".to_owned())
        };
        assert_eq!(fallback, expected_fallback, "open fallback: {label}");
    }
}
