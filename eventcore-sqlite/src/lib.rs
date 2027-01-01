//! An event store that keeps events, projector checkpoints and command-state
//! snapshots in one SQLite database file.
//!
//! Choose this backend for a desktop or command-line application, an embedded
//! device, or a service that runs as a single process. There is no server to
//! operate, and the file can be encrypted at rest with SQLCipher. Applications
//! usually reach the crate as `eventcore::sqlite`, through the `sqlite` feature
//! of `eventcore`. Use `sqlite-encryption` instead to link SQLCipher.
//!
//! # What it guarantees
//!
//! [`SqliteEventStore`] owns one connection behind an asynchronous mutex. Every
//! read, append, checkpoint save and projection poll takes that mutex in turn,
//! so within one process and one store value appends are atomic and
//! version-checked, and nothing runs in parallel: commands on unrelated streams
//! commit one after the other.
//!
//! - **Durability.** An append returns after SQLite has committed its
//!   transaction. [`SqliteEventStore::new`] switches the file to write-ahead
//!   logging and leaves SQLite's `synchronous` setting at its default.
//! - **Share one store for writes.** An append that loses a race with another
//!   connection can fail with [`EventStoreError::StoreFailure`], which `execute`
//!   does not retry ([#88](https://github.com/jwilger/eventcore/issues/88)).
//! - **Projector leadership.** File stores exclude other store values and
//!   processes opening the same canonical path on one machine. Each projector
//!   takes an OS advisory lock in `<database>.eventcore-locks/`. Keep this
//!   directory writable and never remove or replace it or its files while
//!   running. Use one path, not hard links or alternate mounts. Upgrade all
//!   runners first: 3.1.0 did not take these locks. Private in-memory stores
//!   coordinate only runners sharing that store.
//! - **Checkpoints and snapshots** are rows in the same file as the events and
//!   last as long as the file does.
//! - **Triggers reject accidental edits.** After migration, `UPDATE`, `DELETE`
//!   and conflicting `REPLACE` operations cannot overwrite events. A file owner
//!   can remove the triggers, so restrict write access to the database.
//!
//! It is not suitable for a service that runs as several processes, or for a
//! busy server where commands must commit concurrently. Use `eventcore-postgres`
//! there.
//!
//! # Example
//!
//! The example opens a private in-memory database, creates the schema, appends
//! one event and reads it back. For a database file, replace
//! [`SqliteEventStore::in_memory`] with [`SqliteEventStore::new`]. Most code
//! passes the store to `eventcore::execute` and `eventcore::run_projection`
//! and never calls the storage traits itself.
//!
//! ```
//! use eventcore_sqlite::SqliteEventStore;
//! use eventcore_types::{
//!     Event, EventStore, StreamId, StreamVersion, StreamWrites, collect_events,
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
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let store = SqliteEventStore::in_memory()?;
//! store.migrate().await?;
//!
//! let member = StreamId::try_new("member-ada")?;
//! let joined = LibraryEvent::MemberJoined {
//!     member: member.clone(),
//!     name: "Ada".to_string(),
//! };
//! let writes = StreamWrites::new()
//!     .register_stream(member.clone(), StreamVersion::new(0))?
//!     .append(joined.clone())?;
//! store.append_events(writes).await?;
//!
//! let events: Vec<LibraryEvent> = collect_events(store.read_stream(member).await?).await?;
//! assert_eq!(events, vec![joined]);
//! # Ok(())
//! # }
//! ```
//!
//! # Configuration
//!
//! [`SqliteConfig`] has two public fields and no `Default`.
//!
//! | Field | Type | Default | Valid values |
//! | --- | --- | --- | --- |
//! | `path` | `PathBuf` | Required | Path of the database file, which is created if absent |
//! | `encryption_key` | `Option<String>` | Required | `None`, or a key that requires SQLCipher at runtime |
//!
//! [`SqliteEventStore::new`] sets the journal mode to write-ahead logging and
//! applies the key. Nothing else is configurable there; for any other pragma,
//! open the connection yourself and pass it to
//! [`SqliteEventStore::from_connection`]. No constructor creates the schema:
//! call [`SqliteEventStore::migrate`] on every start.
//!
//! # Feature flags
//!
//! | Feature | Default | Effect |
//! | --- | --- | --- |
//! | `bundled` | yes | Compiles SQLite from source and links it statically, so the target machine needs no SQLite library. Disable it to link a system SQLite. |
//! | `encryption` | no | Links a bundled SQLCipher with a vendored OpenSSL in place of plain SQLite, which makes `encryption_key` take effect. |
//!
//! Enable `sqlite-encryption` on `eventcore` or `encryption` on this crate.
//! Both store constructors reject a configured key if the linked library
//! does not support SQLCipher. See [`SqliteConfig::encryption_key`].
//!
//! # Items
//!
//! | Item | Purpose |
//! | --- | --- |
//! | [`SqliteEventStore`] | Events, checkpoints, snapshots and leadership in one value. The type to pass to `execute` and `run_projection`. |
//! | [`SqliteConfig`] | Path and optional key for [`SqliteEventStore::new`] and [`SqliteCheckpointStore::new`]. |
//! | [`SqliteCheckpointStore`] | Checkpoints alone, for keeping them in a different file from the events. |
//! | [`SqliteProjectorCoordinator`] | In-process leadership alone. |
//! | [`SqliteCoordinationGuard`] | Held while a projector is leader; dropping it releases leadership. |
//! | [`SqliteEventStoreError`], [`SqliteCheckpointError`], [`SqliteCoordinationError`] | Errors of construction and migration, of checkpoints, and of leadership. |
//! | [`rusqlite`] | The `rusqlite` version this crate links, for building a connection to hand to `from_connection`. |
//!
//! # Further reading
//!
//! [Run on SQLite](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/sqlite.md) covers backups under write-ahead
//! logging, encryption and the concurrency model.
//! [Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md) compares the four
//! backends.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use eventcore_types::{
    CheckpointStore, CommandStateSnapshot, CommandStateSnapshotId, Event, EventDecodeError,
    EventFilter, EventPage, EventRead, EventReader, EventStore, EventStoreError, EventStream,
    EventStreamSlice, Operation, ProjectorCoordinator, StreamId, StreamPosition, StreamVersion,
    StreamWriteEntry, StreamWrites,
};
/// The `rusqlite` crate this backend is compiled against.
///
/// A connection passed to [`SqliteEventStore::from_connection`] must come from
/// this exact version, because a second `rusqlite` in the build is an unrelated
/// type and two crates that each link a native SQLite library do not build
/// together. Use this re-export and do not add `rusqlite` to your own
/// `Cargo.toml`. The version can change with any EventCore release.
pub use rusqlite;
use rusqlite::OptionalExtension;
use rusqlite::{params, params_from_iter};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::{error, info, instrument, warn};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Error returned when opening or migrating a [`SqliteEventStore`] or a
/// [`SqliteCheckpointStore`].
///
/// Reads and appends do not use this type; they report
/// [`EventStoreError`].
#[derive(Debug, Error)]
pub enum SqliteEventStoreError {
    /// The database could not be opened or prepared.
    ///
    /// Causes are a path that cannot be opened or created, a failure to switch
    /// to write-ahead logging, a key supplied without SQLCipher, or a key that
    /// does not fit the file (a wrong key, or a key for an unencrypted file).
    /// Check the path, its permissions and the key.
    #[error("failed to open SQLite connection: {0}")]
    ConnectionFailed(#[source] rusqlite::Error),

    /// A table, index or trigger could not be created in `migrate`.
    ///
    /// The usual causes are a read-only file or directory, a full disk, and a
    /// file locked by another connection.
    #[error("migration failed: {0}")]
    MigrationFailed(#[source] rusqlite::Error),

    /// The blocking task that runs the migration panicked or was cancelled
    /// because the Tokio runtime is shutting down.
    ///
    /// The string is the join error's message.
    #[error("internal task failed: {0}")]
    TaskFailed(String),
}

/// Error returned by the SQLite [`CheckpointStore`] implementations.
#[derive(Debug, Error)]
pub enum SqliteCheckpointError {
    /// SQLite rejected the checkpoint query or update.
    ///
    /// The most common cause is a database that was never migrated, so the
    /// `eventcore_subscription_versions` table does not exist. Call `migrate`
    /// once before loading or saving checkpoints.
    #[error("database operation failed: {0}")]
    DatabaseError(#[source] rusqlite::Error),

    /// The stored position is not a UUID.
    ///
    /// EventCore writes only UUIDs, so the row was changed by something else.
    /// `position` is the text found. Correct or delete the projector's row in
    /// `eventcore_subscription_versions`; deleting it makes the projector start
    /// from the first event.
    #[error("corrupted checkpoint: invalid position UUID '{position}': {source}")]
    CorruptedCheckpoint {
        /// The text found in the row where a UUID was expected.
        position: String,
        /// The UUID parse failure for that text.
        #[source]
        source: uuid::Error,
    },

    /// The blocking task that runs the query panicked or was cancelled because
    /// the Tokio runtime is shutting down.
    ///
    /// The string is the join error's message.
    #[error("internal task failed: {0}")]
    TaskFailed(String),
}

/// Error returned by the SQLite [`ProjectorCoordinator`] implementations.
#[derive(Debug, Error)]
pub enum SqliteCoordinationError {
    /// A guard for `subscription_name` is alive on the same database file
    /// or local coordinator, so that projector is already running.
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

    /// The file lock could not be set up or requested. Check the database
    /// path, directory permissions and support for local advisory locks.
    #[error("SQLite projector lock failed: {0}")]
    Io(#[from] io::Error),

    /// A thread panicked while holding the lock that guards the leadership set.
    ///
    /// The lock stays poisoned, so every later call on the same value fails the
    /// same way. Open a new store or coordinator.
    #[error("coordination lock poisoned: {message}")]
    LockPoisoned {
        /// The message of the poisoned lock's error.
        message: String,
    },
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Where the database file is and, optionally, the key that encrypts it.
///
/// Both fields are public and there is no `Default`, so build a value with a
/// struct literal. [`SqliteEventStore::new`] and [`SqliteCheckpointStore::new`]
/// accept it. `Debug` prints `[REDACTED]` in place of a key.
///
/// # Examples
///
/// ```
/// use eventcore_sqlite::SqliteConfig;
///
/// let config = SqliteConfig {
///     path: "library.db".into(),
///     encryption_key: Some("correct horse battery staple".to_string()),
/// };
///
/// assert!(!format!("{config:?}").contains("correct horse"));
/// ```
#[derive(Clone)]
pub struct SqliteConfig {
    /// Path of the database file. There is no default.
    ///
    /// The file is created if it does not exist; its parent directory must
    /// already exist. In write-ahead logging mode SQLite keeps `-wal` and `-shm`
    /// files next to it, and that mode does not work on a network file system.
    pub path: PathBuf,
    /// SQLCipher key for encryption at rest, or `None` for a plain database.
    /// There is no default.
    ///
    /// Enable `sqlite-encryption` on `eventcore` or `encryption` on this
    /// crate to link SQLCipher. Both constructors check `PRAGMA cipher_version`
    /// when a key is supplied and return [`SqliteEventStoreError::ConnectionFailed`]
    /// if SQLCipher is unavailable, before setting up the database.
    ///
    /// With SQLCipher linked, the key is applied before anything else and
    /// checked by reading the schema table, so a wrong key, or a key given for
    /// an unencrypted file, fails the constructor with
    /// [`SqliteEventStoreError::ConnectionFailed`]. There is no key rotation;
    /// SQLCipher's `PRAGMA rekey` is available through a connection of your
    /// own.
    pub encryption_key: Option<String>,
}

impl std::fmt::Debug for SqliteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteConfig")
            .field("path", &self.path)
            .field(
                "encryption_key",
                &self.encryption_key.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Shared connection helper
// ---------------------------------------------------------------------------

/// Internal helper for opening and configuring a SQLite connection.
/// Shared by `SqliteEventStore` and `SqliteCheckpointStore` to avoid
/// duplicating connection setup logic.
fn open_connection(
    path: &PathBuf,
    encryption_key: Option<&str>,
) -> Result<rusqlite::Connection, SqliteEventStoreError> {
    let conn = rusqlite::Connection::open(path).map_err(SqliteEventStoreError::ConnectionFailed)?;
    // SQLCipher requires PRAGMA key before any other PRAGMA, otherwise the
    // database file is treated as unencrypted and subsequent operations fail.
    if let Some(key) = encryption_key {
        apply_encryption_key(&conn, key)?;
        // Validate the key works before proceeding.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
            .map_err(SqliteEventStoreError::ConnectionFailed)?;
    }
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(SqliteEventStoreError::ConnectionFailed)?;
    Ok(conn)
}

fn open_in_memory_connection() -> Result<rusqlite::Connection, SqliteEventStoreError> {
    let conn =
        rusqlite::Connection::open_in_memory().map_err(SqliteEventStoreError::ConnectionFailed)?;
    // WAL mode is a no-op for in-memory databases but kept for code consistency.
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(SqliteEventStoreError::ConnectionFailed)?;
    Ok(conn)
}

fn apply_encryption_key(
    conn: &rusqlite::Connection,
    key: &str,
) -> Result<(), SqliteEventStoreError> {
    conn.pragma_update(None, "key", key)
        .map_err(SqliteEventStoreError::ConnectionFailed)?;
    // Plain SQLite silently accepts unknown pragmas, including `key`. Check
    // the actual linked engine before touching the schema or enabling WAL.
    let version: Option<String> = conn
        .pragma_query_value(None, "cipher_version", |row| row.get(0))
        .optional()
        .map_err(SqliteEventStoreError::ConnectionFailed)?;
    if version.is_none() {
        return Err(SqliteEventStoreError::ConnectionFailed(
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                Some("an encryption key requires SQLCipher; enable eventcore/sqlite-encryption or eventcore-sqlite/encryption".into()),
            ),
        ));
    }
    Ok(())
}

/// Map a `JoinError` from `spawn_blocking` into an `EventStoreError`.
fn map_join_error(e: tokio::task::JoinError, operation: Operation) -> EventStoreError {
    error!(error = %e, ?operation, "[sqlite] spawn_blocking task failed");
    EventStoreError::store_failure(operation, e)
}

/// Map a `JoinError` from `spawn_blocking` into a `SqliteEventStoreError`.
fn map_join_error_migration(e: tokio::task::JoinError) -> SqliteEventStoreError {
    SqliteEventStoreError::TaskFailed(e.to_string())
}

/// Map a `JoinError` from `spawn_blocking` into a `SqliteCheckpointError`.
fn map_join_error_checkpoint(e: tokio::task::JoinError) -> SqliteCheckpointError {
    SqliteCheckpointError::TaskFailed(e.to_string())
}

// ---------------------------------------------------------------------------
// Shared checkpoint helpers
// ---------------------------------------------------------------------------

fn checkpoint_load(
    conn: &rusqlite::Connection,
    name: &str,
) -> Result<Option<StreamPosition>, SqliteCheckpointError> {
    let mut stmt = conn
        .prepare(
            "SELECT last_position FROM eventcore_subscription_versions WHERE subscription_name = ?1",
        )
        .map_err(SqliteCheckpointError::DatabaseError)?;

    let result: Option<String> = stmt
        .query_row(params![name], |row| row.get(0))
        .optional()
        .map_err(SqliteCheckpointError::DatabaseError)?;

    match result {
        Some(pos_str) => {
            let uuid = Uuid::parse_str(&pos_str).map_err(|e| {
                SqliteCheckpointError::CorruptedCheckpoint {
                    position: pos_str,
                    source: e,
                }
            })?;
            Ok(Some(StreamPosition::new(uuid)))
        }
        None => Ok(None),
    }
}

fn checkpoint_save(
    conn: &rusqlite::Connection,
    name: &str,
    position_str: &str,
) -> Result<(), SqliteCheckpointError> {
    let _ = conn.execute(
        "INSERT INTO eventcore_subscription_versions (subscription_name, last_position, updated_at)
         VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
         ON CONFLICT (subscription_name) DO UPDATE SET last_position = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        params![name, position_str],
    )
    .map_err(SqliteCheckpointError::DatabaseError)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared coordination helpers
// ---------------------------------------------------------------------------

enum Coordination {
    Local(SqliteProjectorCoordinator),
    File(PathBuf),
    UnknownPath,
}

fn acquire_file_lock(
    database: PathBuf,
    name: String,
) -> Result<SqliteCoordinationGuard, SqliteCoordinationError> {
    let mut directory = database.canonicalize()?.into_os_string();
    directory.push(".eventcore-locks");
    fs::create_dir_all(&directory)?;
    // A name is arbitrary UTF-8, not a path component. Use a stable, bounded
    // filename across processes, including on case-insensitive filesystems.
    let path = PathBuf::from(directory).join(format!("{:x}.lock", Sha256::digest(name.as_bytes())));
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match fs4::FileExt::try_lock(&file) {
        Ok(()) => Ok(SqliteCoordinationGuard {
            _lock: Leadership::File(file),
        }),
        Err(fs4::TryLockError::WouldBlock) => Err(SqliteCoordinationError::LeadershipNotAcquired {
            subscription_name: name,
        }),
        Err(fs4::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn try_acquire_lock(
    locks: &std::sync::RwLock<HashSet<String>>,
    subscription_name: &str,
) -> Result<(), SqliteCoordinationError> {
    let mut guard = locks
        .write()
        .map_err(|e| SqliteCoordinationError::LockPoisoned {
            message: e.to_string(),
        })?;
    if guard.contains(subscription_name) {
        return Err(SqliteCoordinationError::LeadershipNotAcquired {
            subscription_name: subscription_name.to_string(),
        });
    }
    let _ = guard.insert(subscription_name.to_string());
    Ok(())
}

// ---------------------------------------------------------------------------
// SqliteEventStore
// ---------------------------------------------------------------------------

/// Event store, event reader, checkpoint store and projector coordinator backed
/// by one SQLite connection.
///
/// Open a store with [`new`](Self::new) for a database file,
/// [`in_memory`](Self::in_memory) for a private database that vanishes with the
/// store, or [`from_connection`](Self::from_connection) for a connection you
/// configured yourself. Then call [`migrate`](Self::migrate) before anything
/// else. The [crate documentation](crate) has a complete example.
///
/// The store is not `Clone`. `execute` and `run_projection` take it by
/// reference, so wrap it in an [`Arc`] to share it between tasks. Every method
/// except the constructors runs its SQL on Tokio's blocking thread pool and so
/// needs a Tokio runtime.
///
/// Database operations take turns on the connection. Share one store for
/// writes; [projector locks](crate#what-it-guarantees) coordinate independent
/// openers of a file but do not serialize their appends.
pub struct SqliteEventStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
    coordination: Coordination,
}

impl std::fmt::Debug for SqliteEventStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteEventStore").finish_non_exhaustive()
    }
}

impl SqliteEventStore {
    /// Opens the database file at `config.path`, creating it if it does not
    /// exist.
    ///
    /// The connection is prepared in this order: the encryption key, if one is
    /// configured, is applied and checked; then the journal mode is set to
    /// write-ahead logging. No tables are created; call
    /// [`migrate`](Self::migrate) next. A configured key requires SQLCipher;
    /// see [`SqliteConfig::encryption_key`].
    ///
    /// # Errors
    ///
    /// Returns [`SqliteEventStoreError::ConnectionFailed`] if the file cannot
    /// be opened or created, if a key is supplied without SQLCipher or does
    /// not fit the file, or if the journal mode cannot be changed.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use eventcore_sqlite::{SqliteConfig, SqliteEventStore};
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let store = SqliteEventStore::new(SqliteConfig {
    ///     path: "library.db".into(),
    ///     encryption_key: None,
    /// })?;
    /// store.migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(config: SqliteConfig) -> Result<Self, SqliteEventStoreError> {
        let conn = open_connection(&config.path, config.encryption_key.as_deref())?;
        Ok(Self::from_connection(conn))
    }

    /// Opens a private in-memory database that is discarded when the store is
    /// dropped.
    ///
    /// Each call creates a separate database. It still needs
    /// [`migrate`](Self::migrate). Unlike `eventcore-memory`, this store writes
    /// events as JSON and reads them back through SQL, which makes it the
    /// better test double for an application that ships on SQLite.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteEventStoreError::ConnectionFailed`] if SQLite cannot
    /// create the database.
    pub fn in_memory() -> Result<Self, SqliteEventStoreError> {
        Ok(Self::from_connection(open_in_memory_connection()?))
    }

    /// Wraps a connection that you opened and configured.
    ///
    /// The store applies nothing to the connection: no write-ahead logging, no
    /// encryption key, no other pragma. Set what you need before handing it
    /// over, with `PRAGMA key` first on an encrypted database. Build the
    /// connection with the re-exported [`rusqlite`] so that its type matches.
    /// The schema is not created; call [`migrate`](Self::migrate) next.
    /// Pattern reads reserve the connection-local `eventcore_stream_matches`
    /// scalar function (one argument).
    ///
    /// # Examples
    ///
    /// ```
    /// use eventcore_sqlite::{SqliteEventStore, rusqlite};
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let connection = rusqlite::Connection::open_in_memory()?;
    /// connection.pragma_update(None, "synchronous", "NORMAL")?;
    ///
    /// let store = SqliteEventStore::from_connection(connection);
    /// store.migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn from_connection(conn: rusqlite::Connection) -> Self {
        // Use SQLite's resolved main filename, not a possibly relative path or URI.
        let coordination = match conn.path() {
            Some("") => Coordination::Local(SqliteProjectorCoordinator::new()),
            Some(path) => Coordination::File(PathBuf::from(path)),
            None => Coordination::UnknownPath,
        };
        Self {
            conn: Arc::new(Mutex::new(conn)),
            coordination,
        }
    }

    /// Creates missing tables, indexes and immutability triggers.
    ///
    /// Call this on every start, including on databases from 3.1.0 that lack
    /// the triggers. They reject updates, deletions and replacements of stored
    /// events. It creates `eventcore_events` with a unique index on
    /// `(stream_id, stream_version)`, `eventcore_event_rowids` to guard against
    /// replacement through SQLite's implicit row key (backfilled once),
    /// `eventcore_subscription_versions` for projector checkpoints, and
    /// `eventcore_command_state_snapshots`. On a store that was not migrated,
    /// appends, stream reads and snapshot calls fail with
    /// [`EventStoreError::StoreFailure`], and checkpoint calls with
    /// [`SqliteCheckpointError::DatabaseError`].
    ///
    /// # Errors
    ///
    /// Returns [`SqliteEventStoreError::MigrationFailed`] if SQLite rejects a
    /// statement, and [`SqliteEventStoreError::TaskFailed`] if the blocking
    /// task panics or the runtime shuts down.
    pub async fn migrate(&self) -> Result<(), SqliteEventStoreError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            // Even CREATE TRIGGER IF NOT EXISTS can require write access on
            // SQLite. Check the installed triggers first so a migrated database
            // can still be opened read-only. Check before starting a transaction
            // so concurrent first-time migrations don't race to upgrade a read lock.
            let guarded: bool = conn
                .query_row(
                    "SELECT count(*) = 4 FROM main.sqlite_master
                 WHERE type = 'trigger' AND tbl_name = 'eventcore_events' AND name IN (
                     'eventcore_prevent_update', 'eventcore_prevent_delete',
                     'eventcore_prevent_replace', 'eventcore_guard_rowid')",
                    [],
                    |row| row.get(0),
                )
                .map_err(SqliteEventStoreError::MigrationFailed)?;
            let tx = conn
                .unchecked_transaction()
                .map_err(SqliteEventStoreError::MigrationFailed)?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS eventcore_events (
                    event_id TEXT PRIMARY KEY,
                    stream_id TEXT NOT NULL,
                    stream_version INTEGER NOT NULL,
                    event_type TEXT NOT NULL,
                    event_data TEXT NOT NULL,
                    metadata TEXT NOT NULL DEFAULT '{}',
                    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                );
                CREATE UNIQUE INDEX IF NOT EXISTS idx_eventcore_events_stream_version
                    ON eventcore_events (stream_id, stream_version);
                CREATE INDEX IF NOT EXISTS idx_eventcore_events_stream_id
                    ON eventcore_events (stream_id);
                CREATE TABLE IF NOT EXISTS eventcore_event_rowids AS
                    SELECT rowid AS id FROM eventcore_events;
                CREATE UNIQUE INDEX IF NOT EXISTS idx_eventcore_event_rowids
                    ON eventcore_event_rowids (id);
                CREATE TABLE IF NOT EXISTS eventcore_subscription_versions (
                    subscription_name TEXT PRIMARY KEY,
                    last_position TEXT NOT NULL,
                    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                );
                CREATE TABLE IF NOT EXISTS eventcore_command_state_snapshots (
                    snapshot_id TEXT PRIMARY KEY,
                    snapshot_data TEXT NOT NULL,
                    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                );",
            )
            .map_err(SqliteEventStoreError::MigrationFailed)?;
            if !guarded {
                tx.execute_batch(
                    "CREATE TRIGGER IF NOT EXISTS eventcore_prevent_update
                    BEFORE UPDATE ON eventcore_events BEGIN
                    SELECT RAISE(ABORT, 'Events are immutable and cannot be updated');
                END;
                CREATE TRIGGER IF NOT EXISTS eventcore_prevent_delete
                    BEFORE DELETE ON eventcore_events BEGIN
                    SELECT RAISE(ABORT, 'Events are immutable and cannot be deleted');
                END;
                -- REPLACE can delete a conflicting row without firing DELETE
                -- triggers when recursive_triggers is off on another connection.
                CREATE TRIGGER IF NOT EXISTS eventcore_prevent_replace
                    BEFORE INSERT ON eventcore_events
                    WHEN EXISTS (SELECT 1 FROM eventcore_events
                        WHERE event_id = NEW.event_id
                           OR (stream_id = NEW.stream_id AND stream_version = NEW.stream_version))
                BEGIN
                    SELECT RAISE(ABORT, 'Events are immutable and cannot be replaced');
                END;
                -- SQLite assigns an automatic rowid only AFTER the BEFORE
                -- trigger. Record occupied slots once, then check the final
                -- rowid after each insert, rolling back a replacement in full.
                CREATE TRIGGER IF NOT EXISTS eventcore_guard_rowid
                    AFTER INSERT ON eventcore_events BEGIN
                    SELECT RAISE(ABORT, 'Events are immutable and cannot be replaced')
                        WHERE EXISTS (SELECT 1 FROM eventcore_event_rowids WHERE id = NEW.rowid);
                    INSERT INTO eventcore_event_rowids VALUES (NEW.rowid);
                END;",
                )
                .map_err(SqliteEventStoreError::MigrationFailed)?;
            }
            tx.commit().map_err(SqliteEventStoreError::MigrationFailed)
        })
        .await
        .map_err(map_join_error_migration)?
    }

    async fn read_stream_from<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: Option<StreamVersion>,
    ) -> Result<EventStream<E>, EventStoreError> {
        let conn = self.conn.clone();
        let sid = stream_id.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<String, EventStoreError>>(64);

        let read_task = tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let sql = match exclusive_version {
                Some(_) => {
                    "SELECT event_data FROM eventcore_events WHERE stream_id = ?1 AND stream_version > ?2 ORDER BY stream_version ASC"
                }
                None => {
                    "SELECT event_data FROM eventcore_events WHERE stream_id = ?1 ORDER BY stream_version ASC"
                }
            };
            let mut stmt = match conn.prepare(sql) {
                Ok(stmt) => stmt,
                Err(e) => {
                    error!(error = %e, "[sqlite.read_stream] prepare failed");
                    let _ = tx.blocking_send(Err(EventStoreError::store_failure(
                        Operation::ReadStream,
                        e,
                    )));
                    return;
                }
            };

            let rows = match exclusive_version {
                Some(version) => stmt.query(params![sid.as_ref(), version.into_inner()]),
                None => stmt.query(params![sid.as_ref()]),
            };
            let mut rows = match rows {
                Ok(rows) => rows,
                Err(e) => {
                    error!(error = %e, "[sqlite.read_stream] query failed");
                    let _ = tx.blocking_send(Err(EventStoreError::store_failure(
                        Operation::ReadStream,
                        e,
                    )));
                    return;
                }
            };

            loop {
                match rows.next() {
                    Ok(Some(row)) => match row.get::<_, String>(0) {
                        Ok(json) => {
                            if tx.blocking_send(Ok(json)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            error!(error = %e, "[sqlite.read_stream] row extraction failed");
                            let _ = tx.blocking_send(Err(EventStoreError::store_failure(
                                Operation::ReadStream,
                                e,
                            )));
                            break;
                        }
                    },
                    Ok(None) => break,
                    Err(e) => {
                        error!(error = %e, "[sqlite.read_stream] row iteration failed");
                        let _ = tx.blocking_send(Err(EventStoreError::store_failure(
                            Operation::ReadStream,
                            e,
                        )));
                        break;
                    }
                }
            }
        });

        let stream = async_stream::stream! {
            while let Some(item) = rx.recv().await {
                match item {
                    Ok(json) => match serde_json::from_str::<E>(&json) {
                        Ok(event) => yield Ok(event),
                        Err(e) => {
                            yield Err(EventStoreError::DeserializationFailed {
                                stream_id: stream_id.clone(),
                                detail: e.to_string(),
                            });
                            return;
                        }
                    },
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }
            // A closed channel can also mean the blocking reader panicked.
            if let Err(e) = read_task.await {
                yield Err(map_join_error(e, Operation::ReadStream));
            }
        };

        Ok(EventStream::new(stream))
    }
}

/// Stores each event as a row of `eventcore_events`, with its payload as JSON
/// text.
///
/// A stream's version is the number of events in it; the first event of a
/// stream has `stream_version` 1. Every SQLite error is reported as
/// [`EventStoreError::StoreFailure`] with the operation that failed. Use
/// [`std::error::Error::source`] to recover the underlying [`rusqlite::Error`],
/// a [`serde_json::Error`] for snapshot conversion, or a [`tokio::task::JoinError`]
/// if the blocking task failed.
impl EventStore for SqliteEventStore {
    /// Returns the events of one stream, oldest first, deserialized from their
    /// stored JSON as `E`.
    ///
    /// A stream that was never written yields no events. The method itself
    /// returns `Ok` once the read has been started; failures arrive as items of
    /// the stream, after which the stream ends. An event whose JSON does not
    /// deserialize as `E` yields [`EventStoreError::DeserializationFailed`], and
    /// a SQLite error, including a missing table, yields
    /// [`EventStoreError::StoreFailure`] with [`Operation::ReadStream`].
    /// An event stored as a different type
    /// is returned as `E` whenever its JSON fits, regardless of routing name.
    ///
    /// The read holds the store's connection until the returned stream is
    /// exhausted or dropped, with at most 64 events buffered ahead of the
    /// consumer. Every other operation on the store waits meanwhile, so a
    /// stream of more than 64 events that is neither polled nor dropped blocks
    /// every other call on the store
    /// ([#121](https://github.com/jwilger/eventcore/issues/121)). Drain or
    /// drop the stream before calling the store again from the same task.
    #[instrument(name = "sqlite.read_stream", skip(self))]
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        info!(
            stream = %stream_id,
            "[sqlite.read_stream] reading events from sqlite"
        );

