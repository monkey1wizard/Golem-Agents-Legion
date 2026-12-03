use super::EvidenceRecord;
use crate::usage::{ManifestPage, Publication, StoreError, UsageStore};
use std::path::Path;

/// Immutable governance events, separate from the usage store.
#[derive(Debug, Clone)]
pub struct EvidenceStore(UsageStore);

impl EvidenceStore {
    pub fn open(common_dir: &Path) -> Result<Self, StoreError> {
        UsageStore::open_with_root(common_dir, ["gal", "evidence", "v1"]).map(Self)
    }
    pub fn publish(&self, record: &EvidenceRecord) -> Result<Publication, StoreError> {
        self.0.publish(record)
    }
    pub fn read(&self, run_id: &str, event_id: &str) -> Result<EvidenceRecord, StoreError> {
        self.0.read(run_id, event_id)
    }
    pub fn list_page(
        &self,
        run_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ManifestPage, StoreError> {
        self.0.list_page::<EvidenceRecord>(run_id, after, limit)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum EvidenceMembership {
    Run,
    Context,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ScopedEvidence {
    pub scope: String,
    pub event_id: String,
    pub digest: String,
    pub membership: EvidenceMembership,
    pub association_basis: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingReference {
    pub source_scope: String,
    pub source_id: String,
    pub reference: String,
    pub reason: String,
    pub remedy: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrozenInputs {
    pub run_id: String,
    pub cutoff_unix_ms: u64,
    pub scoped_evidence: Vec<ScopedEvidence>,
    pub records: Vec<EvidenceRecord>,
    pub missing_references: Vec<MissingReference>,
    pub evidence_ids: std::collections::BTreeMap<String, String>,
    pub usage_evidence_ids: std::collections::BTreeMap<String, String>,
    pub snapshot_ids: std::collections::BTreeMap<String, String>,
    pub observations: Vec<crate::usage::ObservationRecord>,
    pub intervals: Vec<crate::usage::ElapsedInterval>,
}

#[derive(Debug, thiserror::Error)]
pub enum FreezeError {
    #[error("integrity-failure: {0}")]
    Integrity(String),
    #[error("{0}")]
    Store(#[from] StoreError),
}

pub fn freeze_inputs(common_dir: &Path, run_id: &str) -> Result<FrozenInputs, FreezeError> {
    let cutoff_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| FreezeError::Integrity(e.to_string()))?
        .as_millis()
        .try_into()
        .map_err(|_| FreezeError::Integrity("cutoff overflow".into()))?;
    freeze_inputs_at(common_dir, run_id, cutoff_unix_ms)
}

/// Freezes the inputs of a run as of a caller-supplied cutoff.
///
/// A caller that saved an earlier cutoff passes it again, so evidence and usage
/// recorded after it stay out of the result.
pub fn freeze_inputs_at(
    common_dir: &Path,
    run_id: &str,
    cutoff_unix_ms: u64,
) -> Result<FrozenInputs, FreezeError> {
    use crate::usage::{SnapshotEvidence, UsageSnapshot};
    let evidence = EvidenceStore::open(common_dir)?;
    let usage = UsageStore::open(common_dir)?;
    let mut frozen = FrozenInputs {
        run_id: run_id.to_owned(),
        cutoff_unix_ms,
        scoped_evidence: Vec::new(),
        records: Vec::new(),
        missing_references: Vec::new(),
        evidence_ids: Default::default(),
        usage_evidence_ids: Default::default(),
        snapshot_ids: Default::default(),
        observations: Vec::new(),
        intervals: Vec::new(),
    };
    let mut cursor = None;
    loop {
        let page = evidence
            .list_page(run_id, cursor.as_deref(), 256)
            .map_err(integrity)?;
        for entry in page.entries {
            let record = evidence.read(run_id, &entry.record_id).map_err(integrity)?;
            check_digest(&record, &entry.digest)?;
            if record.recorded_at_unix_ms > frozen.cutoff_unix_ms {
                continue;
            }
            let correction = record.source_kind == "correction";
            frozen.scoped_evidence.push(ScopedEvidence {
                scope: run_id.into(),
                event_id: entry.record_id.clone(),
                digest: entry.digest.clone(),
                membership: if correction {
                    EvidenceMembership::Context
                } else {
                    EvidenceMembership::Run
                },
                association_basis: if correction {
                    "committed-correction"
                } else {
                    "run-scope"
                }
                .into(),
            });
            frozen.records.push(record);
            frozen.evidence_ids.insert(entry.record_id, entry.digest);
        }
        cursor = page.next_after;
        if cursor.is_none() {
            break;
        }
    }
    freeze_scoped_evidence(common_dir, &evidence, &mut frozen)?;
    let mut cursor = None;
    let mut observations = std::collections::BTreeMap::new();
    let mut intervals = std::collections::BTreeMap::new();
    loop {
        let page = usage
            .list_page::<SnapshotEvidence>(run_id, cursor.as_deref(), 256)
            .map_err(integrity)?;
        for entry in page.entries {
            let record = usage
                .read::<SnapshotEvidence>(run_id, &entry.record_id)
                .map_err(integrity)?;
            check_digest(&record, &entry.digest)?;
            if record.cutoff_unix_ms > frozen.cutoff_unix_ms {
                continue;
            }
            for observation in record.observations {
                match observations.entry(observation.observation_id.clone()) {
                    std::collections::btree_map::Entry::Vacant(e) => {
                        e.insert(observation);
                    }
                    std::collections::btree_map::Entry::Occupied(e) if e.get() == &observation => {}
                    std::collections::btree_map::Entry::Occupied(e) => {
                        return Err(FreezeError::Integrity(e.key().clone()))
                    }
                }
            }
            for interval in record.intervals {
                match intervals.entry(interval.attempt_id.clone()) {
                    std::collections::btree_map::Entry::Vacant(e) => {
                        e.insert(interval);
                    }
                    std::collections::btree_map::Entry::Occupied(e) if e.get() == &interval => {}
                    std::collections::btree_map::Entry::Occupied(e) => {
                        return Err(FreezeError::Integrity(e.key().clone()))
                    }
                }
            }
            frozen
                .usage_evidence_ids
                .insert(entry.record_id, entry.digest);
        }
        cursor = page.next_after;
        if cursor.is_none() {
            break;
        }
    }
    let mut cursor = None;
    loop {
        let page = usage
            .list_page::<UsageSnapshot>(run_id, cursor.as_deref(), 256)
            .map_err(integrity)?;
        for entry in page.entries {
            if !frozen.usage_evidence_ids.contains_key(&entry.record_id) {
                continue;
            }
            usage
                .rebuild_reconciliation(run_id, &entry.record_id)
                .map_err(integrity)?;
            frozen.snapshot_ids.insert(entry.record_id, entry.digest);
        }
        cursor = page.next_after;
        if cursor.is_none() {
            break;
        }
    }
    frozen.observations = observations.into_values().collect();
    frozen.intervals = intervals.into_values().collect();
    let scopes: std::collections::BTreeSet<_> = frozen
        .scoped_evidence
        .iter()
        .map(|entry| entry.scope.clone())
        .chain(std::iter::once(run_id.to_owned()))
        .collect();
    for scope in scopes {
        capture_gaps(
            &common_dir
                .join("gal/evidence/v1")
                .join(&scope)
                .join("evidence"),
            &scope,
            &mut frozen.missing_references,
        )?;
    }
    for kind in [
        crate::usage::RecordKind::Evidence,
        crate::usage::RecordKind::Snapshot,
    ] {
        capture_gaps(
            &common_dir
                .join("gal/usage/v1")
                .join(run_id)
                .join(kind.dir_name()),
            run_id,
            &mut frozen.missing_references,
        )?;
    }
    Ok(frozen)
}

fn capture_gaps(
    directory: &Path,
    scope: &str,
    missing: &mut Vec<MissingReference>,
) -> Result<(), FreezeError> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(FreezeError::Integrity(error.to_string())),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| FreezeError::Integrity(e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(id) = name.strip_suffix(".record.json") {
            let manifest = directory.join(format!("{id}.manifest.json"));
            match std::fs::symlink_metadata(manifest) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    ids.push(id.to_owned())
                }
                Err(error) => return Err(FreezeError::Integrity(error.to_string())),
                Ok(_) => {}
            }
        }
    }
    ids.sort();
    for id in ids {
        missing.push(MissingReference {
            source_scope: scope.into(),
            source_id: id.clone(),
            reference: id,
            reason: "capture-write-gap".into(),
            remedy: "Recover and commit capture, then freeze a new revision".into(),
        });
    }
    Ok(())
}

fn freeze_scoped_evidence(
    common_dir: &Path,
    store: &EvidenceStore,
    frozen: &mut FrozenInputs,
) -> Result<(), FreezeError> {
    use std::collections::BTreeSet;
    let root = common_dir.join("gal/evidence/v1");
    let directories = match std::fs::read_dir(root) {
        Ok(directories) => directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(FreezeError::Integrity(error.to_string())),
    };
    let mut scopes = Vec::new();
    for directory in directories {
        let directory = directory.map_err(|e| FreezeError::Integrity(e.to_string()))?;
        let kind = directory
            .file_type()
            .map_err(|e| FreezeError::Integrity(e.to_string()))?;
        if kind.is_symlink() {
            return Err(FreezeError::Integrity("linked evidence scope".into()));
        }
        if kind.is_dir() {
            scopes.push(
                directory
                    .file_name()
                    .into_string()
                    .map_err(|_| FreezeError::Integrity("invalid scope name".into()))?,
            );
        }
    }
    scopes.sort();
    let mut operations: BTreeSet<_> = frozen
        .records
        .iter()
        .filter(|record| record.source_kind != "correction")
        .map(|record| record.operation_id.clone())
        .collect();
    let mut candidates = Vec::new();
    for scope in scopes {
        if scope == frozen.run_id {
            continue;
        }
        let mut cursor = None;
        loop {
            let page = store
                .list_page(&scope, cursor.as_deref(), 256)
                .map_err(integrity)?;
            for entry in page.entries {
                let record = store.read(&scope, &entry.record_id).map_err(integrity)?;
                check_digest(&record, &entry.digest)?;
                if record.recorded_at_unix_ms > frozen.cutoff_unix_ms {
                    continue;
                }
                if scope.starts_with("entry-")
                    && record.source_kind == "operation-begin"
                    && record.content["run_id"].as_str() == Some(frozen.run_id.as_str())
                {
                    operations.insert(record.operation_id.clone());
                }
                candidates.push((scope.clone(), entry, record));
            }
            cursor = page.next_after;
            if cursor.is_none() {
                break;
            }
        }
    }
    let mut selected = BTreeSet::new();
    for (i, (scope, _, record)) in candidates.iter().enumerate() {
        if (scope.starts_with("entry-") && operations.contains(&record.operation_id))
            || record.source_kind == "correction"
        {
            selected.insert(i);
        }
    }
    let mut checked = BTreeSet::new();
    loop {
        let mut refs = Vec::new();
        let mut lineage = BTreeSet::new();
        for record in frozen
            .records
            .iter()
            .chain(selected.iter().map(|i| &candidates[*i].2))
        {
            if let (Some(task), Some(round)) =
                (&record.task_id, record.content["repair_round"].as_u64())
            {
                for (i, (scope, _, candidate)) in candidates.iter().enumerate() {
                    if scope == &record.run_id
                        && candidate.task_id.as_ref() == Some(task)
                        && candidate.phase == record.phase
                        && candidate.plan_generation == record.plan_generation
                        && candidate.content["repair_round"]
                            .as_u64()
                            .is_some_and(|other| other.abs_diff(round) <= 1)
                    {
                        lineage.insert(i);
                    }
                }
            }
            let mut ids = Vec::new();
            collect_references(&record.content, &mut ids);
            if let Some(id) = &record.parent_attempt_id {
                ids.push(EvidenceReference {
                    scope: None,
                    id: id.clone(),
                    digest: None,
                });
            }
            for id in ids {
                refs.push((record.run_id.clone(), record.event_id.clone(), id));
            }
        }
        let mut changed = false;
        for i in lineage {
            changed |= selected.insert(i);
        }
        for (source_scope, source_id, reference) in refs {
            if !checked.insert((source_scope.clone(), source_id.clone(), reference.clone())) {
                continue;
            }
            let matches_record = |record: &EvidenceRecord| {
                reference
                    .scope
                    .as_ref()
                    .is_none_or(|scope| scope == &record.run_id)
                    && (record.event_id == reference.id
                        || record.attempt_id.as_deref() == Some(reference.id.as_str())
                        || record.operation_id == reference.id)
            };
            let mut matches = Vec::new();
            for (i, (_, _, record)) in candidates.iter().enumerate() {
                if matches_record(record) {
                    matches.push(i);
                }
            }
            let local: Vec<_> = frozen
                .records
                .iter()
                .filter(|record| matches_record(record))
                .collect();
            let scopes: BTreeSet<_> = matches
                .iter()
                .map(|i| candidates[*i].0.as_str())
                .chain(local.iter().map(|record| record.run_id.as_str()))
                .collect();
            if scopes.len() == 1 {
                for i in matches {
                    if reference
                        .digest
                        .as_ref()
                        .is_some_and(|digest| digest != &candidates[i].1.digest)
                    {
                        return Err(FreezeError::Integrity(format!(
                            "reference digest: {}",
                            reference.id
                        )));
                    }
                    changed |= selected.insert(i);
                }
                for record in local {
                    if let Some(digest) = &reference.digest {
                        check_digest(record, digest)?;
                    }
                }
            } else {
                frozen.missing_references.push(MissingReference {
                    source_scope,
                    source_id,
                    reference: reference.id,
                    reason: if scopes.is_empty() {
                        "evidence-unavailable"
                    } else {
                        "run-association-unknown"
                    }
                    .into(),
                    remedy: if scopes.is_empty() {
                        "Preserve the referenced event and freeze a new revision"
                    } else {
                        "Provide an explicit scope and freeze a new revision"
                    }
                    .into(),
                });
            }
        }
        if !changed {
            break;
        }
    }
    for i in selected {
        let (scope, entry, record) = candidates[i].clone();
        let linked = scope.starts_with("entry-") && operations.contains(&record.operation_id);
        let correction = record.source_kind == "correction";
        for existing in frozen
            .records
            .iter()
            .filter(|existing| same_event(existing, &record))
        {
            if !same_content(existing, &record) {
                return Err(FreezeError::Integrity(format!(
                    "conflicting copies of {}",
                    record.event_id
                )));
            }
        }
        frozen.scoped_evidence.push(ScopedEvidence {
            scope,
            event_id: entry.record_id,
            digest: entry.digest,
            membership: if linked && !correction {
                EvidenceMembership::Run
            } else {
                EvidenceMembership::Context
            },
            association_basis: if correction {
                "committed-correction"
            } else if linked {
                "operation-id"
            } else {
                "explicit-reference"
            }
            .into(),
        });
        frozen.records.push(record);
    }
    frozen.missing_references.sort_by(|a, b| {
        (&a.source_scope, &a.source_id, &a.reference, &a.reason).cmp(&(
            &b.source_scope,
            &b.source_id,
            &b.reference,
            &b.reason,
        ))
    });
    frozen.missing_references.dedup();
    Ok(())
}

pub(crate) fn same_event(a: &EvidenceRecord, b: &EvidenceRecord) -> bool {
    a.operation_id == b.operation_id && a.source_kind == b.source_kind && a.event_id == b.event_id
}

pub(crate) fn same_content(a: &EvidenceRecord, b: &EvidenceRecord) -> bool {
    let mut normalized = b.clone();
    normalized.run_id.clone_from(&a.run_id);
    *a == normalized
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EvidenceReference {
    scope: Option<String>,
    id: String,
    digest: Option<String>,
}

fn collect_references(value: &serde_json::Value, output: &mut Vec<EvidenceReference>) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                if matches!(
                    key.as_str(),
                    "incident_ids"
                        | "evidence_refs"
                        | "parent_attempt_id"
                        | "implement_fix_attempt_id"
                ) {
                    collect_reference(value, output);
                } else {
                    collect_references(value, output);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_references(item, output);
            }
        }
        _ => {}
    }
}

fn collect_reference(value: &serde_json::Value, output: &mut Vec<EvidenceReference>) {
    match value {
        serde_json::Value::String(id) => output.push(EvidenceReference {
            scope: None,
            id: id.clone(),
            digest: None,
        }),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_reference(item, output);
            }
        }
        serde_json::Value::Object(fields) => {
            if let Some(id) = fields
                .get("evidence_id")
                .or_else(|| fields.get("event_id"))
                .and_then(|v| v.as_str())
            {
                output.push(EvidenceReference {
                    scope: fields
                        .get("scope")
                        .or_else(|| fields.get("run_id"))
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    id: id.into(),
                    digest: fields
                        .get("sha256")
                        .or_else(|| fields.get("digest"))
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                });
            }
        }
        _ => {}
    }
}

