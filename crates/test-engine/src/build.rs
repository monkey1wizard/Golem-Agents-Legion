//! Shared build and parallel listing for `gal test-run`. Each tested code version builds once
//! per platform. The build key names the version, two slot directories hold at most two builds,
//! and file locks and the capacity budget are taken in a fixed order so callers wait for each
//! other and never fail on a conflict.

use crate::cargo_test_commands::{SelectionUnit, UnitKind};
use crate::regression::{
    bounded_slot_dir_in_scope, lock_regression_target, schedule_regression_units,
    BoundedTargetSlot, BoundedTestUnit, RegressionBudget, RegressionTargetLock, TestDemand,
};
use crate::run::{
    run_stage, testrun_capture_process, testrun_git_command, utc_rfc3339, Issue, IssueKind,
    RunMode, StageRecord, UnitResult,
};
use crate::toolchain::{read_toolchain_identity, toolchain_environment};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const SLOT_COUNT: usize = 2;
const SLOT_LOCK_FILE: &str = ".gal-regression.lock";
const BUILD_RECORD_FILE: &str = "gal-build-record.json";
const BUILD_PROFILE: &str = "test";
const MAX_SLOT_RETRIES: usize = 3;
const UNIT_LIMIT: Duration = Duration::from_secs(300);
/// How long the output of a killed process tree may take to close.
const DRAIN_LIMIT: Duration = Duration::from_secs(5);
/// Paths that never reach a compiler. The list is closed. It holds the tracked `.dev` entries that
/// no crate source, build script or test reads. `.dev/project.md` is not on it, because it holds
/// the commands and the documentation settings.
pub const NON_COMPILE_PATHS: [&str; 8] = [
    ".dev/state.md",
    ".dev/plans",
    ".dev/research",
    ".dev/mistake-register.md",
    ".dev/verify",
    ".dev/release.md",
    ".dev/release.zh-Hant.md",
    ".dev/golem-agents-legion-c4-architecture.html",
];
/// Environment variables that change compiler output. The list is closed, plus the
/// `CARGO_PROFILE_` prefix.
const COMPILE_ENV: [&str; 9] = [
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTDOCFLAGS",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_TARGET",
    "CARGO_BUILD_RUSTFLAGS",
    "RUSTUP_TOOLCHAIN",
];
const CASE_HARNESS_FLAGS: [&str; 4] = ["--exact", "--ignored", "--include-ignored", "--nocapture"];

/// Directory that holds slots, operation records and the capacity budget of one engine scope.
pub fn ebuild_scope_root(root: &Path, prompt: Option<&Path>) -> Result<PathBuf, String> {
    match prompt {
        Some(prompt) => {
            let relative =
                pipeline::support::receipt_path::resolve_receipt_path(Some(prompt), None, "")?;
            Ok(root.join(relative.components().collect::<PathBuf>()))
        }
        None => Ok(root.join(".dev").join("pipeline").join("test-runs")),
    }
}

/// The two slot directories, indexed by slot number: slot 0 is base and slot 1 is head.
pub fn ebuild_slot_dirs(scope_dir: &Path, canonical_root: &Path) -> [PathBuf; SLOT_COUNT] {
    let mut dirs = [PathBuf::new(), PathBuf::new()];
    for slot in [BoundedTargetSlot::Base, BoundedTargetSlot::Head] {
        dirs[slot.slot_number()] =
            bounded_slot_dir_in_scope(scope_dir, canonical_root, slot, &std::env::temp_dir());
    }
    dirs
}

/// The seven components of a build key.
pub struct BuildKeyParts {
    pub tree: String,
    pub target_triple: String,
    pub toolchain: String,
    pub profile: String,
    pub env: BTreeMap<String, String>,
    /// The commit that a build script reads as the checked-out one.
    pub commit: String,
    /// True when the build reads uncommitted changes that can reach a compiler.
    pub dirty: bool,
}

pub fn ebuild_key_digest(parts: &BuildKeyParts) -> String {
    let canonical = json!({
        "tree": parts.tree,
        "target_triple": parts.target_triple,
        "toolchain": parts.toolchain,
        "profile": parts.profile,
        "env": parts.env,
        "commit": parts.commit,
        "dirty": parts.dirty,
    });
    format!("{:x}", Sha256::digest(canonical.to_string().as_bytes()))
}

/// What the build key of one tested version is made from. `label` and `commit` are the version
/// label pair of a unit.
pub struct VersionKeyInput<'a> {
    pub label: &'a str,
    pub commit: &'a str,
    pub workspace_head: &'a str,
    /// What the workspace holds beyond its HEAD, as the dirtiness check reports it.
    pub workspace_dirty: bool,
    pub tree: String,
    pub target_triple: &'a str,
    pub toolchain: &'a str,
    pub profile: &'a str,
    pub env: &'a BTreeMap<String, String>,
}

/// Build key of one tested version, shared by the build stage and the unit stage. A working copy
/// build runs in the workspace, so it takes the workspace HEAD even when the tested head differs.
/// It is dirty only when the workspace holds changes outside the non-compile paths.
pub fn ebuild_version_key(input: VersionKeyInput) -> String {
    let working_copy = input.label == "working-copy";
    let commit = if working_copy {
        input.workspace_head
    } else {
        input.commit
    };
    ebuild_key_digest(&BuildKeyParts {
        tree: input.tree,
        target_triple: input.target_triple.to_owned(),
        toolchain: input.toolchain.to_owned(),
        profile: input.profile.to_owned(),
        env: input.env.clone(),
        commit: commit.to_owned(),
        dirty: working_copy && input.workspace_dirty,
    })
}

/// Keeps the compile-affecting variables of `vars`.
pub fn ebuild_key_env(vars: impl Iterator<Item = (String, String)>) -> BTreeMap<String, String> {
    vars.filter(|(name, _)| {
        COMPILE_ENV.contains(&name.as_str()) || name.starts_with("CARGO_PROFILE_")
    })
    .collect()
}

pub enum TreeSource<'a> {
    Commit(&'a str),
    WorkingCopy,
}

pub fn ebuild_git(root: &Path, index: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut command = testrun_git_command(root);
    command.args(args);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = command
        .output()
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            pipeline::support::git_command::trim_stderr(&output)
        ));
    }
    Ok(pipeline::support::git_command::trim_stdout(&output))
}

/// Tree of the tested content with the non-compile inputs removed, built in a temporary index.
pub fn ebuild_compile_tree(root: &Path, source: TreeSource) -> Result<String, String> {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let index = std::env::temp_dir().join(format!("gal-key-index-{}-{nanos}", std::process::id()));
    let result = (|| {
        match source {
            TreeSource::Commit(commit) => {
                ebuild_git(root, Some(&index), &["read-tree", commit])?;
            }
            TreeSource::WorkingCopy => {
                ebuild_git(root, Some(&index), &["read-tree", "HEAD"])?;
                // `git add` fails on an exclude that names an ignored directory as written, so
                // the first character is a pattern.
                ebuild_git(
                    root,
                    Some(&index),
                    &["add", "-A", "--", ".", ":(exclude,glob)[.]dev/pipeline/**"],
                )?;
            }
        }
        for path in NON_COMPILE_PATHS {
            ebuild_git(
                root,
                Some(&index),
                &[
                    "rm",
                    "-r",
                    "-f",
                    "--cached",
                    "-q",
                    "--ignore-unmatch",
                    "--",
                    path,
                ],
            )?;
        }
        ebuild_git(root, Some(&index), &["write-tree"])
    })();
    let _ = std::fs::remove_file(&index);
    result
}

/// Submodules that hold changed or untracked files, which their recorded commit cannot show.
fn ebuild_dirty_submodules(root: &Path) -> Result<Vec<String>, String> {
    let listing = ebuild_git(
        root,
        None,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=none",
            "--",
            ".",
            ":(exclude).dev/pipeline",
        ],
    )?;
    Ok(listing
        .split('\0')
        .filter_map(|entry| {
            // The field count of a changed, a renamed and an unmerged entry, the path included.
            let fields = match entry.split(' ').next() {
                Some("1") => 9,
                Some("2") => 10,
                Some("u") => 11,
                _ => return None,
            };
            let parts: Vec<&str> = entry.splitn(fields, ' ').collect();
            let state = parts.get(2)?.strip_prefix('S')?;
            (state.contains('M') || state.contains('U'))
                .then(|| parts.last().map(|path| (*path).to_owned()))
                .flatten()
        })
        .collect())
}

/// Says how the working copy differs from `head` in what a compiler reads, or why the two cannot
/// be compared. The detail starts with `uncommitted:`. None means that both hold the same.
pub fn ebuild_uncommitted_detail(root: &Path, head: &str) -> Option<String> {
    let compared = ebuild_compile_tree(root, TreeSource::WorkingCopy).and_then(|working| {
        let committed = ebuild_compile_tree(root, TreeSource::Commit(head))?;
        Ok((working, committed, ebuild_dirty_submodules(root)?))
    });
    let (working, committed, submodules) = match compared {
        Ok(compared) => compared,
        Err(error) => {
            return Some(format!(
                "uncommitted: cannot compare the compile tree of the working copy with the one \
                 of head {head}: {error}"
            ))
        }
    };
    if working == committed && submodules.is_empty() {
        return None;
    }
    let relation = if working == committed {
        "equals"
    } else {
        "differs from"
    };
    let mut detail = format!(
        "uncommitted: the compile tree {working} of the working copy {relation} the compile tree \
         {committed} of head {head}"
    );
    if !submodules.is_empty() {
        detail.push_str(&format!(
            ", and these submodules hold uncommitted files: {}",
            submodules.join(", ")
        ));
    }
    Some(detail)
}

/// True when the worktree differs from HEAD outside the non-compile paths and the engine's own run
/// output. A status that cannot be read counts as dirty.
pub fn ebuild_workspace_is_dirty(root: &Path) -> bool {
    let excludes: Vec<String> = std::iter::once(".dev/pipeline")
        .chain(NON_COMPILE_PATHS)
        .map(|path| format!(":(exclude){path}"))
        .collect();
    let mut args = vec!["status", "--porcelain", "--untracked-files=all", "--", "."];
    args.extend(excludes.iter().map(String::as_str));
    ebuild_git(root, None, &args).map_or(true, |text| !text.is_empty())
}

/// True when the worktree matches HEAD, leaving out the engine's own run output.
pub fn ebuild_worktree_is_clean(root: &Path) -> bool {
    ebuild_git(
        root,
        None,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
            ".",
            ":(exclude).dev/pipeline",
        ],
    )
    .is_ok_and(|text| text.is_empty())
}

fn ebuild_sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn ebuild_mtime_nanos(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos() as u64)
}

enum SlotState {
    Valid(Value),
    Damaged,
    Other,
}

