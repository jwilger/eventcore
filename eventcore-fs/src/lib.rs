//! An event store that keeps events as files in a directory meant to be
//! committed to git, and that can detect where two clones changed the same
//! stream while they were apart.
//!
//! Choose this backend for a tool whose data belongs next to the work it
//! describes, such as an issue tracker inside a repository, or for a
//! local-first application that synchronizes through `git push` and
//! `git pull`. The `eventcore` crate does not re-export it; depend on
//! `eventcore-fs` directly.
//!
//! In this documentation a *clone* is one git clone of the store's directory.
//! Within one clone the store is an ordinary single-writer event store. Merging
//! starts when two clones have both been written to and git brings their files
//! together.
//!
//! # What it guarantees
//!
//! - **Durability.** Each append that carries events writes one new file under
//!   `events/`, and with the default [`FsyncPolicy::Full`] returns only after
//!   the file has been flushed to disk. The file appears by a rename, so a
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
//!   clone, are not flushed to disk ([#136](https://github.com/jwilger/eventcore/issues/136)), and
//!   mean nothing in another clone.
//! - **Command-state snapshots** are files under `.eventcore/snapshots/`,
//!   local to a clone. A snapshot taken before a merge stays in use after the
//!   merge has reordered its stream ([#61](https://github.com/jwilger/eventcore/issues/61)), so delete that directory
//!   after every merge.
//! - **Tamper evidence.** A transaction file whose event lines no longer match
//!   the SHA-256 hash in its header is left out of the history and reported by
//!   [`StoreStatus::integrity_failures`].
//!
//! The store reads every transaction file when it opens and keeps the history
//! in memory, and [`read_stream`](eventcore_types::EventStore::read_stream)
//! decodes a whole stream before it returns ([#107](https://github.com/jwilger/eventcore/issues/107)). Reads
//! and appends suit histories of thousands or tens of thousands of commands,
//! not millions, and not a service that runs as several writing processes.
//!
//! The merge methods have a much lower ceiling today.
//! [`status`](FileEventStore::status),
//! [`detect_forks`](FileEventStore::detect_forks) and
//! [`reconcile`](FileEventStore::reconcile) compare every pair of transactions
//! that carry one replica identity, and the time that takes grows far faster
//! than the history: in one measurement a clone that had written 500
//! transactions waited 1.5 seconds for `status`, 15 seconds at 1,000 and 81
//! seconds at 2,000 ([#140](https://github.com/jwilger/eventcore/issues/140)). A store you merge is
//! therefore practical up to a few thousand commands for each clone.
//! Opening a store also has a ceiling: past a few tens of thousands of
//! transactions [`FileEventStore::open`] can overflow the stack
//! ([#139](https://github.com/jwilger/eventcore/issues/139)).
//!
//! Merging is the reason to choose this store, and it has tracked defects that
//! decide how you may merge. Read [Merging clones](#merging-clones) before you
//! build on it.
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
//! | `events/` | One JSON Lines file per append, named after a UUIDv7 | Yes |
//! | `.gitignore`, `.gitattributes` | Written on first open if absent, never overwritten | Yes |
//! | `.eventcore/` | Replica identity, its fingerprint, command-state snapshots | No |
//! | `index/` | The order in which this clone first saw each event | No |
//! | `checkpoints/` | Projector checkpoints, written by [`FileCheckpointStore`] | No |
//! | `locks/` | Projector leadership locks, used by [`FileProjectorCoordinator`] | No |
//! | `tmp/` | Transaction files being written | No |
//! | `.lock` | The store lock | No |
//!
//! The generated `.gitignore` excludes everything marked "No". Each transaction
//! file starts with a header line that names the clone that wrote it (its
//! *replica identity*), the newest transactions that clone knew at the time
//! (its *parents*), and the version at which the command expected each stream
//! in its consistency boundary. Every following line is one event. A file is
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
//! that expected the same stream at the same version and that no later
//! transaction descends from together. A fork is not an error. Both sides'
//! events stay in the stream, in an order every clone computes identically, and
//! [`FileEventStore::status`] and [`FileEventStore::detect_forks`] report the
//! fork so that your application can decide what it means.
//!
//! There are two ways to settle a fork. You can run ordinary commands that
//! record your policy, since a merged stream already contains both sides'
//! events. Or you can call [`FileEventStore::reconcile`] with a *fork
//! resolver*, a function that receives each fork as a [`ForkContext`] and
//! answers with a [`ResolutionOutcome`].
//!
//! These tracked defects constrain both:
//!
//! - A store that is open does not see files that arrive by `git merge` or
//!   `git pull` ([#80](https://github.com/jwilger/eventcore/issues/80)). Merge while no store is open on the
//!   directory, then open it.
//! - The first ordinary append after a merge names every newest transaction as
//!   its parent, which joins the competing transactions, and the store reports
//!   itself clean from then on although nothing was settled ([#45](https://github.com/jwilger/eventcore/issues/45)).
//!   Record the forks before you run any command.
//! - `reconcile` can leave the store permanently failing with
//!   [`FsEventStoreError::ReplicaIdentityConflict`] ([#102](https://github.com/jwilger/eventcore/issues/102)). Call it
//!   only when the store reports exactly one fork and this clone's most recent
//!   append is one of that fork's transactions.
//! - Two git branches written in one clone and then merged produce the same
//!   permanent conflict ([#103](https://github.com/jwilger/eventcore/issues/103)). Record events on one git branch per
//!   clone.
//! - Snapshots survive a merge that invalidates them ([#61](https://github.com/jwilger/eventcore/issues/61)), as
//!   noted above.
//!
//! # Replica identity
//!
//! Every clone that writes stamps its transactions with a replica identity, a
//! UUID kept in `.eventcore/replica_id`. The store expects all transactions
//! with one identity to form a single chain, and treats two that are unordered
//! as proof that an identity was duplicated. A `git clone` does not copy
//! `.eventcore/`, so each clone generates its own. To catch a directory copied
//! with `cp -r`, the identity is bound to a fingerprint of the machine, the
//! root's path and the inode of `<root>/.git`, and is regenerated when the
//! fingerprint changes. [`FsConfig::with_replica_id`] describes when to set the
//! identity yourself.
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
//! different orders.
//!
//! # Items
//!
//! | Item | Purpose |
//! | --- | --- |
//! | [`FileEventStore`] | The event store and event reader, and the merge methods. |
//! | [`FsConfig`], [`FsyncPolicy`] | Configuration. |
//! | [`FileCheckpointStore`] | Projector checkpoints as files. |
//! | [`FileProjectorCoordinator`], [`FileLeadershipGuard`] | Projector leadership through file locks. |
//! | [`StoreStatus`], [`Fork`], [`DanglingTransaction`], [`IntegrityFailure`], [`TransactionId`] | What a store reports about its merged history. |
//! | [`ForkContext`], [`BranchView`], [`ResolutionOutcome`], [`ReconcileReport`] | The fork resolver's input, answer and result. |
//! | [`FsEventStoreError`], [`FsCheckpointError`], [`FsCoordinationError`] | Errors. |
//!
//! The crate has no feature flags.
//!
//! # Further reading
//!
//! [Store events in files and merge with git](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/file-store.md) walks
//! through the git workflow, a startup sequence that works around the defects
//! above, and projections after a merge.
//! [Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md) compares the four
//! backends.

