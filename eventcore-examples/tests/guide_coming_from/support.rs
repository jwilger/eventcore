//! Test support shared by the slices.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use eventcore::{
    Command, CommandError, CommandLogic, Event, EventStream, NewEvents, RetryPolicy, StreamId,
    execute,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{EventStore, EventStoreError, EventStreamSlice, Operation, StreamWrites};

use crate::library::LibraryEvent;

/// Appends events as prior history, one at a time and in the order given.
///
/// The slices under test own the real decisions. This command has no rule: it
/// records whatever the test says already happened.
pub(crate) async fn given(store: &InMemoryEventStore, events: Vec<LibraryEvent>) {
    #[derive(Command)]
    struct Record {
        #[stream]
        stream: StreamId,
        event: LibraryEvent,
    }

    impl CommandLogic for Record {
        type Event = LibraryEvent;
        type State = ();

        fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
            state
        }

        fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
            Ok(vec![self.event.clone()].into())
        }
    }

    for event in events {
        let recorded = execute(
            store,
            Record {
                stream: event.stream_id().clone(),
                event,
            },
            RetryPolicy::new(),
        )
        .await;
        assert!(recorded.is_ok(), "history should be recorded");
    }
}

type Rival<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// A store that lets one rival piece of work finish between a command's read
/// and its first write, the way another desk would in production.
///
/// Reads and writes go to the inner store. Immediately before the first
/// append, the rival future runs to completion against the same inner store,
/// so the append that follows carries versions that are now out of date.
pub(crate) struct RacingStore<'a, S> {
    inner: &'a S,
    rival: Mutex<Option<Rival<'a>>>,
}

impl<'a, S> RacingStore<'a, S> {
    pub(crate) fn new(inner: &'a S, rival: impl Future<Output = ()> + Send + 'a) -> Self {
        Self {
            inner,
            rival: Mutex::new(Some(Box::pin(rival))),
        }
    }
}

impl<S: EventStore> EventStore for RacingStore<'_, S> {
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
        let rival = self
            .rival
            .lock()
            .map_err(|_| {
                EventStoreError::store_failure(Operation::AppendEvents, "rival mutex poisoned")
            })?
            .take();
        if let Some(rival) = rival {
            rival.await;
        }
        self.inner.append_events(writes).await
    }
}
