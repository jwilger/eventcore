//! An event store that keeps everything in process memory, for tests, examples
//! and prototypes.
//!
//! [`InMemoryEventStore`] implements the four storage traits of
//! `eventcore-types` ([`EventStore`], [`EventReader`], [`CheckpointStore`] and
//! [`ProjectorCoordinator`]), so commands and projectors written for a durable
//! backend run on it unchanged. It needs no setup and no external service. The
//! `eventcore` crate does not re-export it: add `eventcore-memory` to your
//! `[dev-dependencies]`, or to `[dependencies]` for an example or prototype.
//!
//! # What it guarantees
//!
//! Events, projector checkpoints and command-state snapshots live in one map
//! behind one mutex and are gone when the store value is dropped. Nothing is
//! written to disk and nothing is shared with another process. Within one store
//! value an append is atomic and version-checked, exactly as the [`EventStore`]
//! contract requires, and every operation takes the same mutex, so nothing runs
//! in parallel.
//!
//! Projector leadership is scoped to the store value: a second
//! [`try_acquire`](ProjectorCoordinator::try_acquire) for the same name fails
//! while the first guard is alive, and a different store value knows nothing of
//! it.
//!
//! Do not use it where events must survive a restart, and do not treat a test
//! suite that passes on it as proof that your events survive storage. Two
//! behaviors differ from the durable backends and are tracked defects:
//!
//! - [`read_stream`](EventStore::read_stream) returns clones of the typed values
//!   it was given and never deserializes them, so a serde mistake in an event
//!   type goes unnoticed ([#101](https://github.com/jwilger/eventcore/issues/101)).
//! - It builds the whole stream in memory before `read_stream` returns
//!   ([#107](https://github.com/jwilger/eventcore/issues/107)).
//!
//! Run the tests that matter against the backend you deploy as well.
//!
//! # Example
//!
//! Most code reaches the store through `eventcore::execute` and
//! `eventcore::run_projection`, which take it by reference. The example below
//! uses the [`EventStore`] methods directly so that it depends on nothing but
//! this crate and `eventcore-types`.
//!
//! ```
//! use eventcore_memory::InMemoryEventStore;
//! use eventcore_types::{
//!     Event, EventStore, EventStoreError, StreamId, StreamVersion, StreamWrites, collect_events,
//! };
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
//! enum LibraryEvent {
//!     MemberJoined { member: StreamId, name: String },
//! }
//!
//! impl Event for LibraryEvent {
//!     fn stream_id(&self) -> &StreamId {
//!         match self {
//!             LibraryEvent::MemberJoined { member, .. } => member,
//!         }
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "LibraryEvent"
//!     }
//! }
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), EventStoreError> {
//! let store = InMemoryEventStore::new();
//! let member = StreamId::try_new("member-ada").expect("valid stream id");
//!
//! // Append one event, expecting the stream to be empty.
//! let joined = LibraryEvent::MemberJoined {
//!     member: member.clone(),
//!     name: "Ada".to_string(),
//! };
//! let writes = StreamWrites::new()
//!     .register_stream(member.clone(), StreamVersion::new(0))?
//!     .append(joined.clone())?;
//! store.append_events(writes).await?;
//!
//! // The same expected version is now stale, so a second append fails with a
//! // version conflict.
//! let stale = StreamWrites::new()
//!     .register_stream(member.clone(), StreamVersion::new(0))?
//!     .append(joined.clone())?;
//! assert!(matches!(
//!     store.append_events(stale).await,
//!     Err(EventStoreError::VersionConflict { .. })
//! ));
//!
//! let events: Vec<LibraryEvent> = collect_events(store.read_stream(member).await?).await?;
//! assert_eq!(events, vec![joined]);
//! # Ok(())
//! # }
//! ```
//!
//! # Items
//!
//! | Item | Purpose |
//! | --- | --- |
//! | [`InMemoryEventStore`] | Events, checkpoints, snapshots and leadership in one value. The type to pass to `execute` and `run_projection`. |
//! | [`InMemoryCheckpointStore`] | Checkpoints alone, for code written against [`CheckpointStore`]. |
//! | [`InMemoryProjectorCoordinator`] | Leadership alone, for code written against [`ProjectorCoordinator`]. |
//! | [`InMemoryCoordinationGuard`] | Held while a projector is leader; dropping it releases leadership. |
//! | [`InMemoryCheckpointError`], [`InMemoryCoordinationError`] | Errors of the two traits above. |
//!
//! The crate has no feature flags.
//!
//! # Further reading
//!
//! [Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md) compares this store with
//! the SQLite, PostgreSQL and file backends and lists where their behavior
//! differs.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use eventcore_types::{
    CheckpointStore, CommandStateSnapshot, CommandStateSnapshotId, Event, EventDecodeError,
    EventFilter, EventPage, EventRead, EventReader, EventStore, EventStoreError, EventStream,
    EventStreamSlice, Operation, ProjectorCoordinator, StreamId, StreamPosition, StreamVersion,
    StreamWriteEntry, StreamWrites,
};
use uuid::Uuid;

