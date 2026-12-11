use super::*;

/// The claims rows of one dispatched finalize review and those that the reviewer must compare.
pub(crate) struct ReviewClaims {
    rows: Vec<ClaimRow>,
    pub(super) needing: Vec<String>,
    /// The managed review block that carried verdicts come from.
    prior: Option<String>,
    head: String,
    pub(super) ledger: PathBuf,
    /// The members of a shared ledger, which it records when a write creates it.
    pub(super) plans: Option<Vec<String>>,
    /// The plan scope key of the prompt, which owns its review in a shared ledger.
    scope: String,
    repo_root: PathBuf,
    prompt: PathBuf,
    prompt_text: String,
    /// The gate answer for `head`, read once so that the check before the prompt is written and
    /// the ledger record after it cannot disagree.
    gate_answer: std::cell::OnceCell<Result<bool, String>>,
}

/// The claims review of `head`, or none when that commit has no claims table for `prompt`.
///
/// A row is compared again when the changes since the HEAD of the last recorded review select it,
/// or when its earlier verdict is not `PASS`. Without such a HEAD, and after an in-process
/// review, every row is compared.
pub(crate) fn review_claims_load(
    repo_root: &Path,
    prompt: &Path,
    prompt_text: &str,
    head: &str,
) -> Result<Option<ReviewClaims>, String> {
    use crate::commands::test_engine_selection::{selection_claims_file, selection_claims_path};
    let path = selection_claims_path(prompt);
    let Some(table) = selection_claims_file(repo_root, head, &path)? else {
        return Ok(None);
    };
    let rows = parse_claims(&table)
        .map_err(|errors| format!("claims table {path} is invalid: {}", errors.join("; ")))?;
    let resolved = crate::commands::finalize_scope::rounds_ledger_resolve(
        repo_root,
        prompt,
        Some(prompt_text),
    )?;
    let plans = resolved.plans();
    let ledger = resolved.path;
    let scope = crate::commands::run_state::plan_input::resolve_scope(prompt)?;
    // A shared ledger holds one review for each member, and only the own one counts.
    let reviewed = crate::commands::finalize_scope::rounds_values_at(&ledger)?
        .iter()
        .rev()
        .find_map(|round| match &plans {
            Some(_) => round.get("reviews").and_then(|reviews| reviews.get(&scope)),
            None => round.get("review"),
        })
        .and_then(|review| review["head"].as_str().map(str::to_owned));
    let block = finalize_review_block(prompt_text);
    let prior = (!block.is_empty()).then(|| block.join("\n"));
    let changed = reviewed
        .as_deref()
        .and_then(|base| review_claims_changed_paths(repo_root, base, head));
    let needing = match &changed {
        Some(changed) => {
            let proof_files = review_claims_proof_files(repo_root, head, &rows);
            let mut selected =
                l3_rows_needing_review(&rows, changed, prior.as_deref(), &proof_files);
            let tracked = review_claims_tracked_paths(repo_root, head);
            selected.extend(l3_rows_without_code_path(&rows, &tracked));
            let carried = merge_l3_verdicts(&rows, prior.as_deref(), &[]);
            let lines: Vec<&str> = carried.lines().collect();
            let carried = review_claims_table(&lines).map_or_else(Vec::new, |(rows, _)| rows);
            rows.iter()
                .map(|row| row.id.clone())
                .filter(|id| {
                    selected.contains(id)
                        || !carried
                            .iter()
                            .any(|(known, verdict)| known == id && verdict == "PASS")
                })
                .collect()
        }
        None => rows.iter().map(|row| row.id.clone()).collect(),
    };
    Ok(Some(ReviewClaims {
        rows,
        needing,
        prior,
        head: head.to_owned(),
        ledger,
        plans,
        scope,
        repo_root: repo_root.to_path_buf(),
        prompt: prompt.to_path_buf(),
        prompt_text: prompt_text.to_owned(),
        gate_answer: std::cell::OnceCell::new(),
    }))
}

