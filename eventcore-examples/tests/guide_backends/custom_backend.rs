//! Examples for "Write an event store backend": a complete store that keeps
//! one log in memory, and the contract suite run against it.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use eventcore::{ProjectionConfig, RetryPolicy, execute, run_projection};
use eventcore_types::{
    CheckpointStore, CommandStateSnapshot, CommandStateSnapshotId, Event, EventDecodeError,
    EventFilter, EventPage, EventRead, EventReader, EventStore, EventStoreError, EventStream,
    EventStreamSlice, ProjectorCoordinator, StreamId, StreamPosition, StreamVersion, StreamWrites,
};
use tokio::sync::Barrier;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::domain::{
    AcquireCopy, Availability, Catalog, CatalogProjector, JoinLibrary, LendCopy, LibraryError,
    LibraryEvent, availability, copy_stream, due_day, lending_day, member_stream, refusal,
};

// ANCHOR: storage
/// One stored event. Its index in the log, counted from one, is its position.
struct Stored {
    stream_id: StreamId,
    event_type: &'static str,
    json: String,
}

#[derive(Default)]
struct Ledger {
    log: Vec<Stored>,
    snapshots: HashMap<CommandStateSnapshotId, CommandStateSnapshot>,
    checkpoints: HashMap<String, StreamPosition>,
    leaders: HashSet<String>,
}

impl Ledger {
    fn version_of(&self, stream_id: &StreamId) -> StreamVersion {
        let events = self
            .log
            .iter()
            .filter(|stored| &stored.stream_id == stream_id);
        StreamVersion::new(events.count())
    }
}

/// An event store that keeps everything in one mutex-guarded log.
#[derive(Clone, Default)]
pub(crate) struct LedgerStore {
    ledger: Arc<Mutex<Ledger>>,
}

impl LedgerStore {
    fn lock(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn position_of(index: usize) -> StreamPosition {
    StreamPosition::new(Uuid::from_u128(index as u128 + 1))
}
// ANCHOR_END: storage

// ANCHOR: event_store
impl EventStore for LedgerStore {
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        let events: Vec<Result<E, EventStoreError>> = self
            .lock()
            .log
            .iter()
            .filter(|stored| stored.stream_id == stream_id)
            .map(|stored| {
                serde_json::from_str(&stored.json).map_err(|error| {
                    EventStoreError::DeserializationFailed {
                        stream_id: stream_id.clone(),
                        detail: error.to_string(),
                    }
                })
            })
            .collect();
        Ok(EventStream::new(futures::stream::iter(events)))
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        // One lock covers the checks and the writes, so no other append can
        // slip between them.
        let mut ledger = self.lock();

        // Check every registered stream, including those that receive no
        // event, before writing anything.
        for (stream_id, expected) in writes.expected_versions() {
            let actual = ledger.version_of(stream_id);
            if actual != *expected {
                return Err(EventStoreError::VersionConflict {
                    stream_id: stream_id.clone(),
                    expected: *expected,
                    actual,
                });
            }
        }

        for entry in writes.into_entries() {
            ledger.log.push(Stored {
                stream_id: entry.stream_id,
                event_type: entry.event_type,
                json: entry.event_data.get().to_owned(),
            });
        }
        Ok(EventStreamSlice)
    }

    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        Ok(self.lock().snapshots.get(&snapshot_id).cloned())
    }

    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        let mut ledger = self.lock();
        let is_stale = ledger
            .snapshots
            .get(&snapshot_id)
            .is_some_and(|stored| !snapshot.covers(stored));
        if !is_stale {
            let _ = ledger.snapshots.insert(snapshot_id, snapshot);
        }
        Ok(())
    }
}
// ANCHOR_END: event_store

// ANCHOR: event_reader
impl EventReader for LedgerStore {
    type Error = EventStoreError;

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
        let names = filter.event_type_names::<E>();
        self.lock()
            .log
            .iter()
            .enumerate()
            .map(|(index, stored)| (position_of(index), stored))
            .filter(|(position, _)| page.after_position().is_none_or(|after| *position > after))
            .filter(|(_, stored)| {
                filter
                    .stream_prefix()
                    .is_none_or(|prefix| stored.stream_id.starts_with(prefix.as_ref()))
            })
            .filter(|(_, stored)| {
                filter
                    .stream_pattern()
                    .is_none_or(|pattern| pattern.matches(&stored.stream_id))
            })
            .filter(|(_, stored)| names.contains(&stored.event_type))
            .take(page.limit().into_inner())
            .map(|(position, stored)| {
                EventDecodeError::at_position(
                    position,
                    &stored.stream_id,
                    stored.event_type,
                    serde_json::from_str(&stored.json),
                )
            })
            .collect()
    }
}
// ANCHOR_END: event_reader

