//! The shared evidence index. A passed or skipped unit with an evidence identity is written once
//! under the git common dir, so every worktree of the repo can cite the result instead of running
//! the unit again. A query re-obtains the OID of each input an entry recorded on the tested tree,
//! recomputes the identity and cites the entry only when the result equals the entry identity.
//!
//! The index holds engine results only. It never reads or writes the report system storage.

use super::test_engine::UnitResult;
use super::test_engine_build::ebuild_git;
use super::test_evidence::{evidence_identity, EvidenceInput, SCAN_RULE_VERSION};
use super::usage::git_common_dir_in;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const MISS_NO_IDENTITY: &str = "no-identity";
pub(crate) const MISS_NO_RECORD: &str = "no-record";
pub(crate) const MISS_RECORD_CORRUPT: &str = "record-corrupt";
pub(crate) const MISS_OUTPUT_MISMATCH: &str = "output-mismatch";
pub(crate) const MISS_TOOLCHAIN_CHANGED: &str = "toolchain-changed";
pub(crate) const MISS_ENVIRONMENT_CHANGED: &str = "environment-changed";
pub(crate) const MISS_COVERAGE_UNESTABLISHED: &str = "coverage-unestablished";
pub(crate) const MISS_INPUT_CHANGED: &str = "input-changed";
pub(crate) const MISS_INPUT_SET_CHANGED: &str = "input-set-changed";

const DECISION_BASIS: &str = "recomputed-identity-equal";
pub(crate) const PASSED: &str = "passed";
pub(crate) const SKIPPED: &str = "skipped";
/// Ends the file stem of a skipped entry, so it never shares a file with a passed entry.
const SKIPPED_SUFFIX: &str = ".skipped";
/// Input classes whose OID is read from a path of the tested tree. The value is the git object
/// type that the path must have.
const TREE_KINDS: [(&str, &str); 7] = [
    ("package-tree", "tree"),
    ("external-tree", "tree"),
    ("external-file", "blob"),
    ("script-tree", "tree"),
    ("script-file", "blob"),
    ("anchor-tree", "tree"),
    ("anchor-file", "blob"),
];

