//! PostgreSQL connection settings and cleanup for the stress scenarios.

use std::env;
use std::error::Error;

use eventcore_postgres::PostgresEventStore;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

use crate::config::BackendChoice;

// Keep credentials out of URLs: passwords may contain URL delimiters.
fn postgres_options() -> Result<PgConnectOptions, Box<dyn Error>> {
    let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".into());
    Ok(PgConnectOptions::new_without_pgpass()
        .host(&env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".into()))
        .port(port.parse().map_err(|_| "invalid POSTGRES_PORT")?)
        .username(&env::var("POSTGRES_USER").unwrap_or_else(|_| "postgres".into()))
        .password(&env::var("POSTGRES_PASSWORD").unwrap_or_else(|_| "postgres".into()))
        .database(&env::var("POSTGRES_DB").unwrap_or_else(|_| "postgres".into())))
}

// Server authentication errors can quote the login. Don't forward them to the CLI.
async fn connect(pool: PgPoolOptions, options: PgConnectOptions) -> Result<PgPool, Box<dyn Error>> {
    pool.connect_with(options).await.map_err(|_| {
        "could not connect to PostgreSQL; check POSTGRES_* settings and server availability".into()
    })
}

/// Opens a scenario's pool with the same connection settings as cleanup.
pub async fn postgres_store(pool: PgPoolOptions) -> Result<PostgresEventStore, Box<dyn Error>> {
    Ok(PostgresEventStore::from_pool(
        connect(pool, postgres_options()?).await?,
    ))
}

/// Reports the target without printing credentials and prepares the backend.
pub async fn prepare_backend(backend: &BackendChoice) -> Result<(), Box<dyn Error>> {
    match backend {
        BackendChoice::Memory => println!("Using in-memory backend"),
        BackendChoice::Sqlite => println!("Using SQLite in-memory backend"),
        BackendChoice::Postgres => {
            let options = postgres_options()?;
            println!(
                "Using PostgreSQL backend at {}:{}/{}",
                options.get_host(),
                options.get_port(),
                options.get_database().unwrap_or("(default)"),
            );
            clean_postgres_database(options).await?;
        }
    }
    Ok(())
}

/// Applies migrations before clearing the disposable database so that a
/// fresh database and a previously used one start in the same state.
/// The immutability triggers do not block `TRUNCATE`
/// ([#79](https://github.com/jwilger/eventcore/issues/79)).
async fn clean_postgres_database(options: PgConnectOptions) -> Result<(), Box<dyn Error>> {
    let pool = connect(PgPoolOptions::new().max_connections(1), options).await?;
    PostgresEventStore::from_pool(pool.clone())
        .try_migrate()
        .await?;
    sqlx::query("TRUNCATE TABLE eventcore_events, eventcore_subscription_versions")
        .execute(&pool)
        .await?;
    println!("Cleaned PostgreSQL database (truncated eventcore tables)");
    Ok(())
}
