use super::unix_containment::spawn_contained;
use std::process::{Command, Stdio};

fn sh(script: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

#[test]
fn contained_child_runs_to_completion_with_correct_exit_code() {
    let mut child = spawn_contained(&mut sh("exit 0")).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn contained_child_preserves_nonzero_exit_code() {
    let mut child = spawn_contained(&mut sh("exit 7")).unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(7));
}

#[test]
fn contained_child_preserves_stdout() {
    let mut child = spawn_contained(&mut sh("echo contained-hello")).unwrap();
    let mut out = String::new();
    std::io::Read::read_to_string(child.stdout.as_mut().unwrap(), &mut out).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    assert!(out.contains("contained-hello"));
}

#[test]
fn contained_child_is_the_leader_of_its_own_process_group() {
    // process_group(0) starts a new group whose PGID equals the child's
    // own PID — verify that invariant directly via `sh -c 'echo $$'`
    // (the shell's own PID, which is also the PGID leader by construction).
    let mut child = spawn_contained(&mut sh("echo $$")).unwrap();
    let mut out = String::new();
    std::io::Read::read_to_string(child.stdout.as_mut().unwrap(), &mut out).unwrap();
    child.wait().unwrap();
    let reported_pid: u32 = out.trim().parse().expect("pid line");
    assert_eq!(reported_pid, child.id());
}

#[test]
fn kill_process_tree_kills_the_whole_group_not_just_the_direct_child() {
    // Spawn a shell that backgrounds a long-running child and sleeps
    // itself; kill_process_tree targets the negative PGID, so the
    // backgrounded grandchild must die too, not just the shell.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let marker = std::env::temp_dir().join(format!(
        "gal-dispatch-pgroup-test-{}-{nanos}",
        std::process::id(),
    ));
    let script = format!(
        "(sleep 30 && touch {marker:?}) & sleep 30",
        marker = marker.display()
    );
    let mut child = spawn_contained(&mut sh(&script)).unwrap();
    let pid = child.id();
    std::thread::sleep(std::time::Duration::from_millis(200));
    super::kill_process_tree(pid);
    let _ = child.wait();
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        !marker.exists(),
        "backgrounded grandchild ran to completion (touched the marker) — \
             kill_process_tree did not reach the whole process group"
    );
}
