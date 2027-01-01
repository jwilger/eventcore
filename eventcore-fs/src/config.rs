//! Store configuration and the resolved on-disk directory layout.

use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::error::FsEventStoreError;

/// Whether the store flushes what it writes to disk before it reports success.
///
/// Set it with [`FsConfig::with_fsync`]. The policy covers transaction files
/// and command-state snapshots. Checkpoints written by
/// [`FileCheckpointStore`](crate::FileCheckpointStore)
/// ([#136](https://github.com/jwilger/eventcore/issues/136)) and the ingestion order under `index/`
/// are never flushed explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FsyncPolicy {
    /// Flush each transaction file before renaming it into `events/`, then
    /// flush the `events/` directory. This is the default.
    ///
    /// An append that returned `Ok` has its transaction file on disk, and
    /// survives a power failure once the directory entry is on disk too. The
    /// directory flush is attempted and its failure is ignored
    /// ([#122](https://github.com/jwilger/eventcore/issues/122)), so on
    /// a filesystem that cannot flush a directory the append reports success
    /// without that second guarantee. Each append pays for the flush, which is
    /// usually the dominant cost of a command.
    #[default]
    Full,
    /// Skip every flush and leave writing to the operating system.
    ///
    /// Appends still appear atomically, by rename, and survive a crash of the
    /// process. A power failure or kernel crash can lose or truncate recent
    /// transactions. Suitable for tests, where it makes a suite much faster,
    /// and for data you can afford to lose.
    None,
}

/// Settings for [`FileEventStore::open_with_config`](crate::FileEventStore::open_with_config).
///
/// Build one with [`new`](Self::new) and adjust it with the `with_` methods.
///
/// # Examples
///
/// ```
/// use eventcore_fs::{FsConfig, FsyncPolicy};
///
/// // A store for a test: no flushing.
/// let config = FsConfig::new("target/test-library").with_fsync(FsyncPolicy::None);
/// # let _ = config;
/// ```
#[derive(Debug, Clone)]
pub struct FsConfig {
    pub(crate) root: PathBuf,
    pub(crate) fsync: FsyncPolicy,
    pub(crate) replica_id: Option<Uuid>,
}

impl FsConfig {
    /// Creates a configuration for the store rooted at `root`, with
    /// [`FsyncPolicy::Full`] and a generated replica identity.
    ///
    /// The directory does not have to exist; opening the store creates it and
    /// any missing parents.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            fsync: FsyncPolicy::Full,
            replica_id: None,
        }
    }

    /// Sets whether writes are flushed to disk. Default: [`FsyncPolicy::Full`].
    pub fn with_fsync(mut self, policy: FsyncPolicy) -> Self {
        self.fsync = policy;
        self
    }

    /// Sets the replica identity this store stamps on its transactions,
    /// in place of the one the store generates and keeps.
    ///
    /// By default the store generates a UUID on first open, records it in
    /// `<root>/.eventcore/replica_id`, and generates a new one whenever the
    /// fingerprint in `<root>/.eventcore/replica_fingerprint` no longer
    /// matches. The fingerprint is made of a machine ID (the content of
    /// `/etc/machine-id` or `/var/lib/dbus/machine-id`, else the `HOSTNAME`
    /// environment variable, else the literal `unknown`), the canonical path
    /// of the root, and on Unix the inode of `<root>/.git`. That detects a
    /// directory copied to another path or machine. It does not detect a
    /// restored disk image or a volume mounted at the same path on a system
    /// without a machine-id file, which includes macOS, Windows and many
    /// containers.
    ///
    /// In such environments, and wherever writers are provisioned
    /// deliberately, pass an identity here. The value is used as given and is
    /// not written to disk, so pass it on every open. You are responsible for
    /// giving every independent writer a different one: two writers that share
    /// an identity make `status`, `detect_forks` and `reconcile` fail with
    /// [`FsEventStoreError::ReplicaIdentityConflict`](crate::FsEventStoreError::ReplicaIdentityConflict)
    /// once their histories are merged.
    ///
    /// The identity belongs to the directory and does not change with the git
    /// branch. Recording events on two branches in one clone and merging them
    /// produces the same conflict ([#103](https://github.com/jwilger/eventcore/issues/103)).
    ///
    /// # Examples
    ///
    /// ```
    /// use eventcore_fs::{FileEventStore, FsConfig, FsyncPolicy};
    /// use uuid::Uuid;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let directory = tempfile::tempdir()?;
    /// // In a real deployment, read this from the container's configuration.
    /// let identity = Uuid::now_v7();
    ///
    /// let store = FileEventStore::open_with_config(
    ///     FsConfig::new(directory.path())
    ///         .with_fsync(FsyncPolicy::None)
    ///         .with_replica_id(identity),
    /// )?;
    ///
    /// assert_eq!(store.replica_id(), identity);
    /// # Ok(())
    /// # }
    /// ```
    pub fn with_replica_id(mut self, replica_id: Uuid) -> Self {
        self.replica_id = Some(replica_id);
        self
    }
}

/// Resolved paths under a store root. Only `events/` is committed to git;
/// `tmp/`, `index/`, and `.eventcore/` (including command-state snapshots),
/// plus the `.lock` file, are derived/local.
#[derive(Debug, Clone)]
pub(crate) struct Roots {
    pub(crate) root: PathBuf,
    pub(crate) events: PathBuf,
    pub(crate) tmp: PathBuf,
    pub(crate) eventcore: PathBuf,
    pub(crate) snapshots: PathBuf,
    pub(crate) index: PathBuf,
}

impl Roots {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            events: root.join("events"),
            tmp: root.join("tmp"),
            eventcore: root.join(".eventcore"),
            snapshots: root.join(".eventcore/snapshots"),
            index: root.join("index"),
        }
    }

    pub(crate) fn create_dirs(&self) -> Result<(), FsEventStoreError> {
        for dir in [
            &self.events,
            &self.tmp,
            &self.eventcore,
            &self.snapshots,
            &self.index,
        ] {
            fs::create_dir_all(dir).map_err(|source| FsEventStoreError::InitFailed {
                path: dir.clone(),
                source,
            })?;
        }
        Ok(())
    }

    pub(crate) fn store_lock_path(&self) -> PathBuf {
        self.root.join(".lock")
    }

    pub(crate) fn replica_id_path(&self) -> PathBuf {
        self.eventcore.join("replica_id")
    }

    pub(crate) fn replica_fingerprint_path(&self) -> PathBuf {
        self.eventcore.join("replica_fingerprint")
    }

    pub(crate) fn ingestion_log_path(&self) -> PathBuf {
        self.index.join("ingestion.log")
    }

    pub(crate) fn snapshot_path(&self, filename: &str) -> PathBuf {
        self.snapshots.join(format!("{filename}.json"))
    }

    pub(crate) fn snapshot_tmp_path(&self, filename: &str) -> PathBuf {
        self.snapshots.join(format!("{filename}.json.tmp"))
    }

    pub(crate) fn event_path(&self, transaction_id: Uuid) -> PathBuf {
        self.events.join(format!("{transaction_id}.jsonl"))
    }

    pub(crate) fn tmp_path(&self, transaction_id: Uuid) -> PathBuf {
        self.tmp.join(format!("{transaction_id}.jsonl.tmp"))
    }
}
