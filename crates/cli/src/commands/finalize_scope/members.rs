use super::*;

pub(super) fn rounds_git(repo: &Path, args: &[&str]) -> Option<String> {
    crate::commands::support::git::keep_successful(crate::commands::support::git::run_git_in(
        repo, args,
    ))
    .map(|output| crate::commands::support::git::trim_stdout(&output))
}

/// The blob id of each file directly under `.dev/plans/` in the tree of `rev`, by path.
pub(super) fn rounds_plan_blobs(
    repo: &Path,
    rev: &str,
) -> Result<BTreeMap<String, String>, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["ls-tree", "-z", "--full-tree", rev, ".dev/plans/"])
        .output()
        .map_err(|error| format!("cannot run git to list the plans of {rev}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git cannot list the plans of {rev}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let mut meta = meta.split(' ');
            let (_mode, kind, blob) = (meta.next()?, meta.next()?, meta.next()?);
            (kind == "blob").then(|| (path.to_owned(), blob.to_owned()))
        })
        .collect())
}

/// The path of `prompt` in the repository, with `/` separators. A path that is not under `repo`
/// stays as it is.
pub(super) fn rounds_repo_relative(repo: &Path, prompt: &Path) -> String {
    let relative = prompt
        .strip_prefix(repo)
        .map(Path::to_path_buf)
        .or_else(|_| {
            let (repo, prompt) = (repo.canonicalize()?, prompt.canonicalize()?);
            prompt
                .strip_prefix(&repo)
                .map(Path::to_path_buf)
                .map_err(|_| std::io::Error::other("not under the repository"))
        });
    relative
        .unwrap_or_else(|_| prompt.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/")
}

/// The plans that finalize together on this branch: the target, and every prompt of the HEAD tree
/// that differs from both the merge base with the landing branch and the landing branch tip. Only
/// blob ids are compared, so no other prompt is parsed. Without a resolvable landing branch the
/// target is the only member, because the gate has no base then and stops before the ledger. A
/// plan listing that git cannot make is an error. `text` is the prompt text of the caller. Without
/// it the prompt file is read, and a file that cannot be read is an error.
pub(super) fn rounds_members(
    repo: &Path,
    prompt: &Path,
    scope: &str,
    text: Option<&str>,
) -> Result<MemberScan, String> {
    let target = RoundsMember {
        prompt: rounds_repo_relative(repo, prompt),
        scope: scope.to_owned(),
    };
    let text = match text {
        Some(text) => text.to_owned(),
        None => std::fs::read_to_string(prompt)
            .map_err(|error| format!("cannot read the prompt {}: {error}", prompt.display()))?,
    };
    let single = |target: RoundsMember| MemberScan {
        members: vec![target],
        refused: Vec::new(),
        landing_tip: None,
    };
    let Ok(landing) = pipeline::support::integration_branch::resolve(repo, &text) else {
        return Ok(single(target));
    };
    let Some(base) = rounds_git(
        repo,
        &[
            "merge-base",
            &format!("refs/heads/{}", landing.branch),
            "HEAD",
        ],
    ) else {
        return Ok(single(target));
    };
    let at_head = rounds_plan_blobs(repo, "HEAD")?;
    let at_base = rounds_plan_blobs(repo, &base)?;
    let at_tip = rounds_plan_blobs(repo, &landing.tip)?;
    let mut members = BTreeMap::from([(scope.to_owned(), target)]);
    let mut refused = Vec::new();
    for (path, blob) in &at_head {
        if !path.ends_with(".prompt.md")
            || at_base.get(path) == Some(blob)
            || at_tip.get(path) == Some(blob)
        {
            continue;
        }
        // A prompt that has no scope key, or the key of another prompt, still counts as a plan of
        // the branch. The checks of two or more members refuse it.
        match crate::commands::run_state::plan_input::resolve_scope(Path::new(path)) {
            Ok(member) => match members.get(&member) {
                Some(known)
                    if known.prompt != *path && !known.prompt.ends_with(&format!("/{path}")) =>
                {
                    refused.push(format!(
                        "the prompts {} and {path} derive the same plan scope key {member}",
                        known.prompt
                    ));
                }
                Some(_) => {}
                None => {
                    members.insert(
                        member.clone(),
                        RoundsMember {
                            prompt: path.clone(),
                            scope: member,
                        },
                    );
                }
            },
            Err(error) => refused.push(format!(
                "the prompt {path} gives no plan scope key: {error}"
            )),
        }
    }
    Ok(MemberScan {
        members: members.into_values().collect(),
        refused,
        landing_tip: Some(landing.tip),
    })
}

/// The plans of a branch, and the prompts that give no usable scope key.
#[derive(Debug)]
pub(super) struct MemberScan {
    pub(super) members: Vec<RoundsMember>,
    /// One message for each prompt that is a plan of the branch and has no scope key of its own.
    pub(super) refused: Vec<String>,
    /// The tip of the landing branch, when it was resolved.
    landing_tip: Option<String>,
}

pub(super) fn multi_plan_invalid(cause: &str, remedy: &str) -> String {
    format!(
        "BLOCKER finalize-multi-plan-invalid: {cause}; human intervention is required: {remedy}"
    )
}

pub(super) const MULTI_PLAN_REMEDY: &str =
    "complete the named plan or remove its changes from this branch, then run the gate again";
pub(super) const MULTI_PLAN_REMEDY_NOTE: &str =
    "fix the note, or merge the landing branch if the plan already landed, then run the gate again";
pub(super) const MULTI_PLAN_REMEDY_PROMPT: &str = "fix the prompt, then run the gate again";
pub(super) const MULTI_PLAN_REMEDY_LANDING: &str = "make every plan declare the same Integration Branch, or move a plan to its own branch, then run the gate again";
pub(super) const MULTI_PLAN_REMEDY_GIT: &str =
    "fix the repository error that git reports, then run the gate again";

/// The text of the prompt of `member` in the HEAD tree.
pub(super) fn member_prompt_text(repo: &Path, member: &RoundsMember) -> Result<String, String> {
    let unreadable = |why: String| {
        multi_plan_invalid(
            &format!(
                "the prompt {} cannot be read from the HEAD tree: {why}",
                member.prompt
            ),
            MULTI_PLAN_REMEDY,
        )
    };
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("HEAD:{}", member.prompt)])
        .output()
        .map_err(|error| unreadable(error.to_string()))?;
    if !output.status.success() {
        return Err(unreadable(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| unreadable("it is not valid text".into()))
}

/// The lines of the `## Tasks` section.
pub(super) fn member_task_lines(text: &str) -> Vec<&str> {
    let mut in_tasks = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        if line.starts_with("## ") {
            in_tasks = line.trim() == "## Tasks";
        } else if in_tasks {
            lines.push(line);
        }
    }
    lines
}

