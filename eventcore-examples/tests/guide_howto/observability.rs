//! Examples for `how-to/observability.md`.
//!
//! The counters here are plain atomics so the example has no metrics
//! dependency. In a service they would be counters and histograms from
//! whichever metrics library it uses.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use eventcore::{
    BackoffStrategy, CommandError, CommandLogic, DelayMilliseconds, Event, ExecutionResponse,
    MetricsHook, ProjectionConfig, RetryContext, RetryPolicy, StreamId, execute, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::DeterministicConflictStore;
use eventcore_types::{
    BatchSize, CheckpointStore, EventFilter, EventPage, EventReader, EventStore, StreamVersion,
    StreamWrites,
};
use serde::{Deserialize, Serialize};

use crate::library::{CatalogProjector, LibraryEvent};
use crate::support::{acquire, copy_stream, join, lend, lend_copy, member_stream};

// ANCHOR: metrics
/// Counters for command execution, shared between the retry hook and the
/// wrapper around `execute`.
#[derive(Debug, Default)]
pub(crate) struct CommandMetrics {
    committed: AtomicU64,
    refused: AtomicU64,
    retries: AtomicU64,
    retries_exhausted: AtomicU64,
    store_errors: AtomicU64,
}
// ANCHOR_END: metrics

// ANCHOR: hook
/// Counts each retry as it is scheduled.
struct RetryCounter(Arc<CommandMetrics>);

