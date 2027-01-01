//! Examples for `how-to/testing-failures.md`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use eventcore::{
    BackoffStrategy, CommandError, DelayMilliseconds, Event, EventStream, FailureContext,
    FailureStrategy, ProjectionConfig, ProjectionError, Projector, RetryPolicy, StreamId,
    StreamPosition, execute, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::{ChaosConfig, ChaosEventStore, DeterministicConflictStore};
use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, EventStore, EventStoreError, EventStreamSlice,
    MaxRetryAttempts, Operation, StreamVersion, StreamWrites,
};
use tokio::sync::Barrier;

use crate::library::{AcquireCopy, LibraryError, LibraryEvent};
use crate::support::{acquire, copy_stream, date, join, lend, lend_copy, member_stream, recorded};

fn acquire_copy(barcode: &str) -> AcquireCopy {
    AcquireCopy {
        copy: copy_stream(barcode),
        title: "Dune".to_string(),
    }
}

// ANCHOR: fast_policy
/// A retry policy for tests: the delay between attempts is one millisecond
/// with no jitter.
fn fast_retries(max_retries: u32) -> RetryPolicy {
    RetryPolicy::new()
        .max_retries(max_retries)
        .backoff_strategy(BackoffStrategy::Fixed {
            delay_ms: DelayMilliseconds::new(1),
        })
}
// ANCHOR_END: fast_policy

// ANCHOR: forced_conflicts
#[tokio::test]
async fn a_command_that_conflicts_twice_commits_on_the_third_attempt() {
    // Given: a store whose next two appends report a version conflict
    let inner = InMemoryEventStore::new();
    let store = DeterministicConflictStore::new(&inner, 2);

    // When: a command runs with room for four retries
    let response = execute(&store, acquire_copy("7"), fast_retries(4))
        .await
        .expect("the third attempt commits");

    // Then: it took three attempts and the event was written once
    assert_eq!(response.attempts(), 3);
    let events: Vec<LibraryEvent> = recorded(&inner, "audit").await.expect("projection");
    assert_eq!(events.len(), 1);
}
// ANCHOR_END: forced_conflicts

// ANCHOR: exhaustion
#[tokio::test]
async fn a_command_that_keeps_conflicting_fails_after_its_last_retry() {
    // Given: a store whose next three appends conflict
    let inner = InMemoryEventStore::new();
    let store = DeterministicConflictStore::new(&inner, 3);

    // When: the policy allows two retries, which is three attempts
    let result = execute(&store, acquire_copy("7"), fast_retries(2)).await;

    // Then: the error names the retry limit and nothing was written
    assert!(matches!(result, Err(CommandError::ConcurrencyError(2))));
    let events: Vec<LibraryEvent> = recorded(&inner, "audit").await.expect("projection");
    assert!(events.is_empty());
}
// ANCHOR_END: exhaustion

// ANCHOR: racing_store
type Rival<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// A store that lets one rival piece of work finish between a command's read
/// and its first append, the way another desk would in production.
///
/// Every call goes to the inner store. Immediately before the first append,
/// the rival future runs to completion against that same inner store, so the
/// append that follows carries versions that are now out of date.
pub(crate) struct RacingStore<'a, S> {
    inner: &'a S,
    rival: Mutex<Option<Rival<'a>>>,
}

impl<'a, S> RacingStore<'a, S> {
    pub(crate) fn new(inner: &'a S, rival: impl Future<Output = ()> + Send + 'a) -> Self {
        Self {
            inner,
            rival: Mutex::new(Some(Box::pin(rival))),
        }
    }
}

impl<S: EventStore> EventStore for RacingStore<'_, S> {
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.inner.read_stream(stream_id).await
    }

    async fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.inner
            .read_stream_after(stream_id, exclusive_version)
            .await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let rival = self
            .rival
            .lock()
            .map_err(|_| {
                EventStoreError::store_failure(Operation::AppendEvents, "rival mutex poisoned")
            })?
            .take();
        if let Some(rival) = rival {
            rival.await;
        }
        self.inner.append_events(writes).await
    }

    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        self.inner.load_command_state_snapshot(snapshot_id).await
    }

    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        self.inner
            .save_command_state_snapshot(snapshot_id, snapshot)
            .await
    }
}
// ANCHOR_END: racing_store

