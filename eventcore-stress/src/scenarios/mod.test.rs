use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    Event, EventStore, EventStoreError, EventStream, EventStreamSlice, Operation, StreamId,
    StreamWrites,
};
use tokio::sync::Barrier;

use super::execute_counting_retries;
use crate::config::{BackendChoice, StressConfig};
use crate::domain::{Deposit, new_stream_id, test_amount};

#[tokio::test]
async fn a_first_attempt_success_is_not_a_retry() {
    let store = InMemoryEventStore::new();
    let command = Deposit {
        account_id: new_stream_id(),
        amount: test_amount(1),
    };
    let result = execute_counting_retries(&store, command).await;

    assert!(result.success);
    assert_eq!(result.retries, 0);
}

pub(super) fn two_workers() -> StressConfig {
    StressConfig {
        backend: BackendChoice::Memory,
        concurrency: 2,
        iterations: Some(2),
        duration: None,
    }
}

/// Both commands must be in flight before either sees a conflict. Each retries
/// once; one retry fails and the other commits, regardless of scheduling.
pub(super) struct OverlappingRetries {
    inner: InMemoryEventStore,
    first_attempts: Barrier,
    appends: AtomicUsize,
    streams_per_command: usize,
}

impl OverlappingRetries {
    pub(super) fn new(streams_per_command: usize) -> Self {
        Self {
            inner: InMemoryEventStore::new(),
            first_attempts: Barrier::new(2),
            appends: AtomicUsize::new(0),
            streams_per_command,
        }
    }
}

impl EventStore for OverlappingRetries {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.inner.read_stream(id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        match self.appends.fetch_add(1, Ordering::Relaxed) {
            0 | 1 => {
                tokio::time::timeout(Duration::from_secs(5), self.first_attempts.wait())
                    .await
                    .expect("both commands should reach their first append");
                assert_eq!(writes.expected_versions().len(), self.streams_per_command);
                let (id, expected) = writes
                    .expected_versions()
                    .iter()
                    .next()
                    .expect("registered stream");
                Err(EventStoreError::VersionConflict {
                    stream_id: id.clone(),
                    expected: *expected,
                    actual: expected.increment(),
                })
            }
            2 => Err(EventStoreError::StoreFailure {
                operation: Operation::AppendEvents,
                source: None,
            }),
            _ => self.inner.append_events(writes).await,
        }
    }
}
