use std::sync::Arc;

use super::run_inner;
use crate::scenarios::test_support::{OverlappingRetries, two_workers};

#[tokio::test]
async fn counts_each_retry_once_across_overlapping_success_and_failure() {
    let store = Arc::new(OverlappingRetries::new(1));
    let report = run_inner(&two_workers(), store).await;

    assert_eq!(report.metrics.successes, 1);
    assert_eq!(report.metrics.errors, 1);
    assert_eq!(report.metrics.retries, 2);
    assert_eq!(report.correctness_passed, Some(true));
}
