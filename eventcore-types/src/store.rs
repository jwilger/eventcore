use crate::command::Event;
use crate::validation::{is_valid_glob_pattern, no_glob_metacharacters};
use crate::{CommandStateSnapshot, CommandStateSnapshotId};
use futures::Stream;
use futures::stream::StreamExt;
use nutype::nutype;
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

/// One atomic write: the events to append, and the version every stream in
/// the consistency boundary is expected to have.
///
/// The executor builds a `StreamWrites` for each attempt of a command and
/// passes it to [`EventStore::append_events`]. It registers every stream the
/// command read, with the number of events it read from that stream, and then
/// adds the events the command returned. A stream the command only read is
/// registered too, with no events, so that a change to it still causes a
/// version conflict.
///
/// Application code rarely builds one. Backend authors consume it through
/// [`expected_versions`](Self::expected_versions) and
/// [`into_entries`](Self::into_entries), and tests of a backend build one to
/// append directly.
///
/// # Examples
///
/// ```
/// use eventcore_types::{Event, EventStoreError, StreamId, StreamVersion, StreamWrites};
/// # use serde::{Deserialize, Serialize};
/// #
/// # #[derive(Debug, Clone, Serialize, Deserialize)]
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
/// let copy = StreamId::try_new("copy-0042")?;
/// let member = StreamId::try_new("member-1001")?;
///
/// // The copy's stream held three events when it was read, the member's five.
/// let writes = StreamWrites::new()
///     .register_stream(copy.clone(), StreamVersion::new(3))?
///     .register_stream(member.clone(), StreamVersion::new(5))?
///     .append(CopyReturned { copy: copy.clone() })?;
///
/// assert_eq!(writes.expected_versions().len(), 2);
/// let entries = writes.into_entries();
/// assert_eq!(entries[0].event_type, "CopyReturned");
/// assert_eq!(entries[0].event_data.get(), r#"{"copy":"copy-0042"}"#);
///
/// // An event for a stream that was not registered is rejected.
/// let other = StreamId::try_new("copy-0043")?;
/// let undeclared = StreamWrites::new()
///     .register_stream(copy, StreamVersion::new(3))?
///     .append(CopyReturned { copy: other.clone() });
/// assert_eq!(
///     undeclared.err(),
///     Some(EventStoreError::UndeclaredStream { stream_id: other }),
/// );
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct StreamWrites {
    entries: Vec<StreamWriteEntry>,
    expected_versions: HashMap<StreamId, StreamVersion>,
    first_registration: Option<(StreamId, StreamVersion)>,
}

/// One event of a [`StreamWrites`], ready for a backend to store.
///
/// [`StreamWrites::append`] creates an entry for each event, and
/// [`StreamWrites::into_entries`] hands them to the backend.
#[derive(Debug)]
pub struct StreamWriteEntry {
    /// The stream to append to, taken from [`Event::stream_id`].
    pub stream_id: StreamId,
    /// The event value itself, type-erased.
    ///
    /// Retained for compatibility. Persist [`event_data`](Self::event_data)
    /// for replay: downcasting this box would skip deserialization and reject
    /// compatible readers written as a different Rust type.
    pub event: Box<dyn std::any::Any + Send>,
    /// The event's type name, from [`Event::event_type_name`]. Store it with
    /// the event, because [`EventReader::read_events`](crate::EventReader::read_events)
    /// selects by it.
    pub event_type: &'static str,
    /// The event serialized to JSON, produced once when the entry was
    /// created.
    ///
    /// `event_data.get()` returns the JSON text. Store it as it is, without
    /// parsing and serializing it again.
    pub event_data: Box<RawValue>,
}