// ANCHOR: rival_write
#[tokio::test]
async fn a_loan_that_loses_a_race_for_the_third_slot_is_refused() {
    // Given: Ada has two loans open, and two more copies are on the shelf
    let inner = InMemoryEventStore::new();
    let ada = join(&inner, "12", "Ada").await;
    for (barcode, title) in [("1", "Persuasion"), ("2", "Middlemarch")] {
        let copy = acquire(&inner, barcode, title).await;
        lend(&inner, &copy, &ada).await;
    }
    let dune = acquire(&inner, "7", "Dune").await;
    let emma = acquire(&inner, "8", "Emma").await;

    // When: one desk lends her Dune, and another desk lends her Emma after
    // the first has read her stream and before it appends
    let store = RacingStore::new(&inner, lend(&inner, &emma, &ada));
    let result = execute(&store, lend_copy(&dune, &ada), fast_retries(4)).await;

    // Then: the retry reads her third loan and the rule refuses the fourth
    let refusal = match &result {
        Err(CommandError::BusinessRuleViolation(rule)) => rule.downcast_ref::<LibraryError>(),
        _ => None,
    };
    assert_eq!(refusal, Some(&LibraryError::LoanLimitReached));

    // And: Dune is still on the shelf
    let events: Vec<LibraryEvent> = recorded(&inner, "audit").await.expect("projection");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, LibraryEvent::CopyLent { copy, .. } if copy == &dune))
    );
}
// ANCHOR_END: rival_write

// ANCHOR: store_failure
#[tokio::test]
async fn a_store_failure_is_returned_without_a_retry() {
    // Given: a store whose every read and append fails
    let inner = InMemoryEventStore::new();
    let store = ChaosEventStore::new(
        &inner,
        ChaosConfig::deterministic().with_failure_probability(1.0),
    );

    // When: a command runs with retries available
    let result = execute(&store, acquire_copy("7"), fast_retries(4)).await;

    // Then: the first failure ends the command; retries are for conflicts only
    assert!(matches!(
        result,
        Err(CommandError::EventStoreError(
            EventStoreError::StoreFailure {
                operation: Operation::ReadStream,
                ..
            }
        ))
    ));
}
// ANCHOR_END: store_failure

// ANCHOR: chaos_soak
#[tokio::test]
async fn under_injected_faults_every_command_commits_once_or_not_at_all() {
    // Given: a store that fails one operation in ten and conflicts on one
    // append in five, from a fixed seed
    let inner = InMemoryEventStore::new();
    let store = ChaosEventStore::new(
        &inner,
        ChaosConfig::deterministic()
            .with_failure_probability(0.1)
            .with_version_conflict_probability(0.2),
    );

    // When: fifty commands run against it
    let mut committed = 0;
    let mut failed = 0;
    let mut attempts = 0;
    for number in 0..50 {
        match execute(&store, acquire_copy(&number.to_string()), fast_retries(10)).await {
            Ok(response) => {
                committed += 1;
                attempts += response.attempts();
            }
            Err(CommandError::EventStoreError(EventStoreError::StoreFailure { .. })) => {
                failed += 1;
            }
            Err(other) => panic!("unexpected error: {other}"),
        }
    }

    // Then: the faults did occur
    assert!(failed > 0, "expected at least one injected store failure");
    assert!(
        attempts > committed,
        "expected at least one retried conflict"
    );

    // And: the store holds one event per command that reported success
    let events: Vec<LibraryEvent> = recorded(&inner, "audit").await.expect("projection");
    assert_eq!(events.len(), committed as usize);
}
// ANCHOR_END: chaos_soak

