//! Snapshot and fault semantics through command-store adapters.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use eventcore::{Command, CommandError, CommandLogic, NewEvents, RetryPolicy, execute};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::{
    ChaosConfig, ChaosEventStoreExt, ContractTestEvent, DeterministicConflictStore,
};
use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, EventStore, EventStoreError, Operation, StreamId,
    StreamVersion, StreamWrites,
};

#[derive(Clone, Command)]
struct Count {
    #[stream]
    stream: StreamId,
    folds: Arc<AtomicUsize>,
}

impl CommandLogic for Count {
    type State = usize;
    type Event = ContractTestEvent;

    fn apply(&self, state: usize, _: &ContractTestEvent) -> usize {
        let _ = self.folds.fetch_add(1, Ordering::Relaxed);
        state + 1
    }

    fn handle(&self, state: usize) -> Result<NewEvents<ContractTestEvent>, CommandError> {
        assert_eq!(state, 100);
        Ok(NewEvents::default())
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        Some(CommandStateSnapshotId::try_new("count-v1").unwrap())
    }

    fn serialize_command_state_snapshot(
        &self,
        state: &usize,
    ) -> Result<serde_json::Value, CommandError> {
        Ok(serde_json::json!(state))
    }

    fn deserialize_command_state_snapshot(
        &self,
        state: serde_json::Value,
    ) -> Result<usize, CommandError> {
        Ok(serde_json::from_value(state).unwrap())
    }
}

#[tokio::test]
async fn retry_reuses_the_snapshot_saved_through_both_wrappers() {
    // Given history long enough to snapshot on the first attempt
    let store = InMemoryEventStore::new();
    let stream = StreamId::try_new("counter").unwrap();
    let mut writes = StreamWrites::new()
        .register_stream(stream.clone(), StreamVersion::new(0))
        .unwrap();
    for _ in 0..100 {
        writes = writes
            .append(ContractTestEvent::new(stream.clone()))
            .unwrap();
    }
    let _ = store.append_events(writes).await.unwrap();
    let command = Count {
        stream,
        folds: Arc::default(),
    };
    let wrapped = DeterministicConflictStore::new((&store).with_chaos(ChaosConfig::default()), 1);

    // When a conflict forces a second attempt
    let response = execute(Arc::new(wrapped), command.clone(), RetryPolicy::new())
        .await
        .unwrap();

    // Then both attempts observed the same count but only one folded history
    assert_eq!(response.attempts(), 2);
    assert_eq!(command.folds.load(Ordering::Relaxed), 100);
    let id = command.command_state_snapshot_id().unwrap();
    assert_eq!(
        store
            .load_command_state_snapshot(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        100
    );
}

#[tokio::test]
async fn chaos_can_reject_each_snapshot_operation_before_it_reaches_storage() {
    // Given a store configured to fail every command operation
    let store = InMemoryEventStore::new();
    let wrapped = (&store).with_chaos(ChaosConfig::deterministic().with_failure_probability(1.0));
    let id = CommandStateSnapshotId::try_new("count-v1").unwrap();
    let snapshot = CommandStateSnapshot::new(1.into(), Default::default());

    // When reading and writing snapshots through it
    let tail = wrapped
        .read_stream_after::<ContractTestEvent>(
            StreamId::try_new("counter").unwrap(),
            StreamVersion::new(1),
        )
        .await;
    assert!(matches!(
        tail,
        Err(EventStoreError::StoreFailure {
            operation: Operation::ReadStream,
            source: None
        })
    ));
    let load = wrapped.load_command_state_snapshot(id.clone()).await;
    let save = wrapped
        .save_command_state_snapshot(id.clone(), snapshot)
        .await;

    // Then each error identifies its operation and nothing was persisted
    assert!(matches!(
        load,
        Err(EventStoreError::StoreFailure {
            operation: Operation::LoadCommandStateSnapshot,
            source: None
        })
    ));
    assert!(matches!(
        save,
        Err(EventStoreError::StoreFailure {
            operation: Operation::SaveCommandStateSnapshot,
            source: None
        })
    ));
    assert!(
        store
            .load_command_state_snapshot(id)
            .await
            .unwrap()
            .is_none()
    );
}

async fn check_conflict(store: impl EventStore) {
    // Given a read-only registration before the written stream
    let first = StreamId::try_new("z-first").unwrap();
    let other = StreamId::try_new("a-second").unwrap();
    for (expected, actual) in [(37, 38), (usize::MAX, 0)] {
        let writes = StreamWrites::new()
            .register_stream(first.clone(), StreamVersion::new(expected))
            .unwrap()
            .register_stream(other.clone(), StreamVersion::new(0))
            .unwrap()
            .register_stream(first.clone(), StreamVersion::new(expected))
            .unwrap()
            .append(ContractTestEvent::new(other.clone()))
            .unwrap();
        // When a synthetic conflict is injected, then it names the first registration
        assert_eq!(
            store.append_events(writes).await.err(),
            Some(EventStoreError::VersionConflict {
                stream_id: first.clone(),
                expected: StreamVersion::new(expected),
                actual: StreamVersion::new(actual),
            })
        );
    }
}

#[tokio::test]
async fn deterministic_conflicts_report_the_first_registration() {
    check_conflict(DeterministicConflictStore::new(
        InMemoryEventStore::new(),
        2,
    ))
    .await;
}

#[tokio::test]
async fn chaos_conflicts_report_the_first_registration() {
    check_conflict(
        InMemoryEventStore::new()
            .with_chaos(ChaosConfig::deterministic().with_version_conflict_probability(1.0)),
    )
    .await;
}

#[tokio::test]
async fn no_registration_means_no_conflict_and_no_consumed_budget() {
    // Given no stream on which to inject a version conflict
    let store = DeterministicConflictStore::new(InMemoryEventStore::new(), 2);
    let chaos = InMemoryEventStore::new()
        .with_chaos(ChaosConfig::deterministic().with_version_conflict_probability(1.0));
    // When submitting empty writes, then both pass through, retaining the conflict budget
    assert!(store.append_events(StreamWrites::new()).await.is_ok());
    assert!(chaos.append_events(StreamWrites::new()).await.is_ok());
    check_conflict(store).await;
}