/// Directory of the index: `gal/test-evidence/v1` under the git common dir of `root`.
pub(crate) fn index_dir(root: &Path) -> Option<PathBuf> {
    let common = git_common_dir_in(root).ok()?;
    Some(common.join("gal").join("test-evidence").join("v1"))
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_safe_component(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('.')
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Digest of an entry without its own digest field.
fn entry_digest(entry: &Value) -> String {
    let mut body = entry.clone();
    if let Some(map) = body.as_object_mut() {
        map.remove("entry_sha256");
    }
    sha256_bytes(body.to_string().as_bytes())
}

/// Where a result came from.
pub(crate) struct Origin<'a> {
    pub(crate) run_record: &'a Path,
    pub(crate) unit_id: &'a str,
    pub(crate) record_time: &'a str,
    pub(crate) stdout: &'a str,
    pub(crate) stderr: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Written {
    Created(PathBuf),
    /// An entry of this identity exists already and stays as it is.
    Existing,
    /// The result cannot be cited, so no entry was written.
    Skipped(&'static str),
}

/// Writes the entry of one result. Only a passed or skipped result with an identity gets an entry,
/// and an existing entry is never rewritten.
pub(crate) fn index_write(
    dir: &Path,
    evidence: &Value,
    status: &str,
    origin: &Origin,
) -> Result<Written, String> {
    if status != PASSED && status != SKIPPED {
        return Ok(Written::Skipped("not-passed"));
    }
    let Some(identity) = evidence["identity"].as_str() else {
        return Ok(Written::Skipped(MISS_NO_IDENTITY));
    };
    let digest = evidence["unit_key_digest"].as_str().unwrap_or_default();
    if !is_digest(identity) || !is_digest(digest) {
        return Err("the evidence has no valid unit key digest or identity".to_owned());
    }
    let mut entry = evidence.clone();
    entry["status"] = json!(status);
    entry["record_time"] = json!(origin.record_time);
    entry["run_record"] = json!(origin.run_record.display().to_string());
    entry["unit_id"] = json!(origin.unit_id);
    entry["output"] = json!({
        "stdout_sha256": sha256_bytes(origin.stdout.as_bytes()),
        "stderr_sha256": sha256_bytes(origin.stderr.as_bytes()),
    });
    entry["entry_sha256"] = json!(entry_digest(&entry));
    let folder = dir.join(digest);
    let target = folder.join(format!("{identity}.json"));
    let target = index_status_target(target, status);
    if target.exists() {
        return Ok(Written::Existing);
    }
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let temporary = folder.join(format!(
        "{identity}.tmp-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let text = serde_json::to_string_pretty(&entry).map_err(|error| error.to_string())?;
    std::fs::write(&temporary, text).map_err(|error| error.to_string())?;
    if let Err(error) = std::fs::rename(&temporary, &target) {
        let _ = std::fs::remove_file(&temporary);
        if target.exists() {
            return Ok(Written::Existing);
        }
        return Err(error.to_string());
    }
    Ok(Written::Created(target))
}

/// The entry file of a result with this status, from the file that a passed entry takes.
fn index_status_target(passed: PathBuf, status: &str) -> PathBuf {
    if status == SKIPPED {
        passed.with_extension("skipped.json")
    } else {
        passed
    }
}

/// The ids of the units that the record copied from an earlier run.
fn index_carried_unit_ids(run_record: &Path) -> BTreeSet<String> {
    let record = std::fs::read(run_record)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    record["units"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|unit| unit["carried_from"].is_string())
        .filter_map(|unit| unit["unit_id"].as_str().map(str::to_owned))
        .collect()
}

/// Writes the entry of every passed or skipped unit that ran in this run. A cited unit keeps the
/// entry it was cited from, and a carried unit did not run, so neither is written. Returns how
/// many entries were created.
pub(crate) fn index_record_run(
    root: &Path,
    run_record: &Path,
    units: &[UnitResult],
    evidence: &BTreeMap<String, Value>,
    cited: &dyn Fn(&str) -> bool,
) -> Result<usize, String> {
    let Some(dir) = index_dir(root) else {
        return Ok(0);
    };
    let record_time = super::test_engine::utc_rfc3339(std::time::SystemTime::now());
    let carried = index_carried_unit_ids(run_record);
    let mut created = 0;
    for unit in units {
        if cited(&unit.unit_id) || carried.contains(&unit.unit_id) {
            continue;
        }
        let Some(evidence) = evidence.get(&unit.unit_id) else {
            continue;
        };
        let written = index_write(
            &dir,
            evidence,
            &unit.status,
            &Origin {
                run_record,
                unit_id: &unit.unit_id,
                record_time: &record_time,
                stdout: &unit.stdout,
                stderr: &unit.stderr,
            },
        )?;
        if matches!(written, Written::Created(_)) {
            created += 1;
        }
    }
    Ok(created)
}

/// Reads the current OID of one recorded input: its kind and its path.
pub(crate) type InputLookup<'a> = dyn Fn(&str, &str) -> Option<String> + 'a;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnitQuery {
    /// The citation of the entry that serves the unit.
    Hit(Value),
    Miss(&'static str),
}

/// What reading one entry file found.
enum Loaded {
    Valid(Box<Value>),
    /// The file cannot be trusted. The stem is its file name without the extension, and the
    /// content is kept only when it parsed.
    Corrupt {
        stem: String,
        parsed: Option<Value>,
    },
}

/// Splits the stem of an entry file into the identity and the status that the file name states.
fn index_stem_parts(stem: String) -> (String, &'static str) {
    match stem.strip_suffix(SKIPPED_SUFFIX) {
        Some(identity) => (identity.to_owned(), SKIPPED),
        None => (stem, PASSED),
    }
}

fn load_entries(folder: &Path, digest: &str) -> Vec<Loaded> {
    let Ok(listing) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = listing
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (stem, named_status) = index_stem_parts(stem);
            let parsed: Option<Value> = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .filter(Value::is_object);
            let trusted = parsed.as_ref().is_some_and(|entry| {
                entry["entry_sha256"].as_str() == Some(entry_digest(entry).as_str())
                    && entry["identity"].as_str() == Some(stem.as_str())
                    && entry["status"] == named_status
                    && entry["unit_key_digest"].as_str() == Some(digest)
                    && entry["unit_id"].as_str().is_some_and(is_safe_component)
                    && entry["inputs"].is_array()
            });
            match (trusted, parsed) {
                (true, Some(entry)) => Loaded::Valid(Box::new(entry)),
                (_, parsed) => Loaded::Corrupt { stem, parsed },
            }
        })
        .collect()
}

/// The identity of an entry's inputs with every OID read again through `lookup`. `None` when an
/// input cannot be read again.
fn recompute(entry: &Value, current: &Value, lookup: &InputLookup) -> Option<String> {
    let digest = entry["unit_key_digest"].as_str()?;
    let inputs = entry["inputs"]
        .as_array()?
        .iter()
        .map(|input| {
            let kind = input["kind"].as_str()?;
            let path = input["path"].as_str()?;
            Some(EvidenceInput {
                kind: kind.to_owned(),
                path: path.to_owned(),
                oid: lookup(kind, path)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let commit = if entry["commit_bound"] == true {
        Some(current["tested_commit"].as_str()?)
    } else {
        None
    };
    Some(evidence_identity(digest, &inputs, commit))
}

/// The kind and path of every input of an evidence value, without the OIDs.
fn evidence_input_keys(evidence: &Value) -> BTreeSet<(Option<&str>, Option<&str>)> {
    evidence["inputs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|input| (input["kind"].as_str(), input["path"].as_str()))
        .collect()
}

fn is_candidate(entry: &Value, current: &Value, lookup: &InputLookup, wanted: &str) -> bool {
    entry["scan_rule_version"].as_u64() == Some(u64::from(SCAN_RULE_VERSION))
        && entry["status"] == wanted
        && evidence_input_keys(entry) == evidence_input_keys(current)
        && recompute(entry, current, lookup).as_deref() == entry["identity"].as_str()
}

/// Checks the saved output against the hashes of the entry. When the original run record dir is
/// gone there is nothing to compare.
fn output_matches(entry: &Value) -> bool {
    let Some(record) = entry["run_record"].as_str() else {
        return false;
    };
    let Some(unit_dir) = Path::new(record).parent().map(|run_dir| {
        run_dir
            .join("units")
            .join(entry["unit_id"].as_str().unwrap_or(""))
    }) else {
        return false;
    };
    if !unit_dir.is_dir() {
        return true;
    }
    ["stdout", "stderr"].iter().all(|stream| {
        std::fs::read(unit_dir.join(format!("{stream}.log"))).is_ok_and(|bytes| {
            Some(sha256_bytes(&bytes))
                == entry["output"][format!("{stream}_sha256")]
                    .as_str()
                    .map(str::to_owned)
        })
    })
}

fn input_values(entry: &Value, kind: &str) -> Vec<(String, String)> {
    let mut values: Vec<(String, String)> = entry["inputs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|input| input["kind"].as_str() == Some(kind))
        .map(|input| {
            (
                input["path"].as_str().unwrap_or_default().to_owned(),
                input["oid"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    values.sort();
    values
}

/// The saved output of the original run, for a unit that is cited. Missing files give empty text.
pub(crate) fn index_original_output(citation: &Value) -> (String, String) {
    let unit = citation["original_unit_id"].as_str().unwrap_or_default();
    let Some(run_dir) = citation["original_run_record"]
        .as_str()
        .and_then(|record| Path::new(record).parent())
    else {
        return (String::new(), String::new());
    };
    if !is_safe_component(unit) {
        return (String::new(), String::new());
    }
    let read = |name: &str| {
        std::fs::read_to_string(run_dir.join("units").join(unit).join(name)).unwrap_or_default()
    };
    (read("stdout.log"), read("stderr.log"))
}

fn citation_of(entry: &Value, current: &Value) -> Value {
    json!({
        "original_tested_commit": entry["tested_commit"],
        "original_tested_tree": entry["tested_tree"],
        "original_run_record": entry["run_record"],
        "original_unit_id": entry["unit_id"],
        "original_build_id": entry["build_id"],
        "original_binary_hash": entry["binary_hash"],
        "applicable_commit": current["tested_commit"],
        "identity": entry["identity"],
        "input_coverage": entry["input_coverage"],
        "decision_basis": DECISION_BASIS,
    })
}

/// Queries the index for one unit. `current` is the evidence of the unit on the tested tree,
/// `lookup` re-obtains the OID of a recorded input on that tree, and only an entry with the
/// `wanted` status serves the unit.
pub(crate) fn index_query(
    dir: &Path,
    current: &Value,
    lookup: &InputLookup,
    wanted: &str,
) -> UnitQuery {
    let Some(identity) = current["identity"].as_str() else {
        return UnitQuery::Miss(MISS_NO_IDENTITY);
    };
    let Some(digest) = current["unit_key_digest"].as_str().filter(|d| is_digest(d)) else {
        return UnitQuery::Miss(MISS_NO_IDENTITY);
    };
    let loaded = load_entries(&dir.join(digest), digest);
    if loaded.is_empty() {
        return UnitQuery::Miss(MISS_NO_RECORD);
    }
    let mut valid: Vec<&Value> = Vec::new();
    let mut corrupt_relevant = false;
    let mut corrupt_any = false;
    for item in &loaded {
        match item {
            Loaded::Valid(entry) => valid.push(entry),
            Loaded::Corrupt { stem, parsed } => {
                corrupt_any = true;
                corrupt_relevant |= stem == identity
                    || parsed.as_ref().is_some_and(|entry| {
                        entry["scan_rule_version"].as_u64() == Some(u64::from(SCAN_RULE_VERSION))
                            && recompute(entry, current, lookup).as_deref() == Some(stem.as_str())
                    });
            }
        }
    }
    valid.sort_by(|left, right| {
        (right["record_time"].as_str(), right["identity"].as_str())
            .cmp(&(left["record_time"].as_str(), left["identity"].as_str()))
    });
    let mut output_failed = false;
    for entry in valid
        .iter()
        .filter(|entry| is_candidate(entry, current, lookup, wanted))
    {
        if output_matches(entry) {
            return UnitQuery::Hit(citation_of(entry, current));
        }
        output_failed = true;
    }
    if corrupt_relevant || (corrupt_any && valid.is_empty()) {
        return UnitQuery::Miss(MISS_RECORD_CORRUPT);
    }
    if output_failed {
        return UnitQuery::Miss(MISS_OUTPUT_MISMATCH);
    }
    let Some(newest) = valid.first() else {
        return UnitQuery::Miss(MISS_NO_RECORD);
    };
    if newest["toolchain_identity"] != current["toolchain_identity"] {
        return UnitQuery::Miss(MISS_TOOLCHAIN_CHANGED);
    }
    if input_values(newest, "env") != input_values(current, "env") {
        return UnitQuery::Miss(MISS_ENVIRONMENT_CHANGED);
    }
    if newest["input_coverage"] == "unestablished" {
        return UnitQuery::Miss(MISS_COVERAGE_UNESTABLISHED);
    }
    if evidence_input_keys(newest) != evidence_input_keys(current) {
        return UnitQuery::Miss(MISS_INPUT_SET_CHANGED);
    }
    UnitQuery::Miss(MISS_INPUT_CHANGED)
}

/// Type and OID of a path in a tree, or none when the path is absent.
type TreeKind = Option<(String, String)>;

/// Re-obtains input OIDs from the tested tree of the repo at `root`. A tree path is read with
/// git, an environment value from the engine process, and every other class from the evidence of
/// the unit that is being queried.
pub(crate) struct TreeLookup<'a> {
    root: &'a Path,
    cache: RefCell<BTreeMap<(String, String), TreeKind>>,
}

impl<'a> TreeLookup<'a> {
    pub(crate) fn tree_lookup_at(root: &'a Path) -> Self {
        Self {
            root,
            cache: RefCell::new(BTreeMap::new()),
        }
    }

    fn cached_tree_entry(&self, tree: &str, path: &str) -> Option<(String, String)> {
        if path.is_empty() {
            return Some(("tree".to_owned(), tree.to_owned()));
        }
        let key = (tree.to_owned(), path.to_owned());
        if let Some(known) = self.cache.borrow().get(&key) {
            return known.clone();
        }
        let found = ebuild_git(self.root, None, &["ls-tree", tree, "--", path])
            .ok()
            .and_then(|listing| {
                let (meta, _) = listing.lines().next()?.split_once('\t')?;
                let mut fields = meta.split_whitespace();
                let (_mode, kind, oid) = (fields.next()?, fields.next()?, fields.next()?);
                Some((kind.to_owned(), oid.to_owned()))
            });
        self.cache.borrow_mut().insert(key, found.clone());
        found
    }

    pub(crate) fn resolve_input_oid(
        &self,
        current: &Value,
        kind: &str,
        path: &str,
    ) -> Option<String> {
        if let Some((_, expected)) = TREE_KINDS.iter().find(|(name, _)| *name == kind) {
            let tree = current["tested_tree"].as_str()?;
            let (found, oid) = self.cached_tree_entry(tree, path)?;
            return (found == *expected).then_some(oid);
        }
        if kind == "script-env" {
            return Some(match std::env::var(path) {
                Ok(value) => format!("set:{value}"),
                Err(_) => "unset".to_owned(),
            });
        }
        let same = current["inputs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|input| {
                input["kind"].as_str() == Some(kind) && input["path"].as_str() == Some(path)
            })
            .and_then(|input| input["oid"].as_str().map(str::to_owned));
        match (same, kind) {
            (Some(oid), _) => Some(oid),
            (None, "whole-tree") => current["tested_tree"].as_str().map(str::to_owned),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const TOOLCHAIN: &str = "toolchain-one";

    fn index_digest(label: &str) -> String {
        sha256_bytes(label.as_bytes())
    }

    /// Evidence of one unit built from named inputs, with the identity computed as the engine does.
    fn index_evidence(
        inputs: &[(&str, &str, &str)],
        toolchain: &str,
        coverage: &str,
        commit_bound: bool,
    ) -> Value {
        let digest = index_digest("unit-key");
        let list: Vec<EvidenceInput> = inputs
            .iter()
            .map(|(kind, path, oid)| EvidenceInput {
                kind: (*kind).to_owned(),
                path: (*path).to_owned(),
                oid: (*oid).to_owned(),
            })
            .collect();
        let commit = commit_bound.then_some("commit-one");
        json!({
            "identity": evidence_identity(&digest, &list, commit),
            "unit_key": {"package": "alpha"},
            "unit_key_digest": digest,
            "inputs": list.iter().map(|input| json!({
                "kind": input.kind, "path": input.path, "oid": input.oid,
            })).collect::<Vec<_>>(),
            "exclusions": [],
            "input_coverage": coverage,
            "commit_bound": commit_bound,
            "scan_rule_version": SCAN_RULE_VERSION,
            "tested_commit": "commit-one",
            "tested_tree": "tree-one",
            "build_id": "build-one",
            "binary_hash": "binary-one",
            "toolchain_identity": toolchain,
        })
    }

    fn index_inputs(tree: &str, env: &str) -> Vec<(&'static str, &'static str, String)> {
        vec![
            ("package-tree", "crates/alpha", tree.to_owned()),
            ("env", "GAL_FLAG", env.to_owned()),
        ]
    }

    fn index_make(tree: &str, env: &str, toolchain: &str) -> Value {
        let owned = index_inputs(tree, env);
        let borrowed: Vec<(&str, &str, &str)> = owned
            .iter()
            .map(|(kind, path, oid)| (*kind, *path, oid.as_str()))
            .collect();
        index_evidence(&borrowed, toolchain, "established", false)
    }

    /// A lookup that answers from the evidence of the unit being queried, with the path trees
    /// overridden by `trees`.
    fn index_lookup<'a>(
        current: &'a Value,
        trees: &'a [(&'a str, &'a str)],
    ) -> impl Fn(&str, &str) -> Option<String> + 'a {
        move |kind, path| {
            if let Some((_, oid)) = trees.iter().find(|(name, _)| *name == path) {
                return Some((*oid).to_owned());
            }
            current["inputs"]
                .as_array()?
                .iter()
                .find(|input| {
                    input["kind"].as_str() == Some(kind) && input["path"].as_str() == Some(path)
                })
                .and_then(|input| input["oid"].as_str().map(str::to_owned))
        }
    }

    fn index_origin<'a>(run_record: &'a Path, time: &'a str) -> Origin<'a> {
        Origin {
            run_record,
            unit_id: "unit-1",
            record_time: time,
            stdout: "out",
            stderr: "err",
        }
    }

    fn index_put(dir: &Path, evidence: &Value, time: &str) -> PathBuf {
        let record = dir.join("runs").join("one").join("run.json");
        match index_write(dir, evidence, "passed", &index_origin(&record, time)).unwrap() {
            Written::Created(path) => path,
            other => panic!("not created: {other:?}"),
        }
    }

    fn index_entry_path(dir: &Path, evidence: &Value) -> PathBuf {
        dir.join(evidence["unit_key_digest"].as_str().unwrap())
            .join(format!("{}.json", evidence["identity"].as_str().unwrap()))
    }

    fn index_ask(dir: &Path, current: &Value, trees: &[(&str, &str)]) -> UnitQuery {
        index_query(dir, current, &index_lookup(current, trees), PASSED)
    }

    #[test]
    fn index_entry_sits_under_the_unit_key_digest_in_a_file_named_by_the_identity() {
        let dir = TempDir::new().unwrap();
        let evidence = index_make("tree-a", "set:1", TOOLCHAIN);
        let path = index_put(dir.path(), &evidence, "2026-01-01T00:00:00.000Z");
        assert_eq!(path, index_entry_path(dir.path(), &evidence));
        let entry: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for field in [
            "identity",
            "unit_key",
            "inputs",
            "exclusions",
            "input_coverage",
            "scan_rule_version",
            "record_time",
            "tested_commit",
            "tested_tree",
            "build_id",
            "binary_hash",
            "toolchain_identity",
            "output",
            "run_record",
        ] {
            assert!(!entry[field].is_null(), "missing {field}");
        }
    }

    #[test]
    fn index_existing_entry_is_never_rewritten() {
        let dir = TempDir::new().unwrap();
        let evidence = index_make("tree-a", "set:1", TOOLCHAIN);
        let path = index_put(dir.path(), &evidence, "2026-01-01T00:00:00.000Z");
        let before = std::fs::read_to_string(&path).unwrap();
        let record = dir.path().join("runs").join("two").join("run.json");
        let again = index_write(
            dir.path(),
            &evidence,
            "passed",
            &index_origin(&record, "2026-02-02T00:00:00.000Z"),
        )
        .unwrap();
        assert_eq!(again, Written::Existing);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let leftovers = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary file stays behind");
    }

    #[test]
    fn index_failed_result_writes_no_entry() {
        let dir = TempDir::new().unwrap();
        let evidence = index_make("tree-a", "set:1", TOOLCHAIN);
        let record = dir.path().join("run.json");
        let written =
            index_write(dir.path(), &evidence, "failed", &index_origin(&record, "t")).unwrap();
        assert_eq!(written, Written::Skipped("not-passed"));
        assert!(!index_entry_path(dir.path(), &evidence).exists());
    }

    #[test]
    fn index_timed_out_result_writes_no_entry() {
        let dir = TempDir::new().unwrap();
        let evidence = index_make("tree-a", "set:1", TOOLCHAIN);
        let record = dir.path().join("run.json");
        for status in ["timeout", "interrupted", "invalidated"] {
            let written =
                index_write(dir.path(), &evidence, status, &index_origin(&record, "t")).unwrap();
            assert_eq!(written, Written::Skipped("not-passed"), "{status}");
        }
        assert!(!index_entry_path(dir.path(), &evidence).exists());
        let written =
            index_write(dir.path(), &evidence, SKIPPED, &index_origin(&record, "t")).unwrap();
        let skipped = index_entry_path(dir.path(), &evidence).with_extension("skipped.json");
        assert_eq!(written, Written::Created(skipped));
    }

    #[test]
    fn index_result_without_an_identity_writes_no_entry() {
        let dir = TempDir::new().unwrap();
        let mut evidence = index_make("tree-a", "set:1", TOOLCHAIN);
        evidence["identity"] = Value::Null;
        let record = dir.path().join("run.json");
        let written =
            index_write(dir.path(), &evidence, "passed", &index_origin(&record, "t")).unwrap();
        assert_eq!(written, Written::Skipped(MISS_NO_IDENTITY));
        assert!(!dir
            .path()
            .join(evidence["unit_key_digest"].as_str().unwrap())
            .exists());
    }

    #[test]
    fn index_query_of_a_unit_without_an_identity_reports_no_identity_first() {
        let dir = TempDir::new().unwrap();
        let stored = index_make("tree-a", "set:1", TOOLCHAIN);
        index_put(dir.path(), &stored, "2026-01-01T00:00:00.000Z");
        let mut current = stored.clone();
        current["identity"] = Value::Null;
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_NO_IDENTITY)
        );
    }

    #[test]
    fn index_unit_with_no_entry_reports_no_record() {
        let dir = TempDir::new().unwrap();
        let current = index_make("tree-a", "set:1", TOOLCHAIN);
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_NO_RECORD)
        );
    }

    #[test]
    fn index_hit_cites_the_original_result_with_every_citation_field() {
        let dir = TempDir::new().unwrap();
        let stored = index_make("tree-a", "set:1", TOOLCHAIN);
        index_put(dir.path(), &stored, "2026-01-01T00:00:00.000Z");
        let mut current = stored.clone();
        current["tested_commit"] = json!("commit-two");
        let UnitQuery::Hit(citation) = index_ask(dir.path(), &current, &[]) else {
            panic!("expected a hit");
        };
        assert_eq!(citation["original_tested_commit"], "commit-one");
        assert_eq!(citation["applicable_commit"], "commit-two");
        assert_eq!(citation["original_build_id"], "build-one");
        assert_eq!(citation["original_binary_hash"], "binary-one");
        assert!(citation["original_run_record"]
            .as_str()
            .unwrap()
            .ends_with("run.json"));
        assert_eq!(citation["decision_basis"], DECISION_BASIS);
    }

    #[test]
    fn index_candidate_is_the_entry_whose_recomputed_identity_is_equal() {
        let dir = TempDir::new().unwrap();
        let old = index_make("tree-old", "set:1", TOOLCHAIN);
        let new = index_make("tree-new", "set:1", TOOLCHAIN);
        index_put(dir.path(), &old, "2026-01-01T00:00:00.000Z");
        index_put(dir.path(), &new, "2026-03-03T00:00:00.000Z");
        let digest = old["unit_key_digest"].as_str().unwrap();
        assert_eq!(
            std::fs::read_dir(dir.path().join(digest)).unwrap().count(),
            2
        );
        // The tested tree now holds the old tree of the package again, so only the older entry
        // recomputes to its own identity, although the unit is asked with a different identity.
        let current = index_make("tree-other", "set:1", TOOLCHAIN);
        let trees = [("crates/alpha", "tree-old")];
        let UnitQuery::Hit(citation) = index_ask(dir.path(), &current, &trees) else {
            panic!("expected a hit");
        };
        assert_eq!(citation["identity"], old["identity"]);
        let trees = [("crates/alpha", "tree-third")];
        assert_eq!(
            index_ask(dir.path(), &current, &trees),
            UnitQuery::Miss(MISS_INPUT_CHANGED)
        );
    }

    #[test]
    fn index_entry_of_another_scan_rule_version_is_not_a_candidate() {
        let dir = TempDir::new().unwrap();
        let mut stored = index_make("tree-a", "set:1", TOOLCHAIN);
        stored["scan_rule_version"] = json!(SCAN_RULE_VERSION + 1);
        index_put(dir.path(), &stored, "2026-01-01T00:00:00.000Z");
        let current = index_make("tree-a", "set:1", TOOLCHAIN);
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_INPUT_CHANGED)
        );
    }

    #[test]
    fn index_rewritten_entry_reports_record_corrupt() {
        let dir = TempDir::new().unwrap();
        let stored = index_make("tree-a", "set:1", TOOLCHAIN);
        let path = index_put(dir.path(), &stored, "2026-01-01T00:00:00.000Z");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("build-one", "build-forged")).unwrap();
        assert_eq!(
            index_ask(dir.path(), &stored, &[]),
            UnitQuery::Miss(MISS_RECORD_CORRUPT)
        );
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(
            index_ask(dir.path(), &stored, &[]),
            UnitQuery::Miss(MISS_RECORD_CORRUPT)
        );
    }

    #[test]
    fn index_changed_output_of_the_original_run_reports_output_mismatch() {
        let dir = TempDir::new().unwrap();
        let stored = index_make("tree-a", "set:1", TOOLCHAIN);
        let path = index_put(dir.path(), &stored, "2026-01-01T00:00:00.000Z");
        let entry: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let run_dir = Path::new(entry["run_record"].as_str().unwrap())
            .parent()
            .unwrap()
            .to_path_buf();
        let unit_dir = run_dir.join("units").join("unit-1");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::write(unit_dir.join("stdout.log"), "out").unwrap();
        std::fs::write(unit_dir.join("stderr.log"), "err").unwrap();
        assert!(matches!(
            index_ask(dir.path(), &stored, &[]),
            UnitQuery::Hit(_)
        ));
        std::fs::write(unit_dir.join("stdout.log"), "rewritten").unwrap();
        assert_eq!(
            index_ask(dir.path(), &stored, &[]),
            UnitQuery::Miss(MISS_OUTPUT_MISMATCH)
        );
        std::fs::remove_dir_all(&run_dir).unwrap();
        assert!(matches!(
            index_ask(dir.path(), &stored, &[]),
            UnitQuery::Hit(_)
        ));
    }

    #[test]
    fn index_toolchain_environment_and_inputs_together_report_toolchain_changed() {
        let dir = TempDir::new().unwrap();
        index_put(
            dir.path(),
            &index_make("tree-a", "set:1", TOOLCHAIN),
            "2026-01-01T00:00:00.000Z",
        );
        let current = index_make("tree-b", "set:2", "toolchain-two");
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_TOOLCHAIN_CHANGED)
        );
    }

    #[test]
    fn index_environment_and_inputs_together_report_environment_changed() {
        let dir = TempDir::new().unwrap();
        index_put(
            dir.path(),
            &index_make("tree-a", "set:1", TOOLCHAIN),
            "2026-01-01T00:00:00.000Z",
        );
        let current = index_make("tree-b", "set:2", TOOLCHAIN);
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_ENVIRONMENT_CHANGED)
        );
    }

    #[test]
    fn index_newest_entry_with_unestablished_coverage_reports_coverage_unestablished() {
        let dir = TempDir::new().unwrap();
        let owned = index_inputs("tree-a", "set:1");
        let mut inputs: Vec<(&str, &str, &str)> = owned
            .iter()
            .map(|(kind, path, oid)| (*kind, *path, oid.as_str()))
            .collect();
        inputs.push(("whole-tree", "", "whole-a"));
        index_put(
            dir.path(),
            &index_evidence(&inputs, TOOLCHAIN, "unestablished", false),
            "2026-01-01T00:00:00.000Z",
        );
        let current = index_make("tree-b", "set:1", TOOLCHAIN);
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_COVERAGE_UNESTABLISHED)
        );
    }

    #[test]
    fn index_miss_reason_compares_against_the_newest_entry_only() {
        let dir = TempDir::new().unwrap();
        index_put(
            dir.path(),
            &index_make("tree-a", "set:1", "toolchain-old"),
            "2026-01-01T00:00:00.000Z",
        );
        index_put(
            dir.path(),
            &index_make("tree-c", "set:1", TOOLCHAIN),
            "2026-05-05T00:00:00.000Z",
        );
        let current = index_make("tree-d", "set:1", TOOLCHAIN);
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_INPUT_CHANGED)
        );
    }

    #[test]
    fn index_miss_reasons_follow_the_fixed_order() {
        let dir = TempDir::new().unwrap();
        let stored = index_make("tree-a", "set:1", TOOLCHAIN);
        let path = index_put(dir.path(), &stored, "2026-01-01T00:00:00.000Z");
        let entry: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let run_dir = Path::new(entry["run_record"].as_str().unwrap())
            .parent()
            .unwrap()
            .to_path_buf();
        let unit_dir = run_dir.join("units").join("unit-1");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::write(unit_dir.join("stdout.log"), "changed").unwrap();
        std::fs::write(unit_dir.join("stderr.log"), "err").unwrap();
        // An output mismatch beats a toolchain change.
        let mut current = index_make("tree-a", "set:1", TOOLCHAIN);
        current["toolchain_identity"] = json!("toolchain-two");
        assert_eq!(
            index_ask(dir.path(), &current, &[]),
            UnitQuery::Miss(MISS_OUTPUT_MISMATCH)
        );
        // A corrupt entry of the same identity beats an output mismatch.
        let other = dir.path().join(stored["unit_key_digest"].as_str().unwrap());
        std::fs::write(
            other.join(format!("{}.json", stored["identity"].as_str().unwrap())),
            "{}",
        )
        .unwrap();
        assert_eq!(
            index_ask(dir.path(), &stored, &[]),
            UnitQuery::Miss(MISS_RECORD_CORRUPT)
        );
        // No identity beats everything else.
        let mut nothing = stored.clone();
        nothing["identity"] = Value::Null;
        assert_eq!(
            index_ask(dir.path(), &nothing, &[]),
            UnitQuery::Miss(MISS_NO_IDENTITY)
        );
    }

    #[test]
    fn index_commit_bound_entry_recomputes_with_the_current_commit() {
        let dir = TempDir::new().unwrap();
        let owned = index_inputs("tree-a", "set:1");
        let borrowed: Vec<(&str, &str, &str)> = owned
            .iter()
            .map(|(kind, path, oid)| (*kind, *path, oid.as_str()))
            .collect();
        let stored = index_evidence(&borrowed, TOOLCHAIN, "established", true);
        index_put(dir.path(), &stored, "2026-01-01T00:00:00.000Z");
        assert!(matches!(
            index_ask(dir.path(), &stored, &[]),
            UnitQuery::Hit(_)
        ));
        let mut later = stored.clone();
        later["tested_commit"] = json!("commit-two");
        assert_eq!(
            index_ask(dir.path(), &later, &[]),
            UnitQuery::Miss(MISS_INPUT_CHANGED)
        );
    }

    #[test]
    fn index_record_run_skips_cited_and_failed_units() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success());
        };
        run(&["init", "-q"]);
        let unit = |id: &str, status: &str| UnitResult {
            unit_id: id.to_owned(),
            admission_seq: 0,
            start: String::new(),
            end: String::new(),
            status: status.to_owned(),
            elapsed_ms: 0,
            build_id: None,
            stdout: "out".to_owned(),
            stderr: String::new(),
        };
        let first = index_make("tree-a", "set:1", TOOLCHAIN);
        let second = index_make("tree-b", "set:1", TOOLCHAIN);
        let third = index_make("tree-c", "set:1", TOOLCHAIN);
        let mut evidence = BTreeMap::new();
        evidence.insert("one".to_owned(), first.clone());
        evidence.insert("two".to_owned(), second.clone());
        evidence.insert("three".to_owned(), third.clone());
        let units = [
            unit("one", "passed"),
            unit("two", "failed"),
            unit("three", "passed"),
        ];
        let created = index_record_run(root, &root.join("run.json"), &units, &evidence, &|id| {
            id == "three"
        })
        .unwrap();
        assert_eq!(created, 1);
        let base = index_dir(root).unwrap();
        assert!(index_entry_path(&base, &first).exists());
        assert!(!index_entry_path(&base, &second).exists());
        assert!(!index_entry_path(&base, &third).exists());
    }

    #[test]
    fn index_carried_unit_of_a_record_writes_no_entry() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let record = root.join("run.json");
        std::fs::write(
            &record,
            json!({"units": [
                {"unit_id": "unit-001", "status": "passed"},
                {"unit_id": "carried-001", "status": "passed", "carried_from": "first/run.json"},
            ]})
            .to_string(),
        )
        .unwrap();
        let ran = index_make("tree-a", "set:1", TOOLCHAIN);
        let carried = index_make("tree-b", "set:1", TOOLCHAIN);
        let evidence = BTreeMap::from([
            ("unit-001".to_owned(), ran.clone()),
            ("carried-001".to_owned(), carried.clone()),
        ]);
        let units = ["unit-001", "carried-001"].map(|id| UnitResult {
            unit_id: id.to_owned(),
            admission_seq: 0,
            start: String::new(),
            end: String::new(),
            status: "passed".to_owned(),
            elapsed_ms: 0,
            build_id: None,
            stdout: "out".to_owned(),
            stderr: String::new(),
        });
        let created = index_record_run(root, &record, &units, &evidence, &|_| false).unwrap();
        assert_eq!(created, 1);
        let base = index_dir(root).unwrap();
        assert!(index_entry_path(&base, &ran).exists());
        assert!(!index_entry_path(&base, &carried).exists());
    }

    const SET_TREE: (&str, &str, &str) = ("package-tree", "crates/alpha", "tree-a");
    const SET_FLAG: (&str, &str, &str) = ("env", "GAL_FLAG", "set:1");
    const SET_EXTRA: (&str, &str, &str) = ("env", "GAL_EXTRA", "set:2");
    const SET_FILE: (&str, &str, &str) = ("external-file", "data/input.txt", "blob-a");

    /// Stores one entry built from `stored` and asks for a unit built from `current`. Every
    /// stored input stays readable, so a changed input set is not hidden by a failed lookup.
    fn ask_across_input_sets(
        stored: &[(&str, &str, &str)],
        current: &[(&str, &str, &str)],
    ) -> UnitQuery {
        let dir = TempDir::new().unwrap();
        let entry = index_evidence(stored, TOOLCHAIN, "established", false);
        index_put(dir.path(), &entry, "2026-01-01T00:00:00.000Z");
        let asked = index_evidence(current, TOOLCHAIN, "established", false);
        let readable: Vec<(&str, &str)> =
            stored.iter().map(|(_, path, oid)| (*path, *oid)).collect();
        index_ask(dir.path(), &asked, &readable)
    }

    #[test]
    fn index_input_set_extra_environment_variable_reports_environment_changed() {
        assert_eq!(
            ask_across_input_sets(&[SET_TREE, SET_FLAG], &[SET_TREE, SET_FLAG, SET_EXTRA]),
            UnitQuery::Miss(MISS_ENVIRONMENT_CHANGED)
        );
    }

    #[test]
    fn index_input_set_missing_environment_variable_reports_environment_changed() {
        assert_eq!(
            ask_across_input_sets(&[SET_TREE, SET_FLAG, SET_EXTRA], &[SET_TREE, SET_FLAG]),
            UnitQuery::Miss(MISS_ENVIRONMENT_CHANGED)
        );
    }

    #[test]
    fn index_input_set_other_kind_or_path_difference_reports_input_set_changed() {
        let moved = ("package-tree", "crates/beta", "tree-a");
        let retyped = ("external-tree", "crates/alpha", "tree-a");
        for current in [
            vec![SET_TREE, SET_FILE, SET_FLAG],
            vec![SET_FLAG],
            vec![moved, SET_FLAG],
            vec![retyped, SET_FLAG],
        ] {
            assert_eq!(
                ask_across_input_sets(&[SET_TREE, SET_FLAG], &current),
                UnitQuery::Miss(MISS_INPUT_SET_CHANGED),
                "{current:?}"
            );
        }
    }

    #[test]
    fn index_input_set_environment_and_other_differences_report_environment_changed() {
        assert_eq!(
            ask_across_input_sets(
                &[SET_TREE, SET_FLAG],
                &[SET_TREE, SET_FILE, SET_FLAG, SET_EXTRA]
            ),
            UnitQuery::Miss(MISS_ENVIRONMENT_CHANGED)
        );
    }

    #[test]
    fn index_input_set_equal_sets_and_oids_hit() {
        assert!(matches!(
            ask_across_input_sets(&[SET_TREE, SET_FLAG], &[SET_FLAG, SET_TREE]),
            UnitQuery::Hit(_)
        ));
    }

    fn put_status_entry(dir: &Path, evidence: &Value, status: &str) -> PathBuf {
        let record = dir.join("runs").join(status).join("run.json");
        let origin = index_origin(&record, "2026-01-01T00:00:00.000Z");
        match index_write(dir, evidence, status, &origin).unwrap() {
            Written::Created(path) => path,
            other => panic!("not created: {other:?}"),
        }
    }

    fn forge_entry_status(path: &Path, status: &str) {
        let mut entry: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        entry["status"] = json!(status);
        entry["entry_sha256"] = json!(entry_digest(&entry));
        std::fs::write(path, entry.to_string()).unwrap();
    }

    #[test]
    fn index_skipped_result_takes_its_own_file_beside_the_passed_entry() {
        let dir = TempDir::new().unwrap();
        let evidence = index_make("tree-a", "set:1", TOOLCHAIN);
        let passed = put_status_entry(dir.path(), &evidence, PASSED);
        let passed_text = std::fs::read_to_string(&passed).unwrap();
        let skipped = put_status_entry(dir.path(), &evidence, SKIPPED);
        let identity = evidence["identity"].as_str().unwrap();
        let folder = dir.path().join(index_digest("unit-key"));
        assert_eq!(skipped, folder.join(format!("{identity}.skipped.json")));
        assert_eq!(passed, folder.join(format!("{identity}.json")));
        assert_eq!(std::fs::read_to_string(&passed).unwrap(), passed_text);
        assert!(passed.is_file() && skipped.is_file());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    }

    #[test]
    fn index_skipped_suffix_must_agree_with_the_entry_status() {
        let dir = TempDir::new().unwrap();
        let evidence = index_make("tree-a", "set:1", TOOLCHAIN);
        let skipped = put_status_entry(dir.path(), &evidence, SKIPPED);
        let folder = skipped.parent().unwrap();
        let digest = index_digest("unit-key");
        assert!(matches!(
            load_entries(folder, &digest).as_slice(),
            [Loaded::Valid(_)]
        ));
        let ask = |wanted: &str| {
            index_query(dir.path(), &evidence, &index_lookup(&evidence, &[]), wanted)
        };
        assert!(matches!(ask(SKIPPED), UnitQuery::Hit(_)));
        forge_entry_status(&skipped, PASSED);
        assert!(matches!(
            load_entries(folder, &digest).as_slice(),
            [Loaded::Corrupt { .. }]
        ));
        assert_eq!(ask(SKIPPED), UnitQuery::Miss(MISS_RECORD_CORRUPT));
        std::fs::remove_file(&skipped).unwrap();
        let passed = put_status_entry(dir.path(), &evidence, PASSED);
        forge_entry_status(&passed, SKIPPED);
        assert!(matches!(
            load_entries(folder, &digest).as_slice(),
            [Loaded::Corrupt { .. }]
        ));
        assert_eq!(ask(PASSED), UnitQuery::Miss(MISS_RECORD_CORRUPT));
    }

    #[test]
    fn index_skipped_entry_never_serves_the_engine_reuse_before_a_launch() {
        use super::super::cargo_test_commands::{SelectionUnit, UnitKind};
        use super::super::dispatch::RegressionLimits;
        use super::super::test_engine_units::{unitrun_run_stage, UnitsRequest};
        let repo = TempDir::new().unwrap();
        let root = repo.path();
        std::fs::create_dir_all(root.join(".dev")).unwrap();
        std::fs::write(
            root.join(".dev/project.md"),
            "<!-- gal:authoritative-check -->\n```json\n{\"documentation\":{\"paths\":[\"docs/\"],\"command\":[\"git --version\"]}}\n```\n",
        )
        .unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"][..],
            &["commit", "-q", "-m", "base"][..],
        ] {
            let status = std::process::Command::new("git")
                .current_dir(root)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let selection = [SelectionUnit {
            id: "unit-001".to_owned(),
            kind: UnitKind::Command,
            package: None,
            selector: String::new(),
            filter: None,
            harness: Vec::new(),
            command: "git --version".to_owned(),
            bound_commit: None,
            reason: "documentation".to_owned(),
        }];
        let toolchain = super::super::finalize_scope::read_toolchain_identity(root).unwrap();
        let scope = TempDir::new().unwrap();
        let records = BTreeMap::new();
        let run_once = || {
            unitrun_run_stage(
                &UnitsRequest {
                    root,
                    scope_dir: scope.path(),
                    run_id: "reuse-run",
                    task: None,
                    prompt: None,
                    head: None,
                    selection: &selection,
                    working_copy: false,
                    target_triple: &toolchain.host,
                    toolchain: &toolchain.digest,
                    admission_start: 0,
                    heartbeat: std::time::Duration::from_secs(30),
                    limits: RegressionLimits::regression_default_limits(),
                    version_records: &records,
                    evidence_platform: Some((&toolchain.digest, &toolchain.host)),
                },
                &|_| {},
            )
        };
        let first = run_once();
        let evidence = first.evidence["unit-001"].clone();
        assert!(evidence["identity"].is_string(), "{evidence}");
        let base = index_dir(root).unwrap();
        put_status_entry(&base, &evidence, SKIPPED);
        let beside_skipped = run_once();
        assert!(beside_skipped.citations.is_empty());
        assert!(beside_skipped.misses.contains_key("unit-001"));
        assert!(beside_skipped.units[0].stdout.contains("git version"));
        put_status_entry(&base, &evidence, PASSED);
        let beside_passed = run_once();
        assert!(beside_passed.citations.contains_key("unit-001"));
    }
}
