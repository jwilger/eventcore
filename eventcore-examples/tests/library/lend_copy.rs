// ANCHOR: command
//! Lend a copy to a member.

use chrono::{Days, NaiveDate};
use eventcore::{Command, CommandError, CommandLogic, NewEvents, StreamId, require};

use crate::copy_status::{CopyStatus, HoldQueue};
use crate::errors::LibraryError;
use crate::events::LibraryEvent;

/// A member may have at most this many loans open at once.
pub const LOAN_LIMIT: usize = 3;

/// A loan is due this long after the day the copy goes out.
pub const LOAN_PERIOD: Days = Days::new(21);

#[derive(Command)]
pub struct LendCopy {
    #[stream]
    pub copy: StreamId,
    #[stream]
    pub member: StreamId,
    pub today: NaiveDate,
}
// ANCHOR_END: command

// ANCHOR: state
/// What lending needs to know, drawn from the copy's history and the member's.
#[derive(Debug, Default)]
pub struct LendingState {
    copy: CopyStatus,
    holds: HoldQueue,
    is_member: bool,
    open_loans: usize,
}
// ANCHOR_END: state

// ANCHOR: logic
impl CommandLogic for LendCopy {
    type Event = LibraryEvent;
    type State = LendingState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            LibraryEvent::MemberJoined { .. } => state.is_member = true,
            LibraryEvent::LoanOpened { .. } => state.open_loans += 1,
            LibraryEvent::LoanClosed { .. } => {
                state.open_loans = state.open_loans.saturating_sub(1);
            }
            _ => {}
        }
        state.copy = state.copy.apply(event);
        state.holds = state.holds.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(state.is_member, LibraryError::NotAMember);

        // A copy on the shelf is spoken for by the member whose hold is next,
        // whether or not the reservation has been recorded yet.
        let spoken_for = match &state.copy {
            CopyStatus::OnShelf => state.holds.next(),
            CopyStatus::Reserved { member } => Some(member),
            CopyStatus::Unknown | CopyStatus::Out { .. } => {
                return Err(LibraryError::CopyNotOnShelf.into());
            }
        };
        require!(
            spoken_for.is_none_or(|member| member == &self.member),
            LibraryError::CopyReservedForAnotherMember
        );

        require!(
            state.open_loans < LOAN_LIMIT,
            LibraryError::LoanLimitReached
        );

        let Some(due) = self.today.checked_add_days(LOAN_PERIOD) else {
            return Err("the due date is beyond the calendar".into());
        };

        Ok(vec![
            LibraryEvent::CopyLent {
                copy: self.copy.clone(),
                member: self.member.clone(),
                due,
            },
            LibraryEvent::LoanOpened {
                member: self.member.clone(),
                copy: self.copy.clone(),
                due,
            },
        ]
        .into())
    }
}
// ANCHOR_END: logic
