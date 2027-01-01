// ANCHOR: acquire_copy
//! Put a new physical copy on the shelf.

use eventcore::{Command, CommandError, CommandLogic, NewEvents, StreamId, require};

use crate::errors::LibraryError;
use crate::events::LibraryEvent;

#[derive(Command)]
pub struct AcquireCopy {
    #[stream]
    pub copy: StreamId,
    pub title: String,
}

impl CommandLogic for AcquireCopy {
    type Event = LibraryEvent;
    /// Whether this copy is already in the library.
    type State = bool;

    fn apply(&self, already_acquired: Self::State, event: &Self::Event) -> Self::State {
        already_acquired || matches!(event, LibraryEvent::CopyAcquired { .. })
    }

    fn handle(
        &self,
        already_acquired: Self::State,
    ) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(!already_acquired, LibraryError::CopyAlreadyAcquired);

        Ok(vec![LibraryEvent::CopyAcquired {
            copy: self.copy.clone(),
            title: self.title.clone(),
        }]
        .into())
    }
}
// ANCHOR_END: acquire_copy
