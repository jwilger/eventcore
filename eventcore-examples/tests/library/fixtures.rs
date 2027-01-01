// ANCHOR: fixtures
//! Copies, members and loans for tests that start after the library opened.

use chrono::NaiveDate;
use eventcore::StreamId;
use eventcore_types::EventStore;

use crate::acquire_copy::AcquireCopy;
use crate::domain::{copy_stream, member_stream};
use crate::join_library::JoinLibrary;
use crate::lend_copy::LendCopy;
use crate::support::run;

pub(crate) fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a real calendar date")
}

/// Put a copy on the shelf and return its stream.
pub(crate) async fn acquire<S: EventStore>(store: &S, barcode: &str, title: &str) -> StreamId {
    let copy = copy_stream(barcode);
    run(
        store,
        AcquireCopy {
            copy: copy.clone(),
            title: title.to_string(),
        },
    )
    .await
    .expect("the copy is new");
    copy
}

/// Enroll a member and return their stream.
pub(crate) async fn join<S: EventStore>(store: &S, member_number: &str, name: &str) -> StreamId {
    let member = member_stream(member_number);
    run(
        store,
        JoinLibrary {
            member: member.clone(),
            name: name.to_string(),
        },
    )
    .await
    .expect("the member is new");
    member
}

/// Lend a copy to a member on 2 March 2026, so that it is due on 23 March.
pub(crate) async fn lend<S: EventStore>(store: &S, copy: &StreamId, member: &StreamId) {
    run(
        store,
        LendCopy {
            copy: copy.clone(),
            member: member.clone(),
            today: date(2026, 3, 2),
        },
    )
    .await
    .expect("the loan is allowed");
}
// ANCHOR_END: fixtures
