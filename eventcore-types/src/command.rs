use std::collections::HashSet;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use thiserror::Error;

use crate::errors::CommandError;
use crate::snapshot::CommandStateSnapshotId;
use crate::store::StreamId;

/// The streams a command declares before it runs: an ordered, non-empty list
/// of distinct [`StreamId`]s.
///
/// A command returns one from [`CommandStreams::stream_declarations`]. The
/// executor reads the declared streams in the order listed here, so the order
/// is also the order in which [`CommandLogic::apply`] sees the streams' events.
/// Together with any streams a [`StreamResolver`] adds, the declared streams
/// form the command's consistency boundary.
///
/// Build one with [`single`](Self::single) for one stream,
/// [`try_from_streams`](Self::try_from_streams) for several, or
/// [`with_participant`](Self::with_participant) to extend an existing value.
/// All three keep the two invariants: at least one stream, and no stream
/// twice.
///
/// # Examples
///
/// ```
/// use eventcore_types::{StreamDeclarations, StreamDeclarationsError, StreamId};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let copy = StreamId::try_new("copy-0042")?;
/// let member = StreamId::try_new("member-1001")?;
///
/// let declarations = StreamDeclarations::try_from_streams([copy.clone(), member.clone()])?;
/// assert_eq!(declarations.len(), 2);
/// assert_eq!(declarations.iter().next(), Some(&copy));
///
/// let duplicate = StreamDeclarations::single(copy.clone()).with_participant(copy.clone());
/// assert_eq!(
///     duplicate,
///     Err(StreamDeclarationsError::DuplicateStream { duplicate: copy }),
/// );
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDeclarations {
    streams: Vec<StreamId>,
}

/// The reason a list of streams was rejected as a [`StreamDeclarations`].
///
/// Both variants describe a mistake in how the command computes its streams,
/// so the usual response is to fix the command or reject the input that
/// produced it before the command is constructed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StreamDeclarationsError {
    /// The list contained no streams. A command must read at least one.
    #[error("commands must declare at least one stream")]
    Empty,
    /// The same stream appeared twice. Deduplicate the list before building
    /// the declarations.
    #[error("duplicate stream declared: {duplicate:?}")]
    DuplicateStream {
        /// The first stream ID found a second time.
        duplicate: StreamId,
    },
}

impl StreamDeclarations {
    /// Builds declarations from any sequence of stream IDs, keeping its order.
    ///
    /// # Errors
    ///
    /// Returns [`StreamDeclarationsError::DuplicateStream`] naming the first
    /// ID that repeats, or [`StreamDeclarationsError::Empty`] when the sequence
    /// yields nothing.
    pub fn try_from_streams<I>(streams: I) -> Result<Self, StreamDeclarationsError>
    where
        I: IntoIterator<Item = StreamId>,
    {
        let mut seen = HashSet::new();
        let mut collected = Vec::new();

        for stream in streams.into_iter() {
            if !seen.insert(stream.clone()) {
                return Err(StreamDeclarationsError::DuplicateStream { duplicate: stream });
            }

            collected.push(stream);
        }

        if collected.is_empty() {
            return Err(StreamDeclarationsError::Empty);
        }

        Ok(Self { streams: collected })
    }

    /// Declares exactly one stream. This cannot fail.
    pub fn single(stream: StreamId) -> Self {
        Self {
            streams: vec![stream],
        }
    }

    /// Returns these declarations with `participant` added as the last stream.
    ///
    /// # Errors
    ///
    /// Returns [`StreamDeclarationsError::DuplicateStream`] if `participant` is
    /// already declared.
    pub fn with_participant(self, participant: StreamId) -> Result<Self, StreamDeclarationsError> {
        let mut streams = self.streams;
        streams.push(participant);
        Self::try_from_streams(streams)
    }

    /// Returns `false` for every value the constructors can produce.
    ///
    /// Declarations always hold at least one stream. The method exists so that
    /// a type with [`len`](Self::len) also has `is_empty`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    /// Returns the number of declared streams, which is at least one.
    #[must_use]
    pub fn len(&self) -> usize {
        self.streams.len()
    }

    /// Iterates over the declared streams in declaration order.
    pub fn iter(&self) -> impl Iterator<Item = &StreamId> {
        self.streams.iter()
    }
}

