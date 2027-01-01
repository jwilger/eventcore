//! Integration tests for ADR-0037: ProjectionConfig via free function
//!
//! Scenario: run_projection with default config processes events
//! - Given a backend with seeded events
//! - When run_projection(projector, &backend, ProjectionConfig::default()) is called
//! - Then all events are processed
//!
//! Scenario: a continuous run catches up, then backs off
//! - Given a full page followed by a short page
//! - When the projector follows the store
//! - Then only short and empty pages incur their respective waits
//!
//! Scenario: event_retry_max_attempts_limits_retries_via_config
//! - Given a projector that always fails and returns FailureStrategy::Retry
//! - And config with event_retry_max_attempts(2)
//! - When events are seeded and run_projection is called
//! - Then projection fails with ProjectionError after exhausting retries
//!
//! Scenario: max_consecutive_poll_failures_stops_projection_via_config
//! - Given a backend that always fails on read_events
//! - And config with continuous mode and max_consecutive_poll_failures(3)
//! - When run_projection is called
//! - Then projection stops after consecutive poll failures with ProjectionError

use eventcore::{
    Event, FailureContext, FailureStrategy, ProjectionConfig, ProjectionError, Projector, StreamId,
    StreamPosition, run_projection,
};
use eventcore_memory::{InMemoryCheckpointStore, InMemoryEventStore, InMemoryProjectorCoordinator};
use eventcore_types::{
    BackoffMultiplier, CheckpointStore, EventFilter, EventPage, EventReader, EventStore,
    MaxConsecutiveFailures, MaxRetryAttempts, ProjectorCoordinator, StreamVersion, StreamWrites,
};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// A simple event type for testing projections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CounterIncremented {
    counter_id: StreamId,
}

impl Event for CounterIncremented {
    fn stream_id(&self) -> &StreamId {
        &self.counter_id
    }

    fn event_type_name() -> &'static str {
        "CounterIncremented"
    }
}

/// Minimal projector that counts events.
struct EventCounterProjector {
    count: Arc<AtomicUsize>,
}

impl EventCounterProjector {
    fn new(count: Arc<AtomicUsize>) -> Self {
        Self { count }
    }
}

impl Projector for EventCounterProjector {
    type Event = CounterIncremented;
    type Error = std::convert::Infallible;
    type Context = ();

    fn apply(
        &mut self,
        _event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        let _ = self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn name(&self) -> &str {
        "event-counter"
    }
}

/// Combined backend implementing all required traits for run_projection.
struct TestBackend {
    event_store: InMemoryEventStore,
    checkpoint_store: InMemoryCheckpointStore,
    coordinator: InMemoryProjectorCoordinator,
    reads: std::sync::Mutex<Vec<tokio::time::Instant>>,
    loads: AtomicUsize,
    expire_on_read: bool,
    expires_at: Option<tokio::time::Instant>,
    expired: std::sync::atomic::AtomicBool,
}

impl TestBackend {
    fn new() -> Self {
        Self {
            event_store: InMemoryEventStore::new(),
            checkpoint_store: InMemoryCheckpointStore::new(),
            coordinator: InMemoryProjectorCoordinator::new(),
            reads: Default::default(),
            loads: AtomicUsize::new(0),
            expire_on_read: false,
            expires_at: None,
            expired: false.into(),
        }
    }
}

impl EventReader for TestBackend {
    type Error = eventcore_types::EventStoreError;

    async fn read_events<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        self.reads
            .lock()
            .expect("read log")
            .push(tokio::time::Instant::now());
        let rows = self.event_store.read_events(filter, page).await?;
        if self.expire_on_read {
            self.expired.store(true, Ordering::SeqCst);
        }
        Ok(rows)
    }
}

impl CheckpointStore for TestBackend {
    type Error = eventcore_memory::InMemoryCheckpointError;

    fn load(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Option<StreamPosition>, Self::Error>> + Send {
        let _ = self.loads.fetch_add(1, Ordering::SeqCst);
        self.checkpoint_store.load(name)
    }

    fn save(
        &self,
        name: &str,
        position: StreamPosition,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.checkpoint_store.save(name, position)
    }
}

impl ProjectorCoordinator for TestBackend {
    type Error = eventcore_memory::InMemoryCoordinationError;
    type Guard = eventcore_memory::InMemoryCoordinationGuard;

