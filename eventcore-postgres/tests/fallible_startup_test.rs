//! Fallible startup APIs preserve database errors and legacy panic behavior.

use std::env;
use std::error::Error;
use std::time::Duration;

use eventcore_postgres::{PostgresCheckpointStore, PostgresEventStore};
use eventcore_types::{CheckpointStore, StreamPosition};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx_core::migrate::MigrateError;
use uuid::Uuid;

#[path = "common/fixture_lifecycle.rs"]
mod fixture_lifecycle;

type TestError = Box<dyn Error + Send + Sync>;

struct TestDatabase {
    name: String,
    admin: Option<PgPool>,
    pool: Option<PgPool>,
}

#[tokio::test]
async fn fresh_database_migrations_are_usable_and_idempotent() {
    // Given an owned database that has never had EventCore migrations applied.
    let database = TestDatabase {
        name: format!("startup_{}", Uuid::now_v7().simple()),
        admin: None,
        pool: None,
    };
    fixture_lifecycle::run_fixture(
        database,
        fixture_lifecycle::FixtureTimeouts::new(Duration::from_secs(30)),
        |database| {
            Box::pin(async move {
                let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".into());
                let port = env::var("POSTGRES_PORT")
                    .unwrap_or_else(|_| "5433".into())
                    .parse::<u16>()?;
                let options = PgConnectOptions::new()
                    .host(&host)
                    .port(port)
                    .username("postgres")
                    .password("postgres")
                    .database("postgres");
                database.admin = Some(
                    PgPoolOptions::new()
                        .max_connections(1)
                        .acquire_timeout(Duration::from_secs(5))
                        .connect_with(options.clone())
                        .await?,
                );
                let admin = database.admin.as_ref().expect("admin pool was assigned");
                let _ = sqlx::query(&format!("CREATE DATABASE {}", database.name))
                    .execute(admin)
                    .await?;
                database.pool = Some(
                    PgPoolOptions::new()
                        .max_connections(2)
                        .acquire_timeout(Duration::from_secs(5))
                        .connect_with(options.database(&database.name))
                        .await?,
                );
                Ok::<(), TestError>(())
            })
        },
        |database| {
            Box::pin(async move {
                let pool = database.pool.as_ref().expect("database was initialized");
                let store = PostgresEventStore::from_pool(pool.clone());
                let ledger: Option<String> =
                    sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
                        .fetch_one(pool)
                        .await?;
                assert_eq!(ledger, None);

                // When connectivity is checked before migrations, then it succeeds independently
                // of schema readiness. Applying migrations makes the public checkpoint API usable.
                let ping: Result<(), sqlx::Error> = store.try_ping().await;
                ping?;
                let migration: Result<(), MigrateError> = store.try_migrate().await;
                migration?;
                let checkpoints = PostgresCheckpointStore::from_pool(pool.clone());
                let position = StreamPosition::new(Uuid::now_v7());
                checkpoints.save("startup-proof", position).await?;
                assert_eq!(checkpoints.load("startup-proof").await?, Some(position));
                let ledger_before: Vec<(i64, Vec<u8>)> = sqlx::query_as(
                    "SELECT version, checksum FROM eventcore_schema_versions ORDER BY version",
                )
                .fetch_all(pool)
                .await?;
                assert_eq!(ledger_before.len(), 9);
                let untouched: bool =
                    sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NULL")
                        .fetch_one(pool)
                        .await?;
                assert!(untouched);

                // When migrations run again through both APIs, then existing data and the ledger
                // remain unchanged. The legacy connectivity success path remains available too.
                store.try_migrate().await?;
                store.migrate().await;
                checkpoints.try_migrate().await?;
                checkpoints.migrate().await;
                store.ping().await;
                assert_eq!(checkpoints.load("startup-proof").await?, Some(position));
                let ledger_after: Vec<(i64, Vec<u8>)> = sqlx::query_as(
                    "SELECT version, checksum FROM eventcore_schema_versions ORDER BY version",
                )
                .fetch_all(pool)
                .await?;
                assert_eq!(ledger_after, ledger_before);

                // A migration-specific validation failure also survives the public boundary.
                let version = ledger_before[0].0;
                let _ = sqlx::query(
                    "UPDATE eventcore_schema_versions SET checksum = $1 WHERE version = $2",
                )
                .bind(Vec::<u8>::new())
                .bind(version)
                .execute(pool)
                .await?;
                assert!(matches!(
                    store.try_migrate().await,
                    Err(MigrateError::VersionMismatch(actual)) if actual == version
                ));

                // When another process repairs the ledger, it must be able to
                // migrate immediately, even while the failed pool stays open.
                let other = PgPoolOptions::new()
                    .max_connections(1)
                    .connect_with(pool.connect_options().as_ref().clone())
                    .await?;
                let _ = sqlx::query(
                    "UPDATE eventcore_schema_versions SET checksum = $1 WHERE version = $2",
                )
                .bind(&ledger_before[0].1)
                .bind(version)
                .execute(&other)
                .await?;
                let result = tokio::time::timeout(
                    Duration::from_secs(2),
                    PostgresEventStore::from_pool(other.clone()).try_migrate(),
                )
                .await;
                other.close().await;
                result??;
                verify_legacy_upgrade(pool).await?;
                verify_missing_log_is_rejected(pool).await?;
                assert_eq!(checkpoints.load("startup-proof").await?, Some(position));
                Ok(())
            })
        },
        |database| {
            Box::pin(async move {
                if let Some(pool) = database.pool.take() {
                    pool.close().await;
                }
                if let Some(admin) = database.admin.take() {
                    let result = sqlx::query(&format!("DROP DATABASE IF EXISTS {}", database.name))
                        .execute(&admin)
                        .await;
                    admin.close().await;
                    let _ = result?;
                }
                Ok(())
            })
        },
    )
    .await
    .expect("startup fixture must initialize, exercise the APIs, and clean up");
}

