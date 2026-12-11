use super::*;

fn run(fault: u8, reject: bool) -> RegressionProcessResult {
    REGRESSION_FAULT.with(|value| value.set(fault));
    REGRESSION_REACHED.with(|value| value.set(0));
    let dir = tempfile::tempdir().unwrap();
    let stdout = std::fs::File::create(dir.path().join("out")).unwrap();
    let stderr = std::fs::File::create(dir.path().join("err")).unwrap();
    let args = vec!["test".to_owned(), "--help".to_owned()];
    let request = RegressionProcessRequest::new(dir.path(), &args, &stdout, &stderr);
    let result = run_contained_regression(&request, &mut |_| {
        if reject {
            Err(std::io::Error::other("rejected"))
        } else {
            Ok(())
        }
    });
    assert_eq!(REGRESSION_REACHED.with(|value| value.get()) & fault, fault);
    if fault == 16 {
        assert!(std::fs::read(dir.path().join("out")).unwrap().is_empty());
    }
    REGRESSION_FAULT.with(|value| value.set(0));
    result
}

#[test]
fn wait_failure_retains_identity() {
    let result = run(4, false);
    assert!(result.process().is_some());
    assert_eq!(
        result.outcome().failure_stage(),
        Some(RegressionFailureStage::Wait)
    );
}

#[test]
fn cleanup_uncertainty_retains_identity() {
    let result = run(8, true);
    assert!(result.process().is_some());
    assert_eq!(
        result.outcome().failure_stage(),
        Some(RegressionFailureStage::Cleanup)
    );
}

#[test]
fn wait_and_cleanup_uncertainty_retains_identity() {
    let result = run(4 | 8, false);
    assert!(result.process().is_some());
    assert_eq!(
        result.outcome().failure_stage(),
        Some(RegressionFailureStage::Cleanup)
    );
}

#[cfg(unix)]
#[test]
fn test_time_unix_custody_failure_retains_identity() {
    let dir = tempfile::tempdir().unwrap();
    let stdout = std::fs::File::create(dir.path().join("out")).unwrap();
    let stderr = std::fs::File::create(dir.path().join("err")).unwrap();
    let executable = std::env::current_exe().unwrap();
    let digest = format!("{:x}", Sha256::digest(std::fs::read(&executable).unwrap()));
    let args = vec!["--help".to_owned()];
    let environment: Vec<_> = std::env::vars_os().collect();
    let start = Instant::now();
    let request = RegressionProcessRequest::new(dir.path(), &args, &stdout, &stderr)
        .with_program(&executable, &digest)
        .with_environment(&environment)
        .with_deadlines(
            start,
            start + Duration::from_secs(2),
            start + Duration::from_secs(4),
        );
    for (fault, stage) in [
        (32, RegressionFailureStage::Cleanup),
        (4, RegressionFailureStage::Wait),
        (8, RegressionFailureStage::Cleanup),
    ] {
        REGRESSION_FAULT.with(|value| value.set(fault));
        let result = run_contained_regression(&request, &mut |_| Ok(()));
        REGRESSION_FAULT.with(|value| value.set(0));
        assert!(result.process().is_some());
        assert_eq!(result.outcome().failure_stage(), Some(stage));
        assert!(result.outcome().exit_code().is_none());
    }
}

#[cfg(windows)]
#[test]
fn pre_resume_cancellation_retains_identity_without_running() {
    let result = run(16, false);
    assert!(result.process().is_some());
    assert_eq!(
        result.outcome().termination_reason(),
        Some(RegressionTerminationReason::Cancelled)
    );
}

#[cfg(windows)]
#[test]
fn suspended_child_failures_retain_identity() {
    for stage in [1, 2] {
        let result = run(stage, false);
        assert!(result.process().is_some());
        assert!(result.outcome().is_not_started());
    }
}
