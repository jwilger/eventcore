//! An event store for services that run as more than one process, backed by
//! PostgreSQL.
//!
//! Choose this backend when several application instances execute commands
//! against the same events, or when your read models already live in
//! PostgreSQL. Commands on different streams commit concurrently (until the
//! [transactional projection source](projections::PostgresProjectionSource::migrate)
//! is installed, after which event inserts queue briefly on one row), commands
//! on the same stream queue inside the server, and one projector leader is
//! enforced across every process connected to the database. It is also the only
//! backend with [transactional projections](projections), which commit a
//! read-model change and the projector's progress in one transaction.
//! Applications usually reach the crate as `eventcore::postgres`, through the
//! `postgres` feature of `eventcore`.
//!
//! # What it guarantees
//!
//! - **Durability.** An append is one PostgreSQL transaction and returns after
//!   the server has acknowledged the commit.
//! - **Many writers.** [`PostgresEventStore`] is `Clone` and shares a connection
//!   pool. An append takes a transaction-scoped advisory lock on every stream
//!   in the command's consistency boundary, checks their versions and inserts
//!   the events, so two commands conflict only when they share a stream.
//! - **Leadership across processes.** Projector leadership is a session-scoped
//!   advisory lock, exclusive across all connections to the database. It needs
//!   a real session: a pooler in transaction mode, such as PgBouncer with
//!   `pool_mode = transaction`, breaks it.
//! - **Checkpoints and command-state snapshots** are rows in the same database
//!   as the events and last as long as it does. If a command-state snapshot's
//!   JSON cannot be decoded, the store warns with its ID and treats it as absent.
//!   The next save can replace it. Database errors still fail the operation.
//! - **Triggers reject `UPDATE`, `DELETE` and `TRUNCATE`** on stored events
//!   with SQLSTATE `P0002`. They protect against mistakes, not the table owner,
//!   who can disable them. Withhold all three privileges from application roles.
//!
//! You pay with a server to operate, a connection pool to size and migrations
//! to run. The crate is tested against PostgreSQL 17.
//!
//! # Example
//!
//! The example connects, applies the schema, appends one event and reads the
//! stream back. It compiles as a doctest but is not run, because it needs a
//! server. Most code passes the store to `eventcore::execute` and uses
//! [`projections`] to build read models.
//!
//! ```no_run
//! use eventcore_postgres::PostgresEventStore;
//! use eventcore_types::{
//!     Event, EventStore, StreamId, StreamVersion, StreamWrites, collect_events,
//! };
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
//! enum LibraryEvent {
//!     MemberJoined { member: StreamId, name: String },
//! }
//!
//! impl Event for LibraryEvent {
//!     fn stream_id(&self) -> &StreamId {
//!         match self {
//!             LibraryEvent::MemberJoined { member, .. } => member,
//!         }
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "LibraryEvent"
//!     }
//! }
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let store = PostgresEventStore::new("postgres://library:secret@localhost/library").await?;
//! store.try_migrate().await?;
//!
//! let member = StreamId::try_new("member-ada")?;
//! let joined = LibraryEvent::MemberJoined {
//!     member: member.clone(),
//!     name: "Ada".to_string(),
//! };
//! let writes = StreamWrites::new()
//!     .register_stream(member.clone(), StreamVersion::new(0))?
//!     .append(joined.clone())?;
//! store.append_events(writes).await?;
//!
//! let events: Vec<LibraryEvent> = collect_events(store.read_stream(member).await?).await?;
//! assert_eq!(events, vec![joined]);
//! # Ok(())
//! # }
//! ```
//!
//! # Configuration
//!
//! [`PostgresConfig`] holds the three pool settings the constructors expose.
//! Its fields are public and it implements `Default`.
//!
//! | Field | Type | Default | Valid values |
//! | --- | --- | --- | --- |
//! | `max_connections` | [`MaxConnections`] | 10 | 1 or more |
//! | `acquire_timeout` | `Duration` | 30 seconds | Any |
//! | `idle_timeout` | `Duration` | 600 seconds | Any |
//!
//! Every type in this crate that owns a pool has `new(url)`, which uses the
//! defaults, and `from_pool(pool)`, which takes an `sqlx` pool you built and
//! ignores `PostgresConfig`. All but
//! [`PostgresProjectionStore`] also have `with_config(url, config)`.
//! [`PostgresProjectionSource`] takes its
//! [`DeliverySourceId`](projections::DeliverySourceId) as a further argument to
//! all three. `sqlx`
//! types appear in these signatures and are not re-exported
//! ([#85](https://github.com/jwilger/eventcore/issues/85)), so add `sqlx` 0.8 to your own dependencies to build a
//! pool.
//!
//! # Schema and migrations
//!
//! Constructors never touch the schema. Call [`PostgresEventStore::try_migrate`]
//! or [`PostgresCheckpointStore::try_migrate`] from a deploy step. Both apply
//! the same nine embedded migrations and skip those already applied. They
//! create, in the first schema on the connection's
//! `search_path`:
//!
//! | Object | Purpose |
//! | --- | --- |
//! | `eventcore_events` | One row per event: `event_id` (a UUIDv7, the primary key), `stream_id`, `stream_version`, `event_type`, `event_data` and `metadata` as `JSONB`, `created_at`. A unique index covers `(stream_id, stream_version)`. |
//! | `eventcore_version_trigger` | Before each insert, assigns the next gap-free version in the stream. |
//! | `eventcore_prevent_update_trigger`, `eventcore_prevent_delete_trigger` | Refuse `UPDATE` and `DELETE` of an event row with SQLSTATE `P0002`. |
//! | `eventcore_prevent_truncate_trigger` | Refuses a whole-table `TRUNCATE` statement with SQLSTATE `P0002`. |
//! | `eventcore_subscription_versions` | One checkpoint row per projector name. |
//! | `eventcore_command_state_snapshots` | Command-state snapshots. |
//! | `eventcore_schema_versions` | EventCore migration versions, descriptions, checksums and application times. |
//!
//! Application SQLx migrations can use the same schema. On upgrade from 3.1.0,
//! stop older migrators, back up the database and run `try_migrate` as the owner.
//! With the event table present, the first migration adopts legacy versions 1–7
//! from `_sqlx_migrations`, checking success and checksums. It leaves that table
//! intact. Before reusing it for application migrations, archive and remove only
//! verified EventCore rows (see [upgrade instructions](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres.md)).
//! The transactional projection runner adds tables through
//! [migrations of its own](projections#setup).
//!
//! # Required privileges
//!
//! Install or upgrade as the schema owner. To call `try_migrate` on a current
//! schema, grant `SELECT` on `eventcore_schema_versions` as well as schema
//! `USAGE`. Otherwise the application needs only schema usage and these grants:
//!
//! ```sql
//! GRANT SELECT, INSERT ON eventcore_events TO library_app;
//! GRANT SELECT, INSERT, UPDATE ON eventcore_subscription_versions TO library_app;
//! GRANT SELECT, INSERT, UPDATE ON eventcore_command_state_snapshots TO library_app;
//! ```
//!
//! After migrating from 3.1.0, revoke `UPDATE` on `eventcore_events`. The
//! version trigger now reads without a row lock; EventCore serializes appends
//! with transaction-scoped advisory locks and the unique stream/version index
//! rejects duplicate versions.
//!
//! # How database errors map
//!
//! The [`EventStore`] and [`EventReader`] methods report
//! [`EventStoreError`]:
//!
//! - Only a verified stream version mismatch becomes
//!   [`EventStoreError::VersionConflict`], which `eventcore::execute` retries.
//!   An insert rejected by the version trigger or stream-version index is
//!   checked again after rollback. An application trigger or unique index
//!   does not cause a retry just because it raises `P0001` or `23505`.
//! - Every other database error, including a pool timeout, a lost connection,
//!   a missing table and a missing privilege, becomes
//!   [`EventStoreError::StoreFailure`] with the operation that failed. The
//!   database's own error is logged at error level as
//!   `[postgres.database_error]`. The original [`sqlx::Error`] is also the
//!   store failure's [`source`](std::error::Error::source). Treat its details
//!   as private diagnostics.
//!
//! Constructors, checkpoints and leadership have error types of their own that
//! keep the `sqlx::Error` as their source: [`PostgresEventStoreError`],
//! [`PostgresCheckpointError`] and [`CoordinationError`].
//!
//! # Projections
//!
//! **`eventcore::run_projection` is deprecated on PostgreSQL.** Use
//! [`run_transactional_projection`].
//! The legacy runner warns at startup but retains UUID checkpoints for
//! compatibility. Stop it and replay into an empty model when migrating;
//! converting a UUID checkpoint would preserve any earlier omissions.
//!
//! The legacy [`EventReader`] orders
//! events by `event_id`, a UUIDv7 generated before the append's transaction
//! commits. With concurrent writers, a transaction that generates its
//! identifiers early and commits late can land behind a checkpoint that has
//! already moved past it, and the projector never sees its events. A writer
//! with a slower clock can cause the same loss even with sequential appends
//! to a single stream ([#67](https://github.com/jwilger/eventcore/issues/67)). A selected row
//! that cannot be decoded stops the run unless the projector opts to skip it.
//!
//! The [`projections`] module provides the runner that avoids the ordering
//! gap. It reads from a delivery sequence assigned in commit order,
//! applies each event and stores the projector's progress in one read-model
//! transaction, and treats an undecodable payload as an error. Use it for a
//! read model in PostgreSQL that must not miss or repeat an event.
//!
//! # Items
//!
//! | Item | Purpose |
//! | --- | --- |
//! | [`PostgresEventStore`] | Events, checkpoints, snapshots and leadership over one pool. Pass it to `execute`. |
//! | [`PostgresConfig`], [`MaxConnections`] | Pool settings. |
//! | [`PostgresCheckpointStore`] | Checkpoints alone. |
//! | [`PostgresProjectorCoordinator`], [`CoordinationGuard`] | Leadership alone, and the guard that holds it. |
//! | [`PostgresEventStoreError`], [`PostgresCheckpointError`], [`CoordinationError`] | Errors of construction, checkpoints and leadership. |
//! | [`projections`] | The transactional projection runner, also re-exported at the crate root. |
//!
//! The crate has no feature flags.
//!
//! # Further reading
//!
//! - [Run on PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres.md): migrations, the restricted
//!   role, pool sizing and failure modes.
//! - [Project transactionally in PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md).
//! - [Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md).

