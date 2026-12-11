use super::*;
use dispatch::host_usage::PageStatus;
use dispatch::usage::UsageObservation;
use pipeline::usage::assessment::publish_judgment;
use pipeline::usage::assessment::AssessmentRecord;
use pipeline::usage::digest_bytes;
use pipeline::usage::reconcile::{reconcile, ReconcileInput};
use pipeline::usage::report::collect::{observation_prefix, COLLECT_MAX_PAGES};
use pipeline::usage::report::judgment::{parse_assessment_input, ASSESS_FIELDS};
use pipeline::usage::report::render::record_ids;
use pipeline::usage::report::views::UNAVAILABLE;
use pipeline::usage::store::record_digest;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;
use tempfile::TempDir;

use dispatch::dispatch::DispatchQuota;
use dispatch::usage::{
    Availability, CounterRelation, CounterSemantics, DescendantScope, Metric, TokenCount,
    TokenMetric, TokenUsage,
};
use pipeline::usage::binding::RUN_MANIFEST_VERSION;

#[test]
fn usage_requires_handoff_only_for_valid_write_grammar() {
    let worktree = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let cases: Vec<Vec<&str>> = vec![
        vec![
            "usage",
            "begin",
            "--phase",
            "planning",
            "--invocation",
            "i",
            "--worktree",
            &worktree,
            "--host",
            "h",
        ],
        vec![
            "usage",
            "end",
            "--operation",
            "op-0123456789abcdef",
            "--status",
            "completed",
        ],
        vec!["usage", "criterion-result", "--input", "missing.json"],
        vec!["usage", "correction", "--input", "missing.json"],
        vec!["usage", "collect", "--run", "r"],
        vec![
            "usage",
            "assess",
            "--run",
            "r",
            "--snapshot",
            "s",
            "--input",
            "missing.json",
        ],
    ];
    for case in cases {
        assert!(
            usage_requires_handoff(&case.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
            "{case:?}"
        );
    }
    for case in [
        vec![],
        vec!["usage"],
        vec!["usage", "report"],
        vec!["usage", "unknown"],
        vec!["usage", "begin"],
        vec!["usage", "end", "--status", "completed"],
        vec!["usage", "criterion-result", "--input"],
        vec!["usage", "correction", "--input", "--bad"],
        vec!["usage", "collect"],
        vec!["usage", "assess", "--run", "r"],
    ] {
        assert!(
            !usage_requires_handoff(&case.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
            "{case:?}"
        );
    }
}

const FIXTURES: &str = include_str!("../../../../pipeline/tests/fixtures/usage_accounting.json");

/// Finds one named entry of the shared accounting fixture.
fn fixture_entry(list: &str, name: &str) -> Value {
    let file: Value = serde_json::from_str(FIXTURES).expect("fixture file is valid JSON");
    file[list]
        .as_array()
        .expect("fixture list exists")
        .iter()
        .find(|entry| entry["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("fixture entry `{name}` is missing"))
}

fn reconcile_fixture(name: &str) -> Reconciliation {
    let case = fixture_entry("cases", name);
    reconcile(ReconcileInput {
        run_id: case["run_id"]
            .as_str()
            .expect("case names its run")
            .to_owned(),
        cutoff_unix_ms: case["cutoff_unix_ms"].as_u64().expect("case has a cutoff"),
        observations: serde_json::from_value(case["observations"].clone())
            .expect("observations decode"),
        intervals: serde_json::from_value(case["intervals"].clone()).expect("intervals decode"),
    })
    .expect("fixture case reconciles")
}

fn judgment(name: &str) -> AssessmentRecord {
    let case = fixture_entry("assessment_cases", name);
    serde_json::from_value(case["judgment"].clone()).expect("judgment decodes")
}

/// Opens a store under a fresh directory and publishes one snapshot.
/// A judgment, when given, is bound to that snapshot's exact bytes.
fn publish(
    reconciled: &Reconciliation,
    snapshot_id: &str,
    judgment: Option<AssessmentRecord>,
) -> (TempDir, UsageStore) {
    let directory = TempDir::new().expect("temp dir");
    let store = UsageStore::open(directory.path()).expect("store opens");
    let snapshot = reconciled.snapshot(snapshot_id, None);
    store.publish(&snapshot).expect("snapshot publishes");
    if let Some(mut judgment) = judgment {
        judgment.snapshot_digest = record_digest(&snapshot).expect("digest");
        publish_judgment(&store, &judgment).expect("judgment publishes");
    }
    (directory, store)
}

fn request(run: &str, snapshot: Option<&str>, assessment: Option<&str>, json: bool) -> Request {
    Request {
        run_id: run.to_owned(),
        snapshot_id: snapshot.map(str::to_owned),
        assessment_id: assessment.map(str::to_owned),
        json,
    }
}

fn execute_captured(
    store: &UsageStore,
    request: &Request,
    rebuild: &dyn Fn(&UsageSnapshot) -> Option<Reconciliation>,
) -> (ExitCode, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute(store, request, rebuild, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).expect("stdout is UTF-8"),
        String::from_utf8(err).expect("stderr is UTF-8"),
    )
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).expect("stdout is exactly one JSON document")
}

/// Digest and modification time of every file under `root`, for read-only checks.
fn store_state(root: &Path) -> BTreeMap<PathBuf, (String, SystemTime)> {
    let mut state = BTreeMap::new();
    collect_state(root, &mut state);
    state
}

fn collect_state(dir: &Path, state: &mut BTreeMap<PathBuf, (String, SystemTime)>) {
    for entry in fs::read_dir(dir).expect("store directory reads") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            collect_state(&path, state);
        } else {
            let bytes = fs::read(&path).expect("record reads");
            let modified = fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .expect("record has a modification time");
            state.insert(path, (digest_bytes(&bytes), modified));
        }
    }
}

#[test]
fn usage_report_parses_options_and_rejects_bad_arguments() {
    let args =
        |list: &[&str]| -> Vec<String> { list.iter().map(|item| item.to_string()).collect() };

    assert_eq!(
        parse_request(&args(&["usage", "report", "--run", "run-a", "--json"])),
        Ok(request("run-a", None, None, true))
    );
    assert_eq!(
        parse_request(&args(&[
            "usage",
            "report",
            "--run",
            "run-a",
            "--snapshot",
            "snap-a",
            "--assessment",
            "assess-a",
        ])),
        Ok(request("run-a", Some("snap-a"), Some("assess-a"), false))
    );
    assert!(parse_request(&args(&["usage", "report"]))
        .unwrap_err()
        .contains("--run"));
    assert!(parse_request(&args(&["usage", "report", "--run", "run-a", "--bogus"])).is_err());
    assert!(parse_request(&args(&["usage", "report", "--run"])).is_err());
    assert!(parse_request(&args(&["usage", "report", "--run", "a", "--run", "b"])).is_err());
    assert!(parse_request(&args(&["usage", "collect", "--run", "run-a"])).is_err());
}

