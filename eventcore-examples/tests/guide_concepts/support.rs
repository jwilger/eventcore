//! Test support shared by the Concepts examples. None of this is shown in the
//! book except where a chapter says so.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, ProjectionConfig, Projector,
    RetryPolicy, StreamId, StreamPosition, collect_events, execute, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    EventStore, EventStoreError, EventStream, EventStreamSlice, Operation, StreamWrites,
};

use crate::domain::{LendCopy, LibraryEvent};

/// The stream that holds one member's history.
pub(crate) fn member_stream(member_number: &str) -> StreamId {
    StreamId::try_new(format!("member-{member_number}")).expect("a valid member number")
}

/// The stream that holds one physical copy's history, named by its barcode.
pub(crate) fn copy_stream(barcode: &str) -> StreamId {
    StreamId::try_new(format!("copy-{barcode}")).expect("a valid barcode")
}

/// The day every example loan goes out: 2 March 2026.
pub(crate) fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, 2).expect("a real date")
}

/// The day those loans are due: 21 days later, 23 March 2026.
pub(crate) fn due() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, 23).expect("a real date")
}

pub(crate) fn joined(member: &StreamId, name: &str) -> LibraryEvent {
    LibraryEvent::MemberJoined {
        member: member.clone(),
        name: name.to_string(),
    }
}

pub(crate) fn acquired(copy: &StreamId, title: &str) -> LibraryEvent {
    LibraryEvent::CopyAcquired {
        copy: copy.clone(),
        title: title.to_string(),
    }
}

pub(crate) fn lent(copy: &StreamId, member: &StreamId) -> LibraryEvent {
    LibraryEvent::CopyLent {
        copy: copy.clone(),
        member: member.clone(),
        due: due(),
    }
}

/// Appends the given events to one stream with no rules. The tests use it for
/// their Given step, so that each example defines only the command it is about.
#[derive(Command)]
pub(crate) struct Record {
    #[stream]
    pub(crate) stream: StreamId,
    pub(crate) events: Vec<LibraryEvent>,
}

impl CommandLogic for Record {
    type Event = LibraryEvent;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Ok(self.events.clone().into())
    }
}

pub(crate) async fn given<S: EventStore>(
    store: &S,
    stream_id: &StreamId,
    events: Vec<LibraryEvent>,
) {
    let _ = execute(
        store,
        Record {
            stream: stream_id.clone(),
            events,
        },
        RetryPolicy::new(),
    )
    .await
    .expect("recording the given events succeeds");
}

/// Lend a copy to a member on 2 March 2026, so that it is due on 23 March.
pub(crate) async fn lend<S: EventStore>(store: &S, copy: &StreamId, member: &StreamId) {
    let _ = execute(
        store,
        LendCopy {
            copy: copy.clone(),
            member: member.clone(),
            today: today(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("the loan is allowed");
}

/// A projector that keeps every event it is given. Each instance takes a
/// fresh name, so it has no checkpoint and reads the store from the start.
pub(crate) struct Collector<E> {
    name: String,
    events: Arc<Mutex<Vec<E>>>,
}

impl<E> Collector<E> {
    pub(crate) fn new(events: Arc<Mutex<Vec<E>>>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self {
            name: format!("collector-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
            events,
        }
    }
}

impl<E: Send + 'static> Projector for Collector<E> {
    type Event = E;
    type Error = Infallible;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.events.lock().expect("collector lock").push(event);
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }
}

/// Every event of type `E` in the store, in the order a projector receives
/// them (up to the 1,000 events one batch run delivers).
pub(crate) async fn events_of<E>(store: &InMemoryEventStore) -> Vec<E>
where
    E: Event,
{
    let collected = Arc::new(Mutex::new(Vec::new()));
    run_projection(
        Collector::<E>::new(Arc::clone(&collected)),
        store,
        ProjectionConfig::default(),
    )
    .await
    .expect("collecting events succeeds");
    collected.lock().expect("collector lock").clone()
}

/// Every event in one stream, oldest first.
pub(crate) async fn history<S: EventStore>(store: &S, stream: &StreamId) -> Vec<LibraryEvent> {
    let events = store
        .read_stream::<LibraryEvent>(stream.clone())
        .await
        .expect("the stream opens");
    collect_events(events).await.expect("every event decodes")
}

pub(crate) async fn all_events(store: &InMemoryEventStore) -> Vec<LibraryEvent> {
    events_of(store).await
}

type Rival<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// A store that lets one rival piece of work finish between a command's read
/// and its first write, the way another desk would in production. The
/// tutorial's test support has the same helper.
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
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::AppendEvents,
            })?
            .take();
        if let Some(rival) = rival {
            rival.await;
        }
        self.inner.append_events(writes).await
    }
}
