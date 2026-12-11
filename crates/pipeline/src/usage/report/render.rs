use super::*;

/// Orchestrator binding of a run, or the reason it has none, as the report shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestratorView {
    Bound {
        host_session: String,
        window_started_at: String,
    },
    Unavailable {
        reason: String,
    },
}

impl OrchestratorView {
    pub fn text(&self) -> String {
        match self {
            Self::Bound {
                host_session,
                window_started_at,
            } => format!("orchestrator: bound to {host_session} from {window_started_at}"),
            Self::Unavailable { reason } => format!("orchestrator: unavailable, because {reason}"),
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Self::Bound {
                host_session,
                window_started_at,
            } => json!({
                "state": "bound",
                "host_session": host_session,
                "window_started_at": window_started_at,
            }),
            Self::Unavailable { reason } => json!({
                "state": "unavailable",
                "reason": reason,
            }),
        }
    }
}

pub fn render_text(document: &Document) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "gal usage report");
    let _ = writeln!(text, "run: {}", document.run_id);
    if let Some(view) = &document.orchestrator {
        let _ = writeln!(text, "{}", view.text());
    }
    let _ = writeln!(text, "status: {}", status_name(document.status));
    if let Some(reason) = &document.status_reason {
        let _ = writeln!(text, "  reason: {reason}");
    }
    let snapshot = &document.snapshot;
    let _ = writeln!(text, "snapshot: {}", snapshot.snapshot_id);
    let _ = writeln!(text, "  record digest: {}", snapshot.record_digest);
    let _ = writeln!(
        text,
        "  reconciliation version: {}",
        snapshot.reconciliation_version
    );
    let _ = writeln!(
        text,
        "  rate set digest: {}",
        snapshot.rate_set_digest.as_deref().unwrap_or("unpriced")
    );
    let _ = writeln!(
        text,
        "snapshots in run: {}",
        listed(&document.history.snapshot_ids)
    );
    let _ = writeln!(
        text,
        "assessments in run: {}",
        listed(&document.history.assessment_ids)
    );
    let _ = writeln!(
        text,
        "stale assessments not applied: {}",
        listed(&document.history.stale_assessment_ids)
    );

    let _ = writeln!(text);
    let _ = writeln!(text, "observations ({}):", document.observations.len());
    if document.observations.is_empty() {
        let _ = writeln!(text, "  none");
    }
    for observation in &document.observations {
        let _ = writeln!(
            text,
            "  {} digest {}",
            observation.observation_id, observation.digest
        );
    }

    let _ = writeln!(text);
    let _ = writeln!(text, "factual rows:");
    match &document.factual {
        Factual::Unavailable { reason } => {
            let _ = writeln!(text, "  unavailable: {reason}");
        }
        Factual::Rebuilt {
            cutoff_unix_ms,
            elapsed,
            rows,
            totals,
            tasks,
        } => {
            let _ = writeln!(text, "  cutoff_unix_ms: {cutoff_unix_ms}");
            let _ = writeln!(
                text,
                "  intervals in scope: {}, after cutoff: {}, wall_ms: {}, summed_ms: {}",
                elapsed.intervals_in_scope,
                elapsed.intervals_after_cutoff,
                optional(elapsed.wall_ms),
                optional(elapsed.summed_ms),
            );
            let _ = writeln!(
                text,
                "  incomparable remote attempts: {}",
                listed(&elapsed.incomparable_remote_attempts)
            );
            let _ = writeln!(text, "  rows ({}):", rows.len());
            for row in rows {
                let _ = writeln!(
                    text,
                    "    {} {} treatment={} reported={} contributed={} basis={} allocation={} reason={}",
                    row.observation_id,
                    row.metric,
                    row.treatment,
                    quantity_text(row.reported.as_ref()),
                    quantity_text(row.contributed.as_ref()),
                    row.basis.unwrap_or("none"),
                    allocation_text(&row.allocation),
                    row.reason.as_deref().unwrap_or("none"),
                );
            }
            let _ = writeln!(text, "  totals (run):");
            for total in totals {
                let _ = writeln!(text, "    {}", total_text(total));
            }
            for task in tasks {
                let plan = task.plan_id.as_deref().unwrap_or("-");
                let _ = writeln!(text, "  totals (task {plan}/{}):", task.task_id);
                for total in &task.totals {
                    let _ = writeln!(text, "    {}", total_text(total));
                }
            }
        }
    }

    let _ = writeln!(text);
    render_account(&mut text, &document.account);

    let _ = writeln!(text);
    let _ = writeln!(text, "assessment:");
    match &document.assessment {
        None => {
            let _ = writeln!(text, "  none for this snapshot");
        }
        Some(assessment) => render_assessment(&mut text, assessment),
    }
    text
}

