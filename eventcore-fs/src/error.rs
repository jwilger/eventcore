//! Error types for the file backend.

use std::path::PathBuf;

/// Error returned when opening a [`FileEventStore`](crate::FileEventStore) and
/// by its merge methods.
///
/// Reads and appends through the storage traits report
/// [`EventStoreError`](eventcore_types::EventStoreError) instead.
#[derive(Debug, thiserror::Error)]
pub enum FsEventStoreError {
    /// A directory or file under the root could not be created, read, written
    /// or locked.
    ///
    /// `source` is the operating system's error. Check the path and its
    /// permissions, and free disk space if a write failed.
    #[error("failed to initialize file event store at {path}: {source}")]
    InitFailed {
        /// The path that could not be created or read.
        path: PathBuf,
        /// The underlying filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// A store is already open on this root, in this process or another.
    ///
    /// A directory has one writer at a time. Share one
    /// [`FileEventStore`](crate::FileEventStore) through its clones, or wait
    /// for the other process to finish. The lock is released when the last
    /// clone is dropped or its process exits.
    #[error("event store at {path} is locked by another process or handle")]
    StoreLocked {
        /// The store root whose lock is held.
        path: PathBuf,
    },
    /// A file the store depends on does not have the expected content.
    ///
    /// Raised when a transaction file, the replica identity or the ingestion
    /// log does not parse. A cycle in the transaction graph names the
    /// `events/` directory instead of one file. Restore the affected files from
    /// git history or a backup. A line of `index/ingestion.log` cut short by a crash raises
    /// this too ([#138](https://github.com/jwilger/eventcore/issues/138)). The files under `index/` can be deleted and are
    /// rebuilt, but the rebuilt order renumbers every position
    /// ([#137](https://github.com/jwilger/eventcore/issues/137)), so delete `checkpoints/` with them and let every projector
    /// rebuild. Deleting `.eventcore/` gives the clone a new replica identity
    /// and discards its command-state snapshots.
    ///
    /// `reconcile` also reports it when a branch event does not deserialize
    /// as the fork resolver's event type ([#84](https://github.com/jwilger/eventcore/issues/84)), and the merge
    /// methods report it for a poisoned internal lock. In those cases no file
    /// is damaged and `path` names the file being read or the store root.
    #[error("corrupted file at {path}: {detail}")]
    Corrupted {
        /// The file that could not be parsed.
        path: PathBuf,
        /// What went wrong.
        detail: String,
    },
    /// Two transactions carry the same replica identity although neither
    /// descends from the other, which a single writer cannot produce.
    ///
    /// The store takes this as proof that an identity was duplicated and
    /// refuses to report on the history: `status`, `detect_forks` and
    /// `reconcile` return this error from then on. Commands keep running, but
    /// forks can no longer be detected, and no tool repairs the store.
    ///
    /// The causes are a directory copied together with its `.eventcore/`
    /// directory in a way the fingerprint did not catch, two writers given the
    /// same identity through
    /// [`FsConfig::with_replica_id`](crate::FsConfig::with_replica_id), and two
    /// tracked defects: `reconcile` can write resolutions that collide with
    /// this clone's other transactions ([#102](https://github.com/jwilger/eventcore/issues/102)), and two git branches
    /// written in one clone collide when merged ([#103](https://github.com/jwilger/eventcore/issues/103)).
    #[error(
        "replica identity conflict: transactions {first} and {second} both \
         carry replica id {replica_id} but are concurrent (not a single linear writer)"
    )]
    ReplicaIdentityConflict {
        /// One colliding transaction id.
        first: uuid::Uuid,
        /// The other colliding transaction id.
        second: uuid::Uuid,
        /// The replica identity both transactions carry.
        replica_id: uuid::Uuid,
    },
}

/// Error returned by [`FileCheckpointStore`](crate::FileCheckpointStore).
#[derive(Debug, thiserror::Error)]
pub enum FsCheckpointError {
    /// The checkpoint directory or a checkpoint file could not be created,
    /// read or written. Check the path and its permissions.
    #[error("checkpoint io error: {0}")]
    Io(#[from] std::io::Error),
    /// A checkpoint file does not contain a UUID.
    ///
    /// Correct or delete the file named by `path`. Deleting it makes the
    /// projector start from the first event.
    #[error("corrupted checkpoint at {path}: {detail}")]
    Corrupted {
        /// The checkpoint file that could not be parsed.
        path: PathBuf,
        /// What went wrong.
        detail: String,
    },
}

/// Error returned by [`FileProjectorCoordinator`](crate::FileProjectorCoordinator).
#[derive(Debug, thiserror::Error)]
pub enum FsCoordinationError {
    /// Another holder has the lock file for this projector, so the projector
    /// is already running on this machine.
    ///
    /// This is the normal result on a standby instance. Try again later; the
    /// lock frees when the leader's guard is dropped or its process exits.
    #[error(
        "leadership not acquired for subscription '{subscription_name}': another instance holds the lock"
    )]
    LeadershipNotAcquired {
        /// The subscription whose leadership is held elsewhere.
        subscription_name: String,
    },
    /// The lock directory or a lock file could not be created, or the lock
    /// request failed for a reason other than the lock being held. Check the
    /// path and its permissions.
    #[error("coordination io error: {0}")]
    Io(#[from] std::io::Error),
}