/// The commits that the notes of the checked task lines of `member` record, as full ids in order
/// and without repeats. A note that names no commit, or a commit that HEAD does not contain, is a
/// stop, and so is a prompt without any checked task line that has a note. A checked line without
/// a note adds nothing and does not stop.
pub(crate) fn member_notes(
    repo: &Path,
    member: &RoundsMember,
    text: &str,
) -> Result<Vec<String>, String> {
    let mut commits: Vec<String> = Vec::new();
    for line in member_task_lines(text) {
        for token in pipeline::task_spec::commit_note_hashes(line) {
            let commit = rounds_git(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{token}^{{commit}}"),
                ],
            )
            .ok_or_else(|| {
                multi_plan_invalid(
                    &format!(
                        "the note {token} in the prompt {} names no commit of this repository",
                        member.prompt
                    ),
                    MULTI_PLAN_REMEDY_NOTE,
                )
            })?;
            let contained = rounds_try_ancestor(repo, &commit, "HEAD")
                .map_err(|error| multi_plan_invalid(&error, MULTI_PLAN_REMEDY_GIT))?;
            if !contained {
                return Err(multi_plan_invalid(
                    &format!(
                        "the note {token} in the prompt {} is no ancestor of HEAD",
                        member.prompt
                    ),
                    MULTI_PLAN_REMEDY_NOTE,
                ));
            }
            if !commits.contains(&commit) {
                commits.push(commit);
            }
        }
    }
    if commits.is_empty() {
        return Err(multi_plan_invalid(
            &format!(
                "the prompt {} has no checked task line with a commit note",
                member.prompt
            ),
            MULTI_PLAN_REMEDY,
        ));
    }
    Ok(commits)
}