fn check_digest<R: crate::usage::StoredRecord>(
    record: &R,
    digest: &str,
) -> Result<(), FreezeError> {
    if crate::usage::store::record_digest(record).map_err(integrity)? != digest {
        return Err(FreezeError::Integrity(record.record_id().into()));
    }
    Ok(())
}

fn integrity(error: StoreError) -> FreezeError {
    FreezeError::Integrity(error.to_string())
}

impl FrozenInputs {
    pub(crate) fn validate_records(&self) -> Result<(), FreezeError> {
        use std::collections::BTreeMap;
        let mut records = BTreeMap::new();
        let mut identities = BTreeMap::new();
        for record in &self.records {
            if records
                .insert((&record.run_id, &record.event_id), record)
                .is_some()
                || record.recorded_at_unix_ms > self.cutoff_unix_ms
            {
                return Err(FreezeError::Integrity(record.event_id.clone()));
            }
            let identity = (&record.operation_id, &record.source_kind, &record.event_id);
            if identities
                .insert(identity, record)
                .is_some_and(|prior| !same_content(prior, record))
            {
                return Err(FreezeError::Integrity(record.event_id.clone()));
            }
        }
        let mut entries = BTreeMap::new();
        for entry in &self.scoped_evidence {
            if entries
                .insert((&entry.scope, &entry.event_id), &entry.digest)
                .is_some()
            {
                return Err(FreezeError::Integrity(entry.event_id.clone()));
            }
            let record = records
                .get(&(&entry.scope, &entry.event_id))
                .ok_or_else(|| FreezeError::Integrity(entry.event_id.clone()))?;
            check_digest(*record, &entry.digest)?;
        }
        if entries.len() != records.len() {
            return Err(FreezeError::Integrity("unlisted frozen record".into()));
        }
        let run_entries: BTreeMap<_, _> = self
            .scoped_evidence
            .iter()
            .filter(|entry| entry.scope == self.run_id)
            .map(|entry| (entry.event_id.clone(), entry.digest.clone()))
            .collect();
        if run_entries != self.evidence_ids {
            return Err(FreezeError::Integrity(
                "run index differs from scoped list".into(),
            ));
        }
        Ok(())
    }

