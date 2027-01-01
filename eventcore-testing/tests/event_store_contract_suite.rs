//! Backend contract suite for InMemoryEventStore.
//!
//! Uses the unified `backend_contract_tests!` macro to run ALL contract tests.
//! When new tests are added to eventcore-testing, they automatically run here.

use eventcore_memory::InMemoryEventStore;
use eventcore_testing::contract::{
    backend_contract_tests, test_command_state_snapshot_round_trip_and_monotonic,
    test_empty_append_validates_versions, test_positioned_decode_failure,
    test_selected_decode_failure,
};
use eventcore_types::{
    Event, EventFilter, EventPage, EventReader, EventStore, EventStoreError, EventStream,
    EventStreamSlice, StreamId, StreamPosition, StreamWrites,
};

backend_contract_tests! {
    suite = in_memory,
    make_store = eventcore_memory::InMemoryEventStore::new,
    make_checkpoint_store = eventcore_memory::InMemoryCheckpointStore::new,
    make_coordinator = eventcore_memory::InMemoryProjectorCoordinator::new,
}

#[tokio::test]
async fn positioned_decode_failure() {
    test_positioned_decode_failure(InMemoryEventStore::new)
        .await
        .expect("positioned decode failure");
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
