//! Event-store history belongs to EventCore, not to the application's SQLx migrator.

use sqlx::migrate::MigrateError;
use sqlx_facade::{Executor, PgPool, Postgres, Transaction, query, query_as, query_scalar};

use crate::MIGRATOR;

const MIGRATION_LOCK: i64 = 3_720_066_808_599_939_110;

// Waiting for the lock must not pin a snapshot older than the preceding
// migrator's commit, even when the caller defaults to REPEATABLE READ.
pub(crate) async fn begin(pool: &PgPool) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let _ = query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub(crate) async fn migrate(pool: &PgPool) -> Result<(), MigrateError> {
    let mut tx = begin(pool).await?;
    tracing::info!("waiting for the EventCore event-store migration lock");
    let _ = query("SELECT pg_advisory_xact_lock($1)")
        .bind(MIGRATION_LOCK)
        .execute(&mut *tx)
        .await?;

    let installed = table_exists(&mut tx, "eventcore_schema_versions").await?;
    let has_events = table_exists(&mut tx, "eventcore_events").await?;
    if !has_events {
        for table in [
            "eventcore_schema_versions",
            "eventcore_subscription_versions",
            "eventcore_command_state_snapshots",
            "eventcore_projection_delivery",
        ] {
            if table_exists(&mut tx, table).await? {
                return Err(MigrateError::Source(format!(
                    "{table} exists without eventcore_events; check search_path and restore the complete event store before migrating"
                ).into()));
            }
        }
    }
    if !installed {
        let _ = query(
            "CREATE TABLE eventcore_schema_versions (\
                version BIGINT PRIMARY KEY, description TEXT NOT NULL, \
                checksum BYTEA NOT NULL, applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
        )
        .execute(&mut *tx)
        .await?;
        if has_events && table_exists(&mut tx, "_sqlx_migrations").await? {
            adopt_legacy_history(&mut tx).await?;
        }
    }

    let applied: Vec<(i64, Vec<u8>)> =
        query_as("SELECT version, checksum FROM eventcore_schema_versions ORDER BY version")
            .fetch_all(&mut *tx)
            .await?;
    for (version, checksum) in &applied {
        let migration = MIGRATOR
            .iter()
            .find(|entry| entry.version == *version)
            .ok_or(MigrateError::VersionMissing(*version))?;
        if migration.checksum.as_ref() != checksum {
            return Err(MigrateError::VersionMismatch(*version));
        }
    }

    for migration in MIGRATOR.iter() {
        if applied
            .iter()
            .any(|(version, _)| *version == migration.version)
        {
            continue;
        }
        // The embedded migrations are forward-only, transactional SQL scripts.
        let _ = (&mut *tx)
            .execute(migration.sql.as_ref())
            .await
            .map_err(|error| MigrateError::ExecuteMigration(error, migration.version))?;
        let _ = query(
            "INSERT INTO eventcore_schema_versions (version, description, checksum) VALUES ($1, $2, $3)",
        )
        .bind(migration.version)
        .bind(migration.description.as_ref())
        .bind(migration.checksum.as_ref())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

// A ledger further down search_path belongs to another schema. Never use it
// to decide whether to skip installing tables in the target schema.
pub(crate) async fn table_exists(
    tx: &mut Transaction<'_, Postgres>,
    table: &str,
) -> Result<bool, sqlx::Error> {
    query_scalar("SELECT to_regclass(format('%I.%I', current_schema(), $1::text)) IS NOT NULL")
        .bind(table)
        .fetch_one(&mut **tx)
        .await
}

async fn adopt_legacy_history(tx: &mut Transaction<'_, Postgres>) -> Result<(), MigrateError> {
    // 3.1.0 was the last release to use SQLx's default ledger. Stage the
    // legacy checksums in this transaction; normal validation below rejects
    // a changed script before any adoption can commit. Never delete app data.
    let dirty: Option<i64> = query_scalar(
        "SELECT version FROM _sqlx_migrations WHERE version BETWEEN 1 AND 7 AND NOT success ORDER BY version LIMIT 1",
    ).fetch_optional(&mut **tx).await?;
    if let Some(version) = dirty {
        return Err(MigrateError::Dirty(version));
    }
    let _ = query(
        "INSERT INTO eventcore_schema_versions (version, description, checksum, applied_at) \
         SELECT version, description, checksum, installed_on FROM _sqlx_migrations WHERE version BETWEEN 1 AND 7",
    ).execute(&mut **tx).await?;
    Ok(())
}
