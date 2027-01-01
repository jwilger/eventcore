//! Recovery from incompatible selected events through the public projection API.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use eventcore::{
    DecodeFailureStrategy, Event, EventDecodeError, ProjectionConfig, Projector, StreamId,
    StreamPosition, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    BatchSize, CheckpointStore, EventFilter, EventPage, EventRead, EventReader, EventStore,
    EventStoreError, MaxConsecutiveFailures, ProjectorCoordinator, StreamVersion, StreamWrites,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Opened {
    id: StreamId,
}

impl Event for Opened {
    fn stream_id(&self) -> &StreamId {
        &self.id
    }
    fn event_type_name() -> &'static str {
        "account"
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct RemovedVariant {
    old_id: StreamId,
}

impl Event for RemovedVariant {
    fn stream_id(&self) -> &StreamId {
        &self.old_id
    }
    fn event_type_name() -> &'static str {
        "account"
    }
}

#[derive(Clone, Default)]
struct Accounts {
    applied: Arc<AtomicUsize>,
    skipped: Arc<AtomicUsize>,
    skip: bool,
}

impl Projector for Accounts {
    type Event = Opened;
    type Error = std::convert::Infallible;
    type Context = ();

    fn name(&self) -> &str {
        "open-accounts"
    }

    fn apply(&mut self, _: Opened, _: StreamPosition, (): &mut ()) -> Result<(), Self::Error> {
        let _ = self.applied.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn on_decode_error(&mut self, error: &EventDecodeError) -> DecodeFailureStrategy {
        assert_eq!(error.stream_id.as_ref(), "account-1");
        assert_eq!(error.event_type, "account");
        assert!(error.detail.contains("missing field"));
        if self.skip {
            let _ = self.skipped.fetch_add(1, Ordering::SeqCst);
            DecodeFailureStrategy::Skip
        } else {
            DecodeFailureStrategy::Fatal
        }
    }
}

async fn history(first_valid: bool, invalid: usize, valid: usize) -> InMemoryEventStore {
    let store = InMemoryEventStore::new();
    let id = StreamId::try_new("account-1").expect("valid stream");
    let mut writes = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(0))
        .expect("registered");
    if first_valid {
        writes = writes.append(Opened { id: id.clone() }).expect("opened");
    }
    for _ in 0..invalid {
        writes = writes
            .append(RemovedVariant { old_id: id.clone() })
            .expect("old event");
    }
    for _ in 0..valid {
        writes = writes.append(Opened { id: id.clone() }).expect("opened");
    }
    let _ = store.append_events(writes).await.expect("history saved");
    store
}

fn batch() -> ProjectionConfig {
    ProjectionConfig::default()
        .max_consecutive_poll_failures(MaxConsecutiveFailures::new(NonZeroU32::MIN))
}

#[tokio::test]
async fn a_bad_row_between_valid_events_stops_at_the_last_good_checkpoint() {
    // Given two valid events around a removed variant
    let store = history(true, 1, 1).await;
    let page = EventPage::first(BatchSize::new(3));
    // Forwarding through a borrowed reader must preserve individual errors.
    let rows = <&InMemoryEventStore as EventReader>::read_event_results::<Opened>(
        &&store,
        EventFilter::all(),
        page,
    )
    .await
    .expect("page");
    let [Ok((_, first)), Err(bad), Ok((_, last))] = rows.as_slice() else {
        panic!("missing row: {rows:?}");
    };
    assert!(*first < bad.position && bad.position < *last);
    let error = store
        .read_events::<Opened>(EventFilter::all(), page)
        .await
        .expect_err("no partial success");
    assert!(
        matches!(error, EventStoreError::DeserializationFailed { ref stream_id, ref detail } if stream_id == &bad.stream_id && detail.contains(&bad.position.to_string()) && detail.contains("account"))
    );

    // When the projector refuses to skip the incompatible row
    let mut accounts = Accounts::default();
    let error = run_projection(accounts.clone(), &store, batch())
        .await
        .expect_err("must stop");

    // Then the first event is committed, and recovery starts at the bad row
    assert_eq!(accounts.applied.load(Ordering::SeqCst), 1);
    assert_eq!(
        store.load(accounts.name()).await.expect("checkpoint"),
        Some(*first)
    );
    assert!(error.to_string().contains(&bad.position.to_string()));
    assert!(error.to_string().contains(accounts.name()));
    accounts.skip = true;
    run_projection(accounts.clone(), &store, batch())
        .await
        .expect("explicit skip");
    assert_eq!(accounts.skipped.load(Ordering::SeqCst), 1);
    assert_eq!(accounts.applied.load(Ordering::SeqCst), 2);
    assert_eq!(
        store.load(accounts.name()).await.expect("checkpoint"),
        Some(*last)
    );
}

