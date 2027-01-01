//! The automation: when a copy with a waiting hold is returned, reserve it for
//! the member who is next in line.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use eventcore::{
    Command, CommandError, CommandLogic, NewEvents, ProjectionConfig, ProjectionError, Projector,
    RetryPolicy, StreamId, StreamPosition, execute, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::EventCollector;

use crate::catalog::{ReadModelPoisoned, Shared};
use crate::library::{
    CopyStatus, HoldQueue, LibraryEvent, acquired, copy_stream, date, member_stream,
};
use crate::support::given;

// ANCHOR: todo_list
#[derive(Debug, Default)]
struct Waiting {
    returned: bool,
    members: HashSet<StreamId>,
}

/// The to-do list: copies that have been returned while a hold is waiting.
#[derive(Debug, Default)]
pub(crate) struct CopiesAwaitingReservation {
    copies: HashMap<StreamId, Waiting>,
}

impl CopiesAwaitingReservation {
    /// The copies that need a reservation now.
    pub(crate) fn copies(&self) -> Vec<StreamId> {
        self.copies
            .iter()
            .filter(|(_, waiting)| waiting.returned && !waiting.members.is_empty())
            .map(|(copy, _)| copy.clone())
            .collect()
    }

    fn record(&mut self, event: LibraryEvent) {
        match event {
            LibraryEvent::HoldPlaced { copy, member } => {
                let _ = self.copies.entry(copy).or_default().members.insert(member);
            }
            LibraryEvent::CopyReturned { copy } => {
                self.copies.entry(copy).or_default().returned = true;
            }
            // A hold has been served once the copy is set aside for its
            // member, or lent to them.
            LibraryEvent::CopyLent { copy, member, .. }
            | LibraryEvent::CopyReserved { copy, member } => {
                let waiting = self.copies.entry(copy).or_default();
                waiting.returned = false;
                let _ = waiting.members.remove(&member);
            }
            LibraryEvent::CopyAcquired { .. }
            | LibraryEvent::MemberJoined { .. }
            | LibraryEvent::LoanOpened { .. }
            | LibraryEvent::LoanClosed { .. } => {}
        }
    }
}

pub(crate) struct CopiesAwaitingReservationProjector {
    todo: Shared<CopiesAwaitingReservation>,
}

impl Projector for CopiesAwaitingReservationProjector {
    type Event = LibraryEvent;
    type Error = ReadModelPoisoned;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.todo
            .lock()
            .map_err(|_| ReadModelPoisoned)?
            .record(event);
        Ok(())
    }

    fn name(&self) -> &str {
        "copies-awaiting-reservation"
    }
}
// ANCHOR_END: todo_list

// ANCHOR: command
/// Set a copy aside for the member whose hold is next in line. The only input
/// is the copy: who is next is read from the copy's own stream, inside the
/// consistency boundary, and not taken from the to-do list.
#[derive(Command)]
pub(crate) struct ReserveCopy {
    #[stream]
    pub(crate) copy: StreamId,
}

#[derive(Debug, Default)]
pub(crate) struct ReservationState {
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

