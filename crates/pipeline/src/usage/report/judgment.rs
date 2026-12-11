use std::collections::BTreeSet;

use std::path::PathBuf;

use super::*;
use crate::usage::assessment::{publish_judgment, AssessmentError, Assignment, ResidualClaim};
use crate::usage::store::Publication;
use crate::usage::{digest_bytes, RECORD_SCHEMA_VERSION};

/// Judgment fields an input may declare. Factual fields, identities the handler assigns,
/// and anything unknown are rejected before any write.
pub const ASSESS_FIELDS: [&str; 7] = [
    "useful_work_rule",
    "author",
    "session_id",
    "model",
    "supersedes",
    "assignments",
    "residuals",
];

/// Parsed `gal usage assess` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssessRequest {
    pub run_id: String,
    pub snapshot_id: String,
    pub input_path: PathBuf,
}

/// Judgment fields that the input declares. The handler adds the identity, the snapshot
/// digest, and the time.
#[derive(Debug)]
pub struct AssessmentInput {
    useful_work_rule: String,
    author: String,
    session_id: String,
    model: String,
    supersedes: Option<String>,
    assignments: Vec<Assignment>,
    residuals: Vec<ResidualClaim>,
}

/// Outcome of one judgment that was checked and published.
pub struct AssessmentWritten {
    run_id: String,
    assessment_id: String,
    snapshot_id: String,
    snapshot_digest: String,
    supersedes: Option<String>,
    publication: Publication,
}

/// Checks the input against the rebuilt snapshot, then publishes the judgment.
/// Nothing is written unless every check passes.
pub fn write_assessment(
    store: &UsageStore,
    request: &AssessRequest,
    input_bytes: &[u8],
    rebuild: &dyn Fn(&UsageSnapshot) -> Option<Reconciliation>,
    recorded_at_unix_ms: u64,
) -> Result<AssessmentWritten, ReportError> {
    let input = parse_assessment_input(input_bytes).map_err(ReportError::Usage)?;
    let run = request.run_id.as_str();
    let snapshot: UsageSnapshot = store.read(run, &request.snapshot_id).map_err(store_error)?;
    let digest = record_digest(&snapshot).map_err(store_error)?;
    let reconciled = rebuild(&snapshot).ok_or_else(|| {
        ReportError::Integrity(format!(
            "snapshot `{}` cannot be rebuilt, so the assessment cannot be checked and nothing was written. {UNAVAILABLE}",
            snapshot.snapshot_id
        ))
    })?;
    let rebuilt_snapshot =
        reconciled.snapshot(&snapshot.snapshot_id, snapshot.rate_set_digest.clone());
    if rebuilt_snapshot != snapshot {
        return Err(ReportError::Integrity(format!(
            "the rebuilt reconciliation does not reproduce snapshot `{}`",
            snapshot.snapshot_id
        )));
    }

    let judgments = read_judgments(store, run)?;
    let heads = revision_heads(&judgments, &snapshot.snapshot_id, &digest);
    match &input.supersedes {
        Some(prior) if !heads.contains(prior) => {
            return Err(ReportError::Usage(format!(
                "`{prior}` is not a current assessment of snapshot `{}`",
                snapshot.snapshot_id
            )));
        }
        None if !heads.is_empty() => {
            return Err(ReportError::Usage(format!(
                "snapshot `{}` already has assessment {}. A revision must name the one it supersedes",
                snapshot.snapshot_id,
                listed(&heads)
            )));
        }
        _ => {}
    }

    let record = AssessmentRecord {
        schema_version: RECORD_SCHEMA_VERSION,
        assessment_id: judgment_identity(&digest, recorded_at_unix_ms, input_bytes),
        run_id: run.to_owned(),
        snapshot_id: snapshot.snapshot_id.clone(),
        snapshot_digest: digest.clone(),
        useful_work_rule: input.useful_work_rule,
        author: input.author,
        session_id: input.session_id,
        model: input.model,
        recorded_at_unix_ms,
        supersedes: input.supersedes.clone(),
        assignments: input.assignments,
        residuals: input.residuals,
    };
    assess(&record, &reconciled, &snapshot).map_err(assessment_error)?;
    let publication = publish_judgment(store, &record).map_err(assessment_error)?;
    Ok(AssessmentWritten {
        run_id: record.run_id,
        assessment_id: record.assessment_id,
        snapshot_id: record.snapshot_id,
        snapshot_digest: digest,
        supersedes: input.supersedes,
        publication,
    })
}

