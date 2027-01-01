//! The slice of the lending library that the storage-backend guides run
//! against every backend: three commands and the catalog read model. Names
//! and rules follow the tutorial's model; `LoanDisputed` is the one addition.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use chrono::{Days, NaiveDate};
use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, Projector, StreamId, StreamPosition,
    require,
};
use serde::{Deserialize, Serialize};

/// A member may have at most this many loans open at once.
pub(crate) const LOAN_LIMIT: usize = 3;

/// A loan is due this long after the day the copy goes out.
pub(crate) const LOAN_PERIOD: Days = Days::new(21);

/// The stream that holds one member's history.
pub(crate) fn member_stream(member_number: &str) -> StreamId {
    StreamId::try_new(format!("member-{member_number}")).expect("a valid member number")
}

/// The stream that holds one physical copy's history, named by its barcode.
pub(crate) fn copy_stream(barcode: &str) -> StreamId {
    StreamId::try_new(format!("copy-{barcode}")).expect("a valid barcode")
}

/// The day the guides' loans go out.
pub(crate) fn lending_day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, 2).expect("a valid date")
}

/// The day a copy lent on `lending_day` is due.
pub(crate) fn due_day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, 23).expect("a valid date")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum LibraryEvent {
    MemberJoined {
        member: StreamId,
        name: String,
    },
    LoanOpened {
        member: StreamId,
        copy: StreamId,
        due: NaiveDate,
    },
    CopyAcquired {
        copy: StreamId,
        title: String,
    },
    CopyLent {
        copy: StreamId,
        member: StreamId,
        due: NaiveDate,
    },
    /// Recorded only when two clones of a file store lent the same copy while
    /// apart. Not part of the tutorial's model; see the file-store guide.
    LoanDisputed {
        copy: StreamId,
        claimants: Vec<StreamId>,
    },
}

impl Event for LibraryEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::MemberJoined { member, .. } | Self::LoanOpened { member, .. } => member,
            Self::CopyAcquired { copy, .. }
            | Self::CopyLent { copy, .. }
            | Self::LoanDisputed { copy, .. } => copy,
        }
    }

    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}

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
    #[error("the member already has three open loans")]
    LoanLimitReached,
    /// This guide's addition, for `DisputeLoan`.
    #[error("the copy was not lent twice")]
    NoDoubleLoan,
}

