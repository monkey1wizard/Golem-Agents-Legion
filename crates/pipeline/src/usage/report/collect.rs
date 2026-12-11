use dispatch::dispatch::DispatchQuota;
use dispatch::host_session::HostSessionRef;
use dispatch::host_usage::{
    HostUsageCursor, HostUsageError, HostUsagePage, HostUsageRole, PageStatus, UsageWindow,
};
use dispatch::usage::{ObservationIdentity, UsageObservation};

use super::*;
use crate::usage::binding::RunIdentity;
use crate::usage::pricing::{price_snapshot, Estimate, PricingInput, RateSet};
use crate::usage::reconcile::RECONCILIATION_VERSION;
use crate::usage::{digest_bytes, RECORD_SCHEMA_VERSION};

/// Most native pages one collection reads. A source that keeps growing stops here,
/// and the output names the cursor that resumes it.
pub const COLLECT_MAX_PAGES: usize = 64;

/// Billing mode of an orchestrator binding that preflight records. Preflight does not know the
/// billing mode, so a rate set prices this binding only when it names `unspecified`.
pub const ORCHESTRATOR_BILLING_MODE: &str = "unspecified";

/// Top-level fields a binding may carry. Anything else, including counters, is rejected.
pub const BINDING_FIELDS: [&str; 6] = [
    "run",
    "host_session",
    "billing_mode",
    "role",
    "window",
    "cursor",
];

/// Strict binding of one run to one native source. It carries identity, source,
/// and window only, never submitted counters.
#[derive(Debug)]
pub struct Binding {
    /// Digest of the run identity. Observations of this binding carry its prefix.
    pub identity_digest: String,
    pub reference: HostSessionRef,
    pub role: HostUsageRole,
    pub window: UsageWindow,
    pub cursor: Option<HostUsageCursor>,
    pub billing_mode: String,
    pub workdir: String,
    /// Run identity the binding names. Quota the source reads binds to it.
    pub identity: RunIdentity,
    /// Host manifest task and phase of a child binding. They fill the null task and phase
    /// of each child observation. A binding file names neither.
    pub task_id: Option<String>,
    pub phase: Option<String>,
}

/// One observation read from the source, with the identifier and digest a snapshot names.
pub struct SourceObservation {
    pub observation_id: String,
    pub digest: String,
    pub observation: UsageObservation,
}

/// Everything one bounded collection read from the native source.
pub struct SourceRead {
    pub observations: Vec<SourceObservation>,
    pub pages: usize,
    pub partial: bool,
    pub final_turn_pending: bool,
    /// Cursor after the last page. A binding that names it resumes the read.
    pub cursor: Option<HostUsageCursor>,
    /// Quota of the last page read. A source that names no account keeps its scope unknown.
    pub quota: DispatchQuota,
}

/// Outcome of one collection, rendered as text.
pub struct CollectionReport {
    pub run_id: String,
    pub source: String,
    pub role: String,
    pub read: SourceRead,
    pub new_observations: usize,
    pub run_observations: usize,
    /// Snapshot identifier and whether this call published it or replayed it.
    pub snapshot: Option<(String, &'static str)>,
    pub rate_digest: Option<String>,
    /// `supplied`, `reused`, or `none recorded`.
    pub rate_source: &'static str,
    pub priced: Vec<(String, Estimate)>,
    /// Quota reference or the reason none was stored, rendered for the report.
    pub quota: String,
}

/// Validates a binding against the requested run. Its identity must name that run and
/// the same host session as the binding itself, so a rebind is refused before any read.
pub fn parse_binding(run_id: &str, bytes: &[u8]) -> Result<Binding, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|error| format!("binding is not JSON: {error}"))?;
    let fields = value.as_object().ok_or("binding must be a JSON object")?;
    if let Some(key) = fields
        .keys()
        .find(|key| !BINDING_FIELDS.contains(&key.as_str()))
    {
        return Err(format!(
            "binding field `{key}` is not allowed. A binding names the run, source, and window only"
        ));
    }
    let run: RunIdentity = serde_json::from_value(required(fields, "run")?.clone())
        .map_err(|error| format!("binding run identity is invalid: {error}"))?;
    if run.run_id != run_id {
        return Err(format!(
            "binding names run `{}`, not `{run_id}`",
            run.run_id
        ));
    }
    let identity_digest = run
        .digest()
        .map_err(|error| format!("binding run identity is invalid: {error}"))?;
    let host_session = string_field(fields, "host_session")?;
    if run.host_session.as_deref() != Some(host_session.as_str()) {
        return Err(format!(
            "rebind conflict: binding host session `{host_session}` differs from its run identity"
        ));
    }
    let reference = HostSessionRef::parse(&host_session)
        .map_err(|error| format!("binding host session `{host_session}` is invalid: {error}"))?;
    let cursor = match fields.get("cursor") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<HostUsageCursor>(value.clone())
                .map_err(|error| format!("binding cursor is invalid: {error}"))?,
        ),
    };
    Ok(Binding {
        identity_digest,
        reference,
        role: parse_role(required(fields, "role")?)?,
        window: parse_window(required(fields, "window")?)?,
        cursor,
        billing_mode: string_field(fields, "billing_mode")?,
        workdir: run.canonical_worktree.clone(),
        identity: run,
        task_id: None,
        phase: None,
    })
}

