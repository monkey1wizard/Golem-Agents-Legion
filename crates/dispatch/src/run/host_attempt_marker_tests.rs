#[test]
fn host_subagent_tier_attempt_marker_carries_resolved_values() {
    assert_eq!(
        super::host_attempt_marker("attempt-1", "standard", "sonnet", None),
        "HOST_SUBAGENT_ATTEMPT: attempt-1 tier=standard model=sonnet effort=none"
    );
}

#[test]
fn host_subagent_prior_standard_advisory_line_is_stable() {
    assert_eq!(
            super::host_attempt_advisory("attempt-1"),
            "HOST_SUBAGENT_ADVISORY: attempt-1 prior accepted attempt failed at standard tier, tier unchanged. Rerun with --tier deep --tier-reason <reason> to raise it"
        );
    assert!(super::host_attempt_advisory("attempt-1").contains("--tier deep --tier-reason"));
}

#[test]
fn host_subagent_prior_standard_advisory_emits_once_at_standard() {
    let lines = super::host_open_lines("attempt-1", "standard", "sonnet", None, true);
    let advisories = lines
        .iter()
        .filter(|line| line.starts_with("HOST_SUBAGENT_ADVISORY:"))
        .count();
    assert_eq!(advisories, 1);
    assert_eq!(
        lines,
        vec![
            super::host_attempt_marker("attempt-1", "standard", "sonnet", None),
            super::host_attempt_advisory("attempt-1"),
        ]
    );
}

#[test]
fn host_subagent_prior_standard_advisory_suppressed_at_deep_override() {
    let lines = super::host_open_lines("attempt-1", "deep", "opus", None, true);
    assert!(lines
        .iter()
        .all(|line| !line.starts_with("HOST_SUBAGENT_ADVISORY:")));
    assert_eq!(
        lines,
        vec![super::host_attempt_marker(
            "attempt-1",
            "deep",
            "opus",
            None
        )]
    );
}

#[test]
fn host_subagent_prior_standard_advisory_suppressed_at_light() {
    let lines = super::host_open_lines("attempt-1", "light", "haiku", None, true);
    assert!(lines
        .iter()
        .all(|line| !line.starts_with("HOST_SUBAGENT_ADVISORY:")));
    assert_eq!(
        lines,
        vec![super::host_attempt_marker(
            "attempt-1",
            "light",
            "haiku",
            None
        )]
    );
}

#[test]
fn host_subagent_open_emits_no_advisory_without_prior_standard() {
    let lines = super::host_open_lines("attempt-1", "light", "haiku", None, false);
    assert!(lines
        .iter()
        .all(|line| !line.starts_with("HOST_SUBAGENT_ADVISORY:")));
    assert_eq!(
        lines,
        vec![super::host_attempt_marker(
            "attempt-1",
            "light",
            "haiku",
            None
        )]
    );
}

#[test]
fn host_subagent_workdir_line_names_the_directory_for_the_subagent() {
    assert_eq!(
        super::host_workdir_line("attempt-1", std::path::Path::new("/work/tree")),
        "HOST_SUBAGENT_WORKDIR: attempt-1 /work/tree"
    );
}