impl MetricsHook for RetryCounter {
    fn on_retry_attempt(&self, _ctx: &RetryContext) {
        let _ = self.0.retries.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn retry_policy(metrics: &Arc<CommandMetrics>) -> RetryPolicy {
    RetryPolicy::new().with_metrics_hook(RetryCounter(Arc::clone(metrics)))
}
// ANCHOR_END: hook

// ANCHOR: observed_execute
/// Runs a command and counts how it ended.
pub(crate) async fn execute_observed<C, S>(
    store: &S,
    command: C,
    policy: RetryPolicy,
    metrics: &CommandMetrics,
) -> Result<ExecutionResponse, CommandError>
where
    C: CommandLogic,
    S: EventStore,
{
    let result = execute(store, command, policy).await;
    let counter = match &result {
        Ok(_) => &metrics.committed,
        Err(CommandError::BusinessRuleViolation(_)) => &metrics.refused,
        Err(CommandError::ConcurrencyError(_)) => &metrics.retries_exhausted,
        Err(CommandError::EventStoreError(_) | CommandError::ValidationError(_)) => {
            &metrics.store_errors
        }
    };
    let _ = counter.fetch_add(1, Ordering::Relaxed);
    result
}
// ANCHOR_END: observed_execute

// ANCHOR: stored
/// Stands for any event stored under one type name. It deserializes from any
/// JSON document, even one the application's event type cannot decode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Stored(serde_json::Value);

static NO_STREAM: LazyLock<StreamId> =
    LazyLock::new(|| StreamId::try_new("unused").expect("valid stream id"));

impl Event for Stored {
    /// Readers never ask a decoded event for its stream.
    fn stream_id(&self) -> &StreamId {
        &NO_STREAM
    }

    /// Never used for reading: the filter names the type to read.
    fn event_type_name() -> &'static str {
        "Stored"
    }
}
// ANCHOR_END: stored

// ANCHOR: lag
/// Counts the events stored under `event_type_name` after a projector's
/// checkpoint, up to `cap`. Pass the `event_type_name` of the projector's
/// event type.
pub(crate) async fn events_behind<B>(
    backend: &B,
    projector_name: &str,
    event_type_name: &str,
    cap: usize,
) -> Result<usize, String>
where
    B: EventReader + CheckpointStore,
    <B as EventReader>::Error: std::fmt::Display,
{
    let checkpoint = backend
        .load(projector_name)
        .await
        .map_err(|error| error.to_string())?;
    let page = match checkpoint {
        Some(position) => EventPage::after(position, BatchSize::new(cap)),
        None => EventPage::first(BatchSize::new(cap)),
    };
    let filter = EventFilter::all().with_event_type(event_type_name.to_string());
    let pending = backend
        .read_events::<Stored>(filter, page)
        .await
        .map_err(|error| error.to_string())?;
    Ok(pending.len())
}
// ANCHOR_END: lag

fn fast(policy: RetryPolicy) -> RetryPolicy {
    policy.backoff_strategy(BackoffStrategy::Fixed {
        delay_ms: DelayMilliseconds::new(1),
    })
}

/// Dune on the shelf as copy 7 and Ada enrolled as member 12.
async fn dune_and_ada(store: &InMemoryEventStore) -> (StreamId, StreamId) {
    let dune = acquire(store, "7", "Dune").await;
    let ada = join(store, "12", "Ada").await;
    (dune, ada)
}

#[tokio::test]
async fn retries_are_counted_by_the_hook_and_reported_in_the_response() {
    // Given: a store whose first two appends conflict
    let inner = InMemoryEventStore::new();
    let (dune, ada) = dune_and_ada(&inner).await;
    let store = DeterministicConflictStore::new(&inner, 2);
    let metrics = Arc::new(CommandMetrics::default());

    // When: a command runs with the counting policy
    let response = execute_observed(
        &store,
        lend_copy(&dune, &ada),
        fast(retry_policy(&metrics)),
        &metrics,
    )
    .await
    .expect("third attempt commits");

    // Then: the response reports three attempts and the hook saw two retries
    assert_eq!(response.attempts(), 3);
    assert_eq!(metrics.retries.load(Ordering::Relaxed), 2);
    assert_eq!(metrics.committed.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.retries_exhausted.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn the_hook_is_told_which_streams_and_which_attempt() {
    // Given: a hook that keeps every context it receives
    struct Keep(Arc<RwLock<Vec<RetryContext>>>);
    impl MetricsHook for Keep {
        fn on_retry_attempt(&self, ctx: &RetryContext) {
            self.0.write().expect("contexts lock").push(ctx.clone());
        }
    }
    let contexts = Arc::new(RwLock::new(Vec::new()));
    let inner = InMemoryEventStore::new();
    let (dune, ada) = dune_and_ada(&inner).await;
    let store = DeterministicConflictStore::new(&inner, 1);

    // When: a two-stream command is retried once
    let _ = execute(
        &store,
        lend_copy(&dune, &ada),
        fast(RetryPolicy::new().with_metrics_hook(Keep(Arc::clone(&contexts)))),
    )
    .await
    .expect("second attempt commits");

    // Then: the one context names both streams, attempt 1, and the delay
    let contexts = contexts.read().expect("contexts lock");
    assert_eq!(contexts.len(), 1);
    assert_eq!(
        contexts[0].streams,
        vec![copy_stream("7"), member_stream("12")]
    );
    assert_eq!(contexts[0].attempt.into_inner().get(), 1);
    assert_eq!(contexts[0].delay_ms, DelayMilliseconds::new(1));
}

#[tokio::test]
async fn retry_exhaustion_is_counted_separately_from_refusal() {
    // Given: a store on which every append conflicts, and a policy of two retries
    let inner = InMemoryEventStore::new();
    let (dune, ada) = dune_and_ada(&inner).await;
    let store = DeterministicConflictStore::new(&inner, u32::MAX);
    let metrics = Arc::new(CommandMetrics::default());

    // When: one command exhausts its retries and another breaks a rule
    let exhausted = execute_observed(
        &store,
        lend_copy(&dune, &ada),
        fast(retry_policy(&metrics).max_retries(2)),
        &metrics,
    )
    .await;
    let refused = execute_observed(
        &inner,
        lend_copy(&dune, &member_stream("99")),
        retry_policy(&metrics),
        &metrics,
    )
    .await;

    // Then: the error carries the retry limit, and each outcome has its own count
    assert!(matches!(exhausted, Err(CommandError::ConcurrencyError(2))));
    assert!(matches!(
        refused,
        Err(CommandError::BusinessRuleViolation(_))
    ));
    assert_eq!(metrics.retries.load(Ordering::Relaxed), 2);
    assert_eq!(metrics.retries_exhausted.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.refused.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.store_errors.load(Ordering::Relaxed), 0);
}

async fn catalog_lag(store: &InMemoryEventStore) -> Result<usize, String> {
    events_behind(store, "catalog", LibraryEvent::event_type_name(), 1000).await
}

async fn run_catalog_once(store: &InMemoryEventStore) {
    let catalog = Arc::new(RwLock::new(HashMap::new()));
    run_projection(
        CatalogProjector::new("catalog", catalog),
        store,
        ProjectionConfig::default(),
    )
    .await
    .expect("projection runs");
}

#[tokio::test]
async fn projection_lag_is_the_count_of_stored_events_after_the_checkpoint() {
    // Given: four events and a projector that has never run
    let store = InMemoryEventStore::new();
    let (dune, ada) = dune_and_ada(&store).await;
    lend(&store, &dune, &ada).await;
    let behind_before = catalog_lag(&store).await;

    // When: the projector runs, and then one more event is written
    run_catalog_once(&store).await;
    let behind_after = catalog_lag(&store).await;
    let _ = acquire(&store, "8", "Emma").await;
    let behind_later = catalog_lag(&store).await;

    // Then: the lag falls to zero and rises by one
    assert_eq!(behind_before, Ok(4));
    assert_eq!(behind_after, Ok(0));
    assert_eq!(behind_later, Ok(1));
}

/// The event type as a later release defines it, with a variant this
/// release's `LibraryEvent` does not have.
pub(crate) mod later_release {
    use eventcore::{Event, StreamId};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub(crate) enum LibraryEvent {
        CopyWithdrawn { copy: StreamId },
    }

    impl Event for LibraryEvent {
        fn stream_id(&self) -> &StreamId {
            match self {
                LibraryEvent::CopyWithdrawn { copy } => copy,
            }
        }

        fn event_type_name() -> &'static str {
            "LibraryEvent"
        }
    }
}

#[tokio::test]
async fn lag_counts_the_events_a_projector_cannot_decode() {
    // Given: a caught-up projector, then an event of a variant its type lacks
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    run_catalog_once(&store).await;
    let writes = StreamWrites::new()
        .register_stream(dune.clone(), StreamVersion::new(1))
        .and_then(|writes| writes.append(later_release::LibraryEvent::CopyWithdrawn { copy: dune }))
        .expect("event appends");
    let _ = store.append_events(writes).await.expect("event commits");

    // When: the default decode policy stops the projector
    let catalog = Arc::new(RwLock::new(HashMap::new()));
    let error = run_projection(
        CatalogProjector::new("catalog", catalog),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect_err("incompatible event");
    assert!(error.to_string().contains("CopyWithdrawn"));

    // Then: a typed read also fails instead of reporting an empty page
    let checkpoint = store
        .load("catalog")
        .await
        .expect("checkpoint loads")
        .expect("checkpoint exists");
    let decodable = store
        .read_events::<LibraryEvent>(
            EventFilter::all(),
            EventPage::after(checkpoint, BatchSize::new(1000)),
        )
        .await
        .expect_err("cannot decode the stored variant");
    assert!(matches!(
        decodable,
        eventcore_types::EventStoreError::DeserializationFailed { .. }
    ));

    // And: the count of stored events shows the one the projector never got
    assert_eq!(catalog_lag(&store).await, Ok(1));
}
