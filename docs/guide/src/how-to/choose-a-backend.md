# Choose a backend

This guide helps you pick one of EventCore's four event stores and know what
you give up by picking it. It assumes you know what a command asks of a store
([How a command executes](../concepts/command-execution.md)) and what a
projection needs from one ([Projections](../concepts/projections.md)).

All four implement [`EventStore`][event-store] and
[`EventReader`][event-reader], so a command or a projector runs unchanged on
any of them. They differ in where the events live, how many processes may
write at once, and how much of the projection machinery comes with the store.

After 3.1.0, import `eventcore::EventStore` to read a single stream. For
direct reads across streams, add `eventcore-types` from the same revision
and import `eventcore_types::EventReader`.

## The four backends at a glance

On `main`, you can select any combination of stores with
[features of `eventcore`](../reference/crates.md#which-crates-to-depend-on).
None is enabled by default. The `memory` and `fs` features are new after
3.1.0. Direct dependencies on the backend crates still work.

| | In-memory | SQLite | PostgreSQL | File store |
| --- | --- | --- | --- | --- |
| Crate | `eventcore-memory` | `eventcore-sqlite` | `eventcore-postgres` | `eventcore-fs` |
| `eventcore` feature | `memory` | `sqlite` | `postgres` | `fs` |
| Module | `eventcore::memory` | `eventcore::sqlite` | `eventcore::postgres` | `eventcore::fs` |
| Events survive a restart | no | yes, in one database file | yes, in a database server | yes, one file per transaction |
| Writers | one process | multiple connections or processes on one machine | many processes | one process per directory; clones merge through git |
| How writes are ordered | one mutex | `BEGIN IMMEDIATE` takes the database write lock before version checks | a transaction holding one advisory lock per stream | one append lock, plus an exclusive lock on the directory |
| Checkpoints and projector leadership | on the store | on the store | on the store | separate types |
| One projector leader across processes | no | yes, for one database path on one machine | yes, in one database with dedicated sessions | yes, on one machine |
| Command-state snapshots | yes, lost at exit | yes | yes | yes, local to one clone |
| Schema setup | none | `migrate()` | `try_migrate()` | none |
| Stored events protected from edits | not applicable | triggers reject `UPDATE`, `DELETE` and conflicting `INSERT OR REPLACE` | triggers reject `UPDATE`, `DELETE` and `TRUNCATE` | content hash checked on read |
| Transactional projections | no | no | yes | no |
| Operational needs | none | a writable path | a PostgreSQL server | a directory, usually in a git repository |

The leadership row tells you when a second process starting the same
projector is turned away. For [SQLite](sqlite.md#projector-leadership),
both processes must use the same canonical database path on a shared local
filesystem. [Projections](../concepts/projections.md#leadership) gives the
scope of each lock.

The row above it decides what you pass to
[`run_projection`][run-projection], which takes one value that reads events,
stores checkpoints and grants leadership. The in-memory, SQLite and
PostgreSQL stores are such a value, but `run_projection` is deprecated on
PostgreSQL because its UUID checkpoint can miss events. For the file store you
[combine three types](file-store.md#run-a-projection) in a struct of your
own.

The SQL protections shown here require the migrations **after 3.1.0**.
[Run the SQLite migration again](sqlite.md#protect-stored-events) or
[upgrade PostgreSQL](postgres.md#upgrade-a-310-database) before relying on
them. Triggers cannot protect against someone who controls the schema.

## In-memory

[`InMemoryEventStore`][memory-store] keeps every stream in a map behind a
mutex and forgets everything when the process exits. It needs no setup, which
makes it the store for unit tests, the tutorial and prototypes.

Command reads decode stored JSON here too, so you can test an old event
against a new command without a database. Test migrations, restarts and
concurrent writers on the backend you deploy.

**Upgrading from 3.1.0:** [Rerun in-memory tests](schema-evolution.md#upgrading-in-memory-tests-from-310).
Events that do not round-trip through JSON may now fail to read, and a
compatible payload may now read successfully as a different Rust type.

## SQLite

[`SqliteEventStore`][sqlite-store] writes to one database file through one
connection. There is no server to run, and optional SQLCipher encryption
protects the file at rest.

Choose it for a desktop or command-line application, an embedded device, or a
single-instance service. SQLite [serializes writes across connections](sqlite.md#how-writers-share-a-file)
even on unrelated streams. Share one store between tasks to avoid competing
for that lock. [Stream reads](sqlite.md#read-a-stream-without-holding-the-connection)
release the connection before yielding each page's events.

## PostgreSQL

[`PostgresEventStore`][postgres-store] is the backend for a service that runs
as more than one process. Commands on different streams commit concurrently,
commands on the same stream queue on an advisory lock, and
[projector leadership](postgres.md#projector-leadership) spans processes
using the same database over direct or session-pooled connections. It is
also the only backend with
[transactional projections](postgres-transactional-projections.md), which
commit a read-model change and the projector's progress in one transaction.

Choose it when you have, or expect, several application instances, or when
your read models already live in PostgreSQL. You pay with a server to
operate, a connection pool to size and migrations to run, each covered in
[Run on PostgreSQL](postgres.md).

## File store

[`FileEventStore`][file-store] writes each command's events as one JSON Lines
file in a directory. Two clones can work offline and combine their files
through git. If they wrote to the same stream from the same version, both
writes survive. Your application must decide what to do about that fork.

Choose it for a tool whose data belongs next to the work it describes, such
as an issue tracker inside a repository or a local-first application that
synchronizes through `git push` and `git pull`. Within one directory it is a
single-writer store that reads every transaction file when it opens, so it
suits histories of thousands of commands better than millions. Routine
merge checks use the index built at open. `reconcile` must decode the
branches of every open fork before calling your resolver.

The [default durability policy](file-store.md#open-a-store) requires a Unix
filesystem that supports directory sync. On Windows, choose another backend
if writes must survive a power loss.

Choose it only if your domain can tolerate conflicting decisions until you
[reconcile them](file-store.md#merge-two-clones). A local version check
covers read-only streams, but a merge detects competing writes, not stale
reads on another clone. An ordinary append never settles a fork. On the
same complete history, [matching resolutions](file-store.md#when-two-clones-resolve-the-same-fork)
with byte-identical events in the same order produce identical files. If
inputs or versions differ, have one clone settle the forks and share the
files. Always run compensating commands just once. If you need to prevent
a double loan rather than settle one later, use a shared store.

**Upgrading from 3.1.0:** [Review existing forks](file-store.md#upgrading-an-existing-store)
before resolving them automatically. Earlier settlements have no marker,
and same-replica warnings no longer block reconciliation.

## Where the backends disagree

All four stores pass the same
[contract suite](custom-backend.md#prove-it-with-the-contract-suite). All
four check every expected version even when a command
[emits nothing](../concepts/command-execution.md#commands-that-emit-nothing),
so a stale read triggers the same retry on each.

All four [stream events to the command](../concepts/command-execution.md#the-lifecycle-of-one-attempt)
without making a second copy of the stream. The in-memory and file stores
still keep the history or its index in the process, so their memory use
grows with the total history even when no commands are running.

**Upgrading from 3.1.0:** SQL readers now match prefixes literally and
case-sensitively. If a model built by a direct `EventReader` caller could
include unwanted streams because `_` or `%` acted as wildcards, or SQLite
ignored ASCII case, rebuild it. `run_projection` never filters by prefix.

The suite races appends on one shared store. It does not test independent
connections to the same database, durability across a restart or leadership
across processes; the table above records those differences.

If none of the four fits, check the [candidate store assessments](https://github.com/jwilger/eventcore/tree/main/docs/backend-assessments)
for experiments and known limitations. These are not supported adapters.
[Write an event store backend](custom-backend.md) shows how to build your own
and hold it to the same suite.

[event-store]: custom-backend.md#implement-eventstore
[event-reader]: https://docs.rs/eventcore-types/latest/eventcore_types/trait.EventReader.html
[run-projection]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[memory-store]: https://docs.rs/eventcore-memory/latest/eventcore_memory/struct.InMemoryEventStore.html
[sqlite-store]: https://docs.rs/eventcore-sqlite/latest/eventcore_sqlite/struct.SqliteEventStore.html
[postgres-store]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/struct.PostgresEventStore.html
[file-store]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html
