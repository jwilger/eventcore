//! A projection runner that commits each read-model change and the projector's
//! progress in one PostgreSQL transaction.
//!
//! `eventcore::run_projection` saves its checkpoint after the projector has
//! applied an event, so a crash between the two repeats the event, and on
//! PostgreSQL its reader can miss one ([#67](https://github.com/jwilger/eventcore/issues/67)). The runner in this
//! module closes both gaps for a read model that lives in PostgreSQL. Both the
//! event store and the read model must be PostgreSQL; they may be the same
//! database.
//!
//! # What it guarantees
//!
//! For every selected event, [`run_transactional_projection`] opens a
//! transaction on the read-model database, passes it to
//! [`PostgresProjector::apply`], writes the projector's new position into the
//! same transaction and commits. The effect and the progress are therefore
//! stored together or not at all, and each event changes the read model exactly
//! once.
//!
//! Events arrive in the order their appends committed. The events of one append
//! arrive ordered by stream ID and then stream version, which need not be the
//! order the command emitted them. An append of more than 1,000 events is
//! inserted 1,000 at a time, and that ordering holds within each insert. A
//! payload that fails to decode ends the run
//! with an error; it is never dropped.
//!
//! The guarantee covers only what `apply` does through the transaction it is
//! given. A call to another service, a write through a different connection and
//! an [`AfterCommit`] action are outside it. One runner at a time may project
//! under a given [`ProjectorName`], across all processes connected to the
//! read-model database.
//!
//! # Setup
//!
//! A projection connects two sides, each with its own migration:
//!
//! - The *source*, [`PostgresProjectionSource`], reads the database that holds
//!   `eventcore_events`. Its [`migrate`](PostgresProjectionSource::migrate)
//!   creates the delivery sequence and must run after the event store's own
//!   migrations. It locks the events table while it numbers existing events, so
//!   schedule it; its documentation has the details.
//! - The *destination*, [`PostgresProjectionStore`], is the database that holds
//!   your read-model tables. Its
//!   [`migrate`](PostgresProjectionStore::migrate) creates
//!   `eventcore_projection_progress`, one row per projector.
//!
//! The two sides may share a database and even a pool. A pool shared by both
//! needs at least two connections for each running projector, because the run
//! pins one and reads each page of events through another.
//!
//! Both migrations are idempotent and record themselves in
//! `eventcore_projection_schema_versions`, apart from the SQLx ledger the event
//! store uses. You create the read-model tables yourself.
//!
//! Each `migrate` issues `CREATE TABLE IF NOT EXISTS` for that ledger before it
//! checks whether anything is left to apply, so it fails for a role that may
//! not create tables in the schema even when the migration is already applied
//! ([#143](https://github.com/jwilger/eventcore/issues/143)). With a restricted
//! application role, call both from the deploy step under a role that owns the
//! schema, not at application start.
//!
//! Once the migrations have run, the application role needs these grants.
//! The source migration installs a trigger that runs as the appending role, so
//! every process that appends events needs the first two, whether or not it
//! runs a projector.
//!
//! ```sql
//! -- source database
//! GRANT SELECT, INSERT ON eventcore_projection_delivery TO library_app;
//! GRANT SELECT, UPDATE ON eventcore_projection_delivery_frontier TO library_app;
//! -- destination database
//! GRANT SELECT, INSERT, UPDATE, DELETE ON eventcore_projection_progress TO library_app;
//! ```
//!
//! # Example
//!
//! The projector below maintains a `catalog` table with one row per copy. The
//! example compiles as a doctest but is not run, because it needs a server.
//!
//! ```no_run
//! use eventcore_postgres::projections::{
//!     DeliveryPosition, DeliverySourceId, EventTypeName, NoopAfterCommit, Postgres,
//!     PostgresProjectionConfig, PostgresProjectionSource, PostgresProjectionStore,
//!     PostgresProjector, ProjectionRunOutcome, ProjectionSelection, ProjectionSelectionId,
//!     ProjectionStreamFilter, ProjectorName, Transaction, run_transactional_projection,
//! };
//! use eventcore_types::StreamId;
//! use serde::Deserialize;
//!
//! #[derive(Deserialize)]
//! enum LibraryEvent {
//!     CopyAcquired { copy: StreamId, title: String },
//!     CopyReturned { copy: StreamId },
//! }
//!
//! struct CatalogTable {
//!     name: ProjectorName,
//! }
//!
//! impl PostgresProjector for CatalogTable {
//!     type Event = LibraryEvent;
//!     type Error = sqlx::Error;
//!     type AfterCommit = NoopAfterCommit;
//!
//!     fn name(&self) -> &ProjectorName {
//!         &self.name
//!     }
//!
//!     async fn apply<'a, 'c>(
//!         &'a mut self,
//!         event: &'a Self::Event,
//!         _position: DeliveryPosition,
//!         tx: &'a mut Transaction<'c, Postgres>,
//!     ) -> Result<Self::AfterCommit, Self::Error>
//!     where
//!         'c: 'a,
//!     {
//!         if let LibraryEvent::CopyAcquired { copy, title } = event {
//!             // No ON CONFLICT clause: the runner never applies an event twice.
//!             sqlx::query("INSERT INTO catalog (copy_id, title) VALUES ($1, $2)")
//!                 .bind(copy.as_ref())
//!                 .bind(title)
//!                 .execute(&mut **tx)
//!                 .await?;
//!         }
//!         Ok(NoopAfterCommit)
//!     }
//! }
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let url = "postgres://library:secret@localhost/library";
//!
//! let source =
//!     PostgresProjectionSource::new(url, DeliverySourceId::try_new("library-events")?).await?;
//! source.migrate().await?;
//! let destination = PostgresProjectionStore::new(url).await?;
//! destination.migrate().await?;
//!
//! let selection = ProjectionSelection::try_new(
//!     ProjectionSelectionId::try_new("all-streams-v1")?,
//!     ProjectionStreamFilter::All,
//!     vec![EventTypeName::try_new("LibraryEvent")?],
//! )?;
//!
//! // Batch mode: apply everything committed so far, then return.
//! let outcome = run_transactional_projection(
//!     CatalogTable { name: ProjectorName::try_new("catalog-v1")? },
//!     &source,
//!     &destination,
//!     PostgresProjectionConfig::new(selection),
//! )
//! .await?;
//!
//! if let ProjectionRunOutcome::CaughtUp { processed, .. } = outcome {
//!     println!("applied {processed} events");
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Configuration
//!
//! [`PostgresProjectionConfig::new`] takes the [`ProjectionSelection`] and sets
//! these defaults.
//!
//! | Setting | Method | Default | Valid values |
//! | --- | --- | --- | --- |
//! | Mode | [`continuous`](PostgresProjectionConfig::continuous) | Batch: catch up and return | Calling it selects continuous mode |
//! | Page size | [`with_batch_size`](PostgresProjectionConfig::with_batch_size) | 100 events | 1 or more |
//! | Retry policy | [`with_retry_policy`](PostgresProjectionConfig::with_retry_policy) | No retries; 100 ms initial delay, multiplier 2.0, 30 s cap | A [`ProjectionRetryPolicy`] |
//! | Idle poll interval | [`with_continuous_poll_interval`](PostgresProjectionConfig::with_continuous_poll_interval) | 1 second | Greater than zero |
//! | Retry sleeper | [`with_retry_sleeper`](PostgresProjectionConfig::with_retry_sleeper) | [`TokioProjectionRetrySleeper`] | Any [`ProjectionRetrySleeper`] |
//! | Poll sleeper | [`with_poll_sleeper`](PostgresProjectionConfig::with_poll_sleeper) | [`TokioProjectionPollSleeper`] | Any [`ProjectionPollSleeper`] |
//!
//! # Failures and reset
//!
//! When `apply` fails, [`PostgresProjector::on_error`] chooses a
//! [`ProjectionFailureDecision`]: retry, skip the event, stop the run, or fail
//! it. Every way a run can fail is a variant of
//! [`TransactionalProjectionError`].
//!
//! To rebuild a read model, implement [`PostgresProjectionReset`] and call
//! [`reset_and_replay_transactional_projection`], which empties the read model
//! and deletes the progress in one transaction and then replays without giving
//! up leadership. [`reset_transactional_projection`] does the reset alone, which
//! is what moving a projector to a new selection requires.
//!
//! # Names from other crates
//!
//! The module re-exports the identifier, selection and envelope types it uses
//! from `eventcore-types`, and SQLx's [`Transaction`] and [`Postgres`], which
//! appear in the signatures of `apply` and `reset`. To write SQL against the
//! transaction you still need `sqlx` 0.8 as a dependency of your own
//! ([#85](https://github.com/jwilger/eventcore/issues/85)); a different major version would not accept the type.
//!
//! The guide chapter
//! [Project transactionally in PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md)
//! walks through a deployment.

