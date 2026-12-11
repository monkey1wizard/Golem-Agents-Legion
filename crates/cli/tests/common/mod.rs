//! Shared helpers for `gal-cli` integration tests.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

static BINARY_COPY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn is_worktrees_component(component: &Component<'_>) -> bool {
    ["worktrees", ".worktrees"].iter().any(|name| {
        component
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
    })
}

/// Returns the `gal` binary path for tests to spawn.
///
/// A binary built inside a `worktrees` or `.worktrees` directory is copied to
/// `<repo root>/target/gal-test-bin-<hash>/`, so the spawned binary runs outside
/// any worktree. The hash comes from the source path, size and mtime, so every
/// test process reuses one copy per `gal` build. The repo root is the path above
/// the first worktrees component, minus a trailing `.claude`. The copy stays
/// under the repository so a repository-scoped antivirus exclusion still covers
/// it.
#[allow(dead_code)]
pub fn test_gal_exe() -> &'static Path {
    static TEST_EXE: OnceLock<PathBuf> = OnceLock::new();
    TEST_EXE.get_or_init(|| {
        let src = PathBuf::from(env!("CARGO_BIN_EXE_gal"));
        let components: Vec<Component<'_>> = src.components().collect();
        let Some(index) = components.iter().position(is_worktrees_component) else {
            return src;
        };
        let mut root: PathBuf = components[..index].iter().collect();
        if root
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".claude"))
        {
            root.pop();
        }
        stable_binary_copy(&src, &root.join("target"))
    })
}

const COMMAND_FAMILIES_PATH: &str = "crates/cli/tests/command-families.json";
const COMMAND_FAMILIES: &str = include_str!("../command-families.json");

/// Builds a command that starts `gal` with `subcommand`, after checking that the integration
/// test target `target` registered that subcommand in `command-families.json`.
///
/// A subcommand, an alias or a flag counts as registered when the target lists it. An
/// unregistered one panics with the target, the subcommand and the registry path, before any
/// process starts. The command runs on `test_gal_exe()`, so it uses the isolated binary copy.
/// Call it through [`gal_command!`], which passes the target name.
#[allow(dead_code)]
pub fn gal_command_for(target: &str, subcommand: &str) -> std::process::Command {
    gal_command_at_for(target, test_gal_exe(), subcommand)
}

/// The path of the `gal` binary that cargo built, before any isolated copy, for a test that
/// starts it. A checked target passes it only as the first argument of [`gal_command_at!`], so
/// the registry check runs. A target that starts it another way keeps `unchecked_launch`. A test
/// that only copies, reads or digests the binary calls [`cargo_built_gal_path`].
#[allow(dead_code)]
pub fn cargo_built_gal_exe() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| PathBuf::from(env!("CARGO_BIN_EXE_gal")))
}

/// The path of the `gal` binary that cargo built, for a test that copies, reads or digests it and
/// does not start it. A test that starts the binary uses [`cargo_built_gal_exe`] with
/// [`gal_command_at!`] instead, which checks the registry.
#[allow(dead_code)]
pub fn cargo_built_gal_path() -> &'static Path {
    cargo_built_gal_exe()
}

/// Builds a command that starts the copy of `gal` at `exe` with `subcommand`, after the same
/// registry check as [`gal_command_for`]. Only a test that starts the copy itself may use it. A
/// copy that a script, a fixture config, a `PATH` lookup or another process starts is not
/// checked, so its target keeps `unchecked_launch`. Call it through [`gal_command_at!`].
#[allow(dead_code)]
pub fn gal_command_at_for(target: &str, exe: &Path, subcommand: &str) -> std::process::Command {
    static REGISTRY: OnceLock<serde_json::Value> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| {
        serde_json::from_str(COMMAND_FAMILIES)
            .unwrap_or_else(|error| panic!("{COMMAND_FAMILIES_PATH} is malformed: {error}"))
    });
    let entry = registry["targets"].get(target).unwrap_or_else(|| {
        panic!("test target `{target}` is not listed in {COMMAND_FAMILIES_PATH}")
    });
    let registered = entry["subcommands"]
        .as_array()
        .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(subcommand)));
    assert!(
        registered,
        "test target `{target}` starts gal subcommand `{subcommand}`, which is not registered \
         for it in {COMMAND_FAMILIES_PATH}"
    );
    let mut command = std::process::Command::new(exe);
    command.arg(subcommand);
    command
}