mod config;
mod coordination;
mod error;
mod format;
mod index;
mod ingestion;
mod merge;
mod replica;

use std::collections::BTreeMap;
use std::fs;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, RwLock};

use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, Event, EventDecodeError, EventFilter, EventPage,
    EventRead, EventReader, EventStore, EventStoreError, EventStream, EventStreamSlice, Operation,
    StreamId, StreamPosition, StreamVersion, StreamWriteEntry, StreamWrites,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub use config::{FsConfig, FsyncPolicy};
pub use coordination::{FileCheckpointStore, FileLeadershipGuard, FileProjectorCoordinator};
pub use error::{FsCheckpointError, FsCoordinationError, FsEventStoreError};
pub use merge::{
    BranchView, DanglingTransaction, Fork, ForkContext, IntegrityFailure, ReconcileReport,
    ResolutionOutcome, StoreStatus, TransactionId,
};

use config::Roots;
use coordination::StoreLockGuard;
use format::{
    FORMAT_VERSION, TransactionHeader, parse_transaction, serialize_transaction,
    write_transaction_file,
};
use index::{Index, build_envelopes, compute_tips, scan_index};
use merge::{detect_dangling_in, detect_forks_in};

#[derive(Debug)]
struct Shared {
    roots: Roots,
    replica_id: Uuid,
    config: FsConfig,
    index: RwLock<Index>,
    append_lock: tokio::sync::Mutex<()>,
    _store_lock: StoreLockGuard,
}

