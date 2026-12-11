use super::*;

pub fn build_document(
    store: &UsageStore,
    request: &Request,
    rebuild: &dyn Fn(&UsageSnapshot) -> Option<Reconciliation>,
) -> Result<Document, ReportError> {
    let run = request.run_id.as_str();
    let snapshot_ids = record_ids::<UsageSnapshot>(store, run)?;
    let snapshot_id = match &request.snapshot_id {
        Some(id) => id.clone(),
        None => latest_snapshot_id(store, run, &snapshot_ids)?,
    };
    let snapshot: UsageSnapshot = store.read(run, &snapshot_id).map_err(store_error)?;
    let digest = record_digest(&snapshot).map_err(store_error)?;

    let assessment_ids = record_ids::<AssessmentRecord>(store, run)?;
    let mut judgments = Vec::with_capacity(assessment_ids.len());
    for id in &assessment_ids {
        judgments.push(
            store
                .read::<AssessmentRecord>(run, id)
                .map_err(store_error)?,
        );
    }
    let stale_assessment_ids: Vec<String> = judgments
        .iter()
        .filter(|judgment| {
            judgment.snapshot_id == snapshot.snapshot_id && judgment.snapshot_digest != digest
        })
        .map(|judgment| judgment.assessment_id.clone())
        .collect();
    let selected = select_assessment(
        &judgments,
        &snapshot,
        &digest,
        request.assessment_id.as_deref(),
    )?;

    let rebuilt = rebuild(&snapshot);
    if let Some(reconciled) = &rebuilt {
        let rebuilt_snapshot =
            reconciled.snapshot(&snapshot.snapshot_id, snapshot.rate_set_digest.clone());
        if rebuilt_snapshot != snapshot {
            return Err(ReportError::Integrity(format!(
                "the rebuilt reconciliation does not reproduce snapshot `{}`",
                snapshot.snapshot_id
            )));
        }
    }

    let derived = match (&rebuilt, selected) {
        (Some(reconciled), Some(judgment)) => {
            Some(assess(judgment, reconciled, &snapshot).map_err(|error| error.to_string()))
        }
        _ => None,
    };
    let assessment = selected.map(|judgment| assessment_view(judgment, derived.as_ref()));
    let conflict = match &derived {
        Some(Err(message)) => Some(message.clone()),
        _ => None,
    };

    let (status, status_reason) = match (&rebuilt, conflict) {
        (_, Some(message)) => (Status::Conflict, Some(message)),
        (None, None) => (Status::Unavailable, Some(UNAVAILABLE.to_owned())),
        (Some(reconciled), None) if is_complete(reconciled) => (Status::Complete, None),
        (Some(_), None) => (Status::Partial, None),
    };
    let factual = match &rebuilt {
        Some(reconciled) => factual_view(reconciled),
        None => Factual::Unavailable {
            reason: UNAVAILABLE.to_owned(),
        },
    };

    let account = account_view(store, run)?;
    Ok(Document {
        schema_version: REPORT_SCHEMA_VERSION,
        status,
        status_reason,
        orchestrator: None,
        run_id: request.run_id.clone(),
        snapshot: SnapshotView {
            snapshot_id: snapshot.snapshot_id.clone(),
            record_digest: digest,
            reconciliation_version: snapshot.reconciliation_version,
            rate_set_digest: snapshot.rate_set_digest.clone(),
        },
        observations: snapshot.observations.clone(),
        factual,
        account,
        assessment,
        history: History {
            snapshot_ids,
            assessment_ids,
            stale_assessment_ids,
        },
    })
}

/// Picks the snapshot a report shows by default. Each capture lists every observation of the
/// run, so the snapshot with the most observations is the latest one. Ties go to the larger
/// identifier, which keeps the choice deterministic.
pub fn latest_snapshot_id(
    store: &UsageStore,
    run_id: &str,
    snapshot_ids: &[String],
) -> Result<String, ReportError> {
    let mut best: Option<(usize, &String)> = None;
    for id in snapshot_ids {
        let snapshot: UsageSnapshot = store.read(run_id, id).map_err(store_error)?;
        let key = (snapshot.observations.len(), id);
        if best.is_none_or(|known| key > known) {
            best = Some(key);
        }
    }
    best.map(|(_, id)| id.clone())
        .ok_or_else(|| ReportError::Usage(format!("run `{run_id}` has no published snapshot")))
}

