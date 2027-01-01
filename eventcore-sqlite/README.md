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
[Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md)
compares it with the other stores.

## Depending on it

Most applications do not name this crate. They enable the `sqlite` feature of
`eventcore`, which re-exports the whole crate as `eventcore::sqlite`:

```toml
[dependencies]
eventcore = { version = "3.1", features = ["sqlite"] }
```

Add `eventcore-sqlite` as a direct dependency in two cases: to turn on
encryption, which `eventcore` has no feature for, and to link a SQLite
library other than the bundled one.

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
projector leadership within the process.

## Cargo features

| Feature      | Default | Effect                                                                                                                                        |
| ------------ | ------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| `bundled`    | on      | Compiles SQLite from source and links it statically, so the target machine needs no SQLite library and the build machine needs a C compiler   |
| `encryption` | off     | Compiles SQLCipher with a vendored OpenSSL, so that `SqliteConfig::encryption_key` takes effect. The build machine also needs `make` and Perl |

To encrypt the database, enable `encryption` on a direct dependency. Cargo
unifies it with the copy `eventcore` re-exports:

```toml
[dependencies]
eventcore = { version = "3.1", features = ["sqlite"] }
eventcore-sqlite = { version = "3.1", features = ["encryption"] }
```

**Without the `encryption` feature an encryption key is ignored without an
error**, a known defect
([#78](https://github.com/jwilger/eventcore/issues/78)). The crate then links
plain SQLite, which does not know `PRAGMA key`, and writes the database
unencrypted. Check at startup that the binary links SQLCipher, and refuse to
run with a key when it does not. `PRAGMA cipher_version` returns a row only
under SQLCipher:

```rust
use eventcore::sqlite::rusqlite::{self, OptionalExtension};

fn sqlcipher_version() -> rusqlite::Result<Option<String>> {
    let probe = rusqlite::Connection::open_in_memory()?;
    probe
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .optional()
}
```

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

- Open each database file once and share the store. Two processes, or two
  `SqliteEventStore` values in one process, that open the same file each run
  every projector
  ([#68](https://github.com/jwilger/eventcore/issues/68)), and an append that
  loses a race between them fails with `StoreFailure`, which `execute` does
  not retry ([#88](https://github.com/jwilger/eventcore/issues/88)).
- The schema has no triggers that refuse `UPDATE` or `DELETE` on stored events
  ([#89](https://github.com/jwilger/eventcore/issues/89)). File permissions,
  and encryption where it applies, are the only protection against edits.

[Run on SQLite](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/sqlite.md)
covers write-ahead logging and the files on disk, key handling, the
concurrency model and projections.

## License

MIT. See the
[LICENSE](https://github.com/jwilger/eventcore/blob/main/LICENSE) file.
