//! `gal test-run`: the command line entry of the test engine. The engine lives in
//! `test_engine::run`. This module maps its outcome to the process exit code and hands it the
//! reader of a task final commit, because that reader belongs to the pipeline run state.

use super::run_state::prompt_status::consumer_final_commit;
use gal_engine::ExitCode;

pub(crate) use ::test_engine::run::*;

fn testrun_exit_code(exit: TestRunExit) -> ExitCode {
    match exit {
        TestRunExit::Success => ExitCode::Success,
        TestRunExit::Error => ExitCode::Error,
        TestRunExit::Usage => ExitCode::Usage,
    }
}

pub(crate) fn cmd_test_run(args: &[String]) -> ExitCode {
    testrun_exit_code(::test_engine::run::cmd_test_run(
        args,
        &consumer_final_commit,
    ))
}

/// The failures run of a pipeline TEST retry for `task`. The command line takes no task in
/// failures mode, so the pipeline hands it over here.
#[cfg_attr(test, allow(dead_code))] // test builds record a stand-in run
pub(crate) fn testrun_retry_task(args: &[String], task: &str) -> ExitCode {
    testrun_exit_code(::test_engine::run::testrun_retry_task(
        args,
        task,
        &consumer_final_commit,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn entry_commit_args() -> TestRunArgs {
        let args = [
            "test-run",
            "--prompt",
            "p.prompt.md",
            "--mode",
            "task",
            "--task",
            "alpha",
        ];
        parse_args(&args.map(str::to_owned)).unwrap()
    }

    /// A repo with two commits and a prompt whose text names the first commit as asked.
    fn evidence_only_default_commit_repo(
        record: impl Fn(&str, &str) -> String,
    ) -> (TempDir, TestRunArgs, String, String) {
        let dir = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let output = testrun_git_command(dir.path())
                .args([
                    "-c",
                    "user.name=alpha",
                    "-c",
                    "user.email=a@example.invalid",
                ])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "-q", "-m", "first"]);
        let first = git(&["rev-parse", "HEAD"]);
        git(&["commit", "--allow-empty", "-q", "-m", "second"]);
        let second = git(&["rev-parse", "HEAD"]);
        let task = format!("T-{:02}", 1);
        std::fs::write(dir.path().join("p.prompt.md"), record(&task, &first)).unwrap();
        let mut args = entry_commit_args();
        args.task = Some(task);
        (dir, args, first, second)
    }

    #[test]
    fn evidence_only_default_commit_comes_from_the_task_bullet_or_the_status() {
        let (dir, args, first, _) = evidence_only_default_commit_repo(|task, commit| {
            format!("## Tasks\n\n- [x] {task} - done *({commit})*\n")
        });
        assert_eq!(
            testrun_entry_commit(dir.path(), &args, true, &consumer_final_commit),
            Ok(Some(first))
        );
        let (dir, args, first, _) = evidence_only_default_commit_repo(|task, commit| {
            format!("## Tasks\n\n- [ ] {task} - open\n\n## Status\n\nTask Final Commit: {commit}\n")
        });
        assert_eq!(
            testrun_entry_commit(dir.path(), &args, true, &consumer_final_commit),
            Ok(Some(first))
        );
    }

    #[test]
    fn evidence_only_default_commit_missing_is_an_error_and_not_head() {
        let (dir, args, _, _) = evidence_only_default_commit_repo(|task, _| {
            format!("## Tasks\n\n- [ ] {task} - open\n")
        });
        let reason =
            testrun_entry_commit(dir.path(), &args, true, &consumer_final_commit).unwrap_err();
        assert!(reason.contains("Task Final Commit"), "{reason}");
    }

    #[test]
    fn evidence_only_default_commit_yields_to_a_named_head() {
        let (dir, mut args, first, second) = evidence_only_default_commit_repo(|task, commit| {
            format!("## Tasks\n\n- [x] {task} - done *({commit})*\n")
        });
        args.head = Some(second.clone());
        assert_ne!(first, second);
        assert_eq!(
            testrun_entry_commit(dir.path(), &args, true, &consumer_final_commit),
            Ok(Some(second))
        );
    }
}