impl StreamWrites {
    /// Creates a write with no registered streams and no events.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            expected_versions: HashMap::new(),
            first_registration: None,
        }
    }

    /// Registers a stream with the version it is expected to have when the
    /// write is appended.
    ///
    /// The expected version is the number of events the writer read from the
    /// stream, which is zero for a stream that does not exist yet. A stream
    /// must be registered before [`append`](Self::append) accepts an event for
    /// it. Registering the same stream again with the same version changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::ConflictingExpectedVersions`] when the
    /// stream is already registered with a different version.
    pub fn register_stream(
        self,
        stream_id: StreamId,
        expected_version: StreamVersion,
    ) -> Result<Self, EventStoreError> {
        use std::collections::hash_map::Entry;

        let mut writes = self;

        match writes.expected_versions.entry(stream_id.clone()) {
            Entry::Vacant(entry) => {
                let _ = writes
                    .first_registration
                    .get_or_insert((stream_id, expected_version));
                let _ = entry.insert(expected_version);
                Ok(writes)
            }
            Entry::Occupied(entry) => {
                let first_version = *entry.get();

                if first_version != expected_version {
                    Err(EventStoreError::ConflictingExpectedVersions {
                        stream_id,
                        first_version,
                        second_version: expected_version,
                    })
                } else {
                    Ok(writes)
                }
            }
        }
    }

    /// Adds an event to the write, addressed to the stream named by its
    /// [`stream_id`](Event::stream_id).
    ///
    /// The event is serialized to JSON here, once. Events keep the order in
    /// which they were added.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::UndeclaredStream`] when the event's stream
    /// has not been registered with
    /// [`register_stream`](Self::register_stream), and
    /// [`EventStoreError::SerializationFailed`] when `serde_json` cannot
    /// serialize the event. In both cases the write is consumed and nothing
    /// has been stored.
    pub fn append<E: Event>(self, event: E) -> Result<Self, EventStoreError> {
        let mut writes = self;
        let stream_id = event.stream_id().clone();

        if !writes.expected_versions.contains_key(&stream_id) {
            return Err(EventStoreError::UndeclaredStream { stream_id });
        }

        let event_data = serde_json::value::to_raw_value(&event).map_err(|error| {
            EventStoreError::SerializationFailed {
                stream_id: stream_id.clone(),
                detail: error.to_string(),
            }
        })?;

        let entry = StreamWriteEntry {
            stream_id,
            event: Box::new(event),
            event_type: E::event_type_name(),
            event_data,
        };
        writes.entries.push(entry);

        Ok(writes)
    }

    /// Returns the first stream passed to [`Self::register_stream`] and its
    /// expected version, even when that stream receives no events. Unlike
    /// iterating [`Self::expected_versions`], this is deterministic for a
    /// given registration order. Returns `None` before the first registration.
    pub fn first_registration(&self) -> Option<&(StreamId, StreamVersion)> {
        self.first_registration.as_ref()
    }

    /// Returns the expected version of every registered stream.
    ///
    /// The map includes streams that receive no event in this write. A
    /// backend must check all of them.
    pub fn expected_versions(&self) -> &HashMap<StreamId, StreamVersion> {
        &self.expected_versions
    }

    /// Consumes the write and returns its events in the order they were
    /// added.
    ///
    /// The expected versions are dropped with the write, so a backend reads
    /// [`expected_versions`](Self::expected_versions) first.
    pub fn into_entries(self) -> Vec<StreamWriteEntry> {
        self.entries
    }
}

impl Default for StreamWrites {
    /// Equivalent to [`StreamWrites::new`].
    fn default() -> Self {
        Self::new()
    }
}

