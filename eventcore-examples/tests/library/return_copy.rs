// ANCHOR: command
//! Take a copy back at the desk. The barcode is all the desk knows.

use eventcore::{Command, CommandError, CommandLogic, NewEvents, StreamId, StreamResolver};

use crate::errors::LibraryError;
use crate::events::LibraryEvent;

#[derive(Command)]
pub struct ReturnCopy {
    #[stream]
    pub copy: StreamId,
}

/// The member who has the copy, learned from the copy's own history.
#[derive(Debug, Default)]
pub struct ReturnState {
    borrower: Option<StreamId>,
}
// ANCHOR_END: command

// ANCHOR: resolver
impl StreamResolver<ReturnState> for ReturnCopy {
    fn discover_related_streams(&self, state: &ReturnState) -> Vec<StreamId> {
        state.borrower.iter().cloned().collect()
    }
}
// ANCHOR_END: resolver

// ANCHOR: logic
impl CommandLogic for ReturnCopy {
    type Event = LibraryEvent;
    type State = ReturnState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            LibraryEvent::CopyLent { member, .. } => state.borrower = Some(member.clone()),
            LibraryEvent::CopyReturned { .. } => state.borrower = None,
            _ => {}
        }
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        let Some(member) = state.borrower else {
            return Err(LibraryError::CopyNotOut.into());
        };

        Ok(vec![
            LibraryEvent::CopyReturned {
                copy: self.copy.clone(),
            },
            LibraryEvent::LoanClosed {
                member,
                copy: self.copy.clone(),
            },
        ]
        .into())
    }

    fn stream_resolver(&self) -> Option<&(dyn StreamResolver<Self::State> + Sync)> {
        Some(self)
    }
}
// ANCHOR_END: logic
