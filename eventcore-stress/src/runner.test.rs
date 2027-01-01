use super::*;
use crate::config::BackendChoice;

#[tokio::test]
async fn a_panicking_worker_cannot_be_hidden_by_a_successful_sibling() {
    let report = run_stress_with_correctness(
        &StressConfig {
            backend: BackendChoice::Memory,
            concurrency: 2,
            iterations: Some(2),
            duration: None,
        },
        "partial",
        |index| async move {
            assert_ne!(index, 0, "worker crashed");
            OperationResult {
                success: true,
                retries: 1,
            }
        },
        |_| async { true },
    )
    .await;
    assert_eq!(report.metrics.successes, 1);
    assert_eq!(report.metrics.retries, 1);
    assert_eq!(report.correctness_passed, Some(false));
}

#[tokio::test]
async fn a_failed_invariant_overrides_successful_operations() {
    let report = run_stress_with_correctness(
        &StressConfig {
            backend: BackendChoice::Memory,
            concurrency: 2,
            iterations: Some(3),
            duration: None,
        },
        "lost write",
        |_| async {
            OperationResult {
                success: true,
                retries: 0,
            }
        },
        |count| async move {
            assert_eq!(count, 3);
            false
        },
    )
    .await;
    assert_eq!(report.correctness_passed, Some(false));
}

#[tokio::test]
async fn no_successes_cannot_pass_a_vacuous_correctness_check() {
    let report = run_stress_with_correctness(
        &StressConfig {
            backend: BackendChoice::Memory,
            concurrency: 2,
            iterations: Some(3),
            duration: None,
        },
        "unavailable",
        |_| async {
            OperationResult {
                success: false,
                retries: 2,
            }
        },
        |_| async { true },
    )
    .await;
    assert_eq!(report.metrics.errors, 3);
    assert_eq!(report.metrics.total(), 3);
    assert_eq!(report.metrics.throughput(std::time::Duration::ZERO), 0.0);
    assert_eq!(
        report.metrics.throughput(std::time::Duration::from_secs(2)),
        1.5
    );
    assert_eq!(report.metrics.retries, 6);
    assert_eq!(report.correctness_passed, Some(false));
}
