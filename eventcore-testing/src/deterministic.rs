//! An event store wrapper that reports an exact number of version conflicts.

use eventcore_types::{
    Event, EventStore, EventStoreError, EventStream, EventStreamSlice, StreamId, StreamVersion,
    StreamWrites,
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
/// The count covers every `append_events` call on the wrapper, whichever
/// command or stream it belongs to, so build one wrapper per command under
/// test. Each injected conflict is returned without calling the wrapped store
/// and names the placeholder stream `deterministic-conflict`, with expected
/// version 0 and actual version 1. Nothing in the store changes, so the retried
/// command reads the same history and decides the same way. That makes this
/// wrapper unsuitable for testing that a rule holds when another command
/// changes a stream between the read and the append.
///
/// Stream reads always pass through. The snapshot methods of `EventStore` are
/// not forwarded and keep the trait's defaults, so a command that uses
/// command-state snapshots runs without them through this wrapper
/// ([#92](https://github.com/jwilger/eventcore/issues/92)). The type implements
/// only `EventStore`, so it cannot be passed to `run_projection`. Wrap a
/// reference to a store, as the example does, to keep the store for reading
/// back.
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
    /// Wraps `store` so that its next `conflict_count` appends report a version
    /// conflict.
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

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let mut remaining = self
            .remaining_conflicts
            .load(std::sync::atomic::Ordering::SeqCst);
        while remaining > 0 {
            match self.remaining_conflicts.compare_exchange_weak(
                remaining,
                remaining - 1,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            ) {
                Ok(_) => {
                    return Err(EventStoreError::VersionConflict {
                        stream_id: StreamId::try_new("deterministic-conflict").expect("valid"),
                        expected: StreamVersion::new(0),
                        actual: StreamVersion::new(1),
                    });
                }
                Err(actual) => remaining = actual,
            }
        }

        self.inner.append_events(writes).await
    }
}
