# Projections

A read model is only as trustworthy as the process that feeds it. EventCore's
polling runner,
[`run_projection`](https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html),
works with every backend and has exact rules for which events a projector
receives, in what order, how progress is remembered, and what happens when
applying an event fails. The [ordering limits](#ordering-and-the-postgresql-caveat)
matter: a late write can leave a read model incomplete without an error.
The tutorial chapter [Read models](../tutorial/05-read-models.md) comes first.

On PostgreSQL, `run_projection` is deprecated. Use the
[transactional runner](#the-postgresql-transactional-runner) instead. The
vocabulary below applies to both, but their delivery guarantees differ.

## The `Projector` trait

A projector is a value that is handed events one at a time and updates a read
model. It implements
[`Projector`](https://docs.rs/eventcore/latest/eventcore/trait.Projector.html):

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:catalog_projector}}
```

`Event` is the event type the projector consumes, which must implement
[`Event`](events.md) for the projector to be run. `Error` is what `apply`
returns on failure and must implement `Debug`. `Context` is a value the runner
creates with `Default::default()` at the start of a run and passes mutably to
every `apply` call. The caller never supplies it and never gets it back, so it
is useful only as scratch space within one run, and most projectors set it to
`()`.

`apply(&mut self, event, position, ctx)` processes one event, which arrives by
value with its [position](streams.md#versions-and-positions). The function is
synchronous and cannot await. A projector that writes to an in-memory
structure or through a blocking client fits directly. One that must await a
database call needs either a hand-off, such as sending the event on a channel
to a task that owns the connection, or the PostgreSQL transactional runner,
whose projector trait is asynchronous.

`name(&self)` returns the projector's identity. The runner stores the
checkpoint under this name and takes the leadership lock under it. Two
projectors with the same name on the same store share one checkpoint and
compete for leadership, whatever their types. Switching to an unused name
starts the projector at the first event.

Two methods choose what the runner does when it cannot process an event.
[`on_decode_error`](#when-an-event-cannot-be-decoded) handles a payload that
cannot be turned into an `Event`. [`on_error`](#when-apply-fails) handles an
error returned by `apply`. Both stop the run by default.

`run_projection(projector, &store, config)` takes the projector by value, and
`Projector` requires `Send + 'static`. Whatever the rest of your application
needs to read must therefore be reachable from outside the projector: a shared
handle as in the example, or a database the projector writes to.

The store must provide three capabilities: reading events across streams,
storing checkpoints, and coordinating leadership. `InMemoryEventStore`,
`SqliteEventStore` and `PostgresEventStore` each provide all three. Pass
`&store` whether `store` is the backend itself or, after 3.1.0, an `Arc`
sharing it between tasks. The tasks still compete for the same leadership
lock when they use the same projector name.

`FileEventStore` provides only the first capability, and its checkpoint
store and coordinator are separate types.
[Store events in files and merge with git](../how-to/file-store.md#run-a-projection)
shows how to combine them.

## One run, step by step

1. **Acquire leadership.** `run_projection` asks the store for the lock named
   after the projector. It returns `ProjectionError::LeadershipBusy` rather
   than waiting for another holder. If the request itself fails, it returns
   `ProjectionError::CoordinationFailed`.
2. **Choose the starting position.** By default the runner loads the checkpoint
   stored under the projector's name. If there is none, or if you skip the
   load with [`.from_beginning()`](#rebuilding-a-read-model), the run starts
   before the first event.
3. **Read a page.** It asks the store for up to 1,000 events of the
   projector's event type, positioned after the checkpoint. The page size is
   fixed.
4. **Process the page** in position order. After each successful `apply` or
   explicit skip, the runner saves that position as the new checkpoint before
   moving to the next event.
5. **Finish or poll again**, depending on the mode.

### Batch and continuous modes

[`ProjectionConfig::default()`](https://docs.rs/eventcore/latest/eventcore/struct.ProjectionConfig.html)
selects batch mode. After each nonempty page, even a short one, the runner
immediately reads again from the new checkpoint. It returns `Ok(())` when a
read finds no more matching events. With 1,001 events and no writers, that
means three reads: 1,000 events, one event, then an empty page.

A batch is **not a snapshot**. It can pick up events appended during the run,
and if writers keep every page nonempty, it can run indefinitely. When
upgrading, remove loops that called `run_projection` once per page. If a job
relied on returning after 1,000 events, use a bounded `EventReader` read
instead, or pause writers for a rebuild that must finish.

`.continuous()` keeps polling even after an empty page. In step 5 the runner
chooses when to read again by the number of selected rows on the page:

| Rows | Wait before the next read |
| --- | --- |
| 1,000 | None: the next page may already be full |
| 1–999 | `poll_interval` (100 ms by default) |
| 0 | `empty_poll_backoff` (1 second by default) **instead of** `poll_interval` |

During catch-up both modes yield to the executor between pages, so other
work can proceed even if the store never waits for I/O. There is no timer
between full pages. With the same 1,001 events, continuous mode
reads the last event immediately after the first page, waits 100 ms before
finding the empty page, then waits a second before checking again.

A continuous run returns only on an error. It has no shutdown signal: to
stop one you drop or abort its future.
[Run projections in production](../how-to/projections-in-production.md#shut-down-gracefully)
shows how to do that cleanly.

### Configuration and defaults

[Configuration reference](../reference/configuration.md#projectionconfig)
lists every `ProjectionConfig` setting with its default. In both modes the
runner logs a failed page read (the database was unreachable, say) and retries
it after `poll_failure_backoff` (100 ms). `max_consecutive_poll_failures`
allows five retries by default: the sixth consecutive failure ends the run
with `ProjectionError::Failed`. A successful read resets the count. The same
settings govern [checkpoint saves](#checkpoints-and-the-delivery-guarantee),
with a separate count for each save.

The setters for `max_consecutive_poll_failures`, `event_retry_max_attempts`
and `event_retry_backoff_multiplier` take the types `MaxConsecutiveFailures`,
`MaxRetryAttempts` and `BackoffMultiplier`, which `eventcore` does not
re-export ([#64]), so changing those three settings requires a direct
dependency on `eventcore-types`.

## Which events a projector receives

The runner matches the stored type name against `event_type_name()` and
`PREVIOUS_EVENT_TYPE_NAMES` of `Projector::Event`. Streams play no part, and
`run_projection` cannot subscribe a projector to a subset of them. A projector
for `LibraryEvent` receives every `LibraryEvent` from every member and copy
stream, and no event under an unrelated name, as
[the example in Events](events.md#how-projections-read-events) shows; one that
cares about copies only ignores the member events in `apply`. The store
applies the filter before the page limit, so events of other types do not use
up the page. All accepted names share that limit and one checkpoint. Keep
routing keys stable. If a key has already changed, [recover the missing
history](../how-to/schema-evolution.md#recover-history-written-under-an-earlier-name)
rather than resuming past it.

### When an event cannot be decoded

The runner calls
[`EventReader::read_event_results`](events.md#how-projections-read-events).
On all four shipped backends, a selected row that cannot be decoded still
occupies its place in the page. Even 1,000 such rows make a nonempty page.
The runner processes earlier rows first. At the bad row it calls
`Projector::on_decode_error(&mut self, error: &EventDecodeError) -> DecodeFailureStrategy`.
The error carries the position, stream ID, stored type name and decoder
diagnostic. There is no event to pass to `apply`, so neither `apply` nor
`on_error` runs for that row.

- `DecodeFailureStrategy::Fatal` (the default) logs an error and returns
  `ProjectionError::Failed`. The runner does not checkpoint the bad row.
  Restore the ability to decode the payload and retry the run.
- `DecodeFailureStrategy::Skip` logs a warning and saves the bad row's position
  before continuing. Choose it only if the read model is correct without that
  fact. Resuming from the saved checkpoint will not revisit it.

Older runners could silently omit an incompatible event and checkpoint a
later one. Upgrading does not recover those events. Test the new decoder on
stored payloads and [rebuild the read model](#rebuilding-a-read-model) if it
may already have gaps.

## Checkpoints and the delivery guarantee

A checkpoint is the position of the last event a projector finished with,
stored by the store under the projector's name. It lets a run resume where the
previous one stopped.

Delivery is at least once: the runner advances only after `apply` succeeds
or the projector explicitly skips the event. This relies on the store not
adding events behind a saved position. On PostgreSQL a late commit or clock skew can break
that assumption ([#67], [below](#ordering-and-the-postgresql-caveat)).

If a checkpoint save fails and [leadership](#leadership) still holds, the
runner retries **only the save**, at the same position. It does not repeat
`apply`, reconsider a skip or process the next event while it waits.
Each save gets its own `max_consecutive_poll_failures`
retries, spaced by `poll_failure_backoff`, independent of read failures and
previous saves. By default that is one attempt and five retries, 100 ms apart.
If the last attempt fails, the runner logs an error and returns
`ProjectionError::Failed`. A failed checkpoint *load* ends the run immediately.

The read-model update and the save are separate operations. If the process
stops between them or the save never succeeds, a restart from the older
checkpoint can deliver the event again. When upgrading from a runner that
only warned on save failure, make sure your supervisor reports a failed run
and restarts it once the checkpoint store is healthy.

Write `apply` so that applying an event twice leaves the read model as it was
after the first time. Setting a copy's availability to "out, due 23 March" is
naturally repeatable, and incrementing a counter is not.
[Make `apply` idempotent](../how-to/projections-in-production.md#make-apply-idempotent)
gives the techniques. The same holds for anything else `apply` does: a
projector that sends an email or calls another service does so at least once
per event. `apply` receives the event and its position but no separate event
ID. A position can identify a retry within one delivery history, but file
positions can change after a checkout or rebuild. Use a stable identifier in
the event to deduplicate external effects across histories, or disable those
effects when [replaying a file projection](../how-to/file-store.md#recover-a-file-projection).

Resume only with the read model that goes with the checkpoint. The runner
cannot tell that a read model has been lost:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:checkpoint_resume}}
```

With the in-memory store this takes a contrived test, because store,
checkpoint and read model all vanish together. With a durable store the
checkpoint survives a restart, so a projector that keeps its read model in
process memory comes back with an empty model and a checkpoint that says it is
up to date. Either persist the model too or rebuild it from the beginning on
every restart.
[Keep the read model and the checkpoint together](../how-to/projections-in-production.md#keep-the-read-model-and-the-checkpoint-together)
covers both ways out.

A read model can trail the event store even when the runner never sleeps.
The events of a command that has returned `Ok` may not be in the read model
yet, and `execute` returns nothing a caller could wait on.
[Event sourcing from first principles](../foundations/event-sourcing.md#eventual-consistency)
explains why, and
[Call EventCore from a web handler](../how-to/web-handlers.md#let-a-client-read-its-own-write)
shows one way to live with it.

## When `apply` fails

When `apply` returns an error, the runner calls `on_error` with a
[`FailureContext`](https://docs.rs/eventcore/latest/eventcore/struct.FailureContext.html)
holding a reference to the error, the event's position, and a retry count that
is 0 on the first failure of this event. The projector answers with a
[`FailureStrategy`](https://docs.rs/eventcore/latest/eventcore/enum.FailureStrategy.html).

`Fatal`, the default, ends the run with `ProjectionError::Failed` without
checkpointing the failed event. In an ordinary catch-up, the next run meets
that event first:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:fatal}}
```

For both `Fatal` and exhausted retries the runner logs at error level and
includes the projector's name, the position and the `Debug` representation of
your error in both the log and the returned `ProjectionError::Failed` message.
If you used to log these in `on_error`, check for duplicate reports and make
sure `Debug` does not expose sensitive data.

`Skip` logs a warning, saves the failed event's position as the checkpoint,
and moves on without retrying. It does not undo any changes `apply` made:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:skip}}
```

Skip only when the read model is still correct without the event.

`Retry` waits and calls `apply` again with the same event. The wait starts at
`event_retry_delay` and is multiplied by `event_retry_backoff_multiplier` for
each further retry, up to `event_retry_max_delay`: 100, 200 and 400 ms by
default. `BackoffMultiplier::try_new` accepts only finite values at least
1.0. Use 1.0 to keep the wait constant. The runner takes whole milliseconds
from the base delay, then truncates the scaled delay to whole milliseconds
before applying the cap. A base below 1 ms therefore stays zero even at the
largest `u32` retry count.

`on_error` is consulted after every failure, with the retry count
incremented, so the projector can change its answer. If it still answers
`Retry` once `event_retry_max_attempts` retries have been made, the run ends
with `ProjectionError::Failed`.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:retry}}
```

While an event is being retried, nothing behind it is processed. Retry suits
faults that pass on their own, such as a brief outage of the read model's
storage. For an event that can never be applied it only delays the choice
between `Fatal` and `Skip`.

## Leadership

Events must be applied in order by one runner at a time, or two processes
would interleave updates and overwrite each other's checkpoints, so
`run_projection` takes a lock named after the projector. While the lock is
held, a second runner with the same name is turned away:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:leadership}}
```

Only `LeadershipBusy { projector }` confirms that someone else holds the
lock. A [standby](../how-to/projections-in-production.md#run-more-than-one-instance)
can sleep and try again. `CoordinationFailed` means the request failed, and
`LeadershipLost` means the coordinator could no longer confirm leadership
once the run had started. Both carry the original error. The runner stops
on a failed leadership check even if it has retries left.

How far the lock reaches depends on the backend:

| Backend | Lock | Reach |
| --- | --- | --- |
| `eventcore-memory` | A table inside the store value | Runners sharing that store value |
| `eventcore-sqlite` | An advisory file lock per name for a database file | All store values and processes using the same canonical database path on a shared local filesystem on one machine |
| `eventcore-sqlite` (private in-memory or temporary database) | A set inside the store value | Runners sharing that store value |
| `eventcore-postgres` | A session advisory lock keyed by a hash of the prefixed name | Runners and resets using the same database (the destination for transactional projections) and a direct or session-pooled connection |
| `eventcore-fs` | An operating-system file lock in the coordinator's directory | Every process on the same machine using that directory. Processes on other machines are not excluded |

On SQLite the guard unlocks on drop. After process death, the operating
system may take time to release the lock. It excludes another runner of the same name, not
another writer. [Run on SQLite](../how-to/sqlite.md#projector-leadership)
explains where the lock files live and how to upgrade existing runners.

On PostgreSQL the legacy runner checks the lock-owning session after each
read, checkpoint operation or sleep, before resuming work. It saves
checkpoints only on that session. The session can die during `apply`, so
a successor can start while the old callback is still running and repeat
an update that was never checkpointed.

The two PostgreSQL runners [share a lock](../how-to/postgres.md#projector-leadership),
not a checkpoint. Stop old legacy runners before upgrading: in 3.1.0 they
used a different key. Switching to the transactional runner still requires
[replay](../how-to/postgres-transactional-projections.md#move-from-run_projection).

After acquiring leadership, `run_projection` awaits release on both success
and failure. A release error logs a warning without changing the result.
[Cancelling the run](../how-to/projections-in-production.md#shut-down-gracefully)
instead drops the guard. On PostgreSQL that discards the session, and the
server may take time to free the lock.

## Ordering and the PostgreSQL caveat

Within a run, events are applied one at a time in increasing position. What
that order means is set by the backend, as the
[positions table](streams.md#versions-and-positions) lays out. On the
in-memory and SQLite stores, written through one store value, it is the order
in which the store accepted the events, so events of one stream arrive in
version order and the events of one command arrive in the order `handle`
returned them. SQLite [serializes appends](../how-to/sqlite.md#how-writers-share-a-file)
across processes, but each process generates its own UUIDs. Do not assume
that a later commit from another process sorts after the checkpoint.

On the file store it is the order in which this clone first saw each event. After a git merge that can differ from stream order and from
another clone's delivery order. A store open during the merge sees the new
files only after `refresh().await` or reopening. An additive merge gives previously
unseen events new positions. A checkout that removes transactions can leave
stale data or cause a resumed projector to skip a restored event. Rebuild
from scratch when switching histories, or use separate working directories
and models. Reconciliation can add events. Merging an [identical resolution
file](../how-to/file-store.md#when-two-clones-resolve-the-same-fork) already
present adds no new events. A decision without events changes fork status
without advancing a projector's position.
[Store events in files and merge with git](../how-to/file-store.md#ordering-after-a-merge)
has the details.

No backend promises that position order matches any order in the business
beyond that. Two commands on unrelated streams can appear in either order.
A projector that joins facts from different
streams, such as an open-loans read model that takes a loan from `LoanOpened`
in a member's stream and a title from `CopyAcquired` in a copy's stream,
should cope with either arriving first.

> **Deprecated on PostgreSQL:** `run_projection` can permanently miss events
> ([#67]). A position there is a UUIDv7 that the writing process generates
> from its own clock, inside its transaction and before the commit. The
> projector reads in position order and resumes after its checkpoint. If
> transaction A generates its IDs first and commits after transaction B, the
> projector can apply B's events, save a checkpoint beyond A's positions, and
> never read A's events once they become visible. No error is raised and the
> read model is short by those events until it is rebuilt.
>
> Appends to disjoint streams can overlap this way even in one process.
> Appends sharing a stream take the same lock before generating their IDs,
> but that lock cannot synchronize clocks. A host whose clock runs behind
> generates positions that sort below events another host committed seconds
> earlier, so its events can land behind the checkpoint even when no two
> transactions overlapped, and events of a single stream can be delivered out
> of version order.
>
> The legacy runner warns at startup, not when a particular event is missed.
> Waiting for the writers to stop does not repair an existing checkpoint.
> [Move to the transactional runner](../how-to/postgres-transactional-projections.md#move-from-run_projection)
> by replaying into an empty model. The two positions are not interchangeable.

## Rebuilding a read model

Rebuild when a change to `apply` alters what earlier events should have
produced. Simply resuming will not revisit them. Stop other writers to the
model and clear or recreate it first.

After 3.1.0, `ProjectionConfig::default().from_beginning()` tells
`run_projection` to skip the checkpoint load for this run. It still acquires
leadership and saves each applied or explicitly skipped position under the
same guard. It does not delete the old position. If the first page is empty
or the run fails before its first save, the old checkpoint remains. Keep
replaying from an empty model with the flag set until the rebuild succeeds
and records progress.

To keep serving the old model, run a second projector with an unused name
such as `catalog-v2` and separate, empty storage. Neither approach changes
the store's delivery order or prevents a UUID from falling behind a checkpoint.
[Rebuild a read model](../how-to/projections-in-production.md#rebuild-a-read-model)
has the full procedure, including how to tell that the rebuild has finished.

## The PostgreSQL transactional runner

`eventcore::postgres::projections` contains a second runner for read models
kept in PostgreSQL. It opens a transaction on the read model's database,
passes it to an asynchronous `apply`, writes the projector's new position into
the same transaction, and commits. A retry can call `apply` again, but its
writes and progress commit together exactly once. An explicit skip commits
only progress.

The distinction between a rejected commit and a lost reply matters here.
If PostgreSQL rejects the transaction, the projector can
[choose to retry or skip](../how-to/postgres-transactional-projections.md#decide-what-happens-when-an-event-fails)
just as it can for a failed `apply`. If the outcome is unknown, the runner
stops instead. A fresh run reads stored progress to find out where to resume.

It also reads differently. Events are delivered in the order their
transactions committed, through a sequence the backend maintains for the
purpose, so a late commit cannot fall behind the checkpoint. A batch stops at
a high-water mark captured at the start, unlike `run_projection`, which reads
until it finds an empty page.

The guarantee covers what `apply` does through the transaction it is given. A
call to another service from `apply` is still at-least-once, and the read
model still trails the event store, because the append and the projection are
separate transactions. The runner needs PostgreSQL on both sides and an extra
migration on the event store's database.
[Project transactionally in PostgreSQL](../how-to/postgres-transactional-projections.md)
is the guide.

## What `run_projection` does not do

The polling runner calls `apply` for one event at a time and saves progress
per event, not per page. Buffering writes until the end of a page risks
losing them in a crash after the checkpoint advances. One runner per name
processes every event in sequence. EventCore cannot partition
a projector's work across runners, and a second instance with the same name
is a standby. No backend-neutral way exists to update a read model in the same
transaction as the command that recorded the event: every projection runs
after the append, on its own schedule.

[#64]: https://github.com/jwilger/eventcore/issues/64
[#67]: https://github.com/jwilger/eventcore/issues/67
