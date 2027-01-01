use std::sync::Arc;

use eventcore::{RetryPolicy, execute};
use eventcore_types::EventStore;

use crate::config::{BackendChoice, StressConfig};
use crate::domain::{Deposit, new_stream_id, test_amount};
use crate::metrics::MetricsReport;
use crate::runner::{OperationResult, run_stress};

/// Runs the throughput scenario: each task deposits to a stream of its own,
/// so no two commands conflict.
///
/// The result measures the cost of `execute` and an append without
/// contention. The scenario passes if at least one command succeeded.
pub async fn run(config: &StressConfig) -> Result<MetricsReport, Box<dyn std::error::Error>> {
    Ok(match config.backend {
        BackendChoice::Memory => {
            let store = Arc::new(eventcore_memory::InMemoryEventStore::new());
            run_inner(config, store).await
        }
        BackendChoice::Sqlite => {
            let store = Arc::new(
                eventcore_sqlite::SqliteEventStore::in_memory()
                    .expect("failed to create SQLite store"),
            );
            store.migrate().await.expect("SQLite migration failed");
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

async fn run_inner<S>(config: &StressConfig, store: Arc<S>) -> MetricsReport
where
    S: EventStore + Sync + Send + 'static,
{
    // Pre-create a unique stream ID per task
    let concurrency = config.concurrency;
    let streams: Arc<Vec<_>> = Arc::new((0..concurrency).map(|_| new_stream_id()).collect());

    run_stress(config, "Throughput (per-task streams)", move |task_idx| {
        let store = Arc::clone(&store);
        let streams = Arc::clone(&streams);
        async move {
            let account_id = streams[task_idx as usize].clone();
            let cmd = Deposit {
                account_id,
                amount: test_amount(1),
            };
            let result = execute(store.as_ref(), cmd, RetryPolicy::new()).await;
            OperationResult {
                success: result.is_ok(),
                retries: 0,
            }
        }
    })
    .await
}