/// An event store and event reader backed by a directory of transaction files.
///
/// [`open`](Self::open) reads every file under `events/` into an in-memory
/// index, from which all reads are served. The store is `Clone`; clones share
/// the index and the directory lock, which is released when the last clone is
/// dropped. Appends run their file I/O on Tokio's blocking thread pool and so
/// need a Tokio runtime.
///
/// Besides the storage traits, the store has the methods that deal with merged
/// history: [`status`](Self::status), [`detect_forks`](Self::detect_forks),
/// [`reconcile`](Self::reconcile) and
/// [`topology_generation`](Self::topology_generation). The
/// [crate documentation](crate) explains the model behind them and the tracked
/// defects that limit their use.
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

    /// Opens the store described by `config`.
    ///
    /// Opening creates the root and its subdirectories, writes `.gitignore` and
    /// `.gitattributes` where they are absent, takes the exclusive lock on
    /// `<root>/.lock`, determines the replica identity, and reads every
    /// `.jsonl` file under `events/` into memory. Startup time and memory
    /// therefore grow with the whole history. There is no migration step.
    ///
    /// Files that arrive under `events/` after this call, for example through
    /// `git pull`, are not seen until the store is opened again
    /// ([#80](https://github.com/jwilger/eventcore/issues/80)).
    ///
    /// Opening walks each transaction's ancestors recursively, and a long
    /// enough history overflows the stack and aborts the process: in a release
    /// build, between 20,000 and 30,000 transactions on a Tokio worker thread
    /// ([#139](https://github.com/jwilger/eventcore/issues/139)).
    ///
    /// # Errors
    ///
    /// - [`FsEventStoreError::StoreLocked`] if a store is already open on the
    ///   root, in this process or another.
    /// - [`FsEventStoreError::InitFailed`] if a directory or file cannot be
    ///   created, read or locked.
    /// - [`FsEventStoreError::Corrupted`] if a transaction file, the replica
    ///   identity or the ingestion log does not parse. A transaction file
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
        roots.create_dirs()?;
        write_git_metadata(&roots)?;
        let store_lock = StoreLockGuard::acquire(&roots.store_lock_path())?;
        let replica_id = replica::load_or_create_replica_id(&roots, &config)?;
        let index = scan_index(&roots)?;
        Ok(Self {
            shared: Arc::new(Shared {
                roots,
                replica_id,
                config,
                index: RwLock::new(index),
                append_lock: tokio::sync::Mutex::new(()),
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
/// events, the version of an existing event can change. Failures are reported
/// as [`EventStoreError::StoreFailure`] with the operation, without the
/// underlying I/O error ([#95](https://github.com/jwilger/eventcore/issues/95)).
impl EventStore for FileEventStore {
    /// Returns the events of one stream in the store's computed order,
    /// deserialized from their stored JSON as `E`.
    ///
    /// A stream that was never written yields no events. The whole stream is
    /// deserialized before this method returns ([#107](https://github.com/jwilger/eventcore/issues/107)). An event
    /// whose JSON does not deserialize as `E` is yielded as an
    /// [`EventStoreError::DeserializationFailed`] item; the read itself still
    /// returns `Ok`. An event stored as a different type is returned as `E`
    /// whenever its JSON happens to fit ([#62](https://github.com/jwilger/eventcore/issues/62)).
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        // Events live in an in-memory index behind an `RwLock`. We deserialize
        // each indexed event into the requested type while holding the read
        // guard (preserving read-time linearization order), then release the
        // lock and yield the per-event results one at a time. A per-event
        // decode failure surfaces as an `Err` item. The executor consumes the
        // stream incrementally; only this local index is read up front.
        let items: Vec<Result<E, EventStoreError>> = {
            let index = self
                .shared
                .index
                .read()
                .map_err(|_| EventStoreError::StoreFailure {
                    operation: Operation::ReadStream,
                })?;
            match index.streams.get(stream_id.as_ref()) {
                None => Vec::new(),
                Some(stream) => stream
                    .iter()
                    .map(|indexed| {
                        serde_json::from_value::<E>(indexed.event_data.clone()).map_err(|error| {
                            EventStoreError::DeserializationFailed {
                                stream_id: stream_id.clone(),
                                detail: error.to_string(),
                            }
                        })
                    })
                    .collect(),
            }
        };

        Ok(EventStream::new(futures::stream::iter(items)))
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
        let items: Vec<Result<E, EventStoreError>> = {
            let index = self
                .shared
                .index
                .read()
                .map_err(|_| EventStoreError::StoreFailure {
                    operation: Operation::ReadStream,
                })?;
            let count: usize = exclusive_version.into();
            match index.streams.get(stream_id.as_ref()) {
                None => Vec::new(),
                Some(stream) => stream
                    .iter()
                    .skip(count)
                    .map(|indexed| {
                        serde_json::from_value::<E>(indexed.event_data.clone()).map_err(|error| {
                            EventStoreError::DeserializationFailed {
                                stream_id: stream_id.clone(),
                                detail: error.to_string(),
                            }
                        })
                    })
                    .collect(),
            }
        };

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
    /// of every registered stream.
    ///
    /// When `writes` contains no events the method returns `Ok` without
    /// checking the expected versions and without writing a file
    /// ([#58](https://github.com/jwilger/eventcore/issues/58)).
    ///
    /// # Errors
    ///
    /// [`EventStoreError::VersionConflict`] names a stream whose version
    /// differs from the expected one; nothing has been written, and
    /// `eventcore::execute` retries the command. The check sees only the
    /// history this store loaded, so it cannot conflict with a clone it has
    /// not merged.
    ///
    /// [`EventStoreError::StoreFailure`] reports a file that could not be
    /// written, flushed or renamed; nothing has been stored. The same error is
    /// returned when the transaction file is already in `events/` and the
    /// ingestion order under `index/` could not be written. The events are
    /// then stored and readable although the call failed
    /// ([#132](https://github.com/jwilger/eventcore/issues/132)), so
    /// read the stream before you repeat the command.
    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let _append = self.shared.append_lock.lock().await;

        let expected = writes.expected_versions().clone();
        let entries = writes.into_entries();
        if entries.is_empty() {
            return Ok(EventStreamSlice);
        }

        let transaction_id = Uuid::now_v7();
        let (header, envelopes, new_events) = {
            let index = self
                .shared
                .index
                .read()
                .map_err(|_| EventStoreError::StoreFailure {
                    operation: Operation::AppendEvents,
                })?;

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

            let parent_transaction_ids = index.tips.clone();
            let stream_bases: BTreeMap<String, usize> = expected
                .iter()
                .map(|(stream_id, version)| (stream_id.as_ref().to_string(), usize::from(*version)))
                .collect();

            let items: Vec<(String, &'static str, serde_json::Value)> = entries
                .into_iter()
                .map(|entry| {
                    let StreamWriteEntry {
                        stream_id,
                        event_type,
                        event_data,
                        ..
                    } = entry;
                    // event_data is pre-serialized JSON. Parse it back into a
                    // Value so the on-disk envelope (and its integrity anchor)
                    // stays byte-identical to the historical representation.
                    let event_data = serde_json::from_str::<serde_json::Value>(event_data.get())
                        .map_err(|_| EventStoreError::StoreFailure {
                            operation: Operation::AppendEvents,
                        })?;
                    Ok((stream_id.as_ref().to_string(), event_type, event_data))
                })
                .collect::<Result<Vec<_>, EventStoreError>>()?;
            let (envelopes, new_events) = build_envelopes(&index, items);

            let header = TransactionHeader {
                format_version: FORMAT_VERSION,
                transaction_id,
                replica_id: self.shared.replica_id,
                parent_transaction_ids,
                created_at: chrono::Utc::now().to_rfc3339(),
                stream_bases,
                content_hash: None,
            };
            (header, envelopes, new_events)
        };

        let body = serialize_transaction(&header, &envelopes)?;

        let tmp_path = self.shared.roots.tmp_path(transaction_id);
        let final_path = self.shared.roots.event_path(transaction_id);
        let events_dir = self.shared.roots.events.clone();
        let fsync = self.shared.config.fsync;
        let write_result = tokio::task::spawn_blocking(move || {
            write_transaction_file(&tmp_path, &final_path, &events_dir, &body, fsync)
        })
        .await;
        match write_result {
            Ok(Ok(())) => {}
            Ok(Err(_)) | Err(_) => {
                return Err(EventStoreError::StoreFailure {
                    operation: Operation::AppendEvents,
                });
            }
        }

        {
            let mut index =
                self.shared
                    .index
                    .write()
                    .map_err(|_| EventStoreError::StoreFailure {
                        operation: Operation::AppendEvents,
                    })?;
            let _ = index.headers.insert(transaction_id, header);
            let mut new_entries: Vec<(Uuid, u64)> = Vec::with_capacity(new_events.len());
            for indexed in new_events {
                index
                    .streams
                    .entry(indexed.stream_id.clone())
                    .or_default()
                    .push(indexed.clone());
                let (_position, entry) = index.ingest_appended(indexed);
                new_entries.push(entry);
            }
            index.tips = vec![transaction_id];
            index
                .log
                .persist(&self.shared.roots, &new_entries)
                .map_err(|_| EventStoreError::StoreFailure {
                    operation: Operation::AppendEvents,
                })?;
        }

        Ok(EventStreamSlice)
    }

    /// Returns the snapshot stored for `snapshot_id`, or `None` if there is
    /// none.
    ///
    /// Snapshots are files under `.eventcore/snapshots/`, named by the SHA-256
    /// of the identifier. They are local to this clone and are not invalidated
    /// when a merge reorders a stream they cover ([#61](https://github.com/jwilger/eventcore/issues/61)).
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if the file cannot be read or
    /// is not a snapshot. `execute` does not fall back to a full replay in
    /// that case ([#71](https://github.com/jwilger/eventcore/issues/71)).
    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        let path = self
            .shared
            .roots
            .snapshot_path(&snapshot_filename(&snapshot_id));
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(EventStoreError::StoreFailure {
                    operation: Operation::ReadStream,
                });
            }
        };
        serde_json::from_str(&contents)
            .map(Some)
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::ReadStream,
            })
    }

    /// Stores a snapshot for `snapshot_id` unless a newer one is already there.
    ///
    /// An existing snapshot is replaced only when the new one
    /// [covers](CommandStateSnapshot::covers) it, that is, records every stream
    /// of the old one at the same or a later version. Otherwise the call
    /// returns `Ok` and leaves the file alone. The file is replaced by a
    /// rename and flushed as the [`FsyncPolicy`] requires.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if the existing file cannot be
    /// read or parsed, or the new one cannot be written.
    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        let _append = self.shared.append_lock.lock().await;
        let filename = snapshot_filename(&snapshot_id);
        let path = self.shared.roots.snapshot_path(&filename);

        match fs::read_to_string(&path) {
            Ok(contents) => {
                let stored: CommandStateSnapshot =
                    serde_json::from_str(&contents).map_err(|_| EventStoreError::StoreFailure {
                        operation: Operation::AppendEvents,
                    })?;
                if !snapshot.covers(&stored) {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(EventStoreError::StoreFailure {
                    operation: Operation::AppendEvents,
                });
            }
        }

        let body = serde_json::to_vec(&snapshot).map_err(|_| EventStoreError::StoreFailure {
            operation: Operation::AppendEvents,
        })?;
        let tmp_path = self.shared.roots.snapshot_tmp_path(&filename);
        let snapshots_dir = self.shared.roots.snapshots.clone();
        let fsync = self.shared.config.fsync;
        tokio::task::spawn_blocking(move || {
            write_snapshot_file(&tmp_path, &path, &snapshots_dir, &body, fsync)
        })
        .await
        .map_err(|_| EventStoreError::StoreFailure {
            operation: Operation::AppendEvents,
        })?
        .map_err(|_| EventStoreError::StoreFailure {
            operation: Operation::AppendEvents,
        })
    }
}

