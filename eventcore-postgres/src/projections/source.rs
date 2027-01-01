use std::num::NonZeroU64;

use eventcore_types::{
    BatchSize, DeliveryPosition, DeliverySourceId, DeliveryUpperBound, EventTypeName,
    PersistedEventEnvelope, PersistedEventId, ProjectionSelection, ProjectionSource,
    ProjectionStreamFilter, StreamId, StreamVersion,
};
use serde_json::value::RawValue;
use sqlx_facade::{
    Pool, Postgres, QueryBuilder, Row,
    postgres::{PgPoolOptions, PgRow},
    query_scalar,
};
use thiserror::Error;
use uuid::Uuid;

use super::migration::run_component_migration;
use crate::PostgresConfig;

const DELIVERY_SOURCE_COMPONENT: &str = "delivery-source";
const DELIVERY_SOURCE_VERSION: i64 = 1;
const DELIVERY_SOURCE_MIGRATION: &str =
    include_str!("../../projection-migrations/0001_delivery_source.sql");

/// Error returned by [`PostgresProjectionSource`].
///
/// Inside a run, the read variants arrive wrapped in
/// [`TransactionalProjectionError::Source`](crate::projections::TransactionalProjectionError::Source).
/// The enum is `#[non_exhaustive]`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PostgresProjectionSourceError {
    /// [`PostgresProjectionSource::new`] or `with_config` could not open its
    /// connection pool. Check the connection string and that the server is
    /// reachable.
    #[error("failed to connect projection source")]
    ConnectionFailed(#[source] sqlx::Error),
    /// [`PostgresProjectionSource::migrate`] failed and was rolled back.
    ///
    /// Common causes are a role that may not create tables or lock
    /// `eventcore_events`, and an event store whose own migrations have not
    /// run, so that `eventcore_events` does not exist.
    #[error("failed to migrate projection source")]
    MigrationFailed(#[source] sqlx::Error),
    /// Reading the high-water mark or a page of events failed.
    ///
    /// A missing `eventcore_projection_delivery_frontier` table means the
    /// source migration has not run. Otherwise run the projection again.
    #[error("failed to read projection delivery source")]
    ReadFailed(#[source] sqlx::Error),
    /// A stored value does not fit the type the delivery contract gives it.
    ///
    /// `field` names the column, for example a stream ID that is empty or a
    /// position that is not positive. The data was damaged or written by an
    /// incompatible version; it cannot be fixed by retrying.
    #[error("invalid persisted {field}: {detail}")]
    InvalidPersistedValue {
        /// Name of the persisted field that could not be represented.
        field: &'static str,
        /// Conversion failure detail.
        detail: String,
    },
}

/// The event side of a transactional projection: reads events from a
/// PostgreSQL event store in the order their appends committed.
///
/// A source pairs a pool on the database that holds `eventcore_events` with a
/// [`DeliverySourceId`], a name you choose for this event log. The identifier
/// is stored with every projector's progress, and a projector refuses to
/// continue against a source with a different identifier, so keep it fixed for
/// the life of the log.
///
/// Events are read through the [`ProjectionSource`] implementation, in
/// *delivery position* order. Positions are consecutive integers starting at 1,
/// assigned by a trigger when an append's insert runs, under a lock that is
/// held until the append commits. They therefore follow commit order without
/// gaps, which `event_id` order does not ([#67](https://github.com/jwilger/eventcore/issues/67)). Call
/// [`migrate`](Self::migrate) once to install that machinery. A clone shares
/// the pool.
#[derive(Debug, Clone)]
pub struct PostgresProjectionSource {
    pool: Pool<Postgres>,
    source_id: DeliverySourceId,
}

impl PostgresProjectionSource {
    /// Connects to the event store's database with the default
    /// [`PostgresConfig`] and the given source identifier.
    ///
    /// The schema is not touched; call [`migrate`](Self::migrate).
    ///
    /// # Errors
    ///
    /// Returns [`PostgresProjectionSourceError::ConnectionFailed`] if the pool
    /// cannot connect.
    pub async fn new<S: Into<String>>(
        connection_string: S,
        source_id: DeliverySourceId,
    ) -> Result<Self, PostgresProjectionSourceError> {
        Self::with_config(connection_string, PostgresConfig::default(), source_id).await
    }

    /// Connects to the event store's database with the given pool settings and
    /// source identifier.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresProjectionSourceError::ConnectionFailed`] if the pool
    /// cannot connect.
    pub async fn with_config<S: Into<String>>(
        connection_string: S,
        config: PostgresConfig,
        source_id: DeliverySourceId,
    ) -> Result<Self, PostgresProjectionSourceError> {
        let max_connections: std::num::NonZeroU32 = config.max_connections.into();
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.get())
            .acquire_timeout(config.acquire_timeout)
            .idle_timeout(config.idle_timeout)
            .connect(&connection_string.into())
            .await
            .map_err(PostgresProjectionSourceError::ConnectionFailed)?;
        Ok(Self::from_pool(pool, source_id))
    }

    /// Wraps an `sqlx` pool that you built, under the given source identifier,
    /// without connecting.
    ///
    /// The pool may be the one a [`PostgresEventStore`](crate::PostgresEventStore)
    /// uses.
    pub fn from_pool(pool: Pool<Postgres>, source_id: DeliverySourceId) -> Self {
        Self { pool, source_id }
    }

    /// Installs the delivery sequence on the event store's database.
    ///
    /// In one transaction the migration creates the tables
    /// `eventcore_projection_delivery` and
    /// `eventcore_projection_delivery_frontier`, assigns a delivery position to
    /// every event already stored, and installs a trigger on
    /// `eventcore_events` that assigns positions to new events. It is recorded
    /// in `eventcore_projection_schema_versions`, apart from the SQLx ledger,
    /// and changes nothing when already applied. The connecting role must be
    /// allowed to create tables even then, because the ledger table is created
    /// with `CREATE TABLE IF NOT EXISTS` before the check
    /// ([#143](https://github.com/jwilger/eventcore/issues/143)); calling it on every
    /// start is safe only under such a role. The event store's own migrations
    /// must have run first.
    ///
    /// Three consequences deserve planning:
    ///
    /// - The migration holds `LOCK TABLE eventcore_events IN ACCESS EXCLUSIVE
    ///   MODE` until it commits. Every command and every read of the event
    ///   store blocks meanwhile, and the backfill inserts one row per existing
    ///   event. On a large store, rehearse it and run it in a maintenance
    ///   window.
    /// - Events that existed before the migration receive positions in
    ///   `(stream_id, stream_version, event_id)` order, because their commit
    ///   order was not recorded. They are delivered stream by stream, not
    ///   interleaved as they happened.
    /// - Afterwards every append locks the single frontier row from its insert
    ///   until its commit. Appends to unrelated streams, which otherwise commit
    ///   in parallel, wait for each other at that point. The trigger runs as
    ///   the appending role, which therefore needs `SELECT, INSERT` on
    ///   `eventcore_projection_delivery` and `SELECT, UPDATE` on
    ///   `eventcore_projection_delivery_frontier`; without them every append
    ///   fails.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresProjectionSourceError::MigrationFailed`] if any
    /// statement fails; the transaction is rolled back.
    pub async fn migrate(&self) -> Result<(), PostgresProjectionSourceError> {
        run_component_migration(
            &self.pool,
            DELIVERY_SOURCE_COMPONENT,
            DELIVERY_SOURCE_VERSION,
            DELIVERY_SOURCE_MIGRATION,
        )
        .await
        .map_err(PostgresProjectionSourceError::MigrationFailed)
    }
}

/// Reads committed events from the delivery sequence that
/// [`migrate`](PostgresProjectionSource::migrate) installs.
impl ProjectionSource for PostgresProjectionSource {
    type Error = PostgresProjectionSourceError;

    /// Returns the identifier this source was created with.
    fn source_id(&self) -> &DeliverySourceId {
        &self.source_id
    }

    /// Returns the delivery position of the newest committed event, or `None`
    /// when no event has a position yet.
    ///
    /// Every position up to the returned one belongs to a committed event, so
    /// a reader that stops there misses nothing.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresProjectionSourceError::ReadFailed`] if the query
    /// fails, which includes a source that was not migrated.
    async fn high_watermark(&self) -> Result<Option<DeliveryPosition>, Self::Error> {
        let watermark: Option<i64> = query_scalar(
            "SELECT NULLIF(last_position, 0) FROM eventcore_projection_delivery_frontier WHERE singleton = TRUE",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(PostgresProjectionSourceError::ReadFailed)?;

        watermark.map(delivery_position).transpose()
    }

    /// Returns up to `limit` selected events with positions after `after` and
    /// within `through`, in ascending position order.
    ///
    /// An event is selected when its type name is one of the selection's event
    /// types and its stream passes the selection's filter. A prefix is compared
    /// literally and case-sensitively, unlike the `LIKE` match of
    /// [`EventReader::read_events`](eventcore_types::EventReader::read_events)
    /// ([#104](https://github.com/jwilger/eventcore/issues/104)); a pattern is translated to an anchored regular
    /// expression. The limit counts selected events, so an empty result means
    /// no selected event remains in the range. Payload and metadata are
    /// returned as the stored JSON text, undecoded.
    ///
    /// # Errors
    ///
    /// Returns [`PostgresProjectionSourceError::ReadFailed`] if the query
    /// fails and [`PostgresProjectionSourceError::InvalidPersistedValue`] if a
    /// row holds a value the envelope types reject.
    async fn read_envelopes(
        &self,
        selection: &ProjectionSelection,
        after: Option<DeliveryPosition>,
        through: DeliveryUpperBound,
        limit: BatchSize,
    ) -> Result<Vec<PersistedEventEnvelope>, Self::Error> {
        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT delivery.delivery_position, events.event_id, events.stream_id, \
             events.stream_version, events.event_type, events.event_data::TEXT AS event_data, \
             events.metadata::TEXT AS metadata \
             FROM eventcore_projection_delivery AS delivery \
             INNER JOIN eventcore_events AS events ON events.event_id = delivery.event_id \
             WHERE TRUE",
        );

        if let Some(after) = after {
            let _ = query
                .push(" AND delivery.delivery_position > ")
                .push_bind(i64_from_position(after)?);
        }
        if let DeliveryUpperBound::Inclusive(through) = through {
            let _ = query
                .push(" AND delivery.delivery_position <= ")
                .push_bind(i64_from_position(through)?);
        }

        match selection.stream_filter() {
            ProjectionStreamFilter::All => {}
            ProjectionStreamFilter::Prefix(prefix) => {
                let _ = query
                    .push(" AND LEFT(events.stream_id, char_length(")
                    .push_bind(prefix.as_ref().to_string())
                    .push(")) = ")
                    .push_bind(prefix.as_ref().to_string());
            }
            ProjectionStreamFilter::Pattern(pattern) => {
                let _ = query
                    .push(" AND events.stream_id ~ ")
                    .push_bind(glob_to_anchored_regex(pattern.as_ref()));
            }
        }

        let _ = query.push(" AND events.event_type IN (");
        let mut separated = query.separated(", ");
        for event_type in selection.event_types() {
            let _ = separated.push_bind(event_type.as_ref());
        }
        let _ = separated.push_unseparated(")");
        let _ = query
            .push(" ORDER BY delivery.delivery_position ASC LIMIT ")
            .push_bind(i64::try_from(usize::from(limit)).map_err(|error| {
                PostgresProjectionSourceError::InvalidPersistedValue {
                    field: "batch limit",
                    detail: error.to_string(),
                }
            })?);

        let rows = query
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(PostgresProjectionSourceError::ReadFailed)?;

        rows.into_iter()
            .map(|row| envelope_from_row(row, self.source_id.clone()))
            .collect()
    }
}

fn envelope_from_row(
    row: PgRow,
    source_id: DeliverySourceId,
) -> Result<PersistedEventEnvelope, PostgresProjectionSourceError> {
    let position: i64 = row
        .try_get("delivery_position")
        .map_err(PostgresProjectionSourceError::ReadFailed)?;
    let event_id: Uuid = row
        .try_get("event_id")
        .map_err(PostgresProjectionSourceError::ReadFailed)?;
    let stream_id: String = row
        .try_get("stream_id")
        .map_err(PostgresProjectionSourceError::ReadFailed)?;
    let stream_version: i64 = row
        .try_get("stream_version")
        .map_err(PostgresProjectionSourceError::ReadFailed)?;
    let event_type: String = row
        .try_get("event_type")
        .map_err(PostgresProjectionSourceError::ReadFailed)?;
    let payload: String = row
        .try_get("event_data")
        .map_err(PostgresProjectionSourceError::ReadFailed)?;
    let metadata: String = row
        .try_get("metadata")
        .map_err(PostgresProjectionSourceError::ReadFailed)?;

    let stream_id = StreamId::try_new(stream_id).map_err(|error| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "stream_id",
            detail: error.to_string(),
        }
    })?;
    let stream_version = usize::try_from(stream_version).map_err(|error| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "stream_version",
            detail: error.to_string(),
        }
    })?;
    let event_type = EventTypeName::try_new(event_type).map_err(|error| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "event_type",
            detail: error.to_string(),
        }
    })?;
    let payload = RawValue::from_string(payload).map_err(|error| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "event_data",
            detail: error.to_string(),
        }
    })?;
    let metadata = RawValue::from_string(metadata).map_err(|error| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "metadata",
            detail: error.to_string(),
        }
    })?;
    Ok(PersistedEventEnvelope::new(
        source_id,
        delivery_position(position)?,
        PersistedEventId::new(event_id),
        stream_id,
        StreamVersion::new(stream_version),
        event_type,
        payload,
        metadata,
    ))
}