type StreamData = (Vec<Box<dyn std::any::Any + Send>>, StreamVersion);

/// Entry in the global event log with indexed stream_id for efficient filtering.
///
/// This structure mirrors the Postgres schema where stream_id is a separate
/// indexed column and event_id (UUID7) serves as the global position.
/// By storing stream_id and event_id separately, we can filter by stream
/// prefix and position without parsing JSON, matching the performance
/// characteristics of the database implementation.
#[derive(Debug, Clone)]
struct GlobalLogEntry {
    /// Event identifier (UUID7), used as global position
    event_id: Uuid,
    /// Stream identifier, extracted at write time for efficient filtering
    stream_id: String,
    /// Event type name, stored at write time for efficient type filtering
    event_type: String,
    /// Event data as serialized JSON (serialized once at append time)
    event_data: String,
}

/// Internal storage combining per-stream data with global event ordering.
struct StoreData {
    streams: HashMap<StreamId, StreamData>,
    /// Global log with indexed stream_id for efficient EventReader queries
    global_log: Vec<GlobalLogEntry>,
    /// Checkpoint storage for projection progress tracking
    checkpoints: HashMap<String, StreamPosition>,
    /// Durable-in-process command-state projections.
    command_state_snapshots: HashMap<CommandStateSnapshotId, CommandStateSnapshot>,
    /// Coordination locks for projector leadership
    locks: Arc<RwLock<HashMap<String, ()>>>,
}

/// Event store, event reader, checkpoint store and projector coordinator in one
/// value, held entirely in memory.
///
/// A store starts empty, and everything in it is lost when it is dropped. It is
/// not `Clone`; share one store between tasks by reference or in an
/// [`Arc`]. All state sits behind a single mutex, so
/// operations from several tasks are safe and run one at a time.
///
/// Each trait implementation below documents how this store behaves where the
/// trait leaves room. The [crate documentation](crate) says when to choose this
/// store and what it does not prove.
///
/// # Examples
///
/// ```
/// use eventcore_memory::InMemoryEventStore;
/// use eventcore_types::{CheckpointStore, ProjectorCoordinator};
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let store = InMemoryEventStore::new();
///
/// // One value serves every storage trait, so a projection runner needs
/// // nothing else.
/// let leadership = store.try_acquire("overdue-loans").await?;
/// assert_eq!(store.load("overdue-loans").await?, None);
/// drop(leadership);
/// # Ok(())
/// # }
/// ```
pub struct InMemoryEventStore {
    data: std::sync::Mutex<StoreData>,
}

impl InMemoryEventStore {
    /// Creates an empty store: no streams, no checkpoints, no snapshots and no
    /// projector leaders.
    pub fn new() -> Self {
        Self {
            data: std::sync::Mutex::new(StoreData {
                streams: HashMap::new(),
                global_log: Vec::new(),
                checkpoints: HashMap::new(),
                command_state_snapshots: HashMap::new(),
                locks: Arc::new(RwLock::new(HashMap::new())),
            }),
        }
    }
}