pub fn render_assessment(text: &mut String, assessment: &AssessmentView) {
    let _ = writeln!(text, "  id: {}", assessment.assessment_id);
    let _ = writeln!(text, "  snapshot: {}", assessment.snapshot_id);
    let _ = writeln!(
        text,
        "  author: {}, session: {}, model: {}",
        assessment.author, assessment.session_id, assessment.model
    );
    let _ = writeln!(
        text,
        "  recorded_at_unix_ms: {}, supersedes: {}",
        assessment.recorded_at_unix_ms,
        assessment.supersedes.as_deref().unwrap_or("none")
    );
    let _ = writeln!(text, "  useful work rule: {}", assessment.useful_work_rule);
    let _ = writeln!(text, "  assignments ({}):", assessment.assignments.len());
    for assignment in &assessment.assignments {
        let _ = writeln!(
            text,
            "    {} outcome={} reason={}",
            assignment.contribution_id,
            outcome_name(assignment.outcome),
            assignment.reason
        );
    }
    let _ = writeln!(text, "  residuals ({}):", assessment.residuals.len());
    for residual in &assessment.residuals {
        let _ = writeln!(
            text,
            "    parent {} covers {} outcome={} reason={}",
            residual.parent_contribution_id,
            listed(&residual.covered_contribution_ids),
            outcome_name(residual.outcome),
            residual.reason
        );
    }
    match (&assessment.bases, &assessment.bases_reason) {
        (Some(bases), _) => {
            let _ = writeln!(text, "  bases ({}):", bases.len());
            for basis in bases {
                let _ = writeln!(
                    text,
                    "    {} total={} accepted={} support={} unused={} unresolved={} completeness={} accepted_share={}",
                    basis.basis,
                    basis.total.render(),
                    basis.accepted.render(),
                    basis.support.render(),
                    basis.unused.render(),
                    basis.unresolved.render(),
                    basis.completeness,
                    match (&basis.accepted_ratio, &basis.ratio_reason) {
                        (Some(ratio), _) => format!("{} ({})", ratio.value, ratio.completeness),
                        (None, Some(reason)) => format!("unavailable: {reason}"),
                        (None, None) => "unavailable".to_owned(),
                    },
                );
            }
        }
        (None, reason) => {
            let _ = writeln!(
                text,
                "  bases: unavailable: {}",
                reason.as_deref().unwrap_or("not derived")
            );
        }
    }
    let _ = writeln!(
        text,
        "  unproven residuals ({}):",
        assessment.unproven_residuals.len()
    );
    for residual in &assessment.unproven_residuals {
        let _ = writeln!(
            text,
            "    {}: {}",
            residual.parent_contribution_id, residual.reason
        );
    }
}

pub fn render_account(text: &mut String, account: &AccountView) {
    let _ = writeln!(
        text,
        "account capacity (shared quota, not a cost contribution):"
    );
    let Some(revision) = &account.revision_id else {
        let _ = writeln!(
            text,
            "  unavailable: {}",
            account.reason.as_deref().unwrap_or("not recorded")
        );
        return;
    };
    let _ = writeln!(
        text,
        "  revision: {revision}, chain: {}",
        listed(&account.revision_ids)
    );
    let _ = writeln!(text, "  scopes ({}):", account.scopes.len());
    for scope in &account.scopes {
        let _ = writeln!(text, "    scope: {}", scope_text(&scope.scope));
        let _ = writeln!(text, "      bucket: {}", scope.bucket);
        let _ = writeln!(text, "      window: {}", field_text(&scope.window));
        let _ = writeln!(
            text,
            "      utilization: {}",
            field_text(&scope.utilization)
        );
        let _ = writeln!(text, "      used: {}", field_text(&scope.used));
        let _ = writeln!(text, "      remaining: {}", field_text(&scope.remaining));
        let _ = writeln!(text, "      limit: {}", field_text(&scope.limit));
        let _ = writeln!(
            text,
            "      observed_at_unix_ms: {}, collected_at_unix_ms: {}",
            scope
                .observed_at_unix_ms
                .map_or_else(|| "not recorded".to_owned(), |ms| ms.to_string()),
            scope.collected_at_unix_ms
        );
        let _ = writeln!(
            text,
            "      acquisition: {}, freshness: {}",
            acquisition_text(&scope.acquisition),
            scope.freshness
        );
        let _ = writeln!(
            text,
            "      control query: {}",
            scope.query.as_ref().map_or_else(
                || "none".to_owned(),
                |query| format!("{} in {} ms", query.method, query.duration_ms)
            )
        );
        let _ = writeln!(text, "      linked attempts ({}):", scope.attempts.len());
        for attempt in &scope.attempts {
            let _ = writeln!(
                text,
                "        {} observation={} reference={} revision={} digest={} reason={}",
                attempt.attempt_id,
                attempt.observation_id,
                attempt.reference.state,
                attempt.reference.revision_id.as_deref().unwrap_or("none"),
                attempt
                    .reference
                    .observation_digest
                    .as_deref()
                    .unwrap_or("none"),
                attempt.reference.reason.as_deref().unwrap_or("none"),
            );
        }
    }
}