pub fn parse_role(value: &Value) -> Result<HostUsageRole, String> {
    let fields = value.as_object().ok_or("binding role must be an object")?;
    match fields.get("kind").and_then(Value::as_str) {
        Some("orchestrator") if fields.len() == 1 => Ok(HostUsageRole::Orchestrator),
        Some("child") if fields.len() == 2 => Ok(HostUsageRole::Child {
            attempt_id: string_field(fields, "attempt_id")?,
        }),
        _ => Err(
            "binding role must be {\"kind\":\"orchestrator\"} or {\"kind\":\"child\",\"attempt_id\":...}"
                .to_owned(),
        ),
    }
}

pub fn parse_window(value: &Value) -> Result<UsageWindow, String> {
    let fields = value
        .as_object()
        .ok_or("binding window must be an object")?;
    if let Some(key) = fields
        .keys()
        .find(|key| !matches!(key.as_str(), "started_at" | "ended_at"))
    {
        return Err(format!("binding window field `{key}` is not allowed"));
    }
    let started = string_field(fields, "started_at")?;
    let window = match fields.get("ended_at") {
        None | Some(Value::Null) => UsageWindow::starting_at(&started),
        Some(_) => UsageWindow::closed(&started, &string_field(fields, "ended_at")?),
    };
    window.map_err(|error| format!("binding window is invalid: {error}"))
}

pub fn required<'a>(
    fields: &'a serde_json::Map<String, Value>,
    name: &str,
) -> Result<&'a Value, String> {
    fields
        .get(name)
        .ok_or_else(|| format!("binding field `{name}` is required"))
}

pub fn string_field(fields: &serde_json::Map<String, Value>, name: &str) -> Result<String, String> {
    required(fields, name)?
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("binding field `{name}` must be a non-empty string"))
}

/// Reads pages from the binding's cursor until the source is complete or the page budget ends.
pub fn read_source(
    binding: &Binding,
    read_page: &dyn Fn(&Binding, Option<&HostUsageCursor>) -> Result<HostUsagePage, HostUsageError>,
) -> Result<SourceRead, ReportError> {
    let mut read = SourceRead {
        observations: Vec::new(),
        pages: 0,
        partial: false,
        final_turn_pending: false,
        cursor: binding.cursor.clone(),
        quota: DispatchQuota::UnknownScope {
            reason: "the source returned no page, so no account was read".to_owned(),
        },
    };
    loop {
        if read.pages == COLLECT_MAX_PAGES {
            read.partial = true;
            return Ok(read);
        }
        let page = read_page(binding, read.cursor.as_ref())
            .map_err(|error| ReportError::Integrity(format!("source unavailable: {error}")))?;
        read.pages += 1;
        for observation in page.observations {
            read.observations.push(SourceObservation {
                observation_id: observation_id(&binding.identity_digest, &page.cursor),
                digest: observation_digest(&observation)?,
                observation,
            });
        }
        read.final_turn_pending = page.final_turn_pending;
        let complete = page.status == PageStatus::Complete;
        read.quota = page.quota;
        read.cursor = Some(page.cursor);
        if complete {
            return Ok(read);
        }
    }
}

