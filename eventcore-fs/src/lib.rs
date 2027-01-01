//! An event store that keeps events as files in a directory meant to be
//! committed to git, and that can detect where two clones changed the same
//! stream while they were apart.
//!
//! Choose this backend for a tool whose data belongs next to the work it
//! describes, such as an issue tracker inside a repository, or for a
//! local-first application that synchronizes through `git push` and
//! `git pull`. Enable the `fs` feature of `eventcore` to import
//! `eventcore::fs::FileEventStore`, or depend on `eventcore-fs` directly
//! as the examples below do. The direct dependency is required on 3.1.0.
//!
//! In this documentation a *clone* is one git clone of the store's directory.
//! Within one clone the store is an ordinary single-writer event store. Merging
//! starts when two clones have both been written to and git brings their files
//! together.
//!
//! # What it guarantees
//!
//! - **Durability.** Each append that carries events writes one new file under
//!   `events/`, and with the default [`FsyncPolicy::Full`] succeeds only after
//!   the file and `events/` directory have been flushed. Rename ensures a
//!   multi-stream append is whole or absent.
//! - **One writer per directory.** Opening a store takes an exclusive
//!   operating-system lock on the root, so a second
//!   [`FileEventStore::open`] on the same directory, from any process, fails
//!   with [`FsEventStoreError::StoreLocked`]. Inside the store every append
//!   takes one lock; there is no write concurrency.
//! - **Leadership on one machine.** [`FileProjectorCoordinator`] uses
//!   operating-system file locks, which exclude other processes on the same
//!   machine and are released when the holder dies.
//! - **Checkpoints** are files under `checkpoints/`. They are local to a
//!   clone and flushed by default. They mean nothing in another clone.
//! - **Command-state snapshots** are files under `.eventcore/snapshots/`,
//!   local to a clone. The store checks the ordered event IDs of each saved
//!   stream prefix. If a merge changes one, the command replays in full.
//! - **Tamper evidence.** A transaction file whose event lines no longer match
//!   the SHA-256 hash in its header is left out of the history and reported by
//!   [`StoreStatus::integrity_failures`].
//!
//! The store reads every transaction file when it opens and keeps the history
//! in memory. [`read_stream`](eventcore_types::EventStore::read_stream)
//! decodes one event per poll from that index, outside the lock. Reads
//! and appends suit histories of thousands or tens of thousands of commands,
//! not millions, and not a service that runs as several writing processes.
//!
//! Opening the store orders transactions iteratively and indexes forks and
//! replica warnings. Local writes update this index. Repeated status checks
//! copy the findings rather than walking the history. Reviewing a fork still
//! requires identifying its divergent writes and reading their files.
//!
//! See [Merging clones](#merging-clones) for the synchronization steps and
//! the guarantees for independent decisions.
//!
//! # Example
//!
//! The example opens a store in a temporary directory, appends one event and
//! reads it back. There is no migration step. Most code passes the store to
//! `eventcore::execute` and never calls the storage traits itself.
//!
//! ```
//! use eventcore_fs::FileEventStore;
//! use eventcore_types::{
//!     Event, EventStore, StreamId, StreamVersion, StreamWrites, collect_events,
//! };
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
//! enum LibraryEvent {
//!     CopyLent { copy: StreamId, member: StreamId },
//!     LoanDisputed { copy: StreamId, claimants: Vec<StreamId> },
//! }
//!
//! impl Event for LibraryEvent {
//!     fn stream_id(&self) -> &StreamId {
//!         match self {
//!             LibraryEvent::CopyLent { copy, .. } | LibraryEvent::LoanDisputed { copy, .. } => copy,
//!         }
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "LibraryEvent"
//!     }
//! }
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let directory = tempfile::tempdir()?;
//! let store = FileEventStore::open(directory.path())?;
//!
//! let copy = StreamId::try_new("copy-7")?;
//! let lent = LibraryEvent::CopyLent {
//!     copy: copy.clone(),
//!     member: StreamId::try_new("member-ada")?,
//! };
//! let writes = StreamWrites::new()
//!     .register_stream(copy.clone(), StreamVersion::new(0))?
//!     .append(lent.clone())?;
//! store.append_events(writes).await?;
//!
//! // One command, one file.
//! assert_eq!(std::fs::read_dir(directory.path().join("events"))?.count(), 1);
//!
//! let events: Vec<LibraryEvent> = collect_events(store.read_stream(copy).await?).await?;
//! assert_eq!(events, vec![lent]);
//! # Ok(())
//! # }
//! ```
//!
//! # Layout on disk
//!
//! | Path under the root | Contents | Commit to git |
//! | --- | --- | --- |
//! | `events/` | One JSON Lines file per transaction, named by UUID | Yes |
//! | `.gitignore`, `.gitattributes` | Written on first open if absent, never overwritten | Yes |
//! | `.eventcore/` | Replica identity, its fingerprint, command-state snapshots | No |
//! | `index/` | The order in which this clone first saw each event | No |
//! | `checkpoints/` | Projector checkpoints, written by [`FileCheckpointStore`] | No |
//! | `locks/` | Projector leadership locks, used by [`FileProjectorCoordinator`] | No |
//! | `tmp/` | Transaction files being written | No |
//! | `.lock` | The store lock | No |
//!
//! The generated `.gitignore` excludes everything marked "No". Each transaction
//! file starts with a header line that names a *replica identity*, the newest
//! transactions the writer knew at the time
//! (its *parents*), and the base version of each stream written. A resolution
//! also names the fork and the branch writes reviewed, even if no events
//! follow. Every following line is one event. A file is
//! never modified after it is written, so two clones that both appended merge
//! in git without conflict, and the store computes each stream's order and
//! versions from the graph of parents when it opens.
//!
//! # Configuration
//!
//! [`FileEventStore::open`] uses the defaults;
//! [`FileEventStore::open_with_config`] takes an [`FsConfig`].
//!
//! | Setting | Method | Default | Valid values |
//! | --- | --- | --- | --- |
//! | Root directory | [`FsConfig::new`] | Required | A directory path, created if absent |
//! | Fsync policy | [`FsConfig::with_fsync`] | [`FsyncPolicy::Full`] | `Full` or `None` |
//! | Replica identity | [`FsConfig::with_replica_id`] | Generated and kept in `.eventcore/` | Any UUID, distinct for every writer |
//!
//! # Merging clones
//!
//! Two clones cannot check versions against each other, so both can append to
//! the same stream at the same version. After `git merge` the directory holds
//! both transactions. The store calls this a *fork*: two or more transactions
//! that wrote to the same stream from the same base version. A fork is not
//! an error. Both sides'
//! events stay in the stream, in an order every clone computes identically, and
//! [`FileEventStore::status`] and [`FileEventStore::detect_forks`] report the
//! fork so that your application can decide what it means.
//!
//! Only [`FileEventStore::reconcile`] records a decision. Its resolver
//! receives each fork as a [`ForkContext`] and returns a [`ResolutionOutcome`].
//! If ordinary commands have already recorded the business outcome, confirm
//! the reviewed fork with `Resolve(Vec::new())` to avoid repeating the events.
//! This applies on upgrade too: older files lack explicit decisions, so
//! inspect the merged stream before automatically resolving any reported fork.
//!
//! Before merging:
//!
//! - Pause commands and projections and let in-flight work finish. After Git
//!   finishes, call [`FileEventStore::refresh`] or reopen the store, then
//!   check [`FileEventStore::status`]. No operation watches the directory.
//! - Leave `.eventcore/snapshots/` local. No manual invalidation is needed:
//!   both refresh and reopen rebuild the index used to check snapshots.
//!
//! # Replica identity
//!
//! Ordinary appends use fresh UUIDv7 transaction and event IDs and the replica
//! UUID kept in `.eventcore/replica_id`. Concurrent appends with one identity
//! can mean a copied directory or two branches in one clone. Check
//! [`StoreStatus::replica_conflicts`] for these warnings; neither case blocks
//! detection or resolution of actual stream forks. A `git clone` does not copy
//! `.eventcore/`, so each clone generates its own. To catch a directory copied
//! with `cp -r`, the identity is bound to a fingerprint of the machine, the
//! root's path and the inode of `<root>/.git`, and is regenerated when the
//! fingerprint changes. [`FsConfig::with_replica_id`] describes when to set the
//! identity yourself.
//!
//! Resolutions instead use content-derived UUIDv8 transaction, event and
//! synthetic replica IDs. The timestamp comes from the parent headers, not
//! the clock. These fields cannot identify who decided or when. Identical
//! histories and serialized decisions produce identical files; see
//! [`FileEventStore::reconcile`] for the limits of this guarantee.
//!
//! # Projections
//!
//! [`FileEventStore`] implements [`EventReader`]. Checkpoints and leadership
//! are the separate types [`FileCheckpointStore`] and
//! [`FileProjectorCoordinator`], each opened on the same root, and
//! `eventcore::run_projection` takes one value that implements all three
//! traits, so wrap the three in a struct of your own that forwards to them.
//! Events are delivered in the order this clone first saw them; after a merge
//! that is not stream order, and two clones deliver the same events in
//! different orders. The reader rejects checkpoints whose history changed
//! after a branch switch or index rebuild. It also rejects sequence-only
//! checkpoints from 3.1.0. Start with an empty read model and a fresh
//! checkpoint in those cases. Use separate working directories and models
//! for branches that replace one another's history.
//!
//! # Items
//!
//! | Item | Purpose |
//! | --- | --- |
//! | [`FileEventStore`] | The event store and event reader, and the merge methods. |
//! | [`FsConfig`], [`FsyncPolicy`] | Configuration. |
//! | [`FileCheckpointStore`] | Projector checkpoints as files. |
//! | [`FileProjectorCoordinator`], [`FileLeadershipGuard`] | Projector leadership through file locks. |
//! | [`StoreStatus`], [`Fork`], [`ReplicaConflict`], [`DanglingTransaction`], [`IntegrityFailure`], [`TransactionId`] | What a store reports about its merged history. |
//! | [`ForkContext`], [`BranchView`], [`ResolutionOutcome`], [`ReconcileReport`], [`UnresolvedFork`] | The fork resolver's input, answer and result. |
//! | [`FsEventStoreError`], [`FsCheckpointError`], [`FsCoordinationError`] | Errors. |
//!
//! The crate has no feature flags.
//!
//! # Further reading
//!
//! [Store events in files and merge with git](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/file-store.md) walks
//! through the git workflow, startup checks and projections after a merge.
//! [Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md) compares the four
//! backends.

