use super::*;
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{EventStoreError, EventStream, EventStreamSlice};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use std::sync::atomic::{AtomicBool, Ordering};

/// Test-specific event type for unit testing.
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

/// Mock command that tracks whether handle() was called.
///
/// This command uses an Arc<AtomicBool> to verify that execute()
/// actually invokes the command's handle() method.
struct MockCommand {
    stream_id: StreamId,
    handle_called: Arc<AtomicBool>,
}

impl CommandStreams for MockCommand {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.stream_id.clone())
    }
}

impl CommandLogic for MockCommand {
    type Event = TestEvent;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        self.handle_called.store(true, Ordering::SeqCst);
        Ok(NewEvents::default())
    }
}

/// Unit test: Verify execute() calls command.handle()
///
/// This test ensures that the execute() function actually invokes
/// the command's handle() method as part of the command execution workflow.
/// This is a fundamental requirement: commands must have their business
/// logic (handle method) executed.
#[tokio::test]
async fn test_execute_calls_command_handle() {
    // Given: An in-memory event store
    let store = InMemoryEventStore::new();

    // And: A mock command that tracks handle() calls
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let handle_called = Arc::new(AtomicBool::new(false));
    let command = MockCommand {
        stream_id,
        handle_called: Arc::clone(&handle_called),
    };

    // When: Developer executes the command
    let result = execute(&store, command, RetryPolicy::new()).await;

    // Then: Command execution succeeds
    assert!(result.is_ok(), "execute() should succeed");

    // And: The command's handle() method was called
    assert!(
        handle_called.load(Ordering::SeqCst),
        "execute() must call command.handle()"
    );
}

/// Test event type with a value field for state reconstruction testing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TestEventWithValue {
    stream_id: StreamId,
    value: i32,
}

impl Event for TestEventWithValue {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "TestEventWithValue"
    }
}

/// Test state that accumulates values from events.
#[derive(Default, Clone, Debug, PartialEq)]
struct TestState {
    value: i32,
}

/// Mock command that captures the state passed to handle() for inspection.
struct StateCapturingCommand {
    stream_id: StreamId,
    captured_state: Arc<std::sync::Mutex<Option<TestState>>>,
}

impl CommandStreams for StateCapturingCommand {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.stream_id.clone())
    }
}

impl CommandLogic for StateCapturingCommand {
    type Event = TestEventWithValue;
    type State = TestState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        state.value += event.value;
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        // Capture the state that was passed to handle()
        *self.captured_state.lock().unwrap() = Some(state);
        Ok(NewEvents::default())
    }
}

/// Unit test: Verify read_stream() failures propagate as EventStoreError.
///
/// This test ensures that when the event store's read_stream() operation
/// fails (e.g., network error, database unavailable), the error is correctly
/// classified as CommandError::EventStoreError rather than being incorrectly
/// mapped to CommandError::BusinessRuleViolation.
///
/// Storage failures are infrastructure concerns, not domain rule violations.
#[tokio::test]
async fn test_read_stream_failure_propagates_as_event_store_error() {
    // Given: A mock event store that fails on read_stream()
    struct FailingEventStore;

    impl EventStore for FailingEventStore {
        async fn read_stream<E: Event>(
            &self,
            _stream_id: StreamId,
        ) -> Result<EventStream<E>, EventStoreError> {
            Err(EventStoreError::VersionConflict {
                stream_id: _stream_id,
                expected: StreamVersion::new(0),
                actual: StreamVersion::new(1),
            })
        }

        async fn append_events(
            &self,
            _writes: StreamWrites,
        ) -> Result<EventStreamSlice, EventStoreError> {
            unimplemented!("Not needed for this test")
        }
    }

    let store = FailingEventStore;

    // And: A simple test command
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Developer executes the command with a failing store
    let result = execute(&store, command, RetryPolicy::new()).await;

    // Then: Execution fails with EventStoreError, not BusinessRuleViolation
    assert!(
        matches!(result, Err(CommandError::EventStoreError(_))),
        "read_stream() failure should propagate as CommandError::EventStoreError, got: {:?}",
        result
    );
}