/// Prices this collection's observations. The store keeps no observation bodies or rate
/// content, so these estimates exist only for the current call.
pub fn price_observations(
    binding: &Binding,
    rates: &RateSet,
    observations: &[SourceObservation],
) -> Result<Vec<(String, Estimate)>, ReportError> {
    let factual = UsageSnapshot {
        schema_version: RECORD_SCHEMA_VERSION,
        snapshot_id: String::new(),
        run_id: String::new(),
        reconciliation_version: RECONCILIATION_VERSION,
        rate_set_digest: None,
        observations: observations
            .iter()
            .map(|observation| ObservationDigest {
                observation_id: observation.observation_id.clone(),
                digest: observation.digest.clone(),
            })
            .collect(),
    };
    let inputs: Vec<PricingInput> = observations
        .iter()
        .map(|observation| PricingInput {
            observation_id: observation.observation_id.clone(),
            provider: binding.reference.host.as_str().to_owned(),
            billing_mode: binding.billing_mode.clone(),
            observation: observation.observation.clone(),
        })
        .collect();
    let priced = price_snapshot(&factual, &inputs, rates).map_err(|error| {
        ReportError::Integrity(format!("rates cannot price the observations: {error}"))
    })?;
    Ok(priced
        .observations
        .into_iter()
        .map(|observation| (observation.observation_id, observation.rate_estimate))
        .collect())
}

/// Identifier of an observation. The binding prefix ties it to one binding, and the
/// digest ties it to the cursor where it ends, so a replayed read names the same observation.
pub fn observation_id(identity_digest: &str, cursor: &HostUsageCursor) -> String {
    let end = digest_bytes(format!("{}\n{}", cursor.epoch, cursor.offset).as_bytes());
    format!("{}{}", observation_prefix(identity_digest), &end[..32])
}

pub fn observation_prefix(identity_digest: &str) -> String {
    format!("{}-", &identity_digest[..16])
}

/// Whether an identifier came from a host binding. It is a 16-character identity prefix, a dash,
/// and a 32-character cursor digest, all hexadecimal. An automatic attempt capture names
/// `<attempt>-<index>`, and its attempt identifier never has this shape.
pub fn is_binding_observation_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 49
        && bytes[16] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 16 || byte.is_ascii_hexdigit())
}

/// Whether a stored binding observation belongs to the run identity of `binding`. The run id
/// and plan scope make that identity, and the host session does not, so an orchestrator row and
/// a child row of one run both match. A row without a run or plan stays unjudged and matches.
pub fn same_run_identity(identity: &ObservationIdentity, binding: &Binding) -> bool {
    let run_matches = match &identity.run_id {
        Some(run_id) => run_id == &binding.identity.run_id,
        None => true,
    };
    let plan_matches = match &identity.plan_id {
        Some(plan_id) => plan_id == &binding.identity.plan_scope,
        None => true,
    };
    run_matches && plan_matches
}

/// Fills the null run, plan, and child task and phase of one host observation. A value the
/// provider reported stays as it is. Only a child binding fills the task and phase.
pub fn fill_host_identity(binding: &Binding, observation: &UsageObservation) -> UsageObservation {
    let mut filled = observation.clone();
    let identity = &mut filled.identity;
    fill_unset(&mut identity.run_id, &binding.identity.run_id);
    fill_unset(&mut identity.plan_id, &binding.identity.plan_scope);
    if let HostUsageRole::Child { .. } = binding.role {
        if let Some(task_id) = &binding.task_id {
            fill_unset(&mut identity.task_id, task_id);
        }
        if let Some(phase) = &binding.phase {
            fill_unset(&mut identity.phase, phase);
        }
    }
    filled
}

pub fn fill_unset(field: &mut Option<String>, value: &str) {
    if field.is_none() {
        *field = Some(value.to_owned());
    }
}

pub fn observation_digest(observation: &UsageObservation) -> Result<String, ReportError> {
    serde_json::to_vec(observation)
        .map(|bytes| digest_bytes(&bytes))
        .map_err(|error| ReportError::Integrity(format!("observation cannot be encoded: {error}")))
}

