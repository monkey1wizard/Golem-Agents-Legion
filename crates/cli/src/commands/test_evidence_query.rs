//! The task-level evidence query. It answers one question for a task: does the run record that the
//! `test-run.current.json` pointer names still stand on the tree of a given commit. The query
//! passes when the record exists, carries the current contract digest, has no issue, holds at
//! least one evidence unit, and every unit identity in it hits the shared evidence index on
//! that tree.
//!
//! The engine also calls it before the build, for the unit list that the previous run recorded.

use super::cargo_test_commands::SelectionUnit;
use super::dispatch::resolve_receipt_path;
use super::test_engine::UnitResult;
use super::test_engine_build::{ebuild_git, NON_COMPILE_PATHS};
use super::test_evidence::evidence_environment;
use super::test_evidence_index::{
    index_dir, index_original_output, index_query, TreeLookup, UnitQuery, MISS_NO_IDENTITY,
    MISS_NO_RECORD, PASSED, SKIPPED,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const RUN_POINTER: &str = "test-run.current.json";
/// Top-level directories that the repo shared tree leaves out because package trees cover them.
const SHARED_TREE_EXCLUDED_DIRS: [&str; 1] = ["crates"];
/// Input classes that the query can read again on the queried tree or from the current process.
const REREAD_KINDS: [&str; 8] = [
    "package-tree",
    "external-tree",
    "external-file",
    "script-tree",
    "script-file",
    "anchor-tree",
    "anchor-file",
    "script-env",
];

/// Why the task-level query does not pass. The first condition that holds is the one reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskQueryMiss {
    /// The pointer or the run record it names does not exist.
    NoRunRecord,
    /// The record has no contract digest, or a unit entry has no identity field.
    RecordOutdated,
    ContractChanged,
    IssuesPresent,
    NoEvidenceUnits,
    UnitMiss {
        unit_id: String,
        unit_key: String,
        reason: &'static str,
    },
}

impl TaskQueryMiss {
    /// The closed reason name, followed by the unit key and the unit reason for a unit miss.
    pub(crate) fn task_miss_reason_text(&self) -> String {
        match self {
            TaskQueryMiss::NoRunRecord => "no-run-record".to_owned(),
            TaskQueryMiss::RecordOutdated => "record-outdated".to_owned(),
            TaskQueryMiss::ContractChanged => "contract-changed".to_owned(),
            TaskQueryMiss::IssuesPresent => "issues-present".to_owned(),
            TaskQueryMiss::NoEvidenceUnits => "no-evidence-units".to_owned(),
            TaskQueryMiss::UnitMiss {
                unit_id,
                unit_key,
                reason,
            } => format!("unit-miss: unit {unit_id} key {unit_key} reason {reason}"),
        }
    }
}

/// One unit of the queried record that the shared index served.
#[derive(Debug, Clone)]
pub(crate) struct CitedUnit {
    pub(crate) unit_id: String,
    pub(crate) case: Option<String>,
    /// The status that the record and the cited entry share.
    pub(crate) status: &'static str,
    /// The evidence of the unit on the queried tree.
    pub(crate) evidence: Value,
    pub(crate) citation: Value,
}

pub(crate) struct TaskQueryRequest<'a> {
    pub(crate) root: &'a Path,
    pub(crate) prompt: &'a Path,
    pub(crate) task: &'a str,
    /// The tree is derived from this commit, and commit-bound units use it directly.
    pub(crate) commit: &'a str,
}

/// Runs the whole task-level query. `Ok` lists the citation of every unit of the record.
pub(crate) fn query_task_evidence(
    request: &TaskQueryRequest,
) -> Result<Vec<CitedUnit>, TaskQueryMiss> {
    let record = query_checked_record(request)?;
    query_cite_units(request, &record)
}

/// The query that runs before the build. It answers only when the record of the previous run is
/// for this task and selected the same units, and every one of its units hits.
pub(crate) fn query_prebuild_reuse(
    request: &TaskQueryRequest,
    selection: &[SelectionUnit],
) -> Option<Vec<CitedUnit>> {
    let record = query_checked_record(request).ok()?;
    if record["task"].as_str() != Some(request.task)
        || !query_selection_matches(&record["selection"], selection)
    {
        return None;
    }
    query_cite_units(request, &record).ok()
}