/// Unit test: Verify execute() reconstructs state from existing events.
///
/// This test ensures that execute() reads existing events from the stream,
/// applies them via command.apply() to build the current state, and passes
/// that reconstructed state to command.handle().
///
/// This is critical for commands that make decisions based on prior state
/// (e.g., Withdraw checking balance from previous Deposit events).
#[tokio::test]
async fn test_execute_reconstructs_state_from_existing_events() {
    // Given: An event store with a pre-existing event in a stream
    let store = InMemoryEventStore::new();
    let stream_id = StreamId::try_new("account-123").expect("valid stream id");

    // And: Seed the stream with an initial event (value = 50)
    let seed_event = TestEventWithValue {
        stream_id: stream_id.clone(),
        value: 50,
    };
    let writes = StreamWrites::new()
        .register_stream(stream_id.clone(), StreamVersion::new(0))
        .and_then(|writes| writes.append(seed_event))
        .expect("seed append should succeed");
    let _ = store
        .append_events(writes)
        .await
        .expect("seed event to be stored");

    // And: A command that captures what state was passed to handle()
    let captured_state = Arc::new(std::sync::Mutex::new(None));
    let command = StateCapturingCommand {
        stream_id: stream_id.clone(),
        captured_state: captured_state.clone(),
    };

    // When: Developer executes the command
    let _ = execute(&store, command, RetryPolicy::new())
        .await
        .expect("command execution to succeed");

    // Then: handle() received reconstructed state (not default state)
    let final_state = captured_state.lock().unwrap().clone().unwrap();
    assert_eq!(
        final_state.value, 50,
        "execute() must reconstruct state from existing events before calling handle()"
    );
}

/// Integration test: Verify execute() automatically retries on version conflict.
///
/// This test ensures that when a command encounters a version conflict
/// (ConcurrencyError), execute() automatically retries the command and
/// succeeds transparently. The developer should never see the ConcurrencyError
/// for transient conflicts that can be resolved by retry.
///
/// This is critical for multi-user scenarios where concurrent commands may
/// conflict temporarily but can succeed on retry with updated state.
#[tokio::test]
#[tracing_test::traced_test]
async fn test_execute_retries_automatically_on_version_conflict() {
    // Given: An event store that injects exactly one version conflict
    use tokio::sync::Mutex;

    struct ConflictOnceStore {
        inner: InMemoryEventStore,
        conflict_injected: Arc<Mutex<bool>>,
    }

    impl EventStore for ConflictOnceStore {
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
            let mut injected = self.conflict_injected.lock().await;
            if !*injected {
                // First call: inject conflict
                *injected = true;
                Err(EventStoreError::VersionConflict {
                    stream_id: StreamId::try_new("conflict-test").expect("valid"),
                    expected: StreamVersion::new(0),
                    actual: StreamVersion::new(1),
                })
            } else {
                // Subsequent calls: succeed normally
                self.inner.append_events(writes).await
            }
        }
    }

    let store = ConflictOnceStore {
        inner: InMemoryEventStore::new(),
        conflict_injected: Arc::new(Mutex::new(false)),
    };

    // And: A simple test command
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Developer executes the command
    let result = execute(&store, command, RetryPolicy::new()).await;

    // Then: Command succeeds automatically (retry transparent to developer)
    assert!(
        result.is_ok(),
        "execute() should retry automatically and succeed, but got: {:?}",
        result
    );

    // And: Retry attempt should be logged with structured fields for observability
    assert!(
        logs_contain("attempt="),
        "logs should contain structured attempt field"
    );
    assert!(
        logs_contain("delay_ms="),
        "logs should contain structured delay_ms field"
    );
    assert!(
        logs_contain("streams="),
        "logs should contain structured streams field"
    );
}

/// Integration test: Verify execute() returns error after exhausting retries.
///
/// This test ensures that when a command encounters persistent version conflicts
/// (more conflicts than max retry attempts), execute() exhausts all retries and
/// returns a ConcurrencyError to the developer. This is the failure case where
/// automatic retry cannot resolve the conflict.
///
/// The developer should receive a clear ConcurrencyError indicating that retries
/// were attempted but all failed.
#[tokio::test]
async fn test_execute_returns_error_after_exhausting_retries() {
    // Given: An event store that ALWAYS fails with version conflicts
    let store = AlwaysConflictStore::new();

    // And: A simple test command
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Developer executes the command
    let result = execute(&store, command, RetryPolicy::new()).await;

    // Then: ConcurrencyError is returned (retries exhausted)
    assert!(
        matches!(result, Err(CommandError::ConcurrencyError(_))),
        "should return ConcurrencyError after exhausting retries, but got: {:?}",
        result
    );

    // And: Error message contains retry context
    let error = result.unwrap_err();
    if let CommandError::ConcurrencyError(_) = &error {
        let error_msg = error.to_string();
        assert_eq!(
            error_msg, "concurrency conflict after 4 retry attempts",
            "error message should clearly explain that retries were exhausted"
        );
    }
}

