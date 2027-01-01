//! Examples for `concepts/errors.md`.

use eventcore::{BusinessRuleMessage, CommandError, RetryPolicy, execute};
use eventcore_memory::InMemoryEventStore;

use crate::domain::{JoinLibrary, LOAN_LIMIT, LendCopy, LibraryError, LibraryEvent};
use crate::support::{acquired, copy_stream, due, given, joined, member_stream, today};

// ANCHOR: downcast
/// The rule a command refused to break, if the error is a typed refusal.
fn refusal(error: &CommandError) -> Option<&LibraryError> {
    match error {
        CommandError::BusinessRuleViolation(source) => source.downcast_ref(),
        _ => None,
    }
}
// ANCHOR_END: downcast

// ANCHOR: typed_error
#[tokio::test]
async fn a_typed_business_error_can_be_recovered_by_the_caller() {
    // Given a member who already has three open loans, and a fourth copy
    let store = InMemoryEventStore::new();
    let (member, fourth) = (member_stream("12"), copy_stream("9"));
    let mut history = vec![joined(&member, "Ada")];
    history.extend((0..LOAN_LIMIT).map(|n| LibraryEvent::LoanOpened {
        member: member.clone(),
        copy: copy_stream(&format!("10{n}")),
        due: due(),
    }));
    given(&store, &member, history).await;
    given(&store, &fourth, vec![acquired(&fourth, "Ulysses")]).await;

    // When the member tries to borrow it
    let command = LendCopy {
        copy: fourth,
        member,
        today: today(),
    };
    let error = execute(&store, command, RetryPolicy::new())
        .await
        .expect_err("the loan limit applies");

    // Then the caller gets the domain error back as a value it can match on
    assert_eq!(refusal(&error), Some(&LibraryError::LoanLimitReached));
    assert_eq!(error.to_string(), "the member already has three open loans");
}
// ANCHOR_END: typed_error

// ANCHOR: string_error
#[tokio::test]
async fn a_string_business_error_carries_only_its_message() {
    // Given an empty store
    let store = InMemoryEventStore::new();

    // When someone joins without a name, which `JoinLibrary` checks with
    // `require!(!self.name.trim().is_empty(), "a member needs a name")`
    let command = JoinLibrary {
        member: member_stream("45"),
        name: "  ".to_string(),
    };
    let error = execute(&store, command, RetryPolicy::new())
        .await
        .expect_err("a member needs a name");

    // Then the command is refused with that message, but there is no domain
    // value to match on
    let CommandError::BusinessRuleViolation(source) = &error else {
        panic!("expected a refusal");
    };
    let message = source
        .downcast_ref::<BusinessRuleMessage>()
        .expect("text refusal");
    assert_eq!(message.as_str(), "a member needs a name");
    assert_eq!(refusal(&error), None);
}
// ANCHOR_END: string_error

#[tokio::test]
async fn joining_twice_is_refused_with_a_typed_error() {
    // Given Edsger, who has joined
    let store = InMemoryEventStore::new();
    let member = member_stream("45");
    let join = || JoinLibrary {
        member: member.clone(),
        name: "Edsger".to_string(),
    };
    let _ = execute(&store, join(), RetryPolicy::new())
        .await
        .expect("the first request is accepted");

    // When he joins again
    let error = execute(&store, join(), RetryPolicy::new())
        .await
        .expect_err("he is already a member");

    // Then the refusal names the rule
    assert_eq!(refusal(&error), Some(&LibraryError::AlreadyAMember));
}