/// Picks the assessment to show. An explicit request must judge this snapshot's exact bytes.
/// Without a request, the newest matching assessment is shown and stale ones are skipped.
pub fn select_assessment<'a>(
    judgments: &'a [AssessmentRecord],
    snapshot: &UsageSnapshot,
    digest: &str,
    requested: Option<&str>,
) -> Result<Option<&'a AssessmentRecord>, ReportError> {
    if let Some(id) = requested {
        let judgment = judgments
            .iter()
            .find(|judgment| judgment.assessment_id == id)
            .ok_or_else(|| ReportError::Usage(format!("no assessment `{id}` in this run")))?;
        if judgment.snapshot_id != snapshot.snapshot_id {
            return Err(ReportError::Usage(format!(
                "assessment `{id}` judges snapshot `{}`, not `{}`",
                judgment.snapshot_id, snapshot.snapshot_id
            )));
        }
        if judgment.snapshot_digest != digest {
            return Err(ReportError::Usage(format!(
                "assessment `{id}` is stale: it does not judge the current bytes of snapshot `{}`",
                snapshot.snapshot_id
            )));
        }
        return Ok(Some(judgment));
    }
    Ok(judgments
        .iter()
        .filter(|judgment| {
            judgment.snapshot_id == snapshot.snapshot_id && judgment.snapshot_digest == digest
        })
        .max_by(|left, right| {
            left.recorded_at_unix_ms
                .cmp(&right.recorded_at_unix_ms)
                .then_with(|| left.assessment_id.cmp(&right.assessment_id))
        }))
}

pub fn is_complete(reconciled: &Reconciliation) -> bool {
    reconciled
        .contributions
        .iter()
        .all(|row| matches!(row.treatment, Treatment::Included | Treatment::Excluded(_)))
        && totals_views("run", &reconciled.run, reconciled.cutoff_unix_ms)
            .iter()
            .all(|view| view.complete)
}

pub fn factual_view(reconciled: &Reconciliation) -> Factual {
    let cutoff = reconciled.cutoff_unix_ms;
    let elapsed: &ElapsedSummary = &reconciled.elapsed;
    Factual::Rebuilt {
        cutoff_unix_ms: cutoff,
        elapsed: ElapsedView {
            intervals_in_scope: elapsed.intervals_in_scope,
            intervals_after_cutoff: elapsed.intervals_after_cutoff,
            wall_ms: elapsed.wall_ms,
            summed_ms: elapsed.summed_ms,
            incomparable_remote_attempts: elapsed.incomparable_remote_attempts.clone(),
        },
        rows: reconciled.contributions.iter().map(row_view).collect(),
        totals: totals_views("run", &reconciled.run, cutoff),
        tasks: reconciled
            .tasks
            .iter()
            .map(|(key, totals)| task_view(key, totals, cutoff))
            .collect(),
    }
}

/// Reads the latest quota revision of a run and groups its attempts by account scope and bucket.
/// The report reads stored revisions only and never queries the account.
pub fn account_view(store: &UsageStore, run_id: &str) -> Result<AccountView, ReportError> {
    let mut revisions = Vec::new();
    for id in record_ids::<QuotaRevision>(store, run_id)? {
        revisions.push(
            store
                .read::<QuotaRevision>(run_id, &id)
                .map_err(store_error)?,
        );
    }
    revisions.sort_by_key(|revision| revision.revision);
    let revision_ids: Vec<String> = revisions
        .iter()
        .map(|revision| revision.revision_id.clone())
        .collect();
    let Some(latest) = revisions.last() else {
        return Ok(AccountView {
            revision_id: None,
            revision_ids,
            reason: Some(NO_QUOTA.to_owned()),
            scopes: Vec::new(),
        });
    };

    let mut groups: BTreeMap<(String, String), ScopeGroup> = BTreeMap::new();
    for entry in &latest.entries {
        // An attempt's reference names the revision that first listed it. Later revisions only
        // extend the chain, so the reference never moves.
        let listing = revisions
            .iter()
            .find(|revision| {
                revision
                    .entries
                    .iter()
                    .any(|known| known.attempt_id == entry.attempt_id)
            })
            .unwrap_or(latest);
        let reference = return_reference(store, listing, &entry.attempt_id).map_err(quota_error)?;
        let record: QuotaObservationRecord = store
            .read(run_id, &entry.observation_id)
            .map_err(store_error)?;
        let identity = serde_json::to_string(&record.observation.identity)
            .map_err(|error| ReportError::Integrity(error.to_string()))?;
        let key = (identity, record.observation.bucket.as_str().to_owned());
        let order = (
            record.observation.collected_at_unix_ms,
            record.observation_id.clone(),
        );
        let link = LinkedAttempt {
            attempt_id: entry.attempt_id.clone(),
            observation_id: entry.observation_id.clone(),
            reference: reference_view(&reference),
        };
        match groups.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(ScopeGroup {
                    order,
                    observation: record.observation,
                    attempts: vec![link],
                });
            }
            Entry::Occupied(mut slot) => {
                let group = slot.get_mut();
                if order > group.order {
                    group.order = order;
                    group.observation = record.observation;
                }
                group.attempts.push(link);
            }
        }
    }

    Ok(AccountView {
        revision_id: Some(latest.revision_id.clone()),
        revision_ids,
        reason: None,
        scopes: groups.into_values().map(scope_view).collect(),
    })
}

