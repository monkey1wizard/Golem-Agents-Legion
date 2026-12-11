//! The evidence record primitives every run reading and the report capture share: the capture
//! error, one evidence event, the full entry list of a run, and the entry name of an operation.

use pipeline::{
    report::{EvidenceRecord, EvidenceStore},
    usage::{digest_bytes, StoreError},
};
use serde_json::Value;

#[derive(Debug)]
pub(crate) struct CaptureError(pub(crate) String);
impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl From<StoreError> for CaptureError {
    fn from(e: StoreError) -> Self {
        Self(e.to_string())
    }
}
impl From<std::io::Error> for CaptureError {
    fn from(e: std::io::Error) -> Self {
        Self(e.to_string())
    }
}

pub(in crate::commands) fn receipt_field<'a>(
    text: &'a str,
    field: &str,
) -> Result<Option<&'a str>, String> {
    let prefix = format!("{field}: ");
    let mut values = text.lines().filter_map(|line| line.strip_prefix(&prefix));
    let value = values.next().map(str::trim);
    if values.next().is_some() {
        return Err(format!("duplicate receipt field {field}"));
    }
    Ok(value)
}

pub(in crate::commands) fn now() -> u64 {
    crate::commands::support::clock::read_unix_millis()
}

pub(in crate::commands) fn event(
    run: &str,
    op: &str,
    id: &str,
    phase: &str,
    kind: &str,
    content: Value,
) -> EvidenceRecord {
    EvidenceRecord {
        schema_version: 1,
        event_id: id.into(),
        operation_id: op.into(),
        run_id: run.into(),
        plan_generation: None,
        task_id: None,
        attempt_id: None,
        parent_attempt_id: None,
        phase: phase.into(),
        source_kind: kind.into(),
        source_version: "1".into(),
        recorded_at_unix_ms: now(),
        content_hash: digest_bytes(&serde_json::to_vec(&content).unwrap_or_default()),
        content,
    }
}

pub(in crate::commands) fn entries(
    store: &EvidenceStore,
    run: &str,
) -> Result<Vec<EvidenceRecord>, CaptureError> {
    let mut result = Vec::new();
    let mut after = None;
    loop {
        let page = store.list_page(run, after.as_deref(), 256)?;
        for item in page.entries {
            result.push(store.read(run, &item.record_id)?);
        }
        after = page.next_after;
        if after.is_none() {
            break;
        }
    }
    Ok(result)
}

pub(in crate::commands) fn entry_id(op: &str) -> Result<String, CaptureError> {
    let hex = op
        .strip_prefix("op-")
        .filter(|x| {
            x.len() == 16
                && x.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(|| CaptureError("invalid operation id".into()))?;
    Ok(format!("entry-{hex}"))
}
