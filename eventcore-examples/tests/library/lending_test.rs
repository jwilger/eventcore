// ANCHOR: imports
//! Chapter 3: one decision, two streams.

use std::sync::Arc;

use eventcore::{RetryPolicy, execute};
use eventcore_memory::InMemoryEventStore;
use tokio::sync::Barrier;

use crate::errors::{LibraryError, refusal};
use crate::events::LibraryEvent;
use crate::fixtures::{acquire, date, join, lend};
use crate::lend_copy::LendCopy;
use crate::place_hold::PlaceHold;
use crate::racing_store::RacingStore;
use crate::support::{history, run};
// ANCHOR_END: imports

// ANCHOR: lend
#[tokio::test]
async fn lending_records_a_fact_in_each_stream() {
    // Given a copy on the shelf and a member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;

    // When the desk lends the copy to the member on 2 March
    run(
        &store,
        LendCopy {
            copy: dune.clone(),
            member: ada.clone(),
            today: date(2026, 3, 2),
        },
    )
    .await
    .expect("the loan is allowed");

    // Then the copy's stream says it went out, due 21 days later
    let due = date(2026, 3, 23);
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&LibraryEvent::CopyLent {
            copy: dune.clone(),
            member: ada.clone(),
            due,
        })
    );

    // And the member's stream says a loan opened
    assert_eq!(
        history(&store, &ada).await.last(),
        Some(&LibraryEvent::LoanOpened {
            member: ada,
            copy: dune,
            due,
        })
    );
}
// ANCHOR_END: lend

// ANCHOR: loan_limit
#[tokio::test]
async fn a_member_at_the_loan_limit_cannot_borrow_and_nothing_is_written() {
    // Given a member who already has three copies out
    let store = InMemoryEventStore::new();
    let ada = join(&store, "12", "Ada").await;
    for barcode in ["1", "2", "3"] {
        let copy = acquire(&store, barcode, "Emma").await;
        lend(&store, &copy, &ada).await;
    }

    // And a fourth copy that is on the shelf
    let dune = acquire(&store, "7", "Dune").await;
    let copy_before = history(&store, &dune).await;
    let member_before = history(&store, &ada).await;

    // When the desk tries to lend the fourth copy
    let error = run(
        &store,
        LendCopy {
            copy: dune.clone(),
            member: ada.clone(),
            today: date(2026, 3, 2),
        },
    )
    .await
    .expect_err("the member is at the limit");

    // Then the member's history is the reason
    assert_eq!(refusal(&error), Some(&LibraryError::LoanLimitReached));

    // And neither stream gained an event
    assert_eq!(history(&store, &dune).await, copy_before);
    assert_eq!(history(&store, &ada).await, member_before);
}
// ANCHOR_END: loan_limit

// ANCHOR: two_desks
#[tokio::test]
async fn a_desk_that_loses_the_race_decides_again_and_refuses() {
    // Given one copy on the shelf and two members
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;

    // And a second desk whose loan to Grace lands after the first desk has
    // read the streams and before it writes. `lend` is not awaited here: the
    // future is handed to the racing store, which runs it at that moment.
    let second_desk = lend(&store, &dune, &grace);
    let first_desk = RacingStore::new(&store, second_desk);

    // When the first desk lends the same copy to Ada
    let error = run(
        &first_desk,
        LendCopy {
            copy: dune.clone(),
            member: ada.clone(),
            today: date(2026, 3, 2),
        },
    )
    .await
    .expect_err("the copy went to Grace");

    // Then the first desk's command ran again, saw the copy was out, and refused
    assert_eq!(refusal(&error), Some(&LibraryError::CopyNotOnShelf));

    // And the copy went out exactly once, to Grace
    let lent: Vec<LibraryEvent> = history(&store, &dune)
        .await
        .into_iter()
        .filter(|event| matches!(event, LibraryEvent::CopyLent { .. }))
        .collect();
    assert_eq!(
        lent,
        vec![LibraryEvent::CopyLent {
            copy: dune.clone(),
            member: grace.clone(),
            due: date(2026, 3, 23),
        }]
    );

    // And Ada's stream shows no loan
    assert_eq!(history(&store, &ada).await.len(), 1);
}
// ANCHOR_END: two_desks

