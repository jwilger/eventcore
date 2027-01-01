# Run on PostgreSQL

This guide takes commands that already run on another store and runs them on
PostgreSQL: it creates and maintains the schema, gives the application a
restricted role, sizes the connection pool, runs projections with one leader
across processes, and lists the failures this backend produces. You need a
PostgreSQL server and a Tokio runtime; the tutorial's
[A durable store](../tutorial/08-durable-store.md) step supplies the
commands.

## Enable the backend

The backend lives in the `eventcore-postgres` crate. The `postgres` feature of
`eventcore` re-exports it as `eventcore::postgres`, which keeps the two
versions in step.

```toml
[dependencies]
eventcore = { version = "3.1", features = ["postgres"] }
```

The backend talks to the server through [SQLx](https://docs.rs/sqlx) 0.8 on
Tokio with rustls. SQLx types appear in its API and are not re-exported
([#85]), so add `sqlx` as a dependency of your own if you build the
connection pool yourself or name SQLx's error types.

## Connect and migrate

[`PostgresEventStore::new`][store] takes a connection URL, opens a pool with
the default settings, and returns
[`PostgresEventStoreError::ConnectionFailed`][store-error] when the server
cannot be reached. Connecting does not touch the schema; `try_migrate` does.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres.rs:connect}}
```

The store is `Clone`, and a clone shares the pool. Create one at startup and
hand clones, or references, to whatever executes commands.

`try_ping` runs `SELECT 1` through the pool, which suits a readiness probe
but does not show that the migrations have run or that the role may write.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres.rs:ping}}
```

`migrate()` and `ping()` call the `try_` variants and panic on an error.

`try_migrate` returns `sqlx::migrate::MigrateError`, which propagates with
`?` into a boxed error as it is. Naming the type requires `sqlx` with its
`migrate` feature, and that does not resolve in a build that also enables
EventCore's `sqlite` feature, because both then link a native SQLite
library. Such a build cannot match on the error's variants ([#85]).

## What the migrations create

EventCore embeds seven migrations and applies them with SQLx's migrator. They
create these objects in the schema that is first on the connection's
`search_path`.

| Object | Purpose |
| --- | --- |
| `eventcore_events` | One row per event: `event_id` (a UUIDv7, the primary key), `stream_id`, `stream_version`, `event_type`, `event_data` and `metadata` as `JSONB`, and `created_at`. |
| `eventcore_events_stream_version_idx`, `eventcore_events_stream_idx` | A unique index on `(stream_id, stream_version)` and an index on `stream_id`. |
| `eventcore_version_trigger` | Before each insert, assigns the next gap-free version in the stream and raises SQLSTATE `P0001` if the stream is not at the version the writer expected. |
| `eventcore_prevent_update_trigger`, `eventcore_prevent_delete_trigger` | Raise SQLSTATE `P0002` for any `UPDATE` or `DELETE` of an event row. |
| `eventcore_subscription_versions`, with `eventcore_subscription_versions_updated_at_idx` | One row per projector name with its checkpoint. |
| `eventcore_command_state_snapshots` | Stored [command-state snapshots](../concepts/snapshots.md). |
| `_sqlx_migrations` | SQLx's ledger of applied migrations. |

> **Warning:** The triggers do not stop `TRUNCATE`, a known defect ([#79]).
> A role that owns the table or holds the `TRUNCATE` privilege can empty
> `eventcore_events` in one statement. Privileges are the only protection:
> connect the application with the
> [restricted role](#give-the-application-a-restricted-role).

Command reads deserialize `event_data` directly from PostgreSQL's JSONB
representation. If 3.1.0 rejected a stored integer such as `u128::MAX` as a
floating-point value, retry the read after upgrading. No rewrite is needed
when the exact integer is already in JSONB.

### When to run them

`try_migrate` is idempotent: SQLx takes an advisory lock, compares the ledger
with the embedded migrations, and applies only the missing ones. Calling it
from every instance at startup is therefore safe when the application
connects as the role that owns the schema. With a restricted role, run the
migrations from a separate deploy step under the owning role and leave the
call out of the service. A new EventCore release may add migrations, so run
`try_migrate` after every upgrade, before the new code serves traffic.

> **Warning:** EventCore's migrator cannot share the `_sqlx_migrations` table
> with another SQLx migrator, a known defect ([#86]). SQLx refuses to run
> when the ledger contains a version it does not know, so a row written by
> your application's own `sqlx::migrate!` makes `try_migrate` fail, and
> EventCore's rows do the same to your migrator. Give EventCore a database or
> a schema of its own, selected through the connection's `search_path`, or
> manage your application's schema with a tool that keeps a different ledger.

### Give the application a restricted role

Run the migrations as the role that owns the schema, and connect the
application as a different role that holds these privileges and no others.

```sql
{{#include ../../../../eventcore-examples/tests/guide_backends/grants.sql:event_store}}
```

Event inserts need `UPDATE` on `eventcore_events` although they update nothing, a
known defect ([#106]). The version trigger locks the newest row of the stream
with `SELECT ... FOR UPDATE`, which PostgreSQL allows only to a role that may
update the table, so with `SELECT` and `INSERT` alone every event insert fails
with `StoreFailure`. An empty append checks versions without firing the trigger.
The update trigger still refuses every actual `UPDATE`, and
withholding `DELETE` and `TRUNCATE` closes the gap the triggers leave. The
other two tables hold checkpoints and snapshots, which the store inserts and
overwrites.

In the `public` schema of a default installation nothing else needs a grant.
In a schema of your own, grant `USAGE` on it as well.
[Transactional projections](postgres-transactional-projections.md#the-two-sides)
add tables and grants of their own. A role like this cannot run
`try_migrate`, which needs the right to create tables even when there is
nothing left to apply ([#143](https://github.com/jwilger/eventcore/issues/143)). Do not leave the call in a service
that connects as such a role: after the failure its pool keeps SQLx's
advisory lock, and every other migration of that database waits until that
pool is closed ([#142](https://github.com/jwilger/eventcore/issues/142)).

## Configure the pool

[`PostgresConfig`][config] holds the three pool settings the store exposes:
`max_connections` (default 10), `acquire_timeout` (30 seconds), which is how
long an operation waits for a free connection before it fails, and
`idle_timeout` (10 minutes).

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres.rs:with_config}}
```

For anything else SQLx can configure, build the pool yourself and pass it to
`from_pool`. This is also how you share one pool between EventCore and your
own queries.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres.rs:from_pool}}
```

### Size it for what holds connections

A stream read holds a connection for one query. An append holds one for a
short transaction that takes an advisory lock for each stream in the
command's
[consistency boundary](../concepts/streams.md#the-consistency-boundary),
checks the versions, inserts the events and commits. Commands on the same
stream therefore wait for each other inside the server, each holding a
connection.

A running projector holds more. Its leadership is a session-scoped advisory
lock, which PostgreSQL ties to the connection that took it, so the store
keeps one connection out of the pool for as long as the projection runs, in
addition to the connections the legacy runner borrows to load the checkpoint
and read events. It saves checkpoints on the connection that owns the lock.

Size `max_connections` as the number of projectors the process runs, plus
the number of commands you want in flight at once, plus headroom for
projector polling. With the default of ten and six continuous projectors,
four connections remain for everything else. When the pool is empty,
operations wait for `acquire_timeout` and then fail, so a timeout of a few
seconds gives clearer failures under load than the default. A second
`PostgresEventStore` with its own pool for projectors keeps a projection
backlog from starving command traffic.

> **Warning:** Session-scoped advisory locks need a real session. A
> connection pooler in transaction mode, such as PgBouncer with
> `pool_mode = transaction`, hands each transaction to an arbitrary server
> connection, so a projector's leadership lock is neither reliably held nor
> reliably released. Connect projector runners directly to PostgreSQL or
> through a pooler in session mode. EventCore's tests do not cover command
> traffic through a transaction-mode pooler either.

EventCore's advisory locks all use single-`bigint` keys. If your application
takes advisory locks of its own in the same database, use the two-integer
form, which has a separate key space and cannot collide with them.

## Run projections

Use [transactional projections](postgres-transactional-projections.md) on
PostgreSQL. [`run_projection`][run-projection] is **deprecated on this backend**:
it can miss events permanently, so even at-least-once delivery is not guaranteed.
[Moving an existing projector](postgres-transactional-projections.md#move-from-run_projection)
requires replay, not copying the checkpoint.

For existing applications, the legacy call below still takes the store itself.
It emits a `WARN` at startup. Batch mode reads pages of up to 1,000 events
until it sees an empty page. With sustained writes that may never happen.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres.rs:projection}}
```

The checkpoint is a row in `eventcore_subscription_versions` keyed by the
projector's name. A legacy runner that finds the name locked returns
`ProjectionError::LeadershipBusy { projector }` without waiting for the holder.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres.rs:leadership}}
```

Only `LeadershipBusy` belongs in the
[standby loop](projections-in-production.md#run-more-than-one-instance).
If no connection becomes available within `acquire_timeout`, or the lock
query fails, the runner returns `ProjectionError::CoordinationFailed` with
the coordinator error as its source. Report that failure.

If the leader crashes, PostgreSQL releases the lock
when it ends the dead session, which after a network partition depends on the
server's TCP keepalive settings.

### Projector leadership

`PostgresEventStore` and `PostgresProjectorCoordinator` use the same session
advisory lock as the transactional runner and its reset operations. The
single `bigint` key is the 64-bit FNV-1a hash of the UTF-8 string formed by
prefixing the projector name with `eventcore:transactional-projection:`.
Same-name runners exclude one another only in the same database. The
transactional runner locks its **destination**, so sharing just the event
source is not enough. Use a direct connection or a
[session-mode pooler](#size-it-for-what-holds-connections).

The lock prevents a second acquisition only while the owning session lives.
With `PostgresEventStore`, `run_projection` pings that session after each
checkpoint load or save, page read and sleep, before resuming the pipeline.
That includes before applying the next event and before retrying work. If
the ping fails, the run stops with `ProjectionError::LeadershipLost`. Every
checkpoint write, including a retry, uses the lock-owning session. A runner
that loses it cannot advance the checkpoint through a fresh connection.

A ping does not make `apply` atomic with the checkpoint. The session can
end just after a successful check. A callback can still run while a new
leader takes over, and an external effect can succeed without its position
being saved. Make updates safe to replay and deduplicate external effects.
For atomic read-model changes and progress, use the
[transactional runner](postgres-transactional-projections.md).

**Stop all old legacy runners before upgrading.** In 3.1.0 they hashed the
name without the prefix, so an old and a new runner could both take
leadership. Older runners also saved checkpoints on other connections and
could continue after losing the session. If you wrap `PostgresEventStore`,
[forward the coordinator hooks](custom-backend.md#implement-projectorcoordinator)
to preserve the checks and session-bound writes. `save_checkpoint_as_leader`
accepts only a guard acquired for that name by the same store or one of its
clones. A standalone coordinator or another store, even one built from the
same pool, cannot supply that guard.

The transactional key has not changed. Sharing a lock does not
share progress: [switching runners still requires replay](postgres-transactional-projections.md#move-from-run_projection).

After acquiring leadership, `run_projection` awaits release before returning
success or failure, even on a current-thread Tokio runtime. If you acquired
the guard yourself, call `guard.release().await` to unlock explicitly and
close its connection. A release error goes to the caller of
`CoordinationGuard::release`; `run_projection` [logs a warning](observability.md#projections)
and returns the original result.

Cancelling the run or simply dropping the guard discards the connection
synchronously instead of returning it to the pool. The guard spawns no
unlock task and is safe to drop even when no Tokio runtime is running.
PostgreSQL may not notice the disconnect immediately, so a standby may have
to retry.

`PostgresCheckpointStore` and `PostgresProjectorCoordinator` exist for code
that calls those traits directly. Build the checkpoint store with
`from_pool`: its `new` and `with_config` apply every event-store migration as
a side effect ([#90]).

### What `run_projection` can miss here

`run_projection` orders events by `event_id`, a UUIDv7 that the store
generates before the transaction commits. With concurrent writers, a
transaction that generates its identifiers early and commits late can land
behind a checkpoint that has already moved past it, and the projector never
sees its events. Even sequential writes to one stream can do this when the
second writer's clock runs behind the first writer's. A fresh UUID-ordered
scan can then return version 2 before version 1. `read_stream` still reads
by version. The startup warning is not a detector for missed events ([#67]);
[Projections](../concepts/projections.md#ordering-and-the-postgresql-caveat)
describes the window. This differs from a selected event that fails to
decode: by default, that [stops the run](projections-in-production.md#when-the-event-cannot-be-decoded)
before the checkpoint advances past it.

If a read model must not miss an event, project it with
[transactional projections](postgres-transactional-projections.md), which
read from a delivery sequence assigned in commit order.

## PostgreSQL versions

EventCore's continuous integration runs the backend's tests, including the
contract suite, against PostgreSQL 17 and no other version. The repository's
`docker-compose.yml` starts that version for local work, on port 5433 with
user, password and database all `postgres`:

```text
postgres://postgres:postgres@localhost:5433/postgres
```

The schema uses `hashtextextended`, which PostgreSQL has had since version
11. To deploy on a version other than 17, run the
[contract suite](custom-backend.md#prove-it-with-the-contract-suite) against
it first; the macro accepts a `PostgresEventStore` as readily as a store of
your own.

## Failure modes

`EventStoreError::StoreFailure` names the operation and drops the database
error ([#95]). The store logs that error through `tracing` at error level
as `[postgres.database_error]`, so look in your application's log first and
the server's log second.

| What you see | Cause | What to do |
| --- | --- | --- |
| `PostgresEventStoreError::ConnectionFailed` from a constructor | The server is unreachable, the URL is wrong, or authentication failed. The source error carries SQLx's detail. | Fail startup, or retry with a delay. |
| `try_migrate` fails, naming a migration version that is missing from the resolved migrations | The `_sqlx_migrations` ledger holds a row this EventCore version does not know: a shared ledger ([#86]), or a database migrated by a newer EventCore. | Separate the ledgers, or upgrade the application. |
| `try_migrate` fails with "permission denied for schema" | The role may not create tables. | Migrate as the owning role. |
| `CommandError::EventStoreError` wrapping `StoreFailure` | Any other database error: pool timeout, lost connection, missing table, insufficient privilege, disk full. | `execute` does not retry these. Read the logged error. |
| The same on every event insert, with "permission denied for table" in the log | The role lacks a grant, most often `UPDATE` on `eventcore_events` ([#106]). | Grant it, as [described above](#give-the-application-a-restricted-role). |
| The same on every command, right after deployment | The migrations have not run. The log says `relation "eventcore_events" does not exist`. | Run `try_migrate`. |
| `CommandError::ConcurrencyError` on every execution of a command | A trigger or unique index of your own on `eventcore_events` refused the row. The store reports every SQLSTATE `23505` and `P0001` as `VersionConflict`, which `execute` retries until the policy is exhausted, a known defect ([#105]). | Read the `error` field of the logged `[postgres.version_conflict]` warning, which holds the database's message. |
| `ProjectionError::LeadershipBusy` | Another session holds the lock. | Try again later. |
| `ProjectionError::CoordinationFailed` | The pool was exhausted or the lock request failed. | Inspect the source, connectivity and pool size. |
| `ProjectionError::LeadershipLost` | The leadership session failed a check during the run. | Inspect the source and restore connectivity. Expect possible replay when a runner takes over. |
| Commands time out while projectors run | Projectors hold their leadership connections and the pool is exhausted. | Raise `max_connections` or give projectors their own pool. |
| SQLSTATE `P0002` from your own SQL | Something tried to `UPDATE` or `DELETE` an event. | Record a compensating event instead. |

Version conflicts that `execute` resolves by retrying appear only in logs
and metrics, as [Observe execution](observability.md) shows.

[store]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/struct.PostgresEventStore.html
[store-error]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/enum.PostgresEventStoreError.html
[config]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/struct.PostgresConfig.html
[run-projection]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[#67]: https://github.com/jwilger/eventcore/issues/67
[#79]: https://github.com/jwilger/eventcore/issues/79
[#85]: https://github.com/jwilger/eventcore/issues/85
[#86]: https://github.com/jwilger/eventcore/issues/86
[#90]: https://github.com/jwilger/eventcore/issues/90
[#95]: https://github.com/jwilger/eventcore/issues/95
[#105]: https://github.com/jwilger/eventcore/issues/105
[#106]: https://github.com/jwilger/eventcore/issues/106
