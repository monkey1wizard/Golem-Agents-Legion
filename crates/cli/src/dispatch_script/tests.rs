use super::*;

struct CwdGuard {
    original: std::path::PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl CwdGuard {
    fn enter(dir: &std::path::Path) -> Self {
        let lock = crate::commands::ENV_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir).unwrap();
        Self {
            original,
            _lock: lock,
        }
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original);
    }
}

// Callers hold CwdGuard in a temporary invocation directory for the whole test.
// The receipt resolver and fixture then share the same isolated pipeline root.
fn host_dispatch_fixture(pin: Option<&[u8]>) -> (tempfile::TempDir, Vec<String>) {
    let root = std::path::Path::new(".dev/pipeline");
    std::fs::create_dir_all(root).unwrap();
    let dir = tempfile::Builder::new()
        .prefix("dispatch-script-")
        .tempdir_in(root)
        .unwrap();
    if let Some(pin) = pin {
        std::fs::write(dir.path().join("preflight.receipt.md"), pin).unwrap();
    }
    let scope = dir.path().file_name().unwrap().to_str().unwrap();
    let tokens = vec![
        "--pipeline-phase".into(),
        "implement".into(),
        "--task-scope".into(),
        format!("T-{:02}", 1),
        format!("#file:.dev/plans/{scope}.prompt.md"),
    ];
    (dir, tokens)
}

fn render_host_dispatch(tokens: &[String], routing: &RoutingTable) -> String {
    build_dispatch_block("implementer", tokens, routing, &StateContext::idle(), ".").render()
}

#[test]
fn host_subagent_block_claude_without_route() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: claude\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    for expected in [
        "HOST_SUBAGENT: native",
        "ROLE: golem-implementer",
        "MODE: bound",
        "DISPATCH_MODE: host-subagent",
        "HOST: claude",
        "Agent tool",
        "subagent_type: \"general-purpose\"",
        "FORBIDDEN_AGENTS: golem-implementer, golem-tester, golem-auditor",
        "'--dispatch' 'host-subagent'",
        "'--close' '<attempt-id>' '--session' 'claude:<ref>'",
        "Verification Independence: DEGRADED_HOST_SUBAGENT",
        "spec path",
        "'pipeline' '.dev/plans/dispatch-script-",
    ] {
        assert!(block.contains(expected), "missing {expected}: {block}");
    }
    let expected_dispatch = format!("Dispatch: phase=implement task={} role=CODER", tokens[3]);
    assert!(block.contains(&expected_dispatch), "{block}");
    assert!(!block.contains("OFFLOAD:"));
    assert!(!block.contains("Invoke golem-implementer"));
}

#[test]
fn host_subagent_block_pin_overrides_present_route() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: codex\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    let block = render_host_dispatch(&tokens, &routing_with("CODER", "copilot", "route-model"));
    assert!(block.contains("DISPATCH_MODE: host-subagent"));
    assert!(!block.contains("OFFLOAD:"));
    assert!(!block.contains("route-model"));
}

#[test]
fn host_subagent_block_routed_pin_with_host_uses_shared_fallback() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: claude\ndispatch_mode: routed\nrun_id: run-1\n",
    ));
    let native = render_host_dispatch(&tokens, &RoutingTable::default());
    assert!(native.contains("DISPATCH_MODE: host-subagent"));
    let routed = render_host_dispatch(&tokens, &routing_with("CODER", "copilot", "route-model"));
    assert!(routed.contains("OFFLOAD: headless-executor"));
    assert!(!routed.contains("HOST_SUBAGENT:"));
}

#[test]
fn host_subagent_block_unreadable_receipt_fails_closed() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    for body in [
        b"host: claude\ndispatch_mode: host-subagent\n".as_slice(),
        b"broken",
        b"\xff\xfe",
    ] {
        let (_dir, tokens) = host_dispatch_fixture(Some(body));
        for routing in [
            RoutingTable::default(),
            routing_with("CODER", "copilot", "route-model"),
        ] {
            let block = render_host_dispatch(&tokens, &routing);
            assert!(
                block.contains("ERROR: preflight receipt unreadable"),
                "{block}"
            );
            assert!(!block.contains("MODE: bound"));
            assert!(!block.contains("OFFLOAD:"));
        }
    }
    let (dir, tokens) = host_dispatch_fixture(None);
    std::fs::create_dir(dir.path().join("preflight.receipt.md")).unwrap();
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    assert!(
        block.contains("ERROR: preflight receipt unreadable"),
        "{block}"
    );
}

#[test]
fn host_subagent_block_missing_pin_preserves_routed_and_bound() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(None);
    let routed = render_host_dispatch(&tokens, &routing_with("CODER", "copilot", "route-model"));
    assert!(routed.contains("OFFLOAD: headless-executor"));
    let text = render_host_dispatch(&tokens, &RoutingTable::default());
    assert!(text.contains("MODE: bound"));
    assert!(text.contains("reason=no-routing host=none"));
    assert!(!text.contains("HOST_SUBAGENT:"));
}

#[test]
fn host_subagent_tier_block_codex_complete_fresh_arguments() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: codex\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    for expected in [
        "CONTEXT: fresh",
        "collaboration.spawn_agent",
        "agent_type: \"default\"",
        "task_name: \"<attempt-id>\"",
        "message: \"Bounded reference. spec_path: <published spec_path>.",
        "fork_turns: \"none\"",
        "model: \"<MODEL>\"",
        "reasoning_effort: \"<EFFORT>\"",
        "TIER: Copy tier= from HOST_SUBAGENT_ATTEMPT",
        "MODEL: Copy model= from HOST_SUBAGENT_ATTEMPT",
        "EFFORT: Copy effort= from HOST_SUBAGENT_ATTEMPT",
        "Explicit inherit omits model and reasoning_effort overrides",
        "Omit reasoning_effort when effort=none",
    ] {
        assert!(block.contains(expected), "missing {expected}: {block}");
    }
}

#[test]
fn host_subagent_tier_block_claude_supported_fields_only() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: claude\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    assert!(block.contains("model: \"<MODEL>\""));
    assert!(block.contains("Include effort only when supported and configured"));
    assert!(block.contains("Explicit inherit omits model and effort overrides"));
    assert!(!block.contains("reasoning_effort:"));
    assert!(!block.contains("fork_turns:"));
}

/// Full-spec request wording that the bounded SPAWN reference must never reintroduce.
const FULL_SPEC_REQUEST_PHRASES: [&str; 4] = [
    "complete message containing",
    "full published spec",
    "full spec",
    "published spec, spec path",
];

fn render_host_spawn_block(host: &str) -> String {
    let pin = format!("host: {host}\ndispatch_mode: host-subagent\nrun_id: run-1\n");
    let (_dir, tokens) = host_dispatch_fixture(Some(pin.as_bytes()));
    render_host_dispatch(&tokens, &RoutingTable::default())
}

fn host_spawn_line(block: &str) -> &str {
    block
        .lines()
        .find(|line| line.starts_with("SPAWN:"))
        .unwrap_or_else(|| panic!("SPAWN field missing: {block}"))
}

fn assert_bounded_spawn_payload(host: &str, spawn: &str) {
    for phrase in FULL_SPEC_REQUEST_PHRASES {
        assert!(
            !spawn.contains(phrase),
            "{host} SPAWN still requests the full spec ({phrase}): {spawn}"
        );
    }
    for expected in [
        "Bounded reference.",
        "spec_path: <published spec_path>",
        "attempt_id: <attempt-id>",
        "phase: <phase>",
        "task: <task>",
        "allowed_files: <allowed files from the published spec>",
        "receipt_path: <receipt path from the published spec>",
        "write_back: write the receipt at receipt_path as the spec instructs",
        "Read the whole spec file at spec_path before acting",
    ] {
        assert!(
            spawn.contains(expected),
            "{host} missing {expected}: {spawn}"
        );
    }
    for marker in SPEC_BODY_MARKERS {
        assert!(
            !spawn.contains(marker),
            "{host} SPAWN carries spec body text ({marker}): {spawn}"
        );
    }
}

