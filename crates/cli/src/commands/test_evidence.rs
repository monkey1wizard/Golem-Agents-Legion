//! Evidence identity of one test unit. The identity is computed only from the unit's inputs: its
//! unit key, the git tree of every workspace package it depends on, the files outside those
//! packages that a compiler or build script read, the repo shared tree, the runtime anchors found
//! by a text scan, the platform and the environment. It excludes the binary hash, and it excludes
//! the commit hash except for a unit that is bound to the tested commit. A unit whose inputs
//! cannot be covered binds the whole tested tree and records the reason and the location.
//!
//! This module only computes and describes. It queries nothing and skips no unit.

use super::cargo_test_commands::{
    cargo_impact_graph, read_build_script_output, SelectionUnit, UnitKind,
};
use super::test_engine::UnitResult;
use super::test_engine_build::{
    ebuild_binaries_for, ebuild_expand_selection, ebuild_git, ebuild_key_env, ebuild_read_record,
    ebuild_version_label, NON_COMPILE_PATHS,
};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::SystemTime;

/// Version of the scan rules below. A change to any scan or coverage rule raises it, so an entry
/// written under older rules is never compared with a newer identity.
pub(crate) const SCAN_RULE_VERSION: u32 = 2;
const NO_IDENTITY: &str = "no-identity";
const BUILD_PROFILE: &str = "test";
/// Top-level directories that the repo shared tree leaves out because package trees cover them.
const SHARED_TREE_EXCLUDED_DIRS: [&str; 1] = ["crates"];
const KEPT_FLAGS: [&str; 2] = ["--ignored", "--include-ignored"];

/// One input of an identity. `kind` names the class, `path` the place and `oid` the content.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct EvidenceInput {
    pub(crate) kind: String,
    pub(crate) path: String,
    pub(crate) oid: String,
}

impl EvidenceInput {
    fn new(kind: &str, path: &str, oid: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            path: path.to_owned(),
            oid: oid.to_owned(),
        }
    }
}

/// A named reason with the place that triggered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Trigger {
    pub(crate) reason: String,
    pub(crate) location: String,
}

impl Trigger {
    fn new(reason: &str, location: impl Into<String>) -> Self {
        Self {
            reason: reason.to_owned(),
            location: location.into(),
        }
    }
}

/// The evidence of one unit, ready to be written into a run record.
#[derive(Debug, Clone)]
pub(crate) struct UnitEvidence {
    pub(crate) identity: Option<String>,
    pub(crate) unit_key: Value,
    pub(crate) unit_key_digest: String,
    pub(crate) inputs: Vec<EvidenceInput>,
    pub(crate) exclusions: Vec<(String, String)>,
    /// Every reason that left the input coverage unestablished. Empty means established.
    pub(crate) triggers: Vec<Trigger>,
    /// Location of the commit binding, when the unit is bound to the tested commit.
    pub(crate) commit_bound: Option<String>,
    pub(crate) tested_commit: Option<String>,
    pub(crate) tested_tree: Option<String>,
    pub(crate) build_id: Option<String>,
    pub(crate) binary_hash: Option<String>,
    pub(crate) toolchain_identity: String,
    pub(crate) no_identity_detail: Option<String>,
}

impl UnitEvidence {
    pub(crate) fn evidence_json(&self) -> Value {
        let coverage = if self.identity.is_none() {
            "not-computed"
        } else if self.triggers.is_empty() {
            "established"
        } else {
            "unestablished"
        };
        let first = self.triggers.first();
        json!({
            "identity": self.identity,
            "unit_key": self.unit_key,
            "unit_key_digest": self.unit_key_digest,
            "inputs": self.inputs.iter().map(|input| json!({
                "kind": input.kind, "path": input.path, "oid": input.oid,
            })).collect::<Vec<_>>(),
            "exclusions": self.exclusions.iter().map(|(path, reason)| json!({
                "path": path, "reason": reason,
            })).collect::<Vec<_>>(),
            "input_coverage": coverage,
            "coverage_reason": first.map(|trigger| trigger.reason.clone()),
            "coverage_location": first.map(|trigger| trigger.location.clone()),
            "coverage_triggers": self.triggers.iter().map(|trigger| json!({
                "reason": trigger.reason, "location": trigger.location,
            })).collect::<Vec<_>>(),
            "commit_bound": self.commit_bound.is_some(),
            "commit_bound_location": self.commit_bound,
            "scan_rule_version": SCAN_RULE_VERSION,
            "tested_commit": self.tested_commit,
            "tested_tree": self.tested_tree,
            "build_id": self.build_id,
            "binary_hash": self.binary_hash,
            "toolchain_identity": self.toolchain_identity,
            "no_identity_reason": self.no_identity_detail.as_ref().map(|_| NO_IDENTITY),
            "no_identity_detail": self.no_identity_detail,
        })
    }
}

fn sha256_text(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// Compile-affecting variables plus every `GAL_` variable of the engine process. Variables the
/// engine sets itself when it launches a unit are never part of the process environment here.
pub(crate) fn evidence_environment(
    vars: impl Iterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let vars: Vec<(String, String)> = vars.collect();
    let mut environment = ebuild_key_env(vars.iter().cloned());
    environment.extend(
        vars.into_iter()
            .filter(|(name, _)| name.starts_with("GAL_")),
    );
    environment
}

/// Platform and tool inputs that every identity carries.
fn platform_inputs(
    toolchain: &str,
    target_triple: &str,
    environment: &BTreeMap<String, String>,
) -> Vec<EvidenceInput> {
    let mut inputs = vec![
        EvidenceInput::new("platform", "toolchain", toolchain),
        EvidenceInput::new("platform", "target-triple", target_triple),
        EvidenceInput::new("platform", "profile", BUILD_PROFILE),
    ];
    inputs.extend(
        environment
            .iter()
            .map(|(name, value)| EvidenceInput::new("env", name, &format!("set:{value}"))),
    );
    inputs
}

/// The identity of a unit: the digest of its key, every input in a fixed order, and the tested
/// commit for a commit-bound unit. The binary hash is never an argument.
pub(crate) fn evidence_identity(
    unit_key_digest: &str,
    inputs: &[EvidenceInput],
    commit: Option<&str>,
) -> String {
    let mut sorted: Vec<&EvidenceInput> = inputs.iter().collect();
    sorted.sort();
    sorted.dedup();
    let canonical = json!([
        SCAN_RULE_VERSION,
        unit_key_digest,
        sorted
            .iter()
            .map(|input| json!([input.kind, input.path, input.oid]))
            .collect::<Vec<_>>(),
        commit,
    ]);
    sha256_text(&canonical.to_string())
}

/// Unit key of a Cargo test unit: package, target kind and name, and the case name or the digest
/// of the case filter argv. It does not depend on the unit id.
pub(crate) fn evidence_unit_key(
    package: &str,
    kind: &str,
    target: &str,
    case: Option<&str>,
    filter: Option<&str>,
    harness: &[String],
) -> (Value, String) {
    let mut flags: Vec<&str> = harness
        .iter()
        .map(String::as_str)
        .filter(|flag| KEPT_FLAGS.contains(flag))
        .collect();
    flags.sort_unstable();
    flags.dedup();
    let filter_digest = match case {
        Some(_) => None,
        None => Some(sha256_text(&json!([filter]).to_string())),
    };
    let key = json!({
        "package": package,
        "target_kind": kind,
        "target": target,
        "case": case,
        "filter_digest": filter_digest,
        "flags": flags,
    });
    let digest = sha256_text(&key.to_string());
    (key, digest)
}

/// Unit key of an opaque command: kind command plus the digest of its argv.
pub(crate) fn evidence_command_key(command: &str) -> (Value, String) {
    let argv: Vec<&str> = command.split_whitespace().collect();
    let key = json!({
        "kind": "command",
        "argv_digest": sha256_text(&json!(argv).to_string()),
    });
    let digest = sha256_text(&key.to_string());
    (key, digest)
}

// ---------------------------------------------------------------------------------------------
// Text scans
// ---------------------------------------------------------------------------------------------

fn manifest_dir_chain_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| {
        Regex::new(
            r#"env!\s*\(\s*"CARGO_MANIFEST_DIR"\s*\)(?P<chain>(?:[\s)]*\.\s*join\s*\(\s*"[^"]*"\s*\))+)?"#,
        )
        .expect("static manifest dir regex")
    })
}

fn join_literal_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| {
        Regex::new(r#"join\s*\(\s*"([^"]*)"\s*\)"#).expect("static join literal regex")
    })
}

fn discovery_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| {
        Regex::new(r#"current_dir|env::var(?:_os)?\s*\(\s*"CARGO_MANIFEST_DIR"|--show-toplevel"#)
            .expect("static discovery regex")
    })
}

fn manifest_macro_regex() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| {
        Regex::new(r#"env!\s*\(\s*"CARGO_MANIFEST_DIR"\s*\)"#).expect("static manifest macro regex")
    })
}

/// An `env!("CARGO_MANIFEST_DIR")` use with the string literals of the `.join` chain that
/// directly follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnchorUse {
    pub(crate) line: usize,
    pub(crate) literals: Vec<String>,
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

/// Finds every manifest dir anchor of `text`. The scan is text level with no data flow.
pub(crate) fn scan_anchor_uses(text: &str) -> Vec<AnchorUse> {
    manifest_dir_chain_regex()
        .captures_iter(text)
        .filter_map(|capture| {
            let whole = capture.get(0)?;
            let literals = capture
                .name("chain")
                .map(|chain| {
                    join_literal_regex()
                        .captures_iter(chain.as_str())
                        .map(|literal| literal[1].to_owned())
                        .collect()
                })
                .unwrap_or_default();
            Some(AnchorUse {
                line: line_of(text, whole.start()),
                literals,
            })
        })
        .collect()
}

/// Why an anchor cannot be resolved to a repo relative path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnchorEscape;

/// Resolves the chain against the package dir. The result is a normalized repo relative path,
/// empty for the repo root.
pub(crate) fn resolve_anchor(
    package_dir: &str,
    literals: &[String],
) -> Result<String, AnchorEscape> {
    let mut parts: Vec<String> = package_dir
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    for literal in literals {
        let absolute = literal.starts_with('/')
            || literal.starts_with('\\')
            || literal.as_bytes().get(1) == Some(&b':');
        if absolute {
            return Err(AnchorEscape);
        }
        for part in literal.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop().ok_or(AnchorEscape)?;
                }
                other => parts.push(other.to_owned()),
            }
        }
    }
    Ok(parts.join("/"))
}

fn path_contains(outer: &str, inner: &str) -> bool {
    outer.is_empty() || inner == outer || inner.starts_with(&format!("{outer}/"))
}