        self.read_stream_from(stream_id, None).await
    }

    /// Returns the events of one stream whose version is greater than
    /// `exclusive_version`, oldest first.
    ///
    /// The database seeks to that version; earlier events are not read.
    /// Everything else is as for [`read_stream`](EventStore::read_stream).
    #[instrument(name = "sqlite.read_stream_after", skip(self))]
    async fn read_stream_after<E: Event>(
        &self,
        stream_id: StreamId,
        exclusive_version: StreamVersion,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.read_stream_from(stream_id, Some(exclusive_version))
            .await
    }

    /// Appends every event in `writes` in one SQLite transaction, or none of
    /// them.
    ///
    /// Inside the transaction the store compares each registered stream's
    /// current version with the expected one, then inserts the events with
    /// consecutive versions and a UUIDv7 each as their global position.
    ///
    /// With no events, the same transaction checks all registered versions
    /// against one database snapshot without inserting rows.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::VersionConflict`] names the first stream whose
    /// version differs from the expected one; nothing has been written, and
    /// `eventcore::execute` retries the command.
    ///
    /// [`EventStoreError::StoreFailure`] reports every other failure, among
    /// them an unmigrated database and a full disk. It also reports an append
    /// that lost a race with a second connection to the same file, which
    /// surfaces as a unique-index violation or SQLite's busy error and is not
    /// retried by `execute` ([#88](https://github.com/jwilger/eventcore/issues/88)).
    #[instrument(name = "sqlite.append_events", skip(self, writes))]
    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let expected_versions = writes.expected_versions().clone();
        let entries = writes.into_entries();

