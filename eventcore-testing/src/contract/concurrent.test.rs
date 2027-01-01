use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    Event, EventStore, EventStoreError, EventStream, EventStreamSlice, Operation, StreamId,
    StreamWrites,
};
use tokio::sync::Barrier;

use super::{
    RaceEvent, test_concurrent_multi_stream_appends, test_concurrent_single_stream_appends,
};

/// Checks versions separately from the write. A concurrent update after a
/// successful check is silently lost instead of being reported to the caller.
struct SplitCheck {
    inner: InMemoryEventStore,
    checked: AtomicUsize,
    both_checked: Barrier,
}

impl EventStore for SplitCheck {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.inner.read_stream(id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let mut check = StreamWrites::new();
        for (id, version) in writes.expected_versions() {
            check = check.register_stream(id.clone(), *version)?;
        }
        let _ = self.inner.append_events(check).await?;
        // Force two writers through the gap, regardless of scheduling.
        if self.checked.fetch_add(1, Ordering::Relaxed) < 2 {
            let _ = self.both_checked.wait().await;
        }
        match self.inner.append_events(writes).await {
            Err(EventStoreError::VersionConflict { .. }) => Ok(EventStreamSlice),
            result => result,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_races_expose_non_atomic_version_checks() {
    // Given a store where two appends can pass the same check,
    let factory = || SplitCheck {
        inner: InMemoryEventStore::new(),
        checked: AtomicUsize::new(0),
        both_checked: Barrier::new(2),
    };
    // When the tests race on one shared store, both must reach the gap.
    // Bound the wait so a regression to sequential appends fails rather than hangs.
    for result in [
        tokio::time::timeout(
            Duration::from_secs(2),
            test_concurrent_single_stream_appends(factory),
        )
        .await,
        tokio::time::timeout(
            Duration::from_secs(2),
            test_concurrent_multi_stream_appends(factory),
        )
        .await,
    ] {
        // Then even one persisted event cannot excuse multiple successes.
        let failure = result
            .expect("two concurrent writers")
            .expect_err("multiple winners");
        assert!(
            failure.to_string().contains("expected exactly one winner"),
            "{failure}"
        );
    }
}

#[derive(Clone, Copy)]
enum Fault {
    WrongStream,
    WrongExpected,
    WrongActual,
    StoreFailure,
    WrongWriterAfterFirstRound,
    DropPrivate,
    PartialWrite,
}

struct FaultyAppend(InMemoryEventStore, Fault);

impl EventStore for FaultyAppend {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.0.read_stream(id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let versions = writes.expected_versions().clone();
        let mut batch = StreamWrites::new();
        for (id, version) in &versions {
            batch = batch.register_stream(id.clone(), *version)?;
        }
        let mut events = Vec::new();
        for entry in writes.into_entries() {
            assert_eq!(entry.event_type, "RaceEvent", "unexpected fixture type");
            let mut event: RaceEvent =
                serde_json::from_str(entry.event_data.get()).expect("race event");
            if matches!(self.1, Fault::WrongWriterAfterFirstRound) && event.round > 0 {
                event.writer += 1;
            }
            // A multi-stream batch puts the writer's private event first.
            if !matches!(self.1, Fault::DropPrivate) || !events.is_empty() {
                batch = batch.append(event.clone())?;
            }
            events.push(event);
        }
        let mut result = self.0.append_events(batch).await;
        if let Err(EventStoreError::VersionConflict {
            stream_id,
            expected,
            actual,
        }) = &mut result
        {
            match self.1 {
                Fault::WrongStream => *stream_id = StreamId::try_new("other").expect("valid ID"),
                Fault::WrongExpected => *expected = *actual,
                Fault::WrongActual => *actual = *expected,
                Fault::StoreFailure => {
                    return Err(EventStoreError::store_failure(
                        Operation::AppendEvents,
                        "busy",
                    ));
                }
                Fault::WrongWriterAfterFirstRound | Fault::DropPrivate => {}
                Fault::PartialWrite => {
                    let private = events
                        .into_iter()
                        .find(|e| e.stream_id != *stream_id)
                        .expect("private stream");
                    let leaked = StreamWrites::new()
                        .register_stream(private.stream_id.clone(), versions[&private.stream_id])?
                        .append(private)?;
                    let _ = self.0.append_events(leaked).await?;
                }
            }
        }
        result
    }
}

#[tokio::test]
async fn only_the_exact_conflict_and_winning_history_satisfy_the_contracts() {
    // Given a store with one winner but a misleading error or a different payload,
    for (fault, reason) in [
        (Fault::WrongStream, "expected version conflict"),
        (Fault::WrongExpected, "expected version conflict"),
        (Fault::WrongActual, "expected version conflict"),
        (Fault::StoreFailure, "expected version conflict"),
        (
            Fault::WrongWriterAfterFirstRound,
            "round 1: history mismatch",
        ),
    ] {
        let factory = move || FaultyAppend(InMemoryEventStore::new(), fault);
        // When either race runs, then the contract identifies the broken obligation.
        for result in [
            test_concurrent_single_stream_appends(factory).await,
            test_concurrent_multi_stream_appends(factory).await,
        ] {
            let failure = result.expect_err("faulty append");
            assert!(failure.to_string().contains(reason), "{failure}");
        }
    }
}

#[tokio::test]
async fn overlapping_appends_must_commit_only_the_winners_private_event() {
    // Given a store that loses the winner's private event or leaks a loser's,
    for fault in [Fault::DropPrivate, Fault::PartialWrite] {
        let factory = move || FaultyAppend(InMemoryEventStore::new(), fault);
        // When the shared stream and all conflict responses are correct,
        let failure = test_concurrent_multi_stream_appends(factory)
            .await
            .expect_err("partial write");
        // Then a writer's private stream still exposes the bug.
        assert!(
            failure.to_string().contains("history mismatch"),
            "{failure}"
        );
    }
}
