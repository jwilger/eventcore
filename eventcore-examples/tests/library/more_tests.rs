//! Tests of the tutorial's library that the book does not show. They cover
//! the rules and limits the chapters state in prose.

use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use eventcore::{
    Command, CommandError, CommandLogic, NewEvents, ProjectionConfig, StreamId, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::EventCollector;
use eventcore_types::EventStoreError;

use crate::automation::{CopiesAwaitingReservation, reserve_returned_copies};
use crate::desk::Desk;
use crate::domain::{copy_stream, member_stream};
use crate::errors::{LibraryError, refusal};
use crate::events::LibraryEvent;
use crate::fixtures::{acquire, date, join, lend};
use crate::join_library::JoinLibrary;
use crate::lend_copy::LendCopy;
use crate::place_hold::PlaceHold;
use crate::projections::{
    Availability, Catalog, CatalogProjector, OpenLoans, OpenLoansProjector, Shared,
};
use crate::reserve_copy::ReserveCopy;
use crate::return_copy::ReturnCopy;
use crate::stores::open_sqlite;
use crate::support::{history, run};

#[tokio::test]
async fn joining_twice_is_refused() {
    // Given a member who has joined
    let store = InMemoryEventStore::new();
    let member = member_stream("12");
    let join = || JoinLibrary {
        member: member.clone(),
        name: "Ada".to_string(),
    };
    run(&store, join()).await.expect("the member is new");

    // When the same member number joins again
    let error = run(&store, join())
        .await
        .expect_err("the second attempt is refused");

    // Then the rule is named and the stream holds one fact
    assert_eq!(refusal(&error), Some(&LibraryError::AlreadyAMember));
    assert_eq!(history(&store, &member).await.len(), 1);
}

#[tokio::test]
async fn a_copy_that_is_out_cannot_be_lent_again_and_nothing_is_written() {
    // Given a copy that is out with one member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;
    lend(&store, &dune, &ada).await;
    let copy_before = history(&store, &dune).await;
    let member_before = history(&store, &grace).await;

    // When the desk tries to lend it to another member
    let error = run(
        &store,
        LendCopy {
            copy: dune.clone(),
            member: grace.clone(),
            today: date(2026, 3, 2),
        },
    )
    .await
    .expect_err("the copy is out");

    // Then the copy's history is the reason, and neither stream gained an event
    assert_eq!(refusal(&error), Some(&LibraryError::CopyNotOnShelf));
    assert_eq!(history(&store, &dune).await, copy_before);
    assert_eq!(history(&store, &grace).await, member_before);
}

#[tokio::test]
async fn lending_needs_a_member_and_a_copy_the_library_owns() {
    // Given one copy and one member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let today = date(2026, 3, 2);

    // When the desk names a barcode the library does not own
    let unknown_copy = run(
        &store,
        LendCopy {
            copy: copy_stream("404"),
            member: ada,
            today,
        },
    )
    .await
    .expect_err("the library does not own the copy");

    // And when it names someone who never joined
    let not_a_member = run(
        &store,
        LendCopy {
            copy: dune,
            member: member_stream("99"),
            today,
        },
    )
    .await
    .expect_err("the borrower never joined");

    // Then each refusal names what is wrong
    assert_eq!(refusal(&unknown_copy), Some(&LibraryError::CopyNotOnShelf));
    assert_eq!(refusal(&not_a_member), Some(&LibraryError::NotAMember));
}

#[tokio::test]
async fn a_due_date_past_the_end_of_the_calendar_is_refused() {
    // Given a copy on the shelf and a member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;

    // When the desk supplies the last date the calendar can represent
    let error = run(
        &store,
        LendCopy {
            copy: dune,
            member: ada,
            today: NaiveDate::MAX,
        },
    )
    .await
    .expect_err("there is no date 21 days later");

    // Then the command refuses instead of panicking
    assert_eq!(error.to_string(), "the due date is beyond the calendar");
}

#[tokio::test]
async fn a_hold_is_refused_when_it_cannot_help() {
    // Given a copy on the shelf, a copy that is out, and two members
    let store = InMemoryEventStore::new();
    let shelved = acquire(&store, "8", "Emma").await;
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;
    lend(&store, &dune, &ada).await;
    let hold = |copy: &StreamId, member: &StreamId| PlaceHold {
        copy: copy.clone(),
        member: member.clone(),
    };

    // When holds are placed that break each rule in turn
    let on_shelf = run(&store, hold(&shelved, &grace)).await;
    let unknown_copy = run(&store, hold(&copy_stream("404"), &grace)).await;
    let not_a_member = run(&store, hold(&dune, &member_stream("99"))).await;
    run(&store, hold(&dune, &grace))
        .await
        .expect("the first hold is allowed");
    let twice = run(&store, hold(&dune, &grace)).await;

    // Then each is refused for its own reason
    let rule = |outcome: &Result<(), CommandError>| {
        outcome
            .as_ref()
            .err()
            .and_then(|error| refusal(error).cloned())
    };
    assert_eq!(rule(&on_shelf), Some(LibraryError::CopyOnShelf));
    assert_eq!(rule(&unknown_copy), Some(LibraryError::UnknownCopy));
    assert_eq!(rule(&not_a_member), Some(LibraryError::NotAMember));
    assert_eq!(rule(&twice), Some(LibraryError::AlreadyWaiting));
}

#[tokio::test]
async fn a_second_member_can_wait_for_a_returned_copy_that_is_spoken_for() {
    // Given a copy that came back while Grace was waiting for it
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;
    let edsger = join(&store, "45", "Edsger").await;
    lend(&store, &dune, &ada).await;
    let hold = |member: &StreamId| PlaceHold {
        copy: dune.clone(),
        member: member.clone(),
    };
    run(&store, hold(&grace)).await.expect("the copy is out");
    run(&store, ReturnCopy { copy: dune.clone() })
        .await
        .expect("the copy is out");

    // When Edsger, who cannot borrow it, asks to wait
    let waiting = run(&store, hold(&edsger)).await;

    // Then his hold is placed behind hers
    assert!(waiting.is_ok());
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&LibraryEvent::HoldPlaced {
            copy: dune.clone(),
            member: edsger,
        })
    );
}

