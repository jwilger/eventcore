//! Examples for `how-to/projections-in-production.md`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use eventcore::{
    DecodeFailureStrategy, Event, EventDecodeError, FailureContext, FailureStrategy,
    ProjectionConfig, ProjectionError, Projector, StreamPosition, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    BatchSize, CheckpointStore, EventFilter, EventPage, EventReader, EventStore, StreamVersion,
    StreamWrites,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::library::{Availability, Catalog, CatalogProjector, LibraryEvent};
use crate::observability::{Stored, events_behind, later_release};
use crate::support::{acquire, date, join, lend, wait_for};

// ANCHOR: config
fn catalog_config() -> ProjectionConfig {
    ProjectionConfig::default()
        .continuous()
        // Pause after a short, nonempty page.
        .poll_interval(Duration::from_millis(10))
        // Pause after a poll that returned none.
        .empty_poll_backoff(Duration::from_millis(10))
}
// ANCHOR_END: config

// ANCHOR: spawn
/// Resolves once `true` has been sent, or the sender is gone.
async fn stop_requested(mut signal: watch::Receiver<bool>) {
    let _ = signal.wait_for(|stop| *stop).await;
}

/// Runs a projection of the library's events on its own task until it fails
/// or is told to stop.
pub(crate) fn spawn_projection<P>(
    projector: P,
    store: Arc<InMemoryEventStore>,
    stop: watch::Receiver<bool>,
) -> JoinHandle<Result<(), ProjectionError>>
where
    P: Projector<Event = LibraryEvent, Context = ()> + Send + 'static,
    P::Error: std::fmt::Debug,
{
    tokio::spawn(async move {
        tokio::select! {
            finished = run_projection(projector, store.as_ref(), catalog_config()) => finished,
            () = stop_requested(stop) => Ok(()),
        }
    })
}
// ANCHOR_END: spawn

// ANCHOR: standby
/// Runs the catalog projector as soon as no other instance is running it.
pub(crate) async fn run_catalog_when_leader(
    store: &InMemoryEventStore,
    catalog: Catalog,
    retry_every: Duration,
) -> Result<(), ProjectionError> {
    loop {
        let projector = CatalogProjector::new("catalog", Arc::clone(&catalog));
        match run_projection(projector, store, catalog_config()).await {
            Err(ProjectionError::LeadershipBusy { .. }) => tokio::time::sleep(retry_every).await,
            finished => return finished,
        }
    }
}
// ANCHOR_END: standby

// ANCHOR: loan_tally
/// A read model that accumulates: the number of loans ever opened.
#[derive(Debug, Default)]
pub(crate) struct LoanTally {
    opened: u64,
    /// The position of the last event counted, stored with the count.
    applied_through: Option<StreamPosition>,
}

pub(crate) struct LoanTallyProjector {
    tally: Arc<Mutex<LoanTally>>,
    skip_already_applied: bool,
}

impl Projector for LoanTallyProjector {
    type Event = LibraryEvent;
    type Error = Infallible;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        let mut tally = self.tally.lock().expect("tally lock");
        let already_applied = tally.applied_through.is_some_and(|last| position <= last);
        if self.skip_already_applied && already_applied {
            return Ok(());
        }
        if matches!(event, LibraryEvent::LoanOpened { .. }) {
            tally.opened += 1;
        }
        tally.applied_through = Some(position);
        Ok(())
    }

    fn name(&self) -> &str {
        "loan-tally"
    }
}
// ANCHOR_END: loan_tally

// ANCHOR: counted
/// How many distinct events a projector has applied, and the position of the
/// last one. Keep it wherever the read model is kept.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Progress {
    applied: u64,
    through: Option<StreamPosition>,
}

/// Wraps a projector and counts the events it applies, each position once.
pub(crate) struct Counted<P> {
    inner: P,
    progress: Arc<Mutex<Progress>>,
}

impl<P: Projector> Projector for Counted<P> {
    type Event = P::Event;
    type Error = P::Error;
    type Context = P::Context;