impl Default for InMemoryEventStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Stores each stream as a list of the typed event values it was given.
///
/// Every method returns [`EventStoreError::StoreFailure`] if the store's mutex
/// is poisoned, which happens only after a thread panicked while using the
/// store. A poisoned store never recovers; create a new one.
impl EventStore for InMemoryEventStore {
    /// Returns the events of one stream, oldest first.
    ///
    /// A stream that was never written yields no events. The events are clones of
    /// the values passed to [`append_events`](EventStore::append_events), not
    /// deserialized copies ([#101](https://github.com/jwilger/eventcore/issues/101)), and the whole stream is cloned
    /// before this method returns ([#107](https://github.com/jwilger/eventcore/issues/107)).
    ///
    /// An event appended as a type other than `E` is yielded as an
    /// [`EventStoreError::DeserializationFailed`] item; the read itself still
    /// returns `Ok`. The JSON backends instead return such an event as `E`
    /// whenever its stored JSON fits ([#62](https://github.com/jwilger/eventcore/issues/62)).
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        // The in-memory store keeps events behind a lock as type-erased
        // `Box<dyn Any>`. Producing an owned `E` per item requires a downcast
        // and clone (expected — see #363), so we materialize the per-event
        // results while holding the lock, then release it and yield the items
        // one at a time. The stream is still consumed incrementally by the
        // executor; only this local, in-process backend buffers the owned
        // clones (which already existed in memory).
        let items: Vec<Result<E, EventStoreError>> = {
            let data = self
                .data
                .lock()
                .map_err(|_| EventStoreError::StoreFailure {
                    operation: Operation::ReadStream,
                })?;
            match data.streams.get(&stream_id) {
                None => Vec::new(),
                Some((boxed_events, _version)) => boxed_events
                    .iter()
                    .map(|boxed| match boxed.downcast_ref::<E>() {
                        Some(event) => Ok(event.clone()),
                        None => Err(EventStoreError::DeserializationFailed {
                            stream_id: stream_id.clone(),
                            detail: format!(
                                "event could not be downcast to {}",
                                std::any::type_name::<E>()
                            ),
                        }),
                    })
                    .collect(),
            }
        };

        Ok(EventStream::new(futures::stream::iter(items)))
    }

    /// Returns the events of one stream after the first `exclusive_version`
    /// events, oldest first.
    ///
    /// Behaves like [`read_stream`](EventStore::read_stream) in every other
    /// respect. A version at or past the end of the stream yields no events.
    async fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        let count: usize = exclusive_version.into();
        let items: Vec<Result<E, EventStoreError>> = {
            let data = self
                .data
                .lock()
                .map_err(|_| EventStoreError::StoreFailure {
                    operation: Operation::ReadStream,
                })?;
            match data.streams.get(&stream_id) {
                None => Vec::new(),
                Some((boxed_events, _version)) => boxed_events
                    .iter()
                    .skip(count)
                    .map(|boxed| match boxed.downcast_ref::<E>() {
                        Some(event) => Ok(event.clone()),
                        None => Err(EventStoreError::DeserializationFailed {
                            stream_id: stream_id.clone(),
                            detail: format!(
                                "event could not be downcast to {}",
                                std::any::type_name::<E>()
                            ),
                        }),
                    })
                    .collect(),
            }
        };

        Ok(EventStream::new(futures::stream::iter(items)))
    }

    /// Appends every event in `writes`, or none of them.
    ///
    /// The version of a stream is the number of events in it, and a stream that
    /// was never written has version 0. The store compares every registered
    /// stream against its expected version before it writes anything, and the
    /// check and the write happen under one lock, so no other append can come
    /// between them.
    ///
    /// The check also runs when `writes` contains no events. The SQLite,
    /// PostgreSQL and file backends skip it in that case ([#58](https://github.com/jwilger/eventcore/issues/58)), so a
    /// command that emits nothing can be retried here and succeed there.
    ///
    /// Each event receives a UUIDv7 as its position in the global order that
    /// [`read_events`](EventReader::read_events) follows.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::VersionConflict`] names the first stream whose
    /// version differs from the expected one; nothing has been written, and
    /// `eventcore::execute` retries the command.
    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let mut data = self
            .data
            .lock()
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::AppendEvents,
            })?;
        let expected_versions = writes.expected_versions().clone();

        // Check all version constraints before writing any events
        for (stream_id, expected_version) in &expected_versions {
            let current_version = data
                .streams
                .get(stream_id)
                .map(|(_events, version)| *version)
                .unwrap_or_else(|| StreamVersion::new(0));

            if current_version != *expected_version {
                return Err(EventStoreError::VersionConflict {
                    stream_id: stream_id.clone(),
                    expected: *expected_version,
                    actual: current_version,
                });
            }
        }

        // All versions match - proceed with writes
        for entry in writes.into_entries() {
            let StreamWriteEntry {
                stream_id,
                event,
                event_type,
                event_data,
            } = entry;

            // Generate UUID7 for this event (monotonic, timestamp-ordered)
            let event_id = Uuid::now_v7();

            // Store in global log for EventReader with indexed stream_id, event_type, and event_id.
            // event_data is already serialized JSON; keep the raw string.
            data.global_log.push(GlobalLogEntry {
                event_id,
                stream_id: stream_id.as_ref().to_string(),
                event_type: event_type.to_string(),
                event_data: event_data.get().to_owned(),
            });

            let (events, version) = data
                .streams
                .entry(stream_id)
                .or_insert_with(|| (Vec::new(), StreamVersion::new(0)));
            events.push(event);
            *version = version.increment();
        }

        Ok(EventStreamSlice)
    }

    /// Returns the snapshot saved under `snapshot_id`, or `None` if there is
    /// none.
    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        let data = self
            .data
            .lock()
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::ReadStream,
            })?;
        Ok(data.command_state_snapshots.get(&snapshot_id).cloned())
    }

    /// Saves a snapshot under `snapshot_id` unless a newer one is already there.
    ///
    /// An existing snapshot is replaced only when the new one
    /// [covers](CommandStateSnapshot::covers) it, that is, when the new one
    /// records every stream of the old one at the same or a later version.
    /// Otherwise the call returns `Ok` and leaves the stored snapshot alone.
    /// Snapshots are lost with the store.
    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        let mut data = self
            .data
            .lock()
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::AppendEvents,
            })?;
        match data.command_state_snapshots.get(&snapshot_id) {
            Some(current) if !snapshot.covers(current) => {}
            _ => {
                let _ = data.command_state_snapshots.insert(snapshot_id, snapshot);
            }
        }
        Ok(())
    }
}