/// A deliberately wrong command: it declares the copy's stream but records a
/// fact that belongs to the member's stream.
#[derive(Command)]
struct MisfiledLoan {
    #[stream]
    copy: StreamId,
    member: StreamId,
}

impl CommandLogic for MisfiledLoan {
    type Event = LibraryEvent;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Ok(vec![LibraryEvent::LoanOpened {
            member: self.member.clone(),
            copy: self.copy.clone(),
            due: date(2026, 3, 23),
        }]
        .into())
    }
}

#[tokio::test]
async fn an_event_for_a_stream_the_command_did_not_read_is_an_error() {
    // Given a copy and a member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let member_before = history(&store, &ada).await;

    // When a command emits an event for a stream outside its declared set
    let error = run(
        &store,
        MisfiledLoan {
            copy: dune,
            member: ada.clone(),
        },
    )
    .await
    .expect_err("the member stream was never declared");

    // Then execution fails before anything is written
    assert!(matches!(
        error,
        CommandError::EventStoreError(EventStoreError::UndeclaredStream { ref stream_id })
            if stream_id == &ada
    ));
    assert_eq!(history(&store, &ada).await, member_before);
}

#[tokio::test]
async fn a_return_frees_a_place_under_the_loan_limit() {
    // Given a member with three copies out and a fourth copy on the shelf
    let store = InMemoryEventStore::new();
    let ada = join(&store, "12", "Ada").await;
    let mut out = Vec::new();
    for barcode in ["1", "2", "3"] {
        let copy = acquire(&store, barcode, "Emma").await;
        lend(&store, &copy, &ada).await;
        out.push(copy);
    }
    let dune = acquire(&store, "7", "Dune").await;

    // When one copy comes back
    run(
        &store,
        ReturnCopy {
            copy: out[0].clone(),
        },
    )
    .await
    .expect("the copy is out");

    // Then the member can borrow again
    lend(&store, &dune, &ada).await;
    assert!(matches!(
        history(&store, &ada).await.last(),
        Some(LibraryEvent::LoanOpened { copy, .. }) if copy == &dune
    ));
}