        info!(
            stream_count = expected_versions.len(),
            event_count = entries.len(),
            "[sqlite.append_events] appending events to sqlite"
        );

        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let tx = conn.unchecked_transaction().map_err(|e| {
                error!(error = %e, "[sqlite.append_events] begin transaction failed");
                EventStoreError::store_failure(Operation::BeginTransaction, e)
            })?;

            for (stream_id, expected_version) in &expected_versions {
                let current: usize = tx
                    .query_row(
                        "SELECT COALESCE(MAX(stream_version), 0) FROM eventcore_events WHERE stream_id = ?1",
                        params![stream_id.as_ref()],
                        |row| row.get(0),
                    )
                    .map_err(|e| {
                        error!(error = %e, "[sqlite.append_events] version check failed");
                        EventStoreError::store_failure(Operation::AppendEvents, e)
                    })?;

                if current != expected_version.into_inner() {
                    warn!(
                        stream = %stream_id,
                        expected = expected_version.into_inner(),
                        actual = current,
                        "[sqlite.version_conflict] optimistic concurrency check failed"
                    );
                    return Err(EventStoreError::VersionConflict {
                        stream_id: stream_id.clone(),
                        expected: *expected_version,
                        actual: StreamVersion::new(current),
                    });
                }
            }

            // Initialize per-stream version counters from expected versions;
            // each will be incremented before assignment.
            let mut current_versions: HashMap<&StreamId, usize> = expected_versions
                .iter()
                .map(|(sid, v)| (sid, v.into_inner()))
                .collect();