    fn is_contention(error: &Self::Error) -> bool {
        InMemoryProjectorCoordinator::is_contention(error)
    }

    async fn check_leadership(&self, _: &mut Self::Guard) -> Result<(), Self::Error> {
        if self.expired.load(Ordering::SeqCst)
            || self
                .expires_at
                .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            return Err(Self::Error::LockPoisoned {
                message: "lost test lock".into(),
            });
        }
        Ok(())
    }

    fn try_acquire(
        &self,
        subscription_name: &str,
    ) -> impl Future<Output = Result<Self::Guard, Self::Error>> + Send {
        self.coordinator.try_acquire(subscription_name)
    }
}

impl EventStore for TestBackend {
    fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> impl Future<
        Output = Result<eventcore_types::EventStream<E>, eventcore_types::EventStoreError>,
    > + Send {
        self.event_store.read_stream(stream_id)
    }

    fn append_events(
        &self,
        writes: StreamWrites,
    ) -> impl Future<
        Output = Result<eventcore_types::EventStreamSlice, eventcore_types::EventStoreError>,
    > + Send {
        self.event_store.append_events(writes)
    }
}

#[tokio::test]
async fn run_projection_with_default_config_processes_events() {
    // Given: A backend with seeded events
    let backend = TestBackend::new();
    let counter_id = StreamId::try_new("counter-1").expect("valid stream id");

    // Seed two events into the store
    let event1 = CounterIncremented {
        counter_id: counter_id.clone(),
    };
    let writes1 = StreamWrites::new()
        .register_stream(counter_id.clone(), StreamVersion::new(0))
        .expect("register stream")
        .append(event1)
        .expect("append event");
    let _ = backend
        .event_store
        .append_events(writes1)
        .await
        .expect("append to succeed");

    let event2 = CounterIncremented {
        counter_id: counter_id.clone(),
    };
    let writes2 = StreamWrites::new()
        .register_stream(counter_id.clone(), StreamVersion::new(1))
        .expect("register stream")
        .append(event2)
        .expect("append event");
    let _ = backend
        .event_store
        .append_events(writes2)
        .await
        .expect("second append to succeed");

    // And: A minimal projector that counts events
    let event_count = Arc::new(AtomicUsize::new(0));
    let projector = EventCounterProjector::new(event_count.clone());

    // When: run_projection is called with default config
    let config = ProjectionConfig::default();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        run_projection(projector, &backend, config),
    )
    .await
    .expect("should complete within timeout");

    // Then: All events are processed (same behavior as run_projection)
    assert!(result.is_ok(), "run_projection should succeed");
    assert_eq!(
        event_count.load(Ordering::SeqCst),
        2,
        "projector should have processed both events"
    );
}

#[tokio::test(start_paused = true)]
async fn empty_replay_requires_leadership_but_neither_reads_nor_clears_progress() {
    // Given a saved position, an empty store and another leader
    let backend = TestBackend::new();
    let old = StreamPosition::new(uuid::Uuid::now_v7());
    let projector = || EventCounterProjector::new(Arc::default());
    let name = projector().name().to_owned();
    backend.save(&name, old).await.expect("prior checkpoint");
    let guard = backend.try_acquire(&name).await.expect("first leader");
    let replay = || {
        run_projection(
            projector(),
            &backend,
            ProjectionConfig::default().continuous().from_beginning(),
        )
    };

    // When a second runner tries to rebuild, it still has to wait for leadership
    assert!(matches!(
        replay().await,
        Err(ProjectionError::LeadershipBusy { .. })
    ));
    drop(guard);
    let _ = tokio::time::timeout(Duration::from_millis(50), replay())
        .await
        .expect_err("continuous replay");

    // Then the leader polled without loading or deleting the saved checkpoint
    assert_eq!(backend.reads.lock().expect("read log").len(), 1);
    assert_eq!(backend.loads.load(Ordering::SeqCst), 0);
    assert_eq!(backend.load(&name).await.expect("checkpoint"), Some(old));
}