#[tokio::test]
async fn open_loans_lists_what_a_member_has_out_soonest_due_first() {
    // Given a member who borrowed three copies on different days and returned one
    let store = InMemoryEventStore::new();
    let ada = join(&store, "12", "Ada").await;
    let dune = acquire(&store, "7", "Dune").await;
    let emma = acquire(&store, "8", "Emma").await;
    let ulysses = acquire(&store, "9", "Ulysses").await;
    for (copy, today) in [
        (&dune, date(2026, 3, 4)),
        (&emma, date(2026, 3, 3)),
        (&ulysses, date(2026, 3, 2)),
    ] {
        let lend = LendCopy {
            copy: copy.clone(),
            member: ada.clone(),
            today,
        };
        run(&store, lend).await.expect("within the limit");
    }
    run(&store, ReturnCopy { copy: emma.clone() })
        .await
        .expect("the copy is out");

    // When the member's open loans are projected
    let loans = Shared::<OpenLoans>::default();
    run_projection(
        OpenLoansProjector::new(loans.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the projection runs");

    // Then only the open loans are listed, in due-date order
    let loans = loans.lock().expect("no panic while projecting");
    assert_eq!(
        loans.open_loans(&ada),
        vec![(ulysses, date(2026, 3, 23)), (dune, date(2026, 3, 25))]
    );
}

/// Records many `CopyAcquired` facts in one stream, to fill more than one
/// page of the projection reader.
#[derive(Command)]
struct AcquireMany {
    #[stream]
    copy: StreamId,
    count: usize,
}

impl CommandLogic for AcquireMany {
    type Event = LibraryEvent;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        let events: Vec<LibraryEvent> = (0..self.count)
            .map(|n| LibraryEvent::CopyAcquired {
                copy: self.copy.clone(),
                title: format!("Volume {n}"),
            })
            .collect();
        Ok(events.into())
    }
}

#[tokio::test]
async fn one_batch_run_delivers_all_pages() {
    // Given a store holding 1,001 events
    let store = InMemoryEventStore::new();
    run(
        &store,
        AcquireMany {
            copy: copy_stream("many"),
            count: 1_001,
        },
    )
    .await
    .expect("the events are recorded");

    // When a batch projection runs once
    let seen = Arc::new(Mutex::new(Vec::<LibraryEvent>::new()));
    let project = || {
        run_projection(
            EventCollector::named("volumes", seen.clone()),
            &store,
            ProjectionConfig::default(),
        )
    };
    project().await.expect("the first run succeeds");

    // Then it includes the event on the second page
    assert_eq!(seen.lock().expect("no panic while collecting").len(), 1_001);

    // And a second run under the same name has nothing left to deliver
    project().await.expect("the second run succeeds");
    assert_eq!(seen.lock().expect("no panic while collecting").len(), 1_001);
}

#[tokio::test]
async fn members_are_served_in_the_order_they_placed_their_holds() {
    // Given a returned copy with Grace waiting, and Edsger in line behind her
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;
    let edsger = join(&store, "45", "Edsger").await;
    lend(&store, &dune, &ada).await;
    for member in [&grace, &edsger] {
        let hold = PlaceHold {
            copy: dune.clone(),
            member: member.clone(),
        };
        run(&store, hold).await.expect("the hold is allowed");
    }
    run(&store, ReturnCopy { copy: dune.clone() })
        .await
        .expect("the copy is out");
    let todo = Shared::<CopiesAwaitingReservation>::default();

    // When the automation runs, Edsger is turned away, Grace borrows and
    // returns the copy, and the automation runs again
    let _ = reserve_returned_copies(&store, &todo)
        .await
        .expect("the pass succeeds");
    let first = history(&store, &dune).await.last().cloned();
    let turned_away = run(
        &store,
        LendCopy {
            copy: dune.clone(),
            member: edsger.clone(),
            today: date(2026, 3, 20),
        },
    )
    .await
    .expect_err("the copy is set aside for Grace");
    lend(&store, &dune, &grace).await;
    run(&store, ReturnCopy { copy: dune.clone() })
        .await
        .expect("the copy is out");
    let _ = reserve_returned_copies(&store, &todo)
        .await
        .expect("the pass succeeds");

    // Then the copy was reserved for Grace first, then for Edsger
    assert_eq!(
        first,
        Some(LibraryEvent::CopyReserved {
            copy: dune.clone(),
            member: grace,
        })
    );
    assert_eq!(
        refusal(&turned_away),
        Some(&LibraryError::CopyReservedForAnotherMember)
    );
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&LibraryEvent::CopyReserved {
            copy: dune,
            member: edsger,
        })
    );
}