#[test]
fn usage_report_invalid_selection_exits_usage() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (_directory, store) = publish(&reconciled, "snap-inclusive", None);
    let rebuild = |_: &UsageSnapshot| None;

    let (code, out, err) = execute_captured(
        &store,
        &request("run/../escape", None, None, false),
        &rebuild,
    );
    assert_eq!(
        code,
        ExitCode::Usage,
        "an invalid run identifier is a usage error"
    );
    assert!(out.is_empty());
    assert!(err.contains("not a valid identifier"));

    let (code, _, err) = execute_captured(
        &store,
        &request(&run_id, Some("snap-missing"), None, false),
        &rebuild,
    );
    assert_eq!(code, ExitCode::Usage);
    assert!(err.contains("snap-missing"));
}

#[test]
fn usage_report_default_selects_latest_snapshot_and_matching_assessment() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (_directory, store) = publish(
        &reconciled,
        "snap-inclusive",
        Some(judgment("inclusive_residual_is_proven")),
    );
    let rebuild = |snapshot: &UsageSnapshot| {
        (snapshot.snapshot_id == "snap-inclusive")
            .then(|| reconcile_fixture("inclusive_parent_counts_child_once"))
    };

    let (code, out, err) = execute_captured(&store, &request(&run_id, None, None, true), &rebuild);
    assert_eq!(code, ExitCode::Success);
    assert!(err.is_empty(), "a successful report writes no diagnostics");
    let document = parse_json(&out);
    assert_eq!(document["snapshot"]["snapshot_id"], "snap-inclusive");
    assert_eq!(
        document["assessment"]["assessment_id"],
        "assess-inclusive-1"
    );

    // A newer snapshot becomes the default. The judgment names the older
    // snapshot, so it must not be applied to the newer totals.
    store
        .publish(&reconciled.snapshot("snap-inclusive-newer", Some("rates-v2".to_owned())))
        .expect("newer snapshot publishes");
    let (code, out, _) = execute_captured(&store, &request(&run_id, None, None, true), &rebuild);
    assert_eq!(code, ExitCode::Success);
    let document = parse_json(&out);
    assert_eq!(document["snapshot"]["snapshot_id"], "snap-inclusive-newer");
    assert!(document["assessment"].is_null());
    assert_eq!(document["status"], "unavailable");
    assert_eq!(
        document["history"]["snapshot_ids"].as_array().map(Vec::len),
        Some(2)
    );
}

#[test]
fn usage_report_rejects_stale_assessment_pairing() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (_directory, store) = publish(&reconciled, "snap-inclusive", None);
    store
        .publish(&reconciled.snapshot("snap-other", None))
        .expect("other snapshot publishes");

    // The store accepts the record without the digest check, so this
    // judgment names the snapshot but not its exact bytes.
    let mut stale = judgment("inclusive_residual_is_proven");
    stale.snapshot_digest = "0".repeat(64);
    store.publish(&stale).expect("stale judgment publishes");
    let rebuild = |_: &UsageSnapshot| None;

    let (code, out, err) = execute_captured(
        &store,
        &request(
            &run_id,
            Some("snap-inclusive"),
            Some("assess-inclusive-1"),
            false,
        ),
        &rebuild,
    );
    assert_eq!(code, ExitCode::Usage);
    assert!(out.is_empty());
    assert!(
        err.contains("stale"),
        "diagnostic names the stale pairing: {err}"
    );

    let (code, _, err) = execute_captured(
        &store,
        &request(
            &run_id,
            Some("snap-other"),
            Some("assess-inclusive-1"),
            false,
        ),
        &rebuild,
    );
    assert_eq!(code, ExitCode::Usage);
    assert!(err.contains("judges snapshot"));

    // Default selection never applies the stale judgment and lists it instead.
    let (code, out, _) = execute_captured(
        &store,
        &request(&run_id, Some("snap-inclusive"), None, true),
        &rebuild,
    );
    assert_eq!(code, ExitCode::Success);
    let document = parse_json(&out);
    assert!(document["assessment"].is_null());
    assert_eq!(
        document["history"]["stale_assessment_ids"][0],
        "assess-inclusive-1"
    );
}

#[test]
fn usage_report_text_and_json_keep_the_same_complete_rows() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (_directory, store) = publish(
        &reconciled,
        "snap-inclusive",
        Some(judgment("inclusive_residual_is_proven")),
    );
    let rebuild = |snapshot: &UsageSnapshot| {
        (snapshot.snapshot_id == "snap-inclusive")
            .then(|| reconcile_fixture("inclusive_parent_counts_child_once"))
    };

    let (code, text, err) =
        execute_captured(&store, &request(&run_id, None, None, false), &rebuild);
    assert_eq!(code, ExitCode::Success);
    assert!(err.is_empty());
    let (_, json_out, _) = execute_captured(&store, &request(&run_id, None, None, true), &rebuild);

    let document = parse_json(&json_out);
    let rows = document["factual"]["rows"]
        .as_array()
        .expect("JSON carries rows");
    assert_eq!(rows.len(), reconciled.contributions.len());
    for row in &reconciled.contributions {
        assert!(
            text.contains(&row.observation_id),
            "text omits observation {}",
            row.observation_id
        );
    }
    for row in rows {
        let observation = row["observation_id"]
            .as_str()
            .expect("row names its observation");
        assert!(
            text.contains(observation),
            "JSON row {observation} is missing from text"
        );
    }
    assert!(document["assessment"]["bases"].is_array());
    assert!(text.contains("assessment:\n  id: assess-inclusive-1"));
}

#[test]
fn usage_report_all_costs_unknown_keeps_null_reasons_and_unavailable_total() {
    let reconciled = reconcile_fixture("all_costs_unknown");
    let run_id = reconciled.run_id.clone();
    let (_directory, store) = publish(&reconciled, "snap-all-costs-unknown", None);
    let rebuild = |snapshot: &UsageSnapshot| {
        (snapshot.snapshot_id == "snap-all-costs-unknown")
            .then(|| reconcile_fixture("all_costs_unknown"))
    };

    let (code, json_out, _) =
        execute_captured(&store, &request(&run_id, None, None, true), &rebuild);
    assert_eq!(code, ExitCode::Success);
    let document = parse_json(&json_out);

    let rows = document["factual"]["rows"].as_array().expect("rows");
    let cost_rows: Vec<&Value> = rows.iter().filter(|row| row["metric"] == "cost").collect();
    assert!(!cost_rows.is_empty(), "the fixture has cost rows");
    for row in cost_rows {
        assert_eq!(row["treatment"], "unknown");
        assert!(row["reason"].is_string(), "unknown row keeps its reason");
        assert!(row["contributed"].is_null());
    }

    let cost_totals: Vec<&Value> = document["factual"]["totals"]
        .as_array()
        .expect("totals")
        .iter()
        .filter(|total| {
            total["basis"]
                .as_str()
                .is_some_and(|basis| basis.starts_with("cost"))
        })
        .collect();
    assert!(!cost_totals.is_empty());
    for total in cost_totals {
        assert!(
            total["total"].is_null(),
            "an unknown cost total is null, never zero"
        );
        assert!(total["reason"].is_string());
    }

    let (_, text, _) = execute_captured(&store, &request(&run_id, None, None, false), &rebuild);
    assert!(text.contains("total=unavailable"));
}