fn delivery_position(value: i64) -> Result<DeliveryPosition, PostgresProjectionSourceError> {
    let value = u64::try_from(value).map_err(|error| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "delivery_position",
            detail: error.to_string(),
        }
    })?;
    let value = NonZeroU64::new(value).ok_or_else(|| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "delivery_position",
            detail: "must be positive".to_string(),
        }
    })?;
    Ok(DeliveryPosition::new(value))
}

fn i64_from_position(value: DeliveryPosition) -> Result<i64, PostgresProjectionSourceError> {
    i64::try_from(value.get()).map_err(|error| {
        PostgresProjectionSourceError::InvalidPersistedValue {
            field: "delivery_position",
            detail: error.to_string(),
        }
    })
}

fn glob_to_anchored_regex(glob: &str) -> String {
    let mut regex = String::with_capacity(glob.len() + 2);
    regex.push('^');

    let mut chars = glob.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '[' => {
                let mut class = String::new();
                let mut closed = false;
                let negated = matches!(chars.peek(), Some('!'));
                if negated {
                    let _ = chars.next();
                    class.push('^');
                }
                for class_character in chars.by_ref() {
                    if class_character == ']' {
                        closed = true;
                        break;
                    }
                    class.push(class_character);
                }
                if closed {
                    regex.push('[');
                    for (index, class_character) in class.chars().enumerate() {
                        if !negated && index == 0 && class_character == '^' {
                            regex.push_str("\\^");
                        } else if class_character == '\\' {
                            regex.push_str("\\\\");
                        } else {
                            regex.push(class_character);
                        }
                    }
                    regex.push(']');
                } else {
                    regex.push_str("\\[");
                    regex.push_str(&class);
                }
            }
            '\\' | '^' | '$' | '.' | '+' | '(' | ')' | '|' | '{' | '}' => {
                regex.push('\\');
                regex.push(character);
            }
            other => regex.push(other),
        }
    }

    regex.push('$');
    regex
}
