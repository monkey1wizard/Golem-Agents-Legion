use super::*;

pub(super) fn looks_like_document(path: &str) -> bool {
    cargo_tests::is_document_path(path)
}

pub(super) const SELECTION_DOC_UNITS_UNMATCHED: &str =
    "no-code-tests includes a path outside trusted documentation checks";

pub(super) const SELECTION_DOC_UNITS_UNCONFIGURED: &str =
    "no-code-tests requires trusted documentation checks, and .dev/project.md has no \
     documentation config";

pub(super) const SELECTION_DOC_UNITS_CHECKS_CHANGED: &str =
    "a change under tools/writing/ changes the documentation checks";

/// The start of every other detail that the documentation check units report.
pub(super) const SELECTION_DOC_UNITS_REQUIRES: &str = "no-code-tests requires ";

/// True for an issue that the documentation check units of a diff report. A caller that selects
/// and runs the documentation checks itself leaves these out.
pub fn selection_doc_units_issue(issue: &Issue) -> bool {
    issue.kind == IssueKind::ScopeGap
        && issue.unit_id.is_none()
        && issue.path.is_none()
        && issue.detail.as_deref().is_some_and(|detail| {
            detail == SELECTION_DOC_UNITS_UNMATCHED
                || detail == SELECTION_DOC_UNITS_CHECKS_CHANGED
                || detail.starts_with(SELECTION_DOC_UNITS_REQUIRES)
        })
}

/// True for the scope gap of a diff whose changed paths select no target.
pub fn selection_empty_after_removals_issue(issue: &Issue) -> bool {
    issue.kind == IssueKind::ScopeGap
        && issue.unit_id.is_none()
        && issue.detail.as_deref() == Some(SELECTION_EMPTY_AFTER_REMOVALS)
}