#[tokio::test]
async fn a_page_of_explicit_skips_does_not_hide_the_next_event() {
    // Given one whole page of incompatible events followed by a valid one
    let store = history(false, 1000, 1).await;
    let accounts = Accounts {
        skip: true,
        ..Accounts::default()
    };

    // When a single batch runs
    run_projection(accounts.clone(), &store, batch())
        .await
        .expect("batch");

    // Then each skip advanced the cursor and the valid event was reached
    assert_eq!(accounts.skipped.load(Ordering::SeqCst), 1000);
    assert_eq!(accounts.applied.load(Ordering::SeqCst), 1);
    run_projection(accounts.clone(), &store, batch())
        .await
        .expect("caught up");
    assert_eq!(accounts.skipped.load(Ordering::SeqCst), 1000);
    assert_eq!(accounts.applied.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[tracing_test::traced_test]
async fn a_single_batch_drains_more_than_two_pages() {
    // Given more than two pages of valid events
    let store = history(false, 0, 2001).await;
    let accounts = Accounts::default();

    // When running one default batch
    run_projection(accounts.clone(), &store, ProjectionConfig::default())
        .await
        .expect("batch");

    // Then no tail remains for a second run
    assert_eq!(accounts.applied.load(Ordering::SeqCst), 2001);
    assert!(
        !logs_contain("deprecated"),
        "in-memory runs remain supported"
    );
}

struct UnreliableSaves {
    store: InMemoryEventStore,
    attempts: std::sync::Mutex<Vec<StreamPosition>>,
    failures: usize,
}

impl EventReader for UnreliableSaves {
    type Error = EventStoreError;
    async fn read_events<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        self.store.read_events(filter, page).await
    }
    async fn read_event_results<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<EventRead<E>>, Self::Error> {
        self.store.read_event_results(filter, page).await
    }
}

impl ProjectorCoordinator for UnreliableSaves {
    type Error = std::io::Error;
    type Guard = <InMemoryEventStore as ProjectorCoordinator>::Guard;
    async fn try_acquire(&self, name: &str) -> Result<Self::Guard, Self::Error> {
        self.store
            .try_acquire(name)
            .await
            .map_err(std::io::Error::other)
    }

    async fn release(&self, guard: Self::Guard) -> Result<(), Self::Error> {
        tokio::task::yield_now().await;
        drop(guard);
        Err(std::io::Error::other("unlock acknowledgement lost"))
    }
}

impl CheckpointStore for UnreliableSaves {
    type Error = std::io::Error;
    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        self.store.load(name).await.map_err(std::io::Error::other)
    }
    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        {
            let mut attempts = self.attempts.lock().expect("attempts");
            attempts.push(position);
            assert!(attempts.len() <= 3, "save retries exceeded their limit");
            if attempts.len() <= self.failures {
                return Err(std::io::Error::other("checkpoint unavailable"));
            }
        }
        self.store
            .save(name, position)
            .await
            .map_err(std::io::Error::other)
    }
}

#[tokio::test]
#[tracing_test::traced_test]
async fn leadership_release_is_awaited_without_replacing_success_or_failure() {
    for failures in [0, usize::MAX] {
        // Given a coordinator that cannot confirm the unlock,
        let backend = UnreliableSaves {
            store: history(false, 0, 1).await,
            attempts: Default::default(),
            failures,
        };
        // When the batch succeeds or runs out of checkpoint retries,
        let result = run_projection(
            Accounts::default(),
            &backend,
            batch().poll_failure_backoff(std::time::Duration::ZERO),
        )
        .await;
        // Then the warning is already visible and the original outcome survives.
        if failures == 0 {
            result.expect("successful batch");
        } else {
            assert!(
                result
                    .expect_err("save failure")
                    .to_string()
                    .contains("checkpoint unavailable")
            );
        }
        logs_assert(|lines| {
            let warnings = lines
                .iter()
                .filter(|line| {
                    line.contains("failed to release projection leadership")
                        && line.contains("unlock acknowledgement lost")
                })
                .count();
            if warnings == if failures == 0 { 1 } else { 2 } {
                Ok(())
            } else {
                Err(format!("unexpected release warning count: {warnings}"))
            }
        });
    }
}

#[tokio::test]
async fn a_failed_checkpoint_stops_after_apply_or_skip_before_the_next_event() {
    for skip in [false, true] {
        // Given a permanently unavailable checkpoint writer and at least two events
        let store = UnreliableSaves {
            store: history(false, usize::from(skip), 2).await,
            attempts: Default::default(),
            failures: usize::MAX,
        };
        let accounts = Accounts {
            skip,
            ..Accounts::default()
        };

        // When the first checkpoint exhausts one retry
        let config = batch().poll_failure_backoff(std::time::Duration::ZERO);
        let error = run_projection(accounts.clone(), &store, config)
            .await
            .expect_err("cannot claim progress");

        // Then only the save was retried and the original position remains pending
        assert_eq!(accounts.applied.load(Ordering::SeqCst), usize::from(!skip));
        assert_eq!(accounts.skipped.load(Ordering::SeqCst), usize::from(skip));
        assert_eq!(store.load(accounts.name()).await.expect("checkpoint"), None);
        let attempts = store.attempts.lock().expect("attempts");
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0], attempts[1]);
        let message = error.to_string();
        assert!(
            message.contains(accounts.name())
                && message.contains(&attempts[0].to_string())
                && message.contains("checkpoint unavailable")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_transient_save_failure_retries_the_same_position_without_reapplying() {
    // Given a checkpoint store that fails once
    let store = UnreliableSaves {
        store: history(false, 0, 2).await,
        attempts: Default::default(),
        failures: 1,
    };
    let accounts = Accounts::default();

    // When a save succeeds on retry, the batch must finish without waiting
    // for a continuous poll, even with a nonzero retry backoff.
    let backoff = std::time::Duration::from_millis(30);
    let start = tokio::time::Instant::now();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        run_projection(
            accounts.clone(),
            &store,
            batch().poll_failure_backoff(backoff),
        ),
    )
    .await
    .expect("batch did not finish")
    .expect("recovered");
    assert_eq!(start.elapsed(), backoff);

    // Then both events were applied once and the second position is durable
    assert_eq!(accounts.applied.load(Ordering::SeqCst), 2);
    let checkpoint = store.load(accounts.name()).await.expect("checkpoint");
    let attempts = store.attempts.lock().expect("attempts");
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0], attempts[1]);
    assert!(attempts[1] < attempts[2]);
    assert_eq!(checkpoint, Some(attempts[2]));
}