fn snapshot_filename(snapshot_id: &CommandStateSnapshotId) -> String {
    format!("{:x}", Sha256::digest(snapshot_id.as_ref().as_bytes()))
}

fn write_snapshot_file(
    tmp_path: &Path,
    final_path: &Path,
    snapshots_dir: &Path,
    body: &[u8],
    fsync: FsyncPolicy,
) -> std::io::Result<()> {
    {
        let mut file = File::create(tmp_path)?;
        file.write_all(body)?;
        if matches!(fsync, FsyncPolicy::Full) {
            file.sync_all()?;
        }
    }
    fs::rename(tmp_path, final_path)?;
    if matches!(fsync, FsyncPolicy::Full) {
        let dir = File::open(snapshots_dir)?;
        dir.sync_all()?;
    }
    Ok(())
}

/// Reads events across all streams in the order this clone first saw them.
///
/// Each event gets a local sequence number when the clone first sees it,
/// whether it was appended here or arrived through a merge, and the sequence is
/// kept in `index/`. An event's [`StreamPosition`] encodes that number. Events
/// that arrive through a merge are therefore delivered after everything the
/// clone already had, even where they sort earlier in their stream, so a
/// projector never misses a merged event and never has to rewind.
///
/// A position means something only in the clone that produced it. Do not send
/// one to another clone or compare positions from two clones. If `index/` is
/// deleted the numbering is rebuilt from scratch and existing checkpoints
/// point at the wrong events, so delete `checkpoints/` with it.
impl EventReader for FileEventStore {
    type Error = EventStoreError;

