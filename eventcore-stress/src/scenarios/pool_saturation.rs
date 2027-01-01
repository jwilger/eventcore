use std::sync::Arc;
use std::time::Duration;

use eventcore::{RetryPolicy, execute};
use sqlx::postgres::PgPoolOptions;

use crate::config::{BackendChoice, StressConfig};
use crate::domain::{Deposit, new_stream_id, test_amount};
use crate::metrics::MetricsReport;
use crate::runner::{OperationResult, run_stress};

/// Runs the requested tasks (standalone default 100) through a PostgreSQL
/// pool limited to 5 connections with a 5 second acquire timeout. Each
/// command writes to a new stream and may retry up to 3 times. Timeouts
/// count as errors; all workers must finish and some command must succeed.
///
/// Returns `Ok(None)` if the backend is not PostgreSQL, or an error if setup or cleanup fails.
pub async fn run(
    config: &StressConfig,
) -> Result<Option<MetricsReport>, Box<dyn std::error::Error>> {
    match config.backend {
        BackendChoice::Postgres => {}
        _ => {
            println!("Pool saturation scenario is postgres-only. Skipping.");
            return Ok(None);
        }
    }

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(5));
    let config = config.clone();
    crate::backends::run_postgres(pool, move |store| run_inner(config, store))
        .await
        .map(Some)
}

async fn run_inner(
    config: StressConfig,
    store: Arc<eventcore_postgres::PostgresEventStore>,
) -> MetricsReport {
    run_stress(
        &config,
        &format!(
            "Pool Saturation (postgres, 5 conns x {} tasks)",
            config.concurrency
        ),
        move |_task_idx| {
            let store = Arc::clone(&store);
            async move {
                let account_id = new_stream_id();
                let cmd = Deposit {
                    account_id,
                    amount: test_amount(1),
                };
                // Use a modest retry policy since pool timeouts are expected
                let policy = RetryPolicy::new().max_retries(3);
                let result = execute(store.as_ref(), cmd, policy).await;
                OperationResult {
                    success: result.is_ok(),
                    retries: 0,
                }
            }
        },
    )
    .await
}