mod config;
mod coordination;
mod error;
mod format;
mod index;
mod ingestion;
mod merge;
mod merge_index;
mod replica;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};

use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, Event, EventDecodeError, EventFilter, EventPage,
    EventRead, EventReader, EventStore, EventStoreError, EventStream, EventStreamSlice, Operation,
    StreamId, StreamPosition, StreamVersion, StreamWrites,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub use config::{FsConfig, FsyncPolicy};
pub use coordination::{FileCheckpointStore, FileLeadershipGuard, FileProjectorCoordinator};
pub use error::{FsCheckpointError, FsCoordinationError, FsEventStoreError};
pub use merge::{
    BranchView, DanglingTransaction, Fork, ForkContext, IntegrityFailure, ReconcileReport,
    ReplicaConflict, ResolutionOutcome, StoreStatus, TransactionId, UnresolvedFork,
};

use config::Roots;
use coordination::StoreLockGuard;
use format::{
    Decision, FORMAT_VERSION, TransactionHeader, WriteFailure, parse_transaction, replace_file,
    serialize_transaction, single_line_payload,
};
use index::{Index, IndexedEvent, build_envelopes, scan_index};

#[derive(Debug)]
struct Shared {
    roots: Roots,
    replica_id: Uuid,
    config: FsConfig,
    // Swap generations on refresh. Each open stream pins just its generation,
    // not the directory lock. None prevents writes against a failed scan.
    index: RwLock<Option<Arc<RwLock<Index>>>>,
    append_lock: Arc<tokio::sync::Mutex<()>>,
    _store_lock: StoreLockGuard,
}

/// An event store and event reader backed by a directory of transaction files.
///
/// [`open`](Self::open) reads every file under `events/` into an in-memory
/// index, from which all reads are served. The store is `Clone`; clones share
/// the index and the directory lock, which is released when the last clone is
/// dropped and queued writes have finished. Appends run their file I/O on Tokio's blocking thread pool and so
/// need a Tokio runtime.
///
/// Besides the storage traits, the store has the methods that deal with merged
/// history: [`refresh`](Self::refresh), [`status`](Self::status), [`detect_forks`](Self::detect_forks),
/// [`reconcile`](Self::reconcile) and
/// [`topology_generation`](Self::topology_generation). The
/// [crate documentation](crate) explains the model and its limits.
#[derive(Clone, Debug)]
pub struct FileEventStore {
    shared: Arc<Shared>,
}

impl FileEventStore {
    /// Opens the store rooted at `root` with the default configuration,
    /// creating the directory and its layout if necessary.
    ///
    /// Equivalent to [`open_with_config`](Self::open_with_config) with
    /// [`FsConfig::new`].
    pub fn open(root: impl AsRef<Path>) -> Result<Self, FsEventStoreError> {
        Self::open_with_config(FsConfig::new(root.as_ref()))
    }

