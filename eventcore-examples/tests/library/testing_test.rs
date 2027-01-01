// ANCHOR: imports
//! Chapter 7: testing.

use std::sync::{Arc, Mutex};

use eventcore::{
    CommandError, CommandLogic, ProjectionConfig, RetryPolicy, execute, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::{DeterministicConflictStore, EventCollector, TestScenario};

use crate::acquire_copy::AcquireCopy;
use crate::domain::{copy_stream, member_stream};
use crate::errors::{LibraryError, refusal};
use crate::events::LibraryEvent;
use crate::fixtures::{acquire, date, join};
use crate::lend_copy::{LendCopy, LendingState};
use crate::projections::{Availability, Catalog};
// ANCHOR_END: imports

// ANCHOR: pure_refused
#[test]
fn a_fourth_loan_is_refused() {
    // Given the facts that matter to lending: a copy, a member, three loans
    let dune = copy_stream("7");
    let ada = member_stream("12");
    let mut past = vec![
        LibraryEvent::CopyAcquired {
            copy: dune.clone(),
            title: "Dune".to_string(),
        },
        LibraryEvent::MemberJoined {
            member: ada.clone(),
            name: "Ada".to_string(),
        },
    ];
    for barcode in ["1", "2", "3"] {
        past.push(LibraryEvent::LoanOpened {
            member: ada.clone(),
            copy: copy_stream(barcode),
            due: date(2026, 3, 10),
        });
    }

    // When the decision is made from those facts
    let command = LendCopy {
        copy: dune,
        member: ada,
        today: date(2026, 3, 2),
    };
    let state = past.iter().fold(LendingState::default(), |state, event| {
        command.apply(state, event)
    });
    let outcome = command.handle(state);

    // Then it is refused for the loan limit
    let error = outcome.err().expect("the loan is refused");
    assert_eq!(refusal(&error), Some(&LibraryError::LoanLimitReached));
}
// ANCHOR_END: pure_refused

// ANCHOR: pure_allowed
#[test]
fn a_first_loan_records_two_facts() {
    // Given a copy on the shelf and a member with nothing out
    let dune = copy_stream("7");
    let ada = member_stream("12");
    let past = [
        LibraryEvent::CopyAcquired {
            copy: dune.clone(),
            title: "Dune".to_string(),
        },
        LibraryEvent::MemberJoined {
            member: ada.clone(),
            name: "Ada".to_string(),
        },
    ];

    // When the decision is made on 2 March
    let command = LendCopy {
        copy: dune.clone(),
        member: ada.clone(),
        today: date(2026, 3, 2),
    };
    let state = past.iter().fold(LendingState::default(), |state, event| {
        command.apply(state, event)
    });
    let recorded: Vec<LibraryEvent> = command.handle(state).expect("the loan is allowed").into();

    // Then it records one fact for each stream, due on 23 March
    let due = date(2026, 3, 23);
    assert_eq!(
        recorded,
        vec![
            LibraryEvent::CopyLent {
                copy: dune.clone(),
                member: ada.clone(),
                due,
            },
            LibraryEvent::LoanOpened {
                member: ada,
                copy: dune,
                due,
            },
        ]
    );
}
// ANCHOR_END: pure_allowed

// ANCHOR: pure_read_model
#[test]
fn the_catalog_marks_a_reserved_copy() {
    // Given the facts of a copy that went out, was held, came back and was
    // set aside
    let dune = copy_stream("7");
    let ada = member_stream("12");
    let grace = member_stream("30");
    let past = [
        LibraryEvent::CopyAcquired {
            copy: dune.clone(),
            title: "Dune".to_string(),
        },
        LibraryEvent::CopyLent {
            copy: dune.clone(),
            member: ada,
            due: date(2026, 3, 23),
        },
        LibraryEvent::HoldPlaced {
            copy: dune.clone(),
            member: grace.clone(),
        },
        LibraryEvent::CopyReturned { copy: dune.clone() },
        LibraryEvent::CopyReserved {
            copy: dune.clone(),
            member: grace,
        },
    ];

    // When the catalog records them in order
    let mut catalog = Catalog::default();
    for event in past {
        catalog.record(event);
    }

    // Then it shows the copy as reserved
    assert_eq!(
        catalog.entry(&dune).map(|entry| &entry.availability),
        Some(&Availability::Reserved)
    );
}
// ANCHOR_END: pure_read_model

// ANCHOR: scenario_success
#[tokio::test]
async fn scenario_lending_a_copy_on_the_shelf() {
    let dune = copy_stream("7");
    let ada = member_stream("12");
    let acquired = LibraryEvent::CopyAcquired {
        copy: dune.clone(),
        title: "Dune".to_string(),
    };
    let joined = LibraryEvent::MemberJoined {
        member: ada.clone(),
        name: "Ada".to_string(),
    };
    let due = date(2026, 3, 23);

    let _ = TestScenario::new()
        // Given a copy on the shelf and a member
        .given_events(dune.clone(), vec![acquired.clone()])
        .await
        .given_events(ada.clone(), vec![joined.clone()])
        .await
        // When the desk lends the copy on 2 March
        .when(LendCopy {
            copy: dune.clone(),
            member: ada.clone(),
            today: date(2026, 3, 2),
        })
        .await
        // Then the store holds the earlier facts followed by the two new ones
        .succeeded()
        .then_events(vec![
            acquired,
            joined,
            LibraryEvent::CopyLent {
                copy: dune.clone(),
                member: ada.clone(),
                due,
            },
            LibraryEvent::LoanOpened {
                member: ada,
                copy: dune,
                due,
            },
        ]);
}
// ANCHOR_END: scenario_success

// ANCHOR: scenario_refused
#[tokio::test]
async fn scenario_lending_to_a_member_at_the_limit() {
    let dune = copy_stream("7");
    let ada = member_stream("12");
    let mut member_history = vec![LibraryEvent::MemberJoined {
        member: ada.clone(),
        name: "Ada".to_string(),
    }];
    for barcode in ["1", "2", "3"] {
        member_history.push(LibraryEvent::LoanOpened {
            member: ada.clone(),
            copy: copy_stream(barcode),
            due: date(2026, 3, 10),
        });
    }

    let _ = TestScenario::new()
        // Given a copy on the shelf and a member with three loans open
        .given_events(
            dune.clone(),
            vec![LibraryEvent::CopyAcquired {
                copy: dune.clone(),
                title: "Dune".to_string(),
            }],
        )
        .await
        .given_events(ada.clone(), member_history)
        .await
        // When the desk lends a fourth copy
        .when(LendCopy {
            copy: dune,
            member: ada,
            today: date(2026, 3, 2),
        })
        .await
        // Then the command is refused and the store holds only the five given facts
        .failed_with(LibraryError::LoanLimitReached)
        .then_event_count(5);
}
// ANCHOR_END: scenario_refused

// ANCHOR: collector
#[tokio::test]
async fn the_collector_gathers_every_event_in_the_store() {
    // Given a store with some history
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;

    // When an `EventCollector` is run as a projection
    let collected = Arc::new(Mutex::new(Vec::<LibraryEvent>::new()));
    run_projection(
        EventCollector::new(collected.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the projection runs");

    // Then it holds the events of every stream, in the order they were stored
    assert_eq!(
        *collected.lock().expect("no panic while collecting"),
        vec![
            LibraryEvent::CopyAcquired {
                copy: dune,
                title: "Dune".to_string(),
            },
            LibraryEvent::MemberJoined {
                member: ada,
                name: "Ada".to_string(),
            },
        ]
    );
}
// ANCHOR_END: collector

// ANCHOR: injected_conflicts
#[tokio::test]
async fn injected_conflicts_exercise_the_retry_policy() {
    // Given a store whose first two appends report a version conflict
    let store = DeterministicConflictStore::new(InMemoryEventStore::new(), 2);
    let acquire = || AcquireCopy {
        copy: copy_stream("7"),
        title: "Dune".to_string(),
    };

    // When a command runs with the default policy of four retries
    let response = execute(&store, acquire(), RetryPolicy::new())
        .await
        .expect("the third attempt succeeds");

    // Then it took three attempts
    assert_eq!(response.attempts(), 3);

    // And when a command is allowed fewer retries than there are conflicts
    let store = DeterministicConflictStore::new(InMemoryEventStore::new(), 2);
    let error = execute(&store, acquire(), RetryPolicy::new().max_retries(1))
        .await
        .expect_err("two conflicts outlast one retry");

    // Then it fails with a concurrency error that reports the retry budget
    assert!(matches!(error, CommandError::ConcurrencyError(1)));
}
// ANCHOR_END: injected_conflicts