            // Assign per-stream versions and serialize each event once, building
            // the flat list of bound values for a multi-row INSERT. All events in
            // this call share one transaction, so they can be written in a single
            // (chunked) statement rather than one round-trip per event.
            let mut bound_values: Vec<rusqlite::types::Value> =
                Vec::with_capacity(entries.len() * COLUMNS_PER_ROW);
            for entry in &entries {
                let StreamWriteEntry {
                    stream_id,
                    event_type,
                    event_data,
                    ..
                } = entry;

                let event_id = Uuid::now_v7().to_string();
                let version_counter = current_versions.get_mut(stream_id).ok_or_else(|| {
                    EventStoreError::UndeclaredStream {
                        stream_id: stream_id.clone(),
                    }
                })?;
                *version_counter += 1;
                let version = *version_counter;

                // event_data is already serialized JSON (serialized once at
                // append time); bind its raw string directly instead of
                // re-serializing a serde_json::Value.
                let event_json = event_data.get().to_owned();

                bound_values.push(rusqlite::types::Value::Text(event_id));
                bound_values.push(rusqlite::types::Value::Text(stream_id.as_ref().to_string()));
                bound_values.push(rusqlite::types::Value::Integer(version as i64));
                bound_values.push(rusqlite::types::Value::Text(event_type.to_string()));
                bound_values.push(rusqlite::types::Value::Text(event_json));
            }

