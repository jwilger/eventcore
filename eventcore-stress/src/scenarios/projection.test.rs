use super::*;

fn two_streams() -> (Writes, Projected) {
    let deposits = HashMap::from([(new_stream_id(), 2), (new_stream_id(), 2)]);
    let projected = Projected {
        applied: 4,
        balances: deposits.clone(),
    };
    (
        Writes {
            deposits,
            errors: 0,
        },
        projected,
    )
}

fn check(writes: &Writes, projected: &Projected) -> MetricsReport {
    report(
        &config(2, Some(2)),
        writes,
        projected,
        Ok(()),
        Duration::ZERO,
    )
}

#[test]
fn applied_events_are_counted_independently_of_the_amount() {
    let mut projector = BalanceTrackingProjector::new();
    let account_id = new_stream_id();
    projector
        .apply(
            BankAccountEvent::MoneyDeposited {
                account_id: account_id.clone(),
                amount: test_amount(2),
            },
            StreamPosition::new(uuid::Uuid::now_v7()),
            &mut (),
        )
        .unwrap();
    let projected = projector.projected.lock().unwrap();
    assert_eq!(projected.balances[&account_id], 2);
    assert_eq!(projected.applied, 1);
}

#[test]
fn truncated_projection_reports_only_applied_events_even_if_every_stream_is_present() {
    let (writes, mut projected) = two_streams();
    projected.applied = 3;
    *projected.balances.values_mut().next().unwrap() = 1;
    let result = check(&writes, &projected);
    assert_eq!(result.metrics.successes, 3);
    assert_eq!(result.correctness_passed, Some(false));
}

#[test]
fn redistributing_deposits_between_streams_cannot_pass_with_the_right_total() {
    let (writes, mut projected) = two_streams();
    let mut balances = projected.balances.values_mut();
    *balances.next().unwrap() = 1;
    *balances.next().unwrap() = 3;
    let result = check(&writes, &projected);
    assert_eq!(result.correctness_passed, Some(false));
}

#[test]
fn matching_balances_do_not_excuse_missing_applications_or_incomplete_setup() {
    let (writes, mut projected) = two_streams();
    for (tasks, iterations, applied) in [(2, 2, 3), (3, 2, 4), (2, 3, 4)] {
        projected.applied = applied;
        let result = report(
            &config(tasks, Some(iterations)),
            &writes,
            &projected,
            Ok(()),
            Duration::ZERO,
        );
        assert_eq!(result.correctness_passed, Some(false));
    }
}

#[test]
fn a_projection_error_after_the_last_apply_still_fails() {
    let (writes, projected) = two_streams();
    let failure = Err(eventcore::ProjectionError::Failed(
        "checkpoint failed".into(),
    ));
    let result = report(
        &config(2, Some(2)),
        &writes,
        &projected,
        failure,
        Duration::from_secs(2),
    );
    let output = result.to_string();
    assert!(output.contains("Total ops:    4\n"), "{output}");
    assert!(output.contains("Throughput:   2 ops/sec"), "{output}");
    assert!(output.contains("Errors:       1\n"), "{output}");
    assert_eq!(result.metrics.successes, 4);
    assert_eq!(result.metrics.errors, 1);
    assert_eq!(result.correctness_passed, Some(false));
}

#[tokio::test]
async fn failed_deposits_are_counted_even_when_the_projection_also_fails() {
    let store = Arc::new(eventcore_sqlite::SqliteEventStore::in_memory().unwrap());
    // With no migrations, neither deposit nor checkpoint load can succeed.
    let mut config = config(1, Some(2));
    config.backend = BackendChoice::Sqlite;
    let result = run_inner(&config, store).await;
    assert_eq!(result.metrics.successes, 0);
    assert_eq!(result.metrics.errors, 3);
    let output = result.to_string();
    assert!(output.contains("Throughput:   0 ops/sec"), "{output}");
    assert!(output.contains("Errors:       3\n"), "{output}");
    assert_eq!(result.correctness_passed, Some(false));
}

#[tokio::test]
async fn joined_writer_panic_after_successful_deposits_is_not_silent() {
    let (expected, projected) = two_streams();
    let mut writers = JoinSet::new();
    let mut counts = Vec::new();
    for (index, stream) in expected.deposits.keys().enumerate() {
        let deposits = Arc::new(AtomicU64::new(0));
        counts.push((stream.clone(), Arc::clone(&deposits)));
        writers.spawn(async move {
            deposits.store(2, Ordering::Relaxed);
            assert_ne!(index, 0, "writer panic");
        });
    }
    // A stream that never received a deposit must not count as written.
    counts.push((new_stream_id(), Arc::new(AtomicU64::new(0))));
    let writes = finish_writes(writers, counts, &AtomicU64::new(0)).await;
    assert_eq!(writes.deposits, expected.deposits);
    let result = check(&writes, &projected);
    assert_eq!(result.metrics.successes, 4);
    assert_eq!(result.metrics.errors, 1);
    assert_eq!(result.correctness_passed, Some(false));
}

fn config(concurrency: u32, iterations: Option<u64>) -> StressConfig {
    StressConfig {
        backend: BackendChoice::Memory,
        concurrency,
        duration: None,
        iterations,
    }
}

#[tokio::test]
async fn one_iteration_means_one_event_per_writer() {
    let report = run(&config(2, Some(1))).await.unwrap();
    assert_eq!(report.metrics.successes, 2);
    assert_eq!(report.correctness_passed, Some(true));
}

#[tokio::test]
async fn default_writes_one_hundred_per_writer_across_projection_pages() {
    let report = run(&config(11, None)).await.unwrap();
    assert_eq!(report.metrics.successes, 1100);
    assert_eq!(report.correctness_passed, Some(true));
}

#[tokio::test]
async fn more_than_two_hundred_writers_can_fill_multiple_pages() {
    let report = run(&config(201, Some(6))).await.unwrap();
    assert_eq!(report.metrics.successes, 1206);
    assert_eq!(report.metrics.errors, 0);
    assert_eq!(report.correctness_passed, Some(true));
}

#[tokio::test]
async fn empty_workload_cannot_pass() {
    for config in [config(0, Some(1)), config(1, Some(0))] {
        let report = run(&config).await.unwrap();
        assert_eq!(report.metrics.successes, 0);
        assert_eq!(report.correctness_passed, Some(false));
    }
}