/// The storage a command executes against: ordered reads of one stream and
/// atomic, version-checked appends to several.
///
/// Application code passes an implementation to `execute` in the `eventcore`
/// crate and does not call these methods itself. EventCore ships four
/// implementations: `InMemoryEventStore` (`eventcore-memory`),
/// `SqliteEventStore` (`eventcore-sqlite`), `PostgresEventStore`
/// (`eventcore-postgres`) and `FileEventStore` (`eventcore-fs`). This page is
/// the specification for anyone writing another. The guide chapter
/// [Write an event store backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/custom-backend.md)
/// builds one step by step.
///
/// # The model
///
/// A store holds streams, each identified by a [`StreamId`] and each an
/// ordered sequence of events. A stream's version is the number of events it
/// holds. The first event appended to a stream has version 1, the next 2, and
/// a stream nobody has written to is an empty stream at version 0. Nothing
/// creates or deletes a stream.
///
/// # What an implementation must guarantee
///
/// 1. **Ordered, complete reads.** [`read_stream`](Self::read_stream) yields
///    every event of the stream, oldest first, each exactly once.
/// 2. **Checked appends.** [`append_events`](Self::append_events) compares the
///    current version of every stream in
///    [`StreamWrites::expected_versions`] with the expected one, including
///    streams that receive no event, and fails with
///    [`EventStoreError::VersionConflict`] on the first mismatch.
/// 3. **All or nothing.** An append stores every event of the write, across
///    all its streams, or none of them.
/// 4. **No interleaving.** The version check and the write are one atomic
///    step with respect to every other append. Two appends that expect the
///    same version of the same stream must not both succeed.
/// 5. **Gap-free versions in the order given.** The events appended to one
///    stream receive the next consecutive versions, in the order of
///    [`StreamWrites::into_entries`].
/// 6. **Agreement between reads and checks.** The executor counts the items
///    `read_stream` yields and sends that count as the expected version, so
///    the version an append checks must equal the number of events a read
///    returns.
/// 7. **Immutability.** A stored event is never modified or deleted, and
///    where the storage can enforce that, it should. PostgreSQL and SQLite
///    migrations install triggers that reject `UPDATE` and `DELETE` of event
///    rows. PostgreSQL also rejects `TRUNCATE`, and SQLite rejects conflicting
///    replacements. These guard against mistakes, not an owner who can
///    disable triggers or rewrite the database.
///
/// Errors carry meaning for the executor, which retries a command after
/// `VersionConflict` and after nothing else. A lost race must therefore be
/// reported as `VersionConflict` and every other failure as
/// [`EventStoreError::StoreFailure`] with the [`Operation`] that failed.
/// A lock timeout without evidence of a stale version is not a conflict.
///
/// The three methods with default implementations are optional improvements:
/// [`read_stream_after`](Self::read_stream_after) lets a store seek, and the
/// two snapshot methods let it keep command-state snapshots.
///
/// `&T` forwards all five operations, as does `Arc<T>` for a `Send` store.
/// Pass a reference to `execute`, or clone the `Arc` to share it across tasks.
///
/// # Testing an implementation
///
/// The `backend_contract_tests!` macro in `eventcore-testing` generates a
/// test suite that every shipped backend passes. It races single-stream and
/// overlapping multi-stream appends against one shared store. Test separate
/// connections or processes as well if your backend supports them. If you keep
/// the default snapshot methods, pass `snapshots = disabled` after the three
/// factories. This checks that a successful save still leaves the snapshot
/// absent. Otherwise the suite requires persistent, monotonic snapshots.
///
/// # Examples
///
/// Reading a stream, appending with the version that was read, and losing a
/// race. `ShelfStore` stands for any implementation:
///
/// ```
/// use eventcore_types::{
///     Event, EventStore, EventStoreError, StreamId, StreamVersion, StreamWrites,
///     collect_events,
/// };
/// # use eventcore_types::{EventStream, EventStreamSlice};
/// # use serde::{Deserialize, Serialize};
/// # use std::collections::HashMap;
/// # use std::sync::Mutex;
/// #
/// # #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// # struct CopyAcquired {
/// #     copy: StreamId,
/// #     title: String,
/// # }
/// #
/// # impl Event for CopyAcquired {
/// #     fn stream_id(&self) -> &StreamId {
/// #         &self.copy
/// #     }
/// #
/// #     fn event_type_name() -> &'static str {
/// #         "CopyAcquired"
/// #     }
/// # }
/// #
/// # #[derive(Default)]
/// # struct ShelfStore {
/// #     streams: Mutex<HashMap<StreamId, Vec<String>>>,
/// # }
/// #
/// # impl EventStore for ShelfStore {
/// #     async fn read_stream<E: Event>(
/// #         &self,
/// #         stream_id: StreamId,
/// #     ) -> Result<EventStream<E>, EventStoreError> {
/// #         let stored = self
/// #             .streams
/// #             .lock()
/// #             .expect("lock")
/// #             .get(&stream_id)
/// #             .cloned()
/// #             .unwrap_or_default();
/// #         let items = stored.into_iter().map(move |json| {
/// #             serde_json::from_str::<E>(&json).map_err(|error| {
/// #                 EventStoreError::DeserializationFailed {
/// #                     stream_id: stream_id.clone(),
/// #                     detail: error.to_string(),
/// #                 }
/// #             })
/// #         });
/// #         Ok(EventStream::new(futures::stream::iter(items)))
/// #     }
/// #
/// #     async fn append_events(
/// #         &self,
/// #         writes: StreamWrites,
/// #     ) -> Result<EventStreamSlice, EventStoreError> {
/// #         let mut streams = self.streams.lock().expect("lock");
/// #         for (stream_id, expected) in writes.expected_versions() {
/// #             let actual = StreamVersion::new(streams.get(stream_id).map_or(0, Vec::len));
/// #             if actual != *expected {
/// #                 return Err(EventStoreError::VersionConflict {
/// #                     stream_id: stream_id.clone(),
/// #                     expected: *expected,
/// #                     actual,
/// #                 });
/// #             }
/// #         }
/// #         for entry in writes.into_entries() {
/// #             streams
/// #                 .entry(entry.stream_id)
/// #                 .or_default()
/// #                 .push(entry.event_data.get().to_owned());
/// #         }
/// #         Ok(EventStreamSlice)
/// #     }
/// # }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let store = ShelfStore::default();
/// let copy = StreamId::try_new("copy-0042")?;
/// let acquired = CopyAcquired { copy: copy.clone(), title: "Middlemarch".into() };
///
/// // A stream nobody has written to is empty, at version 0.
/// let history: Vec<CopyAcquired> = collect_events(store.read_stream(copy.clone()).await?).await?;
/// let version = StreamVersion::new(history.len());
/// assert_eq!(version, StreamVersion::new(0));
///
/// let writes = StreamWrites::new()
///     .register_stream(copy.clone(), version)?
///     .append(acquired.clone())?;
/// store.append_events(writes).await?;
///
/// // A second writer that read the stream while it was empty is turned away.
/// let stale = StreamWrites::new()
///     .register_stream(copy.clone(), version)?
///     .append(acquired.clone())?;
/// let conflict = store.append_events(stale).await.err();
/// assert_eq!(
///     conflict,
///     Some(EventStoreError::VersionConflict {
///         stream_id: copy.clone(),
///         expected: StreamVersion::new(0),
///         actual: StreamVersion::new(1),
///     }),
/// );
///
/// let history: Vec<CopyAcquired> = collect_events(store.read_stream(copy).await?).await?;
/// assert_eq!(history, vec![acquired]);
/// # Ok(())
/// # }
/// ```
pub trait EventStore: Sync {
    /// Opens one stream for reading from its first event.
    ///
    /// The returned [`EventStream`] yields the stream's events oldest first,
    /// each deserialized into `E`. The executor folds the items as they
    /// arrive, so produce them incrementally. The memory and file stores
    /// capture the current length and decode one item per poll; later appends
    /// are not part of that read. For an unwritten stream, return `Ok` with a
    /// stream that yields nothing. SQLite captures the current head in the
    /// first query and releases its connection before yielding each page's
    /// events, so a paused reader does not block other calls.
    ///
    /// `E` is the reader's event type, which need not be the type that wrote
    /// the events. Deserialize the stored JSON into `E` without checking
    /// Rust type identity or the routing name. Include a discriminant in the
    /// payload if otherwise compatible shapes must not be interchanged.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] with
    /// [`Operation::ReadStream`] when the stream cannot be opened. An
    /// implementation may defer opening until the first item is requested,
    /// as the SQLite and PostgreSQL backends do, so `Ok` does not mean the
    /// storage was reached. A failure that occurs later is yielded as an
    /// `Err` item:
    /// [`EventStoreError::DeserializationFailed`] for a stored event that
    /// does not deserialize into `E`, or `StoreFailure` when the storage
    /// fails in mid-read. An implementation must not skip an event it cannot
    /// decode, because a command would then decide on a history with a hole
    /// in it. The executor stops at the first `Err` item and fails the
    /// command.
    fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> impl Future<Output = Result<EventStream<E>, EventStoreError>> + Send;