#[test]
fn usage_report_historical_read_leaves_store_bytes_unchanged() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (directory, store) = publish(
        &reconciled,
        "snap-inclusive",
        Some(judgment("inclusive_residual_is_proven")),
    );
    // Newer rate input is already published, so a reprice would show up here.
    store
        .publish(&reconciled.snapshot("snap-inclusive-newer", Some("rates-v2".to_owned())))
        .expect("newer snapshot publishes");
    let before = store_state(directory.path());
    let rebuild = |snapshot: &UsageSnapshot| {
        (snapshot.snapshot_id == "snap-inclusive")
            .then(|| reconcile_fixture("inclusive_parent_counts_child_once"))
    };

    for historical in [
        request(
            &run_id,
            Some("snap-inclusive"),
            Some("assess-inclusive-1"),
            true,
        ),
        request(&run_id, Some("snap-inclusive"), None, false),
        request(&run_id, None, None, true),
    ] {
        let (code, _, _) = execute_captured(&store, &historical, &rebuild);
        assert_eq!(code, ExitCode::Success);
    }

    assert_eq!(
        store_state(directory.path()),
        before,
        "historical reads change no digest or timestamp"
    );
}

#[test]
fn usage_report_corrupt_snapshot_is_an_integrity_error() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (directory, store) = publish(&reconciled, "snap-inclusive", None);
    let record = store_state(directory.path())
        .into_keys()
        .find(|path| {
            path.file_name().and_then(|name| name.to_str()) == Some("snap-inclusive.record.json")
        })
        .expect("snapshot record file exists");
    fs::write(&record, b"{}").expect("record is overwritten");

    let (code, out, err) = execute_captured(
        &store,
        &request(&run_id, Some("snap-inclusive"), None, true),
        &|_: &UsageSnapshot| None,
    );
    assert_eq!(
        code,
        ExitCode::Error,
        "storage and integrity failures exit with the error code"
    );
    assert!(out.is_empty());
    assert!(!err.is_empty());
}

const BINDING: &str = r#"{
        "run": {
            "version": 1,
            "run_id": "run-a",
            "canonical_worktree": "C:/work/repo",
            "plan_scope": "plan-a",
            "host_session": "codex:sess-a",
            "host_window": "window-a"
        },
        "host_session": "codex:sess-a",
        "billing_mode": "standard",
        "role": {"kind": "orchestrator"},
        "window": {"started_at": "2026-10-20T00:00:00.000Z"}
    }"#;

const RATES: &str = r#"{"schema_version": 1, "rate_set_id": "rates-a", "rates": [
        {"provider": "codex", "model": "gpt-x", "billing_mode": "standard", "category": "input",
         "unit": "per_million_tokens", "price": "2.5", "money_unit": {"currency": "USD"}}
    ]}"#;

const RATES_OTHER: &str = r#"{"schema_version": 1, "rate_set_id": "rates-b", "rates": [
        {"provider": "codex", "model": "gpt-x", "billing_mode": "standard", "category": "input",
         "unit": "per_million_tokens", "price": "3", "money_unit": {"currency": "USD"}}
    ]}"#;

fn collect_binding(host_window: &str) -> Binding {
    let identity = RunIdentity {
        version: RUN_MANIFEST_VERSION,
        run_id: "run-a".to_owned(),
        canonical_worktree: "C:/work/repo".to_owned(),
        plan_scope: "plan-a".to_owned(),
        host_session: Some("codex:sess-a".to_owned()),
        host_window: Some(host_window.to_owned()),
    };
    Binding {
        identity_digest: identity.digest().expect("identity digests"),
        reference: HostSessionRef::parse("codex:sess-a").expect("reference parses"),
        role: HostUsageRole::Orchestrator,
        window: UsageWindow::starting_at("2026-10-20T00:00:00.000Z").expect("window opens"),
        cursor: None,
        billing_mode: "standard".to_owned(),
        workdir: identity.canonical_worktree.clone(),
        identity,
        task_id: None,
        phase: None,
    }
}

/// One delta observation of `input` tokens. Every other category is a recorded zero,
/// because pricing treats an unrecorded category as unknown.
/// One output-token observation with a reported count, as an executor log records it.
fn output_observation(output: u64) -> UsageObservation {
    serde_json::from_value(json!({
        "tokens": {
            "output": {
                "count": {
                    "value": { "state": "reported", "value": output },
                    "semantics": "delta",
                    "descendants": "own",
                    "window": { "start_unix_ms": 1000, "end_unix_ms": 2000 }
                },
                "relation": { "kind": "exclusive" }
            }
        }
    }))
    .expect("output observation is valid")
}

/// A failed attempt of 100 tokens and its resumed attempt of 60 tokens, captured through
/// the shared helper, must show as one run total of 160 with no injected rebuild.
#[test]
fn usage_report_production_rebuild_lists_total_after_failed_and_resumed_attempts() {
    let (_directory, store) = empty_store();
    let run = "run-capture";
    let now = 1_792_000_000_000;
    let failed = usage_capture::AttemptUsage {
        attempt_id: "attempt-failed".to_owned(),
        observations: vec![output_observation(100)],
        elapsed_ms: Some(5_000),
    };
    let resumed = usage_capture::AttemptUsage {
        attempt_id: "attempt-resumed".to_owned(),
        observations: vec![output_observation(60)],
        elapsed_ms: Some(3_000),
    };
    usage_capture::capture_attempt(&store, run, &failed, now).expect("failed attempt captures");
    usage_capture::capture_attempt(&store, run, &resumed, now + 60_000)
        .expect("resumed attempt captures");

    let rebuild = store_rebuild(&store, run);
    let (code, text, err) = execute_captured(&store, &request(run, None, None, false), &rebuild);
    assert_eq!(code, ExitCode::Success, "{err}");
    assert!(err.is_empty());
    assert!(text.contains("160"), "run total is 160: {text}");
    assert!(!text.contains(UNAVAILABLE), "rebuild succeeded: {text}");
}

