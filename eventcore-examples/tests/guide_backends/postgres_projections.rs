//! Examples for "Project transactionally in PostgreSQL".
//!
//! Like the tests in `postgres.rs`, these pass without running when no
//! PostgreSQL server is reachable.

use std::convert::Infallible;
use std::error::Error;
use std::time::Duration;

use eventcore::postgres::PostgresEventStore;
use eventcore::postgres::projections::{
    AfterCommit, DeliveryPosition, DeliverySourceId, EventTypeName, Postgres,
    PostgresProjectionConfig, PostgresProjectionReset, PostgresProjectionSource,
    PostgresProjectionStore, PostgresProjector, ProjectionFailureContext,
    ProjectionFailureDecision, ProjectionResetAndReplayError, ProjectionResetError,
    ProjectionRetryPolicy, ProjectionRunOutcome, ProjectionSelection, ProjectionSelectionId,
    ProjectionStreamFilter, ProjectorName, Transaction, TransactionalProjectionError,
    reset_and_replay_transactional_projection, reset_transactional_projection,
    run_transactional_projection,
};
use eventcore::{Event, RetryPolicy, StreamId, execute};
use eventcore_types::StreamPrefix;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::domain::{AcquireCopy, LibraryEvent, copy_stream};
use crate::postgres::{TestDatabase, lend_dune_to_ada};

// ANCHOR: after_commit
/// Tells the desk terminals which catalog row changed, once the change is
/// committed.
pub(crate) struct AnnounceChange {
    copy: Option<StreamId>,
    desks: mpsc::UnboundedSender<StreamId>,
}

impl AfterCommit for AnnounceChange {
    type Error = Infallible;

    async fn execute(self) -> Result<(), Self::Error> {
        if let Some(copy) = self.copy {
            // A desk that has gone away is not a reason to stop projecting.
            let _ = self.desks.send(copy);
        }
        Ok(())
    }
}
// ANCHOR_END: after_commit

// ANCHOR: projector
/// Maintains the `catalog` table: one row per copy, with its due date while
/// it is out.
pub(crate) struct CatalogTable {
    name: ProjectorName,
    desks: mpsc::UnboundedSender<StreamId>,
}

impl PostgresProjector for CatalogTable {
    type Event = LibraryEvent;
    type Error = sqlx::Error;
    type AfterCommit = AnnounceChange;

    fn name(&self) -> &ProjectorName {
        &self.name
    }

    async fn apply<'a, 'c>(
        &'a mut self,
        event: &'a Self::Event,
        _position: DeliveryPosition,
        tx: &'a mut Transaction<'c, Postgres>,
    ) -> Result<Self::AfterCommit, Self::Error>
    where
        'c: 'a,
    {
        let changed = match event {
            LibraryEvent::CopyAcquired { copy, title } => {
                let _ = sqlx::query("INSERT INTO catalog (copy_id, title) VALUES ($1, $2)")
                    .bind(copy.as_ref())
                    .bind(title)
                    .execute(&mut **tx)
                    .await?;
                Some(copy.clone())
            }
            LibraryEvent::CopyLent { copy, due, .. } => {
                // The date is bound as text and cast, so the example needs
                // no SQLx feature beyond the ones listed above.
                let _ = sqlx::query("UPDATE catalog SET due = $2::date WHERE copy_id = $1")
                    .bind(copy.as_ref())
                    .bind(due.to_string())
                    .execute(&mut **tx)
                    .await?;
                Some(copy.clone())
            }
            _ => None,
        };
        Ok(AnnounceChange {
            copy: changed,
            desks: self.desks.clone(),
        })
    }

    // ANCHOR: on_error
    fn on_error(
        &mut self,
        failure: ProjectionFailureContext<'_, Self::Error>,
    ) -> ProjectionFailureDecision {
        let sqlstate = failure
            .error()
            .as_database_error()
            .and_then(|error| error.code());
        match sqlstate.as_deref() {
            // serialization_failure and deadlock_detected pass on a retry
            Some("40001" | "40P01") => ProjectionFailureDecision::Retry,
            _ => ProjectionFailureDecision::Fatal,
        }
    }
    // ANCHOR_END: on_error
}
// ANCHOR_END: projector

// ANCHOR: reset
/// Empties the read model so the projector can rebuild it from the first
/// event.
pub(crate) struct EmptyCatalog;

impl PostgresProjectionReset for EmptyCatalog {
    type Error = sqlx::Error;

