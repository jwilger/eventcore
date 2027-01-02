# eventcore-sqlite

`eventcore-sqlite` is the SQLite backend for
[EventCore](https://github.com/jwilger/eventcore), a Rust event-sourcing
library. It keeps events, projector checkpoints and command-state snapshots
in one database file, through one connection, and can encrypt the file at
rest with SQLCipher.

Choose this backend for a desktop or command-line application, an embedded
device, or a service that runs as a single process. There is no server to
operate. Every operation takes the same connection in turn, so commands on
unrelated streams still commit one at a time.
[Choose a backend](https://jwilger.github.io/eventcore/how-to/choose-a-backend.html)
compares it with the other stores.

## Depending on it

Most applications do not name this crate. They enable the `sqlite` feature of
`eventcore`, which re-exports the whole crate as `eventcore::sqlite`:

```toml
[dependencies]
eventcore = { version = "3.1", features = ["sqlite"] }
```

For SQLCipher on 3.1.0, depend directly on `eventcore-sqlite` with its
`encryption` feature. On `main`, you can instead enable `sqlite-encryption`
on `eventcore`. To link a system SQLite library rather than the bundled one,
depend on `eventcore-sqlite` directly.

## Usage

Open a database file, create EventCore's tables, and pass the store to
`execute`:

```rust
use eventcore::sqlite::{SqliteConfig, SqliteEventStore};
use eventcore::{RetryPolicy, execute};

let store = SqliteEventStore::new(SqliteConfig {
    path: "library.db".into(),
    encryption_key: None,
})?;
store.migrate().await?;

execute(&store, command, RetryPolicy::new()).await?;
```

`new` creates the file if it does not exist and switches it to write-ahead
logging. `SqliteEventStore::in_memory()` opens a database that lives only as
long as the store, which suits tests. The same store value serves
`eventcore::run_projection`: it reads events, keeps checkpoints, and grants
projector leadership per database file or private in-memory store.

## Cargo features

| Feature      | Default | Effect                                                                                                                                        |
| ------------ | ------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| `bundled`    | on      | Compiles SQLite from source and links it statically, so the target machine needs no SQLite library and the build machine needs a C compiler   |
| `encryption` | off     | Compiles SQLCipher with a vendored OpenSSL, so that `SqliteConfig::encryption_key` takes effect. The build machine also needs `make` and Perl |

To encrypt a new database, enable SQLCipher as described above and supply a
key in `SqliteConfig`. Without a key the database remains plain even in a
SQLCipher build.

Unlike 3.1.0, when given a key, `SqliteEventStore::new` and `SqliteCheckpointStore::new` check
`PRAGMA cipher_version` and fail with `SqliteEventStoreError::ConnectionFailed`
if SQLCipher is absent. Opening an existing plain database with a key does
not encrypt it in place.

To link a system SQLite, depend on `eventcore-sqlite` without its default
features, and do not enable the `sqlite` feature of `eventcore`, which would
turn `bundled` back on:

```toml
[dependencies]
eventcore-sqlite = { version = "3.1", default-features = false }
```

The bundled SQLite and SQLCipher both contain the fix for
[RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html).
A system library must be SQLite 3.54.0 or newer, or carry the equivalent
vendor patch; updating `Cargo.lock` cannot patch a system library.

## Bring your own connection

`SqliteEventStore::from_connection` takes a `rusqlite::Connection` that you
opened and configured. The store uses it as it is and sets no pragmas, so the
journal mode, the busy timeout and, with SQLCipher, `PRAGMA key` are yours to
issue first.

```rust
use eventcore::sqlite::{SqliteEventStore, rusqlite};

let connection = rusqlite::Connection::open("library.db")?;
connection.pragma_update(None, "journal_mode", "WAL")?;
connection.busy_timeout(std::time::Duration::from_secs(2))?;

let store = SqliteEventStore::from_connection(connection);
store.migrate().await?;
```

The crate re-exports `rusqlite` (0.44 in this release) so that the connection
you build has the type the store expects. Use the re-export and do not add
`rusqlite` to your own `Cargo.toml`. Cargo allows only one crate in a build to
link `sqlite3`, so another SQLite driver in the same dependency graph, SQLx's
included, must agree on the `libsqlite3-sys` version.

## What to know before you deploy

- SQLite serializes writers, including separate connections to the same file.
  Unlike 3.1.0, appends with events use `BEGIN IMMEDIATE` before checking
  versions. A stale writer gets `VersionConflict`, which `execute` retries.
  A lock timeout is still `StoreFailure`. Timing out or dropping a call does
  not cancel a write already submitted to the blocking pool.
- Full and suffix reads capture the head in the first query. They fetch at
  most 64 rows at a time and release the connection before yielding, so you
  can pause a long read and use the store again. In 3.1.0 a paused reader
  could block every other operation.
- File-backed stores take an OS advisory lock per projector name across
  processes using the same canonical database path on one machine. Keep
  `<database>.eventcore-locks/` writable and its empty lock files in place.
  The guard unlocks on drop; OS cleanup after process death may take time.
  Use one UTF-8 path, not hard links or alternate mounts. Upgrade all runners before relying on
  exclusion: 3.1.0 used only a local set. Exhaustive matches on
  `SqliteCoordinationError` must now handle `Io` for lock setup failures.
  The standalone `SqliteProjectorCoordinator` still coordinates only its clones.
- Run `migrate()` on existing databases, including those created by 3.1.0,
  to install triggers that reject updates, deletes and replacements of stored
  events, even on other connections. They prevent accidental changes. Anyone
  who can rewrite the file can remove them, so restrict file access too.

[Run on SQLite](https://jwilger.github.io/eventcore/how-to/sqlite.html)
covers write-ahead logging and the files on disk, key handling, the
concurrency model and projections.

## License

MIT. See the
[LICENSE](https://github.com/jwilger/eventcore/blob/main/LICENSE) file.