// ANCHOR: concurrent_tasks
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_loans_cannot_take_a_member_past_the_limit() {
    // Given: five copies on the shelf and a member with no loans
    let store = Arc::new(InMemoryEventStore::new());
    let ada = join(store.as_ref(), "12", "Ada").await;
    let mut copies = Vec::new();
    for number in 1..=5 {
        copies.push(acquire(store.as_ref(), &number.to_string(), "Dune").await);
    }

    // When: five tasks lend the five copies to that member at the same moment
    let start = Arc::new(Barrier::new(5));
    let mut tasks = Vec::new();
    for copy in copies {
        let store = Arc::clone(&store);
        let start = Arc::clone(&start);
        let command = lend_copy(&copy, &ada);
        tasks.push(tokio::spawn(async move {
            let _ = start.wait().await;
            execute(store.as_ref(), command, RetryPolicy::new()).await
        }));
    }
    let mut results = Vec::new();
    for task in tasks {
        results.push(task.await.expect("task joins"));
    }

    // Then: three loans commit and two are refused by the loan limit
    let refusals: Vec<_> = results
        .iter()
        .filter_map(|result| match result {
            Err(CommandError::BusinessRuleViolation(rule)) => {
                rule.downcast_ref::<LibraryError>().cloned()
            }
            _ => None,
        })
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 3);
    assert_eq!(refusals, vec![LibraryError::LoanLimitReached; 2]);

    // And: the member's stream holds three loans, never four
    let events: Vec<LibraryEvent> = recorded(store.as_ref(), "audit").await.expect("projection");
    let loans = events
        .iter()
        .filter(|event| matches!(event, LibraryEvent::LoanOpened { .. }))
        .count();
    assert_eq!(loans, 3);
}
// ANCHOR_END: concurrent_tasks

// ANCHOR: due_list_table
/// A stand-in for the read model's tables that can be made to fail writes.
#[derive(Debug, Clone, Default)]
pub(crate) struct DueListTable {
    titles: Arc<Mutex<HashMap<StreamId, String>>>,
    rows: Arc<Mutex<HashMap<StreamId, (String, NaiveDate)>>>,
    fail_next: Arc<AtomicU32>,
    writes_attempted: Arc<AtomicU32>,
}

impl DueListTable {
    fn add_title(&self, copy: StreamId, title: String) {
        let _ = self.titles.lock().expect("titles lock").insert(copy, title);
    }

    fn title(&self, copy: &StreamId) -> Option<String> {
        self.titles.lock().expect("titles lock").get(copy).cloned()
    }

    fn upsert(&self, copy: StreamId, title: String, due: NaiveDate) -> Result<(), DueListError> {
        let _ = self.writes_attempted.fetch_add(1, Ordering::SeqCst);
        let failing = self
            .fail_next
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if failing {
            return Err(DueListError::TableUnavailable);
        }
        let _ = self
            .rows
            .lock()
            .expect("rows lock")
            .insert(copy, (title, due));
        Ok(())
    }
}
// ANCHOR_END: due_list_table

// ANCHOR: due_list_projector
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DueListError {
    #[error("{0} was lent but the due list has no title for it")]
    UnknownCopy(StreamId),
    #[error("the due-list table is unavailable")]
    TableUnavailable,
}

/// Lists each lent copy with its title and the date it is due.
pub(crate) struct DueListProjector {
    table: DueListTable,
    /// What to do with a loan of a copy the list has never seen acquired.
    when_unknown: FailureStrategy,
}

