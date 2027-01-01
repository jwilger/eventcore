//! Examples for "Run on PostgreSQL".
//!
//! These tests need a PostgreSQL server. They look for one where the rest of
//! the workspace does (`POSTGRES_HOST` and `POSTGRES_PORT`, defaulting to the
//! docker-compose service on `localhost:5433`) and each works in a database of
//! its own. When no server answers, a test reports that and passes without
//! running, so the default test run does not depend on a database.

use std::collections::HashMap;
use std::error::Error;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eventcore::postgres::projections::{
    DeliverySourceId, PostgresProjectionConfig, PostgresProjectionSource, PostgresProjectionStore,
    ProjectionRunOutcome, reset_and_replay_transactional_projection,
};
use eventcore::postgres::{
    MaxConnections, PostgresCheckpointStore, PostgresConfig, PostgresEventStore,
};
use eventcore::{
    CommandError, ProjectionConfig, ProjectionError, RetryPolicy, execute, run_projection,
};
use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, EventStore, EventStoreError,
    ProjectorCoordinator, StreamVersion,
};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use crate::differences::{append_nothing_after_a_stale_read, is_version_conflict};
use crate::domain::{
    AcquireCopy, Availability, Catalog, CatalogProjector, JoinLibrary, LendCopy, availability,
    copy_stream, due_day, lending_day, member_stream,
};
use crate::postgres_projections::{CATALOG_TABLE, EmptyCatalog, catalog_projector, library_events};

/// A database created for one test and dropped when the test is done.
pub(crate) struct TestDatabase {
    host: String,
    port: String,
    server: String,
    name: String,
}

impl TestDatabase {
    /// Creates a fresh database, or returns `None` when no server is reachable.
    pub(crate) async fn create() -> Option<Self> {
        let host = std::env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".to_string());
        let port = std::env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".to_string());
        let server = format!("postgres://postgres:postgres@{host}:{port}");
        let admin = match PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(2))
            .connect(&format!("{server}/postgres"))
            .await
        {
            Ok(admin) => admin,
            Err(error) => {
                eprintln!("skipped: no PostgreSQL at {host}:{port} ({error})");
                return None;
            }
        };
        let name = format!("guide_{}", Uuid::now_v7().simple());
        let _ = sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .expect("the test role can create databases");
        admin.close().await;
        Some(Self {
            host,
            port,
            server,
            name,
        })
    }

    /// The same database, reached as another role.
    fn url_as(&self, role: &str, password: &str) -> String {
        format!(
            "postgres://{role}:{password}@{}:{}/{}",
            self.host, self.port, self.name
        )
    }

    pub(crate) fn url(&self) -> String {
        format!("{}/{}", self.server, self.name)
    }

    pub(crate) async fn drop_database(self) {
        if let Ok(admin) = PgPoolOptions::new()
            .max_connections(1)
            .connect(&format!("{}/postgres", self.server))
            .await
        {
            let _ = sqlx::query(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ))
            .execute(&admin)
            .await;
            admin.close().await;
        }
    }

    /// Drops the database and then a role that held privileges in it.
    async fn drop_database_and_role(self, role: &str) {
        let server = self.server.clone();
        self.drop_database().await;
        if let Ok(admin) = PgPoolOptions::new()
            .max_connections(1)
            .connect(&format!("{server}/postgres"))
            .await
        {
            let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {role}"))
                .execute(&admin)
                .await;
            admin.close().await;
        }
    }
}

