use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use eventcore::{ProjectionConfig, ProjectionError, RetryPolicy, execute, run_projection};
use eventcore_types::{EventStore, Projector, StreamId, StreamPosition};
use tokio::task::JoinSet;

use crate::config::{BackendChoice, StressConfig};
use crate::domain::{BankAccountEvent, Deposit, new_stream_id, test_amount};
use crate::metrics::{MetricsReport, StressMetrics};

#[cfg(test)]
#[path = "projection.test.rs"]
mod tests;

struct Writes {
    deposits: HashMap<StreamId, u64>,
    errors: u64,
}

#[derive(Default)]
struct Projected {
    applied: u64,
    balances: HashMap<StreamId, u64>,
}

/// Counts applications independently of the balances so that even equal
/// balances cannot hide a missing or duplicate application in the total.
/// Each run has a unique name because PostgreSQL leadership locks span schemas.
pub struct BalanceTrackingProjector {
    name: String,
    projected: Arc<Mutex<Projected>>,
}

impl BalanceTrackingProjector {
    fn new() -> Self {
        Self {
            name: format!("eventcore-stress-{}", uuid::Uuid::new_v4()),
            projected: Arc::default(),
        }
    }
}

impl Projector for BalanceTrackingProjector {
    type Event = BankAccountEvent;
    type Error = Infallible;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        let mut projected = self.projected.lock().expect("lock poisoned in projector");
        match event {
            BankAccountEvent::MoneyDeposited { account_id, amount } => {
                *projected.balances.entry(account_id).or_default() += u64::from(u16::from(amount));
            }
            BankAccountEvent::MoneyWithdrawn { account_id, amount } => {
                let balance = projected.balances.entry(account_id).or_default();
                *balance = balance.saturating_sub(u64::from(u16::from(amount)));
            }
        }
        projected.applied += 1;
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }
}

/// Writes one-cent deposits to one fresh stream per task, then times a batch
/// projection that drains all available pages. Each task attempts exactly
/// `config.iterations` deposits (default 100), independent of duration.
///
/// Successes count events actually applied. Errors count failed deposits,
/// failed writer tasks and a failed projection run. Latencies are not sampled.
/// A pass requires a nonempty, complete write phase, no errors, the same number
/// of applications as successful deposits and exactly the expected balance on
/// every stream. A fresh store prevents unrelated events from entering the run.
///
/// # Errors
/// Returns an error if the backend cannot be prepared or cleaned up.
pub async fn run(config: &StressConfig) -> Result<MetricsReport, Box<dyn std::error::Error>> {
    Ok(match config.backend {
        BackendChoice::Memory => {
            let store = Arc::new(eventcore_memory::InMemoryEventStore::new());
            run_inner(config, store).await
        }
        BackendChoice::Sqlite => {
            let store = Arc::new(eventcore_sqlite::SqliteEventStore::in_memory()?);
            store.migrate().await?;
            run_inner(config, store).await
        }
        BackendChoice::Postgres => {
            let config = config.clone();
            crate::backends::run_postgres(
                sqlx::postgres::PgPoolOptions::new(),
                move |store| async move { run_inner(&config, store).await },
            )
            .await?
        }
    })
}

fn writes_per_task(config: &StressConfig) -> u64 {
    config.iterations.unwrap_or(100)
}