/// True when the checkout, `base`, `head` or the merge base of `head` with the integration
/// branch declares a documentation config in `.dev/project.md`, valid or not. A config that was
/// removed, even before `base`, therefore still counts, and so does a file, an authoritative
/// check block or an integration branch declaration that cannot be read.
pub(super) fn selection_doc_config_declared(
    root: &Path,
    body: &str,
    base: &str,
    head: &str,
) -> bool {
    let declares = |project: &str| {
        let Some((_, after)) = project.split_once("<!-- gal:authoritative-check -->") else {
            return false;
        };
        after
            .split_once("```json")
            .and_then(|(_, rest)| rest.split_once("```"))
            .and_then(|(json, _)| serde_json::from_str::<serde_json::Value>(json).ok())
            .is_none_or(|value| value.get("documentation").is_some())
    };
    let checkout = match std::fs::read_to_string(root.join(".dev/project.md")) {
        Ok(project) => declares(&project),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    if checkout {
        return true;
    }
    let merge_base = match pipeline::support::integration_branch::declared(body) {
        Ok(branch) => pipeline::support::integration_branch::common_base(root, &branch, head),
        Err(_) => return true,
    };
    let declared_at = |revision: &str| {
        selection_git_text(root, &["show", &format!("{revision}:.dev/project.md")])
            .is_ok_and(|project| declares(&project))
    };
    declared_at(base) || declared_at(head) || merge_base.as_deref().is_some_and(declared_at)
}

/// Adds the documentation check units for the document paths of a diff. When the diff selected
/// other units, a repository without a documentation config and a document path that matches
/// nothing in `documentation.paths` add no unit and no issue. When `nothing_else_selected` is
/// set, every error is a scope-gap. A document path that no documentation check reads gets a
/// no-tests note, unless such an error scope-gap stands for it.
pub(super) fn selection_doc_units_extend(
    selection: &mut Selection,
    root: &Path,
    body: &str,
    range: (&str, &str),
    documents: &[String],
    nothing_else_selected: bool,
) {
    // A tracked workflow document is no compile input and no documentation check reads it, so it
    // needs neither a unit nor a scope gap. The note records why, in `run.json`.
    let (listed, documents): (Vec<&String>, Vec<&String>) = documents.iter().partition(|path| {
        crate::build::NON_COMPILE_PATHS
            .iter()
            .any(|listed| path.as_str() == *listed || path.starts_with(&format!("{listed}/")))
    });
    for path in listed {
        selection
            .ledger
            .selection_ledger_noted(&selection_path_key(path));
        selection_note_no_tests(
            &mut selection.notes,
            path,
            &format!("ledger: only listed workflow files changed, so no test reads {path}"),
        );
    }
    if documents.is_empty() {
        return;
    }
    let documents: Vec<String> = documents.into_iter().cloned().collect();
    let documents = documents.as_slice();
    // The documents that no documentation check reads.
    let mut unread: Vec<&String> = Vec::new();
    match doc_units(root, body, range.0, range.1, documents) {
        Ok((units, checked)) => {
            unread.extend(documents.iter().filter(|path| !checked.contains(path)));
            for path in checked {
                for unit in &units {
                    selection
                        .ledger
                        .selection_ledger_unit(&selection_path_key(path), &unit.command);
                }
            }
            selection.units.extend(units);
        }
        Err(error)
            if !nothing_else_selected
                && [
                    SELECTION_DOC_UNITS_UNMATCHED,
                    SELECTION_DOC_UNITS_UNCONFIGURED,
                ]
                .contains(&error.as_str()) =>
        {
            unread.extend(documents);
        }
        Err(error) => {
            for path in documents {
                selection
                    .ledger
                    .selection_ledger_named(&selection_path_key(path));
            }
            selection.issues.push(gap(error));
        }
    }
    for path in unread {
        // A test of a Cargo target, or an issue, can already stand for the path.
        let reader = if selection.ledger.selection_ledger_disposed(path) {
            "no documentation check"
        } else {
            "no documentation check and no test"
        };
        selection
            .ledger
            .selection_ledger_noted(&selection_path_key(path));
        selection_note_no_tests(
            &mut selection.notes,
            path,
            &format!("ledger: {reader} reads {path}"),
        );
    }
}

/// The full suite for a trigger change, plus the documentation check units of the same diff.
pub(super) fn selection_doc_units_full_suite(
    root: &Path,
    body: &str,
    range: (&str, &str),
    graph: &CargoImpactGraph,
    changes: &[String],
    trigger: &str,
) -> Selection {
    let mut selection = Selection::default();
    selection.units = affected_units(graph, &CargoImpactSelection::empty(), Some(trigger));
    // The full suite covers every changed path.
    for path in changes {
        for unit in &selection.units {
            selection
                .ledger
                .selection_ledger_unit(&selection_path_key(path), &unit.command);
        }
    }
    let documents: Vec<String> = changes
        .iter()
        .filter(|path| looks_like_document(path))
        .cloned()
        .collect();
    let nothing_else_selected = selection.units.is_empty();
    selection_doc_units_extend(
        &mut selection,
        root,
        body,
        range,
        &documents,
        nothing_else_selected,
    );
    selection
}

/// Trusted documentation checks as command units, for a diff that contains documentation paths.
/// Other paths of the diff keep their own selection. It also returns the documents that the
/// checks read. A change under `tools/writing/`, a missing
/// documentation config or a documentation policy that is not trusted gives an error and no unit.
pub fn doc_units<'a>(
    root: &Path,
    body: &str,
    base: &str,
    head: &str,
    documents: &'a [String],
) -> Result<(Vec<SelectionUnit>, Vec<&'a String>), String> {
    let checks_changed = changed_paths(root, base, head)?
        .iter()
        .any(|path| path.starts_with("tools/writing/"));
    doc_units_checked(root, body, base, head, documents, checks_changed)
}

/// `doc_units` with the answer to whether the diff changes the documentation checks already
/// given. A caller that runs the declared tests of the changed checks in the same run passes
/// `false`.
pub(super) fn doc_units_checked<'a>(
    root: &Path,
    body: &str,
    base: &str,
    head: &str,
    documents: &'a [String],
    checks_changed: bool,
) -> Result<(Vec<SelectionUnit>, Vec<&'a String>), String> {
    if !selection_doc_config_declared(root, body, base, head) {
        return Err(if checks_changed {
            SELECTION_DOC_UNITS_CHECKS_CHANGED
        } else {
            SELECTION_DOC_UNITS_UNCONFIGURED
        }
        .into());
    }
    let branch = pipeline::support::integration_branch::declared(body).map_err(|error| {
        format!("no-code-tests requires a declared integration branch: {error}")
    })?;
    let config = pipeline::doc_config::trusted_documentation_config(root, &branch, true)
        .ok_or("no-code-tests requires trusted documentation checks")?;
    if checks_changed {
        return Err(SELECTION_DOC_UNITS_CHECKS_CHANGED.into());
    }
    let checked: Vec<&String> = documents
        .iter()
        .filter(|path| {
            config
                .paths
                .iter()
                .any(|scope| pipeline::doc_config::documentation_path_matches(scope, path))
        })
        .collect();
    if checked.is_empty() {
        return Err(SELECTION_DOC_UNITS_UNMATCHED.into());
    }
    let units = config
        .commands
        .iter()
        .map(|command| SelectionUnit {
            id: String::new(),
            kind: UnitKind::Command,
            package: None,
            selector: String::new(),
            filter: None,
            harness: Vec::new(),
            command: command.join(" "),
            bound_commit: None,
            reason: "trusted documentation check for a diff with documentation paths".into(),
        })
        .collect();
    Ok((units, checked))
}

