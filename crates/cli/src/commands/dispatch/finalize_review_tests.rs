//! Production-path fixtures for `gal pipeline --phase finalize-review`. A compiled
//! fake `agy` executor stands in for the AUDITOR route: it records its stdin and
//! every launch, then writes the review receipt the test chose. No network, no
//! real account.
use super::*;
use std::ffi::OsString;
use std::process::Command;
use std::sync::OnceLock;
use tempfile::TempDir;

const PLAN: &str = "demo-plan";

fn tid(n: u32) -> String {
    format!("T-{n:02}")
}

#[test]
fn unified_review_dispatch_lists_the_rows_to_compare_and_places_the_full_table() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    let first = f.unified_review_claims("// one\n");
    let before = f.prompt_bytes();
    // A review without one requested row is a format error and changes nothing.
    f.executor_writes(&unified_review_verdicts(&[("C1", "PASS", &first)]));
    assert_ne!(f.run(), ExitCode::Success);
    assert_eq!(f.prompt_bytes(), before);
    assert!(f.unified_review_ledger().is_empty());

    f.executor_writes(&unified_review_verdicts(&[
        ("C1", "PASS", &first),
        ("C2", "FAIL", &first),
    ]));
    assert_eq!(f.run(), ExitCode::Success);
    let placed = f.prompt_string();
    assert!(
        placed.contains("| ID | Claim | Code | Proof | Verdict | Commit |")
            && !placed.contains("| ID | Verdict | Commit |"),
        "{placed}"
    );
    let rounds = f.unified_review_ledger();
    assert_eq!(rounds.len(), 1, "{rounds:?}");
    assert_eq!(
        rounds[0]["review"],
        serde_json::json!({"verdict":"REVISE","unresolved":["C2"],"head":first})
    );

    let second = f.unified_review_claims("// two\n");
    f.executor_writes(&unified_review_verdicts(&[("C2", "PASS", &second)]));
    assert_eq!(f.run(), ExitCode::Success);
    let spec = std::fs::read_to_string(f.captured_spec()).unwrap();
    assert!(
        spec.contains("| C2 |") && !spec.contains("| C1 |"),
        "{spec}"
    );
    let placed = f.prompt_string();
    assert!(
        placed.contains(&format!("| PASS | {first} |"))
            && placed.contains(&format!("| PASS | {second} |")),
        "{placed}"
    );
    let rounds = f.unified_review_ledger();
    assert_eq!(rounds.len(), 2, "{rounds:?}");
    assert_eq!(rounds[1]["head"], second.as_str());
    assert_eq!(rounds[1]["review"]["verdict"], "PASS");
}

#[test]
fn unified_review_host_close_validates_and_records_the_claims_rows() {
    let f = ReviewFixture::new();
    let head = f.unified_review_claims("// one\n");
    let state = f.open_host();
    let session = f.host_session(&state);
    let verdicts = unified_review_verdicts(&[("C1", "PASS", &head), ("C2", "PASS", &head)])
        .replace(
            "Review Independence: full",
            "Review Independence: DEGRADED_HOST_SUBAGENT",
        );
    std::fs::write(f.receipt(), verdicts).unwrap();
    assert_eq!(
        f.run_with(
            &f.prompt(),
            &["--close", &state.attempt_id, "--session", &session],
        ),
        ExitCode::Success
    );
    assert!(f
        .prompt_string()
        .contains("| ID | Claim | Code | Proof | Verdict | Commit |"));
    assert_eq!(f.unified_review_ledger()[0]["review"]["verdict"], "PASS");
}

impl ReviewFixture {
    /// Commits a claims table of two rows and `code` as the file that the first row
    /// cites. Returns the new HEAD.
    fn unified_review_claims(&self, code: &str) -> String {
        let work = self.workdir();
        std::fs::write(
            work.join(format!(".dev/plans/{PLAN}.claims.md")),
            "| ID | Document | Claim | Code | Proof |\n| --- | --- | --- | --- | --- |\n\
                 | C1 | README.md:1-1 | One. | one.txt | rationale: r |\n\
                 | C2 | README.md:2-2 | Two. | two.txt | rationale: r |\n",
        )
        .unwrap();
        // The gate of this fixture runs no test command, so a review opens the round.
        std::fs::write(
                work.join(".dev/project.md"),
                "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"git --version\"]}\n```\n",
            )
            .unwrap();
        git_in(&work, &["add", "-f", ".dev/project.md"]);
        std::fs::write(work.join("one.txt"), "fixed\n").unwrap();
        std::fs::write(work.join("two.txt"), code).unwrap();
        git_in(&work, &["add", ".dev/plans", "one.txt", "two.txt"]);
        git_in(&work, &["commit", "-q", "--allow-empty", "-m", "claims"]);
        git_capture_in(&work, &["rev-parse", "HEAD"])
    }

    fn unified_review_ledger(&self) -> Vec<serde_json::Value> {
        super::super::finalize_scope::rounds_ledger_values(&self.workdir(), &self.prompt()).unwrap()
    }
}

/// A complete review with the claims verdict rows `(ID, Verdict, Commit)`.
fn unified_review_verdicts(rows: &[(&str, &str, &str)]) -> String {
    let mut table = String::from("| ID | Verdict | Commit |\n| --- | --- | --- |\n");
    for (id, verdict, commit) in rows {
        table.push_str(&format!("| {id} | {verdict} | {commit} |\n"));
    }
    review_body("claims", "full").replace("Findings:", &format!("\n{table}\nFindings:"))
}

static DOUBLE_DIR: OnceLock<TempDir> = OnceLock::new();

fn mock_double_dir() -> &'static Path {
    DOUBLE_DIR
            .get_or_init(|| {
                let tmp = TempDir::new().expect("double dir");
                let src_path = tmp.path().join("mock_double.rs");
                let src = r##"
use std::io::{Read, Write};
fn main() {
    if let Ok(path) = std::env::var("MOCK_LAUNCH_FILE") {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "launch");
        }
    }
    if let Ok(path) = std::env::var("MOCK_CAPTURE_STDIN") {
        let mut input = String::new();
        let _ = std::io::stdin().read_to_string(&mut input);
        let _ = std::fs::write(path, input);
    }
    if let Ok(path) = std::env::var("MOCK_RECEIPT_WRITE_PATH") {
        let body = std::env::var("MOCK_RECEIPT_BODY").unwrap_or_default();
        let _ = std::fs::write(path, body);
    }
    if let Ok(file) = std::env::var("MOCK_PAYLOAD_FILE") {
        if let Ok(content) = std::fs::read(&file) {
            let _ = std::io::stdout().write_all(&content);
            return;
        }
    }
    println!("{{\"conversation_id\":\"5b0f7c1e-3a64-4c1b-9d52-0e8a1f6b7c24\",\"status\":\"SUCCESS\"}}");
}
"##;
                std::fs::write(&src_path, src).unwrap();
                let exe = if cfg!(windows) { "agy.exe" } else { "agy" };
                let status = Command::new("rustc")
                    .arg(&src_path)
                    .arg("-o")
                    .arg(tmp.path().join(exe))
                    .status()
                    .expect("compile the fake executor");
                assert!(status.success(), "rustc must build the fake executor");
                tmp
            })
            .path()
}

const ENV_NAMES: [&str; 9] = [
    "HOME",
    "USERPROFILE",
    "PATH",
    "GEMINI_API_KEY",
    "MOCK_LAUNCH_FILE",
    "MOCK_CAPTURE_STDIN",
    "MOCK_RECEIPT_WRITE_PATH",
    "MOCK_RECEIPT_BODY",
    "MOCK_PAYLOAD_FILE",
];

