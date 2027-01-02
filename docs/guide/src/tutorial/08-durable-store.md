# A durable store

The library's events move into a database file here, its read models follow
them, and the crate gains a `main`: a lending desk you can run, stop and start
again without losing anything. You need the crate from
[Testing](07-testing.md).

`execute` and `run_projection` are written against traits that every store
implements, so commands, events and projectors do not change when the store
does. The test helpers you wrote are generic over `EventStore` for the same
reason. [Choose a backend](../how-to/choose-a-backend.md) compares the
stores. This chapter uses SQLite, which keeps the events in one database
file and needs no server, and ends with the steps for PostgreSQL.

## Open a SQLite store

Turn on the `sqlite` feature of `eventcore`, which re-exports the store as
`eventcore::sqlite`, and add `tempfile` for the tests. The dependency
sections of `Cargo.toml` now read:

```toml
[dependencies]
chrono = { version = "0.4", features = ["serde"] }
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["sqlite"] }
eventcore-types = { git = "https://github.com/jwilger/eventcore", branch = "main" }
serde = { version = "1", features = ["derive"] }
thiserror = "2"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync", "time"] }

[dev-dependencies]
eventcore-memory = { git = "https://github.com/jwilger/eventcore", branch = "main" }
eventcore-testing = { git = "https://github.com/jwilger/eventcore", branch = "main" }
tempfile = "3"
```

Opening a store means creating it and migrating it. Both steps go in
`src/stores.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/stores.rs:open_sqlite}}
```

`SqliteEventStore::new` opens the file, creating it if it does not exist, and
switches it to write-ahead logging. Call `migrate` every time the application
starts. It creates missing tables, indexes and triggers. If you supply an
`encryption_key` without SQLCipher, opening the store fails.
[Run on SQLite](../how-to/sqlite.md#encrypt-the-database) explains how to enable it.

The development version **after 3.1.0** installs [triggers that protect events](../how-to/sqlite.md#protect-stored-events)
from direct updates, deletes and replacements. Run its `migrate` even on an
existing library database.

Add the chapter's modules to `src/lib.rs`. As in
[One decision, two streams](03-multi-stream.md), the crate compiles again once
every file named here exists, at the end of [the desk](#the-desk) section.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_ch8}}
```

The first test lends a copy, drops the store, opens the file again, and makes
the next decision from what it finds. Start `src/stores_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/stores_test.rs:imports}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/stores_test.rs:any_store}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/stores_test.rs:sqlite_test}}
```

`LendCopy` is the command from [One decision, two streams](03-multi-stream.md),
untouched. The refusal at the end comes from a history that was read back from
disk.

## What changes when events are durable

The code did not change. What it can rely on did.

Both stores decode events from JSON with `serde`. What changes is that the
JSON now outlives the program that wrote it. Renaming a variant, adding a
required field or changing a field's type can make events from an earlier
release undecodable. A command that reads such an event fails with
`CommandError::EventStoreError`. A projection that selects it stops by
default with `ProjectionError::Failed`, leaving the checkpoint
before that event. Read [Evolve event schemas](../how-to/schema-evolution.md)
before changing an event that has been stored, and treat the string returned by
`event_type_name` as permanent.

The version check works as it did in memory. Even when `ReserveCopy` finds
[nothing to reserve](06-automations.md#a-command-that-is-safe-to-repeat),
SQLite checks the copy's version before reporting success.

The desk below opens the file once and shares the `SqliteEventStore`.
[Separate connections](../how-to/sqlite.md#how-writers-share-a-file) can
write to the same file, but only one at a time. After 3.1.0, a writer that
gets the lock and finds a stale version reports `VersionConflict`, so
`execute` can retry. A lock timeout is still a `StoreFailure`.

[Projector leadership](../how-to/sqlite.md#projector-leadership) is separate.
On one machine, a file lock stops two processes opening the same canonical
path on local disk from running the same projector at once. Keep the
`<database>.eventcore-locks` directory writable and leave its files in place.

## A checkpoint that outlives its read model

Checkpoints now outlive the process. A projection's checkpoint is stored by
the event store, here in the database file beside the events, and the read
models from [Read models](05-read-models.md) are in memory. After a restart
the checkpoint is still there and the read model is empty, and the projector
resumes after the events that would have filled it. This test completes
`src/stores_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/stores_test.rs:durable_checkpoint}}
```

The second run succeeds and the catalog is wrong. EventCore cannot tell
that the checkpoint belongs to a model we lost. On the automation's to-do
list the same mistake means work that is never done.

We can keep the model as long as the checkpoint, or rebuild it. After 3.1.0,
if you keep the catalog in memory, use `ProjectionConfig::default().from_beginning()`
with a fresh catalog **on every restart**. That run ignores the old checkpoint
but saves progress as usual. [Run projections in production](../how-to/projections-in-production.md#rebuild-a-read-model)
shows how to rebuild safely. For the desk we'll avoid replaying the whole
library history at startup by keeping the read models on disk.

## Read models in tables

The desk's read models go in a second SQLite file, as three tables. They use
`rusqlite`, the SQLite library that `eventcore-sqlite` is built on, through
the re-export `eventcore::sqlite::rusqlite`, so `Cargo.toml` does not change.
Start `src/tables.rs` with the file and its schema:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/tables.rs:tables}}
```

