//! Compile-free precheck for `gal test-run`. Runs before any build stage, never calls
//! `cargo build` or `cargo test`, and returns every scope problem instead of stopping
//! at the first one.

use crate::build::NON_COMPILE_PATHS;
use crate::cargo_test_commands::{self, CargoImpactGraph, CargoTestTarget};
use crate::evidence::path_contains;
use crate::run::{testrun_git_command, IssueKind, Note, NoteKind, RunMode};
use crate::selection::{selection_changed_paths, SELECTION_DIFF_FLAGS};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// One scope problem found before any build stage runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecheckIssue {
    pub kind: IssueKind,
    pub path: Option<String>,
    pub detail: String,
}

pub struct PrecheckRequest<'a> {
    pub root: &'a Path,
    pub mode: RunMode,
    pub prompt: Option<&'a Path>,
    pub base: Option<&'a str>,
    pub head: Option<&'a str>,
}

/// Returns every precheck issue for one request. An empty list means the build may proceed.
pub fn run_precheck(request: &PrecheckRequest) -> Vec<PrecheckIssue> {
    run_precheck_noted(request).0
}

/// The issues of `run_precheck`, and one note for each uncommitted workflow file that the task
/// precheck ignored, because the run reads the committed version of it.
pub fn run_precheck_noted(request: &PrecheckRequest) -> (Vec<PrecheckIssue>, Vec<Note>) {
    match request.mode {
        RunMode::Task => task_precheck(request),
        RunMode::Affected => (affected_precheck(request), Vec::new()),
        RunMode::Failures => (Vec::new(), Vec::new()),
    }
}

fn scope_gap(detail: impl Into<String>) -> PrecheckIssue {
    PrecheckIssue {
        kind: IssueKind::ScopeGap,
        path: None,
        detail: detail.into(),
    }
}

fn git_text(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = testrun_git_command(root)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(pipeline::support::git_command::describe_git_failure(
            args, &output,
        ));
    }
    Ok(pipeline::support::git_command::trim_stdout(&output))
}