pub fn quota_error(error: QuotaRecordError) -> ReportError {
    match error {
        QuotaRecordError::Store(error) => store_error(error),
        other => ReportError::Integrity(other.to_string()),
    }
}

pub fn scope_view(mut group: ScopeGroup) -> ScopeView {
    let observation = group.observation;
    group
        .attempts
        .sort_by(|left, right| left.attempt_id.cmp(&right.attempt_id));
    ScopeView {
        scope: scope_pairs(&observation.identity),
        bucket: observation.bucket.as_str().to_owned(),
        window: field(&observation.window, window_value),
        utilization: field(&observation.utilization, utilization_value),
        used: field(&observation.used, amount_value),
        remaining: field(&observation.remaining, amount_value),
        limit: field(&observation.limit, limit_value),
        observed_at_unix_ms: observation.observed_at_unix_ms,
        collected_at_unix_ms: observation.collected_at_unix_ms,
        acquisition: acquisition_view(&observation.acquisition),
        freshness: freshness_name(&observation.freshness),
        query: observation.query.as_ref().map(|query| QueryView {
            method: query.method.clone(),
            duration_ms: query.duration_ms,
        }),
        attempts: group.attempts,
    }
}

pub fn scope_pairs(identity: &QuotaIdentity) -> Vec<(&'static str, Option<String>)> {
    vec![
        ("runtime", Some(runtime_name(&identity.runtime).to_owned())),
        (
            "runtime_version",
            identity
                .runtime_version
                .as_ref()
                .map(|version| version.as_str().to_owned()),
        ),
        ("provider", Some(identity.provider.as_str().to_owned())),
        ("billing", Some(billing_name(&identity.billing).to_owned())),
        (
            "account",
            identity
                .account
                .as_ref()
                .map(|account| account.as_str().to_owned()),
        ),
        (
            "identity_check",
            Some(identity_check_name(&identity.identity_check).to_owned()),
        ),
        (
            "host",
            identity.host.as_ref().map(|host| host.as_str().to_owned()),
        ),
        (
            "auth_profile",
            identity
                .auth_profile
                .as_ref()
                .map(|profile| profile.as_str().to_owned()),
        ),
        (
            "model_scope",
            identity
                .model_scope
                .as_ref()
                .map(|scope| scope.as_str().to_owned()),
        ),
    ]
}

/// Keeps the state of one value. A value that is present carries its JSON form and its text.
pub fn field<T>(availability: &Availability<T>, describe: fn(&T) -> (Value, String)) -> FieldView {
    let (state, value, reason) = match availability {
        Availability::Reported { value } => ("reported", Some(describe(value)), None),
        Availability::Partial { value, reason } => {
            ("partial", Some(describe(value)), Some(reason.clone()))
        }
        Availability::Unsupported { reason } => ("unsupported", None, Some(reason.clone())),
        Availability::Unavailable { reason } => ("unavailable", None, Some(reason.clone())),
        Availability::Malformed { reason } => ("malformed", None, Some(reason.clone())),
    };
    FieldView {
        state,
        value,
        reason,
    }
}

