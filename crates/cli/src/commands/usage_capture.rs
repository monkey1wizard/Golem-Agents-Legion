//! Shared accounting capture for pipeline attempts and explicit collections.
//!
//! Every path that publishes a usage snapshot goes through this module, so the
//! evidence and the snapshot that lists it are written the same way everywhere.
//! Evidence is published before the snapshot that names it. A failure returns an
//! error to the caller, which reports it. An attempt outcome never depends on it.
//!
//! The module depends only on the `dispatch` and `pipeline` crates and `std`, so
//! integration tests can include it directly.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use dispatch::dispatch::DispatchQuota;
use dispatch::quota::{QuotaObservation, QuotaSnapshot};
use dispatch::usage::{Availability, UsageObservation};
use pipeline::usage::binding::{RunIdentity, RunManifest, RUN_MANIFEST_VERSION};
use pipeline::usage::quota::{
    publish_observation, publish_revision, return_reference, QuotaRecordError, QuotaRevision,
};
use pipeline::usage::reconcile::{
    reconcile, ClockDomain, ElapsedInterval, ObservationRecord, ReconcileError, ReconcileInput,
};
use pipeline::usage::store::{Publication, StoreError, UsageStore, MAX_PAGE_LIMIT};
use pipeline::usage::{
    digest_bytes, SnapshotEvidence, StoredRecord, UsageSnapshot, RECORD_SCHEMA_VERSION,
};
use thiserror::Error;

#[derive(Default)]
pub(crate) struct AttemptAttribution {
    pub configured_model: Option<String>,
    pub effort: Option<String>,
    pub observed_model: Option<String>,
    pub observed_effort: Option<String>,
    pub role: Option<String>,
    pub phase: String,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub route_source: Option<String>,
    pub one_shot_override: Option<bool>,
    pub source_plan: Option<std::path::PathBuf>,
}

fn ensure_run(
    common_dir: &Path,
    workdir: &Path,
    run_id: &str,
    plan_id: &str,
    source_plan: Option<&Path>,
) -> Result<
    (
        pipeline::report::EvidenceStore,
        pipeline::report::DesignRosterVersion,
    ),
    String,
> {
    let evidence_store =
        pipeline::report::EvidenceStore::open(common_dir).map_err(|error| error.to_string())?;
    let lock_dir = common_dir.join("gal/evidence/v1");
    fs::create_dir_all(&lock_dir).map_err(|error| error.to_string())?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_dir.join(".run-lock"))
        .map_err(|error| error.to_string())?;
    fs2::FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
    let roster;
    match evidence_store.read(run_id, "run") {
        Ok(record) => {
            return Ok((
                evidence_store,
                pipeline::report::DesignRosterVersion {
                    design_roster_version: record.content["design_roster_version"]
                        .as_str()
                        .map(str::to_owned),
                    reason: record.content["design_roster_reason"]
                        .as_str()
                        .map(str::to_owned),
                },
            ))
        }
        Err(StoreError::NotFound(_)) => {
            roster = pipeline::report::read_design_roster_version(workdir)
                .map_err(|error| error.to_string())?;
            let source = source_plan.map(|path| match fs::read(path) {
                Ok(bytes) => serde_json::json!({"path": path, "sha256": digest_bytes(&bytes)}),
                Err(error) => {
                    serde_json::json!({"path": path, "sha256": null, "reason": error.to_string()})
                }
            });
            let content = serde_json::json!({
                "plan_id": plan_id, "source_plan": source,
                "design_roster_version": roster.design_roster_version,
                "design_roster_reason": roster.reason
            });
            let record = pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: "run".into(),
                operation_id: run_id.into(),
                run_id: run_id.into(),
                plan_generation: Some(plan_id.into()),
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "run".into(),
                source_kind: "run".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: unix_ms_now(),
                content_hash: digest_bytes(
                    &serde_json::to_vec(&content).map_err(|error| error.to_string())?,
                ),
                content,
            };
            evidence_store
                .publish(&record)
                .map_err(|error| error.to_string())?;
        }
        Err(error) => return Err(error.to_string()),
    }
    Ok((evidence_store, roster))
}

pub(crate) fn expect_attempt(
    common_dir: &Path,
    workdir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    phase: &str,
    source_plan: Option<&Path>,
) -> Result<(), String> {
    let (store, roster) = ensure_run(common_dir, workdir, run_id, plan_id, source_plan)?;
    let content = serde_json::json!({"status": "expected", "reason": "attempt result pending",
        "design_roster_version": roster.design_roster_version, "design_roster_reason": roster.reason});
    let record = pipeline::report::EvidenceRecord {
        schema_version: 1,
        event_id: format!("expected-{attempt_id}"),
        operation_id: attempt_id.into(),
        run_id: run_id.into(),
        plan_generation: Some(plan_id.into()),
        task_id: None,
        attempt_id: Some(attempt_id.into()),
        parent_attempt_id: None,
        phase: phase.into(),
        source_kind: "attempt-expected".into(),
        source_version: "1".into(),
        recorded_at_unix_ms: unix_ms_now(),
        content_hash: digest_bytes(
            &serde_json::to_vec(&content).map_err(|error| error.to_string())?,
        ),
        content,
    };
    store.publish(&record).map_err(|error| error.to_string())?;
    Ok(())
}

/// Proof that the caller holds the plan operation custody. The pipeline driver
/// implements it for its custody token, so this module stays free of CLI types.
pub(crate) trait HoldsCustody {}

/// Source version of a required attempt publication. The v1 record stays what
/// direct dispatch and invoke publish.
pub(crate) const REQUIRED_EXPECTED_VERSION: &str = "2";
const DISPOSITION_VERSION: &str = "1";
const BINDING_VERSION: &str = "1";
/// Largest number of manifests one chain read walks before it refuses.
const MAX_CHAIN_SCAN: usize = 20_000;

/// Text of a path with one separator style and no verbatim prefix, so the same
/// location always binds to the same digest and the same recorded value.
pub(crate) fn evidence_path_text(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    text.strip_prefix("//?/").unwrap_or(&text).to_owned()
}

/// Namespace of the required evidence of one plan that holds no pin. It binds the
/// Git common directory, the worktree and the paired prompt, and nothing that changes
/// while the plan runs.
pub(crate) fn plan_evidence_run_id(common_dir: &Path, worktree: &Path, prompt: &Path) -> String {
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = format!(
        "gal-plan-evidence/v1\0{}\0{}\0{}",
        evidence_path_text(&canonical(common_dir)),
        evidence_path_text(&canonical(worktree)),
        evidence_path_text(&canonical(prompt)),
    );
    format!("plan-evidence-{}", digest_bytes(text.as_bytes()))
}

/// Identity of one required chain: one plan, scope, phase and run.
#[derive(Debug, Clone)]
pub(crate) struct ChainKey {
    pub common_dir: std::path::PathBuf,
    pub worktree: String,
    pub prompt: String,
    pub plan_scope: String,
    pub run_id: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub phase: String,
}

/// Facts bound into every event of a chain at the moment it is published.
#[derive(Debug, Clone)]
pub(crate) struct ChainFacts {
    pub prompt_sha256: String,
    pub commit: String,
    pub profile: String,
}

fn text_field<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn event_sequence(record: &pipeline::report::EvidenceRecord) -> Option<u64> {
    record.content.get("sequence")?.as_u64()
}

fn is_required_expected(record: &pipeline::report::EvidenceRecord) -> bool {
    record.source_kind == "attempt-expected" && record.source_version == REQUIRED_EXPECTED_VERSION
}

fn is_disposition(record: &pipeline::report::EvidenceRecord) -> bool {
    record.source_kind == "route-disposition"
}

/// Events of every chain of one plan in one run, grouped by scope and phase and
/// ordered by sequence. Every chain is verified before it is returned.
pub(crate) type PlanChains = BTreeMap<(String, String), Vec<pipeline::report::EvidenceRecord>>;

/// Reads every required event of one plan from one run. Pages through the whole
/// manifest list, so no page limit hides a newer obligation. Any unreadable,
/// foreign, misbound or inconsistent record refuses the read.
pub(crate) fn read_plan_chains(
    store: &pipeline::report::EvidenceStore,
    run_id: &str,
    worktree: &str,
    prompt: &str,
    plan_scope: &str,
) -> Result<PlanChains, String> {
    read_plan_chains_bounded(store, run_id, worktree, prompt, plan_scope, MAX_CHAIN_SCAN)
}

