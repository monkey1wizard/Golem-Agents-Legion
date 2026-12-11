use super::*;

/// Parsed `finalize-check` arguments.
pub(super) struct Args {
    pub(super) target: PathBuf,
    pub(super) receipt: PathBuf,
    pub(super) mode: HygieneMode,
    pub(super) durable_commit: Option<String>,
    pub(super) scope: String,
    /// Gate HEAD for the merge step, `--integration-merge <gate-head>`.
    pub(super) integration_merge: Option<String>,
    /// `--landing-ready`: the read-only check right before the landing merge.
    pub(super) landing_ready: bool,
}

/// Default receipt location: gitignored `.dev/pipeline/<scope>/` (reuses the area
/// established by the closed `fix-pipeline-verify-role-and-receipt` plan). Full and
/// hygiene-only modes use distinct default filenames so neither run overwrites the
/// other's evidence.
pub(super) fn default_receipt_path(target: &Path, mode: HygieneMode) -> Result<PathBuf, String> {
    let filename = match mode {
        HygieneMode::Full => "finalize-check.receipt.md",
        HygieneMode::HygieneOnly => "finalize-check.hygiene.receipt.md",
    };
    resolve_receipt_path(Some(target), None, filename)
        .map_err(|error| format!("receipt scope resolution: {error}"))
}

pub(super) fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut target: Option<PathBuf> = None;
    let mut receipt: Option<PathBuf> = None;
    let mut mode = HygieneMode::Full;
    let mut durable_commit: Option<String> = None;
    let mut scope = "standalone".to_string();
    let mut integration_merge: Option<String> = None;
    let mut landing_ready = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--receipt" => {
                let v = it.next().ok_or("--receipt requires a path")?;
                pipeline::support::receipt_path::reject_tracked_receipt_path(
                    v,
                    &std::env::current_dir().map_err(|e| e.to_string())?,
                )?;
                receipt = Some(PathBuf::from(v));
            }
            "--hygiene-only" => {
                mode = HygieneMode::HygieneOnly;
            }
            "--durable-commit" => {
                let v = it.next().ok_or("--durable-commit requires a hash")?;
                durable_commit = Some(v.clone());
            }
            "--scope" => {
                scope = it
                    .next()
                    .ok_or("--scope requires standalone or coordinator:<plan-scope>")?
                    .clone();
            }
            "--integration-merge" => {
                let v = it
                    .next()
                    .filter(|v| !v.starts_with("--"))
                    .ok_or("--integration-merge requires the gate HEAD commit")?;
                integration_merge = Some(v.clone());
            }
            "--landing-ready" => {
                landing_ready = true;
            }
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            s => {
                if target.is_none() {
                    target = Some(PathBuf::from(s));
                } else {
                    return Err(format!("unexpected extra argument '{s}'"));
                }
            }
        }
    }
    let target = target.ok_or("finalize-check requires a <plan-or-prompt> path")?;
    if integration_merge.is_some() && mode == HygieneMode::HygieneOnly {
        return Err("--integration-merge and --hygiene-only are mutually exclusive".into());
    }
    if landing_ready && (integration_merge.is_some() || mode == HygieneMode::HygieneOnly) {
        return Err(
            "--landing-ready, --integration-merge and --hygiene-only are mutually exclusive".into(),
        );
    }
    let merge_receipt = integration_merge.is_some() || landing_ready;
    let receipt = match (receipt, merge_receipt) {
        (Some(path), _) => path,
        (None, true) => resolve_receipt_path(
            Some(&target),
            None,
            "finalize-check.integration-merge.receipt.md",
        )
        .map_err(|error| format!("receipt scope resolution: {error}"))?,
        (None, false) => default_receipt_path(&target, mode)?,
    };
    Ok(Args {
        target,
        receipt,
        mode,
        durable_commit,
        scope,
        integration_merge,
        landing_ready,
    })
}

/// Execute one command **verbatim** (whitespace-split argv, no shell interpolation).
/// A nonzero exit, a spawn failure or a passed deadline → not passed. A command that
/// passes its deadline is killed with its whole process tree.
pub(super) fn capture_command_run(command: &str, deadline: Option<Duration>) -> CommandRun {
    let started = std::time::Instant::now();
    let parts: Vec<&str> = command.split_whitespace().collect();
    let mut run = CommandRun {
        command: command.to_string(),
        passed: false,
        status: Err("empty command".to_string()),
        stdout: Vec::new(),
        stderr: Vec::new(),
        elapsed_ms: 0,
        deadline,
        timed_out: false,
    };
    if let Some((program, rest)) = parts.split_first() {
        let args: Vec<String> = rest.iter().map(|part| (*part).to_string()).collect();
        let output = ebuild_run_contained(
            Path::new(program),
            &args,
            Path::new("."),
            &[],
            deadline.unwrap_or(Duration::MAX),
        );
        run.passed = output.code == Some(0);
        run.status = match output.spawn_error {
            Some(error) => Err(error),
            None => Ok(output
                .code
                .map_or_else(|| "unknown".to_string(), |code| code.to_string())),
        };
        run.stdout = output.stdout;
        run.stderr = output.stderr;
        run.timed_out = output.timed_out;
    }
    run.elapsed_ms = started.elapsed().as_millis() as u64;
    run
}