fn metered(input: u64) -> UsageObservation {
    let counter = |count: u64| TokenMetric {
        count: Metric {
            value: Availability::Reported {
                value: TokenCount::new(count).expect("count fits"),
            },
            semantics: CounterSemantics::Delta,
            descendants: DescendantScope::Own,
            window: None,
        },
        relation: CounterRelation::Exclusive,
    };
    let mut observation = UsageObservation::new();
    observation.tokens = TokenUsage {
        input: counter(input),
        output: counter(0),
        cached_input: counter(0),
        cache_write: counter(0),
        reasoning: counter(0),
        other: counter(0),
    };
    observation.models.observed = Some("gpt-x".to_owned());
    observation
}

fn page(
    offset: u64,
    observations: Vec<UsageObservation>,
    status: PageStatus,
    final_turn_pending: bool,
) -> HostUsagePage {
    HostUsagePage {
        observations,
        unallocated: Vec::new(),
        cursor: HostUsageCursor {
            epoch: "codex:sess-a".to_owned(),
            offset,
            through_unix_ms: 1_792_000_000_000,
            totals: None,
            activity_after_usage: final_turn_pending,
        },
        status,
        final_turn_pending,
        quota: DispatchQuota::UnknownScope {
            reason: "fixture".to_owned(),
        },
    }
}

fn empty_store() -> (TempDir, UsageStore) {
    let directory = TempDir::new().expect("temp dir");
    let store = UsageStore::open(directory.path()).expect("store opens");
    (directory, store)
}

fn collect_captured(
    store: &UsageStore,
    binding: &Binding,
    rates: Option<&RateSet>,
    read_page: &dyn Fn(&Binding, Option<&HostUsageCursor>) -> Result<HostUsagePage, HostUsageError>,
) -> (ExitCode, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_collect(
        store, "run-a", binding, rates, read_page, &mut out, &mut err,
    );
    (
        code,
        String::from_utf8(out).expect("stdout is UTF-8"),
        String::from_utf8(err).expect("stderr is UTF-8"),
    )
}

/// Every file that was present before must keep its digest and timestamp.
fn assert_kept(
    before: &BTreeMap<PathBuf, (String, SystemTime)>,
    after: &BTreeMap<PathBuf, (String, SystemTime)>,
) {
    for (path, state) in before {
        assert_eq!(after.get(path), Some(state), "{} changed", path.display());
    }
}

#[test]
fn usage_collect_parses_options_and_takes_an_optional_binding() {
    let args =
        |list: &[&str]| -> Vec<String> { list.iter().map(|item| item.to_string()).collect() };

    assert_eq!(
        parse_collect_request(&args(&[
            "usage",
            "collect",
            "--run",
            "run-a",
            "--binding",
            "binding.json",
        ])),
        Ok(CollectRequest {
            run_id: "run-a".to_owned(),
            binding_path: Some(PathBuf::from("binding.json")),
            rates_path: None,
        })
    );
    // Without a binding file, collection reads the binding that the run's preflight recorded.
    assert_eq!(
        parse_collect_request(&args(&["usage", "collect", "--run", "run-a"])),
        Ok(CollectRequest {
            run_id: "run-a".to_owned(),
            binding_path: None,
            rates_path: None,
        })
    );
    assert!(
        parse_collect_request(&args(&["usage", "collect", "--binding", "b.json"]))
            .unwrap_err()
            .contains("--run")
    );
    assert!(parse_collect_request(&args(&[
        "usage",
        "collect",
        "--run",
        "a",
        "--run",
        "b",
        "--binding",
        "x",
    ]))
    .is_err());
    assert!(parse_collect_request(&args(&["usage", "report", "--run", "run-a"])).is_err());
}

#[test]
fn usage_collect_binding_rejects_assessments_and_widened_fields() {
    assert!(parse_binding("run-a", BINDING.as_bytes()).is_ok());

    let assessment = br#"{"assessment_id": "assess-a", "run_id": "run-a", "snapshot_id": "snap-a", "assignments": []}"#;
    assert!(parse_binding("run-a", assessment)
        .unwrap_err()
        .contains("not allowed"));

    let counters = BINDING.replacen('{', "{\"input_tokens\": 5,", 1);
    assert!(parse_binding("run-a", counters.as_bytes())
        .unwrap_err()
        .contains("input_tokens"));

    assert!(parse_binding("run-b", BINDING.as_bytes())
        .unwrap_err()
        .contains("not `run-b`"));

    // The first `host_session` key belongs to the run identity. Changing only it
    // leaves the binding's own session as sess-a, so the rebind is refused.
    let rebound = BINDING.replacen(
        "\"host_session\": \"codex:sess-a\",",
        "\"host_session\": \"codex:sess-b\",",
        1,
    );
    assert!(parse_binding("run-a", rebound.as_bytes())
        .unwrap_err()
        .contains("rebind conflict"));
}

#[test]
fn usage_collect_same_cursor_adds_no_duplicate_cost() {
    let (directory, store) = empty_store();
    let binding = collect_binding("window-a");
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(
                120,
                vec![metered(1_000_000)],
                PageStatus::Complete,
                false,
            ))
        };

    let (code, out, err) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(code, ExitCode::Success);
    assert!(err.is_empty());
    assert!(
        out.contains("(published)"),
        "first collection publishes: {out}"
    );
    let first = store_state(directory.path());

    let (code, out, _) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(code, ExitCode::Success);
    assert!(out.contains("(replayed)"), "same cursor replays: {out}");
    assert!(out.contains("observations read: 1, new to run: 0, in run: 1"));
    assert_eq!(
        store_state(directory.path()),
        first,
        "replay writes no bytes"
    );
    assert_eq!(
        record_ids::<UsageSnapshot>(&store, "run-a")
            .expect("ids list")
            .len(),
        1
    );
}

#[test]
fn usage_collect_delayed_event_appends_preserved_snapshot() {
    let (directory, store) = empty_store();
    let binding = collect_binding("window-a");
    // The first read ends with a final turn that the source has not recorded yet.
    let early =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(
                120,
                vec![metered(1_000_000)],
                PageStatus::Complete,
                true,
            ))
        };
    let (code, _, _) = collect_captured(&store, &binding, None, &early);
    assert_eq!(code, ExitCode::Success);
    let before = store_state(directory.path());

    // The later read keeps the first observation and adds the delayed one.
    let later =
        |_: &Binding, cursor: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(match cursor {
                None => page(120, vec![metered(1_000_000)], PageStatus::BudgetStop, false),
                Some(_) => page(240, vec![metered(2_000_000)], PageStatus::Complete, false),
            })
        };
    let (code, out, _) = collect_captured(&store, &binding, None, &later);
    assert_eq!(code, ExitCode::Success);
    assert!(
        out.contains("new to run: 1, in run: 2"),
        "delayed event is new: {out}"
    );
    assert!(out.contains("(published)"));

    let after = store_state(directory.path());
    assert_kept(&before, &after);
    assert_eq!(
        record_ids::<UsageSnapshot>(&store, "run-a")
            .expect("ids list")
            .len(),
        2,
        "the earlier snapshot stays beside the new one"
    );
}