            // Chunk so the bound-parameter count stays well under SQLite's
            // SQLITE_MAX_VARIABLE_NUMBER limit regardless of build configuration.
            const COLUMNS_PER_ROW: usize = 5;
            const MAX_ROWS_PER_INSERT: usize = 100;
            const ROW_PLACEHOLDER: &str = "(?,?,?,?,?,'{}')";
            for chunk in bound_values.chunks(MAX_ROWS_PER_INSERT * COLUMNS_PER_ROW) {
                let row_count = chunk.len() / COLUMNS_PER_ROW;
                let values_clause = vec![ROW_PLACEHOLDER; row_count].join(",");
                let sql = format!(
                    "INSERT INTO eventcore_events (event_id, stream_id, stream_version, event_type, event_data, metadata) VALUES {values_clause}"
                );
                let _ = tx
                    .execute(&sql, params_from_iter(chunk.iter()))
                    .map_err(|e| {
                        error!(error = %e, "[sqlite.append_events] insert failed");
                        EventStoreError::store_failure(Operation::AppendEvents, e)
                    })?;
            }

            tx.commit().map_err(|e| {
                error!(error = %e, "[sqlite.append_events] commit failed");
                EventStoreError::store_failure(Operation::CommitTransaction, e)
            })?;

            Ok(EventStreamSlice)
        })
        .await
        .map_err(|e| map_join_error(e, Operation::AppendEvents))?
    }

    /// Returns the snapshot stored under `snapshot_id`, or `None` if there is
    /// none.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] with
    /// [`Operation::LoadCommandStateSnapshot`] if the query fails or the stored
    /// JSON is not a snapshot. `execute` does not fall back to a full
    /// replay in that case ([#71](https://github.com/jwilger/eventcore/issues/71)).
    #[instrument(name = "sqlite.snapshot.load", skip(self))]
    async fn load_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
    ) -> Result<Option<CommandStateSnapshot>, EventStoreError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let snapshot_data: Option<String> = conn
                .query_row(
                    "SELECT snapshot_data FROM eventcore_command_state_snapshots WHERE snapshot_id = ?1",
                    params![snapshot_id.as_ref()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| {
                    error!(error = %e, "[sqlite.snapshot.load] query failed");
                    EventStoreError::store_failure(Operation::LoadCommandStateSnapshot, e)
                })?;

            snapshot_data
                .map(|data| {
                    serde_json::from_str(&data).map_err(|e| {
                        error!(error = %e, "[sqlite.snapshot.load] snapshot deserialization failed");
                        EventStoreError::store_failure(Operation::LoadCommandStateSnapshot, e)
                    })
                })
                .transpose()
        })
        .await
        .map_err(|e| map_join_error(e, Operation::LoadCommandStateSnapshot))?
    }

    /// Stores a snapshot under `snapshot_id` unless a newer one is already
    /// there.
    ///
    /// In one transaction the store reads the existing row and replaces it only
    /// when the new snapshot [covers](CommandStateSnapshot::covers) it, that
    /// is, records every stream of the old one at the same or a later version.
    /// Otherwise the call returns `Ok` and leaves the row alone.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] with
    /// [`Operation::SaveCommandStateSnapshot`] if the snapshot cannot be
    /// serialized, the existing row is not a readable snapshot, or SQLite
    /// rejects a statement, including the transaction's begin or commit.
    #[instrument(name = "sqlite.snapshot.save", skip(self, snapshot))]
    async fn save_command_state_snapshot(
        &self,
        snapshot_id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> Result<(), EventStoreError> {
        let serialized_snapshot = serde_json::to_string(&snapshot).map_err(|e| {
            error!(error = %e, "[sqlite.snapshot.save] snapshot serialization failed");
            EventStoreError::store_failure(Operation::SaveCommandStateSnapshot, e)
        })?;
        let conn = self.conn.clone();

        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let tx = conn.unchecked_transaction().map_err(|e| {
                error!(error = %e, "[sqlite.snapshot.save] begin transaction failed");
                EventStoreError::store_failure(Operation::SaveCommandStateSnapshot, e)
            })?;
            let current_data: Option<String> = tx
                .query_row(
                    "SELECT snapshot_data FROM eventcore_command_state_snapshots WHERE snapshot_id = ?1",
                    params![snapshot_id.as_ref()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| {
                    error!(error = %e, "[sqlite.snapshot.save] existing snapshot query failed");
                    EventStoreError::store_failure(Operation::SaveCommandStateSnapshot, e)
                })?;

            let should_save = match current_data {
                Some(data) => {
                    let current: CommandStateSnapshot = serde_json::from_str(&data).map_err(|e| {
                        error!(error = %e, "[sqlite.snapshot.save] existing snapshot deserialization failed");
                        EventStoreError::store_failure(Operation::SaveCommandStateSnapshot, e)
                    })?;
                    snapshot.covers(&current)
                }
                None => true,
            };

            if should_save {
                let _ = tx
                    .execute(
                        "INSERT INTO eventcore_command_state_snapshots (snapshot_id, snapshot_data, updated_at)
                         VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                         ON CONFLICT (snapshot_id) DO UPDATE SET
                             snapshot_data = excluded.snapshot_data,
                             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                        params![snapshot_id.as_ref(), serialized_snapshot],
                    )
                    .map_err(|e| {
                        error!(error = %e, "[sqlite.snapshot.save] upsert failed");
                        EventStoreError::store_failure(Operation::SaveCommandStateSnapshot, e)
                    })?;
            }

            tx.commit().map_err(|e| {
                error!(error = %e, "[sqlite.snapshot.save] commit failed");
                EventStoreError::store_failure(Operation::SaveCommandStateSnapshot, e)
            })
        })
        .await
        .map_err(|e| map_join_error(e, Operation::SaveCommandStateSnapshot))?
    }
}