    /// Opens one stream for reading after the first `exclusive_version`
    /// events.
    ///
    /// The returned stream yields the events with versions greater than
    /// `exclusive_version`, oldest first, and nothing when the stream holds no
    /// more than `exclusive_version` events. The executor uses this method
    /// when it restores a command-state snapshot: it adds the number of items
    /// yielded to `exclusive_version` to obtain the version it expects at the
    /// append, so an implementation must yield exactly the events after that
    /// version.
    ///
    /// The default implementation calls [`read_stream`](Self::read_stream)
    /// and discards the first `exclusive_version` items, which reads and
    /// deserializes the whole stream. Override it when the storage can seek
    /// to a version.
    ///
    /// # Errors
    ///
    /// The same as [`read_stream`](Self::read_stream). In the default
    /// implementation a discarded event that fails to deserialize is skipped
    /// with the rest of the prefix and reports no error.
    fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: StreamVersion,
    ) -> impl Future<Output = Result<EventStream<E>, EventStoreError>> + Send {
        async move {
            let stream = self.read_stream(stream_id).await?;
            let count: usize = exclusive_version.into();
            Ok(EventStream::new(stream.skip(count)))
        }
    }

    /// Appends the events of `writes` to their streams in one atomic step,
    /// provided every registered stream is still at its expected version.
    ///
    /// An implementation first compares, for every entry of
    /// [`StreamWrites::expected_versions`], the stream's current version with
    /// the expected one. Streams that receive no event are checked like the
    /// others: a command that read a member's stream to check a loan limit and
    /// writes only to a copy's stream must still fail if the member's stream
    /// has moved. If all versions match, it stores every event from
    /// [`StreamWrites::into_entries`], giving the events of each stream the
    /// next consecutive versions in entry order. The check and the write must
    /// be atomic with respect to other appends, and the write must be all or
    /// nothing across streams.
    ///
    /// With no events, the store must still check all registered versions
    /// at a single point in time, without advancing any stream. The executor
    /// uses this check for successful no-ops and before returning a refusal
    /// based on more than one stream.
    ///
    /// The returned [`EventStreamSlice`] carries no information.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::VersionConflict`] naming the first stream
    /// found at a version other than the expected one. Nothing has been
    /// written, and the caller should read the streams again before it
    /// decides again, which is what the executor does.
    ///
    /// Returns [`EventStoreError::StoreFailure`] for every other failure,
    /// with [`Operation::AppendEvents`], [`Operation::BeginTransaction`],
    /// [`Operation::SetExpectedVersions`] or [`Operation::CommitTransaction`]
    /// according to the step that failed. After a failure to commit, the
    /// caller cannot know whether the events were stored. For example, a
    /// failed directory flush can leave a visible file whose durability is
    /// uncertain. Check the stream before resubmitting the command.
    fn append_events(
        &self,
        writes: StreamWrites,
    ) -> impl Future<Output = Result<EventStreamSlice, EventStoreError>> + Send;

    /// Returns the command-state snapshot stored under `snapshot_id`, or
    /// `None` when there is none.
    ///
    /// The default implementation always returns `Ok(None)`, which makes
    /// every command fold its streams from the first event. A store that
    /// keeps snapshots returns the value most recently accepted by
    /// [`save_command_state_snapshot`](Self::save_command_state_snapshot)
    /// while the covered stream prefixes remain intact. If history can change
    /// (for example, by merging files), return `Ok(None)` when a recorded
    /// version no longer identifies the same ordered events. If the stored
    /// record cannot be decoded as a snapshot, warn with `snapshot_id` and
    /// return `Ok(None)` so the executor can rebuild from the events.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] for storage access failures,
    /// including I/O and query errors. These fail the command. The shipped
    /// backends report [`Operation::LoadCommandStateSnapshot`] here.
    fn load_command_state_snapshot(
        &self,
        _snapshot_id: CommandStateSnapshotId,
    ) -> impl Future<Output = Result<Option<CommandStateSnapshot>, EventStoreError>> + Send {
        async { Ok(None) }
    }

    /// Stores `snapshot` under `snapshot_id`, unless an existing snapshot is
    /// newer.
    ///
    /// An implementation keeps one snapshot per ID. It replaces a stored
    /// snapshot only when the new one [covers](CommandStateSnapshot::covers)
    /// it, and otherwise leaves the stored one in place and returns `Ok`. The
    /// rule keeps an attempt that read older history from overwriting a
    /// snapshot that includes more events, so the comparison and the
    /// replacement should be atomic with respect to other saves. An undecodable
    /// record or one invalidated by changed history counts as absent, so a
    /// rebuilt snapshot can replace it even at lower versions. If only the
    /// command cannot decode its state, the record still has a version vector
    /// and the coverage rule still applies.
    ///
    /// The default implementation stores nothing and returns `Ok(())`.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] when the snapshot cannot be
    /// written, which fails the command that triggered the save. The shipped
    /// backends report [`Operation::SaveCommandStateSnapshot`] here.
    fn save_command_state_snapshot(
        &self,
        _snapshot_id: CommandStateSnapshotId,
        _snapshot: CommandStateSnapshot,
    ) -> impl Future<Output = Result<(), EventStoreError>> + Send {
        async { Ok(()) }
    }
}