// ANCHOR: checkpoints
impl CheckpointStore for LedgerStore {
    type Error = Infallible;

    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        Ok(self.lock().checkpoints.get(name).copied())
    }

    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        let _ = self.lock().checkpoints.insert(name.to_string(), position);
        Ok(())
    }
}
// ANCHOR_END: checkpoints

// ANCHOR: coordinator
#[derive(Debug, thiserror::Error)]
#[error("another runner leads the projector '{0}'")]
pub(crate) struct LeadershipTaken(String);

/// Holds leadership of one projector until it is dropped.
pub(crate) struct Leadership {
    store: LedgerStore,
    projector: String,
}

impl Drop for Leadership {
    fn drop(&mut self) {
        let _ = self.store.lock().leaders.remove(&self.projector);
    }
}

impl ProjectorCoordinator for LedgerStore {
    type Error = LeadershipTaken;
    type Guard = Leadership;

    fn is_contention(_: &LeadershipTaken) -> bool {
        true // This coordinator can only fail because another runner leads.
    }

    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        if !self.lock().leaders.insert(subscription_name.to_string()) {
            return Err(LeadershipTaken(subscription_name.to_string()));
        }
        Ok(Leadership {
            store: self.clone(),
            projector: subscription_name.to_string(),
        })
    }
}
// ANCHOR_END: coordinator

// ANCHOR: contract_suite
mod contract {
    use eventcore_testing::contract::backend_contract_tests;

    backend_contract_tests! {
        suite = ledger_store,
        make_store = crate::custom_backend::LedgerStore::default,
        make_checkpoint_store = crate::custom_backend::LedgerStore::default,
        make_coordinator = crate::custom_backend::LedgerStore::default,
    }

    #[tokio::test]
    async fn positioned_decode_failure() {
        eventcore_testing::contract::test_positioned_decode_failure(super::LedgerStore::default)
            .await
            .expect("positioned decode failure");
    }
}
// ANCHOR_END: contract_suite

// ANCHOR: racing_appends
/// Starts `writers` appends at the same moment, each expecting the stream to
/// be empty, and returns how many succeeded and how many lost with a
/// `VersionConflict`.
async fn race_appends<S>(store: S, writers: usize) -> Result<(usize, usize), EventStoreError>
where
    S: EventStore + Clone + Send + Sync + 'static,
{
    let start = Arc::new(Barrier::new(writers));
    let mut racers = JoinSet::new();
    for _ in 0..writers {
        let store = store.clone();
        let start = Arc::clone(&start);
        let _ = racers.spawn(async move {
            let writes = StreamWrites::new()
                .register_stream(copy_stream("7"), StreamVersion::new(0))?
                .append(LibraryEvent::CopyAcquired {
                    copy: copy_stream("7"),
                    title: "Dune".to_string(),
                })?;
            let _ = start.wait().await;
            store.append_events(writes).await
        });
    }

    let (mut won, mut lost) = (0, 0);
    while let Some(racer) = racers.join_next().await {
        match racer.expect("a racing append does not panic") {
            Ok(_) => won += 1,
            Err(EventStoreError::VersionConflict { .. }) => lost += 1,
            Err(other) => return Err(other),
        }
    }
    Ok((won, lost))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exactly_one_of_many_racing_appends_wins() -> Result<(), EventStoreError> {
    for _ in 0..50 {
        let store = LedgerStore::default();

        let outcome = race_appends(store.clone(), 8).await?;

        assert_eq!(outcome, (1, 7));
        assert_eq!(
            store.lock().version_of(&copy_stream("7")),
            StreamVersion::new(1)
        );
    }
    Ok(())
}
// ANCHOR_END: racing_appends

#[tokio::test]
async fn the_library_runs_on_the_custom_store() -> Result<(), Box<dyn std::error::Error>> {
    // Given: a store nobody but this guide has ever seen
    let store = LedgerStore::default();
    let catalog = Catalog::default();
    let applied = Arc::new(Mutex::new(0));

    // When: the library's commands and its catalog projection run on it
    let _ = execute(
        &store,
        AcquireCopy {
            copy: copy_stream("7"),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    let _ = execute(
        &store,
        JoinLibrary {
            member: member_stream("12"),
            name: "Ada".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    let _ = execute(
        &store,
        LendCopy {
            copy: copy_stream("7"),
            member: member_stream("12"),
            today: lending_day(),
        },
        RetryPolicy::new(),
    )
    .await?;
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await?;

    // Then: the catalog shows the copy out, and a second loan is refused
    assert_eq!(
        availability(&catalog, &copy_stream("7")),
        Some(Availability::Out { due: due_day() })
    );
    let again = execute(
        &store,
        LendCopy {
            copy: copy_stream("7"),
            member: member_stream("12"),
            today: lending_day(),
        },
        RetryPolicy::new(),
    )
    .await;
    let error = again.expect_err("the copy is out");
    assert_eq!(refusal(&error), Some(&LibraryError::CopyNotOnShelf));
    Ok(())
}