// The migration macro expands to absolute `::sqlx::migrate` paths. Point
// those at the same SQLx core without enabling the facade's cross-driver
// migration feature (which resolves a conflicting SQLite library).
extern crate sqlx as sqlx_facade;
extern crate sqlx_core as sqlx;

use std::{collections::HashMap, sync::Arc, time::Duration};

use eventcore_types::{
    CheckpointStore, CommandStateSnapshot, CommandStateSnapshotId, Event, EventDecodeError,
    EventFilter, EventPage, EventRead, EventReader, EventStore, EventStoreError, EventStream,
    EventStreamSlice, Operation, ProjectorCoordinator, StreamId, StreamPattern, StreamPosition,
    StreamVersion, StreamWrites,
};
use futures::StreamExt;
use nutype::nutype;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx_facade::{
    Connection, Executor, PgConnection, Pool, Postgres, QueryBuilder, Row, Transaction,
    postgres::{PgPoolOptions, PgRow},
    query, query_scalar,
};
use thiserror::Error;
use tracing::{error, info, instrument, warn};
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx_macros::migrate!("./migrations");

mod migration;
pub mod projections;
pub use projections::{
    AfterCommit, BoxedProjectionError, NoopAfterCommit, PostgresProjectionConfig,
    PostgresProjectionMode, PostgresProjectionReset, PostgresProjectionSource,
    PostgresProjectionSourceError, PostgresProjectionStore, PostgresProjector,
    ProjectionConfigurationError, ProjectionFailureContext, ProjectionFailureDecision,
    ProjectionPollSleeper, ProjectionProgress, ProjectionResetAndReplayError, ProjectionResetError,
    ProjectionRetryPolicy, ProjectionRetrySleeper, ProjectionRunOutcome,
    TokioProjectionPollSleeper, TokioProjectionRetrySleeper, TransactionalProjectionError,
    reset_and_replay_transactional_projection, reset_transactional_projection,
    run_transactional_projection,
};

/// Error returned when a [`PostgresEventStore`] cannot be created.
#[derive(Debug, Error)]
pub enum PostgresEventStoreError {
    /// The connection pool could not be opened.
    ///
    /// The server is unreachable, the URL is malformed, or authentication
    /// failed; the source error carries SQLx's detail. Fail startup or try
    /// again after a delay.
    #[error("failed to create postgres connection pool")]
    ConnectionFailed(#[source] sqlx::Error),
}

/// Upper limit on the connections a pool opens, at least 1.
///
/// Used as [`PostgresConfig::max_connections`]. Zero is unrepresentable because
/// the value wraps a [`NonZeroU32`](std::num::NonZeroU32).
///
/// # Examples
///
/// ```
/// use std::num::NonZeroU32;
///
/// use eventcore_postgres::{MaxConnections, PostgresConfig};
///
/// let config = PostgresConfig {
///     max_connections: MaxConnections::new(NonZeroU32::new(25).expect("25 is not zero")),
///     ..PostgresConfig::default()
/// };
///
/// assert_eq!(config.max_connections.to_string(), "25");
/// ```
#[nutype(derive(Debug, Clone, Copy, PartialEq, Eq, Display, AsRef, Into))]
pub struct MaxConnections(std::num::NonZeroU32);

/// Connection pool settings for the constructors named `with_config`.
///
/// `PostgresConfig::default()` gives 10 connections, a 30 second acquire
/// timeout and a 600 second idle timeout. For any other pool option, build an
/// `sqlx` pool yourself and use a `from_pool` constructor, which ignores this
/// type.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use eventcore_postgres::PostgresConfig;
///
/// // Fail fast under load instead of queueing for the default 30 seconds.
/// let config = PostgresConfig {
///     acquire_timeout: Duration::from_secs(3),
///     ..PostgresConfig::default()
/// };
///
/// assert_eq!(config.idle_timeout, Duration::from_secs(600));
/// ```
#[derive(Debug, Clone)]
pub struct PostgresConfig {
    /// Most connections the pool opens at once. Default: 10. At least 1.
    ///
    /// A running projector keeps one connection out of the pool for its
    /// leadership lock, so count one per projector the process runs, plus the
    /// commands you want in flight at once.
    pub max_connections: MaxConnections,
    /// How long an operation waits for a free connection before it fails.
    /// Default: 30 seconds. Any duration is accepted.
    ///
    /// When it expires, a store operation fails with
    /// [`EventStoreError::StoreFailure`].
    pub acquire_timeout: Duration,
    /// How long a connection may sit unused before the pool closes it.
    /// Default: 600 seconds. Any duration is accepted.
    pub idle_timeout: Duration,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        const DEFAULT_MAX_CONNECTIONS: std::num::NonZeroU32 = match std::num::NonZeroU32::new(10) {
            Some(v) => v,
            None => unreachable!(),
        };

        Self {
            max_connections: MaxConnections::new(DEFAULT_MAX_CONNECTIONS),
            acquire_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(600), // 10 minutes
        }
    }
}

/// Event store, event reader, checkpoint store and projector coordinator over
/// one PostgreSQL connection pool.
///
/// Create one at startup with [`new`](Self::new),
/// [`with_config`](Self::with_config) or [`from_pool`](Self::from_pool), apply
/// the schema with [`try_migrate`](Self::try_migrate), and hand clones or
/// references to whatever executes commands. A clone shares the pool. The
/// [crate documentation](crate) has a complete example and describes the
/// schema, the privileges the application's role needs, and how database
/// errors map to [`EventStoreError`].
#[derive(Debug, Clone)]
pub struct PostgresEventStore {
    pool: Pool<Postgres>,
    // Only this store and its clones may write through a guard it issued.
    checkpoint_owner: Arc<()>,
}

