//! Examples for `concepts/streams.md`.

use eventcore::{
    Command, CommandError, CommandLogic, CommandStreams, NewEvents, RetryPolicy,
    StreamDeclarations, StreamDeclarationsError, StreamId, execute, require,
};
use eventcore_memory::InMemoryEventStore;

use crate::domain::{LibraryError, LibraryEvent, PlaceHold};
use crate::support::{
    RacingStore, acquired, all_events, copy_stream, given, joined, lend, lent, member_stream,
};

// ANCHOR: stream_id_rules
#[test]
fn stream_ids_are_trimmed_then_validated() {
    // Surrounding whitespace is removed before validation.
    let copy = StreamId::try_new("  copy-7  ").expect("valid after trimming");
    assert_eq!(copy.to_string(), "copy-7");

    // Empty (after trimming) and longer than 255 characters are rejected.
    assert!(StreamId::try_new("   ").is_err());
    assert!(StreamId::try_new("c".repeat(255)).is_ok());
    assert!(StreamId::try_new("c".repeat(256)).is_err());

    // The glob metacharacters are reserved for stream patterns.
    for reserved in ["copy-*", "copy-?", "copy-[7", "copy-7]"] {
        assert!(StreamId::try_new(reserved).is_err());
    }
}
// ANCHOR_END: stream_id_rules

// ANCHOR: read_only_conflict
#[tokio::test]
async fn a_change_to_a_stream_that_was_only_read_is_a_conflict() {
    // Given Grace, a member; Dune, which Ada has out; and Emma, on the shelf
    let store = InMemoryEventStore::new();
    let (ada, grace) = (member_stream("12"), member_stream("30"));
    let (dune, emma) = (copy_stream("7"), copy_stream("8"));
    given(&store, &grace, vec![joined(&grace, "Grace")]).await;
    given(
        &store,
        &dune,
        vec![acquired(&dune, "Dune"), lent(&dune, &ada)],
    )
    .await;
    given(&store, &emma, vec![acquired(&emma, "Emma")]).await;

    // And another desk that lends Emma to Grace after `PlaceHold` has read its
    // streams and before it appends. That loan writes `LoanOpened` to Grace's
    // stream and nothing to Dune's.
    let other_desk = lend(&store, &emma, &grace);
    let this_desk = RacingStore::new(&store, other_desk);

    // When Grace places a hold on Dune
    let response = execute(
        &this_desk,
        PlaceHold {
            copy: dune.clone(),
            member: grace.clone(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("the hold is placed");

    // Then the first append was rejected, although `PlaceHold` writes nothing
    // to Grace's stream, and the second attempt committed
    assert_eq!(response.attempts(), 2);
    assert_eq!(
        all_events(&store).await.last(),
        Some(&LibraryEvent::HoldPlaced {
            copy: dune.clone(),
            member: grace.clone(),
        })
    );
}
// ANCHOR_END: read_only_conflict

// ANCHOR: undeclared_stream
/// A mistake: the command declares only the member's stream, but `HoldPlaced`
/// routes itself to the copy's stream.
#[derive(Command)]
struct MisroutedHold {
    #[stream]
    member: StreamId,
    copy: StreamId,
}

impl CommandLogic for MisroutedHold {
    type Event = LibraryEvent;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Ok(vec![LibraryEvent::HoldPlaced {
            copy: self.copy.clone(),
            member: self.member.clone(),
        }]
        .into())
    }
}

#[tokio::test]
async fn an_event_for_an_undeclared_stream_fails_the_command() {
    // Given an empty store
    let store = InMemoryEventStore::new();

    // When the command returns an event for a stream it did not declare
    let error = execute(
        &store,
        MisroutedHold {
            member: member_stream("12"),
            copy: copy_stream("7"),
        },
        RetryPolicy::new(),
    )
    .await
    .expect_err("the event has no stream to go to");

    // Then execution fails before anything reaches the store
    assert!(matches!(error, CommandError::EventStoreError(_)));
    assert_eq!(
        error.to_string(),
        "event store error: stream copy-7 must be registered before appending events"
    );
    assert!(all_events(&store).await.is_empty());
}
// ANCHOR_END: undeclared_stream

// ANCHOR: manual_streams
/// The library buys several copies of one title and shelves them together.
/// The number of streams is not known at compile time, so the command
/// implements `CommandStreams` by hand.
pub(crate) struct AcquireCopies {
    copies: StreamDeclarations,
    title: String,
}

impl AcquireCopies {
    /// Rejects an empty list or duplicate copy IDs before execution.
    pub(crate) fn new(copies: Vec<StreamId>, title: &str) -> Result<Self, StreamDeclarationsError> {
        Ok(Self {
            copies: StreamDeclarations::try_from_streams(copies)?,
            title: title.to_string(),
        })
    }
}

impl CommandStreams for AcquireCopies {
    fn stream_declarations(&self) -> StreamDeclarations {
        self.copies.clone()
    }
}

impl CommandLogic for AcquireCopies {
    type Event = LibraryEvent;
    /// Whether any of these copies is already in the library.
    type State = bool;

    fn apply(&self, any_acquired: Self::State, event: &Self::Event) -> Self::State {
        any_acquired || matches!(event, LibraryEvent::CopyAcquired { .. })
    }

    fn handle(&self, any_acquired: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(!any_acquired, LibraryError::CopyAlreadyAcquired);

        Ok(self
            .copies
            .iter()
            .map(|copy| LibraryEvent::CopyAcquired {
                copy: copy.clone(),
                title: self.title.clone(),
            })
            .collect::<Vec<_>>()
            .into())
    }
}
// ANCHOR_END: manual_streams

#[tokio::test]
async fn a_hand_written_declaration_covers_a_variable_number_of_streams() {
    // Given an empty store
    let store = InMemoryEventStore::new();
    let copies = vec![copy_stream("7"), copy_stream("70"), copy_stream("71")];

    // When three copies are acquired in one command
    let command = AcquireCopies::new(copies.clone(), "Dune").expect("distinct, non-empty copies");
    let _ = execute(&store, command, RetryPolicy::new())
        .await
        .expect("the copies are acquired");

    // Then each copy's stream holds its own fact
    let acquired: Vec<StreamId> = all_events(&store)
        .await
        .into_iter()
        .map(|event| match event {
            LibraryEvent::CopyAcquired { copy, .. } => copy,
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    assert_eq!(acquired, copies);

    // And acquiring one of them again is refused
    let again = AcquireCopies::new(vec![copy_stream("70")], "Dune").expect("one copy");
    let error = execute(&store, again, RetryPolicy::new())
        .await
        .expect_err("the barcode is in use");
    assert_eq!(error.to_string(), "this copy is already in the library");

    // And a duplicate or empty list cannot become a command
    assert!(matches!(
        AcquireCopies::new(vec![copy_stream("9"), copy_stream("9")], "Ulysses"),
        Err(StreamDeclarationsError::DuplicateStream { .. })
    ));
    assert!(matches!(
        AcquireCopies::new(Vec::new(), "Ulysses"),
        Err(StreamDeclarationsError::Empty)
    ));
}