/// Integration test: Verify execute() respects custom retry policy max_retries.
///
/// This test ensures that library consumers can configure the maximum number
/// of retry attempts via a RetryPolicy parameter to execute(). The test verifies
/// that when a developer specifies max_retries=1 (not the default 4), execute()
/// respects this configuration and fails after exactly 1 retry (2 total attempts).
///
/// Tests that the retry policy configuration is respected by the executor,
/// verifying the most basic configuration parameter from the consumer's perspective.
#[tokio::test]
async fn test_execute_with_custom_retry_policy() {
    // Given: An event store that ALWAYS conflicts
    let store = AlwaysConflictStore::new();

    // And: A retry policy with max 1 retry (2 total attempts, not default 4 retries)
    let policy = RetryPolicy::new().max_retries(1);

    // And: A simple test command
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Developer executes with custom policy
    let result = execute(&store, command, policy).await;

    // Then: Fails after exactly 1 retry (2 total attempts)
    assert!(
        matches!(result, Err(CommandError::ConcurrencyError(1))),
        "should fail after exactly 1 retry as configured in policy, but got: {:?}",
        result
    );
}

/// Test helper: Event store that ALWAYS returns version conflicts.
///
/// This store simulates persistent conflicts where retry will never succeed.
/// Useful for testing retry exhaustion and error handling.
struct AlwaysConflictStore {
    inner: InMemoryEventStore,
}

impl AlwaysConflictStore {
    fn new() -> Self {
        Self {
            inner: InMemoryEventStore::new(),
        }
    }
}

impl EventStore for AlwaysConflictStore {
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        // Delegate to inner store for reading (returns empty stream)
        self.inner.read_stream(stream_id).await
    }

    async fn append_events(
        &self,
        _writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        // ALWAYS return VersionConflict - simulates persistent conflicts
        Err(EventStoreError::VersionConflict {
            stream_id: StreamId::try_new("always-conflict").expect("valid"),
            expected: StreamVersion::new(0),
            actual: StreamVersion::new(1),
        })
    }
}

/// Test helper: Event store that conflicts N times before succeeding.
///
/// This is a generalized version of ConflictOnceStore that allows testing
/// different retry scenarios by controlling exactly how many conflicts occur.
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
    async fn load_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        self.inner.load_command_state_snapshot(id).await
    }

    async fn save_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        self.inner.save_command_state_snapshot(id, snapshot).await
    }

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
                stream_id: StreamId::try_new("conflict-n-times").expect("valid"),
                expected: StreamVersion::new(0),
                actual: StreamVersion::new(1),
            })
        } else {
            // Succeed normally
            self.inner.append_events(writes).await
        }
    }
}

/// Integration test: Verify execute() uses fixed backoff delay (no exponential growth).
///
/// This test ensures that library consumers can configure a fixed delay between
/// retry attempts instead of the default exponential backoff. When a developer
/// specifies BackoffStrategy::Fixed with a 50ms delay, each retry should wait
/// exactly 50ms (not 10ms, 20ms, 40ms, etc. from exponential backoff).
///
/// This is critical for scenarios where predictable retry timing is more important
/// than exponential backoff (e.g., rate-limited APIs with known retry windows).
#[tokio::test]
async fn test_execute_with_fixed_backoff_strategy() {
    // Given: A retry policy with fixed 50ms backoff (not exponential)
    let policy = RetryPolicy::new()
        .max_retries(2)
        .backoff_strategy(BackoffStrategy::Fixed {
            delay_ms: DelayMilliseconds::new(50),
        });

    // And: An event store that conflicts twice then succeeds
    let store = ConflictNTimesStore::new(2);

    // And: A simple test command
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Developer executes with fixed backoff policy
    let start = std::time::Instant::now();
    let result = execute(&store, command, policy).await;
    let elapsed = start.elapsed();

    // Then: Command succeeds after 2 retries (3 total attempts)
    assert!(result.is_ok(), "command should succeed after 2 retries");

    // And: Total delay is ~100ms (2 retries × 50ms fixed)
    // Allow ±30ms tolerance for test timing variance
    assert!(
        elapsed.as_millis() >= 70 && elapsed.as_millis() <= 130,
        "expected ~100ms for 2 retries with 50ms fixed backoff, got {}ms",
        elapsed.as_millis()
    );
}

