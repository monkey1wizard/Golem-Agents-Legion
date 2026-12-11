#![cfg(windows)]

use sha2::{Digest, Sha256};
use std::fs;
use std::process::Command;

#[path = "common/mod.rs"]
mod common;

#[test]
fn ssh_smoke_writes_the_spec_target_and_fetches_the_same_receipt() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    let bin = root.path().join("bin");
    let home = root.path().join("home");
    let remote = root.path().join("remote");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote).unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args([
            "-c",
            "user.name=Smoke",
            "-c",
            "user.email=smoke@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture"
        ])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let shim_source = root.path().join("ssh.rs");
    fs::write(
        &shim_source,
        r##"
use std::{env, fs, io::{self, Read, Write}, path::PathBuf};
fn main() {
    let command = env::args().last().unwrap_or_default();
    let root = PathBuf::from(env::var_os("SMOKE_REMOTE_FIXTURE").unwrap());
    if command.contains("PARITY_OK") { println!("PARITY_OK"); }
    else if command.starts_with("command -v ") { println!("/usr/bin/codex"); }
    else if command.contains("cat -- ") {
        let target = fs::read_to_string(root.join("target")).unwrap();
        let relative = target.strip_prefix("/remote/checkout/").unwrap();
        if !command.contains(&format!("cat -- '{relative}'")) { std::process::exit(1); }
        io::stdout().write_all(&fs::read(root.join(relative)).unwrap()).unwrap();
    } else if command.contains("'codex'") && command.contains("mkdir --") {
        let mut spec = String::new();
        io::stdin().read_to_string(&mut spec).unwrap();
        let target = spec.split("Files: `").nth(1).unwrap().split('`').next().unwrap();
        let relative = target.strip_prefix("/remote/checkout/").unwrap();
        fs::write(root.join("target"), target).unwrap();
        let receipt = root.join(relative);
        fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        fs::write(receipt, fs::read(root.join("payload")).unwrap()).unwrap();
        println!("{{\"type\":\"turn.completed\"}}");
    } else { println!("fixture"); }
}
"##,
    )
    .unwrap();
    let ssh = bin.join("ssh.exe");
    assert!(Command::new("rustc")
        .args(["--edition", "2021"])
        .arg(&shim_source)
        .arg("-o")
        .arg(&ssh)
        .status()
        .unwrap()
        .success());
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    for (name, payload, expected_status) in [
        ("valid", &b"SMOKE_PASS\n"[..], "PASS"),
        ("footer", &b"SMOKE_PASS\nextra footer\n"[..], "NO_RECEIPT"),
        ("invalid-utf8", &b"SMOKE_PASS\n\xff"[..], "NO_RECEIPT"),
    ] {
        fs::write(remote.join("payload"), payload).unwrap();
        let report = repo.join(format!("smoke-output-{name}"));
        let output = common::gal_command!("doctor")
            .args([
                "--executor-smoke",
                "--transport",
                "ssh",
                "--ssh-target",
                "fixture",
                "--remote-workdir",
                "/remote/checkout",
                "--executor",
                "codex",
                "--strict",
                "--json",
                "--report-dir",
            ])
            .arg(&report)
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("PATH", std::env::join_paths(&paths).unwrap())
            .env("SMOKE_REMOTE_FIXTURE", &remote)
            .output()
            .unwrap();
        assert!(
            output.status.success() == (expected_status == "PASS"),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let row = &summary["rows"][0];
        assert_eq!(row["finalStatus"], expected_status);
        let receipt = fs::read(row["receiptPath"].as_str().unwrap()).unwrap();
        let target = fs::read_to_string(remote.join("target")).unwrap();
        let remote_receipt =
            fs::read(remote.join(target.strip_prefix("/remote/checkout/").unwrap())).unwrap();
        assert_eq!(receipt, remote_receipt);
        assert_eq!(Sha256::digest(&receipt), Sha256::digest(&remote_receipt));
        assert_eq!(receipt, payload);
    }
}