/// Stops when the notes of two members interleave: a note commit of one member equals or precedes
/// a note commit of the other. Only notes that the landing branch tip cannot reach count, because
/// a landed note belongs to no history of this branch.
pub(crate) fn interleaved_notes(
    repo: &Path,
    tip: &str,
    notes: &[(&RoundsMember, Vec<String>)],
) -> Result<(), String> {
    let git_failed = |error: String| multi_plan_invalid(&error, MULTI_PLAN_REMEDY_GIT);
    let mut open: Vec<Vec<&String>> = Vec::new();
    for (_, commits) in notes {
        let mut kept = Vec::new();
        for commit in commits {
            if !rounds_try_ancestor(repo, commit, tip).map_err(git_failed)? {
                kept.push(commit);
            }
        }
        open.push(kept);
    }
    for first in 0..notes.len() {
        for second in first + 1..notes.len() {
            for a in &open[first] {
                for b in &open[second] {
                    let (older, newer) = if rounds_try_ancestor(repo, a, b).map_err(git_failed)? {
                        ((first, a), (second, b))
                    } else if rounds_try_ancestor(repo, b, a).map_err(git_failed)? {
                        ((second, b), (first, a))
                    } else {
                        continue;
                    };
                    return Err(multi_plan_invalid(
                        &format!(
                            "the notes of the plans {} and {} interleave: the commit {} of {} equals or precedes the commit {} of {}",
                            notes[first].0.scope,
                            notes[second].0.scope,
                            older.1,
                            notes[older.0].0.scope,
                            newer.1,
                            notes[newer.0].0.scope
                        ),
                        "land one of the plans first, then merge the landing branch into this branch",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The full ids of the commits that `git rev-list <args>` lists, or a stop that names the git error.
pub(super) fn rounds_rev_list(repo: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .arg("rev-list")
        .args(args)
        .output()
        .map_err(|error| multi_plan_invalid(&error.to_string(), MULTI_PLAN_REMEDY_GIT))?;
    if !output.status.success() {
        return Err(multi_plan_invalid(
            &format!(
                "git cannot list the commits of the plans: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            MULTI_PLAN_REMEDY_GIT,
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect())
}

/// The commits that the finalize review of the plan `prompt` leaves to the other plans of its
/// branch, as full ids in sorted order. None when the branch has one plan, because its review
/// range is not narrowed then.
///
/// The commits of a member `X` are the non-merge commits that its notes reach and the landing
/// branch tip does not, plus the tail: every non-merge commit of `landing..HEAD` that is in no
/// member's first part joins each member that has an open note, one that the landing tip cannot
/// reach, among the ancestors of that commit. The
/// result is the union of the commits of the other members, minus the commits of the target. The
/// checks of the members, including interleaved notes, are those of [`rounds_ledger_resolve`],
/// and any stop of them is returned unchanged.
pub(crate) fn review_exclusion(
    repo: &Path,
    prompt: &Path,
    text: &str,
) -> Result<Option<Vec<String>>, String> {
    let ledger = rounds_ledger_resolve(repo, prompt, Some(text))?;
    if ledger.members.len() < 2 {
        return Ok(None);
    }
    let scope = crate::commands::run_state::plan_input::resolve_scope(prompt)?;
    let landing = pipeline::support::integration_branch::resolve(repo, text)?;
    let tip_ref = format!("refs/heads/{}", landing.branch);
    let git_failed = |error: String| multi_plan_invalid(&error, MULTI_PLAN_REMEDY_GIT);
    let mut notes: Vec<Vec<String>> = Vec::new();
    let mut owned: Vec<BTreeSet<String>> = Vec::new();
    for member in &ledger.members {
        let member_text = member_prompt_text(repo, member)?;
        let commits = member_notes(repo, member, &member_text)?;
        let mut args = vec!["--no-merges"];
        args.extend(commits.iter().map(String::as_str));
        args.extend(["--not", tip_ref.as_str()]);
        owned.push(rounds_rev_list(repo, &args)?.into_iter().collect());
        notes.push(commits);
    }
    let claimed: BTreeSet<String> = owned.iter().flatten().cloned().collect();
    let tail = rounds_rev_list(repo, &["--no-merges", "HEAD", "--not", tip_ref.as_str()])?;
    // A note that the landing tip reaches is an ancestor of every tail commit, so it claims none
    // of them. Only the open notes count, as in `interleaved_notes`.
    let mut open: Vec<Vec<&String>> = Vec::new();
    for commits in &notes {
        let mut kept = Vec::new();
        for note in commits {
            if !rounds_try_ancestor(repo, note, &landing.tip).map_err(git_failed)? {
                kept.push(note);
            }
        }
        open.push(kept);
    }
    for commit in tail.into_iter().filter(|commit| !claimed.contains(commit)) {
        for (member, commits) in open.iter().enumerate() {
            let mut reached = false;
            for note in commits {
                if rounds_try_ancestor(repo, note, &commit).map_err(git_failed)? {
                    reached = true;
                    break;
                }
            }
            if reached {
                owned[member].insert(commit.clone());
            }
        }
    }
    let target = ledger
        .members
        .iter()
        .position(|member| member.scope == scope)
        .ok_or("the target plan is not a member of its own ledger")?;
    let mut excluded: BTreeSet<String> = BTreeSet::new();
    for (member, commits) in owned.iter().enumerate() {
        if member != target {
            excluded.extend(commits.iter().cloned());
        }
    }
    Ok(Some(
        excluded
            .difference(&owned[target])
            .cloned()
            .collect::<Vec<_>>(),
    ))
}

/// The checks of a branch with two or more plans, before any unit starts. The first problem stops
/// the gate.
pub(super) fn rounds_multi_check(repo: &Path, scan: &MemberScan) -> Result<(), String> {
    if let Some(message) = scan.refused.first() {
        return Err(multi_plan_invalid(message, MULTI_PLAN_REMEDY_PROMPT));
    }
    let mut texts = Vec::new();
    let mut landings = Vec::new();
    for member in &scan.members {
        let text = member_prompt_text(repo, member)?;
        if let Some(task) = member_task_lines(&text)
            .into_iter()
            .filter_map(pipeline::task_spec::parse_plan_task_bullet)
            .find(|task| !task.checked)
        {
            return Err(multi_plan_invalid(
                &format!(
                    "the prompt {} has the unchecked task {}",
                    member.prompt, task.id
                ),
                MULTI_PLAN_REMEDY,
            ));
        }
        let landing = pipeline::support::integration_branch::declared(&text).map_err(|error| {
            multi_plan_invalid(
                &format!(
                    "the prompt {} has no usable landing branch: {error}",
                    member.prompt
                ),
                MULTI_PLAN_REMEDY_PROMPT,
            )
        })?;
        landings.push((member, landing));
        texts.push(text);
    }
    if landings
        .iter()
        .any(|(_, landing)| *landing != landings[0].1)
    {
        let listed: Vec<String> = landings
            .iter()
            .map(|(member, landing)| format!("{} lands on {landing}", member.scope))
            .collect();
        return Err(multi_plan_invalid(
            &format!(
                "the plans have different landing branches: {}",
                listed.join(", ")
            ),
            MULTI_PLAN_REMEDY_LANDING,
        ));
    }
    let mut notes = Vec::new();
    for (member, text) in scan.members.iter().zip(&texts) {
        notes.push((member, member_notes(repo, member, text)?));
    }
    match scan.landing_tip.as_deref() {
        Some(tip) => interleaved_notes(repo, tip, &notes),
        None => Ok(()),
    }
}

/// The scope keys that a shared ledger records, or why the ledger cannot be used.
pub(super) fn rounds_shared_plans(path: &Path) -> Result<Vec<String>, String> {
    rounds_read(path)?;
    let bytes =
        std::fs::read(path).map_err(|error| format!("the ledger cannot be read: {error}"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("the ledger cannot be parsed: {error}"))?;
    let plans: Vec<String> = value["plans"]
        .as_array()
        .ok_or("the ledger holds no plans field")?
        .iter()
        .map(|plan| plan.as_str().map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or("the plans field of the ledger holds an entry that is no text")?;
    let mut sorted = plans.clone();
    sorted.sort();
    let digest = format!("{:x}", Sha256::digest(sorted.join("\n").as_bytes()));
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(digest.as_str()) {
        return Err("the plans field of the ledger does not match the file name".into());
    }
    Ok(plans)
}

/// Stops a gate before any unit when the shared ledgers cannot tell whether the members may take
/// the rounds. Every ledger under `shared` has to be readable. A shared ledger that lists a member
/// has to list exactly the members of this branch. When there are two or more members, none of
/// them may have a ledger of its own plan.
pub(super) fn rounds_shared_check(
    directory: &Path,
    members: &[RoundsMember],
) -> Result<(), String> {
    let shared = directory.join("shared");
    let current: BTreeSet<&str> = members.iter().map(|member| member.scope.as_str()).collect();
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&shared) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json") && path.is_file())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            let cause = format!("the shared ledger directory cannot be read: {error}");
            return Err(rounds_invalid_message(&cause, &shared));
        }
    };
    files.sort();
    for path in files {
        let plans = rounds_shared_plans(&path).map_err(|cause| {
            rounds_invalid_message(&format!("the shared ledger cannot be used: {cause}"), &path)
        })?;
        let listed: BTreeSet<&str> = plans.iter().map(String::as_str).collect();
        if listed != current && listed.intersection(&current).next().is_some() {
            let cause = format!(
                "the shared ledger belongs to the plans [{}], but this branch finalizes [{}]",
                plans.join(", "),
                members
                    .iter()
                    .map(|member| member.scope.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            return Err(rounds_invalid_message(&cause, &path));
        }
    }
    if members.len() > 1 {
        for member in members {
            let own = directory.join(format!("{}.json", member.scope));
            if own.exists() {
                let cause = format!(
                    "the plan {} has a ledger of its own and now finalizes with other plans",
                    member.scope
                );
                return Err(rounds_invalid_message(&cause, &own));
            }
        }
    }
    Ok(())
}
