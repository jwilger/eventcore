//! Examples for `concepts/concurrency.md`.

use std::sync::{Arc, Mutex};

use eventcore::{
    BackoffStrategy, CommandError, DelayMilliseconds, MetricsHook, RetryContext, RetryPolicy,
    execute,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::DeterministicConflictStore;

use crate::domain::{LendCopy, LibraryError, LibraryEvent};
use crate::support::{
    RacingStore, acquired, all_events, copy_stream, given, joined, lend, member_stream, today,
};

/// Dune on the shelf, and two members: Ada (12) and Grace (30).
async fn dune_on_the_shelf_and_two_members(store: &InMemoryEventStore) {
    let dune = copy_stream("7");
    given(store, &dune, vec![acquired(&dune, "Dune")]).await;
    for (number, name) in [("12", "Ada"), ("30", "Grace")] {
        let member = member_stream(number);
        given(store, &member, vec![joined(&member, name)]).await;
    }
}

fn lend_dune_to(member_number: &str) -> LendCopy {
    LendCopy {
        copy: copy_stream("7"),
        member: member_stream(member_number),
        today: today(),
    }
}

// ANCHOR: lost_race
#[tokio::test]
async fn the_command_that_loses_a_race_decides_again_on_fresh_state() {
    // Given Dune on the shelf, and two members, Ada and Grace
    let store = InMemoryEventStore::new();
    dune_on_the_shelf_and_two_members(&store).await;
    let (dune, ada, grace) = (copy_stream("7"), member_stream("12"), member_stream("30"));

    // And a second desk that lends Dune to Grace after the first desk has
    // read its streams and before it appends
    let second_desk = lend(&store, &dune, &grace);
    let first_desk = RacingStore::new(&store, second_desk);

    // When the first desk lends Dune to Ada
    let command = LendCopy {
        copy: dune.clone(),
        member: ada.clone(),
        today: today(),
    };
    let error = execute(&first_desk, command, RetryPolicy::new())
        .await
        .expect_err("the copy went to Grace");

    // Then the second attempt saw Grace's loan and refused on the business rule
    let CommandError::BusinessRuleViolation(source) = error else {
        panic!("expected a refusal, got {error:?}");
    };
    assert_eq!(
        source.downcast_ref::<LibraryError>(),
        Some(&LibraryError::CopyNotOnShelf)
    );

    // And Dune went out exactly once, to Grace
    let lent_to: Vec<String> = all_events(&store)
        .await
        .into_iter()
        .filter_map(|event| match event {
            LibraryEvent::CopyLent { member, .. } => Some(member.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(lent_to, ["member-30"]);
}
// ANCHOR_END: lost_race

// ANCHOR: metrics_hook
#[derive(Clone, Default)]
struct RecordedRetries(Arc<Mutex<Vec<RetryContext>>>);

impl MetricsHook for RecordedRetries {
    fn on_retry_attempt(&self, ctx: &RetryContext) {
        self.0.lock().expect("retries lock").push(ctx.clone());
    }
}

#[tokio::test]
async fn each_retry_is_reported_to_the_metrics_hook() {
    // Given a store whose first two appends report a version conflict
    let inner = InMemoryEventStore::new();
    dune_on_the_shelf_and_two_members(&inner).await;
    let store = DeterministicConflictStore::new(&inner, 2);

    // When a command runs with a hook and a fixed five millisecond backoff
    let retries = RecordedRetries::default();
    let policy = RetryPolicy::new()
        .backoff_strategy(BackoffStrategy::Fixed {
            delay_ms: DelayMilliseconds::new(5),
        })
        .with_metrics_hook(retries.clone());
    let response = execute(&store, lend_dune_to("12"), policy)
        .await
        .expect("the third attempt commits");

    // Then it took three attempts and the hook saw the two retries, each with
    // the streams the conflicting attempt had read, in the order it read them
    assert_eq!(response.attempts(), 3);
    let retries = retries.0.lock().expect("retries lock");
    let attempts: Vec<u32> = retries
        .iter()
        .map(|ctx| ctx.attempt.into_inner().get())
        .collect();
    assert_eq!(attempts, [1, 2]);
    for ctx in retries.iter() {
        assert_eq!(ctx.streams, [copy_stream("7"), member_stream("12")]);
        assert_eq!(ctx.delay_ms, DelayMilliseconds::new(5));
    }
}
// ANCHOR_END: metrics_hook

// ANCHOR: retries_exhausted
#[tokio::test]
async fn a_conflict_on_the_last_allowed_attempt_is_a_concurrency_error() {
    // Given a store whose first three appends report a version conflict
    let inner = InMemoryEventStore::new();
    dune_on_the_shelf_and_two_members(&inner).await;
    let store = DeterministicConflictStore::new(&inner, 3);

    // When the policy allows two retries, which is three attempts
    let policy = RetryPolicy::new()
        .max_retries(2)
        .backoff_strategy(BackoffStrategy::Fixed {
            delay_ms: DelayMilliseconds::new(1),
        });
    let error = execute(&store, lend_dune_to("12"), policy)
        .await
        .expect_err("every attempt conflicted");

    // Then the error carries the number of retries that were allowed
    assert!(matches!(error, CommandError::ConcurrencyError(2)));
    assert_eq!(
        error.to_string(),
        "concurrency conflict after 2 retry attempts"
    );
}
// ANCHOR_END: retries_exhausted