/// What an anchor adds to the identity, or why it breaks the input coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AnchorDecision {
    /// A closure package tree or the repo shared tree already represents the path.
    Covered,
    /// The path, outside every closure package, joins the identity.
    Input(String),
    Unestablished(&'static str),
}

/// Decides one resolved anchor. `lookup` reads the type and the OID of a path in the tested tree.
pub(crate) fn decide_anchor(
    relative: &str,
    closure_dirs: &[String],
    lookup: &dyn Fn(&str) -> Option<(String, String)>,
) -> AnchorDecision {
    if relative.is_empty() {
        return AnchorDecision::Unestablished("anchor-repo-root");
    }
    if NON_COMPILE_PATHS
        .iter()
        .any(|path| path_contains(relative, path) || path_contains(path, relative))
    {
        return AnchorDecision::Unestablished("anchor-non-compile-input");
    }
    if lookup(relative).is_none() {
        return AnchorDecision::Unestablished("anchor-missing");
    }
    if closure_dirs.iter().any(|dir| path_contains(dir, relative)) {
        return AnchorDecision::Covered;
    }
    if SHARED_TREE_EXCLUDED_DIRS
        .iter()
        .any(|dir| path_contains(dir, relative))
    {
        return AnchorDecision::Input(relative.to_owned());
    }
    AnchorDecision::Covered
}

/// What a text scan of one integration test file found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TestFileScan {
    /// Line of the first runtime repo discovery form.
    pub(crate) discovery: Option<usize>,
    /// Line of the first form that points at the real repo: a discovery form or the manifest dir
    /// macro.
    pub(crate) real_repo_form: Option<usize>,
    /// Line of `rev-parse`, when the file also names `HEAD`.
    pub(crate) rev_parse_head: Option<usize>,
}

pub(crate) fn scan_test_text(text: &str) -> TestFileScan {
    let mut scan = TestFileScan::default();
    let mut rev_parse = None;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        if scan.discovery.is_none() && discovery_regex().is_match(line) {
            scan.discovery = Some(number);
        }
        if scan.real_repo_form.is_none()
            && (discovery_regex().is_match(line) || manifest_macro_regex().is_match(line))
        {
            scan.real_repo_form = Some(number);
        }
        if rev_parse.is_none() && line.contains("rev-parse") {
            rev_parse = Some(number);
        }
    }
    if text.contains("HEAD") {
        scan.rev_parse_head = rev_parse;
    }
    scan
}

/// Parses the dependency paths of one dep-info file. Only the first rule line lists them.
pub(crate) fn parse_dep_info(text: &str) -> Vec<String> {
    let Some(first) = text.lines().next() else {
        return Vec::new();
    };
    let Some((_, dependencies)) = first.split_once(": ") else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let mut current = String::new();
    let mut chars = dependencies.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&' ') => {
                current.push(' ');
                chars.next();
            }
            ' ' | '\t' => {
                if !current.is_empty() {
                    paths.push(std::mem::take(&mut current));
                }
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        paths.push(current);
    }
    paths
}

/// Declarations of one build script output.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ScriptDeclarations {
    pub(crate) paths: Vec<String>,
    pub(crate) variables: Vec<String>,
}

pub(crate) fn parse_script_declarations(output: &str) -> ScriptDeclarations {
    let mut declarations = ScriptDeclarations::default();
    for line in output.lines() {
        let line = line.trim();
        let Some(rest) = line
            .strip_prefix("cargo::")
            .or_else(|| line.strip_prefix("cargo:"))
        else {
            continue;
        };
        if let Some(path) = rest.strip_prefix("rerun-if-changed=") {
            declarations.paths.push(path.to_owned());
        } else if let Some(name) = rest.strip_prefix("rerun-if-env-changed=") {
            declarations.variables.push(name.to_owned());
        }
    }
    declarations
}

// ---------------------------------------------------------------------------------------------
// Paths and git
// ---------------------------------------------------------------------------------------------

fn lexical_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Canonical form without the Windows verbatim prefix, so two spellings of one path compare.
fn plain_path(path: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| lexical_path(path));
    let text = canonical.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => canonical,
    }
}

