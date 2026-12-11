use super::*;

pub(super) fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut prompt = None;
    let mut stop_at = None;
    let mut receipt = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--stop-at" => stop_at = Some(it.next().ok_or("--stop-at requires a task id")?.clone()),
            "--receipt" => {
                let value = it.next().ok_or("--receipt requires a path")?;
                pipeline::support::receipt_path::reject_tracked_receipt_path(
                    value,
                    &std::env::current_dir().map_err(|e| e.to_string())?,
                )?;
                receipt = Some(PathBuf::from(value))
            }
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            s if prompt.is_none() => prompt = Some(PathBuf::from(s)),
            _ => return Err("unexpected extra argument".to_string()),
        }
    }
    let prompt = prompt.ok_or("pipeline-handback-check requires a <prompt> path")?;
    let receipt = match receipt {
        Some(path) => path,
        None => resolve_receipt_path(Some(&prompt), None, "pipeline-handback-check.receipt.md")
            .map_err(|error| format!("receipt scope resolution: {error}"))?,
    };
    Ok(Args {
        prompt,
        stop_at,
        receipt,
    })
}

pub(super) fn canonical_prompt(path: &Path, repo: &Path) -> Result<PathBuf, String> {
    let candidate = if path.extension().and_then(|x| x.to_str()) == Some("md")
        && path
            .file_name()
            .and_then(|x| x.to_str())
            .map_or(false, |x| !x.ends_with(".prompt.md"))
    {
        let prompt = path.with_file_name(format!(
            "{}.prompt.md",
            path.file_stem()
                .and_then(|x| x.to_str())
                .unwrap_or_default()
        ));
        if prompt.exists() {
            prompt
        } else {
            path.to_path_buf()
        }
    } else {
        path.to_path_buf()
    };
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        repo.join(candidate)
    };
    std::fs::canonicalize(&absolute).map_err(|e| format!("prompt not readable: {e}"))
}

pub(super) fn sha256(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("prompt not readable: {e}"))?;
    Ok(pipeline::usage::digest_bytes(&bytes))
}

pub(super) fn git_head(repo: &Path) -> Result<String, String> {
    let out = crate::commands::support::git::run_git_at(repo, &["rev-parse", "HEAD"])
        .map_err(|e| format!("git spawn failed: {e}"))?;
    if !out.status.success() {
        return Err("git HEAD unavailable".to_string());
    }
    Ok(crate::commands::support::git::trim_stdout(&out))
}

pub(crate) fn evaluate_goal_binding<T: GoalBindingEvaluation>(
    prompt_path: &Path,
    prompt: &str,
    repo: &Path,
) -> T {
    // Hash the bytes the caller already validated. The previous second read
    // went to disk unvalidated, so the attested hash could describe bytes that
    // were never the bytes evaluated, and a read failure degraded to an empty
    // string that an empty recorded value then matched.
    let hash = format!("{:x}", Sha256::digest(prompt.as_bytes()));
    let head = git_head(repo).unwrap_or_default();
    let goal_path =
        match resolve_receipt_path(Some(prompt_path), None, "goal-verification.receipt.md") {
            Ok(path) => path,
            Err(_) => return T::from_goal_binding_failure(),
        };
    let goal = std::fs::read_to_string(&goal_path)
        .ok()
        .map(|x| parse_key_values(&x));
    let record = goal.as_ref();
    let recorded_head = record
        .and_then(|record| value(record, &["head", "git_head"]))
        .unwrap_or("");
    let result = GoalBindingResult {
        prompt_path: record
            .and_then(|record| value(record, &["prompt_path"]))
            .is_some_and(|val| path_matches(val, prompt_path, repo)),
        prompt_hash: record
            .and_then(|record| value(record, &["prompt_sha256", "prompt_hash"]))
            .is_some_and(|value| valid_sha256(value) && value.eq_ignore_ascii_case(&hash)),
        head: valid_head(recorded_head)
            && (recorded_head == head || head.starts_with(recorded_head)),
        checked_task_projection: record
            .and_then(|record| value(record, &["checked_tasks", "task_projection"]))
            .is_some_and(|value| value == checked_projection(prompt)),
        cursor: matches!(current_task_value(prompt), CurrentTaskValue::Cleared),
        must_haves: record.is_some_and(complete_must_haves),
        commands: record.is_some_and(|record| !record.commands.is_empty()),
        verdict: record
            .and_then(|record| value(record, &["verdict"]))
            .is_some_and(|value| value == "VERIFIED"),
    };
    T::from_goal_binding(result)
}