impl PostgresEventStore {
    /// Connects to the database at `connection_string` with the default
    /// [`PostgresConfig`].
    ///
    /// The pool opens one connection to prove the server is reachable. The
    /// schema is not touched; call [`try_migrate`](Self::try_migrate).
    ///
    /// # Errors
    ///
    /// Returns [`PostgresEventStoreError::ConnectionFailed`] if the pool cannot
    /// connect.
    pub async fn new<S: Into<String>>(
        connection_string: S,
    ) -> Result<Self, PostgresEventStoreError> {
        Self::with_config(connection_string, PostgresConfig::default()).await
    }

    /// Connects to the database at `connection_string` with the given pool
    /// settings.
    ///
    /// The schema is not touched; call [`try_migrate`](Self::try_migrate).
    ///
    /// # Errors
    ///
    /// Returns [`PostgresEventStoreError::ConnectionFailed`] if the pool cannot
    /// connect.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// use eventcore_postgres::{PostgresConfig, PostgresEventStore};
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let store = PostgresEventStore::with_config(
    ///     "postgres://library:secret@localhost/library",
    ///     PostgresConfig {
    ///         acquire_timeout: Duration::from_secs(3),
    ///         ..PostgresConfig::default()
    ///     },
    /// )
    /// .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn with_config<S: Into<String>>(
        connection_string: S,
        config: PostgresConfig,
    ) -> Result<Self, PostgresEventStoreError> {
        let connection_string = connection_string.into();
        let max_connections: std::num::NonZeroU32 = config.max_connections.into();
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.get())
            .acquire_timeout(config.acquire_timeout)
            .idle_timeout(config.idle_timeout)
            .connect(&connection_string)
            .await
            .map_err(PostgresEventStoreError::ConnectionFailed)?;
        Ok(Self::from_pool(pool))
    }

    /// Wraps an `sqlx` pool that you built.
    ///
    /// Use this for pool options [`PostgresConfig`] does not cover, or to share
    /// one pool between EventCore and your own queries. The pool is used as it
    /// is and no connection is made here. `sqlx` is not re-exported
    /// ([#85](https://github.com/jwilger/eventcore/issues/85)); depend on the same 0.8 line yourself.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use eventcore_postgres::PostgresEventStore;
    /// use sqlx::postgres::PgPoolOptions;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let pool = PgPoolOptions::new()
    ///     .max_connections(20)
    ///     .connect("postgres://library:secret@localhost/library")
    ///     .await?;
    /// let store = PostgresEventStore::from_pool(pool);
    /// # Ok(())
    /// # }
    /// ```
    pub fn from_pool(pool: Pool<Postgres>) -> Self {
        Self {
            pool,
            checkpoint_owner: Arc::new(()),
        }
    }

    /// Runs `SELECT 1` through the pool to check that the server answers.
    ///
    /// Suitable for a readiness probe. Success does not show that the
    /// migrations have run or that the role may write.
    ///
    /// # Errors
    ///
    /// Returns the `sqlx::Error` if no connection can be acquired or the query
    /// fails.
    pub async fn try_ping(&self) -> Result<(), sqlx::Error> {
        let _ = query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Runs `SELECT 1` through the pool and panics if it fails.
    ///
    /// # Panics
    ///
    /// Panics if no connection can be acquired or the query fails. Use
    /// [`try_ping`](Self::try_ping) to handle the error.
    #[cfg_attr(test, mutants::skip)] // infallible: panics on failure
    pub async fn ping(&self) {
        self.try_ping().await.expect("postgres ping failed");
    }

    /// Applies the embedded schema migrations that have not been applied yet.
    ///
    /// A transaction-scoped advisory lock serializes callers. The transaction
    /// validates `eventcore_schema_versions` and applies missing scripts. The
    /// lock is released on commit or rollback, not when the pool closes.
    /// Run as the owner before serving traffic after an upgrade. With a current
    /// ledger, schema usage and `SELECT` on the ledger suffice; no DDL runs.
    /// See [schema and migrations](crate#schema-and-migrations) for legacy adoption.
    ///
    /// # Errors
    ///
    /// Returns SQLx's `MigrateError` if a connection cannot be acquired, a
    /// migration fails, or the ledger contains an unknown version, a changed
    /// checksum, or an unsuccessful legacy migration. If other event-store
    /// tables survive without `eventcore_events`, restore the complete store
    /// instead of initializing an empty log alongside old checkpoints.
    pub async fn try_migrate(&self) -> Result<(), sqlx::migrate::MigrateError> {
        migration::migrate(&self.pool).await
    }

    /// Applies the embedded schema migrations and panics if that fails.
    ///
    /// # Panics
    ///
    /// Panics on any error [`try_migrate`](Self::try_migrate) would return.
    #[cfg_attr(test, mutants::skip)] // infallible: panics on failure
    pub async fn migrate(&self) {
        self.try_migrate().await.expect("postgres migration failed");
    }
}

/// Stores each event as a row of `eventcore_events`, with its payload as
/// `JSONB`.
///
/// A stream's version is the number of events in it; the first event of a
/// stream has `stream_version` 1. Database errors are mapped as the
/// [crate documentation](crate#how-database-errors-map) describes.
impl EventStore for PostgresEventStore {
    /// Returns the events of one stream, oldest first, deserialized from their
    /// stored JSON as `E`.
    ///
    /// A stream that was never written yields no events. The method returns
    /// `Ok` without touching the database; the query runs when the stream is
    /// first polled, and rows are fetched from the server as the stream is
    /// consumed, on one pooled connection held until the stream ends or is
    /// dropped. Failures arrive as items, after which the stream ends: a
    /// database error, including a missing table, as
    /// [`EventStoreError::StoreFailure`], and a payload that does not
    /// deserialize as `E` as [`EventStoreError::DeserializationFailed`]. An
    /// event stored as a different type is returned as `E` whenever its JSON
    /// fits, regardless of routing name. JSONB is decoded directly into `E`,
    /// without rounding large integers through a floating-point value.
    #[instrument(name = "postgres.read_stream", skip(self))]
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        info!(
            stream = %stream_id,
            "[postgres.read_stream] reading events from postgres"
        );

        // Clone the pool (an `Arc` internally) so the returned stream owns its
        // connection handle and can be `'static`. The query uses sqlx's lazy
        // `fetch`, which pulls rows from the database incrementally rather than
        // buffering the entire result set with `fetch_all` — the real memory
        // win behind #364 for large streams.
        let pool = self.pool.clone();

        let stream = async_stream::stream! {
            let mut rows = query(
                "SELECT event_data FROM eventcore_events WHERE stream_id = $1 ORDER BY stream_version ASC",
            )
            .bind(stream_id.as_ref())
            .fetch(&pool);

            while let Some(row) = rows.next().await {
                let row = match row {
                    Ok(row) => row,
                    Err(error) => {
                        yield Err(map_sqlx_error(error, Operation::ReadStream));
                        break;
                    }
                };

                // Decode JSONB directly: Value can round a valid u128 to f64.
                let payload: Json<&RawValue> = match row.try_get("event_data") {
                    Ok(payload) => payload,
                    Err(error) => {
                        yield Err(map_sqlx_error(error, Operation::ReadStream));
                        break;
                    }
                };

                match serde_json::from_str::<E>(payload.0.get()) {
                    Ok(event) => yield Ok(event),
                    Err(error) => {
                        yield Err(EventStoreError::DeserializationFailed {
                            stream_id: stream_id.clone(),
                            detail: error.to_string(),
                        });
                        break;
                    }
                }
            }
        };