/// Integration test: Verify execute() disables retry when max_retries is zero.
///
/// This test ensures that library consumers can disable automatic retry entirely
/// by setting max_retries(0). This is useful in testing scenarios where developers
/// want immediate failure on ConcurrencyError without retry overhead.
///
/// When max_retries=0, execute() should return ConcurrencyError immediately on
/// the first conflict without attempting any retries or backoff delays.
#[tokio::test]
async fn test_execute_with_zero_max_retries_disables_retry() {
    // Given: A retry policy with max_retries set to 0 (no retry)
    let policy = RetryPolicy::new().max_retries(0);

    // And: An event store that ALWAYS conflicts
    let store = AlwaysConflictStore::new();

    // And: A simple test command
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Developer executes with zero max_retries
    let start = std::time::Instant::now();
    let result = execute(&store, command, policy).await;
    let elapsed = start.elapsed();

    // Then: Returns ConcurrencyError immediately (no retry attempts)
    assert!(
        matches!(result, Err(CommandError::ConcurrencyError(0))),
        "should return ConcurrencyError(0) for zero max_retries, but got: {:?}",
        result
    );

    // And: Executes quickly (no backoff delays)
    assert!(
        elapsed.as_millis() < 10,
        "expected <10ms for immediate failure, got {}ms",
        elapsed.as_millis()
    );
}

/// Integration test: Verify execute() emits comprehensive tracing spans and events.
///
/// This test ensures that execute() provides production-ready observability through
/// structured tracing. Operations teams need visibility into retry behavior, timing,
/// and success/failure outcomes for debugging and monitoring.
///
/// Tests tracing requirements for configurable retry policies:
/// - Execution span with structured fields (stream_id, command type)
/// - Retry warning events with structured fields (attempt, delay_ms)
/// - Success event when command completes
/// - Error event when retries exhausted
#[tokio::test]
#[tracing_test::traced_test]
async fn test_execute_emits_tracing_spans_and_events() {
    // Given: An event store that conflicts twice then succeeds
    let store = ConflictNTimesStore::new(2);

    // And: A retry policy that allows 3 retries (4 total attempts)
    let policy = RetryPolicy::new().max_retries(3);

    // And: A test command with identifiable stream
    let stream_id = StreamId::try_new("account-123").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Developer executes the command (will retry twice then succeed)
    let result = execute(&store, command, policy.clone()).await;

    // Then: Command succeeds after retries
    assert!(
        result.is_ok(),
        "command should succeed after 2 retries, got: {:?}",
        result
    );

    // And: The terminal event carries the completed span's context.
    assert!(logs_contain(":execute{"));
    assert!(logs_contain("command_type="));
    assert!(logs_contain(std::any::type_name::<MockCommand>()));
    assert!(logs_contain("declared_streams="));
    assert!(logs_contain("account-123"));
    assert!(logs_contain("attempts=3"));
    assert!(logs_contain("outcome=\"success\""));
    assert!(logs_contain("command execution succeeded"));
}