/// The units of a run record that carry evidence. Listing results carry none.
fn query_record_units(record: &Value) -> Vec<&Value> {
    record["units"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|unit| {
            !unit["unit_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("list-"))
        })
        .collect()
}

/// Reads the pointer and the record, then applies the conditions that precede the unit queries.
fn query_checked_record(request: &TaskQueryRequest) -> Result<Value, TaskQueryMiss> {
    let pointer_path = resolve_receipt_path(Some(request.prompt), Some(request.task), RUN_POINTER)
        .map_err(|_| TaskQueryMiss::NoRunRecord)?;
    let pointer: Value = std::fs::read(request.root.join(pointer_path))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(TaskQueryMiss::NoRunRecord)?;
    let record_path = pointer["run"].as_str().ok_or(TaskQueryMiss::NoRunRecord)?;
    let record_path =
        query_confined_record_path(request.root, record_path).ok_or(TaskQueryMiss::NoRunRecord)?;
    let text = std::fs::read_to_string(record_path).map_err(|_| TaskQueryMiss::NoRunRecord)?;
    let record: Value = serde_json::from_str(&text).map_err(|_| TaskQueryMiss::RecordOutdated)?;
    let recorded = record["contract_digest"]
        .as_str()
        .ok_or(TaskQueryMiss::RecordOutdated)?
        .to_owned();
    if !record["units"].is_array() || !record["issues"].is_array() {
        return Err(TaskQueryMiss::RecordOutdated);
    }
    let without_identity = query_record_units(&record).into_iter().any(|unit| {
        !unit["evidence"]
            .as_object()
            .is_some_and(|evidence| evidence.contains_key("identity"))
    });
    if without_identity {
        return Err(TaskQueryMiss::RecordOutdated);
    }
    query_unchanged_contract(request, &record, &recorded)?;
    if record["issues"]
        .as_array()
        .is_some_and(|issues| !issues.is_empty())
    {
        return Err(TaskQueryMiss::IssuesPresent);
    }
    Ok(record)
}

/// Compares the recorded digest with the prompt on disk. A record with a task digest is judged
/// for the task that it names, which a probe copy keeps although it is queried by another name.
fn query_unchanged_contract(
    request: &TaskQueryRequest,
    record: &Value,
    prompt_digest: &str,
) -> Result<(), TaskQueryMiss> {
    let by_task = match record["task_contract_digest"].as_str() {
        Some(digest) => {
            let task = record["task"]
                .as_str()
                .ok_or(TaskQueryMiss::RecordOutdated)?;
            Some((digest, task))
        }
        None => None,
    };
    let prompt = std::fs::read_to_string(request.root.join(request.prompt))
        .map_err(|_| TaskQueryMiss::ContractChanged)?;
    let unchanged = match by_task {
        Some((digest, task)) => pipeline::task_spec::task_contract_digest(&prompt, task) == digest,
        None => pipeline::task_spec::immutable_task_digest(&prompt) == prompt_digest,
    };
    if unchanged {
        Ok(())
    } else {
        Err(TaskQueryMiss::ContractChanged)
    }
}

/// The canonical path of the record that a pointer names. Only a record under the canonical repo
/// root may be adopted, so both sides are resolved before they are compared.
fn query_confined_record_path(root: &Path, run: &str) -> Option<std::path::PathBuf> {
    let record = std::fs::canonicalize(root.join(run)).ok()?;
    let root = std::fs::canonicalize(root).ok()?;
    record.starts_with(&root).then_some(record)
}

/// The status that a recorded unit can be cited with. No other recorded status is ever cited.
fn query_citable_status(unit: &Value) -> Option<&'static str> {
    [PASSED, SKIPPED]
        .into_iter()
        .find(|status| unit["status"] == *status)
}

/// Queries every unit of the record on the tree of the requested commit.
fn query_cite_units(
    request: &TaskQueryRequest,
    record: &Value,
) -> Result<Vec<CitedUnit>, TaskQueryMiss> {
    let units = query_record_units(record);
    if units.is_empty() {
        return Err(TaskQueryMiss::NoEvidenceUnits);
    }
    let unit_miss = |unit: &Value, reason: &'static str| TaskQueryMiss::UnitMiss {
        unit_id: unit["unit_id"].as_str().unwrap_or_default().to_owned(),
        unit_key: unit["evidence"]["unit_key"].to_string(),
        reason,
    };
    let Some(dir) = index_dir(request.root) else {
        return Err(unit_miss(units[0], MISS_NO_RECORD));
    };
    let tree = ebuild_git(
        request.root,
        None,
        &["rev-parse", &format!("{}^{{tree}}", request.commit)],
    );
    let Ok(tree) = tree else {
        return Err(unit_miss(units[0], MISS_NO_IDENTITY));
    };
    let queried = query_tree_facts(request.root, request.commit, tree);
    let lookup_tree = TreeLookup::tree_lookup_at(request.root);
    let mut cited = Vec::new();
    for unit in units {
        let Some(status) = query_citable_status(unit) else {
            return Err(unit_miss(unit, MISS_NO_RECORD));
        };
        let current = query_refresh_evidence(&unit["evidence"], &queried);
        let lookup = |kind: &str, path: &str| lookup_tree.resolve_input_oid(&current, kind, path);
        match index_query(&dir, &current, &lookup, status) {
            UnitQuery::Hit(citation) => cited.push(CitedUnit {
                unit_id: unit["unit_id"].as_str().unwrap_or_default().to_owned(),
                case: unit["case"].as_str().map(str::to_owned),
                status,
                evidence: current,
                citation,
            }),
            UnitQuery::Miss(reason) => return Err(unit_miss(unit, reason)),
        }
    }
    Ok(cited)
}

/// What a recorded evidence is compared against: the tree of the queried commit and the platform
/// of this process.
struct QueriedTree {
    commit: String,
    tree: String,
    shared: Option<String>,
    platform: Option<(String, String)>,
    environment: BTreeMap<String, String>,
}

/// The facts of `tree`, the tree of `commit`, and of this process.
fn query_tree_facts(root: &Path, commit: &str, tree: String) -> QueriedTree {
    QueriedTree {
        commit: commit.to_owned(),
        shared: query_shared_tree_oid(root, &tree).ok(),
        tree,
        platform: super::finalize_scope::read_toolchain_identity(root)
            .ok()
            .map(|identity| (identity.digest, identity.host)),
        environment: evidence_environment(std::env::vars()),
    }
}

/// Whether an earlier pass of one case still stands.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CaseReuse {
    /// The citation of the shared index entry that serves the case.
    Hit(Value),
    /// The named reason of the miss.
    Miss(&'static str),
}

/// The miss reason of a query that names no prompt, so it has no test runs to search.
const MISS_NO_PLAN_SCOPE: &str = "no plan scope";

