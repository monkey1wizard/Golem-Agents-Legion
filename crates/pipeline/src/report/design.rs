use super::{
    evidence::{roster_token, unfenced_roster_lines},
    metrics::{
        correction_effectiveness, incident_catalog, receipt_rejection, state_consistency,
        CorrectionAssessment, CorrectionScope, FailureIncident, ReceiptRejection, RecoveryStatus,
        StateConsistency,
    },
    parse_design_roster_version, EvidenceMembership, EvidenceRecord, FreezeError, MetricInput,
    MetricState, MissingReference,
};
use crate::usage::reconcile::{
    reconcile, Allocation, Contribution, MetricKey, ReconcileInput, Treatment,
};
use dispatch::usage::UsageCategory;
use std::collections::{BTreeMap, BTreeSet};

const ROSTER_HEADER: &str = "| Design ID | Opportunity keys | Cost keys |";
const ROSTER_SEPARATOR: &str = "| --- | --- | --- |";

#[derive(Debug, Clone, PartialEq)]
pub struct DesignEffectiveness {
    pub run_id: String,
    pub population: String,
    pub cutoff_unix_ms: u64,
    pub state: MetricState,
    pub active_roster_version: Option<String>,
    pub run_roster_version: Option<String>,
    pub run_roster_reason: Option<String>,
    pub reason: Option<&'static str>,
    pub causal_effect: CausalEffect,
    pub rows: Vec<DesignRow>,
    pub unmapped: DesignRow,
    pub shared_cost: Vec<SharedDesignCost>,
    pub missing_references: Vec<MissingReference>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CausalEffect {
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesignRow {
    pub design_id: String,
    pub state: MetricState,
    pub opportunities: Vec<DesignOpportunity>,
    pub coverage: DesignCoverage,
    pub receipt_outcomes: Option<ReceiptRejection>,
    pub transition_outcomes: Option<StateConsistency>,
    pub recoveries: Vec<FailureIncident>,
    pub corrections: Vec<CorrectionAssessment>,
    pub cost_basis: DesignCostBasis,
    pub direct_cost: Vec<DesignCost>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesignCoverage {
    pub observed: usize,
    pub decidable: usize,
    pub expected: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesignOpportunity {
    pub kind: String,
    pub gate_id: Option<String>,
    pub records: Vec<EvidenceRecord>,
    pub outcomes: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignCostBasis {
    MeasuredDirect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesignCost {
    Usage {
        contribution_id: String,
        contribution: Contribution,
    },
    AttemptDuration {
        attempt_id: String,
        milliseconds: u64,
    },
    OperationDuration {
        operation_id: String,
        milliseconds: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedDesignCost {
    pub design_ids: Vec<String>,
    pub cost: DesignCost,
}

struct RosterRow<'a> {
    id: &'a str,
    opportunities: Vec<(&'a str, &'a str)>,
    costs: Vec<(&'a str, &'a str)>,
}

fn parse_roster(text: &str) -> Option<Vec<RosterRow<'_>>> {
    let mut tables = unfenced_roster_lines(text).filter(|line| line.trim() == ROSTER_HEADER);
    tables.next()?;
    if tables.next().is_some() {
        return None;
    }
    let mut lines = unfenced_roster_lines(text)
        .skip_while(|line| line.trim() != ROSTER_HEADER)
        .skip(1);
    if lines.next()?.trim() != ROSTER_SEPARATOR {
        return None;
    }
    let mut ids = BTreeSet::new();
    let mut rows = Vec::new();
    for line in lines.take_while(|line| line.trim_start().starts_with('|')) {
        let fields: Vec<_> = line
            .trim()
            .strip_prefix('|')?
            .strip_suffix('|')?
            .split('|')
            .map(|cell| cell.trim().strip_prefix('`')?.strip_suffix('`'))
            .collect::<Option<_>>()?;
        let [id, opportunities, costs] = fields.as_slice() else {
            return None;
        };
        if !roster_token(id) || matches!(*id, "unmapped" | "shared") || !ids.insert(*id) {
            return None;
        }
        rows.push(RosterRow {
            id,
            opportunities: parse_keys(opportunities, &["record", "gate_id", "source_kind"])?,
            costs: parse_keys(costs, &["role", "phase"])?,
        });
    }
    (!rows.is_empty()).then_some(rows)
}

fn parse_keys<'a>(cell: &'a str, kinds: &[&str]) -> Option<Vec<(&'a str, &'a str)>> {
    let mut seen = BTreeSet::new();
    cell.split(',')
        .map(|key| {
            let (kind, value) = key.trim().split_once(':')?;
            (kinds.contains(&kind) && roster_token(value) && seen.insert((kind, value)))
                .then_some((kind, value))
        })
        .collect()
}

impl DesignRow {
    fn new(id: &str, state: MetricState) -> Self {
        Self {
            design_id: id.into(),
            state,
            opportunities: Vec::new(),
            coverage: DesignCoverage {
                observed: 0,
                decidable: 0,
                expected: None,
            },
            receipt_outcomes: None,
            transition_outcomes: None,
            recoveries: Vec::new(),
            corrections: Vec::new(),
            cost_basis: DesignCostBasis::MeasuredDirect,
            direct_cost: Vec::new(),
        }
    }
}

pub fn design_effectiveness(
    input: &MetricInput,
    population: &str,
    roster_text: &str,
) -> Result<DesignEffectiveness, FreezeError> {
    let active = parse_design_roster_version(roster_text);
    let mut saved = input.clone();
    saved
        .evidence
        .retain(|(_, record)| record.recorded_at_unix_ms <= input.cutoff_unix_ms);
    saved.evidence.sort_by(|a, b| a.0.cmp(&b.0));
    let (run_roster_version, run_roster_reason) = run_roster(&saved);
    let mut report = DesignEffectiveness {
        run_id: input.run_id.clone(),
        population: population.into(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        state: MetricState::Unavailable,
        active_roster_version: active.design_roster_version,
        run_roster_version,
        run_roster_reason,
        reason: None,
        causal_effect: CausalEffect::Unknown,
        rows: Vec::new(),
        unmapped: DesignRow::new("unmapped", MetricState::Unavailable),
        shared_cost: Vec::new(),
        missing_references: input.missing_references.clone(),
    };
    if report.active_roster_version.is_none() {
        report.reason = Some(if active.reason.as_deref() == Some("roster-absent") {
            "roster-absent"
        } else {
            "roster-malformed"
        });
        return Ok(report);
    }
    let Some(roster) = parse_roster(roster_text) else {
        report.reason = Some("roster-malformed");
        return Ok(report);
    };
    report.state = MetricState::ObservedSubset;
    report.unmapped.state = report.state;
    if report.active_roster_version != report.run_roster_version {
        report.reason = Some("roster-version-mismatch");
    }
    report.rows = roster
        .iter()
        .map(|row| DesignRow::new(row.id, report.state))
        .collect();
    let records: Vec<_> = saved.population_records(population).collect();
    attribute_opportunities(&records, &roster, &mut report);
    attribute_outcomes(&saved, population, &roster, &mut report)?;
    attribute_cost(&saved, population, &records, &roster, &mut report)?;
    Ok(report)
}

fn run_roster(input: &MetricInput) -> (Option<String>, Option<String>) {
    let versions: BTreeSet<_> = input
        .run_records()
        .filter(|record| record.source_kind == "run" && record.run_id == input.run_id)
        .map(|record| {
            (
                record.content["design_roster_version"].as_str(),
                record.content["design_roster_reason"].as_str(),
            )
        })
        .collect();
    match versions.into_iter().collect::<Vec<_>>().as_slice() {
        [(Some(version), _)] if roster_token(version) => (Some((*version).into()), None),
        [(Some(_), _)] => (None, Some("roster-malformed".into())),
        [(None, reason)] => (
            None,
            Some(reason.unwrap_or("run-roster-version-unknown").into()),
        ),
        [] => (None, Some("run-roster-record-absent".into())),
        _ => (None, Some("run-roster-version-conflict".into())),
    }
}

fn attribute_opportunities(
    records: &[&EvidenceRecord],
    roster: &[RosterRow<'_>],
    report: &mut DesignEffectiveness,
) {
    let mut opportunities = vec![BTreeMap::new(); roster.len() + 1];
    for record in records {
        let kind = match record.source_kind.as_str() {
            "transition-expected" => "transition",
            "verification-expected" => "verification",
            kind => kind,
        };
        let source = record.content["source_kind"].as_str();
        let gate = record.content["gate_id"].as_str().or_else(|| {
            (kind == "gate-result")
                .then(|| record.content["gate"].as_str())
                .flatten()
        });
        let mut attribute = |gate: Option<&str>, outcome: Option<&str>| {
            let matches: Vec<_> = roster
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    if let Some(gate) = gate {
                        return row.opportunities.contains(&("gate_id", gate));
                    }
                    row.opportunities
                        .contains(&("record", record.source_kind.as_str()))
                        || row
                            .opportunities
                            .contains(&("source_kind", source.unwrap_or(&record.source_kind)))
                })
                .map(|(index, _)| index)
                .collect();
            let targets = if matches.is_empty() {
                vec![roster.len()]
            } else {
                matches
            };
            for index in targets {
                let id = if gate.is_some() || matches!(kind, "verification" | "transition") {
                    ""
                } else {
                    &record.event_id
                };
                let opportunity = opportunities[index]
                    .entry((
                        record.operation_id.clone(),
                        kind.to_owned(),
                        gate.map(str::to_owned),
                        id.to_owned(),
                    ))
                    .or_insert_with(|| DesignOpportunity {
                        kind: kind.into(),
                        gate_id: gate.map(str::to_owned),
                        records: Vec::new(),
                        outcomes: BTreeSet::new(),
                    });
                opportunity.records.push((*record).clone());
                if let Some(outcome) = outcome {
                    opportunity.outcomes.insert(outcome.into());
                }
            }
        };
        let facts = &record.content;
        let outcome = if kind == "phase" {
            facts["test_verdict"]
                .as_str()
                .or_else(|| facts["pipeline_evidence"]["executor_terminal_state"].as_str())
        } else {
            facts["decision"]
                .as_str()
                .or_else(|| facts["outcome"].as_str())
                .or_else(|| facts["status"].as_str())
        };
        attribute(
            gate,
            outcome.filter(|value| !matches!(*value, "expected" | "unknown" | "not-run")),
        );
        if kind == "phase" {
            if let Some(gates) = facts["pipeline_evidence"]["gates"].as_array() {
                for gate in gates {
                    if let Some(id) = gate["gate_id"].as_str() {
                        attribute(Some(id), gate["outcome"].as_str());
                    }
                }
            }
        }
    }
    for (row, opportunities) in report
        .rows
        .iter_mut()
        .chain([&mut report.unmapped])
        .zip(opportunities)
    {
        row.opportunities = opportunities.into_values().collect();
        row.coverage.observed = row.opportunities.len();
        row.coverage.decidable = row
            .opportunities
            .iter()
            .filter(|o| o.outcomes.len() == 1)
            .count();
    }
}

fn attribute_outcomes(
    input: &MetricInput,
    population: &str,
    roster: &[RosterRow<'_>],
    report: &mut DesignEffectiveness,
) -> Result<(), FreezeError> {
    let correction_row = roster.iter().position(|row| {
        row.opportunities
            .iter()
            .any(|&(key, value)| matches!(key, "record" | "source_kind") && value == "correction")
    });
    let corrections = correction_row
        .filter(|_| {
            input
                .evidence
                .iter()
                .any(|(_, record)| record.source_kind == "correction")
        })
        .map(|_| correction_effectiveness(input, population, CorrectionScope::Run))
        .transpose()?;
    let catalog;
    let catalog = if let Some(corrections) = &corrections {
        &corrections.catalog
    } else {
        catalog = incident_catalog(input, population)?;
        &catalog
    };
    for row in report.rows.iter_mut().chain([&mut report.unmapped]) {
        let records: Vec<_> = row.opportunities.iter().flat_map(|o| &o.records).collect();
        let attempts: BTreeSet<_> = records
            .iter()
            .filter_map(|r| r.attempt_id.as_deref())
            .collect();
        let source_keys: BTreeSet<_> = records
            .iter()
            .map(|r| (r.run_id.as_str(), r.event_id.as_str()))
            .collect();
        row.recoveries = catalog
            .incidents()
            .iter()
            .filter(|incident| {
                *incident.membership() == EvidenceMembership::Run
                    && incident.status() == RecoveryStatus::Recovered
                    && (incident
                        .attempt_ids()
                        .iter()
                        .any(|id| attempts.contains(id.as_str()))
                        || incident.sources().iter().any(|source| {
                            source_keys.contains(&(source.scope.as_str(), source.event_id.as_str()))
                        }))
            })
            .cloned()
            .collect();
        for kind in ["verification", "transition"] {
            let sources: BTreeSet<_> = row
                .opportunities
                .iter()
                .filter(|o| o.kind == kind)
                .flat_map(|o| {
                    o.records.iter().map(|r| {
                        (
                            r.operation_id.as_str(),
                            r.source_kind.as_str(),
                            r.event_id.as_str(),
                        )
                    })
                })
                .collect();
            if sources.is_empty() {
                continue;
            }
            let mut selected = input.clone();
            selected.evidence.retain(|(_, record)| {
                sources.contains(&(
                    record.operation_id.as_str(),
                    record.source_kind.as_str(),
                    record.event_id.as_str(),
                ))
            });
            if kind == "verification" {
                row.receipt_outcomes = Some(receipt_rejection(&selected, population));
            } else {
                row.transition_outcomes = Some(state_consistency(&selected, population));
            }
        }
    }
    if let (Some(index), Some(corrections)) = (correction_row, corrections) {
        report.rows[index].corrections = corrections.corrections;
    }
    Ok(())
}

#[derive(Default)]
struct AttemptCostKeys {
    phases: BTreeSet<String>,
    roles: BTreeSet<String>,
}

fn attribute_cost(
    input: &MetricInput,
    population: &str,
    records: &[&EvidenceRecord],
    roster: &[RosterRow<'_>],
    report: &mut DesignEffectiveness,
) -> Result<(), FreezeError> {
    let mut attempts: BTreeMap<&str, AttemptCostKeys> = BTreeMap::new();
    for record in records
        .iter()
        .filter(|r| r.source_kind != "workdir-observation")
    {
        if let Some(id) = record.attempt_id.as_deref() {
            let keys = attempts.entry(id).or_default();
            keys.phases.insert(record.phase.to_ascii_lowercase());
            if record.source_kind == "attempt-usage" {
                if let Some(role) = record.content["role"]["value"].as_str() {
                    keys.roles.insert(role.to_ascii_lowercase());
                }
            }
        }
    }
    let excluded_attempts: BTreeSet<_> = input
        .evidence
        .iter()
        .filter_map(|(source, record)| {
            (record.source_kind != "workdir-observation"
                && (source.membership != EvidenceMembership::Run
                    || record.content["population"].as_str().unwrap_or("actual") != population))
                .then_some(record.attempt_id.as_deref())
                .flatten()
        })
        .collect();
    let in_population = |id: Option<&str>| match id {
        Some(id) if attempts.contains_key(id) => !excluded_attempts.contains(id),
        _ => population == "actual" && !id.is_some_and(|id| excluded_attempts.contains(id)),
    };
    let observations: Vec<_> = input
        .observations
        .iter()
        .filter(|record| {
            let identity = &record.observation.identity;
            identity
                .run_id
                .as_deref()
                .is_none_or(|run| run == input.run_id)
                && in_population(identity.attempt_id.as_deref())
        })
        .cloned()
        .collect();
    let intervals: Vec<_> = input
        .intervals
        .iter()
        .filter(|interval| {
            interval.end_unix_ms <= input.cutoff_unix_ms
                && in_population(Some(&interval.attempt_id))
        })
        .cloned()
        .collect();
    let reconciliation = reconcile(ReconcileInput {
        run_id: input.run_id.clone(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        observations: observations.clone(),
        intervals: intervals.clone(),
    })
    .map_err(|error| FreezeError::Integrity(error.to_string()))?;
    let identity_by_id: BTreeMap<_, _> = observations
        .iter()
        .map(|record| (record.observation_id.as_str(), &record.observation.identity))
        .collect();
    let mut attribute =
        |cost, keys: Option<&AttemptCostKeys>, phase: Option<&str>, inseparable: bool| {
            let matches: Vec<_> = roster
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    row.costs.iter().any(|&(kind, value)| {
                        let has_value = |values: &BTreeSet<String>| {
                            values.iter().any(|saved| saved.eq_ignore_ascii_case(value))
                        };
                        match kind {
                            "phase" => {
                                phase.is_some_and(|saved: &str| saved.eq_ignore_ascii_case(value))
                                    || keys.is_some_and(|keys| has_value(&keys.phases))
                            }
                            "role" => keys.is_some_and(|keys| has_value(&keys.roles)),
                            _ => false,
                        }
                    })
                })
                .map(|(index, _)| index)
                .collect();
            match matches.as_slice() {
                [] => report.unmapped.direct_cost.push(cost),
                [index] if !inseparable => report.rows[*index].direct_cost.push(cost),
                _ => report.shared_cost.push(SharedDesignCost {
                    design_ids: matches
                        .into_iter()
                        .map(|index| roster[index].id.into())
                        .collect(),
                    cost,
                }),
            }
        };
    for contribution in reconciliation.contributions {
        let non_additive = matches!(contribution.treatment, Treatment::NonAdditive(_));
        if contribution.contributed.is_none() && !(non_additive && contribution.reported.is_some())
        {
            continue;
        }
        let identity = identity_by_id[contribution.observation_id.as_str()];
        let keys = identity
            .attempt_id
            .as_deref()
            .and_then(|id| attempts.get(id));
        let known_run = identity.run_id.is_some() || keys.is_some();
        let phase = identity.phase.as_deref().filter(|_| known_run);
        let phase_disagrees = phase.zip(keys).is_some_and(|(phase, keys)| {
            keys.phases
                .iter()
                .any(|saved| !saved.eq_ignore_ascii_case(phase))
        });
        let inseparable = non_additive
            || matches!(&contribution.allocation,
            Allocation::Unallocated(reason) if reason == "shared_session")
            || keys.is_some_and(|keys| keys.roles.len() > 1 || keys.phases.len() > 1)
            || phase_disagrees;
        attribute(
            DesignCost::Usage {
                contribution_id: contribution_id(&contribution),
                contribution,
            },
            keys,
            phase,
            inseparable,
        );
    }
    for interval in intervals {
        let keys = attempts.get(interval.attempt_id.as_str());
        attribute(
            DesignCost::AttemptDuration {
                attempt_id: interval.attempt_id,
                milliseconds: interval.end_unix_ms - interval.start_unix_ms,
            },
            keys,
            None,
            keys.is_some_and(|keys| keys.roles.len() > 1 || keys.phases.len() > 1),
        );
    }
    let mut operations = BTreeMap::new();
    for record in records.iter().filter(|r| {
        matches!(
            r.source_kind.as_str(),
            "operation-end" | "operation-interrupted" | "transition"
        )
    }) {
        if let Some(ms) = record.content["duration_ms"].as_u64() {
            let key = (record.phase.as_str(), ms);
            if operations
                .insert(record.operation_id.as_str(), key)
                .is_some_and(|prior| prior != key)
            {
                return Err(FreezeError::Integrity(format!(
                    "conflicting operation duration:{}",
                    record.operation_id
                )));
            }
        }
    }
    for (id, (phase, milliseconds)) in operations {
        attribute(
            DesignCost::OperationDuration {
                operation_id: id.into(),
                milliseconds,
            },
            None,
            Some(phase),
            false,
        );
    }
    Ok(())
}

fn contribution_id(row: &Contribution) -> String {
    let metric = match row.metric {
        MetricKey::Tokens(UsageCategory::Input) => "input",
        MetricKey::Tokens(UsageCategory::Output) => "output",
        MetricKey::Tokens(UsageCategory::CachedInput) => "cached_input",
        MetricKey::Tokens(UsageCategory::CacheWrite) => "cache_write",
        MetricKey::Tokens(UsageCategory::Reasoning) => "reasoning",
        MetricKey::Tokens(UsageCategory::Other) => "other",
        MetricKey::Cost => "cost",
    };
    format!("{}/{metric}", row.observation_id)
}