/// The name of a stream: a validated, non-empty string.
///
/// A stream ID identifies one sequence of events, such as the history of one
/// library member (`member-1001`) or one physical copy (`copy-0042`). The ID
/// is the only thing that defines a stream. EventCore attaches no meaning to
/// its contents, although a shared prefix lets an [`EventFilter`] select
/// related streams.
///
/// `StreamId::try_new` accepts anything that converts into a `String`. It
/// trims leading and trailing whitespace and then requires that the result
///
/// - is not empty,
/// - is at most 255 characters long, and
/// - contains none of the glob metacharacters `*`, `?`, `[` and `]`, which
///   are reserved for [`StreamPattern`].
///
/// A value that exists is therefore always valid. Deserializing with serde
/// applies the same rules, and the ID serializes as a plain string. The inner
/// string is available through `Display`, `AsRef<str>`, `Deref<Target = str>`
/// and `into_inner`.
///
/// The error type that `try_new` returns is not exported from this crate or
/// from `eventcore` ([#75](https://github.com/jwilger/eventcore/issues/75)),
/// so it cannot be named in a signature. Convert it with `map_err`, or let
/// `?` box it as the example does.
///
/// [`EventFilter`]: crate::EventFilter
///
/// # Examples
///
/// ```
/// use eventcore_types::StreamId;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let member = StreamId::try_new("  member-1001 ")?;
/// assert_eq!(member.as_ref(), "member-1001");
/// assert_eq!(member.to_string(), "member-1001");
/// assert!(member.starts_with("member-"));
///
/// assert!(StreamId::try_new("   ").is_err());
/// assert!(StreamId::try_new("member-*").is_err());
/// assert!(StreamId::try_new("m".repeat(256)).is_err());
///
/// assert_eq!(serde_json::to_string(&member)?, r#""member-1001""#);
/// assert!(serde_json::from_str::<StreamId>(r#""member-[1]""#).is_err());
/// # Ok(())
/// # }
/// ```
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 255, predicate = no_glob_metacharacters),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        Hash,
        Into,
        AsRef,
        Deref,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct StreamId(String);

/// A literal prefix that selects the streams whose IDs start with it.
///
/// Pass one to [`EventFilter::prefix`](crate::EventFilter::prefix) to read
/// the events of a family of streams, such as every stream whose ID starts
/// with `member-`. `StreamPrefix::try_new` applies the rules of [`StreamId`].
/// For wildcard matching use [`StreamPattern`].
///
/// All shipped backends compare case-sensitively from the start of the ID.
/// `_` and `%` are literal characters, including on SQLite and PostgreSQL.
///
/// # Examples
///
/// ```
/// use eventcore_types::StreamPrefix;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let members = StreamPrefix::try_new("member-")?;
/// assert_eq!(members.as_ref(), "member-");
/// assert!(StreamPrefix::try_new("member-*").is_err());
/// # Ok(())
/// # }
/// ```
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 255, predicate = no_glob_metacharacters),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        Hash,
        Into,
        AsRef,
        Deref,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct StreamPrefix(String);