pub fn field_text(field: &FieldView) -> String {
    match (&field.value, &field.reason) {
        (Some((_, text)), None) => format!("{} {text}", field.state),
        (Some((_, text)), Some(reason)) => format!("{} {text}, reason: {reason}", field.state),
        (None, reason) => format!(
            "{}, reason: {}",
            field.state,
            reason.as_deref().unwrap_or("not recorded")
        ),
    }
}

pub fn acquisition_text(acquisition: &AcquisitionView) -> String {
    match &acquisition.reason {
        Some(reason) => format!("{} ({reason})", acquisition.state),
        None => acquisition.state.to_owned(),
    }
}

pub fn scope_text(scope: &[(&'static str, Option<String>)]) -> String {
    scope
        .iter()
        .map(|(name, value)| format!("{name}={}", value.as_deref().unwrap_or("none")))
        .collect::<Vec<String>>()
        .join(" ")
}

pub fn runtime_name(runtime: &QuotaRuntime) -> &'static str {
    match runtime {
        QuotaRuntime::Codex => "codex",
        QuotaRuntime::Claude => "claude",
        QuotaRuntime::Copilot => "copilot",
        QuotaRuntime::Antigravity => "antigravity",
        QuotaRuntime::OpenCode => "open_code",
    }
}

pub fn billing_name(billing: &BillingMode) -> &'static str {
    match billing {
        BillingMode::Subscription => "subscription",
        BillingMode::EnterpriseProject => "enterprise_project",
        BillingMode::ApiKey => "api_key",
        BillingMode::Unknown => "unknown",
    }
}

pub fn identity_check_name(check: &AccountIdentityCheck) -> &'static str {
    match check {
        AccountIdentityCheck::Verified => "verified",
        AccountIdentityCheck::Unverified => "unverified",
        AccountIdentityCheck::Mismatch => "mismatch",
    }
}

pub fn freshness_name(freshness: &Freshness) -> &'static str {
    match freshness {
        Freshness::Current => "current",
        Freshness::Stale => "stale",
        Freshness::Unknown => "unknown",
    }
}

pub fn window_name(kind: &WindowKind) -> String {
    match kind {
        WindowKind::FiveHour => "five_hour".to_owned(),
        WindowKind::Weekly => "weekly".to_owned(),
        WindowKind::Monthly => "monthly".to_owned(),
        WindowKind::RequestRate => "request_rate".to_owned(),
        WindowKind::Named { name } => format!("named:{}", name.as_str()),
    }
}

pub fn scale_name(scale: UtilizationScale) -> &'static str {
    match scale {
        UtilizationScale::Fraction => "fraction",
        UtilizationScale::Percent => "percent",
    }
}

pub fn direction_name(direction: UtilizationDirection) -> &'static str {
    match direction {
        UtilizationDirection::Used => "used",
        UtilizationDirection::Remaining => "remaining",
    }
}

pub fn quota_unit_name(unit: &QuotaUnit) -> String {
    match unit {
        QuotaUnit::Requests => "requests".to_owned(),
        QuotaUnit::Tokens => "tokens".to_owned(),
        QuotaUnit::Credit(credit) => format!("credit:{}", credit.as_str()),
    }
}

pub fn unlimited_name(basis: UnlimitedBasis) -> &'static str {
    match basis {
        UnlimitedBasis::ProviderFlag => "provider_flag",
        UnlimitedBasis::DocumentedSentinel => "documented_sentinel",
    }
}

pub fn total_text(total: &TotalView) -> String {
    format!(
        "{} {}: total={} complete={} reason={} coverage(included={}, excluded={}, non_additive={}, unknown={}, unallocated={}) cutoff_unix_ms={}",
        total.scope,
        total.basis,
        total
            .total
            .as_ref()
            .map_or_else(|| "unavailable".to_owned(), Quantity::render),
        if total.complete { "yes" } else { "no" },
        total.reason.as_deref().unwrap_or("none"),
        total.coverage.included,
        total.coverage.excluded,
        total.coverage.non_additive,
        total.coverage.unknown,
        total.coverage.unallocated,
        total.cutoff_unix_ms,
    )
}