/// Reads events across all streams in the order of their event identifiers.
///
/// Each event's identifier is a UUIDv7 generated when it was appended, and the
/// same value is its [`StreamPosition`]. With the single connection this store
/// requires, that order is the order of appends.
///
/// Both read methods report [`EventStoreError::StoreFailure`] with
/// [`Operation::ReadEvents`] for global read failures. The source distinguishes
/// a SQLite error from, for example, a [`uuid::Error`] parsing a position.
impl EventReader for SqliteEventStore {
    type Error = EventStoreError;

    /// Returns up to one page of events matching `filter`, in position order,
    /// each with its position.
    ///
    /// The page starts after [`EventPage::after_position`], or at the first
    /// event when that is `None`. Events are selected in SQL by event type
    /// name (an explicit filter or the current and previous names of `E`)
    /// and by stream, and the page limit counts selected rows.
    ///
    /// A stream prefix is literal and case-sensitive, including `_` and `%`.
    /// A stream pattern uses the same `glob` matcher as
    /// [`StreamPattern::matches`](eventcore_types::StreamPattern::matches),
    /// not SQLite's `GLOB` dialect. A connection-local scalar function runs
    /// the compiled pattern before `LIMIT`.
    ///
    /// # Errors
    ///
    /// Returns [`EventStoreError::StoreFailure`] if SQLite rejects the query
    /// or a selected event ID is not a lowercase, hyphenated UUID,
    /// and [`EventStoreError::DeserializationFailed`]
    /// if a selected payload does not decode as `E`.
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