        Ok(EventStream::new(stream))
    }

    /// Returns the events of one stream whose version is greater than
    /// `exclusive_version`, oldest first.
    ///
    /// The database seeks to that version; earlier events are not read.
    /// Everything else is as for [`read_stream`](EventStore::read_stream).
    #[instrument(name = "postgres.read_stream_after", skip(self))]
    async fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        let pool = self.pool.clone();
        let version: usize = exclusive_version.into();

        let stream = async_stream::stream! {
            let mut rows = query(
                "SELECT event_data FROM eventcore_events \
                 WHERE stream_id = $1 AND stream_version > $2 \
                 ORDER BY stream_version ASC",
            )
            .bind(stream_id.as_ref())
            .bind(version as i64)
            .fetch(&pool);

            while let Some(row) = rows.next().await {
                let row = match row {
                    Ok(row) => row,
                    Err(error) => {
                        yield Err(map_sqlx_error(error, Operation::ReadStream));
                        break;
                    }
                };

                let payload: Json<&RawValue> = match row.try_get("event_data") {
                    Ok(payload) => payload,
                    Err(error) => {
                        yield Err(map_sqlx_error(error, Operation::ReadStream));
                        break;
                    }
                };

                match serde_json::from_str::<E>(payload.0.get()) {
                    Ok(event) => yield Ok(event),
                    Err(error) => {
                        yield Err(EventStoreError::DeserializationFailed {
                            stream_id: stream_id.clone(),
                            detail: error.to_string(),
                        });
                        break;
                    }
                }
            }
        };

        Ok(EventStream::new(stream))
    }

    /// Appends every event in `writes` in one transaction, or none of them.
    ///
    /// The transaction first takes a transaction-scoped advisory lock for every
    /// registered stream, in stream ID order so that concurrent appends cannot
    /// deadlock, including streams the command only read. Holding those locks,
    /// it compares each stream's current version with the expected one, then
    /// inserts the events; a trigger assigns consecutive versions. Each event
    /// gets a UUIDv7 as its identifier. Appends that share no stream do not
    /// wait for each other, unless
    /// [`PostgresProjectionSource::migrate`](crate::projections::PostgresProjectionSource::migrate)
    /// has been applied: from then on each event insert locks one shared row
    /// from its insert until its commit.
    ///
    /// With no events, the transaction still locks and checks every
    /// registered stream. There is no insert or delivery position.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::VersionConflict`] names the first stream, in stream
    /// ID order, whose version differs from the expected one; nothing has been
    /// written, and `eventcore::execute` retries the command. If an insert
    /// races a direct SQL writer, the store checks for a version mismatch
    /// after rolling back the rejected insert.
    ///
    /// [`EventStoreError::StoreFailure`] reports every other database error.
    /// This includes missing grants on the events table or, if enabled, the
    /// [projection delivery tables](projections#setup).
    #[instrument(name = "postgres.append_events", skip(self, writes))]
    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let expected_versions = writes.expected_versions().clone();
        let entries = writes.into_entries();

        info!(
            stream_count = expected_versions.len(),
            event_count = entries.len(),
            "[postgres.append_events] appending events to postgres"
        );

        // Build expected versions JSON for the trigger
        let expected_versions_json: Value = expected_versions
            .iter()
            .map(|(stream_id, version)| {
                (stream_id.as_ref().to_string(), json!(version.into_inner()))
            })
            .collect();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| map_sqlx_error(error, Operation::BeginTransaction))?;

        validate_expected_versions(&mut tx, &expected_versions).await?;

        // Set expected versions in session config for trigger validation
        let _ = query("SELECT set_config('eventcore.expected_versions', $1, true)")
            .bind(expected_versions_json.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|error| map_sqlx_error(error, Operation::SetExpectedVersions))?;

        // Insert all events with a single multi-row INSERT per chunk. The
        // BEFORE INSERT trigger still assigns gap-free stream versions and
        // enforces optimistic concurrency for each row in VALUES order,
        // exactly as it did for the previous per-event loop — replacing N
        // round-trips with one statement. Chunking keeps the bound-parameter
        // count well under Postgres' 65535-parameter limit (5 binds/event).
        // Drop the type-erased event value and keep just the Send + Sync
        // fields used for SQL binding, so the insert loop stays Send.
        let rows: Vec<(StreamId, &'static str, Box<RawValue>)> = entries
            .into_iter()
            .map(|entry| (entry.stream_id, entry.event_type, entry.event_data))
            .collect();

        const MAX_EVENTS_PER_INSERT: usize = 1000;
        for chunk in rows.chunks(MAX_EVENTS_PER_INSERT) {
            let mut builder = QueryBuilder::<Postgres>::new(
                "INSERT INTO eventcore_events (event_id, stream_id, event_type, event_data, metadata) ",
            );
            let _ = builder.push_values(chunk, |mut row, (stream_id, event_type, event_data)| {
                let _ = row
                    .push_bind(Uuid::now_v7())
                    .push_bind(stream_id.as_ref())
                    .push_bind(*event_type)
                    .push_bind(Json(event_data))
                    .push_bind(Json(json!({})));
            });
            if let Err(error) = builder.build().execute(&mut *tx).await {
                if let Some(db) = error.as_database_error()
                    && is_version_rejection(
                        db.code().as_deref(),
                        db.table(),
                        db.constraint(),
                        db.message(),
                    )
                {
                    // A direct SQL writer may bypass the advisory locks. The
                    // failed transaction cannot read, and an index violation
                    // has no portable stream/version fields. Recheck the
                    // original expectations after discarding the whole batch.
                    tx.rollback()
                        .await
                        .map_err(|rollback| map_sqlx_error(rollback, Operation::AppendEvents))?;
                    let mut check = self
                        .pool
                        .begin()
                        .await
                        .map_err(|error| map_sqlx_error(error, Operation::BeginTransaction))?;
                    validate_expected_versions(&mut check, &expected_versions).await?;
                }
                return Err(map_sqlx_error(error, Operation::AppendEvents));
            }
        }

        tx.commit()
            .await
            .map_err(|error| map_sqlx_error(error, Operation::CommitTransaction))?;

        Ok(EventStreamSlice)
    }

    /// Returns the snapshot stored under `snapshot_id`, or `None` if missing or
    /// its JSON cannot be decoded as a [`CommandStateSnapshot`]. In the latter
    /// case the store warns with the ID so `execute` can replay from events.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if the query fails or the
    /// database columns have incompatible types.
    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        let row = query(
            "SELECT state, stream_versions, replay_checkpoints \
             FROM eventcore_command_state_snapshots \
             WHERE snapshot_id = $1",
        )
        .bind(snapshot_id.as_ref())
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| map_sqlx_error(error, Operation::LoadCommandStateSnapshot))?;

        match row {
            Some(row) => decode_snapshot(&row, &snapshot_id)
                .map_err(|error| map_sqlx_error(error, Operation::LoadCommandStateSnapshot)),
            None => Ok(None),
        }
    }

    /// Stores a snapshot under `snapshot_id` unless a newer one is already
    /// there.
    ///
    /// The store locks the existing row until commit. It warns and replaces
    /// undecodable snapshot JSON. A readable snapshot is replaced only if the
    /// new snapshot [covers](CommandStateSnapshot::covers) it. Otherwise the
    /// call returns `Ok` and leaves the row alone.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if the transaction fails.
    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        let save_error = |error| map_sqlx_error(error, Operation::SaveCommandStateSnapshot);
        let mut tx = self.pool.begin().await.map_err(save_error)?;
        // FOR UPDATE cannot lock a missing row. Let the unique key decide
        // concurrent first inserts, then lock the winner before comparing.
        let inserted = query(
            "INSERT INTO eventcore_command_state_snapshots
                 (snapshot_id, state, stream_versions, replay_checkpoints, updated_at)
             VALUES ($1, $2, $3, $4, NOW())
             ON CONFLICT (snapshot_id) DO NOTHING",
        )
        .bind(snapshot_id.as_ref())
        .bind(Json(&snapshot.state))
        .bind(Json(&snapshot.stream_versions))
        .bind(Json(&snapshot.replay_checkpoints))
        .execute(&mut *tx)
        .await
        .map_err(save_error)?;

        if inserted.rows_affected() == 0 {
            let row = query(
                "SELECT state, stream_versions, replay_checkpoints
                 FROM eventcore_command_state_snapshots
                 WHERE snapshot_id = $1 FOR UPDATE",
            )
            .bind(snapshot_id.as_ref())
            .fetch_one(&mut *tx)
            .await
            .map_err(save_error)?;
            let current = decode_snapshot(&row, &snapshot_id).map_err(save_error)?;
            if current.is_none_or(|current| snapshot.covers(&current)) {
                let _ = query(
                    "UPDATE eventcore_command_state_snapshots
                     SET state = $2, stream_versions = $3, replay_checkpoints = $4, updated_at = NOW()
                     WHERE snapshot_id = $1",
                )
                .bind(snapshot_id.as_ref())
                .bind(Json(snapshot.state))
                .bind(Json(snapshot.stream_versions))
                .bind(Json(snapshot.replay_checkpoints))
                .execute(&mut *tx)
                .await
                .map_err(save_error)?;
            }
        }
        tx.commit().await.map_err(save_error)
    }
}