/// Reads events across all streams in the order they were appended.
impl EventReader for InMemoryEventStore {
    type Error = EventStoreError;

    /// Returns up to one page of events matching `filter`, in append order,
    /// each with its position.
    ///
    /// Positions are the UUIDv7 values assigned by
    /// [`append_events`](EventStore::append_events), so they increase in append
    /// order. The page starts after [`EventPage::after_position`], or at the
    /// first event when that is `None`.
    ///
    /// Events are selected by stream prefix (a plain, case-sensitive string
    /// prefix), by stream pattern, and by event type name: the one set on the
    /// filter, or `E::event_type_name()` when the filter sets none. The page
    /// limit counts selected events.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if the store's mutex is
    /// poisoned or [`EventStoreError::DeserializationFailed`] if a selected
    /// event does not decode as `E`.
    async fn read_events<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        self.read_event_results(filter, page)
            .await?
            .into_iter()
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    async fn read_event_results<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<EventRead<E>>, Self::Error> {
        let data = self
            .data
            .lock()
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::ReadStream,
            })?;

        let after_event_id = page.after_position().map(|p| p.into_inner());

        data.global_log
            .iter()
            .filter(|entry| {
                // Filter by event_id (UUID7 comparison)
                match after_event_id {
                    None => true,
                    Some(after_id) => entry.event_id > after_id,
                }
            })
            .filter(|entry| {
                // Filter by indexed stream_id WITHOUT parsing JSON (matches Postgres behavior)
                match filter.stream_prefix() {
                    None => true,
                    Some(prefix) => entry.stream_id.starts_with(prefix.as_ref()),
                }
            })
            .filter(|entry| {
                // Filter by glob pattern (ADR-0047) at the query level, before
                // take(), so non-matching streams don't consume batch slots.
                match filter.stream_pattern() {
                    None => true,
                    Some(pattern) => pattern.matches(&entry.stream_id),
                }
            })
            .filter(|entry| {
                // Filter by event_type BEFORE take() so non-matching types
                // don't consume batch slots (fixes issue #372).
                // Use explicit filter if set, otherwise derive from E::event_type_name().
                let type_filter = filter.event_type().unwrap_or_else(|| E::event_type_name());
                entry.event_type == type_filter
            })
            .take(page.limit().into_inner())
            .map(|entry| {
                EventDecodeError::at_position(
                    StreamPosition::new(entry.event_id),
                    &entry.stream_id,
                    &entry.event_type,
                    serde_json::from_str(&entry.event_data),
                )
            })
            .collect()
    }
}