// ANCHOR: eight_desks
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eight_desks_lending_one_copy_at_once_record_one_loan() {
    // Given one copy on the shelf and eight members
    let store = Arc::new(InMemoryEventStore::new());
    let dune = acquire(store.as_ref(), "7", "Dune").await;
    let mut members = Vec::new();
    for number in 1..=8 {
        members.push(join(store.as_ref(), &number.to_string(), "A member").await);
    }

    // When eight desks, each on its own task, lend the copy at the same moment
    let start = Arc::new(Barrier::new(members.len()));
    let mut desks = Vec::new();
    for member in members {
        let (store, start, copy) = (store.clone(), start.clone(), dune.clone());
        desks.push(tokio::spawn(async move {
            let _ = start.wait().await;
            let today = date(2026, 3, 2);
            run(
                store.as_ref(),
                LendCopy {
                    copy,
                    member,
                    today,
                },
            )
            .await
        }));
    }

    // Then one desk succeeds and the other seven are told the copy is gone
    let mut loans = 0;
    for desk in desks {
        match desk.await.expect("the desk's task finishes") {
            Ok(()) => loans += 1,
            Err(error) => assert_eq!(refusal(&error), Some(&LibraryError::CopyNotOnShelf)),
        }
    }
    assert_eq!(loans, 1);

    // And the copy's stream records one loan
    let lent = history(store.as_ref(), &dune)
        .await
        .into_iter()
        .filter(|event| matches!(event, LibraryEvent::CopyLent { .. }))
        .count();
    assert_eq!(lent, 1);
}
// ANCHOR_END: eight_desks

// ANCHOR: retry_succeeds
#[tokio::test]
async fn a_conflict_that_breaks_no_rule_is_retried_and_succeeds() {
    // Given two copies on the shelf and one member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let emma = acquire(&store, "8", "Emma").await;
    let ada = join(&store, "12", "Ada").await;

    // And another desk that lends Ada the second copy in the gap
    let other_desk = lend(&store, &emma, &ada);
    let this_desk = RacingStore::new(&store, other_desk);

    // When this desk lends Ada the first copy
    let response = execute(
        &this_desk,
        LendCopy {
            copy: dune.clone(),
            member: ada.clone(),
            today: date(2026, 3, 2),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("two loans are within the limit");

    // Then the command needed a second attempt, and both loans are recorded
    assert_eq!(response.attempts(), 2);
    let loans = history(&store, &ada)
        .await
        .into_iter()
        .filter(|event| matches!(event, LibraryEvent::LoanOpened { .. }))
        .count();
    assert_eq!(loans, 2);
}
// ANCHOR_END: retry_succeeds

// ANCHOR: hold_reads_member
#[tokio::test]
async fn placing_a_hold_depends_on_the_member_stream_without_writing_to_it() {
    // Given a copy that is out, and a member who wants it
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let emma = acquire(&store, "8", "Emma").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;
    lend(&store, &dune, &ada).await;

    // And another desk that lends Grace a different copy in the gap
    let other_desk = lend(&store, &emma, &grace);
    let this_desk = RacingStore::new(&store, other_desk);

    // When Grace places a hold on the copy that is out
    let response = execute(
        &this_desk,
        PlaceHold {
            copy: dune.clone(),
            member: grace.clone(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("the hold is allowed");

    // Then the change to Grace's stream forced a second attempt
    assert_eq!(response.attempts(), 2);

    // And the hold is in the copy's stream
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&LibraryEvent::HoldPlaced {
            copy: dune.clone(),
            member: grace.clone(),
        })
    );

    // And Grace's stream holds only her enrollment and the other desk's loan
    assert_eq!(
        history(&store, &grace).await,
        vec![
            LibraryEvent::MemberJoined {
                member: grace.clone(),
                name: "Grace".to_string(),
            },
            LibraryEvent::LoanOpened {
                member: grace.clone(),
                copy: emma.clone(),
                due: date(2026, 3, 23),
            },
        ]
    );
}
// ANCHOR_END: hold_reads_member