fn git_paths(root: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let output = testrun_git_command(root)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(pipeline::support::git_command::describe_git_failure(
            args, &output,
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

fn cargo_metadata(directory: &Path) -> Result<serde_json::Value, String> {
    let output = Command::new("cargo")
        .current_dir(directory)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output();
    crate::run::testrun_capture_process(
        "metadata",
        "cargo metadata --no-deps --offline --format-version 1",
        &output,
    );
    let output = output.map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
}

/// Index entries that hide the content of their file from `git diff`: `git ls-files -v` marks
/// skip-worktree with the tag `S` and assume-unchanged with a lowercase tag. An entry without a
/// file on disk, as in a sparse checkout, hides nothing.
fn precheck_hidden_entries(root: &Path) -> Result<Vec<String>, String> {
    Ok(git_paths(root, &["ls-files", "-v", "-z"])?
        .into_iter()
        .filter_map(|entry| {
            let (tag, path) = entry.split_once(' ')?;
            let hidden = tag == "S" || tag.chars().all(|tag| tag.is_ascii_lowercase());
            (hidden && root.join(path).symlink_metadata().is_ok()).then(|| path.to_owned())
        })
        .collect())
}

/// Task mode: the prompt's `Task Final Commit` must equal HEAD, and no file outside the
/// prompt and state may be dirty or hidden from the diff. Each mismatch and each such file is
/// one scope gap.
fn task_precheck(request: &PrecheckRequest) -> (Vec<PrecheckIssue>, Vec<Note>) {
    let Some(prompt) = request.prompt else {
        return (vec![scope_gap("task mode requires a prompt")], Vec::new());
    };
    let prompt_path = if prompt.is_absolute() {
        prompt.to_path_buf()
    } else {
        request.root.join(prompt)
    };
    let text = match std::fs::read_to_string(&prompt_path) {
        Ok(text) => text,
        Err(error) => {
            return (
                vec![scope_gap(format!(
                    "prompt unreadable {}: {error}",
                    prompt_path.display()
                ))],
                Vec::new(),
            )
        }
    };
    let expected = text.split_once("## Status").and_then(|(_, status)| {
        status
            .lines()
            .find_map(|line| line.trim().strip_prefix("Task Final Commit:"))
            .map(|commit| commit.trim().to_owned())
    });
    let Some(expected) = expected else {
        return (vec![scope_gap("missing Task Final Commit")], Vec::new());
    };
    let mut issues = Vec::new();
    match git_text(request.root, &["rev-parse", "HEAD"]) {
        Ok(observed) if observed == expected => {}
        Ok(observed) => issues.push(scope_gap(format!(
            "HEAD {observed} does not match Task Final Commit {expected}"
        ))),
        Err(error) => issues.push(scope_gap(error)),
    }
    let prompt_relative = relative_path(request.root, &prompt_path);
    let mut changed = vec!["diff", "--name-only", "-z"];
    changed.extend(SELECTION_DIFF_FLAGS);
    changed.extend(["HEAD", "--"]);
    let mut reported = BTreeSet::new();
    // The claims table that the run reads is a workflow file too, and the run reads its
    // committed version, but a change of it is a change of the proof, so it stays a gap.
    let claims = crate::selection::selection_claims_path(prompt);
    let mut notes = Vec::new();
    for listing in [
        git_paths(request.root, &changed),
        git_paths(
            request.root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
        ),
        precheck_hidden_entries(request.root),
    ] {
        match listing {
            Ok(paths) => {
                for path in paths {
                    if Some(&path) == prompt_relative.as_ref()
                        || path == ".dev/state.md"
                        || !reported.insert(path.clone())
                    {
                        continue;
                    }
                    // Every reader of a listed workflow file reads its committed version.
                    if path != claims
                        && NON_COMPILE_PATHS
                            .iter()
                            .any(|listed| path_contains(listed, &path))
                    {
                        notes.push(Note {
                            kind: NoteKind::Narrowed,
                            detail: format!(
                                "uncommitted workflow file {path} ignored, the run reads the committed version"
                            ),
                            path,
                        });
                        continue;
                    }
                    issues.push(PrecheckIssue {
                        kind: IssueKind::ScopeGap,
                        detail: format!(
                            "dirty file outside the controlled prompt and state: {path}"
                        ),
                        path: Some(path),
                    });
                }
            }
            Err(error) => issues.push(scope_gap(error)),
        }
    }
    (issues, notes)
}

/// Affected mode: map the changed paths to test targets with the base and head graphs, then
/// confirm that every selected target has a provable cfg gate.
fn affected_precheck(request: &PrecheckRequest) -> Vec<PrecheckIssue> {
    let (Some(base), Some(head)) = (request.base, request.head) else {
        return vec![scope_gap("affected mode requires base and head")];
    };
    let changes: Vec<String> = match selection_changed_paths(request.root, base, head) {
        Ok(changes) => changes.into_iter().map(|change| change.path).collect(),
        Err(error) => return vec![scope_gap(error)],
    };
    let head_metadata = match cargo_metadata(request.root) {
        Ok(metadata) => metadata,
        Err(error) => return vec![scope_gap(error)],
    };
    let head_graph = match cargo_test_commands::cargo_impact_graph(request.root, &head_metadata) {
        Ok(graph) => graph,
        Err(error) => return vec![scope_gap(error)],
    };
    let base_graph = if base == head {
        CargoImpactGraph::default()
    } else {
        match base_graph(request.root, base) {
            Ok(graph) => graph,
            Err(error) => return vec![scope_gap(error)],
        }
    };
    let selection = cargo_test_commands::select_cargo_impact(&base_graph, &head_graph, &changes);
    let mut issues: Vec<PrecheckIssue> = selection
        .issues
        .iter()
        .map(|issue| selection_issue(issue))
        .collect();
    let mut targets: Vec<&CargoTestTarget> = selection.required.keys().collect();
    targets.sort();
    for target in targets {
        issues.extend(cfg_issue(request.root, &head_metadata, target));
    }
    issues
}

/// Reads the base graph from a detached checkout that is removed before returning.
fn base_graph(root: &Path, base: &str) -> Result<CargoImpactGraph, String> {
    let checkout = std::env::temp_dir().join(format!(
        "gal-precheck-base-{}-{}",
        std::process::id(),
        crate::run::utc_rfc3339(std::time::SystemTime::now()).replace(':', "-")
    ));
    let checkout_text = checkout.to_string_lossy().into_owned();
    git_text(root, &["worktree", "add", "--detach", &checkout_text, base])?;
    let graph = cargo_metadata(&checkout)
        .and_then(|metadata| cargo_test_commands::cargo_impact_graph(&checkout, &metadata));
    let _ = git_text(root, &["worktree", "remove", "--force", &checkout_text]);
    let _ = std::fs::remove_dir_all(&checkout);
    graph
}

fn selection_issue(text: &str) -> PrecheckIssue {
    match text.strip_prefix("unclassified-path: ") {
        Some(path) => PrecheckIssue {
            kind: IssueKind::UnclassifiedPath,
            path: Some(path.to_owned()),
            detail: "changed path has no Cargo owner and is not documentation".into(),
        },
        None => scope_gap(text.strip_prefix("scope-gap: ").unwrap_or(text)),
    }
}

fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let root = std::fs::canonicalize(root).ok()?;
    let path = std::fs::canonicalize(path).ok()?;
    path.strip_prefix(root)
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

fn target_source(
    metadata: &serde_json::Value,
    target: &CargoTestTarget,
) -> Option<std::path::PathBuf> {
    metadata["packages"]
        .as_array()?
        .iter()
        .filter(|package| package["name"] == target.package.as_str())
        .flat_map(|package| package["targets"].as_array().into_iter().flatten())
        .find(|candidate| {
            candidate["name"] == target.name.as_str()
                && candidate["kind"].as_array().is_some_and(|kinds| {
                    kinds
                        .iter()
                        .any(|kind| kind.as_str() == Some(target.kind.as_str()))
                })
        })
        .and_then(|candidate| candidate["src_path"].as_str())
        .map(std::path::PathBuf::from)
}

/// The first cfg gate on a target that cannot be decided on this host. A `#[cfg(test)]` gate is
/// always decided by the test harness, so it is not a gap.
fn unprovable_cfg(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    lines.iter().enumerate().find_map(|(index, line)| {
        let crate_level = line.strip_prefix("#![cfg(");
        let module_level = line.strip_prefix("#[cfg(").filter(|_| {
            lines
                .get(index + 1)
                .is_some_and(|next| next.contains("mod "))
        });
        let expression = crate_level.or(module_level)?.strip_suffix(")]")?;
        (expression != "test" && cfg_expression_holds_on_host(expression).is_none())
            .then(|| expression.to_owned())
    })
}

/// The scope gap for a target whose source has a cfg gate that cannot be decided on this host.
pub fn cfg_issue(
    root: &Path,
    metadata: &serde_json::Value,
    target: &CargoTestTarget,
) -> Option<PrecheckIssue> {
    let Some(source) = target_source(metadata, target) else {
        return Some(scope_gap(format!(
            "source path unknown for {}:{}",
            target.package, target.name
        )));
    };
    let text = match std::fs::read_to_string(&source) {
        Ok(text) => text,
        Err(error) => {
            return Some(scope_gap(format!(
                "source unreadable for {}:{}: {error}",
                target.package, target.name
            )))
        }
    };
    unprovable_cfg(&text).map(|expression| PrecheckIssue {
        kind: IssueKind::ScopeGap,
        path: Some(
            source
                .strip_prefix(root)
                .unwrap_or(&source)
                .to_string_lossy()
                .replace('\\', "/"),
        ),
        detail: format!(
            "cfg expression not provable on this host for {}:{}: {expression}",
            target.package, target.name
        ),
    })
}

/// Evaluates a cfg expression for this host. `None` means the expression is not provable here.
pub fn cfg_expression_holds_on_host(expression: &str) -> Option<bool> {
    fn split_top_level(text: &str) -> Option<Vec<&str>> {
        let mut parts = Vec::new();
        let (mut depth, mut start) = (0usize, 0usize);
        for (index, character) in text.char_indices() {
            match character {
                '(' => depth += 1,
                ')' => depth = depth.checked_sub(1)?,
                ',' if depth == 0 => {
                    parts.push(&text[start..index]);
                    start = index + 1;
                }
                _ => {}
            }
        }
        if depth != 0 {
            return None;
        }
        if !text[start..].trim().is_empty() {
            parts.push(&text[start..]);
        }
        Some(parts)
    }
    let expression = expression.trim();
    let call = |name: &str| {
        expression
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('('))
            .and_then(|rest| rest.strip_suffix(')'))
    };
    if let Some(inner) = call("not") {
        return cfg_expression_holds_on_host(inner).map(|value| !value);
    }
    if let Some(inner) = call("all") {
        let mut result = true;
        for part in split_top_level(inner)? {
            result &= cfg_expression_holds_on_host(part)?;
        }
        return Some(result);
    }
    if let Some(inner) = call("any") {
        let mut result = false;
        for part in split_top_level(inner)? {
            result |= cfg_expression_holds_on_host(part)?;
        }
        return Some(result);
    }
    match expression {
        "unix" => return Some(cfg!(unix)),
        "windows" => return Some(cfg!(windows)),
        _ => {}
    }
    let (key, value) = expression.split_once('=')?;
    let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
    match key.trim() {
        "target_os" => Some(std::env::consts::OS == value),
        "target_family" => Some(std::env::consts::FAMILY == value),
        _ => None,
    }
}

#[cfg(test)]

mod tests {

    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn precheck_cfg_expressions_are_proved_only_for_known_predicates() {
        assert_eq!(cfg_expression_holds_on_host("any()"), Some(false));
        assert_eq!(cfg_expression_holds_on_host("all()"), Some(true));
        assert_eq!(cfg_expression_holds_on_host("not(any())"), Some(true));
        assert_eq!(
            cfg_expression_holds_on_host("all(unix, windows)"),
            Some(false)
        );
        assert_eq!(
            cfg_expression_holds_on_host("not(target_os = \"windows\")"),
            Some(!cfg!(windows))
        );
        assert_eq!(
            cfg_expression_holds_on_host("any(target_os = \"nowhere\", feature = \"x\")"),
            None
        );
        assert_eq!(cfg_expression_holds_on_host("feature = \"x\""), None);
        assert_eq!(cfg_expression_holds_on_host("not(any()"), None);
    }

    /// A fixture git call that reads only the empty config file `config` besides the repository.
    fn precheck_flag_git(root: &Path, config: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", config)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A repository with one commit of `files`, and the directory of its empty git config.
    fn precheck_flag_repo(files: &[(&str, &str)]) -> (TempDir, TempDir, PathBuf) {
        let repo = TempDir::new().unwrap();
        let holder = TempDir::new().unwrap();
        let config = holder.path().join("empty-config");
        std::fs::write(&config, "").unwrap();
        precheck_flag_git(repo.path(), &config, &["init", "-q"]);
        for (path, text) in files {
            let full = repo.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        precheck_flag_git(repo.path(), &config, &["add", "-A"]);
        precheck_flag_git(repo.path(), &config, &["commit", "-q", "-m", "base"]);
        (repo, holder, config)
    }

    fn precheck_flag_dirty(path: &str) -> PrecheckIssue {
        PrecheckIssue {
            kind: IssueKind::ScopeGap,
            path: Some(path.to_owned()),
            detail: format!("dirty file outside the controlled prompt and state: {path}"),
        }
    }

    /// A committed repository with a prompt, a source plan, a claims table, a project file and a
    /// source file, whose prompt names HEAD as the final commit. Calls `edit` with the root, then
    /// runs the task precheck.
    fn precheck_workflow_run(edit: impl Fn(&Path)) -> (Vec<PrecheckIssue>, Vec<Note>) {
        let prompt = ".dev/plans/alpha.prompt.md";
        let (repo, _holder, config) = precheck_flag_repo(&[
            (
                prompt, "draft
",
            ),
            (
                ".dev/plans/alpha.md",
                "plan
",
            ),
            (
                ".dev/plans/alpha.claims.md",
                "claims
",
            ),
            (
                ".dev/project.md",
                "project
",
            ),
            (
                ".dev/state.md",
                "state
",
            ),
            (
                "src/lib.rs",
                "pub const A: u8 = 1;
",
            ),
        ]);
        let root = repo.path();
        let head = precheck_flag_git(root, &config, &["rev-parse", "HEAD"]);
        std::fs::write(
            root.join(prompt),
            format!(
                "## Status

Task Final Commit: {head}
"
            ),
        )
        .unwrap();
        precheck_flag_git(root, &config, &["commit", "-q", "-a", "-m", "prompt"]);
        let head = precheck_flag_git(root, &config, &["rev-parse", "HEAD"]);
        std::fs::write(
            root.join(prompt),
            format!(
                "## Status

Task Final Commit: {head}
"
            ),
        )
        .unwrap();
        edit(root);
        run_precheck_noted(&PrecheckRequest {
            root,
            mode: RunMode::Task,
            prompt: Some(Path::new(prompt)),
            base: None,
            head: None,
        })
    }

    #[test]
    fn precheck_task_dirty_source_plan_is_noted_and_no_gap() {
        let (issues, notes) = precheck_workflow_run(|root| {
            std::fs::write(
                root.join(".dev/plans/alpha.md"),
                "edited plan
",
            )
            .unwrap();
        });
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].path, ".dev/plans/alpha.md");
        assert!(
            notes[0]
                .detail
                .contains("the run reads the committed version"),
            "{notes:?}"
        );
    }

    #[test]
    fn precheck_task_untracked_research_file_is_noted_and_no_gap() {
        let (issues, notes) = precheck_workflow_run(|root| {
            std::fs::create_dir_all(root.join(".dev/research")).unwrap();
            std::fs::write(
                root.join(".dev/research/new.md"),
                "notes
",
            )
            .unwrap();
        });
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].path, ".dev/research/new.md");
    }

    #[test]
    fn precheck_task_dirty_claims_file_stays_a_gap() {
        let (issues, notes) = precheck_workflow_run(|root| {
            std::fs::write(
                root.join(".dev/plans/alpha.claims.md"),
                "edited
",
            )
            .unwrap();
        });
        assert_eq!(issues, [precheck_flag_dirty(".dev/plans/alpha.claims.md")]);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn precheck_task_dirty_source_and_project_files_stay_gaps() {
        let (mut issues, notes) = precheck_workflow_run(|root| {
            std::fs::write(
                root.join("src/lib.rs"),
                "pub const A: u8 = 2;
",
            )
            .unwrap();
            std::fs::write(
                root.join(".dev/project.md"),
                "edited
",
            )
            .unwrap();
        });
        issues.sort_by(|left, right| left.path.cmp(&right.path));
        assert_eq!(
            issues,
            [".dev/project.md", "src/lib.rs"].map(precheck_flag_dirty)
        );
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn precheck_task_reports_a_hidden_index_entry_only_while_its_file_exists() {
        let prompt = ".dev/plans/alpha.prompt.md";
        let (repo, _holder, config) = precheck_flag_repo(&[
            (prompt, "draft\n"),
            (".dev/state.md", "state\n"),
            ("absent-assumed.txt", "a\n"),
            ("absent-skipped.txt", "b\n"),
            ("assumed edited.txt", "c\n"),
            ("assumed.txt", "d\n"),
            ("both.txt", "e\n"),
            ("plain.txt", "f\n"),
            ("skipped.txt", "g\n"),
            ("staged.txt", "h\n"),
        ]);
        let root = repo.path();
        let git = |args: &[&str]| precheck_flag_git(root, &config, args);
        let head = git(&["rev-parse", "HEAD"]);
        std::fs::write(root.join("staged.txt"), "staged change\n").unwrap();
        git(&["add", "staged.txt"]);
        git(&[
            "update-index",
            "--skip-worktree",
            ".dev/state.md",
            "absent-skipped.txt",
            "both.txt",
            "skipped.txt",
        ]);
        git(&[
            "update-index",
            "--assume-unchanged",
            prompt,
            "absent-assumed.txt",
            "assumed edited.txt",
            "assumed.txt",
            "both.txt",
            "staged.txt",
        ]);
        std::fs::remove_file(root.join("absent-assumed.txt")).unwrap();
        std::fs::remove_file(root.join("absent-skipped.txt")).unwrap();
        std::fs::write(root.join("assumed edited.txt"), "hidden edit\n").unwrap();
        std::fs::write(
            root.join(prompt),
            format!("## Status\n\nTask Final Commit: {head}\n"),
        )
        .unwrap();

        let mut issues = run_precheck(&PrecheckRequest {
            root,
            mode: RunMode::Task,
            prompt: Some(Path::new(prompt)),
            base: None,
            head: None,
        });
        issues.sort_by(|left, right| left.path.cmp(&right.path));
        assert_eq!(
            issues,
            [
                "assumed edited.txt",
                "assumed.txt",
                "both.txt",
                "skipped.txt",
                "staged.txt",
            ]
            .map(precheck_flag_dirty)
        );
    }

    #[test]
    fn precheck_fence_cfg_values_separate_proven_from_unproven_predicates() {
        // A target that no host has is proven disabled, alone and below the boolean forms.
        for (expression, holds) in [
            ("target_os = \"none\"", Some(false)),
            ("not(target_os = \"none\")", Some(true)),
            (
                "any(target_os = \"none\", target_family = \"none\")",
                Some(false),
            ),
            (
                "all(\n    not(target_os = \"none\"),\n    any(unix, windows),\n)",
                Some(true),
            ),
            ("test", None),
            ("not(test)", None),
            ("all(test, target_os = \"none\")", None),
            ("debug_assertions", None),
            ("all (unix)", None),
        ] {
            assert_eq!(
                cfg_expression_holds_on_host(expression),
                holds,
                "{expression}"
            );
        }
    }

    #[test]
    fn precheck_reports_a_rename_as_two_paths() {
        let prompt = ".dev/plans/alpha.prompt.md";
        let (repo, _holder, config) = precheck_flag_repo(&[
            (
                "Cargo.toml",
                "[package]\nname=\"alpha\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\n",
            ),
            ("src/lib.rs", "pub const A: u8 = 1;\n"),
            ("stray-kept.bin", "kept\n"),
            ("stray-old.bin", "one\ntwo\nthree\n"),
        ]);
        let root = repo.path();
        let git = |args: &[&str]| precheck_flag_git(root, &config, args);
        git(&["config", "--local", "diff.renames", "true"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["mv", "stray-old.bin", "stray-new.bin"]);
        std::fs::create_dir_all(root.join(".dev/plans")).unwrap();
        std::fs::write(
            root.join(prompt),
            format!("## Status\n\nTask Final Commit: {base}\n"),
        )
        .unwrap();
        let mut staged = run_precheck(&PrecheckRequest {
            root,
            mode: RunMode::Task,
            prompt: Some(Path::new(prompt)),
            base: None,
            head: None,
        });
        staged.sort_by(|left, right| left.path.cmp(&right.path));
        assert_eq!(
            staged,
            ["stray-new.bin", "stray-old.bin"].map(precheck_flag_dirty)
        );

        // A changed source keeps the required selection of the diff from being empty.
        std::fs::write(
            root.join("src/lib.rs"),
            "pub const A: u8 = 2;
",
        )
        .unwrap();
        git(&["add", "src/lib.rs"]);
        git(&["commit", "-q", "-m", "rename"]);
        let head = git(&["rev-parse", "HEAD"]);
        let issues = run_precheck(&PrecheckRequest {
            root,
            mode: RunMode::Affected,
            prompt: None,
            base: Some(&base),
            head: Some(&head),
        });
        let mut reported: Vec<(IssueKind, Option<&str>)> = issues
            .iter()
            .map(|issue| (issue.kind, issue.path.as_deref()))
            .collect();
        reported.sort_by_key(|(_, path)| *path);
        assert_eq!(
            reported,
            [
                (IssueKind::UnclassifiedPath, Some("stray-new.bin")),
                (IssueKind::UnclassifiedPath, Some("stray-old.bin")),
            ],
            "{issues:?}"
        );
    }
}