pub fn role_name(role: &HostUsageRole) -> String {
    match role {
        HostUsageRole::Orchestrator => "orchestrator".to_owned(),
        HostUsageRole::Child { attempt_id } => format!("child attempt {attempt_id}"),
    }
}

pub fn render_collection(report: &CollectionReport) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "gal usage collect");
    let _ = writeln!(text, "run: {}", report.run_id);
    let _ = writeln!(text, "source: {} ({})", report.source, report.role);
    let _ = writeln!(text, "pages read: {}", report.read.pages);
    let _ = writeln!(
        text,
        "observations read: {}, new to run: {}, in run: {}",
        report.read.observations.len(),
        report.new_observations,
        report.run_observations
    );
    match &report.snapshot {
        Some((id, state)) => {
            let _ = writeln!(text, "snapshot: {id} ({state})");
        }
        None => {
            let _ = writeln!(
                text,
                "snapshot: none. The bound window holds no usage row, which is not zero usage"
            );
        }
    }
    match &report.rate_digest {
        Some(digest) => {
            let _ = writeln!(text, "rates: {digest} ({})", report.rate_source);
        }
        None => {
            let _ = writeln!(text, "rates: none recorded, so costs are unpriced");
        }
    }
    if report.rate_source == "supplied" {
        let _ = writeln!(text, "rate estimates (this collection only):");
        for (id, estimate) in &report.priced {
            let _ = writeln!(text, "  {id} rate estimate: {}", estimate_text(estimate));
        }
    } else if report.rate_digest.is_some() {
        let _ = writeln!(text, "costs are not repriced. Pass --rates to price them");
    }
    let _ = writeln!(text, "run totals: unavailable, because {UNAVAILABLE}");
    let _ = writeln!(text, "quota: {}", report.quota);
    if report.read.partial {
        let _ = writeln!(
            text,
            "status: partial. The page budget of {COLLECT_MAX_PAGES} ended the read, so resume from the cursor below"
        );
    } else {
        let _ = writeln!(text, "status: complete");
    }
    if report.read.final_turn_pending {
        let _ = writeln!(
            text,
            "final turn: not recorded yet. A later collection from the cursor below adds it"
        );
    }
    if let Some(cursor) = &report.read.cursor {
        if let Ok(json) = serde_json::to_string(cursor) {
            let _ = writeln!(text, "resume cursor (binding `cursor` field): {json}");
        }
    }
    text
}

pub fn estimate_text(estimate: &Estimate) -> String {
    match estimate {
        Estimate::Known { amount } => Quantity::of_money(amount).render(),
        Estimate::Unknown { reason } => format!("unknown ({reason})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binding_with_an_unknown_field_is_rejected() {
        let error = parse_binding("run-1", br#"{"counters":1}"#).unwrap_err();
        assert!(error.contains("binding field `counters` is not allowed"));
    }

    #[test]
    fn a_binding_that_is_not_json_is_rejected() {
        let error = parse_binding("run-1", b"not json").unwrap_err();
        assert!(error.starts_with("binding is not JSON"));
    }

    #[test]
    fn a_role_names_orchestrator_or_child_only() {
        assert!(matches!(
            parse_role(&serde_json::json!({"kind": "orchestrator"})),
            Ok(HostUsageRole::Orchestrator)
        ));
        assert!(parse_role(&serde_json::json!({"kind": "child"})).is_err());
    }

    #[test]
    fn a_binding_observation_id_has_a_prefix_a_dash_and_a_digest() {
        let id = format!("{}-{}", "a".repeat(16), "b".repeat(32));
        assert!(is_binding_observation_id(&id));
        assert!(!is_binding_observation_id("attempt-1-0"));
    }

    #[test]
    fn a_fill_keeps_a_value_the_provider_reported() {
        let mut field = Some("kept".to_owned());
        fill_unset(&mut field, "other");
        assert_eq!(field.as_deref(), Some("kept"));
        let mut empty = None;
        fill_unset(&mut empty, "set");
        assert_eq!(empty.as_deref(), Some("set"));
    }
}
