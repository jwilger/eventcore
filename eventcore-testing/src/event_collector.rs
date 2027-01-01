//! A projector that records every event it is given, for assertions in tests.

use eventcore_types::{Projector, StreamPosition};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

/// A [`Projector`] that appends each event it receives to a shared `Vec`.
///
/// Run a collector with `run_projection` to see the events of type `E` from
/// all streams of a store in the order the store delivers them. The caller
/// keeps a clone of the `Arc` it passes to [`EventCollector::new`] and reads
/// the events from it after the run, because `run_projection` takes the
/// collector by value.
///
/// The collector never fails: its error type is [`Infallible`] and it needs no
/// context.
///
/// Its projector name is always `event-collector`. A store keeps one checkpoint
/// and grants one leadership lock per projector name, so every collector run
/// against the same store shares both: a second collector receives only the
/// events recorded after the first one ran, and two collectors cannot run on
/// one store at the same time
/// ([#65](https://github.com/jwilger/eventcore/issues/65)). A batch-mode run
/// also delivers at most 1,000 events
/// ([#56](https://github.com/jwilger/eventcore/issues/56)). For more than one
/// read of a store in a test, write a projector with a name of its own.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
///
/// use eventcore::{ProjectionConfig, StreamId, run_projection};
/// use eventcore_memory::InMemoryEventStore;
/// use eventcore_testing::{ContractTestEvent, EventCollector};
/// use eventcore_types::{EventStore, StreamVersion, StreamWrites};
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let store = InMemoryEventStore::new();
/// let copy = StreamId::try_new("copy-7")?;
/// let writes = StreamWrites::new()
///     .register_stream(copy.clone(), StreamVersion::new(0))?
///     .append(ContractTestEvent::new(copy))?;
/// store.append_events(writes).await?;
///
/// let collected = Arc::new(Mutex::new(Vec::<ContractTestEvent>::new()));
/// run_projection(
///     EventCollector::new(collected.clone()),
///     &store,
///     ProjectionConfig::default(),
/// )
/// .await?;
///
/// assert_eq!(collected.lock().expect("no panic while collecting").len(), 1);
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct EventCollector<E> {
    events: Arc<Mutex<Vec<E>>>,
}

impl<E> EventCollector<E> {
    /// Creates a collector that pushes events onto `storage`.
    ///
    /// Events already in `storage` are kept, and new ones are added after them.
    pub fn new(storage: Arc<Mutex<Vec<E>>>) -> Self {
        Self { events: storage }
    }

    /// Returns a copy of the events collected so far, in the order received.
    ///
    /// # Panics
    ///
    /// Panics if the storage mutex is poisoned, which happens when another
    /// thread panicked while holding it.
    pub fn events(&self) -> Vec<E>
    where
        E: Clone,
    {
        self.events
            .lock()
            .expect("EventCollector mutex poisoned - a test panicked while holding the lock")
            .clone()
    }
}

impl<E: Send + 'static> Projector for EventCollector<E> {
    type Event = E;
    type Error = Infallible;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.events
            .lock()
            .expect("EventCollector mutex poisoned - a test panicked while holding the lock")
            .push(event);
        Ok(())
    }

    fn name(&self) -> &str {
        "event-collector"
    }
}

#[cfg(test)]
#[path = "event_collector.test.rs"]
mod tests;