    fn apply(
        &mut self,
        event: Self::Event,
        position: StreamPosition,
        ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.inner.apply(event, position, ctx)?;
        let mut progress = self.progress.lock().expect("progress lock");
        if progress.through.is_none_or(|through| position > through) {
            progress.applied += 1;
            progress.through = Some(position);
        }
        Ok(())
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn on_error(&mut self, failure: FailureContext<'_, Self::Error>) -> FailureStrategy {
        self.inner.on_error(failure)
    }

    fn on_decode_error(&mut self, error: &EventDecodeError) -> DecodeFailureStrategy {
        self.inner.on_decode_error(error)
    }
}
// ANCHOR_END: counted

// ANCHOR: stored_events
/// Counts every event stored under `event_type_name`, a page at a time.
pub(crate) async fn stored_events<B>(backend: &B, event_type_name: &str) -> Result<u64, String>
where
    B: EventReader,
    <B as EventReader>::Error: std::fmt::Display,
{
    let filter = EventFilter::all().with_event_type(event_type_name.to_string());
    let mut page = EventPage::first(BatchSize::new(1000));
    let mut count = 0;
    loop {
        let events = backend
            .read_events::<Stored>(filter.clone(), page)
            .await
            .map_err(|error| error.to_string())?;
        count += events.len() as u64;
        match page.next_from_results(&events) {
            Some(next) => page = next,
            None => return Ok(count),
        }
    }
}
// ANCHOR_END: stored_events

// ANCHOR: applied_everything
/// True when the projector has applied every event stored for its type. The
/// log is counted before and after reading the projector's progress, so an
/// event written in between cannot make the two numbers agree by accident.
pub(crate) async fn applied_everything<B>(
    backend: &B,
    progress: &Mutex<Progress>,
) -> Result<bool, String>
where
    B: EventReader,
    <B as EventReader>::Error: std::fmt::Display,
{
    let type_name = LibraryEvent::event_type_name();
    let before = stored_events(backend, type_name).await?;
    let applied = progress.lock().expect("progress lock").applied;
    let after = stored_events(backend, type_name).await?;
    Ok(before == after && applied == before)
}
// ANCHOR_END: applied_everything

fn empty_catalog() -> Catalog {
    Arc::new(RwLock::new(HashMap::new()))
}

fn spawn_catalog(
    store: &Arc<InMemoryEventStore>,
    catalog: &Catalog,
    stop: watch::Receiver<bool>,
) -> JoinHandle<Result<(), ProjectionError>> {
    spawn_projection(
        CatalogProjector::new("catalog", Arc::clone(catalog)),
        Arc::clone(store),
        stop,
    )
}

async fn catalog_has(catalog: &Catalog, barcode: &str) -> bool {
    let copy = crate::support::copy_stream(barcode);
    wait_for(Duration::from_secs(5), || {
        catalog
            .read()
            .expect("catalog lock")
            .contains_key(&copy)
            .then_some(())
    })
    .await
    .is_some()
}

async fn run_once<P>(projector: P, store: &InMemoryEventStore)
where
    P: Projector<Event = LibraryEvent, Context = ()>,
    P::Error: std::fmt::Debug,
{
    run_projection(projector, store, ProjectionConfig::default())
        .await
        .expect("projection runs");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_continuous_projection_follows_new_events_until_told_to_stop() {
    // Given: a catalog projection running on its own task
    let store = Arc::new(InMemoryEventStore::new());
    let catalog = empty_catalog();
    let (stop, stop_signal) = watch::channel(false);
    let task = spawn_catalog(&store, &catalog, stop_signal);

    // When: an event is written after it started
    let _ = acquire(store.as_ref(), "7", "Dune").await;

    // Then: the catalog picks it up without anyone asking
    assert!(catalog_has(&catalog, "7").await);

    // And when: the task is told to stop
    stop.send(true).expect("projection task is listening");
    let finished = task.await.expect("projection task joins");

    // Then: it ends cleanly, its progress is stored, and leadership is free
    // for the next run
    assert!(finished.is_ok());
    assert!(
        store
            .load("catalog")
            .await
            .expect("checkpoint loads")
            .is_some()
    );
    let rerun = run_projection(
        CatalogProjector::new("catalog", Arc::clone(&catalog)),
        store.as_ref(),
        ProjectionConfig::default(),
    )
    .await;
    assert!(rerun.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_instance_is_turned_away_while_the_first_leads() {
    // Given: a running catalog projection
    let store = Arc::new(InMemoryEventStore::new());
    let catalog = empty_catalog();
    let (stop, stop_signal) = watch::channel(false);
    let leader = spawn_catalog(&store, &catalog, stop_signal);
    let _ = acquire(store.as_ref(), "7", "Dune").await;
    assert!(catalog_has(&catalog, "7").await);

    // When: another projector with the same name starts on the same store
    let second = run_projection(
        CatalogProjector::new("catalog", empty_catalog()),
        store.as_ref(),
        ProjectionConfig::default(),
    )
    .await;

    // Then: it returns at once with a leadership error and processes nothing
    assert!(matches!(
        second,
        Err(ProjectionError::LeadershipBusy { .. })
    ));

    stop.send(true).expect("leader is listening");
    assert!(leader.await.expect("leader joins").is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standby_takes_over_when_the_leader_stops() {
    // Given: a leader, and a standby that keeps asking for leadership
    let store = Arc::new(InMemoryEventStore::new());
    let catalog = empty_catalog();
    let (stop_leader, leader_signal) = watch::channel(false);
    let leader = spawn_catalog(&store, &catalog, leader_signal);
    let _ = acquire(store.as_ref(), "7", "Dune").await;
    assert!(catalog_has(&catalog, "7").await);

    let standby = tokio::spawn({
        let store = Arc::clone(&store);
        let catalog = Arc::clone(&catalog);
        async move { run_catalog_when_leader(&store, catalog, Duration::from_millis(10)).await }
    });

    // When: the leader stops and a new event arrives
    stop_leader.send(true).expect("leader is listening");
    assert!(leader.await.expect("leader joins").is_ok());
    let _ = acquire(store.as_ref(), "8", "Emma").await;

    // Then: the standby, now leading, resumes from the stored checkpoint and
    // applies it
    assert!(catalog_has(&catalog, "8").await);

    standby.abort();
}

#[tokio::test]
async fn a_redelivered_event_is_harmless_only_to_an_idempotent_projector() {
    for (skip_already_applied, expected_count) in [(false, 2), (true, 1)] {
        // Given: a tally that has processed everything before the loan and
        // stored its checkpoint
        let store = InMemoryEventStore::new();
        let tally = Arc::new(Mutex::new(LoanTally::default()));
        let projector = || LoanTallyProjector {
            tally: Arc::clone(&tally),
            skip_already_applied,
        };
        let dune = acquire(&store, "7", "Dune").await;
        let ada = join(&store, "12", "Ada").await;
        run_once(projector(), &store).await;
        let earlier = store
            .load("loan-tally")
            .await
            .expect("checkpoint loads")
            .expect("checkpoint exists");

        // And: it then processed a loan
        lend(&store, &dune, &ada).await;
        run_once(projector(), &store).await;

        // When: the checkpoint falls back, as it does when a process dies
        // between applying an event and saving its position, and the
        // projection runs again
        store
            .save("loan-tally", earlier)
            .await
            .expect("checkpoint saves");
        run_once(projector(), &store).await;

        // Then: the loan is counted twice unless the projector recognizes it
        assert_eq!(tally.lock().expect("tally lock").opened, expected_count);
    }
}

#[tokio::test]
async fn the_catalog_projector_gives_the_same_result_when_events_repeat() {
    // Given: a catalog built from an acquisition and a loan
    let store = InMemoryEventStore::new();
    let catalog = empty_catalog();
    let projector = || CatalogProjector::new("catalog", Arc::clone(&catalog));
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    run_once(projector(), &store).await;
    let earlier = store
        .load("catalog")
        .await
        .expect("checkpoint loads")
        .expect("checkpoint exists");
    lend(&store, &dune, &ada).await;
    run_once(projector(), &store).await;
    let before = catalog.read().expect("catalog lock").clone();

    // When: the loan events are delivered a second time
    store
        .save("catalog", earlier)
        .await
        .expect("checkpoint saves");
    run_once(projector(), &store).await;

    // Then: the catalog is unchanged, because each event sets a value
    assert_eq!(*catalog.read().expect("catalog lock"), before);
}

#[tokio::test]
async fn replay_rebuilds_a_lost_catalog_under_the_same_name() -> Result<(), ProjectionError> {
    // Given a saved checkpoint and a lost catalog
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    run_once(CatalogProjector::new("catalog", empty_catalog()), &store).await;

    // When rebuilding into an empty model
    let rebuilt = empty_catalog();
    let catalog = CatalogProjector::new("catalog", Arc::clone(&rebuilt));
    // ANCHOR: replay_from_beginning
    run_projection(
        catalog,
        &store,
        ProjectionConfig::default().from_beginning(),
    )
    .await?;
    // ANCHOR_END: replay_from_beginning

    // Then the original copy is visible again
    assert!(rebuilt.read().expect("catalog lock").contains_key(&dune));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_projector_under_a_new_name_rebuilds_from_the_first_event() {
    // Given: a catalog that is up to date under the name "catalog"
    let store = Arc::new(InMemoryEventStore::new());
    let current = empty_catalog();
    let dune = acquire(store.as_ref(), "7", "Dune").await;
    let ada = join(store.as_ref(), "12", "Ada").await;
    lend(store.as_ref(), &dune, &ada).await;
    run_once(
        CatalogProjector::new("catalog", Arc::clone(&current)),
        &store,
    )
    .await;
    let checkpoint = store.load("catalog").await.expect("checkpoint loads");

    // When: the same projector runs under a new name into an empty read model
    // ANCHOR: rebuild
    let rebuilt = empty_catalog();
    let progress = Arc::new(Mutex::new(Progress::default()));
    let (stop, stop_signal) = watch::channel(false);
    let rebuilding = spawn_projection(
        Counted {
            inner: CatalogProjector::new("catalog-v2", Arc::clone(&rebuilt)),
            progress: Arc::clone(&progress),
        },
        Arc::clone(&store),
        stop_signal,
    );

    let mut complete = false;
    while !complete {
        tokio::time::sleep(Duration::from_millis(5)).await;
        complete = applied_everything(store.as_ref(), &progress)
            .await
            .expect("the log can be read");
    }
    // ANCHOR_END: rebuild

    // Then: having no checkpoint to resume from, it has read every event
    let rebuilt = rebuilt.read().expect("catalog lock").clone();
    assert_eq!(rebuilt, *current.read().expect("catalog lock"));
    assert_eq!(
        rebuilt[&dune].availability,
        Availability::Out {
            due: date(2026, 3, 23)
        }
    );

    // And: the old projector's checkpoint is untouched
    assert_eq!(
        store.load("catalog").await.expect("checkpoint loads"),
        checkpoint
    );

    stop.send(true).expect("rebuild task is listening");
    assert!(rebuilding.await.expect("rebuild task joins").is_ok());
}

#[tokio::test]
async fn a_rebuild_that_was_never_given_an_event_is_not_reported_complete() {
    // Given: a log in which the second of three events is of a variant the
    // projector's event type does not have
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let writes = StreamWrites::new()
        .register_stream(dune.clone(), StreamVersion::new(1))
        .and_then(|writes| writes.append(later_release::LibraryEvent::CopyWithdrawn { copy: dune }))
        .expect("event appends");
    let _ = store.append_events(writes).await.expect("event commits");
    let _ = acquire(&store, "8", "Emma").await;

    // When: a counted projector rebuilds from the first event
    let progress = Arc::new(Mutex::new(Progress::default()));
    let error = run_projection(
        Counted {
            inner: CatalogProjector::new("catalog-v2", empty_catalog()),
            progress: Arc::clone(&progress),
        },
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect_err("rebuild stops at the incompatible event");

    // Then: both the incompatible event and the following one remain pending
    assert!(error.to_string().contains("CopyWithdrawn"));
    let lag = events_behind(&store, "catalog-v2", LibraryEvent::event_type_name(), 1000).await;
    assert_eq!(lag, Ok(2));
    assert_eq!(stored_events(&store, "LibraryEvent").await, Ok(3));
    assert_eq!(progress.lock().expect("progress lock").applied, 1);
    assert_eq!(applied_everything(&store, &progress).await, Ok(false));
}
