use super::windows_containment::{close_job, spawn_contained};
use std::process::{Command, Stdio};

fn cmd(args: &[&str]) -> Command {
    let mut c = Command::new("cmd");
    c.arg("/C")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

#[test]
fn contained_child_runs_to_completion_with_correct_exit_code() {
    let (mut child, job) = spawn_contained(&mut cmd(&["exit", "0"])).unwrap();
    let status = child.wait().unwrap();
    close_job(job);
    assert!(status.success());
}

#[test]
fn contained_child_preserves_nonzero_exit_code() {
    let (mut child, job) = spawn_contained(&mut cmd(&["exit", "7"])).unwrap();
    let status = child.wait().unwrap();
    close_job(job);
    assert_eq!(status.code(), Some(7));
}

#[test]
fn contained_child_preserves_stdout() {
    let (mut child, job) = spawn_contained(&mut cmd(&["echo", "contained-hello"])).unwrap();
    let mut out = String::new();
    std::io::Read::read_to_string(child.stdout.as_mut().unwrap(), &mut out).unwrap();
    let status = child.wait().unwrap();
    close_job(job);
    assert!(status.success());
    assert!(out.contains("contained-hello"));
}

#[test]
fn spawn_failure_on_nonexistent_executable_returns_err_and_leaves_no_child() {
    let mut c = Command::new("gal-dispatch-nonexistent-executable-xyz-12345");
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    assert!(spawn_contained(&mut c).is_err());
}
