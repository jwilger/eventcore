//! Runs one typed command or projector against a Given history and reports
//! what it read.
//!
//! These two functions are what [`Application::run`](crate::Application::run)
//! calls after it has turned an example into Rust values. Call them directly
//! for a command or projector that cannot be bound, working with your own
//! event and command types in place of [`Fact`](crate::Fact)s. Nothing here
//! compares contracts or scopes.
//!
//! Each call uses a fresh in-memory store and a single attempt. Before the
//! code under check sees the Given events, they are written to the store and
//! read back, so it receives them as they decode from stored JSON, serde
//! defaults included. A Given event whose JSON changes on that round trip
//! fails the run. Fields that serde skips are invisible to this comparison.
//!
//! Command-state snapshots are not exercised: the store a probe runs against
//! keeps none.

use std::{collections::HashMap, fmt::Debug, sync::Mutex};

use eventcore::{RetryPolicy, execute};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    BatchSize, CommandError, CommandLogic, CommandStateSnapshotId, CommandStreams, Event,
    EventFilter, EventPage, EventReader, EventStore, EventStoreError, EventStream,
    EventStreamSlice, NewEvents, Operation, Projector, StreamDeclarations, StreamId,
    StreamPosition, StreamResolver, StreamVersion, StreamWrites,
};

/// What one run read and applied.
///
/// The trace is what makes isolation testable. Put an event the decision must
/// not see into the Given, and assert that its index is absent from
/// [`applied`](Trace::applied).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trace {
    /// The streams the command declared statically, in the order `execute`
    /// read them. Empty for a projector.
    pub declared: Vec<StreamId>,
    /// Every stream the command read, in order, including streams that were
    /// empty. The entries after the declared streams were discovered by the
    /// command's stream resolver. Empty for a projector.
    pub reads: Vec<StreamId>,
    /// Zero-based indices into the Given list, in the order the events reached
    /// `apply`. A command receives events in the order `execute` folds the
    /// streams it read, which can differ from the order of the Given list.
    pub applied: Vec<usize>,
}

/// The result of a probe together with its [`Trace`].
#[derive(Debug)]
pub struct Observation<T> {
    /// What the run read and applied.
    pub trace: Trace,
    /// What the run produced: see [`command`] and [`project`].
    pub result: T,
}

#[derive(Default)]
struct Calls {
    declared: Vec<StreamId>,
    applied: Vec<StreamId>,
    emitted: Vec<LogicalEvent>,
}

impl Calls {
    fn trace(
        self,
        reads: Vec<StreamId>,
        indices: &HashMap<StreamId, Vec<usize>>,
    ) -> Result<Trace, String> {
        if self.declared.is_empty() || !reads.starts_with(&self.declared) {
            return Err("command declarations and reads diverged".into());
        }
        // Consume each read stream independently: read order need not be apply order.
        let mut pending = HashMap::new();
        for id in &reads {
            let stream = indices.get(id).map_or(&[][..], Vec::as_slice);
            if pending.insert(id, stream.iter()).is_some() {
                return Err("repeated command stream read".into());
            }
        }
        let mut applied = Vec::new();
        for id in self.applied {
            let index = pending
                .get_mut(&id)
                .and_then(Iterator::next)
                .ok_or("command applied unexpected event")?;
            applied.push(*index);
        }
        if pending.values_mut().any(|events| events.next().is_some()) {
            return Err("command did not apply all read events".into());
        }
        Ok(Trace {
            declared: self.declared,
            reads,
            applied,
        })
    }
}

struct ObservedCommand<'a, C> {
    inner: C,
    calls: &'a Mutex<Calls>,
}

impl<C: CommandStreams> CommandStreams for ObservedCommand<'_, C> {
    fn stream_declarations(&self) -> StreamDeclarations {
        let declarations = self.inner.stream_declarations();
        if let Ok(mut calls) = self.calls.lock() {
            calls.declared.extend(declarations.iter().cloned());
        }
        declarations
    }
}

impl<C: CommandLogic> CommandLogic for ObservedCommand<'_, C> {
    type Event = C::Event;
    type State = C::State;

    fn apply(&self, state: Self::State, event: &Self::Event) -> Self::State {
        let id = event.stream_id().clone();
        if let Ok(mut calls) = self.calls.lock() {
            calls.applied.push(id);
        }
        self.inner.apply(state, event)
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        let events = Vec::from(self.inner.handle(state)?);
        let emitted = logical_events(&events).map_err(CommandError::ValidationError)?;
        if let Ok(mut calls) = self.calls.lock() {
            calls.emitted = emitted;
        }
        Ok(events.into())
    }

    fn stream_resolver(&self) -> Option<&(dyn StreamResolver<Self::State> + Sync)> {
        self.inner.stream_resolver()
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        self.inner.command_state_snapshot_id()
    }

    fn serialize_command_state_snapshot(
        &self,
        state: &Self::State,
    ) -> Result<serde_json::Value, CommandError> {
        self.inner.serialize_command_state_snapshot(state)
    }

    fn deserialize_command_state_snapshot(
        &self,
        state: serde_json::Value,
    ) -> Result<Self::State, CommandError> {
        self.inner.deserialize_command_state_snapshot(state)
    }
}

