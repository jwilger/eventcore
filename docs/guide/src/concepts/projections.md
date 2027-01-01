# Projections

A read model is only as trustworthy as the process that feeds it. EventCore's
polling runner,
[`run_projection`](https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html),
works with every backend and has exact rules for which events a projector
receives, in what order, how progress is remembered, and what happens when
applying an event fails. It also has several known defects that can leave a
read model incomplete without an error, and each is named where it applies.
The tutorial chapter [Read models](../tutorial/05-read-models.md) comes first.

The PostgreSQL backend has a second runner with a stronger guarantee,
described [near the end](#the-postgresql-transactional-runner). If your read
model lives in PostgreSQL, read this chapter for the vocabulary and use that
runner.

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
exclude each other, whatever their types. Changing a deployed projector's name
makes it start again from the first event.

`on_error(&mut self, ctx)` is called when `apply` fails and chooses what the
runner does next. Its default is to stop, and
[When `apply` fails](#when-apply-fails) describes the choices.

`run_projection(projector, &store, config)` takes the projector by value, and
`Projector` requires `Send + 'static`. Whatever the rest of your application
needs to read must therefore be reachable from outside the projector: a shared
handle as in the example, or a database the projector writes to.

The store must provide three capabilities: reading events across streams,
storing checkpoints, and coordinating leadership. `InMemoryEventStore`,
`SqliteEventStore` and `PostgresEventStore` each provide all three, so you
pass the store itself. `FileEventStore` provides only the first, and its
checkpoint store and coordinator are separate types.
[Store events in files and merge with git](../how-to/file-store.md#run-a-projection)
shows how to combine them.

## One run, step by step

1. **Acquire leadership.** `run_projection` asks the store for the lock named
   after the projector. If it does not get the lock, it returns
   `ProjectionError::LeadershipError` at once. It does not wait.
2. **Load the checkpoint** stored under the projector's name. If there is
   none, the run starts before the first event.
3. **Read a page.** It asks the store for up to 1,000 events of the
   projector's event type, positioned after the checkpoint. The page size is
   fixed.
4. **Apply each event in the page**, in position order. After each successful
   `apply` the runner saves that event's position as the new checkpoint.
5. **Finish or poll again**, depending on the mode.

### Batch and continuous modes

[`ProjectionConfig::default()`](https://docs.rs/eventcore/latest/eventcore/struct.ProjectionConfig.html)
is batch mode: after one page, `run_projection` returns `Ok(())`.

> **Warning:** A batch run processes at most one page of 1,000 events, and its
> return value does not say whether more remain, a known defect ([#56]). A job
> that calls `run_projection` once and treats `Ok` as "caught up" leaves the
> read model short by everything past the first page. To catch up with batch
> runs, call it repeatedly and count what the projector applies until a run
> applies nothing. To follow the store, use continuous mode.

`.continuous()` selects continuous mode, in which step 5 sleeps and returns to
step 3 indefinitely. A continuous run returns only on an error. It has no
shutdown signal: to stop one you drop or abort its future, and
[Run projections in production](../how-to/projections-in-production.md#shut-down-gracefully)
shows how to do that cleanly.

The sleep is `poll_interval` (100 ms by default) after a page that contained
events and `empty_poll_backoff` (50 ms) after an empty one. The second
replaces the first and is not added to it, so with the defaults an idle
projector polls twice as often as a busy one, a known defect ([#96]). Set both
values deliberately. The delay after a page
with events also bounds catch-up speed: a continuous runner processes at most
1,000 events per `poll_interval` plus the time `apply` takes, so lower it
when rebuilding a large read model.

### Configuration and defaults

[Configuration reference](../reference/configuration.md#projectionconfig)
lists every `ProjectionConfig` setting with its default. The settings not
covered elsewhere in this chapter govern failed reads. A failed read of a page
(the database was unreachable, say) is logged and retried after
`poll_failure_backoff`, in both modes. Once `max_consecutive_poll_failures`
reads in a row have failed, the next failure ends the run with
`ProjectionError::Failed`: with the default of 5, that is the sixth
consecutive failure. A successful read resets the count.

The setters for `max_consecutive_poll_failures`, `event_retry_max_attempts`
and `event_retry_backoff_multiplier` take the types `MaxConsecutiveFailures`,
`MaxRetryAttempts` and `BackoffMultiplier`, which `eventcore` does not
re-export ([#64]), so changing those three settings requires a direct
dependency on `eventcore-types`.

## Which events a projector receives

The runner selects events by one criterion: the stored event type equals
`<Projector::Event as Event>::event_type_name()`. Streams play no part, and
`run_projection` cannot subscribe a projector to a subset of them. A projector
for `LibraryEvent` receives every `LibraryEvent` from every member and copy
stream, and no event stored under another name, as
[the example in Events](events.md#how-projections-read-events) shows; one that
cares about copies only ignores the member events in `apply`. The store
applies the filter before the page limit, so events of other types do not use
up the page. Because the stored name is the whole criterion, changing what
`event_type_name()` returns cuts a projector off from everything stored under
the old name, a known defect ([#73]) that
[Events](events.md#how-projections-read-events) explains.

Each selected event is decoded from its stored JSON into the projector's event
type. On all four backends, an event that fails to decode is left out of the
page with no error and no log line, a known defect ([#66]). The checkpoint
moves past it when a later event is applied, so the event is never delivered
and the read model is missing one fact with nothing to show for it. The usual
cause is a change to the event type that old payloads no
longer fit. Test stored payloads against new code when you
[change event types](events.md#changing-event-types-over-time), and count
applied events during a rebuild, as
[the rebuild procedure](../how-to/projections-in-production.md#rebuild-a-read-model)
does.

A second known defect makes this worse ([#57]). The page limit is applied
before decoding, and the checkpoint moves only when an event is applied. If
1,000 consecutive selected events all fail to decode, the page comes back
empty, the runner has nothing to advance past, and it reads the same page on
every poll. The projector stops for good behind those events while
`run_projection` keeps running and reports nothing. Only a
[lag measurement](../how-to/observability.md#measure-projection-lag) shows
it, and the way out is a projector whose event type can decode the stored
payloads.

## Checkpoints and the delivery guarantee

A checkpoint is the position of the last event a projector finished with,
stored by the store under the projector's name. It lets a run resume where the
previous one stopped.

The runner saves the checkpoint after every event, as a separate operation
from your `apply`. The two are not atomic, so an event can be applied more
than once. The guarantee is at-least-once delivery: every selected event is
passed to `apply` until `apply` succeeds for it, possibly several times. It
has exceptions. An event for which the projector answers `Skip` is never
applied successfully, an event that fails to decode is never delivered
([#66]), and a full page of such events stops delivery altogether ([#57]). On
PostgreSQL, an event whose transaction commits late can be passed over
([#67], [below](#ordering-and-the-postgresql-caveat)).

A repeat happens when the process stops after `apply` returned and before the
checkpoint was saved. It also happens when saving the checkpoint fails: the
runner logs one warning and carries on with the next event, a known defect
([#60]). A store that refuses checkpoint writes for an hour produces an hour
of warnings, and a crash at the end of it replays the hour. Alert on the
message `Failed to save checkpoint after successful event processing`.

Write `apply` so that applying an event twice leaves the read model as it was
after the first time. Setting a copy's availability to "out, due 23 March" is
naturally repeatable, and incrementing a counter is not.
[Make `apply` idempotent](../how-to/projections-in-production.md#make-apply-idempotent)
gives the techniques. The same holds for anything else `apply` does: a
projector that sends an email or calls another service does so at least once
per event. `apply` receives the event and its position and no event ID, so use
the position as the deduplication key on the receiving side.

The checkpoint and the read model must have the same lifetime. The runner
cannot tell that a read model has been lost:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:checkpoint_resume}}
```

With the in-memory store this takes a contrived test, because store,
checkpoint and read model all vanish together. With a durable store the
checkpoint survives a restart, so a projector that keeps its read model in
process memory comes back with an empty model and a checkpoint that says it is
up to date.
[Keep the read model and the checkpoint together](../how-to/projections-in-production.md#keep-the-read-model-and-the-checkpoint-together)
covers both ways out.

A read model always trails the event store, by the polling delay at least.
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

`Fatal`, the default, ends the run with `ProjectionError::Failed`. The
checkpoint stays before the failed event, so every later run meets the same
event first:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:fatal}}
```

`Fatal` keeps the read model honest: it is stale and visibly stuck until
someone fixes the projector, and it is never silently wrong. The returned
error carries the fixed text `projector apply failed` and not your error
value, and the runner logs nothing, a known defect ([#59]). A supervisor that
records only the result of `run_projection` learns that a projector stopped
and not why, so log the error and the position in `on_error`, which is the one
place that has both.

`Skip` logs a warning, saves the failed event's position as the checkpoint,
and moves on. The event is never applied:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:skip}}
```

Skip only when the read model is still correct without the event.

`Retry` waits and calls `apply` again with the same event. The wait starts at
`event_retry_delay` and is multiplied by `event_retry_backoff_multiplier` for
each further retry, up to `event_retry_max_delay`: 100, 200 and 400 ms by
default. `on_error` is consulted after every failure, with the retry count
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
`run_projection` holds a lock named after the projector for as long as it
runs. A second runner with the same name is turned away:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/projections.rs:leadership}}
```

The caller decides what being turned away means: exit and let a supervisor
restart the process later, or sleep and try again to act as a standby. `LeadershipError` does not always mean that another runner holds
the lock. Every failure to acquire it is reported as this variant, including a
failed database call, and only the message text differs, a known defect
([#94]). A standby loop that treats `LeadershipError` as "someone else is
leading" will wait quietly through a database outage, so log the message and
how long the loop has been waiting.

How far the lock reaches depends on the backend:

| Backend | Lock | Reach |
| --- | --- | --- |
| `eventcore-memory` | A table inside the store value | Runners sharing that store value |
| `eventcore-sqlite` | A set inside the store value | Runners sharing that store value. Other processes using the same file, and other store values in the same process, are not excluded ([#68]) |
| `eventcore-postgres` | A session advisory lock keyed by a hash of the name | Every process connected to the database. It is released when the run ends or its connection closes |
| `eventcore-fs` | An operating-system file lock in the coordinator's directory | Every process on the same machine using that directory. Processes on other machines are not excluded |

On SQLite, then, two processes can run the same projector against one
database file, each applying every event and overwriting the other's
checkpoint, a known defect ([#68]). Run each projector in exactly one process and open
the file once in that process.

On PostgreSQL the release at the end of a run is unreliable on a
current-thread Tokio runtime, a known defect ([#91]). The guard hands the
unlock to a spawned task there, so `run_projection` can return while the lock
is still held, and an immediate restart can be turned away. Use the
multi-thread runtime for processes that run projectors.
[Run projections in production](../how-to/projections-in-production.md#run-more-than-one-instance)
covers deployment patterns.

## Ordering and the PostgreSQL caveat

Within a run, events are applied one at a time in increasing position. What
that order means is set by the backend, as the
[positions table](streams.md#versions-and-positions) lays out. On the
in-memory and SQLite stores, written through one store value, it is the order
in which the store accepted the events, so events of one stream arrive in
version order and the events of one command arrive in the order `handle`
returned them. On the file store it is the order in which this clone first saw
each event, which after a git merge differs from the order within a stream and
from the order on every other clone. Two known defects also affect what a
file-store projector sees after a merge: reconciliation can leave out events
from a merged branch ([#45]), and a store that is open while a merge lands
does not see the new files until it is reopened ([#80]).
[Store events in files and merge with git](../how-to/file-store.md#ordering-after-a-merge)
has the details.

No backend promises that position order matches any order in the business
beyond that. Two commands on unrelated streams are ordered by whichever
append reached the store first. A projector that joins facts from different
streams, such as an open-loans read model that takes a loan from `LoanOpened`
in a member's stream and a title from `CopyAcquired` in a copy's stream,
should cope with either arriving first.

> **Warning:** On PostgreSQL, `run_projection` can permanently miss events, a
> known defect ([#67]). A position there is a UUIDv7 that the writing process generates
> from its own clock, inside its transaction and before the commit. The
> projector reads in position order and resumes after its checkpoint. If
> transaction A generates its IDs first and commits after transaction B, the
> projector can apply B's events, save a checkpoint beyond A's positions, and
> never read A's events once they become visible. No error is raised and the
> read model is short by those events until it is rebuilt.
>
> Any two appends that overlap in time can produce this, whether they come
> from two tasks in one process or from two servers. With more than one
> writing host the exposure is larger: a host whose clock runs behind
> generates positions that sort below events another host committed seconds
> earlier, so its events can land behind the checkpoint even when no two
> transactions overlapped, and events of a single stream can be delivered out
> of version order.
>
> `run_projection` on PostgreSQL is sound with one writing process that never
> has two appends in flight at once. It is also sound with one writing process
> and a projector that runs only while no append is in flight, such as a batch
> job after writers have stopped. A read model that tolerates missing events
> between periodic rebuilds is a weaker option. Writes that "rarely overlap"
> do not qualify: with several instances of a service behind a load balancer,
> assume events will be missed. In every other case use the
> [transactional runner](../how-to/postgres-transactional-projections.md),
> which reads in commit order.

## Rebuilding a read model

A read model is rebuilt by applying every event again to an empty one.
EventCore has no operation to reset or delete a checkpoint, a known defect
([#74]), so the route that works on every backend is a new name: give the
rebuilt projector a different `name()`, such as `catalog-v2`, point it at an
empty read model, and run it. Having no checkpoint, it starts from the first
event. The old checkpoint stays in the store, unused.

Plan for a new name whenever a change to `apply` alters what earlier events
should have produced. Fixing the code and restarting under the old name
corrects only events that have not yet been applied.
[Rebuild a read model](../how-to/projections-in-production.md#rebuild-a-read-model)
has the full procedure, including how to tell that the rebuild has finished.

## The PostgreSQL transactional runner

`eventcore::postgres::projections` contains a second runner for read models
kept in PostgreSQL. It opens a transaction on the read model's database,
passes it to an asynchronous `apply`, writes the projector's new position into
the same transaction, and commits. The effect of an event and the progress
past it are stored together or not at all, so each event changes the read
model exactly once.

It also reads differently. Events are delivered in the order their
transactions committed, through a sequence the backend maintains for the
purpose, so a late commit cannot fall behind the checkpoint. A payload that
fails to decode stops the run with an error, where `run_projection` would drop
it.

The guarantee covers what `apply` does through the transaction it is given. A
call to another service from `apply` is still at-least-once, and the read
model still trails the event store, because the append and the projection are
separate transactions. The runner needs PostgreSQL on both sides and an extra
migration on the event store's database.
[Project transactionally in PostgreSQL](../how-to/postgres-transactional-projections.md)
is the guide.

## What `run_projection` does not do

The polling runner applies one event per call to `apply` and writes one
checkpoint per event, so a read model that would benefit from batched writes
has to batch inside the projector and accept more repeats after a crash. One
runner per name processes every event in sequence. EventCore cannot partition
a projector's work across runners, and a second instance with the same name
is a standby. No backend-neutral way exists to update a read model in the same
transaction as the command that recorded the event: every projection runs
after the append, on its own schedule.

[#45]: https://github.com/jwilger/eventcore/issues/45
[#56]: https://github.com/jwilger/eventcore/issues/56
[#57]: https://github.com/jwilger/eventcore/issues/57
[#59]: https://github.com/jwilger/eventcore/issues/59
[#60]: https://github.com/jwilger/eventcore/issues/60
[#64]: https://github.com/jwilger/eventcore/issues/64
[#66]: https://github.com/jwilger/eventcore/issues/66
[#67]: https://github.com/jwilger/eventcore/issues/67
[#68]: https://github.com/jwilger/eventcore/issues/68
[#73]: https://github.com/jwilger/eventcore/issues/73
[#74]: https://github.com/jwilger/eventcore/issues/74
[#80]: https://github.com/jwilger/eventcore/issues/80
[#91]: https://github.com/jwilger/eventcore/issues/91
[#94]: https://github.com/jwilger/eventcore/issues/94
[#96]: https://github.com/jwilger/eventcore/issues/96