pub(super) struct ReviewFixture {
    _guard: std::sync::MutexGuard<'static, ()>,
    sandbox: TempDir,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl Drop for ReviewFixture {
    fn drop(&mut self) {
        for (name, value) in self.saved.drain(..) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

fn git_in(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The marked reviewer fragment sits between orchestrator-only text on both sides.
fn finalize_command_body() -> String {
    format!(
        "ORCHESTRATOR-DISPATCH-STEP lives outside the bounds.\n\n{}\n\n\
             REVIEWER-FRAGMENT-SENTINEL\n\n**Permitted inputs.** The plan Goal.\n\n\
             {}\n\nORCHESTRATOR-REPAIR-STEP merges and tags.\n",
        pipeline::task_spec::FINALIZE_REVIEW_CONTRACT_START,
        pipeline::task_spec::FINALIZE_REVIEW_CONTRACT_END
    )
}

fn source_plan_text() -> String {
    "# Plan: Demo\n\n\
         ## Approval\n\nSOURCE-APPROVAL-SENTINEL\n\n\
         ## Goal\n\nSOURCE-GOAL-SENTINEL land the demo.\n\n\
         ## Requirements\n\n- [ ] R1 — first requirement\n- [ ] R2 — second requirement\n\n\
         ## Success Criteria\n\n- It lands.\n\n\
         ## Test Plan\n\n| ID | Type |\n| --- | --- |\n| PROBE-A | unit |\n\n\
         ## Review Results\n\nSOURCE-REVIEW-SENTINEL\n"
        .to_string()
}

fn prompt_text() -> String {
    let task = tid(1);
    format!(
        "# Plan Prompt: Demo\n\n\
             ## Goal\n\nPROMPT-GOAL-SENTINEL\n\n\
             ## Requirements\n\n- [ ] R1 — first requirement\n- [ ] R2 — second requirement\n\n\
             ## Status\n\nWorkflow: DONE\nPROMPT-STATUS-SENTINEL\n\n\
             ### Handoff Notes\n\nPROMPT-HANDOFF-SENTINEL\n\n\
             ## Tasks\n\n- [x] {task} — finished work\n\n\
             ## Test Results\n\nPROMPT-TEST-RESULT-SENTINEL\n\n\
             ## Review Results\n\n### Architecture Review\n\nPROMPT-ARCH-REVIEW-SENTINEL\n"
    )
}

const ROW: &str = "| R2 | PASS — reviewed against the diff | PASS — file exists | PASS — wired | PASS — {\"new-trust-boundaries\":{\"result\":\"pass\",\"reason\":\"reviewed\",\"evidence\":[\".dev/plans/demo-plan.prompt.md:1\"]},\"guard-preservation\":{\"result\":\"pass\",\"reason\":\"preserved\",\"evidence\":[\".dev/plans/demo-plan.prompt.md:1\"]}} |\n";

/// A complete review for the two fixture requirements.
pub(super) fn review_body(note: &str, independence: &str) -> String {
    let row = ROW.replace("demo-plan", PLAN);
    let first_row = row.replace("| R2 |", "| R1 |");
    format!(
        "### Finalize Review 2026-10-08\n\n\
             | Requirement | L1 | L2 | L3 | L4 |\n\
             | --- | --- | --- | --- | --- |\n\
             {first_row}\
             {row}\
             Findings: {note}\n\n\
             Review Independence: {independence}\n"
    )
}

impl ReviewFixture {
    pub(super) fn new() -> Self {
        let guard = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let saved: Vec<(&'static str, Option<OsString>)> = ENV_NAMES
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        let original_path = saved
            .iter()
            .find(|(name, _)| *name == "PATH")
            .and_then(|(_, value)| value.clone())
            .unwrap_or_default();
        let fixture = Self {
            _guard: guard,
            sandbox: TempDir::new().unwrap(),
            saved,
        };
        let home = fixture.home();
        std::fs::create_dir_all(home.join(".gal/config")).unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        std::env::set_var("GEMINI_API_KEY", "mock-gemini-key");
        let mut paths = vec![mock_double_dir().to_path_buf()];
        paths.extend(std::env::split_paths(&original_path));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        for name in [
            "MOCK_RECEIPT_WRITE_PATH",
            "MOCK_RECEIPT_BODY",
            "MOCK_PAYLOAD_FILE",
        ] {
            std::env::remove_var(name);
        }
        std::env::set_var("MOCK_LAUNCH_FILE", fixture.launches());
        std::env::set_var("MOCK_CAPTURE_STDIN", fixture.captured_spec());

        let work = fixture.workdir();
        std::fs::create_dir_all(work.join(".dev/plans")).unwrap();
        for dir in ["skills", "agents"] {
            std::fs::create_dir_all(work.join("plugins/gal-core").join(dir)).unwrap();
        }
        let command_dir = work.join("plugins/gal-core/commands/gal-finalize");
        std::fs::create_dir_all(&command_dir).unwrap();
        std::fs::write(
            command_dir.join("SKILL.template.md"),
            finalize_command_body(),
        )
        .unwrap();
        std::fs::write(
                work.join(".dev/project.md"),
                "# Project\n\n<!-- gal:authoritative-check -->\n```json\n{\"command\":[\"cargo test --workspace\"]}\n```\n",
            )
            .unwrap();
        std::fs::write(fixture.source(), source_plan_text()).unwrap();
        std::fs::write(fixture.prompt(), prompt_text()).unwrap();
        git_in(&work, &["init", "-q"]);
        git_in(&work, &["config", "user.email", "fixture@example.invalid"]);
        git_in(&work, &["config", "user.name", "Fixture"]);
        git_in(&work, &["config", "commit.gpgsign", "false"]);
        let hooks = fixture.sandbox.path().join("empty-hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        git_in(
            &work,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-q", "-m", "fixture"]);
        fixture
    }

    fn home(&self) -> PathBuf {
        self.sandbox.path().join("home")
    }
    fn workdir(&self) -> PathBuf {
        self.sandbox.path().join("work")
    }
    fn prompt(&self) -> PathBuf {
        self.workdir().join(format!(".dev/plans/{PLAN}.prompt.md"))
    }
    fn source(&self) -> PathBuf {
        self.workdir().join(format!(".dev/plans/{PLAN}.md"))
    }
    fn coordinator(&self) -> PathBuf {
        self.workdir()
            .join(format!(".dev/pipeline/{PLAN}/coordinator.json"))
    }
    fn receipt(&self) -> PathBuf {
        self.workdir().join(format!(
            ".dev/pipeline/{PLAN}/finalize-review/finalize-review.receipt.md"
        ))
    }
    fn launches(&self) -> PathBuf {
        self.sandbox.path().join("launches.txt")
    }
    fn captured_spec(&self) -> PathBuf {
        self.sandbox.path().join("captured-spec.md")
    }
    pub(super) fn launch_count(&self) -> usize {
        std::fs::read_to_string(self.launches())
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn set_routing(&self, json: &str) {
        std::fs::write(self.home().join(".gal/config/config.json"), json).unwrap();
    }
    pub(super) fn route_auditor_to_fake(&self) {
        self.set_routing(
                r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"AUDITOR":{"executor":"agy"}}}}"#,
            );
    }
    pub(super) fn executor_writes(&self, body: &str) {
        std::env::set_var("MOCK_RECEIPT_WRITE_PATH", self.receipt());
        std::env::set_var("MOCK_RECEIPT_BODY", body);
    }

    fn run_with(&self, input: &Path, extra: &[&str]) -> ExitCode {
        let mut args = vec![
            "pipeline".to_string(),
            input.display().to_string(),
            "--phase".to_string(),
            "finalize-review".to_string(),
            "--workdir".to_string(),
            self.workdir().display().to_string(),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        self.review_fixture_write_view();
        super::cmd_pipeline_unguarded(&args)
    }
    /// Stands in for the gate, which writes the view that a review reads. A fixture
    /// state that has no selection writes none.
    fn review_fixture_write_view(&self) {
        let Ok(text) = std::fs::read_to_string(self.prompt()) else {
            return;
        };
        let work = self.workdir();
        // The view itself is untracked in a fixture without ignore rules, so the second
        // pass selects with the view present.
        for _ in 0..2 {
            if let Ok(selection) = super::super::documentation_verification::select_finalize(
                &work,
                &self.prompt(),
                &text,
            ) {
                super::super::finalize_check::review_evidence_view_write(
                    &work,
                    &self.prompt(),
                    &selection,
                    &[],
                )
                .expect("fixture evidence view");
            }
        }
    }
    pub(super) fn run(&self) -> ExitCode {
        self.run_with(&self.prompt(), &[])
    }

    fn prompt_bytes(&self) -> Vec<u8> {
        std::fs::read(self.prompt()).unwrap()
    }
    fn prompt_string(&self) -> String {
        String::from_utf8(self.prompt_bytes()).unwrap()
    }
}

impl ReviewFixture {
    fn pin_host(&self) {
        self.write_pin("host-subagent");
    }

    fn pin_routed(&self) {
        self.write_pin("routed");
    }

    fn write_pin(&self, dispatch_mode: &str) {
        let path = self
            .workdir()
            .join(format!(".dev/pipeline/{PLAN}/preflight.receipt.md"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            format!("host: claude\ndispatch_mode: {dispatch_mode}\nrun_id: run-1\n"),
        )
        .unwrap();
    }

    fn open_host(&self) -> dispatch::host_attempt_state::HostAttemptState {
        self.pin_host();
        let before = self.prompt_bytes();
        assert_eq!(
            self.run_with(&self.prompt(), &["--dispatch", "host-subagent"]),
            ExitCode::Success
        );
        assert_eq!(self.prompt_bytes(), before);
        assert_eq!(self.launch_count(), 0);
        let dir = self.workdir().join(format!(
            ".dev/pipeline/{PLAN}/finalize-review/host-attempts"
        ));
        let path = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        let id = path.file_stem().unwrap().to_str().unwrap();
        dispatch::host_attempt_state::HostAttemptState::load(&path, id).unwrap()
    }

    fn host_session(&self, state: &dispatch::host_attempt_state::HostAttemptState) -> String {
        let dir = self.home().join(".claude/projects/demo/session/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let user = serde_json::json!({"type":"user", "cwd":self.workdir(),
                "timestamp":state.started_at, "message":{"content":state.attempt_id}});
        let assistant = serde_json::json!({"type":"assistant", "message":{
                "model":state.model, "content":[{"type":"tool_use", "name":"Read"}]}});
        std::fs::write(
            dir.join("agent-reviewer.jsonl"),
            format!("{user}\n{assistant}\n"),
        )
        .unwrap();
        std::fs::write(
            dir.join("agent-reviewer.meta.json"),
            r#"{"agentType":"general-purpose"}"#,
        )
        .unwrap();
        let reference = dispatch::host_session::HostSessionRef::parse("claude:reviewer").unwrap();
        dispatch::host_session::verify(
            &reference,
            &self.workdir(),
            &self.home(),
            &state.started_at,
            &state.attempt_id,
            FINALIZE_REVIEW_PHASE,
            projection::ORCHESTRATED_ONLY_GOLEM_NAMES,
        )
        .expect("valid host session fixture");
        "claude:reviewer".into()
    }

    fn close_host(
        &self,
        state: &dispatch::host_attempt_state::HostAttemptState,
        independence: &str,
    ) -> ExitCode {
        let session = self.host_session(state);
        std::fs::write(self.receipt(), review_body("host review", independence)).unwrap();
        self.run_with(
            &self.prompt(),
            &["--close", &state.attempt_id, "--session", &session],
        )
    }
}

#[test]
fn finalize_review_host_open_preserves_prompt() {
    let f = ReviewFixture::new();
    let state = f.open_host();
    assert_eq!(state.phase, FINALIZE_REVIEW_PHASE);
    assert_eq!(state.task, FINALIZE_REVIEW_PHASE);
    assert_eq!(state.tier.as_deref(), Some("standard"));
    assert!(std::fs::read_to_string(state.log_path)
        .unwrap()
        .contains("terminal_state:  started"));
}

#[test]
fn finalize_review_host_close_places_review_and_completes() {
    let f = ReviewFixture::new();
    let state = f.open_host();
    assert_eq!(
        f.close_host(&state, "DEGRADED_HOST_SUBAGENT"),
        ExitCode::Success
    );
    assert_eq!(block_count(&f.prompt_string()), 1);
    assert!(f
        .prompt_string()
        .contains("Review Independence: DEGRADED_HOST_SUBAGENT"));
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  completed"), "{log}");
}

#[test]
fn finalize_review_host_close_write_failure_retains_custody_and_releases_mutex() {
    let f = ReviewFixture::new();
    let state = f.open_host();
    let prompt_before = f.prompt_bytes();
    let write_failure_path = state.prompt.with_extension("md.tmp");
    std::fs::create_dir(&write_failure_path).unwrap();

    assert_eq!(
        f.close_host(&state, "DEGRADED_HOST_SUBAGENT"),
        ExitCode::Error
    );
    assert_eq!(f.prompt_bytes(), prompt_before);
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(log.contains("terminal_state:  started"), "{log}");
    let review_claim = f
        .workdir()
        .join(".dev/pipeline")
        .join(PLAN)
        .join(FINALIZE_REVIEW_PHASE)
        .join("host-attempts")
        .join(format!("{}.close-claim", state.attempt_id));
    assert!(
        review_claim.exists(),
        "a possible prompt write must retain the close claim"
    );

    let task_scope = recorded_form(&f.workdir())
        .join(".dev/pipeline")
        .join(PLAN)
        .join(FINALIZE_REVIEW_PHASE);
    let custody_lock = state
        .acquire_custody_lock_at(&task_scope)
        .expect("CLOSE must release its mutex after possible-write failure");
    drop(custody_lock);

    let locks = f.workdir().join(dispatch::dispatch::LEASE_ROOT);
    for lock_dir in [locks.clone(), locks.join("prompt-writers")] {
        let owned_lease_remains = std::fs::read_dir(lock_dir)
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .any(|contents| contents.contains(&format!("owner_token={}", state.attempt_id)));
        assert!(
            owned_lease_remains,
            "possible prompt write must retain attempt leases"
        );
    }
    assert!(state.snapshot_path.exists());
    std::fs::remove_dir(&write_failure_path).unwrap();
}

fn reject_host_independence(independence: &str) {
    let f = ReviewFixture::new();
    let state = f.open_host();
    let before = f.prompt_bytes();
    assert_eq!(f.close_host(&state, independence), ExitCode::Error);
    assert_eq!(f.prompt_bytes(), before);
    let log = std::fs::read_to_string(&state.log_path).unwrap();
    assert!(!log.contains("terminal_state:  completed"), "{log}");
    assert!(log.contains("terminal_state:  started"), "{log}");
    assert!(
        !state
            .manifest_path()
            .unwrap()
            .with_extension("close-claim")
            .exists(),
        "rejected placement must release the close claim"
    );
    let locks = f.workdir().join(dispatch::dispatch::LEASE_ROOT);
    let receipt_lease_retained = std::fs::read_dir(&locks)
        .unwrap()
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .any(|contents| contents.contains(&format!("owner_token={}", state.attempt_id)));
    let prompt_lease_retained = std::fs::read_dir(locks.join("prompt-writers"))
        .unwrap()
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .any(|contents| contents.contains(&format!("owner_token={}", state.attempt_id)));
    assert!(
        receipt_lease_retained,
        "receipt lease must remain owned by the attempt"
    );
    assert!(
        prompt_lease_retained,
        "prompt lease must remain owned by the attempt"
    );
    assert!(
        state.snapshot_path.exists(),
        "snapshot lease artifact must remain available for retry"
    );
}

#[test]
fn finalize_review_host_close_rejects_full() {
    reject_host_independence("full");
}

#[test]
fn finalize_review_host_close_rejects_same_runtime() {
    reject_host_independence("DEGRADED_SAME_RUNTIME");
}

#[test]
fn finalize_review_host_pin_wins_over_auditor_route() {
    let f = ReviewFixture::new();
    f.pin_host();
    f.route_auditor_to_fake();
    assert_eq!(
        f.run_with(&f.prompt(), &["--dispatch", "host-subagent"]),
        ExitCode::Success
    );
    assert_eq!(
        f.launch_count(),
        0,
        "the host pin opens an attempt and the AUDITOR route launches nothing"
    );
    let attempts = f.workdir().join(format!(
        ".dev/pipeline/{PLAN}/finalize-review/host-attempts"
    ));
    assert!(attempts.exists(), "{}", attempts.display());
}

#[test]
fn finalize_review_host_pin_refuses_routed_one_shot() {
    let f = ReviewFixture::new();
    f.pin_host();
    f.route_auditor_to_fake();
    let before = f.prompt_bytes();
    assert_eq!(
        f.run_with(
            &f.prompt(),
            &["--dispatch", "host-subagent", "--executor", "agy"]
        ),
        ExitCode::Usage
    );
    assert_eq!(f.prompt_bytes(), before);
    assert_eq!(f.launch_count(), 0);
    let attempts = f.workdir().join(format!(
        ".dev/pipeline/{PLAN}/finalize-review/host-attempts"
    ));
    assert!(!attempts.exists(), "{}", attempts.display());
}

#[test]
fn finalize_review_routed_pin_keeps_auditor_route_full() {
    let f = ReviewFixture::new();
    f.pin_routed();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("routed", "full"));
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(f.launch_count(), 1);
    assert!(f.prompt_string().contains("Review Independence: full"));
    let before = f.prompt_bytes();
    f.executor_writes(&review_body("wrong independence", "DEGRADED_HOST_SUBAGENT"));
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.launch_count(), 2);
    assert_eq!(f.prompt_bytes(), before);
}

#[test]
fn finalize_review_routed_pin_with_host_and_no_route_stops() {
    let f = ReviewFixture::new();
    f.pin_routed();
    let before = f.prompt_bytes();
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.prompt_bytes(), before);
    assert_eq!(f.launch_count(), 0);
}

#[test]
fn finalize_review_host_absent_route_and_pin_stops() {
    let f = ReviewFixture::new();
    let before = f.prompt_bytes();
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.prompt_bytes(), before);
    assert_eq!(f.launch_count(), 0);
}

fn block_count(prompt: &str) -> usize {
    prompt.matches("### Finalize Review ").count()
}

#[test]
fn both_input_forms_place_one_scoped_review_and_leave_everything_else() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    let prompt_before = f.prompt_string();
    let source_before = std::fs::read(f.source()).unwrap();

