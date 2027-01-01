// ANCHOR: imports
//! Chapter 2: state and business rules.

use eventcore::{BusinessRuleMessage, CommandError};
use eventcore_memory::InMemoryEventStore;

use crate::acquire_copy::AcquireCopy;
use crate::domain::{copy_stream, member_stream};
use crate::errors::{LibraryError, desk_message, refusal};
use crate::events::LibraryEvent;
use crate::join_library::JoinLibrary;
use crate::support::{history, run};
// ANCHOR_END: imports

// ANCHOR: acquire_twice
#[tokio::test]
async fn acquiring_the_same_copy_twice_is_refused() {
    // Given a copy that is already in the library
    let store = InMemoryEventStore::new();
    let copy = copy_stream("7");
    let acquire = || AcquireCopy {
        copy: copy.clone(),
        title: "Dune".to_string(),
    };
    run(&store, acquire()).await.expect("the copy is new");

    // When the same barcode is acquired again
    let error = run(&store, acquire())
        .await
        .expect_err("the second attempt is refused");

    // Then the command names the rule it refused to break
    assert_eq!(refusal(&error), Some(&LibraryError::CopyAlreadyAcquired));

    // And the stream still holds one fact
    assert_eq!(
        history(&store, &copy).await,
        vec![LibraryEvent::CopyAcquired {
            copy: copy.clone(),
            title: "Dune".to_string(),
        }]
    );
}
// ANCHOR_END: acquire_twice

// ANCHOR: message_rule
#[tokio::test]
async fn a_rule_written_as_a_message_has_text_but_no_domain_error() {
    // Given an empty store
    let store = InMemoryEventStore::new();

    // When a member joins without a name
    let error = run(
        &store,
        JoinLibrary {
            member: member_stream("12"),
            name: "  ".to_string(),
        },
    )
    .await
    .expect_err("a blank name is refused");

    // Then the error is a business rule violation carrying the message
    let CommandError::BusinessRuleViolation(source) = &error else {
        panic!("expected a business refusal");
    };
    let message = source
        .downcast_ref::<BusinessRuleMessage>()
        .expect("text refusal");
    assert_eq!(message.as_str(), "a member needs a name");

    // And there is no `LibraryError` inside it to match on
    assert_eq!(refusal(&error), None);
}
// ANCHOR_END: message_rule

// ANCHOR: desk_test
#[tokio::test]
async fn the_desk_tells_a_refusal_from_a_failure() {
    // Given a copy that is already in the library
    let store = InMemoryEventStore::new();
    let acquire = || AcquireCopy {
        copy: copy_stream("7"),
        title: "Dune".to_string(),
    };
    let first = run(&store, acquire()).await;

    // When it is acquired again
    let second = run(&store, acquire()).await;

    // Then the desk reports success, then the refusal in the rule's own words
    assert_eq!(desk_message(&first), "Done.");
    assert_eq!(
        desk_message(&second),
        "Not allowed: this copy is already in the library."
    );

    // And a failure reads as something the patron cannot fix
    assert_eq!(
        desk_message(&Err(CommandError::ConcurrencyError(4))),
        "Still busy after 4 retries. Try again."
    );
    assert_eq!(
        desk_message(&Err(CommandError::ValidationError("broken".to_string()))),
        "The system could not complete this. Call for help."
    );
}
// ANCHOR_END: desk_test