fn slash_relative(base: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(base).ok()?;
    Some(
        relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// Type and OID of `path` in `tree`. An empty path names the tree itself.
fn tree_entry(root: &Path, tree: &str, path: &str) -> Option<(String, String)> {
    if path.is_empty() {
        return Some(("tree".to_owned(), tree.to_owned()));
    }
    let listing = ebuild_git(root, None, &["ls-tree", tree, "--", path]).ok()?;
    let (meta, _) = listing.lines().next()?.split_once('\t')?;
    let mut fields = meta.split_whitespace();
    let (_mode, kind, oid) = (fields.next()?, fields.next()?, fields.next()?);
    Some((kind.to_owned(), oid.to_owned()))
}

fn temporary_index() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "gal-evidence-index-{}-{nanos}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Tree of the tested content. The working copy tree is built in a temporary index and leaves
/// the engine's own run output out. Every other file, `.dev/` included, stays in.
fn tested_tree(root: &Path, commit: &str, working_copy: bool) -> Result<String, String> {
    if !working_copy {
        return ebuild_git(root, None, &["rev-parse", &format!("{commit}^{{tree}}")]);
    }
    let index = temporary_index();
    let result = (|| {
        ebuild_git(root, Some(&index), &["read-tree", "HEAD"])?;
        ebuild_git(
            root,
            Some(&index),
            &["add", "-A", "--", ".", ":(exclude,glob)[.]dev/pipeline/**"],
        )?;
        ebuild_git(root, Some(&index), &["write-tree"])
    })();
    let _ = std::fs::remove_file(&index);
    result
}

/// The repo shared tree: the tested tree minus the package trees and the closed non-compile
/// input list.
fn shared_tree(root: &Path, tested: &str) -> Result<String, String> {
    let index = temporary_index();
    let result = (|| {
        ebuild_git(root, Some(&index), &["read-tree", tested])?;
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

fn collect_rust_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "target" && !name.starts_with('.') && name != "node_modules" {
                collect_rust_files(&path, depth + 1, out);
            }
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Per-version context
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PackageInfo {
    id: String,
    name: String,
    /// Repo relative package dir with forward slashes.
    dir: String,
}

/// Everything one tested version contributes, computed once.
struct VersionContext {
    root: PathBuf,
    source_dir: PathBuf,
    record: Value,
    tested_commit: String,
    tested_tree: String,
    /// The tested content is the uncommitted working copy.
    dirty: bool,
    shared_tree: Result<String, String>,
    reverse: Result<BTreeMap<String, BTreeSet<String>>, String>,
    packages: Vec<PackageInfo>,
    git_dirs: Vec<PathBuf>,
    external_roots: Vec<PathBuf>,
    platform: Vec<EvidenceInput>,
    toolchain: String,
}

fn sysroot() -> Option<PathBuf> {
    static CELL: OnceLock<Option<PathBuf>> = OnceLock::new();
    CELL.get_or_init(|| {
        let program = std::env::var_os("RUSTC")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "rustc".into());
        let output = Command::new(program)
            .args(["--print", "sysroot"])
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        Some(plain_path(Path::new(
            String::from_utf8_lossy(&output.stdout).trim(),
        )))
    })
    .clone()
}

fn cargo_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CARGO_HOME").filter(|value| !value.is_empty()) {
        return Some(plain_path(Path::new(&home)));
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(plain_path(&Path::new(&home).join(".cargo")))
}

fn git_directory(root: &Path, flag: &str) -> Option<PathBuf> {
    let text = ebuild_git(root, None, &["rev-parse", flag]).ok()?;
    let path = PathBuf::from(text);
    let absolute = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };
    Some(plain_path(&absolute))
}

fn workspace_metadata(directory: &Path) -> Result<Value, String> {
    let output = Command::new("cargo")
        .current_dir(directory)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output()
        .map_err(|error| format!("cannot run cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())
}

fn package_infos(record: &Value, source_dir: &Path) -> Vec<PackageInfo> {
    let base = plain_path(source_dir);
    record["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let manifest = plain_path(Path::new(entry["manifest_dir"].as_str()?));
            Some(PackageInfo {
                id: entry["package_id"].as_str()?.to_owned(),
                name: entry["name"].as_str()?.to_owned(),
                dir: slash_relative(&base, &manifest)?,
            })
        })
        .collect()
}

impl VersionContext {
    fn build(
        request: &EvidenceRequest,
        label: &str,
        commit: &str,
        record: &Value,
    ) -> Result<Self, String> {
        let working_copy = label == "working-copy";
        let source_dir = record["source_dir"]
            .as_str()
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .unwrap_or_else(|| request.root.to_path_buf());
        let tested_tree = tested_tree(request.root, commit, working_copy)?;
        let shared_tree = shared_tree(request.root, &tested_tree);
        let reverse = workspace_metadata(&source_dir)
            .and_then(|metadata| cargo_impact_graph(&source_dir, &metadata))
            .map(|graph| graph.reverse);
        let mut git_dirs = Vec::new();
        for directory in [request.root, source_dir.as_path()] {
            for flag in ["--git-dir", "--git-common-dir"] {
                if let Some(path) = git_directory(directory, flag) {
                    if !git_dirs.contains(&path) {
                        git_dirs.push(path);
                    }
                }
            }
        }
        let mut external_roots: Vec<PathBuf> = Vec::new();
        external_roots.extend(
            record["target_dir"]
                .as_str()
                .map(|dir| plain_path(Path::new(dir))),
        );
        external_roots.extend(cargo_home());
        external_roots.extend(sysroot());
        Ok(Self {
            root: request.root.to_path_buf(),
            packages: package_infos(record, &source_dir),
            source_dir,
            record: record.clone(),
            tested_commit: commit.to_owned(),
            tested_tree,
            dirty: working_copy,
            shared_tree,
            reverse,
            git_dirs,
            external_roots,
            platform: platform_inputs(
                request.toolchain,
                request.target_triple,
                &request.environment,
            ),
            toolchain: request.toolchain.to_owned(),
        })
    }

    fn package(&self, name: &str) -> Option<&PackageInfo> {
        self.packages.iter().find(|package| package.name == name)
    }

    /// Workspace packages that `package` depends on, itself included, derived backwards from the
    /// reverse dependency map.
    fn closure(&self, package: &str) -> Result<Vec<PackageInfo>, String> {
        let reverse = self.reverse.as_ref().map_err(Clone::clone)?;
        let mut members: BTreeSet<String> = BTreeSet::from([package.to_owned()]);
        loop {
            let added: Vec<String> = reverse
                .iter()
                .filter(|(dependency, dependents)| {
                    !members.contains(*dependency)
                        && self.package(dependency).is_some()
                        && dependents
                            .iter()
                            .any(|dependent| members.contains(dependent))
                })
                .map(|(dependency, _)| dependency.clone())
                .collect();
            if added.is_empty() {
                break;
            }
            members.extend(added);
        }
        Ok(self
            .packages
            .iter()
            .filter(|info| members.contains(&info.name))
            .cloned()
            .collect())
    }

    fn lookup(&self, relative: &str) -> Option<(String, String)> {
        tree_entry(&self.root, &self.tested_tree, relative)
    }
}

/// True when the build record carries every field that an identity reads.
fn record_has_evidence_fields(record: &Value) -> bool {
    record["artifacts"].is_array()
        && record["build_scripts"].is_array()
        && record["binaries"]
            .as_array()
            .is_some_and(|binaries| binaries.iter().all(|entry| entry["filenames"].is_array()))
}

/// The sha256 of one file, or `None` when it cannot be read.
fn file_sha256(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(format!("{:x}", hasher.finalize()))
}

/// Finds the dep-info of an uplifted artifact. Cargo keeps a copy of the executable and its
/// dep-info under `build/<package>/<hash>/out/` of the profile dir. Only a copy whose sha256
/// equals the recorded one counts, and the match must be unique.
fn read_uplifted_dep_info(
    filenames: &[String],
    package: &str,
    sha256: &str,
) -> Result<Option<Vec<String>>, String> {
    let mut matches: Vec<PathBuf> = Vec::new();
    for filename in filenames {
        let path = Path::new(filename);
        let (Some(directory), Some(name), Some(stem)) =
            (path.parent(), path.file_name(), path.file_stem())
        else {
            continue;
        };
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let mut names = vec![name.to_string_lossy().into_owned()];
        let underscored = format!("{}{extension}", stem.to_string_lossy().replace('-', "_"));
        if !names.contains(&underscored) {
            names.push(underscored);
        }
        let Ok(hashes) = std::fs::read_dir(directory.join("build").join(package)) else {
            continue;
        };
        for hash in hashes.flatten() {
            for candidate_name in &names {
                let candidate = hash.path().join("out").join(candidate_name);
                if candidate.is_file()
                    && file_sha256(&candidate).as_deref() == Some(sha256)
                    && !matches.contains(&candidate)
                {
                    matches.push(candidate);
                }
            }
        }
    }
    let [candidate] = matches.as_slice() else {
        return Ok(None);
    };
    let (Some(directory), Some(stem)) = (candidate.parent(), candidate.file_stem()) else {
        return Ok(None);
    };
    let dep_info = directory.join(format!("{}.d", stem.to_string_lossy()));
    if !dep_info.is_file() {
        return Ok(None);
    }
    std::fs::read_to_string(&dep_info)
        .map(|text| Some(parse_dep_info(&text)))
        .map_err(|error| format!("{}: {error}", dep_info.display()))
}

/// Reads the dep-info that sits beside the first filename of an artifact that has one. When
/// none sits beside an artifact, an executable with a recorded `sha256` falls back to the copy
/// that Cargo keeps under `build/<package>/<hash>/out/`.
fn read_dep_info(
    filenames: &[String],
    package: Option<&str>,
    sha256: Option<&str>,
) -> Result<Vec<String>, String> {
    for filename in filenames {
        let path = Path::new(filename);
        let (Some(directory), Some(stem)) = (path.parent(), path.file_stem()) else {
            continue;
        };
        let stem = stem.to_string_lossy();
        let mut candidates = vec![directory.join(format!("{stem}.d"))];
        if let Some(bare) = stem.strip_prefix("lib") {
            candidates.push(directory.join(format!("{bare}.d")));
        }
        // Cargo before the `build/<package>/<hash>/` layout puts a build script in
        // `build/<package>-<hash>/build-script-build` beside `build_script_build-<hash>.d`.
        if let Some((_, hash)) = directory
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.rsplit_once('-'))
        {
            candidates.push(directory.join(format!("{}-{hash}.d", stem.replace('-', "_"))));
        }
        for candidate in candidates {
            if candidate.is_file() {
                return std::fs::read_to_string(&candidate)
                    .map(|text| parse_dep_info(&text))
                    .map_err(|error| format!("{}: {error}", candidate.display()));
            }
        }
    }
    if let (Some(package), Some(sha256)) = (package, sha256) {
        if let Some(paths) = read_uplifted_dep_info(filenames, package, sha256)? {
            return Ok(paths);
        }
    }
    Err(format!(
        "no dep-info beside {}",
        filenames.first().map_or("an artifact", String::as_str)
    ))
}

/// What the exact inputs of one test target add up to.
#[derive(Debug, Clone, Default)]
struct TargetInputs {
    inputs: Vec<EvidenceInput>,
    exclusions: Vec<(String, String)>,
    triggers: Vec<Trigger>,
    commit_bound: Option<String>,
}

impl VersionContext {
    fn location(&self, path: &Path, line: usize) -> String {
        let relative = slash_relative(&plain_path(&self.source_dir), &plain_path(path))
            .unwrap_or_else(|| path.display().to_string());
        format!("{relative}:{line}")
    }

    fn target_inputs(
        &self,
        package: &str,
        kind: &str,
        source: Option<&Path>,
    ) -> Result<TargetInputs, String> {
        if !record_has_evidence_fields(&self.record) {
            return Err("the build record lacks the evidence fields".to_owned());
        }
        let owner = self
            .package(package)
            .ok_or_else(|| format!("package {package} is not in the build record"))?;
        let closure = self.closure(package)?;
        let closure_dirs: Vec<String> = closure.iter().map(|info| info.dir.clone()).collect();
        let closure_ids: BTreeSet<&str> = closure.iter().map(|info| info.id.as_str()).collect();
        let mut found = TargetInputs::default();
        for info in &closure {
            let (_, oid) = self
                .lookup(&info.dir)
                .ok_or_else(|| format!("package dir {} is not in the tested tree", info.dir))?;
            found
                .inputs
                .push(EvidenceInput::new("package-tree", &info.dir, &oid));
        }
        let shared = self.shared_tree.clone()?;
        found
            .inputs
            .push(EvidenceInput::new("shared-tree", "", &shared));
        self.dependency_inputs(&closure_ids, &closure_dirs, &mut found);
        self.script_inputs(&closure, &closure_ids, &closure_dirs, &mut found);
        self.scan_package(owner, kind, source, &closure_dirs, &mut found);
        found.inputs.sort();
        found.inputs.dedup();
        Ok(found)
    }

    fn external_input(&self, absolute: &Path) -> Option<ExternalClass> {
        let path = plain_path(absolute);
        if self
            .external_roots
            .iter()
            .any(|root| path.starts_with(root))
        {
            return Some(ExternalClass::Skip);
        }
        let source = plain_path(&self.source_dir);
        slash_relative(&source, &path).map(ExternalClass::Repo)
    }

    fn dependency_inputs(
        &self,
        closure_ids: &BTreeSet<&str>,
        closure_dirs: &[String],
        found: &mut TargetInputs,
    ) {
        let mut groups: Vec<(Vec<String>, Option<String>, Option<String>)> = Vec::new();
        for list in ["binaries", "artifacts"] {
            for entry in self.record[list].as_array().into_iter().flatten() {
                if !entry["package_id"]
                    .as_str()
                    .is_some_and(|id| closure_ids.contains(id))
                {
                    continue;
                }
                let names: Vec<String> = entry["filenames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect();
                if !names.is_empty() {
                    let package = entry["package"].as_str().map(str::to_owned);
                    let sha256 = entry["sha256"].as_str().map(str::to_owned);
                    groups.push((names, package, sha256));
                }
            }
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (names, package, sha256) in groups {
            let paths = match read_dep_info(&names, package.as_deref(), sha256.as_deref()) {
                Ok(paths) => paths,
                Err(error) => {
                    found.triggers.push(Trigger::new(
                        "dep-info-unreadable",
                        format!("{}: {error}", names[0]),
                    ));
                    continue;
                }
            };
            for dependency in paths {
                if !seen.insert(dependency.clone()) {
                    continue;
                }
                let path = Path::new(&dependency);
                let absolute = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    self.source_dir.join(path)
                };
                match self.external_input(&absolute) {
                    Some(ExternalClass::Skip) => {}
                    Some(ExternalClass::Repo(relative)) => {
                        if closure_dirs.iter().any(|dir| path_contains(dir, &relative)) {
                            continue;
                        }
                        match self.lookup(&relative) {
                            Some((kind, oid)) => found.inputs.push(EvidenceInput::new(
                                if kind == "tree" {
                                    "external-tree"
                                } else {
                                    "external-file"
                                },
                                &relative,
                                &oid,
                            )),
                            None => found
                                .triggers
                                .push(Trigger::new("dependency-not-in-tested-tree", relative)),
                        }
                    }
                    None => found
                        .triggers
                        .push(Trigger::new("dependency-outside-repo", dependency)),
                }
            }
        }
    }

    fn script_inputs(
        &self,
        closure: &[PackageInfo],
        closure_ids: &BTreeSet<&str>,
        closure_dirs: &[String],
        found: &mut TargetInputs,
    ) {
        let source = plain_path(&self.source_dir);
        let mut scripted: BTreeSet<&str> = BTreeSet::new();
        for entry in self.record["build_scripts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(id) = entry["package_id"]
                .as_str()
                .filter(|id| closure_ids.contains(id))
            else {
                continue;
            };
            scripted.insert(id);
            let Some(info) = closure.iter().find(|info| info.id == id) else {
                continue;
            };
            let output = match read_build_script_output(&json!({"out_dir": entry["out_dir"]})) {
                Ok(output) => output,
                Err(error) => {
                    found.triggers.push(Trigger::new(
                        "build-script-output-unreadable",
                        format!("{}: {error}", info.dir),
                    ));
                    continue;
                }
            };
            let declarations = parse_script_declarations(&output);
            for declared in declarations.paths {
                let path = Path::new(&declared);
                let absolute = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    source.join(&info.dir).join(path)
                };
                let absolute = plain_path(&absolute);
                if self.git_dirs.iter().any(|dir| absolute.starts_with(dir)) {
                    found
                        .exclusions
                        .push((declared.clone(), "git-dir".to_owned()));
                    continue;
                }
                let Some(relative) = slash_relative(&source, &absolute) else {
                    found.triggers.push(Trigger::new(
                        "rerun-path-not-in-tested-tree",
                        format!("{}: {declared}", info.dir),
                    ));
                    continue;
                };
                if closure_dirs.iter().any(|dir| path_contains(dir, &relative)) {
                    continue;
                }
                match self.lookup(&relative) {
                    Some((kind, oid)) => found.inputs.push(EvidenceInput::new(
                        if kind == "tree" {
                            "script-tree"
                        } else {
                            "script-file"
                        },
                        &relative,
                        &oid,
                    )),
                    None => found.triggers.push(Trigger::new(
                        "rerun-path-not-in-tested-tree",
                        format!("{}: {declared}", info.dir),
                    )),
                }
            }
            for name in declarations.variables {
                let value = std::env::var(&name)
                    .map(|value| format!("set:{value}"))
                    .unwrap_or_else(|_| "unset".to_owned());
                found
                    .inputs
                    .push(EvidenceInput::new("script-env", &name, &value));
            }
        }
        // A closure package with a build script and no executed message cannot be read.
        for entry in self.record["binaries"].as_array().into_iter().flatten() {
            if entry["kind"] == "custom-build" {
                if let Some(id) = entry["package_id"]
                    .as_str()
                    .filter(|id| closure_ids.contains(id))
                {
                    if !scripted.contains(id) {
                        let directory = closure
                            .iter()
                            .find(|info| info.id == id)
                            .map_or(id, |info| info.dir.as_str());
                        found.triggers.push(Trigger::new(
                            "build-script-output-unreadable",
                            format!("{directory}: no executed build script message"),
                        ));
                    }
                }
            }
        }
    }

    /// Scans the package's `.rs` files for manifest dir anchors and, for an integration test
    /// target, the target file and its shared modules for repo discovery and commit binding.
    fn scan_package(
        &self,
        owner: &PackageInfo,
        kind: &str,
        source: Option<&Path>,
        closure_dirs: &[String],
        found: &mut TargetInputs,
    ) {
        let package_dir = self.source_dir.join(&owner.dir);
        let mut files = Vec::new();
        collect_rust_files(&package_dir, 0, &mut files);
        for file in &files {
            let Ok(text) = std::fs::read_to_string(file) else {
                continue;
            };
            for anchor in scan_anchor_uses(&text) {
                let place = self.location(file, anchor.line);
                let relative = match resolve_anchor(&owner.dir, &anchor.literals) {
                    Ok(relative) => relative,
                    Err(AnchorEscape) => {
                        found
                            .triggers
                            .push(Trigger::new("anchor-outside-repo", place));
                        continue;
                    }
                };
                match decide_anchor(&relative, closure_dirs, &|path| self.lookup(path)) {
                    AnchorDecision::Covered => {}
                    AnchorDecision::Input(path) => {
                        if let Some((entry_kind, oid)) = self.lookup(&path) {
                            found.inputs.push(EvidenceInput::new(
                                if entry_kind == "tree" {
                                    "anchor-tree"
                                } else {
                                    "anchor-file"
                                },
                                &path,
                                &oid,
                            ));
                        }
                    }
                    AnchorDecision::Unestablished(reason) => {
                        found.triggers.push(Trigger::new(reason, place));
                    }
                }
            }
        }
        if kind != "test" {
            return;
        }
        let Some(source) = source else {
            return;
        };
        let mut shared: Vec<PathBuf> = files
            .iter()
            .filter(|file| {
                file.strip_prefix(package_dir.join("tests"))
                    .is_ok_and(|rest| rest.components().count() > 1)
            })
            .cloned()
            .collect();
        let target_text = std::fs::read_to_string(source).unwrap_or_default();
        let module = Regex::new(r"(?m)^\s*(?:pub\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
            .expect("static module regex");
        for capture in module.captures_iter(&target_text) {
            let direct = package_dir
                .join("tests")
                .join(format!("{}.rs", &capture[1]));
            if direct.is_file() && plain_path(&direct) != plain_path(source) {
                shared.push(direct);
            }
        }
        shared.sort();
        shared.dedup();
        let target_scan = scan_test_text(&target_text);
        let mut real_repo_form = target_scan.real_repo_form.is_some();
        if let Some(line) = target_scan.discovery {
            found.triggers.push(Trigger::new(
                "runtime-repo-discovery",
                self.location(source, line),
            ));
        }
        for file in &shared {
            let Ok(text) = std::fs::read_to_string(file) else {
                continue;
            };
            let scan = scan_test_text(&text);
            real_repo_form |= scan.real_repo_form.is_some();
            if let Some(line) = scan.discovery {
                found.triggers.push(Trigger::new(
                    "runtime-repo-discovery",
                    self.location(file, line),
                ));
            }
        }
        if let (Some(line), true) = (target_scan.rev_parse_head, real_repo_form) {
            found.commit_bound = Some(self.location(source, line));
        }
    }
}

enum ExternalClass {
    Skip,
    Repo(String),
}

// ---------------------------------------------------------------------------------------------
// Assembly
// ---------------------------------------------------------------------------------------------

/// Evidence of a unit whose identity cannot be computed.
fn no_identity(
    key: Value,
    digest: String,
    toolchain: &str,
    detail: String,
    build_id: Option<String>,
    binary_hash: Option<String>,
) -> UnitEvidence {
    UnitEvidence {
        identity: None,
        unit_key: key,
        unit_key_digest: digest,
        inputs: Vec::new(),
        exclusions: Vec::new(),
        triggers: Vec::new(),
        commit_bound: None,
        tested_commit: None,
        tested_tree: None,
        build_id,
        binary_hash,
        toolchain_identity: toolchain.to_owned(),
        no_identity_detail: Some(detail),
    }
}

impl VersionContext {
    /// Composes the evidence of one unit from the inputs of its target. `target` is `None` for
    /// an opaque command, which has no Cargo test target.
    fn assemble(
        &self,
        key: Value,
        digest: String,
        target: Option<TargetInputs>,
        command: Option<&str>,
        build_id: Option<String>,
        binary_hash: Option<String>,
    ) -> UnitEvidence {
        let (mut triggers, commit_bound, exclusions, exact) = match target {
            Some(target) => (
                target.triggers,
                target.commit_bound,
                target.exclusions,
                target.inputs,
            ),
            None => (Vec::new(), None, Vec::new(), Vec::new()),
        };
        if let Some(command) = command {
            triggers.push(Trigger::new("opaque-command", command));
        }
        if let (Some(location), true) = (commit_bound.as_ref(), self.dirty) {
            return no_identity(
                key,
                digest,
                &self.toolchain,
                format!(
                    "the unit is bound to the tested commit at {location}, and the worktree is \
                     dirty"
                ),
                build_id,
                binary_hash,
            );
        }
        let mut inputs = self.platform.clone();
        if triggers.is_empty() {
            inputs.extend(exact);
        } else {
            inputs.extend(exact.into_iter().filter(|input| input.kind == "script-env"));
            inputs.push(EvidenceInput::new("whole-tree", "", &self.tested_tree));
        }
        let commit = commit_bound.as_ref().map(|_| self.tested_commit.as_str());
        inputs.sort();
        inputs.dedup();
        let identity = evidence_identity(&digest, &inputs, commit);
        UnitEvidence {
            identity: Some(identity),
            unit_key: key,
            unit_key_digest: digest,
            inputs,
            exclusions,
            triggers,
            commit_bound,
            tested_commit: Some(self.tested_commit.clone()),
            tested_tree: Some(self.tested_tree.clone()),
            build_id,
            binary_hash,
            toolchain_identity: self.toolchain.clone(),
            no_identity_detail: None,
        }
    }
}

pub(crate) struct EvidenceRequest<'a> {
    pub(crate) root: &'a Path,
    pub(crate) head: Option<&'a str>,
    pub(crate) working_copy: bool,
    pub(crate) selection: &'a [SelectionUnit],
    pub(crate) results: &'a [UnitResult],
    /// The exact case name each case unit ran, by unit id.
    pub(crate) cases: &'a BTreeMap<String, String>,
    pub(crate) version_records: &'a BTreeMap<String, Value>,
    pub(crate) toolchain: &'a str,
    pub(crate) target_triple: &'a str,
    pub(crate) environment: BTreeMap<String, String>,
}

/// True when `id` is `part` or `part` followed by numeric suffixes joined with dashes.
fn id_covers(id: &str, part: &str) -> bool {
    let Some(rest) = id.strip_prefix(part) else {
        return false;
    };
    rest.is_empty()
        || rest.strip_prefix('-').is_some_and(|suffixes| {
            suffixes.split('-').all(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
}

/// Computes the evidence of every case and command result, by unit id. Listing results carry
/// none.
pub(crate) fn evidence_for_units(request: &EvidenceRequest) -> BTreeMap<String, Value> {
    let head_commit = request
        .head
        .map(str::to_owned)
        .or_else(|| ebuild_git(request.root, None, &["rev-parse", "HEAD"]).ok())
        .unwrap_or_default();
    let parts: Vec<SelectionUnit> = request
        .selection
        .iter()
        .flat_map(|unit| match unit.kind {
            UnitKind::Command => vec![unit.clone()],
            _ => ebuild_expand_selection(unit),
        })
        .collect();
    let mut contexts: BTreeMap<String, Result<VersionContext, String>> = BTreeMap::new();
    let mut targets: BTreeMap<(String, String, String, String), Result<TargetInputs, String>> =
        BTreeMap::new();
    let mut evidence = BTreeMap::new();
    for result in request.results {
        if result.unit_id.starts_with("list-") {
            continue;
        }
        let owner = parts
            .iter()
            .filter(|part| id_covers(&result.unit_id, &part.id))
            .max_by_key(|part| part.id.len());
        let Some(part) = owner else {
            continue;
        };
        let value = match part.kind {
            UnitKind::Command => command_evidence(request, part, &head_commit, &mut contexts),
            _ => test_evidence(
                request,
                part,
                result,
                &head_commit,
                &mut contexts,
                &mut targets,
            ),
        };
        evidence.insert(result.unit_id.clone(), value.evidence_json());
    }
    evidence
}

fn context_for<'a>(
    request: &EvidenceRequest,
    label: &str,
    commit: &str,
    record: &Value,
    contexts: &'a mut BTreeMap<String, Result<VersionContext, String>>,
) -> &'a Result<VersionContext, String> {
    contexts
        .entry(label.to_owned())
        .or_insert_with(|| VersionContext::build(request, label, commit, record))
}

fn command_evidence(
    request: &EvidenceRequest,
    part: &SelectionUnit,
    head_commit: &str,
    contexts: &mut BTreeMap<String, Result<VersionContext, String>>,
) -> UnitEvidence {
    let (key, digest) = evidence_command_key(&part.command);
    let label = if request.working_copy {
        "working-copy"
    } else {
        head_commit
    };
    // A command needs no build record, so an empty record stands in for the version.
    let record = request
        .version_records
        .get(label)
        .cloned()
        .unwrap_or_else(|| json!({}));
    match context_for(request, label, head_commit, &record, contexts) {
        Ok(context) => context.assemble(key, digest, None, Some(&part.command), None, None),
        Err(error) => no_identity(key, digest, request.toolchain, error.clone(), None, None),
    }
}

fn test_evidence(
    request: &EvidenceRequest,
    part: &SelectionUnit,
    result: &UnitResult,
    head_commit: &str,
    contexts: &mut BTreeMap<String, Result<VersionContext, String>>,
    targets: &mut BTreeMap<(String, String, String, String), Result<TargetInputs, String>>,
) -> UnitEvidence {
    let package = part.package.as_deref().unwrap_or_default();
    let case = request.cases.get(&result.unit_id).map(String::as_str);
    let fallback_key = || {
        evidence_unit_key(
            package,
            "unknown",
            &part.selector,
            case,
            part.filter.as_deref(),
            &part.harness,
        )
    };
    let (label, commit) = ebuild_version_label(part, head_commit, request.working_copy);
    let Some(record) = request.version_records.get(&label) else {
        let (key, digest) = fallback_key();
        return no_identity(
            key,
            digest,
            request.toolchain,
            format!("no build record for version {label}"),
            result.build_id.clone(),
            None,
        );
    };
    let binaries = ebuild_binaries_for(record, package, &part.selector);
    let [binary] = binaries.as_slice() else {
        let (key, digest) = fallback_key();
        return no_identity(
            key,
            digest,
            request.toolchain,
            format!(
                "the unit selects {} test binaries, so its target is not known",
                binaries.len()
            ),
            result.build_id.clone(),
            None,
        );
    };
    let kind = binary["kind"].as_str().unwrap_or_default();
    let target = binary["target"].as_str().unwrap_or_default();
    let (key, digest) = evidence_unit_key(
        package,
        kind,
        target,
        case,
        part.filter.as_deref(),
        &part.harness,
    );
    let binary_hash = binary["sha256"].as_str().map(str::to_owned);
    let build_id = result
        .build_id
        .clone()
        .or_else(|| record["build_id"].as_str().map(str::to_owned));
    let context = match context_for(request, &label, &commit, record, contexts) {
        Ok(context) => context,
        Err(error) => {
            return no_identity(
                key,
                digest,
                request.toolchain,
                error.clone(),
                build_id,
                binary_hash,
            )
        }
    };
    let cache_key = (
        label,
        package.to_owned(),
        kind.to_owned(),
        target.to_owned(),
    );
    let source = binary["src_path"].as_str().map(PathBuf::from);
    let inputs = targets
        .entry(cache_key)
        .or_insert_with(|| context.target_inputs(package, kind, source.as_deref()))
        .clone();
    match inputs {
        Ok(inputs) => context.assemble(key, digest, Some(inputs), None, build_id, binary_hash),
        Err(error) => no_identity(key, digest, request.toolchain, error, build_id, binary_hash),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn identity_git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=alpha",
                "-c",
                "user.email=alpha@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A git repo with three workspace packages where package b depends on package a.
    struct IdentityRepo {
        dir: TempDir,
    }

    impl IdentityRepo {
        fn new() -> Self {
            let repo = Self {
                dir: TempDir::new().expect("temp dir"),
            };
            identity_git(repo.root(), &["init", "-q", "-b", "main"]);
            repo.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
            for name in ["a", "b", "c"] {
                repo.write(
                    &format!("crates/{name}/Cargo.toml"),
                    &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
                );
                repo.write(
                    &format!("crates/{name}/src/lib.rs"),
                    &format!("pub fn {}() {{}}\n", "one"),
                );
            }
            repo.write("docs/spec.md", "spec one\n");
            repo.write(".dev/plans/p.md", "plan one\n");
            repo.write(".dev/project.md", "project one\n");
            repo.commit("base");
            repo
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn write(&self, path: &str, text: &str) {
            let target = self.root().join(path);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("dirs");
            std::fs::write(target, text).expect("write");
        }

        fn commit(&self, message: &str) -> String {
            identity_git(self.root(), &["add", "-A"]);
            identity_git(
                self.root(),
                &["commit", "-q", "--allow-empty", "-m", message],
            );
            identity_git(self.root(), &["rev-parse", "HEAD"])
        }

        fn record(&self) -> Value {
            let packages: Vec<Value> = ["a", "b", "c"]
                .iter()
                .map(|name| {
                    json!({
                        "package_id": format!("{name} 0.1.0"),
                        "name": name,
                        "manifest_dir": self.root().join("crates").join(name).display().to_string(),
                        "status": "ok",
                    })
                })
                .collect();
            let binaries: Vec<Value> = ["a", "b", "c"]
                .iter()
                .map(|name| {
                    json!({
                        "package_id": format!("{name} 0.1.0"),
                        "package": name,
                        "kind": "lib",
                        "target": name,
                        "test": true,
                        "sha256": "binary-hash-one",
                        "src_path": self.root().join("crates").join(name).join("src/lib.rs")
                            .display().to_string(),
                        "filenames": [],
                    })
                })
                .collect();
            json!({
                "source_dir": self.root().display().to_string(),
                "packages": packages,
                "binaries": binaries,
                "artifacts": [],
                "build_scripts": [],
            })
        }

        fn context_with(
            &self,
            environment: &BTreeMap<String, String>,
            toolchain: &str,
            dirty: bool,
        ) -> VersionContext {
            let commit = identity_git(self.root(), &["rev-parse", "HEAD"]);
            let tree = tested_tree(self.root(), &commit, false).expect("tested tree");
            let shared = shared_tree(self.root(), &tree);
            let reverse = BTreeMap::from([("a".to_owned(), BTreeSet::from(["b".to_owned()]))]);
            let record = self.record();
            VersionContext {
                root: self.root().to_path_buf(),
                source_dir: self.root().to_path_buf(),
                packages: package_infos(&record, self.root()),
                record,
                tested_commit: commit,
                tested_tree: tree,
                dirty,
                shared_tree: shared,
                reverse: Ok(reverse),
                git_dirs: vec![plain_path(&self.root().join(".git"))],
                external_roots: Vec::new(),
                platform: platform_inputs(toolchain, "x86_64-test", environment),
                toolchain: toolchain.to_owned(),
            }
        }

        fn context(&self) -> VersionContext {
            self.context_with(&BTreeMap::new(), "toolchain-one", false)
        }
    }

    fn identity_unit(context: &VersionContext, package: &str) -> UnitEvidence {
        let (key, digest) =
            evidence_unit_key(package, "lib", package, Some("tests::case"), None, &[]);
        let inputs = context
            .target_inputs(package, "lib", None)
            .expect("inputs of the target");
        context.assemble(
            key,
            digest,
            Some(inputs),
            None,
            Some("build-1".to_owned()),
            Some("hash-1".to_owned()),
        )
    }

    fn identity_of(evidence: &UnitEvidence) -> String {
        evidence.identity.clone().expect("identity computed")
    }

    #[test]
    fn identity_dep_info_parse_keeps_escaped_spaces_and_skips_rule_lines() {
        let text = "C:\\t\\a.d: src\\lib.rs C:\\my\\ dir\\a.rs\n\nsrc\\lib.rs:\n# env-dep:X=1\n";
        assert_eq!(
            parse_dep_info(text),
            ["src\\lib.rs".to_owned(), "C:\\my dir\\a.rs".to_owned()]
        );
        assert!(parse_dep_info("").is_empty());
        assert!(parse_dep_info("no rule here").is_empty());
    }

    #[test]
    fn identity_script_declarations_read_both_prefixes() {
        let output = "cargo:rerun-if-changed=build.rs\ncargo::rerun-if-changed=../x\ncargo:rerun-if-env-changed=FOO\ncargo:rustc-cfg=a\n";
        let declared = parse_script_declarations(output);
        assert_eq!(declared.paths, ["build.rs", "../x"]);
        assert_eq!(declared.variables, ["FOO"]);
    }

    #[test]
    fn identity_anchor_chain_resolves_join_literals_against_the_package_dir() {
        let text = "let a = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"..\").join(\"..\");\nlet b = env!(\"CARGO_MANIFEST_DIR\");\n";
        let uses = scan_anchor_uses(text);
        assert_eq!(uses.len(), 2);
        assert_eq!(uses[0].line, 1);
        assert_eq!(uses[0].literals, ["..", ".."]);
        assert_eq!(uses[1].line, 2);
        assert!(uses[1].literals.is_empty());
        assert_eq!(
            resolve_anchor("crates/a", &uses[0].literals),
            Ok(String::new())
        );
        assert_eq!(
            resolve_anchor("crates/a", &uses[1].literals),
            Ok("crates/a".to_owned())
        );
        assert_eq!(
            resolve_anchor("crates/a", &["../b/data".to_owned()]),
            Ok("crates/b/data".to_owned())
        );
        assert_eq!(
            resolve_anchor("crates/a", &["../../..".to_owned()]),
            Err(AnchorEscape)
        );
        assert_eq!(
            resolve_anchor("crates/a", &["/etc".to_owned()]),
            Err(AnchorEscape)
        );
    }

    #[test]
    fn identity_anchor_decisions_name_the_reason_of_each_unestablished_case() {
        let lookup = |path: &str| {
            (path.starts_with("crates/") || path.starts_with("docs") || path.starts_with(".dev"))
                .then(|| ("blob".to_owned(), "oid".to_owned()))
        };
        let closure = ["crates/a".to_owned()];
        let decide = |path: &str| decide_anchor(path, &closure, &lookup);
        assert_eq!(
            decide(""),
            AnchorDecision::Unestablished("anchor-repo-root")
        );
        assert_eq!(
            decide(".dev"),
            AnchorDecision::Unestablished("anchor-non-compile-input")
        );
        assert_eq!(
            decide(".dev/plans/x.md"),
            AnchorDecision::Unestablished("anchor-non-compile-input")
        );
        assert_eq!(
            decide("nowhere"),
            AnchorDecision::Unestablished("anchor-missing")
        );
        assert_eq!(decide("crates/a/data"), AnchorDecision::Covered);
        assert_eq!(decide("docs/spec.md"), AnchorDecision::Covered);
        assert_eq!(decide(".dev/project.md"), AnchorDecision::Covered);
        assert_eq!(
            decide("crates/b/data"),
            AnchorDecision::Input("crates/b/data".to_owned())
        );
    }

    #[test]
    fn identity_test_file_scan_binds_the_commit_only_with_a_real_repo_form() {
        let real = "Command::new(\"git\").args([\"-C\", env!(\"CARGO_MANIFEST_DIR\"), \"rev-parse\", \"HEAD\"]);\n";
        let scan = scan_test_text(real);
        assert_eq!(scan.rev_parse_head, Some(1));
        assert_eq!(scan.real_repo_form, Some(1));
        assert_eq!(scan.discovery, None);
        let fixture = "Command::new(\"git\").args([\"-C\", tmp, \"rev-parse\", \"HEAD\"]);\n";
        let scan = scan_test_text(fixture);
        assert_eq!(scan.rev_parse_head, Some(1));
        assert_eq!(scan.real_repo_form, None);
        assert_eq!(
            scan_test_text("git rev-parse --abbrev-ref\n").rev_parse_head,
            None
        );
        for form in [
            "cmd.current_dir(dir);",
            "std::env::var(\"CARGO_MANIFEST_DIR\")",
            "std::env::var_os( \"CARGO_MANIFEST_DIR\" )",
            "git rev-parse --show-toplevel",
        ] {
            assert_eq!(
                scan_test_text(&format!("\n{form}\n")).discovery,
                Some(2),
                "{form}"
            );
        }
    }

    #[test]
    fn identity_unit_key_ignores_the_unit_id_and_a_command_key_hashes_the_argv() {
        let (_, one) = evidence_unit_key("p", "test", "t", Some("a::b"), Some("a::b"), &[]);
        let (_, two) = evidence_unit_key("p", "test", "t", Some("a::b"), Some("a::b"), &[]);
        assert_eq!(one, two);
        let (_, other_case) = evidence_unit_key("p", "test", "t", Some("a::c"), None, &[]);
        assert_ne!(one, other_case);
        let (_, by_filter) = evidence_unit_key("p", "test", "t", None, Some("a"), &[]);
        let (_, by_other_filter) = evidence_unit_key("p", "test", "t", None, Some("b"), &[]);
        assert_ne!(by_filter, by_other_filter);
        let (_, ignored) = evidence_unit_key(
            "p",
            "test",
            "t",
            Some("a::b"),
            None,
            &["--ignored".to_owned()],
        );
        assert_ne!(one, ignored);
        let (key, digest) = evidence_command_key("node tools/check.mjs --all");
        assert_eq!(key["kind"], "command");
        // The argv is the whitespace split of the command, serialized as a compact JSON array of
        // strings, and its sha256 in lowercase hex is the argv digest of the key.
        let independent = format!(
            "{:x}",
            Sha256::digest(br#"["node","tools/check.mjs","--all"]"#)
        );
        assert_eq!(key["argv_digest"], json!(independent));
        let (_, same) = evidence_command_key("node  tools/check.mjs   --all");
        assert_eq!(digest, same);
        let (_, different) = evidence_command_key("node tools/check.mjs");
        assert_ne!(digest, different);
    }

    #[test]
    fn identity_environment_keeps_compile_variables_and_gal_prefixed_names() {
        let vars = [
            ("RUSTFLAGS", "-Dwarnings"),
            ("GAL_FLAG", "1"),
            ("CARGO_MANIFEST_DIR", "/x"),
            ("CARGO_PKG_NAME", "x"),
            ("CARGO_BIN_EXE_gal", "/bin/gal"),
            ("PATH", "/bin"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let environment = evidence_environment(vars.into_iter());
        assert_eq!(
            environment.keys().map(String::as_str).collect::<Vec<_>>(),
            ["GAL_FLAG", "RUSTFLAGS"]
        );
    }

    #[test]
    fn identity_plan_only_commit_keeps_it_and_a_shared_tree_file_changes_it() {
        let repo = IdentityRepo::new();
        let before = identity_of(&identity_unit(&repo.context(), "c"));
        repo.write(".dev/plans/p.md", "plan two\n");
        repo.write(".dev/state.md", "state\n");
        repo.commit("plans only");
        let after_plan = identity_of(&identity_unit(&repo.context(), "c"));
        assert_eq!(before, after_plan);
        repo.write("docs/spec.md", "spec two\n");
        repo.commit("shared file");
        let after_docs = identity_of(&identity_unit(&repo.context(), "c"));
        assert_ne!(before, after_docs);
    }

    #[test]
    fn identity_one_crate_change_moves_only_units_whose_closure_holds_it() {
        let repo = IdentityRepo::new();
        let context = repo.context();
        let (a, b, c) = (
            identity_of(&identity_unit(&context, "a")),
            identity_of(&identity_unit(&context, "b")),
            identity_of(&identity_unit(&context, "c")),
        );
        repo.write(
            "crates/a/src/lib.rs",
            &format!("pub fn {}() {{ let _ = 1; }}\n", "one"),
        );
        repo.commit("change a");
        let context = repo.context();
        assert_ne!(a, identity_of(&identity_unit(&context, "a")));
        assert_ne!(b, identity_of(&identity_unit(&context, "b")));
        assert_eq!(c, identity_of(&identity_unit(&context, "c")));
        let a_changed = identity_of(&identity_unit(&context, "a"));
        repo.write(
            "crates/b/src/lib.rs",
            &format!("pub fn {}() {{ let _ = 2; }}\n", "one"),
        );
        repo.commit("change b");
        let context = repo.context();
        assert_eq!(a_changed, identity_of(&identity_unit(&context, "a")));
        assert_eq!(c, identity_of(&identity_unit(&context, "c")));
    }

    #[test]
    fn identity_environment_and_toolchain_change_it_and_the_binary_hash_does_not() {
        let repo = IdentityRepo::new();
        let base = identity_unit(&repo.context(), "c");
        let with_env = |name: &str, value: &str| {
            let environment = BTreeMap::from([(name.to_owned(), value.to_owned())]);
            identity_of(&identity_unit(
                &repo.context_with(&environment, "toolchain-one", false),
                "c",
            ))
        };
        let plain = identity_of(&base);
        assert_ne!(plain, with_env("GAL_SOMETHING", "1"));
        assert_ne!(
            with_env("GAL_SOMETHING", "1"),
            with_env("GAL_SOMETHING", "2")
        );
        assert_ne!(plain, with_env("RUSTFLAGS", "-Dwarnings"));
        let other_toolchain = identity_unit(
            &repo.context_with(&BTreeMap::new(), "toolchain-two", false),
            "c",
        );
        assert_ne!(plain, identity_of(&other_toolchain));
        // Another binary hash and build id with the same inputs give the same identity.
        let context = repo.context();
        let (key, digest) = evidence_unit_key("c", "lib", "c", Some("tests::case"), None, &[]);
        let inputs = context.target_inputs("c", "lib", None).expect("inputs");
        let rebuilt = context.assemble(
            key,
            digest,
            Some(inputs),
            None,
            Some("build-2".to_owned()),
            Some("hash-2".to_owned()),
        );
        assert_ne!(base.binary_hash, rebuilt.binary_hash);
        assert_eq!(plain, identity_of(&rebuilt));
        assert_ne!(base.build_id, rebuilt.build_id);
    }

    #[test]
    fn identity_record_without_the_new_fields_has_no_identity() {
        let repo = IdentityRepo::new();
        let mut context = repo.context();
        context
            .record
            .as_object_mut()
            .expect("record object")
            .remove("artifacts");
        let error = context
            .target_inputs("c", "lib", None)
            .expect_err("no evidence fields");
        assert!(error.contains("evidence fields"), "{error}");
        let (key, digest) = evidence_unit_key("c", "lib", "c", None, None, &[]);
        let evidence = no_identity(key, digest, "tc", error, None, None).evidence_json();
        assert!(evidence["identity"].is_null());
        assert_eq!(evidence["no_identity_reason"], "no-identity");
        assert_eq!(evidence["input_coverage"], "not-computed");
    }

    #[test]
    fn identity_commit_bound_unit_adds_the_commit_and_has_none_in_a_dirty_worktree() {
        let repo = IdentityRepo::new();
        let context = repo.context();
        let target = |context: &VersionContext, bound: bool| TargetInputs {
            inputs: context
                .target_inputs("c", "lib", None)
                .expect("inputs")
                .inputs,
            commit_bound: bound.then(|| "crates/c/tests/it.rs:3".to_owned()),
            ..TargetInputs::default()
        };
        let (key, digest) = evidence_unit_key("c", "test", "it", Some("case"), None, &[]);
        let assemble = |context: &VersionContext, bound: bool| {
            context.assemble(
                key.clone(),
                digest.clone(),
                Some(target(context, bound)),
                None,
                None,
                None,
            )
        };
        let bound = assemble(&context, true);
        let unbound = assemble(&context, false);
        assert_ne!(bound.identity, unbound.identity);
        assert_eq!(
            bound.evidence_json()["commit_bound_location"],
            "crates/c/tests/it.rs:3"
        );
        // The same tree at another commit keeps the unbound identity and moves the bound one.
        repo.commit("empty commit");
        let moved = repo.context();
        assert_eq!(unbound.identity, assemble(&moved, false).identity);
        assert_ne!(bound.identity, assemble(&moved, true).identity);
        let dirty = repo.context_with(&BTreeMap::new(), "toolchain-one", true);
        let none = assemble(&dirty, true);
        assert!(none.identity.is_none());
        assert_eq!(none.evidence_json()["no_identity_reason"], "no-identity");
        assert!(assemble(&dirty, false).identity.is_some());
    }

    #[test]
    fn identity_unestablished_coverage_binds_the_whole_tree_and_names_reason_and_place() {
        let repo = IdentityRepo::new();
        let context = repo.context();
        let (key, digest) = evidence_command_key("node tools/check.mjs");
        let command = context.assemble(key, digest, None, Some("node tools/check.mjs"), None, None);
        let json = command.evidence_json();
        assert_eq!(json["input_coverage"], "unestablished");
        assert_eq!(json["coverage_reason"], "opaque-command");
        assert_eq!(json["coverage_location"], "node tools/check.mjs");
        assert!(command
            .inputs
            .iter()
            .any(|input| input.kind == "whole-tree"));
        let before = identity_of(&command);
        // A plan file is part of the whole tree, so any change there changes the identity.
        repo.write(".dev/plans/p.md", "plan two\n");
        repo.commit("plan");
        let context = repo.context();
        let (key, digest) = evidence_command_key("node tools/check.mjs");
        let after = context.assemble(key, digest, None, Some("node tools/check.mjs"), None, None);
        assert_ne!(before, identity_of(&after));
    }

    #[test]
    fn identity_script_paths_split_into_inputs_exclusions_and_unestablished_reasons() {
        let repo = IdentityRepo::new();
        repo.write("crates/a/build.rs", &format!("fn {}() {{}}\n", "main"));
        repo.commit("script");
        let outputs = TempDir::new().expect("temp dir");
        let run_dir = outputs.path().join("build").join("a");
        std::fs::create_dir_all(run_dir.join("out")).expect("dirs");
        std::fs::write(
            run_dir.join("output"),
            "cargo:rerun-if-changed=build.rs\ncargo:rerun-if-changed=../../.git/HEAD\ncargo:rerun-if-changed=../../docs/spec.md\ncargo:rerun-if-changed=../../nowhere.txt\ncargo:rerun-if-env-changed=GAL_IDENTITY_UNSET_VARIABLE\n",
        )
        .expect("output");
        let mut context = repo.context();
        context.record["build_scripts"] = json!([{
            "package_id": "a 0.1.0",
            "out_dir": run_dir.join("out").display().to_string(),
        }]);
        let found = context.target_inputs("a", "lib", None).expect("inputs");
        assert_eq!(
            found.exclusions,
            [("../../.git/HEAD".to_owned(), "git-dir".to_owned())]
        );
        assert!(found
            .inputs
            .iter()
            .any(|input| input.kind == "script-file" && input.path == "docs/spec.md"));
        assert!(found
            .inputs
            .iter()
            .any(|input| input.kind == "script-env" && input.oid == "unset"));
        assert_eq!(found.triggers.len(), 1, "{:?}", found.triggers);
        assert_eq!(found.triggers[0].reason, "rerun-path-not-in-tested-tree");
        assert!(found.triggers[0].location.contains("nowhere.txt"));
    }

    #[test]
    fn identity_dep_info_files_inside_the_repo_join_and_foreign_paths_break_coverage() {
        let repo = IdentityRepo::new();
        let target = TempDir::new().expect("temp dir");
        let deps = target.path().join("debug").join("deps");
        std::fs::create_dir_all(&deps).expect("dirs");
        let foreign = TempDir::new().expect("temp dir");
        let foreign_file = foreign.path().join("p.rs");
        std::fs::write(&foreign_file, "").expect("file");
        let inside_target = deps.join("generated.rs");
        std::fs::write(&inside_target, "").expect("file");
        std::fs::write(
            deps.join("c-1.d"),
            format!(
                "c-1.d: crates/c/src/lib.rs docs/spec.md {} {}\n",
                inside_target.display(),
                foreign_file.display()
            ),
        )
        .expect("dep-info");
        let mut context = repo.context();
        context.external_roots = vec![plain_path(target.path())];
        context.record["artifacts"] = json!([{
            "package_id": "c 0.1.0",
            "filenames": [deps.join("libc-1.rlib").display().to_string()],
        }]);
        let found = context.target_inputs("c", "lib", None).expect("inputs");
        assert!(found
            .inputs
            .iter()
            .any(|input| input.kind == "external-file" && input.path == "docs/spec.md"));
        assert_eq!(found.triggers.len(), 1, "{:?}", found.triggers);
        assert_eq!(found.triggers[0].reason, "dependency-outside-repo");
        // An artifact without a readable dep-info breaks the coverage too.
        context.record["artifacts"] = json!([{
            "package_id": "c 0.1.0",
            "filenames": [deps.join("libmissing-9.rlib").display().to_string()],
        }]);
        let found = context.target_inputs("c", "lib", None).expect("inputs");
        assert_eq!(found.triggers[0].reason, "dep-info-unreadable");
    }

    #[test]
    fn identity_package_scan_finds_anchors_discovery_and_commit_binding() {
        let repo = IdentityRepo::new();
        repo.write(
            "crates/a/src/lib.rs",
            &format!("pub fn {}() -> std::path::PathBuf {{\n    std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\")\n}}\n", "root"),
        );
        repo.write("crates/c/data/x.txt", "x\n");
        repo.write(
            "crates/b/src/lib.rs",
            &format!("pub fn {}() -> std::path::PathBuf {{\n    std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../c/data\")\n}}\n", "data"),
        );
        repo.write(
            "crates/c/tests/discover.rs",
            &format!("fn {}() {{ let _ = std::env::current_dir(); }}\n", "dir"),
        );
        repo.write(
            "crates/c/tests/bound.rs",
            &format!("fn {}() {{ run([\"-C\", env!(\"CARGO_MANIFEST_DIR\"), \"rev-parse\", \"HEAD\"]); }}\n", "head"),
        );
        repo.write(
            "crates/c/tests/fixture.rs",
            &format!(
                "fn {}() {{ run([\"-C\", tmp, \"rev-parse\", \"HEAD\"]); }}\n",
                "head"
            ),
        );
        repo.commit("sources");
        let context = repo.context();
        let root_anchor = context.target_inputs("a", "lib", None).expect("inputs");
        assert_eq!(root_anchor.triggers.len(), 1);
        assert_eq!(root_anchor.triggers[0].reason, "anchor-repo-root");
        assert_eq!(root_anchor.triggers[0].location, "crates/a/src/lib.rs:2");
        // An anchor under another crate dir joins the identity and keeps coverage established.
        let other_crate = context.target_inputs("b", "lib", None).expect("inputs");
        assert!(
            other_crate.triggers.is_empty(),
            "{:?}",
            other_crate.triggers
        );
        assert!(other_crate
            .inputs
            .iter()
            .any(|input| input.kind == "anchor-tree" && input.path == "crates/c/data"));
        let tests_dir = repo.root().join("crates/c/tests");
        let discover = context
            .target_inputs("c", "test", Some(&tests_dir.join("discover.rs")))
            .expect("inputs");
        assert_eq!(discover.triggers.len(), 1);
        assert_eq!(discover.triggers[0].reason, "runtime-repo-discovery");
        assert_eq!(
            discover.triggers[0].location,
            "crates/c/tests/discover.rs:1"
        );
        assert!(discover.commit_bound.is_none());
        let bound = context
            .target_inputs("c", "test", Some(&tests_dir.join("bound.rs")))
            .expect("inputs");
        assert_eq!(
            bound.commit_bound.as_deref(),
            Some("crates/c/tests/bound.rs:1")
        );
        assert!(bound.triggers.is_empty(), "{:?}", bound.triggers);
        let sandboxed = context
            .target_inputs("c", "test", Some(&tests_dir.join("fixture.rs")))
            .expect("inputs");
        assert!(sandboxed.commit_bound.is_none());
        assert!(sandboxed.triggers.is_empty());
    }

    #[test]
    fn identity_runtime_dir_reads_in_a_package_src_file_keep_coverage_established() {
        let repo = IdentityRepo::new();
        repo.write(
            "crates/a/src/lib.rs",
            &format!(
                "pub fn {}() -> bool {{\n    let here = std::env::current_dir().unwrap();\n    let dir = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap_or_default();\n    here.ends_with(dir)\n}}\n",
                "probe"
            ),
        );
        repo.commit("src reads");
        let context = repo.context();
        let inputs = context.target_inputs("a", "lib", None).expect("inputs");
        assert!(inputs.triggers.is_empty(), "{:?}", inputs.triggers);
        assert!(inputs.commit_bound.is_none());
        let evidence = identity_unit(&context, "a");
        let json = evidence.evidence_json();
        assert_eq!(json["input_coverage"], "established");
        assert!(json["coverage_reason"].is_null());
        assert!(json["coverage_triggers"].as_array().unwrap().is_empty());
        assert!(evidence
            .inputs
            .iter()
            .all(|input| input.kind != "whole-tree"));
    }

    #[test]
    fn identity_unestablished_and_commit_bound_unit_moves_with_the_tree_and_the_commit() {
        let repo = IdentityRepo::new();
        let context = repo.context();
        let (key, digest) = evidence_unit_key("c", "test", "it", Some("case"), None, &[]);
        let assemble = |context: &VersionContext| {
            let target = TargetInputs {
                triggers: vec![Trigger::new(
                    "runtime-repo-discovery",
                    "crates/c/tests/it.rs:2",
                )],
                commit_bound: Some("crates/c/tests/it.rs:3".to_owned()),
                ..TargetInputs::default()
            };
            context.assemble(key.clone(), digest.clone(), Some(target), None, None, None)
        };
        let base = assemble(&context);
        let json = base.evidence_json();
        assert_eq!(json["input_coverage"], "unestablished");
        assert_eq!(json["commit_bound_location"], "crates/c/tests/it.rs:3");
        let before = identity_of(&base);
        // A changed file in the tested tree moves the identity at the same commit.
        repo.write("docs/spec.md", "spec two\n");
        repo.commit("spec");
        let mut other_tree = repo.context();
        assert_ne!(other_tree.tested_tree, context.tested_tree);
        other_tree.tested_commit = context.tested_commit.clone();
        assert_ne!(before, identity_of(&assemble(&other_tree)));
        // A new commit on the same tree moves the identity as well.
        let same_tree = repo.context();
        repo.commit("empty commit");
        let other_commit = repo.context();
        assert_ne!(other_commit.tested_commit, same_tree.tested_commit);
        assert_eq!(other_commit.tested_tree, same_tree.tested_tree);
        assert_ne!(
            identity_of(&assemble(&same_tree)),
            identity_of(&assemble(&other_commit))
        );
    }

    /// Writes one executable copy and its dep-info under `build/<package>/<hash>/out/`.
    fn identity_uplift_copy(
        profile: &Path,
        package: &str,
        hash: &str,
        name: &str,
        content: &str,
    ) -> String {
        let out = profile.join("build").join(package).join(hash).join("out");
        std::fs::create_dir_all(&out).expect("dirs");
        let executable = out.join(name);
        std::fs::write(&executable, content).expect("executable");
        let stem = Path::new(name).file_stem().expect("stem").to_string_lossy();
        std::fs::write(
            out.join(format!("{stem}.d")),
            format!("{stem}.d: src/{stem}.rs\n"),
        )
        .expect("dep-info");
        file_sha256(&executable).expect("sha256")
    }

    #[test]
    fn identity_uplifted_artifact_reads_the_dep_info_of_its_sha256_matching_copy() {
        let target = TempDir::new().expect("temp dir");
        let profile = target.path().join("debug");
        std::fs::create_dir_all(&profile).expect("dirs");
        // The same file name, with a test harness and a decoy of another hash beside it.
        let gal = identity_uplift_copy(&profile, "gal-cli", "aaaa", "gal.exe", "gal binary");
        identity_uplift_copy(&profile, "gal-cli", "bbbb", "gal-bbbb.exe", "test harness");
        identity_uplift_copy(&profile, "gal-cli", "cccc", "gal.exe", "decoy binary");
        let names = vec![profile.join("gal.exe").display().to_string()];
        let found = read_dep_info(&names, Some("gal-cli"), Some(&gal)).expect("found");
        assert_eq!(found, ["src/gal.rs".to_owned()]);
        // The copy may carry the name with every hyphen of the stem replaced by an underscore.
        let dispatch = identity_uplift_copy(
            &profile,
            "dispatch",
            "dddd",
            "gal_dispatch.exe",
            "dispatch binary",
        );
        identity_uplift_copy(
            &profile,
            "dispatch",
            "eeee",
            "gal_dispatch.exe",
            "other build",
        );
        let names = vec![profile.join("gal-dispatch.exe").display().to_string()];
        let found = read_dep_info(&names, Some("dispatch"), Some(&dispatch)).expect("found");
        assert_eq!(found, ["src/gal_dispatch.rs".to_owned()]);
        // No copy has this hash, so the dep-info stays unreadable.
        let missing = read_dep_info(&names, Some("dispatch"), Some("no-such-hash"));
        assert!(missing.is_err());
        // Without a recorded hash or package there is no fallback.
        assert!(read_dep_info(&names, Some("dispatch"), None).is_err());
        assert!(read_dep_info(&names, None, Some(&dispatch)).is_err());
        // Two copies with the same hash are ambiguous.
        identity_uplift_copy(
            &profile,
            "dispatch",
            "ffff",
            "gal_dispatch.exe",
            "dispatch binary",
        );
        assert!(read_dep_info(&names, Some("dispatch"), Some(&dispatch)).is_err());
    }

    #[test]
    fn identity_flat_layout_build_script_reads_its_hashed_dep_info() {
        let target = TempDir::new().expect("temp dir");
        let directory = target
            .path()
            .join("debug")
            .join("build")
            .join("evsolo-97c2634a36fe1386");
        std::fs::create_dir_all(&directory).expect("dirs");
        let executable = directory.join("build-script-build");
        std::fs::write(&executable, "build script").expect("executable");
        let names = vec![executable.display().to_string()];
        assert!(read_dep_info(&names, None, None).is_err());
        std::fs::write(
            directory.join("build_script_build-97c2634a36fe1386.d"),
            "build_script_build-97c2634a36fe1386: build.rs\n",
        )
        .expect("dep-info");
        let found = read_dep_info(&names, None, None).expect("found");
        assert_eq!(found, ["build.rs".to_owned()]);
    }

    #[test]
    fn identity_git_common_dir_rerun_path_is_an_exclusion_and_keeps_coverage() {
        let repo = IdentityRepo::new();
        identity_git(
            repo.root(),
            &["worktree", "add", "-q", "-b", "linked", "wt"],
        );
        let linked = repo.root().join("wt");
        let git_dir = git_directory(&linked, "--git-dir").expect("git dir");
        let common_dir = git_directory(&linked, "--git-common-dir").expect("common dir");
        assert_ne!(git_dir, common_dir);
        let commit = identity_git(&linked, &["rev-parse", "HEAD"]);
        let packages: Vec<Value> = ["a", "b", "c"]
            .iter()
            .map(|name| {
                json!({
                    "package_id": format!("{name} 0.1.0"),
                    "name": name,
                    "manifest_dir": linked.join("crates").join(name).display().to_string(),
                    "status": "ok",
                })
            })
            .collect();
        let declared = common_dir.join("packed-refs");
        let outputs = TempDir::new().expect("temp dir");
        let run_dir = outputs.path().join("build").join("a");
        std::fs::create_dir_all(run_dir.join("out")).expect("dirs");
        std::fs::write(
            run_dir.join("output"),
            format!("cargo:rerun-if-changed={}\n", declared.display()),
        )
        .expect("output");
        let record = json!({
            "packages": packages,
            "binaries": [],
            "artifacts": [],
            "build_scripts": [{
                "package_id": "a 0.1.0",
                "out_dir": run_dir.join("out").display().to_string(),
            }],
        });
        let cases = BTreeMap::new();
        let version_records = BTreeMap::new();
        let request = EvidenceRequest {
            root: &linked,
            head: Some(&commit),
            working_copy: false,
            selection: &[],
            results: &[],
            cases: &cases,
            version_records: &version_records,
            toolchain: "toolchain-one",
            target_triple: "x86_64-test",
            environment: BTreeMap::new(),
        };
        let mut context =
            VersionContext::build(&request, &commit, &commit, &record).expect("context");
        assert!(
            context.git_dirs.contains(&git_dir),
            "{:?}",
            context.git_dirs
        );
        assert!(
            context.git_dirs.contains(&common_dir),
            "{:?}",
            context.git_dirs
        );
        context.reverse = Ok(BTreeMap::new());
        let found = context.target_inputs("a", "lib", None).expect("inputs");
        assert_eq!(
            found.exclusions,
            [(declared.display().to_string(), "git-dir".to_owned())]
        );
        assert!(found.triggers.is_empty(), "{:?}", found.triggers);
        let evidence = identity_unit(&context, "a");
        assert_eq!(evidence.evidence_json()["input_coverage"], "established");
    }

    #[test]
    fn identity_build_records_differing_only_in_the_binary_hash_give_the_same_identity() {
        let repo = IdentityRepo::new();
        let head = identity_git(repo.root(), &["rev-parse", "HEAD"]);
        let files = TempDir::new().expect("temp dir");
        let mut results = Vec::new();
        for (index, hash) in ["binary-hash-one", "binary-hash-two"].iter().enumerate() {
            let mut record = repo.record();
            for binary in record["binaries"].as_array_mut().expect("binaries") {
                binary["sha256"] = json!(hash);
            }
            let slot_dir = files.path().join(format!("slot-{index}"));
            std::fs::create_dir_all(&slot_dir).expect("slot dir");
            std::fs::write(slot_dir.join("gal-build-record.json"), record.to_string())
                .expect("write record");
            let parsed = ebuild_read_record(&slot_dir).expect("read record");
            let mut context = repo.context();
            context.record = parsed.clone();
            let mut contexts = BTreeMap::from([(head.clone(), Ok(context))]);
            let mut targets = BTreeMap::new();
            let part = SelectionUnit::test("c", "--lib", None, &[], &[], "test");
            let result = UnitResult {
                unit_id: "unit".to_owned(),
                admission_seq: 0,
                start: String::new(),
                end: String::new(),
                status: "passed".to_owned(),
                elapsed_ms: 0,
                build_id: Some("build-1".to_owned()),
                stdout: String::new(),
                stderr: String::new(),
            };
            let cases = BTreeMap::from([("unit".to_owned(), "tests::case".to_owned())]);
            let version_records = BTreeMap::from([(head.clone(), parsed)]);
            let request = EvidenceRequest {
                root: repo.root(),
                head: Some(&head),
                working_copy: false,
                selection: &[],
                results: &[],
                cases: &cases,
                version_records: &version_records,
                toolchain: "toolchain-one",
                target_triple: "x86_64-test",
                environment: BTreeMap::new(),
            };
            results.push(test_evidence(
                &request,
                &part,
                &result,
                &head,
                &mut contexts,
                &mut targets,
            ));
        }
        assert_ne!(results[0].binary_hash, results[1].binary_hash);
        assert_eq!(results[0].binary_hash.as_deref(), Some("binary-hash-one"));
        assert_eq!(results[1].binary_hash.as_deref(), Some("binary-hash-two"));
        assert_eq!(identity_of(&results[0]), identity_of(&results[1]));
    }

    /// A unit with a coverage trigger whose exact inputs hold one script variable of `value`.
    fn triggered_script_env_unit(context: &VersionContext, value: &str) -> UnitEvidence {
        let (key, digest) = evidence_unit_key("c", "test", "it", Some("case"), None, &[]);
        let target = TargetInputs {
            inputs: vec![
                EvidenceInput::new("package-tree", "crates/c", "tree-oid"),
                EvidenceInput::new("script-env", "GAL_SCRIPT_VALUE", value),
            ],
            triggers: vec![Trigger::new(
                "runtime-repo-discovery",
                "crates/c/tests/it.rs:2",
            )],
            ..TargetInputs::default()
        };
        context.assemble(key, digest, Some(target), None, None, None)
    }

    #[test]
    fn identity_script_env_triggered_unit_holds_whole_tree_and_script_env_inputs() {
        let repo = IdentityRepo::new();
        let context = repo.context();
        let evidence = triggered_script_env_unit(&context, "set:one");
        assert_eq!(evidence.evidence_json()["input_coverage"], "unestablished");
        let whole = EvidenceInput::new("whole-tree", "", &context.tested_tree);
        assert!(evidence.inputs.contains(&whole), "{:?}", evidence.inputs);
        let variable = EvidenceInput::new("script-env", "GAL_SCRIPT_VALUE", "set:one");
        assert!(evidence.inputs.contains(&variable), "{:?}", evidence.inputs);
        assert!(evidence
            .inputs
            .iter()
            .all(|input| input.kind != "package-tree"));
    }

    #[test]
    fn identity_script_env_value_change_alone_moves_a_triggered_identity() {
        let repo = IdentityRepo::new();
        let context = repo.context();
        let first = triggered_script_env_unit(&context, "set:one");
        let again = triggered_script_env_unit(&context, "set:one");
        let changed = triggered_script_env_unit(&context, "set:two");
        assert_eq!(identity_of(&first), identity_of(&again));
        assert_ne!(identity_of(&first), identity_of(&changed));
    }

    #[test]
    fn identity_script_env_entry_of_scan_rule_version_one_is_not_a_candidate() {
        use super::super::test_evidence_index::{
            index_query, index_write, Origin, UnitQuery, MISS_COVERAGE_UNESTABLISHED,
        };
        let repo = IdentityRepo::new();
        let current = triggered_script_env_unit(&repo.context(), "set:one").evidence_json();
        assert_eq!(current["scan_rule_version"], 2);
        let lookup = |kind: &str, path: &str| {
            current["inputs"]
                .as_array()?
                .iter()
                .find(|input| input["kind"] == kind && input["path"] == path)
                .and_then(|input| input["oid"].as_str().map(str::to_owned))
        };
        let query_stored_version = |version: u32| {
            let dir = TempDir::new().expect("temp dir");
            let mut stored = current.clone();
            stored["scan_rule_version"] = json!(version);
            let run_record = dir.path().join("runs").join("one").join("run.json");
            let origin = Origin {
                run_record: &run_record,
                unit_id: "unit-1",
                record_time: "2026-01-01T00:00:00.000Z",
                stdout: "",
                stderr: "",
            };
            index_write(dir.path(), &stored, "passed", &origin).expect("entry written");
            index_query(dir.path(), &current, &lookup, "passed")
        };
        // The same entry under the present version is cited, so only the version refuses it.
        assert!(matches!(query_stored_version(2), UnitQuery::Hit(_)));
        assert_eq!(
            query_stored_version(1),
            UnitQuery::Miss(MISS_COVERAGE_UNESTABLISHED)
        );
    }
}
