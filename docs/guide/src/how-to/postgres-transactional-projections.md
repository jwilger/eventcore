# Project transactionally in PostgreSQL

The transactional runner maintains a PostgreSQL read model whose every change
commits in the same transaction as the projector's progress. This guide sets
it up, runs it as a batch job and as a long-lived task, chooses what happens
when an event cannot be applied, and rebuilds the read model. You need a
working [PostgreSQL event store](postgres.md) and an understanding of
[projections](../concepts/projections.md).

## What it guarantees

The runner in `eventcore::postgres::projections` hands your projector a
transaction on the database that holds the read model, writes the
projector's new position into the same transaction, and commits. The effect
of each successfully projected event therefore commits exactly once, even if
`apply` runs more than once. In contrast, `run_projection` can repeat an
event and, on PostgreSQL,
[miss one](postgres.md#what-run_projection-can-miss-here). Events arrive in
the order their transactions committed; the events of one command arrive by
stream ID and then stream version, which need not be the order `handle`
emitted them. A command that emits more than 1,000 events is inserted 1,000
at a time, and that ordering holds within each insert. A payload that fails to decode stops the run with an error.
[Projections](../concepts/projections.md#the-postgresql-transactional-runner)
compares the two runners.

The guarantee covers only what `apply` does through that transaction, and
so excludes a call to another service, a write through a different
connection, and an [after-commit action](#act-after-the-commit). The read
model still
[trails the event store](web-handlers.md#let-a-client-read-its-own-write).
Both the event store and the database that holds the read model must be
PostgreSQL; they may be the same database.

## Move from `run_projection`

`run_projection` is deprecated on PostgreSQL. Its UUID checkpoint can be
higher than an event that commits later, either because writes overlap or
because writers' clocks differ. **Do not translate the UUID into a delivery
position.** Even a checkpoint at the newest event cannot tell you which
earlier events were missed.

1. Schedule the [source migration](#schedule-the-source-migration) and set up
   the destination. Check the backfill order against your model's needs.
2. Port `apply` to `PostgresProjector`, using the supplied transaction for
   every read-model change. Keep non-repeatable external effects out of replay.
3. Stop all legacy instances before upgrading. The 3.1.0 legacy runner used
   an unprefixed lock key and cannot exclude the new runner. Even where the
   runners now [share a lock](#leadership-and-connections), they keep separate
   progress. Use a new projector name and empty tables, or
   [reset and replay](#reset-and-replay) an existing transactional projection.
   Do not replay over the legacy model's contents.
4. Run a batch from the beginning, check the rebuilt data, then switch reads
   to it and start continuous processing. The legacy UUID checkpoint stays
   unused. Batch catch-up covers the frontier at the start of that batch.

If the read model is outside PostgreSQL, this runner cannot commit changes
there atomically. One option is to build a PostgreSQL outbox in `apply` and
forward its rows to an idempotent consumer.

## Dependencies

The API is part of the `postgres` feature. You write the read-model SQL
with SQLx, so SQLx is a direct dependency. `tokio-util` supplies the
cancellation token of a continuous run, and `eventcore-types` supplies the
prefix and pattern types of a stream filter and the `BatchSize` argument of
`with_batch_size`, none of which `eventcore` re-exports ([#64]).

```toml
[dependencies]
eventcore = { version = "3.1", features = ["postgres"] }
eventcore-types = "3.1"
sqlx = { version = "0.8.6", default-features = false, features = ["runtime-tokio-rustls", "postgres"] }
tokio-util = "0.7"
```

The `3.1` requirement admits 3.1.0, which treats every `COMMIT` error as
indeterminate and checks for cancellation only between polls. This chapter
describes development after 3.1.0. See the
[upgrade notes](../reference/errors.md#transactionalprojectionerror) if you
match on projection errors.

Keep `sqlx` on the 0.8 line EventCore uses. The transaction your projector
receives is EventCore's `sqlx::Transaction`, and a different major version of
SQLx in your crate would not accept it ([#85]).

## The two sides

A transactional projection connects a *source* and a *destination*. The
source, [`PostgresProjectionSource`][source], reads from the database that
holds `eventcore_events`, under a `DeliverySourceId`, a name you choose for
this event log. The destination, [`PostgresProjectionStore`][store], is the
database that holds your read-model tables and one row of progress per
projector. Constructors only open or accept a pool. Each side has its own
explicit migration. Put the intended schema first in `search_path` on every
connection to that side. The source must use the event store's schema.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:setup}}
```

The example takes the steps in the order a deployment needs them:

1. Apply the event store's ordinary migrations with `try_migrate`. For a
   [3.1.0 database](postgres.md#upgrade-a-310-database), migrate the legacy
   ledger as part of this step.
2. Apply the source migration with `source.migrate()`. Read
   [the next section](#schedule-the-source-migration) before you do this on a
   database with data in it.
3. Apply the destination migration with `destination.migrate()`. It creates
   the table `eventcore_projection_progress`.
4. Create your read-model tables with whatever migration tool you use.

Both projection migrations are idempotent. Each records its component in
`eventcore_projection_schema_versions` in its own schema, separate from
`eventcore_schema_versions` and the application's SQLx ledger. Within one
database the projection migrations serialize on a transaction-scoped advisory
lock. Each call logs before requesting the lock and rolls back on failure.
A destination failure does not undo a successful source migration.

The source returns `PostgresProjectionSourceError::MigrationFailed` on
migration failure. The destination now returns
`TransactionalProjectionError::MigrationFailed { source }` rather than
`ProgressStore { source }`. Update any startup error handling accordingly.

If the application connects with the
[restricted role](postgres.md#give-the-application-a-restricted-role), run
both projection migrations from the deploy step under the role that owns the
schema, then grant the application role the following before any process
appends again. The source migration creates these tables and installs a
trigger that runs as the appending role. Every process that appends events
needs these grants, whether or not it runs a projector. Without them every
event insert fails with `StoreFailure`.

When you revoke `UPDATE` on `eventcore_events` after event-store migration 9,
keep `UPDATE` on `eventcore_projection_delivery_frontier`. The trigger moves
that frontier on each nonempty append.

```sql
{{#include ../../../../eventcore-examples/tests/guide_backends/grants.sql:projection_source}}
```

The destination database needs these, where `catalog` stands for your
read-model tables.

```sql
{{#include ../../../../eventcore-examples/tests/guide_backends/grants.sql:projection_destination}}
```

If the service repeats `source.migrate()` or `destination.migrate()` at
startup, grant `USAGE` on the schema and `SELECT` on the projection ledger
on each side it checks. If both share a schema, grant this once:

```sql
{{#include ../../../../eventcore-examples/tests/guide_backends/grants.sql:projection_startup}}
```

Together with the [event-store startup grant](postgres.md#give-the-application-a-restricted-role),
these let the service repeat all three migration calls on current schemas
without `CREATE`. They do not authorize applying pending migrations or
creating your read-model tables.

The constructors that take a URL give each side its own pool, even when both
point at the same database. A running projector pins one destination
connection for its whole life and borrows a source connection for each page
of events, so if you pass one pool to both `from_pool` constructors, give it
at least two connections for each running projector. `PostgresProjectionSource` has the
event store's three constructors. `PostgresProjectionStore` has only `new`
and `from_pool`, so build the pool yourself to change its size.

## Schedule the source migration

The source migration is the one step in this guide that can hurt a running
system. It creates the tables `eventcore_projection_delivery` and
`eventcore_projection_delivery_frontier`, assigns a delivery position to every
event already in `eventcore_events`, and installs a trigger that assigns
positions to new events, all while holding `LOCK TABLE eventcore_events IN
ACCESS EXCLUSIVE MODE`.

> **Warning:** While the source migration runs, every command and every read
> of the event store blocks, including `run_projection`. The lock request
> waits behind any transaction already using the table, and everything
> arriving after it queues behind the request. The backfill inserts one row
> per existing event. On a large store, rehearse it on a copy of production
> data, measure it, and run it in a maintenance window with the application
> stopped or with command timeouts you are prepared to see fire.

History that existed before the migration receives positions in
`(stream_id, stream_version, event_id)` order, because commit order was not
recorded for it. Old events are therefore delivered stream by stream, not
interleaved as they happened. A read model that relates events across
streams, such as one that expects `MemberJoined` on `member-12` before a
`CopyLent` naming that member on `copy-7`, must tolerate that for the
backfilled part.

After the migration, every nonempty append also locks a single row, the
delivery frontier, from its first insert until its commit. Empty appends
check stream versions without locking the frontier. That makes delivery positions
follow commit order without gaps, and it makes appends to unrelated streams,
which otherwise commit in parallel, wait for each other at that point. At a
write rate where that might matter, measure before you adopt transactional
projections.

## Write a projector

A [`PostgresProjector`][projector] names itself, says which event type it
decodes, and applies one event through a transaction the runner owns.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:projector}}
```

The `ProjectorName` is the key of the progress row and of the leadership
lock, so changing it starts a new projection from the beginning and leaves
the old row behind.

`apply` runs your SQL against `tx`. Do not commit or roll back the
transaction yourself, and do not write to the read model through another
connection. The `INSERT` in the example needs no `ON CONFLICT` clause,
because a retry starts after the failed attempt's writes have rolled back.
A rollback does not undo changes `apply` made to the projector's in-memory
state. Keep decisions in the database, or restore that state before retrying
or skipping in either [failure hook](#decide-what-happens-when-an-event-fails).

The `Event` type is decoded from the stored JSON payload. Override `decode`
if you need the envelope's event type name, stream ID or metadata to choose
how to decode. A decoding error ends the run with
`TransactionalProjectionError::Decode` and is not offered to `on_error`.
Unlike the backend-neutral `Projector`, `PostgresProjector` has no
`on_decode_error` policy for skipping a bad payload. Every later run fails
at the same event until you ship a `decode` that accepts the stored shape.
[Evolve event schemas](schema-evolution.md) shows how to keep old payloads
readable.

### Choose which events arrive

A [`ProjectionSelection`][selection] tells the source which events to deliver.
It has an identifier, a stream filter (`All`, a `Prefix` or a glob `Pattern`)
and a non-empty list of event type names without duplicates, the values your
events return from `Event::event_type_name`. List any previous names
explicitly: this selection does not consult `Event::PREVIOUS_EVENT_TYPE_NAMES`.
A prefix is literal and case-sensitive, just as in `read_events` and
`read_event_results`. All three use `StreamPattern::matches` semantics:
`[!0]` excludes `0`, `[^0]` selects `^` or `0`, and `**/x` includes `x`.

> **Upgrading from 3.1.0:** Earlier PostgreSQL filters could select the wrong
> streams for character classes and `**` ([#144](https://github.com/jwilger/eventcore/issues/144)).
> If that affected your selection, [change its identifier and rebuild](#change-a-selection).
> Keeping the old progress cannot repair a partially populated read model.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:selection}}
```

The selection's identifier is stored with the progress. A projector that
finds progress recorded under a different selection or source identifier
fails with `SelectionIdentityMismatch` or `SourceIdentityMismatch` instead of
continuing from a position that meant something else. The check compares
only identifiers, so when you change the filter or the type list, change the
identifier yourself (the example's `-v1` suffix is there for that) and follow
[Change a selection](#change-a-selection).

## Run in batch mode

[`run_transactional_projection`][run] in its default configuration captures
the source's current high-water mark, applies every selected event up to it,
and returns. Later writes wait for the next run. This fixed end point suits
a scheduled job or one-off backfill on a busy store. The backend-neutral
`run_projection` also drains multiple pages, but stops only on an empty
page, so sustained writes can keep it running indefinitely.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:run_batch}}
```

In the example the store holds four events, two of them on the `copy-`
stream the selection asks for.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:outcome}}
```

`processed` counts events whose effect was committed and `skipped` counts
events passed over by an error decision. `through` is the high-water mark of
the whole source at the start of the run, which is why it is 4 while the
stored progress is 3, the position of the last event this projector selected.
Progress moves only when a selected event is committed or skipped.

## Run continuously

Calling `continuous` with a cancellation token turns the run into a loop:
drain to the high-water mark, sleep for the poll interval, capture a new
mark, and repeat until the token is cancelled.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:run_continuous}}
```

The poll interval, one second unless you change it, bounds how stale the
read model is when the system is otherwise idle. The event store sends no
notification, and each poll costs two small queries on the source pool.
[Configuration and defaults](../reference/configuration.md#postgresprojectionconfig)
lists every setting.

To stop, cancel the token and wait for the task.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:shutdown}}
```

The runner checks the token between events, even within a page, and between
pages. Cancellation also wakes it while it waits to poll or retry. You need
not wait for the backlog to drain or the retry delay to expire. Allow time
for SQL, the current transaction and its after-commit action to finish:
cancellation interrupts none of them.

`ProjectionRunOutcome::Cancelled { processed, skipped }` counts only committed
applications and skips. If you cancel during a retry delay, the failed attempt
counts as neither. The next run resumes from stored progress and tries that
event again.

## Decide what happens when an event fails

When `apply` returns an error, the runner asks `on_error` what to do and
rolls the transaction back. The default answer is `Fatal`. The catalog
projector asks to retry two transient PostgreSQL errors:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:on_error}}
```

A statement can succeed and PostgreSQL can still reject `COMMIT`, for
example when it checks a deferred unique constraint. If PostgreSQL confirms
that the transaction did not commit, the runner calls `on_commit_error`.
Like `on_error`, it returns a `ProjectionFailureDecision`, but its argument
is always `ProjectionFailureContext<'_, sqlx::Error>`.

When `Self::Error` is `sqlx::Error`, the default `on_commit_error` forwards
the failure to `on_error`. So the catalog projector asks to retry a
serialization failure (`40001`) whether it occurs in `apply` or at `COMMIT`.
For any other error type, even one that wraps `sqlx::Error`, the default is
`Fatal`. Override `on_commit_error` to choose a different policy.

| Decision | What the runner does | When it fits |
| --- | --- | --- |
| `Retry` | Waits according to the retry policy and applies the event again in a new transaction. When the policy's retries are used up, ends the run with `RetryExhausted`. | Failures that pass by themselves: serialization failures, deadlocks. |
| `Skip` | Commits only progress in a new transaction, then counts the event in `skipped`. | An event you have inspected and decided the read model can do without. |
| `Stop` | Ends the run with `Ok(ProjectionRunOutcome::Stopped { .. })`. Progress stays before the event. | An orderly pause, for example to let an operator look. |
| `Fatal` | Ends the run with `Application` for a failed `apply` or `CommitRejected` for a rejected commit. Progress stays before the event. | Everything you did not anticipate. |

Both hooks receive the error, delivery position and one-based attempt number.
They share one retry budget per event. With one retry, if `apply` fails on
attempt 1 and PostgreSQL rejects `COMMIT` on attempt 2, a second `Retry`
ends the run with `RetryExhausted { attempts: 2, .. }`.

> **Warning:** The default policy allows **zero retries**. The first `Retry`
> ends the run with `RetryExhausted` after one attempt. The diagnostic says
> that zero retries were configured. To enable retries, use `with_retry_policy`
> as in the [continuous example](#run-continuously): three retries, starting
> at 100 milliseconds, doubling, capped at five seconds.

If PostgreSQL rejects the commit of the skip itself, the runner returns
`TransactionalProjectionError::CommitRejected { position, source }` directly.
It does not ask either hook again or advance progress. A **committed** skip
is permanent short of a reset. After `Stop` or `Fatal`, the next run
begins at the same event, so a failure that is not transient blocks the
projection until you change the projector or the data. Alert on the returned
error instead of restarting in a tight loop;
[Run projections in production](projections-in-production.md#supervise-the-task)
covers supervision.

## Act after the commit

Invalidating a cache, waking a websocket or publishing to a queue inside
`apply` risks announcing a change that then rolls back. `apply` therefore
returns a value implementing [`AfterCommit`][after-commit], which the runner
executes once the database has acknowledged the commit. The runner discards
the action if the commit is rejected or its outcome is unknown. A skip never
runs it. A projector with nothing to do afterwards sets
`type AfterCommit = NoopAfterCommit`.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:after_commit}}
```

> **Warning:** An after-commit action runs at most once. If it fails, the run
> ends with `AfterCommitFailed`, which carries the committed position, and the
> progress has already moved past the event. If the process dies between the
> commit and the action, the action never runs. The next run repeats neither.
> Use after-commit actions only for notifications that may be lost. For work
> that must happen, insert a row into an outbox table inside `apply`, where
> it commits with the read model, and let a separate worker deliver it.

## Leadership and connections

One runner at a time may project under a given name in a destination
database. The runner holds a session advisory lock on one connection from
the destination pool and runs every read-model transaction on that connection.
Losing that session loses both the lock and the ability to write.
A failed `BEGIN` or rollback reports `LeadershipLost`; a lost commit
acknowledgement reports `CommitIndeterminate`.

After a clean rollback the runner or reset waits for lock release before
returning, so you can correct a selection mismatch and try again immediately.
If only the final unlock or connection close fails, the runner logs a warning
and returns the original result, including any counts. Do not replay a
completed batch because of that warning. A broken connection is discarded;
PostgreSQL may take time to notice the disconnect and release its lock.

A competing transactional runner for the same name gets
`TransactionalProjectionError::LeadershipBusy` at once, so instances that
lose need a
[standby loop](projections-in-production.md#run-more-than-one-instance), as
with `run_projection`. A runner that finds the destination pool empty waits
for the pool's acquire timeout and then fails with `LeadershipLost`.

Size the destination pool for one pinned connection per running projector,
plus your own queries on that pool, and connect it directly or through a
pooler in session mode, as for
[`run_projection`](postgres.md#size-it-for-what-holds-connections).

The runner and both reset operations use the [same advisory key](postgres.md#projector-leadership)
as `PostgresEventStore` and `PostgresProjectorCoordinator`. A legacy runner
holding the same name in the destination database blocks a transactional run
(`LeadershipBusy`) or reset (`ProjectionResetError::Busy`). Sharing only the
source database does not coordinate them.

## Monitor progress

`destination.progress(&name)` returns the projector's stored source
identifier, selection identifier and delivery position. When both sides
share a database, one query gives the distance between that position and the
newest event:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:lag_query}}
```

The number counts every event in the source, so a projector that is caught
up shows a lag above zero whenever the newest events are ones it does not
select. Alert on a lag that keeps growing, and on a run that ends with an
error.

## Reset and replay

To rebuild a read model, for example after changing its schema, implement
[`PostgresProjectionReset`][reset] with the statements that empty it.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:reset}}
```

[`reset_and_replay_transactional_projection`][reset-and-replay] acquires
leadership, runs your reset and deletes the progress row in one transaction,
and then runs the projector from the first event without releasing leadership
in between, so no other runner using that name and lock in the destination
can project into the half-empty tables.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:reset_and_replay}}
```

The configuration you pass decides how the replay ends: without `continuous`
the call returns when it has caught up, and with it the call keeps running
as the live projector. Stop the live projector first: while another runner holds the
name, the call fails with
`ProjectionResetAndReplayError::Reset(ProjectionResetError::Busy)`.

If the runner sees cancellation before starting the reset, it leaves the
model and progress untouched. Once the reset starts, it can commit even if
you cancel. A `Cancelled` result can then leave an empty or partly rebuilt
model. Resume with `run_transactional_projection` rather than resetting again.

During a replay readers see the read model fill up. To avoid that, project
into new tables under a new projector name while the old ones keep serving,
and switch readers when the new projection has caught up. After-commit
actions run during a replay too: the example announces every catalog row
again.

### Change a selection

`reset_and_replay_transactional_projection` cannot move a projector to a new
selection or a new `DeliverySourceId`: it compares the identifiers in its
configuration with the stored progress, fails with
`Reset(SelectionIdentityMismatch)` and resets nothing. Instead, stop the
projector, call [`reset_transactional_projection`][reset-only] with the
identifiers the progress was recorded under, and then run the projector with
the new selection.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:new_selection}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/postgres_projections.rs:change_selection}}
```

Leadership is released between the two calls. Make sure no instance still
running the old configuration can start in that gap: it would find no
progress row and begin projecting into the emptied tables under the old
selection.

## Errors

A run fails with a [`TransactionalProjectionError`][error], the reset
functions with `ProjectionResetError`, and reset-and-replay wraps either in
`ProjectionResetAndReplayError`. The
[error reference](../reference/errors.md#transactionalprojectionerror) lists
every variant.

`CommitRejected` means PostgreSQL refused the transaction. For an event,
inspect `position` and `source` before restarting: the event is still pending.
For a reset, `ProjectionResetError::CommitRejected { source }` means neither
the reset nor the progress deletion took effect. Fix the cause before trying
the reset again. Reset failures never go to the projector's hooks.

`CommitIndeterminate` means the runner cannot tell whether PostgreSQL
committed. A transport failure, a fatal session error or an ambiguous server
response at `COMMIT` ends the run without calling either hook or replaying
the event. Start a fresh run: it reads durable progress to decide whether the
event is still pending. For an indeterminate reset, inspect the read model and
progress before deciding whether to reset again. A missing progress row is
not evidence of a successful reset if the row was already absent.

Invalid settings never reach a run. The configuration methods that validate
settings and `ProjectionRetryPolicy::new` return `ProjectionConfigurationError`,
which is why the examples apply `?` to them.

[source]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/struct.PostgresProjectionSource.html
[store]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/struct.PostgresProjectionStore.html
[projector]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/trait.PostgresProjector.html
[selection]: https://docs.rs/eventcore-types/latest/eventcore_types/struct.ProjectionSelection.html
[run]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/fn.run_transactional_projection.html
[after-commit]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/trait.AfterCommit.html
[reset]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/trait.PostgresProjectionReset.html
[reset-and-replay]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/fn.reset_and_replay_transactional_projection.html
[reset-only]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/fn.reset_transactional_projection.html
[error]: https://docs.rs/eventcore-postgres/latest/eventcore_postgres/projections/enum.TransactionalProjectionError.html
[#64]: https://github.com/jwilger/eventcore/issues/64
[#85]: https://github.com/jwilger/eventcore/issues/85
