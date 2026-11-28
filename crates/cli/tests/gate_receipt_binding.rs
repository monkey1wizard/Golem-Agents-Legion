use sha2::Digest;
use std::process::Command;
use tempfile::TempDir;

mod common;
use common::test_gal_exe;

fn receipt_field<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.strip_prefix(&format!("{name}: ")))
        .unwrap_or_else(|| panic!("missing {name} field in receipt:\n{text}"))
}

fn assert_standalone_identity(text: &str) {
    assert_eq!(receipt_field(text, "binding_scope"), "standalone");

    let binding = receipt_field(text, "execution_binding_sha256");
    assert_eq!(
        binding.len(),
        64,
        "invalid execution binding digest: {binding}"
    );
    assert!(binding.bytes().all(|byte| byte.is_ascii_hexdigit()));

    let executable_path = receipt_field(text, "executable_path");
    let executable_path = std::path::Path::new(executable_path);
    assert!(
        executable_path.is_absolute(),
        "executable path is not absolute: {}",
        executable_path.display()
    );
    let executable = std::fs::read(executable_path).unwrap_or_else(|error| {
        panic!(
            "cannot read bound executable {}: {error}",
            executable_path.display()
        )
    });
    let actual_hash = format!("{:x}", sha2::Sha256::digest(&executable));
    assert_eq!(receipt_field(text, "executable_sha256"), actual_hash);
}

