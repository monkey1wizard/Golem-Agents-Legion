//! The attempt logs a pipeline task leaves under its log directory: reading each log header and scanning a task directory.

use gal_foundation::validated_repo_path::{ValidatedRepoPath, ValidatedRepoPathMode};
use pipeline::attempt_evidence::AttemptEvidence;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The 4 required header fields a well-formed attempt log must carry.
pub(crate) struct LogHeaderFields {
    pub(crate) task_id: String,
    pub(crate) phase: String,
    pub(crate) terminal_state: String,
    pub(crate) timestamp_start: String,
    pub(crate) evidence_contract: Option<String>,
    pub(crate) evidence_incomplete: bool,
    pub(crate) headers: BTreeMap<String, String>,
}

/// Parse the `GAL-DISPATCH-LOG v1` header block (see `dispatch::dispatch`'s module
/// doc for the exact format). Returns `None` when the `GAL-DISPATCH-LOG` marker line
/// is absent or any of the 4 required fields is missing/empty — malformed evidence,
/// is never silently skipped by the caller.
pub(crate) fn parse_log_header(content: &str) -> Option<LogHeaderFields> {
    let mut task_id: Option<String> = None;
    let mut phase: Option<String> = None;
    let mut terminal_state: Option<String> = None;
    let mut timestamp_start: Option<String> = None;
    let mut headers = BTreeMap::<String, String>::new();
    let mut saw_marker = false;
    for line in content.lines() {
        if line.trim_start().starts_with("---STDOUT---") {
            break;
        }
        let trimmed = line.trim();
        if trimmed.starts_with("GAL-DISPATCH-LOG") {
            saw_marker = true;
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            if headers.insert(key.to_string(), value.to_string()).is_some() {
                return None;
            }
            // A duplicate key is never legitimate: the writer emits each header
            // field exactly once, so a second occurrence can only come from a
            // value that smuggled a line break into the header block. Fail closed
            // rather than pick an occurrence — either choice would let the forged
            // line decide (an early field like `executor` can inject *before* the
            // real `terminal_state`, a late one like `session_id` *after* it).
            // Defense in depth behind `dispatch`'s write-time header sanitizer,
            // and the only guard for logs this binary did not write.
            match key {
                "task_id" if task_id.is_some() => return None,
                "phase" if phase.is_some() => return None,
                "terminal_state" if terminal_state.is_some() => return None,
                "timestamp_start" if timestamp_start.is_some() => return None,
                "task_id" => task_id = Some(value.to_string()),
                "phase" => phase = Some(value.to_string()),
                "terminal_state" => terminal_state = Some(value.to_string()),
                "timestamp_start" => timestamp_start = Some(value.to_string()),
                _ => {}
            }
        }
    }
    if !saw_marker {
        return None;
    }
    let evidence_contract = headers.get("evidence_contract").cloned();
    let required_v2 = [
        "plan_scope",
        "task_id",
        "phase",
        "attempt_id",
        "receipt_sha256",
        "session_id",
        "prompt_sha256",
        "spec_sha256",
        "commit",
        "diff_sha256",
    ];
    let evidence_incomplete = match evidence_contract.as_deref() {
        Some("v2") => required_v2
            .iter()
            .any(|key| headers.get(*key).is_none_or(|value| value == "none")),
        Some("v1") | None => false,
        Some(_) => true,
    };
    Some(LogHeaderFields {
        task_id: task_id?,
        phase: phase?,
        terminal_state: terminal_state?,
        timestamp_start: timestamp_start?,
        evidence_contract,
        evidence_incomplete,
        headers,
    })
}

/// True when `file_name` starts with the token that `gal` puts at the front of each routed
/// attempt log name: the seconds, the nanoseconds and a counter, each a fixed-width run of
/// digits followed by a hyphen. The dispatch crate keeps its token function private, so this is
/// a local match of the same shape. The widths are checked, because a file name that starts
/// with a year, a month and a day also starts with three groups of digits.
pub(crate) fn attempt_log_origin_name(file_name: &str) -> bool {
    let mut groups = file_name.splitn(4, '-');
    [10usize, 9, 6].into_iter().all(|width| {
        groups
            .next()
            .is_some_and(|group| group.len() == width && group.bytes().all(|b| b.is_ascii_digit()))
    }) && groups.next().is_some()
}

/// True when the content holds a `GAL-DISPATCH-LOG` marker line, which only `gal` writes.
pub(crate) fn attempt_log_origin_marker(bytes: &[u8]) -> bool {
    String::from_utf8_lossy(bytes)
        .lines()
        .any(|line| line.trim().starts_with("GAL-DISPATCH-LOG"))
}

