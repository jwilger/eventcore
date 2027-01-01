// ANCHOR: events
//! Every fact the library records.

use chrono::NaiveDate;
use eventcore::{Event, StreamId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LibraryEvent {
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
// ANCHOR_END: events
