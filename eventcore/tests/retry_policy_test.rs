use eventcore::{
    CommandError, CommandLogic, CommandStreams, Event, MetricsHook, NewEvents, RetryContext,
    RetryPolicy, StreamDeclarations, StreamId, execute,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    EventStore, EventStoreError, EventStream, EventStreamSlice, StreamVersion, StreamWrites,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

// Test helper for creating stream IDs
fn test_stream_id() -> StreamId {
    StreamId::try_new(Uuid::now_v7().to_string()).expect("valid stream id")
}

/// Test-specific event type
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TestEvent {
    stream_id: StreamId,
}

impl Event for TestEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "TestEvent"
    }
}

/// Simple command for testing
struct TestCommand {
    stream_id: StreamId,
    snapshots: bool,
}

impl CommandStreams for TestCommand {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.stream_id.clone())
    }
}

impl CommandLogic for TestCommand {
    type Event = TestEvent;
    type State = ();

    fn command_state_snapshot_id(&self) -> Option<eventcore::CommandStateSnapshotId> {
        self.snapshots
            .then(|| eventcore::CommandStateSnapshotId::try_new("retry").unwrap())
    }

    fn serialize_command_state_snapshot(&self, _: &()) -> Result<serde_json::Value, CommandError> {
        Ok(serde_json::Value::Null)
    }

    fn deserialize_command_state_snapshot(&self, _: serde_json::Value) -> Result<(), CommandError> {
        Ok(())
    }

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Ok(vec![TestEvent {
            stream_id: self.stream_id.clone(),
        }]
        .into())
    }
}

/// Event store that returns VersionConflict N times before succeeding.
///
/// This allows deterministic testing of retry behavior by controlling
/// exactly how many conflicts occur.
struct ConflictNTimesStore {
    inner: InMemoryEventStore,
    conflict_count: Arc<tokio::sync::Mutex<u32>>,
    conflicts_to_inject: u32,
}

impl ConflictNTimesStore {
    fn new(conflicts_to_inject: u32) -> Self {
        Self {
            inner: InMemoryEventStore::new(),
            conflict_count: Arc::new(tokio::sync::Mutex::new(0)),
            conflicts_to_inject,
        }
    }
}

impl EventStore for ConflictNTimesStore {
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.inner.read_stream(stream_id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let mut count = self.conflict_count.lock().await;
        if *count < self.conflicts_to_inject {
            // Inject conflict
            *count += 1;
            Err(EventStoreError::VersionConflict {
                stream_id: StreamId::try_new("conflict-test").expect("valid"),
                expected: StreamVersion::new(0),
                actual: StreamVersion::new(1),
            })
        } else {
            // Succeed normally
            self.inner.append_events(writes).await
        }
    }
}