    /// Records nothing, and succeeds, unless the copy is on the shelf and
    /// somebody is waiting for it.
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
// ANCHOR_END: command

// ANCHOR: automation
#[derive(Debug, thiserror::Error)]
pub(crate) enum AutomationError {
    #[error("could not bring the to-do list up to date")]
    Projection(#[from] ProjectionError),
    #[error(transparent)]
    ReadModel(#[from] ReadModelPoisoned),
    #[error("could not reserve a copy")]
    Command(#[from] CommandError),
}

/// One pass of the automation: bring the to-do list up to date, then issue
/// `ReserveCopy` for every copy on it.
pub(crate) async fn reserve_returned_copies(
    store: &InMemoryEventStore,
    todo: &Shared<CopiesAwaitingReservation>,
) -> Result<(), AutomationError> {
    let projector = CopiesAwaitingReservationProjector { todo: todo.clone() };
    run_projection(projector, store, ProjectionConfig::default()).await?;

    let copies = todo.lock().map_err(|_| ReadModelPoisoned)?.copies();
    for copy in copies {
        let _ = execute(store, ReserveCopy { copy }, RetryPolicy::new()).await?;
    }
    Ok(())
}
// ANCHOR_END: automation

/// Copy 7 went out to Ada, Grace and then Edsger asked for it, and it came
/// back.
fn returned_with_two_holds() -> Vec<LibraryEvent> {
    vec![
        acquired("7", "Dune"),
        LibraryEvent::CopyLent {
            copy: copy_stream("7"),
            member: member_stream("12"),
            due: date(2026, 3, 23),
        },
        LibraryEvent::HoldPlaced {
            copy: copy_stream("7"),
            member: member_stream("30"),
        },
        LibraryEvent::HoldPlaced {
            copy: copy_stream("7"),
            member: member_stream("45"),
        },
        LibraryEvent::CopyReturned {
            copy: copy_stream("7"),
        },
    ]
}

async fn every_event(store: &InMemoryEventStore) -> Vec<LibraryEvent> {
    let recorded: Arc<Mutex<Vec<LibraryEvent>>> = Arc::default();
    let collected = run_projection(
        EventCollector::new(recorded.clone()),
        store,
        ProjectionConfig::default(),
    )
    .await;
    assert!(collected.is_ok());
    let recorded = recorded.lock().expect("no thread panicked");
    recorded.clone()
}

// ANCHOR: automation_test
#[tokio::test]
async fn a_returned_copy_is_reserved_once_for_the_member_who_is_next_in_line() {
    // Given: copy 7 is out, two members are waiting for it, and it comes back
    let store = InMemoryEventStore::new();
    let history = returned_with_two_holds();
    given(&store, history.clone()).await;

    // When: the automation runs a pass, and then another
    let todo = Shared::<CopiesAwaitingReservation>::default();
    let first_pass = reserve_returned_copies(&store, &todo).await;
    let second_pass = reserve_returned_copies(&store, &todo).await;
    assert!(first_pass.is_ok());
    assert!(second_pass.is_ok());

    // Then: the copy is reserved once, for the member who asked first
    let reserved = LibraryEvent::CopyReserved {
        copy: copy_stream("7"),
        member: member_stream("30"),
    };
    assert_eq!(
        every_event(&store).await,
        [history, vec![reserved]].concat()
    );
}
// ANCHOR_END: automation_test

#[tokio::test]
async fn reserving_again_records_nothing_and_is_not_refused() {
    // Given: a returned copy with two members waiting
    let store = InMemoryEventStore::new();
    given(&store, returned_with_two_holds()).await;

    // When: the command is issued twice, as a stale to-do list would do
    let reserve = || ReserveCopy {
        copy: copy_stream("7"),
    };
    let first = execute(&store, reserve(), RetryPolicy::new()).await;
    let second = execute(&store, reserve(), RetryPolicy::new()).await;

    // Then: both succeed, and only the first recorded a reservation
    assert!(first.is_ok());
    assert!(second.is_ok());
    assert_eq!(every_event(&store).await.len(), 6);
}

#[tokio::test]
async fn a_copy_nobody_is_waiting_for_is_left_on_the_shelf() {
    // Given: a copy on the shelf with no holds
    let store = InMemoryEventStore::new();
    given(&store, vec![acquired("8", "Emma")]).await;

    // When: the command is issued for it
    let reserved = execute(
        &store,
        ReserveCopy {
            copy: copy_stream("8"),
        },
        RetryPolicy::new(),
    )
    .await;

    // Then: it succeeds and records nothing
    assert!(reserved.is_ok());
    assert_eq!(every_event(&store).await, vec![acquired("8", "Emma")]);
}
