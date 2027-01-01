use crate::event_collector::EventCollector;

// Simple test event for unit tests
#[derive(Debug, Clone, PartialEq)]
struct TestEvent {
    id: u32,
}

#[test]
fn new_collector_has_empty_events() {
    use std::sync::{Arc, Mutex};

    // Given: A newly created EventCollector
    let storage: Arc<Mutex<Vec<TestEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let collector = EventCollector::new(storage);

    // When: We retrieve the events
    let events = collector.events();

    // Then: The events vector is empty
    assert!(events.is_empty());
}

#[test]
fn collects_event_via_projector_apply() {
    use eventcore_types::{Projector, StreamPosition};
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    // Given: An EventCollector
    let storage: Arc<Mutex<Vec<TestEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let mut collector = EventCollector::new(storage);
    let event = TestEvent { id: 42 };
    let position = StreamPosition::new(Uuid::nil());

    // When: We apply an event via the Projector trait
    let result = collector.apply(event.clone(), position, &mut ());

    // Then: The apply succeeded and the event is collected
    assert!(result.is_ok());
    assert_eq!(collector.events(), vec![event]);
}

#[test]
fn events_accessible_after_collector_moved() {
    use eventcore_types::{Projector, StreamPosition};
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    // Given: Shared storage and a collector using that storage
    let storage: Arc<Mutex<Vec<TestEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let collector = EventCollector::new(storage.clone());

    // When: Collector is moved (simulates move into run_projection) and events are applied
    let mut moved_collector = collector;
    let event = TestEvent { id: 99 };
    let position = StreamPosition::new(Uuid::nil());
    let _ = moved_collector.apply(event.clone(), position, &mut ());

    // Then: Events are accessible through the original storage handle
    let events = storage.lock().unwrap();
    assert_eq!(*events, vec![event]);
}

#[test]
fn default_names_are_stable_and_independent_even_with_shared_storage() {
    use eventcore_types::Projector;
    use std::sync::{Arc, Mutex};

    let storage = Arc::new(Mutex::new(Vec::<TestEvent>::new()));
    let first = EventCollector::new(storage.clone());
    let second = EventCollector::new(storage);
    let name = first.name().to_owned();
    assert!(!name.is_empty());
    assert_ne!(name, second.name());
    assert_eq!(name, first.name());
}
