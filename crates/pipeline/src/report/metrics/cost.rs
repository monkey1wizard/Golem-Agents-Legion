use super::*;

#[derive(Debug, Clone, PartialEq)]
pub struct CostMeasure {
    pub total: MetricResult,
    pub per_task: MetricResult,
    pub failure: MetricResult,
    pub retry: MetricResult,
    pub failure_share: MetricResult,
    pub retry_share: MetricResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoneyBasis {
    Provider,
    RateEstimate,
    RecordedEstimate,
    ConfirmedCharge,
    Credit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MoneyEfficiency {
    pub basis: MoneyBasis,
    pub unit: Option<dispatch::usage::MoneyUnit>,
    pub kind: Option<dispatch::usage::MoneyKind>,
    pub costs: CostMeasure,
}

#[derive(Debug, Clone, Default)]
pub struct CostAccountingInputs<'a> {
    pub snapshot: Option<&'a crate::usage::UsageSnapshot>,
    pub rates: Option<&'a crate::usage::pricing::RateSet>,
    pub pricing_inputs: &'a [crate::usage::pricing::PricingInput],
    pub assessment: Option<&'a crate::usage::assessment::AssessmentRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CostEfficiency {
    pub result: MetricResult,
    pub accepted_tasks: MetricResult,
    pub tokens: CostMeasure,
    pub token_categories: Vec<(dispatch::usage::UsageCategory, CostMeasure)>,
    pub money: Vec<MoneyEfficiency>,
    pub cache_share: MetricResult,
    pub reasoning_share: MetricResult,
    pub capture_coverage: MetricResult,
    pub token_coverage: MetricResult,
    pub model_coverage: MetricResult,
    pub cost_coverage: MetricResult,
    pub elapsed_ms: MetricResult,
    pub elapsed_per_task_ms: MetricResult,
    pub active_ms: CostMeasure,
    pub role_ms: CostMeasure,
    pub role_times_ms: BTreeMap<String, MetricResult>,
    pub phase_times_ms: BTreeMap<String, MetricResult>,
    pub operation_active_ms: MetricResult,
    pub operation_phase_ms: BTreeMap<String, MetricResult>,
    pub throughput_per_hour: MetricResult,
    pub intervention: MetricResult,
    pub owner_wait_ms: Option<u64>,
    pub unrecovered_waiting_ms: Option<u64>,
    pub rate_set_digest: Option<String>,
    pub assessment: Option<crate::usage::assessment::Assessment>,
    pub reconciliation: crate::usage::Reconciliation,
}

pub fn cost_efficiency(
    input: &MetricInput,
    population: &str,
) -> Result<CostEfficiency, FreezeError> {
    cost_efficiency_with_inputs(input, population, &CostAccountingInputs::default())
}

#[derive(Default)]
pub(super) struct CostAmounts {
    total: Option<Decimal>,
    failure: Decimal,
    retry: Decimal,
    complete: bool,
    classified: bool,
    retry_known: bool,
    unknown_failure: Decimal,
}

impl CostAmounts {
    fn add(
        &mut self,
        amount: Decimal,
        outcome: AttemptOutcome,
        retry: Option<bool>,
    ) -> Result<(), FreezeError> {
        self.total = Some(cost_add(self.total.unwrap_or_default(), amount)?);
        if outcome == AttemptOutcome::Failed {
            self.failure = cost_add(self.failure, amount)?;
        }
        if retry == Some(true) {
            self.retry = cost_add(self.retry, amount)?;
        }
        self.classified &= outcome != AttemptOutcome::Unknown || amount == Decimal::ZERO;
        if outcome == AttemptOutcome::Unknown {
            self.unknown_failure = cost_add(self.unknown_failure, amount)?;
        }
        self.retry_known &= retry.is_some() || amount == Decimal::ZERO;
        Ok(())
    }
}

pub(super) fn cost_add(left: Decimal, right: Decimal) -> Result<Decimal, FreezeError> {
    left.checked_add(right)
        .ok_or_else(|| FreezeError::Integrity("cost arithmetic overflow".into()))
}

pub(super) fn cost_total(
    template: &MetricResult,
    amount: Option<Decimal>,
    complete: bool,
    unit: &str,
) -> MetricResult {
    let mut result = template.clone();
    result.unit = unit.into();
    result.numerator = None;
    result.denominator = None;
    result.value = None;
    result.lower_bound = None;
    result.upper_bound = None;
    result.decimal_total = amount;
    result.decimal_lower_bound = None;
    result.state = if amount.is_none() {
        MetricState::Unavailable
    } else if complete {
        MetricState::Complete
    } else {
        MetricState::ObservedSubset
    };
    if !complete && matches!(unit, "tokens" | "milliseconds") {
        result.decimal_lower_bound = amount.filter(|value| *value >= Decimal::ZERO);
    }
    if matches!(unit, "tokens" | "milliseconds") {
        use rust_decimal::prelude::ToPrimitive;
        result.numerator = amount.and_then(|value| value.to_u64());
        if complete {
            result.value = amount.and_then(|value| value.to_f64());
        }
    }
    result
}

pub(super) fn cost_unit_cost(total: &MetricResult, accepted: &MetricResult) -> MetricResult {
    let mut result = total.clone();
    result.unit = format!("{}/accepted-task", total.unit);
    result.value = None;
    result.decimal_total = None;
    result.decimal_lower_bound = None;
    result.lower_bound = None;
    result.upper_bound = None;
    let count = (accepted.denominator.is_some() && accepted.missing_count == 0)
        .then_some(accepted.numerator)
        .flatten();
    result.denominator = count;
    match count {
        Some(0) => {
            result.state = MetricState::NotApplicable;
            result.add_limitation("zero-accepted-tasks".into());
        }
        Some(count) => {
            result.decimal_total = total
                .decimal_total
                .and_then(|v| v.checked_div(Decimal::from(count)));
            result.decimal_lower_bound = total
                .decimal_lower_bound
                .and_then(|v| v.checked_div(Decimal::from(count)));
            if total.state == MetricState::Complete
                && matches!(total.unit.as_str(), "tokens" | "milliseconds")
            {
                use rust_decimal::prelude::ToPrimitive;
                result.value = result.decimal_total.and_then(|v| v.to_f64());
            }
        }
        None => {
            result.state = MetricState::Unavailable;
            result.add_limitation("accepted-task-count-unknown".into());
        }
    }
    result
}

pub(super) fn cost_share(
    template: &MetricResult,
    part: Decimal,
    total: Option<Decimal>,
    complete: bool,
) -> MetricResult {
    use rust_decimal::prelude::ToPrimitive;
    let mut result = cost_total(template, Some(part), complete, "ratio");
    result.numerator = part.to_u64().filter(|_| part.fract().is_zero());
    result.denominator = total.and_then(|v| v.to_u64().filter(|_| v.fract().is_zero()));
    result.value = None;
    result.decimal_total = None;
    result.decimal_lower_bound = None;
    if total.is_none() {
        result.state = MetricState::Unavailable;
        result.numerator = None;
    } else if complete {
        match total {
            Some(value) if value == Decimal::ZERO => {
                result.state = MetricState::NotApplicable;
                result.add_limitation("zero-denominator".into());
            }
            Some(value) => {
                result.decimal_total = part.checked_div(value);
                result.value = result.decimal_total.and_then(|v| v.to_f64());
            }
            None => result.state = MetricState::Unavailable,
        }
    } else {
        result.denominator = None;
    }
    result
}

pub(super) fn cost_measure(
    template: &MetricResult,
    amounts: &CostAmounts,
    accepted: &MetricResult,
    unit: &str,
) -> CostMeasure {
    let retry_complete = amounts.complete
        && amounts.retry_known
        && !template.limitations.iter().any(|reason| {
            reason.starts_with("parent-attempt-unresolved:")
                || reason.starts_with("repair-predecessor-unknown:")
                || reason.starts_with("fix-attempt-ambiguous:")
        });
    let total = cost_total(template, amounts.total, amounts.complete, unit);
    let failure = cost_total(
        template,
        amounts.total.map(|_| amounts.failure),
        amounts.complete && amounts.classified,
        unit,
    );
    let retry = cost_total(
        template,
        amounts.total.map(|_| amounts.retry),
        retry_complete,
        unit,
    );
    let mut failure_share = cost_share(
        template,
        amounts.failure,
        amounts.total,
        amounts.complete && amounts.classified,
    );
    if amounts.complete
        && !amounts.classified
        && amounts.failure >= Decimal::ZERO
        && amounts.unknown_failure > Decimal::ZERO
    {
        use rust_decimal::prelude::ToPrimitive;
        if let Some(total) = amounts.total.filter(|v| *v > Decimal::ZERO) {
            let upper = amounts.failure.checked_add(amounts.unknown_failure);
            if upper.is_some_and(|upper| upper <= total) {
                failure_share.state = MetricState::Interval;
                failure_share.denominator = total.to_u64().filter(|_| total.fract().is_zero());
                failure_share.lower_bound =
                    amounts.failure.checked_div(total).and_then(|v| v.to_f64());
                failure_share.upper_bound = upper
                    .and_then(|v| v.checked_div(total))
                    .and_then(|v| v.to_f64());
                failure_share.missing_count = amounts.unknown_failure.to_u64().unwrap_or(1);
            }
        }
    }
    CostMeasure {
        per_task: cost_unit_cost(&total, accepted),
        failure_share,
        retry_share: cost_share(template, amounts.retry, amounts.total, retry_complete),
        total,
        failure,
        retry,
    }
}

pub(super) fn cost_token_metric(
    tokens: &dispatch::usage::TokenUsage,
    category: dispatch::usage::UsageCategory,
) -> &dispatch::usage::TokenMetric {
    use dispatch::usage::UsageCategory::*;
    match category {
        Input => &tokens.input,
        Output => &tokens.output,
        CachedInput => &tokens.cached_input,
        CacheWrite => &tokens.cache_write,
        Reasoning => &tokens.reasoning,
        Other => &tokens.other,
    }
}

pub(super) fn cost_token_metric_mut(
    tokens: &mut dispatch::usage::TokenUsage,
    category: dispatch::usage::UsageCategory,
) -> &mut dispatch::usage::TokenMetric {
    use dispatch::usage::UsageCategory::*;
    match category {
        Input => &mut tokens.input,
        Output => &mut tokens.output,
        CachedInput => &mut tokens.cached_input,
        CacheWrite => &mut tokens.cache_write,
        Reasoning => &mut tokens.reasoning,
        Other => &mut tokens.other,
    }
}

pub fn cost_efficiency_with_inputs(
    input: &MetricInput,
    population: &str,
    accounting: &CostAccountingInputs<'_>,
) -> Result<CostEfficiency, FreezeError> {
    use crate::usage::reconcile::{
        reconcile, Amount, MetricKey, ReconcileInput, Treatment, TOKEN_CATEGORIES,
    };
    use dispatch::usage::{Availability, CounterRelation, MoneyKind, MoneyUnit, UsageCategory};
    let mut scoped = input.clone();
    scoped
        .evidence
        .retain(|(_, r)| r.recorded_at_unix_ms <= input.cutoff_unix_ms);
    scoped.evidence.sort_by(|a, b| a.0.cmp(&b.0));
    let selected_ids: BTreeSet<_> = scoped
        .population_records(population)
        .filter(|r| r.source_kind != "workdir-observation")
        .filter_map(|r| r.attempt_id.clone())
        .collect();
    let excluded_ids: BTreeSet<_> = scoped
        .run_records()
        .filter(|r| r.source_kind != "workdir-observation" && incident_population(r) != population)
        .filter_map(|r| r.attempt_id.clone())
        .collect();
    scoped.observations.retain(|o| {
        let identity = &o.observation.identity;
        let windows: Vec<_> = TOKEN_CATEGORIES
            .iter()
            .filter_map(|c| cost_token_metric(&o.observation.tokens, *c).count.window)
            .chain(o.observation.cost.window)
            .collect();
        let after_cutoff = !windows.is_empty()
            && windows
                .iter()
                .all(|w| w.end_unix_ms() > input.cutoff_unix_ms);
        !identity
            .run_id
            .as_deref()
            .is_some_and(|r| r != input.run_id)
            && !after_cutoff
            && (population == "actual"
                && !identity
                    .attempt_id
                    .as_ref()
                    .is_some_and(|id| excluded_ids.contains(id) && !selected_ids.contains(id))
                || identity
                    .attempt_id
                    .as_ref()
                    .is_some_and(|id| selected_ids.contains(id)))
    });
    let accepted = correctness(&scoped, population)?.task_convergence().clone();
    let (catalog, retry_attempts) = derive_incident_catalog(&scoped, population)?;
    let attempts: Vec<_> = catalog
        .attempts()
        .iter()
        .filter(|a| a.membership == EvidenceMembership::Run)
        .collect();
    let mut template = input.metric_result("cost-efficiency-v1", population, "usage");
    template.source_ids.sort();
    template.source_ids.dedup();
    for observation in &input.observations {
        if observation.observation.identity.run_id.as_deref() == Some(&input.run_id)
            && TOKEN_CATEGORIES
                .iter()
                .filter_map(|c| {
                    cost_token_metric(&observation.observation.tokens, *c)
                        .count
                        .window
                })
                .chain(observation.observation.cost.window)
                .any(|w| w.end_unix_ms() > input.cutoff_unix_ms)
        {
            template.add_limitation(format!("post-cutoff-usage:{}", observation.observation_id));
        }
    }
    template
        .limitations
        .extend(catalog.result().limitations.iter().cloned());
    for (source, record) in &input.evidence {
        if record.recorded_at_unix_ms > input.cutoff_unix_ms
            && incident_population(record) == population
        {
            template.add_limitation(format!("post-cutoff:{}:{}", source.scope, source.event_id));
        }
    }
    let records: Vec<_> = scoped.population_records(population).collect();
    let expected: BTreeSet<_> = records
        .iter()
        .filter(|r| r.source_kind == "attempt-expected")
        .filter_map(|r| r.attempt_id.as_deref())
        .collect();
    let mut bad = BTreeSet::new();
    for r in &records {
        if r.source_kind == "capture-gap" {
            template.add_limitation(format!("capture-write-gap:{}", r.event_id));
            bad.insert(r.event_id.clone());
        }
        if r.source_kind == "attempt-usage" && r.content["completeness"] != "complete" {
            bad.insert(r.attempt_id.clone().unwrap_or_else(|| r.event_id.clone()));
            template.add_limitation(format!(
                "usage-parse-incomplete:{}:{}",
                r.event_id, r.content
            ));
        }
    }
    let other_population: BTreeSet<_> = scoped
        .run_records()
        .filter(|r| r.source_kind != "workdir-observation" && incident_population(r) != population)
        .filter_map(|r| r.attempt_id.as_deref())
        .collect();
    let mut observations = BTreeMap::new();
    for record in &scoped.observations {
        let identity = &record.observation.identity;
        if identity
            .run_id
            .as_deref()
            .is_some_and(|r| r != input.run_id)
            || identity.attempt_id.as_deref().is_some_and(|a| {
                other_population.contains(a)
                    && !attempts.iter().any(|candidate| candidate.attempt_id == a)
            })
            || population != "actual"
                && !identity
                    .attempt_id
                    .as_deref()
                    .is_some_and(|a| attempts.iter().any(|candidate| candidate.attempt_id == a))
        {
            continue;
        }
        let windows: Vec<_> = TOKEN_CATEGORIES
            .iter()
            .filter_map(|c| {
                cost_token_metric(&record.observation.tokens, *c)
                    .count
                    .window
            })
            .chain(record.observation.cost.window)
            .collect();
        if windows
            .iter()
            .any(|w| w.end_unix_ms() > input.cutoff_unix_ms)
        {
            template.add_limitation(format!("post-cutoff-usage:{}", record.observation_id));
        }
        if !windows.is_empty()
            && windows
                .iter()
                .all(|w| w.end_unix_ms() > input.cutoff_unix_ms)
        {
            continue;
        }
        if let Some(prior) = observations.insert(record.observation_id.clone(), record.clone()) {
            if prior != *record {
                return Err(FreezeError::Integrity(record.observation_id.clone()));
            }
        }
        if identity.run_id.is_none() {
            bad.insert(record.observation_id.clone());
            template.add_limitation(format!("run-association-unknown:{}", record.observation_id));
        }
    }
    let observations: Vec<_> = observations.into_values().collect();
    for id in &expected {
        let usage: Vec<_> = records
            .iter()
            .filter(|r| r.source_kind == "attempt-usage" && r.attempt_id.as_deref() == Some(*id))
            .collect();
        if usage.is_empty()
            || !observations
                .iter()
                .any(|o| o.observation.identity.attempt_id.as_deref() == Some(*id))
        {
            bad.insert((*id).into());
            template.add_limitation(format!("expected-attempt-usage-missing:{id}"));
        }
    }
    for a in &attempts {
        if !expected.contains(a.attempt_id.as_str()) {
            bad.insert(a.attempt_id.clone());
            template.add_limitation(format!("attempt-expectation-missing:{}", a.attempt_id));
        }
    }
    let capture_complete =
        !expected.is_empty() && bad.is_empty() && input.missing_references.is_empty();
    template.missing_count = bad.len() as u64 + input.missing_references.len() as u64;
    template.coverage = MetricCoverage {
        decidable: expected.iter().filter(|id| !bad.contains(**id)).count() as u64,
        expected: (!expected.is_empty()).then_some(expected.len() as u64),
    };
    if expected.is_empty() {
        template.add_limitation("expected-attempt-population-unknown".into());
    }
    let classify = |id: Option<&str>| {
        let matching: Vec<_> = attempts
            .iter()
            .filter(|a| Some(a.attempt_id.as_str()) == id)
            .collect();
        (
            if let [a] = matching.as_slice() {
                a.outcome
            } else {
                AttemptOutcome::Unknown
            },
            if let [a] = matching.as_slice() {
                Some(retry_attempts.contains(&(
                    a.scope.clone(),
                    a.operation_id.clone(),
                    a.attempt_id.clone(),
                )))
            } else {
                None
            },
        )
    };
    let observation_index: BTreeMap<_, _> = observations
        .iter()
        .map(|o| (o.observation_id.as_str(), o))
        .collect();
    let mut intervals = BTreeMap::new();
    for interval in &input.intervals {
        if !attempts.iter().any(|a| a.attempt_id == interval.attempt_id) {
            if population != "actual"
                || excluded_ids.contains(&interval.attempt_id)
                || catalog.attempts().iter().any(|a| {
                    a.attempt_id == interval.attempt_id
                        && a.membership == EvidenceMembership::Context
                })
            {
                continue;
            }
            template.add_limitation(format!(
                "interval-attribution-unknown:{}",
                interval.attempt_id
            ));
        }
        if let Some(prior) = intervals.insert(interval.attempt_id.clone(), interval.clone()) {
            if prior != *interval {
                return Err(FreezeError::Integrity(interval.attempt_id.clone()));
            }
        }
        if interval.end_unix_ms > input.cutoff_unix_ms {
            template.add_limitation(format!("post-cutoff-interval:{}", interval.attempt_id));
        }
    }
    let intervals: Vec<_> = intervals.into_values().collect();
    let reconciliation = reconcile(ReconcileInput {
        run_id: input.run_id.clone(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        observations: observations.clone(),
        intervals: intervals.clone(),
    })
    .map_err(|e| FreezeError::Integrity(e.to_string()))?;
    let mut subset_observations = observations.clone();
    for record in &mut subset_observations {
        for category in TOKEN_CATEGORIES {
            let metric = cost_token_metric_mut(&mut record.observation.tokens, category);
            if matches!(metric.relation, CounterRelation::SubsetOf { .. }) {
                metric.relation = CounterRelation::Exclusive;
            }
        }
    }
    let subsets = reconcile(ReconcileInput {
        run_id: input.run_id.clone(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        observations: subset_observations,
        intervals: Vec::new(),
    })
    .map_err(|e| FreezeError::Integrity(e.to_string()))?;
    let rows: BTreeMap<_, _> = reconciliation
        .contributions
        .iter()
        .map(|r| ((r.observation_id.as_str(), format!("{:?}", r.metric)), r))
        .collect();
    let accepted_subset = |row: &crate::usage::reconcile::Contribution| -> bool {
        let MetricKey::Tokens(category) = row.metric else {
            return false;
        };
        let observation = &observation_index[row.observation_id.as_str()].observation;
        let CounterRelation::SubsetOf { category: parent } =
            cost_token_metric(&observation.tokens, category).relation
        else {
            return false;
        };
        rows.get(&(
            row.observation_id.as_str(),
            format!("{:?}", MetricKey::Tokens(parent)),
        ))
        .is_some_and(|p| p.treatment == Treatment::Included)
    };
    let mut token_amounts = CostAmounts {
        complete: capture_complete,
        classified: true,
        retry_known: true,
        ..Default::default()
    };
    let mut categories = Vec::new();
    for category in TOKEN_CATEGORIES {
        let mut amounts = CostAmounts {
            complete: capture_complete,
            classified: true,
            retry_known: true,
            ..Default::default()
        };
        for row in reconciliation
            .contributions
            .iter()
            .filter(|r| r.metric == MetricKey::Tokens(category))
        {
            let (outcome, retry) = classify(
                observation_index[row.observation_id.as_str()]
                    .observation
                    .identity
                    .attempt_id
                    .as_deref(),
            );
            match &row.contributed {
                Some(Amount::Tokens(value)) => {
                    amounts.add(Decimal::from(*value), outcome, retry)?;
                    token_amounts.add(Decimal::from(*value), outcome, retry)?;
                }
                _ if matches!(
                    row.treatment,
                    Treatment::Unknown(_) | Treatment::NonAdditive(_)
                ) =>
                {
                    amounts.complete = false;
                    token_amounts.complete = false;
                    template.add_limitation(format!(
                        "token-coverage:{}:{category:?}:{:?}",
                        row.observation_id, row.treatment
                    ));
                }
                _ => {}
            }
        }
        for row in subsets
            .contributions
            .iter()
            .filter(|r| r.metric == MetricKey::Tokens(category) && accepted_subset(r))
        {
            if let Some(Amount::Tokens(value)) = row.contributed {
                let CounterRelation::SubsetOf { category: parent } = cost_token_metric(
                    &observation_index[row.observation_id.as_str()]
                        .observation
                        .tokens,
                    category,
                )
                .relation
                else {
                    continue;
                };
                let parent_row = rows[&(
                    row.observation_id.as_str(),
                    format!("{:?}", MetricKey::Tokens(parent)),
                )];
                if matches!(parent_row.contributed, Some(Amount::Tokens(total)) if value > total) {
                    return Err(FreezeError::Integrity(format!(
                        "subset exceeds accepted parent:{}:{category:?}",
                        row.observation_id
                    )));
                }
                let (outcome, retry) = classify(
                    observation_index[row.observation_id.as_str()]
                        .observation
                        .identity
                        .attempt_id
                        .as_deref(),
                );
                amounts.add(Decimal::from(value), outcome, retry)?;
            } else if matches!(
                row.treatment,
                Treatment::Unknown(_) | Treatment::NonAdditive(_)
            ) {
                amounts.complete = false;
            }
        }
        categories.push((category, amounts));
    }
    let token_categories = categories
        .iter()
        .map(|(c, a)| (*c, cost_measure(&template, a, &accepted, "tokens")))
        .collect();
    let category_amount = |category| {
        categories
            .iter()
            .find(|(c, _)| *c == category)
            .map(|(_, a)| a)
    };
    let subset_share = |part, parent| {
        let part = category_amount(part);
        let base = reconciliation.run.token(parent);
        let mut denominator = base.total.map(Decimal::from);
        if let Some(part) = part {
            let Some(part_total) = part.total else {
                return cost_total(&template, None, false, "ratio");
            };
            let exclusive = reconciliation
                .run
                .token(if parent == UsageCategory::Input {
                    UsageCategory::CachedInput
                } else {
                    UsageCategory::Reasoning
                })
                .total
                .unwrap_or(0);
            denominator = denominator.and_then(|d| d.checked_add(Decimal::from(exclusive)));
            cost_share(
                &template,
                part_total,
                denominator,
                part.complete && base.complete,
            )
        } else {
            cost_total(&template, None, false, "ratio")
        }
    };
    let cache_share = subset_share(UsageCategory::CachedInput, UsageCategory::Input);
    let reasoning_share = subset_share(UsageCategory::Reasoning, UsageCategory::Output);
    let mut money = Vec::new();
    for row in reconciliation
        .contributions
        .iter()
        .filter(|r| r.metric == MetricKey::Cost)
    {
        if let Treatment::Unknown(reason) | Treatment::NonAdditive(reason) = &row.treatment {
            template.add_limitation(format!("money-coverage:{}:{reason}", row.observation_id));
        }
    }
    for subtotal in &reconciliation.run.cost {
        let Some(amount) = &subtotal.subtotal.total else {
            continue;
        };
        let basis = match (&amount.unit, amount.kind) {
            (MoneyUnit::Credit(_), _) => MoneyBasis::Credit,
            (_, MoneyKind::ProviderReported) => MoneyBasis::Provider,
            (_, MoneyKind::Estimated) => MoneyBasis::RecordedEstimate,
            (_, MoneyKind::ConfirmedCharge) => MoneyBasis::ConfirmedCharge,
        };
        let mut amounts = CostAmounts {
            complete: capture_complete && subtotal.subtotal.complete,
            classified: true,
            retry_known: true,
            ..Default::default()
        };
        for row in &reconciliation.contributions {
            if let Some(Amount::Money(value)) = &row.contributed {
                if value.unit == amount.unit && value.kind == amount.kind {
                    let observation = &observation_index[row.observation_id.as_str()].observation;
                    if value.kind == MoneyKind::ConfirmedCharge
                        && (observation.cost.descendants
                            == dispatch::usage::DescendantScope::Unknown
                            || TOKEN_CATEGORIES.iter().any(|category| {
                                cost_token_metric(&observation.tokens, *category)
                                    .count
                                    .descendants
                                    != observation.cost.descendants
                            }))
                    {
                        amounts.complete = false;
                        template.add_limitation(format!(
                            "confirmed-charge-scope-unavailable:{}",
                            row.observation_id
                        ));
                        continue;
                    }
                    let (outcome, retry) = classify(
                        observation_index[row.observation_id.as_str()]
                            .observation
                            .identity
                            .attempt_id
                            .as_deref(),
                    );
                    amounts.add(value.amount, outcome, retry)?;
                }
            }
        }
        let unit = match &amount.unit {
            MoneyUnit::Currency(c) => c.as_str(),
            MoneyUnit::Credit(c) => c.as_str(),
        };
        money.push(MoneyEfficiency {
            basis,
            unit: Some(amount.unit.clone()),
            kind: Some(amount.kind),
            costs: cost_measure(&template, &amounts, &accepted, unit),
        });
    }
    let mut rate_set_digest = None;
    let assessment = if let Some(snapshot) = accounting.snapshot {
        let expected_snapshot =
            reconciliation.snapshot(&snapshot.snapshot_id, snapshot.rate_set_digest.clone());
        if *snapshot != expected_snapshot {
            return Err(FreezeError::Integrity(
                "cost snapshot does not match frozen reconciliation".into(),
            ));
        }
        rate_set_digest = snapshot.rate_set_digest.clone();
        accounting
            .assessment
            .map(|judgment| {
                crate::usage::assessment::assess(judgment, &reconciliation, snapshot)
                    .map_err(|e| FreezeError::Integrity(e.to_string()))
            })
            .transpose()?
    } else {
        if accounting.assessment.is_some()
            || accounting.rates.is_some()
            || !accounting.pricing_inputs.is_empty()
        {
            return Err(FreezeError::Integrity(
                "saved factual snapshot required for cost accounting".into(),
            ));
        }
        None
    };
    if let (Some(snapshot), Some(rates)) = (accounting.snapshot, accounting.rates) {
        if rate_set_digest
            .as_deref()
            .is_some_and(|digest| digest != rates.digest())
        {
            return Err(FreezeError::Integrity("rate-set digest mismatch".into()));
        }
        rate_set_digest = Some(rates.digest().into());
        crate::usage::pricing::price_snapshot(snapshot, accounting.pricing_inputs, rates)
            .map_err(|e| FreezeError::Integrity(e.to_string()))?;
        let mut projected = accounting.pricing_inputs.to_vec();
        for pricing in &mut projected {
            let Some(original) = observation_index.get(pricing.observation_id.as_str()) else {
                return Err(FreezeError::Integrity(pricing.observation_id.clone()));
            };
            if pricing.observation != original.observation {
                return Err(FreezeError::Integrity(format!(
                    "pricing observation differs:{}",
                    pricing.observation_id
                )));
            }
            for category in TOKEN_CATEGORIES {
                let original_row = rows[&(
                    pricing.observation_id.as_str(),
                    format!("{:?}", MetricKey::Tokens(category)),
                )];
                let subset_row = subsets.contributions.iter().find(|r| {
                    r.observation_id == pricing.observation_id
                        && r.metric == MetricKey::Tokens(category)
                        && accepted_subset(r)
                });
                let amount = original_row
                    .contributed
                    .as_ref()
                    .or_else(|| subset_row.and_then(|r| r.contributed.as_ref()));
                let metric = cost_token_metric_mut(&mut pricing.observation.tokens, category);
                if let Some(Amount::Tokens(value)) = amount {
                    metric.count.value = Availability::Reported {
                        value: dispatch::usage::TokenCount::new(*value)
                            .map_err(|e| FreezeError::Integrity(e.to_string()))?,
                    };
                    metric.count.semantics = dispatch::usage::CounterSemantics::Delta;
                } else if matches!(original_row.treatment, Treatment::Excluded(_)) {
                    metric.count.value = Availability::Reported {
                        value: dispatch::usage::TokenCount::new(0)
                            .map_err(|e| FreezeError::Integrity(e.to_string()))?,
                    };
                    metric.count.semantics = dispatch::usage::CounterSemantics::Delta;
                }
            }
        }
        let projected_priced = crate::usage::pricing::price_snapshot(snapshot, &projected, rates)
            .map_err(|e| FreezeError::Integrity(e.to_string()))?;
        let mut estimates: Vec<(dispatch::usage::MoneyUnit, CostAmounts)> = Vec::new();
        let mut unknown = false;
        for p in &projected_priced.observations {
            if !reconciliation.contributions.iter().any(|r| {
                r.observation_id == p.observation_id
                    && matches!(r.contributed, Some(Amount::Tokens(v)) if v > 0)
            }) {
                continue;
            }
            match &p.rate_estimate {
                crate::usage::pricing::Estimate::Known { amount } => {
                    let index = estimates
                        .iter()
                        .position(|(unit, _)| *unit == amount.unit)
                        .unwrap_or_else(|| {
                            estimates.push((
                                amount.unit.clone(),
                                CostAmounts {
                                    complete: capture_complete && token_amounts.complete,
                                    classified: true,
                                    retry_known: true,
                                    ..Default::default()
                                },
                            ));
                            estimates.len() - 1
                        });
                    let (outcome, retry) = classify(
                        observation_index[p.observation_id.as_str()]
                            .observation
                            .identity
                            .attempt_id
                            .as_deref(),
                    );
                    estimates[index].1.add(amount.amount, outcome, retry)?;
                }
                crate::usage::pricing::Estimate::Unknown { reason } => {
                    unknown = true;
                    template.add_limitation(format!(
                        "rate-estimate-unavailable:{}:{reason}",
                        p.observation_id
                    ));
                }
            }
        }
        for (unit, mut amounts) in estimates {
            amounts.complete &= !unknown;
            let name = match &unit {
                MoneyUnit::Currency(c) => c.as_str(),
                MoneyUnit::Credit(c) => c.as_str(),
            };
            money.push(MoneyEfficiency {
                basis: MoneyBasis::RateEstimate,
                unit: Some(unit.clone()),
                kind: Some(MoneyKind::Estimated),
                costs: cost_measure(&template, &amounts, &accepted, name),
            });
        }
    }
    for basis in [
        MoneyBasis::Provider,
        MoneyBasis::RateEstimate,
        MoneyBasis::ConfirmedCharge,
        MoneyBasis::Credit,
    ] {
        if !money.iter().any(|m| m.basis == basis) {
            let mut missing = template.clone();
            missing.add_limitation(format!("money-source-unavailable:{basis:?}"));
            money.push(MoneyEfficiency {
                basis,
                unit: None,
                kind: None,
                costs: cost_measure(&missing, &CostAmounts::default(), &accepted, "money"),
            });
        }
    }
    let mut time_amounts = CostAmounts {
        complete: capture_complete,
        classified: true,
        retry_known: true,
        ..Default::default()
    };
    let mut role_times: BTreeMap<String, Decimal> = BTreeMap::new();
    let mut phase_times: BTreeMap<String, Decimal> = BTreeMap::new();
    for interval in &intervals {
        if interval.end_unix_ms <= input.cutoff_unix_ms {
            let duration = interval.end_unix_ms - interval.start_unix_ms;
            let matching: Vec<_> = attempts
                .iter()
                .filter(|a| a.attempt_id == interval.attempt_id)
                .collect();
            let (outcome, retry) = classify(Some(&interval.attempt_id));
            time_amounts.add(Decimal::from(duration), outcome, retry)?;
            let phase_name = if let [a] = matching.as_slice() {
                a.phase.as_str()
            } else {
                "unknown"
            };
            let phase = phase_times.entry(phase_name.into()).or_default();
            *phase = cost_add(*phase, Decimal::from(duration))?;
            let roles: BTreeSet<_> = records
                .iter()
                .filter(|r| {
                    r.source_kind == "attempt-usage"
                        && r.attempt_id.as_deref() == Some(&interval.attempt_id)
                })
                .filter_map(|r| r.content["role"]["value"].as_str())
                .collect();
            let role = if let [role] = roles.into_iter().collect::<Vec<_>>().as_slice() {
                (*role).to_owned()
            } else {
                "unknown".into()
            };
            let total = role_times.entry(role).or_default();
            *total = cost_add(*total, Decimal::from(duration))?;
        }
    }
    for a in &attempts {
        if !intervals
            .iter()
            .any(|i| i.attempt_id == a.attempt_id && i.end_unix_ms <= input.cutoff_unix_ms)
        {
            time_amounts.complete = false;
            template.add_limitation(format!("execution-interval-missing:{}", a.attempt_id));
        }
    }
    for remote in &reconciliation.elapsed.incomparable_remote_attempts {
        template.add_limitation(format!("remote-clock-incomparable:{remote}"));
    }
    let controller: Vec<_> = intervals
        .iter()
        .filter(|i| {
            i.clock == crate::usage::ClockDomain::Controller
                && i.end_unix_ms <= input.cutoff_unix_ms
        })
        .collect();
    let elapsed = controller
        .iter()
        .map(|i| i.start_unix_ms)
        .min()
        .zip(controller.iter().map(|i| i.end_unix_ms).max())
        .and_then(|(start, end)| end.checked_sub(start));
    let wall_complete = time_amounts.complete
        && reconciliation
            .elapsed
            .incomparable_remote_attempts
            .is_empty();
    let slice_wall = |failed: bool| -> Result<Decimal, FreezeError> {
        let selected: Vec<_> = intervals
            .iter()
            .filter(|i| {
                let (outcome, retry) = classify(Some(&i.attempt_id));
                if failed {
                    outcome == AttemptOutcome::Failed
                } else {
                    retry == Some(true)
                }
            })
            .cloned()
            .collect();
        let slice = reconcile(ReconcileInput {
            run_id: input.run_id.clone(),
            cutoff_unix_ms: input.cutoff_unix_ms,
            observations: Vec::new(),
            intervals: selected,
        })
        .map_err(|e| FreezeError::Integrity(e.to_string()))?;
        Ok(Decimal::from(slice.elapsed.wall_ms.unwrap_or(0)))
    };
    let active_amounts = CostAmounts {
        total: reconciliation.elapsed.wall_ms.map(Decimal::from),
        failure: slice_wall(true)?,
        retry: slice_wall(false)?,
        complete: wall_complete,
        classified: time_amounts.classified,
        retry_known: time_amounts.retry_known,
        unknown_failure: time_amounts.unknown_failure,
    };
    let active_ms = cost_measure(&template, &active_amounts, &accepted, "milliseconds");
    let mut operation_intervals = Vec::new();
    let mut operation_phases: BTreeMap<String, Decimal> = BTreeMap::new();
    let mut operation_complete = input.missing_references.is_empty();
    let mut operations = BTreeMap::new();
    for record in &records {
        if record.source_kind == "operation-begin" {
            operations
                .entry(record.operation_id.as_str())
                .or_insert((None, None))
                .0 = Some(*record);
        }
        if matches!(
            record.source_kind.as_str(),
            "operation-end" | "operation-interrupted"
        ) {
            let pair = operations
                .entry(record.operation_id.as_str())
                .or_insert((None, None));
            if pair
                .1
                .is_some_and(|prior: &EvidenceRecord| prior.content != record.content)
            {
                return Err(FreezeError::Integrity(format!(
                    "conflicting operation duration:{}",
                    record.operation_id
                )));
            }
            pair.1 = Some(*record);
        }
    }
    for (id, (begin, end)) in &operations {
        if let Some((end, duration)) = end.and_then(|end| {
            end.content["duration_ms"]
                .as_u64()
                .map(|duration| (end, duration))
        }) {
            if let Some(start) = end.recorded_at_unix_ms.checked_sub(duration) {
                if begin.is_some_and(|begin| begin.recorded_at_unix_ms != start) {
                    template
                        .add_limitation(format!("operation-clock-drift-monotonic-preferred:{id}"));
                }
                operation_intervals.push(crate::usage::ElapsedInterval {
                    attempt_id: (*id).into(),
                    start_unix_ms: start,
                    end_unix_ms: end.recorded_at_unix_ms,
                    clock: crate::usage::ClockDomain::Controller,
                });
                let total = operation_phases.entry(end.phase.clone()).or_default();
                *total = cost_add(*total, Decimal::from(duration))?;
            } else {
                operation_complete = false;
                template.add_limitation(format!("operation-clock-unanchored:{id}"));
            }
        } else {
            operation_complete = false;
            template.add_limitation(format!("operation-duration-missing:{id}"));
        }
    }
    let operation_reconciliation = reconcile(ReconcileInput {
        run_id: input.run_id.clone(),
        cutoff_unix_ms: input.cutoff_unix_ms,
        observations: Vec::new(),
        intervals: operation_intervals,
    })
    .map_err(|e| FreezeError::Integrity(e.to_string()))?;
    let operation_active_ms = cost_total(
        &template,
        operation_reconciliation.elapsed.wall_ms.map(Decimal::from),
        operation_complete,
        "milliseconds",
    );
    let operation_phase_ms = operation_phases
        .into_iter()
        .map(|(phase, duration)| {
            (
                phase,
                cost_total(
                    &template,
                    Some(duration),
                    operation_complete,
                    "milliseconds",
                ),
            )
        })
        .collect();
    let pipeline_elapsed = operations
        .values()
        .filter_map(|(begin, end)| begin.filter(|r| r.phase == "pipeline").zip(*end))
        .filter_map(|(_, end)| end.content["duration_ms"].as_u64())
        .max();
    let elapsed = pipeline_elapsed.or(elapsed);
    let elapsed_ms = cost_total(
        &template,
        elapsed.map(Decimal::from),
        pipeline_elapsed.is_some() || wall_complete,
        "milliseconds",
    );
    let elapsed_per_task_ms = cost_unit_cost(&elapsed_ms, &accepted);
    let mut throughput = cost_total(&template, None, false, "accepted-tasks/hour");
    if accepted.denominator.is_some()
        && accepted.missing_count == 0
        && (pipeline_elapsed.is_some() || wall_complete)
    {
        use rust_decimal::prelude::ToPrimitive;
        if let Some(wall) = elapsed.filter(|v| *v > 0) {
            throughput.decimal_total = accepted
                .numerator
                .and_then(|n| Decimal::from(n).checked_mul(Decimal::from(3_600_000u64)))
                .and_then(|n| n.checked_div(Decimal::from(wall)));
            throughput.value = throughput.decimal_total.and_then(|v| v.to_f64());
            throughput.state = MetricState::Complete;
        } else if elapsed == Some(0) {
            throughput.state = MetricState::NotApplicable;
            throughput.add_limitation("zero-wall-duration".into());
        }
    }
    let mut intervention =
        scoped.metric_result("cost-owner-intervention-v1", population, "interventions");
    intervention.add_limitation(
        "owner-intervention-source-unavailable:no-established-action-schema-or-population".into(),
    );
    let waiting = catalog
        .incidents()
        .iter()
        .filter(|i| i.membership == EvidenceMembership::Run)
        .filter_map(|i| i.waiting_ms)
        .try_fold(None, |sum: Option<u64>, value| {
            sum.unwrap_or(0).checked_add(value).map(Some)
        })
        .ok_or_else(|| FreezeError::Integrity("waiting duration overflow".into()))?;
    template
        .add_limitation("owner-wait-source-unavailable:no-established-measured-interval".into());
    let mut capture_coverage = template.clone();
    capture_coverage.set_ratio(template.coverage.decidable, template.coverage.expected, 0);
    if !capture_complete {
        capture_coverage.mark_observed_subset("capture-population-incomplete");
    }
    let coverage = |name: &str, decidable: u64| {
        let mut result = scoped.metric_result(name, population, "ratio");
        result.set_ratio(decidable, Some(observations.len() as u64), 0);
        if !capture_complete {
            result.mark_observed_subset("capture-population-incomplete");
        }
        result
    };
    let token_coverage = coverage(
        "cost-token-coverage-v1",
        observations
            .iter()
            .filter(|o| {
                TOKEN_CATEGORIES.iter().all(|c| {
                    matches!(
                        cost_token_metric(&o.observation.tokens, *c).count.value,
                        Availability::Reported { .. }
                    )
                })
            })
            .count() as u64,
    );
    let model_coverage = coverage(
        "cost-model-coverage-v1",
        observations
            .iter()
            .filter(|o| o.observation.models.observed.is_some())
            .count() as u64,
    );
    let cost_coverage = coverage(
        "cost-money-coverage-v1",
        observations
            .iter()
            .filter(|o| matches!(o.observation.cost.value, Availability::Reported { .. }))
            .count() as u64,
    );
    let tokens = cost_measure(&template, &token_amounts, &accepted, "tokens");
    let role_ms = cost_measure(&template, &time_amounts, &accepted, "milliseconds");
    let role_times_ms = role_times
        .into_iter()
        .map(|(key, value)| {
            (
                key,
                cost_total(
                    &template,
                    Some(value),
                    time_amounts.complete,
                    "milliseconds",
                ),
            )
        })
        .collect();
    let phase_times_ms = phase_times
        .into_iter()
        .map(|(key, value)| {
            (
                key,
                cost_total(
                    &template,
                    Some(value),
                    time_amounts.complete,
                    "milliseconds",
                ),
            )
        })
        .collect();
    template.state = if capture_complete && token_amounts.complete {
        MetricState::Complete
    } else {
        MetricState::ObservedSubset
    };
    template.limitations.sort();
    template.limitations.dedup();
    Ok(CostEfficiency {
        result: template,
        accepted_tasks: accepted,
        tokens,
        token_categories,
        money,
        cache_share,
        reasoning_share,
        capture_coverage,
        token_coverage,
        model_coverage,
        cost_coverage,
        elapsed_ms,
        elapsed_per_task_ms,
        active_ms,
        role_ms,
        role_times_ms,
        phase_times_ms,
        operation_active_ms,
        operation_phase_ms,
        throughput_per_hour: throughput,
        intervention,
        owner_wait_ms: None,
        unrecovered_waiting_ms: waiting,
        rate_set_digest,
        assessment,
        reconciliation,
    })
}