The tables have a file of their own so updating them does not compete with
appends for SQLite's write lock. The cost is that checkpoint and read model
are in two files that must be kept, backed up and deleted together.

The projector turns each event into one or two statements. Add to
`src/tables.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/tables.rs:record}}
```

Each statement sets or removes a row by its key, so an event delivered twice
leaves the tables as they were. One projector feeds all three tables, under
one name and one checkpoint, and the `catalog` and `loans` tables are the two
read models of the model.

The third is the automation's to-do list, which in SQL needs no table of its
own: it is a query over the other two. The queries complete `src/tables.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/tables.rs:queries}}
```

## The desk

The last module joins the parts into a program. Opening the desk opens the
store once, opens the tables, and starts two background tasks: the projection
that keeps the tables current, in continuous mode, and the reservation
automation. Start `src/desk.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/desk.rs:open}}
```

The automation is the loop from [Automations](06-automations.md) with its list
read from the tables. It reuses `reserve_copies` and `ReserveCopy` unchanged. A
background task that stops reports why and is not restarted;
[Run projections in production](../how-to/projections-in-production.md#supervise-the-task)
shows how to supervise one.

A request is one line of text. The desk parses it, builds a command or runs a
query, and answers in words. This completes `src/desk.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/desk.rs:request}}
```

Identifiers typed at the desk go through the `try_` functions, so a barcode
that cannot be a stream ID is answered before any command is built. Commands go
through `execute` and `desk_message`, which you wrote in
[State and business rules](02-state-and-rules.md). Questions are answered from
the tables and never by reading streams.

The binary reads requests from standard input until it ends. It is also where
the clock is read: `today` enters the program here and reaches the decision
as a command field. Create `src/main.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:binary}}
```

Two tests drive the desk the way the binary does. The first stops the desk
and opens it again on the same directory; the second watches the automation
work. They go in `src/desk_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/desk_test.rs:imports}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/desk_test.rs:restart}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/desk_test.rs:reserves}}
```

Both tests use `eventually` to wait for the expected answer from the tables.
They check that both workers are still running on every poll, so a stopped
worker fails the test without waiting for the timeout. The timeout is a test
limit, not a promise about how quickly the desk answers.

`cargo test` now runs thirty-one tests:

```text
test result: ok. 31 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.45s
```

Then run the program and type requests. The lines beginning `>` are typed (the
`>` is not); your due date depends on the day you run it.

```sh
cargo run
```

```text
> acquire 7 Dune
Done.
> join 12 Ada
Done.
> join 30 Grace
Done.
> lend 7 12
Done.
> catalog
copy-7  Dune  out, due 2027-01-21
> lend 7 30
Not allowed: the copy is not on the shelf.
> hold 7 30
Done.
> return 7
Done.
> catalog
copy-7  Dune  reserved
```

Nobody typed a request to reserve the copy. The automation ran in the
background after the return, and the projector recorded its `CopyReserved`
event in the catalog table. The updates can take several polls. If `catalog`
still shows the previous state, ask again after the workers catch up.

Stop it with Ctrl-D and start it again. The directory `library-data` holds
both files, so the catalog answers immediately and the events still decide:

```text
> catalog
copy-7  Dune  reserved
> lend 7 12
Not allowed: the copy is reserved for another member.
> lend 7 30
Done.
> loans 30
copy-7  due 2027-01-21
```

## PostgreSQL

The PostgreSQL store is the one for an application that runs as more than one
process. The commands need no change. Turn on the `postgres` feature as well,
which re-exports the store as `eventcore::postgres`:

```toml
[dependencies]
chrono = { version = "0.4", features = ["serde"] }
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["postgres", "sqlite"] }
eventcore-types = { git = "https://github.com/jwilger/eventcore", branch = "main" }
serde = { version = "1", features = ["derive"] }
thiserror = "2"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync", "time"] }

[dev-dependencies]
eventcore-memory = { git = "https://github.com/jwilger/eventcore", branch = "main" }
eventcore-testing = { git = "https://github.com/jwilger/eventcore", branch = "main" }
tempfile = "3"
```

Opening the store goes in `src/postgres_store.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/postgres_store.rs:open_postgres}}
```

`PostgresEventStore::new` takes a connection URL of the form
`postgres://user:password@host:port/database` and builds a connection pool
of at most ten connections by default. It does not create tables. The next
line, `try_migrate`, applies the bundled migrations and skips those already
applied. This example uses the database owner on a disposable server. In
production, [apply changes as the owner](../how-to/postgres.md#when-to-run-them)
before starting the service with a restricted role.

After 3.1.0, EventCore records its migrations in `eventcore_schema_versions`,
leaving your application's SQLx ledger alone. If you already ran the tutorial
with 3.1.0, follow the [upgrade steps](../how-to/postgres.md#upgrade-a-310-database)
before reusing that database.

The upgraded schema blocks `TRUNCATE` as well as `UPDATE` and `DELETE` on
`eventcore_events`. After migration 9, the [application role](../how-to/postgres.md#give-the-application-a-restricted-role)
needs only `SELECT` and `INSERT` on that table. It still needs to update
checkpoints and snapshots.

Add the two modules to `src/lib.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_postgres}}
```

The test runs the same helpers as every other test. It needs a database, so
it reads the URL from `DATABASE_URL` and does nothing when that is not set.
It goes in `src/postgres_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/postgres_test.rs:postgres_test}}
```

With Docker installed, this starts a disposable server and runs the test
against it:

```sh
docker run --rm --detach --name library-postgres \
  --env POSTGRES_PASSWORD=postgres --publish 5432:5432 postgres:17
DATABASE_URL=postgres://postgres:postgres@localhost:5432/postgres cargo test postgres
docker stop library-postgres
```

`run_projection` is deprecated on PostgreSQL. Overlapping appends or a clock
difference between writers can make it permanently miss events, a limitation
([#67](https://github.com/jwilger/eventcore/issues/67)) that
[What `run_projection` can miss](../how-to/postgres.md#what-run_projection-can-miss-here)
explains. `eventcore::postgres` provides a second runner that closes the gap
and commits each read-model update with its checkpoint in one transaction,
which also removes the two-files problem above.
[Project transactionally in PostgreSQL](../how-to/postgres-transactional-projections.md)
shows how to move a projector to it, and
[Run on PostgreSQL](../how-to/postgres.md) covers pool configuration and
running migrations as a deployment step.

## Where to go next

The [Concepts](../concepts/streams.md) part states the behavior you have seen
precisely, starting with streams and consistency boundaries, and
[Design guidelines](../concepts/design-guidelines.md) collects the judgment
calls this tutorial made along the way. The how-to guides take single tasks in
depth: putting the desk behind [a web handler](../how-to/web-handlers.md), or
[running automations in production](../how-to/automations.md).