/// `gal_command!("<subcommand>")` returns a `std::process::Command` on the isolated `gal`
/// binary with the subcommand already added. It checks the registry for the calling test
/// target, named by `CARGO_CRATE_NAME`, and panics when the target did not register it.
#[allow(unused_macros)]
macro_rules! gal_command {
    ($subcommand:expr) => {
        $crate::common::gal_command_for(env!("CARGO_CRATE_NAME"), $subcommand)
    };
}
#[allow(unused_imports)]
pub(crate) use gal_command;

/// `gal_command_at!(path, "<subcommand>")` returns a `std::process::Command` on the binary at
/// `path` with the subcommand already added, after the registry check of `gal_command!`.
#[allow(unused_macros)]
macro_rules! gal_command_at {
    ($path:expr, $subcommand:expr) => {
        $crate::common::gal_command_at_for(env!("CARGO_CRATE_NAME"), $path, $subcommand)
    };
}
#[allow(unused_imports)]
pub(crate) use gal_command_at;

/// Returns one shared copy of `src` under `target_dir/gal-test-bin-<hash>/`.
///
/// The hash covers the source path, size and mtime. An existing copy is reused.
/// Otherwise the copy goes to a temp file unique per pid and call, then is
/// renamed into place, so no process writes a file another process runs.
#[allow(dead_code)]
pub fn stable_binary_copy(src: &Path, target_dir: &Path) -> PathBuf {
    let meta = std::fs::metadata(src).unwrap();
    let mut hasher = DefaultHasher::new();
    src.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    meta.modified().ok().hash(&mut hasher);
    let dir = target_dir.join(format!("gal-test-bin-{:016x}", hasher.finish()));
    std::fs::create_dir_all(&dir).unwrap();
    let name = src.file_name().unwrap().to_string_lossy().into_owned();
    let dst = dir.join(&name);
    if !dst.exists() {
        let counter = BINARY_COPY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{name}.{}.{counter}.tmp", std::process::id()));
        std::fs::copy(src, &tmp).unwrap();
        if let Err(error) = std::fs::rename(&tmp, &dst) {
            // Another process may have finished the same copy first.
            let _ = std::fs::remove_file(&tmp);
            assert!(dst.exists(), "rename {tmp:?} to {dst:?} failed: {error}");
        }
    }
    wait_until_executable(&dst);
    dst
}

/// Copies an executable and returns once it can be executed.
///
/// On Linux, a child forked by a parallel test can briefly inherit the write
/// handle of the copy, so exec fails with ETXTBSY until that child has exec'd.
/// This runs `--version` until exec no longer reports a busy file.
#[allow(dead_code)]
pub fn copy_executable(src: &Path, dst: &Path) {
    std::fs::copy(src, dst).unwrap();
    wait_until_executable(dst);
}

/// Returns once `path` can be executed, retrying while exec reports a busy file.
#[allow(dead_code)]
pub fn wait_until_executable(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match std::process::Command::new(path).arg("--version").output() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            result => {
                result.unwrap();
                return;
            }
        }
    }
}

#[allow(dead_code)]
pub fn evidence_fixture_package(repo: &Path) {
    std::fs::create_dir_all(repo.join("crates/evidence-fixture/src")).unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/evidence-fixture\"]\nresolver = \"2\"\n".to_owned(),
        ),
        (
            "crates/evidence-fixture/Cargo.toml",
            "[package]\nname = \"evidence-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
                .to_owned(),
        ),
        (
            "crates/evidence-fixture/src/lib.rs",
            format!(
                "#[cfg(test)]\nmod tests {{\n    #[test]\n    {} fixture_ok() {{}}\n}}\n",
                "fn"
            ),
        ),
    ] {
        std::fs::write(repo.join(path), text).unwrap();
    }
    for (program, args) in [
        ("cargo", &["generate-lockfile", "--offline"][..]),
        (
            "git",
            &[
                "add",
                "--",
                "Cargo.toml",
                "Cargo.lock",
                "crates/evidence-fixture",
            ][..],
        ),
    ] {
        let output = std::process::Command::new(program)
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{program}: {output:?}");
    }
}