/// Integration test: Verify retry warnings include structured fields.
///
/// This test ensures retry warnings emit structured fields (attempt, delay_ms, stream_id)
/// instead of just formatted strings. Structured fields enable metrics systems and log
/// aggregation tools to extract machine-readable data for dashboards and alerts.
#[tokio::test]
#[tracing_test::traced_test]
async fn test_retry_warnings_include_structured_fields() {
    // Given: Event store that conflicts 2 times before succeeding
    let store = ConflictNTimesStore::new(2);

    // And: Policy allowing 3 retries
    let policy = RetryPolicy::new().max_retries(3);

    // And: A command with identifiable stream
    let stream_id = StreamId::try_new("test-stream-123").expect("valid stream id");
    let command = MockCommand {
        stream_id: stream_id.clone(),
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Execute command that will retry twice
    let result = execute(&store, command, policy).await;

    // Then: Command succeeds after retries
    assert!(result.is_ok(), "command should succeed after 2 retries");

    // And: Logs contain structured field data
    // Note: tracing-test shows fields as "key=value" in log output
    assert!(
        logs_contain("attempt="),
        "logs should contain attempt field"
    );
    assert!(
        logs_contain("delay_ms="),
        "logs should contain delay_ms field"
    );
    assert!(
        logs_contain("streams="),
        "logs should contain streams field"
    );
}

/// Integration test: Verify error event logged when retries exhausted.
///
/// This test ensures that when all retry attempts are exhausted, an error
/// event is logged with structured fields for debugging and monitoring.
#[tokio::test]
#[tracing_test::traced_test]
async fn test_error_event_when_retries_exhausted() {
    // Given: Event store that always conflicts
    let store = AlwaysConflictStore::new();

    // And: Policy allowing only 2 retries
    let policy = RetryPolicy::new().max_retries(2);

    // And: A test command
    let stream_id = StreamId::try_new("always-fails").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Execute command that will exhaust all retries
    let result = execute(&store, command, policy).await;

    // Then: Execution fails
    assert!(
        matches!(result, Err(CommandError::ConcurrencyError(2))),
        "should fail after exhausting retries"
    );

    // And: Error event was logged with structured fields
    assert!(logs_contain("command failed after exhausting retries"));
    assert!(logs_contain("outcome=\"exhausted\""));
    assert!(logs_contain("attempts=3"));
    assert!(
        logs_contain("ERROR"),
        "should log error event when retries exhausted"
    );
    assert!(
        logs_contain("max_retries="),
        "error event should include max_retries field"
    );
    assert!(
        logs_contain("streams="),
        "error event should include streams field"
    );
}

struct SnapshotCommand {
    declared: StreamId,
    related: StreamId,
}

impl CommandStreams for SnapshotCommand {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.declared.clone())
    }
}

impl StreamResolver<()> for SnapshotCommand {
    fn discover_related_streams(&self, (): &()) -> Vec<StreamId> {
        vec![self.related.clone()]
    }
}

impl CommandLogic for SnapshotCommand {
    type State = ();
    type Event = TestEvent;

    fn stream_resolver(&self) -> Option<&(dyn StreamResolver<()> + Sync)> {
        Some(self)
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        tracing::debug!("checking snapshot identity");
        Some(CommandStateSnapshotId::try_new("retry-test").unwrap())
    }

    fn serialize_command_state_snapshot(&self, (): &()) -> Result<serde_json::Value, CommandError> {
        Ok(serde_json::Value::Null)
    }

    fn deserialize_command_state_snapshot(&self, _: serde_json::Value) -> Result<(), CommandError> {
        Ok(())
    }

    fn apply(&self, (): (), _: &TestEvent) {}

    fn handle(&self, (): ()) -> Result<NewEvents<TestEvent>, CommandError> {
        Ok(NewEvents::default())
    }
}

#[tokio::test]
#[tracing_test::traced_test]
async fn snapshot_retries_report_every_stream_in_read_order() {
    // Given a conflict on a cold replay and a second on the saved snapshot
    struct Recorder(Arc<std::sync::Mutex<Vec<RetryContext>>>);
    impl MetricsHook for Recorder {
        fn on_retry_attempt(&self, ctx: &RetryContext) {
            self.0.lock().unwrap().push(ctx.clone());
        }
    }
    let store = ConflictNTimesStore::new(2);
    let declared = StreamId::try_new("z-declared").unwrap();
    let related = StreamId::try_new("a-discovered").unwrap();
    let mut writes = StreamWrites::new()
        .register_stream(declared.clone(), StreamVersion::new(0))
        .unwrap();
    for _ in 0..COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD {
        writes = writes
            .append(TestEvent {
                stream_id: declared.clone(),
            })
            .unwrap();
    }
    let _ = store.inner.append_events(writes).await.unwrap();
    let records = Arc::new(std::sync::Mutex::new(Vec::new()));
    let policy = RetryPolicy::new()
        .max_retries(2)
        .with_metrics_hook(Recorder(records.clone()))
        .backoff_strategy(BackoffStrategy::Fixed {
            delay_ms: DelayMilliseconds::new(3),
        });
    let command = SnapshotCommand {
        declared: declared.clone(),
        related: related.clone(),
    };
    let id = CommandStateSnapshotId::try_new("retry-test").unwrap();

    // When the command finally commits
    let response = execute(&store, command, policy).await.unwrap();

    // Then both retries include the dynamic read, not just the declaration.
    assert_eq!(response.attempts(), 3);
    assert!(
        store
            .inner
            .load_command_state_snapshot(id)
            .await
            .unwrap()
            .is_some()
    );
    let records = records.lock().unwrap();
    assert_eq!(records.len(), 2);
    for (index, context) in records.iter().enumerate() {
        assert_eq!(context.streams, [declared.clone(), related.clone()]);
        assert_eq!(context.attempt.into_inner().get(), index as u32 + 1);
        assert_eq!(context.delay_ms.into_inner(), 3);
    }
    logs_assert(|lines| {
        let identities: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("checking snapshot identity"))
            .collect();
        if identities.len() != 1 || !identities[0].contains(":execute{") {
            return Err(format!(
                "expected one snapshot lookup in the execution span: {identities:?}"
            ));
        }
        let warnings: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("retrying command after concurrency conflict"))
            .collect();
        if warnings.len() == 2
            && warnings
                .iter()
                .all(|line| line.contains("a-discovered") && line.contains("delay_ms=3"))
        {
            Ok(())
        } else {
            Err(format!(
                "expected both retries with discovered streams: {warnings:?}"
            ))
        }
    });
    assert!(logs_contain("command execution succeeded"));
    assert!(logs_contain("outcome=\"success\""));
    assert!(logs_contain("attempts=3"));
}

