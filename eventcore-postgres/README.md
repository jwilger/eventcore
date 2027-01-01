# eventcore-postgres

`eventcore-postgres` is the PostgreSQL backend for
[EventCore](https://github.com/jwilger/eventcore), a Rust event-sourcing
library. It provides an event store, a checkpoint store for projectors, a
projector coordinator built on advisory locks, and a projection runner that
commits each read-model change in the same transaction as the projector's
progress.

Choose this backend for a service that runs as more than one process.
Commands on different streams commit concurrently, commands on the same
stream queue inside the server, and only one session at a time holds the
lock for a given projector. Installing the transactional projection source changes the first
of these: every append then queues briefly on one shared row.
[Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md)
compares it with the other stores.

## Depending on it

Most applications do not name this crate. They enable the `postgres` feature
of `eventcore`, which re-exports the whole crate as `eventcore::postgres` and
keeps the two versions in step:

```toml
[dependencies]
eventcore = { version = "3.1", features = ["postgres"] }
```

Depend on `eventcore-postgres` directly only in a crate that has no use for
the rest of `eventcore`, such as a binary whose one job is to run the
migrations. The items are the same under either path. The crate defines no
Cargo features.

The backend uses [SQLx](https://docs.rs/sqlx) 0.8 on Tokio with rustls.
On `main` since 3.1.0, both paths re-export `Pool`, `PgPool`, `Postgres`,
`Transaction`, `Error` and `MigrateError`. You can name a pool or match a
startup error without depending on SQLx directly. Add `sqlx` 0.8 for query
functions, `PgPoolOptions`, or to name these types on 3.1.0.

## Usage

Connect, create the schema, and pass the store to `execute`:

```rust
use eventcore::postgres::PostgresEventStore;
use eventcore::{RetryPolicy, execute};

let store = PostgresEventStore::new("postgres://user:password@localhost:5432/library").await?;
store.try_migrate().await?;

execute(&store, command, RetryPolicy::new()).await?;
```

`try_migrate` applies EventCore's embedded migrations and is idempotent, so
run it after every EventCore upgrade, before the new code serves traffic.
`try_ping` runs `SELECT 1` through the pool and suits a readiness probe.
`migrate()` and `ping()` are the same operations, and panic on an error. The
store is `Clone`, and a clone shares the pool.

**`eventcore::run_projection` is deprecated on PostgreSQL.** Its UUID
checkpoint in `eventcore_subscription_versions` can permanently miss events
when writes overlap or writers' clocks differ, even on one stream. It warns
at startup, not when an event is missed. Use [transactional projections](#transactional-projections)
and [replay into an empty model](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md#move-from-run_projection)
instead of copying a legacy checkpoint.

Stop legacy 3.1.0 runners before upgrading: they use a different advisory
lock. Both runners now exclude each other for a given projector name when
legacy coordination uses the transactional **destination** database and
the leader session is alive. The legacy runner checks that session after
reads, checkpoint operations and sleeps, and writes checkpoints only on it.
`LeadershipLost` stops the run, but cannot undo a callback's external effects.
On startup, retry `LeadershipBusy` as a standby; `CoordinationFailed` is an
operational error, not evidence of another leader.
Use direct connections or session pooling. Checkpoints remain independent.
If you acquire leadership yourself, await `guard.release()` for a confirmed
handoff. Dropping the guard closes the session; a successor may have to
retry until PostgreSQL notices the disconnect.

## Configuration

`PostgresEventStore::with_config` takes a `PostgresConfig` with the three pool
settings the store exposes:

| Field             | Default    | Meaning                                                           |
| ----------------- | ---------- | ----------------------------------------------------------------- |
| `max_connections` | 10         | Size of the connection pool                                       |
| `acquire_timeout` | 30 seconds | How long an operation waits for a free connection before it fails |
| `idle_timeout`    | 10 minutes | How long an unused connection stays open                          |

For anything else SQLx can configure, or to share one pool with your own
queries, build the pool yourself and pass it to
`PostgresEventStore::from_pool`.

## What to know before you deploy

- EventCore uses `eventcore_schema_versions` for event-store migrations and
  `eventcore_projection_schema_versions` for projections. Your application's
  SQLx migrations can use the same schema. On a current schema, startup
  checks need schema `USAGE` and `SELECT` on the corresponding ledger, not
  `CREATE`. Transaction-scoped advisory locks release on rollback as well as
  commit.
- **Upgrading from 3.1.0:** `PostgresCheckpointStore::new` and `with_config`
  no longer migrate. Call `try_migrate` explicitly on either store as the
  owner before serving traffic. Stop old migrators and back up first. In the
  schema containing `eventcore_events`, EventCore adopts matching legacy
  versions 1–7 without deleting them from `_sqlx_migrations`. Follow the
  [upgrade steps](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres.md#upgrade-a-310-database)
  before reusing that ledger for application migrations.
- After migrating from 3.1.0, triggers reject `TRUNCATE` as well as updates
  and deletes of stored events. They protect against mistakes, not a table
  owner who can disable them. Give the application a non-owner role with
  only `SELECT` and `INSERT` on `eventcore_events`. Revoke any old `UPDATE`,
  `DELETE` and `TRUNCATE` grants on that table. The version trigger no longer
  takes a row lock, so appending needs no `UPDATE` privilege.

[Run on PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres.md)
gives the exact grants, explains how to size the pool, and lists the errors
this backend produces.

## Transactional projections

`run_projection` saves a projector's checkpoint separately from the
projector's own writes, so it can apply an event twice. The runner in
`eventcore::postgres::projections` removes that gap for read models kept in
PostgreSQL. `run_transactional_projection` hands a `PostgresProjector` a
transaction on the read-model database, writes the projector's new position
through the same transaction, and commits once. Each event then changes the
read model exactly once.

The guarantee covers only what the projector does through that transaction.
It excludes a call to another service, a write through a different
connection, and the optional after-commit action.

Setting it up takes a `PostgresProjectionSource` on the database that holds
the events and a `PostgresProjectionStore` on the database that holds the
read model, each with a migration of its own. The first
`PostgresProjectionSource::migrate()` holds an `ACCESS EXCLUSIVE` lock on
`eventcore_events` while it assigns a delivery position to every existing
event, which blocks every command and every read until it finishes. On a
store with data in it, rehearse the migration and run it in a maintenance
window.

[Project transactionally in PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md)
walks through the setup, a complete projector, batch and continuous runs,
error handling, and reset and replay.

## License

MIT. See the
[LICENSE](https://github.com/jwilger/eventcore/blob/main/LICENSE) file.