/// A glob pattern that selects the streams whose whole ID matches it.
///
/// Pass one to [`EventFilter::pattern`](crate::EventFilter::pattern) when a
/// literal [`StreamPrefix`] is not enough. The pattern is matched against the
/// entire stream ID, not a part of it:
///
/// - `*` matches any sequence of characters, including none and including
///   `/`, which is an ordinary character here;
/// - `?` matches exactly one character;
/// - `[...]` matches one character from a set or range, such as `[0-9]`;
/// - `[!...]` matches one character that is not in the set or range;
/// - `**` as a whole path component matches recursively: `**/x` includes
///   both `x` and `a/b/x`.
///
/// All backends follow `glob::Pattern::matches`, case-sensitively, before
/// applying the page limit. Only `!` negates a class: `[^0]` selects `^`
/// or `0`. A backslash does not introduce a regex escape. On Windows, the
/// matcher treats `/` and `\` as interchangeable separators.
///
/// `StreamPattern::try_new` trims whitespace and rejects an empty value, a
/// value longer than 255 characters, and any text that the `glob` crate
/// cannot compile, such as the unclosed class `copy-[`. A pattern without
/// metacharacters compares the entire [`StreamId`] literally, subject to
/// the Windows separator rule above.
///
/// # Examples
///
/// ```
/// use eventcore_types::StreamPattern;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let copies = StreamPattern::try_new("copy-*")?;
/// assert!(copies.matches("copy-0042"));
/// assert!(!copies.matches("member-1001"));
/// assert!(!copies.matches("old-copy-0042"));
///
/// let first_ten = StreamPattern::try_new("copy-000[0-9]")?;
/// assert!(first_ten.matches("copy-0007"));
/// assert!(!first_ten.matches("copy-0042"));
///
/// let others = StreamPattern::try_new("copy-[!0]")?;
/// assert!(others.matches("copy-1"));
/// assert!(!others.matches("copy-0"));
/// assert!(StreamPattern::try_new("copy-[").is_err());
/// # Ok(())
/// # }
/// ```
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 255, predicate = is_valid_glob_pattern),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        Hash,
        Into,
        AsRef,
        Deref,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct StreamPattern(String);

impl StreamPattern {
    /// Returns whether the whole of `stream_id` matches this pattern.
    ///
    /// The pattern is compiled on every call. A backend that filters many
    /// rows in its own query language should translate the pattern once and
    /// must select the same streams this method would.
    pub fn matches(&self, stream_id: &str) -> bool {
        match glob::Pattern::new(self.as_ref()) {
            Ok(pattern) => pattern.matches(stream_id),
            Err(_) => false,
        }
    }
}

/// The number of events in a stream, or equivalently the place of an event
/// within its stream.
///
/// An empty stream, including one that has never been written to, is at
/// version 0. Each appended event raises the version by one, so the event
/// that brought a stream to version 3 is the third event of that stream. The
/// executor records the version of every stream a command read and sends it
/// with the append as the expected version, which is how a concurrent change
/// is detected.
///
/// Versions of different streams are unrelated. To order events across
/// streams, a reader uses a [`StreamPosition`](crate::StreamPosition).
///
/// `StreamVersion::new` accepts any `usize`, and `into_inner` returns it.
///
/// # Examples
///
/// ```
/// use eventcore_types::StreamVersion;
///
/// let empty = StreamVersion::new(0);
/// assert!(empty < empty.increment());
/// assert_eq!(empty.increment().into_inner(), 1);
/// ```
#[nutype(derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Debug,
    Display,
    Into,
    Serialize,
    Deserialize
))]
pub struct StreamVersion(usize);

impl StreamVersion {
    /// Returns the version one event later.
    ///
    /// # Panics
    ///
    /// Panics in debug builds, and wraps to zero in release builds, when the
    /// version is `usize::MAX`.
    pub fn increment(self) -> Self {
        let inner: usize = self.into();
        Self::new(inner + 1)
    }
}

/// The step of a store operation that failed, carried by
/// [`EventStoreError::StoreFailure`].
///
/// Displays as the snake-case name of the step, such as `append_events`.
/// Inspect [`std::error::Error::source`] on the failure for the cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Reading a single stream, including a read after a version.
    ReadStream,
    /// Reading a global event page for a projection.
    ReadEvents,
    /// Loading a command-state snapshot.
    LoadCommandStateSnapshot,
    /// Saving a command-state snapshot, including its transaction.
    SaveCommandStateSnapshot,
    /// Checking versions or writing events during an append.
    AppendEvents,
    /// Opening the transaction for an append. Nothing was written.
    BeginTransaction,
    /// Passing the expected versions to the database before the insert.
    /// Only the PostgreSQL backend has this step. Nothing was written.
    SetExpectedVersions,
    /// Committing the transaction. Whether the write took effect is unknown.
    CommitTransaction,
}

impl std::fmt::Display for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Operation::ReadStream => write!(f, "read_stream"),
            Operation::ReadEvents => write!(f, "read_events"),
            Operation::LoadCommandStateSnapshot => write!(f, "load_command_state_snapshot"),
            Operation::SaveCommandStateSnapshot => write!(f, "save_command_state_snapshot"),
            Operation::AppendEvents => write!(f, "append_events"),
            Operation::BeginTransaction => write!(f, "begin_transaction"),
            Operation::SetExpectedVersions => write!(f, "set_expected_versions"),
            Operation::CommitTransaction => write!(f, "commit_transaction"),
        }
    }
}