#[test]
fn usage_collect_new_rate_appends_and_ambiguous_reuse_needs_rates() {
    let (directory, store) = empty_store();
    let binding = collect_binding("window-a");
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(
                120,
                vec![metered(1_000_000)],
                PageStatus::Complete,
                false,
            ))
        };
    let (code, _, _) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(code, ExitCode::Success);
    let unpriced = store_state(directory.path());

    let rates = RateSet::parse(RATES.as_bytes()).expect("rates parse");
    let (code, out, _) = collect_captured(&store, &binding, Some(&rates), &reader);
    assert_eq!(code, ExitCode::Success);
    assert!(
        out.contains("(published)"),
        "a new rate set is a new snapshot: {out}"
    );
    assert!(out.contains(rates.digest()));
    assert_kept(&unpriced, &store_state(directory.path()));

    // Reusing the rate set without an override picks the one digest the run holds.
    let (code, out, _) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(code, ExitCode::Success);
    assert!(
        out.contains(&format!("rates: {} (reused)", rates.digest())),
        "{out}"
    );

    // Two different rate sets leave the reuse ambiguous, so the caller must choose.
    let other = RateSet::parse(RATES_OTHER.as_bytes()).expect("rates parse");
    let (code, _, _) = collect_captured(&store, &binding, Some(&other), &reader);
    assert_eq!(code, ExitCode::Success);
    let (code, out, err) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(code, ExitCode::Usage);
    assert!(out.is_empty());
    assert!(err.contains("--rates"), "{err}");
}

#[test]
fn usage_collect_prices_new_observations_with_supplied_rates() {
    let (_directory, store) = empty_store();
    let binding = collect_binding("window-a");
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(
                120,
                vec![metered(1_000_000)],
                PageStatus::Complete,
                false,
            ))
        };
    let rates = RateSet::parse(RATES.as_bytes()).expect("rates parse");

    let (code, out, _) = collect_captured(&store, &binding, Some(&rates), &reader);
    assert_eq!(code, ExitCode::Success);
    // One million input tokens at 2.5 USD per million tokens.
    assert!(out.contains("rate estimate: 2.5"), "{out}");
    assert!(out.contains("USD"), "{out}");
    assert!(out.contains("run totals: unavailable"));
}

#[test]
fn usage_collect_missing_source_publishes_nothing() {
    let (directory, store) = empty_store();
    let binding = collect_binding("window-a");
    let before = store_state(directory.path());
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Err(HostUsageError::MalformedRecord)
        };

    let (code, out, err) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(code, ExitCode::Error);
    assert!(out.is_empty());
    assert!(err.contains("source unavailable"), "{err}");
    assert_eq!(store_state(directory.path()), before);
}

#[test]
fn usage_collect_rebind_conflict_is_usage_and_keeps_store() {
    let (directory, store) = empty_store();
    let first = collect_binding("window-a");
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(
                120,
                vec![metered(1_000_000)],
                PageStatus::Complete,
                false,
            ))
        };
    let (code, _, _) = collect_captured(&store, &first, None, &reader);
    assert_eq!(code, ExitCode::Success);
    let before = store_state(directory.path());

    // A different plan scope is a different run identity, so it cannot add to this run.
    let mut other = collect_binding("window-a");
    other.identity.plan_scope = "plan-b".to_owned();
    other.identity_digest = other.identity.digest().expect("identity digests");
    let (code, out, err) = collect_captured(&store, &other, None, &reader);
    assert_eq!(code, ExitCode::Usage);
    assert!(out.is_empty());
    assert!(err.contains("rebound"), "{err}");
    assert_eq!(store_state(directory.path()), before);
}

/// Child binding of the same run as `collect_binding`, for the host session of one attempt.
fn child_binding(attempt_id: &str, task_id: &str, phase: &str) -> Binding {
    let identity = RunIdentity {
        version: RUN_MANIFEST_VERSION,
        run_id: "run-a".to_owned(),
        canonical_worktree: "C:/work/repo".to_owned(),
        plan_scope: "plan-a".to_owned(),
        host_session: Some("codex:sess-child".to_owned()),
        host_window: None,
    };
    Binding {
        identity_digest: identity.digest().expect("identity digests"),
        reference: HostSessionRef::parse("codex:sess-child").expect("reference parses"),
        role: HostUsageRole::Child {
            attempt_id: attempt_id.to_owned(),
        },
        window: UsageWindow::starting_at("2026-10-20T00:00:00.000Z").expect("window opens"),
        cursor: None,
        billing_mode: "unspecified".to_owned(),
        workdir: identity.canonical_worktree.clone(),
        identity,
        task_id: Some(task_id.to_owned()),
        phase: Some(phase.to_owned()),
    }
}

/// An orchestrator collection and a child close of one run store their rows side by side.
/// The child rows take the attempt's task and phase, and a row another plan cannot join.
#[test]
fn usage_collect_orchestrator_and_child_share_one_run() {
    let (_directory, store) = empty_store();
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(
                120,
                vec![metered(1_000_000)],
                PageStatus::Complete,
                false,
            ))
        };
    let orchestrator = collect_binding("window-a");
    let (code, _, _) = collect_captured(&store, &orchestrator, None, &reader);
    assert_eq!(code, ExitCode::Success);

    let child = child_binding("attempt-child", "task-a", "implement");
    let (code, _, err) = collect_captured(&store, &child, None, &reader);
    assert_eq!(code, ExitCode::Success, "{err}");

    let evidence = usage_capture::read_run_evidence(&store, "run-a").expect("evidence reads");
    assert_eq!(evidence.observations.len(), 2, "one row per binding");
    let row_of = |binding: &Binding| {
        let prefix = observation_prefix(&binding.identity_digest);
        evidence
            .observations
            .iter()
            .find(|(id, _)| id.starts_with(&prefix))
            .map(|(_, record)| record.observation.identity.clone())
            .expect("the binding wrote a row")
    };
    let orchestrator_row = row_of(&orchestrator);
    assert_eq!(
        orchestrator_row.task_id, None,
        "orchestrator rows keep no task"
    );
    assert_eq!(orchestrator_row.plan_id.as_deref(), Some("plan-a"));
    let child_row = row_of(&child);
    assert_eq!(child_row.task_id.as_deref(), Some("task-a"));
    assert_eq!(child_row.phase.as_deref(), Some("implement"));
    assert_eq!(child_row.plan_id.as_deref(), Some("plan-a"));
}

