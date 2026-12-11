use super::*;

pub(super) const L3_TABLE_COLUMNS: [&str; 6] =
    ["ID", "Claim", "Code", "Proof", "Verdict", "Commit"];

/// One row of the L3 table of an earlier managed review block.
pub(super) struct L3Record {
    claim: String,
    code: String,
    proof: String,
    verdict: String,
    commit: String,
}

impl L3Record {
    /// True when the record holds a judgment of this claim, code and proof that can be carried
    /// forward.
    fn l3_record_holds(&self, row: &ClaimRow) -> bool {
        self.claim == row.claim
            && self.code == row.code
            && self.proof == l3_proof_text(&row.proof)
            && !self.verdict.is_empty()
            && !self.commit.is_empty()
    }
}

/// The IDs of the claims rows that the finalize review must compare again, in row order.
///
/// `prior` is the previous managed review block. A row is carried forward only when `prior`
/// holds a verdict for the same Claim, Code and Proof, no file that Code cites is in `changed_paths`
/// and, for a row that cites a test, every test file of `proof_files` is outside
/// `changed_paths`. A row that cites a test without a known test file is compared again.
pub fn l3_rows_needing_review(
    rows: &[ClaimRow],
    changed_paths: &BTreeSet<String>,
    prior: Option<&str>,
    proof_files: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<String> {
    let records = l3_prior_records(prior);
    rows.iter()
        .filter(|row| {
            let held = records
                .get(&row.id)
                .is_some_and(|record| record.l3_record_holds(row));
            let test_changed = match row.proof {
                ClaimProof::Rationale(_) => false,
                ClaimProof::Test { .. } | ClaimProof::MissingReference => proof_files
                    .get(&row.id)
                    .is_none_or(|files| files.is_empty() || !files.is_disjoint(changed_paths)),
            };
            !held || test_changed || l3_code_cites(&row.code, changed_paths)
        })
        .map(|row| row.id.clone())
        .collect()
}

/// The full L3 table of `rows`. `fresh` holds the ID, Verdict and Commit of each row that the
/// review agent compared. Another row keeps the verdict and commit of `prior` while its Claim,
/// Code and Proof are the same, and has empty cells otherwise.
pub fn merge_l3_verdicts(
    rows: &[ClaimRow],
    prior: Option<&str>,
    fresh: &[(String, String, String)],
) -> String {
    let records = l3_prior_records(prior);
    let mut table = format!(
        "| {} |\n|{}\n",
        L3_TABLE_COLUMNS.join(" | "),
        " --- |".repeat(L3_TABLE_COLUMNS.len())
    );
    for row in rows {
        let (verdict, commit) = fresh
            .iter()
            .find(|(id, _, _)| *id == row.id)
            .map(|(_, verdict, commit)| (verdict.as_str(), commit.as_str()))
            .or_else(|| {
                records
                    .get(&row.id)
                    .filter(|record| record.l3_record_holds(row))
                    .map(|record| (record.verdict.as_str(), record.commit.as_str()))
            })
            .unwrap_or_default();
        let proof = l3_proof_text(&row.proof);
        let cells = [
            row.id.as_str(),
            row.claim.as_str(),
            row.code.as_str(),
            proof.as_str(),
            verdict,
            commit,
        ]
        .map(l3_cell_text);
        table.push_str(&format!("| {} |\n", cells.join(" | ")));
    }
    table
}

/// The rows of the first L3 table of `prior` by ID. An ID that the table holds twice has no
/// record.
pub(super) fn l3_prior_records(prior: Option<&str>) -> BTreeMap<String, L3Record> {
    let mut records = BTreeMap::new();
    let mut repeated = BTreeSet::new();
    let mut in_table = false;
    let mut in_fence = false;
    for line in prior.unwrap_or_default().lines() {
        if is_fence(line) {
            in_fence = !in_fence;
        }
        let line = line.trim();
        if in_fence || !line.starts_with('|') {
            if in_table {
                break;
            }
            continue;
        }
        let cells = l3_table_cells(line);
        if !in_table {
            in_table = cells == L3_TABLE_COLUMNS;
            continue;
        }
        // The separator line has only dashes and colons, which is no claim.
        let separator = cells
            .iter()
            .all(|cell| cell.chars().all(|ch| matches!(ch, '-' | ':')));
        let Ok([id, claim, code, proof, verdict, commit]) = <[String; 6]>::try_from(cells) else {
            continue;
        };
        if separator {
            continue;
        }
        let record = L3Record {
            claim,
            code,
            proof,
            verdict,
            commit,
        };
        if records.insert(id.clone(), record).is_some() {
            repeated.insert(id);
        }
    }
    records.retain(|id, _| !repeated.contains(id));
    records
}

/// Cells of one L3 table line. `\|` is a literal pipe inside a cell.
pub(super) fn l3_table_cells(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = line.chars().peekable();
    chars.next_if_eq(&'|');
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'|') => cell.extend(chars.next()),
            '|' => cells.push(std::mem::take(&mut cell).trim().to_string()),
            other => cell.push(other),
        }
    }
    if !cell.trim().is_empty() {
        cells.push(cell.trim().to_string());
    }
    cells
}