/// An error from an [`EventStore`], or from building a [`StreamWrites`].
///
/// A caller of `execute` meets this type inside
/// [`CommandError::EventStoreError`](crate::CommandError::EventStoreError).
/// The executor retries [`VersionConflict`](Self::VersionConflict) and turns
/// it into [`CommandError::ConcurrencyError`](crate::CommandError::ConcurrencyError)
/// when its retries run out. It returns every other variant at once, without
/// a retry.
///
/// The `eventcore` facade does not re-export this type
/// ([#64](https://github.com/jwilger/eventcore/issues/64)), so matching on
/// its variants requires a direct dependency on `eventcore-types`.
///
/// Equality compares the variant and its structured fields, ignoring the
/// backend-specific source of a `StoreFailure`.
#[derive(thiserror::Error, Debug)]
pub enum EventStoreError {
    /// One [`StreamWrites`] was given two different expected versions for the
    /// same stream.
    ///
    /// [`StreamWrites::register_stream`] returns this. The executor registers
    /// each stream once, so the error points to a mistake in code that builds
    /// writes by hand.
    #[error(
        "conflicting expected versions for stream {stream_id}: first={first_version}, second={second_version}"
    )]
    ConflictingExpectedVersions {
        /// The stream that was registered twice.
        stream_id: StreamId,
        /// The version given by the first registration, which stays in
        /// effect.
        first_version: StreamVersion,
        /// The differing version given by the rejected registration.
        second_version: StreamVersion,
    },

    /// An event was addressed to a stream the write does not register.
    ///
    /// [`StreamWrites::append`] returns this. Through `execute` it means that
    /// `handle` returned an event whose
    /// [`stream_id`](Event::stream_id) is outside the command's consistency
    /// boundary: the stream was neither declared nor discovered. Nothing is
    /// written, and the fix is to declare the stream or correct the event.
    #[error("stream {stream_id} must be registered before appending events")]
    UndeclaredStream {
        /// The stream the event was addressed to.
        stream_id: StreamId,
    },

    /// An event could not be serialized to JSON.
    ///
    /// [`StreamWrites::append`] returns this before anything reaches the
    /// store, for example when the event contains a map whose keys are not
    /// strings. Nothing is written, and the event type has to change.
    #[error("failed to serialize event for stream {stream_id}: {detail}")]
    SerializationFailed {
        /// The stream the event was addressed to.
        stream_id: StreamId,
        /// The message of the `serde_json` error.
        detail: String,
    },

    /// A stored event could not be read as the requested event type.
    ///
    /// [`EventStore::read_stream`] yields this as an item. Shipped stores also
    /// return it from [`EventReader::read_events`](crate::EventReader::read_events)
    /// when a selected row cannot be decoded. The stream holds
    /// an event that the reader's type cannot represent, because the type
    /// changed incompatibly or because another event type was written to the
    /// stream. Every command that reads the stream fails in the same way
    /// until its event type can read the stored event.
    #[error("failed to deserialize event for stream {stream_id}: {detail}")]
    DeserializationFailed {
        /// The stream that was being read.
        stream_id: StreamId,
        /// A description of the mismatch, usually the `serde_json` error
        /// message.
        detail: String,
    },

    /// The storage itself failed: a lost connection, a full disk, a poisoned
    /// lock.
    ///
    /// The failure may be temporary, such as a dropped connection, or
    /// permanent, such as a missing table. The display text names only the
    /// step. Use [`std::error::Error::source`] for diagnostics; the source
    /// and debug output may include private information. A failure at
    /// [`Operation::CommitTransaction`] leaves the outcome unknown.
    #[error("{operation} operation failed")]
    StoreFailure {
        /// The step that failed.
        operation: Operation,
        /// The backend's cause, or `None` for a failure without a cause
        /// (for example, a fault injected by a test).
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },

    /// A stream was not at the version the write expected.
    ///
    /// [`EventStore::append_events`] returns this when another append changed
    /// one of the registered streams after the writer read it. Nothing was
    /// written. The remedy is to read the streams again and decide again,
    /// which `execute` does automatically within its retry policy.
    #[error("version conflict on stream {stream_id}: expected version {expected}, found {actual}")]
    VersionConflict {
        /// The first stream found at an unexpected version.
        stream_id: StreamId,
        /// The version the write registered for the stream.
        expected: StreamVersion,
        /// The version the store found.
        actual: StreamVersion,
    },
}

impl EventStoreError {
    /// Reports a failed operation without erasing the cause's concrete type.
    pub fn store_failure(
        operation: Operation,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self::StoreFailure {
            operation,
            source: Some(source.into()),
        }
    }
}