    f.executor_writes(&review_body("first pass", "full"));
    assert_eq!(f.run(), ExitCode::Success);
    let first = f.prompt_string();
    assert_eq!(block_count(&first), 1);
    assert!(first.starts_with(prompt_before.trim_end()), "{first}");
    assert!(first.contains("Findings: first pass"));
    assert!(first.contains("PROMPT-ARCH-REVIEW-SENTINEL"));
    assert_eq!(std::fs::read(f.source()).unwrap(), source_before);
    assert!(
        !f.coordinator().exists(),
        "a review never creates a coordinator"
    );
    assert_eq!(f.launch_count(), 1);

    let log_dir = f
        .workdir()
        .join(format!(".dev/pipeline/{PLAN}/finalize-review"));
    let completed = std::fs::read_dir(&log_dir)
        .unwrap()
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .any(|text| text.contains("terminal_state:  completed"));
    assert!(
        completed,
        "no completed attempt log under {}",
        log_dir.display()
    );

    f.executor_writes(&review_body("second pass", "full"));
    assert_eq!(f.run_with(&f.source(), &[]), ExitCode::Success);
    let second = f.prompt_string();
    assert_eq!(block_count(&second), 1);
    assert!(second.contains("Findings: second pass"));
    assert!(!second.contains("Findings: first pass"));
    assert!(second.starts_with(prompt_before.trim_end()), "{second}");
    assert!(second.contains("PROMPT-ARCH-REVIEW-SENTINEL"));
    assert_eq!(std::fs::read(f.source()).unwrap(), source_before);
    assert_eq!(f.launch_count(), 2);
}

#[test]
fn executor_input_is_the_bounded_fragment_and_permitted_sections_only() {
    let f = ReviewFixture::new();
    std::fs::write(f.workdir().join(".gitignore"), ".dev/pipeline/\n").unwrap();
    git_in(&f.workdir(), &["add", ".gitignore"]);
    git_in(&f.workdir(), &["commit", "-qm", "ignore review artifacts"]);
    git_in(&f.workdir(), &["branch", "-f", "main", "HEAD"]);
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    assert_eq!(f.run(), ExitCode::Success);

    let spec = std::fs::read_to_string(f.captured_spec()).unwrap();
    let head = git_capture_in(&f.workdir(), &["rev-parse", "HEAD"]);
    assert!(spec.contains(&format!("HEAD: {head}")));
    let contract = spec
        .split_once("## Finalize Review Contract")
        .unwrap()
        .1
        .split("## Write-Back Instruction")
        .next()
        .unwrap();
    assert!(contract.contains(&format!("{head}..{head}")));
    assert!(contract.contains("Selection binding: "));
    for needed in [
        "REVIEWER-FRAGMENT-SENTINEL",
        "SOURCE-GOAL-SENTINEL",
        "R1 — first requirement",
        "It lands.",
        "| PROBE-A | unit |",
        "Evidence view: path=.dev/pipeline/demo-plan/finalize-review/evidence-view.md sha256=",
        "finalize-review.receipt.md",
    ] {
        assert!(spec.contains(needed), "spec lacks {needed}");
    }
    for forbidden in [
        "PROMPT-GOAL-SENTINEL",
        "PROMPT-STATUS-SENTINEL",
        "PROMPT-HANDOFF-SENTINEL",
        "PROMPT-TEST-RESULT-SENTINEL",
        "PROMPT-ARCH-REVIEW-SENTINEL",
        "SOURCE-APPROVAL-SENTINEL",
        "SOURCE-REVIEW-SENTINEL",
        "ORCHESTRATOR-DISPATCH-STEP",
        "ORCHESTRATOR-REPAIR-STEP",
        "Affected Files",
        "Task Goal",
        "golem-auditor",
    ] {
        assert!(!spec.contains(forbidden), "spec leaks {forbidden}");
    }
}

#[test]
fn finalize_review_rejects_revision_move_before_placement() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    let before = f.prompt_bytes();
    let work = f.workdir();
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            git_in(
                &work,
                &["commit", "--allow-empty", "-qm", "integration moved"],
            );
        }));
    });
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.prompt_bytes(), before);
    assert_eq!(f.launch_count(), 1);
}