    /// Returns up to one page of events matching `filter`, in this clone's
    /// ingestion order, each with its position.
    ///
    /// The page starts after [`EventPage::after_position`], or at the first
    /// event when that is `None`. Events are selected by stream prefix (a
    /// plain, case-sensitive string prefix), by stream pattern, and by event
    /// type name: the one set on the filter, or `E::event_type_name()` when the
    /// filter sets none. The page limit counts selected events.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if the index lock is poisoned
    /// or [`EventStoreError::DeserializationFailed`] if a selected event does
    /// not decode as `E`.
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
        let index = self
            .shared
            .index
            .read()
            .map_err(|_| EventStoreError::StoreFailure {
                operation: Operation::ReadStream,
            })?;

        let after = page.after_position().map(|position| position.into_inner());
        let limit = page.limit().into_inner();
        let prefix = filter.stream_prefix();
        let pattern = filter.stream_pattern();
        let explicit_type = filter.event_type();

        // Pagination walks local-ingestion order (ADR-0043(c)): events are
        // delivered in the order this replica became aware of them, and the
        // cursor is the local-ingestion position — not the canonical event id.
        // A merge-introduced event sorts after everything previously ingested,
        // so a live projection never rewinds and never skips it.
        index
            .by_ingestion
            .iter()
            .filter(|(position, _)| match after {
                None => true,
                Some(after_position) => *position > after_position,
            })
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
            .filter(|(_, indexed)| {
                let wanted = explicit_type.unwrap_or_else(|| E::event_type_name());
                indexed.event_type == wanted
            })
            .take(limit)
            .map(|(position, indexed)| {
                EventDecodeError::at_position(
                    StreamPosition::new(*position),
                    &indexed.stream_id,
                    &indexed.event_type,
                    serde_json::from_value(indexed.event_data.clone()),
                )
            })
            .collect()
    }
}