    #[instrument(name = "sqlite.read_events", skip(self))]
    async fn read_event_results<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<EventRead<E>>, Self::Error> {
        let conn = self.conn.clone();
        let after_event_id: Option<String> =
            page.after_position().map(|p| p.into_inner().to_string());
        let limit = page.limit().into_inner() as i64;
        let prefix = filter.stream_prefix().map(|p| p.as_ref().to_string());
        let rows = tokio::task::spawn_blocking(move || {
            let names = filter.event_type_names::<E>();
            let conn = conn.blocking_lock();

            // Build the WHERE clause dynamically so prefix XOR pattern, the
            // optional cursor, and the event_type predicate compose without a
            // combinatorial explosion of hand-written query strings. Bound
            // values are appended in the same order the placeholders are
            // emitted. The text comparison must use the same canonical UUID
            // representation for event IDs and checkpoints.
            let mut conditions: Vec<String> = Vec::new();
            let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

            if let Some(after_id) = &after_event_id {
                conditions.push(format!("event_id > ?{}", param_values.len() + 1));
                param_values.push(Box::new(after_id.clone()));
            }

            if let Some(pfx) = &prefix {
                conditions.push(format!("instr(stream_id, ?{}) = 1", param_values.len() + 1));
                param_values.push(Box::new(pfx.clone()));
            } else if let Some(pattern) = filter.stream_pattern() {
                // Own the connection through statement completion: no concurrent
                // read can replace this predicate while it is in use.
                use rusqlite::functions::FunctionFlags;
                let compiled = glob::Pattern::new(pattern.as_ref()).map_err(|error| {
                    error!(%error, "[sqlite.read_events] invalid stream pattern");
                    EventStoreError::store_failure(Operation::ReadEvents, error)
                })?;
                conn.create_scalar_function(
                    c"eventcore_stream_matches",
                    1,
                    FunctionFlags::SQLITE_UTF8.union(FunctionFlags::SQLITE_DIRECTONLY),
                    move |ctx| {
                        let id = ctx.get_raw(0).as_str()
                            .map_err(|e| rusqlite::Error::UserFunctionError(e.into()))?;
                        Ok(compiled.matches(id))
                    },
                ).map_err(|error| {
                    error!(%error, "[sqlite.read_events] cannot register stream matcher");
                    EventStoreError::store_failure(Operation::ReadEvents, error)
                })?;
                conditions.push("eventcore_stream_matches(stream_id)".into());
            }

            let mut placeholders = Vec::with_capacity(names.len());
            for name in names {
                placeholders.push(format!("?{}", param_values.len() + 1));
                param_values.push(Box::new(name.to_owned()));
            }
            conditions.push(format!("event_type IN ({})", placeholders.join(", ")));

            let limit_placeholder = format!("?{}", param_values.len() + 1);
            param_values.push(Box::new(limit));

            let sql = format!(
                "SELECT event_id, event_data, stream_id, event_type FROM eventcore_events WHERE {} ORDER BY event_id LIMIT {}",
                conditions.join(" AND "),
                limit_placeholder,
            );

            let params_refs: Vec<&dyn rusqlite::types::ToSql> =
                param_values.iter().map(|p| p.as_ref()).collect();

            let mut stmt = conn.prepare(&sql).map_err(|e| {
                error!(error = %e, "[sqlite.read_events] prepare failed");
                EventStoreError::store_failure(Operation::ReadEvents, e)
            })?;

            let rows: Vec<(String, String, String, String)> = stmt
                .query_map(params_refs.as_slice(), |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .map_err(|e| {
                    error!(error = %e, "[sqlite.read_events] query failed");
                    EventStoreError::store_failure(Operation::ReadEvents, e)
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| {
                    error!(error = %e, "[sqlite.read_events] row extraction failed");
                    EventStoreError::store_failure(Operation::ReadEvents, e)
                })?;

            Ok::<_, EventStoreError>(rows)
        })
        .await
        .map_err(|e| map_join_error(e, Operation::ReadEvents))??;

        rows.into_iter()
            .map(|(event_id, payload, stream_id, event_type)| {
                let uuid = Uuid::parse_str(&event_id)
                    .map_err(|e| EventStoreError::store_failure(Operation::ReadEvents, e))?;
                // A hyphenless ID sorts after its own hyphenated cursor. Never
                // hand a caller a position that would select this row again.
                let mut buffer = Uuid::encode_buffer();
                let canonical: &str = uuid.hyphenated().encode_lower(&mut buffer);
                if event_id != canonical {
                    error!(%uuid, "[sqlite.read_events] noncanonical event ID");
                    return Err(EventStoreError::store_failure(
                        Operation::ReadEvents,
                        "noncanonical event ID: expected a lowercase, hyphenated UUID",
                    ));
                }
                EventDecodeError::at_position(
                    StreamPosition::new(uuid),
                    &stream_id,
                    &event_type,
                    serde_json::from_str(&payload),
                )
            })
            .collect()
    }
}

/// Keeps one checkpoint per projector name in the
/// `eventcore_subscription_versions` table, in the same file as the events.
///
/// A backup of the database therefore covers events and checkpoints together.
impl CheckpointStore for SqliteEventStore {
    type Error = SqliteCheckpointError;

    /// Returns the position last saved for `name`, or `None` if the projector
    /// has no checkpoint.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteCheckpointError::DatabaseError`] if the query fails,
    /// [`SqliteCheckpointError::CorruptedCheckpoint`] if the stored text is not
    /// a UUID, and [`SqliteCheckpointError::TaskFailed`] if the blocking task
    /// does not complete.
    #[instrument(name = "sqlite.checkpoint.load", skip(self))]
    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        let conn = self.conn.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            checkpoint_load(&conn, &name)
        })
        .await
        .map_err(map_join_error_checkpoint)?
    }

    /// Stores `position` as the checkpoint for `name`, replacing any earlier
    /// value and recording the time of the update.
    ///
    /// The store does not compare positions, so saving an earlier position
    /// moves the checkpoint backwards.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteCheckpointError::DatabaseError`] if the statement fails
    /// and [`SqliteCheckpointError::TaskFailed`] if the blocking task does not
    /// complete.
    #[instrument(name = "sqlite.checkpoint.save", skip(self))]
    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        let conn = self.conn.clone();
        let name = name.to_string();
        let position_str = position.into_inner().to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            checkpoint_save(&conn, &name, &position_str)
        })
        .await
        .map_err(map_join_error_checkpoint)?
    }
}

/// Grants leadership per projector name across processes opening the same
/// canonical local database path. For temporary or in-memory databases, only
/// callers sharing this store value participate. This includes connections to
/// named shared-memory databases: share one store for those. A file path
/// SQLite cannot report as UTF-8 (including non-UTF-8 Unix paths) fails
/// acquisition with [`SqliteCoordinationError::Io`].
impl ProjectorCoordinator for SqliteEventStore {
    type Error = SqliteCoordinationError;
    type Guard = SqliteCoordinationGuard;

    fn is_contention(error: &Self::Error) -> bool {
        SqliteProjectorCoordinator::is_contention(error)
    }

