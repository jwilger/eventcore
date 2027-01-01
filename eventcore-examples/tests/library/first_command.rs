//! Chapter 1 of the tutorial: the whole program as it stands after the first
//! step. Later chapters replace it with the modules beside this file.

// ANCHOR: imports
use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, collect_events,
    execute,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::EventStore;
use serde::{Deserialize, Serialize};
// ANCHOR_END: imports

// ANCHOR: event
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum LibraryEvent {
    CopyAcquired { copy: StreamId, title: String },
}

impl Event for LibraryEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            LibraryEvent::CopyAcquired { copy, .. } => copy,
        }
    }

    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}
// ANCHOR_END: event

// ANCHOR: command
#[derive(Command)]
struct AcquireCopy {
    #[stream]
    copy: StreamId,
    title: String,
}

impl CommandLogic for AcquireCopy {
    type Event = LibraryEvent;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Ok(vec![LibraryEvent::CopyAcquired {
            copy: self.copy.clone(),
            title: self.title.clone(),
        }]
        .into())
    }
}
// ANCHOR_END: command

// ANCHOR: test
#[tokio::test]
async fn acquiring_a_copy_records_the_fact() {
    // Given an empty store and the stream for one physical copy
    let store = InMemoryEventStore::new();
    let copy = StreamId::try_new("copy-7").expect("a valid stream id");

    // When the library acquires the copy
    let response = execute(
        &store,
        AcquireCopy {
            copy: copy.clone(),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("the command succeeds");

    // Then the copy's stream holds exactly that fact
    let stream = store
        .read_stream::<LibraryEvent>(copy.clone())
        .await
        .expect("the stream opens");
    let events = collect_events(stream).await.expect("every event decodes");

    println!("attempts: {}", response.attempts());
    println!("{events:#?}");

    assert_eq!(
        events,
        vec![LibraryEvent::CopyAcquired {
            copy,
            title: "Dune".to_string(),
        }]
    );
}
// ANCHOR_END: test

#[tokio::test]
async fn nothing_stops_the_same_copy_being_acquired_twice() {
    // Given a copy that was already acquired
    let store = InMemoryEventStore::new();
    let copy = StreamId::try_new("copy-7").expect("a valid stream id");
    let acquire = || AcquireCopy {
        copy: copy.clone(),
        title: "Dune".to_string(),
    };
    let first = execute(&store, acquire(), RetryPolicy::new()).await;

    // When the same command runs again
    let second = execute(&store, acquire(), RetryPolicy::new()).await;

    // Then both succeed and the stream holds the fact twice
    assert!(first.is_ok() && second.is_ok());
    let stream = store
        .read_stream::<LibraryEvent>(copy)
        .await
        .expect("the stream opens");
    let events = collect_events(stream).await.expect("every event decodes");
    assert_eq!(events.len(), 2);
}
