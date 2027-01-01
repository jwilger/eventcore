//! Independent assertions and deliberate resumption on a shared store.

use std::sync::{Arc, Mutex};

use eventcore::{ProjectionConfig, run_projection};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::{ContractTestEvent, EventCollector};
use eventcore_types::{
    Event, EventStore, Projector, ProjectorCoordinator, StreamId, StreamVersion, StreamWrites,
};

async fn record(store: &InMemoryEventStore, name: &str) -> StreamId {
    let id = StreamId::try_new(name).unwrap();
    let writes = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(0))
        .unwrap()
        .append(ContractTestEvent::new(id.clone()))
        .unwrap();
    let _ = store.append_events(writes).await.unwrap();
    id
}

#[tokio::test]
async fn an_explicit_name_resumes_only_its_own_collection() {
    // Given a named collection with one checkpointed event
    let store = InMemoryEventStore::new();
    let _ = record(&store, "old").await;
    let first = EventCollector::<ContractTestEvent>::named("audit", Arc::default());
    assert_eq!(first.name(), "audit");
    run_projection(first, &store, ProjectionConfig::default())
        .await
        .unwrap();

    // When a new collector uses the same name after another write
    let next = record(&store, "new").await;
    let events = Arc::new(Mutex::new(Vec::<ContractTestEvent>::new()));
    run_projection(
        EventCollector::named("audit", events.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .unwrap();

    // Then only the new event is delivered
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].stream_id(), &next);
}

#[tokio::test]
async fn a_fresh_collector_reads_the_same_history_even_while_the_first_name_is_locked() {
    // Given a completed collection and an active leader under its name
    let store = InMemoryEventStore::new();
    let id = record(&store, "first").await;
    let first = EventCollector::<ContractTestEvent>::new(Arc::default());
    let name = first.name().to_owned();
    run_projection(first, &store, ProjectionConfig::default())
        .await
        .unwrap();
    let _leader = store.try_acquire(&name).await.unwrap();

    // When a second collector starts on the same store
    let events = Arc::new(Mutex::new(Vec::<ContractTestEvent>::new()));
    run_projection(
        EventCollector::new(events.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .unwrap();

    // Then neither the lock nor the checkpoint is shared
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].stream_id(), &id);
}
