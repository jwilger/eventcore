//! Examples for `concepts/command-execution.md`.

use eventcore::sqlite::SqliteEventStore;
use eventcore::{Command, CommandError, CommandLogic, NewEvents, RetryPolicy, StreamId, execute};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::EventStore;

use crate::domain::{CopyStatus, HoldQueue, LibraryEvent};
use crate::support::{
    RacingStore, acquired, copy_stream, given, history, joined, lend, lent, member_stream,
};

// ANCHOR: fold_order_probe
/// Reports the order in which `apply` received the events of two streams. It
/// never writes: `handle` always refuses, carrying the order it saw.
#[derive(Command)]
struct TraceHistory {
    #[stream]
    copy: StreamId,
    #[stream]
    member: StreamId,
}

#[derive(Debug, thiserror::Error)]
#[error("applied in order: {0:?}")]
struct Applied(Vec<&'static str>);

impl CommandLogic for TraceHistory {
    type Event = LibraryEvent;
    type State = Vec<&'static str>;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        state.push(match event {
            LibraryEvent::MemberJoined { .. } => "MemberJoined",
            LibraryEvent::CopyAcquired { .. } => "CopyAcquired",
            LibraryEvent::CopyLent { .. } => "CopyLent",
            LibraryEvent::LoanOpened { .. } => "LoanOpened",
            _ => "other",
        });
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Err(CommandError::business_rule_violated(Applied(state)))
    }
}
// ANCHOR_END: fold_order_probe

// ANCHOR: fold_order
#[tokio::test]
async fn state_is_folded_stream_by_stream_not_in_time_order() {
    // Given facts recorded in this order in time:
    //   1. MemberJoined (member-12)
    //   2. CopyAcquired (copy-7)
    //   3. CopyLent (copy-7) and LoanOpened (member-12), in one atomic append
    let store = InMemoryEventStore::new();
    let (copy, member) = (copy_stream("7"), member_stream("12"));
    given(&store, &member, vec![joined(&member, "Ada")]).await;
    given(&store, &copy, vec![acquired(&copy, "Dune")]).await;
    lend(&store, &copy, &member).await;

    // When a command that declares the copy first and the member second runs
    let error = execute(&store, TraceHistory { copy, member }, RetryPolicy::new())
        .await
        .expect_err("the probe always refuses");

    // Then `apply` saw the whole copy stream, then the whole member stream
    let CommandError::BusinessRuleViolation(source) = error else {
        panic!("expected the probe's report");
    };
    let Applied(order) = source.downcast_ref().expect("the probe's report");
    assert_eq!(
        order,
        &["CopyAcquired", "CopyLent", "MemberJoined", "LoanOpened"]
    );
}
// ANCHOR_END: fold_order

// ANCHOR: reserve_copy
/// Set a copy aside for the member whose hold is next in line. Records
/// nothing unless the copy is on the shelf and somebody is waiting.
#[derive(Command)]
struct ReserveCopy {
    #[stream]
    copy: StreamId,
}

#[derive(Default)]
struct ReservationState {
    copy: CopyStatus,
    holds: HoldQueue,
}

impl CommandLogic for ReserveCopy {
    type Event = LibraryEvent;
    type State = ReservationState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        state.copy = state.copy.apply(event);
        state.holds = state.holds.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        let (CopyStatus::OnShelf, Some(next_in_line)) = (&state.copy, state.holds.next()) else {
            return Ok(NewEvents::default());
        };

        Ok(vec![LibraryEvent::CopyReserved {
            copy: self.copy.clone(),
            member: next_in_line.clone(),
        }]
        .into())
    }
}
// ANCHOR_END: reserve_copy

// ANCHOR: empty_command
/// Runs `ReserveCopy` for a copy that is out, with Grace waiting for it, while
/// the desk takes the copy back between the command's read and its append.
/// Returns the number of attempts `execute` reports and whether the copy was
/// reserved.
async fn reserve_while_the_copy_comes_back<S: EventStore>(store: &S) -> (u32, bool) {
    // Given Dune, out to Ada, with Grace waiting for it
    let (dune, ada, grace) = (copy_stream("7"), member_stream("12"), member_stream("30"));
    let events = vec![
        acquired(&dune, "Dune"),
        lent(&dune, &ada),
        LibraryEvent::HoldPlaced {
            copy: dune.clone(),
            member: grace.clone(),
        },
    ];
    given(store, &dune, events).await;

    // And a return that commits after `ReserveCopy` has read the copy's stream
    let the_return = given(
        store,
        &dune,
        vec![LibraryEvent::CopyReturned { copy: dune.clone() }],
    );
    let racing = RacingStore::new(store, the_return);

    // When the copy is reserved. The first attempt sees the copy out, so it
    // has nothing to do and returns no events.
    let response = execute(
        &racing,
        ReserveCopy { copy: dune.clone() },
        RetryPolicy::new(),
    )
    .await
    .expect("reserving never refuses");

    let reserved = history(store, &dune).await.last()
        == Some(&LibraryEvent::CopyReserved {
            copy: dune.clone(),
            member: grace.clone(),
        });
    (response.attempts(), reserved)
}

#[tokio::test]
async fn the_in_memory_store_checks_versions_even_when_nothing_is_written() {
    let store = InMemoryEventStore::new();

    // The empty append conflicts, the retry sees the copy back on the shelf,
    // and Grace gets her reservation.
    assert_eq!(reserve_while_the_copy_comes_back(&store).await, (2, true));
}

#[tokio::test]
async fn the_sqlite_store_skips_the_check_when_nothing_is_written() {
    let store = SqliteEventStore::in_memory().expect("in-memory SQLite opens");
    store.migrate().await.expect("schema is created");

    // The empty append succeeds unchecked. The copy is on the shelf with
    // Grace waiting, and nothing has reserved it.
    assert_eq!(reserve_while_the_copy_comes_back(&store).await, (1, false));
}
// ANCHOR_END: empty_command