pub fn window_value(window: &QuotaWindow) -> (Value, String) {
    let kind = window_name(&window.kind);
    let duration = window.duration_minutes.map(u64::from);
    (
        json!({
            "kind": kind,
            "duration_minutes": duration,
            "resets_at_unix_ms": window.resets_at_unix_ms,
        }),
        format!(
            "{kind} duration_minutes={} resets_at_unix_ms={}",
            optional(duration),
            optional(window.resets_at_unix_ms)
        ),
    )
}

pub fn utilization_value(utilization: &Utilization) -> (Value, String) {
    let value = utilization.value().to_string();
    let scale = scale_name(utilization.scale());
    let direction = direction_name(utilization.direction());
    (
        json!({
            "value": value,
            "scale": scale,
            "direction": direction,
        }),
        format!("{value} {scale} {direction}"),
    )
}

pub fn amount_value(amount: &QuotaAmount) -> (Value, String) {
    let value = amount.value().to_string();
    let unit = quota_unit_name(amount.unit());
    (
        json!({
            "value": value,
            "unit": unit,
        }),
        format!("{value} {unit}"),
    )
}

pub fn limit_value(limit: &QuotaLimit) -> (Value, String) {
    match limit {
        QuotaLimit::Limited { amount } => {
            let (value, text) = amount_value(amount);
            (
                json!({ "kind": "limited", "amount": value }),
                format!("limit {text}"),
            )
        }
        QuotaLimit::Unlimited { claim } => {
            let basis = unlimited_name(claim.basis);
            let source = claim.source_field.as_str();
            (
                json!({ "kind": "unlimited", "basis": basis, "source_field": source }),
                format!("unlimited basis={basis} source_field={source}"),
            )
        }
    }
}

pub fn acquisition_view(acquisition: &Acquisition) -> AcquisitionView {
    let (state, reason) = match acquisition {
        Acquisition::Passive => ("passive", None),
        Acquisition::Queried => ("queried", None),
        Acquisition::Failed { reason } => ("failed", Some(reason.clone())),
        Acquisition::TimedOut { reason } => ("timed_out", Some(reason.clone())),
        Acquisition::Unsupported { reason } => ("unsupported", Some(reason.clone())),
    };
    AcquisitionView { state, reason }
}

pub fn reference_view(snapshot: &QuotaSnapshot) -> ReferenceView {
    let (state, value, reason) = match &snapshot.reference {
        Availability::Reported { value } => ("reported", Some(value), None),
        Availability::Partial { value, reason } => ("partial", Some(value), Some(reason.clone())),
        Availability::Unsupported { reason } => ("unsupported", None, Some(reason.clone())),
        Availability::Unavailable { reason } => ("unavailable", None, Some(reason.clone())),
        Availability::Malformed { reason } => ("malformed", None, Some(reason.clone())),
    };
    ReferenceView {
        state,
        revision_id: value.map(|reference| reference.snapshot_id.as_str().to_owned()),
        observation_digest: value.map(|reference| reference.observation_digest.as_str().to_owned()),
        reason,
    }
}

/// Encodes the account section. Its cost flag is fixed: quota never adds to a cost total.
pub fn account_value(account: &AccountView) -> Value {
    json!({
        "contributes_to_cost": false,
        "revision_id": account.revision_id,
        "revision_ids": account.revision_ids,
        "reason": account.reason,
        "scopes": account.scopes.iter().map(scope_value).collect::<Vec<Value>>(),
    })
}

pub fn scope_value(scope: &ScopeView) -> Value {
    let scope_fields: serde_json::Map<String, Value> = scope
        .scope
        .iter()
        .map(|(name, value)| ((*name).to_owned(), json!(value)))
        .collect();
    json!({
        "scope": scope_fields,
        "bucket": scope.bucket,
        "window": field_value(&scope.window),
        "utilization": field_value(&scope.utilization),
        "used": field_value(&scope.used),
        "remaining": field_value(&scope.remaining),
        "limit": field_value(&scope.limit),
        "observed_at_unix_ms": scope.observed_at_unix_ms,
        "collected_at_unix_ms": scope.collected_at_unix_ms,
        "acquisition": {
            "state": scope.acquisition.state,
            "reason": scope.acquisition.reason,
        },
        "freshness": scope.freshness,
        "control_query": scope.query.as_ref().map(|query| json!({
            "method": query.method,
            "duration_ms": query.duration_ms,
        })),
        "attempts": scope
            .attempts
            .iter()
            .map(|attempt| json!({
                "attempt_id": attempt.attempt_id,
                "observation_id": attempt.observation_id,
                "reference": {
                    "state": attempt.reference.state,
                    "revision_id": attempt.reference.revision_id,
                    "observation_digest": attempt.reference.observation_digest,
                    "reason": attempt.reference.reason,
                },
            }))
            .collect::<Vec<Value>>(),
    })
}