/// Same read with an explicit bound on the manifests it walks.
pub(crate) fn read_plan_chains_bounded(
    store: &pipeline::report::EvidenceStore,
    run_id: &str,
    worktree: &str,
    prompt: &str,
    plan_scope: &str,
    max_scan: usize,
) -> Result<PlanChains, String> {
    let mut chains: PlanChains = BTreeMap::new();
    let mut after: Option<String> = None;
    let mut scanned = 0usize;
    loop {
        let page = store
            .list_page(run_id, after.as_deref(), MAX_PAGE_LIMIT)
            .map_err(|error| format!("evidence listing failed: {error}"))?;
        for entry in &page.entries {
            scanned += 1;
            if scanned > max_scan {
                return Err("evidence chain overflow: too many records".into());
            }
            if !(entry.record_id.starts_with("expected-") || entry.record_id.starts_with("route-"))
            {
                continue;
            }
            let record = store.read(run_id, &entry.record_id).map_err(|error| {
                format!("evidence record {} unreadable: {error}", entry.record_id)
            })?;
            let relevant = (record.source_kind == "attempt-expected"
                && record.source_version != "1")
                || record.source_kind == "route-disposition";
            if !relevant {
                continue;
            }
            if record.source_kind == "attempt-expected"
                && record.source_version != REQUIRED_EXPECTED_VERSION
            {
                return Err(format!(
                    "evidence record {} has unknown expected version",
                    record.event_id
                ));
            }
            if is_disposition(&record) && record.source_version != DISPOSITION_VERSION {
                return Err(format!(
                    "evidence record {} has unknown disposition version",
                    record.event_id
                ));
            }
            if digest_bytes(
                &serde_json::to_vec(&record.content).map_err(|error| error.to_string())?,
            ) != record.content_hash
            {
                return Err(format!(
                    "evidence record {} content digest mismatch",
                    record.event_id
                ));
            }
            let content = &record.content;
            if text_field(content, "canonical_worktree") != Some(worktree)
                || text_field(content, "canonical_prompt_path") != Some(prompt)
                || text_field(content, "plan_scope") != Some(plan_scope)
                || record.run_id != run_id
            {
                return Err(format!(
                    "evidence record {} is bound to another plan or run",
                    record.event_id
                ));
            }
            let Some(scope_id) = text_field(content, "scope_id") else {
                return Err(format!("evidence record {} has no scope", record.event_id));
            };
            if record.task_id.as_deref() != Some(scope_id) {
                return Err(format!(
                    "evidence record {} task differs from its scope",
                    record.event_id
                ));
            }
            chains
                .entry((scope_id.to_owned(), record.phase.clone()))
                .or_default()
                .push(record);
        }
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    for events in chains.values_mut() {
        events.sort_by_key(|record| event_sequence(record).unwrap_or(0));
        verify_chain(events)?;
    }
    Ok(chains)
}

/// Digest of the in-conversation authority of a no-routing phase. The producer and the
/// consumer both derive it from the facts bound into the record.
pub(crate) fn text_authority_sha256(
    prompt_sha256: &str,
    scope_id: &str,
    phase: &str,
    commit: &str,
) -> String {
    digest_bytes(
        format!(
            "gal-text-authority/v1\0{prompt_sha256}\0{scope_id}\0{phase}\0{commit}\0no-routing"
        )
        .as_bytes(),
    )
}

/// Result section a no-routing phase writes its result into.
pub(crate) fn text_result_section(phase: &str) -> &'static str {
    match phase {
        "test" => "Test Results",
        "audit" | "finalize-review" => "Review Results",
        "implement" => "Status",
        _ => "Research",
    }
}

/// A positive Text disposition must carry the authority and the result binding that
/// its own bound facts derive, not only the chain shape.
fn verify_text_disposition(record: &pipeline::report::EvidenceRecord) -> Result<(), String> {
    let content = &record.content;
    let bad = |what: &str| format!("text disposition {} {what}", record.event_id);
    if text_field(content, "reason") != Some("no-routing")
        || text_field(content, "resolved_mode") != Some("text")
        || !content["effective_route"].is_null()
        || !content["route_sha256"].is_null()
        || !content["accepted_evidence_ref"].is_null()
    {
        return Err(bad("is not a positive no-routing disposition"));
    }
    let scope_id = text_field(content, "scope_id").unwrap_or("");
    let commit = text_field(content, "commit").unwrap_or("");
    let expected_authority = text_authority_sha256(
        text_field(content, "prompt_sha256").unwrap_or(""),
        scope_id,
        &record.phase,
        commit,
    );
    if text_field(content, "authority_sha256") != Some(expected_authority.as_str()) {
        return Err(bad("authority digest does not match its bound facts"));
    }
    let binding = &content["result_binding"];
    if text_field(binding, "task_id") != Some(scope_id)
        || text_field(binding, "phase") != Some(record.phase.as_str())
        || text_field(binding, "commit") != Some(commit)
        || text_field(binding, "result_section") != Some(text_result_section(&record.phase))
    {
        return Err(bad("result binding does not match its scope"));
    }
    Ok(())
}

