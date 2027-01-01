// ANCHOR: reserve_copy
//! Set a returned copy aside for the member whose hold is next in line.

use eventcore::{Command, CommandError, CommandLogic, NewEvents, StreamId};

use crate::copy_status::{CopyStatus, HoldQueue};
use crate::events::LibraryEvent;

/// Records nothing unless the copy is on the shelf and somebody is waiting.
#[derive(Command)]
pub struct ReserveCopy {
    #[stream]
    pub copy: StreamId,
}

#[derive(Debug, Default)]
pub struct ReservationState {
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