#[test]
fn planning_receipt_records_execution_identity_and_standalone_scope() {
    let temp = TempDir::new().unwrap();
    let plan = temp.path().join("plan.md");
    let receipt = temp.path().join("receipt.md");
    std::fs::write(&plan, "# Plan\n").unwrap();
    let _ = Command::new(test_gal_exe())
        .current_dir(temp.path())
        .args([
            "planning-check",
            plan.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let text = std::fs::read_to_string(receipt).unwrap();
    assert_standalone_identity(&text);
}

#[test]
fn pipeline_preflight_receipt_round_trips_through_doctor_verifier() {
    let binary = test_gal_exe();
    let temp = TempDir::new().unwrap();
    let plans = temp.path().join(".dev/plans");
    std::fs::create_dir_all(&plans).unwrap();
    let prompt = plans.join("hotfix.prompt.md");
    let receipt = temp.path().join("preflight.receipt.md");
    let task_id = format!("T-{:02}", 1);
    let test_id = format!("TP-{:02}", 1);
    std::fs::write(
        &prompt,
        format!(
            "## Status\nWorkflow: DRAFT\nCurrent Task: —\n\n## Tasks\n- [ ] {task_id} — hotfix\n  - **Verification Impact**: {{\"contract_docs\":false,\"code_logic\":true,\"cli_surface\":false,\"cross_boundary\":false}}\n\n## Verification Map\n| Task | Layer | Proof Command | Expected | Producer | Evidence |\n| --- | --- | --- | --- | --- | --- |\n| {task_id} | unit | cargo test | pass | TESTER | test output |\n\n## Test Plan\n| ID | Type | Description | Covers |\n| --- | --- | --- | --- |\n| {test_id} | unit | verify receipt | {task_id} |\n"
        ),
    )
    .unwrap();
    std::fs::write(
        temp.path().join(".dev/state.md"),
        "## Active Plans\n\n| Plan | Prompt | Status | Updated |\n| --- | --- | --- | --- |\n| hotfix | `.dev/plans/hotfix.prompt.md` | ready | 2026-10-07 |\n",
    )
    .unwrap();

    let preflight = Command::new(binary)
        .current_dir(temp.path())
        .args([
            "pipeline-preflight",
            prompt.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        preflight.status.success(),
        "pipeline-preflight failed: {}",
        String::from_utf8_lossy(&preflight.stderr)
    );

    let verify = Command::new(binary)
        .current_dir(temp.path())
        .args([
            "doctor",
            "--verify-receipt",
            receipt.to_str().unwrap(),
            "--expect-scope",
            "standalone",
        ])
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "receipt verification failed: {}",
        String::from_utf8_lossy(&verify.stderr)
    );

    let boundary_receipt = temp.path().join("boundary.receipt.md");
    let _boundary = Command::new(binary)
        .current_dir(temp.path())
        .args([
            "boundary-check",
            prompt.to_str().unwrap(),
            "--task",
            &task_id,
            "--receipt",
            boundary_receipt.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let verify_boundary = Command::new(binary)
        .current_dir(temp.path())
        .args([
            "doctor",
            "--verify-receipt",
            boundary_receipt.to_str().unwrap(),
            "--expect-scope",
            "standalone",
        ])
        .output()
        .unwrap();
    assert!(
        verify_boundary.status.success(),
        "boundary receipt verification failed: {}",
        String::from_utf8_lossy(&verify_boundary.stderr)
    );
}

#[test]
fn refining_prompt_and_finalize_receipts_include_standalone_envelopes() {
    let binary = test_gal_exe();
    let temp = TempDir::new().unwrap();
    let plan = temp.path().join("plan.md");
    let prompt = temp.path().join("plan.prompt.md");
    std::fs::write(&plan, "# Plan\n").unwrap();
    let task_label = format!("T-{:02}", 1);
    let prompt_text = format!("## Status\nCurrent Task: -\n\n## Tasks\n- [ ] {task_label} - do work\n\n## Test Results\nPending\n\n## Review Results\n### Architecture Review\nCLEAR\n### Business Review\nNot requested.\n### Design Review\nNot requested.\n### Engineering Review\nCLEAR\n");
    std::fs::write(&prompt, prompt_text).unwrap();
    for (command, target, extra) in [
        ("refining-check", plan.as_path(), Vec::<&str>::new()),
        ("prompt-check", prompt.as_path(), Vec::<&str>::new()),
        ("finalize-check", plan.as_path(), vec!["--hygiene-only"]),
    ] {
        let receipt = temp.path().join(format!("{command}.receipt.md"));
        let output = Command::new(binary)
            .current_dir(temp.path())
            .args([command, target.to_str().unwrap()])
            .args(extra)
            .args(["--receipt", receipt.to_str().unwrap()])
            .output()
            .unwrap();
        let text = std::fs::read_to_string(&receipt).unwrap_or_else(|_| {
            panic!(
                "{command} did not write receipt: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert_standalone_identity(&text);
    }
}

#[test]
fn finalize_receipt_records_coordinator_binding() {
    use pipeline::coordinator::{CoordinatorState, ExecutionBinding};
    let binary = test_gal_exe();
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let executable = std::path::Path::new(binary).canonicalize().unwrap();
    let normalized = |path: &std::path::Path| {
        let text = path.to_string_lossy();
        text.strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .replace('\\', "/")
    };
    let executable_path = normalized(&executable);
    let executable_sha256 = format!(
        "{:x}",
        sha2::Sha256::digest(std::fs::read(&executable).unwrap())
    );
    let scope = "coordinator:binding-test";
    let binding = ExecutionBinding {
        version: ExecutionBinding::VERSION,
        binding_scope: scope.to_string(),
        worktree_root: normalized(&root),
        executable_path,
        executable_sha256,
    };
    let mut state = CoordinatorState::new_legacy("binding-test", "prompt", "T-EV", "implement");
    state.execution_binding = Some(binding.clone());
    let coordinator = root.join(".dev/pipeline/binding-test/coordinator.json");
    std::fs::create_dir_all(coordinator.parent().unwrap()).unwrap();
    std::fs::write(&coordinator, serde_json::to_vec(&state).unwrap()).unwrap();
    let plan = root.join("plan.md");
    let receipt = root.join("finalize.receipt.md");
    std::fs::write(&plan, "# Plan\n").unwrap();
    let output = Command::new(binary)
        .current_dir(&root)
        .args([
            "finalize-check",
            "plan.md",
            "--hygiene-only",
            "--scope",
            scope,
            "--receipt",
            receipt.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&receipt).unwrap_or_else(|_| {
        panic!(
            "coordinator finalize check did not write receipt: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(receipt_field(&text, "binding_scope"), scope);
    assert_eq!(receipt_field(&text, "plan_scope"), "binding-test");
    assert_eq!(
        receipt_field(&text, "coordinator_path"),
        coordinator
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    );
    assert_eq!(
        receipt_field(&text, "execution_binding_sha256"),
        binding.digest().unwrap()
    );
}

#[test]
fn installed_parent_in_source_worktree_cannot_write_pass_receipt() {
    let temp = TempDir::new().unwrap();
    let plan = temp.path().join("plan.md");
    let receipt = temp.path().join("receipt.md");
    std::fs::write(&plan, "# Plan\n").unwrap();
    let source_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let output = Command::new(test_gal_exe())
        .current_dir(source_root)
        .args([
            "planning-check",
            plan.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("gal handoff:"),
        "source-worktree invocation did not hand off: {stderr}"
    );
    assert!(
        stderr.contains("child_path="),
        "handoff did not report child path: {stderr}"
    );
    let wrote_pass = std::fs::read_to_string(&receipt)
        .map(|text| text.contains("overall: pass"))
        .unwrap_or(false);
    println!(
        "installed parent direct-PATH pass receipt: {}",
        if wrote_pass { "written" } else { "blocked" }
    );
    assert!(
        !wrote_pass,
        "installed parent wrote pass evidence in a source worktree"
    );
    assert!(!output.status.success() || !wrote_pass);
}

#[test]
fn tracked_receipt_path_rejected_before_gate_effects() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    assert!(Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let plans = root.join(".dev/plans");
    let forbidden = root.join("other/.dev/plans/receipt.md");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::create_dir_all(forbidden.parent().unwrap()).unwrap();
    std::fs::write(plans.join("plan.md"), "# Plan\n").unwrap();
    std::fs::write(plans.join("plan.prompt.md"), "# Prompt\n").unwrap();
    assert!(Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture"
        ])
        .status()
        .unwrap()
        .success());
    fn snapshot(root: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        fn visit(
            root: &std::path::Path,
            path: &std::path::Path,
            entries: &mut Vec<(std::path::PathBuf, Vec<u8>)>,
        ) {
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    entries.push((path.strip_prefix(root).unwrap().to_path_buf(), Vec::new()));
                    visit(root, &path, entries);
                } else {
                    entries.push((
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        std::fs::read(&path).unwrap(),
                    ));
                }
            }
        }
        let mut entries = Vec::new();
        visit(root, root, &mut entries);
        entries.sort();
        entries
    }
    let store = root.join(".git/gal");
    let raw = "other/.dev/plans/receipt.md";
    for (command, target, extra) in [
        ("planning-check", ".dev/plans/plan.md", vec![]),
        ("refining-check", ".dev/plans/plan.md", vec![]),
        ("prompt-check", ".dev/plans/plan.prompt.md", vec![]),
        (
            "boundary-check",
            ".dev/plans/plan.prompt.md",
            vec!["--task", "worker-01"],
        ),
        (
            "pipeline-converge-check",
            ".dev/plans/plan.prompt.md",
            vec!["--task", "worker-01"],
        ),
        ("finalize-check", ".dev/plans/plan.prompt.md", vec![]),
        (
            "finalize-check",
            ".dev/plans/plan.md",
            vec!["--hygiene-only"],
        ),
        ("quickfix-check", "", vec![]),
        (
            "pipeline-handback-check",
            ".dev/plans/plan.prompt.md",
            vec![],
        ),
    ] {
        let control = root.join("control.md");
        let before_control = if store.exists() {
            snapshot(&store)
        } else {
            Vec::new()
        };
        let mut control_cmd = Command::new(test_gal_exe());
        control_cmd.current_dir(root).arg(command);
        if !target.is_empty() {
            control_cmd.arg(target);
        }
        let control_output = control_cmd
            .args(extra.clone())
            .args(["--receipt", control.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            control.is_file(),
            "{command} control did not write: {}",
            String::from_utf8_lossy(&control_output.stderr)
        );
        if command != "pipeline-handback-check" {
            assert!(store.is_dir());
            assert_ne!(
                snapshot(&store),
                before_control,
                "{command} control did not publish"
            );
        }
        std::fs::remove_file(&control).unwrap();
        for existing in [false, true] {
            if existing {
                std::fs::write(&forbidden, b"sentinel").unwrap();
            } else if forbidden.exists() {
                std::fs::remove_file(&forbidden).unwrap();
            }
            let before_root = snapshot(root);
            let trace_dir = TempDir::new().unwrap();
            let trace = trace_dir.path().join("git-invocation.trace");
            let before_store = snapshot(&store);
            let mut cmd = Command::new(test_gal_exe());
            cmd.current_dir(root).env("GIT_TRACE", &trace).arg(command);
            if !target.is_empty() {
                cmd.arg(target);
            }
            let output = cmd
                .args(extra.clone())
                .args(["--receipt", raw])
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(64),
                "{command}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains(&format!(
                    "--receipt rejected: {raw} is inside a tracked .dev/plans/ directory."
                )),
                "{command}: {stderr}"
            );
            if existing {
                assert_eq!(std::fs::read(&forbidden).unwrap(), b"sentinel");
            } else {
                assert!(!forbidden.exists());
            }
            assert!(output.stdout.is_empty(), "{command} ran downstream output");
            let trace_text = std::fs::read_to_string(&trace).unwrap_or_default();
            for line in trace_text
                .lines()
                .filter(|line| line.contains("trace: built-in:"))
            {
                assert!(
                    line.ends_with("git rev-parse --show-toplevel"),
                    "{command} invoked downstream git: {line}"
                );
            }
            assert_eq!(
                snapshot(root),
                before_root,
                "{command} changed fixture contents"
            );
            assert_eq!(
                snapshot(&store),
                before_store,
                "{command} changed gate storage"
            );
        }
    }
}

#[test]
fn tracked_receipt_path_refining_legal_envelopes() {
    let temp = TempDir::new().unwrap();
    assert!(Command::new("git")
        .current_dir(temp.path())
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    fn contains_digest(dir: &std::path::Path, digest: &str) -> bool {
        std::fs::read_dir(dir).unwrap().any(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                contains_digest(&path, digest)
            } else {
                std::fs::read_to_string(path).is_ok_and(|text| text.contains(digest))
            }
        })
    }
    let external = TempDir::new().unwrap();
    let plan = temp.path().join("plan.md");
    std::fs::write(&plan, "# Plan\n").unwrap();
    let pipeline_dir = temp.path().join(".dev/pipeline/example");
    std::fs::create_dir_all(&pipeline_dir).unwrap();
    for receipt in [
        pipeline_dir.join("refining.md"),
        external.path().join("refining.md"),
    ] {
        let output = Command::new(test_gal_exe())
            .current_dir(temp.path())
            .args([
                "refining-check",
                plan.to_str().unwrap(),
                "--receipt",
                receipt.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        let text = std::fs::read_to_string(&receipt).unwrap_or_else(|_| {
            panic!(
                "missing receipt: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert_standalone_identity(&text);
        let digest = format!("{:x}", sha2::Sha256::digest(text.as_bytes()));
        assert!(
            contains_digest(&temp.path().join(".git/gal"), &digest),
            "published receipt digest missing"
        );
        let verify = Command::new(test_gal_exe())
            .current_dir(temp.path())
            .args([
                "doctor",
                "--verify-receipt",
                receipt.to_str().unwrap(),
                "--expect-scope",
                "standalone",
            ])
            .output()
            .unwrap();
        assert!(
            verify.status.success(),
            "receipt digest verification failed: {}",
            String::from_utf8_lossy(&verify.stderr)
        );
    }
}

#[test]
fn refining_receipt_final_refresh_acceptance() {
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    fn digest(path: &Path) -> String {
        format!("{:x}", sha2::Sha256::digest(fs::read(path).unwrap()))
    }
    fn checked(command: &mut Command) -> std::process::Output {
        let argv = format!("{command:?}");
        let output = command.output().unwrap();
        let mut evidence = std::io::stdout().lock();
        writeln!(
            evidence,
            "argv: {argv}\nexit: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .unwrap();
        assert!(output.status.success(), "{argv} failed");
        output
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .canonicalize()
        .unwrap();
    let temp = TempDir::new().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = parent.join("root");
    let bin = parent.join("bin");
    let config = parent.join("config");
    let cache = parent.join("cache");
    for dir in [&root, &bin, &config, &cache] {
        fs::create_dir(dir).unwrap();
        assert!(dir.canonicalize().unwrap().starts_with(&parent));
        assert!(!fs::symlink_metadata(dir).unwrap().file_type().is_symlink());
    }
    assert!(!root.starts_with(&source) && !source.starts_with(&root));
    let sentinel = parent.join("outside-sentinel");
    fs::write(&sentinel, b"unchanged").unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(format!("git{}", std::env::consts::EXE_SUFFIX)))
        .find(|path| path.is_file())
        .unwrap()
        .canonicalize()
        .unwrap();
    let git_hash = digest(&git);
    let path = std::env::join_paths([bin.as_path(), git.parent().unwrap()]).unwrap();
    let exe = bin.join(format!("gal{}", std::env::consts::EXE_SUFFIX));
    common::copy_executable(Path::new(env!("CARGO_BIN_EXE_gal")), &exe);
    assert_eq!(digest(&exe), digest(Path::new(env!("CARGO_BIN_EXE_gal"))));
    let configure = |command: &mut Command| {
        command
            .current_dir(&source)
            .env("HOME", &root)
            .env("USERPROFILE", &root)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_CACHE_HOME", &cache)
            .env("APPDATA", &config)
            .env("LOCALAPPDATA", &cache)
            .env("PATH", &path)
            .env("GAL_REFRESH_PATH", &bin)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("empty-git-config"))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("CARGO");
    };
    let git_run = |args: &[&str]| {
        let mut command = Command::new(&git);
        configure(&mut command);
        command.args(args);
        String::from_utf8(checked(&mut command).stdout)
            .unwrap()
            .trim()
            .to_string()
    };
    let head = git_run(&["rev-parse", "HEAD"]);
    let tree = git_run(&["rev-parse", "HEAD^{tree}"]);
    assert!(!head.is_empty() && !tree.is_empty());
    assert!(
        git_run(&[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
            ".",
            ":(exclude).dev/plans/**",
            ":(exclude).dev/state.md",
        ])
        .is_empty(),
        "source checkout has relevant modifications"
    );
    let mut version = Command::new(&exe);
    configure(&mut version);
    version.arg("--version");
    let version = String::from_utf8(checked(&mut version).stdout).unwrap();
    let stamp = version
        .split('(')
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap()
        .trim_end_matches("-dirty");
    assert!(!stamp.is_empty() && head.starts_with(stamp));
    let skill = root.join(".gal/plugins/gal/commands/refining-plan/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    // The refining-plan command template at private commit 5377f70e3. A fixture
    // holds it because a public release snapshot carries no private history.
    // A CRLF checkout is normalized back to the committed bytes.
    let old = include_str!("fixtures/refining_plan_template_5377f70e3.txt").replace("\r\n", "\n");
    assert_eq!(
        format!("{:x}", sha2::Sha256::digest(old.as_bytes())),
        "5cd7286406a72487022dd005189f0c4e0963e7d0ae9313d9cbfb37a8863b4905"
    );
    writeln!(
        std::io::stdout(),
        "historical template sha256: {:x}",
        sha2::Sha256::digest(old.as_bytes())
    )
    .unwrap();
    assert!(old.contains("--receipt .dev/plans/<slug>.baseline.receipt.md"));
    fs::write(&skill, old).unwrap();
    let alias = root.join(".claude/skills/gal");
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join(".gal/plugins/gal"), &alias).unwrap();
    #[cfg(windows)]
    {
        let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let native = |path: &Path| {
            path.to_string_lossy()
                .strip_prefix(r"\\?\")
                .unwrap_or(&path.to_string_lossy())
                .to_string()
        };
        let alias_arg = native(&alias).replace('\'', "''");
        let target_arg = native(&root.join(".gal/plugins/gal")).replace('\'', "''");
        checked(Command::new(shell).args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("New-Item -ItemType Junction -Path '{alias_arg}' -Target '{target_arg}' -ErrorAction Stop | Out-Null"),
        ]));
    }
    assert!(alias
        .canonicalize()
        .unwrap()
        .starts_with(root.canonicalize().unwrap()));
    let mut refresh = Command::new(&exe);
    configure(&mut refresh);
    refresh.args(["refresh", "--root"]).arg(&root);
    checked(&mut refresh);
    let projected_bin = root.join(".gal/plugins/gal/bin");
    fs::create_dir(&projected_bin).unwrap();
    let projected_exe = projected_bin.join(exe.file_name().unwrap());
    common::copy_executable(&exe, &projected_exe);
    assert_eq!(digest(&exe), digest(&projected_exe));
    let text = fs::read_to_string(&skill).unwrap();
    assert!(text.contains(".dev/pipeline/<plan-scope-key>/refining-baseline.receipt.md"));
    assert!(!text.contains("--receipt .dev/plans/<slug>.baseline.receipt.md"));
    assert_eq!(
        fs::read(&skill).unwrap(),
        fs::read(alias.join("commands/refining-plan/SKILL.md")).unwrap()
    );
    assert!(alias
        .canonicalize()
        .unwrap()
        .starts_with(root.canonicalize().unwrap()));
    let marker = root.join(".gal/plugins/.claude-plugin/marketplace.json");
    let marker_bytes = fs::read(&marker).unwrap();
    let marker_json: serde_json::Value = serde_json::from_slice(&marker_bytes).unwrap();
    assert_eq!(marker_json["name"], "gal");
    assert_eq!(marker_json["plugins"][0]["source"], "./gal");
    assert_eq!(git_run(&["rev-parse", "HEAD"]), head);
    let mut doctor = Command::new(&exe);
    configure(&mut doctor);
    doctor.args(["doctor", "--dry-run"]);
    let report = checked(&mut doctor);
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&report.stdout),
        String::from_utf8_lossy(&report.stderr)
    );
    assert!(!report.is_empty());
    assert!(!report.contains("on PATH differs from source"));
    assert!(!report.contains("newer than the last `gal refresh`"));
    assert_eq!(digest(&git), git_hash);
    assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
    let test_exe = std::env::current_exe().unwrap();
    let mut evidence = std::io::stdout().lock();
    writeln!(evidence, "source: {}\nhead: {head}\ntree: {tree}\ngit: {} sha256={git_hash}\ncli: {} sha256={}\ntest: {} sha256={}\nmarker sha256={}\nskill sha256={}\nalias: {}\nsentinel: unchanged", source.display(), git.display(), exe.display(), digest(&exe), test_exe.display(), digest(&test_exe), digest(&marker), digest(&skill), alias.canonicalize().unwrap().display()).unwrap();
    drop(evidence);
    let temp_path = temp.path().to_path_buf();
    temp.close().unwrap();
    assert!(!temp_path.exists());
    writeln!(std::io::stdout(), "fixture cleanup: confirmed").unwrap();
}

/// Evidence record files of the store, so a closed run can be shown unchanged.
fn gate_evidence_files(repo: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let root = repo.join(".git/gal/evidence/v1");
    let mut pending = vec![root.clone()];
    let mut files = std::collections::BTreeMap::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.to_string_lossy().ends_with(".record.json") {
                let name = path.strip_prefix(&root).unwrap().to_string_lossy();
                files.insert(name.into_owned(), std::fs::read(path).unwrap());
            }
        }
    }
    files
}

#[test]
fn gate_scope_closed() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path();
    assert!(Command::new("git")
        .current_dir(repo)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    std::fs::create_dir_all(repo.join(".dev/plans")).unwrap();
    std::fs::create_dir_all(repo.join(".dev/pipeline/closed")).unwrap();
    for name in ["closed.md", "closed.prompt.md", "open.md", "open.prompt.md"] {
        std::fs::write(repo.join(".dev/plans").join(name), "# Plan\n").unwrap();
    }
    std::fs::write(repo.join(".dev/mistake-register.md"), "# Mistakes\n").unwrap();
    std::fs::write(
        repo.join(".dev/pipeline/closed/preflight.receipt.md"),
        "run_id: closed-run\n",
    )
    .unwrap();
    // Gates that judge changes need a committed baseline.
    for args in [
        &["add", "-f", "."][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let gal = |args: &[&str]| {
        Command::new(test_gal_exe())
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap()
    };
    let archive = gal(&[
        "finalize-check",
        ".dev/plans/closed.prompt.md",
        "--archive",
        "--run",
        "closed-run",
        "--source-worktree",
        repo.to_str().unwrap(),
        "--boundary",
        "pipeline-clean",
    ]);
    assert!(
        archive.status.success(),
        "{}",
        String::from_utf8_lossy(&archive.stderr)
    );
    let closed_evidence = gate_evidence_files(repo);

    let task = format!("T-{:02}", 1);
    for (gate, suffix, extra) in [
        ("planning-check", "md", None),
        ("refining-check", "md", None),
        ("prompt-check", "prompt.md", None),
        ("boundary-check", "prompt.md", Some(["--task", &task])),
        (
            "pipeline-converge-check",
            "prompt.md",
            Some(["--task", &task]),
        ),
        ("finalize-check", "prompt.md", None),
    ] {
        for (scope, captured) in [("closed", false), ("open", true)] {
            // The receipt path names the other plan, so it cannot decide the target.
            let other = if captured { "closed" } else { "open" };
            let receipt = format!(".dev/pipeline/{other}-{gate}/{gate}.receipt.md");
            let before = gate_evidence_files(repo);
            let target = format!(".dev/plans/{scope}.{suffix}");
            let mut args = vec![gate, &target, "--receipt", &receipt];
            args.extend(extra.iter().flatten());
            if gate == "finalize-check" {
                args.push("--hygiene-only");
            }
            let output = gal(&args);
            // Finalize refuses a closed target before it writes anything.
            assert_eq!(
                repo.join(&receipt).is_file(),
                captured || gate != "finalize-check",
                "{gate} {scope}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                gate_evidence_files(repo).len() > before.len(),
                captured,
                "{gate} {scope}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    // The quickfix lane has a fixed scope, whatever directory receives its receipt.
    let before = gate_evidence_files(repo);
    gal(&[
        "quickfix-check",
        "--receipt",
        ".dev/pipeline/closed/quickfix.receipt.md",
    ]);
    assert!(gate_evidence_files(repo).len() > before.len());
    let after = gate_evidence_files(repo);
    for (name, bytes) in &closed_evidence {
        assert_eq!(after.get(name), Some(bytes), "{name}");
    }
}