/// Execute one command verbatim and return (passed, summary).
pub(crate) fn run_command_verbatim(command: &str) -> (bool, String) {
    let run = capture_command_run(command, command_deadline(command));
    (run.passed, command_run_summary(&run))
}

/// check(a): read `<repo_root>/.dev/project.md` authoritative commands, run each
/// verbatim, plus a naming-gate scan. Missing declaration → a single `NotRun`
/// outcome (never a silent pass).
#[cfg(test)]
pub(super) fn check_authoritative(repo_root: &Path) -> Vec<CheckOutcome> {
    let project_md = repo_root.join(".dev").join("project.md");
    let commands = std::fs::read_to_string(&project_md)
        .ok()
        .and_then(|md| locate_authoritative_commands(&md));

    check_selected_commands(repo_root, commands)
}

/// Selection failed. Run only the non-test authoritative commands and block
/// the test row. Finalize never falls back to the declared whole-suite command.
pub(super) fn check_unselected(repo_root: &Path, receipt: &Path, error: &str) -> Vec<CheckOutcome> {
    use crate::commands::support::test_command::is_test_command;
    let commands = std::fs::read_to_string(repo_root.join(".dev").join("project.md"))
        .ok()
        .and_then(|md| locate_authoritative_commands(&md));
    let Some(commands) = commands else {
        return check_selected_commands(repo_root, None);
    };
    if !commands.iter().any(|c| is_test_command(c)) {
        return check_selected_commands(repo_root, Some(commands));
    }
    let mut outcomes = vec![test_selection_blocker(error, receipt)];
    let others: Vec<_> = commands
        .into_iter()
        .filter(|c| !is_test_command(c))
        .collect();
    if others.is_empty() {
        outcomes.push(check_naming_gate(repo_root));
    } else {
        outcomes.append(&mut check_selected_commands(repo_root, Some(others)));
    }
    outcomes
}

pub(super) fn git_value(repo: &Path, args: &[&str]) -> Option<String> {
    crate::commands::support::git::keep_successful(crate::commands::support::git::run_git_in(
        repo, args,
    ))
    .map(|output| crate::commands::support::git::trim_stdout(&output))
}