/// The command unit of one declared path check.
fn path_check_unit(command: &str) -> SelectionUnit {
    SelectionUnit {
        id: String::new(),
        kind: UnitKind::Command,
        package: None,
        selector: String::new(),
        filter: None,
        harness: Vec::new(),
        command: command.to_owned(),
        bound_commit: None,
        reason: "declared path check for a changed path".into(),
    }
}

/// Runs the path checks that the `pathChecks` array of `.dev/project.md` at `head` declares. Each
/// changed path that a check holds gets the commands of that check as units, and loses its
/// unclassified-path issue.
/// A check for another platform gives the path a note instead. When a check that runs here holds
/// every changed path under `tools/writing/`, the tests of the changed documentation checks run
/// in this run, so the documentation checks run too in place of the scope gap that says they
/// changed.
pub(super) fn selection_path_checks_extend(
    root: &Path,
    body: &str,
    head: &str,
    selection: &mut Selection,
) {
    let Some(diff) = selection.diff.as_ref() else {
        return;
    };
    let base = diff.base.clone();
    let changed: Vec<String> = diff.changed.iter().map(|c| c.path.clone()).collect();
    let Ok(project) = selection_git_text(root, &["show", &format!("{head}:.dev/project.md")])
    else {
        return;
    };
    let checks = match pipeline::doc_config::parse_path_checks(&project) {
        Ok(checks) => checks,
        Err(error) => {
            selection
                .issues
                .push(gap(format!("pathChecks in .dev/project.md: {error}")));
            return;
        }
    };
    if checks.is_empty() {
        return;
    }
    let os = std::env::consts::OS;
    let mut units = Vec::new();
    // Every changed path that a check holds gets its commands, also one that a full suite or a
    // Cargo owner already covers, because no Cargo target runs a file that no target compiles.
    let mut issues = std::mem::take(&mut selection.issues);
    for path in &changed {
        let holding: Vec<_> = checks.iter().filter(|c| c.covers(path)).collect();
        if holding.is_empty() {
            continue;
        }
        let key = selection_path_key(path);
        let before = issues.len();
        issues.retain(|issue| {
            !(issue.kind == IssueKind::UnclassifiedPath && issue.path.as_deref() == Some(path))
        });
        if issues.len() != before {
            selection.ledger.selection_ledger_reopen(&key);
        }
        selection.path_checked.insert(path.clone());
        for check in holding {
            if !check.runs_on(os) {
                selection.ledger.selection_ledger_noted(&key);
                selection_note_no_tests(
                    &mut selection.notes,
                    path,
                    &format!(
                        "ledger: the path check for {path} runs only on {}",
                        check.os.join(", ")
                    ),
                );
                continue;
            }
            for command in &check.commands {
                let command = command.join(" ");
                selection.ledger.selection_ledger_unit(&key, &command);
                units.push(path_check_unit(&command));
            }
        }
    }
    let checks_run = |path: &String| checks.iter().any(|c| c.covers(path) && c.runs_on(os));
    let writing: Vec<&String> = changed
        .iter()
        .filter(|path| path.starts_with("tools/writing/"))
        .collect();
    let gap_at = issues.iter().position(|issue| {
        issue.kind == IssueKind::ScopeGap
            && issue.detail.as_deref() == Some(SELECTION_DOC_UNITS_CHECKS_CHANGED)
    });
    if let Some(index) = gap_at.filter(|_| writing.iter().all(|path| checks_run(path))) {
        let documents: Vec<String> = changed
            .iter()
            .filter(|path| looks_like_document(path))
            .filter(|path| {
                !crate::build::NON_COMPILE_PATHS.iter().any(|listed| {
                    path.as_str() == *listed || path.starts_with(&format!("{listed}/"))
                })
            })
            .cloned()
            .collect();
        if let Ok((doc_units, checked)) =
            doc_units_checked(root, body, &base, head, &documents, false)
        {
            issues.remove(index);
            for path in &documents {
                let key = selection_path_key(path);
                selection.ledger.selection_ledger_reopen(&key);
                if checked.contains(&path) {
                    for unit in &doc_units {
                        selection.ledger.selection_ledger_unit(&key, &unit.command);
                    }
                } else {
                    selection.ledger.selection_ledger_noted(&key);
                    selection_note_no_tests(
                        &mut selection.notes,
                        path,
                        &format!("ledger: no documentation check reads {path}"),
                    );
                }
            }
            units.extend(doc_units);
        }
    }
    selection.issues = issues;
    selection.units.extend(units);
}