/// The paths that differ between `base` and `head`, or none when git cannot compare them.
pub(super) fn review_claims_changed_paths(
    repo_root: &Path,
    base: &str,
    head: &str,
) -> Option<BTreeSet<String>> {
    if base.starts_with('-') || head.starts_with('-') {
        return None;
    }
    let output = std::process::Command::new("git")
        .current_dir(repo_root)
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            base,
            head,
            "--",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// The files of the commit `head`, or none when git cannot list them, so every row is compared.
pub(super) fn review_claims_tracked_paths(repo_root: &Path, head: &str) -> BTreeSet<String> {
    if head.starts_with('-') {
        return BTreeSet::new();
    }
    std::process::Command::new("git")
        .current_dir(repo_root)
        .args(["ls-tree", "-r", "-z", "--full-tree", "--name-only", head])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The files that define the test that each claims row cites, by row ID. A row whose package or
/// test cannot be found has no entry, so the review compares it again.
pub(super) fn review_claims_proof_files(
    repo_root: &Path,
    head: &str,
    rows: &[ClaimRow],
) -> BTreeMap<String, BTreeSet<String>> {
    let mut files = BTreeMap::new();
    if !rows
        .iter()
        .any(|row| matches!(row.proof, ClaimProof::Test { .. }))
    {
        return files;
    }
    let metadata = std::process::Command::new("cargo")
        .current_dir(repo_root)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice::<serde_json::Value>(&output.stdout).ok());
    let Some(packages) = metadata
        .as_ref()
        .and_then(|value| value["packages"].as_array())
    else {
        return files;
    };
    for row in rows {
        let ClaimProof::Test { package, case } = &row.proof else {
            continue;
        };
        let name = case.rsplit("::").next().unwrap_or_default();
        if name.is_empty() || !name.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
            continue;
        }
        let found: BTreeSet<String> = packages
            .iter()
            .filter(|entry| entry["name"].as_str() == Some(package.as_str()))
            .filter_map(|entry| Path::new(entry["manifest_path"].as_str()?).parent())
            .flat_map(|directory| review_claims_test_files(directory, head, name))
            .collect();
        if !found.is_empty() {
            files.insert(row.id.clone(), found);
        }
    }
    files
}

/// The repository paths under `directory` that define the test `name` at `head`.
pub(super) fn review_claims_test_files(directory: &Path, head: &str, name: &str) -> Vec<String> {
    if head.starts_with('-') {
        return Vec::new();
    }
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .current_dir(directory)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let pattern = format!("fn[[:space:]]+{name}[[:space:]]*[(<]");
    let search = ["grep", "--full-name", "-l", "-z", "-E", "-e"];
    let mut args = search.to_vec();
    args.extend([pattern.as_str(), head, "--", "*.rs"]);
    git(&args)
        .unwrap_or_default()
        .split('\0')
        .filter_map(|entry| entry.split_once(':').map(|(_, path)| path))
        .filter(|path| {
            git(&["show", &format!("{head}:{path}")])
                .is_some_and(|content| review_claims_defines_test(&content, name))
        })
        .map(str::to_owned)
        .collect()
}

impl ReviewClaims {
    /// True when the finalize gate records no round for the reviewed HEAD, because it runs no
    /// test command or its selection is empty.
    fn review_claims_gate_opens_no_round(&self) -> Result<bool, String> {
        self.gate_answer
            .get_or_init(|| self.review_claims_gate_select())
            .clone()
    }

    fn review_claims_gate_select(&self) -> Result<bool, String> {
        let (selection, planned) =
            crate::commands::documentation_verification::select_finalize_planned(
                &self.repo_root,
                &self.prompt,
                &self.prompt_text,
                None,
            )?;
        if selection.head.as_deref() != Some(self.head.as_str()) {
            return Err(format!("HEAD moved from the reviewed HEAD {}", self.head));
        }
        if let Some(blocker) = selection.test_blocker {
            return Err(blocker);
        }
        Ok(planned.is_none_or(|planned| planned.opens_no_round()))
    }

