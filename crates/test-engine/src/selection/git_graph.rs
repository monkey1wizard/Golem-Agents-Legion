use super::*;

/// The flags of every diff call, so that no git config changes which paths or lines a diff shows.
pub const SELECTION_DIFF_FLAGS: [&str; 7] = [
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--no-relative",
    "--ignore-submodules=none",
    "--submodule=short",
];

pub(super) fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = testrun_git_command(root)
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(pipeline::support::git_command::describe_git_failure(
            args, &output,
        ));
    }
    Ok(output.stdout)
}

pub(super) fn selection_git_text(root: &Path, args: &[&str]) -> Result<String, String> {
    git_bytes(root, args).map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
}

pub(super) fn revision_arg(value: &str) -> Result<&str, String> {
    if value.is_empty() || value.starts_with('-') {
        Err(format!("invalid revision {value:?}"))
    } else {
        Ok(value)
    }
}

/// One path that differs between two revisions, as git reports it without rename detection.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // production code reads only the path so far
pub struct SelectionChangedPath {
    pub path: String,
    pub status: char,
    pub old_mode: String,
    pub new_mode: String,
    pub old_blob: String,
    pub new_blob: String,
    /// Lines that a text diff of the path adds, also for a file that git takes as binary.
    pub added: usize,
    pub removed: usize,
}

/// The one list of changed paths between two revisions. Both git outputs end every path with a
/// NUL byte, so neither of them quotes a path.
pub fn selection_changed_paths(
    root: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<SelectionChangedPath>, String> {
    let (base, head) = (revision_arg(base)?, revision_arg(head)?);
    let listing = |format: &[&str]| {
        // git can count other changed lines when it keeps context lines. The hunk checks compare
        // these counts with a patch that has none.
        let mut args = vec!["-c", "diff.context=0", "diff"];
        args.extend(format);
        args.extend(SELECTION_DIFF_FLAGS);
        args.extend([base, head, "--"]);
        git_bytes(root, &args).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    let raw = listing(&["--raw", "-z", "--no-abbrev"])?;
    let numstat = listing(&["--numstat", "-z", "--text"])?;
    // git writes `-` for both counts of a binary file.
    let counts: BTreeMap<&str, Option<(usize, usize)>> = numstat
        .split_terminator('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(3, '\t');
            let added = fields.next()?.parse::<usize>().ok();
            let removed = fields.next()?.parse::<usize>().ok();
            Some((fields.next()?, added.zip(removed)))
        })
        .collect();
    let mut changes = Vec::new();
    let mut fields = raw.split_terminator('\0');
    while let Some(header) = fields.next() {
        let parts: Vec<&str> = header.trim_start_matches(':').split(' ').collect();
        let (&[old_mode, new_mode, old_blob, new_blob, status], Some(path)) =
            (parts.as_slice(), fields.next())
        else {
            return Err(format!("git diff --raw gave an unknown record {header:?}"));
        };
        let (added, removed) = match counts.get(path) {
            Some(Some(counted)) => *counted,
            Some(None) => selection_binary_line_counts(root, base, head, path)?,
            None => return Err(format!("git diff --numstat gave no counts for {path}")),
        };
        changes.push(SelectionChangedPath {
            path: path.to_owned(),
            status: status.chars().next().unwrap_or_default(),
            old_mode: old_mode.to_owned(),
            new_mode: new_mode.to_owned(),
            old_blob: old_blob.to_owned(),
            new_blob: new_blob.to_owned(),
            added,
            removed,
        });
    }
    Ok(changes)
}

/// The added and removed lines of the text patch of one path.
pub(super) fn selection_binary_line_counts(
    root: &Path,
    base: &str,
    head: &str,
    path: &str,
) -> Result<(usize, usize), String> {
    let pathspec = format!(":(top,literal){path}");
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "-U0",
        "--text",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--inter-hunk-context=0",
    ];
    args.extend(SELECTION_DIFF_FLAGS);
    args.extend([base, head, "--", pathspec.as_str()]);
    let patch = git_bytes(root, &args)?;
    let (mut added, mut removed, mut in_hunk) = (0, 0, false);
    for line in patch.split(|byte| *byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            in_hunk = false;
        } else if line.starts_with(b"@@ ") {
            in_hunk = true;
        } else if in_hunk {
            added += usize::from(line.starts_with(b"+"));
            removed += usize::from(line.starts_with(b"-"));
        }
    }
    Ok((added, removed))
}

pub(super) fn changed_paths(root: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    Ok(selection_changed_paths(root, base, head)?
        .into_iter()
        .map(|change| change.path)
        .collect())
}

pub(super) fn selection_cargo_metadata(directory: &Path) -> Result<serde_json::Value, String> {
    let output = Command::new("cargo")
        .current_dir(directory)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .output();
    crate::run::testrun_capture_process(
        "metadata",
        "cargo metadata --no-deps --offline --format-version 1",
        &output,
    );
    let output = output.map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())
}

pub(super) fn head_graph(root: &Path) -> Result<CargoImpactGraph, String> {
    cargo_tests::cargo_impact_graph(root, &selection_cargo_metadata(root)?)
}

/// Reads the base graph from a detached checkout that is removed before returning.
pub(super) fn selection_base_graph(root: &Path, base: &str) -> Result<CargoImpactGraph, String> {
    // Two selections of one process can start in the same millisecond, so a counter keeps the
    // names apart.
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let checkout = std::env::temp_dir().join(format!(
        "gal-selection-base-{}-{}-{}",
        std::process::id(),
        crate::run::utc_rfc3339(std::time::SystemTime::now()).replace(':', "-"),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let checkout_text = checkout.to_string_lossy().into_owned();
    selection_git_text(
        root,
        &[
            "worktree",
            "add",
            "--detach",
            &checkout_text,
            revision_arg(base)?,
        ],
    )?;
    let graph = selection_cargo_metadata(&checkout)
        .and_then(|metadata| cargo_tests::cargo_impact_graph(&checkout, &metadata));
    let _ = selection_git_text(root, &["worktree", "remove", "--force", &checkout_text]);
    let _ = std::fs::remove_dir_all(&checkout);
    graph
}

/// Workspace packages that have a build script.
pub(super) fn selection_build_script_packages(metadata: &serde_json::Value) -> BTreeSet<String> {
    metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| {
            package["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|target| {
                    target["kind"]
                        .as_array()
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "custom-build"))
                })
        })
        .filter_map(|package| package["name"].as_str().map(str::to_owned))
        .collect()
}

/// True when a workspace package has a build script, so a build can give a path an owner.
pub fn selection_has_build_scripts(root: &Path) -> bool {
    selection_cargo_metadata(root)
        .is_ok_and(|metadata| !selection_build_script_packages(&metadata).is_empty())
}

pub const SELECTION_EMPTY_AFTER_REMOVALS: &str = "empty required selection after removals";
