use std::sync::Arc;

use eventcore_types::EventStore;

use super::{execute_counting_retries, read_for_check};
use crate::config::{BackendChoice, StressConfig};
use crate::domain::{BankAccountEvent, Deposit, new_stream_id, test_amount};
use crate::metrics::MetricsReport;
use crate::runner::run_stress_with_correctness;

/// Runs the contention scenario: every task deposits one cent to the same
/// stream.
///
/// Each command may retry up to 20 times. The report counts every retry once,
/// even if the command ultimately fails. After the run, the stream's event
/// count must match the number of successful commands.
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
    let stream = new_stream_id();
    let deposit = Deposit {
        account_id: stream.clone(),
        amount: test_amount(1),
    };
    let store_ref = Arc::clone(&store);

    run_stress_with_correctness(
        config,
        "Contention (single-stream)",
        move |_task_idx| {
            let store = Arc::clone(&store_ref);
            let cmd = deposit.clone();
            async move { execute_counting_retries(store.as_ref(), cmd).await }
        },
        move |successes| async move {
            let events = match read_for_check::<BankAccountEvent>(store.as_ref(), stream).await {
                Ok(events) => events,
                Err(e) => {
                    let detail = crate::backends::error_detail(&config.backend, e);
                    eprintln!("Failed to read stream for correctness check: {detail}");
                    return false;
                }
            };
            let event_count = events.len() as u64;
            if event_count != successes {
                eprintln!("CORRECTNESS FAILURE: expected {successes} events, found {event_count}");
                return false;
            }
            true
        },
    )
    .await
}

#[cfg(test)]
#[path = "contention.test.rs"]
mod tests;