impl From<LibraryError> for CommandError {
    fn from(error: LibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}

/// The rule a command refused to break, if that is why it did not succeed.
pub(crate) fn refusal(error: &CommandError) -> Option<&LibraryError> {
    match error {
        CommandError::BusinessRuleViolation(source) => source.downcast_ref::<LibraryError>(),
        _ => None,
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
    type State = bool;

    fn apply(&self, already_joined: Self::State, event: &Self::Event) -> Self::State {
        already_joined || matches!(event, LibraryEvent::MemberJoined { .. })
    }

    fn handle(&self, already_joined: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(!already_joined, LibraryError::AlreadyAMember);
        Ok(vec![LibraryEvent::MemberJoined {
            member: self.member.clone(),
            name: self.name.clone(),
        }]
        .into())
    }
}

/// Put a new physical copy on the shelf.
#[derive(Command)]
pub(crate) struct AcquireCopy {
    #[stream]
    pub(crate) copy: StreamId,
    pub(crate) title: String,
}

impl CommandLogic for AcquireCopy {
    type Event = LibraryEvent;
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

/// Where a copy is. `Disputed` is this guide's addition: two clones of a file
/// store lent the copy while apart, and nobody has settled who has it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) enum CopyStatus {
    /// No `CopyAcquired` has been seen: the library does not own this copy.
    #[default]
    Unknown,
    OnShelf,
    Out {
        member: StreamId,
    },
    Disputed,
}

impl CopyStatus {
    fn apply(self, event: &LibraryEvent) -> Self {
        match event {
            LibraryEvent::CopyAcquired { .. } => Self::OnShelf,
            LibraryEvent::CopyLent { member, .. } => Self::Out {
                member: member.clone(),
            },
            LibraryEvent::LoanDisputed { .. } => Self::Disputed,
            LibraryEvent::MemberJoined { .. } | LibraryEvent::LoanOpened { .. } => self,
        }
    }
}

/// Lend a copy to a member. Lending reads the copy and the member, and
/// records a fact in each stream.
#[derive(Command)]
pub(crate) struct LendCopy {
    #[stream]
    pub(crate) copy: StreamId,
    #[stream]
    pub(crate) member: StreamId,
    pub(crate) today: NaiveDate,
}

#[derive(Debug, Default)]
pub(crate) struct LendingState {
    copy: CopyStatus,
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
            _ => {}
        }
        state.copy = state.copy.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(state.is_member, LibraryError::NotAMember);
        require!(
            state.copy == CopyStatus::OnShelf,
            LibraryError::CopyNotOnShelf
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

// ANCHOR: dispute_loan
/// Record that the copy's history holds more than one loan nobody has
/// settled, which only a merge of two clones can produce.
#[derive(Command)]
pub(crate) struct DisputeLoan {
    #[stream]
    pub(crate) copy: StreamId,
}

impl CommandLogic for DisputeLoan {
    type Event = LibraryEvent;
    /// The members the copy went out to since it was last on the shelf or
    /// disputed.
    type State = Vec<StreamId>;

    fn apply(&self, mut claimants: Self::State, event: &Self::Event) -> Self::State {
        match event {
            LibraryEvent::CopyLent { member, .. } => claimants.push(member.clone()),
            LibraryEvent::CopyAcquired { .. } | LibraryEvent::LoanDisputed { .. } => {
                claimants.clear();
            }
            _ => {}
        }
        claimants
    }

    fn handle(&self, claimants: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(claimants.len() > 1, LibraryError::NoDoubleLoan);
        Ok(vec![LibraryEvent::LoanDisputed {
            copy: self.copy.clone(),
            claimants,
        }]
        .into())
    }
}
// ANCHOR_END: dispute_loan

/// Where the catalog says a copy is. `Disputed` is this guide's addition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Availability {
    OnShelf,
    Out { due: NaiveDate },
    Disputed,
}

/// The catalog read model: each copy's title and availability, keyed by the
/// copy's stream id.
pub(crate) type Catalog = Arc<Mutex<HashMap<StreamId, (String, Availability)>>>;

/// Builds the catalog and counts the events it has applied, so a test can
/// tell a resumed run from a replay.
pub(crate) struct CatalogProjector {
    catalog: Catalog,
    applied: Arc<Mutex<usize>>,
}

impl CatalogProjector {
    pub(crate) fn new(catalog: &Catalog, applied: &Arc<Mutex<usize>>) -> Self {
        Self {
            catalog: Arc::clone(catalog),
            applied: Arc::clone(applied),
        }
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
        _context: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        let mut catalog = self.catalog.lock().expect("catalog lock");
        match event {
            LibraryEvent::CopyAcquired { copy, title } => {
                let _ = catalog.insert(copy, (title, Availability::OnShelf));
            }
            LibraryEvent::CopyLent { copy, due, .. } => {
                if let Some((_, availability)) = catalog.get_mut(&copy) {
                    *availability = Availability::Out { due };
                }
            }
            LibraryEvent::LoanDisputed { copy, .. } => {
                if let Some((_, availability)) = catalog.get_mut(&copy) {
                    *availability = Availability::Disputed;
                }
            }
            LibraryEvent::MemberJoined { .. } | LibraryEvent::LoanOpened { .. } => {}
        }
        *self.applied.lock().expect("counter lock") += 1;
        Ok(())
    }

    fn name(&self) -> &str {
        "catalog"
    }
}

/// What the catalog records for a copy, if it knows the copy.
pub(crate) fn availability(catalog: &Catalog, copy: &StreamId) -> Option<Availability> {
    catalog
        .lock()
        .expect("catalog lock")
        .get(copy)
        .map(|(_, availability)| availability.clone())
}