    /// Reloads `events/` after a completed Git merge without releasing the
    /// directory lock. All handles share the result. Previously opened streams
    /// finish on their original history; new reads see the rebuilt index.
    ///
    /// Pause commands and projections **before** merging, await this call,
    /// then inspect [`Self::status`] before resuming. There is no file watcher
    /// or automatic rescan on append. The scan costs as much as opening the
    /// store and runs on Tokio's blocking pool, serialized with writes. Once
    /// dispatched, it continues even if the caller stops waiting. While it is
    /// pending, new reads that require the index fail rather than see stale data.
    ///
    /// # Errors
    ///
    /// Returns the same scan errors as [`Self::open_with_config`]. A failed
    /// scan disables the old index, including version checks. Repair the
    /// history or local storage and refresh again before resuming work.
    pub async fn refresh(&self) -> Result<(), FsEventStoreError> {
        let append = self.shared.append_lock.clone().lock_owned().await;
        // Invalidate before dispatch: even if the worker panics or never
        // starts, no writer can reuse a stale version or ingestion sequence.
        let previous = self
            .shared
            .index
            .write()
            .map_err(|_| self.index_poisoned())?
            .take();
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _append = append;
            drop(previous);
            let shared = &store.shared;
            let rebuilt = scan_index(&shared.roots, shared.config.fsync)?;
            let mut current = shared.index.write().map_err(|_| store.index_poisoned())?;
            *current = Some(Arc::new(RwLock::new(rebuilt)));
            Ok(())
        })
        .await
        .map_err(|error| FsEventStoreError::InitFailed {
            path: self.shared.roots.events.clone(),
            source: std::io::Error::other(error),
        })?
    }

    /// Opens the store described by `config`.
    ///
    /// Opening creates the root and its subdirectories, writes `.gitignore` and
    /// `.gitattributes` where they are absent, takes the exclusive lock on
    /// `<root>/.lock`, determines the replica identity, and reads every
    /// `.jsonl` file under `events/` into memory. Startup time and memory
    /// therefore grow with the whole history. There is no migration step.
    ///
    /// Files that arrive under `events/` after this call, for example through
    /// `git pull`, are not seen until [`Self::refresh`] or a new open.
    ///
    /// Opening orders transactions by depth, counting only known parents.
    /// Missing parents appear in [`StoreStatus::dangling`].
    ///
    /// # Errors
    ///
    /// - [`FsEventStoreError::StoreLocked`] if a store is already open on the
    ///   root, in this process or another.
    /// - [`FsEventStoreError::InitFailed`] if a directory or file cannot be
    ///   created, read, locked or flushed. `Full` requires a Unix filesystem
    ///   supporting directory sync; this is checked before accepting writes.
    /// - [`FsEventStoreError::Corrupted`] if a transaction file, the replica
    ///   identity or a complete ingestion log record does not parse, if log
    ///   assignments conflict or have gaps, if transactions or events repeat
    ///   an ID, or if transaction parent links form a cycle. A transaction file
    ///   whose events merely fail their hash does not fail `open`; it is
    ///   reported by [`StoreStatus::integrity_failures`].
    ///
    /// # Examples
    ///
    /// ```
    /// use eventcore_fs::{FileEventStore, FsConfig, FsEventStoreError, FsyncPolicy};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let directory = tempfile::tempdir()?;
    /// let config = FsConfig::new(directory.path()).with_fsync(FsyncPolicy::None);
    ///
    /// let store = FileEventStore::open_with_config(config.clone())?;
    ///
    /// // The directory has one writer at a time.
    /// assert!(matches!(
    ///     FileEventStore::open_with_config(config),
    ///     Err(FsEventStoreError::StoreLocked { .. })
    /// ));
    /// # drop(store);
    /// # Ok(())
    /// # }
    /// ```
    pub fn open_with_config(config: FsConfig) -> Result<Self, FsEventStoreError> {
        let roots = Roots::new(&config.root);
        roots.create_dirs(config.fsync)?;
        write_git_metadata(&roots)?;
        let store_lock = StoreLockGuard::acquire(&roots.store_lock_path())?;
        let replica_id = replica::load_or_create_replica_id(&roots, &config)?;
        let index = scan_index(&roots, config.fsync)?;
        Ok(Self {
            shared: Arc::new(Shared {
                roots,
                replica_id,
                config,
                index: RwLock::new(Some(Arc::new(RwLock::new(index)))),
                append_lock: Arc::new(tokio::sync::Mutex::new(())),
                _store_lock: store_lock,
            }),
        })
    }
}

/// Only `events/` is the committed source of truth; everything else is
/// derived or machine-local (ADR-0046). This includes command-state snapshots
/// under `.eventcore/snapshots/`. Critically, `.eventcore/replica_id` must
/// never be committed, or a `git clone` would duplicate a writer's identity
/// (the copy trap, ADR-0044).
const GITIGNORE: &str = "\
# eventcore-fs: only events/ is the committed source of truth.
/tmp/
/checkpoints/
/locks/
/index/
/.eventcore/
/.lock
";

/// Transaction files are immutable and uniquely named, so a `git merge` of
/// `events/` is a pure additive union. `merge=union` is a defensive backstop
/// that keeps git from ever emitting conflict markers there (ADR-0046).
const GITATTRIBUTES: &str = "events/** merge=union\n";

fn write_git_metadata(roots: &Roots) -> Result<(), FsEventStoreError> {
    write_if_absent(&roots.root.join(".gitignore"), GITIGNORE)?;
    write_if_absent(&roots.root.join(".gitattributes"), GITATTRIBUTES)?;
    Ok(())
}

fn write_if_absent(path: &Path, contents: &str) -> Result<(), FsEventStoreError> {
    if path.exists() {
        return Ok(());
    }
    fs::write(path, contents).map_err(|source| FsEventStoreError::InitFailed {
        path: path.to_path_buf(),
        source,
    })
}