pub fn field_value(field: &FieldView) -> Value {
    json!({
        "state": field.state,
        "value": field.value.as_ref().map(|(value, _)| value),
        "reason": field.reason,
    })
}

pub fn row_view(row: &Contribution) -> RowView {
    let (treatment, reason) = match &row.treatment {
        Treatment::Included => ("included", None),
        Treatment::Excluded(reason) => ("excluded", Some(reason.clone())),
        Treatment::NonAdditive(reason) => ("non_additive", Some(reason.clone())),
        Treatment::Unknown(reason) => ("unknown", Some(reason.clone())),
    };
    RowView {
        observation_id: row.observation_id.clone(),
        metric: metric_name(&row.metric),
        reported: row.reported.as_ref().map(Quantity::of_amount),
        contributed: row.contributed.as_ref().map(Quantity::of_amount),
        basis: row.basis.map(|basis| match basis {
            Basis::Delta => "delta",
            Basis::CumulativeDelta => "cumulative_delta",
        }),
        treatment,
        reason,
        allocation: match &row.allocation {
            Allocation::Task(key) => AllocationView::Task {
                plan_id: key.plan_id.clone(),
                task_id: key.task_id.clone(),
            },
            Allocation::Unallocated(reason) => AllocationView::Unallocated {
                reason: reason.clone(),
            },
        },
    }
}

pub fn task_view(key: &TaskKey, totals: &Totals, cutoff: u64) -> TaskView {
    TaskView {
        plan_id: key.plan_id.clone(),
        task_id: key.task_id.clone(),
        totals: totals_views("task", totals, cutoff),
    }
}

/// Token and money subtotals of one scope. A scope with no money rows still
/// reports an unavailable cost total, so the total is never silently absent.
pub fn totals_views(scope: &'static str, totals: &Totals, cutoff: u64) -> Vec<TotalView> {
    let mut views: Vec<TotalView> = totals
        .tokens
        .iter()
        .zip(TOKEN_CATEGORIES.iter())
        .map(|(subtotal, category)| {
            total_view(
                scope,
                format!("tokens.{}", category_name(category)),
                subtotal,
                |count| Quantity::Tokens(*count),
            )
        })
        .collect();
    if totals.cost.is_empty() {
        views.push(TotalView {
            scope,
            basis: "cost".to_owned(),
            total: None,
            complete: false,
            reason: Some("no cost observations in scope".to_owned()),
            coverage: coverage_view(&Coverage::default()),
            cutoff_unix_ms: cutoff,
        });
    }
    for cost in &totals.cost {
        views.push(total_view(
            scope,
            cost_basis(cost.unit.as_ref(), cost.kind.as_ref()),
            &cost.subtotal,
            Quantity::of_money,
        ));
    }
    views
}

pub fn total_view<V>(
    scope: &'static str,
    basis: String,
    subtotal: &Subtotal<V>,
    quantity: impl Fn(&V) -> Quantity,
) -> TotalView {
    TotalView {
        scope,
        basis,
        total: subtotal.total.as_ref().map(quantity),
        complete: subtotal.complete,
        reason: subtotal.reason.clone(),
        coverage: coverage_view(&subtotal.coverage),
        cutoff_unix_ms: subtotal.cutoff_unix_ms,
    }
}

pub fn coverage_view(coverage: &Coverage) -> CoverageView {
    CoverageView {
        included: coverage.included,
        excluded: coverage.excluded,
        non_additive: coverage.non_additive,
        unknown: coverage.unknown,
        unallocated: coverage.unallocated,
    }
}

