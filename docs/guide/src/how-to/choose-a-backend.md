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
| Events survive a restart | no | yes, in one database file | yes, in a database server | yes, one file per command |
| Writers | one process | one process | many processes | one process per directory; clones merge through git |
| How writes are ordered | one mutex | one connection behind a mutex | a transaction holding one advisory lock per stream | one append lock, plus an exclusive lock on the directory |
| Checkpoints and projector leadership | on the store | on the store | on the store | separate types |
| One projector leader across processes | no | no | yes | yes, on one machine |
| Command-state snapshots | yes, lost at exit | yes | yes | yes, local to one clone |
| Schema setup | none | `migrate()` | `try_migrate()` | none |
| Stored events protected from edits | not applicable | no ([#89]) | triggers refuse `UPDATE` and `DELETE`, not `TRUNCATE` ([#79]) | content hash checked on read |
| Transactional projections | no | no | yes | no |
| Operational needs | none | a writable path | a PostgreSQL server | a directory, usually in a git repository |

The leadership row decides whether you may start the same projector in two
processes. PostgreSQL and the file store turn the second one away. The
in-memory and SQLite stores keep the lock inside the store value, so two
processes that open one SQLite file both become leader, a known defect
([#68]). [Projections](../concepts/projections.md#leadership) gives the scope
of each lock.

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
single-instance service. Every operation takes the same connection mutex, so
commands on unrelated streams still commit one at a time: rarely the limit
for a single-user application, always the limit for a busy server. Use one
process and one store value per file;
[Run on SQLite](sqlite.md#concurrency-one-process-one-store-value) explains
what goes wrong otherwise.

## PostgreSQL

[`PostgresEventStore`][postgres-store] is the backend for a service that runs
as more than one process. Commands on different streams commit concurrently,
commands on the same stream queue on an advisory lock, and projector
leadership holds across every process connected to the database. It is also
the only backend with
[transactional projections](postgres-transactional-projections.md), which
commit a read-model change and the projector's progress in one transaction.

Choose it when you have, or expect, several application instances, or when
your read models already live in PostgreSQL. You pay with a server to
operate, a connection pool to size and migrations to run, each covered in
[Run on PostgreSQL](postgres.md).

## File store

[`FileEventStore`][file-store] writes each command's events as one JSON Lines
file in a directory. The files are meant to be committed to git, and the
store can detect where two clones changed the same stream while they were
apart. No other backend accepts writes made out of contact with the rest.

Choose it for a tool whose data belongs next to the work it describes, such
as an issue tracker inside a repository or a local-first application that
synchronizes through `git push` and `git pull`. Within one directory it is a
single-writer store that reads every transaction file when it opens, so it
suits histories of thousands of commands better than millions. Its merge
checks slow sharply as one clone's history grows, and in 3.1.0 take over a
minute once a clone has written 2,000 commands
([#140](https://github.com/jwilger/eventcore/issues/140)).

> **Warning:** Merging is the reason to choose this store, and in 3.1.0 it
> has known defects, one of which leaves a store permanently unable to report
> divergence. Read
> [Store events in files and merge with git](file-store.md#merge-two-clones)
> before you build on it.

## Where the backends disagree

All four stores pass the same
[contract suite](custom-backend.md#prove-it-with-the-contract-suite). The
differences below lie outside it, and each is a known defect.

| Situation | In-memory | SQLite, PostgreSQL, file store |
| --- | --- | --- |
| A command emits no events after another command changed a stream it read ([#58]) | version conflict, so `execute` retries | success, with no version check |
| `read_stream` asks for an event type other than the stored one, and the stored JSON happens to fit it ([#62]) | error | the events are returned as the other type |

By the first row, a test of a "nothing to do" decision that passes on the
in-memory store describes a retry your durable store does not perform;
[Commands that emit nothing](../concepts/command-execution.md#commands-that-emit-nothing)
has the full account.

Two more defects divide the stores differently. The in-memory and file
stores build a whole stream in memory before `read_stream` returns, where
SQLite and PostgreSQL yield events as the command folds them ([#107]), so on
those two a command's memory grows with the length of the streams it reads.
And SQLite and PostgreSQL treat a stream-prefix filter given to either
`EventReader` method (`read_events` or `read_event_results`) as a SQL `LIKE`
pattern, in which `_` and `%` are wildcards and SQLite ignores ASCII case
([#104]). `run_projection` never filters by prefix.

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
[#58]: https://github.com/jwilger/eventcore/issues/58
[#62]: https://github.com/jwilger/eventcore/issues/62
[#68]: https://github.com/jwilger/eventcore/issues/68
[#79]: https://github.com/jwilger/eventcore/issues/79
[#89]: https://github.com/jwilger/eventcore/issues/89
[#101]: https://github.com/jwilger/eventcore/issues/101
[#104]: https://github.com/jwilger/eventcore/issues/104
[#107]: https://github.com/jwilger/eventcore/issues/107