/// Serves reads from the in-memory index and writes each append as one file.
///
/// A stream's version is the number of events in it, as the store orders them
/// from the graph of transactions. After a merge brings in another clone's
/// events, the version of an existing event can change. Infrastructure
/// failures return [`EventStoreError::StoreFailure`]. Inspect the operation
/// and follow [`std::error::Error::source`] to find the cause. For example,
/// an append that fails to write a file carries an [`FsEventStoreError`]
/// whose source is the underlying [`std::io::Error`].
impl EventStore for FileEventStore {
    /// Returns the events of one stream in the store's computed order,
    /// deserialized from their stored JSON as `E`.
    ///
    /// Captures the current length, then decodes one event per poll outside
    /// the index lock. The stream keeps the index alive, not the directory
    /// lock. A missing stream yields no events. New writes preserve wide JSON
    /// integers. Digits already rounded by version 3.1.0 cannot be recovered
    /// from the file.
    ///
    /// # Errors
    ///
    /// An index failure when opening or polling the stream returns
    /// [`EventStoreError::StoreFailure`] with [`Operation::ReadStream`].
    /// JSON incompatible with `E` yields [`EventStoreError::DeserializationFailed`]
    /// regardless of the stored routing name.
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.read_stream_after(stream_id, StreamVersion::new(0))
            .await
    }

    /// Returns the events of one stream after the first `exclusive_version`
    /// events.
    ///
    /// Everything else is as for [`read_stream`](EventStore::read_stream).
    async fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        // A single generation only grows, even if a refresh reorders events.
        let index = self
            .current_index()
            .map_err(|error| EventStoreError::store_failure(Operation::ReadStream, error))?;
        let poisoned =
            || EventStoreError::store_failure(Operation::ReadStream, "index lock poisoned");
        let start: usize = exclusive_version.into();
        let end = index
            .read()
            .map_err(|_| poisoned())?
            .stream_head(stream_id.as_ref());
        let items = (start..end).map(move |offset| {
            let payload = index
                .read()
                .map_err(|_| poisoned())?
                .streams
                .get(stream_id.as_ref())
                .and_then(|stream| stream.payload(offset))
                .ok_or_else(|| {
                    EventStoreError::store_failure(
                        Operation::ReadStream,
                        format!("missing indexed event at offset {offset} in stream {stream_id}"),
                    )
                })?;
            serde_json::from_str(payload.get()).map_err(|error| {
                EventStoreError::DeserializationFailed {
                    stream_id: stream_id.clone(),
                    detail: error.to_string(),
                }
            })
        });
        Ok(EventStream::new(futures::stream::iter(items)))
    }

    /// Appends every event in `writes` as one transaction file, or none of
    /// them.
    ///
    /// Under the store's single append lock, the store compares each registered
    /// stream's version with the expected one, writes the file under `tmp/`,
    /// flushes it as the [`FsyncPolicy`] requires, and renames it into
    /// `events/`. The file's header records this clone's replica identity, the
    /// newest transactions the store knew as parents, and the expected version
    /// of each written stream. Read-only registrations are checked but not recorded.
    ///
    /// With no events, the same version check runs under the append lock,
    /// but no transaction file or ingestion entry is created.
    ///
    /// Once queued, the blocking writer retains both locks until it publishes
    /// the commit, even if the calling future is dropped. Cancellation does
    /// not imply rollback. Check history before resubmitting; an append at
    /// the old version waits for publication and then conflicts if committed.
    /// A failed ingestion log update does not undo the append. It stops global
    /// reads until storage is repaired and the store refreshed or reopened.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::VersionConflict`] names a stream whose version
    /// differs from the expected one; nothing has been written, and
    /// `eventcore::execute` retries the command. The check sees only the
    /// history this store loaded, so it cannot conflict with a clone it has
    /// not merged.
    ///
    /// An incomplete history returns [`EventStoreError::StoreFailure`] with
    /// [`Operation::AppendEvents`] before writing. Check [`Self::status`] for
    /// missing parents or rejected files, restore them and refresh. The same
    /// operation covers file write, flush and rename failures. A failure
    /// before rename leaves no event.
    /// If flushing `events/` fails after rename, the events are visible but
    /// their durability is uncertain. Inspect the stream before retrying.
    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let append = self.shared.append_lock.clone().lock_owned().await;

        let expected = writes.expected_versions().clone();
        let entries = writes.into_entries();
        let transaction_id = Uuid::now_v7();
        let (header, envelopes, new_events) = {
            let failed = |error| EventStoreError::store_failure(Operation::AppendEvents, error);
            let generation = self.current_index().map_err(failed)?;
            let index = self.read_index(&generation).map_err(failed)?;

            if !index.history_is_complete() {
                return Err(EventStoreError::store_failure(
                    Operation::AppendEvents,
                    "incomplete history: check status, restore missing or rejected files and refresh or reopen",
                ));
            }
            for (stream_id, expected_version) in &expected {
                let current = StreamVersion::new(index.stream_head(stream_id.as_ref()));
                if current != *expected_version {
                    return Err(EventStoreError::VersionConflict {
                        stream_id: stream_id.clone(),
                        expected: *expected_version,
                        actual: current,
                    });
                }
            }

            if entries.is_empty() {
                return Ok(EventStreamSlice);
            }

            let parent_transaction_ids = index.tips.clone();
            let stream_bases = entries
                .iter()
                .map(|entry| {
                    let key = entry.stream_id.as_ref();
                    (key.to_owned(), index.stream_head(key))
                })
                .collect();

            let items = entries
                .into_iter()
                .map(|entry| {
                    let data = single_line_payload(entry.event_data).map_err(|error| {
                        EventStoreError::SerializationFailed {
                            stream_id: entry.stream_id.clone(),
                            detail: error.to_string(),
                        }
                    })?;
                    Ok((entry.stream_id.as_ref().to_owned(), entry.event_type, data))
                })
                .collect::<Result<Vec<_>, EventStoreError>>()?;
            let (envelopes, new_events) = build_envelopes(&index, items, |_| Uuid::now_v7());

            let header = TransactionHeader {
                format_version: FORMAT_VERSION,
                transaction_id,
                replica_id: self.shared.replica_id,
                parent_transaction_ids,
                resolves: None,
                created_at: chrono::Utc::now().to_rfc3339(),
                stream_bases,
                content_hash: None,
            };
            (header, envelopes, new_events)
        };

        let body = serialize_transaction(&header, &envelopes)?;

        // Dropping a JoinHandle does not cancel blocking I/O. Move both
        // locks and publication into the worker, not just the rename.
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _append = append;
            store
                .commit_transaction(header, new_events, &body)
                .map_err(|error| {
                    tracing::error!(%transaction_id, %error, "file append failed");
                    EventStoreError::store_failure(Operation::AppendEvents, error)
                })
        })
        .await
        .map_err(|error| {
            tracing::error!(%transaction_id, %error, "file append worker failed");
            EventStoreError::store_failure(Operation::AppendEvents, error)
        })??;
        Ok(EventStreamSlice)
    }

    /// Returns the snapshot stored for `snapshot_id`, or `None` if there is
    /// none.
    ///
    /// Snapshots are files under `.eventcore/snapshots/`, named by the SHA-256
    /// of the identifier. Returns `None` for a legacy or malformed record, or
    /// if a covered prefix was shortened, reordered or replaced. Events added
    /// after the recorded versions do not invalidate the snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] with
    /// [`Operation::LoadCommandStateSnapshot`] if the file or stream index
    /// cannot be read.
    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        let path = self
            .shared
            .roots
            .snapshot_path(&snapshot_filename(&snapshot_id));
        self.read_snapshot(&path, &snapshot_id, Operation::LoadCommandStateSnapshot)
    }

    /// Stores a snapshot for `snapshot_id` unless a newer one is already there.
    ///
    /// An existing snapshot that still matches the stream history is replaced
    /// only when the new one [covers](CommandStateSnapshot::covers) it,
    /// that is, records every stream
    /// of the old one at the same or a later version. Otherwise the call
    /// returns `Ok` and leaves the file alone. The file is replaced by a
    /// rename and flushed as the [`FsyncPolicy`] requires.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] with
    /// [`Operation::SaveCommandStateSnapshot`] if the existing file cannot be
    /// read or the replacement cannot be written. A replacement that names a
    /// version beyond a stream's head fails this check only if it would
    /// otherwise be stored.
    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        let append = self.shared.append_lock.clone().lock_owned().await;
        let filename = snapshot_filename(&snapshot_id);
        let path = self.shared.roots.snapshot_path(&filename);

        let operation = Operation::SaveCommandStateSnapshot;
        if let Some(stored) = self.read_snapshot(&path, &snapshot_id, operation)?
            && !snapshot.covers(&stored)
        {
            return Ok(());
        }
        let prefixes = {
            let failed = |error| snapshot_failure(operation, error);
            let generation = self.current_index().map_err(failed)?;
            let index = self.read_index(&generation).map_err(failed)?;
            snapshot_prefixes(&index, &snapshot).ok_or_else(|| {
                snapshot_failure(operation, "snapshot version exceeds stream head")
            })?
        };
        let body = serde_json::to_vec(&StoredSnapshot { snapshot, prefixes })
            .map_err(|error| snapshot_failure(operation, error))?;
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            let _append = append;
            write_local_file(&path, &shared.roots.snapshots, &body, shared.config.fsync)
        })
        .await
        .map_err(|error| snapshot_failure(operation, error))?
        .map_err(|error| snapshot_failure(operation, error))
    }
}