pub fn allocation_text(allocation: &AllocationView) -> String {
    match allocation {
        AllocationView::Task { plan_id, task_id } => match plan_id {
            Some(plan) => format!("task {plan}/{task_id}"),
            None => format!("task {task_id}"),
        },
        AllocationView::Unallocated { reason } => format!("unallocated ({reason})"),
    }
}

pub fn quantity_text(quantity: Option<&Quantity>) -> String {
    quantity.map_or_else(|| "none".to_owned(), Quantity::render)
}

pub fn optional(value: Option<u64>) -> String {
    value.map_or_else(|| "unavailable".to_owned(), |value| value.to_string())
}

pub fn listed(values: &[String]) -> String {
    if values.is_empty() {
        "none".to_owned()
    } else {
        values.join(", ")
    }
}

pub fn status_name(status: Status) -> &'static str {
    match status {
        Status::Complete => "complete",
        Status::Partial => "partial",
        Status::Unavailable => "unavailable",
        Status::Conflict => "conflict",
    }
}

pub fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Accepted => "accepted",
        Outcome::Support => "support",
        Outcome::Unused => "unused",
    }
}

pub fn completeness_name(completeness: Completeness) -> &'static str {
    match completeness {
        Completeness::Complete => "complete",
        Completeness::KnownSubtotal => "known_subtotal",
    }
}

pub fn category_name(category: &UsageCategory) -> &'static str {
    match category {
        UsageCategory::Input => "input",
        UsageCategory::Output => "output",
        UsageCategory::CachedInput => "cached_input",
        UsageCategory::CacheWrite => "cache_write",
        UsageCategory::Reasoning => "reasoning",
        UsageCategory::Other => "other",
    }
}

pub fn kind_name(kind: &MoneyKind) -> &'static str {
    match kind {
        MoneyKind::ProviderReported => "provider_reported",
        MoneyKind::Estimated => "estimated",
        MoneyKind::ConfirmedCharge => "confirmed_charge",
    }
}

pub fn unit_name(unit: &MoneyUnit) -> &str {
    match unit {
        MoneyUnit::Currency(code) => code.as_str(),
        MoneyUnit::Credit(unit) => unit.as_str(),
    }
}

pub fn metric_name(metric: &MetricKey) -> String {
    match metric {
        MetricKey::Tokens(category) => format!("tokens.{}", category_name(category)),
        MetricKey::Cost => "cost".to_owned(),
    }
}

pub fn basis_name(basis: &BasisKey) -> String {
    match basis {
        BasisKey::Tokens(category) => format!("tokens.{}", category_name(category)),
        BasisKey::Money { unit, kind } => {
            format!("cost {} {}", unit_name(unit), kind_name(kind))
        }
    }
}

pub fn cost_basis(unit: Option<&MoneyUnit>, kind: Option<&MoneyKind>) -> String {
    match (unit, kind) {
        (Some(unit), Some(kind)) => format!("cost {} {}", unit_name(unit), kind_name(kind)),
        _ => "cost (unit or kind unknown)".to_owned(),
    }
}

pub fn record_ids<R: StoredRecord>(
    store: &UsageStore,
    run_id: &str,
) -> Result<Vec<String>, ReportError> {
    super::super::store::record_ids::<R>(store, run_id).map_err(store_error)
}

/// Maps store failures to exit classes. Bad identifiers and missing records are
/// invalid selections. Anything else means the store cannot be trusted.
pub fn store_error(error: StoreError) -> ReportError {
    match error {
        StoreError::InvalidId(id) => {
            ReportError::Usage(format!("`{id}` is not a valid identifier"))
        }
        StoreError::NotFound(id) => {
            ReportError::Usage(format!("no published record `{id}` in this run"))
        }
        other => ReportError::Integrity(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_failures_map_to_usage_or_integrity() {
        assert_eq!(
            store_error(StoreError::NotFound("x".to_owned())),
            ReportError::Usage("no published record `x` in this run".to_owned())
        );
    }

    #[test]
    fn an_unavailable_orchestrator_view_states_its_reason() {
        let view = OrchestratorView::Unavailable {
            reason: "none".to_owned(),
        };
        assert_eq!(view.text(), "orchestrator: unavailable, because none");
    }

    #[test]
    fn a_listing_of_no_values_reads_none() {
        assert_eq!(listed(&[]), "none");
    }
}