/// Headings from the published spec body that the bounded SPAWN reference must never carry.
const SPEC_BODY_MARKERS: [&str; 3] = ["Task Goal", "Affected Files", "Agent Contract"];

/// Reply rule shared by both hosts. The rule names the outcome, receipt path, first
/// error, and the forbidden payloads.
const REPLY_RULE_PHRASES: [&str; 5] = [
    "Final reply: at most 15 lines with the outcome and receipt path",
    "plus the first error with file and line range on failure",
    "Do not include file contents, diffs, or passing-test output.",
    "receipt_path",
    "write_back: write the receipt at receipt_path",
];

/// Reply wording that the bounded SPAWN reference must no longer carry.
const OLD_REPLY_PHRASES: [&str; 2] = ["changed files", "test summary"];

fn assert_reply_schema_limit(host: &str, spawn: &str) {
    for phrase in REPLY_RULE_PHRASES {
        assert!(
            spawn.contains(phrase),
            "{host} reply rule missing {phrase}: {spawn}"
        );
    }
    for phrase in OLD_REPLY_PHRASES {
        assert!(
            !spawn.contains(phrase),
            "{host} reply rule still carries old wording ({phrase}): {spawn}"
        );
    }
}

#[test]
fn host_subagent_tier_block_bounded_payload_codex() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let block = render_host_spawn_block("codex");
    let spawn = host_spawn_line(&block);
    assert!(spawn.contains("collaboration.spawn_agent"), "{spawn}");
    assert!(
        spawn.contains("message: \"Bounded reference. spec_path: <published spec_path>."),
        "{spawn}"
    );
    assert_bounded_spawn_payload("codex", spawn);
}

#[test]
fn host_subagent_tier_block_bounded_payload_claude() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let block = render_host_spawn_block("claude");
    let spawn = host_spawn_line(&block);
    assert!(
        spawn.contains("subagent_type: \"general-purpose\""),
        "{spawn}"
    );
    assert!(
        spawn.contains("prompt: \"Bounded reference. spec_path: <published spec_path>."),
        "{spawn}"
    );
    assert_bounded_spawn_payload("claude", spawn);
}

#[test]
fn host_subagent_tier_block_bounded_payload_rejects_full_spec_wording_both_hosts() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let codex = render_host_spawn_block("codex");
    let claude = render_host_spawn_block("claude");
    for (host, block) in [("codex", &codex), ("claude", &claude)] {
        assert_bounded_spawn_payload(host, host_spawn_line(block));
        assert!(!block.contains("full published spec"), "{host}: {block}");
    }
    // Both hosts carry the same bounded reference text; only the host invocation differs.
    let shared = "allowed_files: <allowed files from the published spec>. receipt_path: <receipt path from the published spec>. write_back: write the receipt at receipt_path as the spec instructs. Read the whole spec file at spec_path before acting, and follow it. Final reply: at most 15 lines with the outcome and receipt path, plus the first error with file and line range on failure. Do not include file contents, diffs, or passing-test output.";
    assert!(host_spawn_line(&codex).contains(shared), "{codex}");
    assert!(host_spawn_line(&claude).contains(shared), "{claude}");
}

#[test]
fn host_subagent_tier_block_reply_rejects_old_wording_both_hosts() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    for host in ["codex", "claude"] {
        let block = render_host_spawn_block(host);
        let spawn = host_spawn_line(&block);
        assert!(
            !spawn.contains("verdict, changed files, receipt path, and test summary"),
            "{host} must not carry the old reply schema: {spawn}"
        );
        for phrase in OLD_REPLY_PHRASES {
            assert!(
                !spawn.contains(phrase),
                "{host} SPAWN still carries old reply wording ({phrase}): {spawn}"
            );
        }
    }
}

#[test]
fn host_subagent_tier_block_reply_schema_codex() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let block = render_host_spawn_block("codex");
    assert_reply_schema_limit("codex", host_spawn_line(&block));
}

#[test]
fn host_subagent_tier_block_reply_schema_claude() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let block = render_host_spawn_block("claude");
    assert_reply_schema_limit("claude", host_spawn_line(&block));
}

#[test]
fn host_subagent_tier_block_completion_rejection_and_timeout() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    for host in ["claude", "codex"] {
        let pin = format!("host: {host}\ndispatch_mode: host-subagent\nrun_id: run-1\n");
        let (_dir, tokens) = host_dispatch_fixture(Some(pin.as_bytes()));
        let block = render_host_dispatch(&tokens, &RoutingTable::default());
        for expected in ["Require final agent completion before CLOSE", "On native tool rejection or unsupported model/effort STOP without substitution or CLOSE",
            "On timeout or unfinished agent STOP and do not CLOSE", "legacy_interactive", "guarded codex_stop_v1", "'--require-codex-stop-v1'",
            "kind resume_host_subagent", "exact binding emitted by the driver after durable checkpoint publication", "Never fabricate the binding"] {
            assert!(block.contains(expected), "missing {expected}: {block}");
        }
    }
}

#[test]
fn host_subagent_tier_block_open_preserves_overrides_and_fix() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, mut tokens) = host_dispatch_fixture(Some(
        b"host: codex\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    tokens.extend(
        [
            "--fix-mode",
            "--tier",
            "deep",
            "--tier-reason",
            "owner's risk assessment",
        ]
        .map(String::from),
    );
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    let open = block
        .lines()
        .find(|line| line.starts_with("OPEN:"))
        .unwrap();
    assert!(open.contains("'--fix' '--dispatch' 'host-subagent' '--tier' 'deep' '--tier-reason' 'owner''s risk assessment'"));
    let close = block
        .lines()
        .find(|line| line.starts_with("CLOSE:"))
        .unwrap();
    assert!(close.contains("'--fix' '--close' '<attempt-id>' '--session' 'codex:<ref>'"));
    assert!(!close.contains("--tier"));
    assert!(block.contains("FIX_MODE: true"));
}

#[test]
fn host_subagent_tier_block_rejects_incomplete_overrides() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    for extra in [
        vec!["--tier"],
        vec!["--tier", "deep"],
        vec!["--tier-reason", "risk"],
        vec!["--tier", "--tier-reason", "risk"],
    ] {
        let (_dir, mut tokens) = host_dispatch_fixture(Some(
            b"host: codex\ndispatch_mode: host-subagent\nrun_id: run-1\n",
        ));
        tokens.extend(extra.into_iter().map(String::from));
        let block = render_host_dispatch(&tokens, &RoutingTable::default());
        assert!(block.contains("COMMAND: error"), "{block}");
        assert!(!block.contains("SPAWN:"));
    }
}

fn offload_block(
    target: &OffloadTarget,
    phase: &str,
    task: &str,
    prompt: &str,
    workdir: &str,
    fix: bool,
) -> DispatchBlock {
    super::build::offload_block(target, phase, task, prompt, workdir, fix).unwrap()
}

