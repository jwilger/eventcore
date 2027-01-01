//! PostgreSQL connection settings and cleanup for the stress scenarios.

use std::env;

use sqlx::postgres::PgPoolOptions;

use crate::config::BackendChoice;

/// Builds the PostgreSQL connection string from `POSTGRES_USER`,
/// `POSTGRES_PASSWORD`, `POSTGRES_HOST`, `POSTGRES_PORT` and `POSTGRES_DB`.
///
/// Unset variables default to `postgres`, `postgres`, `localhost`, `5433` and
/// `postgres`, the server the repository's `docker-compose.yml` starts.
pub fn postgres_connection_string() -> String {
    let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".to_string());
    let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".to_string());
    let user = env::var("POSTGRES_USER").unwrap_or_else(|_| "postgres".to_string());
    let password = env::var("POSTGRES_PASSWORD").unwrap_or_else(|_| "postgres".to_string());
    let db = env::var("POSTGRES_DB").unwrap_or_else(|_| "postgres".to_string());
    format!("postgres://{user}:{password}@{host}:{port}/{db}")
}

/// Deletes every event and checkpoint from the PostgreSQL database.
///
/// Truncates `eventcore_events` and `eventcore_subscription_versions`, so that
/// a scenario's invariant is checked against its own events only. The triggers
/// that keep events immutable do not block `TRUNCATE`
/// ([#79](https://github.com/jwilger/eventcore/issues/79)).
///
/// # Errors
///
/// Fails if the server cannot be reached or the tables do not exist, which
/// is the case on a database that was never migrated, because the scenarios
/// migrate only after this runs
/// ([#128](https://github.com/jwilger/eventcore/issues/128)).
pub async fn clean_postgres_database() -> Result<(), Box<dyn std::error::Error>> {
    let conn = postgres_connection_string();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&conn)
        .await?;

    sqlx::query("TRUNCATE TABLE eventcore_events, eventcore_subscription_versions")
        .execute(&pool)
        .await?;

    println!("Cleaned PostgreSQL database (truncated eventcore tables)");
    Ok(())
}

/// Prints which backend the run uses, with the connection string for
/// PostgreSQL, password included
/// ([#130](https://github.com/jwilger/eventcore/issues/130)).
pub fn print_backend_info(backend: &BackendChoice) {
    match backend {
        BackendChoice::Memory => println!("Using in-memory backend"),
        BackendChoice::Sqlite => println!("Using SQLite in-memory backend"),
        BackendChoice::Postgres => {
            println!(
                "Using PostgreSQL backend at {}",
                postgres_connection_string()
            );
        }
    }
}
