// ANCHOR: todo_list
//! The automation that reserves a returned copy for the next member waiting.

use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::time::Duration;

use eventcore::{
    CommandError, ProjectionConfig, ProjectionError, Projector, RetryPolicy, StreamId,
    StreamPosition, execute, run_projection,
};
use eventcore_types::{CheckpointStore, EventReader, EventStore, ProjectorCoordinator};

use crate::events::LibraryEvent;
use crate::projections::{ReadModelPoisoned, Shared};
use crate::reserve_copy::ReserveCopy;

#[derive(Debug, Default)]
struct Waiting {
    on_shelf: bool,
    members: HashSet<StreamId>,
}

/// The to-do list: copies that are back on the shelf while a hold is waiting.
#[derive(Debug, Default)]
pub struct CopiesAwaitingReservation {
    copies: HashMap<StreamId, Waiting>,
}

impl CopiesAwaitingReservation {
    /// The copies that need a reservation now.
    pub fn copies(&self) -> Vec<StreamId> {
        self.copies
            .iter()
            .filter(|(_, waiting)| waiting.on_shelf && !waiting.members.is_empty())
            .map(|(copy, _)| copy.clone())
            .collect()
    }

    pub fn record(&mut self, event: LibraryEvent) {
        match event {
            LibraryEvent::HoldPlaced { copy, member } => {
                let _ = self.copies.entry(copy).or_default().members.insert(member);
            }
            LibraryEvent::CopyReturned { copy } => {
                self.copies.entry(copy).or_default().on_shelf = true;
            }
            // Either event takes the copy off the shelf and serves the
            // member's hold, if they had one.
            LibraryEvent::CopyLent { copy, member, .. }
            | LibraryEvent::CopyReserved { copy, member } => {
                let waiting = self.copies.entry(copy).or_default();
                waiting.on_shelf = false;
                let _ = waiting.members.remove(&member);
            }
            LibraryEvent::CopyAcquired { .. }
            | LibraryEvent::MemberJoined { .. }
            | LibraryEvent::LoanOpened { .. }
            | LibraryEvent::LoanClosed { .. } => {}
        }
    }
}
// ANCHOR_END: todo_list

// ANCHOR: todo_projector
pub struct CopiesAwaitingReservationProjector {
    todo: Shared<CopiesAwaitingReservation>,
}

impl CopiesAwaitingReservationProjector {
    pub fn new(todo: Shared<CopiesAwaitingReservation>) -> Self {
        Self { todo }
    }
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
// ANCHOR_END: todo_projector

// ANCHOR: reserve_copies
/// Issue `ReserveCopy` for each copy. Returns how many commands were issued.
pub async fn reserve_copies<S: EventStore>(
    store: &S,
    copies: &[StreamId],
) -> Result<usize, CommandError> {
    for copy in copies {
        let _ = execute(
            store,
            ReserveCopy { copy: copy.clone() },
            RetryPolicy::new(),
        )
        .await?;
    }
    Ok(copies.len())
}
// ANCHOR_END: reserve_copies

// ANCHOR: pass
#[derive(Debug, thiserror::Error)]
pub enum AutomationError {
    #[error("could not bring the to-do list up to date")]
    Projection(#[from] ProjectionError),
    #[error(transparent)]
    ReadModel(#[from] ReadModelPoisoned),
    #[error("could not reserve a copy")]
    Command(#[from] CommandError),
}

/// One pass of the automation: bring the to-do list up to date, then issue
/// `ReserveCopy` for every copy on it. Returns how many commands it issued.
pub async fn reserve_returned_copies<S>(
    store: &S,
    todo: &Shared<CopiesAwaitingReservation>,
) -> Result<usize, AutomationError>
where
    S: EventStore + EventReader + CheckpointStore + ProjectorCoordinator,
    <S as EventReader>::Error: Display,
{
    let projector = CopiesAwaitingReservationProjector::new(todo.clone());
    run_projection(projector, store, ProjectionConfig::default()).await?;

    let copies = todo.lock().map_err(|_| ReadModelPoisoned)?.copies();

    Ok(reserve_copies(store, &copies).await?)
}
// ANCHOR_END: pass

// ANCHOR: run_reservations
/// Run the automation until a pass fails, pausing between passes.
pub async fn run_reservations<S>(
    store: &S,
    todo: &Shared<CopiesAwaitingReservation>,
    pause: Duration,
) -> AutomationError
where
    S: EventStore + EventReader + CheckpointStore + ProjectorCoordinator,
    <S as EventReader>::Error: Display,
{
    loop {
        if let Err(error) = reserve_returned_copies(store, todo).await {
            return error;
        }
        tokio::time::sleep(pause).await;
    }
}
// ANCHOR_END: run_reservations
