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
versions in step. This guide uses the development branch after 3.1.0. Use
the same Git revision for all EventCore crates and commit `Cargo.lock`.

```toml
[dependencies]
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["postgres"] }
```

The backend uses [SQLx](https://docs.rs/sqlx/0.8) 0.8 on Tokio with rustls.
Import `Pool`, `PgPool`, `Postgres`, `Transaction`, `Error` and `MigrateError`
from `eventcore::postgres` (or `eventcore_postgres` if you depend on the
backend directly). You can name the types in the backend's public API without
adding `sqlx`. For queries or `PgPoolOptions`, add [SQLx 0.8](postgres-transactional-projections.md#dependencies)
so your code uses the same pool and transaction types.

## Connect and migrate

[`PostgresEventStore::new`][store] takes a connection URL, opens a pool with
the default settings, and returns
[`PostgresEventStoreError::ConnectionFailed`][store-error] when the server
cannot be reached. No PostgreSQL constructor runs migrations. On a fresh
schema, connect as the owner and call `try_migrate` before using the store.
For an existing 3.1.0 installation, [upgrade the ledger first](#upgrade-a-310-database).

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

`try_ping` returns `eventcore::postgres::Error` on failure, and `try_migrate`
returns `eventcore::postgres::MigrateError`. Match migration errors directly,
even when the application also enables `sqlite`. You do not need SQLx's
`migrate` feature just to name the error.

## What the migrations create

The development version embeds nine event-store migrations. Version 3.1.0
has only the first seven. Put the target schema first in `search_path` on
**every** connection, both for the migration role and for the application.
The following objects belong in that schema:

| Object | Purpose |
| --- | --- |
| `eventcore_events` | One row per event: `event_id` (a UUIDv7, the primary key), `stream_id`, `stream_version`, `event_type`, `event_data` and `metadata` as `JSONB`, and `created_at`. |
| `eventcore_events_stream_version_idx`, `eventcore_events_stream_idx` | A unique index on `(stream_id, stream_version)` and an index on `stream_id`. |
| `eventcore_version_trigger` | Before each insert, assigns the next gap-free version in the stream and raises SQLSTATE `P0001` if the stream is not at the version the writer expected. |
| `eventcore_prevent_update_trigger`, `eventcore_prevent_delete_trigger` | Raise SQLSTATE `P0002` for any `UPDATE` or `DELETE` of an event row. |
| `eventcore_prevent_truncate_trigger` | A `BEFORE TRUNCATE` statement trigger. Raises SQLSTATE `P0002` even when `eventcore_events` is empty. |
| `eventcore_subscription_versions`, with `eventcore_subscription_versions_updated_at_idx` | One row per projector name with its checkpoint. |
| `eventcore_command_state_snapshots` | Stored [command-state snapshots](../concepts/snapshots.md). |
| `eventcore_schema_versions` | EventCore's ledger of applied event-store migrations: `version`, `description`, `checksum`, `applied_at`. |

The triggers guard against accidental changes, not a table owner who can
remove them. Use a [restricted role](#give-the-application-a-restricted-role)
for the application.

Command reads deserialize `event_data` directly from PostgreSQL's JSONB
representation. If 3.1.0 rejected a stored integer such as `u128::MAX` as a
floating-point value, retry the read after upgrading. No rewrite is needed
when the exact integer is already in JSONB.

### When to run them

Run `try_migrate` as the owner on first deployment and after each upgrade,
before serving traffic. It checks the ledger against the embedded migrations
and applies only the missing ones. Your application can use SQLx migrations
in the same schema: EventCore neither creates nor writes `_sqlx_migrations`.
[Transactional projections](postgres-transactional-projections.md#the-two-sides)
have separate migrations and a separate ledger.

Concurrent calls to `try_migrate` serialize on a transaction-scoped advisory
lock. Migration transactions use `READ COMMITTED` so a waiting instance sees
its predecessor's changes, without changing the pool's default isolation.
EventCore logs before requesting the lock. A failed migration rolls
back its schema and ledger changes. PostgreSQL releases the lock on commit
or rollback, even if the connection stays in the pool.

### Upgrade a 3.1.0 database

1. Stop all old migrators, including services that migrate at startup, and
   close their pools. In 3.1.0 even `PostgresCheckpointStore::new` and
   `with_config` ran migrations. Do not mix old and new migrators. Back up
   the database, including `_sqlx_migrations`.
2. As the owner, put the existing EventCore schema first in `search_path`.
   Check that both `eventcore_events` and `_sqlx_migrations` are **in that
   schema**, not just visible farther down the path.
3. Run the new `try_migrate`. When creating `eventcore_schema_versions`,
   it adopts **only versions 1 through 7** from `_sqlx_migrations`. It copies
   successful matching entries without rerunning their DDL, then applies
   outstanding migrations. A failed legacy entry or a checksum mismatch
   aborts the upgrade. If you relied on a checkpoint constructor for setup,
   add an explicit migration step now.
4. Verify that the new ledger includes versions 8 and 9. Migration 8 blocks
   `TRUNCATE`, which 3.1.0 allowed. Migration 9 replaces
   `eventcore_assign_stream_version` so the version trigger reads the latest
   version without `SELECT ... FOR UPDATE`. Only then remove the old `UPDATE`
   grant on `eventcore_events` and [check the runtime grants](#give-the-application-a-restricted-role)
   before restarting the service.

**The old rows remain in `_sqlx_migrations`.** Leave them there unless you
want to repurpose that ledger for your application's SQLx migrator, which can
reject unknown versions. In that case, compare each legacy row's version,
description and checksum with the verified EventCore history. Manually archive
and remove **only** the confirmed EventCore rows from `_sqlx_migrations`
before running the application migrator. Never clear the table or delete by
version range alone: an application migration can have the same number.

### Give the application a restricted role

Run the migrations as the role that owns the schema, and connect the
application as a different role. For normal operation it needs these grants:

```sql
{{#include ../../../../eventcore-examples/tests/guide_backends/grants.sql:event_store}}
```

After migration 9 the application needs only `SELECT` and `INSERT` on
`eventcore_events`. EventCore takes a transaction-scoped advisory lock per
stream before checking versions. The unique index on
`(stream_id, stream_version)` also prevents two inserts from claiming the
same version.

Revoke `UPDATE`, `DELETE` and `TRUNCATE` on **`eventcore_events`** from the
application role. Check inherited privileges too. Keep `UPDATE` on the
checkpoint and snapshot tables: the store overwrites those rows.

The role also needs `USAGE` on the schema, granted by default on `public`.
[Transactional projections](postgres-transactional-projections.md#the-two-sides)
add tables and grants of their own.

If the service calls `try_migrate` at startup, grant it `SELECT` on the
event-store ledger as well. On a current schema, `USAGE` and this grant
suffice for the migration check, without `CREATE`:

```sql
{{#include ../../../../eventcore-examples/tests/guide_backends/grants.sql:event_store_startup}}
```

This is optional if only the deploy step calls `try_migrate`. If a migration
is pending, run it as the owner rather than broadening the service's grants.

## Configure the pool

[`PostgresConfig`][config] holds the three pool settings the store exposes:
`max_connections` (default 10), `acquire_timeout` (30 seconds), which is how
long an operation waits for a free connection before it fails, and
`idle_timeout` (10 minutes).

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres.rs:with_config}}
```

To share a pool with your own queries, pass a `PgPool` (an alias for
`Pool<Postgres>`) to `from_pool`. The example uses
`sqlx::postgres::PgPoolOptions` from the direct SQLx dependency. This also
lets you configure settings beyond those in `PostgresConfig`:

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
to preserve the checks and session-bound writes. `PostgresEventStore` always
returns `Some` from `save_checkpoint_on_session`, even if the write failed.
It accepts only a guard acquired for that name by the same store or one of its
clones. A standalone coordinator or another store, even one built from the
same pool, cannot supply that guard. The standalone coordinator rejects
session checkpoint writes with `Some(Err(...))`: it cannot verify which
checkpoint store to use. Do not pair it with a separate pooled checkpoint
writer for `run_projection`. Use the combined `PostgresEventStore`.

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
that calls those traits directly. Like `PostgresEventStore`, the checkpoint
store only opens or accepts a pool. Its explicit `try_migrate` and `migrate`
apply **all** event-store migrations, not just the checkpoint table. If the
event store has already migrated the same schema, you need not do it again.

### What `run_projection` can miss here

`run_projection` orders events by `event_id`, a UUIDv7 that the store
generates before the transaction commits. Appends to disjoint streams can
overlap even in one process. If A gets its IDs before B but commits after B,
the projector can checkpoint B while A is still invisible. When A commits,
its events sort behind the checkpoint and the projector silently skips them.
Stopping the writers does not repair that checkpoint.

Appends sharing a stream take the same lock before generating IDs, but the
lock cannot synchronize writers' clocks. Even sequential writes can land
out of order if the second writer's clock runs behind the first writer's.
A fresh UUID-ordered scan can then return version 2 before version 1.
`read_stream` still reads by version.
[Replaying with `from_beginning()`](projections-in-production.md#rebuild-in-place)
skips the legacy checkpoint load but does not change UUID order or reset
transactional progress.

The startup warning does not detect missed events ([#67]). By contrast,
a selected event that fails to decode [stops the run](projections-in-production.md#when-the-event-cannot-be-decoded)
by default, before the checkpoint advances past it.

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

When the store wraps a SQLx failure in `EventStoreError::StoreFailure`,
it keeps the `eventcore::postgres::Error` as the source. To diagnose an insert failure,
follow the [source chain](observability.md#diagnose-a-store-failure),
downcast the cause with `downcast_ref::<eventcore::postgres::Error>()` and check
`as_database_error()` for a SQLSTATE and constraint name. The store also
logs the error through `tracing` at ERROR as `[postgres.database_error]`.
Keep both diagnostics private.

| What you see | Cause | What to do |
| --- | --- | --- |
| `PostgresEventStoreError::ConnectionFailed` from a constructor | The server is unreachable, the URL is wrong, or authentication failed. The source error carries SQLx's detail. | Fail startup, or retry with a delay. |
| `try_migrate` reports a table exists without `eventcore_events` | Other EventCore tables are present but the event log is missing. | Check `search_path`. If the restore was incomplete, restore the log and its dependent tables from a consistent backup; do not create a blank log. |
| `try_migrate` returns `MigrateError::Dirty` | A legacy version is marked unsuccessful in `_sqlx_migrations`. | Investigate the failed migration and reconcile the schema with its history before retrying the upgrade. |
| `try_migrate` returns `MigrateError::VersionMissing` | `eventcore_schema_versions` lists a migration this build does not know, for example after a downgrade. | Check the target schema and use a compatible EventCore version. |
| `try_migrate` returns `MigrateError::VersionMismatch` | A recorded checksum differs from the embedded migration. | Check the deployment and migration history against your backup. Do not overwrite a checksum to force the check to pass. |
| A migration fails with "permission denied" | The role lacks schema or ledger access, or the schema needs changes. | Check `search_path` and the [startup grants](#give-the-application-a-restricted-role). Apply pending migrations as the owner. |
| `CommandError::EventStoreError` wrapping `StoreFailure` | Any other database error: pool timeout, lost connection, missing table, insufficient privilege, disk full. | `execute` does not retry these. Inspect the source or the logged error. |
| The same on event insert, with "permission denied" (SQLSTATE `42501`) | A grant is missing or the version function still requires `UPDATE` because migration 9 has not run. | Verify migration 9, then check the [runtime grants](#give-the-application-a-restricted-role), including [delivery tables](postgres-transactional-projections.md#the-two-sides) if installed. Do not grant `UPDATE` on the event log. |
| The same on every command, right after deployment | The migrations have not run. The log says `relation "eventcore_events" does not exist`. | Run `try_migrate`. |
| `StoreFailure` on insert with SQLSTATE `23505` or `P0001` | A unique index or trigger rejected an event. Unlike 3.1.0, the store does not infer a conflict from the code alone. | Check the constraint or trigger in `[postgres.database_error]`. `execute` does not retry a `StoreFailure`. |
| `CommandError::ConcurrencyError` | Another writer changed a registered stream on every attempt. If the version trigger or stream-version index rejects an insert, the store rolls back and verifies the mismatch before reporting a conflict. | Check `stream`, `expected` and `actual` in `[postgres.version_conflict]` and review which commands write that stream. |
| `ProjectionError::LeadershipBusy` | Another session holds the lock. | Try again later. |
| `ProjectionError::CoordinationFailed` | The pool was exhausted or the lock request failed. | Inspect the source, connectivity and pool size. |
| `ProjectionError::LeadershipLost` | The leadership session failed a check during the run. | Inspect the source and restore connectivity. Expect possible replay when a runner takes over. |
| Commands time out while projectors run | Projectors hold their leadership connections and the pool is exhausted. | Raise `max_connections` or give projectors their own pool. |
| SQLSTATE `42501` from your own `UPDATE`, `DELETE` or `TRUNCATE` on `eventcore_events` | PostgreSQL refused the restricted role before a trigger ran. | Keep the restriction. Correct mistakes by appending events. |
| SQLSTATE `P0002` from the same operations | The role had permission, but an append-only trigger rejected the row change or `TRUNCATE` statement. | Leave the trigger in place and check the role's grants. |

Version conflicts that `execute` resolves by retrying appear only in logs
and metrics, as [Observe execution](observability.md) shows.

[store]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/struct.PostgresEventStore.html
[store-error]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/enum.PostgresEventStoreError.html
[config]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/struct.PostgresConfig.html
[run-projection]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[#67]: https://github.com/jwilger/eventcore/issues/67
