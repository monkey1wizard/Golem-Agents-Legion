use super::*;

/// The full-mode finalize receipt that the verified worktree-remove archive of a retired run
/// holds. `None` when there is no such archive, when the archive does not verify, or when it holds
/// no copy of the receipt. The caller then behaves as if the live file were absent.
pub(crate) fn archived_full_receipt(common: &Path, run: &str, scope: &str) -> Option<String> {
    let proofs = fs::read_dir(archive_root(common).join("proofs")).ok()?;
    for file in proofs {
        let name = file.ok()?.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        let Ok(proof) = read_archive_proof(common, id) else {
            continue;
        };
        if proof.boundary != "worktree-remove" || proof.run_id != run || proof.scope != scope {
            continue;
        }
        if !proof_is_verified(common, id, &proof) {
            continue;
        }
        if let Some(text) = receipt_copy(common, &proof, scope) {
            return Some(text);
        }
    }
    None
}

/// The full-mode receipt that the run read from, with the run and proof that supplied it.
pub(crate) struct RetiredWorktreeReceipt {
    pub(crate) text: String,
    pub(crate) run: String,
    pub(crate) proof: String,
}

struct ReceiptCandidate {
    receipt: RetiredWorktreeReceipt,
    head: String,
}

/// The full-mode receipt of a goal-verified run that finished in a worktree which was later
/// removed, read for the checkout at `root`. Every candidate proof must be a verified
/// worktree-remove proof of this scope and a separate, now missing source worktree. Its terminal
/// record, saved selection and ZIP must verify, and its handoff head must be in the history of
/// `root`. Several candidates resolve only when one head strictly descends from every other.
/// `None` otherwise, so the caller behaves as if the live file were absent.
pub(crate) fn retired_worktree_receipt(
    common: &Path,
    root: &Path,
    scope: &str,
) -> Option<RetiredWorktreeReceipt> {
    let root = root.canonicalize().ok()?;
    let common = common.canonicalize().ok()?;
    let store = EvidenceStore::open(&common).ok()?;
    let mut candidates = Vec::new();
    for file in fs::read_dir(archive_root(&common).join("proofs")).ok()? {
        let name = file.ok()?.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        let Ok(proof) = read_archive_proof(&common, id) else {
            continue;
        };
        if proof.boundary != "worktree-remove" || proof.scope != scope {
            continue;
        }
        let run = proof.run_id.clone();
        if validated_prior_proof(&common, &root, &run, scope, id).is_err()
            || proof.source_worktree.exists()
        {
            continue;
        }
        let Ok(Some(archive)) = boundary_terminal_archive(&common, &root, &run, scope) else {
            continue;
        };
        if archive["source_worktree"] != json!(proof.source_worktree) {
            continue;
        }
        let Ok(Some(terminal)) = retired_record(&store, &run) else {
            continue;
        };
        let Some(head) = terminal.content["handoff"]["head"].as_str() else {
            continue;
        };
        if cleanup_git(&root, &["merge-base", "--is-ancestor", head, "HEAD"]).is_none() {
            continue;
        }
        let Some(text) = receipt_copy(&common, &proof, scope) else {
            continue;
        };
        candidates.push(ReceiptCandidate {
            head: head.to_owned(),
            receipt: RetiredWorktreeReceipt {
                text,
                run,
                proof: id.to_owned(),
            },
        });
    }
    let heads: Vec<&str> = candidates.iter().map(|found| found.head.as_str()).collect();
    let chosen = latest_head(&root, &heads)?;
    candidates
        .into_iter()
        .nth(chosen)
        .map(|found| found.receipt)
}

/// The index of the only head, or of the head that strictly descends from every other head.
/// Equal or unrelated heads give `None`. File time and proof id never decide.
fn latest_head(root: &Path, heads: &[&str]) -> Option<usize> {
    if heads.len() == 1 {
        return Some(0);
    }
    (0..heads.len()).find(|&index| {
        (0..heads.len()).all(|other| {
            other == index
                || (heads[index] != heads[other]
                    && cleanup_git(
                        root,
                        &["merge-base", "--is-ancestor", heads[other], heads[index]],
                    )
                    .is_some())
        })
    })
}

#[cfg(test)]
mod tests;

/// A proof counts only after its verification record, and never after its revocation.
fn proof_is_verified(common: &Path, id: &str, proof: &ArchiveProof) -> bool {
    let root = archive_root(common);
    let name = format!("{id}.json");
    if root
        .join("revoked")
        .join(&name)
        .try_exists()
        .unwrap_or(true)
    {
        return false;
    }
    fs::read(root.join("verified").join(&name))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|record| record == verified_record(id, proof))
}

/// The bytes of the receipt as the proof keeps them: in the item, or in the boundary body that
/// the proof saved. The bytes must match the digest the proof recorded.
fn receipt_copy(common: &Path, proof: &ArchiveProof, scope: &str) -> Option<String> {
    let wanted = comparable_path(
        &proof
            .source_worktree
            .join(".dev/pipeline")
            .join(scope)
            .join("finalize-check.receipt.md"),
    );
    let source = proof.archive_set.iter().find(|source| {
        source.class == SourceClass::Live && comparable_path(&source.path) == wanted
    })?;
    let archived = source.archived_sha256.as_deref()?;
    let text = match &source.content {
        Some(content) => content.clone(),
        None => {
            let entry =
                boundary_entry(&proof.source_worktree, &proof.run_id, &proof.boundary).ok()?;
            let record = EvidenceStore::open(common)
                .ok()?
                .read(&entry, &boundary_body_id(source).ok()?)
                .ok()?;
            record.content["content"].as_str()?.to_owned()
        }
    };
    (digest_bytes(text.as_bytes()) == archived).then_some(text)
}
