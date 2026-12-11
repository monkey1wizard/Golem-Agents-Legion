use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptOutcome {
    Failed,
    Succeeded,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryStatus {
    Recovered,
    Unrecovered,
    RecoveryLinkUnknown,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intervention {
    Automatic,
    Assisted,
    Abandoned,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct IncidentReference {
    scope: String,
    pub(super) operation_id: String,
    pub(super) incident_id: String,
}

impl IncidentReference {
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn incident_id(&self) -> &str {
        &self.incident_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncidentAttempt {
    pub(super) scope: String,
    pub(super) operation_id: String,
    pub(super) attempt_id: String,
    task_id: Option<String>,
    pub(super) phase: String,
    pub(super) outcome: AttemptOutcome,
    native_terminal_state: Option<String>,
    receipt_terminal_states: Vec<String>,
    terminal_at_unix_ms: Option<u64>,
    execution_ms: Option<u64>,
    sources: Vec<ScopedEvidence>,
    observation_ids: Vec<String>,
    pub(super) membership: EvidenceMembership,
}

impl IncidentAttempt {
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn attempt_id(&self) -> &str {
        &self.attempt_id
    }
    pub fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }
    pub fn phase(&self) -> &str {
        &self.phase
    }
    pub fn outcome(&self) -> AttemptOutcome {
        self.outcome
    }
    pub fn native_terminal_state(&self) -> Option<&str> {
        self.native_terminal_state.as_deref()
    }
    pub fn receipt_terminal_states(&self) -> &[String] {
        &self.receipt_terminal_states
    }
    pub fn terminal_at_unix_ms(&self) -> Option<u64> {
        self.terminal_at_unix_ms
    }
    pub fn execution_ms(&self) -> Option<u64> {
        self.execution_ms
    }
    pub fn sources(&self) -> &[ScopedEvidence] {
        &self.sources
    }
    pub fn observation_ids(&self) -> &[String] {
        &self.observation_ids
    }
    pub fn membership(&self) -> &EvidenceMembership {
        &self.membership
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureIncident {
    pub(super) identity: IncidentReference,
    pub(super) membership: EvidenceMembership,
    task_id: Option<String>,
    phase: String,
    pub(super) attempt_ids: Vec<String>,
    pub(super) previous_incident: Option<IncidentReference>,
    pub(super) ancestry_unresolved: bool,
    pub(super) first_failure_unix_ms: Option<u64>,
    recovered_at_unix_ms: Option<u64>,
    status: RecoveryStatus,
    intervention: Intervention,
    execution_ms: Option<u64>,
    owner_wait_ms: Option<u64>,
    pub(super) waiting_ms: Option<u64>,
    pub(super) sources: Vec<ScopedEvidence>,
    pub(super) limitations: Vec<String>,
}

impl FailureIncident {
    pub fn identity(&self) -> &IncidentReference {
        &self.identity
    }
    pub fn incident_id(&self) -> &str {
        self.identity.incident_id()
    }
    pub fn scope(&self) -> &str {
        self.identity.scope()
    }
    pub fn membership(&self) -> &EvidenceMembership {
        &self.membership
    }
    pub fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }
    pub fn phase(&self) -> &str {
        &self.phase
    }
    pub fn attempt_ids(&self) -> &[String] {
        &self.attempt_ids
    }
    pub fn previous_incident(&self) -> Option<&IncidentReference> {
        self.previous_incident.as_ref()
    }
    pub fn first_failure_unix_ms(&self) -> Option<u64> {
        self.first_failure_unix_ms
    }
    pub fn recovered_at_unix_ms(&self) -> Option<u64> {
        self.recovered_at_unix_ms
    }
    pub fn status(&self) -> RecoveryStatus {
        self.status
    }
    pub fn intervention(&self) -> Intervention {
        self.intervention
    }
    pub fn recovery_duration_ms(&self) -> Option<u64> {
        self.recovered_at_unix_ms?
            .checked_sub(self.first_failure_unix_ms?)
    }
    pub fn execution_ms(&self) -> Option<u64> {
        self.execution_ms
    }
    pub fn owner_wait_ms(&self) -> Option<u64> {
        self.owner_wait_ms
    }
    pub fn waiting_ms(&self) -> Option<u64> {
        self.waiting_ms
    }
    pub fn sources(&self) -> &[ScopedEvidence] {
        &self.sources
    }
    pub fn limitations(&self) -> &[String] {
        &self.limitations
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IncidentCatalog {
    pub(super) result: MetricResult,
    pub(super) attempts: Vec<IncidentAttempt>,
    pub(super) incidents: Vec<FailureIncident>,
    aliases: BTreeMap<(String, String), Vec<IncidentReference>>,
}

impl IncidentCatalog {
    pub fn result(&self) -> &MetricResult {
        &self.result
    }
    pub fn attempts(&self) -> &[IncidentAttempt] {
        &self.attempts
    }
    pub fn incidents(&self) -> &[FailureIncident] {
        &self.incidents
    }
    pub fn observed(&self) -> u64 {
        self.incidents
            .iter()
            .filter(|i| i.membership == EvidenceMembership::Run)
            .count() as u64
    }
    pub fn context_count(&self) -> u64 {
        self.incidents
            .iter()
            .filter(|i| i.membership == EvidenceMembership::Context)
            .count() as u64
    }
    pub fn aliases(&self) -> &BTreeMap<(String, String), Vec<IncidentReference>> {
        &self.aliases
    }
    pub fn candidates(&self, source_scope: &str, id: &str) -> &[IncidentReference] {
        self.aliases
            .get(&(source_scope.into(), id.into()))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    pub fn resolve(&self, source_scope: &str, id: &str) -> Option<&IncidentReference> {
        match self.candidates(source_scope, id) {
            [one] => Some(one),
            _ => None,
        }
    }
    pub fn failure_recovery(&self) -> FailureRecovery {
        let incidents: Vec<_> = self
            .incidents
            .iter()
            .filter(|i| i.membership == EvidenceMembership::Run)
            .collect();
        let recovered = incidents
            .iter()
            .filter(|i| i.status == RecoveryStatus::Recovered)
            .count() as u64;
        let unknown = incidents
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    RecoveryStatus::RecoveryLinkUnknown | RecoveryStatus::Unknown
                )
            })
            .count() as u64;
        let automatic = incidents
            .iter()
            .filter(|i| {
                i.status == RecoveryStatus::Recovered && i.intervention == Intervention::Automatic
            })
            .count() as u64;
        let assisted = incidents
            .iter()
            .filter(|i| {
                i.status == RecoveryStatus::Recovered && i.intervention == Intervention::Assisted
            })
            .count() as u64;
        let unknown_intervention = incidents
            .iter()
            .filter(|i| i.intervention == Intervention::Unknown)
            .count() as u64;
        let automatic_unknown = incidents
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    RecoveryStatus::Unknown | RecoveryStatus::RecoveryLinkUnknown
                ) || (i.status == RecoveryStatus::Recovered
                    && i.intervention == Intervention::Unknown)
            })
            .count() as u64;
        let mut result = self.result.clone();
        result.metric_version = "failure-recovery-v1".into();
        result.unit = "ratio".into();
        result.missing_count = 0;
        result.set_ratio(recovered, Some(incidents.len() as u64), unknown);
        result.missing_count += self.result.missing_count;
        let mut automatic_result = self.result.clone();
        automatic_result.metric_version = "failure-recovery-automatic-v1".into();
        automatic_result.unit = "ratio".into();
        automatic_result.missing_count = 0;
        automatic_result.set_ratio(automatic, Some(incidents.len() as u64), automatic_unknown);
        automatic_result.missing_count += self.result.missing_count;
        let mut durations: Vec<_> = incidents
            .iter()
            .filter_map(|i| i.recovery_duration_ms())
            .collect();
        durations.sort_unstable();
        let n = durations.len();
        let median_ms = if n == 0 {
            None
        } else if n % 2 == 0 {
            Some(durations[n / 2 - 1] as f64 / 2.0 + durations[n / 2] as f64 / 2.0)
        } else {
            Some(durations[n / 2] as f64)
        };
        let p95_ms = n.checked_sub(1).map(|_| durations[n - n / 20 - 1]);
        FailureRecovery {
            result,
            automatic_result,
            catalog: self.clone(),
            recovered,
            automatic,
            assisted,
            unrecovered: incidents
                .iter()
                .filter(|i| i.status == RecoveryStatus::Unrecovered)
                .count() as u64,
            abandoned: incidents
                .iter()
                .filter(|i| i.intervention == Intervention::Abandoned)
                .count() as u64,
            unknown,
            unknown_intervention,
            durations_ms: durations,
            median_ms,
            p95_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FailureRecovery {
    result: MetricResult,
    automatic_result: MetricResult,
    catalog: IncidentCatalog,
    recovered: u64,
    automatic: u64,
    assisted: u64,
    unrecovered: u64,
    abandoned: u64,
    unknown: u64,
    unknown_intervention: u64,
    durations_ms: Vec<u64>,
    median_ms: Option<f64>,
    p95_ms: Option<u64>,
}

impl FailureRecovery {
    pub fn result(&self) -> &MetricResult {
        &self.result
    }
    pub fn automatic_recovery(&self) -> &MetricResult {
        &self.automatic_result
    }
    pub fn catalog(&self) -> &IncidentCatalog {
        &self.catalog
    }
    pub fn incidents(&self) -> &[FailureIncident] {
        self.catalog.incidents()
    }
    pub fn recovered(&self) -> u64 {
        self.recovered
    }
    pub fn automatic(&self) -> u64 {
        self.automatic
    }
    pub fn assisted(&self) -> u64 {
        self.assisted
    }
    pub fn unrecovered(&self) -> u64 {
        self.unrecovered
    }
    pub fn abandoned(&self) -> u64 {
        self.abandoned
    }
    pub fn unknown(&self) -> u64 {
        self.unknown
    }
    pub fn unknown_intervention(&self) -> u64 {
        self.unknown_intervention
    }
    pub fn durations_ms(&self) -> &[u64] {
        &self.durations_ms
    }
    pub fn sample_count(&self) -> usize {
        self.durations_ms.len()
    }
    pub fn median_ms(&self) -> Option<f64> {
        self.median_ms
    }
    pub fn p95_ms(&self) -> Option<u64> {
        self.p95_ms
    }
}

pub fn failure_recovery(
    input: &MetricInput,
    population: &str,
) -> Result<FailureRecovery, FreezeError> {
    Ok(incident_catalog(input, population)?.failure_recovery())
}

#[derive(Default)]
pub(super) struct AttemptFacts {
    parents: BTreeSet<String>,
    terminals: BTreeMap<String, u64>,
    receipt_terminals: BTreeMap<String, u64>,
    native_terminals: BTreeMap<String, u64>,
    verdicts: BTreeSet<bool>,
    rounds: BTreeSet<u64>,
    fixes: BTreeSet<String>,
    regression: bool,
}

pub(super) fn record_terminal(terminals: &mut BTreeMap<String, u64>, terminal: &str, time: u64) {
    terminals
        .entry(terminal.into())
        .and_modify(|prior| *prior = (*prior).min(time))
        .or_insert(time);
}

pub(super) fn incident_evidence_value<'a>(
    record: &'a EvidenceRecord,
    field: &str,
) -> &'a serde_json::Value {
    record
        .content
        .get("pipeline_evidence")
        .and_then(|v| v.get(field))
        .or_else(|| record.content.get(field))
        .unwrap_or(&serde_json::Value::Null)
}

pub(super) fn incident_population(record: &EvidenceRecord) -> &str {
    record.content["population"].as_str().unwrap_or("actual")
}

pub(super) fn incident_root(parents: &[usize], mut index: usize) -> usize {
    while parents[index] != index {
        index = parents[index];
    }
    index
}

pub(super) fn join_incident_lineage(parents: &mut [usize], left: usize, right: usize) {
    let a = incident_root(parents, left);
    let b = incident_root(parents, right);
    parents[a.max(b)] = a.min(b);
}

pub fn incident_catalog(
    input: &MetricInput,
    population: &str,
) -> Result<IncidentCatalog, FreezeError> {
    derive_incident_catalog(input, population).map(|(catalog, _)| catalog)
}

pub(super) type IncidentAttemptKey = (String, String, String);

pub(super) fn incident_source_identity(record: &EvidenceRecord) -> (&str, &str, &str) {
    (&record.operation_id, &record.source_kind, &record.event_id)
}

pub(super) fn derive_incident_catalog(
    input: &MetricInput,
    population: &str,
) -> Result<(IncidentCatalog, BTreeSet<IncidentAttemptKey>), FreezeError> {
    let mut result = input.metric_result("incident-catalog-v1", population, "incidents");
    for gap in &input.missing_references {
        result.add_limitation(
            serde_json::json!({
                "source_scope": gap.source_scope,
                "source_id": gap.source_id,
                "reference": gap.reference,
                "reason": gap.reason,
                "remedy": gap.remedy,
            })
            .to_string(),
        );
    }
    result.source_ids.sort();
    result.source_ids.dedup();
    let mut records = Vec::new();
    let mut identities = BTreeMap::new();
    for (source, record) in &input.evidence {
        if incident_population(record) != population {
            continue;
        }
        if record.recorded_at_unix_ms > input.cutoff_unix_ms {
            result.add_limitation(format!("post-cutoff:{}:{}", source.scope, source.event_id));
            continue;
        }
        if let Some(prior) = identities.insert((&source.scope, &source.event_id), record) {
            if prior != record {
                return Err(FreezeError::Integrity(format!(
                    "conflicting incident source:{}:{}",
                    source.scope, source.event_id
                )));
            }
            continue;
        }
        records.push((source, record));
    }
    records.sort_by_key(|(s, r)| (r.recorded_at_unix_ms, &s.scope, &r.event_id));
    let mut canonical_sources = BTreeMap::new();
    for &(source, record) in &records {
        let (canonical, original) = canonical_sources
            .entry(incident_source_identity(record))
            .or_insert((source, record));
        if original.run_id != record.run_id && !crate::report::store::same_content(original, record)
        {
            return Err(FreezeError::Integrity(format!(
                "conflicting copies of {}",
                record.event_id
            )));
        }
        if canonical.membership == EvidenceMembership::Context
            && source.membership == EvidenceMembership::Run
        {
            *canonical = source;
            *original = record;
        }
    }
    let scope_for = |record: &EvidenceRecord| {
        let (canonical, original) = canonical_sources[&incident_source_identity(record)];
        if canonical.membership == EvidenceMembership::Run {
            input.run_id.clone()
        } else {
            original.run_id.clone()
        }
    };
    let mut attempts: Vec<IncidentAttempt> = Vec::new();
    let mut facts: Vec<AttemptFacts> = Vec::new();
    let mut keys = BTreeMap::new();
    let mut phase_bindings = BTreeMap::new();
    for (source, record) in &records {
        if !matches!(
            record.source_kind.as_str(),
            "attempt"
                | "attempt-expected"
                | "attempt-usage"
                | "phase"
                | "phase-binding"
                | "operation"
                | "operation-end"
                | "operation-terminal"
                | "operation-interrupted"
        ) {
            continue;
        }
        let id = record
            .attempt_id
            .as_deref()
            .or_else(|| incident_evidence_value(record, "attempt_id").as_str());
        let Some(id) = id.filter(|id| !id.is_empty()) else {
            if !record.source_kind.starts_with("operation") {
                result.add_limitation(format!(
                    "attempt-identity-unknown:{}:{}",
                    source.scope, source.event_id
                ));
            }
            continue;
        };
        let key = (
            scope_for(record),
            record.operation_id.clone(),
            id.to_owned(),
        );
        let index = *keys.entry(key.clone()).or_insert_with(|| {
            let index = attempts.len();
            attempts.push(IncidentAttempt {
                scope: key.0.clone(),
                operation_id: key.1.clone(),
                attempt_id: id.into(),
                task_id: None,
                phase: record.phase.to_ascii_lowercase(),
                outcome: AttemptOutcome::Unknown,
                native_terminal_state: None,
                receipt_terminal_states: Vec::new(),
                terminal_at_unix_ms: None,
                execution_ms: None,
                sources: Vec::new(),
                observation_ids: Vec::new(),
                membership: source.membership.clone(),
            });
            facts.push(AttemptFacts::default());
            index
        });
        let a = &mut attempts[index];
        let f = &mut facts[index];
        if incident_evidence_value(record, "attempt_id")
            .as_str()
            .is_some_and(|saved| saved != id)
        {
            return Err(FreezeError::Integrity(format!(
                "phase attempt identity conflict:{id}"
            )));
        }
        let task = record
            .task_id
            .as_deref()
            .or_else(|| incident_evidence_value(record, "task_id").as_str());
        if let Some(task) = task {
            if a.task_id.as_deref().is_some_and(|old| old != task) {
                return Err(FreezeError::Integrity(format!(
                    "conflicting task for attempt:{id}"
                )));
            }
            a.task_id = Some(task.into());
        }
        if a.phase != record.phase.to_ascii_lowercase() {
            return Err(FreezeError::Integrity(format!(
                "conflicting phase for attempt:{id}"
            )));
        }
        if record.source_kind == "phase-binding"
            && record.source_version == "1"
            && source.scope == record.run_id
        {
            if let Some(task) = record.task_id.as_deref().filter(|task| !task.is_empty()) {
                phase_bindings.insert(
                    (
                        &source.scope,
                        &record.operation_id,
                        task,
                        a.phase.clone(),
                        id,
                    ),
                    index,
                );
            }
        }
        if source.membership == EvidenceMembership::Run {
            a.membership = EvidenceMembership::Run;
        }
        a.sources.push((*source).clone());
        if let Some(parent) = record.parent_attempt_id.as_deref() {
            f.parents.insert(parent.into());
        }
        let supported_phase = record.source_kind != "phase"
            || matches!(record.source_version.as_str(), "1" | "2")
                && record.content["pipeline_evidence"]["schema_version"]
                    .as_u64()
                    .is_none_or(|v| matches!(v, 1 | 2));
        if !supported_phase {
            result.add_limitation(format!(
                "phase-version-unknown:{}:{}",
                source.scope, source.event_id
            ));
            continue;
        }
        if let Some(terminal) = incident_evidence_value(record, "executor_terminal_state")
            .as_str()
            .filter(|s| !s.is_empty())
        {
            let terminals = if record.source_kind == "phase" {
                &mut f.receipt_terminals
            } else {
                &mut f.terminals
            };
            record_terminal(terminals, terminal, record.recorded_at_unix_ms);
        }
        if record.source_kind == "phase" {
            if let Some(round) = incident_evidence_value(record, "repair_round").as_u64() {
                f.rounds.insert(round);
            }
            if let Some(fix) = incident_evidence_value(record, "implement_fix_attempt_id")
                .as_str()
                .filter(|s| !s.is_empty())
            {
                f.fixes.insert(fix.into());
            }
            if a.phase == "test" {
                if let Some(verdict) = record.content["test_verdict"].as_str() {
                    f.verdicts.insert(verdict == "PASS");
                }
            } else if a.phase == "audit" {
                let security = incident_evidence_value(record, "security_gate").as_str();
                let gates = incident_evidence_value(record, "gates").as_array();
                let failed = security == Some("fail")
                    || gates.is_some_and(|g| g.iter().any(|g| g["outcome"] == "fail"));
                let passed = security == Some("pass")
                    && gates
                        .is_some_and(|g| !g.is_empty() && g.iter().all(|g| g["outcome"] == "pass"));
                if failed || passed {
                    f.verdicts.insert(!failed);
                }
                f.regression |= gates.is_some_and(|g| {
                    g.iter().any(|g| {
                        g["outcome"] == "fail"
                            && g["findings"].as_array().is_some_and(|fs| {
                                fs.iter().any(|f| f["origin"] == "fix-regression")
                            })
                    })
                });
            }
        }
    }
    for (source, record) in &records {
        if record.source_kind != "workdir-observation" || record.source_version != "1" {
            continue;
        }
        let binding = record
            .task_id
            .as_deref()
            .zip(record.attempt_id.as_deref())
            .filter(|_| source.scope == record.run_id);
        let index = binding.and_then(|(task, attempt)| {
            phase_bindings.get(&(
                &source.scope,
                &record.operation_id,
                task,
                record.phase.to_ascii_lowercase(),
                attempt,
            ))
        });
        let Some(&index) = index else {
            result.add_limitation(format!(
                "unbound-workdir-observation:{}:{}",
                source.scope, source.event_id
            ));
            continue;
        };
        attempts[index].sources.push((*source).clone());
        if let Some(terminal) = record.content["native_terminal_state"]
            .as_str()
            .filter(|terminal| !terminal.is_empty())
        {
            record_terminal(
                &mut facts[index].native_terminals,
                terminal,
                record.recorded_at_unix_ms,
            );
        }
    }
    for observation in &input.observations {
        let identity = &observation.observation.identity;
        if identity.run_id.as_deref() != Some(&input.run_id) || population != "actual" {
            continue;
        }
        let Some(id) = identity.attempt_id.as_deref() else {
            result.add_limitation(format!(
                "observation-attempt-unknown:{}",
                observation.observation_id
            ));
            continue;
        };
        let matches: Vec<_> = attempts
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.scope == input.run_id
                    && a.attempt_id == id
                    && a.membership == EvidenceMembership::Run
            })
            .map(|(i, _)| i)
            .collect();
        let index = match matches.as_slice() {
            [one] => *one,
            [] => {
                let i = attempts.len();
                attempts.push(IncidentAttempt {
                    scope: input.run_id.clone(),
                    operation_id: id.into(),
                    attempt_id: id.into(),
                    task_id: identity.task_id.clone(),
                    phase: identity
                        .phase
                        .as_deref()
                        .unwrap_or("unknown")
                        .to_ascii_lowercase(),
                    outcome: AttemptOutcome::Unknown,
                    terminal_at_unix_ms: None,
                    execution_ms: None,
                    native_terminal_state: None,
                    receipt_terminal_states: Vec::new(),
                    sources: Vec::new(),
                    observation_ids: Vec::new(),
                    membership: EvidenceMembership::Run,
                });
                facts.push(AttemptFacts::default());
                keys.insert((input.run_id.clone(), id.into(), id.into()), i);
                i
            }
            _ => {
                result.add_limitation(format!(
                    "observation-attempt-ambiguous:{}",
                    observation.observation_id
                ));
                continue;
            }
        };
        let a = &mut attempts[index];
        if a.task_id.is_some() && identity.task_id.is_some() && a.task_id != identity.task_id {
            return Err(FreezeError::Integrity(format!(
                "observation task conflict:{id}"
            )));
        }
        if a.task_id.is_none() {
            a.task_id = identity.task_id.clone();
        }
        if a.phase == "unknown" {
            if let Some(phase) = &identity.phase {
                a.phase = phase.to_ascii_lowercase();
            }
        }
        if identity
            .phase
            .as_ref()
            .is_some_and(|p| a.phase != "unknown" && !p.eq_ignore_ascii_case(&a.phase))
        {
            return Err(FreezeError::Integrity(format!(
                "observation phase conflict:{id}"
            )));
        }
        a.observation_ids.push(observation.observation_id.clone());
    }
    for (index, a) in attempts.iter_mut().enumerate() {
        a.observation_ids.sort();
        a.observation_ids.dedup();
        a.sources.sort();
        a.sources.dedup();
        let f = &facts[index];
        if f.terminals.len() > 1
            || f.native_terminals.len() > 1
            || f.native_terminals
                .first_key_value()
                .is_some_and(|(terminal, _)| {
                    !f.terminals.is_empty() && !f.terminals.contains_key(terminal)
                })
            || (f.terminals.is_empty()
                && f.native_terminals.is_empty()
                && f.receipt_terminals.len() > 1)
            || f.verdicts.len() > 1
            || f.parents.len() > 1
            || f.rounds.len() > 1
            || f.fixes.len() > 1
        {
            return Err(FreezeError::Integrity(format!(
                "conflicting attempt facts:{}:{}",
                a.operation_id, a.attempt_id
            )));
        }
        let native = f.native_terminals.first_key_value();
        a.native_terminal_state = native.map(|(state, _)| state.clone());
        a.receipt_terminal_states = f.receipt_terminals.keys().cloned().collect();
        if native
            .is_some_and(|(state, _)| f.receipt_terminals.keys().any(|receipt| receipt != state))
        {
            result.add_limitation(format!(
                "native-receipt-terminal-conflict:{}:{}:{}",
                a.scope, a.operation_id, a.attempt_id
            ));
        }
        let terminal = native
            .or_else(|| f.terminals.first_key_value())
            .or_else(|| f.receipt_terminals.first_key_value());
        a.terminal_at_unix_ms = terminal.map(|(state, time)| {
            if native.is_some() {
                *time
            } else {
                f.receipt_terminals
                    .get(state)
                    .map_or(*time, |receipt| (*time).min(*receipt))
            }
        });
        a.outcome = match terminal.map(|(state, _)| state.as_str()) {
            Some("completed") if a.phase == "unknown" || a.phase.is_empty() => {
                AttemptOutcome::Unknown
            }
            Some("completed") => {
                if matches!(a.phase.as_str(), "test" | "audit") {
                    match f.verdicts.iter().next() {
                        Some(true) => AttemptOutcome::Succeeded,
                        Some(false) => AttemptOutcome::Failed,
                        None => AttemptOutcome::Unknown,
                    }
                } else {
                    AttemptOutcome::Succeeded
                }
            }
            Some("unavailable") if native.is_some() => AttemptOutcome::Failed,
            Some("unknown" | "unavailable" | "pending" | "running" | "started") => {
                AttemptOutcome::Unknown
            }
            Some(_) => AttemptOutcome::Failed,
            None => AttemptOutcome::Unknown,
        };
        if a.outcome == AttemptOutcome::Unknown {
            result.add_limitation(format!(
                "attempt-outcome-unknown:{}:{}",
                a.operation_id, a.attempt_id
            ));
        }
        let matching: Vec<_> = input
            .intervals
            .iter()
            .filter(|i| i.attempt_id == a.attempt_id)
            .collect();
        if let [interval] = matching.as_slice() {
            let unique = attempts_id_count(&keys, &a.attempt_id) == 1;
            let in_scope = match interval.clock {
                crate::usage::ClockDomain::Controller => {
                    interval.end_unix_ms <= input.cutoff_unix_ms
                }
                crate::usage::ClockDomain::Remote { .. } => a.terminal_at_unix_ms.is_some(),
            };
            if unique && in_scope {
                a.execution_ms = interval.end_unix_ms.checked_sub(interval.start_unix_ms);
                if a.execution_ms.is_none() {
                    return Err(FreezeError::Integrity(format!(
                        "invalid attempt interval:{}",
                        a.attempt_id
                    )));
                }
                if a.terminal_at_unix_ms.is_none()
                    && matches!(interval.clock, crate::usage::ClockDomain::Controller)
                    && a.outcome != AttemptOutcome::Unknown
                {
                    a.terminal_at_unix_ms = Some(interval.end_unix_ms);
                }
            }
        } else if matching.len() > 1 {
            return Err(FreezeError::Integrity(format!(
                "duplicate attempt interval:{}",
                a.attempt_id
            )));
        }
    }
    let mut parents: Vec<_> = (0..attempts.len()).collect();
    let mut edges = BTreeSet::new();
    let mut unresolved_ancestry = BTreeSet::new();
    let mut ambiguous_repair_predecessor = false;
    for (i, a) in attempts.iter().enumerate() {
        if let Some(parent) = facts[i].parents.iter().next() {
            let candidates: Vec<_> = attempts
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    b.scope == a.scope && b.task_id == a.task_id && &b.attempt_id == parent
                })
                .map(|(j, _)| j)
                .collect();
            match candidates.as_slice() {
                [j] => {
                    edges.insert((*j, i));
                }
                _ => {
                    unresolved_ancestry.insert(i);
                    result.add_limitation(format!(
                        "parent-attempt-unresolved:{}:{}:{parent}",
                        a.scope, a.operation_id
                    ));
                }
            }
        }
        if let (Some(task), Some(round)) = (&a.task_id, facts[i].rounds.iter().next()) {
            if *round > 0 && matches!(a.phase.as_str(), "test" | "audit") {
                let predecessors: Vec<_> = attempts
                    .iter()
                    .enumerate()
                    .filter(|(j, b)| {
                        b.scope == a.scope
                            && b.task_id.as_ref() == Some(task)
                            && b.phase == a.phase
                            && facts[*j].rounds.contains(&(round - 1))
                    })
                    .map(|(j, _)| j)
                    .collect();
                match predecessors.as_slice() {
                    [j] => {
                        edges.insert((*j, i));
                    }
                    _ => {
                        unresolved_ancestry.insert(i);
                        ambiguous_repair_predecessor |= predecessors.len() > 1;
                        result.add_limitation(format!(
                            "repair-predecessor-unknown:{}:{}",
                            a.scope, a.attempt_id
                        ));
                    }
                }
            }
        }
    }
    let mut retry_attempts = BTreeSet::new();
    for &(_, child) in &edges {
        let attempt = &attempts[child];
        retry_attempts.insert((
            attempt.scope.clone(),
            attempt.operation_id.clone(),
            attempt.attempt_id.clone(),
        ));
        for fix in &facts[child].fixes {
            let matching: Vec<_> = attempts
                .iter()
                .filter(|candidate| {
                    candidate.scope == attempt.scope
                        && candidate.task_id == attempt.task_id
                        && candidate.attempt_id == *fix
                })
                .collect();
            if let [fix] = matching.as_slice() {
                retry_attempts.insert((
                    fix.scope.clone(),
                    fix.operation_id.clone(),
                    fix.attempt_id.clone(),
                ));
            }
        }
    }
    let mut incoming = vec![0usize; attempts.len()];
    let mut outgoing = vec![Vec::new(); attempts.len()];
    for &(a, b) in &edges {
        incoming[b] += 1;
        outgoing[a].push(b);
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .enumerate()
        .filter(|(_, n)| **n == 0)
        .map(|(i, _)| i)
        .collect();
    let mut visited = 0;
    while let Some(i) = ready.pop() {
        visited += 1;
        for &j in &outgoing[i] {
            incoming[j] -= 1;
            if incoming[j] == 0 {
                ready.push(j);
            }
        }
    }
    if visited != attempts.len() {
        return Err(FreezeError::Integrity(
            "cyclic incident attempt chain".into(),
        ));
    }
    for &(a, b) in &edges {
        join_incident_lineage(&mut parents, a, b);
    }
    let mut shared_fixes: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, a) in attempts.iter().enumerate() {
        for fix in &facts[i].fixes {
            if let Some(task) = &a.task_id {
                shared_fixes
                    .entry((a.scope.clone(), task.clone(), fix.clone()))
                    .or_default()
                    .push(i);
            }
        }
    }
    for ((scope, task, fix), mut indices) in shared_fixes {
        let fix_attempts: Vec<_> = attempts
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.scope == scope && a.task_id.as_ref() == Some(&task) && a.attempt_id == fix
            })
            .map(|(i, _)| i)
            .collect();
        if fix_attempts.len() <= 1 {
            indices.extend(fix_attempts);
        } else {
            unresolved_ancestry.extend(indices);
            result.add_limitation(format!("fix-attempt-ambiguous:{scope}:{fix}"));
            continue;
        }
        for pair in indices.windows(2) {
            join_incident_lineage(&mut parents, pair[0], pair[1]);
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..attempts.len() {
        groups
            .entry(incident_root(&parents, i))
            .or_default()
            .push(i);
    }
    let mut incidents = Vec::new();
    let mut aliases: BTreeMap<(String, String), BTreeSet<IncidentReference>> = BTreeMap::new();
    for indices in groups.values() {
        let mut failures: Vec<_> = indices
            .iter()
            .copied()
            .filter(|i| attempts[*i].outcome == AttemptOutcome::Failed)
            .collect();
        failures.sort_by_key(|i| {
            (
                attempts[*i].terminal_at_unix_ms.unwrap_or(u64::MAX),
                attempts[*i].attempt_id.clone(),
                attempts[*i].operation_id.clone(),
            )
        });
        let Some(&first) = failures.first() else {
            continue;
        };
        let starts: Vec<_> = failures
            .iter()
            .copied()
            .filter(|i| *i == first || facts[*i].regression)
            .collect();
        let mut previous = None;
        for &start in &starts {
            let a = &attempts[start];
            let identity = IncidentReference {
                scope: a.scope.clone(),
                operation_id: a.operation_id.clone(),
                incident_id: a.attempt_id.clone(),
            };
            let mut incident = FailureIncident {
                identity: identity.clone(),
                membership: a.membership.clone(),
                task_id: a.task_id.clone(),
                phase: a.phase.clone(),
                attempt_ids: Vec::new(),
                previous_incident: previous.clone(),
                ancestry_unresolved: indices.iter().any(|i| unresolved_ancestry.contains(i)),
                first_failure_unix_ms: a.terminal_at_unix_ms,
                recovered_at_unix_ms: None,
                status: RecoveryStatus::Unrecovered,
                intervention: Intervention::Unknown,
                execution_ms: Some(0),
                owner_wait_ms: None,
                waiting_ms: None,
                sources: Vec::new(),
                limitations: vec!["root-cause-association-unknown".into()],
            };
            if incident.first_failure_unix_ms.is_none() {
                incident.status = RecoveryStatus::Unknown;
                incident.limitations.push("failure-time-unknown".into());
            }
            for &i in indices {
                let member = &attempts[i];
                let belongs = i == start || !starts.contains(&i) && start == first;
                if belongs {
                    incident.attempt_ids.push(member.attempt_id.clone());
                    incident.sources.extend(member.sources.clone());
                    incident.execution_ms = incident
                        .execution_ms
                        .zip(member.execution_ms)
                        .and_then(|(a, b)| a.checked_add(b));
                    for source in &member.sources {
                        for alias in [&source.event_id, &member.attempt_id] {
                            aliases
                                .entry((source.scope.clone(), alias.clone()))
                                .or_default()
                                .insert(identity.clone());
                        }
                    }
                }
            }
            aliases
                .entry((a.scope.clone(), a.attempt_id.clone()))
                .or_default()
                .insert(identity.clone());
            if a.task_id.is_none() {
                incident.status = RecoveryStatus::Unknown;
                incident.limitations.push("task-identity-unknown".into());
            }
            if let Some(failed_at) = incident
                .first_failure_unix_ms
                .filter(|_| a.membership == EvidenceMembership::Run)
            {
                let mut linked_passes = Vec::new();
                let mut unlinked_pass = false;
                for (i, success) in attempts
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.outcome == AttemptOutcome::Succeeded && s.scope == a.scope)
                {
                    let Some(end) = success.terminal_at_unix_ms.filter(|t| *t > failed_at) else {
                        continue;
                    };
                    let Some(task) = a.task_id.as_deref() else {
                        continue;
                    };
                    if success.task_id.as_deref() != Some(task) {
                        continue;
                    }
                    let allowed: BTreeSet<_> = attempts
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| incident_root(&parents, *j) == incident_root(&parents, i))
                        .map(|(_, a)| (a.operation_id.clone(), a.attempt_id.clone()))
                        .collect();
                    if let Some(pass_at) = fresh_task_pass(input, population, task, end, &allowed)?
                    {
                        if incident_root(&parents, i) == incident_root(&parents, start) {
                            linked_passes.push(pass_at);
                        } else {
                            unlinked_pass = true;
                        }
                    }
                }
                if let Some(pass_at) = linked_passes.into_iter().min() {
                    incident.status = RecoveryStatus::Recovered;
                    incident.recovered_at_unix_ms = Some(pass_at);
                } else if unlinked_pass {
                    incident.status = RecoveryStatus::RecoveryLinkUnknown;
                    incident.limitations.push("recovery-link-unknown".into());
                } else {
                    incident.waiting_ms = input.cutoff_unix_ms.checked_sub(failed_at);
                }
            }
            if a.membership == EvidenceMembership::Context {
                incident.status = RecoveryStatus::Unknown;
                incident
                    .limitations
                    .push("context-recovery-not-evaluated".into());
            }
            previous = Some(identity);
            incidents.push(incident);
        }
    }
    let mut operations: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (s, r) in &records {
        if matches!(
            r.source_kind.as_str(),
            "operation" | "operation-end" | "operation-terminal" | "operation-interrupted"
        ) {
            operations
                .entry((scope_for(r), r.operation_id.clone()))
                .or_default()
                .push((*s, *r));
        }
    }
    for ((scope, op), terminal) in &operations {
        let statuses: BTreeSet<_> = terminal
            .iter()
            .filter_map(|(_, r)| r.content["status"].as_str())
            .collect();
        if statuses.len() > 1 {
            return Err(FreezeError::Integrity(format!(
                "conflicting operation terminal:{scope}:{op}"
            )));
        }
        let interrupted: Vec<_> = terminal
            .iter()
            .filter(|(_, r)| {
                r.source_kind == "operation-interrupted" || r.content["status"] == "interrupted"
            })
            .collect();
        let Some((source, record)) = interrupted.into_iter().min_by_key(|(source, record)| {
            (
                record.recorded_at_unix_ms,
                source.membership != EvidenceMembership::Run,
            )
        }) else {
            continue;
        };
        let first = record.recorded_at_unix_ms;
        let recovered = operations
            .iter()
            .filter(|((s, o), _)| s == scope && o != op)
            .flat_map(|(_, rs)| rs.iter())
            .filter(|(_, r)| {
                r.phase == record.phase
                    && r.content["status"] == "completed"
                    && r.recorded_at_unix_ms > first
            })
            .map(|(_, r)| r.recorded_at_unix_ms)
            .min();
        let identity = IncidentReference {
            scope: scope.clone(),
            operation_id: op.clone(),
            incident_id: op.clone(),
        };
        for (s, r) in terminal {
            for alias in [&r.event_id, op] {
                aliases
                    .entry((s.scope.clone(), alias.clone()))
                    .or_default()
                    .insert(identity.clone());
            }
        }
        aliases
            .entry((scope.clone(), op.clone()))
            .or_default()
            .insert(identity.clone());
        incidents.push(FailureIncident {
            identity,
            membership: source.membership.clone(),
            task_id: record.task_id.clone(),
            phase: record.phase.clone(),
            attempt_ids: Vec::new(),
            previous_incident: None,
            ancestry_unresolved: false,
            first_failure_unix_ms: Some(first),
            recovered_at_unix_ms: recovered,
            status: if recovered.is_some() {
                RecoveryStatus::Recovered
            } else {
                RecoveryStatus::Unrecovered
            },
            intervention: Intervention::Unknown,
            execution_ms: None,
            owner_wait_ms: None,
            waiting_ms: if recovered.is_none() {
                input.cutoff_unix_ms.checked_sub(first)
            } else {
                None
            },
            sources: terminal.iter().map(|(s, _)| (*s).clone()).collect(),
            limitations: vec!["root-cause-association-unknown".into()],
        });
    }
    for incident in &mut incidents {
        for (source, record) in &records {
            if record.source_kind != "closeout" || scope_for(record) != incident.scope() {
                continue;
            }
            let referenced = record.content["incident_id"]
                .as_str()
                .or_else(|| record.content["attempt_id"].as_str())
                .or(record.attempt_id.as_deref());
            let resolves = referenced.is_some_and(|id| {
                aliases
                    .get(&(source.scope.clone(), id.into()))
                    .or_else(|| aliases.get(&(incident.scope().into(), id.into())))
                    .is_some_and(|refs| refs.len() == 1 && refs.contains(&incident.identity))
            }) || (record.operation_id == incident.identity.operation_id
                && referenced.is_none());
            if !resolves
                || incident
                    .first_failure_unix_ms
                    .is_some_and(|t| record.recorded_at_unix_ms < t)
            {
                continue;
            }
            incident.sources.push((*source).clone());
        }
        incident.limitations.extend([
            "intervention-unknown".into(),
            "intervention-source-unavailable".into(),
            "owner-wait-source-unavailable".into(),
        ]);
        incident.sources.sort();
        incident.sources.dedup();
        incident.attempt_ids.sort();
        incident.attempt_ids.dedup();
    }
    incidents.sort_by(|a, b| a.identity.cmp(&b.identity));
    for incident in &incidents {
        if incident.membership == EvidenceMembership::Run {
            for limitation in &incident.limitations {
                result.add_limitation(limitation.clone());
            }
        }
    }
    if incidents
        .windows(2)
        .any(|pair| pair[0].identity == pair[1].identity)
    {
        return Err(FreezeError::Integrity(
            "conflicting canonical incident identities".into(),
        ));
    }
    let unknown_attempts = attempts
        .iter()
        .filter(|a| a.membership == EvidenceMembership::Run && a.outcome == AttemptOutcome::Unknown)
        .count() as u64;
    let unknown_link = incidents
        .iter()
        .filter(|i| {
            i.membership == EvidenceMembership::Run
                && matches!(
                    i.status,
                    RecoveryStatus::Unknown | RecoveryStatus::RecoveryLinkUnknown
                )
        })
        .count() as u64;
    let count = incidents
        .iter()
        .filter(|i| i.membership == EvidenceMembership::Run)
        .count() as u64;
    result.coverage = MetricCoverage {
        decidable: count.saturating_sub(unknown_link),
        expected: Some(count),
    };
    result.missing_count = unknown_attempts + input.missing_references.len() as u64;
    if unknown_attempts > 0
        || !input.missing_references.is_empty()
        || ambiguous_repair_predecessor
        || result.limitations.iter().any(|s| {
            s.starts_with("parent-attempt-unresolved:") || s.starts_with("fix-attempt-ambiguous:")
        })
    {
        result.mark_observed_subset("incident-population-incomplete");
    }
    Ok((
        IncidentCatalog {
            result,
            attempts,
            incidents,
            aliases: aliases
                .into_iter()
                .map(|(k, v)| (k, v.into_iter().collect()))
                .collect(),
        },
        retry_attempts,
    ))
}