pub fn assessment_view(
    judgment: &AssessmentRecord,
    derived: Option<&Result<Assessment, String>>,
) -> AssessmentView {
    let (bases, bases_reason, unproven_residuals) = match derived {
        None => (None, Some(UNAVAILABLE.to_owned()), Vec::new()),
        Some(Ok(assessment)) => (
            Some(assessment.bases.iter().map(basis_view).collect()),
            None,
            assessment
                .unproven_residuals
                .iter()
                .map(|residual| UnprovenView {
                    parent_contribution_id: residual.parent_contribution_id.clone(),
                    reason: residual.reason.clone(),
                })
                .collect(),
        ),
        Some(Err(message)) => (None, Some(message.clone()), Vec::new()),
    };
    AssessmentView {
        assessment_id: judgment.assessment_id.clone(),
        snapshot_id: judgment.snapshot_id.clone(),
        author: judgment.author.clone(),
        session_id: judgment.session_id.clone(),
        model: judgment.model.clone(),
        recorded_at_unix_ms: judgment.recorded_at_unix_ms,
        supersedes: judgment.supersedes.clone(),
        useful_work_rule: judgment.useful_work_rule.clone(),
        assignments: judgment
            .assignments
            .iter()
            .map(|assignment| AssignmentView {
                contribution_id: assignment.contribution_id.clone(),
                outcome: assignment.outcome,
                reason: assignment.reason.clone(),
                evidence: assignment.evidence.clone(),
            })
            .collect(),
        residuals: judgment
            .residuals
            .iter()
            .map(|residual| ResidualView {
                parent_contribution_id: residual.parent_contribution_id.clone(),
                covered_contribution_ids: residual.covered_contribution_ids.clone(),
                outcome: residual.outcome,
                reason: residual.reason.clone(),
                evidence: residual.evidence.clone(),
            })
            .collect(),
        bases,
        bases_reason,
        unproven_residuals,
    }
}

pub fn basis_view(basis: &BasisAssessment) -> BasisView {
    let ratio_reason = basis
        .accepted_ratio
        .is_none()
        .then(|| "the total is zero, so the accepted share is unavailable".to_owned());
    BasisView {
        basis: basis_name(&basis.basis),
        total: Quantity::of_amount(&basis.total),
        accepted: Quantity::of_amount(&basis.accepted),
        support: Quantity::of_amount(&basis.support),
        unused: Quantity::of_amount(&basis.unused),
        unresolved: Quantity::of_amount(&basis.unresolved),
        completeness: completeness_name(basis.completeness),
        accepted_ratio: basis.accepted_ratio.as_ref().map(|ratio| RatioView {
            value: ratio.value.to_string(),
            completeness: completeness_name(ratio.completeness),
        }),
        ratio_reason,
    }
}

/// Encodes the report as one JSON document. Each missing value is null beside its reason.
pub fn document_value(document: &Document) -> Value {
    json!({
        "schema_version": document.schema_version,
        "status": status_name(document.status),
        "status_reason": document.status_reason,
        "run_id": document.run_id,
        "orchestrator": document.orchestrator.as_ref().map(OrchestratorView::json),
        "snapshot": {
            "snapshot_id": document.snapshot.snapshot_id,
            "record_digest": document.snapshot.record_digest,
            "reconciliation_version": document.snapshot.reconciliation_version,
            "rate_set_digest": document.snapshot.rate_set_digest,
        },
        "observations": document
            .observations
            .iter()
            .map(|observation| json!({
                "observation_id": observation.observation_id,
                "digest": observation.digest,
            }))
            .collect::<Vec<Value>>(),
        "factual": factual_value(&document.factual),
        "account": account_value(&document.account),
        "assessment": document.assessment.as_ref().map(assessment_value),
        "history": {
            "snapshot_ids": document.history.snapshot_ids,
            "assessment_ids": document.history.assessment_ids,
            "stale_assessment_ids": document.history.stale_assessment_ids,
        },
    })
}

pub fn factual_value(factual: &Factual) -> Value {
    match factual {
        Factual::Unavailable { reason } => json!({
            "state": "unavailable",
            "reason": reason,
        }),
        Factual::Rebuilt {
            cutoff_unix_ms,
            elapsed,
            rows,
            totals,
            tasks,
        } => json!({
            "state": "rebuilt",
            "cutoff_unix_ms": cutoff_unix_ms,
            "elapsed": {
                "intervals_in_scope": elapsed.intervals_in_scope,
                "intervals_after_cutoff": elapsed.intervals_after_cutoff,
                "wall_ms": elapsed.wall_ms,
                "summed_ms": elapsed.summed_ms,
                "incomparable_remote_attempts": elapsed.incomparable_remote_attempts,
            },
            "rows": rows.iter().map(row_value).collect::<Vec<Value>>(),
            "totals": totals.iter().map(total_value).collect::<Vec<Value>>(),
            "tasks": tasks
                .iter()
                .map(|task| json!({
                    "plan_id": task.plan_id,
                    "task_id": task.task_id,
                    "totals": task.totals.iter().map(total_value).collect::<Vec<Value>>(),
                }))
                .collect::<Vec<Value>>(),
        }),
    }
}