#[tokio::test(start_paused = true)]
async fn custom_delay_caps_only_exponential_retries_even_when_the_base_overflows() {
    use eventcore::{BackoffStrategy, DelayMilliseconds};
    // Given two retries with an overflowing exponential base or a fixed delay
    let huge = BackoffStrategy::Exponential {
        base_ms: DelayMilliseconds::new(u64::MAX),
    };
    let fixed = BackoffStrategy::Fixed {
        delay_ms: DelayMilliseconds::new(19),
    };
    for snapshots in [false, true] {
        for (strategy, cap, expected) in [(huge, 7, 14), (huge, 0, 0), (fixed, 0, 38)] {
            let policy = RetryPolicy::new()
                .max_delay(DelayMilliseconds::new(cap))
                .backoff_strategy(strategy);
            let command = TestCommand {
                stream_id: test_stream_id(),
                snapshots,
            };
            // When two attempts conflict
            let start = tokio::time::Instant::now();
            let response = execute(ConflictNTimesStore::new(2), command, policy)
                .await
                .unwrap();
            // Then each retry sleeps for the adjusted delay, even without a metrics hook
            assert_eq!(response.attempts(), 3);
            assert_eq!(start.elapsed().as_millis(), expected);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_zero_delay_still_stops_at_the_retry_limit() {
    for snapshots in [false, true] {
        // Given two conflicts but only one retry
        let store = ConflictNTimesStore::new(2);
        let policy = RetryPolicy::new()
            .max_retries(1)
            .max_delay(eventcore::DelayMilliseconds::new(0));
        let command = TestCommand {
            stream_id: test_stream_id(),
            snapshots,
        };
        // When the retry is immediate
        let result = execute(&store, command, policy).await;
        // Then the second conflict still ends the command
        assert!(matches!(result, Err(CommandError::ConcurrencyError(1))));
        assert_eq!(*store.conflict_count.lock().await, 2);
    }
}

struct Delays(Arc<Mutex<Vec<u64>>>);
impl MetricsHook for Delays {
    fn on_retry_attempt(&self, ctx: &RetryContext) {
        self.0.lock().unwrap().push(ctx.delay_ms.into_inner());
    }
}

#[tokio::test(start_paused = true)]
async fn fixed_jitter_reports_the_actual_sleep_without_exponential_growth_or_cap() {
    use eventcore::{BackoffStrategy, DelayMilliseconds};
    for snapshots in [false, true] {
        // Given a fixed base with jitter enabled and a zero exponential cap.
        let delays = Delays(Default::default());
        let recorded = delays.0.clone();
        let policy = RetryPolicy::new()
            .fixed_jitter(true)
            .backoff_strategy(BackoffStrategy::Fixed {
                delay_ms: DelayMilliseconds::new(100),
            })
            .max_delay(DelayMilliseconds::new(0))
            .with_metrics_hook(delays);
        let command = TestCommand {
            stream_id: test_stream_id(),
            snapshots,
        };
        // When all four retries are needed.
        let start = tokio::time::Instant::now();
        let _ = execute(ConflictNTimesStore::new(4), command, policy)
            .await
            .unwrap();
        // Then every reported wait stays within 20% of the same base.
        let waits = recorded.lock().unwrap();
        assert_eq!(waits.len(), 4);
        assert!(waits.iter().all(|ms| (80..=120).contains(ms)));
        assert_eq!(
            start.elapsed().as_millis(),
            u128::from(waits.iter().sum::<u64>())
        );
    }
}

#[tokio::test(start_paused = true)]
async fn exponential_retries_stop_growing_after_five_seconds() {
    for snapshots in [false, true] {
        // Given twenty conflicts and enough retries to recover
        let delays = Delays(Default::default());
        let captured = delays.0.clone();
        let policy = RetryPolicy::new().max_retries(20).with_metrics_hook(delays);
        let command = TestCommand {
            stream_id: test_stream_id(),
            snapshots,
        };

        // When the clock advances through the retries
        let start = tokio::time::Instant::now();
        let response = execute(ConflictNTimesStore::new(20), command, policy)
            .await
            .unwrap();

        // Then both the reported and actual delays are bounded, including jitter
        assert_eq!(response.attempts(), 21);
        let recorded = captured.lock().unwrap();
        assert_eq!(recorded.len(), 20);
        assert!(recorded.iter().all(|&ms| ms <= 5000));
        assert_eq!(&recorded[10..], &[5000; 10]);
        assert_eq!(
            start.elapsed().as_millis(),
            u128::from(recorded.iter().sum::<u64>())
        );
    }
}

/// Integration test: Verify MetricsHook receives correct RetryContext values.
///
/// This test validates that the retry attempt counter is correctly calculated
/// and passed to the metrics hook. Mutation testing found that changing
/// `attempt + 1` to `attempt * 1` was not caught, so this test specifically
/// verifies the attempt values are 1, 2, 3, etc.
#[tokio::test]
async fn metrics_hook_receives_correct_attempt_numbers() {
    // Given: A metrics hook that captures all RetryContext values
    struct ContextCapturingHook {
        contexts: Arc<Mutex<Vec<RetryContext>>>,
    }

    impl MetricsHook for ContextCapturingHook {
        fn on_retry_attempt(&self, ctx: &RetryContext) {
            self.contexts.lock().unwrap().push(ctx.clone());
        }
    }

    let captured_contexts = Arc::new(Mutex::new(Vec::new()));
    let hook = ContextCapturingHook {
        contexts: Arc::clone(&captured_contexts),
    };

    // And: A retry policy allowing up to 4 retries
    let policy = RetryPolicy::new().max_retries(4).with_metrics_hook(hook);

    // And: Event store that conflicts 3 times before succeeding
    let store = ConflictNTimesStore::new(3);

    // And: A test command
    let stream_id = test_stream_id();
    let command = TestCommand {
        stream_id: stream_id.clone(),
        snapshots: false,
    };

    // When: Execute command that will retry 3 times
    let result = execute(&store, command, policy).await;

    // Then: Command succeeds after retries
    assert!(result.is_ok(), "command should succeed after 3 retries");

    // And: Metrics hook captured exactly 3 retry contexts
    let contexts = captured_contexts.lock().unwrap();
    assert_eq!(contexts.len(), 3, "should have captured 3 retry contexts");

    // And: First retry has attempt=1
    assert_eq!(
        contexts[0].attempt,
        eventcore::AttemptNumber::new(std::num::NonZeroU32::new(1).expect("1 is non-zero")),
        "first retry should have attempt=1"
    );

    // And: Second retry has attempt=2
    assert_eq!(
        contexts[1].attempt,
        eventcore::AttemptNumber::new(std::num::NonZeroU32::new(2).expect("2 is non-zero")),
        "second retry should have attempt=2"
    );

    // And: Third retry has attempt=3
    assert_eq!(
        contexts[2].attempt,
        eventcore::AttemptNumber::new(std::num::NonZeroU32::new(3).expect("3 is non-zero")),
        "third retry should have attempt=3"
    );

    // And: All retries reference the declared streams
    assert_eq!(contexts[0].streams, vec![stream_id.clone()]);
    assert_eq!(contexts[1].streams, vec![stream_id.clone()]);
    assert_eq!(contexts[2].streams, vec![stream_id]);

    // And: All retries have non-zero delay_ms (exponential backoff applied)
    assert!(
        contexts[0].delay_ms > eventcore::DelayMilliseconds::new(0),
        "first retry should have delay"
    );
    assert!(
        contexts[1].delay_ms > eventcore::DelayMilliseconds::new(0),
        "second retry should have delay"
    );
    assert!(
        contexts[2].delay_ms > eventcore::DelayMilliseconds::new(0),
        "third retry should have delay"
    );

    // Note: We do NOT assert exponential backoff progression here because:
    // 1. Jitter (±20%) makes this assertion flaky - worst case is delay1=12ms, delay2=16ms
    //    giving ratio of 1.33x which fails a 1.6x threshold
    // 2. Exponential backoff arithmetic is thoroughly tested in unit tests (jitter_tests module)
    // 3. This integration test's purpose is to verify MetricsHook receives correct RetryContext,
    //    not to re-test jitter arithmetic
    //
    // The fact that delay_ms > 0 confirms backoff is being calculated and passed through.
}