/// Names the streams a command needs before any of them has been read.
///
/// `CommandStreams` is the supertrait of [`CommandLogic`] that tells the
/// executor where to start. Most commands get their implementation from
/// `#[derive(Command)]` in the `eventcore` crate, which collects the fields
/// marked `#[stream]` in field order and drops repeated IDs. Implement the
/// trait by hand when the set of streams is computed, for example from a list
/// held by the command.
///
/// The executor may call [`stream_declarations`](Self::stream_declarations)
/// more than once for one execution (it asks again on every retry), so the
/// method should depend only on the command's own fields and return the same
/// streams each time.
///
/// # Examples
///
/// ```
/// use eventcore_types::{CommandStreams, StreamDeclarations, StreamId};
///
/// /// Records several new copies at once, one stream per copy.
/// struct AcquireCopies {
///     first: StreamId,
///     rest: Vec<StreamId>,
/// }
///
/// impl CommandStreams for AcquireCopies {
///     fn stream_declarations(&self) -> StreamDeclarations {
///         let mut streams = vec![self.first.clone()];
///         for copy in &self.rest {
///             if !streams.contains(copy) {
///                 streams.push(copy.clone());
///             }
///         }
///         StreamDeclarations::try_from_streams(streams).expect("non-empty and deduplicated")
///     }
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let command = AcquireCopies {
///     first: StreamId::try_new("copy-0042")?,
///     rest: vec![StreamId::try_new("copy-0043")?, StreamId::try_new("copy-0042")?],
/// };
/// assert_eq!(command.stream_declarations().len(), 2);
/// # Ok(())
/// # }
/// ```
pub trait CommandStreams {
    /// Returns the streams this command reads, in the order they are to be
    /// read and folded.
    ///
    /// The signature has no way to report an error, so a command whose streams
    /// could be invalid should be validated when it is constructed.
    fn stream_declarations(&self) -> StreamDeclarations;
}

/// Adds streams to a command's consistency boundary after some of its history
/// has been read.
///
/// Some commands cannot name every stream up front. A desk clerk returning a
/// copy scans a barcode and knows the copy's stream, and only the copy's
/// history says which member borrowed it. Such a command declares what it
/// knows through [`CommandStreams`], implements `StreamResolver` for its state
/// type, and returns itself from [`CommandLogic::stream_resolver`].
///
/// The executor calls
/// [`discover_related_streams`](Self::discover_related_streams) each time it
/// finishes reading one stream, passing the state folded so far. Stream IDs it
/// has not yet scheduled are queued behind the streams already waiting, and
/// IDs it already knows are ignored, so returning a stream twice is harmless.
/// A discovered stream is treated exactly like a declared one: its events are
/// folded into the state, the command may write to it, and its version is
/// checked when the command's events are appended. Discovery runs again from
/// the start on every retry.
///
/// `RetryPolicy::max_streams` limits distinct IDs per attempt, including
/// declared streams (default 1,024). The first excess ID causes a
/// [`CommandError::ValidationError`] before `handle` or append. This guards
/// against chains of new IDs, not a resolver that never returns or builds
/// a very large vector. Return only streams the decision depends on.
///
/// The type parameter is the command's [`CommandLogic::State`]. The guide
/// chapter
/// [Discovering streams at run time](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/tutorial/04-dynamic-streams.md)
/// builds the example below into a full command.
///
/// # Examples
///
/// ```
/// use eventcore_types::{StreamId, StreamResolver};
///
/// struct ReturnCopy {
///     copy: StreamId,
/// }
///
/// /// The member who has the copy, learned from the copy's own history.
/// #[derive(Default)]
/// struct ReturnState {
///     borrower: Option<StreamId>,
/// }
///
/// impl StreamResolver<ReturnState> for ReturnCopy {
///     fn discover_related_streams(&self, state: &ReturnState) -> Vec<StreamId> {
///         state.borrower.iter().cloned().collect()
///     }
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let command = ReturnCopy { copy: StreamId::try_new("copy-0042")? };
/// # let _ = &command.copy;
/// let member = StreamId::try_new("member-1001")?;
///
/// assert!(command.discover_related_streams(&ReturnState::default()).is_empty());
/// let state = ReturnState { borrower: Some(member.clone()) };
/// assert_eq!(command.discover_related_streams(&state), vec![member]);
/// # Ok(())
/// # }
/// ```
pub trait StreamResolver<State> {
    /// Returns the streams that `state` shows the command also needs.
    ///
    /// `state` holds the events of every stream read so far in this attempt,
    /// which may not yet include streams that are still queued. Return an
    /// empty vector when nothing more is needed. The result should be a
    /// function of the command and `state` alone, because the executor calls
    /// the method several times per attempt and again on each retry.
    fn discover_related_streams(&self, state: &State) -> Vec<StreamId>;
}

/// A domain event: a fact that can be stored in a stream and read back.
///
/// Implement `Event` for the type that represents your facts, usually one
/// enum for an application or subsystem, because a command reads every stream
/// in its consistency boundary as a single event type. An event carries the ID
/// of its stream as data, and the whole value is stored as its `serde_json`
/// serialization. Serde attributes on the type therefore define the storage
/// format, and a change to the type is compatible only if every payload
/// already stored still deserializes.
///
/// The supertraits are what storage needs. `Serialize` and `DeserializeOwned`
/// produce and read the stored JSON, and `Clone`, `Send` and `'static` let a
/// backend keep an event and hand it across threads.
///
/// The guide chapter
/// [Events](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/events.md)
/// covers what is stored, how commands and projectors read events, and how to
/// change an event type over time.
///
/// # Examples
///
/// ```
/// use eventcore_types::{Event, StreamId};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// enum LibraryEvent {
///     MemberJoined { member: StreamId, name: String },
///     CopyAcquired { copy: StreamId, title: String },
///     CopyLent { copy: StreamId, member: StreamId },
/// }
///
/// impl Event for LibraryEvent {
///     fn stream_id(&self) -> &StreamId {
///         match self {
///             LibraryEvent::MemberJoined { member, .. } => member,
///             LibraryEvent::CopyAcquired { copy, .. } | LibraryEvent::CopyLent { copy, .. } => {
///                 copy
///             }
///         }
///     }
///
///     fn event_type_name() -> &'static str {
///         "LibraryEvent"
///     }
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let copy = StreamId::try_new("copy-0042")?;
/// let event = LibraryEvent::CopyLent {
///     copy: copy.clone(),
///     member: StreamId::try_new("member-1001")?,
/// };
/// assert_eq!(event.stream_id(), &copy);
/// assert_eq!(
///     serde_json::to_string(&event)?,
///     r#"{"CopyLent":{"copy":"copy-0042","member":"member-1001"}}"#,
/// );
/// # Ok(())
/// # }
/// ```
pub trait Event: Clone + Send + Serialize + DeserializeOwned + 'static {
    /// Returns the ID of the stream this event belongs to.
    ///
    /// The executor calls this on every event a command's
    /// [`handle`](CommandLogic::handle) returns and appends the event to that
    /// stream. The stream must be one the command declared or discovered;
    /// otherwise the execution fails with
    /// [`EventStoreError::UndeclaredStream`](crate::EventStoreError::UndeclaredStream)
    /// and nothing is written.
    fn stream_id(&self) -> &StreamId;

    /// Returns the name under which every value of this type is stored.
    ///
    /// The name belongs to the Rust type, not to a variant: all variants of an
    /// event enum share it. Backends store it beside each event, and
    /// [`EventReader::read_events`](crate::EventReader::read_events) selects
    /// events by it, which is how a projector receives the events of its type
    /// and no others. Commands do not consult the name when they read a
    /// stream.
    ///
    /// This is a persistent routing key. Return a fixed literal independent of
    /// the module path and never change it after writing events, even when
    /// renaming the Rust type. If the key has already changed, declare the old
    /// names in [`PREVIOUS_EVENT_TYPE_NAMES`](Self::PREVIOUS_EVENT_TYPE_NAMES)
    /// or projections silently miss those events.
    fn event_type_name() -> &'static str
    where
        Self: Sized;

    /// Earlier routing keys accepted for projection reads, never for writes.
    ///
    /// List only historical names whose payloads this type can decode. Shipped
    /// [`EventReader`](crate::EventReader) implementations select these names
    /// together with the current name unless given an explicit type filter.
    /// Rebuild any model that may have passed omitted events: adding names
    /// does not rewind a checkpoint. PostgreSQL transactional projections
    /// instead require every accepted name in their explicit selection.
    const PREVIOUS_EVENT_TYPE_NAMES: &'static [&'static str] = &[];
}