/// The finalize merge step. Finalize merged the declared integration branch
/// into the feature branch with plain `git merge` after the full gate passed
/// at `gate_head`. When nothing new arrived, HEAD still equals `gate_head` and
/// the gate results stand. Otherwise only the checks the merge-induced diff
/// `gate_head..HEAD` affects run, without fail-fast, and the integration side
/// of the two-sided history check runs here on the incoming commits. The tests
/// join the round ledger of the gate, which can replay them or stop the step. `tested` receives
/// the landing branch tip and the HEAD that the step tested, on the two paths that pass the merge
/// checks.
pub(super) fn check_integration_merge(
    repo: &Path,
    prompt: &Path,
    text: &str,
    gate_head: &str,
    receipt: &Path,
    tested: &mut Option<(String, String)>,
) -> Vec<CheckOutcome> {
    use crate::commands::finalize_scope::{merge_tests, run_planned_tests};
    use crate::commands::support::test_command::is_test_command;
    let row = |state, summary: String| CheckOutcome {
        name: "integration-merge".into(),
        command: None,
        state,
        summary,
    };
    let target = match pipeline::support::integration_branch::resolve(repo, text) {
        Ok(target) => target,
        Err(error) => return vec![row(CheckState::Fail, error)],
    };
    let (branch, tip) = (target.branch, target.tip);
    let commit = |revision: &str| {
        (!revision.starts_with('-'))
            .then(|| {
                git_value(
                    repo,
                    &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
                )
            })
            .flatten()
    };
    let (Some(gate), Some(head)) = (commit(gate_head), commit("HEAD")) else {
        return vec![row(
            CheckState::Fail,
            format!("gate HEAD {gate_head:?} or HEAD is not a commit"),
        )];
    };
    let ancestor = |older: &str, newer: &str| {
        git_value(repo, &["merge-base", "--is-ancestor", older, newer]).is_some()
    };
    if !ancestor(&tip, &head) {
        return vec![row(
            CheckState::Fail,
            format!("integration branch {branch} at {tip} is not merged into HEAD {head}; run `git merge {branch}` and rerun this step"),
        )];
    }
    if head == gate {
        *tested = Some((tip.clone(), head.clone()));
        return vec![row(
            CheckState::Pass,
            format!("nothing new arrived from {branch} at {tip}; the gate results at {gate} stand"),
        )];
    }
    if !ancestor(&gate, &head) {
        return vec![row(
            CheckState::Fail,
            format!(
                "HEAD {head} does not contain the gate HEAD {gate}; rerun the full finalize gate"
            ),
        )];
    }
    let foreign = git_value(
        repo,
        &[
            "rev-list",
            "--no-merges",
            &format!("{gate}..{head}"),
            "--not",
            &format!("refs/heads/{branch}"),
        ],
    );
    if foreign.as_deref() != Some("") {
        return vec![row(
            CheckState::Fail,
            format!("commits after the gate HEAD {gate} did not come from {branch}: {}; rerun the full finalize gate", foreign.unwrap_or_else(|| "unknown".into()).replace('\n', ", ")),
        )];
    }
    *tested = Some((tip.clone(), head.clone()));
    let mut checks = vec![row(
        CheckState::Pass,
        format!("merged {branch} at {tip} into the gate HEAD {gate}; HEAD {head}"),
    )];
    let incoming_base = git_value(repo, &["merge-base", &gate, &tip]).unwrap_or_default();
    let commands = match crate::commands::documentation_verification::integration_history_commands(
        repo,
        prompt,
        text,
        &branch,
        &incoming_base,
        &tip,
    ) {
        Ok(commands) => {
            checks.push(CheckOutcome {
                name: "integration-history".into(),
                command: None,
                state: CheckState::Pass,
                summary: format!("incoming {incoming_base}..{tip} is documentation-only; documentation commands rerun"),
            });
            commands
        }
        Err(reason) => {
            checks.push(CheckOutcome {
                name: "integration-history".into(),
                command: None,
                state: CheckState::Pass,
                summary: format!("{reason}; the merge-affected program checks run"),
            });
            std::fs::read_to_string(repo.join(".dev").join("project.md"))
                .ok()
                .and_then(|md| locate_authoritative_commands(&md))
                .unwrap_or_default()
                .into_iter()
                .filter(|command| !is_test_command(command))
                .collect()
        }
    };
    let planned = match merge_tests(repo, prompt, text, &incoming_base, &gate, &head) {
        Ok(planned) => {
            let mut summary = format!(
                "merge diff {gate}..{head} selects packages [{}]",
                planned.summary.packages.join(", ")
            );
            if !planned.summary.skipped_paths.is_empty() {
                let skipped: Vec<&str> = planned
                    .summary
                    .skipped_paths
                    .iter()
                    .map(String::as_str)
                    .collect();
                summary.push_str(&format!(
                    "; unclassified paths skipped [{}]",
                    skipped.join(", ").replace('|', "/")
                ));
            }
            if let Some(trigger) = &planned.trigger {
                summary.push_str(&format!("; whole suite triggered by {trigger}"));
            }
            // A replay and a stop select no unit, so only the reason of the round is stated.
            if planned.launches_nothing() {
                summary = format!("merge diff {gate}..{head}");
            }
            summary.push_str(&format!("; {}", planned.test_reason));
            checks.push(CheckOutcome {
                name: "integration-merge-tests".into(),
                command: None,
                state: CheckState::Pass,
                summary,
            });
            Some(planned)
        }
        Err(error) => {
            checks.push(test_selection_blocker(&error, receipt));
            None
        }
    };
    // A replayed round and a stopped run give their own test rows.
    let tests_selected = planned.as_ref().is_some_and(|planned| {
        planned.launches_nothing()
            || !planned.selection.units.is_empty()
            || !planned.selection.issues.is_empty()
    });
    if !commands.is_empty() {
        checks.append(&mut check_selected_commands(repo, Some(commands)));
    } else if !tests_selected {
        checks.push(CheckOutcome {
            name: "authoritative-command".into(),
            command: None,
            state: CheckState::Pass,
            summary: format!("no command is affected by the merge diff {gate}..{head}"),
        });
    }
    if let Some(planned) = planned {
        checks.extend(run_planned_tests(repo, prompt, planned));
    }
    checks
}

