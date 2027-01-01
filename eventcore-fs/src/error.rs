//! Error types for the file backend.

use std::path::PathBuf;

/// Error returned when opening a [`FileEventStore`](crate::FileEventStore) and
/// by its merge methods.
///
/// Reads and appends through the storage traits report
/// [`EventStoreError`](eventcore_types::EventStoreError) instead.
#[derive(Debug, thiserror::Error)]
pub enum FsEventStoreError {
    /// A directory or file could not be created, read, written, flushed
    /// or locked. A failed flush after a resolution rename leaves the
    /// decision visible; inspect the store before trying again.
    ///
    /// `source` is the operating system's error. Check the path and its
    /// permissions, and free disk space if a write failed.
    #[error("file event store I/O failed at {path}: {source}")]
    InitFailed {
        /// The affected path, including the staging file for a failed write.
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
    /// clone is dropped and queued writes finish, or its process exits.
    #[error("event store at {path} is locked by another process or handle")]
    StoreLocked {
        /// The store root whose lock is held.
        path: PathBuf,
    },
    /// A branch payload could not be decoded as the requested resolver event
    /// type. Choose a compatible schema. No resolver has run or decision been
    /// written by this call. This does not indicate file corruption.
    #[error(
        "cannot decode branch event for stream {stream_id} in transaction {transaction_id} as the resolver's event type: {source}"
    )]
    BranchDecode {
        /// Stream whose branch could not be presented.
        stream_id: eventcore_types::StreamId,
        /// Transaction containing the incompatible event, possibly after the fork root.
        transaction_id: crate::TransactionId,
        /// The underlying deserialization error.
        #[source]
        source: serde_json::Error,
    },
    /// A file the store depends on does not have the expected content.
    ///
    /// Raised when a transaction file, the replica identity or the ingestion
    /// log does not parse. A cycle or a repeated transaction or event ID names
    /// the `events/` directory. Restore the intended files from git or a backup.
    /// Opening or refreshing repairs a torn final line of `index/ingestion.log` but rejects
    /// malformed records, repeated event IDs and sequences that do not count
    /// up from one. Restore a matching log or rebuild the index. If that
    /// changes a checkpoint's history, the reader rejects it; replay into an
    /// empty model with a fresh checkpoint.
    /// Deleting `.eventcore/` gives the clone a new replica identity
    /// and discards its command-state snapshots.
    ///
    /// `reconcile` rejects histories with missing parents or rejected files
    /// before calling the resolver. Inspect `status`, restore the files and
    /// refresh or reopen. An index is unavailable during a refresh or after a failed
    /// scan. Merge methods also report this for a poisoned internal lock or
    /// a resolution event that cannot be serialized. In those cases no file
    /// is damaged.
    #[error("corrupted file at {path}: {detail}")]
    Corrupted {
        /// The file that could not be parsed.
        path: PathBuf,
        /// What went wrong.
        detail: String,
    },
    /// Legacy error retained for source compatibility. Reopen the store and
    /// inspect [`StoreStatus::replica_conflicts`](crate::StoreStatus::replica_conflicts)
    /// instead. Concurrent transactions from one replica are advisory: they
    /// can come from branches of the same working copy. No files need deletion.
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
    /// read, written or flushed. Check the path and permissions. A directory
    /// flush failure can leave the new value visible. Retry the same save.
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