#[tokio::test]
#[tracing_test::traced_test]
async fn snapshot_conflicts_log_exhaustion_without_a_spurious_success() {
    // Given a snapshot command with no retries left
    let command = SnapshotCommand {
        declared: StreamId::try_new("first").unwrap(),
        related: StreamId::try_new("discovered-on-failure").unwrap(),
    };
    // When the append conflicts, then only the terminal error is reported.
    let result = execute(
        AlwaysConflictStore::new(),
        command,
        RetryPolicy::new().max_retries(0),
    )
    .await;
    assert!(matches!(result, Err(CommandError::ConcurrencyError(0))));
    assert!(logs_contain("command failed after exhausting retries"));
    assert!(logs_contain("outcome=\"exhausted\""));
    assert!(logs_contain("attempts=1"));
    assert!(logs_contain(
        "declared_streams=StreamDeclarations { streams: [StreamId(\"first\")] }"
    ));
    assert!(logs_contain("max_retries=0"));
    assert!(logs_contain("discovered-on-failure"));
    assert!(!logs_contain("retrying command"));
    assert!(!logs_contain("command execution succeeded"));
}

/// Integration test: Verify metrics hook receives retry lifecycle events.
///
/// This test ensures that library consumers can integrate with metrics systems
/// like Prometheus by implementing a MetricsHook trait. The hook should receive
/// callbacks at key retry lifecycle points (attempt, success, failure) with
/// structured context data.
///
/// This enables operations teams to track retry rates, failure rates, and
/// backoff delays in dashboards and alerts separate from tracing logs.
#[tokio::test]
async fn test_metrics_hook_called_during_retry() {
    // Given: A mock metrics hook that counts retry attempts
    use std::sync::atomic::AtomicUsize;

    struct MockMetricsHook {
        retry_count: Arc<AtomicUsize>,
    }

    impl MetricsHook for MockMetricsHook {
        fn on_retry_attempt(&self, _ctx: &RetryContext) {
            let _ = self.retry_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    let retry_count = Arc::new(AtomicUsize::new(0));
    let hook = MockMetricsHook {
        retry_count: Arc::clone(&retry_count),
    };

    // And: A retry policy configured with the metrics hook
    let policy = RetryPolicy::new().max_retries(2).with_metrics_hook(hook);

    // And: Event store that conflicts once before succeeding
    let store = ConflictNTimesStore::new(1);

    // And: A test command
    let stream_id = StreamId::try_new("test-stream").expect("valid stream id");
    let command = MockCommand {
        stream_id,
        handle_called: Arc::new(AtomicBool::new(false)),
    };

    // When: Execute command that will retry once
    let result = execute(&store, command, policy).await;

    // Then: Command succeeds after one retry
    assert!(result.is_ok(), "command should succeed after retry");

    // And: Metrics hook was called exactly once for the retry attempt
    assert_eq!(
        retry_count.load(Ordering::SeqCst),
        1,
        "metrics hook should be called once for the single retry attempt"
    );
}

#[cfg(test)]
mod jitter_tests {
    use super::*;

    #[test]
    fn fixed_jitter_varies_the_same_base_on_every_retry_only_when_enabled() {
        let fixed = |ms| BackoffStrategy::Fixed {
            delay_ms: DelayMilliseconds::new(ms),
        };
        let policy = RetryPolicy::new()
            .backoff_strategy(fixed(100))
            .max_delay(DelayMilliseconds::new(0));
        assert_eq!(
            policy
                .retry_delay_with(0, || panic!("no jitter by default"))
                .into_inner(),
            100
        );
        let policy = policy.fixed_jitter(true);
        for attempt in [0, 7, u32::MAX] {
            for (draw, expected) in [(0.0, 80), (0.5, 100), (1.0, 120)] {
                assert_eq!(
                    policy.retry_delay_with(attempt, || draw).into_inner(),
                    expected
                );
            }
        }
        assert_eq!(
            policy
                .clone()
                .backoff_strategy(fixed(0))
                .retry_delay_with(1, || 1.0)
                .into_inner(),
            0
        );
        assert_eq!(
            policy
                .clone()
                .backoff_strategy(fixed(u64::MAX))
                .retry_delay_with(1, || 1.0)
                .into_inner(),
            u64::MAX
        );
        assert_eq!(
            policy
                .fixed_jitter(false)
                .retry_delay_with(1, || panic!("jitter disabled"))
                .into_inner(),
            100
        );
    }

    /// Unit test: Verify minimum jitter factor calculation (0.8).
    ///
    /// When random_value = 0.0, the formula should produce:
    /// 1.0 + (0.0 - 0.5) * 0.4 = 1.0 + (-0.5 * 0.4) = 1.0 - 0.2 = 0.8
    #[test]
    fn test_calculate_jitter_factor_minimum() {
        let result = calculate_jitter_factor(0.0);
        assert_eq!(result, 0.8);
    }

    /// Unit test: Verify no jitter factor (1.0).
    ///
    /// When random_value = 0.5, the formula should produce:
    /// 1.0 + (0.5 - 0.5) * 0.4 = 1.0 + 0.0 = 1.0
    #[test]
    fn test_calculate_jitter_factor_no_jitter() {
        let result = calculate_jitter_factor(0.5);
        assert_eq!(result, 1.0);
    }

    /// Unit test: Verify maximum jitter factor calculation (1.2).
    ///
    /// When random_value = 1.0, the formula should produce:
    /// 1.0 + (1.0 - 0.5) * 0.4 = 1.0 + (0.5 * 0.4) = 1.0 + 0.2 = 1.2
    #[test]
    fn test_calculate_jitter_factor_maximum() {
        let result = calculate_jitter_factor(1.0);
        assert_eq!(result, 1.2);
    }

    /// Unit test: Verify minimum jitter application (80% of base).
    ///
    /// When base_delay = 100 and jitter_factor = 0.8:
    /// 100 * 0.8 = 80
    #[test]
    fn test_apply_jitter_minimum() {
        let result = apply_jitter(100, 0.8);
        assert_eq!(result, 80);
    }

    /// Unit test: Verify no jitter application (100% of base).
    ///
    /// When base_delay = 100 and jitter_factor = 1.0:
    /// 100 * 1.0 = 100
    #[test]
    fn test_apply_jitter_no_jitter() {
        let result = apply_jitter(100, 1.0);
        assert_eq!(result, 100);
    }

    /// Unit test: Verify maximum jitter application (120% of base).
    ///
    /// When base_delay = 100 and jitter_factor = 1.2:
    /// 100 * 1.2 = 120
    #[test]
    fn test_apply_jitter_maximum() {
        let result = apply_jitter(100, 1.2);
        assert_eq!(result, 120);
    }

    /// Unit test: Verify zero base delay handling.
    ///
    /// When base_delay = 0, regardless of jitter_factor:
    /// 0 * 1.0 = 0
    #[test]
    fn test_apply_jitter_zero_base_delay() {
        let result = apply_jitter(0, 1.0);
        assert_eq!(result, 0);
    }

    /// Unit test: Verify large value jitter application.
    ///
    /// When base_delay = 10000 and jitter_factor = 1.1:
    /// 10000 * 1.1 = 11000
    #[test]
    fn test_apply_jitter_large_values() {
        let result = apply_jitter(10000, 1.1);
        assert_eq!(result, 11000);
    }
}