#[test]
fn finalize_review_rejects_integration_move_with_unchanged_head() {
    let f = ReviewFixture::new();
    git_in(&f.workdir(), &["checkout", "-b", "review-work"]);
    git_in(
        &f.workdir(),
        &["commit", "--allow-empty", "-qm", "review work"],
    );
    git_in(&f.workdir(), &["branch", "-f", "main", "HEAD~1"]);
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    let before = f.prompt_bytes();
    let work = f.workdir();
    let head = git_capture_in(&work, &["rev-parse", "HEAD"]);
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            // The integration branch takes the reviewed commit, so the common base moves.
            git_in(&work, &["update-ref", "refs/heads/main", "HEAD"]);
        }));
    });
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(git_capture_in(&f.workdir(), &["rev-parse", "HEAD"]), head);
    assert_eq!(f.prompt_bytes(), before);
    assert_eq!(f.launch_count(), 1);
}

#[test]
fn unsupported_arguments_and_missing_pairs_stop_before_launch() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    let prompt_before = f.prompt_bytes();
    let task = tid(1);
    let raw_spec = f.workdir().join("raw-task-spec.md");
    std::fs::write(&raw_spec, "## Task Goal\n\nRaw.\n").unwrap();

    assert_eq!(f.run_with(&f.prompt(), &["--task", &task]), ExitCode::Usage);
    assert_eq!(f.run_with(&f.prompt(), &["--fix"]), ExitCode::Usage);
    assert_eq!(
        f.run_with(&f.prompt(), &["--receipt", "elsewhere.md"]),
        ExitCode::Usage
    );
    assert_eq!(f.run_with(&raw_spec, &[]), ExitCode::Usage);
    assert_eq!(
        f.run_with(&f.prompt(), &["--require-codex-stop-v1"]),
        ExitCode::Usage
    );

    let moved_source = f.workdir().join("moved-source.md");
    std::fs::rename(f.source(), &moved_source).unwrap();
    assert_eq!(f.run(), ExitCode::Error);
    std::fs::rename(&moved_source, f.source()).unwrap();
    let moved_prompt = f.workdir().join("moved.prompt.md");
    std::fs::rename(f.prompt(), &moved_prompt).unwrap();
    assert_eq!(f.run_with(&f.source(), &[]), ExitCode::Error);
    std::fs::rename(&moved_prompt, f.prompt()).unwrap();

    assert_eq!(f.launch_count(), 0, "no executor may start");
    assert_eq!(f.prompt_bytes(), prompt_before);
    assert!(!f.coordinator().exists());
}

#[test]
fn phase_validation_accepts_the_new_phase_and_keeps_the_old_ones() {
    assert_eq!(validate_pipeline_phase("finalize-review"), Ok(()));
    assert_eq!(validate_pipeline_phase("Finalize-Review"), Ok(()));
    for phase in ["implement", "test", "audit"] {
        assert_eq!(validate_pipeline_phase(phase), Ok(()));
    }
    assert!(validate_pipeline_phase("investigate").is_err());
    let message = validate_pipeline_phase("review").unwrap_err();
    assert!(message.contains("finalize-review"), "{message}");
    let argv = |phase: &str| -> Vec<String> {
        ["pipeline", "p.prompt.md", "--phase", phase]
            .iter()
            .map(|s| s.to_string())
            .collect()
    };
    assert!(requests_finalize_review(&argv("FINALIZE-REVIEW")));
    assert!(!requests_finalize_review(&argv("audit")));
}

#[test]
fn coordinator_binding_is_verified_never_rewritten() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    let prompt_before = f.prompt_bytes();

    let worktree = std::fs::canonicalize(pipeline::support::worktree_root::resolve_worktree_root(
        &f.workdir(),
    ))
    .unwrap();
    let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    let good = super::super::run_state::run_binding::coordinator_execution_binding(
        PLAN,
        &worktree,
        &executable,
    )
    .unwrap();
    let write_coordinator = |binding: pipeline::coordinator::ExecutionBinding| -> Vec<u8> {
        let mut state = pipeline::coordinator::CoordinatorState::new_legacy(
            PLAN,
            "prompt-hash",
            tid(1),
            "implement",
        );
        state.execution_binding = Some(binding);
        let bytes = serde_json::to_vec_pretty(&state).unwrap();
        std::fs::create_dir_all(f.coordinator().parent().unwrap()).unwrap();
        std::fs::write(f.coordinator(), &bytes).unwrap();
        bytes
    };

    let mut wrong = good.clone();
    wrong.executable_sha256 = "0".repeat(64);
    let wrong_bytes = write_coordinator(wrong);
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.launch_count(), 0);
    assert_eq!(f.prompt_bytes(), prompt_before);
    assert_eq!(std::fs::read(f.coordinator()).unwrap(), wrong_bytes);

    std::fs::write(f.coordinator(), b"{ not json").unwrap();
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.launch_count(), 0);

    let good_bytes = write_coordinator(good);
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(f.launch_count(), 1);
    assert_eq!(std::fs::read(f.coordinator()).unwrap(), good_bytes);
}

#[test]
fn invalid_receipts_never_reach_the_prompt() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    std::fs::create_dir_all(f.workdir().join("crates/fake/src")).unwrap();
    std::fs::write(
        f.workdir().join("crates/fake/src/lib.rs"),
        "fn real_probe() {}\n",
    )
    .unwrap();
    let prompt_before = f.prompt_bytes();
    let good = review_body("none", "full");
    let cases: Vec<(&str, String)> = vec![
        ("empty receipt", String::new()),
        ("no heading first", format!("Preface\n\n{good}")),
        (
            "wrong independence value",
            review_body("none", "DEGRADED_SAME_RUNTIME"),
        ),
        ("blank independence value", review_body("none", "")),
        (
            "duplicate independence line",
            format!("{good}Review Independence: full\n"),
        ),
        (
            "missing independence line",
            good.replace("Review Independence: full\n", ""),
        ),
        (
            "malformed cell",
            good.replacen("PASS — reviewed against the diff", "PASS", 1),
        ),
        ("short table", good.replace(ROW, "")),
        (
            "unresolved citation",
            good.replacen(
                "PASS — reviewed against the diff",
                "PASS — `missing_probe_name` proves it",
                1,
            ),
        ),
        (
            "task heading",
            good.replace(
                "### Finalize Review 2026-10-08",
                &format!("### [{}] 2026-10-08", tid(1)),
            ),
        ),
        (
            "heading escape",
            format!("{good}\n## Tasks\n\n- [ ] injected\n"),
        ),
    ];
    let expected_launches = cases.len();
    for (label, body) in cases {
        f.executor_writes(&body);
        assert_ne!(f.run(), ExitCode::Success, "{label} must not succeed");
        assert_eq!(
            f.prompt_bytes(),
            prompt_before,
            "{label} changed the prompt"
        );
    }
    assert_eq!(f.launch_count(), expected_launches);

    f.executor_writes(&good.replacen(
        "PASS — reviewed against the diff",
        "PASS — `real_probe` proves it",
        1,
    ));
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(block_count(&f.prompt_string()), 1);
}

#[test]
fn a_stale_receipt_and_missing_session_evidence_never_place_a_review() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    let prompt_before = f.prompt_bytes();

    // A receipt left by an earlier attempt is removed before launch, so an
    // executor that writes nothing cannot inherit it.
    std::fs::create_dir_all(f.receipt().parent().unwrap()).unwrap();
    std::fs::write(f.receipt(), review_body("stale", "full")).unwrap();
    assert_ne!(f.run(), ExitCode::Success);
    assert_eq!(f.prompt_bytes(), prompt_before);

    f.executor_writes(&review_body("none", "full"));
    let payload = f.sandbox.path().join("payload.txt");
    std::fs::write(&payload, "plain text with no session object\n").unwrap();
    std::env::set_var("MOCK_PAYLOAD_FILE", &payload);
    assert_ne!(f.run(), ExitCode::Success);
    assert_eq!(f.prompt_bytes(), prompt_before);
}

#[test]
fn a_receipt_changed_after_dispatch_is_refused() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("original", "full"));
    let prompt_before = f.prompt_bytes();
    let receipt = f.receipt();
    let tampered = review_body("tampered", "full");
    PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            std::fs::write(&receipt, tampered).unwrap();
        }));
    });
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.prompt_bytes(), prompt_before);
    assert!(
        dispatch::dispatch::acquire_prompt_writer_lease(
            &f.workdir(),
            &f.prompt(),
            None,
            "attempt-after-tamper"
        )
        .is_err(),
        "unverified receipt evidence must keep prompt ownership"
    );
}

#[test]
fn a_failing_review_is_delivered_without_counting_as_approval() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    let failing = review_body("BLOCKING: R1 is not met", "full").replacen(
        "R1 | PASS — reviewed",
        "R1 | FAIL — not met, reviewed",
        1,
    );
    f.executor_writes(&failing);
    assert_eq!(f.run(), ExitCode::Success);
    let placed = f.prompt_string();
    assert_eq!(block_count(&placed), 1);
    assert!(placed.contains("FAIL — not met"));
    assert!(placed.contains("BLOCKING: R1 is not met"));
    let (head, _) = placed.split_once("### Finalize Review ").unwrap();
    assert!(prompt_text().starts_with(head.trim_end()));
}

#[test]
fn finalize_review_without_route_or_pin_stops() {
    let f = ReviewFixture::new();
    let prompt_before = f.prompt_bytes();

    assert_eq!(f.run(), ExitCode::Error);
    f.set_routing(
        r#"{"executorRouting":{"executors":{"agy":"m"},"pipeline":{"CODER":{"executor":"agy"}}}}"#,
    );
    assert_eq!(f.run(), ExitCode::Error);

    for (label, json) in [
        ("invalid JSON", "{ not json"),
        (
            "pipeline not an object",
            r#"{"executorRouting":{"pipeline":5}}"#,
        ),
        (
            "selected entry malformed",
            r#"{"executorRouting":{"executors":{},"pipeline":{"AUDITOR":5}}}"#,
        ),
        (
            "executor missing from PATH",
            r#"{"executorRouting":{"executors":{},"pipeline":{"AUDITOR":{"executor":"gal-no-such-review-executor"}}}}"#,
        ),
    ] {
        f.set_routing(json);
        assert_eq!(f.run(), ExitCode::Error, "{label} must stop, not degrade");
    }
    assert_eq!(f.launch_count(), 0);
    assert_eq!(f.prompt_bytes(), prompt_before);
}