#[tokio::test(start_paused = true)]
async fn continuous_mode_processes_events_added_after_start() {
    // Given: A backend with no events initially
    // Leak the backend so it can be shared across the spawn boundary.
    let backend: &'static TestBackend = Box::leak(Box::new(TestBackend::new()));

    // And: A projector configured with ProjectionConfig::default().continuous()
    let event_count = Arc::new(AtomicUsize::new(0));
    let projector = EventCounterProjector::new(event_count.clone());
    let config = ProjectionConfig::default().continuous();

    // When: run_projection is spawned in a background task
    let task = tokio::spawn(async move { run_projection(projector, backend, config).await });

    // And: An event is appended to the store after a short delay
    tokio::time::sleep(Duration::from_millis(200)).await;
    let counter_id = StreamId::try_new("counter-1").expect("valid stream id");
    let event = CounterIncremented {
        counter_id: counter_id.clone(),
    };
    let writes = StreamWrites::new()
        .register_stream(counter_id.clone(), StreamVersion::new(0))
        .expect("register stream")
        .append(event)
        .expect("append event");
    let _ = backend
        .event_store
        .append_events(writes)
        .await
        .expect("append to succeed");

    // Then: The projector processes the new event
    tokio::time::sleep(Duration::from_secs(1)).await;
    let count = event_count.load(Ordering::SeqCst);

    // And: The projection can be cancelled
    task.abort();
    let _ = task.await;

    assert_eq!(
        count, 1,
        "projector should have processed the event added after start"
    );
}

// === TDD Cycle 3: Configurable Poll Interval ===

#[tokio::test(start_paused = true)]
async fn an_idle_projector_polls_once_a_second_by_default() {
    // Given an empty store and a continuous projection
    let backend = TestBackend::new();
    let projector = EventCounterProjector::new(Arc::default());
    let start = tokio::time::Instant::now();

    // When just over two seconds elapse
    let run = run_projection(
        projector,
        &backend,
        ProjectionConfig::default().continuous(),
    );
    let _ = tokio::time::timeout(Duration::from_millis(2050), run)
        .await
        .expect_err("still running");

    // Then one initial poll and two idle waits have completed
    let reads = backend.reads.lock().expect("read log");
    assert_eq!(reads.len(), 3);
    assert_eq!(reads[0], start);
    assert!(
        reads
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= Duration::from_secs(1))
    );
}

#[tokio::test(start_paused = true)]
async fn continuous_catch_up_waits_only_after_short_and_empty_pages() {
    // Given a full page and 999 more events
    let backend = TestBackend::new();
    let id = StreamId::try_new("counter-1").expect("valid stream id");
    let mut writes = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(0))
        .expect("registered");
    for _ in 0..1999 {
        writes = writes
            .append(CounterIncremented {
                counter_id: id.clone(),
            })
            .expect("event");
    }
    let _ = backend.append_events(writes).await.expect("history");
    let count = Arc::new(AtomicUsize::new(0));
    let config = ProjectionConfig::default()
        .continuous()
        .poll_interval(Duration::from_millis(50))
        .empty_poll_backoff(Duration::from_millis(200));

    // When there is time for one short-page wait and one empty-page wait
    let run = run_projection(EventCounterProjector::new(count.clone()), &backend, config);
    tokio::pin!(run);
    // Even with immediately ready storage, a sibling can run between pages.
    tokio::select! {
        biased;
        result = &mut run => panic!("unexpected completion: {result:?}"),
        () = std::future::ready(()) => assert_eq!(count.load(Ordering::SeqCst), 1000),
    }
    let _ = tokio::time::timeout(Duration::from_millis(275), run)
        .await
        .expect_err("still running");

    // Then catch-up was immediate and the idle wait replaces the short-page wait
    assert_eq!(count.load(Ordering::SeqCst), 1999);
    let reads = backend.reads.lock().expect("read log");
    assert_eq!(reads.len(), 4);
    assert_eq!(reads[0], reads[1]);
    assert!(reads[2] - reads[1] >= Duration::from_millis(50));
    assert!(reads[3] - reads[2] >= Duration::from_millis(200));
}

// === TDD Cycle 4: Configurable Event Retry ===

