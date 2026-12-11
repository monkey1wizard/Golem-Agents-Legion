use super::*;

pub(crate) fn pipeline_operation(
    common: &Path,
    receipt: &Path,
    run: &str,
) -> Result<Option<String>, CaptureError> {
    let store = EvidenceStore::open(common)?;
    let mut active = Vec::new();
    for record in entries(&store, run)? {
        if record.source_kind == "operation-begin" && record.phase == "pipeline" {
            let entry = entry_id(&record.operation_id)?;
            match store.read(&entry, &format!("{}-end", record.operation_id)) {
                Ok(_) => {}
                Err(StoreError::NotFound(_)) => active.push(record.operation_id),
                Err(error) => return Err(error.into()),
            }
        }
    }
    active.sort();
    active.dedup();
    if active.len() > 1 {
        return Err(CaptureError(format!(
            "multiple pipeline operations for {}",
            receipt.display()
        )));
    }
    Ok(active.pop())
}

/// Ends the one unfinished pipeline operation of a run and returns its identity. `None` records
/// completion. A run without an unfinished operation records nothing.
pub(in crate::commands) fn end_pipeline_operation(
    common: &Path,
    receipt: &Path,
    run: &str,
    stop: Option<&str>,
) -> Result<Option<String>, CaptureError> {
    let Some(operation) = pipeline_operation(common, receipt, run)? else {
        return Ok(None);
    };
    let status = if stop.is_some() {
        "stopped"
    } else {
        "completed"
    };
    end(common, &operation, status, None, stop)?;
    Ok(Some(operation))
}

/// The association of exactly `run` at one receipt location, current or earlier. It never
/// answers with another generation.
pub(crate) fn lookup_run_generation(
    common: &Path,
    receipt: &Path,
    run: &str,
) -> Result<Option<EvidenceRecord>, CaptureError> {
    Ok(run_generations(&EvidenceStore::open(common)?, receipt)?
        .into_iter()
        .find(|record| record.content["run_id"].as_str() == Some(run)))
}

pub(crate) fn associate_run(
    common: &Path,
    receipt: &Path,
    run: &str,
    operation: &str,
) -> Result<(), CaptureError> {
    let store = EvidenceStore::open(common)?;
    let _lock = lock(common)?;
    refuse_retired_run(common, run)?;
    // A run that already has an association keeps it and does not become current again.
    if lookup_run_generation(common, receipt, run)?.is_some() {
        return Ok(());
    }
    let generation = run_generations(&store, receipt)?.len() + 1;
    store.publish(&event(
        &scope_entry(receipt),
        operation,
        &generation_id(generation),
        "pipeline",
        "run-association",
        json!({"run_id":run}),
    ))?;
    Ok(())
}