#[test]
fn a_review_that_writes_no_receipt_stops_without_fallback() {
    let f = ReviewFixture::new();
    f.set_routing(
            r#"{"executorRouting":{"executors":{"agy":"gemini-2.5-pro"},"pipeline":{"AUDITOR":{"executor":"agy","timeoutSecs":1}}}}"#,
        );
    let prompt_before = f.prompt_bytes();
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.prompt_bytes(), prompt_before);
    assert_eq!(f.launch_count(), 1);
}

fn fixed_run_and_chains(f: &ReviewFixture) -> (String, super::super::usage_capture::PlanChains) {
    use super::super::usage_capture as capture;
    let common = pipeline::support::git_dir::git_common_dir_in(&f.workdir()).unwrap();
    let worktree = pipeline::support::worktree_root::resolve_worktree_root(
        &std::fs::canonicalize(f.workdir()).unwrap(),
    );
    let prompt = std::fs::canonicalize(f.prompt()).unwrap();
    let run = capture::plan_evidence_run_id(&common, &worktree, &prompt);
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    let chains = capture::read_plan_chains(
        &store,
        &run,
        &capture::evidence_path_text(&worktree),
        &capture::evidence_path_text(&prompt),
        PLAN,
    )
    .unwrap();
    (run, chains)
}

fn record_files(f: &ReviewFixture, prefix: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, prefix: &str, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, prefix, found);
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".record.json"))
            {
                found.push(path);
            }
        }
    }
    let common = pipeline::support::git_dir::git_common_dir_in(&f.workdir()).unwrap();
    let mut found = Vec::new();
    walk(&common.join("gal/evidence/v1"), prefix, &mut found);
    found
}

#[test]
fn required_finalize_publication_pairs_expected_and_route_before_the_launch() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(f.launch_count(), 1);
    let (run, chains) = fixed_run_and_chains(&f);
    assert!(run.starts_with("plan-evidence-"));
    let events = &chains[&("finalize-review".to_string(), "finalize-review".to_string())];
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].source_kind, "attempt-expected");
    assert_eq!(events[0].source_version, "2");
    assert_eq!(events[0].content["scope_kind"], "lifecycle");
    assert_eq!(events[0].content["required"], true);
    assert!(events[0].content["previous_event_id"].is_null());
    assert_eq!(events[1].source_kind, "route-disposition");
    assert_eq!(events[1].content["kind"], "provider_dispatch");
    assert_eq!(events[1].content["expected_event_id"], events[0].event_id);
    assert_eq!(events[1].content["resolved_mode"], "routed");
    assert_eq!(events[1].content["effective_route"]["executor"], "agy");
    let digest = events[1].content["route_sha256"].as_str().unwrap();
    assert!(digest.starts_with("sha256:") && digest.len() == 71);
    assert!(!f
        .workdir()
        .join(format!(".dev/pipeline/{PLAN}/preflight.receipt.md"))
        .exists());
}

#[test]
fn required_finalize_publication_failure_launches_nothing() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(f.launch_count(), 1);
    let files = record_files(&f, "expected-");
    assert_eq!(files.len(), 1);
    std::fs::write(&files[0], b"{\"corrupt\":true}").unwrap();
    let prompt_before = f.prompt_bytes();
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.launch_count(), 1, "a failed publication must not launch");
    assert_eq!(f.prompt_bytes(), prompt_before);
    assert_eq!(record_files(&f, "expected-").len(), 1);
}

#[test]
fn launch_uses_the_route_frozen_before_publication() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    let config = f.home().join(".gal/config/config.json");
    AFTER_REQUIRED_PUBLICATION_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::write(
                    config,
                    r#"{"executorRouting":{"executors":{},"pipeline":{"AUDITOR":{"executor":"gal-no-such-review-executor","model":"x"}}}}"#,
                )
                .unwrap();
            }));
        });
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(f.launch_count(), 1, "the frozen route is the one launched");
    let (_, chains) = fixed_run_and_chains(&f);
    let events = &chains[&("finalize-review".to_string(), "finalize-review".to_string())];
    assert_eq!(events[1].content["effective_route"]["executor"], "agy");
}

#[test]
fn no_route_finalize_stops_without_a_disposition() {
    let f = ReviewFixture::new();
    assert_eq!(f.run(), ExitCode::Error);
    assert_eq!(f.launch_count(), 0);
    let (_, chains) = fixed_run_and_chains(&f);
    let key = ("finalize-review".to_string(), "finalize-review".to_string());
    assert!(
        chains.get(&key).is_none_or(|events| events.is_empty()),
        "a stopped review publishes no disposition"
    );
}

#[test]
fn replayed_expected_publication_does_not_authorize_a_launch() {
    use super::super::usage_capture as capture;
    let f = ReviewFixture::new();
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(&f.workdir(), PLAN).unwrap();
    let scope = required_scope(
        &custody,
        &f.workdir(),
        &f.prompt(),
        "lifecycle",
        FINALIZE_REVIEW_PHASE,
        FINALIZE_REVIEW_PHASE,
    )
    .unwrap();
    let route = capture::ProviderRoute {
        resolved_mode: "routed".into(),
        host_identity: None,
        effective_route: None,
        route_sha256: None,
        reason: "configured-route".into(),
    };
    capture::publish_provider_attempt(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "attempt-one",
        &route,
    )
    .unwrap();
    // A second publication of the same attempt id never carries a new sequence, so it
    // cannot replay and cannot authorize a launch.
    assert!(capture::publish_provider_attempt(
        &custody,
        &scope.key,
        &scope.facts,
        &scope.workdir,
        "attempt-one",
        &route,
    )
    .is_err());
}

#[test]
fn host_open_publishes_a_route_digest_under_the_pinned_run() {
    use super::super::usage_capture as capture;
    let f = ReviewFixture::new();
    let state = f.open_host();
    let common = pipeline::support::git_dir::git_common_dir_in(&f.workdir()).unwrap();
    let worktree = pipeline::support::worktree_root::resolve_worktree_root(
        &std::fs::canonicalize(f.workdir()).unwrap(),
    );
    let prompt = std::fs::canonicalize(f.prompt()).unwrap();
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    let chains = capture::read_plan_chains(
        &store,
        "run-1",
        &capture::evidence_path_text(&worktree),
        &capture::evidence_path_text(&prompt),
        PLAN,
    )
    .unwrap();
    let events = &chains[&(
        FINALIZE_REVIEW_PHASE.to_string(),
        FINALIZE_REVIEW_PHASE.to_string(),
    )];
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].attempt_id.as_deref(),
        Some(state.attempt_id.as_str())
    );
    assert_eq!(events[1].content["resolved_mode"], "host-subagent");
    let digest = events[1].content["route_sha256"].as_str().unwrap();
    let route = &events[1].content["effective_route"];
    assert_eq!(digest, host_route_sha256(route));
    assert!(digest.starts_with("sha256:") && digest.len() == 71);
}

#[test]
fn a_refused_placement_keeps_the_fixed_evidence_identity_and_an_unmoved_control_places() {
    use super::super::usage_capture as capture;
    {
        let f = ReviewFixture::new();
        f.route_auditor_to_fake();
        f.executor_writes(&review_body("none", "full"));
        let before = f.prompt_bytes();
        let work = f.workdir();
        let head = git_capture_in(&work, &["rev-parse", "HEAD"]);
        PIPELINE_AFTER_DISPATCH_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                git_in(&work, &["commit", "--allow-empty", "-qm", "moved"]);
            }));
        });
        assert_eq!(f.run(), ExitCode::Error);
        assert_eq!(f.prompt_bytes(), before);
        let (run, chains) = fixed_run_and_chains(&f);
        assert!(run.starts_with("plan-evidence-"));
        let events = &chains[&(
            FINALIZE_REVIEW_PHASE.to_string(),
            FINALIZE_REVIEW_PHASE.to_string(),
        )];
        assert_eq!(events.len(), 2, "the published pair survives the refusal");
        assert_eq!(events[0].content["commit"], head);
        capture::verify_chain(events).unwrap();
    }
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    let head = git_capture_in(&f.workdir(), &["rev-parse", "HEAD"]);
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(block_count(&f.prompt_string()), 1);
    let (run, chains) = fixed_run_and_chains(&f);
    assert!(run.starts_with("plan-evidence-"));
    let events = &chains[&(
        FINALIZE_REVIEW_PHASE.to_string(),
        FINALIZE_REVIEW_PHASE.to_string(),
    )];
    assert_eq!(events[0].content["commit"], head);
}

#[test]
fn publication_holds_custody_against_a_contender_until_the_run_ends() {
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    let workdir = f.workdir();
    let contender_refused = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = contender_refused.clone();
    AFTER_REQUIRED_PUBLICATION_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            seen.set(Some(
                super::super::run_state::custody::OperationCustody::acquire(&workdir, PLAN)
                    .is_err(),
            ));
        }));
    });
    assert_eq!(f.run(), ExitCode::Success);
    assert_eq!(
        contender_refused.get(),
        Some(true),
        "a contender must be refused while the published attempt runs"
    );
    assert!(
        super::super::run_state::custody::OperationCustody::acquire(&f.workdir(), PLAN).is_ok(),
        "custody is released after the run"
    );
}

#[test]
fn unpinned_manual_finalize_keeps_its_fixed_identity_and_adds_no_pin_or_host_authority() {
    use super::super::usage_capture as capture;
    let f = ReviewFixture::new();
    f.route_auditor_to_fake();
    f.executor_writes(&review_body("none", "full"));
    assert_eq!(f.run(), ExitCode::Success);
    let (run, chains) = fixed_run_and_chains(&f);
    assert!(chains.contains_key(&(
        FINALIZE_REVIEW_PHASE.to_string(),
        FINALIZE_REVIEW_PHASE.to_string()
    )));
    let scope = f.workdir().join(format!(".dev/pipeline/{PLAN}"));
    assert!(!scope.join("preflight.receipt.md").exists());
    assert!(!scope
        .join(FINALIZE_REVIEW_PHASE)
        .join("host-attempts")
        .exists());
    assert!(record_files(&f, "pinned-").is_empty());
    let common = pipeline::support::git_dir::git_common_dir_in(&f.workdir()).unwrap();
    let worktree = pipeline::support::worktree_root::resolve_worktree_root(
        &std::fs::canonicalize(f.workdir()).unwrap(),
    );
    let prompt = std::fs::canonicalize(f.prompt()).unwrap();
    let store = pipeline::report::EvidenceStore::open(&common).unwrap();
    assert!(capture::read_pin_bindings(
        &store,
        &run,
        &capture::evidence_path_text(&worktree),
        &capture::evidence_path_text(&prompt),
        PLAN
    )
    .unwrap()
    .is_empty());
}

