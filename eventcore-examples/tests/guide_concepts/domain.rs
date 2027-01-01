//! A small, self-contained slice of the lending library used by the Concepts
//! examples. It follows the names, fields and rules of the tutorial's model in
//! `tests/library/`, which is the full version.

use std::collections::VecDeque;

use chrono::{Days, NaiveDate};
use eventcore::{Command, CommandError, CommandLogic, Event, NewEvents, StreamId, require};
use serde::{Deserialize, Serialize};

// ANCHOR: library_event
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum LibraryEvent {
    // Facts in a member's stream.
    MemberJoined {
        member: StreamId,
        name: String,
    },
    LoanOpened {
        member: StreamId,
        copy: StreamId,
        due: NaiveDate,
    },
    LoanClosed {
        member: StreamId,
        copy: StreamId,
    },

    // Facts in a copy's stream.
    CopyAcquired {
        copy: StreamId,
        title: String,
    },
    CopyLent {
        copy: StreamId,
        member: StreamId,
        due: NaiveDate,
    },
    CopyReturned {
        copy: StreamId,
    },
    HoldPlaced {
        copy: StreamId,
        member: StreamId,
    },
    CopyReserved {
        copy: StreamId,
        member: StreamId,
    },
}

impl Event for LibraryEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::MemberJoined { member, .. }
            | Self::LoanOpened { member, .. }
            | Self::LoanClosed { member, .. } => member,
            Self::CopyAcquired { copy, .. }
            | Self::CopyLent { copy, .. }
            | Self::CopyReturned { copy }
            | Self::HoldPlaced { copy, .. }
            | Self::CopyReserved { copy, .. } => copy,
        }
    }

    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}
// ANCHOR_END: library_event

/// A member may have at most this many loans open at once.
pub(crate) const LOAN_LIMIT: usize = 3;

/// A loan is due this long after the day the copy goes out.
const LOAN_PERIOD: Days = Days::new(21);

// ANCHOR: library_error
/// A business rule that a command refused to break.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum LibraryError {
    #[error("already a member")]
    AlreadyAMember,
    #[error("this copy is already in the library")]
    CopyAlreadyAcquired,
    #[error("not a member")]
    NotAMember,
    #[error("the copy is not on the shelf")]
    CopyNotOnShelf,
    #[error("the copy is reserved for another member")]
    CopyReservedForAnotherMember,
    #[error("the member already has three open loans")]
    LoanLimitReached,
    #[error("the library does not own this copy")]
    UnknownCopy,
    #[error("the copy is on the shelf and can be borrowed now")]
    CopyOnShelf,
    #[error("the member is already waiting for this copy")]
    AlreadyWaiting,
}

impl From<LibraryError> for CommandError {
    fn from(error: LibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}
// ANCHOR_END: library_error

/// Enroll a new member.
#[derive(Command)]
pub(crate) struct JoinLibrary {
    #[stream]
    pub(crate) member: StreamId,
    pub(crate) name: String,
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

// ANCHOR: lend_copy
// ANCHOR: lend_copy_struct
/// Lend a copy to a member.
#[derive(Command)]
pub(crate) struct LendCopy {
    #[stream]
    pub(crate) copy: StreamId,
    #[stream]
    pub(crate) member: StreamId,
    pub(crate) today: NaiveDate,
}
// ANCHOR_END: lend_copy_struct

/// What lending needs to know, drawn from the copy's history and the member's.
#[derive(Default)]
pub(crate) struct LendingState {
    copy: CopyStatus,
    holds: HoldQueue,
    is_member: bool,
    open_loans: usize,
}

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
// ANCHOR_END: lend_copy

// ANCHOR: copy_folds
/// Where a copy is.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum CopyStatus {
    /// No `CopyAcquired` has been seen: the library does not own this copy.
    #[default]
    Unknown,
    OnShelf,
    Out {
        member: StreamId,
    },
    Reserved {
        member: StreamId,
    },
}

impl CopyStatus {
    pub(crate) fn apply(self, event: &LibraryEvent) -> Self {
        match event {
            LibraryEvent::CopyAcquired { .. } | LibraryEvent::CopyReturned { .. } => Self::OnShelf,
            LibraryEvent::CopyLent { member, .. } => Self::Out {
                member: member.clone(),
            },
            LibraryEvent::CopyReserved { member, .. } => Self::Reserved {
                member: member.clone(),
            },
            LibraryEvent::HoldPlaced { .. }
            | LibraryEvent::MemberJoined { .. }
            | LibraryEvent::LoanOpened { .. }
            | LibraryEvent::LoanClosed { .. } => self,
        }
    }
}

/// The members waiting for a copy, in the order their holds were placed.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HoldQueue {
    waiting: VecDeque<StreamId>,
}

impl HoldQueue {
    pub(crate) fn apply(mut self, event: &LibraryEvent) -> Self {
        match event {
            LibraryEvent::HoldPlaced { member, .. } => self.waiting.push_back(member.clone()),
            // A hold has been served once the copy is set aside for its
            // member, or lent to them.
            LibraryEvent::CopyReserved { member, .. } | LibraryEvent::CopyLent { member, .. } => {
                self.waiting.retain(|waiting| waiting != member);
            }
            LibraryEvent::CopyAcquired { .. }
            | LibraryEvent::CopyReturned { .. }
            | LibraryEvent::MemberJoined { .. }
            | LibraryEvent::LoanOpened { .. }
            | LibraryEvent::LoanClosed { .. } => {}
        }
        self
    }

    /// The member whose hold is next in line.
    pub(crate) fn next(&self) -> Option<&StreamId> {
        self.waiting.front()
    }

    pub(crate) fn contains(&self, member: &StreamId) -> bool {
        self.waiting.contains(member)
    }
}
// ANCHOR_END: copy_folds

/// Put a member in line for a copy they cannot borrow right now. The decision
/// reads the member's stream (only a member may place a hold) and records its
/// one fact, `HoldPlaced`, in the copy's stream.
#[derive(Command)]
pub(crate) struct PlaceHold {
    #[stream]
    pub(crate) copy: StreamId,
    #[stream]
    pub(crate) member: StreamId,
}

#[derive(Default)]
pub(crate) struct HoldState {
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