fn decode_snapshot(
    row: &PgRow,
    snapshot_id: &CommandStateSnapshotId,
) -> Result<Option<CommandStateSnapshot>, sqlx::Error> {
    // Check every SQL column before interpreting the JSON. A schema or driver
    // error must not turn into permission to overwrite a valid snapshot.
    let Json(state): Json<&RawValue> = row.try_get("state")?;
    let Json(versions): Json<&RawValue> = row.try_get("stream_versions")?;
    let Json(checkpoints): Json<&RawValue> = row.try_get("replay_checkpoints")?;
    let decode = || -> serde_json::Result<_> {
        Ok(CommandStateSnapshot::new(
            serde_json::from_str(state.get())?,
            serde_json::from_str(versions.get())?,
        )
        .with_replay_checkpoints(serde_json::from_str(checkpoints.get())?))
    };
    Ok(decode()
        .inspect_err(|_| {
            warn!(%snapshot_id, "Ignoring unreadable command-state snapshot");
        })
        .ok())
}

async fn save_checkpoint<'c>(
    executor: impl Executor<'c, Database = Postgres>,
    name: &str,
    position: StreamPosition,
) -> Result<(), sqlx::Error> {
    let _ = query(
        "INSERT INTO eventcore_subscription_versions (subscription_name, last_position, updated_at)
         VALUES ($1, $2, NOW())
         ON CONFLICT (subscription_name) DO UPDATE SET last_position = $2, updated_at = NOW()",
    )
    .bind(name)
    .bind(position.into_inner())
    .execute(executor)
    .await?;
    Ok(())
}

async fn load_checkpoint(
    pool: &Pool<Postgres>,
    name: &str,
) -> Result<Option<StreamPosition>, PostgresCheckpointError> {
    query_scalar::<_, Uuid>(
        "SELECT last_position FROM eventcore_subscription_versions WHERE subscription_name = $1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    .map(|position| position.map(StreamPosition::new))
    .map_err(PostgresCheckpointError::DatabaseError)
}

/// Keeps one checkpoint per projector name in the
/// `eventcore_subscription_versions` table, in the same database as the events.
impl CheckpointStore for PostgresEventStore {
    type Error = PostgresCheckpointError;

    /// Returns the position last saved for `name`, or `None` if the projector
    /// has no checkpoint.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresCheckpointError::DatabaseError`] if the query fails
    /// or the stored position does not decode as a UUID.
    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        load_checkpoint(&self.pool, name).await
    }

    /// Stores `position` as the checkpoint for `name`, replacing any earlier
    /// value and recording the time of the update.
    ///
    /// The store does not compare positions, so saving an earlier position
    /// moves the checkpoint backwards.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresCheckpointError::DatabaseError`] if the statement
    /// fails.
    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        save_checkpoint(&self.pool, name, position)
            .await
            .map_err(PostgresCheckpointError::DatabaseError)
    }
}

/// Locks and validates every stream declared by an append before any event rows
/// are inserted. This includes read-only command participants and empty streams.
///
/// Acquiring transaction-scoped advisory locks in stream-id order means concurrent
/// appends serialize their checks for every participating stream without creating
/// a lock-order deadlock. The locks are held until commit or rollback, so a stream
/// cannot advance after its version has been validated and before this append
/// commits. The existing trigger remains responsible for gap-free version
/// assignment within each emitted stream.
async fn validate_expected_versions(
    tx: &mut Transaction<'_, Postgres>,
    expected_versions: &HashMap<StreamId, StreamVersion>,
) -> Result<(), EventStoreError> {
    let mut expected_streams: Vec<_> = expected_versions.iter().collect();
    expected_streams.sort_unstable_by(|(left, _), (right, _)| left.as_ref().cmp(right.as_ref()));

    for (stream_id, _) in &expected_streams {
        let _ = query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(stream_id.as_ref())
            .execute(&mut **tx)
            .await
            .map_err(|error| map_sqlx_error(error, Operation::AppendEvents))?;
    }

    for (stream_id, expected_version) in expected_streams {
        let current_version: i64 = query_scalar(
            "SELECT COALESCE(MAX(stream_version), 0) FROM eventcore_events WHERE stream_id = $1",
        )
        .bind(stream_id.as_ref())
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| map_sqlx_error(error, Operation::AppendEvents))?;
        let current_version = usize::try_from(current_version)
            .map_err(|error| EventStoreError::store_failure(Operation::AppendEvents, error))?;
        let actual = StreamVersion::new(current_version);

        if actual != *expected_version {
            warn!(
                stream = %stream_id,
                expected = expected_version.into_inner(),
                actual = actual.into_inner(),
                "[postgres.version_conflict] optimistic concurrency check failed"
            );
            return Err(EventStoreError::VersionConflict {
                stream_id: stream_id.clone(),
                expected: *expected_version,
                actual,
            });
        }
    }

    Ok(())
}