/// Run the merge step and write its receipt.
pub(super) fn integration_merge_command(
    repo_root: &Path,
    parsed: &Args,
    gate_head: &str,
    target_text: &str,
    target_bytes: &[u8],
) -> ExitCode {
    let mut tested = None;
    let mut checks = check_integration_merge(
        repo_root,
        &parsed.target,
        target_text,
        gate_head,
        &parsed.receipt,
        &mut tested,
    );
    checks.push(check_working_tree_clean(repo_root));
    let receipt = Receipt { checks };
    let mode = "integration-merge";
    // The two lines that `--landing-ready` compares with the branches right before the landing.
    let tested_lines = tested
        .map(|(tip, head)| format!("landing_tip: {tip}\nmerged_head: {head}\n"))
        .unwrap_or_default();
    let rendered = render_finalize_receipt(&receipt, HygieneMode::Full).replacen(
        "mode: full\n",
        &format!("mode: {mode}\n{tested_lines}"),
        1,
    );
    let body = match crate::commands::report_capture::receipt_envelope_for_finalize(
        Some(&parsed.scope),
        Some(&parsed.target),
    )
    .and_then(|envelope| {
        let rendered = format!(
            "{rendered}{}",
            render_repair_dispositions_for_target(
                &receipt.checks,
                "finalize",
                mode,
                &parsed.target,
                target_bytes,
                None
            )
        );
        bind_receipt_for_finalize(rendered, &envelope).map_err(|error| error.to_string())
    }) {
        Ok(body) => body,
        Err(error) => {
            eprintln!("gal finalize-check: cannot bind the merge-step receipt: {error}");
            return ExitCode::Error;
        }
    };
    let write = crate::commands::report_capture::write_gate_receipt(
        "finalize",
        mode,
        &parsed.receipt,
        &body,
        crate::commands::run_state::plan_input::resolve_scope(&parsed.target)
            .ok()
            .as_deref(),
        || {
            if let Some(parent) = parsed.receipt.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&parsed.receipt, &body)
        },
    );
    if let Err(error) = write {
        eprintln!(
            "gal finalize-check: cannot write receipt {}: {error}",
            parsed.receipt.display()
        );
        return ExitCode::Error;
    }
    println!(
        "gal finalize-check: {} ({} check(s)) → {}",
        if receipt.passed() { "pass" } else { "fail" },
        receipt.checks.len(),
        parsed.receipt.display()
    );
    receipt.exit_code()
}

/// The pair that a passing merge-step receipt recorded: the landing branch tip and the HEAD that
/// the step tested. A receipt that cannot give it is refused with the reason. The read and the
/// envelope check are captured like every other receipt verification.
pub(super) fn landing_pair(parsed: &Args) -> Result<(String, String), String> {
    let plan_scope = crate::commands::run_state::plan_input::resolve_scope(&parsed.target).ok();
    let mut observation = crate::commands::report_capture::ReceiptObservation::start(
        "finalize-landing-ready",
        &parsed.receipt,
        serde_json::json!({"binding_scope":parsed.scope}),
        plan_scope.as_deref(),
    );
    let result = landing_pair_read(parsed, &mut observation);
    observation.finish(&result.as_ref().map(|_| ()).map_err(Clone::clone));
    result
}

pub(super) fn landing_pair_read(
    parsed: &Args,
    observation: &mut crate::commands::report_capture::ReceiptObservation,
) -> Result<(String, String), String> {
    let text = std::fs::read_to_string(&parsed.receipt).map_err(|error| {
        format!(
            "the receipt {} cannot be read: {error}",
            parsed.receipt.display()
        )
    })?;
    observation.receipt(&text);
    let expected = crate::commands::report_capture::receipt_envelope_for_finalize(
        Some(&parsed.scope),
        Some(&parsed.target),
    )?;
    observation.verify_for_finalize(&text, &expected)?;
    // The header line is the first one that starts with `overall:`. A later line of the same shape
    // can sit inside a summary and must not count.
    let overall = text.lines().find(|line| line.starts_with("overall:"));
    if overall != Some("overall: pass") {
        return Err("the receipt does not pass".into());
    }
    if !text.lines().any(|line| line == "mode: integration-merge") {
        return Err("the receipt is not a merge-step receipt".into());
    }
    let field = |key: &str| {
        let values: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{key}: ")))
            .collect();
        match values.as_slice() {
            [value] if !value.is_empty() => Ok((*value).to_owned()),
            _ => Err(format!("the receipt has no single {key} line")),
        }
    };
    Ok((field("landing_tip")?, field("merged_head")?))
}

