// ANCHOR: join_library
//! Enroll a new member.

use eventcore::{Command, CommandError, CommandLogic, NewEvents, StreamId, require};

use crate::errors::LibraryError;
use crate::events::LibraryEvent;

#[derive(Command)]
pub struct JoinLibrary {
    #[stream]
    pub member: StreamId,
    pub name: String,
}

impl CommandLogic for JoinLibrary {
    type Event = LibraryEvent;
    /// Whether this member has already joined.
    type State = bool;

    fn apply(&self, already_joined: Self::State, event: &Self::Event) -> Self::State {
        already_joined || matches!(event, LibraryEvent::MemberJoined { .. })
    }

    fn handle(&self, already_joined: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(!self.name.trim().is_empty(), "a member needs a name");
        require!(!already_joined, LibraryError::AlreadyAMember);

        Ok(vec![LibraryEvent::MemberJoined {
            member: self.member.clone(),
            name: self.name.clone(),
        }]
        .into())
    }
}
// ANCHOR_END: join_library