/// Attempt ids of the legacy v1 expected records of one run. Those records are what
/// direct dispatch and invoke publish. A gate that requires v2 refuses an attempt that
/// only a v1 record announces.
pub(crate) fn legacy_expected_attempts(
    store: &pipeline::report::EvidenceStore,
    run_id: &str,
) -> Result<BTreeSet<String>, String> {
    let mut found = BTreeSet::new();
    let mut after: Option<String> = None;
    let mut scanned = 0usize;
    loop {
        let page = store
            .list_page(run_id, after.as_deref(), MAX_PAGE_LIMIT)
            .map_err(|error| format!("evidence listing failed: {error}"))?;
        for entry in &page.entries {
            scanned += 1;
            if scanned > MAX_CHAIN_SCAN {
                return Err("evidence chain overflow: too many records".into());
            }
            if !entry.record_id.starts_with("expected-") {
                continue;
            }
            let record = store.read(run_id, &entry.record_id).map_err(|error| {
                format!("evidence record {} unreadable: {error}", entry.record_id)
            })?;
            if record.source_kind == "attempt-expected" && record.source_version == "1" {
                if let Some(attempt) = record.attempt_id {
                    found.insert(attempt);
                }
            }
        }
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(found)
}

/// Checks that one chain is gap free, unforked and fully linked, and that every
/// provider disposition names exactly one earlier expected event.
pub(crate) fn verify_chain(events: &[pipeline::report::EvidenceRecord]) -> Result<(), String> {
    let mut last_expected: Option<&str> = None;
    let mut claimed: BTreeSet<&str> = BTreeSet::new();
    let mut scope: Option<(&str, &str)> = None;
    for (index, record) in events.iter().enumerate() {
        let content = &record.content;
        let sequence = event_sequence(record)
            .ok_or_else(|| format!("evidence record {} has no sequence", record.event_id))?;
        if sequence != index as u64 + 1 {
            return Err(format!(
                "evidence chain sequence gap, duplicate or fork at {}",
                record.event_id
            ));
        }
        let kind = text_field(content, "scope_kind").unwrap_or("");
        if !matches!(kind, "task" | "lifecycle") {
            return Err(format!(
                "evidence record {} scope kind invalid",
                record.event_id
            ));
        }
        let this_scope = (kind, text_field(content, "scope_id").unwrap_or(""));
        match scope {
            None => scope = Some(this_scope),
            Some(first) if first != this_scope => return Err("evidence chain mixes scopes".into()),
            _ => {}
        }
        let previous = if index > 0 {
            Some(events[index - 1].event_id.as_str())
        } else {
            None
        };
        if content.get("previous_event_id").and_then(|v| v.as_str()) != previous
            || (index == 0 && !content["previous_event_id"].is_null())
        {
            return Err(format!(
                "evidence record {} has a wrong predecessor",
                record.event_id
            ));
        }
        if is_required_expected(record) {
            if content["required"] != true || record.attempt_id.is_none() {
                return Err(format!(
                    "expected record {} is not required",
                    record.event_id
                ));
            }
            if content
                .get("previous_expected_event_id")
                .and_then(|v| v.as_str())
                != last_expected
                || (last_expected.is_none() && !content["previous_expected_event_id"].is_null())
            {
                return Err(format!(
                    "expected record {} has a wrong expected predecessor",
                    record.event_id
                ));
            }
            last_expected = Some(record.event_id.as_str());
        } else if is_disposition(record) {
            let kind = text_field(content, "kind").unwrap_or("");
            let expected_link = content.get("expected_event_id").and_then(|v| v.as_str());
            match kind {
                "provider_dispatch" => {
                    let target = expected_link.ok_or_else(|| {
                        format!("disposition {} names no expected event", record.event_id)
                    })?;
                    let known = events[..index].iter().any(|candidate| {
                        is_required_expected(candidate)
                            && candidate.event_id == target
                            && candidate.attempt_id == record.attempt_id
                    });
                    if content["required"] != true || !known || !claimed.insert(target) {
                        return Err(format!(
                            "disposition {} does not pair one earlier expected event",
                            record.event_id
                        ));
                    }
                }
                "text_dispatch" | "documentation_checkpoint" => {
                    if content["required"] != false
                        || expected_link.is_some()
                        || record.attempt_id.is_some()
                    {
                        return Err(format!(
                            "non-model disposition {} claims a model attempt",
                            record.event_id
                        ));
                    }
                    if kind == "text_dispatch" {
                        verify_text_disposition(record)?;
                    }
                }
                _ => {
                    return Err(format!(
                        "disposition {} has an unknown kind",
                        record.event_id
                    ))
                }
            }
        } else {
            return Err(format!("unexpected record {} in chain", record.event_id));
        }
    }
    Ok(())
}

/// The newest required expected event of a verified chain and the provider
/// disposition that pairs with it, when there is one.
pub(crate) fn latest_required(
    events: &[pipeline::report::EvidenceRecord],
) -> Option<(
    &pipeline::report::EvidenceRecord,
    Option<&pipeline::report::EvidenceRecord>,
)> {
    let expected = events
        .iter()
        .rev()
        .find(|record| is_required_expected(record))?;
    let disposition = events.iter().find(|record| {
        is_disposition(record)
            && record
                .content
                .get("expected_event_id")
                .and_then(|v| v.as_str())
                == Some(expected.event_id.as_str())
    });
    Some((expected, disposition))
}

#[allow(clippy::too_many_arguments)]
fn chain_record(
    key: &ChainKey,
    facts: &ChainFacts,
    event_id: String,
    attempt_id: Option<&str>,
    source_kind: &str,
    source_version: &str,
    mut content: serde_json::Map<String, serde_json::Value>,
    sequence: u64,
    previous: Option<&str>,
) -> Result<pipeline::report::EvidenceRecord, String> {
    content.insert("canonical_worktree".into(), key.worktree.clone().into());
    content.insert("canonical_prompt_path".into(), key.prompt.clone().into());
    content.insert("plan_scope".into(), key.plan_scope.clone().into());
    content.insert("scope_kind".into(), key.scope_kind.clone().into());
    content.insert("scope_id".into(), key.scope_id.clone().into());
    content.insert("prompt_sha256".into(), facts.prompt_sha256.clone().into());
    content.insert("commit".into(), facts.commit.clone().into());
    content.insert("profile".into(), facts.profile.clone().into());
    content.insert("sequence".into(), sequence.into());
    content.insert("previous_event_id".into(), previous.into());
    let content = serde_json::Value::Object(content);
    Ok(pipeline::report::EvidenceRecord {
        schema_version: 1,
        event_id: event_id.clone(),
        operation_id: attempt_id.map_or_else(|| event_id.clone(), str::to_owned),
        run_id: key.run_id.clone(),
        plan_generation: Some(key.plan_scope.clone()),
        task_id: Some(key.scope_id.clone()),
        attempt_id: attempt_id.map(str::to_owned),
        parent_attempt_id: None,
        phase: key.phase.clone(),
        source_kind: source_kind.into(),
        source_version: source_version.into(),
        recorded_at_unix_ms: unix_ms_now(),
        content_hash: digest_bytes(
            &serde_json::to_vec(&content).map_err(|error| error.to_string())?,
        ),
        content,
    })
}

type OpenChain = (
    pipeline::report::EvidenceStore,
    Vec<pipeline::report::EvidenceRecord>,
);

fn open_chain(key: &ChainKey, workdir: &Path) -> Result<OpenChain, String> {
    let (store, _) = ensure_run(
        &key.common_dir,
        workdir,
        &key.run_id,
        &key.plan_scope,
        Some(Path::new(&key.prompt)),
    )?;
    let mut chains = read_plan_chains(
        &store,
        &key.run_id,
        &key.worktree,
        &key.prompt,
        &key.plan_scope,
    )?;
    let events = chains
        .remove(&(key.scope_id.clone(), key.phase.clone()))
        .unwrap_or_default();
    if let Some(first) = events.first() {
        if text_field(&first.content, "scope_kind") != Some(key.scope_kind.as_str()) {
            return Err("evidence chain scope kind differs".into());
        }
    }
    Ok((store, events))
}

/// Route facts published with a provider obligation.
pub(crate) struct ProviderRoute {
    pub resolved_mode: String,
    pub host_identity: Option<String>,
    pub effective_route: Option<serde_json::Value>,
    pub route_sha256: Option<String>,
    pub reason: String,
}

/// Publishes the required expected event and then its provider disposition, in one
/// chain, before any backend or host attempt starts. Either failure means the caller
/// launches nothing. An expected event without its disposition stays incomplete.
pub(crate) fn publish_provider_attempt(
    _custody: &impl HoldsCustody,
    key: &ChainKey,
    facts: &ChainFacts,
    workdir: &Path,
    attempt_id: &str,
    route: &ProviderRoute,
) -> Result<(), String> {
    let (store, events) = open_chain(key, workdir)?;
    let sequence = events.len() as u64 + 1;
    let previous = events.last().map(|record| record.event_id.as_str());
    let previous_expected = events
        .iter()
        .rev()
        .find(|record| is_required_expected(record))
        .map(|record| record.event_id.as_str());
    let expected_id = format!("expected-{attempt_id}");
    let mut content = serde_json::Map::new();
    content.insert("status".into(), "expected".into());
    content.insert("reason".into(), "attempt result pending".into());
    content.insert("required".into(), true.into());
    content.insert("dispatch_mode".into(), route.resolved_mode.clone().into());
    content.insert("host_identity".into(), route.host_identity.clone().into());
    content.insert(
        "previous_expected_event_id".into(),
        previous_expected.into(),
    );
    let expected = chain_record(
        key,
        facts,
        expected_id.clone(),
        Some(attempt_id),
        "attempt-expected",
        REQUIRED_EXPECTED_VERSION,
        content,
        sequence,
        previous,
    )?;
    match store
        .publish(&expected)
        .map_err(|error| error.to_string())?
    {
        Publication::Published => {}
        Publication::Replayed => {
            return Err(format!(
                "expected attempt {attempt_id} was already published"
            ))
        }
    }
    let mut content = serde_json::Map::new();
    content.insert("schema_version".into(), 1.into());
    content.insert("record_kind".into(), "route_disposition".into());
    content.insert("kind".into(), "provider_dispatch".into());
    content.insert("required".into(), true.into());
    content.insert("reason".into(), route.reason.clone().into());
    content.insert("resolved_mode".into(), route.resolved_mode.clone().into());
    content.insert(
        "effective_route".into(),
        route.effective_route.clone().into(),
    );
    content.insert("route_sha256".into(), route.route_sha256.clone().into());
    content.insert("expected_event_id".into(), expected_id.clone().into());
    content.insert("authority_sha256".into(), serde_json::Value::Null);
    content.insert("result_binding".into(), serde_json::Value::Null);
    content.insert("accepted_evidence_ref".into(), serde_json::Value::Null);
    let disposition = chain_record(
        key,
        facts,
        format!("route-{attempt_id}"),
        Some(attempt_id),
        "route-disposition",
        DISPOSITION_VERSION,
        content,
        sequence + 1,
        Some(&expected_id),
    )?;
    store
        .publish(&disposition)
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Non-model disposition kinds.
pub(crate) enum NonModelDisposition {
    /// A genuine no-routing phase run in the conversation.
    Text {
        authority_sha256: String,
        result_binding: serde_json::Value,
    },
    /// A documentation task whose accepted evidence stands in for a model attempt.
    Documentation {
        accepted_evidence_ref: serde_json::Value,
    },
}

/// Publishes a non-required disposition into the chain. It never pairs with an
/// expected event and never hides, satisfies or resets an earlier required obligation.
/// A text disposition also needs every earlier required obligation of the chain to be
/// complete. An identical record already published counts as published.
pub(crate) fn publish_non_model_disposition(
    _custody: &impl HoldsCustody,
    key: &ChainKey,
    facts: &ChainFacts,
    workdir: &Path,
    operation_token: &str,
    disposition: &NonModelDisposition,
) -> Result<(), String> {
    let (store, events) = open_chain(key, workdir)?;
    let event_id = format!("route-{operation_token}");
    if events.iter().any(|record| record.event_id == event_id) {
        return Ok(());
    }
    if matches!(disposition, NonModelDisposition::Text { .. }) {
        let paired: BTreeSet<&str> = events
            .iter()
            .filter(|record| is_disposition(record))
            .filter_map(|record| record.content.get("expected_event_id")?.as_str())
            .collect();
        if events.iter().any(|record| {
            is_required_expected(record) && !paired.contains(record.event_id.as_str())
        }) {
            return Err("an earlier required attempt is incomplete".into());
        }
    }
    let mut content = serde_json::Map::new();
    content.insert("schema_version".into(), 1.into());
    content.insert("record_kind".into(), "route_disposition".into());
    content.insert("required".into(), false.into());
    content.insert("effective_route".into(), serde_json::Value::Null);
    content.insert("route_sha256".into(), serde_json::Value::Null);
    content.insert("expected_event_id".into(), serde_json::Value::Null);
    match disposition {
        NonModelDisposition::Text {
            authority_sha256,
            result_binding,
        } => {
            content.insert("kind".into(), "text_dispatch".into());
            content.insert("reason".into(), "no-routing".into());
            content.insert("resolved_mode".into(), "text".into());
            content.insert("authority_sha256".into(), authority_sha256.clone().into());
            content.insert("result_binding".into(), result_binding.clone());
            content.insert("accepted_evidence_ref".into(), serde_json::Value::Null);
        }
        NonModelDisposition::Documentation {
            accepted_evidence_ref,
        } => {
            content.insert("kind".into(), "documentation_checkpoint".into());
            content.insert("reason".into(), "documentation-accepted".into());
            content.insert("resolved_mode".into(), "documentation".into());
            content.insert("authority_sha256".into(), serde_json::Value::Null);
            content.insert("result_binding".into(), serde_json::Value::Null);
            content.insert(
                "accepted_evidence_ref".into(),
                accepted_evidence_ref.clone(),
            );
        }
    }
    let record = chain_record(
        key,
        facts,
        event_id,
        None,
        "route-disposition",
        DISPOSITION_VERSION,
        content,
        events.len() as u64 + 1,
        events.last().map(|record| record.event_id.as_str()),
    )?;
    store.publish(&record).map_err(|error| error.to_string())?;
    Ok(())
}

/// Immutable record that ties a pinned run to the fixed namespace of its plan, so a
/// reader of the fixed namespace finds the pinned chains.
pub(crate) fn publish_pin_binding(
    _custody: &impl HoldsCustody,
    key: &ChainKey,
    workdir: &Path,
    pinned_run_id: &str,
) -> Result<(), String> {
    let fixed = fixed_chain_run(key);
    let (store, _) = ensure_run(
        &key.common_dir,
        workdir,
        &fixed,
        &key.plan_scope,
        Some(Path::new(&key.prompt)),
    )?;
    let event_id = format!("pinned-{}", digest_bytes(pinned_run_id.as_bytes()));
    let content = serde_json::json!({
        "canonical_worktree": key.worktree, "canonical_prompt_path": key.prompt,
        "plan_scope": key.plan_scope, "pinned_run_id": pinned_run_id
    });
    let record = pipeline::report::EvidenceRecord {
        schema_version: 1,
        event_id: event_id.clone(),
        operation_id: event_id,
        run_id: fixed,
        plan_generation: Some(key.plan_scope.clone()),
        task_id: None,
        attempt_id: None,
        parent_attempt_id: None,
        phase: "binding".into(),
        source_kind: "pipeline-run-binding".into(),
        source_version: BINDING_VERSION.into(),
        recorded_at_unix_ms: 0,
        content_hash: digest_bytes(
            &serde_json::to_vec(&content).map_err(|error| error.to_string())?,
        ),
        content,
    };
    store
        .publish(&record)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Fixed namespace of the plan a chain key belongs to.
pub(crate) fn fixed_chain_run(key: &ChainKey) -> String {
    plan_evidence_run_id(
        &key.common_dir,
        Path::new(&key.worktree),
        Path::new(&key.prompt),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinHistory {
    pub canonical_worktree: String,
    pub canonical_prompt_path: String,
    pub plan_scope: String,
    pub run_id: String,
    pub host: String,
    pub dispatch_mode: String,
    pub effective_from_unix: u64,
    pub effective_until_unix: u64,
    pub source_receipt_sha256: Option<String>,
}

fn parse_pin_history(value: &serde_json::Value) -> Option<PinHistory> {
    let field = |name| text_field(value, name).map(str::to_owned);
    let source_receipt_sha256 = match value.get("source_receipt_sha256") {
        None => None,
        Some(value) => Some(value.as_str()?.to_owned()),
    };
    Some(PinHistory {
        canonical_worktree: field("canonical_worktree")?,
        canonical_prompt_path: field("canonical_prompt_path")?,
        plan_scope: field("plan_scope")?,
        run_id: field("run_id")?,
        host: field("host")?,
        dispatch_mode: field("dispatch_mode")?,
        effective_from_unix: value.get("effective_from_unix")?.as_u64()?,
        effective_until_unix: value.get("effective_until_unix")?.as_u64()?,
        source_receipt_sha256,
    })
}

fn pin_history_id(record: &PinHistory) -> String {
    let key = serde_json::to_vec(&(
        &record.run_id,
        record.effective_from_unix,
        &record.host,
        &record.dispatch_mode,
    ))
    .expect("history key serializes");
    format!("pinhist-{}", digest_bytes(&key))
}

pub(crate) fn read_pin_history(
    store: &pipeline::report::EvidenceStore,
    fixed_run_id: &str,
    worktree: &str,
    prompt: &str,
    plan_scope: &str,
    run_id: &str,
) -> Result<Vec<PinHistory>, String> {
    let mut history = Vec::new();
    let mut after = None;
    let mut scanned = 0;
    loop {
        let page = store
            .list_page(fixed_run_id, after.as_deref(), MAX_PAGE_LIMIT)
            .map_err(|e| e.to_string())?;
        for entry in &page.entries {
            scanned += 1;
            if scanned > MAX_CHAIN_SCAN {
                return Err("pin history overflow".into());
            }
            if !entry.record_id.starts_with("pinhist-") {
                continue;
            }
            let record = store
                .read(fixed_run_id, &entry.record_id)
                .map_err(|e| format!("pin history unreadable: {e}"))?;
            let item = parse_pin_history(&record.content).ok_or("pin history malformed")?;
            if record.source_kind != "pipeline-pin-history"
                || record.source_version != "1"
                || record.run_id != fixed_run_id
                || record.event_id != entry.record_id
                || pin_history_id(&item) != record.event_id
                || digest_bytes(&serde_json::to_vec(&record.content).map_err(|e| e.to_string())?)
                    != record.content_hash
                || item.canonical_worktree != worktree
                || item.canonical_prompt_path != prompt
                || item.plan_scope != plan_scope
                || item.run_id.is_empty()
                || !matches!(item.host.as_str(), "none" | "claude" | "codex")
                || !matches!(item.dispatch_mode.as_str(), "routed" | "host-subagent")
                || (item.host == "none" && item.dispatch_mode == "host-subagent")
                || item.effective_from_unix >= item.effective_until_unix
            {
                return Err(format!(
                    "pin history {} is malformed or misbound",
                    entry.record_id
                ));
            }
            if item.run_id == run_id {
                history.push(item);
            }
        }
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    history.sort_by_key(|item| item.effective_from_unix);
    let mut end = 0;
    for item in &history {
        if item.effective_from_unix != end {
            return Err("pin history is not contiguous".into());
        }
        end = item.effective_until_unix;
    }
    Ok(history)
}

pub(crate) fn publish_pin_history(
    common_dir: &Path,
    workdir: &Path,
    mut item: PinHistory,
) -> Result<PinHistory, String> {
    let fixed = plan_evidence_run_id(
        common_dir,
        Path::new(&item.canonical_worktree),
        Path::new(&item.canonical_prompt_path),
    );
    let (store, _) = ensure_run(
        common_dir,
        workdir,
        &fixed,
        &item.plan_scope,
        Some(Path::new(&item.canonical_prompt_path)),
    )?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(common_dir.join("gal/evidence/v1/.run-lock"))
        .map_err(|e| e.to_string())?;
    fs2::FileExt::lock_exclusive(&lock).map_err(|e| e.to_string())?;
    let history = read_pin_history(
        &store,
        &fixed,
        &item.canonical_worktree,
        &item.canonical_prompt_path,
        &item.plan_scope,
        &item.run_id,
    )?;
    if let Some(existing) = history
        .iter()
        .find(|entry| entry.effective_from_unix == item.effective_from_unix)
    {
        if existing.host == item.host && existing.dispatch_mode == item.dispatch_mode {
            return Ok(existing.clone());
        }
        return Err("conflicting pin history at the same window start".into());
    }
    let last_end = history.last().map_or(0, |entry| entry.effective_until_unix);
    if item.effective_from_unix != last_end {
        return Err("pin history window is not contiguous".into());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    if item.effective_until_unix <= last_end || item.effective_until_unix > now {
        return Err(format!(
            "pin history boundary {} is invalid; retry after second {last_end}",
            item.effective_until_unix
        ));
    }
    item.effective_from_unix = last_end;
    let mut content = serde_json::json!({
        "canonical_worktree": item.canonical_worktree, "canonical_prompt_path": item.canonical_prompt_path,
        "plan_scope": item.plan_scope, "run_id": item.run_id, "host": item.host,
        "dispatch_mode": item.dispatch_mode, "effective_from_unix": item.effective_from_unix,
        "effective_until_unix": item.effective_until_unix,
    });
    if let Some(digest) = &item.source_receipt_sha256 {
        content["source_receipt_sha256"] = digest.clone().into();
    }
    if parse_pin_history(&content).is_none()
        || item.run_id.is_empty()
        || !matches!(item.host.as_str(), "none" | "claude" | "codex")
        || !matches!(item.dispatch_mode.as_str(), "routed" | "host-subagent")
        || (item.host == "none" && item.dispatch_mode == "host-subagent")
    {
        return Err("invalid pin history".into());
    }
    let event_id = pin_history_id(&item);
    let record = pipeline::report::EvidenceRecord {
        schema_version: 1,
        event_id: event_id.clone(),
        operation_id: event_id,
        run_id: fixed,
        plan_generation: Some(item.plan_scope.clone()),
        task_id: None,
        attempt_id: None,
        parent_attempt_id: None,
        phase: "binding".into(),
        source_kind: "pipeline-pin-history".into(),
        source_version: "1".into(),
        recorded_at_unix_ms: 0,
        content_hash: digest_bytes(&serde_json::to_vec(&content).map_err(|e| e.to_string())?),
        content,
    };
    store.publish(&record).map_err(|e| e.to_string())?;
    Ok(item)
}

/// Runs bound to a plan through its fixed namespace, read from the immutable binding
/// records. A binding of another plan or a malformed binding refuses the read.
pub(crate) fn read_pin_bindings(
    store: &pipeline::report::EvidenceStore,
    fixed_run_id: &str,
    worktree: &str,
    prompt: &str,
    plan_scope: &str,
) -> Result<Vec<String>, String> {
    let mut runs = Vec::new();
    let mut after: Option<String> = None;
    let mut scanned = 0usize;
    loop {
        let page = store
            .list_page(fixed_run_id, after.as_deref(), MAX_PAGE_LIMIT)
            .map_err(|error| format!("evidence listing failed: {error}"))?;
        for entry in &page.entries {
            scanned += 1;
            if scanned > MAX_CHAIN_SCAN {
                return Err("evidence binding overflow".into());
            }
            if !entry.record_id.starts_with("pinned-") {
                continue;
            }
            let record = store
                .read(fixed_run_id, &entry.record_id)
                .map_err(|error| format!("run binding {} unreadable: {error}", entry.record_id))?;
            if record.source_kind != "pipeline-run-binding"
                || record.source_version != BINDING_VERSION
            {
                return Err(format!("run binding {} is malformed", entry.record_id));
            }
            let content = &record.content;
            let pinned = text_field(content, "pinned_run_id").unwrap_or("");
            if text_field(content, "canonical_worktree") != Some(worktree)
                || text_field(content, "canonical_prompt_path") != Some(prompt)
                || text_field(content, "plan_scope") != Some(plan_scope)
                || pinned.is_empty()
                || record.event_id != format!("pinned-{}", digest_bytes(pinned.as_bytes()))
                || digest_bytes(&serde_json::to_vec(content).map_err(|error| error.to_string())?)
                    != record.content_hash
            {
                return Err(format!("run binding {} is misbound", entry.record_id));
            }
            runs.push(pinned.to_owned());
        }
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(runs)
}

#[cfg(test)]
mod pin_history_tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PinHistory, String) {
        let dir = tempfile::tempdir().unwrap();
        let worktree = evidence_path_text(dir.path());
        let prompt = evidence_path_text(&dir.path().join("plan.prompt.md"));
        let fixed = plan_evidence_run_id(dir.path(), Path::new(&worktree), Path::new(&prompt));
        let item = PinHistory {
            canonical_worktree: worktree,
            canonical_prompt_path: prompt,
            plan_scope: "plan".into(),
            run_id: "run-1".into(),
            host: "codex".into(),
            dispatch_mode: "host-subagent".into(),
            effective_from_unix: 0,
            effective_until_unix: 1,
            source_receipt_sha256: None,
        };
        (dir, item, fixed)
    }

    fn read(
        dir: &Path,
        item: &PinHistory,
        fixed: &str,
        run: &str,
    ) -> Result<Vec<PinHistory>, String> {
        let store = pipeline::report::EvidenceStore::open(dir).unwrap();
        read_pin_history(
            &store,
            fixed,
            &item.canonical_worktree,
            &item.canonical_prompt_path,
            &item.plan_scope,
            run,
        )
    }

    fn inject(dir: &Path, fixed: &str, item: &PinHistory, bad_hash: bool) {
        let (store, _) = ensure_run(dir, dir, fixed, &item.plan_scope, None).unwrap();
        let content = serde_json::json!({
            "canonical_worktree": item.canonical_worktree, "canonical_prompt_path": item.canonical_prompt_path,
            "plan_scope": item.plan_scope, "run_id": item.run_id, "host": item.host,
            "dispatch_mode": item.dispatch_mode, "effective_from_unix": item.effective_from_unix,
            "effective_until_unix": item.effective_until_unix,
        });
        let id = pin_history_id(item);
        store
            .publish(&pipeline::report::EvidenceRecord {
                schema_version: 1,
                event_id: id.clone(),
                operation_id: id,
                run_id: fixed.into(),
                plan_generation: Some(item.plan_scope.clone()),
                task_id: None,
                attempt_id: None,
                parent_attempt_id: None,
                phase: "binding".into(),
                source_kind: "pipeline-pin-history".into(),
                source_version: "1".into(),
                recorded_at_unix_ms: 0,
                content_hash: if bad_hash {
                    "bad".into()
                } else {
                    digest_bytes(&serde_json::to_vec(&content).unwrap())
                },
                content,
            })
            .unwrap();
    }

    #[test]
    fn pin_history_content_hash_mismatch() {
        let (dir, item, fixed) = fixture();
        inject(dir.path(), &fixed, &item, true);
        assert!(read(dir.path(), &item, &fixed, &item.run_id).is_err());
    }

    #[test]
    fn pin_history_gap_between_windows() {
        let (dir, mut item, fixed) = fixture();
        inject(dir.path(), &fixed, &item, false);
        item.effective_from_unix = 2;
        item.effective_until_unix = 3;
        inject(dir.path(), &fixed, &item, false);
        assert!(read(dir.path(), &item, &fixed, &item.run_id).is_err());
    }

    #[test]
    fn pin_history_first_window_must_start_at_zero() {
        let (dir, mut item, fixed) = fixture();
        item.effective_from_unix = 1;
        item.effective_until_unix = 2;
        inject(dir.path(), &fixed, &item, false);
        assert!(read(dir.path(), &item, &fixed, &item.run_id).is_err());
    }

    #[test]
    fn pin_history_other_run_is_not_returned() {
        let (dir, item, fixed) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        assert!(read(dir.path(), &item, &fixed, "other").unwrap().is_empty());
    }

    #[test]
    fn pin_history_future_boundary_is_refused() {
        let (dir, mut item, _) = fixture();
        item.effective_until_unix = u64::MAX;
        assert!(publish_pin_history(dir.path(), dir.path(), item).is_err());
    }

    #[test]
    fn pin_history_same_second_is_refused() {
        let (dir, mut item, _) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        item.effective_from_unix = 1;
        item.effective_until_unix = 1;
        assert!(publish_pin_history(dir.path(), dir.path(), item).is_err());
    }

    #[test]
    fn pin_history_retry_reuses_boundary() {
        let (dir, mut item, _) = fixture();
        let original = publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        item.effective_until_unix = u64::MAX;
        assert_eq!(
            publish_pin_history(dir.path(), dir.path(), item).unwrap(),
            original
        );
    }

    #[test]
    fn pin_history_conflicting_host_is_refused() {
        let (dir, mut item, _) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        item.host = "claude".into();
        assert!(publish_pin_history(dir.path(), dir.path(), item).is_err());
    }

    #[test]
    fn pin_history_store_round_trip() {
        let (dir, item, fixed) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        assert_eq!(
            read(dir.path(), &item, &fixed, &item.run_id).unwrap(),
            vec![item]
        );
    }

    #[test]
    fn pin_history_foreign_worktree_is_refused() {
        let (dir, item, fixed) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        let mut foreign = item.clone();
        foreign.canonical_worktree = "foreign".into();
        assert!(read(dir.path(), &foreign, &fixed, &item.run_id).is_err());
    }

    #[test]
    fn pin_history_foreign_prompt_is_refused() {
        let (dir, item, fixed) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        let mut foreign = item.clone();
        foreign.canonical_prompt_path = "foreign".into();
        assert!(read(dir.path(), &foreign, &fixed, &item.run_id).is_err());
    }

    #[test]
    fn pin_history_foreign_plan_scope_is_refused() {
        let (dir, item, fixed) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        let mut foreign = item.clone();
        foreign.plan_scope = "foreign".into();
        assert!(read(dir.path(), &foreign, &fixed, &item.run_id).is_err());
    }

    #[test]
    fn pin_history_freeze_inputs_accepts_record() {
        let (dir, item, fixed) = fixture();
        publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap();
        let snapshot = pipeline::report::freeze_inputs(dir.path(), &fixed).unwrap();
        assert!(snapshot.evidence_ids.contains_key(&pin_history_id(&item)));
    }

    #[test]
    fn pin_history_publish_retry_and_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = evidence_path_text(dir.path());
        let prompt = evidence_path_text(&dir.path().join("plan.prompt.md"));
        let item = PinHistory {
            canonical_worktree: worktree.clone(),
            canonical_prompt_path: prompt.clone(),
            plan_scope: "plan".into(),
            run_id: "run-1".into(),
            host: "codex".into(),
            dispatch_mode: "host-subagent".into(),
            effective_from_unix: 0,
            effective_until_unix: 1,
            source_receipt_sha256: None,
        };
        let fixed = plan_evidence_run_id(dir.path(), Path::new(&worktree), Path::new(&prompt));
        assert_eq!(
            publish_pin_history(dir.path(), dir.path(), item.clone()).unwrap(),
            item
        );
        let mut retry = item.clone();
        retry.effective_until_unix = u64::MAX;
        assert_eq!(
            publish_pin_history(dir.path(), dir.path(), retry).unwrap(),
            item
        );
        let store = pipeline::report::EvidenceStore::open(dir.path()).unwrap();
        assert_eq!(
            read_pin_history(&store, &fixed, &worktree, &prompt, "plan", "run-1").unwrap(),
            vec![item.clone()]
        );
        assert!(
            read_pin_history(&store, &fixed, &worktree, &prompt, "plan", "other")
                .unwrap()
                .is_empty()
        );
        let snapshot = pipeline::report::freeze_inputs(dir.path(), &fixed).unwrap();
        assert!(snapshot.evidence_ids.contains_key(&pin_history_id(&item)));
        for (tree, path, scope) in [
            ("foreign", prompt.as_str(), "plan"),
            (worktree.as_str(), "foreign", "plan"),
            (worktree.as_str(), prompt.as_str(), "foreign"),
        ] {
            assert!(read_pin_history(&store, &fixed, tree, path, scope, "run-1").is_err());
        }
        let mut conflict = item.clone();
        conflict.host = "claude".into();
        assert!(publish_pin_history(dir.path(), dir.path(), conflict).is_err());
        let mut same_second = item;
        same_second.effective_from_unix = 1;
        same_second.effective_until_unix = 1;
        assert!(publish_pin_history(dir.path(), dir.path(), same_second.clone()).is_err());
        same_second.effective_until_unix = u64::MAX;
        assert!(publish_pin_history(dir.path(), dir.path(), same_second).is_err());
    }
}

pub(crate) fn capture_native(
    common_dir: &Path,
    workdir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    attribution: &AttemptAttribution,
    usage: &dispatch::dispatch::DispatchUsage,
) -> Result<(), String> {
    use dispatch::dispatch::UsageCollection;
    use dispatch::executors::UsageCapability;
    let (native_state, native_reasons) = usage.native.completeness();
    let mut reasons = native_reasons.to_vec();
    if usage.collection == UsageCollection::NotAttempted {
        reasons.push("attempt not started or usage collection not attempted".into());
    }
    reasons.extend(usage.reasons.iter().cloned());
    if let UsageCollection::Partial { reason } = &usage.collection {
        reasons.push(reason.clone());
    }
    let source = match &usage.native.capability {
        UsageCapability::Mapped { source_version } => *source_version,
        UsageCapability::Unsupported { reason } => {
            reasons.push(reason.clone());
            "unsupported"
        }
    };
    if usage.native.observations.is_empty() {
        reasons.push("no native usage observations".into());
    }
    for observation in &usage.native.observations {
        for metric in [&observation.tokens.input, &observation.tokens.output] {
            match &metric.count.value {
                Availability::Unavailable { reason }
                | Availability::Partial { reason, .. }
                | Availability::Malformed { reason } => reasons.push(reason.clone()),
                _ => {}
            }
        }
    }
    let state = if native_state == "malformed" || usage.completeness == "malformed" {
        if reasons.is_empty() {
            reasons.push("usage parsing malformed".into());
        }
        "malformed"
    } else if !reasons.is_empty() || native_state != "complete" || usage.completeness != "complete"
    {
        if reasons.is_empty() {
            reasons.push("usage collection incomplete".into());
        }
        "partial"
    } else {
        "complete"
    };
    let mut observations = usage.native.observations.clone();
    for observation in &mut observations {
        let header = LogHeader {
            task_id: attribution.task_id.clone(),
            phase: Some(attribution.phase.clone()),
            session_id: attribution.session_id.clone(),
            actual_model: attribution.configured_model.clone(),
        };
        fill_identity(observation, run_id, plan_id, attempt_id, &header);
    }
    let store = UsageStore::open(common_dir).map_err(|error| error.to_string())?;
    let report = if usage.collection == UsageCollection::NotAttempted || observations.is_empty() {
        None
    } else {
        Some(
            capture_attempt(
                &store,
                run_id,
                &AttemptUsage {
                    attempt_id: attempt_id.into(),
                    observations: observations.clone(),
                    elapsed_ms: usage
                        .elapsed
                        .map(|elapsed| elapsed.as_millis().min(u64::MAX as u128) as u64),
                },
                unix_ms_now(),
            )
            .map_err(|error| error.to_string())?,
        )
    };
    let (evidence_store, roster) = ensure_run(
        common_dir,
        workdir,
        run_id,
        plan_id,
        attribution.source_plan.as_deref(),
    )?;
    let observed_models: BTreeSet<_> = observations
        .iter()
        .filter_map(|o| o.models.observed.as_deref())
        .chain(attribution.observed_model.as_deref())
        .collect();
    let content = serde_json::json!({
        "plan_id": plan_id, "configured_model": attribution.configured_model,
        "configured_model_unknown_reason": attribution.configured_model.is_none().then_some("configured model not recorded"),
        "observed_models": observed_models,
        "observed_model_unknown_reason": observed_models.is_empty().then_some("provider did not report a model"),
        "effort": attribution.effort,
        "effort_unknown_reason": attribution.effort.is_none().then_some("configured effort not recorded"),
        "observed_effort": attribution.observed_effort,
        "observed_effort_unknown_reason": attribution.observed_effort.is_none().then_some("provider did not report effort"),
        "role": {"value": attribution.role, "reason": attribution.role.is_none().then_some("generic invocation has no role")},
        "route_source": attribution.route_source,
        "route_source_unknown_reason": attribution.route_source.is_none().then_some("route source not recorded"),
        "one_shot_override": attribution.one_shot_override,
        "one_shot_override_unknown_reason": attribution.one_shot_override.is_none().then_some("route override not recorded"),
        "completeness": state, "reasons": reasons, "usage_evidence_id": usage.evidence_id,
        "snapshot_id": report.and_then(|report| report.snapshot_id), "stdout_source": stream_diagnostics(usage.stdout_source.as_ref()),
        "stderr_source": stream_diagnostics(usage.stderr_source.as_ref()),
        "design_roster_version": roster.design_roster_version, "design_roster_reason": roster.reason
    });
    let content_hash =
        digest_bytes(&serde_json::to_vec(&content).map_err(|error| error.to_string())?);
    let record = pipeline::report::EvidenceRecord {
        schema_version: 1,
        event_id: format!("usage-{attempt_id}-{}", &content_hash[..16]),
        operation_id: attempt_id.into(),
        run_id: run_id.into(),
        plan_generation: Some(plan_id.into()),
        task_id: attribution.task_id.clone(),
        attempt_id: Some(attempt_id.into()),
        parent_attempt_id: None,
        phase: attribution.phase.clone(),
        source_kind: "attempt-usage".into(),
        source_version: source.into(),
        recorded_at_unix_ms: unix_ms_now(),
        content_hash,
        content,
    };
    let record = match evidence_store.read(run_id, &record.event_id) {
        Ok(previous) if previous.content == record.content => previous,
        Ok(_) => return Err("integrity-failure: usage sidecar content differs".into()),
        Err(StoreError::NotFound(_)) => record,
        Err(error) => return Err(error.to_string()),
    };
    evidence_store
        .publish(&record)
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn stream_diagnostics(source: Option<&dispatch::dispatch::StreamDiagnostics>) -> serde_json::Value {
    source.map_or(serde_json::Value::Null, |source| {
        serde_json::json!({
            "dropped_range": source.dropped_range, "completeness": source.completeness,
            "reasons": source.reasons, "first_output_ms": source.first_output_ms,
            "last_output_ms": source.last_output_ms, "read_error": source.read_error
        })
    })
}

pub(crate) fn read_host_attempt(
    log: &Path,
) -> Option<dispatch::host_attempt_state::HostAttemptState> {
    let text = fs::read_to_string(log).ok()?;
    let attempt_id = text
        .lines()
        .take_while(|line| *line != "---STDOUT---")
        .find_map(|line| line.strip_prefix("attempt_id:"))
        .map(str::trim)?;
    let path = dispatch::host_attempt_state::HostAttemptState::manifest_path_for(
        log.parent()?.parent()?,
        attempt_id,
    )
    .ok()?;
    let state = dispatch::host_attempt_state::HostAttemptState::load(&path, attempt_id).ok()?;
    (state.log_path == log).then_some(state)
}

pub(crate) fn capture_logged_attempt(
    common_dir: &Path,
    workdir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    log: Option<&Path>,
    source_plan: Option<&Path>,
) -> Result<(), String> {
    use dispatch::dispatch::{DispatchUsage, UsageCollection};
    let text = log.map(fs::read_to_string).transpose();
    let read_error = text.as_ref().err().map(ToString::to_string);
    let text = text.ok().flatten().unwrap_or_default();
    let header = LogHeader::read(&text);
    let field = |key: &str| {
        text.lines()
            .take_while(|line| *line != "---STDOUT---")
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "none")
    };
    let phase = header.phase.as_deref().unwrap_or("dispatch");
    let role = dispatch::stage::Phase::from_str(phase)
        .ok()
        .map(|phase| phase.role().to_owned());
    let table = dispatch::routing::load_routing_default();
    let route = role.as_deref().and_then(|role| table.get(role));
    let one_shot = field("route_digest").is_some();
    let mut attribution = AttemptAttribution {
        configured_model: header.actual_model.clone(),
        effort: (!one_shot)
            .then(|| {
                route
                    .filter(|route| Some(&route.model) == header.actual_model.as_ref())
                    .and_then(|route| route.effort.clone())
            })
            .flatten(),
        role,
        phase: phase.into(),
        task_id: (!matches!(phase, "investigate" | "finalize-review"))
            .then_some(header.task_id)
            .flatten(),
        session_id: header.session_id,
        route_source: Some(
            if one_shot {
                "one-shot"
            } else {
                "executor-routing"
            }
            .into(),
        ),
        one_shot_override: Some(one_shot),
        source_plan: source_plan.map(Path::to_path_buf),
        ..Default::default()
    };
    if let Some(state) = log.and_then(read_host_attempt) {
        attribution.configured_model = Some(state.model);
        attribution.effort = state.effort;
        attribution.observed_model = header.actual_model;
        attribution.observed_effort = field("actual_effort").map(str::to_owned);
        attribution.one_shot_override = Some(state.model_source == "explicit-one-shot");
        attribution.route_source = Some(state.model_source);
    }
    let mut usage = DispatchUsage::not_attempted();
    if let Some(executor) = field("executor") {
        if let Some(adapter) = dispatch::executors::get_adapter(executor) {
            let stdout = text
                .split_once("---STDOUT---")
                .map(|(_, tail)| {
                    tail.split_once("---STDERR---")
                        .map_or(tail, |(stdout, _)| stdout)
                })
                .unwrap_or("");
            usage.native = adapter.extract_native_usage(stdout);
        }
    }
    if field("usage_extension").is_some() {
        usage
            .reasons
            .push("native parse sidecar not recorded in executor log".into());
        usage.collection = match field("usage_collection") {
            Some("complete") => UsageCollection::Complete,
            Some("not-attempted") => UsageCollection::NotAttempted,
            other => UsageCollection::Partial {
                reason: other.unwrap_or("usage collection missing").into(),
            },
        };
        if let Some(encoded) = field("usage_observations") {
            match serde_json::from_str(encoded) {
                Ok(observations) => usage.native.observations = observations,
                Err(error) => {
                    usage.completeness = "malformed".into();
                    usage
                        .reasons
                        .push(format!("usage observations malformed: {error}"));
                }
            }
        }
        usage.elapsed = field("usage_elapsed_ms")
            .and_then(|value| value.parse().ok())
            .map(std::time::Duration::from_millis);
        usage.evidence_id = field("usage_evidence").map(str::to_owned);
    } else {
        usage
            .reasons
            .push(read_error.unwrap_or_else(|| "usage block absent or attempt not started".into()));
    }
    capture_native(
        common_dir,
        workdir,
        run_id,
        plan_id,
        attempt_id,
        &attribution,
        &usage,
    )
}

/// Failure of a capture or of a shared snapshot publication.
#[derive(Debug, Error)]
pub(crate) enum CaptureError {
    #[error("the executor log cannot be read: {0}")]
    Log(String),
    #[error("the usage snapshot cannot be encoded: {0}")]
    Encode(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Reconcile(#[from] ReconcileError),
    #[error("observation `{0}` is already recorded with different content")]
    Conflict(String),
    #[error("quota record cannot be stored: {0}")]
    Quota(#[from] QuotaRecordError),
}

/// Usage one attempt wrote to its executor log.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AttemptUsage {
    pub(crate) attempt_id: String,
    pub(crate) observations: Vec<UsageObservation>,
    /// Controller-observed execution time of the attempt, when the log recorded it.
    pub(crate) elapsed_ms: Option<u64>,
}

/// What one capture changed in a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureReport {
    pub(crate) attempt_id: String,
    pub(crate) new_observations: usize,
    pub(crate) run_observations: usize,
    /// `None` when the attempt added nothing new, so no snapshot was published.
    pub(crate) snapshot_id: Option<String>,
    /// Orchestrator cutoff in force after this capture. It never moves backward.
    pub(crate) cutoff_unix_ms: u64,
}

/// Everything the published snapshots of one run already hold.
#[derive(Debug, Default)]
pub(crate) struct RunEvidence {
    pub(crate) observations: BTreeMap<String, ObservationRecord>,
    pub(crate) intervals: Vec<ElapsedInterval>,
    pub(crate) rate_set_digests: BTreeSet<String>,
    pub(crate) cutoff_unix_ms: Option<u64>,
}

/// Current Unix time in milliseconds. A clock before the epoch reads as zero.
pub(crate) fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Reads the usage block of an executor log. A log without the block returns `None`,
/// and so does a block that holds no observations. A malformed block is an error.
///
/// The null identity fields of each observation are filled before it is returned. A value
/// the provider supplied is never replaced.
pub(crate) fn read_attempt_usage(
    log: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
) -> Result<Option<AttemptUsage>, CaptureError> {
    let text = fs::read_to_string(log)
        .map_err(|error| CaptureError::Log(format!("{}: {error}", log.display())))?;
    if !text
        .lines()
        .any(|line| line.starts_with("usage_extension:"))
    {
        return Ok(None);
    }
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name));
    let encoded = field("usage_observations: ")
        .ok_or_else(|| CaptureError::Log("usage_observations is missing".to_owned()))?;
    let mut observations: Vec<UsageObservation> =
        serde_json::from_str(encoded).map_err(|error| {
            CaptureError::Log(format!("usage_observations is not valid JSON: {error}"))
        })?;
    if observations.is_empty() {
        return Ok(None);
    }
    let header = LogHeader::read(&text);
    for observation in &mut observations {
        fill_identity(observation, run_id, plan_id, attempt_id, &header);
    }
    Ok(Some(AttemptUsage {
        attempt_id: attempt_id.to_owned(),
        observations,
        elapsed_ms: field("usage_elapsed_ms: ").and_then(|value| value.parse().ok()),
    }))
}

/// Identity fields that the header of an executor log holds. A `none` value, an empty
/// value, or a missing field reads as `None`.
struct LogHeader {
    task_id: Option<String>,
    phase: Option<String>,
    session_id: Option<String>,
    actual_model: Option<String>,
}

impl LogHeader {
    /// Reads the header, which ends at the stdout marker.
    fn read(text: &str) -> Self {
        let header = |name: &str| {
            text.lines()
                .take_while(|line| *line != "---STDOUT---")
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
                .map(str::trim)
                .filter(|value| !value.is_empty() && *value != "none")
                .map(str::to_owned)
        };
        Self {
            task_id: header("task_id"),
            phase: header("phase"),
            session_id: header("session_id"),
            actual_model: header("actual_model"),
        }
    }
}

/// Fills the null identity fields of one observation from the run, the plan, the attempt,
/// and the log header. The header's `actual_model` fills the configured model only, and
/// never the observed model.
fn fill_identity(
    observation: &mut UsageObservation,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    header: &LogHeader,
) {
    let identity = &mut observation.identity;
    fill_missing(&mut identity.run_id, Some(run_id));
    fill_missing(&mut identity.plan_id, Some(plan_id));
    fill_missing(&mut identity.attempt_id, Some(attempt_id));
    fill_missing(&mut identity.task_id, header.task_id.as_deref());
    fill_missing(&mut identity.phase, header.phase.as_deref());
    fill_missing(&mut identity.session_id, header.session_id.as_deref());
    fill_missing(
        &mut observation.models.configured,
        header.actual_model.as_deref(),
    );
}

/// Sets a field that is still null. A field that already holds a value keeps it.
fn fill_missing(field: &mut Option<String>, value: Option<&str>) {
    if field.is_none() {
        *field = value.map(str::to_owned);
    }
}

/// Lists the record identifiers of one kind in a run, page by page.
pub(crate) fn record_ids<R: StoredRecord>(
    store: &UsageStore,
    run_id: &str,
) -> Result<Vec<String>, StoreError> {
    let mut ids = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = store.list_page::<R>(run_id, after.as_deref(), MAX_PAGE_LIMIT)?;
        ids.extend(page.entries.into_iter().map(|entry| entry.record_id));
        match page.next_after {
            Some(next) => after = Some(next),
            None => return Ok(ids),
        }
    }
}

/// Reads the evidence and snapshot metadata of every snapshot in a run. An observation
/// that two snapshots hold with different content is a conflict, never a choice.
pub(crate) fn read_run_evidence(
    store: &UsageStore,
    run_id: &str,
) -> Result<RunEvidence, CaptureError> {
    let mut evidence = RunEvidence::default();
    for snapshot_id in record_ids::<UsageSnapshot>(store, run_id)? {
        let snapshot: UsageSnapshot = store.read(run_id, &snapshot_id)?;
        evidence.rate_set_digests.extend(snapshot.rate_set_digest);
        let record: SnapshotEvidence = match store.read(run_id, &snapshot_id) {
            Err(StoreError::NotFound(_)) => {
                return Err(StoreError::EvidenceMissing(snapshot_id).into());
            }
            other => other?,
        };
        evidence.cutoff_unix_ms = Some(
            evidence
                .cutoff_unix_ms
                .map_or(record.cutoff_unix_ms, |known| {
                    known.max(record.cutoff_unix_ms)
                }),
        );
        for observation in record.observations {
            match evidence
                .observations
                .entry(observation.observation_id.clone())
            {
                Entry::Vacant(slot) => {
                    slot.insert(observation);
                }
                Entry::Occupied(known) => {
                    if known.get() != &observation {
                        return Err(CaptureError::Conflict(observation.observation_id));
                    }
                }
            }
        }
        for interval in record.intervals {
            if !evidence.intervals.contains(&interval) {
                evidence.intervals.push(interval);
            }
        }
    }
    Ok(evidence)
}

/// Publishes the evidence and then the snapshot that lists its digests.
///
/// The snapshot identifier is a digest of the evidence and the rate set, so identical
/// content has one identifier and publishing it again is a replay.
pub(crate) fn publish_snapshot(
    store: &UsageStore,
    run_id: &str,
    cutoff_unix_ms: u64,
    mut observations: Vec<ObservationRecord>,
    intervals: Vec<ElapsedInterval>,
    rate_set_digest: Option<String>,
) -> Result<(String, Publication), CaptureError> {
    observations.sort_by(|left, right| left.observation_id.cmp(&right.observation_id));
    let reconciled = reconcile(ReconcileInput {
        run_id: run_id.to_owned(),
        cutoff_unix_ms,
        observations: observations.clone(),
        intervals: intervals.clone(),
    })?;
    let mut evidence = SnapshotEvidence {
        schema_version: RECORD_SCHEMA_VERSION,
        snapshot_id: String::new(),
        run_id: run_id.to_owned(),
        cutoff_unix_ms,
        observations,
        intervals,
    };
    let identity = serde_json::to_vec(&(&evidence, &rate_set_digest))
        .map_err(|error| CaptureError::Encode(error.to_string()))?;
    let snapshot_id = format!("snap-{}", digest_bytes(&identity));
    evidence.snapshot_id = snapshot_id.clone();
    let snapshot = reconciled.snapshot(&snapshot_id, rate_set_digest);
    store.publish(&evidence)?;
    let publication = store.publish(&snapshot)?;
    Ok((snapshot_id, publication))
}

/// Merges one attempt's observations and elapsed interval into its run.
///
/// The new snapshot lists every observation of the run, so a later report needs only
/// the latest snapshot. The cutoff never moves backward, so a recovered run keeps the
/// cutoff it was bound to. An attempt that adds nothing publishes nothing.
pub(crate) fn capture_attempt(
    store: &UsageStore,
    run_id: &str,
    usage: &AttemptUsage,
    now_unix_ms: u64,
) -> Result<CaptureReport, CaptureError> {
    let mut evidence = read_run_evidence(store, run_id)?;
    let mut new_observations = 0;
    for (index, observation) in usage.observations.iter().enumerate() {
        let record = ObservationRecord {
            observation_id: format!("{}-{index:04}", usage.attempt_id),
            observation: observation.clone(),
        };
        match evidence.observations.entry(record.observation_id.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(record);
                new_observations += 1;
            }
            Entry::Occupied(known) => {
                if known.get() != &record {
                    return Err(CaptureError::Conflict(record.observation_id));
                }
            }
        }
    }

    // An attempt has one elapsed interval, written by its first capture. A later capture of
    // the same attempt must not stamp a new interval at its own clock time.
    let mut interval_added = false;
    let interval_known = evidence
        .intervals
        .iter()
        .any(|known| known.attempt_id == usage.attempt_id);
    if let (Some(elapsed_ms), false) = (usage.elapsed_ms, interval_known) {
        evidence.intervals.push(ElapsedInterval {
            attempt_id: usage.attempt_id.clone(),
            start_unix_ms: now_unix_ms.saturating_sub(elapsed_ms),
            end_unix_ms: now_unix_ms,
            clock: ClockDomain::Controller,
        });
        interval_added = true;
    }

    let cutoff_unix_ms = evidence
        .cutoff_unix_ms
        .map_or(now_unix_ms, |known| known.max(now_unix_ms));
    let run_observations = evidence.observations.len();
    if new_observations == 0 && !interval_added {
        return Ok(CaptureReport {
            attempt_id: usage.attempt_id.clone(),
            new_observations,
            run_observations,
            snapshot_id: None,
            cutoff_unix_ms: evidence.cutoff_unix_ms.unwrap_or(now_unix_ms),
        });
    }

    let rate_set_digest = match evidence.rate_set_digests.len() {
        1 => evidence.rate_set_digests.iter().next().cloned(),
        _ => None,
    };
    let (snapshot_id, _) = publish_snapshot(
        store,
        run_id,
        cutoff_unix_ms,
        evidence.observations.into_values().collect(),
        evidence.intervals,
        rate_set_digest,
    )?;
    Ok(CaptureReport {
        attempt_id: usage.attempt_id.clone(),
        new_observations,
        run_observations,
        snapshot_id: Some(snapshot_id),
        cutoff_unix_ms,
    })
}

/// Captures the usage block of one attempt log into the run's usage store.
/// Returns `None` when the log carries no usage to capture. The plan identifier fills
/// the observations that name no plan.
pub(crate) fn capture_log(
    common_dir: &Path,
    run_id: &str,
    plan_id: &str,
    attempt_id: &str,
    log: &Path,
) -> Result<Option<CaptureReport>, CaptureError> {
    let Some(usage) = read_attempt_usage(log, run_id, plan_id, attempt_id)? else {
        return Ok(None);
    };
    let store = UsageStore::open(common_dir)?;
    capture_attempt(&store, run_id, &usage, unix_ms_now()).map(Some)
}

/// Run identity of a pipeline attempt, in the form that `gal usage collect` binds. It holds the
/// preflight run, the canonical worktree, and the plan scope, and no host session.
pub(crate) fn pipeline_run_identity(
    run_id: &str,
    canonical_worktree: &str,
    plan_scope: &str,
) -> RunIdentity {
    RunIdentity {
        version: RUN_MANIFEST_VERSION,
        run_id: run_id.to_owned(),
        canonical_worktree: canonical_worktree.to_owned(),
        plan_scope: plan_scope.to_owned(),
        host_session: None,
        host_window: None,
    }
}

const NO_ATTEMPT_REASON: &str =
    "orchestrator usage has no attempt to attach quota to, so no quota reference is recorded";
const NOT_ATTEMPTED_REASON: &str = "the attempt was not launched, so no account was read";
const NO_OBSERVATION_REASON: &str = "the quota read returned no observation";

/// Stores the quota that one return or source read holds, and returns the exact snapshot reference.
///
/// The reference names the attempt's last observation, which is the return's own control query when
/// one ran. Earlier passive observations stay stored as receipts. A storage failure never becomes an
/// error here. It becomes an unavailable snapshot that carries the reason, so no reference dangles.
/// An attempt that already holds a reference keeps it, and a repeated capture writes nothing new.
pub(crate) fn capture_quota(
    store: &UsageStore,
    identity: &RunIdentity,
    attempt_id: Option<&str>,
    quota: &DispatchQuota,
) -> QuotaSnapshot {
    let Some(attempt_id) = attempt_id else {
        return QuotaSnapshot::unavailable(NO_ATTEMPT_REASON);
    };
    match quota {
        DispatchQuota::NotAttempted => QuotaSnapshot::unavailable(NOT_ATTEMPTED_REASON),
        DispatchQuota::UnknownScope { reason } => QuotaSnapshot::unavailable(reason),
        DispatchQuota::Collected { observations } if observations.is_empty() => {
            QuotaSnapshot::unavailable(NO_OBSERVATION_REASON)
        }
        DispatchQuota::Collected { observations } => {
            let manifest = RunManifest::standalone(identity.clone(), attempt_id);
            store_quota(store, &manifest, observations).unwrap_or_else(|error| {
                QuotaSnapshot::unavailable(&format!("quota is not stored: {error}"))
            })
        }
    }
}

fn store_quota(
    store: &UsageStore,
    manifest: &RunManifest,
    observations: &[QuotaObservation],
) -> Result<QuotaSnapshot, CaptureError> {
    let run_id = manifest.identity.run_id.as_str();
    let attempt_id = manifest.attempt_id.as_str();
    let revisions = read_quota_revisions(store, run_id)?;
    // The revision that first listed the attempt names its reference for good.
    // Later revisions only extend the chain, so the reference never moves.
    if let Some(revision) = revisions.iter().find(|revision| {
        revision
            .entries
            .iter()
            .any(|entry| entry.attempt_id == attempt_id)
    }) {
        return Ok(return_reference(store, revision, attempt_id)?);
    }
    let mut reference = None;
    for (index, observation) in observations.iter().enumerate() {
        let observation_id = format!("{attempt_id}-quota-{index:04}");
        let (_, entry) = publish_observation(
            store,
            run_id,
            attempt_id,
            manifest,
            &observation_id,
            observation.clone(),
        )?;
        reference = Some(entry);
    }
    let Some(reference) = reference else {
        return Ok(QuotaSnapshot::unavailable(NO_OBSERVATION_REASON));
    };
    let (_, revision) = publish_revision(store, run_id, revisions.last(), vec![reference])?;
    Ok(return_reference(store, &revision, attempt_id)?)
}

/// Every stored revision of a run, oldest first.
fn read_quota_revisions(
    store: &UsageStore,
    run_id: &str,
) -> Result<Vec<QuotaRevision>, CaptureError> {
    let mut revisions = Vec::new();
    for record_id in record_ids::<QuotaRevision>(store, run_id)? {
        revisions.push(store.read(run_id, &record_id)?);
    }
    revisions.sort_by_key(|revision: &QuotaRevision| revision.revision);
    Ok(revisions)
}

/// Text of one quota snapshot, with the observation it reads from when one is known.
pub(crate) fn quota_text(
    snapshot: &QuotaSnapshot,
    observation: Option<&QuotaObservation>,
) -> String {
    let state = match &snapshot.reference {
        Availability::Reported { value } => format!(
            "reported, revision {}, observation {}",
            value.snapshot_id.as_str(),
            value.observation_digest.as_str()
        ),
        Availability::Partial { value, reason } => format!(
            "partial, revision {}, observation {}. {reason}",
            value.snapshot_id.as_str(),
            value.observation_digest.as_str()
        ),
        Availability::Unsupported { reason } => format!("unsupported. {reason}"),
        Availability::Unavailable { reason } => format!("unavailable. {reason}"),
        Availability::Malformed { reason } => format!("malformed. {reason}"),
    };
    match observation {
        Some(observation) => format!("{state}\n  {}", observation_text(observation)),
        None => state,
    }
}

fn observation_text(observation: &QuotaObservation) -> String {
    let version = observation
        .identity
        .runtime_version
        .as_ref()
        .map_or("not recorded", |version| version.as_str());
    let observed = observation
        .observed_at_unix_ms
        .map_or("not recorded".to_owned(), |ms| format!("{ms} ms"));
    let query = observation
        .query
        .as_ref()
        .map_or("no control query".to_owned(), |query| {
            format!("control query {} in {} ms", query.method, query.duration_ms)
        });
    format!(
        "runtime version {version}, identity {:?}, observed {observed}, collected {} ms, acquisition {}, freshness {:?}, {query}",
        observation.identity.identity_check,
        observation.collected_at_unix_ms,
        acquisition_text(&observation.acquisition),
        observation.freshness,
    )
}

fn acquisition_text(acquisition: &dispatch::quota::Acquisition) -> String {
    use dispatch::quota::Acquisition;
    match acquisition {
        Acquisition::Passive => "passive".to_owned(),
        Acquisition::Queried => "queried".to_owned(),
        Acquisition::Failed { reason } => format!("failed. {reason}"),
        Acquisition::TimedOut { reason } => format!("timed out. {reason}"),
        Acquisition::Unsupported { reason } => format!("unsupported. {reason}"),
    }
}