fn snapshot_failure(
    operation: Operation,
    error: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> EventStoreError {
    let error = error.into();
    tracing::error!(%operation, %error, "file snapshot operation failed");
    EventStoreError::store_failure(operation, error)
}

impl FileEventStore {
    fn read_snapshot(
        &self,
        path: &Path,
        snapshot_id: &CommandStateSnapshotId,
        operation: Operation,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(snapshot_failure(operation, error)),
        };
        let Ok(stored) = serde_json::from_slice::<StoredSnapshot>(&contents) else {
            tracing::warn!(%snapshot_id, "ignoring legacy or malformed file snapshot");
            return Ok(None);
        };
        let failed = |error| snapshot_failure(operation, error);
        let generation = self.current_index().map_err(failed)?;
        let index = self.read_index(&generation).map_err(failed)?;
        Ok(stored.matches(&index).then_some(stored.snapshot))
    }
}

/// Keep local history evidence outside the portable snapshot. Older readers
/// must not mistake this envelope for a snapshot they can safely resume.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredSnapshot {
    snapshot: CommandStateSnapshot,
    prefixes: BTreeMap<String, [u8; 32]>,
}

impl StoredSnapshot {
    fn matches(&self, index: &Index) -> bool {
        snapshot_prefixes(index, &self.snapshot).as_ref() == Some(&self.prefixes)
    }
}

fn snapshot_prefixes(
    index: &Index,
    snapshot: &CommandStateSnapshot,
) -> Option<BTreeMap<String, [u8; 32]>> {
    snapshot
        .stream_versions
        .iter()
        .map(|(stream, version)| {
            let prefix = index.prefix(stream.as_ref(), (*version).into())?;
            Some((stream.to_string(), prefix))
        })
        .collect()
}

fn snapshot_filename(snapshot_id: &CommandStateSnapshotId) -> String {
    format!("{:x}", Sha256::digest(snapshot_id.as_ref().as_bytes()))
}

fn write_local_file(
    final_path: &Path,
    directory: &Path,
    body: &[u8],
    fsync: FsyncPolicy,
) -> std::io::Result<()> {
    let tmp = directory.join(format!("{}.tmp", Uuid::now_v7()));
    replace_file(&tmp, final_path, directory, body, fsync).map_err(|failure| match failure {
        WriteFailure::BeforeRename { source, .. } | WriteFailure::AfterRename(source) => source,
    })
}

/// Reads events across all streams in the order this clone first saw them.
///
/// Each event gets a local sequence number when the clone first sees it,
/// whether it was appended here or arrived through a merge, and the sequence is
/// kept in `index/`. Previously unseen events arrive after everything already
/// ingested, even when they sort earlier in a stream. Restored events can
/// reappear earlier in the sequence. Rebuilding `index/` can change the order.
///
/// Each [`StreamPosition`] identifies both the sequence and the ordered event
/// IDs visible up to that point, including events outside the filter. Both
/// read methods check this prefix before selecting a page. Do not transfer
/// positions between clones or reuse them with a different filter.
impl EventReader for FileEventStore {
    type Error = EventStoreError;

    /// Returns up to one page of events matching `filter`, in this clone's
    /// ingestion order, each with its position.
    ///
    /// The page starts after [`EventPage::after_position`], or at the first
    /// event when that is `None`. Events are selected by stream prefix (a
    /// plain, case-sensitive string prefix), by stream pattern, and by event
    /// type name: the explicit filter or the current and previous names of `E`.
    /// The page limit counts selected events.
    ///
    /// # Errors
    ///
    /// Both global read methods report [`EventStoreError::StoreFailure`] with
    /// [`Operation::ReadEvents`] if the index lock is poisoned, ingestion
    /// order could not be persisted (repair storage and refresh or reopen), or
    /// the position is absent, predates prefix checks or no longer matches
    /// the history (rebuild the model and checkpoint from the beginning).
    /// Returns [`EventStoreError::DeserializationFailed`] if a selected event
    /// does not decode as `E`.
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
        let failed = |error| EventStoreError::store_failure(Operation::ReadEvents, error);
        let generation = self.current_index().map_err(failed)?;
        let index = self.read_index(&generation).map_err(failed)?;