/// Reads events across all streams in the order of their event identifiers.
///
/// Use with `eventcore::run_projection` is deprecated. Each event's
/// identifier is a UUIDv7 generated by the appending process before its
/// transaction commits, and the same value is its [`StreamPosition`]. That
/// order can differ from stream order when writers' clocks disagree, even
/// for sequential writes. Stream reads by version are unaffected. With concurrent
/// writers, an append that generated its identifiers early and commits late
/// becomes visible behind positions a reader has already passed, and a
/// projector whose checkpoint has moved on never receives those events
/// ([#67](https://github.com/jwilger/eventcore/issues/67)). The [transactional runner](projections) reads a sequence
/// assigned in commit order and does not have this gap.
impl EventReader for PostgresEventStore {
    const PROJECTION_DEPRECATION: Option<&'static str> = Some(
        "run_projection on PostgreSQL is deprecated: UUID checkpoints can permanently miss events after overlapping writes or clock skew; use run_transactional_projection and replay into an empty read model",
    );

    type Error = EventStoreError;

    /// Returns up to one page of events matching `filter`, in position order,
    /// each with its position.
    ///
    /// The page starts after [`EventPage::after_position`], or at the first
    /// event when that is `None`. Events are selected in SQL by event type
    /// name (an explicit filter or the current and previous names of `E`)
    /// and by stream, and the page limit counts selected rows.
    ///
    /// A stream prefix is literal and case-sensitive, including `_` and `%`.
    /// Both this reader and the transactional source translate a pattern
    /// to an anchored regex with C collation for [`StreamPattern::matches`]
    /// semantics, including `[!...]` negation and recursive `**` components.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if the query or row extraction
    /// fails and [`EventStoreError::DeserializationFailed`] if a selected
    /// payload does not decode as `E`.
    async fn read_events<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        self.read_event_results(filter, page)
            .await?
            .into_iter()
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    async fn read_event_results<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<EventRead<E>>, Self::Error> {
        // The legacy UUID cursor orders identifiers, not transaction commits.
        let after_event_id: Option<Uuid> = page.after_position().map(|p| p.into_inner());
        let limit: i64 = page.limit().into_inner() as i64;

        let names = filter.event_type_names::<E>();

        // Glob pattern pushdown translates the pattern to an anchored POSIX
        // regex matched with the `~` operator (ADR-0047). The translation
        // escapes all regex metacharacters in literal segments so user input
        // cannot inject regex syntax.
        let pattern_regex = filter.stream_pattern().map(glob_to_anchored_regex);

        // Build the query dynamically so prefix XOR pattern, the optional
        // cursor, and the event_type predicate compose without a combinatorial
        // explosion of hand-written query strings.
        let mut builder = QueryBuilder::<Postgres>::new(
            "SELECT event_id, event_data, stream_id, event_type FROM eventcore_events WHERE event_type = ANY(",
        );
        let _ = builder.push_bind(names).push(")");

        if let Some(after_id) = after_event_id {
            let _ = builder.push(" AND event_id > ").push_bind(after_id);
        }

        if let Some(prefix) = filter.stream_prefix() {
            let _ = builder
                .push(" AND starts_with(stream_id, ")
                .push_bind(prefix.as_ref())
                .push(")");
        } else if let Some(regex) = pattern_regex {
            let _ = builder
                .push(" AND stream_id COLLATE \"C\" ~ ")
                .push_bind(regex);
        }

        let _ = builder.push(" ORDER BY event_id LIMIT ").push_bind(limit);

        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(|error| map_sqlx_error(error, Operation::ReadEvents))?;

        rows.into_iter()
            .map(|row| {
                let read_error = |error| map_sqlx_error(error, Operation::ReadEvents);
                // Keep JSON decoding inside the positioned result. Even valid
                // JSONB can exceed serde_json's nesting or numeric limits.
                let event_data: Json<&RawValue> = row.try_get("event_data").map_err(read_error)?;
                let event_id: Uuid = row.try_get("event_id").map_err(read_error)?;
                let stream_id: &str = row.try_get("stream_id").map_err(read_error)?;
                EventDecodeError::at_position(
                    StreamPosition::new(event_id),
                    stream_id,
                    row.try_get("event_type").map_err(read_error)?,
                    serde_json::from_str(event_data.0.get()),
                )
            })
            .collect()
    }
}

/// Both readers bind this expression with C collation so ranges use code
/// point order, independent of the database's default locale (ADR-0047).
fn glob_to_anchored_regex(glob: &StreamPattern) -> String {
    let mut regex = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.next_if_eq(&'*').is_some() => {
                // Validation admits ** only as a whole component. Its separator
                // belongs to the wildcard: **/x also selects x at the root.
                let _ = chars.next_if(|c| std::path::is_separator(*c));
                if chars.peek().is_none() {
                    regex.push_str(".*");
                } else if cfg!(windows) {
                    regex.push_str(r"(?:.*[/\\])?");
                } else {
                    regex.push_str("(?:.*/)?");
                }
            }
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '[' => {
                let negated = chars.next_if_eq(&'!').is_some();
                // The first member, even ']', is never the closing bracket.
                let mut members: Vec<_> = chars.next().into_iter().collect();
                members.extend(chars.by_ref().take_while(|&c| c != ']'));
                regex.push_str(&glob_class(&members, negated, cfg!(windows)));
            }
            // PostgreSQL text cannot carry a literal NUL, even in a pattern.
            '\0' => regex.push_str(r"\U00000000"),
            #[cfg(windows)]
            '/' | '\\' => regex.push_str(r"[/\\]"),
            other => regex.push_str(&regex_escape(&other.to_string())),
        }
    }
    regex.push('$');
    regex
}

/// Parse ranges just as `glob` does. Encode members as PostgreSQL character
/// escapes so punctuation cannot become regex syntax (even inside a class).
fn glob_class(mut members: &[char], negated: bool, windows: bool) -> String {
    let mut body = String::new();
    while let [first, rest @ ..] = members {
        if let ['-', last, tail @ ..] = rest {
            if first <= last {
                body.push_str(&format!(r"\U{:08x}-\U{:08x}", *first as u32, *last as u32));
            }
            members = tail;
        } else {
            match first {
                '/' | '\\' if windows => body.push_str(r"/\\"),
                _ => body.push_str(&format!(r"\U{:08x}", *first as u32)),
            }
            members = rest;
        }
    }
    match (body.is_empty(), negated) {
        // Descending ranges are empty in glob, but invalid in PostgreSQL.
        (true, false) => "(?!)".into(),
        (true, true) => ".".into(),
        (false, false) => format!("[{body}]"),
        (false, true) => format!("[^{body}]"),
    }
}

