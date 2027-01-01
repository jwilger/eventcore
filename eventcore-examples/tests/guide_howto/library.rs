//! The lending library the how-to examples share. It follows the tutorial's
//! model (`tests/library`) with one addition: `CopyLent` and `LendCopy` carry
//! the key of the request that asked for the loan, which
//! `how-to/web-handlers.md` uses to make a repeated request harmless.

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, RwLock};

use chrono::{Days, NaiveDate};
use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, Projector, StreamId, StreamPosition,
    StreamResolver, require,
};
use serde::{Deserialize, Serialize};

/// A member may have at most this many loans open at once.
pub(crate) const LOAN_LIMIT: usize = 3;

/// A loan is due this long after the day the copy goes out.
pub(crate) const LOAN_PERIOD: Days = Days::new(21);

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
        /// The key of the request that asked for this loan.
        request: String,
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
            LibraryEvent::MemberJoined { member, .. }
            | LibraryEvent::LoanOpened { member, .. }
            | LibraryEvent::LoanClosed { member, .. } => member,
            LibraryEvent::CopyAcquired { copy, .. }
            | LibraryEvent::CopyLent { copy, .. }
            | LibraryEvent::CopyReturned { copy }
            | LibraryEvent::HoldPlaced { copy, .. }
            | LibraryEvent::CopyReserved { copy, .. } => copy,
        }
    }

    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}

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
    #[error("the copy is not out")]
    CopyNotOut,
}

impl From<LibraryError> for CommandError {
    fn from(error: LibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}
// ANCHOR_END: library_error

/// Put a new physical copy on the shelf.
#[derive(Command)]
pub(crate) struct AcquireCopy {
    #[stream]
    pub(crate) copy: StreamId,
    pub(crate) title: String,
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

/// Where a copy is, as far as a decision about it needs to know.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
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

/// A copy's status and the members waiting for it, oldest hold first.
#[derive(Debug, Default)]
pub(crate) struct CopyState {
    status: CopyStatus,
    waiting: VecDeque<StreamId>,
}

impl CopyState {
    fn apply(&mut self, event: &LibraryEvent) {
        match event {
            LibraryEvent::CopyAcquired { .. } | LibraryEvent::CopyReturned { .. } => {
                self.status = CopyStatus::OnShelf;
            }
            LibraryEvent::CopyLent { member, .. } => {
                self.waiting.retain(|waiting| waiting != member);
                self.status = CopyStatus::Out {
                    member: member.clone(),
                };
            }
            LibraryEvent::HoldPlaced { member, .. } => self.waiting.push_back(member.clone()),
            LibraryEvent::CopyReserved { member, .. } => {
                self.waiting.retain(|waiting| waiting != member);
                self.status = CopyStatus::Reserved {
                    member: member.clone(),
                };
            }
            LibraryEvent::MemberJoined { .. }
            | LibraryEvent::LoanOpened { .. }
            | LibraryEvent::LoanClosed { .. } => {}
        }
    }
}

/// Lend a copy to a member: one decision over two streams.
#[derive(Command)]
pub(crate) struct LendCopy {
    #[stream]
    pub(crate) copy: StreamId,
    #[stream]
    pub(crate) member: StreamId,
    pub(crate) today: NaiveDate,
    /// Identifies the request that asked for this loan, so a repeated request
    /// can be recognized.
    pub(crate) request: String,
}

#[derive(Debug, Default)]
pub(crate) struct LendingState {
    copy: CopyState,
    is_member: bool,
    open_loans: usize,
    /// The request key recorded with the copy's latest loan.
    lent_by_request: Option<String>,
}

// ANCHOR: lend_copy_logic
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
            LibraryEvent::CopyLent { request, .. } => {
                state.lent_by_request = Some(request.clone());
            }
            _ => {}
        }
        state.copy.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        // The same request already lent this copy: the work is done, so
        // succeed without recording anything.
        if state.lent_by_request.as_deref() == Some(self.request.as_str()) {
            return Ok(NewEvents::default());
        }

