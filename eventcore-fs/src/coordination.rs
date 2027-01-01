//! Locking and projector coordination (ADR-0040): the cross-process store
//! lock, the checkpoint store, and per-subscription advisory leadership locks.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use eventcore_types::{CheckpointStore, ProjectorCoordinator, StreamPosition};
use uuid::Uuid;

use crate::config::{FsConfig, FsyncPolicy, prepare_directory};
use crate::error::{FsCheckpointError, FsCoordinationError, FsEventStoreError};
use crate::write_local_file;

/// Encode a subscription name into a collision-free, filesystem-safe stem by
/// hex-encoding its UTF-8 bytes. Injective: distinct names never collide.
fn sanitize(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len() * 2);
    for byte in name.as_bytes() {
        encoded.push_str(&format!("{byte:02x}"));
    }
    encoded
}

/// Holds an exclusive advisory lock on `<root>/.lock` for the store's lifetime.
/// The lock is released by the OS when the `File` is dropped.
#[derive(Debug)]
pub(crate) struct StoreLockGuard {
    _file: File,
}

impl StoreLockGuard {
    pub(crate) fn acquire(path: &Path) -> Result<Self, FsEventStoreError> {
        let file = File::create(path).map_err(|source| FsEventStoreError::InitFailed {
            path: path.to_path_buf(),
            source,
        })?;
        match fs4::FileExt::try_lock(&file) {
            Ok(()) => Ok(Self { _file: file }),
            Err(error) => Err(map_try_lock_to_store_locked(error, path)),
        }
    }
}

fn map_try_lock_to_store_locked(error: fs4::TryLockError, path: &Path) -> FsEventStoreError {
    match error {
        fs4::TryLockError::WouldBlock => FsEventStoreError::StoreLocked {
            path: path.to_path_buf(),
        },
        fs4::TryLockError::Error(source) => FsEventStoreError::InitFailed {
            path: path.to_path_buf(),
            source,
        },
    }
}

/// Projector checkpoints kept as one small file per projector name.
///
/// The files live under `<root>/checkpoints`, each named by the hex encoding
/// of the projector's name. Open it on the same root as the
/// [`FileEventStore`](crate::FileEventStore) whose events the projector reads;
/// it does not take the store's lock, so it can be opened while the store is.
/// A clone refers to the same directory.
///
/// Checkpoints are positions in one clone's ingestion order. They are excluded
/// from git by the generated `.gitignore` and must stay that way. This store
/// loads opaque positions without opening the history. [`FileEventStore`](crate::FileEventStore)
/// checks them when reading the next page. If a checkout or a rebuilt index
/// changed the prefix, or the position predates prefix checks, start over with
/// both an empty read model and a fresh checkpoint.
///
/// # Examples
///
/// ```
/// use eventcore_fs::FileCheckpointStore;
/// use eventcore_types::{CheckpointStore, StreamPosition};
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let directory = tempfile::tempdir()?;
/// let checkpoints = FileCheckpointStore::open(directory.path())?;
/// assert_eq!(checkpoints.load("overdue-loans").await?, None);
///
/// let position = StreamPosition::new(uuid::Uuid::now_v7());
/// checkpoints.save("overdue-loans", position).await?;
/// assert_eq!(checkpoints.load("overdue-loans").await?, Some(position));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct FileCheckpointStore {
    dir: PathBuf,
    fsync: FsyncPolicy,
}