pub(super) fn attempts_id_count(
    keys: &BTreeMap<(String, String, String), usize>,
    id: &str,
) -> usize {
    keys.keys().filter(|(_, _, a)| a == id).count()
}

pub(super) fn fresh_task_pass(
    input: &MetricInput,
    population: &str,
    task: &str,
    after: u64,
    allowed: &BTreeSet<(String, String)>,
) -> Result<Option<u64>, FreezeError> {
    let mut subset = input.clone();
    subset
        .evidence
        .retain(|(_, r)| r.recorded_at_unix_ms <= input.cutoff_unix_ms);
    subset.criterion_population(population)?;
    let mut wanted = BTreeSet::new();
    for (_, record) in &mut subset.evidence {
        if record.source_kind != "criterion-manifest" || incident_population(record) != population {
            continue;
        }
        let Some(criteria) = record.content["contract"]["criteria"].as_object_mut() else {
            continue;
        };
        criteria.retain(|_, value| {
            value["mappings"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["task_id"] == task))
        });
        wanted.extend(criteria.keys().cloned());
        record.content["membership_sha256"] =
            serde_json::Value::String(crate::usage::digest_bytes(
                &serde_json::to_vec(&record.content["contract"])
                    .map_err(|e| FreezeError::Integrity(e.to_string()))?,
            ));
    }
    if wanted.is_empty() {
        return Ok(None);
    }
    let mut times = BTreeSet::new();
    for (_, record) in &mut subset.evidence {
        if record.source_kind == "criterion-membership" {
            if let Some(bindings) = record.content["bindings"].as_array_mut() {
                bindings.retain(|b| {
                    b["criterion_id"]
                        .as_str()
                        .is_some_and(|id| wanted.contains(id))
                });
            }
        }
        if record.content["criterion_results"].is_array() {
            let unlinked =
                record.attempt_id.as_ref().is_some_and(|id| {
                    !allowed.contains(&(record.operation_id.clone(), id.clone()))
                }) || record.attempt_id.is_none()
                    && input.evidence.iter().any(|(_, a)| {
                        a.operation_id == record.operation_id
                            && a.attempt_id.as_ref().is_some_and(|id| {
                                !allowed.contains(&(a.operation_id.clone(), id.clone()))
                            })
                    });
            if record.recorded_at_unix_ms <= after || unlinked {
                record.content["criterion_results"] = serde_json::json!([]);
            } else if record.recorded_at_unix_ms <= input.cutoff_unix_ms {
                times.insert(record.recorded_at_unix_ms);
            }
        }
    }
    subset
        .evidence
        .retain(|(_, r)| r.recorded_at_unix_ms <= input.cutoff_unix_ms);
    let passes = |candidate: &MetricInput| -> Result<bool, FreezeError> {
        let report = correctness(candidate, population)?;
        Ok(report.current_pass().state() == MetricState::Complete
            && report
                .current_pass()
                .denominator()
                .is_some_and(|n| n > 0 && report.current_pass().numerator() == Some(n))
            && report.task_convergence().missing_count() == 0
            && report.task_convergence().numerator() == report.task_convergence().denominator())
    };
    if !passes(&subset)? {
        return Ok(None);
    }
    for time in times {
        let mut prefix = subset.clone();
        prefix.evidence.retain(|(_, r)| {
            !r.content["criterion_results"].is_array() || r.recorded_at_unix_ms <= time
        });
        if passes(&prefix)? {
            return Ok(Some(time));
        }
    }
    Ok(None)
}
