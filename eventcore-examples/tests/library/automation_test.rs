// ANCHOR: imports
//! Chapter 6: automations.

use std::sync::Arc;
use std::time::Duration;

use eventcore::{ProjectionConfig, StreamId, run_projection};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::EventStore;

use crate::automation::{
    CopiesAwaitingReservation, CopiesAwaitingReservationProjector, reserve_returned_copies,
    run_reservations,
};
use crate::errors::{LibraryError, refusal};
use crate::events::LibraryEvent;
use crate::eventually::eventually;
use crate::fixtures::{acquire, date, join, lend};
use crate::lend_copy::LendCopy;
use crate::place_hold::PlaceHold;
use crate::projections::Shared;
use crate::reserve_copy::ReserveCopy;
use crate::return_copy::ReturnCopy;
use crate::support::{history, run};
// ANCHOR_END: imports

// ANCHOR: returned_copy_with_a_hold
/// A copy that Ada borrowed, Grace is waiting for, and Ada has brought back.
/// Returns the copy's stream and Grace's.
async fn returned_copy_with_a_hold<S: EventStore>(store: &S) -> (StreamId, StreamId) {
    let dune = acquire(store, "7", "Dune").await;
    let ada = join(store, "12", "Ada").await;
    let grace = join(store, "30", "Grace").await;
    lend(store, &dune, &ada).await;
    run(
        store,
        PlaceHold {
            copy: dune.clone(),
            member: grace.clone(),
        },
    )
    .await
    .expect("the hold is allowed");
    run(store, ReturnCopy { copy: dune.clone() })
        .await
        .expect("the copy is out");
    (dune, grace)
}
// ANCHOR_END: returned_copy_with_a_hold

// ANCHOR: acting_twice
#[tokio::test]
async fn reserving_twice_records_one_reservation() {
    // Given a copy that came back while a member was waiting for it
    let store = InMemoryEventStore::new();
    let (dune, grace) = returned_copy_with_a_hold(&store).await;

    // When the command is issued twice, as it can be after an interruption
    for _ in 0..2 {
        run(&store, ReserveCopy { copy: dune.clone() })
            .await
            .expect("the command succeeds whether or not there is work to do");
    }

    // Then the copy's stream holds one reservation
    let reservations: Vec<LibraryEvent> = history(&store, &dune)
        .await
        .into_iter()
        .filter(|event| matches!(event, LibraryEvent::CopyReserved { .. }))
        .collect();
    assert_eq!(
        reservations,
        vec![LibraryEvent::CopyReserved {
            copy: dune,
            member: grace,
        }]
    );
}
// ANCHOR_END: acting_twice

// ANCHOR: reserve_on_return
#[tokio::test]
async fn a_returned_copy_is_reserved_for_the_member_waiting() {
    // Given a copy that came back while a member was waiting for it
    let store = InMemoryEventStore::new();
    let (dune, grace) = returned_copy_with_a_hold(&store).await;

    // When the automation makes a pass
    let todo = Shared::<CopiesAwaitingReservation>::default();
    let issued = reserve_returned_copies(&store, &todo)
        .await
        .expect("the pass succeeds");

    // Then it issued one command, and the copy is set aside for that member
    assert_eq!(issued, 1);
    let reserved = LibraryEvent::CopyReserved {
        copy: dune.clone(),
        member: grace,
    };
    assert_eq!(history(&store, &dune).await.last(), Some(&reserved));

    // And the next pass finds nothing left to do
    let issued = reserve_returned_copies(&store, &todo)
        .await
        .expect("the pass succeeds");
    assert_eq!(issued, 0);
    assert_eq!(history(&store, &dune).await.last(), Some(&reserved));
}
// ANCHOR_END: reserve_on_return

// ANCHOR: work_already_listed
#[tokio::test]
async fn a_pass_issues_the_command_for_work_already_on_the_list() {
    // Given a to-do list that has seen the return, and no command issued yet:
    // the state an interruption between the two halves of a pass leaves behind
    let store = InMemoryEventStore::new();
    let (dune, grace) = returned_copy_with_a_hold(&store).await;
    let todo = Shared::<CopiesAwaitingReservation>::default();
    run_projection(
        CopiesAwaitingReservationProjector::new(todo.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the projection runs");
    assert_eq!(
        todo.lock().expect("no panic while projecting").copies(),
        vec![dune.clone()]
    );

    // When a pass runs with that list, with no new event to project
    let issued = reserve_returned_copies(&store, &todo)
        .await
        .expect("the pass succeeds");

    // Then the reservation is made
    assert_eq!(issued, 1);
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&LibraryEvent::CopyReserved {
            copy: dune,
            member: grace,
        })
    );
}
// ANCHOR_END: work_already_listed

// ANCHOR: spoken_for
#[tokio::test]
async fn a_returned_copy_is_spoken_for_before_the_automation_runs() {
    // Given a copy that came back while Grace was waiting, and no
    // reservation recorded yet
    let store = InMemoryEventStore::new();
    let (dune, grace) = returned_copy_with_a_hold(&store).await;
    let edsger = join(&store, "45", "Edsger").await;

    // When another member asks for it at the desk
    let error = run(
        &store,
        LendCopy {
            copy: dune.clone(),
            member: edsger,
            today: date(2026, 3, 20),
        },
    )
    .await
    .expect_err("Grace is next in line");

    // Then the desk refuses exactly as it would after the reservation
    assert_eq!(
        refusal(&error),
        Some(&LibraryError::CopyReservedForAnotherMember)
    );

    // And Grace can borrow it, which serves her hold
    lend(&store, &dune, &grace).await;
    let todo = Shared::<CopiesAwaitingReservation>::default();
    let issued = reserve_returned_copies(&store, &todo)
        .await
        .expect("the pass succeeds");
    assert_eq!(issued, 0);
}
// ANCHOR_END: spoken_for

// ANCHOR: background
#[tokio::test]
async fn the_automation_runs_in_the_background() {
    // Given the automation running on its own task
    let store = Arc::new(InMemoryEventStore::new());
    let automation = tokio::spawn({
        let store = store.clone();
        let todo = Shared::<CopiesAwaitingReservation>::default();
        async move { run_reservations(store.as_ref(), &todo, Duration::from_millis(10)).await }
    });

    // When a copy comes back while a member is waiting for it
    let (dune, grace) = returned_copy_with_a_hold(store.as_ref()).await;

    // Then the copy is reserved for them with no further call
    let reserved = LibraryEvent::CopyReserved {
        copy: dune.clone(),
        member: grace,
    };
    eventually(async || history(store.as_ref(), &dune).await.last() == Some(&reserved)).await;

    automation.abort();
}
// ANCHOR_END: background