struct ObservedStore<'a> {
    store: &'a InMemoryEventStore,
    reads: Mutex<Vec<StreamId>>,
}

impl EventStore for ObservedStore<'_> {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.reads
            .lock()
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::ReadStream,
            })?
            .push(id.clone());
        self.store.read_stream(id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        self.store.append_events(writes).await
    }
}

async fn seed<E: Event>(given: Vec<E>) -> Result<InMemoryEventStore, EventStoreError> {
    let store = InMemoryEventStore::new();
    let mut writes = StreamWrites::new();
    for event in given {
        writes = writes
            .register_stream(event.stream_id().clone(), StreamVersion::new(0))?
            .append(event)?;
    }
    let _ = store.append_events(writes).await?;
    Ok(store)
}

type LogicalEvent = (StreamId, serde_json::Value);

fn logical_event(event: &impl Event) -> Result<LogicalEvent, String> {
    let value = serde_json::to_value(event).map_err(|_| "event serialization failed")?;
    Ok((event.stream_id().clone(), value))
}

fn logical_events(events: &[impl Event]) -> Result<Vec<LogicalEvent>, String> {
    events.iter().map(logical_event).collect()
}

async fn log<E: Event>(
    store: &InMemoryEventStore,
    records: &[LogicalEvent],
) -> Result<Vec<(E, StreamPosition)>, String> {
    let expected = records.len();
    let events = store
        .read_events(
            EventFilter::all(),
            EventPage::first(BatchSize::new(expected)),
        )
        .await
        .map_err(|_| "global event log read failed")?;
    // Even a successful page must contain the complete expected history.
    if events.len() != expected {
        return Err(format!(
            "expected {expected} events, reader returned {}",
            events.len()
        ));
    }
    for (index, ((event, _), original)) in events.iter().zip(records).enumerate() {
        if &logical_event(event)? != original {
            return Err(format!("event {index} changed during persistence"));
        }
    }
    Ok(events)
}

async fn replay<E: Event>(
    given: Vec<E>,
    records: &[LogicalEvent],
) -> Result<Vec<(E, StreamPosition)>, String> {
    let store = seed(given).await.map_err(|_| "history seeding failed")?;
    log(&store, records).await
}