/// Acquires a copy, enrolls a member and lends the copy: four events.
pub(crate) async fn lend_dune_to_ada(store: &PostgresEventStore) -> Result<(), Box<dyn Error>> {
    let _ = execute(
        store,
        AcquireCopy {
            copy: copy_stream("7"),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    let _ = execute(
        store,
        JoinLibrary {
            member: member_stream("12"),
            name: "Ada".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    let _ = execute(
        store,
        LendCopy {
            copy: copy_stream("7"),
            member: member_stream("12"),
            today: lending_day(),
        },
        RetryPolicy::new(),
    )
    .await?;
    Ok(())
}

async fn connect_and_project(database_url: String) -> Result<(), Box<dyn Error>> {
    // ANCHOR: connect
    let store = PostgresEventStore::new(database_url).await?;
    store.try_migrate().await?;
    // ANCHOR_END: connect

    // ANCHOR: ping
    store.try_ping().await?;
    // ANCHOR_END: ping

    lend_dune_to_ada(&store).await?;

    let catalog = Catalog::default();
    let applied = Arc::new(Mutex::new(0));
    // ANCHOR: projection
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await?;
    // ANCHOR_END: projection
    assert_eq!(
        availability(&catalog, &copy_stream("7")),
        Some(Availability::Out { due: due_day() })
    );

    // A second run resumes from the checkpoint in
    // `eventcore_subscription_versions` and finds nothing new.
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await?;
    assert_eq!(*applied.lock().expect("counter lock"), 4);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_and_projections_run_on_postgres() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    let outcome = connect_and_project(database.url()).await;
    database.drop_database().await;
    outcome.expect("the library runs on PostgreSQL");
}

async fn configure_the_pool(database_url: String) -> Result<(), Box<dyn Error>> {
    // ANCHOR: with_config
    let store = PostgresEventStore::with_config(
        database_url.clone(),
        PostgresConfig {
            max_connections: MaxConnections::new(NonZeroU32::new(20).expect("20 is not zero")),
            acquire_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(300),
        },
    )
    .await?;
    // ANCHOR_END: with_config
    store.try_migrate().await?;
    store.try_ping().await?;

    // ANCHOR: from_pool
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await?;
    let store = PostgresEventStore::from_pool(pool.clone());
    // ANCHOR_END: from_pool
    lend_dune_to_ada(&store).await?;

    // The triggers refuse every UPDATE and DELETE on the events table.
    let update = sqlx::query("UPDATE eventcore_events SET event_type = 'Forged'")
        .execute(&pool)
        .await;
    let delete = sqlx::query("DELETE FROM eventcore_events")
        .execute(&pool)
        .await;
    assert!(update.is_err());
    assert!(delete.is_err());
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM eventcore_events")
        .fetch_one(&pool)
        .await?;
    assert_eq!(events, 4);

    // TRUNCATE fires no row trigger, so only privileges stand in its way.
    let _ = sqlx::query("TRUNCATE eventcore_events")
        .execute(&pool)
        .await?;
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM eventcore_events")
        .fetch_one(&pool)
        .await?;
    assert_eq!(events, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pool_is_configurable_and_events_are_immutable() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    let outcome = configure_the_pool(database.url()).await;
    database.drop_database().await;
    outcome.expect("pool configuration and immutability behave as documented");
}

async fn contend_for_leadership(database_url: String) -> Result<(), Box<dyn Error>> {
    let store = PostgresEventStore::new(database_url.clone()).await?;
    store.try_migrate().await?;
    lend_dune_to_ada(&store).await?;

    // Given: another process that already leads the catalog projector
    let other_process = PostgresEventStore::new(database_url).await?;
    let leadership = other_process.try_acquire("catalog").await?;

    // When: this process tries to run the same projector
    let catalog = Catalog::default();
    let applied = Arc::new(Mutex::new(0));
    // ANCHOR: leadership
    let outcome = run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await;

    if let Err(ProjectionError::LeadershipBusy { projector }) = &outcome {
        eprintln!("another instance is projecting {projector}");
    }
    // ANCHOR_END: leadership

    // Then: it is refused at once and applies nothing
    assert!(
        matches!(outcome, Err(ProjectionError::LeadershipBusy { projector }) if projector == "catalog")
    );
    assert_eq!(*applied.lock().expect("counter lock"), 0);

    // And: once the leader lets go, the projector runs here
    leadership.release().await?;
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await?;
    assert_eq!(*applied.lock().expect("counter lock"), 4);
    // A separate session can take over as soon as the batch returns.
    let _successor = other_process.try_acquire("catalog").await?;
    Ok(())
}

#[tokio::test]
async fn one_process_at_a_time_leads_a_projector() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    let outcome = contend_for_leadership(database.url()).await;
    database.drop_database().await;
    outcome.expect("leadership is exclusive");
}

async fn share_the_migration_ledger(database_url: String) -> Result<(), Box<dyn Error>> {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await?;
    let store = PostgresEventStore::from_pool(pool.clone());

    // Given: an application owns SQLx's ledger, including a version numbered 1.
    let _ = sqlx::raw_sql(
        "CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, description TEXT NOT NULL, \
         installed_on TIMESTAMPTZ DEFAULT NOW(), success BOOLEAN NOT NULL, checksum BYTEA NOT NULL, execution_time BIGINT NOT NULL); \
         INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (1, 'create catalog', TRUE, '\\x00', 0)",
    ).execute(&pool).await?;

    // When: the two migration sets alternate in the same schema.
    store.try_migrate().await?;
    let _ = sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (20260101000000, 'extend catalog', TRUE, '\\x01', 0)",
    )
    .execute(&pool)
    .await?;
    store.try_migrate().await?;

    // Then: the application sees only its own rows, with the original checksums.
    let rows: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await?;
    assert_eq!(rows, [(1, vec![0]), (20260101000000, vec![1])]);
    acquire_dune(&store).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_migrator_leaves_application_versions_alone() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    let outcome = share_the_migration_ledger(database.url()).await;
    database.drop_database().await;
    outcome.expect("the migration ledgers are independent");
}

#[tokio::test(flavor = "multi_thread")]
async fn constructing_a_checkpoint_store_does_not_migrate() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    // Given: a completely empty database.
    let pool = PgPoolOptions::new()
        .connect(&database.url())
        .await
        .expect("connect");
    // When: constructing checkpoint stores through both connection constructors.
    let defaults = PostgresCheckpointStore::new(database.url()).await;
    let configured =
        PostgresCheckpointStore::with_config(database.url(), PostgresConfig::default()).await;
    // Then: no tables or migration ledgers have appeared.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_tables WHERE schemaname = current_schema()",
    )
    .fetch_all(&pool)
    .await
    .expect("tables");
    pool.close().await;
    database.drop_database().await;
    let _ = defaults.expect("default");
    let _ = configured.expect("configured");
    assert_eq!(tables, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_rejects_a_stale_read_that_records_nothing() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    let outcome = async {
        let store = PostgresEventStore::new(database.url()).await?;
        store.try_migrate().await?;
        append_nothing_after_a_stale_read(&store).await
    }
    .await;
    database.drop_database().await;
    assert!(is_version_conflict(&outcome));
}

/// The grants the two PostgreSQL chapters show, for a role named
/// `library_app`.
const GRANTS: &str = include_str!("grants.sql");

async fn acquire_dune(store: &PostgresEventStore) -> Result<(), CommandError> {
    execute(
        store,
        AcquireCopy {
            copy: copy_stream("7"),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .map(|_| ())
}

fn is_store_failure(result: &Result<(), CommandError>) -> bool {
    matches!(
        result,
        Err(CommandError::EventStoreError(
            EventStoreError::StoreFailure { .. }
        ))
    )
}

fn sqlstate(result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>) -> Option<String> {
    let error = result.err()?;
    Some(error.as_database_error()?.code()?.into_owned())
}

async fn run_as_an_application_role(
    database: &TestDatabase,
    role: &str,
) -> Result<(), Box<dyn Error>> {
    // Given: a schema created by the role that owns it
    let owner = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database.url())
        .await?;
    PostgresEventStore::from_pool(owner.clone())
        .try_migrate()
        .await?;
    let source_id = DeliverySourceId::try_new("library-events")?;
    PostgresProjectionSource::from_pool(owner.clone(), source_id.clone())
        .migrate()
        .await?;
    PostgresProjectionStore::from_pool(owner.clone())
        .migrate()
        .await?;
    let _ = sqlx::query(CATALOG_TABLE).execute(&owner).await?;

    // And: an application role that may read and insert events, as an
    // append-only table seems to ask for
    let _ = sqlx::query(&format!("CREATE ROLE {role} LOGIN PASSWORD 'app'"))
        .execute(&owner)
        .await?;
    let _ = sqlx::query(&format!(
        "GRANT SELECT, INSERT ON eventcore_events TO {role}"
    ))
    .execute(&owner)
    .await?;
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database.url_as(role, "app"))
        .await?;
    let store = PostgresEventStore::from_pool(pool.clone());

    // Then: every append fails, because the version trigger locks the
    // stream's last row with FOR UPDATE as the inserting role
    assert!(is_store_failure(&acquire_dune(&store).await));

    // When: the role receives the event-store grants the guide lists
    let grants = GRANTS.replace("library_app", role);
    let (event_store_grants, projection_grants) = grants
        .split_once("-- ANCHOR: projection_source")
        .ok_or("grants.sql has a projection section")?;
    let _ = sqlx::raw_sql(event_store_grants).execute(&owner).await?;

    // Then: appends still fail, because the source migration's trigger
    // assigns delivery positions as the inserting role too
    assert!(is_store_failure(&acquire_dune(&store).await));

    // When: it receives the projection grants as well
    let (projection_grants, startup_grants) = projection_grants
        .split_once("-- ANCHOR: event_store_startup")
        .ok_or("grants.sql has optional ledger grants")?;
    let _ = sqlx::raw_sql(projection_grants).execute(&owner).await?;

    // Then: commands, a projection with its checkpoint and leadership lock,
    // and command-state snapshots all work
    lend_dune_to_ada(&store).await?;
    let catalog = Catalog::default();
    let applied = Arc::new(Mutex::new(0));
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await?;
    assert_eq!(*applied.lock().expect("counter lock"), 4);
    let snapshot_id = CommandStateSnapshotId::try_new("lending-copy-7")?;
    store
        .save_command_state_snapshot(
            snapshot_id.clone(),
            CommandStateSnapshot::new(
                serde_json::json!({ "open_loans": 1 }),
                HashMap::from([(copy_stream("7"), StreamVersion::new(2))]),
            ),
        )
        .await?;
    assert!(
        store
            .load_command_state_snapshot(snapshot_id)
            .await?
            .is_some()
    );

    // And: so does a transactional projection, and its reset
    let (desks, _announcements) = tokio::sync::mpsc::unbounded_channel();
    let source = PostgresProjectionSource::from_pool(pool.clone(), source_id);
    let destination = PostgresProjectionStore::from_pool(pool.clone());
    let replayed = reset_and_replay_transactional_projection(
        catalog_projector(&desks)?,
        &mut EmptyCatalog,
        &source,
        &destination,
        PostgresProjectionConfig::new(library_events()?),
    )
    .await?;
    assert!(matches!(
        replayed,
        ProjectionRunOutcome::CaughtUp { processed: 2, .. }
    ));

    // And: the role cannot change history. The trigger refuses the UPDATE
    // that the privilege allows, and the missing privileges refuse the rest.
    let update = sqlx::query("UPDATE eventcore_events SET event_type = 'Forged'")
        .execute(&pool)
        .await;
    let delete = sqlx::query("DELETE FROM eventcore_events")
        .execute(&pool)
        .await;
    let truncate = sqlx::query("TRUNCATE eventcore_events CASCADE")
        .execute(&pool)
        .await;
    assert_eq!(sqlstate(update).as_deref(), Some("P0002"));
    assert_eq!(sqlstate(delete).as_deref(), Some("42501"));
    assert_eq!(sqlstate(truncate).as_deref(), Some("42501"));

    // Without ledger grants the constructor still connects and migration
    // errors identify the destination and retain the permission failure.
    let checkpoints = PostgresCheckpointStore::new(database.url_as(role, "app")).await?;
    assert!(matches!(destination.migrate().await,
        Err(eventcore::postgres::projections::TransactionalProjectionError::MigrationFailed { source })
            if source.as_database_error().and_then(|error| error.code()).as_deref() == Some("42501")));
    // And: with read-only access to the ledgers the role can check startup
    // without CREATE, including on a connection built by the checkpoint store.
    let _ = sqlx::raw_sql(startup_grants).execute(&owner).await?;
    store.try_migrate().await?;
    source.migrate().await?;
    destination.migrate().await?;
    checkpoints.try_migrate().await?;
    pool.close().await;
    owner.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_application_role_needs_only_these_grants() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    let role = format!("library_app_{}", Uuid::now_v7().simple());
    let outcome = run_as_an_application_role(&database, &role).await;
    database.drop_database_and_role(&role).await;
    outcome.expect("the documented grants are sufficient");
}
