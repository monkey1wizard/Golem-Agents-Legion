//! Shared helpers for `gal-cli` integration tests.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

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
/// `<repo root>/target/gal-test-bin-<pid>/`, so the spawned binary runs outside
/// any worktree. The repo root is the path above the first worktrees component,
/// minus a trailing `.claude`. The copy stays under the repository so a
/// repository-scoped antivirus exclusion still covers it.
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
        let dir = root
            .join("target")
            .join(format!("gal-test-bin-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dst = dir.join(src.file_name().unwrap());
        let _ = std::fs::copy(&src, &dst);
        dst
    })
}

/// Copies an executable and returns once it can be executed.
///
/// On Linux, a child forked by a parallel test can briefly inherit the write
/// handle of the copy, so exec fails with ETXTBSY until that child has exec'd.
/// This runs `--version` until exec no longer reports a busy file.
#[allow(dead_code)]
pub fn copy_executable(src: &Path, dst: &Path) {
    std::fs::copy(src, dst).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match std::process::Command::new(dst).arg("--version").output() {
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
