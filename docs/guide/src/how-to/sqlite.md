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
`migrate` then sets up the schema.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/sqlite.rs:open_file}}
```

Call `SqliteEventStore::migrate` on every start. It creates missing tables,
indexes and triggers. The tables are `eventcore_events`, with a unique index
on `(stream_id, stream_version)`, `eventcore_subscription_versions` for
projector checkpoints, `eventcore_command_state_snapshots` and the
`eventcore_event_rowids` guard described below. A fresh store
you have not migrated fails its first command with a `StoreFailure`.

`SqliteEventStore` is not `Clone`. `execute` and `run_projection` take the
store by reference, so wrap it in an `Arc` to share it between tasks.

### Protect stored events

The development version after 3.1.0 installs triggers on `eventcore_events`.
They reject direct `UPDATE` and `DELETE` of event rows. SQLite can also
delete an existing row during `INSERT OR REPLACE`, so the triggers reject
replacements that collide on `event_id`, on the pair
`(stream_id, stream_version)` or on `rowid`. The first migration records
existing row IDs in `eventcore_event_rowids`. Each insert adds one integer
to that table after SQLite assigns the row ID. Reusing an occupied ID aborts
the whole statement. Do not clear the table or omit it from a backup.
Checkpoints and snapshots remain writable.

**Upgrading from 3.1.0:** The `3.1` requirement above also admits 3.1.0,
which did not install these triggers. Run the new `SqliteEventStore::migrate`
even if the tables already exist. Migrating just the checkpoint store is not
enough. The triggers guard against accidental edits, not someone who can
change the schema or replace the database file. Restrict file access too.

### Write-ahead logging and the files on disk

In WAL mode SQLite keeps two companions next to `library.db`: `library.db-wal`
and `library.db-shm`. Committed events may live only in the `-wal` file until
SQLite checkpoints them into the main file.

> **Warning:** Copying `library.db` alone while the application runs can give
> you a backup without the most recent events. Use the `.backup` command
> of the `sqlite3` shell, or stop the application and copy all three files.

For a logical backup use `.dump --preserve-rowids`. A plain `.dump` can
renumber rows on restore, leaving `eventcore_event_rowids` out of sync with
`eventcore_events`. A later append may then be rejected as a replacement.
Avoid tools that renumber implicit row IDs, including `VACUUM INTO`.

The write-ahead log does not work on a network file system, so keep the
database on a local disk. When you run a projector, EventCore also uses a
[lock directory](#projector-leadership) next to the database.

## Use an in-memory database

`SqliteEventStore::in_memory` opens a private database that vanishes when the
store is dropped. It still needs `migrate`.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/sqlite.rs:open_in_memory}}
```

Both this store and `InMemoryEventStore` decode stored JSON on reads. Use
`SqliteEventStore::in_memory()` to test SQLite migrations and queries too,
without creating a database file.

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

## Use one connection for writes

The store owns a single connection behind an asynchronous mutex. Reads,
appends, checkpoint saves and projection polls all take that mutex in turn,
so even two commands on unrelated streams commit one after the other.
Throughput is bounded by how fast one connection commits, which with the
default `synchronous = FULL` means a sync to disk per command. A long
operation delays the rest: a projector reading a large page of events holds
the mutex while it reads, and commands wait. `read_stream` holds it until
the stream it returned is drained or dropped, so a stream of more than 64
events that you keep without polling blocks every other use of the
connection, a known defect ([#121]).

> **Warning:** Share one `SqliteEventStore` for writes, including checkpoint
> saves. An append that loses a race between connections can fail on the
> unique index or with SQLite's busy error. The store reports both as
> `StoreFailure`, which `execute` does not retry, where a `VersionConflict`
> would have been retried ([#88]). Projector leadership does not serialize
> writes.

For a database failure, follow the [source chain](observability.md#diagnose-a-store-failure)
from `StoreFailure` to the `rusqlite::Error`. This can tell you, for example,
that the database was busy. It does not turn the failure into a version
conflict or change what `execute` retries.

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

For direct `EventReader` calls, `EventFilter::pattern` reserves the
one-argument function `eventcore_stream_matches` on the connection, including
one you supply. It runs the Rust matcher before the page limit, not native
SQLite `GLOB`. For example, `copy-[!0]` includes `copy-1` but not `copy-0`.

> **Upgrading from 3.1.0:** If you kept progress for a pattern with a character
> class or `**`, compare the intended matches with `StreamPattern::matches`.
> Rebuild affected read models from the beginning: resuming cannot recover
> earlier omissions or undo unwanted matches ([#144](https://github.com/jwilger/eventcore/issues/144)).

If importing a log, use lowercase, hyphenated UUIDs for `event_id`, just as
EventCore does. SQLite compares IDs as text. Without hyphens, an ID can sort
after its own checkpoint and be delivered repeatedly. The reader now rejects
selected rows with noncanonical IDs as `StoreFailure` with
`Operation::ReadEvents` instead. Check the source of the import and rebuild
from a corrected copy before resuming.

Checkpoints are rows in `eventcore_subscription_versions`, in the same file
as the events, so the same backup covers them. The crate also exports
`SqliteCheckpointStore` if you keep checkpoints in a different file.

### Projector leadership

For a database file, `SqliteEventStore` takes an exclusive advisory file
lock for each projector name, whether you opened the store with `new` or
`from_connection`. On one machine, all store values and processes that open
the same canonical database path on a shared local filesystem compete for
that lock. Use the same path everywhere: hard links and alternate mounts can
lead runners to different lock files.

For `/data/library.db`, the lock file is
`/data/library.db.eventcore-locks/<hash>.lock`. EventCore appends
`.eventcore-locks` to the canonical database path. The hash is the SHA-256
of the projector name's UTF-8 bytes, written in lowercase hexadecimal.
Keep the directory writable and never remove or replace it or its files
while the store is in use. The guard unlocks the file on drop. After a crash,
the OS releases it, possibly after a delay. The empty file stays behind; its presence
does not mean a projector is running.

`try_acquire` does not wait. If another runner holds the lock it returns
`SqliteCoordinationError::LeadershipNotAcquired`. Other file lock failures
return `SqliteCoordinationError::Io`; the store never falls back to a lock
in memory. Use a database path SQLite can report as UTF-8. A non-UTF-8
Unix path can work for writes but fails leadership acquisition with `Io`.
`run_projection` reports `LeadershipNotAcquired` as
`ProjectionError::LeadershipBusy`. It returns `ProjectionError::CoordinationFailed`
for `Io`, preserving the coordinator error as the source.

Private in-memory and temporary databases keep a set of names in the store
value instead. The standalone `SqliteProjectorCoordinator::new()` also
uses memory only: its clones share the set, but a second call to `new`
creates an independent one.

> **Upgrading from 3.1.0:** Upgrade every runner before relying on the file
> lock. Older runners check only their own store value ([#68]) and can run
> alongside a new leader.

[store]: https://docs.rs/eventcore-sqlite/latest/eventcore_sqlite/struct.SqliteEventStore.html
[config]: https://docs.rs/eventcore-sqlite/latest/eventcore_sqlite/struct.SqliteConfig.html
[run-projection]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[#68]: https://github.com/jwilger/eventcore/issues/68
[#78]: https://github.com/jwilger/eventcore/issues/78
[#88]: https://github.com/jwilger/eventcore/issues/88
[#121]: https://github.com/jwilger/eventcore/issues/121