pub(super) fn l3_cell_text(text: &str) -> String {
    text.replace(['\r', '\n'], " ").replace('|', "\\|")
}

/// The Proof cell of a claims row in one canonical spelling.
pub(super) fn l3_proof_text(proof: &ClaimProof) -> String {
    match proof {
        ClaimProof::Test { package, case } => format!("test: {package} {case}"),
        ClaimProof::MissingReference => "test:".to_string(),
        ClaimProof::Rationale(reason) => format!("rationale: {reason}").trim_end().to_string(),
    }
}

/// The IDs of the claims rows whose Code cell names none of `tracked_paths`, in row order. No
/// later change of a file selects such a row, so the finalize review must compare it again.
pub fn l3_rows_without_code_path(
    rows: &[ClaimRow],
    tracked_paths: &BTreeSet<String>,
) -> Vec<String> {
    rows.iter()
        .filter(|row| !l3_code_cites(&row.code, tracked_paths))
        .map(|row| row.id.clone())
        .collect()
}

/// True when the Code cell cites one of `changed_paths`. A cited file is a path, or the end of
/// a path after a `/`, with an optional `:line` suffix. A cited directory ends with `/`.
pub(super) fn l3_code_cites(code: &str, changed_paths: &BTreeSet<String>) -> bool {
    code.split(|ch: char| ch.is_whitespace() || ",;()[]{}<>\"'`，；、（）".contains(ch))
        .filter_map(|token| {
            let token = token.split([':', '#']).next()?.replace('\\', "/");
            let token = token.trim_start_matches("./").trim_end_matches('.');
            (!token.is_empty()).then(|| token.to_string())
        })
        .any(|token| {
            changed_paths.iter().any(|path| {
                if token.ends_with('/') {
                    path.starts_with(&token)
                } else {
                    path.strip_suffix(&token)
                        .is_some_and(|head| head.is_empty() || head.ends_with('/'))
                }
            })
        })
}

/// Length-prefixed binary framing: `u64be(len) || bytes`.
pub fn lp(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(&(data.len() as u64).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// List binary framing: `u64be(count) || LP(item_1) || ... || LP(item_N)`.
pub fn list<T: AsRef<[u8]>>(items: &[T]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(items.len() as u64).to_be_bytes());
    for item in items {
        out.extend_from_slice(&lp(item.as_ref()));
    }
    out
}

/// Converts `\r\n` to `\n` and applies Unicode NFC normalization.
pub fn normalize_canonical_text(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let lf = text.replace("\r\n", "\n");
    lf.nfc().collect::<String>()
}

/// Encode raw bytes to unpadded base64url string (RFC 4648 URL safe, no padding).
pub fn encode_base64url_unpadded(data: &[u8]) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    URL_SAFE_NO_PAD.encode(data)
}

/// Decode an unpadded base64url string to raw bytes. Fails if invalid or padded.
pub fn decode_base64url_unpadded(encoded: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    URL_SAFE_NO_PAD.decode(encoded.as_bytes())
}

/// Validates that a path is a repository-relative, regular-file-or-missing path
/// using forward slashes with no absolute, dotted (`.` / `..`), glob, or directory markers.
pub fn validate_repo_path(path: &str) -> Result<String, String> {
    let p = path.trim();
    if p.is_empty() {
        return Err("path cannot be empty".to_string());
    }
    if p.contains('\\') {
        return Err(format!("path '{p}' contains backslashes"));
    }
    if p.starts_with('/') || (p.len() >= 2 && p.chars().nth(1) == Some(':')) {
        return Err(format!("path '{p}' is absolute"));
    }
    if p.ends_with('/') {
        return Err(format!("path '{p}' is a directory"));
    }
    if p.contains('*') || p.contains('?') {
        return Err(format!("path '{p}' contains glob characters"));
    }
    for comp in p.split('/') {
        if comp == "." || comp == ".." {
            return Err(format!("path '{p}' contains '.' or '..' components"));
        }
    }
    Ok(p.to_string())
}
