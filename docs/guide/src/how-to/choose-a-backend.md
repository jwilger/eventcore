# Choose a backend

This guide helps you pick one of EventCore's four event stores and know what
you give up by picking it. It assumes you know what a command asks of a store
([How a command executes](../concepts/command-execution.md)) and what a
projection needs from one ([Projections](../concepts/projections.md)).

All four implement [`EventStore`][event-store] and
[`EventReader`][event-reader], so a command or a projector runs unchanged on
any of them. They differ in where the events live, how many processes may
write at once, and how much of the projection machinery comes with the store.

## The four backends at a glance

| | In-memory | SQLite | PostgreSQL | File store |
| --- | --- | --- | --- | --- |
| Crate | `eventcore-memory` | `eventcore-sqlite` | `eventcore-postgres` | `eventcore-fs` |
| Reached through `eventcore` | no, add the crate | feature `sqlite`, as `eventcore::sqlite` | feature `postgres`, as `eventcore::postgres` | no, add the crate |
| Events survive a restart | no | yes, in one database file | yes, in a database server | yes, one file per transaction |
| Writers | one process | use one connection | many processes | one process per directory; clones merge through git |
| How writes are ordered | one mutex | one connection behind a mutex | a transaction holding one advisory lock per stream | one append lock, plus an exclusive lock on the directory |
| Checkpoints and projector leadership | on the store | on the store | on the store | separate types |
| One projector leader across processes | no | yes, for one database path on one machine | yes, in one database with dedicated sessions | yes, on one machine |
| Command-state snapshots | yes, lost at exit | yes | yes | yes, local to one clone |
| Schema setup | none | `migrate()` | `try_migrate()` | none |
| Stored events protected from edits | not applicable | no ([#89]) | triggers refuse `UPDATE` and `DELETE`, not `TRUNCATE` ([#79]) | content hash checked on read |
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

## In-memory

[`InMemoryEventStore`][memory-store] keeps every stream in a map behind a
mutex and forgets everything when the process exits. It needs no setup, which
makes it the store for unit tests, the tutorial and prototypes.

A test suite that runs only on it does not prove that your events survive
storage: its `read_stream` hands commands the typed values it was given and
never deserializes them ([#101]), as
[Events](../concepts/events.md#how-commands-read-events) explains. Run the
tests that matter against the backend you deploy as well.

## SQLite

[`SqliteEventStore`][sqlite-store] writes to one database file through one
connection. There is no server to run, and optional SQLCipher encryption
protects the file at rest.

Choose it for a desktop or command-line application, an embedded device, or a
single-instance service. Reads and writes take the same connection mutex, so
commands on unrelated streams still commit one at a time: rarely the limit
for a single-user application, always the limit for a busy server. Share one
store value for writes: [projector locks do not prevent races between
writers](sqlite.md#use-one-connection-for-writes).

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
merge checks use the index built at open. Resolving an actual fork still
requires tracing the branches and reading their events.

The [default durability policy](file-store.md#open-a-store) requires a Unix
filesystem that supports directory sync. On Windows, choose another backend
if writes must survive a power loss.

Choose it only if your domain can tolerate conflicting decisions until you
[reconcile them](file-store.md#merge-two-clones). A local version check
covers read-only streams, but a merge detects competing writes, not stale
reads on another clone. An ordinary append never settles a fork. Have one
clone record explicit decisions and share them through git. If you need to
prevent a double loan rather than settle one later, use a shared store.

**Upgrading from 3.1.0:** [Review existing forks](file-store.md#upgrading-an-existing-store)
before resolving them automatically. Earlier settlements have no marker,
and same-replica warnings no longer block reconciliation.

## Where the backends disagree

All four stores pass the same
[contract suite](custom-backend.md#prove-it-with-the-contract-suite). All
four check every expected version even when a command
[emits nothing](../concepts/command-execution.md#commands-that-emit-nothing),
so a stale read triggers the same retry on each.

Two known differences lie outside the suite. If `read_stream` asks for an
event type other than the stored one and the stored JSON happens to fit it,
the in-memory store returns an error but SQLite, PostgreSQL and the file
store return the events as the other type ([#62]).

The in-memory and file stores build a whole stream in memory before
`read_stream` returns, so a command's memory use grows with the length of
the streams it reads. SQLite and PostgreSQL yield events as the command
folds them ([#107]).

**Upgrading from 3.1.0:** SQL readers now match prefixes literally and
case-sensitively. If a model built by a direct `EventReader` caller could
include unwanted streams because `_` or `%` acted as wildcards, or SQLite
ignored ASCII case, rebuild it. `run_projection` never filters by prefix.

The suite also does not test durability across a restart or leadership across
processes; the table at the top of this guide records those differences.

If none of the four fits, [Write an event store backend](custom-backend.md)
shows how to build your own and hold it to the same suite.

[event-store]: https://docs.rs/eventcore-types/latest/eventcore_types/trait.EventStore.html
[event-reader]: https://docs.rs/eventcore-types/latest/eventcore_types/trait.EventReader.html
[run-projection]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[memory-store]: https://docs.rs/eventcore-memory/latest/eventcore_memory/struct.InMemoryEventStore.html
[sqlite-store]: https://docs.rs/eventcore-sqlite/latest/eventcore_sqlite/struct.SqliteEventStore.html
[postgres-store]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/struct.PostgresEventStore.html
[file-store]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html
[#62]: https://github.com/jwilger/eventcore/issues/62
[#79]: https://github.com/jwilger/eventcore/issues/79
[#89]: https://github.com/jwilger/eventcore/issues/89
[#101]: https://github.com/jwilger/eventcore/issues/101
[#107]: https://github.com/jwilger/eventcore/issues/107