/// For each package and case, takes the newest passed unit that ran it among the test runs of the
/// scope of `prompt`, then asks the shared index whether that pass stands on the tree of `commit`.
/// The result has one entry for each of `cases`, in their order, also for a repeated one. Each run
/// record is read once for all of them. Without a prompt nothing is searched and all miss.
pub(crate) fn query_case_reuse(
    root: &Path,
    prompt: Option<&Path>,
    commit: &str,
    cases: &[(String, String)],
) -> Vec<CaseReuse> {
    let all_missed = |reason| vec![CaseReuse::Miss(reason); cases.len()];
    let Some(prompt) = prompt else {
        return all_missed(MISS_NO_PLAN_SCOPE);
    };
    if cases.is_empty() {
        return Vec::new();
    }
    let recorded = query_newest_case_passes(root, prompt, cases);
    let Some(dir) = index_dir(root) else {
        return all_missed(MISS_NO_RECORD);
    };
    let revision = format!("{commit}^{{tree}}");
    let Ok(tree) = ebuild_git(root, None, &["rev-parse", &revision]) else {
        return all_missed(MISS_NO_IDENTITY);
    };
    let queried = query_tree_facts(root, commit, tree);
    let lookup_tree = TreeLookup::tree_lookup_at(root);
    cases
        .iter()
        .map(|case| {
            let Some(evidence) = recorded.get(case) else {
                return CaseReuse::Miss(MISS_NO_RECORD);
            };
            let current = query_refresh_evidence(evidence, &queried);
            let lookup =
                |kind: &str, path: &str| lookup_tree.resolve_input_oid(&current, kind, path);
            match index_query(&dir, &current, &lookup, PASSED) {
                UnitQuery::Hit(citation) => CaseReuse::Hit(citation),
                UnitQuery::Miss(reason) => CaseReuse::Miss(reason),
            }
        })
        .collect()
}