/// The decision a command makes: how to fold events into state, and which
/// events to record given that state.
///
/// A command is a value describing one request, such as lending a copy to a
/// member. Passing it to `execute` in the `eventcore` crate runs one or more
/// attempts. In each attempt the executor
///
/// 1. reads every declared stream from its first event, in declaration order,
///    and then any streams the [`stream_resolver`](Self::stream_resolver)
///    adds, calling [`apply`](Self::apply) once per event;
/// 2. calls [`handle`](Self::handle) with the resulting state;
/// 3. appends the returned events in one atomic write that succeeds only if
///    none of the streams read has changed since step 1.
///
/// If another writer changed one of those streams first, the append fails with
/// a version conflict and the executor starts a new attempt, up to the limit
/// of its retry policy. `apply` and `handle` can therefore run several times
/// for one execution and must not have side effects.
///
/// The streams themselves come from the supertrait [`CommandStreams`]. `Send`
/// and `Sync` are required because the executor holds the command across
/// await points.
///
/// The guide chapter
/// [How a command executes](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/command-execution.md)
/// describes each step and what `handle` can rely on.
///
/// # Examples
///
/// A command that reads a copy's stream and a member's stream, and records
/// one event in each:
///
/// ```
/// use eventcore_types::{
///     CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations,
///     StreamId,
/// };
/// # use serde::{Deserialize, Serialize};
/// #
/// # #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// # enum LibraryEvent {
/// #     MemberJoined { member: StreamId },
/// #     CopyAcquired { copy: StreamId },
/// #     CopyLent { copy: StreamId, member: StreamId },
/// #     LoanOpened { member: StreamId, copy: StreamId },
/// # }
/// #
/// # impl Event for LibraryEvent {
/// #     fn stream_id(&self) -> &StreamId {
/// #         match self {
/// #             LibraryEvent::MemberJoined { member } | LibraryEvent::LoanOpened { member, .. } => {
/// #                 member
/// #             }
/// #             LibraryEvent::CopyAcquired { copy } | LibraryEvent::CopyLent { copy, .. } => copy,
/// #         }
/// #     }
/// #
/// #     fn event_type_name() -> &'static str {
/// #         "LibraryEvent"
/// #     }
/// # }
///
/// struct LendCopy {
///     copy: StreamId,
///     member: StreamId,
/// }
///
/// #[derive(Default)]
/// struct LendingState {
///     is_member: bool,
///     on_shelf: bool,
/// }
///
/// impl CommandStreams for LendCopy {
///     fn stream_declarations(&self) -> StreamDeclarations {
///         StreamDeclarations::try_from_streams([self.copy.clone(), self.member.clone()])
///             .expect("a copy and a member never share a stream")
///     }
/// }
///
/// impl CommandLogic for LendCopy {
///     type Event = LibraryEvent;
///     type State = LendingState;
///
///     fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
///         match event {
///             LibraryEvent::MemberJoined { .. } => state.is_member = true,
///             LibraryEvent::CopyAcquired { .. } => state.on_shelf = true,
///             LibraryEvent::CopyLent { .. } => state.on_shelf = false,
///             LibraryEvent::LoanOpened { .. } => {}
///         }
///         state
///     }
///
///     fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
///         if !state.is_member {
///             return Err("not a member".into());
///         }
///         if !state.on_shelf {
///             return Err("the copy is not on the shelf".into());
///         }
///
///         Ok(vec![
///             LibraryEvent::CopyLent { copy: self.copy.clone(), member: self.member.clone() },
///             LibraryEvent::LoanOpened { member: self.member.clone(), copy: self.copy.clone() },
///         ]
///         .into())
///     }
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let command = LendCopy {
///     copy: StreamId::try_new("copy-0042")?,
///     member: StreamId::try_new("member-1001")?,
/// };
///
/// // The fold the executor performs, written out by hand.
/// let history = [
///     LibraryEvent::CopyAcquired { copy: command.copy.clone() },
///     LibraryEvent::MemberJoined { member: command.member.clone() },
/// ];
/// let state = history
///     .iter()
///     .fold(LendingState::default(), |state, event| command.apply(state, event));
///
/// let events: Vec<LibraryEvent> = command.handle(state)?.into();
/// assert_eq!(events.len(), 2);
///
/// // Without the history, the command is refused.
/// let refused = command.handle(LendingState::default());
/// assert!(matches!(refused, Err(CommandError::BusinessRuleViolation(_))));
/// # Ok(())
/// # }
/// ```
pub trait CommandLogic: CommandStreams + Send + Sync {
    /// The event type this command reads and writes.
    ///
    /// Every stream in the command's consistency boundary is read as this
    /// type, so every event in those streams must deserialize into it. A
    /// stream that holds an event of another shape fails the read, and with it
    /// the command, with
    /// [`EventStoreError::DeserializationFailed`](crate::EventStoreError::DeserializationFailed).
    /// All shipped stores accept compatible JSON even when the original
    /// Rust type or routing name differs. Use a tagged enum when the meaning
    /// of a record depends on which event was written.
    type Event: Event;

    /// The command state: what [`handle`](Self::handle) needs to know about
    /// the past.
    ///
    /// Each attempt starts from `State::default()` and folds the history into
    /// it with [`apply`](Self::apply), so `Default` must describe streams with
    /// no events. Keep only what the decision needs. A command that opts into
    /// [snapshots](Self::command_state_snapshot_id) may instead start from a
    /// stored state and fold only the events recorded after it.
    type State: Default + Send;

    /// Folds one event into the state and returns the new state.
    ///
    /// The executor calls this once for every event of every stream in the
    /// consistency boundary. Streams are folded one after another, declared
    /// streams first in declaration order and discovered streams after them,
    /// and the events of one stream arrive oldest first. Events from different
    /// streams are not interleaved by the time they were recorded.
    ///
    /// The result must depend only on the command, `state` and `event`. The
    /// method cannot fail: ignore the events the decision does not need, and
    /// leave every check to [`handle`](Self::handle).
    fn apply(&self, state: Self::State, event: &Self::Event) -> Self::State;

    /// Decides what happens: returns the events to record, or an error.
    ///
    /// `state` is the fold of every event read in this attempt. Events returned
    /// for the same stream are stored in the order given. Each event's
    /// [`stream_id`](Event::stream_id) must name a stream in the consistency
    /// boundary. An empty [`NewEvents`] is a valid decision that records
    /// nothing.
    ///
    /// The method must be free of I/O and other side effects, because it runs
    /// once per attempt and its events are discarded when an attempt loses a
    /// version conflict.
    ///
    /// # Errors
    ///
    /// Return [`CommandError::BusinessRuleViolation`] to refuse the command.
    /// A `&str`, a `String`, or any type with a `From` conversion into
    /// [`CommandError`] works with `?`, `.into()` and the `require!` macro of
    /// the `eventcore` crate. For a single stream, `execute` returns the
    /// error immediately. If the attempt read several distinct streams,
    /// `execute` validates their versions before returning the original
    /// error. A version conflict discards the decision and can run `handle`
    /// again. Other validation failures return the store error instead.
    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError>;

    /// Returns the resolver that adds streams at run time, if the command has
    /// one.
    ///
    /// The default returns `None`, and the command reads only its declared
    /// streams. A command that implements [`StreamResolver`] for its own state
    /// type overrides this to return `Some(self)`.
    fn stream_resolver(&self) -> Option<&(dyn StreamResolver<Self::State> + Sync)> {
        None
    }

    /// Returns the key under which this command's state is stored as a
    /// command-state snapshot, or `None` to fold from the first event every
    /// time.
    ///
    /// The default returns `None`. When a command returns `Some`, the executor
    /// loads the snapshot stored under that ID from the event store, restores
    /// the state with
    /// [`deserialize_command_state_snapshot`](Self::deserialize_command_state_snapshot),
    /// reads only the events recorded after the versions the snapshot covers,
    /// and stores a replacement when it found new events. Without a stored
    /// snapshot it folds everything and stores one once the streams hold 100
    /// events in total. A command that returns `Some` must override both
    /// serialization methods, whose defaults fail.
    ///
    /// Two executions that return the same ID share a snapshot, so the ID must
    /// determine everything that shapes the state: the command, every stream
    /// it reads, any other field that `apply` or the resolver consults, and a
    /// version of the state's serialized shape. Change the ID when `State` or
    /// `apply` changes incompatibly. If the state or a replay checkpoint
    /// cannot be decoded, the executor warns with the ID and folds from
    /// scratch, using the same 100-event threshold. This cannot detect a
    /// change in meaning that still decodes successfully.
    ///
    /// The guide chapter
    /// [Command-state snapshots](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/snapshots.md)
    /// explains when a snapshot is worth its cost.
    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        None
    }

    /// Converts the state to JSON for storage in a command-state snapshot.
    ///
    /// Called only when
    /// [`command_state_snapshot_id`](Self::command_state_snapshot_id) returns
    /// `Some`, and then possibly several times per attempt, once for each
    /// stream and once for the whole state. The value is stored by the event
    /// store as plain JSON, so it should not contain secrets, and
    /// [`deserialize_command_state_snapshot`](Self::deserialize_command_state_snapshot)
    /// must turn it back into a state that behaves identically.
    ///
    /// # Errors
    ///
    /// The default implementation returns [`CommandError::ValidationError`],
    /// which fails every execution of a command that declares a snapshot ID
    /// without overriding this method. An error returned by an override fails
    /// the execution in the same way, before `handle` runs.
    fn serialize_command_state_snapshot(
        &self,
        _state: &Self::State,
    ) -> Result<Value, CommandError> {
        Err(CommandError::ValidationError(
            "command declared a snapshot id without serializing its state".to_string(),
        ))
    }

    /// Rebuilds the state from JSON produced by
    /// [`serialize_command_state_snapshot`](Self::serialize_command_state_snapshot).
    ///
    /// # Errors
    ///
    /// The default implementation returns [`CommandError::ValidationError`].
    /// An override should return that variant when the JSON has a shape it
    /// does not recognize, in preference to constructing a state that differs
    /// from the one that was saved. Any error here discards the entire
    /// snapshot for this attempt. The executor warns with the snapshot ID
    /// and replays from the events. Errors serializing the replacement or
    /// accessing the store still fail the command.
    fn deserialize_command_state_snapshot(
        &self,
        _state: Value,
    ) -> Result<Self::State, CommandError> {
        Err(CommandError::ValidationError(
            "command declared a snapshot id without deserializing its state".to_string(),
        ))
    }
}