#[test]
fn fixed_identity_ignores_head_and_prompt_changes() {
    let f = ReviewFixture::new();
    let custody =
        super::super::run_state::custody::OperationCustody::acquire(&f.workdir(), PLAN).unwrap();
    let first = required_scope(
        &custody,
        &f.workdir(),
        &f.prompt(),
        "lifecycle",
        FINALIZE_REVIEW_PHASE,
        FINALIZE_REVIEW_PHASE,
    )
    .unwrap();
    let mut text = f.prompt_string();
    text.push_str("\nExtra line.\n");
    std::fs::write(f.prompt(), text).unwrap();
    git_in(&f.workdir(), &["add", "."]);
    git_in(&f.workdir(), &["commit", "-q", "-m", "move head"]);
    let second = required_scope(
        &custody,
        &f.workdir(),
        &f.prompt(),
        "lifecycle",
        FINALIZE_REVIEW_PHASE,
        FINALIZE_REVIEW_PHASE,
    )
    .unwrap();
    assert_eq!(first.key.run_id, second.key.run_id);
    assert_ne!(first.facts.commit, second.facts.commit);
    assert_ne!(first.facts.prompt_sha256, second.facts.prompt_sha256);
}

// Review exclusion of a branch with two or more plans.

impl ReviewFixture {
    /// Names the landing branch `main`, which the plans of this fixture declare by default.
    fn exclusion_main(&self) {
        git_in(&self.workdir(), &["branch", "-M", "main"]);
    }

    /// Starts the branch `name` at `main` and checks it out.
    fn exclusion_branch(&self, name: &str) {
        let work = self.workdir();
        git_in(&work, &["checkout", "-q", "main"]);
        git_in(&work, &["checkout", "-q", "-b", name]);
    }

    fn exclusion_commit(&self, message: &str) -> String {
        let work = self.workdir();
        git_in(&work, &["commit", "-q", "--allow-empty", "-m", message]);
        git_capture_in(&work, &["rev-parse", "HEAD"])
    }

    /// Writes the plan `slug` with one checked task for each `(task, note)` and commits it.
    fn exclusion_plan(&self, slug: &str, notes: &[(&str, &str)]) -> String {
        let work = self.workdir();
        let lines: Vec<String> = notes
            .iter()
            .map(|(task, sha)| format!("- [x] {task} — done. *({sha})*"))
            .collect();
        std::fs::write(
            work.join(format!(".dev/plans/{slug}.md")),
            source_plan_text(),
        )
        .unwrap();
        std::fs::write(
            work.join(format!(".dev/plans/{slug}.prompt.md")),
            prompt_text().replace(
                &format!("- [x] {} — finished work", tid(1)),
                &lines.join("\n"),
            ),
        )
        .unwrap();
        git_in(&work, &["add", ".dev/plans"]);
        self.exclusion_commit(&format!("record {slug}"))
    }

    fn exclusion_merge(&self, branch: &str) {
        git_in(
            &self.workdir(),
            &[
                "merge",
                "--no-ff",
                "-q",
                "-m",
                &format!("merge {branch}"),
                branch,
            ],
        );
    }

    /// Starts the branch `feature` at `main` and merges the member branches into it.
    fn exclusion_integrate(&self, branches: &[&str]) {
        self.exclusion_branch("feature");
        for branch in branches {
            self.exclusion_merge(branch);
        }
    }

    /// The plans `alpha` and `beta`, each developed on its own branch from `main` with one task
    /// commit and one record commit, and merged into `feature`. Returns the commits of alpha
    /// and of beta, each as the task commit followed by the record commit.
    fn exclusion_two_plans(&self) -> (Vec<String>, Vec<String>) {
        self.exclusion_main();
        self.exclusion_branch("alpha-work");
        let task = self.exclusion_commit("alpha task");
        let record = self.exclusion_plan("alpha", &[(&tid(1), &task)]);
        let alpha = vec![task, record];
        self.exclusion_branch("beta-work");
        let task = self.exclusion_commit("beta task");
        let record = self.exclusion_plan("beta", &[(&tid(1), &task)]);
        let beta = vec![task, record];
        self.exclusion_integrate(&["alpha-work", "beta-work"]);
        (alpha, beta)
    }

    /// The review spec of the plan `slug`, built as the dispatcher builds it.
    fn exclusion_spec(&self, slug: &str) -> Result<String, String> {
        let work = self.workdir();
        let pair = PlanPair {
            prompt: work.join(format!(".dev/plans/{slug}.prompt.md")),
            source: work.join(format!(".dev/plans/{slug}.md")),
        };
        let text = std::fs::read_to_string(&pair.prompt).unwrap();
        // The gate writes the view, which is untracked here, so the second pass sees it.
        for _ in 0..2 {
            if let Ok(selection) = super::super::documentation_verification::select_finalize(
                &work,
                &pair.prompt,
                &text,
            ) {
                super::super::finalize_check::review_evidence_view_write(
                    &work,
                    &pair.prompt,
                    &selection,
                    &[],
                )
                .expect("fixture evidence view");
            }
        }
        build_finalize_review_spec(&pair, &work, slug, "receipt.md", true).map(|(spec, ..)| spec)
    }

    /// The commits that the review spec of `slug` excludes, sorted.
    fn exclusion_excluded(&self, slug: &str) -> Vec<String> {
        let spec = self.exclusion_spec(slug).unwrap();
        let line = spec
            .lines()
            .find_map(|line| line.strip_prefix("Excluded member commits: "))
            .unwrap_or_else(|| panic!("no Excluded member commits line: {spec}"));
        line.split_whitespace()
            .filter(|word| *word != "none")
            .map(str::to_owned)
            .collect()
    }
}

fn sorted(commits: &[&Vec<String>]) -> Vec<String> {
    let mut all: Vec<String> = commits
        .iter()
        .flat_map(|part| part.iter().cloned())
        .collect();
    all.sort();
    all
}

fn spec_line(spec: &str, prefix: &str) -> String {
    spec.lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix} line: {spec}"))
        .to_owned()
}

#[test]
fn finalize_review_exclusion_holds_other_member_commits() {
    let f = ReviewFixture::new();
    let (alpha, beta) = f.exclusion_two_plans();
    assert_eq!(f.exclusion_excluded("alpha"), sorted(&[&beta]));
    assert_eq!(f.exclusion_excluded("beta"), sorted(&[&alpha]));
}

#[test]
fn finalize_review_exclusion_tail_fix_belongs_to_its_member() {
    let f = ReviewFixture::new();
    f.exclusion_main();
    f.exclusion_branch("alpha-work");
    let task = f.exclusion_commit("alpha task");
    let record = f.exclusion_plan("alpha", &[(&tid(1), &task)]);
    // A fix after the last note, before alpha merges into the landing branch.
    let fix = f.exclusion_commit("alpha fix");
    let alpha = vec![task, record, fix];
    f.exclusion_branch("beta-work");
    let task = f.exclusion_commit("beta task");
    let record = f.exclusion_plan("beta", &[(&tid(1), &task)]);
    let beta = vec![task, record];
    f.exclusion_integrate(&["alpha-work", "beta-work"]);
    // The fix is a commit of alpha only, so beta leaves it to alpha and alpha reviews it.
    assert_eq!(f.exclusion_excluded("beta"), sorted(&[&alpha]));
    assert_eq!(f.exclusion_excluded("alpha"), sorted(&[&beta]));
}

#[test]
fn finalize_review_exclusion_commit_after_both_merges_is_reviewed_by_both() {
    let f = ReviewFixture::new();
    let (alpha, beta) = f.exclusion_two_plans();
    // A commit on the integration branch after both merges has both notes as ancestors.
    let integration = f.exclusion_commit("integration fix");
    for (target, other) in [("alpha", &beta), ("beta", &alpha)] {
        let excluded = f.exclusion_excluded(target);
        assert_eq!(excluded, sorted(&[other]), "{target}");
        assert!(!excluded.contains(&integration), "{target}");
    }
}

#[test]
fn finalize_review_exclusion_out_of_order_tasks() {
    let f = ReviewFixture::new();
    f.exclusion_main();
    // The second task commit sits on a side branch, so it is not an ancestor of the first.
    f.exclusion_branch("side");
    let later = f.exclusion_commit("alpha side task");
    f.exclusion_branch("alpha-work");
    let earlier = f.exclusion_commit("alpha task");
    f.exclusion_merge("side");
    // The last task line of the document names the commit that precedes the other one.
    let record = f.exclusion_plan("alpha", &[(&tid(1), &later), (&tid(2), &earlier)]);
    f.exclusion_branch("beta-work");
    let task = f.exclusion_commit("beta task");
    f.exclusion_plan("beta", &[(&tid(1), &task)]);
    f.exclusion_integrate(&["alpha-work", "beta-work"]);
    let excluded = f.exclusion_excluded("beta");
    for commit in [&later, &earlier, &record] {
        assert!(excluded.contains(commit), "{commit}: {excluded:?}");
    }
}