/// Escape every POSIX-regex metacharacter in a literal segment so it matches
/// itself, preventing regex injection from stream-pattern input.
fn regex_escape(literal: &str) -> String {
    const METACHARACTERS: &[char] = &[
        '.', '^', '$', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '\\',
    ];
    let mut escaped = String::with_capacity(literal.len());
    for c in literal.chars() {
        if METACHARACTERS.contains(&c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

// SQLSTATE alone is ambiguous: applications can install their own unique
// indexes and RAISE EXCEPTION defaults to P0001. These are candidates only;
// the subsequent read, not the database message, supplies the conflict.
fn is_version_rejection(
    code: Option<&str>,
    table: Option<&str>,
    constraint: Option<&str>,
    message: &str,
) -> bool {
    match code {
        Some("23505") => matches!(
            (table, constraint),
            (
                Some("eventcore_events"),
                Some("eventcore_events_stream_version_idx")
            )
        ),
        Some("P0001") => message
            .strip_prefix("version_conflict: stream \"")
            .and_then(|rest| rest.rsplit_once("\" expected version "))
            .and_then(|(_, versions)| versions.split_once(", actual "))
            .is_some_and(|(expected, actual)| {
                expected.parse::<u64>().is_ok() && actual.parse::<u64>().is_ok()
            }),
        _ => false,
    }
}

fn map_sqlx_error(error: sqlx::Error, operation: Operation) -> EventStoreError {
    error!(
        error = %error,
        operation = %operation,
        "[postgres.database_error] database operation failed"
    );
    EventStoreError::store_failure(operation, error)
}

/// Error returned by the PostgreSQL [`CheckpointStore`] implementations and by
/// the constructors of [`PostgresCheckpointStore`].
#[derive(Debug, Error)]
pub enum PostgresCheckpointError {
    /// [`PostgresCheckpointStore::new`] or
    /// [`with_config`](PostgresCheckpointStore::with_config) could not open its
    /// connection pool.
    ///
    /// Check the connection string and that the server is reachable.
    #[error("failed to create postgres connection pool")]
    ConnectionFailed(#[source] sqlx::Error),

    /// A checkpoint query failed. A missing
    /// `eventcore_subscription_versions` table means the migrations have not
    /// run.
    #[error("database operation failed: {0}")]
    DatabaseError(#[source] sqlx::Error),
}

/// Checkpoint storage in PostgreSQL, separate from the event store.
///
/// [`PostgresEventStore`] already implements [`CheckpointStore`] over the same
/// table; use this type for code that takes a checkpoint store of its own.
/// Checkpoints are rows of `eventcore_subscription_versions`: the projector's
/// name, the last position as a UUID, and the time of the last update. The
/// position is a cursor in the order described on
/// [`PostgresEventStore`'s `EventReader` implementation](PostgresEventStore#impl-EventReader-for-PostgresEventStore),
/// not a commit order. A clone shares the pool.
///
/// Unlike 3.1.0, no constructor runs migrations. Call [`try_migrate`](Self::try_migrate)
/// explicitly unless a deploy step has already prepared the event store.
#[derive(Debug, Clone)]
pub struct PostgresCheckpointStore {
    pool: Pool<Postgres>,
}

impl PostgresCheckpointStore {
    /// Connects with the default [`PostgresConfig`] without migrating.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresCheckpointError::ConnectionFailed`] if the pool cannot connect.
    pub async fn new<S: Into<String>>(
        connection_string: S,
    ) -> Result<Self, PostgresCheckpointError> {
        Self::with_config(connection_string, PostgresConfig::default()).await
    }

    /// Connects with the given pool settings without migrating.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresCheckpointError::ConnectionFailed`] if the pool cannot connect.
    pub async fn with_config<S: Into<String>>(
        connection_string: S,
        config: PostgresConfig,
    ) -> Result<Self, PostgresCheckpointError> {
        let connection_string = connection_string.into();
        let max_connections: std::num::NonZeroU32 = config.max_connections.into();
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.get())
            .acquire_timeout(config.acquire_timeout)
            .idle_timeout(config.idle_timeout)
            .connect(&connection_string)
            .await
            .map_err(PostgresCheckpointError::ConnectionFailed)?;

        Ok(Self { pool })
    }

    /// Applies the full event-store schema, including the checkpoint table.
    ///
    /// # Errors
    ///
    /// Returns the same migration errors as [`PostgresEventStore::try_migrate`].
    pub async fn try_migrate(&self) -> Result<(), sqlx::migrate::MigrateError> {
        migration::migrate(&self.pool).await
    }

    /// Applies the full event-store schema, including the checkpoint table.
    ///
    /// # Panics
    ///
    /// Panics on any error [`try_migrate`](Self::try_migrate) would return.
    pub async fn migrate(&self) {
        self.try_migrate().await.expect("postgres migration failed");
    }

    /// Wraps an `sqlx` pool that you built, without connecting or migrating.
    ///
    /// Before loading or saving checkpoints, create `eventcore_subscription_versions`
    /// with [`try_migrate`](Self::try_migrate) or [`PostgresEventStore::try_migrate`].
    pub fn from_pool(pool: Pool<Postgres>) -> Self {
        Self { pool }
    }
}

/// Keeps one checkpoint per projector name in the
/// `eventcore_subscription_versions` table.
impl CheckpointStore for PostgresCheckpointStore {
    type Error = PostgresCheckpointError;

    /// Returns the position last saved for `name`, or `None` if the projector
    /// has no checkpoint.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresCheckpointError::DatabaseError`] if the query fails
    /// or the stored position does not decode as a UUID.
    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        load_checkpoint(&self.pool, name).await
    }

    /// Stores `position` as the checkpoint for `name`, replacing any earlier
    /// value without comparing the two.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresCheckpointError::DatabaseError`] if the statement
    /// fails.
    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        save_checkpoint(&self.pool, name, position)
            .await
            .map_err(PostgresCheckpointError::DatabaseError)
    }
}

// ============================================================================
// PostgresProjectorCoordinator - Distributed projector coordination via Postgres
// ============================================================================

/// Error returned by the PostgreSQL [`ProjectorCoordinator`] implementations
/// and by the constructors of [`PostgresProjectorCoordinator`].
///
/// On acquisition `eventcore::run_projection` reports a busy lock as
/// `ProjectionError::LeadershipBusy` and other failures as `CoordinationFailed`.
/// A failed session check ends the run with `LeadershipLost`.
/// On release the runner logs a warning and preserves the run result.
#[derive(Debug, Error)]
pub enum CoordinationError {
    /// Another database session holds the advisory lock for
    /// `subscription_name`, so that projector is already running somewhere.
    ///
    /// This is the normal result on a standby instance. Try again later; the
    /// lock frees when PostgreSQL unlocks it or ends the owning session.
    #[error(
        "leadership not acquired for subscription '{subscription_name}': another instance holds the lock"
    )]
    LeadershipNotAcquired {
        /// Projector name whose lock is held by another session.
        subscription_name: String,
    },

    /// A database operation failed during setup, acquisition, a check or release.
    ///
    /// [`PostgresProjectorCoordinator::new`] or `with_config` could not open
    /// its pool, no connection became free within the pool's acquire timeout,
    /// or locking, unlocking or closing the session failed. Read the source error; an exhausted pool
    /// means it is too small for the projectors the process runs.
    #[error("database operation failed: {0}")]
    DatabaseError(#[source] sqlx::Error),
}

/// Proof of leadership for one projector name, returned by the PostgreSQL
/// [`ProjectorCoordinator::try_acquire`] implementations.
///
/// The guard owns the pooled connection on which the session-scoped advisory
/// lock was taken, because PostgreSQL releases such a lock only on the session
/// that took it or when that session ends. The connection stays out of the
/// pool for as long as the guard lives.
///
/// Await [`release`](Self::release) for a confirmed handoff. `run_projection`
/// does so before returning. Dropping the guard instead discards its session,
/// even outside Tokio. PostgreSQL then releases the lock when it detects the
/// disconnect, which can take time after a network partition. Returning a
/// locked session to the pool would **not** release its lock.
pub struct CoordinationGuard {
    lock_key: i64,
    checkpoint_owner: Option<Arc<()>>,
    subscription_name: String,
    connection: Option<sqlx::pool::PoolConnection<Postgres>>,
    runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for CoordinationGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoordinationGuard")
            .field("lock_key", &self.lock_key)
            .finish_non_exhaustive()
    }
}

impl CoordinationGuard {
    fn session(&mut self) -> &mut PgConnection {
        // Only consuming release and Drop can take the connection.
        self.connection
            .as_deref_mut()
            .expect("live guard owns its session")
    }

    /// Unlocks on the owning session, then closes it.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinationError::DatabaseError`] if PostgreSQL cannot
    /// confirm the unlock or the connection fails to close.
    pub async fn release(mut self) -> Result<(), CoordinationError> {
        let Some(connection) = self.connection.as_mut() else {
            return Ok(());
        };
        let unlocked: bool = query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(self.lock_key)
            .fetch_one(&mut **connection)
            .await
            .map_err(CoordinationError::DatabaseError)?;
        if !unlocked {
            return Err(CoordinationError::DatabaseError(sqlx::Error::Protocol(
                "session no longer held the projector lock".into(),
            )));
        }
        if let Some(connection) = self.detach() {
            connection
                .close()
                .await
                .map_err(CoordinationError::DatabaseError)?;
        }
        Ok(())
    }

    // SQLx can spawn pool maintenance when even an emptied PoolConnection
    // drops (min_connections > 0). Dispose of the wrapper under its runtime
    // before awaiting close: cancellation may drop that future anywhere.
    fn detach(&mut self) -> Option<PgConnection> {
        let _context = self.runtime.enter();
        self.connection
            .take()
            .map(sqlx::pool::PoolConnection::detach)
    }
}

impl Drop for CoordinationGuard {
    fn drop(&mut self) {
        // An interrupted lock query must never recycle a possibly locked session.
        drop(self.detach());
    }
}

/// Projector leadership through PostgreSQL advisory locks, separate from the
/// event store.
///
/// [`PostgresEventStore`] already implements [`ProjectorCoordinator`] the same
/// way; use this type for code that takes a coordinator of its own, or to give
/// leadership locks a pool apart from command traffic. It needs no tables. A
/// clone shares the pool.
///
/// Leadership is exclusive across every process connected to the same database.
/// The lock key is the transactional runner's 64-bit FNV-1a hash of
/// `eventcore:transactional-projection:` followed by the projector name.
/// Stop 3.1.0 legacy runners before upgrading: they omit this prefix. Locks
/// are shared with transactional runs and resets on the same destination
/// database, not their progress. The legacy runner with [`PostgresEventStore`]
/// checks the owning session after each read, checkpoint operation or sleep,
/// and writes checkpoints on that session. A disconnect stops the run when
/// detected but cannot undo or prevent a concurrent application effect.
/// Keys use the single-`bigint` advisory lock
/// space; an application taking its own locks should use the two-integer form, which
/// cannot collide with it.
#[derive(Debug, Clone)]
pub struct PostgresProjectorCoordinator {
    pool: Pool<Postgres>,
}