/// The events a command decided to record, in the order they are to be
/// stored.
///
/// [`CommandLogic::handle`] returns this type. Build one from a `Vec` with
/// `.into()`, or use `NewEvents::default()` for a decision that records
/// nothing. `Vec::from` converts it back, which is how a test inspects what a
/// command produced.
///
/// `NewEvents` does not implement `Debug`, so the `Result` that `handle`
/// returns cannot be formatted with `{:?}` or passed to `Result::unwrap_err`
/// ([#76](https://github.com/jwilger/eventcore/issues/76)). Match on the
/// result instead, as the example does.
///
/// # Examples
///
/// ```
/// use eventcore_types::{Event, NewEvents, StreamId};
/// # use serde::{Deserialize, Serialize};
/// #
/// # #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// # struct CopyReturned {
/// #     copy: StreamId,
/// # }
/// #
/// # impl Event for CopyReturned {
/// #     fn stream_id(&self) -> &StreamId {
/// #         &self.copy
/// #     }
/// #
/// #     fn event_type_name() -> &'static str {
/// #         "CopyReturned"
/// #     }
/// # }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let returned = CopyReturned { copy: StreamId::try_new("copy-0042")? };
///
/// let events: NewEvents<CopyReturned> = vec![returned.clone()].into();
/// assert_eq!(Vec::from(events), vec![returned]);
///
/// let nothing = NewEvents::<CopyReturned>::default();
/// assert!(Vec::from(nothing).is_empty());
/// # Ok(())
/// # }
/// ```
pub struct NewEvents<E: Event> {
    events: Vec<E>,
}

impl<E: Event> From<Vec<E>> for NewEvents<E> {
    /// Wraps the events, keeping their order.
    fn from(events: Vec<E>) -> Self {
        Self { events }
    }
}

impl<E: Event> From<NewEvents<E>> for Vec<E> {
    /// Unwraps the events, keeping their order.
    fn from(new_events: NewEvents<E>) -> Self {
        new_events.events
    }
}

impl<E: Event> Default for NewEvents<E> {
    /// Returns an empty collection: a decision to record nothing.
    fn default() -> Self {
        Self { events: Vec::new() }
    }
}

#[cfg(test)]
#[path = "command.test.rs"]
mod tests;