#[test]
fn capture_target_policy() {
    let worktree = std::env::current_dir().unwrap();
    let worktree = worktree.to_str().unwrap();
    for phase in [["planning", "--invocation"], ["finalize", "--run"]] {
        let args: Vec<String> = [
            "usage",
            "begin",
            "--phase",
            phase[0],
            phase[1],
            "identity",
            "--worktree",
            worktree,
            "--host",
            "claude",
        ]
        .map(str::to_owned)
        .into();
        let flags = parse_operation_args(&args).unwrap();
        let input = operation_begin_input(&flags, "invocation".into());
        assert_eq!(input.phase, phase[0]);
        assert_eq!(input.plan_scope, None, "{}", phase[0]);
        assert_eq!(
            input.owner_pid,
            dispatch::dispatch::host_ancestor_pid("claude"),
            "{}",
            phase[0]
        );
    }
}

/// A child binding whose plan scope differs is refused, and the store keeps its rows.
#[test]
fn usage_collect_child_from_another_plan_scope_is_refused() {
    let (directory, store) = empty_store();
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(
                120,
                vec![metered(1_000_000)],
                PageStatus::Complete,
                false,
            ))
        };
    let orchestrator = collect_binding("window-a");
    let (code, _, _) = collect_captured(&store, &orchestrator, None, &reader);
    assert_eq!(code, ExitCode::Success);
    let before = store_state(directory.path());

    let mut child = child_binding("attempt-child", "task-a", "implement");
    child.identity.plan_scope = "plan-b".to_owned();
    child.identity_digest = child.identity.digest().expect("identity digests");
    let (code, out, err) = collect_captured(&store, &child, None, &reader);
    assert_eq!(code, ExitCode::Usage);
    assert!(out.is_empty());
    assert!(err.contains("rebound"), "{err}");
    assert_eq!(store_state(directory.path()), before);
}

#[test]
fn usage_collect_budget_stop_reports_partial_cursor() {
    let (_directory, store) = empty_store();
    let binding = collect_binding("window-a");
    let reader =
        |_: &Binding, cursor: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            let next = cursor.map_or(120, |cursor| cursor.offset + 10);
            Ok(page(next, vec![metered(1)], PageStatus::BudgetStop, false))
        };

    let (code, out, _) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(
        code,
        ExitCode::Success,
        "a partial read still exits with success"
    );
    assert!(
        out.contains(&format!("pages read: {COLLECT_MAX_PAGES}")),
        "{out}"
    );
    assert!(out.contains("status: partial"), "{out}");
    assert!(
        out.contains("resume cursor (binding `cursor` field):"),
        "{out}"
    );
    assert!(
        out.contains(&format!("observations read: {COLLECT_MAX_PAGES}")),
        "{out}"
    );
}

#[test]
fn usage_collect_without_usage_rows_publishes_nothing() {
    let (directory, store) = empty_store();
    let binding = collect_binding("window-a");
    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            Ok(page(120, Vec::new(), PageStatus::Complete, false))
        };

    let (code, out, _) = collect_captured(&store, &binding, None, &reader);
    assert_eq!(code, ExitCode::Success);
    assert!(out.contains("snapshot: none"), "{out}");
    assert!(store_state(directory.path()).is_empty());
}

#[test]
fn usage_collect_rejects_invalid_rate_file() {
    let directory = TempDir::new().expect("temp dir");
    let path = directory.path().join("rates.json");
    fs::write(&path, b"{}").expect("rate file writes");

    let error = read_rates(&path).expect_err("an empty object is not a rate set");
    assert!(error.contains("is rejected"), "{error}");
}

#[test]
fn usage_collect_records_quota_reference_for_child_attempt_and_reason_for_orchestrator() {
    use dispatch::quota::{
        missing, AccountIdentityCheck, AccountRef, Acquisition, BillingMode, BucketId, Freshness,
        ProviderId, QueryMetadata, QuotaIdentity, QuotaObservation, QuotaRuntime, QuotaWindow,
        RuntimeVersion, WindowKind, COLLECTOR, QUOTA_SCHEMA_VERSION,
    };
    use dispatch::usage::ObservationSource;
    use pipeline::usage::quota::QuotaRevision;

    let (directory, store) = empty_store();
    let child_binding = Binding {
        identity_digest: "identity-digest-child-12345678".to_owned(),
        reference: HostSessionRef::parse("codex:sess-a").expect("reference parses"),
        role: HostUsageRole::Child {
            attempt_id: "attempt-child".to_owned(),
        },
        window: UsageWindow::starting_at("2026-10-20T00:00:00.000Z").expect("window opens"),
        cursor: None,
        billing_mode: "standard".to_owned(),
        workdir: "C:/work/repo".to_owned(),
        identity: RunIdentity {
            version: RUN_MANIFEST_VERSION,
            run_id: "run-a".to_owned(),
            canonical_worktree: "C:/work/repo".to_owned(),
            plan_scope: "plan-a".to_owned(),
            host_session: Some("codex:sess-a".to_owned()),
            host_window: Some("window-child".to_owned()),
        },
        task_id: None,
        phase: None,
    };

    let quota_obs = QuotaObservation {
        schema_version: QUOTA_SCHEMA_VERSION,
        identity: QuotaIdentity {
            runtime: QuotaRuntime::Codex,
            runtime_version: Some(RuntimeVersion::new("0.163.0").expect("version is valid")),
            provider: ProviderId::new("openai").expect("provider is valid"),
            billing: BillingMode::Subscription,
            account: Some(AccountRef::new("acct-shared").expect("account is valid")),
            identity_check: AccountIdentityCheck::Verified,
            host: None,
            auth_profile: None,
            model_scope: None,
        },
        bucket: BucketId::new("codex-weekly").expect("bucket is valid"),
        window: Availability::Reported {
            value: QuotaWindow {
                kind: WindowKind::Weekly,
                duration_minutes: Some(10_080),
                resets_at_unix_ms: Some(1_800_600_000_000),
            },
        },
        utilization: missing("no utilization"),
        used: missing("no amount"),
        remaining: missing("no amount"),
        limit: missing("no amount"),
        observed_at_unix_ms: Some(1_800_000_100_000),
        collected_at_unix_ms: 1_800_000_200_000,
        source: ObservationSource {
            collector: Some(COLLECTOR.to_owned()),
            source_version: Some("0.163.0".to_owned()),
            cursor: None,
        },
        query: Some(QueryMetadata {
            method: "account/rateLimits/read".to_owned(),
            duration_ms: 42,
        }),
        acquisition: Acquisition::Queried,
        freshness: Freshness::Current,
    };

    let quota = DispatchQuota::Collected {
        observations: vec![quota_obs],
    };

    let reader =
        |_: &Binding, _: Option<&HostUsageCursor>| -> Result<HostUsagePage, HostUsageError> {
            let mut p = page(120, vec![metered(1_000_000)], PageStatus::Complete, false);
            p.quota = quota.clone();
            Ok(p)
        };

    let (code, out, err) = collect_captured(&store, &child_binding, None, &reader);
    assert_eq!(code, ExitCode::Success, "{err}");
    assert!(
        out.contains("quota: reported, revision quota-r1, observation"),
        "{out}"
    );
    assert!(out.contains("runtime version 0.163.0"), "{out}");
    assert!(
        out.contains("control query account/rateLimits/read in 42 ms"),
        "{out}"
    );

    let revisions = record_ids::<QuotaRevision>(&store, "run-a").expect("revisions list");
    assert_eq!(revisions.len(), 1);

    // Replay of child collection with same cursor leaves revision intact and produces identical reference
    let (code, out_replay, err_replay) = collect_captured(&store, &child_binding, None, &reader);
    assert_eq!(code, ExitCode::Success, "{err_replay}");
    assert!(
        out_replay.contains("quota: reported, revision quota-r1, observation"),
        "{out_replay}"
    );
    assert_eq!(
        record_ids::<QuotaRevision>(&store, "run-a")
            .expect("revisions list")
            .len(),
        1
    );

    // Orchestrator binding reports that orchestrator has no attempt
    let (_orch_dir, orch_store) = empty_store();
    let orchestrator_binding = collect_binding("window-orch");
    let (code_orch, out_orch, err_orch) =
        collect_captured(&orch_store, &orchestrator_binding, None, &reader);
    assert_eq!(code_orch, ExitCode::Success, "{err_orch}");
    assert!(
        out_orch
            .contains("quota: unavailable. orchestrator usage has no attempt to attach quota to"),
        "{out_orch}"
    );
    assert!(
        record_ids::<QuotaRevision>(&orch_store, "run-a")
            .expect("revisions list")
            .is_empty(),
        "orchestrator writes no quota revision"
    );
    drop(directory);
}

