//! The decision to run the whole test suite for a change, and the reading of a lockfile that
//! keeps a version bump of workspace members from forcing it.

use std::path::Path;

/// The standard output of a `git` call that must succeed, as text.
fn read_lock_git_output(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = pipeline::support::git_command::run_git_in(repo, args)
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(pipeline::support::git_command::describe_git_failure(
            args, &output,
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

/// Environment switch for an explicit owner request to run the whole suite.
pub const FULL_SUITE_ENV: &str = "GAL_FINALIZE_FULL_SUITE";

/// An explicit owner request for one whole-suite run.
pub fn full_suite_requested() -> bool {
    std::env::var_os(FULL_SUITE_ENV).is_some_and(|value| value == "1")
}

/// The single decision point for a whole-suite finalize run. An explicit
/// owner request, a changed `Cargo.lock` or Rust toolchain file in any
/// directory, or a changed root `Cargo.toml`, `.cargo/config` or
/// `.cargo/config.toml` triggers it. A member crate's `Cargo.toml` does not.
/// Every other change stays scoped. Add any future trigger here and nowhere
/// else. A caller that knows the two revisions asks [`full_suite_trigger_in`].
pub fn full_suite_trigger(changed: &[String]) -> Option<String> {
    if full_suite_requested() {
        return Some(format!("owner request ({FULL_SUITE_ENV}=1)"));
    }
    let lock_hits: Vec<&str> = changed
        .iter()
        .map(String::as_str)
        .filter(|path| {
            matches!(
                path.rsplit('/').next().unwrap_or(path),
                "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml"
            )
        })
        .collect();
    let manifest_hits: Vec<&str> = changed
        .iter()
        .map(String::as_str)
        .filter(|path| matches!(*path, "Cargo.toml" | ".cargo/config" | ".cargo/config.toml"))
        .collect();
    let mut reasons = Vec::new();
    if !lock_hits.is_empty() {
        reasons.push(format!(
            "Cargo.lock or toolchain changed: {}",
            lock_hits.join(", ")
        ));
    }
    if !manifest_hits.is_empty() {
        reasons.push(format!(
            "workspace manifest or cargo config changed: {}",
            manifest_hits.join(", ")
        ));
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// [`full_suite_trigger`] for the paths that differ between `base` and `head`. A root
/// `Cargo.lock` that only changes the versions of workspace members is no trigger. A lockfile
/// that cannot be read or parsed on either side stays one.
pub fn full_suite_trigger_in(
    repo: &Path,
    base: &str,
    head: &str,
    changed: &[String],
) -> Option<String> {
    let root_lock = |path: &String| path == "Cargo.lock";
    if changed.iter().any(root_lock) && lock_differs_only_in_member_versions(repo, base, head) {
        let rest: Vec<String> = changed
            .iter()
            .filter(|path| !root_lock(path))
            .cloned()
            .collect();
        return full_suite_trigger(&rest);
    }
    full_suite_trigger(changed)
}

pub fn lock_differs_only_in_member_versions(repo: &Path, base: &str, head: &str) -> bool {
    let read = |revision: &str| {
        read_lock_git_output(
            repo,
            &["cat-file", "blob", &format!("{revision}:Cargo.lock")],
        )
        .ok()
    };
    let (Some(before), Some(after)) = (read(base), read(head)) else {
        return false;
    };
    match (
        lock_without_member_versions(&before),
        lock_without_member_versions(&after),
    ) {
        (Some(before), Some(after)) => before == after,
        _ => false,
    }
}

/// The lines that the open `[[package]]` table of a lockfile has shown so far.
#[derive(Default)]
pub struct LockPackage {
    named: bool,
    sourced: bool,
    version_line: Option<usize>,
}

/// The lines of a lockfile without the `version` line of each package that has no `source`,
/// which is a workspace member. `None` for a text that does not have the shape Cargo writes.
pub fn lock_without_member_versions(text: &str) -> Option<Vec<&str>> {
    let mut kept = Vec::new();
    let mut package: Option<LockPackage> = None;
    let mut packages = 0;
    let mut in_array = false;
    for line in text.split('\n') {
        let content = line.trim();
        if in_array {
            if content == "]" {
                in_array = false;
            } else if !lock_is_string(content.strip_suffix(',')?) {
                return None;
            }
        } else if content.starts_with('[') {
            lock_close_package(package.take(), &mut kept)?;
            match content {
                "[[package]]" => {
                    package = Some(LockPackage::default());
                    packages += 1;
                }
                "[[patch.unused]]" | "[metadata]" => {}
                _ => return None,
            }
        } else if !content.is_empty() && !content.starts_with('#') {
            let (key, value) = content.split_once(" = ")?;
            if value == "[" {
                in_array = true;
            } else if !lock_is_string(value) && value.parse::<u64>().is_err() {
                return None;
            }
            if let Some(package) = package.as_mut() {
                match key {
                    "name" if lock_is_string(value) => package.named = true,
                    "source" => package.sourced = true,
                    "version" if lock_is_string(value) && package.version_line.is_none() => {
                        package.version_line = Some(kept.len());
                    }
                    "name" | "version" => return None,
                    _ => {}
                }
            }
        }
        kept.push(line);
    }
    lock_close_package(package, &mut kept)?;
    (!in_array && packages > 0).then_some(kept)
}

/// Ends a package table, which needs a name and a version, and drops the version line of a
/// workspace member.
pub fn lock_close_package(package: Option<LockPackage>, kept: &mut Vec<&str>) -> Option<()> {
    let Some(package) = package else {
        return Some(());
    };
    let version_line = package.version_line?;
    if !package.named {
        return None;
    }
    if !package.sourced {
        kept.remove(version_line);
    }
    Some(())
}

pub fn lock_is_string(value: &str) -> bool {
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .is_some_and(|inner| !inner.contains('"'))
}
