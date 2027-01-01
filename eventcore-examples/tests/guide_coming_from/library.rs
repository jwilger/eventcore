//! What every slice of the lending library shares: the events, the refusals,
//! the limits, the stream ids, and the fold of where a copy is.

use std::collections::VecDeque;

use chrono::{Days, NaiveDate};
use eventcore::{CommandError, Event, StreamId};
use serde::{Deserialize, Serialize};

// ANCHOR: events
/// Every fact the library records. One Rust type covers both kinds of stream,
/// because a command folds and returns exactly one event type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum LibraryEvent {
    // Facts in a member's stream (`member-<id>`).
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

    // Facts in a copy's stream (`copy-<id>`).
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
    /// The stream an event is appended to is a property of the event.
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

    /// Stored beside every event of this type. Projections select on it.
    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}
// ANCHOR_END: events

// ANCHOR: errors
/// A business rule that a command refused to break.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum LibraryError {
    #[error("not a member")]
    NotAMember,
    #[error("the copy is not on the shelf")]
    CopyNotOnShelf,
    #[error("the copy is reserved for another member")]
    CopyReservedForAnotherMember,
    #[error("the member already has three open loans")]
    LoanLimitReached,
}

impl From<LibraryError> for CommandError {
    fn from(error: LibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}
// ANCHOR_END: errors

/// A member may have at most this many loans open at once.
pub(crate) const LOAN_LIMIT: usize = 3;

/// A loan is due this long after the day the copy goes out.
pub(crate) const LOAN_PERIOD: Days = Days::new(21);

// ANCHOR: copy_status
/// Where a copy is, as far as a decision about it needs to know. Lending and
/// reserving both embed this fold, and `HoldQueue`, in their own state.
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

impl CopyStatus {
    pub(crate) fn apply(self, event: &LibraryEvent) -> Self {
        match event {
            LibraryEvent::CopyAcquired { .. } | LibraryEvent::CopyReturned { .. } => {
                CopyStatus::OnShelf
            }
            LibraryEvent::CopyLent { member, .. } => CopyStatus::Out {
                member: member.clone(),
            },
            LibraryEvent::CopyReserved { member, .. } => CopyStatus::Reserved {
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
#[derive(Debug, Default, Clone, PartialEq, Eq)]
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
}
// ANCHOR_END: copy_status

/// The stream that holds one member's history.
pub(crate) fn member_stream(member_number: &str) -> StreamId {
    StreamId::try_new(format!("member-{member_number}")).expect("a valid member number")
}

/// The stream that holds one physical copy's history, named by its barcode.
pub(crate) fn copy_stream(barcode: &str) -> StreamId {
    StreamId::try_new(format!("copy-{barcode}")).expect("a valid barcode")
}

pub(crate) fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a real calendar date")
}

pub(crate) fn acquired(barcode: &str, title: &str) -> LibraryEvent {
    LibraryEvent::CopyAcquired {
        copy: copy_stream(barcode),
        title: title.to_string(),
    }
}

pub(crate) fn joined(member_number: &str, name: &str) -> LibraryEvent {
    LibraryEvent::MemberJoined {
        member: member_stream(member_number),
        name: name.to_string(),
    }
}