pub fn row_value(row: &RowView) -> Value {
    let allocation = match &row.allocation {
        AllocationView::Task { plan_id, task_id } => json!({
            "kind": "task",
            "plan_id": plan_id,
            "task_id": task_id,
        }),
        AllocationView::Unallocated { reason } => json!({
            "kind": "unallocated",
            "reason": reason,
        }),
    };
    json!({
        "observation_id": row.observation_id,
        "metric": row.metric,
        "reported": row.reported.as_ref().map(quantity_value),
        "contributed": row.contributed.as_ref().map(quantity_value),
        "basis": row.basis,
        "treatment": row.treatment,
        "reason": row.reason,
        "allocation": allocation,
    })
}

pub fn total_value(total: &TotalView) -> Value {
    json!({
        "scope": total.scope,
        "basis": total.basis,
        "total": total.total.as_ref().map(quantity_value),
        "complete": total.complete,
        "reason": total.reason,
        "coverage": {
            "included": total.coverage.included,
            "excluded": total.coverage.excluded,
            "non_additive": total.coverage.non_additive,
            "unknown": total.coverage.unknown,
            "unallocated": total.coverage.unallocated,
        },
        "cutoff_unix_ms": total.cutoff_unix_ms,
    })
}

pub fn assessment_value(assessment: &AssessmentView) -> Value {
    json!({
        "assessment_id": assessment.assessment_id,
        "snapshot_id": assessment.snapshot_id,
        "author": assessment.author,
        "session_id": assessment.session_id,
        "model": assessment.model,
        "recorded_at_unix_ms": assessment.recorded_at_unix_ms,
        "supersedes": assessment.supersedes,
        "useful_work_rule": assessment.useful_work_rule,
        "assignments": assessment
            .assignments
            .iter()
            .map(|assignment| json!({
                "contribution_id": assignment.contribution_id,
                "outcome": outcome_name(assignment.outcome),
                "reason": assignment.reason,
                "evidence": assignment.evidence,
            }))
            .collect::<Vec<Value>>(),
        "residuals": assessment
            .residuals
            .iter()
            .map(|residual| json!({
                "parent_contribution_id": residual.parent_contribution_id,
                "covered_contribution_ids": residual.covered_contribution_ids,
                "outcome": outcome_name(residual.outcome),
                "reason": residual.reason,
                "evidence": residual.evidence,
            }))
            .collect::<Vec<Value>>(),
        "bases": assessment
            .bases
            .as_ref()
            .map(|bases| bases.iter().map(basis_value).collect::<Vec<Value>>()),
        "bases_reason": assessment.bases_reason,
        "unproven_residuals": assessment
            .unproven_residuals
            .iter()
            .map(|residual| json!({
                "parent_contribution_id": residual.parent_contribution_id,
                "reason": residual.reason,
            }))
            .collect::<Vec<Value>>(),
    })
}

pub fn basis_value(basis: &BasisView) -> Value {
    json!({
        "basis": basis.basis,
        "total": quantity_value(&basis.total),
        "accepted": quantity_value(&basis.accepted),
        "support": quantity_value(&basis.support),
        "unused": quantity_value(&basis.unused),
        "unresolved": quantity_value(&basis.unresolved),
        "completeness": basis.completeness,
        "accepted_ratio": basis.accepted_ratio.as_ref().map(|ratio| json!({
            "value": ratio.value,
            "completeness": ratio.completeness,
        })),
        "ratio_reason": basis.ratio_reason,
    })
}

pub fn quantity_value(quantity: &Quantity) -> Value {
    match quantity {
        Quantity::Tokens(count) => json!(count),
        Quantity::Money { amount, unit, kind } => json!({
            "amount": amount,
            "unit": unit,
            "kind": kind,
        }),
    }
}