#[tokio::test]
async fn the_same_projector_runs_on_sqlite() {
    // Given a SQLite store in which a copy was lent
    let dir = tempfile::tempdir().expect("a temporary directory");
    let store = open_sqlite(&dir.path().join("events.db"))
        .await
        .expect("the database opens");
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    lend(&store, &dune, &ada).await;

    // When the catalog is projected from it
    let catalog = Shared::<Catalog>::default();
    run_projection(
        CatalogProjector::new(catalog.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the projection runs");

    // Then the catalog shows the loan
    let catalog = catalog.lock().expect("no panic while projecting");
    assert_eq!(
        catalog.entry(&dune).map(|entry| &entry.availability),
        Some(&Availability::Out {
            due: date(2026, 3, 23),
        })
    );
}

#[tokio::test(start_paused = true)]
async fn eventually_allows_a_slow_projection_to_catch_up() {
    // Given background work that is not visible for four seconds
    let ready = tokio::time::Instant::now() + std::time::Duration::from_secs(4);

    // When polling a condition, a slow write must not exhaust a fixed attempt count
    crate::eventually::eventually(async || tokio::time::Instant::now() >= ready).await;

    // Then the successful check, not a sleep alone, completed the wait
    assert!(tokio::time::Instant::now() >= ready);
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "condition did not become true within 15 seconds")]
async fn eventually_bounds_even_a_stalled_check() {
    // Given a condition that never returns, the deadline must still end the wait
    crate::eventually::eventually(async || {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        true
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "desk worker stopped")]
async fn a_stopped_desk_projection_is_not_mistaken_for_a_slow_write() {
    use eventcore_types::ProjectorCoordinator;

    // Given another process already leading the desk's projector
    let dir = tempfile::tempdir().expect("a temporary directory");
    let store = open_sqlite(&dir.path().join("events.db"))
        .await
        .expect("open");
    let _leader = store
        .try_acquire("library-tables")
        .await
        .expect("leadership");

    // When a second desk starts and its projector exits
    let desk = Desk::open(dir.path()).await.expect("the desk opens");

    // Then the test reports the stopped worker, not a timeout
    crate::eventually::eventually(async || {
        desk.assert_running();
        false
    })
    .await;
}

#[tokio::test]
async fn the_desk_answers_input_it_cannot_use_without_executing_anything() {
    // Given a desk
    let dir = tempfile::tempdir().expect("a temporary directory");
    let today = date(2026, 3, 2);
    let desk = Desk::open(dir.path()).await.expect("the desk opens");

    // When it is given a barcode that cannot name a stream, a member without
    // a name, and a request it does not know
    let bad_barcode = desk.request("return 7*", today).await;
    let no_name = desk.request("join 12", today).await;
    let unknown = desk.request("renew 7", today).await;

    // Then each gets an answer a person can act on
    assert_eq!(
        bad_barcode,
        "\"7*\" cannot be used as a member number or barcode"
    );
    assert_eq!(no_name, "Not allowed: a member needs a name.");
    assert!(unknown.starts_with("Requests: acquire"));
    desk.close().await;
}

#[tokio::test]
async fn reserving_a_copy_the_next_member_already_borrowed_records_nothing() {
    // Given a copy that came back while Grace was waiting, which Grace then
    // borrowed before any reservation was recorded
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;
    lend(&store, &dune, &ada).await;
    let hold = PlaceHold {
        copy: dune.clone(),
        member: grace.clone(),
    };
    run(&store, hold).await.expect("the copy is out");
    run(&store, ReturnCopy { copy: dune.clone() })
        .await
        .expect("the copy is out");
    lend(&store, &dune, &grace).await;
    let before = history(&store, &dune).await;

    // When the automation's command arrives late
    let outcome = run(&store, ReserveCopy { copy: dune.clone() }).await;

    // Then it succeeds and the copy's history is unchanged
    assert!(outcome.is_ok());
    assert_eq!(history(&store, &dune).await, before);
}
