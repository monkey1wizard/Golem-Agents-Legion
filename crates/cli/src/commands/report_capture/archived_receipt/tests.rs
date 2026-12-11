use super::*;

fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit(root: &Path, message: &str) -> String {
    git(root, &["commit", "-q", "--allow-empty", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

#[test]
fn latest_head_picks_the_only_candidate_and_the_strict_descendant() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q"]);
    let first = commit(repo.path(), "first");
    let second = commit(repo.path(), "second");
    let third = commit(repo.path(), "third");
    assert_eq!(latest_head(repo.path(), &[&first]), Some(0));
    assert_eq!(
        latest_head(repo.path(), &[&first, &third, &second]),
        Some(1)
    );
    assert_eq!(latest_head(repo.path(), &[&third, &first]), Some(0));
}

#[test]
fn latest_head_refuses_equal_or_unrelated_heads() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q"]);
    let base = commit(repo.path(), "base");
    git(repo.path(), &["checkout", "-q", "-b", "side"]);
    let side = commit(repo.path(), "side");
    git(repo.path(), &["checkout", "-q", "-"]);
    let main = commit(repo.path(), "main");
    assert_eq!(latest_head(repo.path(), &[&base, &base]), None);
    assert_eq!(latest_head(repo.path(), &[&side, &main]), None);
    assert_eq!(latest_head(repo.path(), &[&base, &side, &main]), None);
}
