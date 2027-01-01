//! End-to-end test proving the demo's public API works against the real
//! PostgreSQL backend, not just the in-memory store.
//!
//! Connects to the shared docker-compose Postgres (configurable via
//! `POSTGRES_HOST`/`POSTGRES_PORT`, defaulting to `localhost:5433`). Stream ids
//! are freshly generated per run so the test is isolated from prior runs that
//! share the same database. The CLI runs twice in its own fresh schema.
//!
//! Run locally with `docker-compose up -d` first; CI provides Postgres as a
//! service container.

use std::env;
use std::process::Command;
use std::sync::{Arc, Mutex};

use eventcore::postgres::PostgresEventStore;
use eventcore::{ProjectionConfig, RetryPolicy, execute, run_projection};
use eventcore_demo::{
    AccountHolder, Deposit, MoneyAmount, OpenAccount, TransactionHistory,
    TransactionHistoryProjector, Transfer, new_account_id,
};

fn connection_string() -> String {
    let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".to_string());
    let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".to_string());
    format!("postgres://postgres:postgres@{host}:{port}/postgres")
}

async fn connect() -> PostgresEventStore {
    let store = PostgresEventStore::new(connection_string())
        .await
        .expect("connect to the docker-compose Postgres on :5433");
    // migrate() is idempotent — safe to run on every test invocation.
    store.migrate().await;
    store
}

fn holder(name: &str) -> AccountHolder {
    AccountHolder::try_new(name.to_string()).expect("valid account holder")
}

fn amount(cents: u32) -> MoneyAmount {
    MoneyAmount::try_new(cents).expect("valid money amount")
}

/// Scenario: the full open → deposit → atomic transfer flow persists correctly
/// to Postgres and is observable through a projection.
///
/// Given: two freshly-identified accounts in the shared Postgres store
/// When: both are opened, funded, and 30 cents transferred atomically
/// Then: the projected balances reflect the transfer and money is conserved
#[tokio::test]
async fn bank_flow_persists_through_postgres() {
    // Given: a connected Postgres store with migrations applied
    let store = connect().await;
    let source = new_account_id();
    let destination = new_account_id();

    // When: both accounts are opened and funded
    let _ = execute(
        &store,
        OpenAccount {
            account_id: source.clone(),
            holder: holder("Source"),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("open source account");

    let _ = execute(
        &store,
        OpenAccount {
            account_id: destination.clone(),
            holder: holder("Destination"),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("open destination account");

    let _ = execute(
        &store,
        Deposit {
            account_id: source.clone(),
            amount: amount(100),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("fund source account");

    let _ = execute(
        &store,
        Deposit {
            account_id: destination.clone(),
            amount: amount(20),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("fund destination account");

    // And: 30 cents are transferred atomically across both streams
    let _ = execute(
        &store,
        Transfer {
            from: source.clone(),
            to: destination.clone(),
            amount: amount(30),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("atomic transfer to succeed");

    // Then: a projection over the persisted events reports the new balances
    let history = Arc::new(Mutex::new(TransactionHistory::default()));
    let projector = TransactionHistoryProjector::new(history.clone());
    run_projection(
        projector,
        &store,
        ProjectionConfig::default().from_beginning(),
    )
    .await
    .expect("projection to complete");

    check_balances(&history, &source, &destination);

    // Projector leadership is database-wide, even across schemas. Run the
    // CLI checks after the API check so the two cannot contend for the name.
    check_repeat_runs().await;
}

fn check_balances(
    history: &Mutex<TransactionHistory>,
    source: &eventcore::StreamId,
    destination: &eventcore::StreamId,
) {
    let history = history.lock().expect("history mutex not poisoned");
    assert_eq!(
        history.balance_of(source),
        Some(amount(70)),
        "source balance should be 100 - 30 = 70"
    );
    assert_eq!(
        history.balance_of(destination),
        Some(amount(50)),
        "destination balance should be 20 + 30 = 50"
    );
}

async fn check_repeat_runs() {
    // Given a clean schema, independent of any previous demo runs,
    let url = connection_string();
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("demo_{}", uuid::Uuid::now_v7().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_eventcore-demo"))
            .env(
                "DATABASE_URL",
                format!("{url}?options[search_path]={schema}"),
            )
            .output()
    };

    // When the CLI starts twice, each time with a fresh in-memory history,
    let runs = [run(), run()];
    let delivery = sqlx::query_scalar::<_, String>(&format!(
        "SELECT stream_id FROM {schema}.eventcore_events ORDER BY event_id"
    ))
    .fetch_all(&admin)
    .await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();

    // Then each report covers every run, not just the latest deposit pair.
    let delivery = delivery.unwrap();
    assert_eq!(delivery.len(), 12);
    let mut previous_log = String::new();
    for (count, output) in [1, 2].into_iter().zip(runs) {
        let output = output.unwrap();
        assert!(output.status.success(), "{output:?}");
        let report = String::from_utf8(output.stdout).unwrap();
        assert!(
            report.contains(&format!("Total money in system: {} cents", 1250 * count)),
            "{report}"
        );
        assert!(report.contains("Account balances (all runs in this store):"));
        let (_, entries) = report
            .split_once("Transaction log (in delivery order):\n")
            .unwrap();
        let (log, _) = entries.split_once("\n\n").unwrap();
        assert!(log.starts_with(&previous_log));
        previous_log = log.to_owned();
        let accounts: Vec<_> = log
            .lines()
            .map(|line| line.split_whitespace().nth(1).unwrap())
            .collect();
        assert_eq!(accounts, delivery[..6 * count]);
        assert_eq!(report.matches("  Alice (").count(), count);
        assert_eq!(report.matches("  Bob (").count(), count);
        assert_eq!(report.matches("  opened   ").count(), 2 * count);
        assert_eq!(report.matches("  deposit  ").count(), 3 * count);
        assert_eq!(report.matches("  withdraw ").count(), count);
    }
}
