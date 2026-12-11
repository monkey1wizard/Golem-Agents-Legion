use super::*;
use pipeline::finalize_mode::{
    check_finalize_mode_with_jj, mode_query_failed_with_jj, named_branch_outcome,
    resolve_finalize_review_prompt_path, FinalizeModeObservations, GitQuery, JjObservations,
};

/// Run `git -C <repo_root> <args>` and return its trimmed stdout, or the failed command.
pub(super) fn git_query(repo_root: &Path, args: &[&str]) -> GitQuery {
    let label = format!("git {}", args.join(" "));
    crate::commands::support::git::keep_successful(crate::commands::support::git::run_git_at(
        repo_root, args,
    ))
    .and_then(|o| String::from_utf8(o.stdout).ok())
    .map(|s| s.trim().to_string())
    .ok_or(label)
}

/// Queries the detached-HEAD observations only when the branch query yields no
/// branch name, so a checkout on a branch runs one git process.
pub(super) fn check_finalize_mode(repo_root: &Path) -> CheckOutcome {
    let branch = git_query(repo_root, &["branch", "--show-current"]);
    match &branch {
        Err(command) => {
            let jj = JjObservations {
                root: repo_root.join(".jj").is_dir(),
            };
            return mode_query_failed_with_jj(command, &jj);
        }
        Ok(name) if !name.is_empty() => return named_branch_outcome(name),
        Ok(_) => {}
    }
    let obs = FinalizeModeObservations {
        branch,
        show_prefix: git_query(repo_root, &["rev-parse", "--show-prefix"]),
        dirs: git_query(
            repo_root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
            ],
        ),
        head: git_query(repo_root, &["rev-parse", "HEAD"]),
        main_tip: git_query(
            repo_root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/heads/main^{commit}",
            ],
        ),
        master_tip: git_query(
            repo_root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/heads/master^{commit}",
            ],
        ),
    };
    let jj = JjObservations {
        root: repo_root.join(".jj").is_dir(),
    };
    check_finalize_mode_with_jj(&obs, &jj)
}

// check(h) — durable-layer commit-hash gate

/// check(h): durable-layer commit-hash gate.
/// Verifies exactly the hash the orchestrator supplies via `--durable-commit`
/// (Sequence 5 hygiene-only), asserting existence only — receipt summary
/// contains no authorization language. Absent a supplied hash, reports
/// `NotRun`; it never reports `Pass` without one.
pub(super) fn check_durable_layer_commit(supplied: Option<&str>, repo_root: &Path) -> CheckOutcome {
    let name = "durable-layer-commit".to_string();
    let Some(hash) = supplied else {
        return CheckOutcome {
            name,
            command: None,
            state: CheckState::NotRun,
            summary: "not supplied".to_string(),
        };
    };
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("cat-file")
        .arg("-e")
        .arg(format!("{hash}^{{commit}}"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    CheckOutcome {
        name,
        command: Some(format!("git cat-file -e {hash}")),
        state: if ok {
            CheckState::Pass
        } else {
            CheckState::Fail
        },
        summary: if ok {
            format!("exists: {hash}")
        } else {
            format!("missing: {hash}")
        },
    }
}

/// check(i): `finalize-review-shape` — hygiene-only row.
/// Resolves the execution prompt, then checks: exactly one
/// `### Finalize Review ` heading under `## Review Results`, a first pipe
/// table whose header names `Requirement`, `L1`, `L2`, `L3`, `L4` and whose
/// data-row count matches the `## Requirements` count, every layer cell in
/// `PASS — <text>` / `FAIL — <text>` / `N/A — <text>` form, L4 JSON evidence,
/// no `N/A` L1 cell,
/// no all-`N/A` row, exactly one `Review Independence:` line, and every
/// backticked Rust-identifier-shaped token (containing `_`) inside an L1 cell
/// resolving through `citation_resolves` — skipped, with a pass-summary note,
/// when the repo has no `crates/` tree.
pub(super) fn check_finalize_review_shape(target: &Path, repo_root: &Path) -> CheckOutcome {
    let prompt_path = resolve_finalize_review_prompt_path(target);
    let Ok(text) = std::fs::read_to_string(&prompt_path) else {
        return CheckOutcome {
            name: FINALIZE_REVIEW_SHAPE_CHECK.to_string(),
            command: None,
            state: CheckState::Fail,
            summary: format!("resolved prompt not found: {}", prompt_path.display()),
        };
    };
    let selected = recorded_selection_commands(repo_root, &prompt_path);
    let shape = evaluate_finalize_review_for_selection(
        &text,
        repo_root,
        ReviewIndependenceRule::Any,
        selected.as_deref(),
    );
    if shape.state != CheckState::Pass {
        return shape;
    }
    if let Err(error) = review_claims_complete(repo_root, &prompt_path, &text) {
        return CheckOutcome {
            name: FINALIZE_REVIEW_SHAPE_CHECK.to_string(),
            command: None,
            state: CheckState::Fail,
            summary: error,
        };
    }
    if let Err(error) = verify_landing_approval(repo_root, &prompt_path) {
        return CheckOutcome {
            name: FINALIZE_REVIEW_SHAPE_CHECK.to_string(),
            command: None,
            state: CheckState::Fail,
            summary: format!("landing approval: {error}"),
        };
    }
    shape
}
