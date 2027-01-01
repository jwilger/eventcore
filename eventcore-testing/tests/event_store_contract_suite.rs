//! Backend contract suite for InMemoryEventStore.
//!
//! Uses the unified `backend_contract_tests!` macro to run ALL contract tests.
//! When new tests are added to eventcore-testing, they automatically run here.

use eventcore_memory::{InMemoryCheckpointStore, InMemoryEventStore, InMemoryProjectorCoordinator};
use eventcore_testing::contract::{
    backend_contract_tests, test_command_state_snapshot_round_trip_and_monotonic,
    test_coordination_leadership_released_on_guard_drop, test_empty_append_validates_versions,
    test_positioned_decode_failure, test_read_stream_decodes_stored_json,
    test_read_stream_errors_on_type_mismatch, test_selected_decode_failure,
};
use eventcore_types::{
    BatchSize, Event, EventFilter, EventPage, EventReader, EventStore, EventStoreError,
    EventStream, EventStreamSlice, ProjectorCoordinator, StreamId, StreamPosition, StreamVersion,
    StreamWrites,
};

fn make_store() -> InMemoryEventStore {
    InMemoryEventStore::new()
}

// The suites exercise a neighboring function, an imported type in a closure
// and imported paths.
backend_contract_tests! {
    suite = in_memory,
    make_store = make_store,
    make_checkpoint_store = InMemoryCheckpointStore::new,
    make_coordinator = InMemoryProjectorCoordinator::new,
}

struct ReplayOnly(InMemoryEventStore);

impl EventStore for ReplayOnly {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.0.read_stream(id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        self.0.append_events(writes).await
    }
}

impl EventReader for ReplayOnly {
    type Error = EventStoreError;

    async fn read_events<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        self.0.read_events(filter, page).await
    }
}

backend_contract_tests! {
    suite = replay_only,
    make_store = || ReplayOnly(InMemoryEventStore::new()),
    make_checkpoint_store = InMemoryCheckpointStore::new,
    make_coordinator = InMemoryProjectorCoordinator::new,
    snapshots = disabled,
}

#[tokio::test]
async fn disabled_snapshot_contract_rejects_stores_that_retain_snapshots() {
    // Given a store that persists command-state snapshots,
    // when it declares that it uses the no-storage defaults,
    let failure = eventcore_testing::test_command_state_snapshot_disabled(make_store)
        .await
        .expect_err("a stored snapshot contradicts the declaration");
    // Then the contract must have attempted a save, not just checked a missing ID.
    assert!(failure.to_string().contains("returned a saved snapshot"));
}