impl FileEventStore {
    /// Returns the replica identity this store stamps on the transactions it
    /// writes.
    ///
    /// It is the value given to [`FsConfig::with_replica_id`], or else the one
    /// kept in `.eventcore/replica_id`.
    pub fn replica_id(&self) -> Uuid {
        self.shared.replica_id
    }

    /// Returns the unsettled forks in the history this store loaded.
    ///
    /// A fork is two or more transactions that expected the same stream at the
    /// same version and that no later transaction descends from together. The
    /// result is ordered by stream and base version. A store written by a
    /// single clone that never merged has none, with one exception: a fork is
    /// recorded for every stream in a command's consistency boundary,
    /// including streams it only read, so two commands that read one stream
    /// and wrote others are reported as a fork on the stream they read
    /// ([#81](https://github.com/jwilger/eventcore/issues/81)). That report lasts until the clone's next append,
    /// which descends from both.
    ///
    /// The answer covers the transaction files present when the store was
    /// opened and everything this store has written since. Files that git
    /// adds to `events/` while the store is open are not seen until it is
    /// reopened ([#80](https://github.com/jwilger/eventcore/issues/80)). An ordinary append after a merge descends from all the
    /// competing transactions, after which the fork is no longer reported
    /// although nothing settled it ([#45](https://github.com/jwilger/eventcore/issues/45)).
    ///
    /// [`reconcile`](Self::reconcile) has an example that produces and detects
    /// a fork.
    ///
    /// # Errors
    ///
    /// Returns [`FsEventStoreError::ReplicaIdentityConflict`] if two
    /// transactions carry the same replica identity and neither descends from
    /// the other, and [`FsEventStoreError::Corrupted`] if a header names an
    /// invalid stream ID or the index lock is poisoned.
    pub fn detect_forks(&self) -> Result<Vec<Fork>, FsEventStoreError> {
        let index = self.read_index()?;
        detect_forks_in(&index.headers)
    }