    pub fn verify(&self, common_dir: &Path) -> Result<(), FreezeError> {
        use crate::usage::store::record_digest;
        use crate::usage::{SnapshotEvidence, UsageSnapshot};
        self.validate_records()?;
        let evidence = EvidenceStore::open(common_dir)?;
        let usage = UsageStore::open(common_dir)?;
        for item in &self.scoped_evidence {
            let record = evidence
                .read(&item.scope, &item.event_id)
                .map_err(integrity)?;
            if record_digest(&record)? != item.digest {
                return Err(FreezeError::Integrity(item.event_id.clone()));
            }
        }
        for (id, digest) in &self.usage_evidence_ids {
            let record = usage
                .read::<SnapshotEvidence>(&self.run_id, id)
                .map_err(integrity)?;
            if record_digest(&record)? != *digest {
                return Err(FreezeError::Integrity(id.clone()));
            }
        }
        for (id, digest) in &self.snapshot_ids {
            let record = usage
                .read::<UsageSnapshot>(&self.run_id, id)
                .map_err(integrity)?;
            if record_digest(&record)? != *digest {
                return Err(FreezeError::Integrity(id.clone()));
            }
            usage
                .rebuild_reconciliation(&self.run_id, id)
                .map_err(integrity)?;
        }
        Ok(())
    }
    pub fn reconcile(
        &self,
        cutoff_unix_ms: u64,
    ) -> Result<crate::usage::Reconciliation, crate::usage::ReconcileError> {
        crate::usage::reconcile::reconcile(crate::usage::ReconcileInput {
            run_id: self.run_id.clone(),
            cutoff_unix_ms,
            observations: self.observations.clone(),
            intervals: self.intervals.clone(),
        })
    }
}
