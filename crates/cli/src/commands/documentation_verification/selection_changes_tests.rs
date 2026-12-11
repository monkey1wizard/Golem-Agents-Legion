use super::*;

#[test]
fn selection_binding_carries_the_digest_of_the_changes() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.path().join("a.txt"), "one\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    git(&["tag", "base"]);
    std::fs::write(repo.path().join("a.txt"), "two\n").unwrap();
    git(&["commit", "-qam", "edit"]);
    let edited = changes_digest(repo.path(), "base", "HEAD").unwrap();
    git(&["mv", "a.txt", "b.txt"]);
    git(&["commit", "-qm", "rename"]);
    let renamed = changes_digest(repo.path(), "base", "HEAD").unwrap();
    assert_ne!(edited, renamed);
    assert!(changes_digest(repo.path(), "absent", "HEAD").is_none());

    let selection = FinalizeVerificationSelection {
        route: "program".into(),
        reason: String::new(),
        diff_base: None,
        integration_branch: "main".into(),
        head: None,
        tree: None,
        changes_sha256: Some(renamed.clone()),
        contract_sha256: String::new(),
        commands: Vec::new(),
        documentation_commands: Vec::new(),
        test_blocker: None,
        full_suite: None,
        test_units: None,
        round: None,
        test_stop: None,
    };
    let binding: Value = serde_json::from_str(&selection.binding()).unwrap();
    assert_eq!(binding["changes_sha256"], renamed.as_str());
}
