# Run on SQLite

With this guide an application keeps its events in one SQLite database file,
opened with EventCore's settings or your own connection and optionally
encrypted with SQLCipher, and you can judge whether the backend's concurrency
model fits. You need commands that already run on another store, for example
the ones from the [tutorial](../tutorial/08-durable-store.md), and a Tokio
runtime.

## Enable the backend

The backend is the `eventcore-sqlite` crate. The `sqlite` feature of
`eventcore` re-exports it as `eventcore::sqlite`.

```toml
[dependencies]
eventcore = { version = "3.1", features = ["sqlite"] }
```

The crate compiles SQLite from source and links it statically, so the target
machine needs no SQLite library and the build machine needs a C compiler.

## Open a database file

[`SqliteEventStore::new`][store] takes a [`SqliteConfig`][config] with two
fields: the `path` of the database file and an optional `encryption_key`. It
creates the file if it does not exist and switches it to write-ahead logging.
`migrate` then creates EventCore's tables.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/sqlite.rs:open_file}}
```

`migrate` runs only `CREATE TABLE IF NOT EXISTS` and `CREATE INDEX IF NOT
EXISTS` statements, so call it on every start. It creates `eventcore_events`
with a unique index on `(stream_id, stream_version)`,
`eventcore_subscription_versions` for projector checkpoints and
`eventcore_command_state_snapshots`. A store you have not migrated fails its
first command with a `StoreFailure`.

`SqliteEventStore` is not `Clone`. `execute` and `run_projection` take the
store by reference, so wrap it in an `Arc` to share it between tasks.

### Write-ahead logging and the files on disk

In WAL mode SQLite keeps two companions next to `library.db`: `library.db-wal`
and `library.db-shm`. Committed events may live only in the `-wal` file until
SQLite checkpoints them into the main file.

> **Warning:** Copying `library.db` alone while the application runs can give
> you a backup without the most recent events. Back up with SQLite's own
> tools, such as `VACUUM INTO` or the `.backup` command of the `sqlite3`
> shell, or stop the application and copy all three files.

The write-ahead log does not work on a network file system, so keep the
database on a local disk.

## Use an in-memory database

`SqliteEventStore::in_memory` opens a private database that vanishes when the
store is dropped. It still needs `migrate`.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/sqlite.rs:open_in_memory}}
```

Unlike `InMemoryEventStore`, this store writes your events as JSON and reads
them back through SQL, which makes it the better choice for tests of an
application that ships on SQLite.

## Bring your own connection

When you need settings `new` does not offer, open the connection yourself and
hand it over with `from_connection`. The store applies no pragmas to it, not
even the WAL switch.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/sqlite.rs:own_connection}}
```

The example trades some durability for speed with `synchronous = NORMAL`,
under which a power failure can lose the last commits while the database
stays consistent. SQLite's default, which `new` leaves in place, is `FULL`.

The connection has to come from the same `rusqlite` the backend was compiled
with: a second version in your build is an unrelated type, and two crates
that each link a native SQLite library do not build together. Use the
re-export `eventcore::sqlite::rusqlite`, as the example does, and do not add
`rusqlite` to your `Cargo.toml`. The version is the one EventCore depends on,
0.44 in this release, and it can change with an EventCore upgrade.

## Encrypt the database

The backend can encrypt the database file at rest with
[SQLCipher](https://www.zetetic.net/sqlcipher/). Enable `sqlite-encryption`
on `eventcore` instead of `sqlite`. This enables both `sqlite` and the
`encryption` feature of `eventcore-sqlite`. Supply a key from your secret
manager when opening the store:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/sqlite.rs:encrypted}}
```

The feature replaces the bundled SQLite with a bundled SQLCipher and a
vendored OpenSSL, both compiled from source, for which the build machine
needs a C compiler, `make` and Perl.

When a key is configured, `SqliteEventStore::new` and `SqliteCheckpointStore::new`
check `PRAGMA cipher_version` before reading the schema or enabling write-ahead
logging. If the linked library is plain SQLite, opening the store fails with
`SqliteEventStoreError::ConnectionFailed`. With `encryption_key: None`, new
databases are unencrypted even when SQLCipher is linked.

