use super::*;

fn route() -> SelectedRoute {
    SelectedRoute::Route(RouteEntry {
        executor: "test".into(),
        model: "test-model".into(),
        ssh_target: None,
        remote_workdir: None,
        effort: None,
        timeout_secs: None,
    })
}

#[test]
fn resolve_dispatch_mode_absent_route_selects_text_without_host() {
    assert_eq!(
        resolve_dispatch_mode(Phase::Implement, &SelectedRoute::Absent, None, None),
        Ok(DispatchMode::Text)
    );
}

#[test]
fn resolve_dispatch_mode_absent_route_selects_host_for_pinned_host() {
    assert_eq!(
        resolve_dispatch_mode(
            Phase::Implement,
            &SelectedRoute::Absent,
            None,
            Some("claude")
        ),
        Ok(DispatchMode::HostSubagent)
    );
}

#[test]
fn resolve_dispatch_mode_host_request_overrides_present_route() {
    assert_eq!(
        resolve_dispatch_mode(
            Phase::Implement,
            &route(),
            Some(DispatchMode::HostSubagent),
            None
        ),
        Ok(DispatchMode::HostSubagent)
    );
}

#[test]
fn resolve_dispatch_mode_present_route_defaults_to_routed() {
    assert_eq!(
        resolve_dispatch_mode(Phase::Implement, &route(), None, Some("codex")),
        Ok(DispatchMode::Routed)
    );
}

#[test]
fn resolve_dispatch_mode_finalize_review_host_pin_wins_over_route() {
    assert_eq!(
        resolve_dispatch_mode(
            Phase::FinalizeReview,
            &route(),
            Some(DispatchMode::HostSubagent),
            None
        ),
        Ok(DispatchMode::HostSubagent)
    );
}

#[test]
fn resolve_dispatch_mode_finalize_review_routed_pin_with_host_is_text() {
    assert_eq!(
        resolve_dispatch_mode(
            Phase::FinalizeReview,
            &SelectedRoute::Absent,
            Some(DispatchMode::Routed),
            Some("claude")
        ),
        Ok(DispatchMode::Text)
    );
}

#[test]
fn resolve_dispatch_mode_finalize_review_routed_pin_with_valid_route_stays_routed() {
    assert_eq!(
        resolve_dispatch_mode(
            Phase::FinalizeReview,
            &route(),
            Some(DispatchMode::Routed),
            Some("claude")
        ),
        Ok(DispatchMode::Routed)
    );
}

#[test]
fn resolve_dispatch_mode_invalid_route_wins_over_host_request() {
    assert!(resolve_dispatch_mode(
        Phase::Implement,
        &SelectedRoute::Invalid("bad".into()),
        Some(DispatchMode::HostSubagent),
        Some("codex")
    )
    .is_err());
}