/// `finalize-check <prompt> --landing-ready`: the read-only check right before the landing merge.
/// It passes when the landing branch tip and HEAD are the pair that the merge step tested. A moved
/// pair is a `finalize-landing-stale` stop that names the next step. It writes no receipt and no
/// ledger and starts no unit.
pub(super) fn landing_ready_command(
    repo_root: &Path,
    parsed: &Args,
    target_text: &str,
) -> ExitCode {
    let stale = |message: String| {
        eprintln!("gal finalize-check: BLOCKER finalize-landing-stale: {message}");
        ExitCode::Error
    };
    let target = match pipeline::support::integration_branch::resolve(repo_root, target_text) {
        Ok(target) => target,
        Err(error) => return stale(format!("the landing branch cannot be resolved: {error}")),
    };
    let (recorded_tip, merged_head) = match landing_pair(parsed) {
        Ok(pair) => pair,
        Err(reason) => {
            return stale(format!(
                "no usable merged_head: {reason}; if the gate HEAD passed the full gate, rerun the merge step with it as the gate HEAD, otherwise rerun the full gate"
            ))
        }
    };
    let Some(head) = git_value(repo_root, &["rev-parse", "--verify", "HEAD^{commit}"]) else {
        return stale("HEAD cannot be resolved to a commit".into());
    };
    if target.tip == recorded_tip && head == merged_head {
        println!(
            "gal finalize-check: landing-ready: landing branch {} at {}, merged head {}",
            target.branch, target.tip, merged_head
        );
        return ExitCode::Success;
    }
    let pairs = format!(
        "landing tip recorded {recorded_tip}, current {}; merged head recorded {merged_head}, current {head}",
        target.tip
    );
    let contained = git_value(
        repo_root,
        &["merge-base", "--is-ancestor", &merged_head, &head],
    )
    .is_some();
    let foreign = contained
        .then(|| {
            git_value(
                repo_root,
                &[
                    "rev-list",
                    "--no-merges",
                    &format!("{merged_head}..{head}"),
                    "--not",
                    &format!("refs/heads/{}", target.branch),
                ],
            )
        })
        .flatten();
    if foreign.as_deref() == Some("") {
        return stale(format!(
            "{pairs}; the feature branch only gained commits of {} since the merge step. Run `git merge {}` and then the merge step with the gate HEAD {merged_head}",
            target.branch, target.branch
        ));
    }
    stale(format!(
        "{pairs}; the feature branch has work that the merge step did not test, or no longer contains the tested merged head. Rerun the full finalize gate from Sequence 1"
    ))
}

pub(super) fn test_selection_blocker(error: &str, receipt: &Path) -> CheckOutcome {
    CheckOutcome {
        name: "authoritative-command".to_string(),
        command: None,
        state: CheckState::NotRun,
        summary: format!(
            "BLOCKER finalize-test-selection-unavailable: {error}; record={}; next=repair the selection input and run gal finalize-check once more. The whole suite runs only when the owner sets {}=1",
            receipt.display(),
            ::test_engine::full_suite::FULL_SUITE_ENV
        ),
    }
}

pub(super) fn check_selected_commands(
    repo_root: &Path,
    commands: Option<Vec<String>>,
) -> Vec<CheckOutcome> {
    check_selected_commands_recording(repo_root, commands, &mut Vec::new())
}

/// [`check_selected_commands`] that also keeps the full output of every command in `runs`.
pub(super) fn check_selected_commands_recording(
    repo_root: &Path,
    commands: Option<Vec<String>>,
    runs: &mut Vec<CommandRun>,
) -> Vec<CheckOutcome> {
    let mut outcomes = Vec::new();
    match commands {
        None => outcomes.push(CheckOutcome {
            name: "authoritative-command".to_string(),
            command: None,
            state: CheckState::NotRun,
            summary: "no <!-- gal:authoritative-check --> json fence in .dev/project.md"
                .to_string(),
        }),
        Some(cmds) if cmds.is_empty() => outcomes.push(CheckOutcome {
            name: "authoritative-command".to_string(),
            command: None,
            state: CheckState::NotRun,
            summary: "authoritative-check fence has an empty command array".to_string(),
        }),
        Some(cmds) => {
            for cmd in cmds {
                let run = capture_command_run(&cmd, command_deadline(&cmd));
                outcomes.push(CheckOutcome {
                    name: "authoritative-command".to_string(),
                    command: Some(cmd),
                    state: if run.passed {
                        CheckState::Pass
                    } else {
                        CheckState::Fail
                    },
                    summary: command_run_summary(&run),
                });
                runs.push(run);
            }
        }
    }

    // naming-gate scan via the library (no self-spawn).
    outcomes.push(check_naming_gate(repo_root));
    outcomes
}