        require!(state.is_member, LibraryError::NotAMember);
        let set_aside_for = match &state.copy.status {
            CopyStatus::OnShelf => state.copy.waiting.front(),
            CopyStatus::Reserved { member } => Some(member),
            CopyStatus::Unknown | CopyStatus::Out { .. } => {
                return Err(LibraryError::CopyNotOnShelf.into());
            }
        };
        require!(
            set_aside_for.is_none_or(|member| member == &self.member),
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
                request: self.request.clone(),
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
// ANCHOR_END: lend_copy_logic

/// Put a member in line for a copy that is not on the shelf.
#[derive(Command)]
pub(crate) struct PlaceHold {
    #[stream]
    pub(crate) copy: StreamId,
    #[stream]
    pub(crate) member: StreamId,
}

#[derive(Debug, Default)]
pub(crate) struct HoldState {
    copy: CopyState,
    is_member: bool,
}

impl CommandLogic for PlaceHold {
    type Event = LibraryEvent;
    type State = HoldState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        if matches!(event, LibraryEvent::MemberJoined { .. }) {
            state.is_member = true;
        }
        state.copy.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(state.is_member, LibraryError::NotAMember);
        require!(
            state.copy.status != CopyStatus::Unknown,
            LibraryError::UnknownCopy
        );
        require!(
            state.copy.status != CopyStatus::OnShelf,
            LibraryError::CopyOnShelf
        );
        require!(
            !state.copy.waiting.contains(&self.member),
            LibraryError::AlreadyWaiting
        );

        Ok(vec![LibraryEvent::HoldPlaced {
            copy: self.copy.clone(),
            member: self.member.clone(),
        }]
        .into())
    }
}

/// Take a copy back at the desk. The barcode is all the desk knows.
#[derive(Command)]
pub(crate) struct ReturnCopy {
    #[stream]
    pub(crate) copy: StreamId,
}

/// The member who has the copy, learned from the copy's own history.
#[derive(Debug, Default)]
pub(crate) struct ReturnState {
    borrower: Option<StreamId>,
}

impl StreamResolver<ReturnState> for ReturnCopy {
    fn discover_related_streams(&self, state: &ReturnState) -> Vec<StreamId> {
        state.borrower.iter().cloned().collect()
    }
}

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

// ANCHOR: reserve_copy
/// Set a copy aside for the member whose hold is next in line. Records
/// nothing unless the copy is on the shelf and somebody is waiting.
#[derive(Command)]
pub(crate) struct ReserveCopy {
    #[stream]
    pub(crate) copy: StreamId,
}

impl CommandLogic for ReserveCopy {
    type Event = LibraryEvent;
    type State = CopyState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        state.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        let (CopyStatus::OnShelf, Some(next_in_line)) = (&state.status, state.waiting.front())
        else {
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

/// Where a copy is, as the catalog shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Availability {
    OnShelf,
    Out { due: NaiveDate },
    Reserved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogEntry {
    pub(crate) title: String,
    pub(crate) availability: Availability,
}

// ANCHOR: catalog
/// The catalog read model. The projector writes through one handle and
/// request handlers read through clones of it.
pub(crate) type Catalog = Arc<RwLock<HashMap<StreamId, CatalogEntry>>>;

pub(crate) struct CatalogProjector {
    name: &'static str,
    catalog: Catalog,
}

impl CatalogProjector {
    pub(crate) fn new(name: &'static str, catalog: Catalog) -> Self {
        Self { name, catalog }
    }
}

impl Projector for CatalogProjector {
    type Event = LibraryEvent;
    type Error = Infallible;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        let mut catalog = self.catalog.write().expect("catalog lock");
        let (copy, availability) = match event {
            LibraryEvent::CopyAcquired { copy, title } => {
                let _ = catalog.insert(
                    copy,
                    CatalogEntry {
                        title,
                        availability: Availability::OnShelf,
                    },
                );
                return Ok(());
            }
            LibraryEvent::CopyLent { copy, due, .. } => (copy, Availability::Out { due }),
            LibraryEvent::CopyReturned { copy } => (copy, Availability::OnShelf),
            LibraryEvent::CopyReserved { copy, .. } => (copy, Availability::Reserved),
            _ => return Ok(()),
        };
        if let Some(entry) = catalog.get_mut(&copy) {
            entry.availability = availability;
        }
        Ok(())
    }

    fn name(&self) -> &str {
        self.name
    }
}
// ANCHOR_END: catalog