async fn run_inner<S>(config: &StressConfig, store: Arc<S>) -> MetricsReport
where
    S: EventStore
        + eventcore_types::EventReader
        + eventcore_types::CheckpointStore
        + eventcore_types::ProjectorCoordinator
        + Sync
        + Send
        + 'static,
    <S as eventcore_types::EventReader>::Error: std::fmt::Display,
    <S as eventcore_types::CheckpointStore>::Error: std::fmt::Debug,
    <S as eventcore_types::ProjectorCoordinator>::Error:
        std::fmt::Debug + std::error::Error + Send + Sync + 'static,
{
    println!("Phase 1: Writing events...");
    let iterations = writes_per_task(config);
    let mut writers = JoinSet::new();
    let mut counts = Vec::new();
    let errors = Arc::new(AtomicU64::new(0));
    let first_error = Arc::new(Once::new());
    for _ in 0..config.concurrency {
        let store = Arc::clone(&store);
        let backend = config.backend.clone();
        let errors = Arc::clone(&errors);
        let first_error = Arc::clone(&first_error);
        let account_id = new_stream_id();
        // Preserve partial progress on panic without locking across writers.
        let deposits = Arc::new(AtomicU64::new(0));
        counts.push((account_id.clone(), Arc::clone(&deposits)));
        writers.spawn(async move {
            let cmd = Deposit {
                account_id,
                amount: test_amount(1),
            };
            for _ in 0..iterations {
                match execute(store.as_ref(), cmd.clone(), RetryPolicy::new()).await {
                    Ok(_) => {
                        deposits.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                        first_error.call_once(|| {
                            let detail = crate::backends::error_detail(&backend, error);
                            eprintln!("Deposit failed for {}: {detail}", cmd.account_id);
                        });
                    }
                }
            }
        });
    }
    let writes = finish_writes(writers, counts, &errors).await;
    println!(
        "Phase 1 complete: {} events written across {} streams",
        writes.deposits.values().sum::<u64>(),
        writes.deposits.len()
    );

    println!("Phase 2: Running projection catch-up...");
    let projector = BalanceTrackingProjector::new();
    let projected = Arc::clone(&projector.projected);
    let start = Instant::now();
    let result = run_projection(projector, store.as_ref(), ProjectionConfig::default()).await;
    let elapsed = start.elapsed();
    let projected = projected.lock().expect("projector lock poisoned");
    report(config, &writes, &projected, result, elapsed)
}

async fn finish_writes(
    mut writers: JoinSet<()>,
    counts: Vec<(StreamId, Arc<AtomicU64>)>,
    errors: &AtomicU64,
) -> Writes {
    let mut failed_tasks = 0;
    while let Some(result) = writers.join_next().await {
        if result.is_err() {
            eprintln!("Projection writer task did not finish");
            failed_tasks += 1;
        }
    }
    let deposits = counts
        .into_iter()
        .map(|(stream, count)| (stream, count.load(Ordering::Relaxed)))
        .filter(|(_, count)| *count > 0)
        .collect();
    Writes {
        deposits,
        errors: errors.load(Ordering::Relaxed) + failed_tasks,
    }
}

fn report(
    config: &StressConfig,
    writes: &Writes,
    projected: &Projected,
    result: Result<(), ProjectionError>,
    elapsed: Duration,
) -> MetricsReport {
    let metrics = StressMetrics::projection(
        projected.applied,
        writes.errors + u64::from(result.is_err()),
    );
    if let Err(error) = result {
        let detail = crate::backends::error_detail(&config.backend, error);
        eprintln!("Projection failed: {detail}");
    }

    let written = writes.deposits.values().sum::<u64>();
    let complete = written > 0
        && writes.deposits.len() == config.concurrency as usize
        && writes
            .deposits
            .values()
            .all(|&count| count == writes_per_task(config));
    let matches = projected.applied == written && projected.balances == writes.deposits;
    let passed = complete && matches && metrics.errors == 0;
    if !passed {
        eprintln!(
            "CORRECTNESS FAILURE: complete write workload: {complete}; applied count and balances match deposits: {matches}; errors: {}",
            metrics.errors
        );
    }

    let events_per_sec = metrics.throughput(elapsed);
    println!(
        "Phase 2 complete: projected {} events in {:.2}s ({events_per_sec:.0} events/sec)",
        projected.applied,
        elapsed.as_secs_f64()
    );
    MetricsReport {
        scenario_name: "Projection (catch-up)".to_string(),
        backend: config.backend.to_string(),
        concurrency: config.concurrency,
        elapsed,
        correctness_passed: Some(passed),
        metrics,
    }
}