pub fn ebuild_read_record(slot_dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(slot_dir.join(BUILD_RECORD_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// A binary matches when size and mtime are equal, or else when the full SHA-256 is equal.
fn ebuild_binary_matches(entry: &Value) -> bool {
    let Some(path) = entry["path"].as_str().map(Path::new) else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if entry["size"].as_u64() == Some(meta.len())
        && entry["mtime_nanos"].as_u64() == Some(ebuild_mtime_nanos(path))
    {
        return true;
    }
    entry["sha256"].as_str() == ebuild_sha256_file(path).ok().as_deref()
}

/// True when every package entry carries the build script field. The field is null for a package
/// without a build script message, so only a record that never stored the messages lacks it.
fn ebuild_record_has_script_inputs(record: &Value) -> bool {
    record["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .all(|entry| entry.get("build_script_inputs").is_some())
}

fn ebuild_slot_state(slot_dir: &Path, key: &str) -> SlotState {
    let Some(record) = ebuild_read_record(slot_dir) else {
        return SlotState::Other;
    };
    if record["build_key"].as_str() != Some(key) {
        return SlotState::Other;
    }
    // A record written without the build script messages cannot classify build script inputs.
    // Treating it as damaged makes its slot the first one to be built again.
    if !ebuild_record_has_script_inputs(&record) {
        return SlotState::Damaged;
    }
    let binaries = record["binaries"].as_array().cloned().unwrap_or_default();
    // A record without the target sources cannot tell whether a target with no case is gated
    // by platform, so it is built again too.
    if binaries.iter().any(|entry| entry.get("src_path").is_none()) {
        return SlotState::Damaged;
    }
    if binaries.iter().all(ebuild_binary_matches) {
        SlotState::Valid(record)
    } else {
        SlotState::Damaged
    }
}

/// Removes the record of a slot and every listed binary that no longer matches it, so the next
/// build writes them again.
fn ebuild_discard_slot(slot_dir: &Path) {
    if let Some(record) = ebuild_read_record(slot_dir) {
        for entry in record["binaries"].as_array().into_iter().flatten() {
            if !ebuild_binary_matches(entry) {
                if let Some(path) = entry["path"].as_str() {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
    let _ = std::fs::remove_file(slot_dir.join(BUILD_RECORD_FILE));
}

fn ebuild_open_lock(slot_dir: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(slot_dir).map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(slot_dir.join(SLOT_LOCK_FILE))
        .map_err(|e| format!("open slot lock {}: {e}", slot_dir.display()))
}

/// Lock on one slot. Dropping it releases the lock.
pub struct SlotHold {
    slot: usize,
    _shared: Option<std::fs::File>,
    _exclusive: Option<RegressionTargetLock>,
}

fn ebuild_lock_shared(
    slot_dir: &Path,
    slot: usize,
    wait: &AtomicU64,
    trace: &dyn Fn(&str),
) -> Result<SlotHold, String> {
    let file = ebuild_open_lock(slot_dir)?;
    if fs2::FileExt::try_lock_shared(&file).is_err() {
        let started = Instant::now();
        fs2::FileExt::lock_shared(&file).map_err(|e| e.to_string())?;
        wait.fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
    }
    trace(&format!("slot:{slot}:shared"));
    Ok(SlotHold {
        slot,
        _shared: Some(file),
        _exclusive: None,
    })
}

fn ebuild_lock_exclusive(
    slot_dir: &Path,
    slot: usize,
    wait: &AtomicU64,
    trace: &dyn Fn(&str),
) -> Result<SlotHold, String> {
    let started = Instant::now();
    let lock = lock_regression_target(slot_dir)?;
    wait.fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
    trace(&format!("slot:{slot}:exclusive"));
    Ok(SlotHold {
        slot,
        _shared: None,
        _exclusive: Some(lock),
    })
}

/// True when no other process holds the slot, so it can be replaced without waiting.
fn ebuild_probe_free(slot_dir: &Path) -> bool {
    let Ok(file) = ebuild_open_lock(slot_dir) else {
        return false;
    };
    let free = fs2::FileExt::try_lock_exclusive(&file).is_ok();
    if free {
        let _ = fs2::FileExt::unlock(&file);
    }
    free
}

pub enum BuildFailure {
    ToolchainChanged,
    Other(String),
}

pub enum AcquireFailure {
    Contention(String),
    Build(BuildFailure),
}

/// Slots that hold the needed builds, locked shared, with the records read under the lock.
pub struct Acquired {
    pub holds: Vec<SlotHold>,
    pub slots: Vec<usize>,
    pub records: Vec<Value>,
    pub built: Vec<bool>,
}

/// Finds or builds every needed key. Locks come first in slot-number order, the capacity budget
/// only after every slot lock of the pass is held, and a build starts only after the budget.
pub fn ebuild_acquire_slots(
    slot_dirs: &[PathBuf; SLOT_COUNT],
    keys: &[String],
    capacity: &crate::capacity::CapacityScope,
    wait: &AtomicU64,
    trace: &dyn Fn(&str),
    mut build: impl FnMut(usize, &Path, &RegressionBudget) -> Result<(), BuildFailure>,
) -> Result<Acquired, AcquireFailure> {
    let other = |error: String| AcquireFailure::Build(BuildFailure::Other(error));
    let mut built = vec![false; keys.len()];
    let mut completed_builds = 0usize;
    loop {
        let mut holds = Vec::new();
        for (slot, dir) in slot_dirs.iter().enumerate() {
            holds.push(ebuild_lock_shared(dir, slot, wait, trace).map_err(other)?);
        }
        let find = |dirs: &[PathBuf; SLOT_COUNT]| -> Vec<Option<(usize, Value)>> {
            keys.iter()
                .map(|key| {
                    dirs.iter().enumerate().find_map(|(slot, dir)| {
                        match ebuild_slot_state(dir, key) {
                            SlotState::Valid(record) => Some((slot, record)),
                            _ => None,
                        }
                    })
                })
                .collect()
        };
        let found = find(slot_dirs);
        if found.iter().all(Option::is_some) {
            let found: Vec<(usize, Value)> = found.into_iter().flatten().collect();
            let needed: BTreeSet<usize> = found.iter().map(|(slot, _)| *slot).collect();
            holds.retain(|hold| needed.contains(&hold.slot));
            return Ok(Acquired {
                holds,
                slots: found.iter().map(|(slot, _)| *slot).collect(),
                records: found.into_iter().map(|(_, record)| record).collect(),
                built,
            });
        }
        if completed_builds > MAX_SLOT_RETRIES {
            return Err(AcquireFailure::Contention(format!(
                "slot-contention: no slot kept the needed build after {MAX_SLOT_RETRIES} retries"
            )));
        }
        drop(holds);
        let kept: BTreeSet<usize> = found.iter().flatten().map(|(slot, _)| *slot).collect();
        let missing: Vec<usize> = (0..keys.len()).filter(|&i| found[i].is_none()).collect();
        let mut candidates: Vec<usize> = (0..SLOT_COUNT).filter(|s| !kept.contains(s)).collect();
        let mut replace: BTreeMap<usize, usize> = BTreeMap::new();
        for &index in &missing {
            candidates.sort_by_key(|&slot| {
                let damaged = matches!(
                    ebuild_slot_state(&slot_dirs[slot], &keys[index]),
                    SlotState::Damaged
                );
                (!damaged, slot)
            });
            let pick = candidates
                .iter()
                .position(|&slot| ebuild_probe_free(&slot_dirs[slot]))
                .unwrap_or(0);
            if candidates.is_empty() {
                return Err(other("no slot can hold the needed build".to_owned()));
            }
            replace.insert(index, candidates.remove(pick));
        }
        let replace_slots: BTreeSet<usize> = replace.values().copied().collect();
        let mut holds = Vec::new();
        for (slot, dir) in slot_dirs.iter().enumerate() {
            let hold = if replace_slots.contains(&slot) {
                ebuild_lock_exclusive(dir, slot, wait, trace)
            } else {
                ebuild_lock_shared(dir, slot, wait, trace)
            };
            holds.push(hold.map_err(other)?);
        }
        let reverified = find(slot_dirs);
        let still_missing: Vec<usize> = missing
            .iter()
            .copied()
            .filter(|&index| reverified[index].is_none())
            .collect();
        if !still_missing.is_empty() {
            let budget = RegressionBudget::engine_budget_acquire(capacity, wait).map_err(other)?;
            trace("budget");
            for index in still_missing {
                let slot_dir = &slot_dirs[replace[&index]];
                ebuild_discard_slot(slot_dir);
                build(index, slot_dir, &budget).map_err(AcquireFailure::Build)?;
                built[index] = true;
            }
            drop(budget);
        }
        drop(holds);
        completed_builds += 1;
    }
}

fn ebuild_truncate(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{kept}...")
}

fn ebuild_tool_environment(root: &Path) -> Vec<(OsString, OsString)> {
    let mut environment = Vec::new();
    for (key, value) in toolchain_environment(root) {
        if std::env::var_os(key).is_none() {
            environment.push((OsString::from(*key), value.clone().into_os_string()));
        }
    }
    environment
}

/// The rerun-if-changed lines of one build script output.
fn ebuild_declared_inputs(output: &str) -> String {
    output
        .lines()
        .filter(|line| {
            line.starts_with("cargo:rerun-if-changed=")
                || line.starts_with("cargo::rerun-if-changed=")
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

/// Builds the cargo command of one workspace build pass into `slot_dir`.
///
/// The primary pass is `cargo test --no-run`. The fallback pass is a keep-going `cargo build`
/// of the test targets. Neither pass sets a job count, so cargo chooses it.
fn ebuild_cargo_command(source_dir: &Path, slot_dir: &Path, primary: bool) -> Command {
    let mut command = Command::new("cargo");
    command.current_dir(source_dir);
    if primary {
        command.args([
            "test",
            "--workspace",
            "--no-run",
            "--no-fail-fast",
            "--message-format=json",
        ]);
    } else {
        command.args([
            "build",
            "--workspace",
            "--tests",
            "--keep-going",
            "--message-format=json",
        ]);
    }
    command
        .arg("--target-dir")
        .arg(slot_dir)
        .env_remove("CARGO_TARGET_DIR");
    for (name, value) in ebuild_tool_environment(source_dir) {
        command.env(name, value);
    }
    command
}

/// Runs the one workspace `--no-run` build into `slot_dir` and writes the build record.
fn ebuild_build_workspace(
    source_dir: &Path,
    slot_dir: &Path,
    key: &str,
    toolchain_before: &str,
) -> Result<(), BuildFailure> {
    let other = |text: String| BuildFailure::Other(text);
    let run_cargo = |primary: bool| -> Result<std::process::Output, BuildFailure> {
        let mut command = ebuild_cargo_command(source_dir, slot_dir, primary);
        let output = command.output();
        let line = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|word| word.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        testrun_capture_process("build", &line, &output);
        output.map_err(|error| other(format!("cannot run cargo: {error}")))
    };
    let mut output = run_cargo(true)?;
    if !output.status.success() {
        // `cargo test` stops scheduling at the first compile error. One keep-going pass builds
        // the packages that do not depend on the failed one.
        let rest = run_cargo(false)?;
        output.stdout.extend_from_slice(&rest.stdout);
        output.stderr.extend_from_slice(&rest.stderr);
    }
    let after = read_toolchain_identity(source_dir).map_err(&other)?;
    if after.digest != toolchain_before {
        return Err(BuildFailure::ToolchainChanged);
    }
    let metadata = Command::new("cargo")
        .current_dir(source_dir)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output();
    testrun_capture_process(
        "metadata",
        "cargo metadata --no-deps --format-version 1",
        &metadata,
    );
    let metadata =
        metadata.map_err(|error| other(format!("cannot run cargo metadata: {error}")))?;
    let metadata: Value = serde_json::from_slice(&metadata.stdout).unwrap_or(Value::Null);
    let mut packages: BTreeMap<String, (String, String)> = BTreeMap::new();
    for package in metadata["packages"].as_array().into_iter().flatten() {
        let (Some(id), Some(name), Some(manifest)) = (
            package["id"].as_str(),
            package["name"].as_str(),
            package["manifest_path"].as_str(),
        ) else {
            continue;
        };
        let directory = Path::new(manifest)
            .parent()
            .map_or_else(String::new, |p| p.display().to_string());
        packages.insert(id.to_owned(), (name.to_owned(), directory));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut binaries = Vec::new();
    let mut failed_details: BTreeMap<String, String> = BTreeMap::new();
    let mut with_artifact: BTreeSet<String> = BTreeSet::new();
    // Artifacts without an executable and executed build scripts, which locate the dep-info and
    // the build script output that an evidence identity reads.
    let mut artifacts: Vec<Value> = Vec::new();
    let mut build_scripts: Vec<Value> = Vec::new();
    // Declared inputs of each executed build script, one entry per message.
    let mut script_inputs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in stdout.lines() {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let id = message["package_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        match message["reason"].as_str() {
            Some("build-script-executed") => {
                build_scripts.push(json!({
                    "package_id": id,
                    "out_dir": message["out_dir"],
                }));
                // An unreadable declaration file leaves the package without inputs, which the
                // selection reports as a scope gap.
                if let Ok(output) = crate::cargo_test_commands::read_build_script_output(&message) {
                    script_inputs
                        .entry(id)
                        .or_default()
                        .push(ebuild_declared_inputs(&output));
                }
            }
            Some("compiler-message") if message["message"]["level"] == "error" => {
                let text = message["message"]["rendered"]
                    .as_str()
                    .or_else(|| message["message"]["message"].as_str())
                    .unwrap_or("compile error");
                failed_details
                    .entry(id)
                    .or_insert_with(|| ebuild_truncate(text, 600));
            }
            Some("compiler-artifact") => {
                with_artifact.insert(id.clone());
                let Some(executable) = message["executable"].as_str() else {
                    artifacts.push(json!({
                        "package_id": id,
                        "filenames": message["filenames"],
                    }));
                    continue;
                };
                if binaries
                    .iter()
                    .any(|known: &Value| known["path"].as_str() == Some(executable))
                {
                    continue;
                }
                let kind = message["target"]["kind"][0].as_str().unwrap_or_default();
                let kind = match kind {
                    "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro" => "lib",
                    other => other,
                };
                let path = Path::new(executable);
                binaries.push(json!({
                    "package_id": id,
                    "target": message["target"]["name"],
                    "src_path": message["target"]["src_path"],
                    "kind": kind,
                    "test": message["profile"]["test"] == true,
                    "path": executable,
                    "size": std::fs::metadata(path).map_or(0, |meta| meta.len()),
                    "mtime_nanos": ebuild_mtime_nanos(path),
                    "sha256": ebuild_sha256_file(path).map_err(&other)?,
                    "filenames": message["filenames"],
                }));
            }
            _ => {}
        }
    }
    let build_ok = output.status.success();
    let mut package_records = Vec::new();
    for (id, (name, directory)) in &packages {
        let (status, detail) = if let Some(detail) = failed_details.get(id) {
            ("failed", detail.clone())
        } else if !with_artifact.contains(id) && !build_ok {
            (
                "blocked",
                "not built because the workspace build failed".to_owned(),
            )
        } else {
            ("ok", String::new())
        };
        package_records.push(json!({
            "package_id": id, "name": name, "manifest_dir": directory,
            "status": status, "detail": detail,
            "build_script_inputs": script_inputs.get(id),
        }));
    }
    for binary in &mut binaries {
        let package_id = binary["package_id"].as_str().unwrap_or_default().to_owned();
        binary["package"] = json!(packages.get(&package_id).map(|entry| entry.0.clone()));
    }
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let record = json!({
        "schema_version": 1,
        "build_key": key,
        "build_id": format!("build-{nanos}-{}", std::process::id()),
        "source_dir": source_dir.display().to_string(),
        "complete": build_ok,
        "detail": if build_ok || !packages.is_empty() { String::new() }
            else { ebuild_truncate(&String::from_utf8_lossy(&output.stderr), 600) },
        "packages": package_records,
        "binaries": binaries,
        "artifacts": artifacts,
        "build_scripts": build_scripts,
        "target_dir": slot_dir.display().to_string(),
    });
    std::fs::create_dir_all(slot_dir).map_err(|e| other(e.to_string()))?;
    std::fs::write(
        slot_dir.join(BUILD_RECORD_FILE),
        serde_json::to_string_pretty(&record).map_err(|e| other(e.to_string()))?,
    )
    .map_err(|e| other(e.to_string()))
}

/// A unit without a target selector, such as a declared baseline, takes the selectors its own
/// command names. A command that names none selects every libtest target of the package.
pub fn ebuild_expand_selection(unit: &SelectionUnit) -> Vec<SelectionUnit> {
    if !unit.selector.trim().is_empty() {
        return vec![unit.clone()];
    }
    let Ok(parsed) =
        crate::cargo_test_commands::parse_acceptance(std::slice::from_ref(&unit.command))
    else {
        return vec![unit.clone()];
    };
    let (declared, _) = crate::cargo_test_commands::declared_units(&parsed);
    let named: Vec<SelectionUnit> = declared
        .into_iter()
        .filter(|declared| !declared.selector.trim().is_empty())
        .collect();
    let count = named.len();
    if count == 0 {
        return vec![unit.clone()];
    }
    named
        .into_iter()
        .enumerate()
        .map(|(index, mut part)| {
            part.id = if count == 1 {
                unit.id.clone()
            } else {
                format!("{}-{index}", unit.id)
            };
            part.kind = unit.kind;
            part.bound_commit = unit.bound_commit.clone();
            part.reason = unit.reason.clone();
            part
        })
        .collect()
}

/// Libtest binaries selected by a Cargo target selector such as `--lib` or `--test name`.
/// `None` means the selector names a target this engine does not run.
fn ebuild_selector_targets(selector: &str) -> Option<Vec<(String, Option<String>)>> {
    if selector.trim().is_empty() {
        return Some(vec![
            ("lib".to_owned(), None),
            ("bin".to_owned(), None),
            ("test".to_owned(), None),
        ]);
    }
    let mut targets = Vec::new();
    let mut parts = selector.split_whitespace();
    while let Some(part) = parts.next() {
        match part {
            "--lib" => targets.push(("lib".to_owned(), None)),
            "--bins" => targets.push(("bin".to_owned(), None)),
            "--tests" => targets.push(("test".to_owned(), None)),
            "--bin" | "--test" => {
                let name = parts.next()?;
                targets.push((
                    part.trim_start_matches("--").to_owned(),
                    Some(name.to_owned()),
                ));
            }
            _ => return None,
        }
    }
    (!targets.is_empty()).then_some(targets)
}

pub fn ebuild_binaries_for<'a>(record: &'a Value, package: &str, selector: &str) -> Vec<&'a Value> {
    let Some(targets) = ebuild_selector_targets(selector) else {
        return Vec::new();
    };
    record["binaries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|binary| binary["test"] == true && binary["package"].as_str() == Some(package))
        .filter(|binary| {
            targets.iter().any(|(kind, name)| {
                binary["kind"].as_str() == Some(kind)
                    && name
                        .as_deref()
                        .is_none_or(|name| binary["target"].as_str() == Some(name))
            })
        })
        .collect()
}

pub struct ProcessResult {
    pub code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs one process with both streams captured and a hard time limit.
pub fn ebuild_run_process(
    program: &Path,
    args: &[String],
    cwd: &Path,
    environment: &[(OsString, OsString)],
    limit: Duration,
) -> ProcessResult {
    let run = ebuild_run_contained(program, args, cwd, environment, limit);
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    ProcessResult {
        code: run.code,
        timed_out: run.timed_out,
        stdout: text(&run.stdout),
        stderr: match run.spawn_error {
            Some(error) => format!("cannot start {}: {error}", program.display()),
            None => text(&run.stderr),
        },
    }
}

/// The outcome of one contained process, with the raw bytes of both streams.
pub struct ContainedRun {
    /// Why the process never started.
    pub spawn_error: Option<String>,
    pub code: Option<i32>,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// The run behind `ebuild_run_process`, without the text conversion. A process that passes
/// `limit` is killed together with all of its descendants, and the call returns even when one of
/// them escaped the containment and still holds an output pipe.
pub fn ebuild_run_contained(
    program: &Path,
    args: &[String],
    cwd: &Path,
    environment: &[(OsString, OsString)],
    limit: Duration,
) -> ContainedRun {
    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .args(args)
        .envs(environment.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, tree) = match ebuild_tree::ebuild_tree_spawn(&mut command) {
        Ok(spawned) => spawned,
        Err(error) => {
            return ContainedRun {
                spawn_error: Some(error.to_string()),
                code: None,
                timed_out: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    };
    let drain = |stream: Option<Box<dyn std::io::Read + Send>>| {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = std::io::Read::read_to_end(&mut stream, &mut bytes);
            }
            let _ = sender.send(bytes);
        });
        receiver
    };
    let out = drain(child.stdout.take().map(|s| Box::new(s) as _));
    let err = drain(child.stderr.take().map(|s| Box::new(s) as _));
    let (code, timed_out) = match wait_timeout::ChildExt::wait_timeout(&mut child, limit) {
        Ok(Some(status)) => (status.code(), false),
        Ok(None) => {
            ebuild_tree::ebuild_tree_kill(&tree, &child);
            let _ = child.kill();
            let _ = child.wait();
            (None, true)
        }
        Err(_) => (None, false),
    };
    let drain_deadline = timed_out.then(|| Instant::now() + DRAIN_LIMIT);
    let collect = |receiver: std::sync::mpsc::Receiver<Vec<u8>>| match drain_deadline {
        Some(deadline) => receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_default(),
        None => receiver.recv().unwrap_or_default(),
    };
    ContainedRun {
        spawn_error: None,
        code,
        timed_out,
        stdout: collect(out),
        stderr: collect(err),
    }
}

/// Containment of one process in its own process group, which its descendants inherit.
#[cfg(unix)]
mod ebuild_tree {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    pub use ebuild_group_kill as ebuild_tree_kill;
    pub use ebuild_group_spawn as ebuild_tree_spawn;

    pub struct EbuildTree;

    pub fn ebuild_group_spawn(command: &mut Command) -> std::io::Result<(Child, EbuildTree)> {
        command
            .process_group(0)
            .spawn()
            .map(|child| (child, EbuildTree))
    }

    /// Call before the child is reaped, while its group id cannot be reused.
    pub fn ebuild_group_kill(_tree: &EbuildTree, child: &Child) {
        // SAFETY: `kill` takes plain integers. The negative id names the child's group.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
    }
}

/// Containment of one process in a Job Object, which its descendants inherit. The job has no
/// kill-on-close limit, so closing it after a normal exit leaves descendants running.
#[cfg(windows)]
mod ebuild_tree {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
    };

    pub use ebuild_job_kill as ebuild_tree_kill;
    pub use ebuild_job_spawn as ebuild_tree_spawn;

    pub struct EbuildTree(HANDLE);

    impl Drop for EbuildTree {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this value and closed only here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Starts the process suspended and resumes it only inside the job, so it cannot create a
    /// descendant outside the job. A containment failure kills the process.
    pub fn ebuild_job_spawn(command: &mut Command) -> std::io::Result<(Child, EbuildTree)> {
        // SAFETY: both arguments may be null for an unnamed job with default security.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let tree = EbuildTree(job);
        let mut child = command.creation_flags(CREATE_SUSPENDED).spawn()?;
        // SAFETY: both handles are open for the duration of the call.
        let assigned = unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) };
        let resumed = if assigned == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            ebuild_tree_resume(child.id())
        };
        if let Err(error) = resumed {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, tree))
    }

    /// Resumes the only thread of a process that was started suspended.
    fn ebuild_tree_resume(pid: u32) -> std::io::Result<()> {
        // SAFETY: the snapshot and thread handles are checked before use and closed here.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut found = None;
            let mut has_entry = Thread32First(snapshot, &mut entry) != 0;
            while has_entry {
                if entry.th32OwnerProcessID == pid {
                    found = Some(entry.th32ThreadID);
                    break;
                }
                has_entry = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            let thread_id = found.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no initial thread found for pid {pid}"),
                )
            })?;
            let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, thread_id);
            if thread.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let result = if ResumeThread(thread) == u32::MAX {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            };
            CloseHandle(thread);
            result
        }
    }

    pub fn ebuild_job_kill(tree: &EbuildTree, _child: &Child) {
        // SAFETY: the job handle is open while `tree` lives.
        unsafe { TerminateJobObject(tree.0, 1) };
    }
}

/// One scheduled job and the interval it ran in.
pub struct JobTrace {
    pub admission_seq: u64,
    pub start: String,
    pub end: String,
    pub elapsed_ms: u64,
}

/// Program, working directory and arguments of one job.
pub type JobSpec = (PathBuf, PathBuf, Vec<String>);

/// Runs `work` for every job through the shared capacity scheduler, so jobs overlap while the
/// budget allows. Results come back in job order, with `None` for a job that did not finish.
pub fn ebuild_schedule_jobs<T: Send>(
    budget: &RegressionBudget,
    jobs: &[JobSpec],
    admission: &AtomicU64,
    work: impl Fn(usize) -> T + Sync,
) -> Vec<Option<(JobTrace, T)>> {
    let units: Vec<(&str, BoundedTestUnit)> = jobs
        .iter()
        .map(|(program, cwd, argv)| {
            (
                "test-engine",
                BoundedTestUnit {
                    binding: Value::Null,
                    program: program.clone(),
                    program_sha256: String::new(),
                    cwd: cwd.clone(),
                    argv: argv.clone(),
                    environment: Vec::new(),
                    case: None,
                    demand: TestDemand::default(),
                    isolated: true,
                },
            )
        })
        .collect();
    let slots: Vec<Mutex<Option<(JobTrace, T)>>> = jobs.iter().map(|_| Mutex::new(None)).collect();
    // The scheduler thread numbers each admission. A number taken inside a worker
    // would follow thread start order instead of admission order.
    let admitted: Vec<AtomicU64> = jobs.iter().map(|_| AtomicU64::new(0)).collect();
    let number = |index: usize| {
        admitted[index].store(admission.fetch_add(1, Ordering::SeqCst), Ordering::SeqCst);
    };
    let _ = schedule_regression_units(budget, &units, number, |index| {
        let admission_seq = admitted[index].load(Ordering::SeqCst);
        // Taken before the clock starts, because a wait for a slot must not count against the
        // job's time limit.
        let _slot = budget.engine_budget_job_slot();
        let started = Instant::now();
        let start = utc_rfc3339(SystemTime::now());
        let value = work(index);
        let trace = JobTrace {
            admission_seq,
            start,
            end: utc_rfc3339(SystemTime::now()),
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
        if let Ok(mut slot) = slots[index].lock() {
            *slot = Some((trace, value));
        }
        Ok(PathBuf::new())
    });
    slots
        .into_iter()
        .map(|slot| slot.into_inner().ok().flatten())
        .collect()
}

fn ebuild_valid_commit(commit: &str) -> bool {
    commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Checkout of `commit` under the scope directory, created once.
fn ebuild_checkout(root: &Path, scope_dir: &Path, commit: &str) -> Result<PathBuf, String> {
    if !ebuild_valid_commit(commit) {
        return Err(format!("invalid commit {commit}"));
    }
    let path = scope_dir.join(format!("checkout-{}", &commit[..12]));
    if !path.exists() {
        std::fs::create_dir_all(scope_dir).map_err(|e| e.to_string())?;
        let path_text = path.display().to_string();
        ebuild_git(
            root,
            None,
            &["worktree", "add", "--detach", &path_text, commit],
        )?;
    }
    Ok(path)
}

struct Version {
    key: String,
    source_dir: PathBuf,
}

/// Label and commit of the version a unit is tested at. Baseline units use their fixed commit.
pub fn ebuild_version_label(
    unit: &SelectionUnit,
    head_commit: &str,
    working_copy: bool,
) -> (String, String) {
    match (unit.kind, unit.bound_commit.as_deref()) {
        (UnitKind::Baseline, Some(commit)) => (commit.to_owned(), commit.to_owned()),
        _ if working_copy => ("working-copy".to_owned(), head_commit.to_owned()),
        _ => (head_commit.to_owned(), head_commit.to_owned()),
    }
}

pub struct EngineRequest<'a> {
    pub root: &'a Path,
    pub scope_dir: &'a Path,
    pub capacity: &'a crate::capacity::CapacityScope,
    pub mode: RunMode,
    pub head: Option<&'a str>,
    pub selection: &'a [SelectionUnit],
    pub heartbeat: Duration,
    /// Builds the head version also when no selected unit needs it, so that its build record can
    /// classify the build script inputs.
    pub build_head: bool,
}

pub struct BuildSummary {
    pub target_triple: String,
    pub toolchain_identity: String,
    pub build_id: Option<String>,
    pub build_key: String,
    pub build_reused: bool,
    pub slot: Option<usize>,
}

#[derive(Default)]
pub struct EngineOutcome {
    pub stages: Vec<StageRecord>,
    pub units: Vec<UnitResult>,
    pub issues: Vec<Issue>,
    pub summary: Option<BuildSummary>,
    /// Record of the head version's build. `None` when the build stage produced no head build.
    pub head_record: Option<Value>,
    /// Build record of every version the build stage resolved, by version label.
    pub version_records: BTreeMap<String, Value>,
}

fn ebuild_issue(
    kind: IssueKind,
    unit: Option<&SelectionUnit>,
    path: Option<String>,
    detail: String,
) -> Issue {
    Issue {
        kind,
        unit_id: unit.map(|unit| unit.id.clone()),
        path,
        symbol: None,
        detail: Some(detail),
    }
}

/// Environment of one libtest process: the toolchain variables and its package.
fn ebuild_unit_environment(
    tool_environment: &[(OsString, OsString)],
    package_dir: &Path,
    package: &str,
) -> Vec<(OsString, OsString)> {
    let mut environment = tool_environment.to_vec();
    environment.push((
        "CARGO_MANIFEST_DIR".into(),
        package_dir.as_os_str().to_owned(),
    ));
    environment.push(("CARGO_PKG_NAME".into(), package.into()));
    environment
}

/// Libtest arguments of one selected unit: its filter and a closed set of harness flags, on a
/// single test thread. Command text from a record is never used.
fn ebuild_case_args(unit: &SelectionUnit) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(filter) = &unit.filter {
        args.push(filter.clone());
    }
    for flag in &unit.harness {
        if CASE_HARNESS_FLAGS.contains(&flag.as_str()) && !args.contains(flag) {
            args.push(flag.clone());
        }
    }
    args.push("--test-threads=1".to_owned());
    args
}

/// Working directory of a binary's package inside the version's own checkout.
fn ebuild_package_dir(record: &Value, source_dir: &Path, package: &str) -> PathBuf {
    let manifest_dir = record["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["name"].as_str() == Some(package))
        .and_then(|entry| entry["manifest_dir"].as_str())
        .map(PathBuf::from)
        .unwrap_or_default();
    let built_from = record["source_dir"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_default();
    match manifest_dir.strip_prefix(&built_from) {
        Ok(relative) if source_dir.join(relative).is_dir() => source_dir.join(relative),
        _ => manifest_dir,
    }
}

type StageJobs = Result<Vec<Option<(JobTrace, ProcessResult)>>, String>;

/// One build-failed issue for each part of a head build `record` that did not build and that no
/// unit of `selection` reports. A test unit reports the failure of its own package when it runs. A
/// failed workspace build without a failed package, as after a failed build script, gives one
/// issue.
pub fn ebuild_unreported_failures(record: &Value, selection: &[SelectionUnit]) -> Vec<Issue> {
    let failed: Vec<&Value> = record["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["status"] != "ok")
        .collect();
    if failed.is_empty() && record["complete"] != true {
        let detail = format!(
            "the head build failed: {}",
            record["detail"]
                .as_str()
                .filter(|detail| !detail.is_empty())
                .unwrap_or("cargo reported no failed package")
        );
        return vec![ebuild_issue(IssueKind::BuildFailed, None, None, detail)];
    }
    failed
        .into_iter()
        .filter(|entry| {
            !selection.iter().any(|unit| {
                unit.kind == UnitKind::Test && unit.package.as_deref() == entry["name"].as_str()
            })
        })
        .map(|entry| {
            ebuild_issue(
                IssueKind::BuildFailed,
                None,
                entry["manifest_dir"].as_str().map(str::to_owned),
                format!(
                    "package {} did not build: {}",
                    entry["name"].as_str().unwrap_or_default(),
                    entry["detail"].as_str().unwrap_or_default()
                ),
            )
        })
        .collect()
}

/// Builds each tested version once, lists the selected binaries in parallel and runs the
/// selected units. Without such a unit it builds only when the request asks for the head build.
/// Every problem becomes an issue and the run goes on.
pub fn ebuild_run_engine(request: &EngineRequest, emit: &(dyn Fn(&str) + Sync)) -> EngineOutcome {
    let selected: Vec<SelectionUnit> = request
        .selection
        .iter()
        .filter(|unit| matches!(unit.kind, UnitKind::Test | UnitKind::Baseline))
        .flat_map(ebuild_expand_selection)
        .collect();
    let wanted: Vec<&SelectionUnit> = selected.iter().collect();
    let mut outcome = EngineOutcome::default();
    if wanted.is_empty() && !request.build_head {
        return outcome;
    }
    let fail_all = |outcome: &mut EngineOutcome, detail: &str| {
        if wanted.is_empty() {
            outcome.issues.push(ebuild_issue(
                IssueKind::BuildFailed,
                None,
                None,
                detail.to_owned(),
            ));
        }
        for unit in &wanted {
            outcome.issues.push(ebuild_issue(
                IssueKind::BuildFailed,
                Some(unit),
                None,
                detail.to_owned(),
            ));
        }
    };
    let root = request.root;
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let before = match read_toolchain_identity(root) {
        Ok(identity) => identity,
        Err(error) => {
            fail_all(
                &mut outcome,
                &format!("toolchain identity unreadable: {error}"),
            );
            return outcome;
        }
    };
    let root_head = ebuild_git(root, None, &["rev-parse", "HEAD"]).unwrap_or_default();
    let head_commit = request
        .head
        .map(str::to_owned)
        .unwrap_or_else(|| root_head.clone());
    let working_copy = request.mode != RunMode::Task && !ebuild_worktree_is_clean(root);
    let env = ebuild_key_env(std::env::vars());
    let workspace_dirty = ebuild_workspace_is_dirty(root);
    let mut versions: Vec<Version> = Vec::new();
    let mut version_of: BTreeMap<String, usize> = BTreeMap::new();
    let head_label = if working_copy {
        "working-copy"
    } else {
        head_commit.as_str()
    };
    let head_version = request
        .build_head
        .then(|| (head_label.to_owned(), head_commit.clone()));
    for (label, commit) in wanted
        .iter()
        .map(|unit| ebuild_version_label(unit, &head_commit, working_copy))
        .chain(head_version)
    {
        if version_of.contains_key(&label) {
            continue;
        }
        let source = if label == "working-copy" {
            TreeSource::WorkingCopy
        } else {
            TreeSource::Commit(&commit)
        };
        let tree = match ebuild_compile_tree(root, source) {
            Ok(tree) => tree,
            Err(error) => {
                fail_all(
                    &mut outcome,
                    &format!("cannot compute the build key: {error}"),
                );
                return outcome;
            }
        };
        let key = ebuild_version_key(VersionKeyInput {
            label: &label,
            commit: &commit,
            workspace_head: &root_head,
            workspace_dirty,
            tree,
            target_triple: &before.host,
            toolchain: &before.digest,
            profile: BUILD_PROFILE,
            env: &env,
        });
        let source_dir = if label == "working-copy" || (commit == root_head && !working_copy) {
            root.to_path_buf()
        } else {
            match ebuild_checkout(root, request.scope_dir, &commit) {
                Ok(path) => path,
                Err(error) => {
                    fail_all(&mut outcome, &format!("cannot check out {commit}: {error}"));
                    return outcome;
                }
            }
        };
        version_of.insert(label, versions.len());
        versions.push(Version { key, source_dir });
    }
    let slot_dirs = ebuild_slot_dirs(request.scope_dir, &canonical_root);
    let keys: Vec<String> = versions.iter().map(|version| version.key.clone()).collect();
    let head_index = version_of.get(head_label).copied().unwrap_or(0);
    let mut summary = BuildSummary {
        target_triple: before.host.clone(),
        toolchain_identity: before.digest.clone(),
        build_id: None,
        build_key: keys.get(head_index).cloned().unwrap_or_default(),
        build_reused: false,
        slot: None,
    };
    let (build_stage, acquired) = run_stage("build", request.heartbeat, emit, |wait| {
        ebuild_acquire_slots(
            &slot_dirs,
            &keys,
            request.capacity,
            wait,
            &|_| {},
            |index, slot_dir, _budget| {
                ebuild_build_workspace(
                    &versions[index].source_dir,
                    slot_dir,
                    &versions[index].key,
                    &before.digest,
                )
            },
        )
    });
    outcome.stages.push(build_stage);
    let acquired = match acquired {
        Ok(acquired) => acquired,
        Err(failure) => {
            let detail = match failure {
                AcquireFailure::Contention(text) => text,
                AcquireFailure::Build(BuildFailure::ToolchainChanged) => {
                    "toolchain changed during build".to_owned()
                }
                AcquireFailure::Build(BuildFailure::Other(text)) => text,
            };
            fail_all(&mut outcome, &detail);
            outcome.summary = Some(summary);
            return outcome;
        }
    };
    let _slot_holds = acquired.holds;
    summary.build_id = acquired.records[head_index]["build_id"]
        .as_str()
        .map(str::to_owned);
    summary.build_reused = !acquired.built.iter().any(|built| *built);
    summary.slot = acquired.slots.get(head_index).copied();
    if version_of.contains_key(head_label) {
        outcome.head_record = acquired.records.get(head_index).cloned();
    }
    for (label, index) in &version_of {
        if let Some(record) = acquired.records.get(*index) {
            outcome
                .version_records
                .insert(label.clone(), record.clone());
        }
    }
    if wanted.is_empty() {
        outcome.summary = Some(summary);
        return outcome;
    }
    let build_id_of = |version: usize| {
        acquired.records[version]["build_id"]
            .as_str()
            .map(str::to_owned)
    };
    let mut tool_environment = ebuild_tool_environment(root);
    tool_environment.push((
        crate::capacity::CAPACITY_DIR_ENV.into(),
        request
            .scope_dir
            .join(crate::units::NESTED_CAPACITY_DIR)
            .into_os_string(),
    ));
    // Resolve each selected unit to its binaries, or to a classified issue.
    let mut runnable: Vec<(&SelectionUnit, usize, Vec<Value>)> = Vec::new();
    for unit in &wanted {
        let (label, _) = ebuild_version_label(unit, &head_commit, working_copy);
        let version = version_of[&label];
        let record = &acquired.records[version];
        let package = unit.package.as_deref().unwrap_or_default();
        let package_record = record["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["name"].as_str() == Some(package));
        if ebuild_selector_targets(&unit.selector).is_none() {
            outcome.issues.push(ebuild_issue(
                IssueKind::UnsupportedHarness,
                Some(unit),
                None,
                format!(
                    "target selector `{}` is not a libtest target",
                    unit.selector
                ),
            ));
            continue;
        }
        if let Some(entry) = package_record.filter(|entry| entry["status"] != "ok") {
            outcome.issues.push(ebuild_issue(
                IssueKind::BuildFailed,
                Some(unit),
                entry["manifest_dir"].as_str().map(str::to_owned),
                format!(
                    "package {package} did not build: {}",
                    entry["detail"].as_str().unwrap_or_default()
                ),
            ));
            continue;
        }
        let binaries: Vec<Value> = ebuild_binaries_for(record, package, &unit.selector)
            .into_iter()
            .cloned()
            .collect();
        if binaries.is_empty() {
            let (kind, detail) = if package_record.is_none() && record["complete"] != true {
                (
                    IssueKind::BuildFailed,
                    format!(
                        "no build output for package {package}: {}",
                        record["detail"]
                            .as_str()
                            .unwrap_or("workspace build failed")
                    ),
                )
            } else {
                (
                    IssueKind::ListFailed,
                    format!(
                        "no test binary for package {package} selector {}",
                        unit.selector
                    ),
                )
            };
            outcome
                .issues
                .push(ebuild_issue(kind, Some(unit), None, detail));
            continue;
        }
        runnable.push((unit, version, binaries));
    }
    // Listing: one job per distinct binary of a version.
    let mut list_binaries: Vec<(usize, Value)> = Vec::new();
    for (_, version, binaries) in &runnable {
        for binary in binaries {
            if !list_binaries
                .iter()
                .any(|(v, other)| v == version && other["path"] == binary["path"])
            {
                list_binaries.push((*version, binary.clone()));
            }
        }
    }
    let job_for = |version: usize,
                   binary: &Value,
                   argv: Vec<String>|
     -> (JobSpec, Vec<(OsString, OsString)>) {
        let package = binary["package"].as_str().unwrap_or_default();
        let directory = ebuild_package_dir(
            &acquired.records[version],
            &versions[version].source_dir,
            package,
        );
        let environment = ebuild_unit_environment(&tool_environment, &directory, package);
        (
            (
                PathBuf::from(binary["path"].as_str().unwrap_or_default()),
                directory,
                argv,
            ),
            environment,
        )
    };
    let admission = AtomicU64::new(0);
    let (list_specs, list_envs): (Vec<JobSpec>, Vec<_>) = list_binaries
        .iter()
        .map(|(version, binary)| {
            job_for(
                *version,
                binary,
                vec![
                    "--list".to_owned(),
                    "--format".to_owned(),
                    "terse".to_owned(),
                ],
            )
        })
        .unzip();
    let (list_stage, listed): (StageRecord, StageJobs) =
        run_stage("list", request.heartbeat, emit, |wait| {
            let budget = RegressionBudget::engine_budget_jobs(request.capacity)?;
            let listed = ebuild_schedule_jobs(&budget, &list_specs, &admission, |index| {
                let (program, cwd, argv) = &list_specs[index];
                ebuild_run_process(program, argv, cwd, &list_envs[index], UNIT_LIMIT)
            });
            wait.fetch_add(budget.engine_budget_job_wait_ms(), Ordering::Relaxed);
            Ok(listed)
        });
    outcome.stages.push(list_stage);
    let listed = listed.unwrap_or_else(|error| {
        outcome.issues.push(ebuild_issue(
            IssueKind::ListFailed,
            None,
            None,
            format!("capacity budget unavailable: {error}"),
        ));
        list_specs.iter().map(|_| None).collect()
    });
    let mut listed_ok: BTreeSet<(usize, String)> = BTreeSet::new();
    for (index, entry) in listed.iter().enumerate() {
        let (version, binary) = &list_binaries[index];
        let unit_id = format!("list-{index:03}");
        let path = binary["path"].as_str().unwrap_or_default().to_owned();
        let Some((trace, result)) = entry else {
            outcome.issues.push(Issue {
                kind: IssueKind::ListFailed,
                unit_id: Some(unit_id),
                path: Some(path),
                symbol: None,
                detail: Some("listing did not finish".to_owned()),
            });
            continue;
        };
        let status = if result.timed_out {
            outcome.issues.push(Issue {
                kind: IssueKind::Timeout,
                unit_id: Some(unit_id.clone()),
                path: Some(path.clone()),
                symbol: None,
                detail: Some("listing exceeded the 300 s limit".to_owned()),
            });
            "timeout"
        } else if result.code != Some(0) {
            outcome.issues.push(Issue {
                kind: IssueKind::ListFailed,
                unit_id: Some(unit_id.clone()),
                path: Some(path.clone()),
                symbol: None,
                detail: Some(format!(
                    "listing exited with {:?}: {}",
                    result.code,
                    ebuild_truncate(&result.stderr, 400)
                )),
            });
            "list-failed"
        } else {
            listed_ok.insert((*version, path));
            "passed"
        };
        outcome.units.push(UnitResult {
            unit_id,
            admission_seq: trace.admission_seq,
            start: trace.start.clone(),
            end: trace.end.clone(),
            status: status.to_owned(),
            elapsed_ms: trace.elapsed_ms,
            build_id: build_id_of(*version),
            stdout: result.stdout.clone(),
            stderr: result.stderr.clone(),
        });
    }
    // Case units: one libtest run per selected unit and listed binary.
    let mut case_jobs: Vec<(&SelectionUnit, usize, Value, String)> = Vec::new();
    for (unit, version, binaries) in &runnable {
        let usable: Vec<&Value> = binaries
            .iter()
            .filter(|binary| {
                let path = binary["path"].as_str().unwrap_or_default().to_owned();
                listed_ok.contains(&(*version, path))
            })
            .collect();
        for (position, binary) in usable.iter().enumerate() {
            let unit_id = if usable.len() == 1 {
                unit.id.clone()
            } else {
                format!("{}-{position}", unit.id)
            };
            case_jobs.push((unit, *version, (*binary).clone(), unit_id));
        }
    }
    let (case_specs, case_envs): (Vec<JobSpec>, Vec<_>) = case_jobs
        .iter()
        .map(|(unit, version, binary, _)| job_for(*version, binary, ebuild_case_args(unit)))
        .unzip();
    let (case_stage, ran): (StageRecord, StageJobs) =
        run_stage("units", request.heartbeat, emit, |wait| {
            let budget = RegressionBudget::engine_budget_jobs(request.capacity)?;
            let ran = ebuild_schedule_jobs(&budget, &case_specs, &admission, |index| {
                let (program, cwd, argv) = &case_specs[index];
                ebuild_run_process(program, argv, cwd, &case_envs[index], UNIT_LIMIT)
            });
            wait.fetch_add(budget.engine_budget_job_wait_ms(), Ordering::Relaxed);
            Ok(ran)
        });
    outcome.stages.push(case_stage);
    let ran = ran.unwrap_or_else(|error| {
        outcome.issues.push(ebuild_issue(
            IssueKind::CaseFailed,
            None,
            None,
            format!("capacity budget unavailable: {error}"),
        ));
        case_specs.iter().map(|_| None).collect()
    });
    let mut case_issues = Vec::new();
    for (index, entry) in ran.iter().enumerate() {
        let (unit, version, binary, unit_id) = &case_jobs[index];
        let path = binary["path"].as_str().map(str::to_owned);
        let Some((trace, result)) = entry else {
            case_issues.push(ebuild_issue(
                IssueKind::CaseFailed,
                Some(unit),
                path,
                "unit did not finish".to_owned(),
            ));
            continue;
        };
        let status = if result.timed_out {
            case_issues.push(ebuild_issue(
                IssueKind::Timeout,
                Some(unit),
                path,
                "unit exceeded the 300 s limit".to_owned(),
            ));
            "timeout"
        } else if result.code == Some(0) {
            "passed"
        } else {
            case_issues.push(ebuild_issue(
                IssueKind::CaseFailed,
                Some(unit),
                path,
                format!(
                    "exit {:?}: {}",
                    result.code,
                    ebuild_truncate(&format!("{}\n{}", result.stdout, result.stderr), 800)
                ),
            ));
            "failed"
        };
        outcome.units.push(UnitResult {
            unit_id: unit_id.clone(),
            admission_seq: trace.admission_seq,
            start: trace.start.clone(),
            end: trace.end.clone(),
            status: status.to_owned(),
            elapsed_ms: trace.elapsed_ms,
            build_id: build_id_of(*version),
            stdout: result.stdout.clone(),
            stderr: result.stderr.clone(),
        });
    }
    let unchanged =
        read_toolchain_identity(root).is_ok_and(|identity| identity.digest == before.digest);
    if unchanged {
        outcome.issues.extend(case_issues);
    } else {
        for unit in &wanted {
            outcome.issues.push(ebuild_issue(
                IssueKind::BuildFailed,
                Some(unit),
                None,
                "toolchain changed during execution".to_owned(),
            ));
        }
        for result in &mut outcome.units {
            if !result.unit_id.starts_with("list-") {
                result.status = "invalidated".to_owned();
            }
        }
    }
    outcome.summary = Some(summary);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capacity::{CapacityScope, TestRunCapacity};
    use tempfile::TempDir;

    /// A probe acts only when a test starts it by exact name in a directory holding the
    /// marker file. Every other run of the test binary returns at once.
    fn heartbeat_probe_requested(name: &str) -> bool {
        let wanted = format!("build::tests::{name}");
        Path::new("heartbeat-probe").is_file() && std::env::args().any(|arg| arg == wanted)
    }

    #[test]
    fn heartbeat_probe_beats() {
        if !heartbeat_probe_requested("heartbeat_probe_beats") {
            return;
        }
        for beat in 0..150 {
            std::fs::write("heartbeat", beat.to_string()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    #[test]
    fn heartbeat_probe_spawns_beats() {
        if !heartbeat_probe_requested("heartbeat_probe_spawns_beats") {
            return;
        }
        // The grandchild inherits both output pipes of this process.
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "build::tests::heartbeat_probe_beats",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn run_process_kills_a_grandchild_holding_the_pipes() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("heartbeat-probe"), "").unwrap();
        let args = [
            "--exact",
            "build::tests::heartbeat_probe_spawns_beats",
            "--nocapture",
        ]
        .map(str::to_owned);
        let started = Instant::now();
        let result = ebuild_run_process(
            &std::env::current_exe().unwrap(),
            &args,
            dir.path(),
            &[],
            Duration::from_secs(3),
        );
        let elapsed = started.elapsed();
        assert!(result.timed_out, "{} {}", result.stdout, result.stderr);
        assert_eq!(result.code, None);
        assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
        let heartbeat = dir.path().join("heartbeat");
        let at_return = std::fs::read_to_string(&heartbeat).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(std::fs::read_to_string(&heartbeat).unwrap(), at_return);
    }

    fn build_key_parts() -> BuildKeyParts {
        BuildKeyParts {
            tree: "tree-a".to_owned(),
            target_triple: "x86_64-unknown-linux-gnu".to_owned(),
            toolchain: "toolchain-a".to_owned(),
            profile: "test".to_owned(),
            env: BTreeMap::new(),
            commit: "commit-a".to_owned(),
            dirty: false,
        }
    }

    /// The key that the shared function gives a version, and the key of the same parts with the
    /// expected commit and dirty state.
    fn build_key_of_version(label: &str, commit: &str, stamped: (&str, bool)) -> (String, String) {
        let parts = build_key_parts();
        let shared = ebuild_version_key(VersionKeyInput {
            label,
            commit,
            workspace_head: "workspace-head",
            workspace_dirty: true,
            tree: parts.tree.clone(),
            target_triple: &parts.target_triple,
            toolchain: &parts.toolchain,
            profile: &parts.profile,
            env: &parts.env,
        });
        let expected = ebuild_key_digest(&BuildKeyParts {
            commit: stamped.0.to_owned(),
            dirty: stamped.1,
            ..parts
        });
        (shared, expected)
    }

    #[test]
    fn build_key_version_of_a_working_copy_takes_the_workspace_head_and_is_dirty() {
        for tested_head in ["workspace-head", "another-head"] {
            let (shared, expected) =
                build_key_of_version("working-copy", tested_head, ("workspace-head", true));
            assert_eq!(shared, expected, "{tested_head}");
        }
    }

    #[test]
    fn build_key_version_of_a_commit_takes_its_own_commit_and_is_clean() {
        for commit in ["workspace-head", "another-head"] {
            let (shared, expected) = build_key_of_version(commit, commit, (commit, false));
            assert_eq!(shared, expected, "{commit}");
        }
    }

    #[test]
    fn build_key_dirty_only_for_changes_outside_the_non_compile_paths() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        build_key_git(root, &["init", "-q"]);
        build_key_commit(
            root,
            &[
                ("src/lib.rs", "pub const A: u8 = 1;\n"),
                (".dev/state.md", "state\n"),
            ],
        );
        assert!(!ebuild_workspace_is_dirty(root));
        for path in [
            ".dev/state.md",
            ".dev/plans/new.md",
            ".dev/research/r.md",
            ".dev/mistake-register.md",
            ".dev/verify/v.txt",
            ".dev/pipeline/x/out.json",
        ] {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, "changed\n").unwrap();
            assert!(!ebuild_workspace_is_dirty(root), "{path}");
        }
        std::fs::write(root.join(".dev/project.md"), "project\n").unwrap();
        assert!(ebuild_workspace_is_dirty(root), "untracked compile input");
        std::fs::remove_file(root.join(".dev/project.md")).unwrap();
        assert!(!ebuild_workspace_is_dirty(root));
        std::fs::write(root.join("src/lib.rs"), "pub const A: u8 = 2;\n").unwrap();
        assert!(ebuild_workspace_is_dirty(root), "changed source");
    }

    fn build_key_git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=k", "-c", "user.email=k@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn build_key_commit(root: &Path, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }
        build_key_git(root, &["add", "-A"]);
        build_key_git(root, &["commit", "-q", "--allow-empty", "-m", "c"]);
        build_key_git(root, &["rev-parse", "HEAD"])
    }

    fn build_key_record(slot_dir: &Path, key: &str) {
        std::fs::create_dir_all(slot_dir).unwrap();
        let record = json!({"build_key": key, "build_id": format!("id-{key}"), "binaries": []});
        std::fs::write(slot_dir.join(BUILD_RECORD_FILE), record.to_string()).unwrap();
    }

    #[test]
    fn unit_zero_cases_record_without_target_sources_is_built_again() {
        let dir = TempDir::new().unwrap();
        let binary = dir.path().join("probe.bin");
        std::fs::write(&binary, "probe").unwrap();
        let sha256 = ebuild_sha256_file(&binary).unwrap();
        for with_source in [false, true] {
            let mut entry = json!({"path": binary, "sha256": sha256});
            if with_source {
                entry["src_path"] = json!("src/lib.rs");
            }
            let record = json!({"build_key": "k", "binaries": [entry]});
            std::fs::write(dir.path().join(BUILD_RECORD_FILE), record.to_string()).unwrap();
            let state = ebuild_slot_state(dir.path(), "k");
            assert_eq!(matches!(state, SlotState::Valid(_)), with_source);
            assert_eq!(matches!(state, SlotState::Damaged), !with_source);
        }
    }

    #[test]
    fn build_key_differs_when_any_of_the_seven_components_changes() {
        let base = ebuild_key_digest(&build_key_parts());
        assert_eq!(base, ebuild_key_digest(&build_key_parts()));
        let mut keys = BTreeSet::new();
        keys.insert(base);
        let mut tree = build_key_parts();
        tree.tree = "tree-b".to_owned();
        let mut triple = build_key_parts();
        triple.target_triple = "aarch64-apple-darwin".to_owned();
        let mut toolchain = build_key_parts();
        toolchain.toolchain = "toolchain-b".to_owned();
        let mut profile = build_key_parts();
        profile.profile = "release".to_owned();
        let mut env = build_key_parts();
        env.env
            .insert("RUSTFLAGS".to_owned(), "-C debuginfo=0".to_owned());
        let mut commit = build_key_parts();
        commit.commit = "commit-b".to_owned();
        let mut dirty = build_key_parts();
        dirty.dirty = true;
        for parts in [tree, triple, toolchain, profile, env, commit, dirty] {
            assert!(
                keys.insert(ebuild_key_digest(&parts)),
                "component not in key"
            );
        }
    }

    #[test]
    fn build_key_env_list_is_closed() {
        let vars = [
            ("RUSTFLAGS", "a"),
            ("CARGO_ENCODED_RUSTFLAGS", "b"),
            ("RUSTDOCFLAGS", "c"),
            ("RUSTC", "d"),
            ("RUSTC_WRAPPER", "e"),
            ("RUSTC_WORKSPACE_WRAPPER", "f"),
            ("CARGO_BUILD_TARGET", "g"),
            ("CARGO_BUILD_RUSTFLAGS", "h"),
            ("RUSTUP_TOOLCHAIN", "i"),
            ("CARGO_PROFILE_DEV_OPT_LEVEL", "j"),
            ("CARGO_HOME", "ignored"),
            ("PATH", "ignored"),
            ("RUST_TEST_THREADS", "ignored"),
        ];
        let kept = ebuild_key_env(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        assert_eq!(kept.len(), 10, "{kept:?}");
        assert!(!kept.contains_key("CARGO_HOME") && !kept.contains_key("PATH"));
    }

    #[test]
    fn build_key_tree_ignores_non_compile_paths_but_not_project_notes() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        build_key_git(root, &["init", "-q"]);
        let first = build_key_commit(
            root,
            &[
                ("src/lib.rs", "pub const A: u8 = 1;\n"),
                (".dev/project.md", "project\n"),
                (".dev/state.md", "state\n"),
                (".dev/plans/p.md", "plan\n"),
                (".dev/research/r.md", "research\n"),
                (".dev/mistake-register.md", "register\n"),
                (".dev/verify/v.txt", "verify\n"),
            ],
        );
        let tree = |commit: &str| ebuild_compile_tree(root, TreeSource::Commit(commit)).unwrap();
        let second = build_key_commit(
            root,
            &[
                (".dev/state.md", "state two\n"),
                (".dev/plans/p.md", "plan two\n"),
                (".dev/plans/new.md", "new\n"),
                (".dev/research/r.md", "research two\n"),
                (".dev/mistake-register.md", "register two\n"),
                (".dev/verify/v.txt", "verify two\n"),
            ],
        );
        assert_eq!(tree(&first), tree(&second));
        let third = build_key_commit(root, &[(".dev/project.md", "project two\n")]);
        assert_ne!(tree(&second), tree(&third));
        let fourth = build_key_commit(root, &[("src/lib.rs", "pub const A: u8 = 2;\n")]);
        assert_ne!(tree(&third), tree(&fourth));
        std::fs::write(root.join(".dev/state.md"), "dirty state\n").unwrap();
        std::fs::create_dir_all(root.join(".dev/pipeline/x")).unwrap();
        std::fs::write(root.join(".dev/pipeline/x/out.json"), "{}").unwrap();
        assert_eq!(
            tree(&fourth),
            ebuild_compile_tree(root, TreeSource::WorkingCopy).unwrap()
        );
        assert!(!ebuild_worktree_is_clean(root));
        build_key_git(root, &["checkout", "--", ".dev/state.md"]);
        assert!(ebuild_worktree_is_clean(root));
    }

    #[test]
    fn build_key_slot_numbers_map_to_base_and_head_directories() {
        let dir = TempDir::new().unwrap();
        let dirs = ebuild_slot_dirs(dir.path(), dir.path());
        assert_eq!(BoundedTargetSlot::Base.slot_number(), 0);
        assert_eq!(BoundedTargetSlot::Head.slot_number(), 1);
        assert!(dirs[0].ends_with("cargo-target-base"), "{:?}", dirs[0]);
        assert!(dirs[1].ends_with("cargo-target-head"), "{:?}", dirs[1]);
    }

    #[test]
    fn build_key_scope_root_follows_the_prompt_and_roots_slots_and_budget() {
        let dir = TempDir::new().unwrap();
        // The command passes a canonical root without the verbatim prefix. A
        // Windows temporary directory can be spelled in the short 8.3 form.
        let root = &pipeline::support::worktree_root::strip_windows_verbatim_prefix(
            &std::fs::canonicalize(dir.path()).unwrap(),
        );
        let prompt = Path::new(".dev/plans/alpha.prompt.md");
        let scope = ebuild_scope_root(root, Some(prompt)).unwrap();
        let relative =
            pipeline::support::receipt_path::resolve_receipt_path(Some(prompt), None, "").unwrap();
        assert_eq!(scope, root.join(relative.components().collect::<PathBuf>()));
        assert!(scope.ends_with(Path::new(".dev").join("pipeline").join("alpha")));
        let fixed = ebuild_scope_root(root, None).unwrap();
        assert_eq!(fixed, root.join(".dev").join("pipeline").join("test-runs"));
        let canonical = std::fs::canonicalize(root).unwrap();
        let temp = std::env::temp_dir();
        let dirs = ebuild_slot_dirs(&scope, &canonical);
        for (slot, number) in [(BoundedTargetSlot::Base, 0), (BoundedTargetSlot::Head, 1)] {
            let from_old =
                crate::regression::bounded_cargo_target_dir(root, &canonical, prompt, slot, &temp)
                    .unwrap();
            assert_eq!(dirs[number], from_old);
        }
        let wait = AtomicU64::new(0);
        let capacity = crate::capacity::test_run_unit_capacity(Some(2), Default::default());
        let _budget = RegressionBudget::engine_budget_acquire_with(
            &crate::capacity::CapacityScope::machine_capacity_worktree(&scope, "test"),
            &wait,
            capacity,
        )
        .unwrap();
        let locks = std::fs::read_dir(&scope)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("test-run-slot-")
            })
            .count();
        assert_eq!(locks, 2);
    }

    #[test]
    fn build_key_toolchain_identity_is_reread_and_honors_rustc() {
        let _guard = crate::ENV_GUARD
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let dir = TempDir::new().unwrap();
        let saved = std::env::var_os("RUSTC");
        std::env::remove_var("RUSTC");
        let first = read_toolchain_identity(dir.path()).unwrap();
        assert_eq!(
            first.digest,
            read_toolchain_identity(dir.path()).unwrap().digest
        );
        assert!(!first.host.is_empty());
        std::env::set_var("RUSTC", dir.path().join("no-such-compiler"));
        let swapped = read_toolchain_identity(dir.path());
        std::env::remove_var("RUSTC");
        let restored = read_toolchain_identity(dir.path()).unwrap();
        if let Some(saved) = saved {
            std::env::set_var("RUSTC", saved);
        }
        assert!(swapped.is_err(), "a cached identity would still succeed");
        assert_eq!(first.digest, restored.digest);
    }

    #[test]
    fn build_key_locks_every_slot_in_number_order_before_the_budget() {
        let dir = TempDir::new().unwrap();
        let slot_dirs = [dir.path().join("slot0"), dir.path().join("slot1")];
        let events = Mutex::new(Vec::<String>::new());
        let trace = |event: &str| events.lock().unwrap().push(event.to_owned());
        let wait = AtomicU64::new(0);
        let keys = vec!["key-one".to_owned()];
        let acquired = match ebuild_acquire_slots(
            &slot_dirs,
            &keys,
            &crate::capacity::CapacityScope::machine_capacity_worktree(dir.path(), "test"),
            &wait,
            &trace,
            |_, slot_dir, _| {
                build_key_record(slot_dir, "key-one");
                Ok(())
            },
        ) {
            Ok(acquired) => acquired,
            Err(_) => panic!("acquire failed"),
        };
        assert_eq!(acquired.built, [true]);
        // The free-slot probe prefers slot 0, but on Unix a child process that another test
        // forks may briefly share the slot 0 lock, so the probe may pick slot 1 instead.
        let [built_slot] = acquired.slots[..] else {
            panic!("one slot holds the build: {:?}", acquired.slots)
        };
        let mode = |slot: usize| {
            if slot == built_slot {
                "exclusive"
            } else {
                "shared"
            }
        };
        assert_eq!(
            *events.lock().unwrap(),
            [
                "slot:0:shared".to_owned(),
                "slot:1:shared".to_owned(),
                format!("slot:0:{}", mode(0)),
                format!("slot:1:{}", mode(1)),
                "budget".to_owned(),
                "slot:0:shared".to_owned(),
                "slot:1:shared".to_owned(),
            ]
        );
        drop(acquired);
        let again = ebuild_acquire_slots(
            &slot_dirs,
            &keys,
            &crate::capacity::CapacityScope::machine_capacity_worktree(dir.path(), "test"),
            &wait,
            &|_| {},
            |_, _, _| panic!("a matching record is reused without a build"),
        );
        assert!(matches!(again, Ok(ref found) if found.built == [false]));
    }

    #[test]
    fn build_key_crossed_requirements_both_finish() {
        let dir = TempDir::new().unwrap();
        let slot_dirs = [dir.path().join("slot0"), dir.path().join("slot1")];
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for keys in [
                vec!["key-one".to_owned(), "key-two".to_owned()],
                vec!["key-two".to_owned(), "key-one".to_owned()],
                vec!["key-three".to_owned(), "key-one".to_owned()],
            ] {
                let done = done.clone();
                let slot_dirs = &slot_dirs;
                let capacity =
                    crate::capacity::CapacityScope::machine_capacity_worktree(dir.path(), "test");
                scope.spawn(move || {
                    let wait = AtomicU64::new(0);
                    let result = ebuild_acquire_slots(
                        slot_dirs,
                        &keys,
                        &capacity,
                        &wait,
                        &|_| {},
                        |index, slot_dir, _| {
                            std::thread::sleep(Duration::from_millis(30));
                            build_key_record(slot_dir, &keys[index]);
                            Ok(())
                        },
                    );
                    if result.is_ok() {
                        std::thread::sleep(Duration::from_millis(60));
                    }
                    let _ = done.send(result.is_ok());
                });
            }
            drop(done);
            let mut count = 0;
            while let Ok(ok) = finished.recv_timeout(Duration::from_secs(90)) {
                assert!(ok, "a requirement set failed instead of waiting");
                count += 1;
            }
            assert_eq!(count, 3, "a requirement set never finished");
        });
    }

    #[test]
    fn build_key_listing_jobs_overlap_under_the_shared_scheduler() {
        let dir = TempDir::new().unwrap();
        let config = crate::capacity::TestRunConfig {
            unit_capacity: Some(2),
            memory_mib: None,
        };
        let capacity = crate::capacity::test_run_unit_capacity(None, config);
        let budget = RegressionBudget::engine_budget_jobs_with(
            &crate::capacity::CapacityScope::machine_capacity_worktree(dir.path(), "test"),
            capacity,
        )
        .unwrap();
        let jobs: Vec<JobSpec> = (0..3)
            .map(|n| (PathBuf::from("p"), PathBuf::from("."), vec![n.to_string()]))
            .collect();
        let admission = AtomicU64::new(0);
        let results = ebuild_schedule_jobs(&budget, &jobs, &admission, |_| {
            std::thread::sleep(Duration::from_millis(300));
        });
        let traces: Vec<&JobTrace> = results.iter().flatten().map(|(trace, ())| trace).collect();
        assert_eq!(traces.len(), 3);
        let mut seqs: Vec<u64> = traces.iter().map(|trace| trace.admission_seq).collect();
        seqs.sort_unstable();
        assert_eq!(seqs, [0, 1, 2]);
        let overlap = traces.iter().enumerate().any(|(i, a)| {
            traces
                .iter()
                .enumerate()
                .any(|(j, b)| i != j && a.start < b.end && b.start < a.end)
        });
        assert!(overlap, "list jobs ran one after another");
    }

    #[test]
    fn build_key_binary_record_matches_by_size_and_mtime_then_by_hash() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test-binary");
        std::fs::write(&path, b"first content").unwrap();
        let entry = json!({
            "path": path.display().to_string(),
            "size": std::fs::metadata(&path).unwrap().len(),
            "mtime_nanos": ebuild_mtime_nanos(&path),
            "sha256": ebuild_sha256_file(&path).unwrap(),
        });
        assert!(ebuild_binary_matches(&entry));
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, b"first content").unwrap();
        assert!(ebuild_binary_matches(&entry), "same bytes match by hash");
        std::fs::write(&path, b"other bytes!!").unwrap();
        assert!(!ebuild_binary_matches(&entry));
        std::fs::remove_file(&path).unwrap();
        assert!(!ebuild_binary_matches(&entry));
    }

    #[test]
    fn build_key_selectors_name_libtest_targets_only() {
        assert_eq!(
            ebuild_selector_targets("--lib"),
            Some(vec![("lib".to_owned(), None)])
        );
        assert_eq!(
            ebuild_selector_targets("--test alpha"),
            Some(vec![("test".to_owned(), Some("alpha".to_owned()))])
        );
        assert!(ebuild_selector_targets("--bench speed").is_none());
        assert!(ebuild_selector_targets("--bin").is_none());
        assert_eq!(
            ebuild_selector_targets("").map(|targets| targets.len()),
            Some(3)
        );
        assert!(ebuild_selector_targets("--all-targets").is_none());
    }

    /// A git call that reads no config of the machine. `config` is an empty file.
    fn build_key_compile_tree_git(root: &Path, config: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", config)
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=k", "-c", "user.email=k@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A fixture with an empty git config and a repository that holds one commit of `files`.
    fn build_key_compile_tree_repo(files: &[(&str, &str)]) -> (TempDir, PathBuf, PathBuf, String) {
        let dir = TempDir::new().unwrap();
        let config = dir.path().join("gitconfig");
        std::fs::write(&config, "").unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        build_key_compile_tree_git(&root, &config, &["init", "-q"]);
        build_key_compile_tree_git(&root, &config, &["config", "core.autocrlf", "false"]);
        build_key_compile_tree_write(&root, files);
        let head = build_key_compile_tree_commit(&root, &config);
        (dir, root, config, head)
    }

    fn build_key_compile_tree_write(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }
    }

    fn build_key_compile_tree_commit(root: &Path, config: &Path) -> String {
        build_key_compile_tree_git(root, config, &["add", "-A"]);
        build_key_compile_tree_git(root, config, &["commit", "-q", "--allow-empty", "-m", "c"]);
        build_key_compile_tree_git(root, config, &["rev-parse", "HEAD"])
    }

    fn build_key_compile_tree_ids(root: &Path, head: &str) -> (String, String) {
        (
            ebuild_compile_tree(root, TreeSource::WorkingCopy).unwrap(),
            ebuild_compile_tree(root, TreeSource::Commit(head)).unwrap(),
        )
    }

    #[test]
    fn build_key_compile_tree_difference_names_both_trees() {
        let (_dir, root, config, first) =
            build_key_compile_tree_repo(&[("src/lib.rs", "pub const A: u8 = 1;\n")]);
        assert_eq!(ebuild_uncommitted_detail(&root, &first), None);
        let named_trees = |head: &str| {
            let detail = ebuild_uncommitted_detail(&root, head).unwrap();
            let (working, committed) = build_key_compile_tree_ids(&root, head);
            assert_ne!(working, committed);
            assert!(detail.starts_with("uncommitted: "), "{detail}");
            assert!(
                detail.contains(&working) && detail.contains(&committed),
                "{detail}"
            );
        };
        // A clean tree and a head that names another commit.
        build_key_compile_tree_write(&root, &[("src/lib.rs", "pub const A: u8 = 2;\n")]);
        let second = build_key_compile_tree_commit(&root, &config);
        named_trees(&first);
        assert_eq!(ebuild_uncommitted_detail(&root, &second), None);
        // A change, a deletion and an untracked file under the checked out head.
        build_key_compile_tree_write(&root, &[("src/lib.rs", "pub const A: u8 = 3;\n")]);
        named_trees(&second);
        std::fs::remove_file(root.join("src/lib.rs")).unwrap();
        named_trees(&second);
        build_key_compile_tree_git(&root, &config, &["checkout", "-q", "--", "src/lib.rs"]);
        assert_eq!(ebuild_uncommitted_detail(&root, &second), None);
        build_key_compile_tree_write(&root, &[("Cargo.lock", "version = 4\n")]);
        named_trees(&second);
    }

    #[test]
    fn build_key_compile_tree_changes_that_no_compiler_reads_give_no_detail() {
        // The run output stays out also when a rule names its directory, which `git add`
        // refuses to see excluded as written.
        for ignored in [
            "target/\n",
            "target/\n.dev/pipeline/\n",
            "target/\n.dev/pipeline\n",
        ] {
            let (_dir, root, _, head) = build_key_compile_tree_repo(&[
                (".gitignore", ignored),
                ("src/lib.rs", "pub const A: u8 = 1;\n"),
                (".dev/state.md", "state\n"),
                (".dev/plans/p.md", "plan\n"),
            ]);
            build_key_compile_tree_write(
                &root,
                &[
                    (".dev/state.md", "state two\n"),
                    (".dev/plans/p.md", "plan two\n"),
                    (".dev/research/r.md", "research\n"),
                    (".dev/mistake-register.md", "register\n"),
                    (".dev/verify/v.txt", "verify\n"),
                    (".dev/pipeline/x/out.json", "{}"),
                    ("target/out.txt", "built\n"),
                ],
            );
            assert!(!ebuild_worktree_is_clean(&root));
            assert_eq!(ebuild_uncommitted_detail(&root, &head), None, "{ignored:?}");
        }
    }

    /// A tracked workflow document that no crate source, build script or test reads never reaches a
    /// compiler, so an uncommitted change of it gives no detail. `.dev/project.md` holds the commands
    /// and the documentation settings, so it stays a compile input.
    #[test]
    fn build_key_compile_tree_tracked_workflow_documents_give_no_detail() {
        let documents = [
            ".dev/release.md",
            ".dev/release.zh-Hant.md",
            ".dev/golem-agents-legion-c4-architecture.html",
        ];
        let mut files = vec![
            ("src/lib.rs", "pub const A: u8 = 1;\n"),
            (".dev/project.md", "project\n"),
        ];
        files.extend(documents.iter().map(|path| (*path, "first\n")));
        let (_dir, root, _, head) = build_key_compile_tree_repo(&files);
        for path in documents {
            build_key_compile_tree_write(&root, &[(path, "second\n")]);
            assert_eq!(ebuild_uncommitted_detail(&root, &head), None, "{path}");
        }
        build_key_compile_tree_write(&root, &[(".dev/project.md", "project two\n")]);
        let detail = ebuild_uncommitted_detail(&root, &head).unwrap();
        assert!(detail.starts_with("uncommitted: "), "{detail}");
    }

    #[test]
    fn build_key_compile_tree_line_endings_that_git_converts_give_no_detail() {
        let (_dir, root, config, head) =
            build_key_compile_tree_repo(&[("src/lib.rs", "pub const A: u8 = 1;\n")]);
        build_key_compile_tree_git(&root, &config, &["config", "core.autocrlf", "true"]);
        build_key_compile_tree_write(&root, &[("src/lib.rs", "pub const A: u8 = 1;\r\n")]);
        assert_eq!(ebuild_uncommitted_detail(&root, &head), None);
    }

    #[test]
    fn build_key_compile_tree_files_inside_a_submodule_give_a_detail() {
        let (_dir, root, config, _) =
            build_key_compile_tree_repo(&[("src/lib.rs", "pub const A: u8 = 1;\n")]);
        let inner = root.join("vendor dep");
        std::fs::create_dir_all(&inner).unwrap();
        build_key_compile_tree_git(&inner, &config, &["init", "-q"]);
        build_key_compile_tree_git(&inner, &config, &["config", "core.autocrlf", "false"]);
        build_key_compile_tree_write(&inner, &[("kept.rs", "pub const B: u8 = 1;\n")]);
        build_key_compile_tree_commit(&inner, &config);
        let head = build_key_compile_tree_commit(&root, &config);
        assert_eq!(ebuild_uncommitted_detail(&root, &head), None);
        for (file, text) in [
            ("kept.rs", "pub const B: u8 = 2;\n"),
            ("added.rs", "pub const C: u8 = 3;\n"),
        ] {
            build_key_compile_tree_write(&inner, &[(file, text)]);
            let (working, committed) = build_key_compile_tree_ids(&root, &head);
            assert_eq!(working, committed);
            let detail = ebuild_uncommitted_detail(&root, &head).unwrap();
            assert!(detail.starts_with("uncommitted: "), "{detail}");
            assert!(
                detail.contains(&working) && detail.ends_with(": vendor dep"),
                "{detail}"
            );
            build_key_compile_tree_git(&inner, &config, &["checkout", "-q", "--", "kept.rs"]);
        }
    }

    #[test]
    fn build_key_compile_tree_head_that_cannot_be_read_gives_a_detail() {
        let (_dir, root, _, _) =
            build_key_compile_tree_repo(&[("src/lib.rs", "pub const A: u8 = 1;\n")]);
        let unknown = "0".repeat(40);
        let detail = ebuild_uncommitted_detail(&root, &unknown).unwrap();
        assert!(
            detail.starts_with("uncommitted: cannot compare") && detail.contains(&unknown),
            "{detail}"
        );
    }

    #[test]
    fn build_key_working_copy_tree_leaves_the_repository_index_alone() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        build_key_git(root, &["init", "-q"]);
        let head = build_key_commit(root, &[("src/lib.rs", "pub const A: u8 = 1;\n")]);
        std::fs::write(root.join("src/new.rs"), "pub const B: u8 = 2;\n").unwrap();
        let committed = ebuild_compile_tree(root, TreeSource::Commit(&head)).unwrap();
        let working = ebuild_compile_tree(root, TreeSource::WorkingCopy).unwrap();
        assert_ne!(committed, working);
        assert_eq!(build_key_git(root, &["ls-files"]), "src/lib.rs");
        assert_eq!(
            build_key_git(root, &["diff", "--cached", "--name-only"]),
            ""
        );
    }

    fn ebuild_cargo_args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn ebuild_cargo_command_passes_slot_dir_and_no_jobs() {
        let dir = TempDir::new().unwrap();
        for primary in [true, false] {
            let command = ebuild_cargo_command(dir.path(), dir.path(), primary);
            let args = ebuild_cargo_args(&command);
            let slot = dir.path().to_string_lossy().into_owned();
            let at = args.iter().position(|arg| arg == "--target-dir").unwrap();
            assert_eq!(args[at + 1], slot);
            assert!(
                !args.iter().any(|arg| arg.starts_with("--jobs")),
                "{args:?}"
            );
        }
    }

    #[test]
    fn ebuild_cargo_command_uses_test_for_primary_and_build_for_fallback() {
        let dir = TempDir::new().unwrap();
        let primary = ebuild_cargo_args(&ebuild_cargo_command(dir.path(), dir.path(), true));
        let fallback = ebuild_cargo_args(&ebuild_cargo_command(dir.path(), dir.path(), false));
        assert_eq!(primary[0], "test");
        assert!(primary.contains(&"--no-run".to_owned()));
        assert_eq!(fallback[0], "build");
        assert!(fallback.contains(&"--keep-going".to_owned()));
    }

    fn machine_capacity_pair(slots: u64) -> (TempDir, [CapacityScope; 2], TestRunCapacity) {
        let home = TempDir::new().unwrap();
        let state = home.path().join("state");
        let scopes = ["one", "two"].map(|name| {
            crate::capacity::machine_capacity_resolve(
                None,
                Some(&state),
                &home.path().join(name).join("scope"),
            )
        });
        let capacity = crate::capacity::test_run_unit_capacity(
            None,
            crate::capacity::TestRunConfig {
                unit_capacity: Some(slots),
                memory_mib: None,
            },
        );
        (home, scopes, capacity)
    }

    #[test]
    fn machine_capacity_two_scopes_share_one_set_of_job_slots() {
        let (_home, [first, second], capacity) = machine_capacity_pair(2);
        assert_eq!(first.dir, second.dir);
        let holder = RegressionBudget::engine_budget_jobs_with(&first, capacity).unwrap();
        let other = RegressionBudget::engine_budget_jobs_with(&second, capacity).unwrap();
        let held_one = holder.engine_budget_job_slot().unwrap();
        let held_two = holder.engine_budget_job_slot().unwrap();
        let (taken, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let other = &other;
            scope.spawn(move || {
                let slot = other.engine_budget_job_slot();
                let _ = taken.send(slot.is_some());
            });
            assert!(
                received.recv_timeout(Duration::from_millis(300)).is_err(),
                "the second scope took a slot while the first scope held both"
            );
            drop(held_one);
            assert_eq!(received.recv_timeout(Duration::from_secs(30)), Ok(true));
        });
        assert!(other.engine_budget_job_wait_ms() >= 250);
        drop(held_two);
    }

    #[test]
    fn machine_capacity_build_waits_for_a_job_of_another_scope() {
        let (_home, [first, second], capacity) = machine_capacity_pair(2);
        let holder = RegressionBudget::engine_budget_jobs_with(&first, capacity).unwrap();
        let held = holder.engine_budget_job_slot().unwrap();
        let (built, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let second = &second;
            scope.spawn(move || {
                let wait = AtomicU64::new(0);
                let all = RegressionBudget::engine_budget_acquire_with(second, &wait, capacity);
                let _ = built.send((all.is_ok(), wait.load(Ordering::Relaxed)));
            });
            assert!(
                received.recv_timeout(Duration::from_millis(300)).is_err(),
                "the build took every slot while a job of another scope held one"
            );
            drop(held);
            let (ok, waited) = received.recv_timeout(Duration::from_secs(30)).unwrap();
            assert!(ok);
            assert!(waited >= 250, "{waited}");
        });
        // Both job slots are free again, because the build released every slot when it ended.
        let again = holder.engine_budget_job_slot();
        assert!(again.is_some() && holder.engine_budget_job_slot().is_some());
    }

    #[test]
    fn machine_capacity_wait_for_a_slot_stays_outside_the_job_time() {
        let (_home, [first, second], capacity) = machine_capacity_pair(1);
        let holder = RegressionBudget::engine_budget_jobs_with(&first, capacity).unwrap();
        let other = RegressionBudget::engine_budget_jobs_with(&second, capacity).unwrap();
        let held = holder.engine_budget_job_slot().unwrap();
        let jobs: Vec<JobSpec> = vec![(PathBuf::from("p"), PathBuf::from("."), Vec::new())];
        let admission = AtomicU64::new(0);
        let results = std::thread::scope(|scope| {
            let run = scope.spawn(|| ebuild_schedule_jobs(&other, &jobs, &admission, |_| ()));
            std::thread::sleep(Duration::from_millis(400));
            drop(held);
            run.join().unwrap()
        });
        let (trace, ()) = results.into_iter().next().flatten().unwrap();
        // The job of the second scope waited for the slot that the first scope held. That wait
        // is reported as capacity wait and is not part of the time that its limit measures.
        assert!(other.engine_budget_job_wait_ms() >= 300);
        assert!(trace.elapsed_ms < 300, "{}", trace.elapsed_ms);
    }

    #[test]
    fn machine_capacity_fallback_keeps_each_scope_separate() {
        let home = TempDir::new().unwrap();
        let scopes = ["one", "two"].map(|name| {
            crate::capacity::machine_capacity_resolve(None, None, &home.path().join(name))
        });
        assert_ne!(scopes[0].dir, scopes[1].dir);
        let capacity = crate::capacity::test_run_unit_capacity(Some(2), Default::default());
        let wait = AtomicU64::new(0);
        let _first =
            RegressionBudget::engine_budget_acquire_with(&scopes[0], &wait, capacity).unwrap();
        let _second =
            RegressionBudget::engine_budget_acquire_with(&scopes[1], &wait, capacity).unwrap();
    }
}
