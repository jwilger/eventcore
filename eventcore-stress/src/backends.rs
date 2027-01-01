//! PostgreSQL connection settings and schema lifetime for the stress scenarios.

use std::env;
use std::error::Error;
use std::sync::Arc;

use eventcore_postgres::PostgresEventStore;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

use crate::config::BackendChoice;
use crate::metrics::MetricsReport;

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

/// Reports the target without printing credentials.
pub fn announce_backend(backend: &BackendChoice) -> Result<(), Box<dyn Error>> {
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
        }
    }
    Ok(())
}

/// Server errors can quote the login even after startup, e.g. on a reconnect.
pub fn error_detail(backend: &BackendChoice, error: impl std::fmt::Display) -> String {
    match backend {
        BackendChoice::Postgres => "PostgreSQL operation failed".into(),
        BackendChoice::Memory | BackendChoice::Sqlite => error.to_string(),
    }
}

/// Migrates and runs one scenario in a fresh schema, then drops that schema.
/// Server errors can quote the login, so report only the step that failed.
pub async fn run_postgres<F>(
    pool: PgPoolOptions,
    scenario: impl FnOnce(Arc<PostgresEventStore>) -> F + Send + 'static,
) -> Result<MetricsReport, Box<dyn Error>>
where
    F: Future<Output = MetricsReport> + Send + 'static,
{
    // Only this locally generated identifier is interpolated into DDL. PostgreSQL
    // permits setting the path before CREATE; there is no fallback to public.
    let schema = format!("eventcore_stress_{}", Uuid::new_v4().simple());
    let options = postgres_options()?.options([("search_path", &schema)]);
    let pool = pool.connect_with(options).await.map_err(
        |_| "could not connect to PostgreSQL; check POSTGRES_* settings and server availability",
    )?;
    // Never adopt or clean up a pre-existing schema, even on a name collision.
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&pool)
        .await
        .map_err(
            |_| "could not create PostgreSQL stress schema; check database CREATE privilege",
        )?;

    // Join before propagating errors so even a failed migration or a panicking
    // scenario leaves the parent task able to clean up.
    let store = Arc::new(PostgresEventStore::from_pool(pool.clone()));
    let result = tokio::spawn(async move {
        store
            .try_migrate()
            .await
            .map_err(|_| "could not migrate PostgreSQL stress schema")?;
        Ok::<_, &'static str>(scenario(store).await)
    })
    .await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&pool)
        .await
        .map_err(|_| format!("could not drop PostgreSQL stress schema {schema}"))?;
    pool.close().await;
    Ok(result.map_err(|_| "PostgreSQL stress scenario did not finish")??)
}