#[test]
fn finalize_review_exclusion_keeps_merge_commits() {
    let f = ReviewFixture::new();
    f.exclusion_main();
    f.exclusion_branch("side");
    f.exclusion_commit("alpha side task");
    f.exclusion_branch("alpha-work");
    let task = f.exclusion_commit("alpha task");
    f.exclusion_merge("side");
    // A note after the merge reaches the merge commit, so only --no-merges keeps it out.
    let after = f.exclusion_commit("alpha task after the merge");
    f.exclusion_plan("alpha", &[(&tid(1), &task), (&tid(2), &after)]);
    f.exclusion_branch("beta-work");
    let task = f.exclusion_commit("beta task");
    f.exclusion_plan("beta", &[(&tid(1), &task)]);
    f.exclusion_integrate(&["alpha-work", "beta-work"]);
    let merges: Vec<String> = git_capture_in(&f.workdir(), &["rev-list", "--merges", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    // The merge inside alpha-work and the two merges into the integration branch.
    assert_eq!(merges.len(), 3, "{merges:?}");
    for target in ["alpha", "beta"] {
        let excluded = f.exclusion_excluded(target);
        assert!(!excluded.is_empty(), "{target}");
        assert!(
            merges.iter().all(|merge| !excluded.contains(merge)),
            "{target}: {excluded:?}"
        );
    }
}

#[test]
fn finalize_review_exclusion_unrelated_landing_keeps_the_spec() {
    let f = ReviewFixture::new();
    f.exclusion_two_plans();
    let before = f.exclusion_spec("alpha").unwrap();
    // A commit that has nothing to do with the plans lands on the landing branch.
    let work = f.workdir();
    git_in(&work, &["checkout", "-q", "main"]);
    f.exclusion_commit("unrelated work");
    git_in(&work, &["checkout", "-q", "feature"]);
    let after = f.exclusion_spec("alpha").unwrap();
    for prefix in ["Excluded member commits: ", "Selection binding: "] {
        assert_eq!(spec_line(&before, prefix), spec_line(&after, prefix));
    }
}

#[test]
fn finalize_review_exclusion_member_commit_landing_refuses_placement() {
    let f = ReviewFixture::new();
    f.exclusion_two_plans();
    let before = f.exclusion_spec("beta").unwrap();
    let work = f.workdir();
    // The commits of alpha land on the landing branch while the review runs.
    git_in(&work, &["checkout", "-q", "main"]);
    f.exclusion_merge("alpha-work");
    git_in(&work, &["checkout", "-q", "feature"]);
    let after = f.exclusion_spec("beta").unwrap();
    // Placement compares the Selection binding line of the dispatched spec with a new one and
    // refuses when they differ, so the moved common base is what stops the old review.
    assert_ne!(
        spec_line(&before, "Selection binding: "),
        spec_line(&after, "Selection binding: ")
    );
    // Alpha landed, so beta is the only plan of the branch and its spec has no line.
    assert!(!after.contains("Excluded member commits:"), "{after}");
}

#[test]
fn finalize_review_exclusion_interleaved_history_stops() {
    let f = ReviewFixture::new();
    f.exclusion_main();
    f.exclusion_branch("alpha-work");
    let task = f.exclusion_commit("alpha task");
    f.exclusion_plan("alpha", &[(&tid(1), &task)]);
    // Beta is stacked on alpha, so its note commit has the note of alpha as an ancestor.
    git_in(&f.workdir(), &["checkout", "-q", "-b", "beta-work"]);
    let task = f.exclusion_commit("beta task");
    f.exclusion_plan("beta", &[(&tid(1), &task)]);
    f.exclusion_integrate(&["alpha-work", "beta-work"]);
    for slug in ["alpha", "beta"] {
        let error = f.exclusion_spec(slug).unwrap_err();
        assert!(
            error.contains("BLOCKER finalize-multi-plan-invalid") && error.contains("interleave"),
            "{slug}: {error}"
        );
    }
}

#[test]
fn finalize_review_exclusion_landed_note_claims_no_tail_commit() {
    let f = ReviewFixture::new();
    f.exclusion_main();
    // One task of alpha has already landed, so its note is an ancestor of the whole branch.
    let landed = f.exclusion_commit("alpha task that landed");
    f.exclusion_branch("alpha-work");
    let open = f.exclusion_commit("alpha open task");
    let record = f.exclusion_plan("alpha", &[(&tid(1), &landed), (&tid(2), &open)]);
    let alpha = vec![open, record];
    f.exclusion_branch("beta-work");
    let task = f.exclusion_commit("beta task");
    let record = f.exclusion_plan("beta", &[(&tid(1), &task)]);
    let fix = f.exclusion_commit("beta fix");
    let beta = vec![task, record, fix];
    // A commit on the integration branch before any merge has no open note as an ancestor.
    f.exclusion_branch("feature");
    let before_merges = f.exclusion_commit("integration work before the merges");
    f.exclusion_merge("alpha-work");
    f.exclusion_merge("beta-work");
    // The landed note must not make alpha claim the fix of beta or the commit before the merges.
    let for_alpha = f.exclusion_excluded("alpha");
    assert_eq!(for_alpha, sorted(&[&beta]));
    assert!(!for_alpha.contains(&before_merges));
    // No member claims that commit, so beta reviews it too.
    let for_beta = f.exclusion_excluded("beta");
    assert_eq!(for_beta, sorted(&[&alpha]));
    assert!(!for_beta.contains(&before_merges));
}

#[test]
fn finalize_review_exclusion_single_plan_has_no_line() {
    let f = ReviewFixture::new();
    let spec = f.exclusion_spec(PLAN).unwrap();
    assert!(!spec.contains("Excluded member commits:"), "{spec}");
}

#[test]
fn abandon_routed_cli_exclusions_and_end_to_end_reclaim() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let task = format!("T-{:02}", 1);
    let plans = root.join(".dev/plans");
    std::fs::create_dir_all(&plans).unwrap();
    let prompt = plans.join("ar.prompt.md");
    std::fs::write(&prompt, format!("# Prompt\n- [ ] {task} — test\n")).unwrap();
    let source_plan = plans.join("ar.md");
    std::fs::write(&source_plan, "# Plan\n").unwrap();

    // Format repair context, finalize-review, conflicting flags, and SourcePlan all refuse as Usage.
    let mut repair = Some(super::super::format_repair::RepairInvocation {
        invocation_id: "inv-1".into(),
        next_round: 1,
    });
    assert_eq!(
        cmd_pipeline_inner(
            &[
                "pipeline".into(),
                prompt.to_string_lossy().into_owned(),
                "--phase".into(),
                "implement".into(),
                "--task".into(),
                task.clone(),
                "--abandon-routed".into(),
                "123-456".into(),
            ],
            &mut repair,
        ),
        ExitCode::Usage
    );
    let mut no_repair = None;
    for bad_args in [
        vec![
            "pipeline",
            prompt.to_str().unwrap(),
            "--phase",
            "finalize-review",
            "--task",
            task.as_str(),
            "--abandon-routed",
            "123-456",
        ],
        vec![
            "pipeline",
            prompt.to_str().unwrap(),
            "--phase",
            "implement",
            "--task",
            task.as_str(),
            "--abandon-routed",
            "not-a-token",
        ],
        vec![
            "pipeline",
            source_plan.to_str().unwrap(),
            "--phase",
            "implement",
            "--task",
            task.as_str(),
            "--abandon-routed",
            "123-456",
        ],
        vec![
            "pipeline",
            prompt.to_str().unwrap(),
            "--phase",
            "implement",
            "--task",
            task.as_str(),
            "--abandon-routed",
            "123-456",
            "--fix",
        ],
    ] {
        let args: Vec<String> = bad_args.into_iter().map(str::to_owned).collect();
        assert_eq!(
            cmd_pipeline_inner(&args, &mut no_repair),
            ExitCode::Usage,
            "{args:?}"
        );
    }

    // Inherited custody is refused.
    let custody = super::super::run_state::custody::OperationCustody::acquire(&root, "ar").unwrap();
    assert_eq!(
        cmd_pipeline_inner_with_binding(
            &[
                "pipeline".into(),
                prompt.to_string_lossy().into_owned(),
                "--phase".into(),
                "implement".into(),
                "--task".into(),
                task.clone(),
                "--abandon-routed".into(),
                "123-456".into(),
            ],
            &mut no_repair,
            None,
            Some(&custody),
            None,
        ),
        ExitCode::Error
    );
    drop(custody);

    // End-to-end: stale custody + started log + leases recovered via CLI, and routed-recovery/ ignored by scan.
    #[cfg(windows)]
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit 0"])
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let dead_pid = child.id();
    let _ = child.wait().unwrap();
    let token = format!("{dead_pid}-999999");

    let scope_dir = root.join(".dev/pipeline/ar");
    let task_dir = scope_dir.join(&task);
    std::fs::create_dir_all(&task_dir).unwrap();
    std::fs::create_dir_all(scope_dir.join(".operation-custody")).unwrap();
    std::fs::write(
        scope_dir.join(".operation-custody/owner"),
        format!("pid={dead_pid}\nbirth=none\n"),
    )
    .unwrap();
    let log_path = task_dir.join(format!(
        "0000000001-000000000-000000-{task}-implement-codex.log"
    ));
    std::fs::write(
            &log_path,
            format!(
                "GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-12-07T00:00:00Z\nattempt_id:       {token}\nexecutor:        codex\nphase:           implement\ntask_id:         {task}\nterminal_state:  started\n---STDOUT---\n"
            ),
        )
        .unwrap();

    let exit = cmd_pipeline_inner(
        &[
            "pipeline".into(),
            prompt.to_string_lossy().into_owned(),
            "--workdir".into(),
            root.to_string_lossy().into_owned(),
            "--phase".into(),
            "implement".into(),
            "--task".into(),
            task.clone(),
            "--abandon-routed".into(),
            token,
        ],
        &mut no_repair,
    );
    assert_eq!(exit, ExitCode::Success);
    assert!(!scope_dir.join(".operation-custody").exists());
    assert!(task_dir.join("routed-recovery").is_dir());
    let scan = crate::commands::run_state::attempt_log::scan_plan_log_dir(&task_dir, &task);
    assert!(scan.malformed_files.is_empty());
    assert_eq!(
        scan.attempts_by_phase.get("implement").map(Vec::len),
        Some(1)
    );
}

/// A PID that no process holds. The PID of an exited child can go to another process before the
/// test reads it again, which happened on Windows with 12 units running at once. Linux caps
/// `pid_max` at 4194304, Windows does not hand out PIDs this high in practice, and the value stays
/// positive as a signed integer, so no signal call can read it as a process group.
fn abandon_routed_dead_pid() -> u32 {
    0x7FFF_FFFC
}

/// The FNV-1a lock name the dispatcher derives from a receipt path.
fn abandon_routed_lock_name(path: &str) -> String {
    #[cfg(windows)]
    let rendered = path.to_ascii_lowercase();
    #[cfg(not(windows))]
    let rendered = path.to_owned();
    let hash = rendered
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{hash:016x}.lock")
}

/// A scope with stale custody, a started routed log, a receipt lease, and
/// a same-token prompt-writer lease, all owned by one dead dispatcher.
struct AbandonFixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    prompt: PathBuf,
    task: String,
    token: String,
    task_dir: PathBuf,
    custody_dir: PathBuf,
    owner_path: PathBuf,
    log_path: PathBuf,
    receipt_lock: PathBuf,
    prompt_lock: PathBuf,
}

