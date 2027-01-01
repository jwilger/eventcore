// ANCHOR: copy_status
//! What a copy's history says about the copy. Several commands need to know,
//! so each of these folds is written once and used inside their states.

use std::collections::VecDeque;

use eventcore::StreamId;

use crate::events::LibraryEvent;

/// Where a copy is.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum CopyStatus {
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
    pub fn apply(self, event: &LibraryEvent) -> Self {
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
// ANCHOR_END: copy_status

// ANCHOR: hold_queue
/// The members waiting for a copy, in the order their holds were placed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HoldQueue {
    waiting: VecDeque<StreamId>,
}

impl HoldQueue {
    pub fn apply(mut self, event: &LibraryEvent) -> Self {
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
    pub fn next(&self) -> Option<&StreamId> {
        self.waiting.front()
    }

    pub fn contains(&self, member: &StreamId) -> bool {
        self.waiting.contains(member)
    }
}
// ANCHOR_END: hold_queue