#[allow(dead_code)]
pub fn evidence_fixture_engine_pointer(task_dir: &Path, prompt: &Path) {
    let repo = prompt.ancestors().nth(3).unwrap();
    let task = task_dir.file_name().unwrap().to_str().unwrap();
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let head = String::from_utf8_lossy(&output.stdout).trim().to_owned();

    let mut contract = String::new();
    for line in std::fs::read_to_string(prompt)
        .unwrap()
        .split_inclusive('\n')
    {
        contract.push_str(line);
        if line.starts_with("- [") && line.contains(&format!("] {task} ")) {
            contract.push_str(
                "  - **Acceptance**: `cargo test -p evidence-fixture --lib tests::fixture_ok -- --exact`\n",
            );
        }
    }
    let unrecorded: String = contract
        .split_inclusive('\n')
        .filter(|line| {
            !line.starts_with("Task Base Commit:") && !line.starts_with("Task Final Commit:")
        })
        .collect();
    let engine_prompt = unrecorded.replacen(
        "## Status\n",
        &format!("## Status\nTask Base Commit: {head}\nTask Final Commit: {head}\n"),
        1,
    );
    std::fs::write(prompt, engine_prompt).unwrap();

    // The fixture leaves workflow files untracked, which the engine would refuse.
    let exclude = repo.join(".git/info/exclude");
    let excluded = std::fs::read_to_string(&exclude).unwrap_or_default();
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(
        &exclude,
        format!("{excluded}\n.dev/\ntarget/\n*.receipt.md\n"),
    )
    .unwrap();
    let output = std::process::Command::new(test_gal_exe())
        .current_dir(repo)
        .args(["test-run", "--prompt"])
        .arg(prompt.strip_prefix(repo).unwrap())
        .args(["--mode", "task", "--task", task])
        .output()
        .unwrap();
    std::fs::write(&exclude, excluded).unwrap();
    std::fs::write(prompt, contract).unwrap();

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let record = stdout
        .lines()
        .find_map(|line| line.strip_prefix("TEST_RUN: "))
        .unwrap_or_else(|| panic!("no TEST_RUN line: {stdout}"))
        .trim();
    std::fs::create_dir_all(task_dir).unwrap();
    std::fs::write(
        task_dir.join("test-run.current.json"),
        serde_json::json!({"run": record, "head": head}).to_string(),
    )
    .unwrap();
}

/// The verdict tables of an AUDIT receipt for the task of `prompt`. The File table has one
/// PASS row for each file of `git diff --name-only --no-renames <Task Base Commit>..<Task Final
/// Commit>`. With `PROSE_AUDIT: required` the Lines table has one PASS row for each run of
/// changed lines of an English Markdown document. A prompt without both commits gives no table.
#[allow(dead_code)]
pub fn audit_receipt_tables(repo: &Path, prompt: &Path) -> String {
    let text = std::fs::read_to_string(prompt)
        .unwrap()
        .replace("\r\n", "\n");
    let commit = |label: &str| {
        text.lines()
            .rev()
            .find_map(|line| line.strip_prefix(label))
            .map(|value| value.trim().to_owned())
            .filter(|value| value.len() >= 7 && value.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let (Some(base), Some(last)) = (commit("Task Base Commit:"), commit("Task Final Commit:"))
    else {
        return String::new();
    };
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let flags = [
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-relative",
        "--ignore-submodules=none",
        "--submodule=short",
    ];
    let mut names = vec!["diff", "--name-only", "-z"];
    names.extend(flags);
    names.push(&base);
    names.push(&last);
    let listing = git(&names);
    let files: Vec<&str> = listing
        .split('\0')
        .filter(|name| !name.is_empty())
        .collect();
    let mut out = String::from("\n| File | Verdict | Note |\n| --- | --- | --- |\n");
    for file in &files {
        out.push_str(&format!("| {file} | PASS | fixture |\n"));
    }
    if pipeline::task_spec::prose_audit_declared(&text) {
        out.push_str("\n| Lines | Verdict | Note |\n| --- | --- | --- |\n");
        for file in files
            .iter()
            .filter(|file| pipeline::task_spec::is_english_markdown_path(file))
        {
            let spec = format!(":(top,literal){file}");
            let mut args = vec!["diff", "-U0", "--text", "--inter-hunk-context=0"];
            args.extend(flags);
            args.extend([base.as_str(), last.as_str(), "--", spec.as_str()]);
            for line in git(&args).lines().filter(|line| line.starts_with("@@ ")) {
                let new = line
                    .split_whitespace()
                    .nth(2)
                    .unwrap()
                    .trim_start_matches('+');
                let (start, count) = match new.split_once(',') {
                    Some((start, count)) => {
                        (start.parse::<u64>().unwrap(), count.parse::<u64>().unwrap())
                    }
                    None => (new.parse::<u64>().unwrap(), 1),
                };
                if count > 0 {
                    out.push_str(&format!(
                        "| {file}:{start}-{} | PASS | fixture |\n",
                        start + count - 1
                    ));
                }
            }
        }
    }
    out
}