    /// Tries once without waiting for another leader. File stores use Tokio's
    /// blocking pool to open and lock a sidecar, not a SQLite transaction.
    ///
    /// # Errors
    ///
    /// [`SqliteCoordinationError::LeadershipNotAcquired`] on contention,
    /// [`SqliteCoordinationError::Io`] if the file lock cannot be requested,
    /// or [`SqliteCoordinationError::LockPoisoned`] for a poisoned local set.
    #[instrument(name = "sqlite.coordinator.try_acquire", skip(self))]
    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        match &self.coordination {
            Coordination::Local(local) => local.try_acquire(subscription_name).await,
            Coordination::File(database) => {
                let path = database.clone();
                let name = subscription_name.to_owned();
                tokio::task::spawn_blocking(move || acquire_file_lock(path, name))
                    .await
                    .map_err(io::Error::other)?
            }
            Coordination::UnknownPath => {
                Err(io::Error::other("SQLite did not provide a usable main database path").into())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SqliteCoordinationGuard
// ---------------------------------------------------------------------------

/// Proof of leadership for one projector name, returned by the SQLite
/// [`ProjectorCoordinator::try_acquire`] implementations.
///
/// Dropping the guard releases leadership synchronously, with no need for an
/// async runtime. The guard unlocks explicitly and leaves the empty file in
/// place. An unlock failure is logged; OS cleanup on close or process death
/// can take time. A poisoned local set prevents release and is logged.
#[derive(Debug)]
pub struct SqliteCoordinationGuard {
    _lock: Leadership,
}

#[derive(Debug)]
enum Leadership {
    File(File),
    Local {
        subscription_name: String,
        locks: Arc<std::sync::RwLock<HashSet<String>>>,
    },
}

impl Drop for Leadership {
    fn drop(&mut self) {
        match self {
            Self::File(file) => {
                // Closing the handle alone can defer unlock on Windows.
                if let Err(error) = fs4::FileExt::unlock(file) {
                    error!(%error, "[sqlite.coordination_guard] failed to unlock projector file");
                }
            }
            Self::Local {
                subscription_name,
                locks,
            } => {
                if let Ok(mut guard) = locks.write() {
                    let _ = guard.remove(subscription_name);
                } else {
                    error!(
                        subscription = %subscription_name,
                        "[sqlite.coordination_guard] lock poisoned, cannot release leadership"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SqliteCheckpointStore (standalone)
// ---------------------------------------------------------------------------

/// Checkpoint storage in a SQLite database of its own, separate from the event
/// store.
///
/// [`SqliteEventStore`] already implements [`CheckpointStore`] and keeps
/// checkpoints next to the events; use this type to keep them in a different
/// file, or to give a projector that reads another backend a durable
/// checkpoint. It owns one connection behind a mutex, is not `Clone`, and
/// needs [`migrate`](Self::migrate) before its first use.
///
/// # Examples
///
/// ```
/// use eventcore_sqlite::SqliteCheckpointStore;
/// use eventcore_types::{CheckpointStore, StreamPosition};
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let checkpoints = SqliteCheckpointStore::in_memory()?;
/// checkpoints.migrate().await?;
/// assert_eq!(checkpoints.load("overdue-loans").await?, None);
///
/// let position = StreamPosition::new(uuid::Uuid::now_v7());
/// checkpoints.save("overdue-loans", position).await?;
/// assert_eq!(checkpoints.load("overdue-loans").await?, Some(position));
/// # Ok(())
/// # }
/// ```
pub struct SqliteCheckpointStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl std::fmt::Debug for SqliteCheckpointStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteCheckpointStore")
            .finish_non_exhaustive()
    }
}

impl SqliteCheckpointStore {
    /// Opens the database file at `config.path`, creating it if it does not
    /// exist.
    ///
    /// The connection is prepared exactly as in [`SqliteEventStore::new`]: the
    /// key, if any, and then write-ahead logging. Call
    /// [`migrate`](Self::migrate) next.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteEventStoreError::ConnectionFailed`] if the file cannot
    /// be opened or created, if a key is supplied without SQLCipher or does
    /// not fit the file, or if the journal mode cannot be changed.
    pub fn new(config: SqliteConfig) -> Result<Self, SqliteEventStoreError> {
        let conn = open_connection(&config.path, config.encryption_key.as_deref())?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Opens a private in-memory database that is discarded when the store is
    /// dropped.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteEventStoreError::ConnectionFailed`] if SQLite cannot
    /// create the database.
    pub fn in_memory() -> Result<Self, SqliteEventStoreError> {
        let conn = open_in_memory_connection()?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Wraps a connection that you opened and configured.
    ///
    /// The store applies no pragma to it, as with
    /// [`SqliteEventStore::from_connection`], and does not create the table.
    pub fn from_connection(conn: rusqlite::Connection) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
        }
    }

    /// Creates the `eventcore_subscription_versions` table if it does not
    /// exist, and nothing else.
    ///
    /// The statement is idempotent, so call this on every start. The table has
    /// the same definition as the one [`SqliteEventStore::migrate`] creates.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteEventStoreError::MigrationFailed`] if SQLite rejects the
    /// statement, and [`SqliteEventStoreError::TaskFailed`] if the blocking
    /// task panics or the runtime shuts down.
    pub async fn migrate(&self) -> Result<(), SqliteEventStoreError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS eventcore_subscription_versions (
                    subscription_name TEXT PRIMARY KEY,
                    last_position TEXT NOT NULL,
                    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                );",
            )
            .map_err(SqliteEventStoreError::MigrationFailed)?;
            Ok(())
        })
        .await
        .map_err(map_join_error_migration)?
    }
}

/// Keeps one checkpoint per projector name in the
/// `eventcore_subscription_versions` table of this store's database.
impl CheckpointStore for SqliteCheckpointStore {
    type Error = SqliteCheckpointError;

    /// Returns the position last saved for `name`, or `None` if the projector
    /// has no checkpoint.
    ///
    /// # Errors
    ///
    /// As for [`SqliteEventStore`]'s implementation:
    /// [`SqliteCheckpointError::DatabaseError`],
    /// [`SqliteCheckpointError::CorruptedCheckpoint`] or
    /// [`SqliteCheckpointError::TaskFailed`].
    #[instrument(name = "sqlite.checkpoint.load", skip(self))]
    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        let conn = self.conn.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            checkpoint_load(&conn, &name)
        })
        .await
        .map_err(map_join_error_checkpoint)?
    }

    /// Stores `position` as the checkpoint for `name`, replacing any earlier
    /// value without comparing the two.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteCheckpointError::DatabaseError`] if the statement fails
    /// and [`SqliteCheckpointError::TaskFailed`] if the blocking task does not
    /// complete.
    #[instrument(name = "sqlite.checkpoint.save", skip(self))]
    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        let conn = self.conn.clone();
        let name = name.to_string();
        let position_str = position.into_inner().to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            checkpoint_save(&conn, &name, &position_str)
        })
        .await
        .map_err(map_join_error_checkpoint)?
    }
}

// ---------------------------------------------------------------------------
// SqliteProjectorCoordinator (standalone)
// ---------------------------------------------------------------------------

/// Projector leadership held in process memory, separate from any store.
///
/// [`SqliteEventStore`] already implements [`ProjectorCoordinator`]; use this
/// type alongside a [`SqliteCheckpointStore`] or with code that takes a
/// coordinator of its own. Despite the name it never touches a database.
/// Clones share one leadership set and so exclude each other. Separately
/// created values, and other processes, do not see each other, so this type
/// cannot coordinate with the file locks taken by [`SqliteEventStore`].
///
/// # Examples
///
/// ```
/// use eventcore_sqlite::{SqliteCoordinationError, SqliteProjectorCoordinator};
/// use eventcore_types::ProjectorCoordinator;
///
/// # #[tokio::main]
/// # async fn main() {
/// let coordinator = SqliteProjectorCoordinator::new();
///
/// let leader = coordinator.try_acquire("overdue-loans").await.expect("first caller leads");
/// assert!(matches!(
///     coordinator.clone().try_acquire("overdue-loans").await,
///     Err(SqliteCoordinationError::LeadershipNotAcquired { .. })
/// ));
///
/// drop(leader);
/// assert!(coordinator.try_acquire("overdue-loans").await.is_ok());
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct SqliteProjectorCoordinator {
    locks: Arc<std::sync::RwLock<HashSet<String>>>,
}

impl SqliteProjectorCoordinator {
    /// Creates a coordinator under which no projector has a leader.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Grants leadership for a projector name to one caller among this coordinator
/// and its clones.
impl ProjectorCoordinator for SqliteProjectorCoordinator {
    type Error = SqliteCoordinationError;
    type Guard = SqliteCoordinationGuard;

    fn is_contention(error: &Self::Error) -> bool {
        matches!(error, SqliteCoordinationError::LeadershipNotAcquired { .. })
    }

    /// Takes leadership for `subscription_name` if nobody holds it, without
    /// waiting.
    ///
    /// Leadership lasts until the returned guard is dropped.
    ///
    /// # Errors
    ///
    /// [`SqliteCoordinationError::LeadershipNotAcquired`] if a guard for the
    /// same name is alive, and [`SqliteCoordinationError::LockPoisoned`] if a
    /// thread panicked while holding the leadership set's lock.
    #[instrument(name = "sqlite.coordinator.try_acquire", skip(self))]
    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        try_acquire_lock(&self.locks, subscription_name)?;
        Ok(SqliteCoordinationGuard {
            _lock: Leadership::Local {
                subscription_name: subscription_name.to_string(),
                locks: Arc::clone(&self.locks),
            },
        })
    }
}