        if let Some(error) = &index.ingestion_error {
            tracing::error!(
                "ingestion log unavailable; repair storage and refresh or reopen before projecting"
            );
            return Err(EventStoreError::store_failure(
                Operation::ReadEvents,
                Arc::clone(error),
            ));
        }
        let after = page.after_position().map(|position| position.into_inner());
        let limit = page.limit().into_inner();
        let prefix = filter.stream_prefix();
        let pattern = filter.stream_pattern();
        let names = filter.event_type_names::<E>();

        // Pagination walks local-ingestion order (ADR-0043(c)): events are
        // delivered in the order this replica became aware of them, and the
        // cursor is the local-ingestion position — not the canonical event id.
        // Only events new to this working copy receive fresh positions.
        let remaining = index.events_after(after).ok_or_else(|| {
            let message = "file checkpoint does not match the current delivery history; rebuild the read model and checkpoint from the beginning";
            tracing::error!(?after, "{message}");
            EventStoreError::store_failure(Operation::ReadEvents, message)
        })?;
        remaining
            .iter()
            .filter(|(_, indexed)| match prefix {
                None => true,
                Some(prefix) => indexed.stream_id.starts_with(prefix.as_ref()),
            })
            .filter(|(_, indexed)| match pattern {
                // Glob pattern filtering (ADR-0047) is applied at the query
                // level, before take(), so non-matching streams don't consume
                // batch slots.
                None => true,
                Some(pattern) => pattern.matches(&indexed.stream_id),
            })
            .filter(|(_, indexed)| names.contains(&indexed.event_type.as_str()))
            .take(limit)
            .map(|(position, indexed)| {
                EventDecodeError::at_position(
                    StreamPosition::new(*position),
                    &indexed.stream_id,
                    &indexed.event_type,
                    serde_json::from_str(indexed.event_data.get()),
                )
            })
            .collect()
    }
}

impl FileEventStore {
    /// Returns the replica identity this store stamps on ordinary appends.
    /// Reconciliation uses a synthetic identity derived from the decision.
    ///
    /// It is the value given to [`FsConfig::with_replica_id`], or else the one
    /// kept in `.eventcore/replica_id`.
    pub fn replica_id(&self) -> Uuid {
        self.shared.replica_id
    }

    /// Returns the unsettled forks in the history this store loaded.
    ///
    /// A fork groups writes to the same stream from the same base version.
    /// Read-only registrations do not count. Results are ordered by stream
    /// and base version. Only a recorded decision covering the exact competing
    /// writes and their branch histories removes a fork from this list.
    ///
    /// The answer covers the last open or [`Self::refresh`] and subsequent
    /// local writes. An ordinary append can join histories without settling
    /// a fork.
    ///
    /// [`reconcile`](Self::reconcile) has an example that produces and detects
    /// a fork.
    ///
    /// # Errors
    ///
    /// Returns [`FsEventStoreError::Corrupted`] after a failed refresh or
    /// if the index lock is poisoned.
    pub fn detect_forks(&self) -> Result<Vec<Fork>, FsEventStoreError> {
        let generation = self.current_index()?;
        let index = self.read_index(&generation)?;
        Ok(index.merge.forks.clone())
    }

    /// Returns everything the store has to report about its merged history:
    /// forks, dangling transactions, replica warnings and integrity failures.
    ///
    /// Call it after opening or refreshing a freshly merged directory, before
    /// running any command, and stop if the result is not what you expect. The
    /// forks are those of [`detect_forks`](Self::detect_forks), with the same
    /// caveats.
    ///
    /// # Errors
    ///
    /// Fails exactly as [`detect_forks`](Self::detect_forks) does.
    ///
    /// # Examples
    ///
    /// ```
    /// use eventcore_fs::FileEventStore;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let directory = tempfile::tempdir()?;
    /// let store = FileEventStore::open(directory.path())?;
    ///
    /// let status = store.status()?;
    /// assert!(status.is_clean());
    /// assert!(status.forks().is_empty());
    /// # Ok(())
    /// # }
    /// ```
    pub fn status(&self) -> Result<StoreStatus, FsEventStoreError> {
        let generation = self.current_index()?;
        let index = self.read_index(&generation)?;
        let forks = index.merge.forks.clone();
        let dangling = index.merge.dangling.clone();
        let integrity_failures = index
            .integrity_failures
            .iter()
            .map(|(transaction_id, detail)| IntegrityFailure {
                transaction_id: TransactionId::new(*transaction_id),
                detail: detail.clone(),
            })
            .collect();
        Ok(StoreStatus {
            forks,
            dangling,
            replica_conflicts: index.merge.replica_conflicts.clone(),
            integrity_failures,
        })
    }

    /// Returns the number of transactions in the loaded history that have more
    /// than one parent.
    ///
    /// The count rises when a resolution or ordinary append joins multiple
    /// tips. Resolving another fork after that join does not increase it.
    /// Imported joins count only after [`Self::refresh`] or reopen. This
    /// method does not poll the directory. A changed count can signal a need
    /// to rebuild a read model, but a merge can reorder streams without
    /// adding any joins. Check for late arrivals even if the count is unchanged.
    ///
    /// # Errors
    ///
    /// Fails exactly as [`Self::detect_forks`] does.
    pub fn topology_generation(&self) -> Result<usize, FsEventStoreError> {
        let generation = self.current_index()?;
        let index = self.read_index(&generation)?;
        Ok(index
            .headers
            .values()
            .filter(|header| header.parent_transaction_ids.len() > 1)
            .count())
    }