pub use eventcore_types::{
    DeliveryIdentityError, DeliveryPosition, DeliverySourceId, DeliveryUpperBound, EventTypeName,
    PersistedEventEnvelope, PersistedEventId, ProjectionSelection, ProjectionSelectionError,
    ProjectionSelectionId, ProjectionSource, ProjectionStreamFilter, ProjectorName,
};
pub use sqlx_facade::{Postgres, Transaction};

mod config;
mod error;
mod migration;
mod projector;
mod reset;
mod runner;
mod source;
mod store;

pub use config::{
    PostgresProjectionConfig, PostgresProjectionMode, ProjectionConfigurationError,
    ProjectionPollSleeper, ProjectionRetryPolicy, ProjectionRetrySleeper,
    TokioProjectionPollSleeper, TokioProjectionRetrySleeper,
};
pub use error::{
    BoxedProjectionError, ProjectionResetAndReplayError, ProjectionResetError,
    TransactionalProjectionError,
};
pub use projector::{
    AfterCommit, NoopAfterCommit, PostgresProjectionReset, PostgresProjector,
    ProjectionFailureContext, ProjectionFailureDecision,
};
pub use reset::{reset_and_replay_transactional_projection, reset_transactional_projection};
pub use runner::{ProjectionRunOutcome, run_transactional_projection};
pub use source::{PostgresProjectionSource, PostgresProjectionSourceError};
pub(crate) use store::ProjectionLeader;
pub use store::{PostgresProjectionStore, ProjectionProgress};