/// Projector that always fails on apply() and always returns Retry from on_error().
/// This forces the runner's EventRetryConfig to handle retry limit enforcement.
struct AlwaysFailRetryProjector {
    apply_count: Arc<AtomicUsize>,
}

impl AlwaysFailRetryProjector {
    fn new(apply_count: Arc<AtomicUsize>) -> Self {
        Self { apply_count }
    }
}

impl Projector for AlwaysFailRetryProjector {
    type Event = CounterIncremented;
    type Error = String;
    type Context = ();

    fn apply(
        &mut self,
        _event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        let _ = self.apply_count.fetch_add(1, Ordering::SeqCst);
        Err("always-fail".to_string())
    }

    fn name(&self) -> &str {
        "always-fail-retry"
    }

    fn on_error(&mut self, _ctx: FailureContext<'_, Self::Error>) -> FailureStrategy {
        FailureStrategy::Retry
    }
}

#[tokio::test(start_paused = true)]
async fn leadership_loss_during_read_or_retry_sleep_stops_before_the_next_apply() {
    use std::error::Error;

    for expire_on_read in [true, false] {
        // Given one event and a lock lost during the read or halfway through backoff,
        let backend = TestBackend {
            expire_on_read,
            expires_at: (!expire_on_read)
                .then(|| tokio::time::Instant::now() + Duration::from_millis(50)),
            ..TestBackend::new()
        };
        let counter_id = StreamId::try_new("counter-1").unwrap();
        let writes = StreamWrites::new()
            .register_stream(counter_id.clone(), StreamVersion::new(0))
            .unwrap()
            .append(CounterIncremented { counter_id })
            .unwrap();
        let _ = backend.append_events(writes).await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));

        // When every application requests a retry after 100 ms,
        let error = run_projection(
            AlwaysFailRetryProjector::new(calls.clone()),
            &backend,
            ProjectionConfig::default().event_retry_delay(Duration::from_millis(100)),
        )
        .await
        .unwrap_err();

        // Then no callback starts after expiry, and the original cause is inspectable.
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(!expire_on_read));
        assert!(matches!(error, ProjectionError::LeadershipLost(_)));
        assert!(
            matches!(error.source().and_then(|e| e.downcast_ref::<eventcore_memory::InMemoryCoordinationError>()),
            Some(eventcore_memory::InMemoryCoordinationError::LockPoisoned { message }) if message == "lost test lock")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn event_retry_max_attempts_limits_retries_via_config() {
    // Given: A backend with one seeded event
    let backend = TestBackend::new();
    let counter_id = StreamId::try_new("counter-1").expect("valid stream id");
    let event = CounterIncremented {
        counter_id: counter_id.clone(),
    };
    let writes = StreamWrites::new()
        .register_stream(counter_id.clone(), StreamVersion::new(0))
        .expect("register stream")
        .append(event)
        .expect("append event");
    let _ = backend
        .event_store
        .append_events(writes)
        .await
        .expect("append to succeed");

    // And: A projector that always fails and always returns Retry
    let apply_count = Arc::new(AtomicUsize::new(0));
    let projector = AlwaysFailRetryProjector::new(apply_count.clone());

    // And: two retries after 100 ms and 300 ms, with no wall-clock sleeps
    let config = ProjectionConfig::default()
        .event_retry_max_attempts(MaxRetryAttempts::new(2))
        .event_retry_delay(Duration::from_millis(100))
        .event_retry_backoff_multiplier(
            BackoffMultiplier::try_new(3.0).expect("valid backoff multiplier"),
        )
        .event_retry_max_delay(Duration::from_millis(500));

    // When: run_projection is called
    let start = tokio::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_projection(projector, &backend, config),
    )
    .await
    .expect("should complete within timeout");

    // Then: the configured backoff elapsed (allow for timer tick rounding)
    assert!((400..=404).contains(&start.elapsed().as_millis()));
    let error = result.expect_err("exhausted retries").to_string();
    assert!(error.contains("always-fail-retry") && error.contains("\"always-fail\""));

    // And: apply() was called exactly 3 times (initial + 2 retries)
    let total_apply_calls = apply_count.load(Ordering::SeqCst);
    assert_eq!(
        total_apply_calls, 3,
        "apply() should be called 3 times: initial attempt + 2 retries"
    );
}

