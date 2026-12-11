//! Which run a receipt location is bound to. The evidence store, the preflight receipt and
//! the coordinator state can each name a run, and they must agree before a run counts as bound.

use super::evidence_record::{receipt_field, CaptureError};
use pipeline::coordinator::ExecutionBinding;
use pipeline::report::{EvidenceRecord, EvidenceStore};
use pipeline::usage::{digest_bytes, StoreError};
use serde_json::Value;
use std::{fs, path::Path};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RunAssociation {
    Bound(String),
    None,
    Unknown,
}

/// Resolves the run of the current generation at a receipt location.
pub(crate) fn resolve_run(common: &Path, receipt: &Path) -> RunAssociation {
    fn resolve(common: &Path, receipt: &Path) -> Result<RunAssociation, CaptureError> {
        let store = EvidenceStore::open(common)?;
        let associated = run_generations(&store, receipt)?
            .pop()
            .and_then(|record| record.content["run_id"].as_str().map(str::to_owned));
        // The location reads as unbound, because a retired current generation leaves it
        // free for a new run.
        if let Some(run) = associated.as_deref() {
            if retired_record(&store, run)?.is_some() {
                return Ok(RunAssociation::None);
            }
        }
        let text = match fs::read_to_string(receipt) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let receipt_run = text
            .as_deref()
            .map(|text| receipt_field(text, "run_id"))
            .transpose()
            .map_err(CaptureError)?
            .flatten();
        if associated
            .as_deref()
            .into_iter()
            .chain(receipt_run)
            .any(|id| {
                id.is_empty()
                    || !id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        {
            return Ok(RunAssociation::Unknown);
        }
        let coordinator = receipt
            .parent()
            .unwrap_or(Path::new("."))
            .join("coordinator.json");
        let coordinator_run = match fs::read(coordinator) {
            Ok(bytes) => {
                let value: Value = serde_json::from_slice(&bytes)
                    .map_err(|error| CaptureError(error.to_string()))?;
                Some(
                    value["accounting_run"]["run_id"]
                        .as_str()
                        .ok_or_else(|| CaptureError("missing coordinator run".into()))?
                        .to_owned(),
                )
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        // A retired run is dropped here, because files that still name it are leftovers
        // and do not bind the location.
        let receipt_run = unretired(&store, receipt_run)?;
        let coordinator_run = unretired(&store, coordinator_run.as_deref())?;
        let run = associated.as_deref().or(receipt_run);
        if let Some(run) = run {
            if receipt_run.is_some_and(|other| other != run)
                || coordinator_run.is_some_and(|other| other != run)
            {
                return Ok(RunAssociation::Unknown);
            }
            Ok(RunAssociation::Bound(run.to_owned()))
        } else if coordinator_run.is_some() {
            Ok(RunAssociation::Unknown)
        } else {
            Ok(RunAssociation::None)
        }
    }
    resolve(common, receipt).unwrap_or(RunAssociation::Unknown)
}

/// Build the coordinator execution binding the guarded entry persists, in the
/// same path form that receipt writers and verifiers compare against.
pub(crate) fn coordinator_execution_binding(
    plan_scope: &str,
    worktree: &Path,
    executable: &Path,
) -> Result<ExecutionBinding, String> {
    let executable_sha256 = fs::read(executable)
        .map(|bytes| digest_bytes(&bytes))
        .map_err(|error| format!("executable hash failed: {error}"))?;
    Ok(ExecutionBinding {
        version: ExecutionBinding::VERSION,
        binding_scope: format!("coordinator:{plan_scope}"),
        worktree_root: crate::commands::pipeline_execution::binding_path_text(worktree),
        executable_path: crate::commands::pipeline_execution::binding_path_text(executable),
        executable_sha256,
    })
}

/// Event identity of the terminal record in the evidence entry of its run.
pub(in crate::commands) const TERMINAL_EVENT: &str = "pipeline-terminal";

pub(in crate::commands) fn retired_record(
    store: &EvidenceStore,
    run: &str,
) -> Result<Option<EvidenceRecord>, CaptureError> {
    match store.read(run, TERMINAL_EVENT) {
        Ok(record) => Ok(Some(record)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Keeps `run` only when it has no terminal record.
pub(in crate::commands) fn unretired<'a>(
    store: &EvidenceStore,
    run: Option<&'a str>,
) -> Result<Option<&'a str>, CaptureError> {
    match run {
        Some(id) if retired_record(store, id)?.is_some() => Ok(None),
        run => Ok(run),
    }
}

pub(in crate::commands) fn scope_entry(receipt: &Path) -> String {
    let scope = receipt.parent().unwrap_or(Path::new("."));
    let scope = fs::canonicalize(scope).unwrap_or_else(|_| scope.to_path_buf());
    format!(
        "entry-scope-{}",
        &digest_bytes(scope.to_string_lossy().as_bytes())[..24]
    )
}

/// Event identity of one run generation at a receipt location. The first generation keeps the
/// identity that earlier binaries wrote.
pub(in crate::commands) fn generation_id(generation: usize) -> String {
    match generation {
        1 => "run-association".into(),
        _ => format!("run-association-{generation}"),
    }
}

/// Every run association of one receipt location, oldest generation first.
pub(in crate::commands) fn run_generations(
    store: &EvidenceStore,
    receipt: &Path,
) -> Result<Vec<EvidenceRecord>, CaptureError> {
    let entry = scope_entry(receipt);
    let mut generations = Vec::new();
    loop {
        match store.read(&entry, &generation_id(generations.len() + 1)) {
            Ok(record) if record.content["run_id"].is_string() => generations.push(record),
            Ok(_) => return Err(CaptureError("malformed association".into())),
            Err(StoreError::NotFound(_)) => return Ok(generations),
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_receipt_and_the_coordinator_must_name_the_same_run() {
        let common = tempfile::tempdir().unwrap();
        let scope = tempfile::tempdir().unwrap();
        let receipt = scope.path().join("preflight.receipt.md");
        assert_eq!(resolve_run(common.path(), &receipt), RunAssociation::None);

        fs::write(&receipt, "run_id: run-a\n").unwrap();
        assert_eq!(
            resolve_run(common.path(), &receipt),
            RunAssociation::Bound("run-a".into())
        );

        fs::write(
            scope.path().join("coordinator.json"),
            r#"{"accounting_run":{"run_id":"run-b"}}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_run(common.path(), &receipt),
            RunAssociation::Unknown
        );
    }

    #[test]
    fn a_run_identity_with_an_unsafe_character_is_not_bound() {
        let common = tempfile::tempdir().unwrap();
        let scope = tempfile::tempdir().unwrap();
        let receipt = scope.path().join("preflight.receipt.md");
        fs::write(&receipt, "run_id: ../run\n").unwrap();
        assert_eq!(
            resolve_run(common.path(), &receipt),
            RunAssociation::Unknown
        );
    }
}
