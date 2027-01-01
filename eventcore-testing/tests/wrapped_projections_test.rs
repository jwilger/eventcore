//! Projection behavior is independent of command fault injection.

use std::sync::{Arc, Mutex};

use eventcore::{ProjectionConfig, run_projection};
use eventcore_memory::{InMemoryEventStore, InMemoryProjectorCoordinator};
use eventcore_testing::{
    ChaosConfig, ChaosEventStore, ChaosEventStoreExt, ContractTestEvent,
    DeterministicConflictStore, EventCollector, test_coordination_second_instance_blocked,
    test_positioned_decode_failure,
};
use eventcore_types::{
    CheckpointStore, EventStore, ProjectorCoordinator, StreamId, StreamVersion, StreamWrites,
};

#[tokio::test]
async fn projections_share_history_checkpoints_and_leadership_through_nested_adapters() {
    // Given a recorded event and a pair of wrappers that reject every command operation
    let store = InMemoryEventStore::new();
    let id = StreamId::try_new("copy").unwrap();
    let writes = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(0))
        .unwrap()
        .append(ContractTestEvent::new(id))
        .unwrap();
    let _ = store.append_events(writes).await.unwrap();
    let wrapped = Arc::new(DeterministicConflictStore::new(
        (&store).with_chaos(ChaosConfig::deterministic().with_failure_probability(1.0)),
        1,
    ));
    assert!(std::ptr::eq(*wrapped.inner().inner(), &store));
    let events = Arc::new(Mutex::new(Vec::<ContractTestEvent>::new()));

    // When two wrapped runs and a bare-store run share one checkpoint
    for _ in 0..2 {
        run_projection(
            EventCollector::named("audit", events.clone()),
            &wrapped,
            ProjectionConfig::default(),
        )
        .await
        .unwrap();
    }
    run_projection(
        EventCollector::named("audit", events.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .unwrap();

    // Then all runs used the same position and released the same lock
    assert_eq!(events.lock().unwrap().len(), 1);
    let position = wrapped.load("audit").await.unwrap().unwrap();
    wrapped.save("copy", position).await.unwrap();
    assert_eq!(store.load("copy").await.unwrap(), Some(position));
    let guard = store.try_acquire("audit").await.unwrap();
    let error = wrapped.try_acquire("audit").await.err().unwrap();
    fn contention<C: ProjectorCoordinator>(_: &C, error: &C::Error) -> bool {
        C::is_contention(error)
    }
    assert!(contention(&wrapped, &error));
    store.release(guard).await.unwrap();
}

#[tokio::test]
async fn adapters_preserve_individual_decode_results() {
    // Given a wrapped reader, when reading valid rows either side of an incompatible
    // event, then the shared contract checks all three positions and results.
    test_positioned_decode_failure(|| {
        Arc::new(DeterministicConflictStore::new(
            InMemoryEventStore::new().with_chaos(ChaosConfig::default()),
            0,
        ))
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn adapters_can_share_a_coordinator_without_checkpoint_storage() {
    // Given a standalone coordinator, when another caller asks for the same name,
    // then it is excluded even though this type cannot persist checkpoints.
    test_coordination_second_instance_blocked(|| {
        Arc::new(DeterministicConflictStore::new(
            ChaosEventStore::new(InMemoryProjectorCoordinator::new(), ChaosConfig::default()),
            0,
        ))
    })
    .await
    .unwrap();
}