// === TDD Cycle 5: Poll Failure Recovery ===

/// Error type for the always-failing backend.
#[derive(Debug, Clone)]
struct AlwaysFailReadError(String);

impl std::fmt::Display for AlwaysFailReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for AlwaysFailReadError {}

/// A backend that always fails on read_events but works for checkpoints and coordination.
struct FailingReadTestBackend {
    checkpoint_store: InMemoryCheckpointStore,
    coordinator: InMemoryProjectorCoordinator,
}

impl FailingReadTestBackend {
    fn new() -> Self {
        Self {
            checkpoint_store: InMemoryCheckpointStore::new(),
            coordinator: InMemoryProjectorCoordinator::new(),
        }
    }
}

impl EventReader for FailingReadTestBackend {
    type Error = AlwaysFailReadError;

    async fn read_events<E: Event>(
        &self,
        _filter: EventFilter,
        _page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        Err(AlwaysFailReadError(
            "simulated database failure".to_string(),
        ))
    }
}

impl CheckpointStore for FailingReadTestBackend {
    type Error = eventcore_memory::InMemoryCheckpointError;

    fn load(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Option<StreamPosition>, Self::Error>> + Send {
        self.checkpoint_store.load(name)
    }

    fn save(
        &self,
        name: &str,
        position: StreamPosition,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.checkpoint_store.save(name, position)
    }
}

impl ProjectorCoordinator for FailingReadTestBackend {
    type Error = eventcore_memory::InMemoryCoordinationError;
    type Guard = eventcore_memory::InMemoryCoordinationGuard;

    fn try_acquire(
        &self,
        subscription_name: &str,
    ) -> impl Future<Output = Result<Self::Guard, Self::Error>> + Send {
        self.coordinator.try_acquire(subscription_name)
    }
}

#[tokio::test]
async fn max_consecutive_poll_failures_stops_projection_via_config() {
    // Given: A backend that always fails on read_events
    let backend = FailingReadTestBackend::new();

    // And: A normal projector (won't get to process anything since reads always fail)
    let event_count = Arc::new(AtomicUsize::new(0));
    let projector = EventCounterProjector::new(event_count.clone());

    // And: Config with continuous mode and max_consecutive_poll_failures = 3
    let config = ProjectionConfig::default()
        .continuous()
        .max_consecutive_poll_failures(MaxConsecutiveFailures::new(
            NonZeroU32::new(3).expect("3 is non-zero"),
        ))
        .poll_failure_backoff(Duration::from_millis(1));

    // When: run_projection is called
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_projection(projector, &backend, config),
    )
    .await
    .expect("should complete within timeout");

    // Then: The projection stops after consecutive poll failures with a ProjectionError
    assert!(
        result.is_err(),
        "projection should fail after max consecutive poll failures"
    );

    // And: No events were processed (reads always failed)
    assert_eq!(
        event_count.load(Ordering::SeqCst),
        0,
        "no events should have been processed since all reads failed"
    );
}

// ============================================================================
// Leadership coordination tests (migrated from projection_runner_test)
// ============================================================================

#[tokio::test]
async fn run_projection_names_the_busy_projector_when_lock_already_held() {
    // Given: A backend with leadership already held for the projector's subscription
    let backend = TestBackend::new();

    // Pre-acquire the lock to simulate another process holding leadership
    let _held_lock = backend
        .coordinator
        .try_acquire("event-counter")
        .await
        .expect("should acquire lock");

    // And: A projector that would use that same subscription name
    let event_count = Arc::new(AtomicUsize::new(0));
    let projector = EventCounterProjector::new(event_count);

    // When: run_projection is called
    let result = run_projection(projector, &backend, ProjectionConfig::default()).await;

    // Then: the caller can stand by without parsing the backend's message.
    assert!(
        matches!(result, Err(ProjectionError::LeadershipBusy { projector }) if projector == "event-counter")
    );
}