/// Keeps one checkpoint per projector name, for the lifetime of the store.
///
/// A projector therefore starts from the first event whenever the process
/// restarts. `save` replaces the stored position with whatever it is given,
/// including an earlier one. Both methods fail with
/// [`InMemoryCheckpointError::LockFailed`] only if the store's mutex is
/// poisoned.
impl CheckpointStore for InMemoryEventStore {
    type Error = InMemoryCheckpointError;

    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        let data = self
            .data
            .lock()
            .map_err(|e| InMemoryCheckpointError::LockFailed(e.to_string()))?;
        Ok(data.checkpoints.get(name).copied())
    }

    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        let mut data = self
            .data
            .lock()
            .map_err(|e| InMemoryCheckpointError::LockFailed(e.to_string()))?;
        let _ = data.checkpoints.insert(name.to_string(), position);
        Ok(())
    }
}

/// Grants leadership for a projector name to one caller per store value.
///
/// The lock table belongs to this store value. Another `InMemoryEventStore`,
/// in this process or any other, grants leadership for the same name
/// independently.
impl ProjectorCoordinator for InMemoryEventStore {
    type Error = InMemoryCoordinationError;
    type Guard = InMemoryCoordinationGuard;

    /// Takes leadership for `subscription_name` if nobody holds it, without
    /// waiting.
    ///
    /// Leadership lasts until the returned guard is dropped.
    ///
    /// # Errors
    ///
    /// [`InMemoryCoordinationError::LeadershipNotAcquired`] if a guard for the
    /// same name is alive, and [`InMemoryCoordinationError::LockPoisoned`] if
    /// a thread panicked while holding one of the store's locks.
    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        let data = self
            .data
            .lock()
            .map_err(|e| InMemoryCoordinationError::LockPoisoned {
                message: e.to_string(),
            })?;

        let mut guard =
            data.locks
                .write()
                .map_err(|e| InMemoryCoordinationError::LockPoisoned {
                    message: e.to_string(),
                })?;

        if guard.contains_key(subscription_name) {
            return Err(InMemoryCoordinationError::LeadershipNotAcquired {
                subscription_name: subscription_name.to_string(),
            });
        }

        let _ = guard.insert(subscription_name.to_string(), ());

        Ok(InMemoryCoordinationGuard {
            subscription_name: subscription_name.to_string(),
            locks: Arc::clone(&data.locks),
        })
    }
}

/// Checkpoint storage in memory, separate from any event store.
///
/// [`InMemoryEventStore`] already implements [`CheckpointStore`]; use this type
/// when code under test takes a checkpoint store of its own. Clones share one
/// set of checkpoints, and separately created values share nothing. Checkpoints
/// are lost when the last clone is dropped.
///
/// `save` replaces the stored position with whatever it is given, including an
/// earlier one.
///
/// # Examples
///
/// ```
/// use eventcore_memory::InMemoryCheckpointStore;
/// use eventcore_types::{CheckpointStore, StreamPosition};
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let checkpoints = InMemoryCheckpointStore::new();
/// assert_eq!(checkpoints.load("overdue-loans").await?, None);
///
/// let position = StreamPosition::new(uuid::Uuid::now_v7());
/// checkpoints.save("overdue-loans", position).await?;
/// assert_eq!(checkpoints.clone().load("overdue-loans").await?, Some(position));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct InMemoryCheckpointStore {
    checkpoints: Arc<RwLock<HashMap<String, StreamPosition>>>,
}

impl InMemoryCheckpointStore {
    /// Creates a checkpoint store with no checkpoints.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Error returned by the in-memory [`CheckpointStore`] implementations.
#[derive(Debug, Clone, thiserror::Error)]
pub enum InMemoryCheckpointError {
    /// A thread panicked while holding the lock that guards the checkpoints.
    ///
    /// The string is the poison error's message. The lock stays poisoned, so
    /// every later call fails the same way; create a new store.
    #[error("failed to acquire lock: {0}")]
    LockFailed(String),
}

/// Error returned by the in-memory [`ProjectorCoordinator`] implementations.
#[derive(Debug, Clone, thiserror::Error)]
pub enum InMemoryCoordinationError {
    /// A guard for `subscription_name` is alive, so another caller is leader.
    ///
    /// This is the expected result of starting a projector twice. Leave the
    /// running projector alone, or try again after its guard has been dropped.
    #[error(
        "leadership not acquired for subscription '{subscription_name}': another instance holds the lock"
    )]
    LeadershipNotAcquired {
        /// The projector name whose leadership is held.
        subscription_name: String,
    },
    /// A thread panicked while holding the lock that guards the leadership
    /// table.
    ///
    /// The lock stays poisoned, so every later call fails the same way; create
    /// a new store or coordinator.
    #[error("lock poisoned: {message}")]
    LockPoisoned {
        /// The message of the poisoned lock's error.
        message: String,
    },
}