    /// Settles forks by asking a fork resolver what to record for each one.
    ///
    /// `resolver` is called once per unsettled fork with a [`ForkContext`]
    /// holding the stream, the version both sides started from, and the events
    /// each side wrote to that stream from divergence up to the join, decoded
    /// as `E`. Shared events after a join are not part of either branch.
    /// For [`ResolutionOutcome::Resolve`] the store records the reviewed
    /// branch writes and the returned events in one transaction descending
    /// from all current tips. It settles only this fork. A newly merged
    /// branch or previously unseen divergent write reopens the fork. The
    /// file replicates through git like any other. For
    /// [`ResolutionOutcome::Unresolvable`] the fork stays and its stream is
    /// listed in the report.
    ///
    /// Resolution events are written without running a command, so no
    /// `handle` checks them against your business rules. They may belong to
    /// any stream. An empty list marks the fork settled with nothing to add.
    ///
    /// On identical histories, identical serialized answers in the same order
    /// produce byte-identical files, even on independent clones. Different tips,
    /// output order or JSON bytes (including map key order) can yield separate
    /// transactions and new forks. Existing decisions are not rewritten.
    /// Declined forks and reasons are returned in [`ReconcileReport::unresolved_forks`]
    /// for this call only.
    ///
    /// # Errors
    ///
    /// - [`FsEventStoreError::Corrupted`] before invoking any resolver if
    ///   [`Self::status`] reports missing parents or rejected files. Restore
    ///   the complete history and refresh or reopen before retrying.
    /// - [`FsEventStoreError::BranchDecode`] if any branch event does not
    ///   deserialize as `E`. All contexts are decoded and held in memory
    ///   before any resolver call or write. Use a compatible event type.
    /// - [`FsEventStoreError::Corrupted`] if a resolution event cannot be
    ///   serialized. Each decision commits separately: serialization and I/O
    ///   errors do not roll back earlier decisions.
    /// - [`FsEventStoreError::InitFailed`] if the resolution cannot be written
    ///   or flushed. A directory flush can fail after the decision is visible;
    ///   check [`Self::status`] before retrying.
    ///
    /// # Examples
    ///
    /// Two clones lend the same copy while out of contact. After the merge,
    /// the fork resolver records a dispute naming both members.
    ///
    /// ```
    /// use eventcore_fs::{FileEventStore, ResolutionOutcome};
    /// use eventcore_types::{
    ///     Event, EventStore, StreamId, StreamVersion, StreamWrites, collect_events,
    /// };
    /// # use serde::{Deserialize, Serialize};
    /// #
    /// # #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    /// # enum LibraryEvent {
    /// #     CopyLent { copy: StreamId, member: StreamId },
    /// #     LoanDisputed { copy: StreamId, claimants: Vec<StreamId> },
    /// # }
    /// #
    /// # impl Event for LibraryEvent {
    /// #     fn stream_id(&self) -> &StreamId {
    /// #         match self {
    /// #             LibraryEvent::CopyLent { copy, .. } | LibraryEvent::LoanDisputed { copy, .. } => copy,
    /// #         }
    /// #     }
    /// #
    /// #     fn event_type_name() -> &'static str {
    /// #         "LibraryEvent"
    /// #     }
    /// # }
    /// #
    /// # async fn lend(
    /// #     store: &FileEventStore,
    /// #     copy: &StreamId,
    /// #     member: &str,
    /// # ) -> Result<(), Box<dyn std::error::Error>> {
    /// #     let writes = StreamWrites::new()
    /// #         .register_stream(copy.clone(), StreamVersion::new(0))?
    /// #         .append(LibraryEvent::CopyLent {
    /// #             copy: copy.clone(),
    /// #             member: StreamId::try_new(member)?,
    /// #         })?;
    /// #     store.append_events(writes).await?;
    /// #     Ok(())
    /// # }
    /// #
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let main_desk = tempfile::tempdir()?;
    /// let bookmobile = tempfile::tempdir()?;
    /// let copy = StreamId::try_new("copy-7")?;
    ///
    /// // Each clone lends copy-7, expecting its stream to be empty.
    /// {
    ///     let desk = FileEventStore::open(main_desk.path())?;
    ///     lend(&desk, &copy, "member-ada").await?;
    ///     let van = FileEventStore::open(bookmobile.path())?;
    ///     lend(&van, &copy, "member-grace").await?;
    /// } // Both stores are closed before the merge.
    ///
    /// // What `git merge` does to a store: the other clone's transaction files
    /// // appear under `events/`.
    /// for entry in std::fs::read_dir(bookmobile.path().join("events"))? {
    ///     let file = entry?.path();
    ///     let name = file.file_name().expect("transaction files have names");
    ///     std::fs::copy(&file, main_desk.path().join("events").join(name))?;
    /// }
    ///
    /// let store = FileEventStore::open(main_desk.path())?;
    /// let forks = store.detect_forks()?;
    /// assert_eq!(forks.len(), 1);
    /// assert_eq!(forks[0].stream_id(), &copy);
    ///
    /// let report = store
    ///     .reconcile::<LibraryEvent, _>(|fork| {
    ///         let claimants: Vec<StreamId> = fork
    ///             .branches()
    ///             .iter()
    ///             .flat_map(|branch| branch.events())
    ///             .filter_map(|event| match event {
    ///                 LibraryEvent::CopyLent { member, .. } => Some(member.clone()),
    ///                 _ => None,
    ///             })
    ///             .collect();
    ///         if claimants.len() < 2 {
    ///             return ResolutionOutcome::Unresolvable("not a double loan".to_string());
    ///         }
    ///         ResolutionOutcome::Resolve(vec![LibraryEvent::LoanDisputed {
    ///             copy: fork.stream_id().clone(),
    ///             claimants,
    ///         }])
    ///     })
    ///     .await?;
    ///
    /// assert_eq!(report.resolved_count(), 1);
    /// assert!(store.status()?.is_clean());
    ///
    /// // Both loans and the dispute are in the stream.
    /// let events: Vec<LibraryEvent> = collect_events(store.read_stream(copy).await?).await?;
    /// assert_eq!(events.len(), 3);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn reconcile<E, R>(&self, resolver: R) -> Result<ReconcileReport, FsEventStoreError>
    where
        E: Event,
        R: Fn(&ForkContext<E>) -> ResolutionOutcome<E>,
    {
        let _append = self.shared.append_lock.lock().await;
        let generation = self.current_index()?;
        let forks = {
            let index = self.read_index(&generation)?;
            if !index.history_is_complete() {
                return Err(FsEventStoreError::Corrupted {
                    path: self.shared.roots.events.clone(),
                    detail: "incomplete history: check status, restore missing or rejected files and refresh or reopen".to_string(),
                });
            }
            index.merge.forks.clone()
        };

        // No application callback or decision until *every* branch decodes.
        let mut pending = Vec::with_capacity(forks.len());
        for fork in forks {
            let decision = {
                let index = self.read_index(&generation)?;
                Decision {
                    branches: index.merge.branch_writes(&fork, &index.headers),
                    fork,
                }
            };
            let context = self.build_fork_context::<E>(&decision)?;
            pending.push((decision, context));
        }

        let mut resolved = 0usize;
        let mut unresolved = Vec::new();
        for (decision, context) in pending {
            match resolver(&context) {
                ResolutionOutcome::Unresolvable(reason) => {
                    unresolved.push(UnresolvedFork {
                        fork: decision.fork,
                        reason,
                    });
                }
                ResolutionOutcome::Resolve(events) => {
                    self.write_merge_transaction(decision, &events)?;
                    resolved += 1;
                }
            }
        }
        Ok(ReconcileReport {
            resolved,
            streams: unresolved
                .iter()
                .map(|entry| entry.fork.stream_id.clone())
                .collect(),
            unresolved,
        })
    }

