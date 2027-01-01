//! Examples for `concepts/events.md`.

use eventcore::sqlite::SqliteEventStore;
use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, execute,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::EventStore;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::domain::{LendCopy, LibraryEvent};
use crate::support::{acquired, copy_stream, due, events_of, given, member_stream, today};

// ANCHOR: stored_payload
#[test]
fn the_stored_payload_is_the_events_serde_json_form() {
    let event = LibraryEvent::CopyLent {
        copy: copy_stream("7"),
        member: member_stream("12"),
        due: due(),
    };

    assert_eq!(
        serde_json::to_value(&event).expect("events serialize"),
        json!({
            "CopyLent": {
                "copy": "copy-7",
                "member": "member-12",
                "due": "2026-03-23",
            }
        })
    );
}
// ANCHOR_END: stored_payload

// ANCHOR: second_event_type
/// A second event type, owned by a stock-taking feature that was written
/// without regard to `LibraryEvent`. It records its facts in copy streams.
/// The tutorial's model has no such type; it exists to show what goes wrong.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ConditionChecked {
    copy: StreamId,
    condition: String,
}

impl Event for ConditionChecked {
    fn stream_id(&self) -> &StreamId {
        &self.copy
    }

    fn event_type_name() -> &'static str {
        "ConditionChecked"
    }
}

#[derive(Command)]
struct CheckCondition {
    #[stream]
    copy: StreamId,
    condition: String,
}

impl CommandLogic for CheckCondition {
    type Event = ConditionChecked;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Ok(vec![ConditionChecked {
            copy: self.copy.clone(),
            condition: self.condition.clone(),
        }]
        .into())
    }
}
// ANCHOR_END: second_event_type

// ANCHOR: mixed_stream
/// Puts a `ConditionChecked` into an empty copy stream, then tries to read
/// that stream as `LibraryEvent` by lending the copy.
async fn lend_a_copy_whose_stream_holds_another_event_type<S>(store: &S) -> CommandError
where
    S: EventStore,
{
    // Given a copy stream that holds an event of another type
    let copy = copy_stream("7");
    let _ = execute(
        store,
        CheckCondition {
            copy: copy.clone(),
            condition: "worn".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("the condition is recorded");

    // When a command whose event type is `LibraryEvent` reads that stream
    execute(
        store,
        LendCopy {
            copy,
            member: member_stream("12"),
            today: today(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect_err("the stream cannot be read as LibraryEvent")
}

#[tokio::test]
async fn a_command_cannot_read_a_stream_with_incompatible_json() {
    // In memory, the stored JSON does not deserialize as a `LibraryEvent`.
    let memory = InMemoryEventStore::new();
    let error = lend_a_copy_whose_stream_holds_another_event_type(&memory).await;
    assert!(matches!(error, CommandError::EventStoreError(_)));
    assert!(
        error
            .to_string()
            .contains("failed to deserialize event for stream copy-7")
    );

    // In SQLite, the stored JSON does not deserialize as a `LibraryEvent`.
    let sqlite = SqliteEventStore::in_memory().expect("in-memory SQLite opens");
    sqlite.migrate().await.expect("schema is created");
    let error = lend_a_copy_whose_stream_holds_another_event_type(&sqlite).await;
    assert!(matches!(error, CommandError::EventStoreError(_)));
    assert!(
        error
            .to_string()
            .contains("failed to deserialize event for stream copy-7")
    );
}
// ANCHOR_END: mixed_stream

// ANCHOR: projector_selects_by_type
#[tokio::test]
async fn a_projector_receives_only_events_stored_under_its_type_name() {
    // Given one store holding events of two types, in different streams
    let store = InMemoryEventStore::new();
    let (shelved, checked) = (copy_stream("7"), copy_stream("8"));
    given(&store, &shelved, vec![acquired(&shelved, "Dune")]).await;
    let _ = execute(
        &store,
        CheckCondition {
            copy: checked.clone(),
            condition: "worn".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("the condition is recorded");

    // When a projector for each type reads the whole store
    let library_events: Vec<LibraryEvent> = events_of(&store).await;
    let condition_events: Vec<ConditionChecked> = events_of(&store).await;

    // Then each received only the events stored under its own type name
    assert_eq!(library_events, [acquired(&shelved, "Dune")]);
    assert_eq!(
        condition_events,
        [ConditionChecked {
            copy: checked,
            condition: "worn".to_string(),
        }]
    );
}
// ANCHOR_END: projector_selects_by_type