impl AbandonFixture {
    fn new(scope: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let task = format!("T-{:02}", 1);
        let plans = root.join(".dev/plans");
        std::fs::create_dir_all(&plans).unwrap();
        let prompt = plans.join(format!("{scope}.prompt.md"));
        std::fs::write(&prompt, format!("# Prompt\n- [ ] {task} — test\n")).unwrap();

        let dead_pid = abandon_routed_dead_pid();
        let token = format!("{dead_pid}-777777");
        let scope_dir = root.join(".dev/pipeline").join(scope);
        let task_dir = scope_dir.join(&task);
        std::fs::create_dir_all(&task_dir).unwrap();

        // Stale custody whose owner process is dead.
        let custody_dir = scope_dir.join(".operation-custody");
        std::fs::create_dir_all(&custody_dir).unwrap();
        let owner_path = custody_dir.join("owner");
        std::fs::write(&owner_path, format!("pid={dead_pid}\nbirth=none\n")).unwrap();

        let log_path = task_dir.join(format!("0000000001-{task}-implement-codex.log"));
        std::fs::write(
                &log_path,
                format!(
                    "GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-12-07T00:00:00Z\nattempt_id:       {token}\nexecutor:        codex\nphase:           implement\ntask_id:         {task}\nterminal_state:  started\n---STDOUT---\n"
                ),
            )
            .unwrap();
        let receipt = task_dir.join(format!("{task}-implement.receipt.md"));
        let receipt_text = receipt.to_string_lossy().into_owned();
        let lock_root = root.join(dispatch::dispatch::LEASE_ROOT);
        std::fs::create_dir_all(&lock_root).unwrap();
        let receipt_lock = lock_root.join(abandon_routed_lock_name(&receipt_text));
        std::fs::write(
            &receipt_lock,
            format!("receipt={receipt_text}\nowner_token={token}\n"),
        )
        .unwrap();
        let mut lease =
            dispatch::dispatch::acquire_prompt_writer_lease(&root, &prompt, Some(&receipt), &token)
                .unwrap();
        lease.retain();
        drop(lease);
        let prompt_lock = std::fs::read_dir(lock_root.join("prompt-writers"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .next()
            .unwrap();
        let canonical_prompt = std::fs::canonicalize(&prompt).unwrap();
        std::fs::write(
                &prompt_lock,
                format!(
                    "owner_token={token}\nprompt={}\nworkdir={}\nreceipt={receipt_text}\ndispatcher_pid={dead_pid}\nstart_identity={dead_pid}:2026-12-07T00:00:00Z\n",
                    canonical_prompt.display(),
                    root.display(),
                ),
            )
            .unwrap();
        Self {
            _dir: dir,
            root,
            prompt,
            task,
            token,
            task_dir,
            custody_dir,
            owner_path,
            log_path,
            receipt_lock,
            prompt_lock,
        }
    }

    fn run(&self) -> ExitCode {
        let mut no_repair = None;
        cmd_pipeline_inner(
            &[
                "pipeline".into(),
                self.prompt.to_string_lossy().into_owned(),
                "--workdir".into(),
                self.root.to_string_lossy().into_owned(),
                "--phase".into(),
                "implement".into(),
                "--task".into(),
                self.task.clone(),
                "--abandon-routed".into(),
                self.token.clone(),
            ],
            &mut no_repair,
        )
    }

    fn leases_and_log(&self) -> Vec<Vec<u8>> {
        [&self.receipt_lock, &self.prompt_lock, &self.log_path]
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect()
    }
}

#[test]
fn abandon_routed_audit_failure_keeps_custody_leases_and_log() {
    let f = AbandonFixture::new("af");
    // A regular file where the audit directory belongs makes the audit write fail.
    let blocker = f.task_dir.join("routed-recovery");
    std::fs::write(&blocker, "blocker").unwrap();
    let owner_before = std::fs::read(&f.owner_path).unwrap();
    let before = f.leases_and_log();

    assert_eq!(f.run(), ExitCode::Error);
    assert!(f.custody_dir.is_dir());
    assert_eq!(std::fs::read(&f.owner_path).unwrap(), owner_before);
    assert_eq!(f.leases_and_log(), before);
    assert_eq!(std::fs::read(&blocker).unwrap(), b"blocker");

    // With the blocker gone the same command completes the recovery.
    std::fs::remove_file(&blocker).unwrap();
    assert_eq!(f.run(), ExitCode::Success);
    assert!(!f.custody_dir.exists());
    assert!(!f.receipt_lock.exists());
    assert!(!f.prompt_lock.exists());
    assert!(std::fs::read_to_string(&f.log_path)
        .unwrap()
        .contains("terminal_state:  abandoned"));
}

#[test]
fn abandon_routed_custody_owner_write_failure_keeps_leases_and_log() {
    let f = AbandonFixture::new("ow");
    let owner_before = std::fs::read_to_string(&f.owner_path).unwrap();
    let before = f.leases_and_log();

    super::super::run_state::custody::fail_next_custody_owner_write();
    assert_eq!(f.run(), ExitCode::Error);
    // The stale custody was reclaimed, the new owner write failed, and no
    // custody directory is left behind.
    assert!(!f.custody_dir.exists());
    assert_eq!(f.leases_and_log(), before);

    // The planned audit records the reclaimed owner and is not completed.
    let audits: Vec<PathBuf> = std::fs::read_dir(f.task_dir.join("routed-recovery"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(audits.len(), 1, "{audits:?}");
    let audit: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&audits[0]).unwrap()).unwrap();
    assert_eq!(audit["status"], "planned");
    assert_eq!(audit["custody_owner"]["raw"], owner_before.as_str());
}

#[test]
fn abandon_routed_recovery_dir_does_not_change_log_scans() {
    let f = AbandonFixture::new("scan");
    let summary = |dir: &Path, task: &str| {
        let scan = crate::commands::run_state::attempt_log::scan_plan_log_dir(dir, task);
        (
            scan.directory_unreadable.clone(),
            scan.malformed_files.clone(),
            scan.attempts_by_phase
                .iter()
                .map(|(phase, attempts)| (phase.clone(), attempts.len()))
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(f.run(), ExitCode::Success);
    let recovery_dir = f.task_dir.join("routed-recovery");
    assert!(recovery_dir.is_dir());
    assert_eq!(std::fs::read_dir(&recovery_dir).unwrap().count(), 1);
    let with_audit = summary(&f.task_dir, &f.task);
    assert_eq!(with_audit.0, None);
    assert!(with_audit.1.is_empty(), "{:?}", with_audit.1);
    assert_eq!(with_audit.2, vec![("implement".to_owned(), 1)]);

    // Moving the audit directory away yields the same scan.
    let moved = f.root.join("moved-routed-recovery");
    std::fs::rename(&recovery_dir, &moved).unwrap();
    assert_eq!(summary(&f.task_dir, &f.task), with_audit);
}

#[test]
fn abandon_routed_reclaims_a_test_entry_prompt_lease_and_custody_without_a_log() {
    // A TEST entry killed mid-run leaves its custody and its prompt writer lease, and no log.
    let f = AbandonFixture::new("tl");
    std::fs::remove_file(&f.log_path).unwrap();
    std::fs::remove_file(&f.receipt_lock).unwrap();
    assert_eq!(f.run(), ExitCode::Success);
    assert!(!f.custody_dir.exists());
    assert!(!f.prompt_lock.exists());
}

#[test]
fn abandon_routed_reclaims_custody_alone_when_its_owner_is_the_dead_token_pid() {
    let f = AbandonFixture::new("co");
    for path in [&f.log_path, &f.receipt_lock, &f.prompt_lock] {
        std::fs::remove_file(path).unwrap();
    }
    assert_eq!(f.run(), ExitCode::Success);
    assert!(!f.custody_dir.exists());
    // The audit record is written before the reclaim.
    let audits = std::fs::read_dir(f.task_dir.join("routed-recovery"))
        .unwrap()
        .count();
    assert_eq!(audits, 1);
}

#[test]
fn abandon_routed_refuses_custody_alone_when_its_owner_is_another_pid_or_absent() {
    for (scope, owner) in [("cp", Some("pid=1\nbirth=none\n")), ("cn", None)] {
        let f = AbandonFixture::new(scope);
        for path in [&f.log_path, &f.receipt_lock, &f.prompt_lock] {
            std::fs::remove_file(path).unwrap();
        }
        match owner {
            Some(text) => std::fs::write(&f.owner_path, text).unwrap(),
            None => std::fs::remove_file(&f.owner_path).unwrap(),
        }
        assert_eq!(f.run(), ExitCode::Error, "{scope}");
        assert!(f.custody_dir.is_dir(), "{scope}");
        assert!(!f.task_dir.join("routed-recovery").exists(), "{scope}");
    }
}

#[test]
fn custody_without_an_owner_record_names_its_path_and_says_it_predates_owner_records() {
    let f = AbandonFixture::new("po");
    std::fs::remove_file(&f.owner_path).unwrap();
    let error =
        match super::super::run_state::custody::OperationCustody::inspect_stale(&f.root, "po") {
            Err(error) => error,
            Ok(_) => panic!("a custody without an owner record must be refused"),
        };
    assert!(error.contains("predates owner records"), "{error}");
    assert!(error.contains(".operation-custody"), "{error}");
}

#[test]
fn a_routed_review_refuses_close_and_abandon_with_a_host_pin_message() {
    use super::finalize_review::routed_flag_refusal;
    assert_eq!(
        routed_flag_refusal(None, Some("attempt-1")),
        Some("--close requires a host-subagent pin")
    );
    assert_eq!(
        routed_flag_refusal(Some("attempt-1"), None),
        Some("--abandon requires a host-subagent pin")
    );
    assert_eq!(routed_flag_refusal(None, None), None);
}
