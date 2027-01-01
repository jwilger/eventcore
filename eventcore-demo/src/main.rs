//! The demo's binary: a fixed script of bank commands against PostgreSQL.
//!
//! ```sh
//! docker-compose up -d
//! cargo run -p eventcore-demo
//! ```
//!
//! The program connects to the database in `DATABASE_URL`, or to
//! `postgres://postgres:postgres@localhost:5433/postgres`, the server that the
//! repository's `docker-compose.yml` starts. It applies EventCore's migrations,
//! opens two accounts, deposits 1000 cents into one and 250 into the other,
//! transfers 300 cents between them with one command, runs the
//! `TransactionHistoryProjector` once in batch mode, and prints the balances
//! and the transaction log. It exits with a failure status and a message on
//! standard error if any step fails.
//!
//! Each run starts with an empty read model, so it replays the whole bank
//! history, ignoring the previous run's checkpoint. Run one demo at a time
//! against a dedicated database. The connection message identifies the
//! endpoint and database, not the full URL.

use std::env;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use eventcore::postgres::PostgresEventStore;
use eventcore::{ProjectionConfig, RetryPolicy, execute, run_projection};
use eventcore_demo::{
    AccountHolder, Deposit, MoneyAmount, OpenAccount, TransactionEntry, TransactionHistory,
    TransactionHistoryProjector, Transfer, new_account_id,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

const DEFAULT_DATABASE_URL: &str = "postgres://postgres:postgres@localhost:5433/postgres";

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("demo failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the scripted scenario, returning the first error instead of
/// panicking so that `main` can report it and exit.
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let database_url =
        env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string());

    println!("EventCore bank demo");
    // SQLx also accepts opaque URLs, where malformed credentials can end
    // up in the database path. Require a PostgreSQL URL with an authority
    // delimiter and no unescaped user-info separator in the path.
    let invalid_url = "invalid PostgreSQL DATABASE_URL";
    let (scheme, rest) = database_url.split_once("://").ok_or(invalid_url)?;
    if !matches!(scheme, "postgres" | "postgresql") {
        return Err(invalid_url.into());
    }
    let target = rest.split(['?', '#']).next().unwrap_or_default();
    if let Some((_, path)) = target.split_once('/')
        && path.contains('@')
    {
        return Err(invalid_url.into());
    }
    let options = database_url
        .parse::<PgConnectOptions>()
        .map_err(|_| invalid_url)?;
    let host = options
        .get_socket()
        .and_then(|path| path.to_str())
        .unwrap_or_else(|| options.get_host());
    println!(
        "Connecting to Postgres at {host}:{}/{}",
        options.get_port(),
        options.get_database().unwrap_or("(default)"),
    );

    let pool = PgPoolOptions::new().connect_with(options).await.map_err(
        |_| "could not connect to PostgreSQL; check DATABASE_URL and server availability",
    )?;
    let store = PostgresEventStore::from_pool(pool);
    store.try_migrate().await?;

    // Open two accounts on their own streams.
    let alice = new_account_id();
    let bob = new_account_id();

    execute_and_log(
        &store,
        OpenAccount {
            account_id: alice.clone(),
            holder: AccountHolder::try_new("Alice".to_string())?,
        },
        "Open account for Alice",
    )
    .await?;

    execute_and_log(
        &store,
        OpenAccount {
            account_id: bob.clone(),
            holder: AccountHolder::try_new("Bob".to_string())?,
        },
        "Open account for Bob",
    )
    .await?;

    // Fund the accounts.
    execute_and_log(
        &store,
        Deposit {
            account_id: alice.clone(),
            amount: MoneyAmount::try_new(1_000)?,
        },
        "Deposit 1000 cents into Alice's account",
    )
    .await?;

    execute_and_log(
        &store,
        Deposit {
            account_id: bob.clone(),
            amount: MoneyAmount::try_new(250)?,
        },
        "Deposit 250 cents into Bob's account",
    )
    .await?;

    // The centerpiece: a multi-stream atomic transfer.
    execute_and_log(
        &store,
        Transfer {
            from: alice.clone(),
            to: bob.clone(),
            amount: MoneyAmount::try_new(300)?,
        },
        "Transfer 300 cents from Alice to Bob (atomic, multi-stream)",
    )
    .await?;

    // Build the read model via projection (separate from the write models).
    let history = Arc::new(Mutex::new(TransactionHistory::default()));
    let projector = TransactionHistoryProjector::new(history.clone());
    // Never resume a durable checkpoint into a newly empty history.
    run_projection(
        projector,
        &store,
        ProjectionConfig::default().from_beginning(),
    )
    .await?;

    let history = history
        .lock()
        .map_err(|_| "transaction-history mutex was poisoned")?;

    print_report(&history);

    Ok(())
}

/// Executes a command with the default retry policy and prints its label and
/// the number of attempts it took.
async fn execute_and_log<C>(
    store: &PostgresEventStore,
    command: C,
    label: &str,
) -> Result<(), eventcore::CommandError>
where
    C: eventcore::CommandLogic<Event = eventcore_demo::BankEvent>,
{
    let response = execute(store, command, RetryPolicy::new()).await?;
    println!("  ok: {label} (attempts: {})", response.attempts());
    Ok(())
}

/// Prints each account's balance, the transaction log and the total held in
/// all accounts.
fn print_report(history: &TransactionHistory) {
    println!();
    println!("Account balances (all runs in this store):");
    for account_id in history.account_ids() {
        let holder = history
            .holder_of(account_id)
            .map(AccountHolder::as_ref)
            .unwrap_or("<unknown>");
        let balance = history
            .balance_of(account_id)
            .map(|amount| {
                let cents: u32 = amount.into();
                cents.to_string()
            })
            .unwrap_or_else(|| "0".to_string());
        println!("  {holder} ({account_id}): {balance} cents");
    }

    println!();
    println!("Transaction log (in delivery order):");
    for entry in history.entries() {
        match entry {
            TransactionEntry::Opened { account_id, holder } => {
                println!("  opened   {} for {}", account_id, holder.as_ref());
            }
            TransactionEntry::Deposited { account_id, amount } => {
                let cents: u32 = (*amount).into();
                println!("  deposit  {account_id} += {cents} cents");
            }
            TransactionEntry::Withdrawn { account_id, amount } => {
                let cents: u32 = (*amount).into();
                println!("  withdraw {account_id} -= {cents} cents");
            }
        }
    }

    println!();
    println!("Total money in system: {} cents", history.total_balance());
}