/// The recorded evidence of the newest passed unit of each wanted package and case.
fn query_newest_case_passes(
    root: &Path,
    prompt: &Path,
    cases: &[(String, String)],
) -> BTreeMap<(String, String), Value> {
    let runs = super::test_engine::run_dir_for(root, Some(prompt), "");
    let mut names: Vec<String> = std::fs::read_dir(&runs)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("run-"))
        .collect();
    // A run id starts with its start time, so the newest one sorts last.
    names.sort_unstable_by(|left, right| right.cmp(left));
    let mut wanted: BTreeSet<&(String, String)> = cases.iter().collect();
    let mut found = BTreeMap::new();
    for name in names {
        if wanted.is_empty() {
            break;
        }
        let Ok(text) = std::fs::read_to_string(runs.join(name).join("run.json")) else {
            continue;
        };
        if !wanted.iter().any(|(_, case)| text.contains(case.as_str())) {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let selection: Vec<SelectionUnit> = record["selection"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(SelectionUnit::from_json)
            .collect();
        for unit in query_record_units(&record) {
            if unit["status"] != PASSED {
                continue;
            }
            let id = unit["unit_id"].as_str().unwrap_or_default();
            let owner = super::test_engine_selection::selection_previous_owner(&selection, id);
            let package = selection
                .iter()
                .find(|entry| Some(entry.id.as_str()) == owner)
                .and_then(|entry| entry.package.clone());
            let (Some(package), Some(case)) = (package, unit["case"].as_str()) else {
                continue;
            };
            let key = (package, case.to_owned());
            if wanted.remove(&key) {
                found.insert(key, unit["evidence"].clone());
            }
        }
    }
    found
}

/// The recorded evidence of a unit with every input that depends on the tested tree or on the
/// process read again for the queried tree. An input that cannot be read again leaves the unit
/// without an identity, so it never hits.
fn query_refresh_evidence(recorded: &Value, queried: &QueriedTree) -> Value {
    let mut current = recorded.clone();
    current["tested_commit"] = json!(queried.commit);
    current["tested_tree"] = json!(queried.tree);
    let mut readable = true;
    let mut inputs: Vec<Value> = Vec::new();
    for input in recorded["inputs"].as_array().into_iter().flatten() {
        let kind = input["kind"].as_str().unwrap_or_default();
        let path = input["path"].as_str().unwrap_or_default();
        let mut input = input.clone();
        match (kind, path) {
            ("env", _) => continue,
            ("whole-tree", _) => input["oid"] = json!(queried.tree),
            ("shared-tree", _) => match &queried.shared {
                Some(shared) => input["oid"] = json!(shared),
                None => readable = false,
            },
            ("platform", "toolchain") => match &queried.platform {
                Some((toolchain, _)) => input["oid"] = json!(toolchain),
                None => readable = false,
            },
            ("platform", "target-triple") => match &queried.platform {
                Some((_, triple)) => input["oid"] = json!(triple),
                None => readable = false,
            },
            ("platform", _) => {}
            (other, _) => readable &= REREAD_KINDS.contains(&other),
        }
        inputs.push(input);
    }
    inputs.extend(
        queried.environment.iter().map(
            |(name, value)| json!({"kind": "env", "path": name, "oid": format!("set:{value}")}),
        ),
    );
    current["inputs"] = json!(inputs);
    if let Some((toolchain, _)) = &queried.platform {
        current["toolchain_identity"] = json!(toolchain);
    }
    if !readable {
        current["identity"] = Value::Null;
    }
    current
}

/// The repo shared tree of `tree`: the tree minus the package trees and the closed non-compile
/// input list. It is computed the way the evidence of a unit computes it.
fn query_shared_tree_oid(root: &Path, tree: &str) -> Result<String, String> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let index = std::env::temp_dir().join(format!(
        "gal-evidence-query-{}-{nanos}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        ebuild_git(root, Some(&index), &["read-tree", tree])?;
        for path in SHARED_TREE_EXCLUDED_DIRS
            .iter()
            .chain(NON_COMPILE_PATHS.iter())
        {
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

/// One selection item as the compare sees it: kind, package, target selector and filter argv.
/// Reason, order and unit id are left out.
fn query_selection_key(item: &Value) -> String {
    let kind = item["kind"].as_str().unwrap_or_default();
    let command = if kind == "command" {
        item["command"].clone()
    } else {
        Value::Null
    };
    json!([
        kind,
        item["package"],
        item["selector"],
        item["filter"],
        item["harness"],
        command
    ])
    .to_string()
}

/// True when the recorded selection and the current one are the same set of items.
pub(crate) fn query_selection_matches(recorded: &Value, current: &[SelectionUnit]) -> bool {
    let Some(recorded) = recorded.as_array() else {
        return false;
    };
    let recorded: BTreeSet<String> = recorded.iter().map(query_selection_key).collect();
    let current: BTreeSet<String> = current
        .iter()
        .map(|unit| query_selection_key(&unit.selection_unit_json()))
        .collect();
    recorded == current
}

/// The results of the units that were served from the shared index.
#[derive(Default)]
pub(crate) struct CitedRun {
    pub(crate) units: Vec<UnitResult>,
    pub(crate) cases: BTreeMap<String, String>,
    pub(crate) evidence: BTreeMap<String, Value>,
    pub(crate) citations: BTreeMap<String, Value>,
}

/// Turns the cited units into the results, evidence and citations of a new run record. A cited
/// unit launches nothing, so its result keeps the cited status and it has no build of this run.
pub(crate) fn query_cited_run(cited: Vec<CitedUnit>) -> CitedRun {
    let mut run = CitedRun::default();
    for (sequence, unit) in cited.into_iter().enumerate() {
        let (stdout, stderr) = index_original_output(&unit.citation);
        let now = super::test_engine::utc_rfc3339(std::time::SystemTime::now());
        run.units.push(UnitResult {
            unit_id: unit.unit_id.clone(),
            admission_seq: sequence as u64,
            start: now.clone(),
            end: now,
            status: unit.status.to_owned(),
            elapsed_ms: 0,
            build_id: None,
            stdout,
            stderr,
        });
        if let Some(case) = unit.case {
            run.cases.insert(unit.unit_id.clone(), case);
        }
        run.evidence.insert(unit.unit_id.clone(), unit.evidence);
        run.citations.insert(unit.unit_id, unit.citation);
    }
    run
}

#[cfg(test)]
mod tests {
    use super::super::cargo_test_commands::UnitKind;
    use super::super::test_evidence::evidence_identity;
    use super::super::test_evidence::EvidenceInput;
    use super::super::test_evidence_index::{index_write, Origin};
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    const UNIT_KEY_DIGEST: &str =
        "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

    fn task_query_git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=no-hooks-here",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    struct QueryFixture {
        _dir: TempDir,
        root: PathBuf,
        prompt: PathBuf,
        task: String,
        commit: String,
        tree: String,
    }

    impl QueryFixture {
        fn task_query_request(&self) -> TaskQueryRequest<'_> {
            self.task_query_request_at(&self.commit)
        }

        fn task_query_request_at<'a>(&'a self, commit: &'a str) -> TaskQueryRequest<'a> {
            TaskQueryRequest {
                root: &self.root,
                prompt: &self.prompt,
                task: &self.task,
                commit,
            }
        }

        fn task_query_toolchain(&self) -> String {
            super::super::finalize_scope::read_toolchain_identity(&self.root)
                .unwrap()
                .digest
        }

        /// Evidence of one unit whose only input is the whole tested tree.
        fn task_query_evidence(&self, key: &str) -> Value {
            let mut inputs = vec![EvidenceInput {
                kind: "whole-tree".to_owned(),
                path: String::new(),
                oid: self.tree.clone(),
            }];
            for (name, value) in evidence_environment(std::env::vars()) {
                inputs.push(EvidenceInput {
                    kind: "env".to_owned(),
                    path: name,
                    oid: format!("set:{value}"),
                });
            }
            let listed: Vec<Value> = inputs
                .iter()
                .map(|input| json!({"kind": input.kind, "path": input.path, "oid": input.oid}))
                .collect();
            json!({
                "identity": evidence_identity(UNIT_KEY_DIGEST, &inputs, None),
                "unit_key": {"package": key},
                "unit_key_digest": UNIT_KEY_DIGEST,
                "inputs": listed,
                "exclusions": [],
                "input_coverage": "established",
                "commit_bound": false,
                "scan_rule_version": super::super::test_evidence::SCAN_RULE_VERSION,
                "tested_commit": self.commit,
                "tested_tree": self.tree,
                "build_id": "build-one",
                "binary_hash": "binary-one",
                "toolchain_identity": self.task_query_toolchain(),
            })
        }

        fn task_query_publish(&self, evidence: &Value) {
            let dir = index_dir(&self.root).unwrap();
            index_write(
                &dir,
                evidence,
                "passed",
                &Origin {
                    run_record: &self.root.join("origin").join("run.json"),
                    unit_id: "u-1",
                    record_time: "2026-01-01T00:00:00.000Z",
                    stdout: "",
                    stderr: "",
                },
            )
            .unwrap();
        }

        fn task_query_digest(&self) -> String {
            let text = std::fs::read_to_string(self.root.join(&self.prompt)).unwrap();
            pipeline::task_spec::immutable_task_digest(&text)
        }

        /// Writes a run record and the pointer to it. `record` is merged over a passing base.
        fn task_query_write_record(&self, patch: Value) {
            let mut record = json!({
                "schema_version": 1,
                "task": self.task,
                "contract_digest": self.task_query_digest(),
                "selection": [],
                "issues": [],
                "units": [
                    {"unit_id": "list-1", "status": "passed"},
                    {"unit_id": "u-1", "status": "passed", "case": "alpha::case_one",
                     "evidence": self.task_query_evidence("alpha")},
                ],
            });
            for (key, value) in patch.as_object().unwrap() {
                if value.is_null() {
                    record.as_object_mut().unwrap().remove(key);
                } else {
                    record[key] = value.clone();
                }
            }
            let run = self.root.join("run-dir").join("run.json");
            std::fs::create_dir_all(run.parent().unwrap()).unwrap();
            std::fs::write(&run, serde_json::to_string(&record).unwrap()).unwrap();
            let pointer = self.root.join(
                resolve_receipt_path(Some(&self.prompt), Some(&self.task), RUN_POINTER).unwrap(),
            );
            std::fs::create_dir_all(pointer.parent().unwrap()).unwrap();
            std::fs::write(
                pointer,
                json!({"run": run, "head": self.commit}).to_string(),
            )
            .unwrap();
        }
    }

    fn task_query_fixture() -> QueryFixture {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        task_query_git(&root, &["init", "-q"]);
        let prompt = PathBuf::from(".dev/plans/sample-plan.prompt.md");
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(root.join(&prompt), "# Plan\n\n## Requirements\n\n- one\n").unwrap();
        std::fs::write(root.join("data.txt"), "one\n").unwrap();
        task_query_git(&root, &["add", "-A"]);
        task_query_git(&root, &["commit", "-q", "-m", "base"]);
        let commit = task_query_git(&root, &["rev-parse", "HEAD"]);
        let tree = task_query_git(&root, &["rev-parse", "HEAD^{tree}"]);
        QueryFixture {
            _dir: dir,
            root,
            prompt,
            task: format!("{}-{:02}", 'T', 1),
            commit,
            tree,
        }
    }

    fn task_query_passing_fixture() -> QueryFixture {
        let fixture = task_query_fixture();
        fixture.task_query_publish(&fixture.task_query_evidence("alpha"));
        fixture.task_query_write_record(json!({}));
        fixture
    }

    fn task_query_reason(fixture: &QueryFixture) -> TaskQueryMiss {
        query_task_evidence(&fixture.task_query_request()).unwrap_err()
    }

    #[test]
    fn task_query_missing_pointer_reports_no_run_record() {
        let fixture = task_query_fixture();
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::NoRunRecord);
        assert_eq!(miss.task_miss_reason_text(), "no-run-record");
    }

    #[test]
    fn task_query_pointer_to_a_missing_run_record_reports_no_run_record() {
        let fixture = task_query_passing_fixture();
        std::fs::remove_file(fixture.root.join("run-dir").join("run.json")).unwrap();
        assert_eq!(task_query_reason(&fixture), TaskQueryMiss::NoRunRecord);
    }

    #[test]
    fn task_query_record_without_contract_digest_reports_record_outdated() {
        let fixture = task_query_passing_fixture();
        fixture.task_query_write_record(json!({"contract_digest": null}));
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::RecordOutdated);
        assert_eq!(miss.task_miss_reason_text(), "record-outdated");
    }

    #[test]
    fn task_query_unit_without_identity_field_reports_record_outdated() {
        let fixture = task_query_passing_fixture();
        let mut evidence = fixture.task_query_evidence("alpha");
        evidence.as_object_mut().unwrap().remove("identity");
        fixture.task_query_write_record(json!({"units": [
            {"unit_id": "u-1", "status": "passed", "evidence": evidence},
        ]}));
        assert_eq!(task_query_reason(&fixture), TaskQueryMiss::RecordOutdated);
        fixture.task_query_write_record(json!({"units": [
            {"unit_id": "u-1", "status": "passed"},
        ]}));
        assert_eq!(task_query_reason(&fixture), TaskQueryMiss::RecordOutdated);
    }

    #[test]
    fn task_query_changed_contract_reports_contract_changed() {
        let fixture = task_query_passing_fixture();
        std::fs::write(
            fixture.root.join(&fixture.prompt),
            "# Plan\n\n## Requirements\n\n- one\n- two\n",
        )
        .unwrap();
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::ContractChanged);
        assert_eq!(miss.task_miss_reason_text(), "contract-changed");
    }

    fn query_digest_prompt(first: &str, second: &str) -> String {
        let [one, two] = [1, 2].map(|number| format!("{}-{number:02}", 'T'));
        format!("# Plan\n\n## Requirements\n\n- one\n\n## Tasks\n\n- [ ] {one} - {first}\n- [ ] {two} - {second}\n")
    }

    /// A passing record that holds both digests of the prompt with two tasks.
    fn query_digest_fixture() -> QueryFixture {
        let fixture = task_query_fixture();
        query_digest_rewrite(&fixture, "own", "other");
        fixture.task_query_publish(&fixture.task_query_evidence("alpha"));
        fixture.task_query_write_record(query_digest_patch(&fixture));
        fixture
    }

    fn query_digest_patch(fixture: &QueryFixture) -> Value {
        let prompt = query_digest_prompt("own", "other");
        json!({
            "task_contract_digest":
                pipeline::task_spec::task_contract_digest(&prompt, &fixture.task),
        })
    }

    fn query_digest_rewrite(fixture: &QueryFixture, first: &str, second: &str) {
        let prompt = query_digest_prompt(first, second);
        std::fs::write(fixture.root.join(&fixture.prompt), prompt).unwrap();
    }

    /// The cited unit ids, or the miss, of a query under the given task name.
    fn query_digest_outcome(
        fixture: &QueryFixture,
        task: &str,
    ) -> Result<Vec<String>, TaskQueryMiss> {
        let request = TaskQueryRequest {
            task,
            ..fixture.task_query_request()
        };
        query_task_evidence(&request)
            .map(|cited| cited.into_iter().map(|unit| unit.unit_id).collect())
    }

    #[test]
    fn query_task_digest_ignores_a_change_of_another_task_block() {
        let fixture = query_digest_fixture();
        let recorded = fixture.task_query_digest();
        query_digest_rewrite(&fixture, "own", "other reworded");
        assert_ne!(fixture.task_query_digest(), recorded);
        assert_eq!(
            query_digest_outcome(&fixture, &fixture.task),
            Ok(vec!["u-1".to_owned()])
        );
    }

    #[test]
    fn query_task_digest_reports_contract_changed_for_a_change_of_the_own_block() {
        let fixture = query_digest_fixture();
        query_digest_rewrite(&fixture, "own reworded", "other");
        assert_eq!(
            query_digest_outcome(&fixture, &fixture.task),
            Err(TaskQueryMiss::ContractChanged)
        );
    }

    #[test]
    fn query_task_digest_without_a_task_field_reports_record_outdated() {
        let fixture = query_digest_fixture();
        let mut patch = query_digest_patch(&fixture);
        patch["task"] = Value::Null;
        fixture.task_query_write_record(patch);
        assert_eq!(
            query_digest_outcome(&fixture, &fixture.task),
            Err(TaskQueryMiss::RecordOutdated)
        );
    }

    #[test]
    fn query_task_digest_absent_leaves_the_whole_prompt_comparison() {
        let fixture = query_digest_fixture();
        fixture.task_query_write_record(json!({}));
        assert_eq!(
            query_digest_outcome(&fixture, &fixture.task),
            Ok(vec!["u-1".to_owned()])
        );
        query_digest_rewrite(&fixture, "own", "other reworded");
        assert_eq!(
            query_digest_outcome(&fixture, &fixture.task),
            Err(TaskQueryMiss::ContractChanged)
        );
    }

    #[test]
    fn query_task_digest_of_a_copy_under_a_synthetic_name_matches_the_original() {
        let fixture = query_digest_fixture();
        let probe = format!("{}-probe", fixture.task);
        let pointer = |task: &str| {
            let relative = resolve_receipt_path(Some(&fixture.prompt), Some(task), RUN_POINTER);
            fixture.root.join(relative.unwrap())
        };
        let copy = pointer(&probe).with_file_name("run.json");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(fixture.root.join("run-dir").join("run.json"), &copy).unwrap();
        std::fs::write(pointer(&probe), json!({"run": copy}).to_string()).unwrap();
        let passing = Ok(vec!["u-1".to_owned()]);
        for (first, second, expected) in [
            ("own", "other", passing.clone()),
            ("own", "other reworded", passing),
            ("own reworded", "other", Err(TaskQueryMiss::ContractChanged)),
        ] {
            query_digest_rewrite(&fixture, first, second);
            assert_eq!(query_digest_outcome(&fixture, &fixture.task), expected);
            assert_eq!(query_digest_outcome(&fixture, &probe), expected);
        }
    }

    #[test]
    fn task_query_non_empty_issue_list_reports_issues_present() {
        let fixture = task_query_passing_fixture();
        fixture.task_query_write_record(json!({"issues": [{"kind": "scope-gap"}]}));
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::IssuesPresent);
        assert_eq!(miss.task_miss_reason_text(), "issues-present");
    }

    #[test]
    fn task_query_missed_unit_reports_unit_miss_with_the_unit_key_and_reason() {
        let fixture = task_query_fixture();
        fixture.task_query_write_record(json!({}));
        let miss = task_query_reason(&fixture);
        assert_eq!(
            miss,
            TaskQueryMiss::UnitMiss {
                unit_id: "u-1".to_owned(),
                unit_key: json!({"package": "alpha"}).to_string(),
                reason: MISS_NO_RECORD,
            }
        );
        let text = miss.task_miss_reason_text();
        assert!(text.starts_with("unit-miss"), "{text}");
        assert!(
            text.contains("alpha") && text.contains("no-record"),
            "{text}"
        );
    }

    #[test]
    fn task_query_reports_the_first_condition_when_several_hold() {
        let fixture = task_query_fixture();
        let prompt = fixture.root.join(&fixture.prompt);
        let original = std::fs::read_to_string(&prompt).unwrap();
        let changed = format!("{original}- two\n");
        let issues = json!([{"kind": "scope-gap"}]);
        // A unit without an identity field, a changed contract, issues and a unit miss all hold.
        fixture.task_query_write_record(json!({
            "issues": issues,
            "units": [{"unit_id": "u-1", "status": "passed"}],
        }));
        std::fs::write(&prompt, &changed).unwrap();
        assert_eq!(task_query_reason(&fixture), TaskQueryMiss::RecordOutdated);
        // A changed contract, issues and a unit miss hold.
        std::fs::write(&prompt, &original).unwrap();
        fixture.task_query_write_record(json!({"issues": issues}));
        std::fs::write(&prompt, &changed).unwrap();
        assert_eq!(task_query_reason(&fixture), TaskQueryMiss::ContractChanged);
        // With the contract current, issues come before the unit miss.
        std::fs::write(&prompt, &original).unwrap();
        assert_eq!(task_query_reason(&fixture), TaskQueryMiss::IssuesPresent);
        fixture.task_query_write_record(json!({}));
        assert!(matches!(
            task_query_reason(&fixture),
            TaskQueryMiss::UnitMiss { .. }
        ));
    }

    #[test]
    fn task_query_pass_lists_the_citation_of_every_unit() {
        let fixture = task_query_passing_fixture();
        let cited = query_task_evidence(&fixture.task_query_request()).unwrap();
        assert_eq!(cited.len(), 1);
        assert_eq!(cited[0].unit_id, "u-1");
        assert_eq!(cited[0].case.as_deref(), Some("alpha::case_one"));
        assert_eq!(cited[0].citation["original_build_id"], "build-one");
        assert_eq!(cited[0].citation["applicable_commit"], fixture.commit);
        let run = query_cited_run(cited);
        assert_eq!(run.units.len(), 1);
        assert_eq!(run.units[0].status, "passed");
        assert!(run.units[0].build_id.is_none());
        assert!(run.citations.contains_key("u-1"));
    }

    #[test]
    fn task_query_decides_on_the_tree_of_the_commit_the_caller_passes() {
        let fixture = task_query_passing_fixture();
        std::fs::write(fixture.root.join("data.txt"), "two\n").unwrap();
        task_query_git(&fixture.root, &["add", "-A"]);
        task_query_git(&fixture.root, &["commit", "-q", "-m", "second"]);
        let later = task_query_git(&fixture.root, &["rev-parse", "HEAD"]);
        assert!(query_task_evidence(&fixture.task_query_request_at(&fixture.commit)).is_ok());
        let miss = query_task_evidence(&fixture.task_query_request_at(&later)).unwrap_err();
        assert!(matches!(
            miss,
            TaskQueryMiss::UnitMiss {
                reason: "input-changed",
                ..
            }
        ));
    }

    fn task_query_item(
        kind: UnitKind,
        package: &str,
        filter: Option<&str>,
        reason: &str,
    ) -> SelectionUnit {
        let mut item = SelectionUnit::test(package, "--lib", filter, &[], &[], reason);
        item.kind = kind;
        item
    }

    #[test]
    fn task_query_selection_compare_ignores_reason_order_and_unit_id() {
        let first = task_query_item(UnitKind::Test, "alpha", None, "reason one");
        let second = task_query_item(UnitKind::Test, "beta", Some("case"), "reason two");
        let recorded = json!([second.selection_unit_json(), first.selection_unit_json()]);
        let mut renamed = first.clone();
        renamed.id = "another-id".to_owned();
        renamed.reason = "a different reason".to_owned();
        assert!(query_selection_matches(&recorded, &[first, second.clone()]));
        assert!(query_selection_matches(
            &recorded,
            &[second.clone(), renamed.clone()]
        ));
    }

    #[test]
    fn task_query_selection_compare_sees_kind_package_selector_and_filter() {
        let base = task_query_item(UnitKind::Test, "alpha", None, "r");
        let recorded = json!([base.selection_unit_json()]);
        let mut other_package = base.clone();
        other_package.package = Some("beta".to_owned());
        let mut other_selector = base.clone();
        other_selector.selector = "--test other".to_owned();
        let mut other_filter = base.clone();
        other_filter.filter = Some("name".to_owned());
        let mut other_kind = base.clone();
        other_kind.kind = UnitKind::Baseline;
        for changed in [other_package, other_selector, other_filter, other_kind] {
            assert!(!query_selection_matches(&recorded, &[changed]));
        }
        assert!(!query_selection_matches(&recorded, &[]));
        assert!(!query_selection_matches(&json!(null), &[base]));
    }

    fn publish_status_entry(fixture: &QueryFixture, status: &str, origin_unit: &str) {
        index_write(
            &index_dir(&fixture.root).unwrap(),
            &fixture.task_query_evidence("alpha"),
            status,
            &Origin {
                run_record: &fixture.root.join("origin").join("run.json"),
                unit_id: origin_unit,
                record_time: "2026-01-01T00:00:00.000Z",
                stdout: "",
                stderr: "",
            },
        )
        .unwrap();
    }

    fn record_status_units(fixture: &QueryFixture, listed: &[(&str, &str)]) {
        let units: Vec<Value> = listed
            .iter()
            .map(|(id, status)| {
                json!({"unit_id": id, "status": status,
                    "evidence": fixture.task_query_evidence("alpha")})
            })
            .collect();
        fixture.task_query_write_record(json!({"units": units}));
    }

    fn status_miss_of(unit_id: &str) -> TaskQueryMiss {
        TaskQueryMiss::UnitMiss {
            unit_id: unit_id.to_owned(),
            unit_key: json!({"package": "alpha"}).to_string(),
            reason: MISS_NO_RECORD,
        }
    }

    #[test]
    fn query_unit_status_skipped_unit_cites_the_skipped_entry_as_skipped() {
        let fixture = task_query_fixture();
        publish_status_entry(&fixture, "skipped", "origin-skipped");
        record_status_units(&fixture, &[("u-1", "skipped")]);
        let cited = query_task_evidence(&fixture.task_query_request()).unwrap();
        assert_eq!(cited.len(), 1);
        assert_eq!(cited[0].status, "skipped");
        assert_eq!(cited[0].citation["original_unit_id"], "origin-skipped");
        let run = query_cited_run(cited);
        assert_eq!(run.units[0].status, "skipped");
    }

    #[test]
    fn query_unit_status_passed_unit_does_not_hit_a_lone_skipped_entry() {
        let fixture = task_query_fixture();
        publish_status_entry(&fixture, "skipped", "origin-skipped");
        record_status_units(&fixture, &[("u-1", "passed")]);
        assert!(matches!(
            task_query_reason(&fixture),
            TaskQueryMiss::UnitMiss { .. }
        ));
    }

    #[test]
    fn query_unit_status_failed_unit_misses_beside_a_passed_entry() {
        let fixture = task_query_fixture();
        publish_status_entry(&fixture, "passed", "origin-passed");
        record_status_units(&fixture, &[("u-1", "passed")]);
        assert!(query_task_evidence(&fixture.task_query_request()).is_ok());
        record_status_units(&fixture, &[("u-1", "failed")]);
        assert_eq!(task_query_reason(&fixture), status_miss_of("u-1"));
    }

    #[test]
    fn query_unit_status_each_unit_cites_the_entry_of_its_own_status() {
        let fixture = task_query_fixture();
        publish_status_entry(&fixture, "passed", "origin-passed");
        publish_status_entry(&fixture, "skipped", "origin-skipped");
        record_status_units(&fixture, &[("u-1", "skipped"), ("u-2", "passed")]);
        let cited = query_task_evidence(&fixture.task_query_request()).unwrap();
        let seen: Vec<(&str, &str, &str)> = cited
            .iter()
            .map(|unit| {
                (
                    unit.unit_id.as_str(),
                    unit.status,
                    unit.citation["original_unit_id"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("u-1", "skipped", "origin-skipped"),
                ("u-2", "passed", "origin-passed"),
            ]
        );
        let run = query_cited_run(cited);
        assert_eq!(run.units[0].status, "skipped");
        assert_eq!(run.units[1].status, "passed");
    }

    fn record_pointer_repoint(fixture: &QueryFixture, run: &Path) {
        let pointer = fixture.root.join(
            resolve_receipt_path(Some(&fixture.prompt), Some(&fixture.task), RUN_POINTER).unwrap(),
        );
        std::fs::write(pointer, json!({"run": run}).to_string()).unwrap();
    }

    fn record_pointer_copy_into(fixture: &QueryFixture, directory: &Path) -> PathBuf {
        let source = fixture.root.join("run-dir").join("run.json");
        let copy = directory.join("copy.json");
        std::fs::copy(&source, &copy).unwrap();
        assert_eq!(
            std::fs::read(&copy).unwrap(),
            std::fs::read(&source).unwrap()
        );
        copy
    }

    #[test]
    fn query_record_path_absolute_inside_repo_passes() {
        let fixture = task_query_passing_fixture();
        let run = record_pointer_copy_into(&fixture, &fixture.root);
        std::fs::remove_file(fixture.root.join("run-dir").join("run.json")).unwrap();
        assert!(run.is_absolute() && run.starts_with(&fixture.root));
        record_pointer_repoint(&fixture, &run);
        let cited = query_task_evidence(&fixture.task_query_request()).unwrap();
        assert_eq!(cited.len(), 1);
        assert_eq!(cited[0].unit_id, "u-1");
    }

    #[test]
    fn query_record_path_relative_inside_repo_passes() {
        let fixture = task_query_passing_fixture();
        let run = Path::new("run-dir/run.json");
        assert!(run.is_relative());
        record_pointer_repoint(&fixture, run);
        let cited = query_task_evidence(&fixture.task_query_request()).unwrap();
        assert_eq!(cited.len(), 1);
        assert_eq!(cited[0].unit_id, "u-1");
    }

    #[test]
    fn query_record_path_relative_walking_out_reports_no_run_record() {
        let fixture = task_query_passing_fixture();
        let inside = record_pointer_copy_into(&fixture, &fixture.root);
        record_pointer_repoint(&fixture, &inside);
        assert!(query_task_evidence(&fixture.task_query_request()).is_ok());
        let outside_dir = TempDir::new().unwrap();
        let outside = record_pointer_copy_into(&fixture, outside_dir.path());
        assert_eq!(outside_dir.path().parent(), fixture.root.parent());
        let run = Path::new("..")
            .join(outside_dir.path().file_name().unwrap())
            .join("copy.json");
        assert!(run.is_relative());
        assert_eq!(
            std::fs::read(fixture.root.join(&run)).unwrap(),
            std::fs::read(&outside).unwrap()
        );
        record_pointer_repoint(&fixture, &run);
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::NoRunRecord);
        assert_eq!(miss.task_miss_reason_text(), "no-run-record");
    }

    #[test]
    fn query_record_path_absolute_outside_repo_reports_no_run_record() {
        let fixture = task_query_passing_fixture();
        let inside = record_pointer_copy_into(&fixture, &fixture.root);
        record_pointer_repoint(&fixture, &inside);
        assert!(query_task_evidence(&fixture.task_query_request()).is_ok());
        let outside_dir = TempDir::new().unwrap();
        let outside = record_pointer_copy_into(&fixture, outside_dir.path());
        assert!(outside.is_absolute() && !outside.starts_with(&fixture.root));
        record_pointer_repoint(&fixture, &outside);
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::NoRunRecord);
        assert_eq!(miss.task_miss_reason_text(), "no-run-record");
    }

    #[test]
    fn query_zero_units_empty_array_reports_no_evidence_units() {
        let fixture = task_query_fixture();
        fixture.task_query_write_record(json!({"units": []}));
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::NoEvidenceUnits);
        assert_eq!(miss.task_miss_reason_text(), "no-evidence-units");
    }

    #[test]
    fn query_zero_units_listing_only_record_reports_no_evidence_units() {
        let fixture = task_query_fixture();
        fixture.task_query_write_record(json!({"units": [
            {"unit_id": "list-1", "status": "passed"},
            {"unit_id": "list-2", "status": "passed"},
        ]}));
        let miss = task_query_reason(&fixture);
        assert_eq!(miss, TaskQueryMiss::NoEvidenceUnits);
        assert_eq!(miss.task_miss_reason_text(), "no-evidence-units");
    }
}