impl Projector for DueListProjector {
    type Event = LibraryEvent;
    type Error = DueListError;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        match event {
            LibraryEvent::CopyAcquired { copy, title } => self.table.add_title(copy, title),
            LibraryEvent::CopyLent { copy, due, .. } => {
                let Some(title) = self.table.title(&copy) else {
                    return Err(DueListError::UnknownCopy(copy));
                };
                self.table.upsert(copy, title, due)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "due-list"
    }

    fn on_error(&mut self, failure: FailureContext<'_, Self::Error>) -> FailureStrategy {
        match failure.error {
            // The table may be back in a moment: ask for another attempt.
            DueListError::TableUnavailable => FailureStrategy::Retry,
            // No number of attempts will give this copy a title.
            DueListError::UnknownCopy(_) => self.when_unknown,
        }
    }
}
// ANCHOR_END: due_list_projector

// ANCHOR: poison_setup
/// Two loans. The first is of a copy that was never acquired, which no
/// command would record: it is appended directly, as a defect in an earlier
/// release might have left it. The second is an ordinary loan of Dune.
async fn store_with_a_poison_event() -> InMemoryEventStore {
    let store = InMemoryEventStore::new();
    let ghost = copy_stream("404");
    let writes = StreamWrites::new()
        .register_stream(ghost.clone(), StreamVersion::new(0))
        .and_then(|writes| {
            writes.append(LibraryEvent::CopyLent {
                copy: ghost,
                member: member_stream("12"),
                due: date(2026, 3, 23),
                request: "lost".to_string(),
            })
        })
        .expect("event appends");
    let _ = store.append_events(writes).await.expect("event commits");

    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    lend(&store, &dune, &ada).await;
    store
}
// ANCHOR_END: poison_setup

// ANCHOR: fast_event_retries
fn fast_event_retries() -> ProjectionConfig {
    ProjectionConfig::default().event_retry_delay(Duration::from_millis(1))
}
// ANCHOR_END: fast_event_retries

// ANCHOR: skip_test
#[tokio::test]
async fn skip_moves_past_a_poison_event_for_good() {
    // Given: a stored event the projector cannot apply
    let store = store_with_a_poison_event().await;
    let table = DueListTable::default();

    // When: the projection runs with Skip for unknown copies
    let skipping = DueListProjector {
        table: table.clone(),
        when_unknown: FailureStrategy::Skip,
    };
    let result = run_projection(skipping, &store, ProjectionConfig::default()).await;

    // Then: the run succeeds and the later loan is listed
    assert!(result.is_ok());
    let rows = table.rows.lock().expect("rows lock").clone();
    assert_eq!(
        rows,
        HashMap::from([(copy_stream("7"), ("Dune".to_string(), date(2026, 3, 23)))])
    );

    // And: the checkpoint is past the poison event, so a stricter projector
    // with the same name never sees it
    let strict = DueListProjector {
        table: table.clone(),
        when_unknown: FailureStrategy::Fatal,
    };
    let rerun = run_projection(strict, &store, ProjectionConfig::default()).await;
    assert!(rerun.is_ok());
}
// ANCHOR_END: skip_test

// ANCHOR: fatal_test
#[tokio::test]
async fn fatal_stops_at_a_poison_event_on_every_run() {
    // Given: a stored event the projector cannot apply
    let store = store_with_a_poison_event().await;
    let table = DueListTable::default();
    let strict = || DueListProjector {
        table: table.clone(),
        when_unknown: FailureStrategy::Fatal,
    };

    // When: the projection runs, and then runs again as a restart would
    let first = run_projection(strict(), &store, ProjectionConfig::default()).await;
    let second = run_projection(strict(), &store, ProjectionConfig::default()).await;

    // Then: both runs stop at the same event and the later loan is never listed
    for result in [first, second] {
        assert!(matches!(
            result,
            Err(ProjectionError::Failed(message)) if message.contains("projector apply failed")
                && message.contains("due-list") && message.contains("UnknownCopy") && message.contains("404")
        ));
    }
    assert!(table.rows.lock().expect("rows lock").is_empty());
}
// ANCHOR_END: fatal_test

// ANCHOR: retry_test
#[tokio::test]
async fn retry_applies_the_same_event_again_until_it_succeeds() {
    // Given: a table that fails its next two writes
    let store = store_with_a_poison_event().await;
    let table = DueListTable::default();
    table.fail_next.store(2, Ordering::SeqCst);

    // When: the projection runs
    let projector = DueListProjector {
        table: table.clone(),
        when_unknown: FailureStrategy::Skip,
    };
    let result = run_projection(projector, &store, fast_event_retries()).await;

    // Then: the third write lands and the run succeeds
    assert!(result.is_ok());
    assert_eq!(table.writes_attempted.load(Ordering::SeqCst), 3);
    assert_eq!(table.rows.lock().expect("rows lock").len(), 1);
}

#[tokio::test]
async fn retry_gives_up_after_the_configured_number_of_retries() {
    // Given: a table that fails every write, and a limit of two retries
    let store = store_with_a_poison_event().await;
    let table = DueListTable::default();
    table.fail_next.store(u32::MAX, Ordering::SeqCst);
    let config = fast_event_retries().event_retry_max_attempts(MaxRetryAttempts::new(2));

    // When: the projection runs
    let projector = DueListProjector {
        table: table.clone(),
        when_unknown: FailureStrategy::Skip,
    };
    let result = run_projection(projector, &store, config).await;

    // Then: it fails after the first attempt plus two retries
    assert!(matches!(
        result,
        Err(ProjectionError::Failed(message))
            if message.contains("projector apply failed after max retries")
                && message.contains("due-list") && message.contains("TableUnavailable")
    ));
    assert_eq!(table.writes_attempted.load(Ordering::SeqCst), 3);
}
// ANCHOR_END: retry_test