    /// The review contract part for a dispatched reviewer. It lists only the rows to compare.
    pub(crate) fn review_claims_instruction(&self) -> String {
        let listed: Vec<ClaimRow> = self
            .rows
            .iter()
            .filter(|row| self.needing.contains(&row.id))
            .cloned()
            .collect();
        let carried = self.rows.len() - listed.len();
        if listed.is_empty() {
            return format!(
                "\n**Claims rows (L3).** No claims row needs comparison. The gal binary carries the verdicts of all {carried} claims row(s), so return no claims table.\n"
            );
        }
        format!(
            "\n**Claims rows (L3).** Compare each row below with the code at the reviewed HEAD. A rationale row that describes executable behavior is FAIL. After the requirements table, leave a blank line and return exactly one table `| ID | Verdict | Commit |` with one row for each listed ID. Verdict is PASS or FAIL. Commit is {}. The gal binary carries the verdicts of the other {carried} claims row(s), so list no other ID.\n\n{}",
            self.head,
            merge_l3_verdicts(&listed, None, &[])
        )
    }

    /// Checks the verdict table of a reviewer receipt and returns the receipt with the full
    /// claims table in its place. An error is a format error of the review.
    pub(crate) fn review_claims_payload(&self, receipt: &str) -> Result<String, String> {
        let lines: Vec<&str> = receipt.lines().collect();
        if review_claims_table(&lines).is_some() {
            return Err("the review writes the full claims table, which only gal writes".into());
        }
        let headers: Vec<usize> = (0..lines.len())
            .filter(|&index| split_md_row(lines[index]) == REVIEW_VERDICT_COLUMNS)
            .collect();
        if headers.len() > 1 {
            return Err("the review holds more than one claims verdict table".into());
        }
        let mut fresh: Vec<(String, String, String)> = Vec::new();
        let mut covered = None;
        if let Some(&start) = headers.first() {
            let mut end = start + 1;
            while let Some(line) = lines.get(end).map(|line| line.trim()) {
                if !line.starts_with('|') {
                    break;
                }
                end += 1;
                if is_separator_md_row(line) {
                    continue;
                }
                let Ok([id, verdict, commit]) = <[String; 3]>::try_from(split_md_row(line)) else {
                    return Err(format!(
                        "claims verdict row does not have three cells: {line}"
                    ));
                };
                if !self.needing.contains(&id) {
                    return Err(format!(
                        "{id}: the review was not asked for this claims row"
                    ));
                }
                if fresh.iter().any(|(known, _, _)| *known == id) {
                    return Err(format!("{id}: the review gives two claims verdicts"));
                }
                if !matches!(verdict.as_str(), "PASS" | "FAIL") {
                    return Err(format!(
                        "{id}: claims verdict {verdict:?} is not PASS or FAIL"
                    ));
                }
                if commit != self.head {
                    return Err(format!(
                        "{id}: claims Commit {commit:?} is not the reviewed HEAD {}",
                        self.head
                    ));
                }
                fresh.push((id, verdict, commit));
            }
            covered = Some(start..end);
        }
        let missing: Vec<&str> = self
            .needing
            .iter()
            .filter(|id| !fresh.iter().any(|(known, _, _)| known == *id))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "the review gives no claims verdict for {}",
                missing.join(", ")
            ));
        }
        crate::commands::finalize_scope::rounds_review_room(&self.ledger, &self.head, || {
            self.review_claims_gate_opens_no_round()
        })?;
        let table = merge_l3_verdicts(&self.rows, self.prior.as_deref(), &fresh);
        // Without a verdict table the full table follows the requirements table.
        let covered = covered.unwrap_or_else(|| {
            let is_row = |line: &&str| line.trim_start().starts_with('|');
            let first = lines.iter().position(is_row).unwrap_or(lines.len());
            let end = lines[first..]
                .iter()
                .position(|line| !is_row(line))
                .map_or(lines.len(), |length| first + length);
            end..end
        });
        let mut payload: Vec<&str> = lines[..covered.start].to_vec();
        if payload.last().is_some_and(|line| !line.trim().is_empty()) {
            payload.push("");
        }
        payload.extend(table.lines());
        if lines
            .get(covered.end)
            .is_some_and(|line| !line.trim().is_empty())
        {
            payload.push("");
        }
        payload.extend(&lines[covered.end..]);
        Ok(format!("{}\n", payload.join("\n")))
    }

    /// Records the placed review in the round ledger. `rendered` is the prompt that holds it.
    pub(crate) fn review_claims_record(&self, rendered: &str) -> Result<(), String> {
        let block = finalize_review_block(rendered);
        let unresolved: Vec<String> = review_claims_table(&block)
            .ok_or("the placed review holds no claims table")?
            .0
            .into_iter()
            .filter(|(_, verdict)| verdict != "PASS")
            .map(|(id, _)| id)
            .collect();
        let verdict = if review_approves_landing(rendered) {
            "PASS"
        } else {
            "REVISE"
        };
        crate::commands::finalize_scope::record_round_review(
            &self.ledger,
            self.plans.as_deref(),
            &self.scope,
            &self.head,
            verdict,
            &unresolved,
            || self.review_claims_gate_opens_no_round(),
        )
    }
}