> **Upgrading from 3.1.0:** That release accepted keys on plain SQLite
> ([#78]). If you previously ran that combination, treat the file and its
> backups as unencrypted. Supplying a key does not encrypt an existing file.

With SQLCipher linked, `new` applies the key before anything else and then
reads the schema table to prove the key fits. A wrong key, or a key given for
an unencrypted file, fails there with
`SqliteEventStoreError::ConnectionFailed`. `from_connection` does none of
this: issue `PRAGMA key` yourself, first, on a connection you bring.

The key is a `String` in your process, and EventCore redacts it from the
`Debug` output of `SqliteConfig`. Read it from the operating system's
keychain or a secret manager, not from a file next to the database or a
constant in the source. EventCore offers no key rotation; SQLCipher's
`PRAGMA rekey` is available through a connection of your own.

## Concurrency: one process, one store value

The store owns a single connection behind an asynchronous mutex. Reads,
appends, checkpoint saves and projection polls all take that mutex in turn,
so within one process and one store value everything is correct and nothing
runs in parallel. Two commands on unrelated streams commit one after the
other. Throughput is bounded by how fast one connection commits, which with
the default `synchronous = FULL` means a sync to disk per command. A long
operation delays all others: a projector reading a large page of events holds
the mutex while it reads, and commands wait. `read_stream` holds it until
the stream it returned is drained or dropped, so a stream of more than 64
events that you keep without polling blocks every other call on the store, a
known defect ([#121]).

> **Warning:** Do not open one database file from two processes, or through
> two `SqliteEventStore` values in one process. SQLite's file locking keeps
> the database itself intact, but two known defects follow. An append that
> loses a race between connections fails on the unique index or on SQLite's
> busy error, and the store reports both as `StoreFailure`, which `execute`
> does not retry, where a `VersionConflict` would have been retried ([#88]).
> And projector leadership is a set in the store's memory, invisible to any
> other store value, so each one runs every projector ([#68]). Open the file
> once and share the store.

The SQLite schema has no triggers that refuse `UPDATE` or `DELETE` on stored
events, another known defect ([#89]). Anyone who can open the file can
rewrite history, so file permissions, and encryption where it applies, are
the only protection.

## Projections and checkpoints

[`run_projection`][run-projection] takes the store itself.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/sqlite.rs:projection}}
```

It behaves as [Projections](../concepts/projections.md) describes for every
backend: delivery is at least once, and batch mode reads pages of up to
1,000 events until it sees an empty page. You do not need continuous mode
to drain a large backlog. Use it to [keep following new writes](projections-in-production.md#start-the-projector-as-a-task)
after catching up.

If importing a log, use lowercase, hyphenated UUIDs for `event_id`, just as
EventCore does. SQLite compares IDs as text. Without hyphens, an ID can sort
after its own checkpoint and be delivered repeatedly. The reader now rejects
selected rows with noncanonical IDs as `StoreFailure` instead. Check the
source of the import and rebuild from a corrected copy before resuming.

Checkpoints are rows in `eventcore_subscription_versions`, in the same file
as the events, so the same backup covers them. Leadership stops you from
starting the same projector twice on one store value, and no further: the
second `run_projection` returns `ProjectionError::LeadershipError` while the
first is running.

The crate also exports `SqliteCheckpointStore` and
`SqliteProjectorCoordinator` for code that calls those traits directly or
keeps checkpoints in a different file from the events.

[store]: https://docs.rs/eventcore-sqlite/latest/eventcore_sqlite/struct.SqliteEventStore.html
[config]: https://docs.rs/eventcore-sqlite/latest/eventcore_sqlite/struct.SqliteConfig.html
[run-projection]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[#68]: https://github.com/jwilger/eventcore/issues/68
[#78]: https://github.com/jwilger/eventcore/issues/78
[#88]: https://github.com/jwilger/eventcore/issues/88
[#121]: https://github.com/jwilger/eventcore/issues/121
[#89]: https://github.com/jwilger/eventcore/issues/89