    /// Returns everything the store has to report about its merged history:
    /// forks, dangling transactions and integrity failures.
    ///
    /// Call it after opening a store on a freshly merged directory, before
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
        let index = self.read_index()?;
        let forks = detect_forks_in(&index.headers)?;
        let dangling = detect_dangling_in(&index.headers);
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
            integrity_failures,
        })
    }

    /// Returns the number of transactions in the loaded history that have more
    /// than one parent.
    ///
    /// The count rises when [`reconcile`](Self::reconcile) resolves a fork and
    /// when the first ordinary append after a `git merge` joins the two sides.
    /// It does not rise at the merge itself, although the merge has already
    /// reordered streams. Use it to notice a merge that went unhandled: store
    /// the value next to a read model that depends on event order, and rebuild
    /// the read model when the value found at startup differs.
    ///
    /// # Errors
    ///
    /// Returns [`FsEventStoreError::Corrupted`] if the index lock is poisoned.
    pub fn topology_generation(&self) -> Result<usize, FsEventStoreError> {
        let index = self.read_index()?;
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
    /// each competing transaction wrote to that stream, deserialized as `E`.
    /// For [`ResolutionOutcome::Resolve`] the store writes one more transaction
    /// file whose parents are the competing transactions and whose content is
    /// the returned events, after which the fork is no longer reported. The
    /// file replicates through git like any other. For
    /// [`ResolutionOutcome::Unresolvable`] the fork stays and its stream is
    /// listed in the report.
    ///
    /// Resolution events are written without running a command, so no
    /// `handle` checks them against your business rules. They may belong to
    /// any stream. An empty list marks the fork settled with nothing to add.
    ///
    /// Several tracked defects limit when this method is safe:
    ///
    /// - It can leave the store permanently failing with
    ///   [`FsEventStoreError::ReplicaIdentityConflict`], although it returned
    ///   `Ok` ([#102](https://github.com/jwilger/eventcore/issues/102)). The resolution carries this clone's replica
    ///   identity and descends only from the fork's transactions, so anything
    ///   else this clone wrote that they do not descend from becomes an
    ///   unordered transaction with the same identity. Call `reconcile` only
    ///   when the store reports exactly one fork and this clone's most recent
    ///   append is one of that fork's transactions. Otherwise settle the fork
    ///   with ordinary commands.
    /// - Each branch holds only the events of the one competing transaction,
    ///   not those its clone appended to the stream afterwards
    ///   ([#45](https://github.com/jwilger/eventcore/issues/45)).
    /// - The reason given with `Unresolvable` is discarded ([#83](https://github.com/jwilger/eventcore/issues/83)).
    /// - If two clones each resolve the same fork before they synchronize,
    ///   their resolutions form a new fork on the next merge ([#82](https://github.com/jwilger/eventcore/issues/82)).
    ///
    /// # Errors
    ///
    /// - [`FsEventStoreError::ReplicaIdentityConflict`] if the history already
    ///   holds two unordered transactions with one replica identity.
    /// - [`FsEventStoreError::Corrupted`] if a branch event does not
    ///   deserialize as `E`, which stops the call with earlier forks already
    ///   resolved ([#84](https://github.com/jwilger/eventcore/issues/84)), or if a resolution event cannot be
    ///   serialized.
    /// - [`FsEventStoreError::InitFailed`] if the resolution's file cannot be
    ///   written.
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
        let forks = {
            let index = self.read_index()?;
            detect_forks_in(&index.headers)?
        };

        let mut resolved = 0usize;
        let mut unresolved: Vec<StreamId> = Vec::new();
        for fork in forks {
            let context = self.build_fork_context::<E>(&fork)?;
            match resolver(&context) {
                ResolutionOutcome::Unresolvable(_reason) => {
                    unresolved.push(fork.stream_id().clone());
                }
                ResolutionOutcome::Resolve(events) => {
                    self.write_merge_transaction(&fork, &events)?;
                    resolved += 1;
                }
            }
        }
        Ok(ReconcileReport {
            resolved,
            unresolved,
        })
    }

    fn read_index(&self) -> Result<std::sync::RwLockReadGuard<'_, Index>, FsEventStoreError> {
        self.shared
            .index
            .read()
            .map_err(|_| FsEventStoreError::Corrupted {
                path: self.shared.roots.root.clone(),
                detail: "index lock poisoned".to_string(),
            })
    }

    fn build_fork_context<E: Event>(
        &self,
        fork: &Fork,
    ) -> Result<ForkContext<E>, FsEventStoreError> {
        let mut branches: Vec<BranchView<E>> = Vec::new();
        for transaction_id in fork.transactions() {
            let path = self.shared.roots.event_path((*transaction_id).into_inner());
            let (_header, envelopes) = parse_transaction(&path)?;
            let mut events: Vec<E> = Vec::new();
            for envelope in envelopes {
                if envelope.stream_id == fork.stream_id().as_ref() {
                    let event =
                        serde_json::from_value::<E>(envelope.event_data).map_err(|error| {
                            FsEventStoreError::Corrupted {
                                path: path.clone(),
                                detail: format!(
                                    "branch event does not match resolver type: {error}"
                                ),
                            }
                        })?;
                    events.push(event);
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
        fork: &Fork,
        events: &[E],
    ) -> Result<(), FsEventStoreError> {
        let transaction_id = Uuid::now_v7();
        let parents: Vec<Uuid> = fork
            .transactions()
            .iter()
            .map(|transaction_id| (*transaction_id).into_inner())
            .collect();

        let mut items: Vec<(String, &'static str, serde_json::Value)> =
            Vec::with_capacity(events.len());
        for event in events {
            let event_data =
                serde_json::to_value(event).map_err(|error| FsEventStoreError::Corrupted {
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
            let index = self.read_index()?;
            let mut stream_bases: BTreeMap<String, usize> = BTreeMap::new();
            for (key, _, _) in &items {
                let _ = stream_bases
                    .entry(key.clone())
                    .or_insert_with(|| index.stream_head(key));
            }
            let (envelopes, new_events) = build_envelopes(&index, items);
            let header = TransactionHeader {
                format_version: FORMAT_VERSION,
                transaction_id,
                replica_id: self.shared.replica_id,
                parent_transaction_ids: parents,
                created_at: chrono::Utc::now().to_rfc3339(),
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
        let tmp_path = self.shared.roots.tmp_path(transaction_id);
        let final_path = self.shared.roots.event_path(transaction_id);
        write_transaction_file(
            &tmp_path,
            &final_path,
            &self.shared.roots.events,
            &body,
            self.shared.config.fsync,
        )
        .map_err(|source| FsEventStoreError::InitFailed {
            path: final_path.clone(),
            source,
        })?;

        let mut index = self
            .shared
            .index
            .write()
            .map_err(|_| FsEventStoreError::Corrupted {
                path: self.shared.roots.root.clone(),
                detail: "index lock poisoned".to_string(),
            })?;
        let _ = index.headers.insert(transaction_id, header);
        let mut new_entries: Vec<(Uuid, u64)> = Vec::with_capacity(new_events.len());
        for indexed in new_events {
            index
                .streams
                .entry(indexed.stream_id.clone())
                .or_default()
                .push(indexed.clone());
            let (_position, entry) = index.ingest_appended(indexed);
            new_entries.push(entry);
        }
        index.tips = compute_tips(&index.headers);
        index
            .log
            .persist(&self.shared.roots, &new_entries)
            .map_err(|error| FsEventStoreError::Corrupted {
                path: self.shared.roots.root.clone(),
                detail: format!("failed to persist ingestion log: {error}"),
            })?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "lib.test.rs"]
mod tests;