/// Parse a rendered/fixture block into a sorted `Vec<(key, value)>` of its field
/// lines (ignores the framing markers + blank lines). Field-set comparison.
fn field_set(block: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = block
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "--- GAL DISPATCH ---" && *l != "--- END DISPATCH ---")
        .filter_map(|l| {
            l.split_once(": ")
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    fields.sort();
    fields
}

fn assert_parity(rendered: &str, fixture: &str) {
    assert_eq!(
        field_set(rendered),
        field_set(fixture),
        "field-set parity mismatch\n--- rendered ---\n{rendered}\n--- fixture ---\n{fixture}"
    );
}

const DIRECT_FIXTURE: &str = include_str!("../../tests/fixtures/dispatch-script/direct-golem.txt");
const INTENT_INIT: &str = include_str!("../../tests/fixtures/dispatch-script/intent-init.txt");
const INTENT_RESEARCH: &str =
    include_str!("../../tests/fixtures/dispatch-script/intent-research.txt");
const INTENT_DEEP_RESEARCH: &str =
    include_str!("../../tests/fixtures/dispatch-script/intent-deep-research.txt");
const INTENT_PIPELINE: &str =
    include_str!("../../tests/fixtures/dispatch-script/intent-pipeline.txt");
const BOUND_IMPLEMENT: &str =
    include_str!("../../tests/fixtures/dispatch-script/bound-implement.txt");
const BOUND_TEST: &str = include_str!("../../tests/fixtures/dispatch-script/bound-test.txt");
const BOUND_AUDIT: &str = include_str!("../../tests/fixtures/dispatch-script/bound-audit.txt");
const OFFLOAD: &str = include_str!("../../tests/fixtures/dispatch-script/offload.txt");

#[test]
fn resolve_golem_accepts_prefixed_and_bare() {
    assert_eq!(
        resolve_golem("architect").as_deref(),
        Some("golem-architect")
    );
    assert_eq!(
        resolve_golem("golem-architect").as_deref(),
        Some("golem-architect")
    );
    assert_eq!(resolve_golem("releaser").as_deref(), Some("golem-releaser"));
    assert_eq!(resolve_golem("steward").as_deref(), Some("golem-steward"));
    assert_eq!(
        resolve_golem("golem-steward").as_deref(),
        Some("golem-steward")
    );
}

#[test]
fn resolve_golem_rejects_unknown() {
    assert_eq!(resolve_golem("wizard"), None);
    assert_eq!(resolve_golem("golem-wizard"), None);
    assert_eq!(resolve_golem(""), None);
}

#[test]
fn old_discuss_forms_fail_with_actionable_recovery() {
    for role in ["architect", "analyst", "designer", "releaser"] {
        let rendered = build_dispatch_block(
            "discuss",
            &[role.to_string()],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(rendered.contains("COMMAND: error"), "{rendered}");
        assert!(
            rendered.contains(&format!("Use /{role} discuss")),
            "{rendered}"
        );
        assert!(!rendered.contains("CONSULT_MODE"), "{rendered}");
    }
    for (role, recovery) in [
        ("debugger", "/gal debugger"),
        ("steward", "/gal steward"),
        ("implementer", "/gal pipeline"),
        ("tester", "/gal pipeline"),
        ("auditor", "/gal finalize"),
        ("researcher", "/gal research"),
    ] {
        let rendered = build_dispatch_block(
            "discuss",
            &[role.to_string()],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(rendered.contains("COMMAND: error"), "{rendered}");
        assert!(rendered.contains(recovery), "{rendered}");
        assert!(!rendered.contains("CONSULT_MODE"), "{rendered}");
    }
    for (role, hint) in [
        (None, "/architect discuss"),
        (Some("wizard"), "Unknown role 'wizard'"),
    ] {
        let tokens = role.into_iter().map(str::to_string).collect::<Vec<_>>();
        let rendered = build_dispatch_block(
            "discuss",
            &tokens,
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(rendered.contains("COMMAND: error"), "{rendered}");
        assert!(rendered.contains(hint), "{rendered}");
        assert!(!rendered.contains("CONSULT_MODE"), "{rendered}");
    }
}

#[test]
fn old_discuss_form_redirects_long_role_names_and_unknown_roles() {
    for (role, recovery) in [
        ("golem-architect", "/architect discuss"),
        ("golem-analyst", "/analyst discuss"),
        ("golem-designer", "/designer discuss"),
        ("golem-releaser", "/releaser discuss"),
        ("golem-wizard", "Unknown role 'wizard'"),
    ] {
        let rendered = build_dispatch_block(
            "discuss",
            &[role.to_string()],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(rendered.contains("COMMAND: error"), "{rendered}");
        assert!(rendered.contains(recovery), "{rendered}");
        assert!(!rendered.contains("CONSULT_MODE"), "{rendered}");
    }
}

#[test]
fn direct_role_discuss_tokens_are_errors_without_consult_mode() {
    for role in ["architect", "analyst", "designer", "releaser"] {
        for tokens in [
            vec!["discuss"],
            vec!["--in-context"],
            vec!["consult-script"],
            vec!["discuss", "architect"],
        ] {
            let rendered = build_dispatch_block(
                role,
                &tokens
                    .iter()
                    .map(|token| (*token).to_string())
                    .collect::<Vec<_>>(),
                &RoutingTable::default(),
                &StateContext::idle(),
                "<REPO>",
            )
            .render();
            assert!(
                !rendered.contains("CONSULT_MODE"),
                "{role} with {tokens:?} emitted CONSULT_MODE: {rendered}"
            );
            if tokens[0].eq_ignore_ascii_case("discuss") {
                assert!(rendered.contains("COMMAND: error"), "{rendered}");
                assert!(rendered.contains(&format!("/{role} discuss")), "{rendered}");
            }
        }
    }
}

#[test]
fn direct_role_discuss_intent_is_case_insensitive_error_with_recovery() {
    for role in ["architect", "analyst", "designer", "releaser"] {
        let rendered = build_dispatch_block(
            &format!("golem-{role}"),
            &["DISCUSS".to_string()],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(rendered.contains("COMMAND: error"), "{rendered}");
        assert!(rendered.contains(&format!("/{role} discuss")), "{rendered}");
        assert!(!rendered.contains("CONSULT_MODE"), "{rendered}");
    }
}

#[test]
fn consult_script_emits_in_context_for_four_supported_roles() {
    for role in ["analyst", "architect", "designer", "releaser"] {
        let rendered = build_dispatch_block(
            "consult-script",
            &[role.to_string()],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(rendered.contains("MODE: direct"), "{rendered}");
        assert!(rendered.contains("CONSULT_MODE: in-context"), "{rendered}");
        assert!(
            rendered.contains(&format!("ROLE: golem-{role}")),
            "{rendered}"
        );
    }
}

#[test]
fn consult_script_rejects_other_or_missing_roles() {
    for role in [
        "debugger",
        "steward",
        "implementer",
        "tester",
        "auditor",
        "researcher",
        "unknown",
        "",
    ] {
        let rendered = build_dispatch_block(
            "consult-script",
            &[role.to_string()],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(rendered.contains("COMMAND: error"), "{role}: {rendered}");
        assert!(!rendered.contains("CONSULT_MODE"), "{role}: {rendered}");
    }
}

#[test]
fn mode_rules_match_shell() {
    // directly callable roles → direct regardless of incidental flags
    assert_eq!(golem_mode("golem-debugger", false, false), "direct");
    assert_eq!(golem_mode("golem-debugger", true, false), "direct");
    assert_eq!(golem_mode("golem-architect", true, false), "direct");
    assert_eq!(golem_mode("golem-analyst", false, false), "direct");
    assert_eq!(golem_mode("golem-designer", false, false), "direct");
    assert_eq!(golem_mode("golem-releaser", false, false), "direct");
    assert_eq!(golem_mode("golem-steward", true, false), "direct");
    // pipeline golem + pipeline context → bound
    assert_eq!(golem_mode("golem-implementer", true, false), "bound");
    assert_eq!(golem_mode("golem-tester", true, false), "bound");
    assert_eq!(golem_mode("golem-auditor", true, false), "bound");
    // orchestrated-only golem WITHOUT orchestration context → orchestrated-only
    assert_eq!(
        golem_mode("golem-implementer", false, false),
        "orchestrated-only"
    );
    assert_eq!(
        golem_mode("golem-tester", false, false),
        "orchestrated-only"
    );
    assert_eq!(
        golem_mode("golem-auditor", false, false),
        "orchestrated-only"
    );
    assert_eq!(
        golem_mode("golem-researcher", false, false),
        "orchestrated-only"
    );
    // finalize-branch-audit context authorizes auditor
    assert_eq!(golem_mode("golem-auditor", false, true), "bound");
    // ...but finalize-branch-audit must NOT let other execution roles bypass the gate
    // (regression: `/gal implementer --finalize-branch-audit` was reaching "bound").
    assert_eq!(
        golem_mode("golem-implementer", false, true),
        "orchestrated-only"
    );
    assert_eq!(golem_mode("golem-tester", false, true), "orchestrated-only");
    assert_eq!(
        golem_mode("golem-researcher", false, true),
        "orchestrated-only"
    );
}

#[test]
fn orchestrated_only_gate_produces_error_block() {
    for role in &["implementer", "tester", "auditor", "researcher"] {
        let rendered = build_dispatch_block(
            role,
            &[],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(
            rendered.contains("COMMAND: error"),
            "bare /{role} without orchestration context must produce error block; got: {rendered}"
        );
        assert!(
            rendered.contains("orchestrated-only"),
            "error message must mention orchestrated-only for /{role}; got: {rendered}"
        );
    }
}

#[test]
fn research_subcommand_path_does_not_hit_orchestrated_only_gate() {
    // research/deep-research are intent_base subcommands, never golem_mode → no reject.
    for intent in &["research", "deep-research"] {
        let rendered = build_dispatch_block(
            intent,
            &[],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(
            !rendered.contains("COMMAND: error"),
            "{intent} subcommand must not hit orchestrated-only gate; got: {rendered}"
        );
    }
    // Bare golem-researcher without orchestration context → still rejects.
    let rendered = build_dispatch_block(
        "researcher",
        &[],
        &RoutingTable::default(),
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(
        rendered.contains("COMMAND: error"),
        "bare researcher without orchestration context must reject; got: {rendered}"
    );
}

#[test]
fn finalize_branch_audit_emits_loud_non_dispatch_error_block() {
    let state_md = "## Active Plans\n\n| Plan | Workflow State | File |\n| --- | --- | --- |\n| foo | IMPLEMENT | `.dev/plans/foo.prompt.md` |\n\n## Blockers\n";
    let state = StateContext {
        workflow_state: Some("IMPLEMENT".to_string()),
        active_plan_path: active_plan_path_from_state(state_md),
    };
    let tokens = vec!["--finalize-branch-audit".to_string()];
    let rendered = build_dispatch_block(
        "auditor",
        &tokens,
        &RoutingTable::default(),
        &state,
        "<REPO>",
    )
    .render();
    assert!(
        rendered.contains("COMMAND: error"),
        "finalize branch audit emits loud non-dispatch error block; got: {rendered}"
    );
    assert!(
        !rendered.contains("DEGRADED_SAME_RUNTIME"),
        "error ACTION must not mention DEGRADED_SAME_RUNTIME; got: {rendered}"
    );
    assert!(
        rendered.contains("--phase finalize-review")
            && rendered.contains("host-subagent pin or the AUDITOR route"),
        "error ACTION must name the dispatched review and its two routes; got: {rendered}"
    );
    assert!(
        !rendered.contains("in the same runtime, marks"),
        "error ACTION must not claim finalize always reviews in the same runtime; got: {rendered}"
    );
    assert!(
        !rendered.contains("PIPELINE_PHASE"),
        "finalize branch audit must not emit PIPELINE_PHASE; got: {rendered}"
    );
    assert!(
        !rendered.contains("ACTIVE_EXECUTION_PROMPT"),
        "finalize branch audit must not leak ACTIVE_EXECUTION_PROMPT; got: {rendered}"
    );
    assert!(
        !rendered.contains("OFFLOAD"),
        "finalize branch audit must not emit OFFLOAD; got: {rendered}"
    );
}

#[test]
fn finalize_branch_audit_with_explicit_prompt_token_emits_loud_non_dispatch_error_block() {
    let state_md = "## Active Plans\n\n| Plan | Workflow State | File |\n| --- | --- | --- |\n| foo | IMPLEMENT | `.dev/plans/foo.prompt.md` |\n\n## Blockers\n";
    let state = StateContext {
        workflow_state: Some("IMPLEMENT".to_string()),
        active_plan_path: active_plan_path_from_state(state_md),
    };
    let tokens = vec![
        "--finalize-branch-audit".to_string(),
        "#file:.dev/plans/bar.prompt.md".to_string(),
    ];
    let rendered = build_dispatch_block(
        "golem-auditor",
        &tokens,
        &RoutingTable::default(),
        &state,
        "<REPO>",
    )
    .render();
    assert!(
        rendered.contains("COMMAND: error"),
        "finalize branch audit emits loud non-dispatch error block; got: {rendered}"
    );
    assert!(
        !rendered.contains("DEGRADED_SAME_RUNTIME"),
        "error ACTION must not mention DEGRADED_SAME_RUNTIME; got: {rendered}"
    );
    assert!(
        rendered.contains("--phase finalize-review")
            && rendered.contains("host-subagent pin or the AUDITOR route"),
        "error ACTION must name the dispatched review and its two routes; got: {rendered}"
    );
    assert!(
        !rendered.contains("in the same runtime, marks"),
        "error ACTION must not claim finalize always reviews in the same runtime; got: {rendered}"
    );
    assert!(
        !rendered.contains("PIPELINE_PHASE"),
        "finalize branch audit must not emit PIPELINE_PHASE; got: {rendered}"
    );
    assert!(
        !rendered.contains("ACTIVE_EXECUTION_PROMPT"),
        "finalize branch audit must not leak ACTIVE_EXECUTION_PROMPT; got: {rendered}"
    );
    assert!(
        !rendered.contains("OFFLOAD"),
        "finalize branch audit must not emit OFFLOAD; got: {rendered}"
    );
}

/// Representative direct-role golden: field-set parity fixes the direct block protocol
/// shape (replaces the retired `consult-golem.txt` / `utility-golem.txt` class-shape
/// fixtures — same protocol shape, one canonical fixture).
#[test]
fn direct_block_matches_fixture() {
    let golem = "golem-architect";
    let mode = golem_mode(golem, false, false);
    assert_eq!(mode, "direct");
    assert_parity(&golem_block(golem, mode, &[]).render(), DIRECT_FIXTURE);
}

/// Table-driven role-field parity: all six directly callable roles emit `MODE: direct`,
/// the correct `ROLE`, and a bare call never carries `CONSULT_MODE`.
#[test]
fn direct_roles_have_mode_direct_and_no_consult_mode() {
    for role in &[
        "architect",
        "analyst",
        "designer",
        "releaser",
        "debugger",
        "steward",
    ] {
        let rendered = build_dispatch_block(
            role,
            &[],
            &RoutingTable::default(),
            &StateContext::idle(),
            "<REPO>",
        )
        .render();
        assert!(
            rendered.contains("MODE: direct"),
            "bare /gal {role} must emit MODE: direct; got: {rendered}"
        );
        assert!(
            rendered.contains(&format!("ROLE: golem-{role}")),
            "bare /gal {role} must emit ROLE: golem-{role}; got: {rendered}"
        );
        assert!(
            !rendered.contains("CONSULT_MODE"),
            "bare /gal {role} must not emit CONSULT_MODE; got: {rendered}"
        );
        assert!(
            !rendered.contains("MODE: consult") && !rendered.contains("MODE: utility"),
            "bare /gal {role} must not emit a retired mode value; got: {rendered}"
        );
    }
}

#[test]
fn planning_direct_roles_expose_routing_scope_without_changing_dispatch() {
    let configured = routing_with("ARCHITECT", "claude", "claude-sonnet");
    for role in &["architect", "analyst", "designer", "releaser"] {
        let rendered =
            build_dispatch_block(role, &[], &configured, &StateContext::idle(), "<REPO>").render();
        let fields = field_set(&rendered);
        assert_eq!(
            fields.len(),
            6,
            "expected original four plus two scope fields: {rendered}"
        );
        assert!(fields.contains(&("ROLE".to_string(), format!("golem-{role}"))));
        assert!(fields.contains(&("MODE".to_string(), "direct".to_string())));
        assert!(fields.contains(&(
            "ACTION".to_string(),
            format!("Invoke golem-{role} — awaiting user instruction.")
        )));
        assert!(fields.contains(&("ON_COMPLETE".to_string(), REPORT_TO_USER.to_string())));
        assert!(fields.contains(&(
            "ROUTING_SCOPE".to_string(),
            "codex-native-projection-only".to_string()
        )));
        assert!(fields.iter().any(|(key, value)| key == "ROUTING_NOTE"
            && value.contains("Planning configuration feeds Codex native-agent projection only")
            && value.contains("No executor is launched")
            && value.contains("The host decides the actual model")));
        assert!(!rendered.contains("OFFLOAD"));
    }
}

#[test]
fn routing_scope_is_absent_from_other_dispatch_blocks() {
    let empty = RoutingTable::default();
    let other_direct =
        build_dispatch_block("debugger", &[], &empty, &StateContext::idle(), "<REPO>").render();
    assert!(!other_direct.contains("ROUTING_SCOPE"));
    assert!(!other_direct.contains("ROUTING_NOTE"));

    let discuss = build_dispatch_block(
        "consult-script",
        &["architect".to_string()],
        &empty,
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(discuss.contains("CONSULT_MODE: in-context"));
    assert!(!discuss.contains("ROUTING_SCOPE"));
    assert!(!discuss.contains("ROUTING_NOTE"));

    let bound = build_dispatch_block(
        "implementer",
        &[
            "--pipeline-phase".to_string(),
            "implement".to_string(),
            "--task-scope".to_string(),
            format!("{}-{:02}", "T", 1),
        ],
        &empty,
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(bound.contains("MODE: bound"));
    assert!(!bound.contains("ROUTING_SCOPE"));
    assert!(!bound.contains("ROUTING_NOTE"));

    let parse_error = build_dispatch_block(
        "architect",
        &["--pipeline-phase".to_string()],
        &empty,
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(parse_error.contains("COMMAND: error"));
    assert!(!parse_error.contains("ROUTING_SCOPE"));
    assert!(!parse_error.contains("ROUTING_NOTE"));
}

#[test]
fn intent_blocks_match_fixtures() {
    for (intent, fixture) in [
        ("init", INTENT_INIT),
        ("research", INTENT_RESEARCH),
        ("deep-research", INTENT_DEEP_RESEARCH),
    ] {
        let block = intent_block(intent).unwrap();
        assert_parity(&block.render(), fixture);
    }
}

/// The pipeline intent keeps its entry fields and replaces the unconditional
/// "ready to finalize, then run the second command" ending with the automatic
/// finalize or an exact stop.
#[test]
fn pipeline_intent_ends_in_landing_evidence_or_exact_stop() {
    let rendered = intent_block("pipeline").unwrap().render();
    let without_completion = |block: &str| -> Vec<(String, String)> {
        field_set(block)
            .into_iter()
            .filter(|(key, _)| key != "ON_COMPLETE")
            .collect()
    };
    assert_eq!(
        without_completion(&rendered),
        without_completion(INTENT_PIPELINE),
        "entry preflight, routing, and quoting fields must stay unchanged\n{rendered}"
    );
    let (_, on_complete) = intent_base("pipeline").unwrap();
    assert!(!on_complete.contains("READY TO FINALIZE"), "{on_complete}");
    for needle in [
        "runs /gal finalize itself",
        "finalize evidence",
        "Owner Acceptance",
        "required gate",
        "next human step",
        "explicit entry or recovery",
    ] {
        assert!(
            on_complete.contains(needle),
            "missing {needle}: {on_complete}"
        );
    }
}

#[test]
fn research_intent_emits_three_worker_actions() {
    let rendered = intent_block("research").unwrap().render();
    assert!(
        rendered.contains("WORKER_0")
            && rendered.contains("WORKER_1")
            && rendered.contains("WORKER_2"),
        "research intent emits three worker actions"
    );
}

/// Same requirement for deep-research (same locked seam, other fixture).
#[test]
fn deep_research_intent_emits_three_worker_actions() {
    let rendered = intent_block("deep-research").unwrap().render();
    assert!(
        rendered.contains("WORKER_0")
            && rendered.contains("WORKER_1")
            && rendered.contains("WORKER_2"),
        "deep-research intent emits three worker actions"
    );
}

#[test]
fn research_intents_do_not_self_activate_in_current_session() {
    for intent in &["research", "deep-research"] {
        let (action, _) = intent_base(intent).unwrap();
        assert!(
            !action.contains("Activate the /gal"),
            "{intent} ACTION must not instruct the current session to research itself; got: {action}"
        );
    }
}

#[test]
fn intent_base_rejects_non_intents() {
    assert!(intent_base("golem-architect").is_none());
    assert!(intent_base("frobnicate").is_none());
    assert!(intent_block("frobnicate").is_none());
}

#[test]
fn bullet_list_active_plans_yields_no_active_plan() {
    // The current repo form — `Get-ActivePlanPath` requires a header table, so a
    // bullet list resolves to idle (this is why the bound fixtures show IDLE).
    let state = "## Active Plans\n\n- .dev/plans/foo.prompt.md\n- .dev/plans/bar.prompt.md\n\n## Session Continuity\n";
    assert_eq!(active_plan_path_from_state(state), None);
}

#[test]
fn header_table_active_plans_resolves_plan_cell() {
    let state = "## Active Plans\n\n| Plan | Workflow State | File |\n| --- | --- | --- |\n| foo | IMPLEMENT | `.dev/plans/foo.prompt.md` |\n\n## Blockers\n";
    assert_eq!(
        active_plan_path_from_state(state).as_deref(),
        Some(".dev/plans/foo.prompt.md")
    );
}

#[test]
fn active_plan_path_from_state_accepts_suffixed_source_plans() {
    for path in [".dev/plans/foo.en.md", ".dev/plans/foo.equiv.md"] {
        let state = format!("## Active Plans\n\n| Plan | Workflow State | File |\n| --- | --- | --- |\n| foo | IMPLEMENT | `{path}` |\n\n## Blockers\n");
        assert_eq!(active_plan_path_from_state(&state).as_deref(), Some(path));
    }
}

#[test]
fn active_plans_section_boundary_is_respected() {
    // A table in a later section must not be read as active plans.
    let state = "## Active Plans\n\n- bullet\n\n## Other\n\n| Plan | Workflow State |\n| --- | --- |\n| x.md | IMPLEMENT |\n";
    assert_eq!(active_plan_path_from_state(state), None);
}

fn assert_bound_parity(golem: &str, phase: &str, task: &str, fixture: &str) {
    let block = bound_golem_block(
        golem,
        phase,
        task,
        false,
        true,
        &StateContext::idle(),
        "<REPO>",
    );
    assert_parity(&block.render(), fixture);
}

#[test]
fn bound_test_audit_match_fixtures() {
    assert_bound_parity("golem-implementer", "implement", "T-NN", BOUND_IMPLEMENT);
    // delta context mode: no WORKFLOW_STATE / files list.
    assert_bound_parity("golem-tester", "test", "T-NN", BOUND_TEST);
    assert_bound_parity("golem-auditor", "audit", "T-NN", BOUND_AUDIT);
}

#[test]
fn fix_mode_adds_field() {
    let b = bound_golem_block(
        "golem-implementer",
        "implement",
        "T-NN",
        true,
        true,
        &StateContext::idle(),
        "<REPO>",
    );
    assert!(b.render().contains("FIX_MODE: true"));
}

use dispatch::routing::{RouteEntry, RoutingTable};

fn routing_with(role: &str, executor: &str, model: &str) -> RoutingTable {
    let mut t = RoutingTable::default();
    t.entries.insert(
        role.to_string(),
        RouteEntry {
            executor: executor.to_string(),
            model: model.to_string(),
            ssh_target: None,
            remote_workdir: None,
            effort: None,
            timeout_secs: None,
        },
    );
    t
}

#[test]
fn resolve_offload_target_uses_phase_role_and_routing() {
    let routing = routing_with("CODER", "claude", "claude-haiku-4-5");
    let t = resolve_offload_target("implement", &routing).unwrap();
    assert_eq!(t.role, "CODER");
    assert_eq!(t.executor, "claude");
    assert_eq!(t.model, "claude-haiku-4-5");

    // test phase → TESTER role, which is not routed → None (regular dispatch)
    assert!(resolve_offload_target("test", &routing).is_none());
    // invalid phase → None
    assert!(resolve_offload_target("review", &routing).is_none());
    // empty routing → None
    assert!(resolve_offload_target("implement", &RoutingTable::default()).is_none());
}

#[test]
fn offload_block_matches_fixture() {
    let target = OffloadTarget {
        role: "CODER".to_string(),
        executor: "claude".to_string(),
        model: "claude-haiku-4-5".to_string(),
        effort: Some("medium".to_string()),
    };
    let dispatch_target = "<REPO>/.dev/plans/x.prompt.md";
    let block = offload_block(
        &target,
        "implement",
        "T-NN",
        dispatch_target,
        "<REPO>",
        false,
    );
    assert_parity(&block.render(), OFFLOAD);
}

#[test]
fn offload_action_contract_rejects_invalid_inputs_and_quotes_paths() {
    let target = OffloadTarget {
        role: "CODER".into(),
        executor: "codex".into(),
        model: "m".into(),
        effort: None,
    };
    let valid = super::build::offload_block(
        &target,
        "implement",
        "T-NN",
        "folder with space/prompt.md",
        "C:/work dir",
        false,
    )
    .unwrap();
    let action = valid.render();
    assert!(action.contains("& 'gal.exe'"));
    assert!(action.contains("'folder with space/prompt.md'"));
    assert!(action.contains("'C:/work dir'"));
    assert!(action.contains("--phase' 'implement'"));
    assert!(action.contains("--task' 'T-NN'"));
    assert!(action.contains("--receipt' '.dev/pipeline/"));
    assert!(
        super::build::offload_block(&target, "bad", "T-NN", "prompt.md", "work", false).is_err()
    );
    assert!(super::build::offload_block(
        &target,
        "implement",
        "../bad",
        "prompt.md",
        "work",
        false
    )
    .is_err());
    assert!(super::build::offload_block(&target, "implement", "T-NN", "", "work", false).is_err());
    assert!(
        super::build::offload_block(&target, "implement", "T-NN", "prompt.md", "", false).is_err()
    );
    assert!(
        super::build::offload_block(&target, "implement", "T-NN", "prompt.txt", "work", false)
            .is_err()
    );
    assert!(super::build::offload_block(
        &target,
        "implement",
        "T-NN",
        "prompt.md",
        "work\r\n--bad",
        false
    )
    .is_err());
    assert!(super::build::offload_block(
        &target,
        "implement\n--bad",
        "T-NN",
        "prompt.md",
        "work",
        false
    )
    .is_err());
}

#[test]
fn fix_offload_action_carries_alias_proof_fix_flag() {
    let target = OffloadTarget {
        role: "CODER".to_string(),
        executor: "codex".to_string(),
        model: "gpt-test".to_string(),
        effort: None,
    };
    let rendered = offload_block(
        &target,
        "implement",
        "T-NN",
        ".dev/plans/x.prompt.md",
        "C:/repo",
        true,
    )
    .render();
    assert!(rendered.contains("Run: & 'gal.exe' 'pipeline' '.dev/plans/x.prompt.md'"));
    assert!(rendered.contains("'--workdir' 'C:/repo' '--receipt'"));
    assert!(rendered.contains("'--fix'."));
}

#[cfg(windows)]
#[test]
fn executable_action_runs_quoted_command_through_powershell() {
    let action = ExecutableAction {
        executable: "cmd.exe".to_string(),
        args: vec![
            "/c".to_string(),
            "echo".to_string(),
            "quoted value".to_string(),
        ],
    };
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &action.render(),
        ])
        .output()
        .expect("PowerShell must start for the Windows invocation contract test");
    assert!(
        output.status.success(),
        "PowerShell invocation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("quoted value"));
}

#[test]
fn executable_action_escapes_single_quotes() {
    let action = ExecutableAction {
        executable: "path with space/tool.exe".to_string(),
        args: vec!["value's quoted".to_string()],
    };
    assert_eq!(
        action.render(),
        "& 'path with space/tool.exe' 'value''s quoted'"
    );
}

#[test]
fn offload_block_defaults_missing_effort() {
    let target = OffloadTarget {
        role: "CODER".to_string(),
        executor: "claude".to_string(),
        model: "claude-haiku-4-5".to_string(),
        effort: None,
    };
    let r = offload_block(&target, "implement", "T-NN", "spec.md", "<REPO>", false).render();
    assert!(
        r.contains("EFFORT: (default)"),
        "missing effort must render as (default):\n{r}"
    );
}

#[test]
fn offload_block_effort_survives_crlf() {
    let target = OffloadTarget {
        role: "CODER".to_string(),
        executor: "claude".to_string(),
        model: "claude-haiku-4-5".to_string(),
        effort: Some("hi\r\nEFFORT: forged".to_string()),
    };
    let r = offload_block(&target, "implement", "T-NN", "spec.md", "<REPO>", false).render();
    let effort_lines: Vec<&str> = r.lines().filter(|l| l.starts_with("EFFORT:")).collect();
    assert_eq!(
        effort_lines.len(),
        1,
        "CR/LF in effort must not forge a second EFFORT field:\n{r}"
    );
    let report_lines: Vec<&str> = r
        .lines()
        .filter(|l| l.starts_with("REPORT_LINE:"))
        .collect();
    assert_eq!(
        report_lines.len(),
        1,
        "CR/LF in effort must not forge a second REPORT_LINE field:\n{r}"
    );
}

/// Exact REPORT_LINE for each supported form — implement/CODER,
/// implement (fix)/CODER, test/TESTER, and audit/AUDITOR.
#[test]
fn report_line_matches_exact_form_per_phase() {
    let target = OffloadTarget {
        role: "CODER".to_string(),
        executor: "claude".to_string(),
        model: "claude-haiku-4-5".to_string(),
        effort: Some("medium".to_string()),
    };
    let r = offload_block(&target, "implement", "T-NN", "spec.md", "<REPO>", false).render();
    assert!(
        r.contains(
            "REPORT_LINE: Dispatched: implement T-NN - CODER as claude, model claude-haiku-4-5, effort medium"
        ),
        "implement REPORT_LINE mismatch:\n{r}"
    );

    let fix = offload_block(&target, "implement", "T-NN", "spec.md", "<REPO>", true).render();
    assert!(
        fix.contains(
            "REPORT_LINE: Dispatched: implement (fix) T-NN - CODER as claude, model claude-haiku-4-5, effort medium"
        ),
        "implement (fix) REPORT_LINE mismatch:\n{fix}"
    );

    let tester = OffloadTarget {
        role: "TESTER".to_string(),
        executor: "copilot".to_string(),
        model: "gpt-5.4".to_string(),
        effort: None,
    };
    let test_r = offload_block(&tester, "test", "T-NN", "spec.md", "<REPO>", false).render();
    assert!(
        test_r.contains(
            "REPORT_LINE: Dispatched: test T-NN - TESTER as copilot, model gpt-5.4, effort (default)"
        ),
        "test REPORT_LINE mismatch:\n{test_r}"
    );

    let auditor = OffloadTarget {
        role: "AUDITOR".to_string(),
        executor: "codex".to_string(),
        model: "gpt-5.4".to_string(),
        effort: Some("high".to_string()),
    };
    let audit_r = offload_block(&auditor, "audit", "T-NN", "spec.md", "<REPO>", false).render();
    assert!(
        audit_r.contains(
            "REPORT_LINE: Dispatched: audit T-NN - AUDITOR as codex, model gpt-5.4, effort high"
        ),
        "audit REPORT_LINE mismatch:\n{audit_r}"
    );
}

#[test]
fn offload_rejects_crlf_task_scope() {
    let target = OffloadTarget {
        role: "CODER".to_string(),
        executor: "claude\r\nEFFORT: forged".to_string(),
        model: "claude-haiku-4-5".to_string(),
        effort: Some("medium".to_string()),
    };
    let invalid = super::build::offload_block(
        &target,
        "implement",
        "T-NN\r\nREPORT_LINE: forged",
        "spec.md",
        "<REPO>",
        false,
    );
    assert!(invalid.is_err());
}

#[test]
fn offload_block_uses_dispatch_target_for_action_and_task_spec() {
    // the dispatch_target (the plan/prompt path) drives both the ACTION
    // `gal.exe pipeline '<target>'` and the `TASK_SPEC:` line. No generated-spec path.
    let target = OffloadTarget {
        role: "CODER".to_string(),
        executor: "copilot".to_string(),
        model: "gpt-5.4".to_string(),
        effort: None,
    };
    let r = offload_block(
        &target,
        "implement",
        "T-NN",
        ".dev/plans/x.prompt.md",
        "<REPO>",
        false,
    )
    .render();
    assert!(
        r.contains("& 'gal.exe' 'pipeline' '.dev/plans/x.prompt.md'"),
        "dispatch_target must drive the pipeline target:\n{r}"
    );
    assert!(
        r.contains("TASK_SPEC: .dev/plans/x.prompt.md"),
        "TASK_SPEC uses dispatch_target:\n{r}"
    );
    assert!(
        !r.contains(".dev/generated/task-specs/"),
        "no generated-spec path:\n{r}"
    );
}

#[test]
fn router_offloads_with_plan_token_errors_without() {
    // Router behavior: a routed executor + an explicit plan token → OFFLOAD on
    // that path; the same dispatch with no resolvable plan token → error_block, never
    // a phantom OFFLOAD pointing at an unmaterialized spec.
    let routing = routing_with("CODER", "copilot", "gpt-5.4");
    let with_token = vec![
        "--pipeline-phase".to_string(),
        "implement".to_string(),
        "--task-scope".to_string(),
        "T-NN".to_string(),
        "#file:.dev/plans/x.prompt.md".to_string(),
    ];
    let offloaded = build_dispatch_block(
        "golem-implementer",
        &with_token,
        &routing,
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(
        offloaded.contains("COMMAND: offload"),
        "plan token → OFFLOAD:\n{offloaded}"
    );
    assert!(
        offloaded.contains("& 'gal.exe' 'pipeline' '.dev/plans/x.prompt.md'"),
        "OFFLOAD dispatches the explicit plan path:\n{offloaded}"
    );

    let no_token = vec![
        "--pipeline-phase".to_string(),
        "implement".to_string(),
        "--task-scope".to_string(),
        "T-NN".to_string(),
    ];
    let errored = build_dispatch_block(
        "golem-implementer",
        &no_token,
        &routing,
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(
        errored.contains("COMMAND: error"),
        "no plan token → error, not phantom OFFLOAD:\n{errored}"
    );
    assert!(
        !errored.contains(".dev/generated/task-specs/"),
        "no phantom spec path:\n{errored}"
    );
}

#[test]
fn pipeline_phase_verify_is_rejected() {
    // verify is orchestrator-owned and always in-process — never a dispatch phase.
    // Accepting it would emit an OFFLOAD whose downstream `gal pipeline --phase verify`
    // is guaranteed to fail, so it must be rejected at parse time.
    let tokens = vec![
        "--pipeline-phase".to_string(),
        "verify".to_string(),
        "--task-scope".to_string(),
        "T-NN".to_string(),
    ];
    let ctx = parse_pipeline_context(&tokens);
    let err = ctx.error.expect("verify phase must be rejected");
    assert!(
        err.contains("verify") && err.contains("in-process"),
        "verify rejection must explain it is orchestrator-owned/in-process: {err}"
    );
    assert!(
        !err.contains("implement, test, audit, verify"),
        "the valid-phase list must no longer advertise verify: {err}"
    );
}

#[test]
fn valid_phases_do_not_include_verify() {
    for phase in ["implement", "test", "audit"] {
        let ctx = parse_pipeline_context(&[
            "--pipeline-phase".to_string(),
            phase.to_string(),
            "--task-scope".to_string(),
            "T-NN".to_string(),
        ]);
        assert!(ctx.error.is_none(), "{phase} must remain a valid phase");
    }
}

#[test]
fn missing_prompt_token_error_mentions_powershell_quoting() {
    // The missing/stripped-prompt-token error must teach the PowerShell pitfall so a
    // Codex user reads why the token vanished instead of degrading to in-chat role-play.
    let routing = routing_with("CODER", "copilot", "gpt-5.4");
    let no_token = vec![
        "--pipeline-phase".to_string(),
        "implement".to_string(),
        "--task-scope".to_string(),
        "T-NN".to_string(),
    ];
    let errored = build_dispatch_block(
        "golem-implementer",
        &no_token,
        &routing,
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(errored.contains("COMMAND: error"), "must error:\n{errored}");
    assert!(
        errored.contains("'#file:<prompt>'") && errored.contains("PowerShell"),
        "missing-prompt error must give the PowerShell-quoted form:\n{errored}"
    );
}

#[test]
fn parse_pipeline_context_captures_explicit_plan_path() {
    let tokens = vec![
        "--pipeline-phase".to_string(),
        "implement".to_string(),
        "--task-scope".to_string(),
        "T-NN".to_string(),
        "#file:.dev/plans/x.prompt.md".to_string(),
    ];
    let ctx = parse_pipeline_context(&tokens);
    assert_eq!(ctx.plan_path.as_deref(), Some(".dev/plans/x.prompt.md"));
    // A bare *.md token is also captured (prefix optional).
    let bare = parse_pipeline_context(&[".dev/plans/foo.md".to_string()]);
    assert_eq!(bare.plan_path.as_deref(), Some(".dev/plans/foo.md"));
}

#[test]
fn parse_pipeline_context_captures_suffixed_source_plans() {
    let en = parse_pipeline_context(&[".dev/plans/foo.en.md".to_string()]);
    assert_eq!(en.plan_path.as_deref(), Some(".dev/plans/foo.en.md"));
    let equiv = parse_pipeline_context(&["#file:.dev/plans/foo.equiv.md".to_string()]);
    assert_eq!(equiv.plan_path.as_deref(), Some(".dev/plans/foo.equiv.md"));
}

#[test]
fn offload_targets_self_contained_gal_pipeline_not_gal_dispatch() {
    let target = OffloadTarget {
        role: "CODER".into(),
        executor: "claude".into(),
        model: String::new(),
        effort: None,
    };
    let r = offload_block(&target, "implement", "T-NN", "spec.md", "<REPO>", false).render();
    assert!(r.contains("& 'gal.exe' 'pipeline' 'spec.md'"));
    assert!(r.contains("--receipt"));
    assert!(
        !r.contains("gal-dispatch"),
        "must not reference the retired gal-dispatch bin"
    );
    assert!(
        r.contains("MODEL: (default)"),
        "empty model renders as (default)"
    );
}

#[test]
fn build_offloads_on_routing_regardless_of_idle_state() {
    // Regression guard for the OFFLOAD emit-gate. The bug: a bullet-list
    // `.dev/state.md` resolves to idle
    // (active_plan_path None); the old gate required active_plan_path Some, so OFFLOAD
    // never fired and every phase degraded to in-process role-play. Now OFFLOAD fires
    // on a routed executor for the phase role alone, independent of state.md format.
    let routing = routing_with("CODER", "copilot", "gpt-5.4");
    // the OFFLOAD requirement is an explicit plan token (not state.md). With the
    // token present, state being idle (bullet-list) must not block OFFLOAD.
    let tokens = vec![
        "--pipeline-phase".to_string(),
        "implement".to_string(),
        "--task-scope".to_string(),
        "T-NN".to_string(),
        "#file:.dev/plans/x.prompt.md".to_string(),
    ];
    let offloaded = build_dispatch_block(
        "golem-implementer",
        &tokens,
        &routing,
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(
        offloaded.contains("COMMAND: offload"),
        "routed phase + plan token must OFFLOAD even when state is idle:\n{offloaded}"
    );
    assert!(offloaded.contains("EXECUTOR: copilot"));

    // No routed executor for the phase role → bound (in-process) block, not OFFLOAD.
    let bound = build_dispatch_block(
        "golem-implementer",
        &tokens,
        &RoutingTable::default(),
        &StateContext::idle(),
        "<REPO>",
    )
    .render();
    assert!(
        bound.contains("MODE: bound"),
        "empty routing → bound:\n{bound}"
    );
    assert!(!bound.contains("COMMAND: offload"));
}

#[test]
fn render_is_deterministic_and_sorted() {
    let mut b = DispatchBlock::new();
    b.push("ZED", "z").push("ALPHA", "a").push("MID", "m");
    let r = b.render();
    let lines: Vec<&str> = r.lines().collect();
    assert_eq!(lines[0], "--- GAL DISPATCH ---");
    assert_eq!(lines[1], "ALPHA: a");
    assert_eq!(lines[2], "MID: m");
    assert_eq!(lines[3], "ZED: z");
    assert_eq!(lines[4], "--- END DISPATCH ---");
}

#[test]
fn empty_values_are_dropped() {
    let mut b = DispatchBlock::new();
    b.push("KEEP", "x").push("DROP", "");
    assert!(b.render().contains("KEEP: x"));
    assert!(!b.render().contains("DROP"));
}

const THIN_HOST_PIN: &[u8] =
    b"host: claude\ndispatch_mode: host-subagent\nrun_id: run-1\nhost_mode: thin\n";

#[test]
fn host_subagent_block_thin_implement_carries_self_check_loop() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(THIN_HOST_PIN));
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    let spawn = host_spawn_line(&block);
    for expected in [
        "cargo check -p <crate> --message-format=short",
        "gal test-run --mode affected --base <Task Base Commit> --head HEAD",
        "for at most three rounds",
        "Make no commit, no push, and no edit to the execution prompt.",
    ] {
        assert!(spawn.contains(expected), "missing {expected}: {spawn}");
    }
    let strict = render_host_spawn_block("claude");
    assert!(!host_spawn_line(&strict).contains("test-run"), "{strict}");
}

#[test]
fn host_subagent_block_thin_test_skips_spawn_on_gal_receipt() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, mut tokens) = host_dispatch_fixture(Some(THIN_HOST_PIN));
    tokens[1] = "test".into();
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    let action = block
        .lines()
        .find(|line| line.starts_with("ACTION: "))
        .unwrap_or_else(|| panic!("ACTION field missing: {block}"));
    assert!(
        action.ends_with("When OPEN prints `TEST_RECEIPT: gal-test-entry`, skip SPAWN and CLOSE."),
        "{action}"
    );
    assert!(!host_spawn_line(&block).contains("test-run"), "{block}");
}

#[test]
fn host_subagent_block_thin_guard_requires_a_valid_pin() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    // A failed receipt keeps host_mode but loses its dispatch_mode, so it is not a valid pin.
    use super::build::host_subagent_block;
    let (_dir, tokens) =
        host_dispatch_fixture(Some(b"host: claude\nrun_id: run-1\nhost_mode: thin\n"));
    let prompt = tokens[4].trim_start_matches("#file:");
    let block = host_subagent_block(
        "golem-implementer",
        "implement",
        &tokens[3],
        prompt,
        ".",
        "claude",
        false,
        None,
        None,
        None,
    )
    .unwrap()
    .render();
    assert!(!block.contains("test-run"), "{block}");
}

#[test]
fn host_subagent_block_opencode_spawn() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: opencode\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    let spawn = host_spawn_line(&block);
    for expected in [
        "task tool",
        "subagent_type: \"general\"",
        "sessionID",
        "opencode:<ref>",
    ] {
        assert!(spawn.contains(expected), "missing {expected}: {spawn}");
    }
    assert!(!spawn.contains("general-purpose"), "{spawn}");
    assert!(!spawn.contains("Agent tool"), "{spawn}");
    assert!(
        block.contains("'--close' '<attempt-id>' '--session' 'opencode:<ref>'"),
        "{block}"
    );
    assert_bounded_spawn_payload("opencode", spawn);
}

#[test]
fn host_subagent_block_copilot_spawn() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: copilot\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    let spawn = host_spawn_line(&block);
    for expected in [
        "task tool",
        "subagent_type: \"general-purpose\"",
        "mode: \"sync\"",
        "COPILOT_AGENT_SESSION_ID",
        "copilot:<ref>",
    ] {
        assert!(spawn.contains(expected), "missing {expected}: {spawn}");
    }
    assert!(!spawn.contains("Agent tool"), "{spawn}");
    assert!(
        block.contains("'--close' '<attempt-id>' '--session' 'copilot:<ref>'"),
        "{block}"
    );
    assert_bounded_spawn_payload("copilot", spawn);
}

#[test]
fn host_subagent_block_agy_spawn() {
    let invocation_dir = tempfile::tempdir().unwrap();
    let _cwd = CwdGuard::enter(invocation_dir.path());
    let (_dir, tokens) = host_dispatch_fixture(Some(
        b"host: agy\ndispatch_mode: host-subagent\nrun_id: run-1\n",
    ));
    let block = render_host_dispatch(&tokens, &RoutingTable::default());
    let spawn = host_spawn_line(&block);
    for expected in ["define_subagent", "invoke_subagent", "agy:<ref>"] {
        assert!(spawn.contains(expected), "missing {expected}: {spawn}");
    }
    assert!(!spawn.contains("Agent tool"), "{spawn}");
    assert!(!spawn.contains("task tool"), "{spawn}");
    assert!(
        block.contains("'--close' '<attempt-id>' '--session' 'agy:<ref>'"),
        "{block}"
    );
    assert_bounded_spawn_payload("agy", spawn);
}