fn assess_request(run: &str, snapshot: &str) -> AssessRequest {
    AssessRequest {
        run_id: run.to_owned(),
        snapshot_id: snapshot.to_owned(),
        input_path: PathBuf::from("judgment.json"),
    }
}

/// Declared judgment fields of one fixture judgment, as an editable input document.
fn assessment_input_value(name: &str) -> Value {
    let judgment = fixture_entry("assessment_cases", name)["judgment"].clone();
    let fields: serde_json::Map<String, Value> = ASSESS_FIELDS
        .iter()
        .filter_map(|field| {
            judgment
                .get(*field)
                .map(|value| (field.to_string(), value.clone()))
        })
        .collect();
    Value::Object(fields)
}

fn input_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("input encodes")
}

fn rebuild_inclusive(snapshot: &UsageSnapshot) -> Option<Reconciliation> {
    (snapshot.snapshot_id == "snap-inclusive")
        .then(|| reconcile_fixture("inclusive_parent_counts_child_once"))
}

fn execute_assess_captured(
    store: &UsageStore,
    request: &AssessRequest,
    input: &[u8],
    recorded_at_unix_ms: u64,
) -> (ExitCode, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_assess(
        store,
        request,
        input,
        &rebuild_inclusive,
        recorded_at_unix_ms,
        &mut out,
        &mut err,
    );
    (
        code,
        String::from_utf8(out).expect("stdout is UTF-8"),
        String::from_utf8(err).expect("stderr is UTF-8"),
    )
}

#[test]
fn usage_assess_parses_options_and_requires_each_flag() {
    let args =
        |list: &[&str]| -> Vec<String> { list.iter().map(|item| item.to_string()).collect() };

    assert_eq!(
        parse_assess_request(&args(&[
            "usage",
            "assess",
            "--run",
            "run-a",
            "--snapshot",
            "snap-a",
            "--input",
            "judgment.json",
        ])),
        Ok(assess_request("run-a", "snap-a"))
    );
    assert!(parse_assess_request(&args(&[
        "usage",
        "assess",
        "--snapshot",
        "snap-a",
        "--input",
        "judgment.json",
    ]))
    .unwrap_err()
    .contains("--run"));
    assert!(parse_assess_request(&args(&[
        "usage", "assess", "--run", "run-a", "--input", "j.json",
    ]))
    .unwrap_err()
    .contains("--snapshot"));
    assert!(parse_assess_request(&args(&[
        "usage",
        "assess",
        "--run",
        "run-a",
        "--snapshot",
        "snap-a",
    ]))
    .unwrap_err()
    .contains("--input"));
    assert!(parse_assess_request(&args(&[
        "usage",
        "assess",
        "--run",
        "run-a",
        "--snapshot",
        "snap-a",
        "--input",
        "j.json",
        "--json",
    ]))
    .is_err());
    assert!(parse_assess_request(&args(&["usage", "report", "--run", "run-a"])).is_err());
}

#[test]
fn usage_assess_input_rejects_factual_fields_and_missing_metadata() {
    let base = assessment_input_value("inclusive_residual_is_proven");
    assert!(parse_assessment_input(&input_bytes(&base)).is_ok());

    for factual in [
        "tokens",
        "price",
        "rate_set_digest",
        "totals",
        "receipts",
        "observations",
        "assessment_id",
        "schema_version",
        "snapshot_digest",
        "recorded_at_unix_ms",
    ] {
        let mut input = base.clone();
        input[factual] = json!({"input": 5});
        let error = parse_assessment_input(&input_bytes(&input)).unwrap_err();
        assert!(error.contains(factual), "{error}");
    }

    let mut nested = base.clone();
    nested["assignments"][0]["tokens"] = json!(5);
    assert!(parse_assessment_input(&input_bytes(&nested))
        .unwrap_err()
        .contains("tokens"));

    let mut anonymous = base.clone();
    anonymous["author"] = json!("  ");
    assert!(parse_assessment_input(&input_bytes(&anonymous))
        .unwrap_err()
        .contains("`author`"));

    let mut unruled = base.clone();
    unruled
        .as_object_mut()
        .expect("input is an object")
        .remove("useful_work_rule");
    assert!(parse_assessment_input(&input_bytes(&unruled))
        .unwrap_err()
        .contains("useful_work_rule"));
}