/// Integration test for ADR-029: Leadership guard held during event processing
///
/// Scenario: Leadership is maintained while run_projection processes events
/// - Given a backend with events to process
/// - And a projector that blocks during apply() to allow lock verification
/// - When run_projection is called and begins processing
/// - Then another attempt to acquire leadership for the same projector should fail
#[tokio::test]
async fn run_projection_holds_leadership_during_event_processing() {
    // Given: A shared backend that all tasks can access
    let backend = Arc::new(TestBackend::new());
    let counter_id = StreamId::try_new("counter-1").expect("valid stream id");

    // And: Seed an event into the store
    let event = CounterIncremented {
        counter_id: counter_id.clone(),
    };
    let writes = StreamWrites::new()
        .register_stream(counter_id.clone(), StreamVersion::new(0))
        .expect("register stream")
        .append(event)
        .expect("append event");
    let _ = backend
        .event_store
        .append_events(writes)
        .await
        .expect("append to succeed");

    // And: Synchronization primitives for coordinating with the projector
    let started = Arc::new(std::sync::Barrier::new(2));
    let can_finish = Arc::new(std::sync::Barrier::new(2));
    let projector = BlockingProjector::new(started.clone(), can_finish.clone());

    // When: run_projection is called in a separate thread (blocking projector needs real thread)
    let backend_clone = backend.clone();
    let projection_handle = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run_projection(
                projector,
                backend_clone.as_ref(),
                ProjectionConfig::default(),
            ))
    });

    // And: Wait for the projector to start processing (it's now holding the guard)
    let _ = started.wait();

    // Then: Another attempt to acquire leadership for the same projector should fail
    let second_acquire_result = backend.coordinator.try_acquire("blocking-projector").await;
    assert!(
        second_acquire_result.is_err(),
        "second attempt to acquire leadership should fail while first projection is processing"
    );

    // Cleanup: Allow the projector to finish and wait for the thread
    let _ = can_finish.wait();
    let _ = projection_handle.join();
}

/// Projector that blocks during apply() using barriers for synchronization.
struct BlockingProjector {
    started: Arc<std::sync::Barrier>,
    can_finish: Arc<std::sync::Barrier>,
}

impl BlockingProjector {
    fn new(started: Arc<std::sync::Barrier>, can_finish: Arc<std::sync::Barrier>) -> Self {
        Self {
            started,
            can_finish,
        }
    }
}

impl Projector for BlockingProjector {
    type Event = CounterIncremented;
    type Error = std::convert::Infallible;
    type Context = ();

    fn apply(
        &mut self,
        _event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        let _ = self.started.wait();
        let _ = self.can_finish.wait();
        Ok(())
    }

    fn name(&self) -> &str {
        "blocking-projector"
    }
}

/// Integration test for ADR-029: run_projection free function API
///
/// Scenario: Developer uses simplified run_projection API
/// - Given a projector implementing the Projector trait
/// - And a backend implementing EventReader + CheckpointStore + ProjectorCoordinator
/// - When run_projection is called with the projector and backend
/// - Then it should acquire leadership, process events, and manage checkpoints
#[tokio::test]
async fn run_projection_acquires_leadership_and_processes_events() {
    // Given: A backend implementing all required traits
    let backend = TestBackend::new();
    let counter_id = StreamId::try_new("counter-1").expect("valid stream id");

    // And: Seed one event into the store
    let event = CounterIncremented {
        counter_id: counter_id.clone(),
    };
    let writes = StreamWrites::new()
        .register_stream(counter_id.clone(), StreamVersion::new(0))
        .expect("register stream")
        .append(event)
        .expect("append event");
    let _ = backend
        .event_store
        .append_events(writes)
        .await
        .expect("append to succeed");

    // And: A minimal projector that counts events
    let event_count = Arc::new(AtomicUsize::new(0));
    let projector = EventCounterProjector::new(event_count.clone());

    // When: Developer calls run_projection with projector and backend
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        run_projection(projector, &backend, ProjectionConfig::default()),
    )
    .await
    .expect("run_projection should complete within timeout");

    // Then: run_projection succeeds
    assert!(result.is_ok(), "run_projection should succeed");

    // And: The event was processed
    assert_eq!(
        event_count.load(Ordering::SeqCst),
        1,
        "projector should have processed one event"
    );
}