    fn index_poisoned(&self) -> FsEventStoreError {
        FsEventStoreError::Corrupted {
            path: self.shared.roots.root.clone(),
            detail: "index lock poisoned".to_string(),
        }
    }

    fn current_index(&self) -> Result<Arc<RwLock<Index>>, FsEventStoreError> {
        self.shared
            .index
            .read()
            .map_err(|_| self.index_poisoned())?
            .clone()
            .ok_or_else(|| FsEventStoreError::Corrupted {
                path: self.shared.roots.events.clone(),
                detail: "refresh pending or failed; wait for completion or repair storage and refresh again".to_string(),
            })
    }

    fn read_index<'a>(
        &self,
        generation: &'a RwLock<Index>,
    ) -> Result<std::sync::RwLockReadGuard<'a, Index>, FsEventStoreError> {
        generation.read().map_err(|_| self.index_poisoned())
    }

    fn build_fork_context<E: Event>(
        &self,
        decision: &Decision,
    ) -> Result<ForkContext<E>, FsEventStoreError> {
        let mut branches: Vec<BranchView<E>> = Vec::new();
        let fork = &decision.fork;
        for (transaction_id, history) in fork.transactions().iter().zip(&decision.branches) {
            let mut events: Vec<E> = Vec::new();
            for &id in history {
                let path = self.shared.roots.event_path(id);
                let (_, envelopes) = parse_transaction(&path)?;
                for envelope in envelopes {
                    if envelope.stream_id == fork.stream_id().as_ref() {
                        let event = serde_json::from_str::<E>(envelope.event_data.get()).map_err(
                            |source| FsEventStoreError::BranchDecode {
                                stream_id: fork.stream_id().clone(),
                                transaction_id: TransactionId::new(id),
                                source,
                            },
                        )?;
                        events.push(event);
                    }
                }
            }
            branches.push(BranchView {
                transaction_id: *transaction_id,
                events,
            });
        }
        Ok(ForkContext {
            stream_id: fork.stream_id().clone(),
            base_version: fork.base_version(),
            branches,
        })
    }

    fn write_merge_transaction<E: Event>(
        &self,
        decision: Decision,
        events: &[E],
    ) -> Result<(), FsEventStoreError> {
        let mut items = Vec::with_capacity(events.len());
        for event in events {
            let event_data = serde_json::value::to_raw_value(event)
                .and_then(single_line_payload)
                .map_err(|error| FsEventStoreError::Corrupted {
                    path: self.shared.roots.root.clone(),
                    detail: format!("failed to serialize resolution event: {error}"),
                })?;
            items.push((
                event.stream_id().as_ref().to_string(),
                E::event_type_name(),
                event_data,
            ));
        }

        let (header, envelopes, new_events) = {
            let generation = self.current_index()?;
            let index = self.read_index(&generation)?;
            let mut stream_bases: BTreeMap<String, usize> = BTreeMap::new();
            for (key, _, _) in &items {
                let _ = stream_bases
                    .entry(key.clone())
                    .or_insert_with(|| index.stream_head(key));
            }
            // The same complete history and serialized answer must produce
            // identical paths AND bytes, independently of the deciding clone.
            let created_at = index
                .tips
                .iter()
                .map(|id| &index.headers[id].created_at)
                .max()
                .expect("a fork has at least one tip")
                .clone();
            let identity = serde_json::to_vec(&(
                FORMAT_VERSION,
                &index.tips,
                &created_at,
                &decision,
                &stream_bases,
                &items,
            ))
            .map_err(|error| FsEventStoreError::Corrupted {
                path: self.shared.roots.root.clone(),
                detail: format!("failed to encode decision: {error}"),
            })?;
            let digest = Sha256::digest(identity);
            let derive_id = |role: &[u8], ordinal: usize| {
                let hash = Sha256::new()
                    .chain_update(b"eventcore-fs/decision/v1/")
                    .chain_update(role)
                    .chain_update(digest)
                    .chain_update((ordinal as u64).to_be_bytes())
                    .finalize();
                uuid::Builder::from_custom_bytes(hash[..16].try_into().expect("SHA-256 prefix"))
                    .into_uuid()
            };
            let (envelopes, new_events) =
                build_envelopes(&index, items, |i| derive_id(b"event", i));
            let header = TransactionHeader {
                format_version: FORMAT_VERSION,
                transaction_id: derive_id(b"transaction", 0),
                replica_id: derive_id(b"replica", 0),
                parent_transaction_ids: index.tips.clone(),
                resolves: Some(decision),
                created_at,
                stream_bases,
                content_hash: None,
            };
            (header, envelopes, new_events)
        };

        let body = serialize_transaction(&header, &envelopes).map_err(|_| {
            FsEventStoreError::Corrupted {
                path: self.shared.roots.root.clone(),
                detail: "failed to serialize merge transaction".to_string(),
            }
        })?;
        self.commit_transaction(header, new_events, &body)
    }

    /// The caller holds the append lock through the whole operation. A
    /// decision and an ordinary append have exactly the same commit point.
    fn commit_transaction(
        &self,
        header: TransactionHeader,
        new_events: Vec<IndexedEvent>,
        body: &str,
    ) -> Result<(), FsEventStoreError> {
        let roots = &self.shared.roots;
        let transaction_id = header.transaction_id;
        let final_path = roots.event_path(transaction_id);
        let fsync = self.shared.config.fsync;
        let durability = match replace_file(
            &roots.tmp_path(),
            &final_path,
            &roots.events,
            body.as_bytes(),
            fsync,
        ) {
            Ok(()) => Ok(()),
            Err(WriteFailure::BeforeRename { path, source }) => {
                return Err(FsEventStoreError::InitFailed { path, source });
            }
            Err(WriteFailure::AfterRename(source)) => {
                tracing::error!(%transaction_id, %source, "transaction visible but directory sync failed; check history before retrying");
                Err(FsEventStoreError::InitFailed {
                    path: roots.events.clone(),
                    source,
                })
            }
        };

        let generation = self.current_index()?;
        let mut index = generation.write().map_err(|_| self.index_poisoned())?;
        index.record_header(header);
        let new_entries = index.ingest_appended(new_events);
        if index.ingestion_error.is_none()
            && let Err(error) = index.log.persist(roots, &new_entries, fsync)
        {
            // A partial line may now be present. Do not append past it or
            // allow any projector to checkpoint a position we could lose.
            tracing::error!(%transaction_id, %error, "transaction committed but ingestion log failed; repair storage and refresh or reopen before projecting");
            index.ingestion_error = Some(Arc::new(error));
        }
        durability
    }
}

#[cfg(test)]
#[path = "lib.test.rs"]
mod tests;