    async fn reset<'a, 'c>(
        &'a mut self,
        tx: &'a mut Transaction<'c, Postgres>,
    ) -> Result<(), Self::Error>
    where
        'c: 'a,
    {
        let _ = sqlx::query("DELETE FROM catalog")
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}
// ANCHOR_END: reset

pub(crate) fn catalog_projector(
    desks: &mpsc::UnboundedSender<StreamId>,
) -> Result<CatalogTable, Box<dyn Error>> {
    Ok(CatalogTable {
        name: ProjectorName::try_new("catalog-v1")?,
        desks: desks.clone(),
    })
}

/// The read-model table of the setup listing, for tests that set up without it.
pub(crate) const CATALOG_TABLE: &str =
    "CREATE TABLE catalog (copy_id TEXT PRIMARY KEY, title TEXT NOT NULL, due DATE)";

// ANCHOR: selection
pub(crate) fn library_events() -> Result<ProjectionSelection, Box<dyn Error>> {
    Ok(ProjectionSelection::try_new(
        ProjectionSelectionId::try_new("copy-streams-v1")?,
        ProjectionStreamFilter::Prefix(StreamPrefix::try_new("copy-")?),
        vec![EventTypeName::try_new(LibraryEvent::event_type_name())?],
    )?)
}
// ANCHOR_END: selection

async fn due_date(read_models: &PgPool, barcode: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT due::text FROM catalog WHERE copy_id = $1")
        .bind(copy_stream(barcode).as_ref())
        .fetch_one(read_models)
        .await
}

async fn project_the_catalog(database_url: String) -> Result<(), Box<dyn Error>> {
    // Given: an event store with its ordinary migrations applied
    // ANCHOR: setup
    let events = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await?;
    let read_models = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await?;

    let event_store = PostgresEventStore::from_pool(events.clone());
    event_store.try_migrate().await?;

    let source =
        PostgresProjectionSource::from_pool(events, DeliverySourceId::try_new("library-events")?);
    source.migrate().await?;

    let destination = PostgresProjectionStore::from_pool(read_models.clone());
    destination.migrate().await?;

    let _ = sqlx::query(
        "CREATE TABLE catalog (copy_id TEXT PRIMARY KEY, title TEXT NOT NULL, due DATE)",
    )
    .execute(&read_models)
    .await?;
    // ANCHOR_END: setup

    lend_dune_to_ada(&event_store).await?;
    let (desks, mut announcements) = mpsc::unbounded_channel();

    // When: the projector runs in batch mode
    // ANCHOR: run_batch
    let outcome = run_transactional_projection(
        catalog_projector(&desks)?,
        &source,
        &destination,
        PostgresProjectionConfig::new(library_events()?),
    )
    .await?;
    // ANCHOR_END: run_batch

    // Then: it applied the two events on the copy's stream, out of four in
    // the store, and committed its progress with the second
    // ANCHOR: outcome
    let ProjectionRunOutcome::CaughtUp {
        processed,
        skipped,
        through,
    } = outcome
    else {
        return Err("a batch run ends caught up".into());
    };
    assert_eq!((processed, skipped), (2, 0));
    assert_eq!(through.map(DeliveryPosition::get), Some(4));

    let progress = destination
        .progress(&ProjectorName::try_new("catalog-v1")?)
        .await?
        .ok_or("progress is committed with the first effect")?;
    assert_eq!(progress.position().get(), 3);
    // ANCHOR_END: outcome
    assert_eq!(
        due_date(&read_models, "7").await?.as_deref(),
        Some("2026-03-23")
    );
    assert_eq!(announcements.recv().await, Some(copy_stream("7")));
    assert_eq!(announcements.recv().await, Some(copy_stream("7")));

    // And: a second batch run has nothing to apply. The INSERT in `apply` has
    // no ON CONFLICT clause, so a redelivered event would have failed it.
    let again = run_transactional_projection(
        catalog_projector(&desks)?,
        &source,
        &destination,
        PostgresProjectionConfig::new(library_events()?),
    )
    .await?;
    assert!(matches!(
        again,
        ProjectionRunOutcome::CaughtUp { processed: 0, .. }
    ));

    // When: the projector runs continuously and a new copy arrives
    // ANCHOR: run_continuous
    let shutdown = CancellationToken::new();
    let config = PostgresProjectionConfig::new(library_events()?)
        .continuous(shutdown.clone())
        .with_continuous_poll_interval(Duration::from_millis(50))?
        .with_retry_policy(ProjectionRetryPolicy::new(
            3,
            Duration::from_millis(100),
            2.0,
            Duration::from_secs(5),
        )?);
    let projector = catalog_projector(&desks)?;
    let runner = tokio::spawn({
        let source = source.clone();
        let destination = destination.clone();
        async move { run_transactional_projection(projector, &source, &destination, config).await }
    });
    // ANCHOR_END: run_continuous

    let _ = execute(
        &event_store,
        AcquireCopy {
            copy: copy_stream("8"),
            title: "Emma".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    let announced = tokio::time::timeout(Duration::from_secs(10), announcements.recv()).await?;
    assert_eq!(announced, Some(copy_stream("8")));

    // Then: shutdown keeps the committed effect without requiring another poll
    // ANCHOR: shutdown
    shutdown.cancel();
    let outcome = runner.await??;
    assert_eq!(
        outcome,
        ProjectionRunOutcome::Cancelled {
            processed: 1,
            skipped: 0
        }
    );
    // ANCHOR_END: shutdown

    // When: the read model is reset and replayed under one leadership grant
    // ANCHOR: reset_and_replay
    let replayed = reset_and_replay_transactional_projection(
        catalog_projector(&desks)?,
        &mut EmptyCatalog,
        &source,
        &destination,
        PostgresProjectionConfig::new(library_events()?),
    )
    .await?;
    // ANCHOR_END: reset_and_replay

    // Then: every selected event was applied again to the emptied table
    assert!(matches!(
        replayed,
        ProjectionRunOutcome::CaughtUp { processed: 3, .. }
    ));
    assert_eq!(
        due_date(&read_models, "7").await?.as_deref(),
        Some("2026-03-23")
    );
    assert_eq!(due_date(&read_models, "8").await?, None);

    // And: when both sides share a database, one query shows how far the
    // projector's progress is behind the source's frontier
    // ANCHOR: lag_query
    let lag: i64 = sqlx::query_scalar(
        "SELECT frontier.last_position - progress.last_position \
           FROM eventcore_projection_delivery_frontier AS frontier, \
                eventcore_projection_progress AS progress \
          WHERE progress.projector_name = $1",
    )
    .bind("catalog-v1")
    .fetch_one(&read_models)
    .await?;
    // ANCHOR_END: lag_query
    assert_eq!(lag, 0);

    // Given: a changed selection, under a new identifier
    // ANCHOR: new_selection
    let every_stream = ProjectionSelection::try_new(
        ProjectionSelectionId::try_new("all-streams-v2")?,
        ProjectionStreamFilter::All,
        vec![EventTypeName::try_new(LibraryEvent::event_type_name())?],
    )?;
    // ANCHOR_END: new_selection

    // Then: neither a run nor a reset-and-replay accepts it while the stored
    // progress names the old selection, and the read model is untouched
    let run = run_transactional_projection(
        catalog_projector(&desks)?,
        &source,
        &destination,
        PostgresProjectionConfig::new(every_stream.clone()),
    )
    .await;
    assert!(
        matches!(
            run,
            Err(TransactionalProjectionError::SelectionIdentityMismatch { .. })
        ),
        "unexpected run result: {run:?}"
    );
    let replay = reset_and_replay_transactional_projection(
        catalog_projector(&desks)?,
        &mut EmptyCatalog,
        &source,
        &destination,
        PostgresProjectionConfig::new(every_stream.clone()),
    )
    .await;
    assert!(
        matches!(
            replay,
            Err(ProjectionResetAndReplayError::Reset(
                ProjectionResetError::SelectionIdentityMismatch { .. }
            ))
        ),
        "unexpected replay result: {replay:?}"
    );
    assert_eq!(
        due_date(&read_models, "7").await?.as_deref(),
        Some("2026-03-23")
    );

    // When: the reset names the selection the progress was recorded under,
    // and the projector then runs with the new one
    // ANCHOR: change_selection
    reset_transactional_projection(
        &mut EmptyCatalog,
        &ProjectorName::try_new("catalog-v1")?,
        &DeliverySourceId::try_new("library-events")?,
        &ProjectionSelectionId::try_new("copy-streams-v1")?,
        &destination,
    )
    .await?;

    let rebuilt = run_transactional_projection(
        catalog_projector(&desks)?,
        &source,
        &destination,
        PostgresProjectionConfig::new(every_stream),
    )
    .await?;
    // ANCHOR_END: change_selection

    // Then: all five events in the store are delivered
    assert!(matches!(
        rebuilt,
        ProjectionRunOutcome::CaughtUp { processed: 5, .. }
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_table_is_projected_exactly_once() {
    let Some(database) = TestDatabase::create().await else {
        return;
    };
    let outcome = project_the_catalog(database.url()).await;
    database.drop_database().await;
    outcome.expect("the transactional catalog projection behaves as documented");
}
