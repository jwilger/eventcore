use std::sync::Arc;

use eventcore::StreamId;
use eventcore_types::EventStore;
use rand::seq::IndexedRandom;

use super::{execute_counting_retries, read_for_check};
use crate::config::{BackendChoice, StressConfig};
use crate::domain::{TransferEvent, TransferMoney, new_stream_id, test_amount};
use crate::metrics::MetricsReport;
use crate::runner::run_stress_with_correctness;

/// Runs the transfers scenario: each task moves one cent between two
/// different accounts picked at random from a pool of `num_accounts`, writing
/// to both streams in one command.
///
/// Each command may retry up to 20 times. The report counts every retry once,
/// even if the command ultimately fails. Across all account streams, the
/// credit and debit counts must each match the number of successful transfers,
/// and the amounts must sum to a net balance of zero.
pub async fn run(
    config: &StressConfig,
    num_accounts: u32,
) -> Result<MetricsReport, Box<dyn std::error::Error>> {
    Ok(match config.backend {
        BackendChoice::Memory => {
            let store = Arc::new(eventcore_memory::InMemoryEventStore::new());
            run_inner(config, store, num_accounts).await
        }
        BackendChoice::Sqlite => {
            let store = Arc::new(
                eventcore_sqlite::SqliteEventStore::in_memory()
                    .expect("failed to create SQLite store"),
            );
            store.migrate().await.expect("SQLite migration failed");
            run_inner(config, store, num_accounts).await
        }
        BackendChoice::Postgres => {
            let config = config.clone();
            crate::backends::run_postgres(
                sqlx::postgres::PgPoolOptions::new(),
                move |store| async move { run_inner(&config, store, num_accounts).await },
            )
            .await?
        }
    })
}

async fn run_inner<S>(config: &StressConfig, store: Arc<S>, num_accounts: u32) -> MetricsReport
where
    S: EventStore + Sync + Send + 'static,
{
    let accounts: Arc<[StreamId]> = (0..num_accounts).map(|_| new_stream_id()).collect();
    let store_ref = Arc::clone(&store);
    let accounts_ref = Arc::clone(&accounts);

    run_stress_with_correctness(
        config,
        "Transfers (multi-stream)",
        move |_task_idx| {
            let store = Arc::clone(&store_ref);
            let [from, to] = accounts_ref
                .sample_array(&mut rand::rng())
                .expect("at least two accounts");
            let cmd = TransferMoney {
                from,
                to,
                amount: test_amount(1),
            };
            async move { execute_counting_retries(store.as_ref(), cmd).await }
        },
        move |successes| async move {
            check_transfers(store.as_ref(), &accounts, successes, &config.backend).await
        },
    )
    .await
}

async fn check_transfers(
    store: &impl EventStore,
    accounts: &[StreamId],
    successes: u64,
    backend: &BackendChoice,
) -> bool {
    let mut credits = 0u64;
    let mut debits = 0u64;
    let mut total_balance = 0i64;
    for account_id in accounts {
        let events = match read_for_check::<TransferEvent>(store, account_id.clone()).await {
            Ok(events) => events,
            Err(e) => {
                let detail = crate::backends::error_detail(backend, e);
                eprintln!("Failed to read stream {account_id} for correctness: {detail}");
                return false;
            }
        };
        for event in events {
            match event {
                TransferEvent::Credited { amount, .. } => {
                    credits += 1;
                    let cents: u16 = amount.into();
                    total_balance += i64::from(cents);
                }
                TransferEvent::Debited { amount, .. } => {
                    debits += 1;
                    let cents: u16 = amount.into();
                    total_balance -= i64::from(cents);
                }
            }
        }
    }

    if credits != successes || debits != successes || total_balance != 0 {
        eprintln!(
            "CORRECTNESS FAILURE: {successes} successful transfers, {credits} credits, {debits} debits, net balance = {total_balance}"
        );
        return false;
    }
    true
}

#[cfg(test)]
#[path = "transfers.test.rs"]
mod tests;