#[test]
fn usage_assess_publishes_judgment_and_keeps_snapshot_bytes() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (directory, store) = publish(&reconciled, "snap-inclusive", None);
    let before = store_state(directory.path());
    let input = input_bytes(&assessment_input_value("inclusive_residual_is_proven"));

    let (code, out, err) = execute_assess_captured(
        &store,
        &assess_request(&run_id, "snap-inclusive"),
        &input,
        20_000_000,
    );
    assert_eq!(code, ExitCode::Success, "{err}");
    assert!(err.is_empty());
    assert!(out.contains("(published)"), "{out}");
    assert!(out.contains("snapshot: snap-inclusive"), "{out}");

    let ids = record_ids::<AssessmentRecord>(&store, &run_id).expect("ids list");
    assert_eq!(ids.len(), 1);
    assert!(ids[0].starts_with("assess-"));
    assert!(out.contains(&ids[0]), "output names the identity: {out}");
    let stored: AssessmentRecord = store.read(&run_id, &ids[0]).expect("judgment reads");
    let snapshot: UsageSnapshot = store
        .read(&run_id, "snap-inclusive")
        .expect("snapshot reads");
    assert_eq!(
        stored.snapshot_digest,
        record_digest(&snapshot).expect("digest")
    );
    assert_eq!(stored.supersedes, None);
    assert_eq!(stored.recorded_at_unix_ms, 20_000_000);
    assert_kept(&before, &store_state(directory.path()));
}

#[test]
fn usage_assess_revision_names_supersedes_and_keeps_both_versions() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (directory, store) = publish(&reconciled, "snap-inclusive", None);
    let base = assessment_input_value("inclusive_residual_is_proven");
    let request = assess_request(&run_id, "snap-inclusive");

    let (code, _, err) = execute_assess_captured(&store, &request, &input_bytes(&base), 20_000_000);
    assert_eq!(code, ExitCode::Success, "{err}");
    let first_id = record_ids::<AssessmentRecord>(&store, &run_id).expect("ids list")[0].clone();
    let before = store_state(directory.path());

    // The snapshot already has a judgment, so a new one must name the one it revises.
    let (code, out, err) =
        execute_assess_captured(&store, &request, &input_bytes(&base), 20_000_001);
    assert_eq!(code, ExitCode::Usage);
    assert!(out.is_empty());
    assert!(err.contains("supersedes"), "{err}");
    assert_eq!(store_state(directory.path()), before);

    let mut unknown = base.clone();
    unknown["supersedes"] = json!("assess-missing");
    let (code, _, err) =
        execute_assess_captured(&store, &request, &input_bytes(&unknown), 20_000_001);
    assert_eq!(code, ExitCode::Usage);
    assert!(err.contains("not a current assessment"), "{err}");
    assert_eq!(store_state(directory.path()), before);

    let mut revision = base.clone();
    revision["supersedes"] = json!(first_id);
    revision["useful_work_rule"] =
        json!("accepted only when the kept change reached the final diff");
    let (code, out, err) =
        execute_assess_captured(&store, &request, &input_bytes(&revision), 20_000_001);
    assert_eq!(code, ExitCode::Success, "{err}");
    assert!(out.contains("(published)"), "{out}");
    assert!(out.contains(&format!("supersedes: {first_id}")), "{out}");

    let ids = record_ids::<AssessmentRecord>(&store, &run_id).expect("ids list");
    assert_eq!(ids.len(), 2, "both versions stay readable");
    let revised: AssessmentRecord = ids
        .iter()
        .filter(|id| **id != first_id)
        .find_map(|id| store.read::<AssessmentRecord>(&run_id, id).ok())
        .expect("revision reads");
    assert_eq!(revised.supersedes.as_deref(), Some(first_id.as_str()));
    let original: AssessmentRecord = store.read(&run_id, &first_id).expect("original reads");
    assert_eq!(original.supersedes, None);
    assert_ne!(original.useful_work_rule, revised.useful_work_rule);
    assert_kept(&before, &store_state(directory.path()));
}

#[test]
fn usage_assess_rejects_changed_factuals_and_unknown_rows_without_writing() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (directory, store) = publish(&reconciled, "snap-inclusive", None);
    let before = store_state(directory.path());
    let base = assessment_input_value("inclusive_residual_is_proven");
    let request = assess_request(&run_id, "snap-inclusive");

    let mut unknown_row = base.clone();
    unknown_row["assignments"][0]["contribution_id"] = json!("obs-missing/output");
    let mut evidence_free = base.clone();
    evidence_free["assignments"][0]["evidence"] = json!([]);
    let mut changed_tokens = base.clone();
    changed_tokens["tokens"] = json!({"input": 9_000_000});
    let mut changed_rates = base.clone();
    changed_rates["rate_set_digest"] = json!("rates-forged");
    let mut changed_totals = base.clone();
    changed_totals["totals"] = json!({"cost": "0"});
    let mut changed_receipt = base.clone();
    changed_receipt["receipts"] = json!(["forged"]);

    for (label, input, expected) in [
        ("unknown row", unknown_row, "obs-missing/output"),
        ("missing evidence", evidence_free, "evidence"),
        ("token change", changed_tokens, "tokens"),
        ("rate change", changed_rates, "rate_set_digest"),
        ("total change", changed_totals, "totals"),
        ("receipt change", changed_receipt, "receipts"),
    ] {
        let (code, out, err) =
            execute_assess_captured(&store, &request, &input_bytes(&input), 20_000_000);
        assert_eq!(code, ExitCode::Usage, "{label} is a usage error");
        assert!(out.is_empty(), "{label} prints no identity");
        assert!(err.contains(expected), "{label}: {err}");
        assert_eq!(
            store_state(directory.path()),
            before,
            "{label} leaves the store byte-identical"
        );
    }
}

#[test]
fn usage_assess_corrupt_or_unrebuildable_snapshot_writes_nothing() {
    let reconciled = reconcile_fixture("inclusive_parent_counts_child_once");
    let run_id = reconciled.run_id.clone();
    let (directory, store) = publish(&reconciled, "snap-inclusive", None);
    let input = input_bytes(&assessment_input_value("inclusive_residual_is_proven"));
    let request = assess_request(&run_id, "snap-inclusive");

    // Without a rebuild the judgment cannot be checked, so nothing is written.
    let before = store_state(directory.path());
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_assess(
        &store,
        &request,
        &input,
        &|_: &UsageSnapshot| None,
        20_000_000,
        &mut out,
        &mut err,
    );
    assert_eq!(code, ExitCode::Error);
    assert!(out.is_empty());
    assert!(String::from_utf8_lossy(&err).contains("cannot be rebuilt"));
    assert_eq!(store_state(directory.path()), before);

    // A corrupt snapshot record is an integrity failure, and the store stays as it is.
    let record = store_state(directory.path())
        .into_keys()
        .find(|path| {
            path.file_name().and_then(|name| name.to_str()) == Some("snap-inclusive.record.json")
        })
        .expect("snapshot record file exists");
    fs::write(&record, b"{}").expect("record is overwritten");
    let corrupt = store_state(directory.path());
    let (code, out, _) = execute_assess_captured(&store, &request, &input, 20_000_000);
    assert_eq!(code, ExitCode::Error);
    assert!(out.is_empty());
    assert_eq!(store_state(directory.path()), corrupt);
    assert!(record_ids::<AssessmentRecord>(&store, &run_id)
        .expect("ids list")
        .is_empty());
}