impl PostgresProjectorCoordinator {
    /// Connects to the database at `connection_string` with the default
    /// [`PostgresConfig`].
    ///
    /// # Errors
    ///
    /// Returns [`CoordinationError::DatabaseError`] if the pool cannot connect.
    pub async fn new<S: Into<String>>(connection_string: S) -> Result<Self, CoordinationError> {
        Self::with_config(connection_string, PostgresConfig::default()).await
    }

    /// Connects to the database at `connection_string` with the given pool
    /// settings.
    ///
    /// Each held leadership keeps one connection out of the pool, so
    /// `max_connections` bounds how many projectors this coordinator can lead
    /// at once.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinationError::DatabaseError`] if the pool cannot connect.
    pub async fn with_config<S: Into<String>>(
        connection_string: S,
        config: PostgresConfig,
    ) -> Result<Self, CoordinationError> {
        let connection_string = connection_string.into();
        let max_connections: std::num::NonZeroU32 = config.max_connections.into();
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.get())
            .acquire_timeout(config.acquire_timeout)
            .idle_timeout(config.idle_timeout)
            .connect(&connection_string)
            .await
            .map_err(CoordinationError::DatabaseError)?;

        Ok(Self { pool })
    }

    /// Wraps an `sqlx` pool that you built, without connecting.
    ///
    /// The pool must reach PostgreSQL directly or through a pooler in session
    /// mode; a transaction-mode pooler does not keep the session that holds the
    /// lock.
    pub fn from_pool(pool: Pool<Postgres>) -> Self {
        Self { pool }
    }
}

/// Preserve the original transactional runner's namespace and key on upgrade.
///
/// This uses the FNV-1a algorithm (64-bit) which produces deterministic output
/// across Rust versions, unlike `DefaultHasher` which is explicitly not stable.
fn advisory_lock_key(subscription_name: &str) -> i64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001B3;

    let mut hash = FNV_OFFSET_BASIS;
    for byte in b"eventcore:transactional-projection:"
        .iter()
        .chain(subscription_name.as_bytes())
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash as i64
}

/// Try to acquire a PostgreSQL advisory lock for the given subscription name
/// using the provided connection pool.
async fn try_acquire_advisory_lock(
    pool: &Pool<Postgres>,
    subscription_name: &str,
    checkpoint_owner: Option<Arc<()>>,
) -> Result<CoordinationGuard, CoordinationError> {
    let lock_key = advisory_lock_key(subscription_name);

    // Acquire a dedicated connection from the pool.
    // This connection MUST be kept for the lifetime of the guard because
    // PostgreSQL advisory locks are session-scoped.
    let connection = pool
        .acquire()
        .await
        .map_err(CoordinationError::DatabaseError)?;
    // Protect the session before submitting the query: cancellation can
    // happen after PostgreSQL grants the lock but before we see its answer.
    let mut guard = CoordinationGuard {
        lock_key,
        subscription_name: subscription_name.to_owned(),
        checkpoint_owner,
        connection: Some(connection),
        runtime: tokio::runtime::Handle::current(),
    };
    let acquired: bool = query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(lock_key)
        .fetch_one(guard.session())
        .await
        .map_err(CoordinationError::DatabaseError)?;

    if acquired {
        Ok(guard)
    } else {
        Err(CoordinationError::LeadershipNotAcquired {
            subscription_name: subscription_name.to_string(),
        })
    }
}

/// Grants leadership for a projector name to one database session at a time.
impl ProjectorCoordinator for PostgresProjectorCoordinator {
    type Error = CoordinationError;
    type Guard = CoordinationGuard;

    fn is_contention(error: &Self::Error) -> bool {
        matches!(error, CoordinationError::LeadershipNotAcquired { .. })
    }

    async fn check_leadership(&self, guard: &mut Self::Guard) -> Result<(), Self::Error> {
        guard
            .session()
            .ping()
            .await
            .map_err(CoordinationError::DatabaseError)
    }

    /// A standalone lock has no associated checkpoint store. Refuse the write
    /// rather than authorize a fallback to a different, unfenced connection.
    /// Use [`PostgresEventStore`] for the combined projection backend.
    async fn save_checkpoint_on_session(
        &self,
        _guard: &mut Self::Guard,
        _name: &str,
        _position: StreamPosition,
    ) -> Option<Result<(), Self::Error>> {
        Some(Err(CoordinationError::DatabaseError(sqlx::Error::Protocol(
            "standalone projector lock cannot authorize checkpoint writes; use PostgresEventStore".into(),
        ))))
    }

    /// Takes leadership for `subscription_name` if no session holds it.
    ///
    /// The call takes a connection from the pool, waiting up to the pool's
    /// acquire timeout for one, and runs `pg_try_advisory_lock` on it, which
    /// never waits for the lock itself. On success the connection stays with
    /// the returned [`CoordinationGuard`].
    ///
    /// # Errors
    ///
    /// [`CoordinationError::LeadershipNotAcquired`] if another session, in this
    /// process or any other, holds the lock, and
    /// [`CoordinationError::DatabaseError`] if no connection could be acquired
    /// or the query failed.
    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        try_acquire_advisory_lock(&self.pool, subscription_name, None).await
    }

    async fn release(&self, guard: Self::Guard) -> Result<(), Self::Error> {
        guard.release().await
    }
}

/// Grants leadership for a projector name to one database session at a time,
/// using connections from the store's pool.
///
/// The lock is the same one [`PostgresProjectorCoordinator`] takes, so the two
/// types exclude each other for the same name. A running projector keeps one
/// of the store's connections for as long as it leads.
impl ProjectorCoordinator for PostgresEventStore {
    type Error = CoordinationError;
    type Guard = CoordinationGuard;

    fn is_contention(error: &Self::Error) -> bool {
        PostgresProjectorCoordinator::is_contention(error)
    }

    async fn check_leadership(&self, guard: &mut Self::Guard) -> Result<(), Self::Error> {
        guard
            .session()
            .ping()
            .await
            .map_err(CoordinationError::DatabaseError)
    }

    /// Writes on the lock-owning session, never a replacement connection:
    /// a successor may already own the lock. Rejects guards acquired for
    /// another name, from a standalone coordinator or from a different store.
    /// Clones of this store share the same identity.
    async fn save_checkpoint_on_session(
        &self,
        guard: &mut Self::Guard,
        name: &str,
        position: StreamPosition,
    ) -> Option<Result<(), Self::Error>> {
        if guard.subscription_name != name
            || guard
                .checkpoint_owner
                .as_ref()
                .is_none_or(|owner| !Arc::ptr_eq(owner, &self.checkpoint_owner))
        {
            return Some(Err(CoordinationError::DatabaseError(
                sqlx::Error::Protocol(
                    "checkpoint store or name does not match projector lock".into(),
                ),
            )));
        }
        Some(
            save_checkpoint(guard.session(), name, position)
                .await
                .map_err(CoordinationError::DatabaseError),
        )
    }

    /// Takes leadership for `subscription_name` if no session holds it.
    ///
    /// Behaves as
    /// [`PostgresProjectorCoordinator`'s implementation](PostgresProjectorCoordinator#impl-ProjectorCoordinator-for-PostgresProjectorCoordinator)
    /// does, on a connection from this store's pool.
    ///
    /// # Errors
    ///
    /// [`CoordinationError::LeadershipNotAcquired`] if another session holds
    /// the lock, and [`CoordinationError::DatabaseError`] if no connection
    /// could be acquired or the query failed.
    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        try_acquire_advisory_lock(
            &self.pool,
            subscription_name,
            Some(self.checkpoint_owner.clone()),
        )
        .await
    }

    async fn release(&self, guard: Self::Guard) -> Result<(), Self::Error> {
        guard.release().await
    }
}

#[cfg(test)]
#[path = "lib.test.rs"]
mod tests;
