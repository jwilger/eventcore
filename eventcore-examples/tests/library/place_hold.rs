// ANCHOR: place_hold
//! Put a member in line for a copy they cannot borrow right now.

use eventcore::{Command, CommandError, CommandLogic, NewEvents, StreamId, require};

use crate::copy_status::{CopyStatus, HoldQueue};
use crate::errors::LibraryError;
use crate::events::LibraryEvent;

#[derive(Command)]
pub struct PlaceHold {
    #[stream]
    pub copy: StreamId,
    #[stream]
    pub member: StreamId,
}

#[derive(Debug, Default)]
pub struct HoldState {
    copy: CopyStatus,
    holds: HoldQueue,
    is_member: bool,
}

impl CommandLogic for PlaceHold {
    type Event = LibraryEvent;
    type State = HoldState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        if let LibraryEvent::MemberJoined { .. } = event {
            state.is_member = true;
        }
        state.copy = state.copy.apply(event);
        state.holds = state.holds.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(state.is_member, LibraryError::NotAMember);
        require!(state.copy != CopyStatus::Unknown, LibraryError::UnknownCopy);
        require!(
            !state.holds.contains(&self.member),
            LibraryError::AlreadyWaiting
        );
        let free_to_borrow = state.copy == CopyStatus::OnShelf && state.holds.next().is_none();
        require!(!free_to_borrow, LibraryError::CopyOnShelf);

        Ok(vec![LibraryEvent::HoldPlaced {
            copy: self.copy.clone(),
            member: self.member.clone(),
        }]
        .into())
    }
}
// ANCHOR_END: place_hold
