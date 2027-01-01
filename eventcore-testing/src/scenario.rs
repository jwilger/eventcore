//! Given/When/Then tests of a single command against an in-memory store.

use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    CommandLogic, Event, EventStore, StreamId, StreamVersion, StreamWrites, collect_events,
};

/// A Given/When/Then test of one command.
///
/// A scenario owns an empty `InMemoryEventStore`.
/// [`given_events`](TestScenario::given_events) appends the facts the command
/// should find, [`when`](TestScenario::when) runs the command through
/// [`execute`](eventcore::execute) with the default retry policy, and the
/// [`ScenarioResult`] it returns asserts on the outcome and on what the store
/// then holds. Because the command goes through `execute`, the scenario also
/// checks that the command declares the streams it reads and writes, which a
/// test calling `apply` and `handle` directly does not.
///
/// A scenario ends with its command. To run several commands in sequence, to
/// assert on a read model, or to inject a store fault, use a store directly:
/// the scenario gives no access to its store or its retry policy.
///
/// # Examples
///
/// ```
/// use eventcore::{
///     Command, CommandError, CommandLogic, Event, NewEvents, StreamId, require,
/// };
/// use eventcore_testing::TestScenario;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// enum LibraryEvent {
///     CopyAcquired { copy: StreamId },
///     CopyLent { copy: StreamId, member: StreamId },
/// }
/// #
/// # impl Event for LibraryEvent {
/// #     fn stream_id(&self) -> &StreamId {
/// #         match self {
/// #             LibraryEvent::CopyAcquired { copy } | LibraryEvent::CopyLent { copy, .. } => copy,
/// #         }
/// #     }
/// #
/// #     fn event_type_name() -> &'static str {
/// #         "LibraryEvent"
/// #     }
/// # }
///
/// #[derive(Debug, thiserror::Error)]
/// #[error("the copy is not on the shelf")]
/// struct CopyNotOnShelf;
/// #
/// # impl From<CopyNotOnShelf> for CommandError {
/// #     fn from(error: CopyNotOnShelf) -> Self {
/// #         CommandError::business_rule_violated(error)
/// #     }
/// # }
///
/// #[derive(Command)]
/// struct LendCopy {
///     #[stream]
///     copy: StreamId,
///     member: StreamId,
/// }
///
/// impl CommandLogic for LendCopy {
///     type Event = LibraryEvent;
///     /// Whether the copy is on the shelf.
///     type State = bool;
///
///     fn apply(&self, _on_shelf: bool, event: &LibraryEvent) -> bool {
///         matches!(event, LibraryEvent::CopyAcquired { .. })
///     }
///
///     fn handle(&self, on_shelf: bool) -> Result<NewEvents<LibraryEvent>, CommandError> {
///         require!(on_shelf, CopyNotOnShelf);
///         Ok(vec![LibraryEvent::CopyLent {
///             copy: self.copy.clone(),
///             member: self.member.clone(),
///         }]
///         .into())
///     }
/// }
///
/// # #[tokio::main]
/// # async fn main() {
/// let dune = StreamId::try_new("copy-7").expect("a valid stream ID");
/// let ada = StreamId::try_new("member-12").expect("a valid stream ID");
/// let acquired = LibraryEvent::CopyAcquired { copy: dune.clone() };
/// let lent = LibraryEvent::CopyLent {
///     copy: dune.clone(),
///     member: ada.clone(),
/// };
/// let lend = || LendCopy {
///     copy: dune.clone(),
///     member: ada.clone(),
/// };
///
/// // A copy on the shelf can be lent.
/// let _ = TestScenario::new()
///     .given_events(dune.clone(), vec![acquired.clone()])
///     .await
///     .when(lend())
///     .await
///     .succeeded()
///     .then_events(vec![acquired.clone(), lent.clone()]);
///
/// // A copy that is already out cannot.
/// let _ = TestScenario::new()
///     .given_events(dune.clone(), vec![acquired, lent])
///     .await
///     .when(lend())
///     .await
///     .failed_with(CopyNotOnShelf)
///     .then_event_count(2);
/// # }
/// ```
pub struct TestScenario {
    store: InMemoryEventStore,
}

impl Default for TestScenario {
    fn default() -> Self {
        Self::new()
    }
}

impl TestScenario {
    /// Creates a scenario whose store holds no events.
    pub fn new() -> Self {
        Self {
            store: InMemoryEventStore::new(),
        }
    }