/// Validates the judgment input. Only the declared judgment fields are accepted, so no
/// factual value can enter a write.
pub fn parse_assessment_input(bytes: &[u8]) -> Result<AssessmentInput, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("assessment input is not JSON: {error}"))?;
    let fields = value
        .as_object()
        .ok_or("assessment input must be a JSON object")?;
    if let Some(key) = fields
        .keys()
        .find(|key| !ASSESS_FIELDS.contains(&key.as_str()))
    {
        return Err(format!(
            "assessment input field `{key}` is not allowed. A judgment names its author, rule, session, model, supersedes link, assignments, and residuals only"
        ));
    }
    let supersedes = match fields.get("supersedes") {
        None | Some(Value::Null) => None,
        Some(_) => Some(judgment_text(fields, "supersedes")?),
    };
    let assignments = fields
        .get("assignments")
        .cloned()
        .ok_or("assessment field `assignments` is required")?;
    let residuals = fields
        .get("residuals")
        .cloned()
        .ok_or("assessment field `residuals` is required")?;
    Ok(AssessmentInput {
        useful_work_rule: judgment_text(fields, "useful_work_rule")?,
        author: judgment_text(fields, "author")?,
        session_id: judgment_text(fields, "session_id")?,
        model: judgment_text(fields, "model")?,
        supersedes,
        assignments: serde_json::from_value::<Vec<Assignment>>(assignments)
            .map_err(|error| format!("assessment assignments are invalid: {error}"))?,
        residuals: serde_json::from_value::<Vec<ResidualClaim>>(residuals)
            .map_err(|error| format!("assessment residuals are invalid: {error}"))?,
    })
}

pub fn judgment_text(
    fields: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<String, String> {
    fields
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("assessment field `{name}` is missing or empty"))
}

/// Records the judgments of one run and reads each one from the store.
pub fn read_judgments(
    store: &UsageStore,
    run_id: &str,
) -> Result<Vec<AssessmentRecord>, ReportError> {
    let mut judgments = Vec::new();
    for id in record_ids::<AssessmentRecord>(store, run_id)? {
        judgments.push(
            store
                .read::<AssessmentRecord>(run_id, &id)
                .map_err(store_error)?,
        );
    }
    Ok(judgments)
}

/// Current judgments of one snapshot that no other current judgment supersedes.
/// A judgment on an older snapshot digest is stale and does not count.
pub fn revision_heads(
    judgments: &[AssessmentRecord],
    snapshot_id: &str,
    digest: &str,
) -> Vec<String> {
    let current: Vec<&AssessmentRecord> = judgments
        .iter()
        .filter(|judgment| {
            judgment.snapshot_id == snapshot_id && judgment.snapshot_digest == digest
        })
        .collect();
    let superseded: BTreeSet<&str> = current
        .iter()
        .filter_map(|judgment| judgment.supersedes.as_deref())
        .collect();
    current
        .iter()
        .filter(|judgment| !superseded.contains(judgment.assessment_id.as_str()))
        .map(|judgment| judgment.assessment_id.clone())
        .collect()
}

/// Identifier of one judgment. It digests the snapshot it judges, the time, and the input,
/// so a reassessment gets a new identifier, and an identical resubmission replays.
pub fn judgment_identity(snapshot_digest: &str, recorded_at_unix_ms: u64, input: &[u8]) -> String {
    let basis = format!(
        "{snapshot_digest}\n{recorded_at_unix_ms}\n{}",
        digest_bytes(input)
    );
    format!("assess-{}", &digest_bytes(basis.as_bytes())[..32])
}

/// Maps judgment failures to exit classes. A rejected judgment is a usage error. A snapshot
/// or store that disagrees with itself means the store cannot be trusted.
pub fn assessment_error(error: AssessmentError) -> ReportError {
    let integrity = matches!(
        error,
        AssessmentError::SnapshotMismatch(_)
            | AssessmentError::SnapshotDigestMismatch
            | AssessmentError::Conservation(_)
            | AssessmentError::Encode(_)
            | AssessmentError::Store(_)
    );
    let message = error.to_string();
    if integrity {
        ReportError::Integrity(message)
    } else {
        ReportError::Usage(message)
    }
}

pub fn render_assessment_written(written: &AssessmentWritten) -> String {
    let state = match written.publication {
        Publication::Published => "published",
        Publication::Replayed => "replayed",
    };
    let mut text = String::new();
    let _ = writeln!(text, "gal usage assess");
    let _ = writeln!(text, "run: {}", written.run_id);
    let _ = writeln!(text, "assessment: {} ({state})", written.assessment_id);
    let _ = writeln!(text, "snapshot: {}", written.snapshot_id);
    let _ = writeln!(text, "  record digest: {}", written.snapshot_digest);
    let _ = writeln!(
        text,
        "supersedes: {}",
        written.supersedes.as_deref().unwrap_or("none")
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_input_with_a_factual_field_is_rejected() {
        let error = parse_assessment_input(br#"{"totals":1}"#).unwrap_err();
        assert!(error.contains("field `totals` is not allowed"));
    }

    #[test]
    fn an_input_missing_its_assignments_is_rejected() {
        let input =
            br#"{"useful_work_rule":"r","author":"a","session_id":"s","model":"m","residuals":[]}"#;
        let error = parse_assessment_input(input).unwrap_err();
        assert!(error.contains("`assignments` is required"));
    }

    #[test]
    fn a_judgment_identity_is_stable_for_one_input() {
        let first = judgment_identity("digest", 7, b"input");
        assert_eq!(first, judgment_identity("digest", 7, b"input"));
        assert_ne!(first, judgment_identity("digest", 8, b"input"));
    }
}