impl PartialEq for EventStoreError {
    fn eq(&self, other: &Self) -> bool {
        use EventStoreError::*;
        match (self, other) {
            (
                ConflictingExpectedVersions {
                    stream_id,
                    first_version,
                    second_version,
                },
                ConflictingExpectedVersions {
                    stream_id: id,
                    first_version: first,
                    second_version: second,
                },
            ) => (stream_id, first_version, second_version) == (id, first, second),
            (UndeclaredStream { stream_id }, UndeclaredStream { stream_id: id }) => stream_id == id,
            (
                SerializationFailed { stream_id, detail },
                SerializationFailed {
                    stream_id: id,
                    detail: message,
                },
            )
            | (
                DeserializationFailed { stream_id, detail },
                DeserializationFailed {
                    stream_id: id,
                    detail: message,
                },
            ) => (stream_id, detail) == (id, message),
            (
                StoreFailure { operation, .. },
                StoreFailure {
                    operation: step, ..
                },
            ) => operation == step,
            (
                VersionConflict {
                    stream_id,
                    expected,
                    actual,
                },
                VersionConflict {
                    stream_id: id,
                    expected: wanted,
                    actual: found,
                },
            ) => (stream_id, expected, actual) == (id, wanted, found),
            _ => false,
        }
    }
}

/// The events of one stream, delivered oldest first as an asynchronous
/// stream.
///
/// [`EventStore::read_stream`] returns this type. It implements
/// [`futures::Stream`] with items of `Result<E, EventStoreError>`, so a
/// consumer can fold a long history one event at a time without holding all
/// of it in memory, and a failure to read or decode one event arrives as an
/// `Err` item at the point where it occurred. Use the combinators of
/// `futures::StreamExt`, or [`collect_events`] to gather everything into a
/// `Vec`.
///
/// # Examples
///
/// ```
/// use eventcore_types::{Event, EventStoreError, EventStream, StreamId, collect_events};
/// # use serde::{Deserialize, Serialize};
/// #
/// # #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
/// let copy = StreamId::try_new("copy-0042")?;
/// let returned = CopyReturned { copy: copy.clone() };
///
/// // What a backend does: wrap any stream of per-event results.
/// let items: Vec<Result<CopyReturned, EventStoreError>> = vec![Ok(returned.clone())];
/// let stream = EventStream::new(futures::stream::iter(items));
///
/// // What a reader does.
/// let events = futures::executor::block_on(collect_events(stream))?;
/// assert_eq!(events, vec![returned]);
/// # Ok(())
/// # }
/// ```
pub struct EventStream<E: Event> {
    inner: Pin<Box<dyn Stream<Item = Result<E, EventStoreError>> + Send>>,
}

impl<E: Event> EventStream<E> {
    /// Wraps a stream of per-event results.
    ///
    /// Backends call this at the end of
    /// [`read_stream`](EventStore::read_stream). The inner stream must be
    /// `Send + 'static`, so it has to own whatever it reads from, such as a
    /// database connection or a vector of rows.
    pub fn new(stream: impl Stream<Item = Result<E, EventStoreError>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(stream),
        }
    }
}

impl<E: Event> Stream for EventStream<E> {
    type Item = Result<E, EventStoreError>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Collects a stream of events into a `Vec`, preserving its order.
///
/// This is the convenient way to read a whole stream in a test or for a small
/// history. It accepts an [`EventStream`] or any other stream with the same
/// item type, and holds every event in memory at once.
///
/// # Errors
///
/// Returns the first `Err` item the stream yields and stops reading. The
/// events collected before it are discarded.
///
/// # Examples
///
/// See [`EventStream`] and [`EventStore`].
pub async fn collect_events<E, S>(stream: S) -> Result<Vec<E>, EventStoreError>
where
    E: Event,
    S: Stream<Item = Result<E, EventStoreError>>,
{
    let mut stream = Box::pin(stream);
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item?);
    }
    Ok(events)
}

/// Confirmation that [`EventStore::append_events`] stored every event of a
/// write.
///
/// The type is a unit struct and carries no data: neither the new versions of
/// the streams nor the positions of the events.
pub struct EventStreamSlice;

/// Forwards every method to the referenced store, so that `&store` can be
/// passed wherever an [`EventStore`] is expected.
impl<T: EventStore + Sync> EventStore for &T {
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        (*self).read_stream(stream_id).await
    }

    async fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        (*self)
            .read_stream_after(stream_id, exclusive_version)
            .await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        (*self).append_events(writes).await
    }

    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        (*self).load_command_state_snapshot(snapshot_id).await
    }

    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        (*self)
            .save_command_state_snapshot(snapshot_id, snapshot)
            .await
    }
}

/// Shares the underlying store, including its tail reads and snapshot cache.
impl<T: EventStore + Send> EventStore for std::sync::Arc<T> {
    async fn read_stream<E: Event>(&self, id: StreamId) -> Result<EventStream<E>, EventStoreError> {
        self.as_ref().read_stream(id).await
    }

    async fn read_stream_after<E: Event>(
        &self,
        id: StreamId,
        version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.as_ref().read_stream_after(id, version).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        self.as_ref().append_events(writes).await
    }

    async fn load_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        self.as_ref().load_command_state_snapshot(id).await
    }

    async fn save_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        self.as_ref()
            .save_command_state_snapshot(id, snapshot)
            .await
    }
}

#[cfg(test)]
#[path = "store.test.rs"]
mod tests;