    /// Appends `events` to the end of one stream, bypassing commands.
    ///
    /// The events are written in one append at the stream's current version, so
    /// calls for the same stream add to it in call order and calls for different
    /// streams build up the history across streams. No command's rules are
    /// consulted: a Given may describe a history that no sequence of commands
    /// would produce. An empty `events` does nothing.
    ///
    /// # Panics
    ///
    /// Panics if an event's own `stream_id()` differs from `stream_id`, or if
    /// the stream cannot be read or appended to.
    pub async fn given_events<E: Event>(self, stream_id: StreamId, events: Vec<E>) -> Self {
        if events.is_empty() {
            return self;
        }

        let stream = self
            .store
            .read_stream::<E>(stream_id.clone())
            .await
            .expect("reading stream for test setup should not fail");
        let existing = collect_events(stream)
            .await
            .expect("collecting stream for test setup should not fail");
        let current_version = StreamVersion::new(existing.len());

        let mut writes = StreamWrites::new()
            .register_stream(stream_id, current_version)
            .expect("registering stream for test setup should not fail");

        for event in events {
            writes = writes
                .append(event)
                .expect("appending event for test setup should not fail");
        }

        let _ = self
            .store
            .append_events(writes)
            .await
            .expect("appending events for test setup should not fail");

        self
    }

    /// Executes `command` and captures its outcome and the store's events.
    ///
    /// The command runs through [`execute`](eventcore::execute) with
    /// `RetryPolicy::new()`. Afterwards an [`EventCollector`](crate::EventCollector)
    /// gathers the events of type `C::Event` from all streams, Givens included, in
    /// the order they were stored. The batch run drains all available pages.
    ///
    /// The `ExecutionResponse` of a successful command is discarded, so a scenario
    /// cannot assert on the number of attempts.
    ///
    /// # Panics
    ///
    /// Panics if collection fails, even if the command itself failed. This is
    /// a test setup or projection failure, not a command refusal: assertions
    /// must never run against partial history.
    pub async fn when<C>(self, command: C) -> ScenarioResult<C::Event>
    where
        C: CommandLogic,
        C::Event: Clone + PartialEq + std::fmt::Debug,
    {
        let result = eventcore::execute(&self.store, command, eventcore::RetryPolicy::new()).await;

        let storage: std::sync::Arc<std::sync::Mutex<Vec<C::Event>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = crate::EventCollector::new(storage.clone());
        eventcore::run_projection(
            collector,
            &self.store,
            eventcore::ProjectionConfig::default(),
        )
        .await
        .expect("TestScenario could not collect events after command execution");

        let all_events = storage.lock().unwrap().clone();

        ScenarioResult {
            result: result.map(|_| ()),
            all_events,
        }
    }
}

/// The outcome of a [`TestScenario`]: whether the command succeeded, and the
/// events the store held afterwards.
///
/// Returned by [`TestScenario::when`]. Each assertion panics with a message on
/// failure and returns `&Self` on success, so assertions chain.
pub struct ScenarioResult<E> {
    result: Result<(), eventcore_types::CommandError>,
    all_events: Vec<E>,
}

impl<E: PartialEq + std::fmt::Debug> ScenarioResult<E> {
    /// Asserts that the command succeeded.
    ///
    /// # Panics
    ///
    /// Panics with the command's error if it failed.
    pub fn succeeded(&self) -> &Self {
        assert!(
            self.result.is_ok(),
            "expected command to succeed, got: {:?}",
            self.result.as_ref().err()
        );
        self
    }

    /// Asserts that the command failed with an error that reads the same as
    /// `expected`.
    ///
    /// `expected` is converted into a [`CommandError`](eventcore_types::CommandError),
    /// so a refusal can be given as the application's own error type, the value
    /// passed to `require!`. The comparison is between the two errors' `Display`
    /// text and not their types or variants: any error with the same message
    /// passes.
    ///
    /// # Panics
    ///
    /// Panics if the command succeeded or its error has a different message.
    pub fn failed_with<Err: Into<eventcore_types::CommandError>>(&self, expected: Err) -> &Self {
        let expected_error = expected.into();
        match &self.result {
            Err(actual) => {
                assert_eq!(
                    actual.to_string(),
                    expected_error.to_string(),
                    "command error mismatch"
                );
            }
            Ok(()) => panic!(
                "expected command to fail with {}, but it succeeded",
                expected_error
            ),
        }
        self
    }

    /// Asserts that the store holds exactly `expected`.
    ///
    /// The comparison covers every event in the store and their order, so
    /// `expected` starts with the Given events in the order they were appended,
    /// followed by what the command recorded. For a refused command it is the
    /// Givens alone.
    ///
    /// # Panics
    ///
    /// Panics if the events differ.
    pub fn then_events(&self, expected: Vec<E>) -> &Self {
        assert_eq!(
            self.all_events, expected,
            "events in store should match expected"
        );
        self
    }

    /// Asserts that the store holds `expected` events, Givens included.
    ///
    /// # Panics
    ///
    /// Panics if the count differs.
    pub fn then_event_count(&self, expected: usize) -> &Self {
        assert_eq!(
            self.all_events.len(),
            expected,
            "expected {} events, found {}",
            expected,
            self.all_events.len()
        );
        self
    }
}
