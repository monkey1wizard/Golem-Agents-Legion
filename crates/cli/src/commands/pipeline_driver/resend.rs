use super::*;

/// The closed key set of one resend record.
pub(super) const RESEND_RECORD_KEYS: [&str; 8] = [
    "attempt_id",
    "kind",
    "task",
    "phase",
    "attempt_log",
    "terminal_state",
    "payload_bytes",
    "fix_fingerprint",
];

/// Record kind of a format resend.
pub(super) const FORMAT_RESEND_KIND: &str = "format-resend";

/// Archive directory of one resend kind:
/// `.dev/pipeline/<scope>/<task>/<kind>/<phase>/attempt-<n>`, where `<n>` is
/// `RetryState.attempt` plus one.
pub(super) fn resend_archive_dir(
    coordinator: &Path,
    task: &str,
    kind: &str,
    phase: &str,
    retry_attempt: u32,
) -> PathBuf {
    coordinator
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(task)
        .join(kind)
        .join(phase)
        .join(format!("attempt-{}", retry_attempt.saturating_add(1)))
}

/// One durable record written before a resend or a redispatch.
pub(super) struct ResendRecord<'a> {
    pub(super) attempt_id: &'a str,
    pub(super) kind: &'a str,
    pub(super) task: &'a str,
    pub(super) phase: &'a str,
    pub(super) attempt_log: Option<String>,
    pub(super) terminal_state: Option<String>,
    pub(super) fix_fingerprint: Option<String>,
}

/// The record files of one archive directory, as `(seq, path)` pairs.
pub(super) fn resend_record_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".record.json"))
        })
        .collect()
}

/// Count the records of one archive directory. Payload files never count. A
/// routed attempt counts once per `attempt_id`, so a normal-path record and an
/// Entry backfill of the same attempt are one. Each host record counts, because
/// every rejected host placement shares the open attempt.
pub(super) fn resend_record_count(dir: &Path, routed: bool) -> usize {
    let files = resend_record_files(dir);
    if !routed {
        return files.len();
    }
    files
        .iter()
        .filter_map(|path| fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter_map(|value| value["attempt_id"].as_str().map(str::to_owned))
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// Write `<seq>.record.json` with create-new semantics, where `<seq>` is the
/// number of existing records plus one, and keep the rejected payload as
/// `<seq>.payload` when it has bytes. An existing file name fails the write.
pub(super) fn write_resend_record(
    dir: &Path,
    record: &ResendRecord<'_>,
    payload: Option<&[u8]>,
) -> Result<PathBuf, String> {
    use std::io::Write as _;
    fs::create_dir_all(dir).map_err(|e| format!("resend archive unavailable: {e}"))?;
    let seq = resend_record_files(dir).len() + 1;
    let payload_bytes = payload.map_or(0, <[u8]>::len);
    let value = json!({
        "attempt_id": record.attempt_id,
        "kind": record.kind,
        "task": record.task,
        "phase": record.phase,
        "attempt_log": record.attempt_log,
        "terminal_state": record.terminal_state,
        "payload_bytes": payload_bytes,
        "fix_fingerprint": record.fix_fingerprint,
    });
    debug_assert_eq!(
        value.as_object().map(serde_json::Map::len),
        Some(RESEND_RECORD_KEYS.len())
    );
    let create_new = |path: &Path, bytes: &[u8]| -> Result<(), String> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .and_then(|mut file| file.write_all(bytes))
            .map_err(|e| format!("resend record {} unavailable: {e}", path.display()))
    };
    if let Some(bytes) = payload.filter(|bytes| !bytes.is_empty()) {
        create_new(&dir.join(format!("{seq}.payload")), bytes)?;
    }
    let path = dir.join(format!("{seq}.record.json"));
    create_new(
        &path,
        &serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?,
    )?;
    Ok(path)
}