/// Executes a command once against a Given history and returns what it
/// committed.
///
/// The Given events are appended to a fresh in-memory store, each to the
/// stream its `stream_id` names, in the order given. The command then runs
/// through `eventcore::execute` with retries disabled.
///
/// The inner result is `Ok` with the events the command committed, in order
/// and without the Given events, or `Err` with the
/// `CommandError::BusinessRuleViolation` the command returned, which the
/// caller can downcast to its refusal type. An empty `Ok` means the command
/// succeeded and committed nothing.
///
/// Build the outcome you compare from this result, never from the scenario's
/// expected result.
///
/// # Errors
///
/// Returns a message when the run produced no usable evidence:
///
/// - a Given or committed event does not serialize, or reads back from the
///   store different from what was written;
/// - the command fails with an error other than a refusal, including a store
///   error, a validation error and a version conflict;
/// - the recorded reads and `apply` calls are inconsistent, for example a
///   stream was read twice or an event read from the store never reached
///   `apply`.
///
/// The messages leave out application error text and stream IDs.
///
/// # Examples
///
/// ```
/// use eventcore_check::probe;
/// # use eventcore_types::{
/// #     CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations, StreamId,
/// # };
/// # use schemars::JsonSchema;
/// # use serde::{Deserialize, Serialize};
/// #
/// # #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
/// # enum LibraryEvent {
/// #     CopyAcquired {
/// #         #[schemars(with = "String")]
/// #         copy: StreamId,
/// #         title: String,
/// #     },
/// # }
/// #
/// # impl Event for LibraryEvent {
/// #     fn stream_id(&self) -> &StreamId {
/// #         match self {
/// #             LibraryEvent::CopyAcquired { copy, .. } => copy,
/// #         }
/// #     }
/// #
/// #     fn event_type_name() -> &'static str {
/// #         "LibraryEvent"
/// #     }
/// # }
/// #
/// # #[derive(Deserialize, JsonSchema)]
/// # struct AcquireCopy {
/// #     #[schemars(with = "String")]
/// #     copy: StreamId,
/// #     title: String,
/// # }
/// #
/// # impl CommandStreams for AcquireCopy {
/// #     fn stream_declarations(&self) -> StreamDeclarations {
/// #         StreamDeclarations::single(self.copy.clone())
/// #     }
/// # }
/// #
/// # #[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
/// # enum AcquireCopyError {
/// #     #[error("this copy is already in the library")]
/// #     CopyAlreadyAcquired,
/// # }
/// #
/// # impl CommandLogic for AcquireCopy {
/// #     type Event = LibraryEvent;
/// #     type State = bool;
/// #
/// #     fn apply(&self, _already_acquired: bool, _event: &LibraryEvent) -> bool {
/// #         true
/// #     }
/// #
/// #     fn handle(&self, already_acquired: bool) -> Result<NewEvents<LibraryEvent>, CommandError> {
/// #         if already_acquired {
/// #             return Err(CommandError::business_rule_violated(
/// #                 AcquireCopyError::CopyAlreadyAcquired,
/// #             ));
/// #         }
/// #         Ok(vec![LibraryEvent::CopyAcquired {
/// #             copy: self.copy.clone(),
/// #             title: self.title.clone(),
/// #         }]
/// #         .into())
/// #     }
/// # }
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), String> {
/// let copy = StreamId::try_new("copy-7").map_err(|error| error.to_string())?;
/// let acquired = LibraryEvent::CopyAcquired {
///     copy: copy.clone(),
///     title: "Dune".to_string(),
/// };
/// let acquire = AcquireCopy {
///     copy: copy.clone(),
///     title: "Dune".to_string(),
/// };
///
/// // Given that the copy was acquired, acquiring it again is refused.
/// let observation = probe::command(acquire, vec![acquired]).await?;
///
/// assert!(matches!(
///     observation.result,
///     Err(CommandError::BusinessRuleViolation(_))
/// ));
/// // The command read its one stream and was shown the Given event.
/// assert_eq!(observation.trace.reads, [copy]);
/// assert_eq!(observation.trace.applied, [0]);
/// # Ok(())
/// # }
/// ```
pub async fn command<C: CommandLogic>(
    command: C,
    given: Vec<C::Event>,
) -> Result<Observation<Result<Vec<C::Event>, CommandError>>, String> {
    let mut indices = HashMap::<StreamId, Vec<usize>>::new();
    for (index, event) in given.iter().enumerate() {
        indices
            .entry(event.stream_id().clone())
            .or_default()
            .push(index);
    }
    let history = given.len();
    let mut records = logical_events(&given)?;
    let decoded = replay(given, &records).await?;
    // Memory stream reads clone typed values. Seed those reads with the same
    // representation a projector receives, never the original fixture.
    let store = seed(decoded.into_iter().map(|(event, _)| event).collect())
        .await
        .map_err(|_| "history seeding failed")?;
    let observed = ObservedStore {
        store: &store,
        reads: Mutex::default(),
    };
    let calls = Mutex::new(Calls::default());
    let command = ObservedCommand {
        inner: command,
        calls: &calls,
    };
    let outcome = execute(&observed, command, RetryPolicy::new().max_retries(0)).await;
    let reads = observed
        .reads
        .into_inner()
        .map_err(|_| "command read trace unavailable")?;
    let mut calls = calls
        .into_inner()
        .map_err(|_| "command call trace unavailable")?;
    records.append(&mut calls.emitted);
    let trace = calls.trace(reads, &indices)?;
    let result = match outcome {
        Ok(_) => Ok(log(&store, &records)
            .await?
            .into_iter()
            .skip(history)
            .map(|(event, _)| event)
            .collect()),
        Err(error @ CommandError::BusinessRuleViolation(_)) => Err(error),
        Err(_) => return Err("command execution failed".into()),
    };
    Ok(Observation { trace, result })
}

/// Applies a Given history to a projector and returns the context it built.
///
/// The Given events are appended to a fresh in-memory store and read back in
/// one page, and each is passed to `Projector::apply` in order, with the
/// position the store assigned and a context that starts as
/// `P::Context::default()`. The final context is the result, and
/// [`Trace::applied`] lists every index in order.
///
/// The projector is called directly. `run_projection` is not involved, so
/// checkpoints, leadership, `on_error`, `on_decode_error` and retries play
/// no part. An unreadable page fails before the first call to `apply`, and
/// the first error from `apply` ends the run.
///
/// # Errors
///
/// Returns a message if a Given event does not serialize or reads back
/// changed, or if `apply` returns an error, in which case the message gives
/// the index of the event. The projector's own error is left out.
pub async fn project<P: Projector>(
    mut projector: P,
    given: Vec<P::Event>,
) -> Result<Observation<P::Context>, String>
where
    P::Event: Event,
    P::Context: Default,
    P::Error: Debug,
{
    let records = logical_events(&given)?;
    let decoded = replay(given, &records).await?;
    let mut result = P::Context::default();
    let mut trace = Trace::default();
    for (index, (event, position)) in decoded.into_iter().enumerate() {
        projector
            .apply(event, position, &mut result)
            .map_err(|_| format!("projector failed at event {index}"))?;
        trace.applied.push(index);
    }
    Ok(Observation { trace, result })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[derive(Clone, serde::Serialize, serde::Deserialize)]
    struct Tick(StreamId);

    impl Event for Tick {
        fn stream_id(&self) -> &StreamId {
            &self.0
        }

        fn event_type_name() -> &'static str {
            "tick"
        }
    }

    struct Counter(StreamId);

    impl CommandStreams for Counter {
        fn stream_declarations(&self) -> StreamDeclarations {
            StreamDeclarations::single(self.0.clone())
        }
    }

    impl CommandLogic for Counter {
        type Event = Tick;
        type State = u64;

        fn apply(&self, state: u64, _: &Tick) -> u64 {
            state + 1
        }

        fn handle(&self, _: u64) -> Result<NewEvents<Tick>, CommandError> {
            Ok(NewEvents::default())
        }

        fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
            Some(CommandStateSnapshotId::try_new("counter".to_owned()).unwrap())
        }

        fn serialize_command_state_snapshot(&self, state: &u64) -> Result<Value, CommandError> {
            Ok(Value::from(*state))
        }

        fn deserialize_command_state_snapshot(&self, state: Value) -> Result<u64, CommandError> {
            Ok(state.as_u64().unwrap())
        }
    }

    #[test]
    fn forwards_snapshot_hooks_even_though_a_fresh_store_never_restores() {
        let command = ObservedCommand {
            inner: Counter(StreamId::try_new("main".to_owned()).unwrap()),
            calls: &Mutex::default(),
        };
        assert_eq!(
            command.command_state_snapshot_id(),
            command.inner.command_state_snapshot_id()
        );
        let snapshot = command.serialize_command_state_snapshot(&42).unwrap();
        assert_eq!(snapshot, Value::from(42));
        assert_eq!(
            command
                .deserialize_command_state_snapshot(snapshot)
                .unwrap(),
            42
        );
    }

    #[test]
    fn interleaved_apply_calls_consume_occurrences_not_read_order() {
        let a = StreamId::try_new("a".to_owned()).unwrap();
        let b = StreamId::try_new("b".to_owned()).unwrap();
        let indices = HashMap::from([(a.clone(), vec![0, 1]), (b.clone(), vec![2])]);
        let calls = Mutex::default();
        let command = ObservedCommand {
            inner: Counter(a.clone()),
            calls: &calls,
        };
        let _ = command.stream_declarations();
        let state = [a.clone(), b.clone(), a.clone()]
            .into_iter()
            .fold(0, |state, id| command.apply(state, &Tick(id)));
        assert_eq!(state, 3);
        let trace = calls
            .into_inner()
            .unwrap()
            .trace(vec![a, b], &indices)
            .unwrap();
        assert_eq!(trace.applied, [0, 2, 1]);
    }

    #[test]
    fn inconsistent_command_evidence_fails_closed() {
        let a = StreamId::try_new("a".to_owned()).unwrap();
        let b = StreamId::try_new("b".to_owned()).unwrap();
        let indices = HashMap::from([(a.clone(), vec![0]), (b.clone(), vec![1])]);
        let trace = |declared: &[StreamId], reads: &[StreamId], applied: &[StreamId]| {
            Calls {
                declared: declared.to_vec(),
                applied: applied.to_vec(),
                emitted: Vec::new(),
            }
            .trace(reads.to_vec(), &indices)
        };
        let main = std::slice::from_ref(&a);
        assert!(trace(&[], main, main).is_err());
        assert!(trace(std::slice::from_ref(&b), main, main).is_err());
        assert!(trace(main, &[a.clone(), a.clone()], main).is_err());
        assert!(trace(main, main, &[]).is_err());
        assert!(trace(main, main, &[a.clone(), a.clone()]).is_err());
        assert!(trace(main, main, &[a.clone(), b]).is_err());
    }
}