/// Outcome of scanning the plan-scoped log directory for the nominated task.
///
/// `pub(crate)`: `finalize_check`'s check(g) reads these fields directly to
/// aggregate per-task evidence across all checked tasks (reused, not duplicated).
#[derive(Debug, Default)]
pub(crate) struct ScanOutcome {
    /// Every retained attempt for this task, grouped by phase, in chronological
    /// (filename-sorted) order — the full history is kept, not just the latest.
    pub(crate) attempts_by_phase: BTreeMap<String, Vec<AttemptEvidence>>,
    /// File names of every `.log` file in the directory whose header could not be
    /// parsed. Fail-closed evidence — a malformed log's real `task_id` cannot
    /// be trusted, so it is never excluded on the assumption it belongs to some
    /// other task.
    pub(crate) malformed_files: Vec<String>,
    /// File names of the `.log` files that `gal` did not write, such as command output that a
    /// subagent saved beside the attempt logs. They are not evidence, so they are skipped, and
    /// the integrity check lists them because a silent skip would hide a renamed attempt log.
    pub(crate) skipped_files: Vec<String>,
    /// The directory exists but could not be read for a reason other than
    /// "not found" (e.g. permission denied) — a real evidence gap, not the
    /// legitimate "no dispatch ever ran" zero-evidence state. Fail closed
    /// rather than silently treating it as `in-conversation` for every phase.
    pub(crate) directory_unreadable: Option<String>,
}

/// Scan `dir` (the plan-scoped executor-log directory) for `.log` files whose
/// exact `task_id:` header equals `task`. A missing directory (no dispatch attempt
/// has ever run for this plan) is not an error — it yields an empty `ScanOutcome`,
/// which classifies every phase as `in-conversation`. Directory scoping alone is
/// what isolates a same-`task_id` foreign-plan log: this function only ever reads
/// the one directory it is given.
pub(crate) fn scan_plan_log_dir(dir: &Path, task: &str) -> ScanOutcome {
    let mut outcome = ScanOutcome::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return outcome; // no directory yet — legitimate zero-evidence state.
        }
        Err(e) => {
            // The directory exists but couldn't be read (permissions, etc.) — a
            // real evidence gap. Do not fold this into "no dispatch ever ran".
            outcome.directory_unreadable = Some(e.to_string());
            return outcome;
        }
    };
    let mut files: Vec<(PathBuf, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("log"))
        .map(|p| (dir.to_path_buf(), p))
        .collect();
    // Fixed-width, zero-padded filename prefixes (see `dispatch::dispatch::unique_attempt_token`)
    // make lexicographic sort equivalent to chronological order.
    files.sort();
    // Host attempt logs sit beside their manifests under `host-attempts/`. Their names
    // do not sort with routed log names, so phases holding them are ordered by start time.
    let host_dir = dir.join("host-attempts");
    match std::fs::read_dir(&host_dir) {
        Ok(host_entries) => {
            let mut host_files: Vec<(PathBuf, PathBuf)> = host_entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|f| f.to_str())
                        .is_some_and(|name| name.ends_with(".log.md"))
                })
                .map(|p| (host_dir.clone(), p))
                .collect();
            host_files.sort();
            files.extend(host_files);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            outcome.directory_unreadable = Some(e.to_string());
            return outcome;
        }
    }
    for (file_dir, path) in files {
        let file_name = path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("")
            .to_string();
        let scan_root = file_dir
            .canonicalize()
            .unwrap_or_else(|_| file_dir.to_path_buf());
        let rel_name = Path::new(&file_name);
        let Ok(binding) = ValidatedRepoPath::new(
            &scan_root,
            rel_name,
            ValidatedRepoPathMode::RegularFileOrMissing,
        ) else {
            outcome.malformed_files.push(file_name);
            continue;
        };
        if binding.recheck().is_err() {
            outcome.malformed_files.push(file_name);
            continue;
        }
        // A host attempt log sits in a directory that only `gal` writes, so only the `.log`
        // files of the plan directory need the origin test.
        let routed = !file_name.ends_with(".log.md");
        let named_by_gal = attempt_log_origin_name(&file_name);
        let Ok(bytes) = std::fs::read(binding.full_path()) else {
            if routed && !named_by_gal {
                outcome.skipped_files.push(file_name);
            } else {
                outcome.malformed_files.push(file_name);
            }
            continue;
        };
        if routed && !named_by_gal && !attempt_log_origin_marker(&bytes) {
            outcome.skipped_files.push(file_name);
            continue;
        }
        let Ok(content) = String::from_utf8(bytes) else {
            outcome.malformed_files.push(file_name);
            continue;
        };
        match parse_log_header(&content) {
            None => outcome.malformed_files.push(file_name),
            Some(fields) => {
                let is_for_task =
                    fields.task_id == task || file_name.contains(&format!("-{task}-"));
                if is_for_task {
                    let phase = ["implement", "test", "audit", "scaffold"]
                        .into_iter()
                        .find(|p| file_name.contains(&format!("-{p}-")))
                        .unwrap_or(&fields.phase)
                        .to_string();
                    outcome
                        .attempts_by_phase
                        .entry(phase)
                        .or_default()
                        .push(AttemptEvidence {
                            file_name,
                            terminal_state: fields.terminal_state,
                            timestamp_start: fields.timestamp_start,
                            evidence_contract: fields
                                .evidence_contract
                                .unwrap_or_else(|| "v1".into()),
                            evidence_incomplete: fields.evidence_incomplete,
                            headers: fields.headers,
                        });
                }
            }
        }
    }
    for attempts in outcome.attempts_by_phase.values_mut() {
        if attempts
            .iter()
            .any(|a| a.headers.get("executor").map(String::as_str) == Some("host-subagent"))
        {
            // Stable sort keeps the filename order of attempts that start in the same second.
            attempts.sort_by_key(|a| {
                dispatch::host_session::epoch_seconds(&a.timestamp_start).unwrap_or(0)
            });
        }
    }
    outcome
}
