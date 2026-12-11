//! `gal pipeline-clean` — remove one closed plan runtime directory.

use super::report_capture::{
    refuse_open_operations_cleanup, refuse_proofless_cleanup, scope_link_nodes,
};
use super::run_state::run_binding::{resolve_run, RunAssociation};
use crate::commands::run_state::plan_input::resolve_scope;
use gal_engine::ExitCode;
use gal_foundation::validated_repo_path::{ValidatedRepoPath, ValidatedRepoPathMode};
use std::path::{Path, PathBuf};
use std::process::Command;

fn repository_top() -> Result<PathBuf, String> {
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot determine working directory: {e}"))?;
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("cannot run git rev-parse --show-toplevel: {e}"))?;
    if !output.status.success() {
        return Err("git rev-parse --show-toplevel failed".into());
    }
    let top = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if top.is_empty() {
        return Err("git rev-parse --show-toplevel returned an empty path".into());
    }
    Ok(PathBuf::from(top))
}

fn refuse(err: &mut dyn std::io::Write, path: &Path, reason: impl std::fmt::Display) -> ExitCode {
    let _ = writeln!(err, "refused {}: {reason}", path.display());
    ExitCode::Error
}

pub(crate) fn cmd_pipeline_clean(args: &[String]) -> ExitCode {
    pipeline_clean_impl(args, &mut std::io::stdout(), &mut std::io::stderr())
}

fn pipeline_clean_impl(
    args: &[String],
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> ExitCode {
    let proof = match args {
        [_, _] => None,
        [_, _, flag1, value1, flag2, value2] if flag1 == "--run" && flag2 == "--archive-proof" => {
            Some((value1, value2))
        }
        [_, _, flag1, value1, flag2, value2] if flag1 == "--archive-proof" && flag2 == "--run" => {
            Some((value2, value1))
        }
        _ => {
            let _ = writeln!(err, "usage: gal pipeline-clean <plan-or-prompt-path> [--run <run-id> --archive-proof <proof-id>]");
            return ExitCode::Usage;
        }
    };

    let source = Path::new(&args[1]);
    let top = match repository_top() {
        Ok(top) => top,
        Err(reason) => {
            let _ = writeln!(err, "gal pipeline-clean: {reason}");
            return ExitCode::Error;
        }
    };

    let scope = match resolve_scope(source) {
        Ok(scope) => scope,
        Err(reason) => {
            let target = top.join(".dev").join("pipeline").join(
                source
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("unknown-plan"),
            );
            return refuse(err, &target, reason);
        }
    };
    let target = top.join(".dev").join("pipeline").join(&scope);

    let common = match pipeline::support::git_dir::git_common_dir_in(&top) {
        Ok(common) => common,
        Err(reason) => return refuse(err, &target, reason),
    };
    let receipt = target.join("preflight.receipt.md");
    match (resolve_run(&common, &receipt), proof) {
        (RunAssociation::None, None) => {
            if let Err(reason) = refuse_open_operations_cleanup(&common, &receipt) {
                return refuse(err, &target, reason);
            }
            if let Err(reason) = refuse_proofless_cleanup(&common, &scope) {
                return refuse(err, &target, reason);
            }
        }
        (_, Some((run, proof))) => {
            let outcome = super::report_capture::consume_cleanup_archive(
                &common,
                &top,
                &scope,
                run,
                proof,
                || clean_scope(&top, &scope, &target),
            );
            if let Some(operation) = outcome.operation_id {
                let _ = writeln!(out, "terminal_operation_id: {operation}");
            }
            return match outcome.result {
                Ok(result) => {
                    let _ = writeln!(out, "{result} {}", target.display());
                    ExitCode::Success
                }
                Err(reason) => refuse(err, &target, reason),
            };
        }
        _ => {
            let _ = writeln!(err, "archive required: run gal finalize-check <plan-or-prompt> --archive --run <run-id> --source-worktree <main-absolute-path> --boundary pipeline-clean, then gal finalize-check --verify-archive --archive-proof <proof-id> --run <run-id> --source-worktree <main-absolute-path> --source-set <source-set-id> --boundary pipeline-clean");
            return refuse(
                err,
                &target,
                "bound or unknown run association requires a verified archive proof",
            );
        }
    }

    match clean_scope(&top, &scope, &target) {
        Ok(result) => {
            let _ = writeln!(out, "{result} {}", target.display());
            let _ = writeln!(out, "archive: none (no-bound-run)");
            ExitCode::Success
        }
        Err(reason) => refuse(err, &target, reason),
    }
}

fn clean_scope(top: &Path, scope: &str, target: &Path) -> Result<&'static str, String> {
    for active in [
        top.join(".dev").join("plans").join(format!("{scope}.md")),
        top.join(".dev")
            .join("plans")
            .join(format!("{scope}.prompt.md")),
        top.join(".dev")
            .join("research")
            .join(format!("{scope}.md")),
    ] {
        if active.exists() {
            return Err(format!("active scope file exists: {}", active.display()));
        }
    }
    if scope == "unknown-plan" {
        return Err("reserved scope 'unknown-plan'".into());
    }

    if !target.exists() {
        return Ok("already-absent");
    }

    let binding = match ValidatedRepoPath::new(
        top,
        Path::new(&format!(".dev/pipeline/{scope}")),
        ValidatedRepoPathMode::ValidatedDirectChildDirectory {
            expected_parent: ".dev/pipeline".into(),
        },
    ) {
        Ok(binding) => binding,
        Err(error) => return Err(error.to_string()),
    };
    if let Err(error) = binding.recheck() {
        return Err(error.to_string());
    }
    unlink_scope_links(binding.full_path())?;
    if let Err(error) = std::fs::remove_dir_all(binding.full_path()) {
        return Err(error.to_string());
    }
    Ok("removed")
}