async fn verify_missing_log_is_rejected(pool: &PgPool) -> Result<(), TestError> {
    let store = PostgresEventStore::from_pool(pool.clone());
    // Given checkpoints from a restore that omitted the event log, with or
    // without the new ledger, startup must not accept or replace the log.
    let _ = sqlx::query("ALTER TABLE eventcore_events RENAME TO saved_events")
        .execute(pool)
        .await?;
    for missing in [
        "eventcore_schema_versions",
        "eventcore_subscription_versions",
        "eventcore_command_state_snapshots",
    ] {
        let error = store.try_migrate().await.expect_err("incomplete restore");
        assert!(error.to_string().contains("eventcore_events"), "{error}");
        let _ = sqlx::query(&format!("ALTER TABLE {missing} RENAME TO saved_{missing}"))
            .execute(pool)
            .await?;
    }
    let _ = sqlx::raw_sql("ALTER TABLE saved_events RENAME TO eventcore_events;
        ALTER TABLE saved_eventcore_schema_versions RENAME TO eventcore_schema_versions;
        ALTER TABLE saved_eventcore_subscription_versions RENAME TO eventcore_subscription_versions;
        ALTER TABLE saved_eventcore_command_state_snapshots RENAME TO eventcore_command_state_snapshots")
        .execute(pool).await?;
    store.try_migrate().await?;
    Ok(())
}

async fn verify_legacy_upgrade(pool: &PgPool) -> Result<(), TestError> {
    // Given: a 3.1.0 schema with the original seven SQLx checksums, an unrelated
    // application row, and a changed checksum for the third EventCore migration.
    // Frozen from eventcore-postgres-v3.1.0, not the current migrator.
    let checksums = [
        "53d23e2c02456e6900ea9948f9d949d9de0d19ed2ffa67137332587f8ae729f9a3eeb088611f5e1484d7651c21afb212",
        "2372f7aff13b5da956434117d8f2c1fb641554d57d14a8b31e8f432ce2f1db1c79197d773be3533cedcfd89111c910e3",
        "954ff781e50ab8370119f76dd7620412e33ab246360a9f21363b7c25f8bbc8065f41909caeed9b331946a728b2808704",
        "680f8a78f3a6933a9c5647342fd6f592b88fdaac370ca2c2bb8a76c10d70de32598f47ddd1eeb7ad14dfb13a8f073eda",
        "1102013e6c58af87517c7e90e5a622b3c8ef1ac1869884f97ab99ddb7f4c6c8a7d5474eb42d79afd688c82f1cf6f9946",
        "9876d415caa2f79e5b678946dc36ba586a253b5ea1ea6c7e74043e6f0410ccb62ba2114d2564e80950bfc805c020bebd",
        "bf6601e91e4a591996289cdf2aad9d2b3beb75d2d104e75e3b71f0d7cc74f54971eefc0599966cba5be84994b592ee2a",
    ];
    let _ = sqlx::raw_sql("CREATE TABLE _sqlx_migrations AS SELECT version, description, checksum, applied_at AS installed_on, TRUE AS success, 0::bigint AS execution_time FROM eventcore_schema_versions WHERE version <= 7;
        INSERT INTO _sqlx_migrations VALUES (20260101, 'catalog', 'app', now(), true, 0);
        DROP TABLE eventcore_schema_versions;
        DROP TRIGGER eventcore_prevent_truncate_trigger ON eventcore_events")
        .execute(pool).await?;
    // Restore the old function and trigger too, so the upgrade must remove
    // the row lock without recreating the version trigger.
    let _ = sqlx::raw_sql(include_str!("../migrations/0003_add_version_trigger.sql"))
        .execute(pool)
        .await?;
    let _ = sqlx::query("UPDATE _sqlx_migrations SET checksum = decode(($1::text[])[version], 'hex') WHERE version BETWEEN 1 AND 7")
        .bind(checksums.as_slice()).execute(pool).await?;
    let _ = sqlx::query("UPDATE _sqlx_migrations SET checksum = 'changed' WHERE version = 3")
        .execute(pool)
        .await?;
    let store = PostgresEventStore::from_pool(pool.clone());
    assert!(matches!(
        store.try_migrate().await,
        Err(MigrateError::VersionMismatch(3))
    ));
    let rolled_back: bool =
        sqlx::query_scalar("SELECT to_regclass('eventcore_schema_versions') IS NULL")
            .fetch_one(pool)
            .await?;
    assert!(rolled_back);
    let _ = sqlx::query("UPDATE _sqlx_migrations SET checksum = decode($1, 'hex'), success = false WHERE version = 3").bind(checksums[2]).execute(pool).await?;
    assert!(matches!(
        store.try_migrate().await,
        Err(MigrateError::Dirty(3))
    ));
    let _ = sqlx::query("UPDATE _sqlx_migrations SET success = true WHERE version = 3")
        .execute(pool)
        .await?;
    let trigger = "SELECT oid::bigint FROM pg_trigger WHERE tgrelid = 'eventcore_events'::regclass AND tgname = 'eventcore_version_trigger'";
    let original: i64 = sqlx::query_scalar(trigger).fetch_one(pool).await?;
    // When: two instances upgrade concurrently, then neither replays the DDL.
    tokio::try_join!(store.try_migrate(), store.try_migrate())?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(trigger)
            .fetch_one(pool)
            .await?,
        original
    );
    let counts: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM eventcore_schema_versions), (SELECT count(*) FROM _sqlx_migrations)").fetch_one(pool).await?;
    assert_eq!(counts, (9, 8));
    let refused = sqlx::query("TRUNCATE eventcore_events")
        .execute(pool)
        .await
        .expect_err("upgrade installs truncate trigger");
    assert_eq!(
        refused
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("P0002")
    );
    // A role created and granted rights inside the rolled-back transaction
    // cannot outlive this check, even if the insert fails.
    let role = format!("writer_{}", Uuid::now_v7().simple());
    let mut tx = pool.begin().await?;
    let _ = sqlx::raw_sql(&format!(
        "CREATE ROLE {role}; GRANT SELECT, INSERT ON eventcore_events TO {role};
         SET LOCAL ROLE {role};
         INSERT INTO eventcore_events (event_id, stream_id, event_type, event_data)
         VALUES (gen_random_uuid(), 'after-upgrade', 'Opened', '{{}}')"
    ))
    .execute(&mut *tx)
    .await?;
    tx.rollback().await?;
    // Then: subsequent starts consult only EventCore's own ledger.
    let _ = sqlx::raw_sql("UPDATE _sqlx_migrations SET success = false; INSERT INTO eventcore_schema_versions (version, description, checksum) VALUES (9999, 'future', 'future')").execute(pool).await?;
    assert!(matches!(
        store.try_migrate().await,
        Err(MigrateError::VersionMissing(9999))
    ));
    // An earlier installation missing the snapshot migration applies it, without
    // needing the legacy ledger or re-running any of its other scripts.
    let _ = sqlx::raw_sql(
        "DELETE FROM eventcore_schema_versions WHERE version IN (7, 9999);
        DROP TABLE eventcore_command_state_snapshots",
    )
    .execute(pool)
    .await?;
    store.try_migrate().await?;
    let installed: bool =
        sqlx::query_scalar("SELECT to_regclass('eventcore_command_state_snapshots') IS NOT NULL")
            .fetch_one(pool)
            .await?;
    assert!(installed);
    Ok(())
}