/// For a plan with a claims table, the placed review holds every claims row with a verdict.
pub(super) fn review_claims_complete(
    repo_root: &Path,
    prompt: &Path,
    text: &str,
) -> Result<(), String> {
    let path = crate::commands::test_engine_selection::selection_claims_path(prompt);
    let table = match std::fs::read_to_string(repo_root.join(&path)) {
        Ok(table) => table,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("claims table {path} cannot be read: {error}")),
    };
    let rows = parse_claims(&table)
        .map_err(|errors| format!("claims table {path} is invalid: {}", errors.join("; ")))?;
    let block = finalize_review_block(text);
    let judged = review_claims_table(&block).map_or_else(Vec::new, |(rows, _)| rows);
    let missing: Vec<&str> = rows
        .iter()
        .filter(|row| {
            !judged
                .iter()
                .any(|(id, verdict)| *id == row.id && matches!(verdict.as_str(), "PASS" | "FAIL"))
        })
        .map(|row| row.id.as_str())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the claims table of the review has no verdict for {}",
            missing.join(", ")
        ))
    }
}

/// Record the dispatcher writes beside its review receipt.
pub(super) const REVIEW_APPROVAL_RECORD: &str = "review-approval.json";

pub(super) fn review_dispatch_path(
    repo_root: &Path,
    prompt: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    Ok(
        repo_root.join(pipeline::support::receipt_path::resolve_receipt_path(
            Some(prompt),
            Some("finalize-review"),
            name,
        )?),
    )
}

/// Records the landing decision of one dispatched review, bound to the selection it
/// reviewed. `rendered` is the prompt text that holds the placed review block.
pub(crate) fn publish_review_approval(
    repo_root: &Path,
    prompt: &Path,
    selection_binding: &str,
    review: &[u8],
    rendered: &str,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let path = review_dispatch_path(repo_root, prompt, REVIEW_APPROVAL_RECORD)?;
    let approves = review_approves_landing(rendered);
    let record = serde_json::json!({
        "version": 1,
        "selection_sha256": format!("{:x}", Sha256::digest(selection_binding.as_bytes())),
        "review_sha256": format!("{:x}", Sha256::digest(review)),
        "verdict": if approves { "approve" } else { "revise" },
        "landing_approval": approves,
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(&path, record.to_string())
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// A dispatched review grants landing only through its approving record. An in-process
/// review of an absent route has no dispatcher and therefore no record.
pub(super) fn verify_landing_approval(repo_root: &Path, prompt: &Path) -> Result<(), String> {
    // A prompt outside the canonical plan layout has no dispatch directory.
    let Ok(record) = review_dispatch_path(repo_root, prompt, REVIEW_APPROVAL_RECORD) else {
        return Ok(());
    };
    let receipt = review_dispatch_path(repo_root, prompt, "finalize-review.receipt.md")?;
    let bytes = match std::fs::read(&record) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !receipt.exists() => {
            return Ok(());
        }
        Err(error) => return Err(format!("review approval record unavailable: {error}")),
    };
    let record: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("review approval record is invalid: {error}"))?;
    if record["version"] != 1 {
        return Err("review approval record has an unsupported version".into());
    }
    if record["landing_approval"] != true || record["verdict"] != "approve" {
        return Err("the dispatched review did not approve landing".into());
    }
    Ok(())
}