/// Proof of leadership for one projector name, returned by the in-memory
/// [`ProjectorCoordinator::try_acquire`] implementations.
///
/// Dropping the guard releases leadership, after which the next `try_acquire`
/// for that name succeeds. If the leadership table's lock is poisoned at that
/// moment the release is skipped and logged as an error, and the name stays
/// taken.
#[derive(Debug)]
pub struct InMemoryCoordinationGuard {
    subscription_name: String,
    locks: Arc<RwLock<HashMap<String, ()>>>,
}

impl Drop for InMemoryCoordinationGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.locks.write() {
            let _ = guard.remove(&self.subscription_name);
        } else {
            tracing::error!(
                subscription_name = %self.subscription_name,
                "failed to release coordination lock: RwLock poisoned"
            );
        }
    }
}

/// Projector leadership in memory, separate from any event store.
///
/// [`InMemoryEventStore`] already implements [`ProjectorCoordinator`]; use this
/// type when code under test takes a coordinator of its own. Clones share one
/// leadership table, so they exclude each other. Separately created values, and
/// other processes, do not see each other at all, which makes this type
/// unsuitable for keeping a projector single across processes.
///
/// # Examples
///
/// ```
/// use eventcore_memory::{InMemoryCoordinationError, InMemoryProjectorCoordinator};
/// use eventcore_types::ProjectorCoordinator;
///
/// # #[tokio::main]
/// # async fn main() {
/// let coordinator = InMemoryProjectorCoordinator::new();
///
/// let leader = coordinator.try_acquire("overdue-loans").await.expect("first caller leads");
/// assert!(matches!(
///     coordinator.try_acquire("overdue-loans").await,
///     Err(InMemoryCoordinationError::LeadershipNotAcquired { .. })
/// ));
///
/// drop(leader);
/// assert!(coordinator.try_acquire("overdue-loans").await.is_ok());
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct InMemoryProjectorCoordinator {
    locks: Arc<RwLock<HashMap<String, ()>>>,
}

impl InMemoryProjectorCoordinator {
    /// Creates a coordinator under which no projector has a leader.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Grants leadership for a projector name to one caller among this coordinator
/// and its clones.
impl ProjectorCoordinator for InMemoryProjectorCoordinator {
    type Error = InMemoryCoordinationError;
    type Guard = InMemoryCoordinationGuard;

    /// Takes leadership for `subscription_name` if nobody holds it, without
    /// waiting.
    ///
    /// Leadership lasts until the returned guard is dropped.
    ///
    /// # Errors
    ///
    /// [`InMemoryCoordinationError::LeadershipNotAcquired`] if a guard for the
    /// same name is alive, and [`InMemoryCoordinationError::LockPoisoned`] if
    /// a thread panicked while holding the leadership table's lock.
    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        let mut guard =
            self.locks
                .write()
                .map_err(|e| InMemoryCoordinationError::LockPoisoned {
                    message: e.to_string(),
                })?;

        if guard.contains_key(subscription_name) {
            return Err(InMemoryCoordinationError::LeadershipNotAcquired {
                subscription_name: subscription_name.to_string(),
            });
        }

        let _ = guard.insert(subscription_name.to_string(), ());

        Ok(InMemoryCoordinationGuard {
            subscription_name: subscription_name.to_string(),
            locks: Arc::clone(&self.locks),
        })
    }
}

/// Keeps one checkpoint per projector name, shared by all clones of the store.
impl CheckpointStore for InMemoryCheckpointStore {
    type Error = InMemoryCheckpointError;

    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        let guard = self
            .checkpoints
            .read()
            .map_err(|e| InMemoryCheckpointError::LockFailed(e.to_string()))?;
        Ok(guard.get(name).copied())
    }

    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        let mut guard = self
            .checkpoints
            .write()
            .map_err(|e| InMemoryCheckpointError::LockFailed(e.to_string()))?;
        let _ = guard.insert(name.to_string(), position);
        Ok(())
    }
}

#[cfg(test)]
#[path = "lib.test.rs"]
mod tests;