impl FileCheckpointStore {
    /// Opens the checkpoint store for `root`, creating `<root>/checkpoints` if
    /// it does not exist. Uses [`FsyncPolicy::Full`] independently of the event store.
    ///
    /// # Errors
    ///
    /// Returns [`FsCheckpointError::Io`] if the directory cannot be created or flushed.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, FsCheckpointError> {
        Self::open_with_config(FsConfig::new(root.as_ref()))
    }

    /// Opens the checkpoint directory with the configured root and flush policy.
    /// Replica identity is only used by the event store.
    ///
    /// # Errors
    ///
    /// Returns [`FsCheckpointError::Io`] if the directory cannot be created
    /// or `Full` was requested and directory sync fails.
    pub fn open_with_config(config: FsConfig) -> Result<Self, FsCheckpointError> {
        let dir = config.root.join("checkpoints");
        prepare_directory(&dir, config.fsync)?;
        Ok(Self {
            dir,
            fsync: config.fsync,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{}.json", sanitize(name)))
    }
}

/// Keeps each projector's checkpoint in a file of its own.
impl CheckpointStore for FileCheckpointStore {
    type Error = FsCheckpointError;

    /// Returns the position last saved for `name`, or `None` if the projector
    /// has no checkpoint file.
    ///
    /// # Errors
    ///
    /// Returns [`FsCheckpointError::Corrupted`] if the file does not contain a
    /// UUID and [`FsCheckpointError::Io`] if it cannot be read.
    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        let path = self.path(name);
        match fs::read_to_string(&path) {
            Ok(contents) => {
                let uuid = Uuid::parse_str(contents.trim()).map_err(|error| {
                    FsCheckpointError::Corrupted {
                        path: path.clone(),
                        detail: error.to_string(),
                    }
                })?;
                Ok(Some(StreamPosition::new(uuid)))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(FsCheckpointError::Io(error)),
        }
    }

    /// Stores `position` as the checkpoint for `name`, replacing any earlier
    /// value without comparing the two.
    ///
    /// The file is replaced by a rename, so a reader never sees a partial
    /// value. [`FsyncPolicy::Full`] flushes the file before replacement and
    /// the directory afterwards. Use leadership to serialize progress: two
    /// writers cannot tear a file, but the last rename wins.
    ///
    /// # Errors
    ///
    /// Returns [`FsCheckpointError::Io`] if the file cannot be written or
    /// renamed, or either flush fails. After a directory flush error the new
    /// position is visible but durability is uncertain. Retry the same save.
    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        let path = self.path(name);
        write_local_file(
            &path,
            &self.dir,
            position.into_inner().to_string().as_bytes(),
            self.fsync,
        )?;
        Ok(())
    }
}

/// Projector leadership through operating-system file locks.
///
/// Each projector name has a lock file under `<root>/locks`, and the leader
/// holds an exclusive advisory lock on it. The lock excludes every other
/// holder on the same machine, in this process or another, and the operating
/// system releases it if the holder dies. It does not coordinate processes on
/// different machines. A clone refers to the same directory.
///
/// # Examples
///
/// ```
/// use eventcore_fs::{FileProjectorCoordinator, FsCoordinationError};
/// use eventcore_types::ProjectorCoordinator;
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let directory = tempfile::tempdir()?;
/// let coordinator = FileProjectorCoordinator::open(directory.path())?;
///
/// let leader = coordinator.try_acquire("overdue-loans").await?;
/// assert!(matches!(
///     coordinator.try_acquire("overdue-loans").await,
///     Err(FsCoordinationError::LeadershipNotAcquired { .. })
/// ));
///
/// drop(leader);
/// assert!(coordinator.try_acquire("overdue-loans").await.is_ok());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct FileProjectorCoordinator {
    dir: PathBuf,
}

impl FileProjectorCoordinator {
    /// Opens the coordinator for `root`, creating `<root>/locks` if it does
    /// not exist.
    ///
    /// # Errors
    ///
    /// Returns [`FsCoordinationError::Io`] if the directory cannot be created.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, FsCoordinationError> {
        let dir = root.as_ref().join("locks");
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }
}

/// Grants leadership for a projector name to one holder per machine.
impl ProjectorCoordinator for FileProjectorCoordinator {
    type Error = FsCoordinationError;
    type Guard = FileLeadershipGuard;

    fn is_contention(error: &Self::Error) -> bool {
        matches!(error, FsCoordinationError::LeadershipNotAcquired { .. })
    }

    /// Takes leadership for `subscription_name` if nobody holds its lock file,
    /// without waiting.
    ///
    /// Leadership lasts until the returned guard is dropped.
    ///
    /// # Errors
    ///
    /// [`FsCoordinationError::LeadershipNotAcquired`] if the lock is held, and
    /// [`FsCoordinationError::Io`] if the lock file cannot be created or the
    /// lock request fails for another reason.
    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        let path = self
            .dir
            .join(format!("{}.lock", sanitize(subscription_name)));
        let file = File::create(&path)?;
        match fs4::FileExt::try_lock(&file) {
            Ok(()) => Ok(FileLeadershipGuard { _file: file }),
            Err(fs4::TryLockError::WouldBlock) => Err(FsCoordinationError::LeadershipNotAcquired {
                subscription_name: subscription_name.to_string(),
            }),
            Err(fs4::TryLockError::Error(error)) => Err(FsCoordinationError::Io(error)),
        }
    }
}

/// Proof of leadership for one projector name, returned by
/// [`FileProjectorCoordinator`]'s `try_acquire`.
///
/// The guard holds the open lock file. Dropping it closes the file, which
/// releases the lock at once; the lock file itself stays on disk.
#[derive(Debug)]
pub struct FileLeadershipGuard {
    _file: File,
}

#[cfg(test)]
#[path = "coordination.test.rs"]
mod tests;