/// Removes every link node under the scope before the plain directories are cleared. All nodes
/// are classified first, so an unsupported node refuses before anything is removed.
fn unlink_scope_links(scope: &Path) -> Result<(), String> {
    for (path, node) in scope_link_nodes(scope)? {
        node.remove(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn prior_proof_validation() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let scope = repo.join(".dev").join("pipeline").join("archived");
        fs::create_dir_all(&scope).unwrap();
        let _cwd = CwdGuard::enter(&repo);
        let archive = repo.join(".git").join("gal").join("archive").join("v1");
        let clean = || {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = pipeline_clean_impl(
                &[
                    "pipeline-clean".into(),
                    ".dev/plans/archived.prompt.md".into(),
                ],
                &mut out,
                &mut err,
            );
            (code, String::from_utf8_lossy(&err).into_owned())
        };
        for (directory, bytes) in [
            (
                "closures",
                serde_json::json!({"scope":"archived"}).to_string(),
            ),
            ("closures", "damaged".to_string()),
            ("proofs", "damaged".to_string()),
        ] {
            let directory = archive.join(directory);
            fs::create_dir_all(&directory).unwrap();
            let file = directory.join(format!("{}.json", "0".repeat(64)));
            fs::write(&file, bytes).unwrap();
            let (code, err) = clean();
            assert_ne!(code, ExitCode::Success, "{err}");
            assert!(scope.exists());
            fs::remove_file(file).unwrap();
        }
        fs::write(
            archive.join("closures").join("other.json"),
            serde_json::json!({"scope":"another"}).to_string(),
        )
        .unwrap();
        let (code, err) = clean();
        assert_eq!(code, ExitCode::Success, "{err}");
        assert!(!scope.exists());
    }
    use super::*;
    use gal_foundation::platform::{create_dir_link, remove_dir_link};
    use std::fs;
    use tempfile::TempDir;

    struct CwdGuard {
        original: PathBuf,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl CwdGuard {
        fn enter(dir: &Path) -> Self {
            let lock = crate::commands::ENV_GUARD
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let original = std::env::current_dir().expect("get current dir");
            std::env::set_current_dir(dir).expect("set current dir");
            Self {
                original,
                _lock: lock,
            }
        }
    }

    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.original);
        }
    }

    fn init_test_repo(tmp: &TempDir) -> PathBuf {
        let r = tmp.path().to_path_buf();
        let status = Command::new("git")
            .args(["init", "--initial-branch=main"])
            .current_dir(&r)
            .status()
            .or_else(|_| Command::new("git").args(["init"]).current_dir(&r).status())
            .expect("git init");
        assert!(status.success(), "git init must succeed");
        let _ = Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&r)
            .status();
        let _ = Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&r)
            .status();
        r
    }

    fn setup_sibling_scope(repo: &Path) -> (PathBuf, Vec<u8>) {
        let sibling_dir = repo.join(".dev").join("pipeline").join("sibling-scope");
        fs::create_dir_all(&sibling_dir).expect("create sibling dir");
        let sibling_file = sibling_dir.join("sibling.txt");
        let sibling_content = b"sibling invariant payload\n".to_vec();
        fs::write(&sibling_file, &sibling_content).expect("write sibling file");
        (sibling_file, sibling_content)
    }

    fn assert_sibling_unchanged(sibling_file: &Path, expected: &[u8]) {
        assert!(sibling_file.exists(), "sibling file must exist");
        let actual = fs::read(sibling_file).expect("read sibling file");
        assert_eq!(actual, expected, "sibling scope must be byte-identical");
    }

    #[test]
    fn link_descriptor_compatibility() {
        let tmp = TempDir::new().unwrap();
        let external = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let sentinel = external.path().join("sentinel.txt");
        fs::write(&sentinel, "sentinel\n").unwrap();
        let (sibling, sibling_content) = setup_sibling_scope(&repo);
        let scope = repo.join(".dev").join("pipeline").join("linked");
        let proof = scope.join("task").join("red-proof");
        fs::create_dir_all(&proof).unwrap();
        fs::write(proof.join("probe.txt"), "probe\n").unwrap();
        let gone = external.path().join("gone");
        fs::create_dir(&gone).unwrap();
        create_dir_link(&gone, &proof.join("current")).unwrap();
        fs::remove_dir(&gone).unwrap();
        create_dir_link(external.path(), &proof.join("external")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sentinel, proof.join("file")).unwrap();
        #[cfg(windows)]
        let _unprivileged = std::os::windows::fs::symlink_file(&sentinel, proof.join("file"));

        assert_eq!(clean_scope(&repo, "linked", &scope), Ok("removed"));
        assert!(!scope.exists());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "sentinel\n");
        assert_sibling_unchanged(&sibling, &sibling_content);
    }

    #[test]
    fn tp_09_missing_argument_is_usage() {
        assert_eq!(
            cmd_pipeline_clean(&["pipeline-clean".into()]),
            ExitCode::Usage
        );
    }

    #[test]
    fn tp_09_extra_argument_is_usage() {
        assert_eq!(
            cmd_pipeline_clean(&["pipeline-clean".into(), "a.md".into(), "extra".into()]),
            ExitCode::Usage
        );
    }

    #[test]
    fn tp_09_removed() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let (sib_file, sib_data) = setup_sibling_scope(&repo);

        let target_dir = repo.join(".dev").join("pipeline").join("sample-plan");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("log.txt"), b"runtime data").unwrap();

        let _guard = CwdGuard::enter(&repo);
        let exit = cmd_pipeline_clean(&[
            "pipeline-clean".into(),
            ".dev/plans/sample-plan.prompt.md".into(),
        ]);
        assert_eq!(exit, ExitCode::Success);
        assert!(!target_dir.exists(), "target scope must be removed");
        assert_sibling_unchanged(&sib_file, &sib_data);
    }

    #[test]
    fn tp_09_already_absent() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let (sib_file, sib_data) = setup_sibling_scope(&repo);

        let target_dir = repo.join(".dev").join("pipeline").join("sample-plan");
        assert!(!target_dir.exists());

        let _guard = CwdGuard::enter(&repo);
        let exit = cmd_pipeline_clean(&[
            "pipeline-clean".into(),
            ".dev/plans/sample-plan.prompt.md".into(),
        ]);
        assert_eq!(exit, ExitCode::Success);
        assert!(!target_dir.exists());
        assert_sibling_unchanged(&sib_file, &sib_data);
    }

    /// A retired run `run`, with a preflight receipt naming it in the scope of `sample-plan`,
    /// so the two-argument cleanup reads the scope as unbound. `operations` lists each
    /// operation of the run and whether it has an end record.
    fn retired_run_scope(repo: &Path, run: &str, operations: &[(&str, bool)]) -> PathBuf {
        use crate::commands::run_state::evidence_record::{entry_id, event};
        let store = pipeline::report::EvidenceStore::open(&repo.join(".git")).unwrap();
        let terminal = event(
            run,
            "op-0000000000000000",
            crate::commands::run_state::run_binding::TERMINAL_EVENT,
            "pipeline",
            "pipeline-terminal",
            serde_json::json!({}),
        );
        store.publish(&terminal).unwrap();
        for (operation, ended) in operations {
            let entry = entry_id(operation).unwrap();
            let begin = event(
                &entry,
                operation,
                operation,
                "finalize",
                "operation-begin",
                serde_json::json!({"run_id": run, "phase": "finalize"}),
            );
            store.publish(&begin).unwrap();
            if *ended {
                let end = event(
                    &entry,
                    operation,
                    &format!("{operation}-end"),
                    "finalize",
                    "operation-end",
                    serde_json::json!({"status": "completed"}),
                );
                store.publish(&end).unwrap();
            }
        }
        let scope = repo.join(".dev").join("pipeline").join("sample-plan");
        fs::create_dir_all(&scope).unwrap();
        fs::write(
            scope.join("preflight.receipt.md"),
            format!("# pipeline-preflight receipt\nrun_id: {run}\n"),
        )
        .unwrap();
        scope
    }

    fn clean_sample_plan(repo: &Path) -> (ExitCode, String) {
        let _guard = CwdGuard::enter(repo);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = pipeline_clean_impl(
            &[
                "pipeline-clean".into(),
                ".dev/plans/sample-plan.prompt.md".into(),
            ],
            &mut out,
            &mut err,
        );
        (code, String::from_utf8_lossy(&err).into_owned())
    }

    #[test]
    fn cleanup_refuses_while_an_operation_of_the_run_has_no_end_record() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let scope = retired_run_scope(
            &repo,
            "run-clean-1",
            &[
                ("op-00000000000000a1", false),
                ("op-00000000000000a2", true),
            ],
        );
        let (code, err) = clean_sample_plan(&repo);
        assert_eq!(code, ExitCode::Error, "{err}");
        assert!(err.contains("op-00000000000000a1"), "{err}");
        assert!(!err.contains("op-00000000000000a2"), "{err}");
        assert!(
            err.contains(
                "gal usage end --operation op-00000000000000a1 --status stopped --reason <code>"
            ),
            "{err}"
        );
        assert!(
            scope.join("preflight.receipt.md").exists(),
            "nothing removed"
        );
    }

    #[test]
    fn cleanup_does_not_refuse_when_every_operation_of_the_run_is_ended() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let scope = retired_run_scope(&repo, "run-clean-2", &[("op-00000000000000b1", true)]);
        let (code, err) = clean_sample_plan(&repo);
        assert_eq!(code, ExitCode::Success, "{err}");
        assert!(!scope.exists());
    }

    #[test]
    fn cleanup_does_not_refuse_an_open_operation_when_the_scope_names_no_run() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let scope = retired_run_scope(&repo, "run-clean-3", &[("op-00000000000000c1", false)]);
        fs::write(
            scope.join("preflight.receipt.md"),
            "# pipeline-preflight receipt\n",
        )
        .unwrap();
        let (code, err) = clean_sample_plan(&repo);
        assert_eq!(code, ExitCode::Success, "{err}");
        assert!(!scope.exists());
    }

    #[test]
    fn tp_09_refused_while_plan_prompt_or_research_file_exists() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let (sib_file, sib_data) = setup_sibling_scope(&repo);

        let target_dir = repo.join(".dev").join("pipeline").join("sample-plan");
        fs::create_dir_all(&target_dir).unwrap();

        let plans_dir = repo.join(".dev").join("plans");
        let research_dir = repo.join(".dev").join("research");
        fs::create_dir_all(&plans_dir).unwrap();
        fs::create_dir_all(&research_dir).unwrap();

        let _guard = CwdGuard::enter(&repo);

        // Branch: plan file exists
        let plan_file = plans_dir.join("sample-plan.md");
        fs::write(&plan_file, "# Plan").unwrap();
        let exit = cmd_pipeline_clean(&[
            "pipeline-clean".into(),
            ".dev/plans/sample-plan.prompt.md".into(),
        ]);
        assert_eq!(exit, ExitCode::Error);
        assert!(target_dir.exists());
        assert_sibling_unchanged(&sib_file, &sib_data);
        fs::remove_file(&plan_file).unwrap();

        // Branch: prompt file exists
        let prompt_file = plans_dir.join("sample-plan.prompt.md");
        fs::write(&prompt_file, "# Prompt").unwrap();
        let exit = cmd_pipeline_clean(&[
            "pipeline-clean".into(),
            ".dev/plans/sample-plan.prompt.md".into(),
        ]);
        assert_eq!(exit, ExitCode::Error);
        assert!(target_dir.exists());
        assert_sibling_unchanged(&sib_file, &sib_data);
        fs::remove_file(&prompt_file).unwrap();

        // Branch: research file exists
        let research_file = research_dir.join("sample-plan.md");
        fs::write(&research_file, "# Research").unwrap();
        let exit = cmd_pipeline_clean(&[
            "pipeline-clean".into(),
            ".dev/plans/sample-plan.prompt.md".into(),
        ]);
        assert_eq!(exit, ExitCode::Error);
        assert!(target_dir.exists());
        assert_sibling_unchanged(&sib_file, &sib_data);
        fs::remove_file(&research_file).unwrap();
    }

    #[test]
    fn tp_09_refused_for_unknown_plan_20260915_and_locks() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let (sib_file, sib_data) = setup_sibling_scope(&repo);

        let _guard = CwdGuard::enter(&repo);

        // unknown-plan
        let exit =
            cmd_pipeline_clean(&["pipeline-clean".into(), ".dev/plans/unknown-plan.md".into()]);
        assert_eq!(exit, ExitCode::Error);
        assert_sibling_unchanged(&sib_file, &sib_data);

        // 20260915 (8-digit date root)
        let exit = cmd_pipeline_clean(&["pipeline-clean".into(), ".dev/plans/20260915.md".into()]);
        assert_eq!(exit, ExitCode::Error);
        assert_sibling_unchanged(&sib_file, &sib_data);

        // .locks
        let exit = cmd_pipeline_clean(&["pipeline-clean".into(), ".dev/plans/.locks.md".into()]);
        assert_eq!(exit, ExitCode::Error);
        assert_sibling_unchanged(&sib_file, &sib_data);
    }

    #[test]
    fn tp_09_refused_for_symlink_component_junction() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let (sib_file, sib_data) = setup_sibling_scope(&repo);

        let real_target = tmp.path().join("real_target_dir");
        fs::create_dir_all(&real_target).unwrap();
        fs::write(real_target.join("precious.txt"), b"do not delete").unwrap();

        let link_target = repo.join(".dev").join("pipeline").join("sym-scope");
        fs::create_dir_all(repo.join(".dev").join("pipeline")).unwrap();
        create_dir_link(&real_target, &link_target).expect("create junction or symlink");

        let _guard = CwdGuard::enter(&repo);
        let exit = cmd_pipeline_clean(&[
            "pipeline-clean".into(),
            ".dev/plans/sym-scope.prompt.md".into(),
        ]);
        assert_eq!(exit, ExitCode::Error);
        assert!(real_target.exists(), "real target dir must not be deleted");
        assert!(
            real_target.join("precious.txt").exists(),
            "target content preserved"
        );
        assert_sibling_unchanged(&sib_file, &sib_data);

        let _ = remove_dir_link(&link_target);
    }

    #[test]
    fn tp_09_subdirectory_run_prints_absolute_path_under_repo_top() {
        let tmp = TempDir::new().unwrap();
        let repo = init_test_repo(&tmp);
        let (sib_file, sib_data) = setup_sibling_scope(&repo);

        let subdir = repo.join("crates").join("some_sub");
        fs::create_dir_all(&subdir).unwrap();

        let target_dir = repo.join(".dev").join("pipeline").join("sub-scope");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("file.txt"), b"hello").unwrap();

        let _guard = CwdGuard::enter(&subdir);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let exit = pipeline_clean_impl(
            &[
                "pipeline-clean".into(),
                ".dev/plans/sub-scope.prompt.md".into(),
            ],
            &mut out,
            &mut err,
        );
        assert_eq!(exit, ExitCode::Success);
        let out_str = String::from_utf8(out).unwrap();
        assert!(out_str.starts_with("removed "));
        let printed_path_str = out_str
            .lines()
            .next()
            .unwrap()
            .strip_prefix("removed ")
            .unwrap()
            .trim();
        let printed_path = PathBuf::from(printed_path_str);
        let canonical_repo = repo.canonicalize().unwrap();
        assert!(
            printed_path.is_absolute(),
            "printed path must be absolute: {printed_path_str}"
        );
        let expected_path = canonical_repo
            .join(".dev")
            .join("pipeline")
            .join("sub-scope")
            .to_string_lossy()
            .replace("\\\\?\\", "")
            .replace('\\', "/");
        assert_eq!(
            printed_path.to_string_lossy().replace('\\', "/"),
            expected_path,
            "printed path must match repository top level path"
        );
        assert!(!target_dir.exists());
        assert_sibling_unchanged(&sib_file, &sib_data);
    }
}