#[tokio::test]
#[expect(deprecated, reason = "exercise the original public helper name")]
async fn original_conflict_helper_still_runs_the_sequential_check() {
    // Given a store that rejects even the first append,
    let factory =
        || eventcore_testing::DeterministicConflictStore::new(InMemoryEventStore::new(), 1);
    // When callers use the old or the new name,
    let original = eventcore_testing::test_concurrent_version_conflicts(factory).await;
    let renamed = eventcore_testing::test_stale_expected_version_is_rejected(factory).await;
    // Then both report the first uncontested write, each on its own unique stream.
    for outcome in [original, renamed] {
        let message = outcome.expect_err("initial append").to_string();
        assert!(message.starts_with(concat!(
            "[stale_expected_version_is_rejected] append_events operation returned unexpected error: ",
            "version conflict on stream contract::stale_expected_version_is_rejected::shared::",
        )), "{message}");
        assert!(
            message.ends_with(": expected version 0, found 1"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn positioned_decode_failure() {
    test_positioned_decode_failure(InMemoryEventStore::new)
        .await
        .expect("positioned decode failure");
}

struct DelayedDisconnect(std::sync::atomic::AtomicUsize);

impl ProjectorCoordinator for DelayedDisconnect {
    type Guard = ();
    type Error = std::io::Error;

    async fn try_acquire(&self, _: &str) -> Result<Self::Guard, Self::Error> {
        // First two attempts model immediate, acknowledged handoff. On the
        // third, the server has not noticed an unacknowledged disconnect.
        if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
            return Err(std::io::Error::other("still held"));
        }
        Ok(())
    }
}

#[tokio::test]
async fn coordination_contract_allows_a_delayed_disconnect() {
    // Given a backend that briefly retains the lock after cancellation,
    let factory = || DelayedDisconnect(Default::default());
    // When checking release, only explicit handoff must be immediate.
    test_coordination_leadership_released_on_guard_drop(factory)
        .await
        .expect("the next retry should acquire leadership");
}

#[tokio::test]
async fn coordination_contract_rejects_an_unclassified_failure_instead_of_contention() {
    // Given a coordinator that fails on the second acquisition without
    // classifying the error, the contract must not assume a healthy standby.
    let factory = || DelayedDisconnect(std::sync::atomic::AtomicUsize::new(1));
    let result =
        eventcore_testing::contract::test_coordination_second_instance_blocked(factory).await;
    assert!(result.is_err());
}

#[test]
fn a_poisoned_lock_is_not_leadership_contention() {
    // Given a lock failure, both memory coordinators must report an outage.
    let error = eventcore_memory::InMemoryCoordinationError::LockPoisoned {
        message: "another instance holds the lock".into(),
    };
    assert!(!InMemoryEventStore::is_contention(&error));
    assert!(!InMemoryProjectorCoordinator::is_contention(&error));
}

struct ReversedConflict(InMemoryEventStore);

impl EventStore for ReversedConflict {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.0.read_stream(id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        match self.0.append_events(writes).await {
            Err(EventStoreError::VersionConflict {
                stream_id,
                expected,
                actual,
            }) => Err(EventStoreError::VersionConflict {
                stream_id,
                expected: actual,
                actual: expected,
            }),
            result => result,
        }
    }
}

#[tokio::test]
async fn empty_append_contract_rejects_the_wrong_conflict_versions() {
    // Given a store that swaps the expected and actual versions
    let factory = || ReversedConflict(InMemoryEventStore::new());
    // When validating a stale read with no events
    let failure = test_empty_append_validates_versions(factory)
        .await
        .expect_err("swapped versions");
    // Then a conflict alone is not enough to satisfy the contract
    assert!(
        failure
            .to_string()
            .contains("expected conflict on changed stream")
    );
}

/// Faults a backend can introduce while still decoding compatible data.
#[derive(Clone, Copy)]
enum ReadFault {
    MissingRow,
    WrongErrorStream,
    EmptySuffix,
}

struct FaultyReads(InMemoryEventStore, ReadFault);

impl EventStore for FaultyReads {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        use futures::StreamExt;

        let stream = self.0.read_stream(id).await?;
        match self.1 {
            ReadFault::MissingRow => Ok(EventStream::new(stream.skip(1))),
            ReadFault::WrongErrorStream => Ok(EventStream::new(stream.map(|item| {
                item.map_err(|_| EventStoreError::DeserializationFailed {
                    stream_id: StreamId::try_new("unrelated").unwrap(),
                    detail: "missing field".into(),
                })
            }))),
            ReadFault::EmptySuffix => Ok(stream),
        }
    }

    async fn read_stream_after<E: Event>(
        &self,
        id: StreamId,
        version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        if matches!(self.1, ReadFault::EmptySuffix) {
            return Ok(EventStream::new(futures::stream::empty()));
        }
        self.0.read_stream_after(id, version).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let result = self.0.append_events(writes).await?;
        if matches!(self.1, ReadFault::EmptySuffix) {
            // The compatibility test must actually write both rows under a
            // routing key different from the one used to read them back.
            let rows = self
                .0
                .read_events::<eventcore_testing::contract::ContractTestEvent>(
                    EventFilter::all().with_event_type("Writer".into()),
                    EventPage::first(BatchSize::new(3)),
                )
                .await?;
            assert_eq!(rows.len(), 2);
        }
        Ok(result)
    }
}

#[tokio::test]
async fn wrapped_tail_reads_reach_the_backends_specialized_reader() {
    use eventcore_testing::{ChaosConfig, ChaosEventStoreExt, DeterministicConflictStore};

    // Given a backend whose full reader works but whose tail reader loses a row,
    let factory = || {
        let store = FaultyReads(InMemoryEventStore::new(), ReadFault::EmptySuffix);
        std::sync::Arc::new(DeterministicConflictStore::new(
            store.with_chaos(ChaosConfig::default()),
            0,
        ))
    };
    // When the contract reads the suffix through all three wrappers,
    let failure = test_read_stream_decodes_stored_json(factory)
        .await
        .expect_err("a full read followed by skip would hide the backend fault");
    // Then no wrapper silently substituted its default read-and-skip implementation.
    assert!(failure.to_string().contains("expected 1 compatible events"));
}

#[tokio::test]
async fn read_contracts_reject_missing_rows_and_misattributed_errors() {
    // Given: a store can lose a row, name the wrong stream, or lose the suffix.
    for (fault, expected) in [
        (ReadFault::MissingRow, "expected 2 compatible events"),
        (ReadFault::WrongErrorStream, "decode incomplete JSON"),
        (ReadFault::EmptySuffix, "expected 1 compatible events"),
    ] {
        // When the contract exercises both compatible and incompatible readers,
        let failure = test_read_stream_decodes_stored_json(move || {
            FaultyReads(InMemoryEventStore::new(), fault)
        })
        .await
        .expect_err("faulty reader");
        // Then it identifies the failed obligation.
        assert!(failure.to_string().contains(expected), "{failure}");
    }
    let failure = test_read_stream_errors_on_type_mismatch(|| {
        FaultyReads(InMemoryEventStore::new(), ReadFault::MissingRow)
    })
    .await
    .expect_err("discarded error");
    assert!(failure.to_string().contains("empty results"));
}

/// A backend with the old behavior: a failed decode looks like an empty page.
struct LossyReader(InMemoryEventStore);

impl EventStore for LossyReader {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.0.read_stream(id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        self.0.append_events(writes).await
    }
}

impl EventReader for LossyReader {
    type Error = EventStoreError;

    async fn read_events<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        Ok(self
            .0
            .read_event_results(filter, page)
            .await?
            .into_iter()
            .flatten()
            .collect())
    }
}

#[tokio::test]
async fn snapshot_round_trip_contract_detects_a_store_that_discards_saves() {
    // Given a wrapper that keeps the trait's no-storage defaults
    let factory = || LossyReader(InMemoryEventStore::new());
    // When explicitly checking for snapshot persistence
    let failure = test_command_state_snapshot_round_trip_and_monotonic(factory)
        .await
        .expect_err("no persistence");
    // Then the test reaches the load and reports the missing record
    assert!(failure.to_string().contains("saved snapshot was missing"));
}

#[tokio::test]
async fn contract_rejects_a_reader_that_omits_selected_decode_failures() {
    // Given a backend that drops malformed rows
    let factory = || LossyReader(InMemoryEventStore::new());
    // When checking its projection reader
    let failure = test_selected_decode_failure(factory)
        .await
        .expect_err("lossy reader");
    // Then the contract identifies the missing error
    assert!(failure.to_string().contains("expected a decode error"));
    let failure = test_positioned_decode_failure(factory)
        .await
        .expect_err("missing middle row");
    assert!(failure.to_string().contains("positioned error"));
}