async fn closed_pool() -> PgPool {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://postgres:postgres@localhost/postgres")
        .expect("valid test connection URL");
    pool.close().await;
    pool
}

async fn closed_pool_store() -> PostgresEventStore {
    PostgresEventStore::from_pool(closed_pool().await)
}

#[tokio::test]
#[should_panic(expected = "postgres migration failed")]
async fn explicit_checkpoint_migrate_panics_on_failure() {
    // Given a closed pool, when explicitly migrating checkpoints, then the panic matches the event store.
    PostgresCheckpointStore::from_pool(closed_pool().await)
        .migrate()
        .await;
}

#[tokio::test]
async fn closed_pool_returns_concrete_ping_and_migration_errors() {
    // Given a closed pool, without opening any database connections.
    let store = closed_pool_store().await;

    // When the fallible APIs are called, then their original typed errors are returned.
    let ping: Result<(), sqlx::Error> = store.try_ping().await;
    assert!(matches!(ping, Err(sqlx::Error::PoolClosed)));
    let migration: Result<(), MigrateError> = store.try_migrate().await;
    assert!(matches!(
        migration,
        Err(MigrateError::Execute(sqlx::Error::PoolClosed))
    ));
    let checkpoints = PostgresCheckpointStore::from_pool(closed_pool().await);
    assert!(matches!(
        checkpoints.try_migrate().await,
        Err(MigrateError::Execute(sqlx::Error::PoolClosed))
    ));
}

#[tokio::test]
#[should_panic(expected = "postgres ping failed")]
async fn legacy_ping_retains_its_failure_panic() {
    // Given a closed pool, when the legacy API is called, then its panic prefix is preserved.
    closed_pool_store().await.ping().await;
}

#[tokio::test]
#[should_panic(expected = "postgres migration failed")]
async fn legacy_migrate_retains_its_failure_panic() {
    // Given a closed pool, when the legacy API is called, then its panic prefix is preserved.
    closed_pool_store().await.migrate().await;
}
