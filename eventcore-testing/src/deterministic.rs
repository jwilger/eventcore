//! An event store wrapper that reports an exact number of version conflicts.

use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, Event, EventStore, EventStoreError, EventStream,
    EventStreamSlice, StreamId, StreamVersion, StreamWrites,
};

/// An `EventStore` that answers its first *n* appends with a version conflict
/// and then behaves as the store it wraps.
///
/// Use it to test a retry policy and whatever calling code does when retries
/// run out, without arranging a real race. With *n* at or below the policy's
/// retry limit, [`execute`](eventcore::execute) succeeds on attempt *n* + 1.
/// With *n* above it, `execute` returns
/// [`CommandError::ConcurrencyError`](eventcore_types::CommandError).
///
/// The count covers appends with at least one registered stream, including
/// validation-only calls. Build one wrapper per command under test. Each
/// injected conflict names the first registered stream and its expected
/// version. The simulated actual version is one higher, wrapping to zero at
/// `usize::MAX`. No append reaches the backend on a conflict, so the retried
/// command reads the same history and decides the same way. That makes this
/// wrapper unsuitable for testing that a rule holds when another command
/// changes a stream between the read and the append.
///
/// Stream reads, command-state snapshots and projection operations pass
/// through unchanged. Use [`Self::inner`] to inspect the wrapped store.
///
/// # Examples
///
/// ```
/// use eventcore::StreamId;
/// use eventcore_memory::InMemoryEventStore;
/// use eventcore_testing::ContractTestEvent;
/// use eventcore_testing::deterministic::DeterministicConflictStore;
/// use eventcore_types::{EventStore, EventStoreError, StreamVersion, StreamWrites};
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), EventStoreError> {
/// let inner = InMemoryEventStore::new();
/// let store = DeterministicConflictStore::new(&inner, 1);
/// let copy = StreamId::try_new("copy-7").expect("a valid stream ID");
/// let append = || {
///     StreamWrites::new()
///         .register_stream(copy.clone(), StreamVersion::new(0))?
///         .append(ContractTestEvent::new(copy.clone()))
/// };
///
/// // The first append is refused although its expected version is right.
/// let first = store.append_events(append()?).await;
/// assert!(matches!(first, Err(EventStoreError::VersionConflict { .. })));
///
/// // The second reaches the wrapped store.
/// store.append_events(append()?).await?;
/// # Ok(())
/// # }
/// ```
pub struct DeterministicConflictStore<S> {
    inner: S,
    remaining_conflicts: std::sync::atomic::AtomicU32,
}

impl<S> DeterministicConflictStore<S> {
    /// Borrows the underlying store without injecting faults.
    pub fn inner(&self) -> &S {
        &self.inner
    }

    /// Reports conflicts on the next `conflict_count` appends with registrations.
    ///
    /// A count of zero gives a wrapper that passes every call through.
    pub fn new(store: S, conflict_count: u32) -> Self {
        Self {
            inner: store,
            remaining_conflicts: std::sync::atomic::AtomicU32::new(conflict_count),
        }
    }
}

impl<S> EventStore for DeterministicConflictStore<S>
where
    S: EventStore + Sync,
{
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.inner.read_stream(stream_id).await
    }

    async fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.inner.read_stream_after(stream_id, version).await
    }

    async fn load_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        self.inner.load_command_state_snapshot(id).await
    }

    async fn save_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        self.inner.save_command_state_snapshot(id, snapshot).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        use std::sync::atomic::Ordering;

        if let Some(registration) = writes.first_registration()
            && self
                .remaining_conflicts
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        {
            return Err(crate::wrappers::conflict(registration));
        }

        self.inner.append_events(writes).await
    }
}
