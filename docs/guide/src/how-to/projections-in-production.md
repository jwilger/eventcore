# Run projections in production

A projector that passes its tests still has to run for months: as a
long-lived task that follows the store, survives restarts, shares its work
with a second instance, copes with events it cannot apply, can be rebuilt,
and stops cleanly. This guide covers each of those for the backend-neutral
runner,
[`run_projection`](https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html).
You need a working projector ([Read models](../tutorial/05-read-models.md))
and the semantics in [Projections](../concepts/projections.md), which this
guide applies.

> **Deprecated on PostgreSQL:** `run_projection` can permanently miss events
> when appends overlap or writers' clocks differ
> ([#67](https://github.com/jwilger/eventcore/issues/67); see the
> [ordering caveat](../concepts/projections.md#ordering-and-the-postgresql-caveat)).
> [Move to the transactional runner](postgres-transactional-projections.md#move-from-run_projection)
> by replaying into an empty read model.

## Treat the projector's name as its identity

`Projector::name` is the key of the projector's checkpoint and of its
leadership lock. Two projectors with one name share a checkpoint and compete
for the same lock, whatever they build, so give every read model its own
name. Changing a name abandons the old checkpoint and starts again from the
first event, which is how you [rebuild](#rebuild-a-read-model) on purpose and
by accident. Use a constant that is the same in every process and release,
never a type name or a hostname.

## Start the projector as a task

Continuous mode is one builder call on
[`ProjectionConfig`](https://docs.rs/eventcore/latest/eventcore/struct.ProjectionConfig.html):

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:config}}
```

A continuous run does not return while things are going well, so give it its
own task:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:spawn}}
```

`run_projection` borrows its store, and a spawned task must own what it uses.
Move an owned handle into the task and borrow from it there: an `Arc` for
stores that are not `Clone`, as here, or a clone of a `PostgresEventStore`.
The file store needs a
[small wrapper](file-store.md#run-a-projection) first.

`Projector::apply` is synchronous and runs on this task. Blocking work in it,
such as a write through a blocking database client, holds a runtime worker
thread for that long.

### Choose the polling intervals

Use the default batch mode for a one-off catch-up. It reads up to 1,000
selected events per page and polls again immediately after every nonempty
page, even a short one. It returns `Ok(())` on an empty page. This is not a
snapshot: writes during the run can join the backlog, and sustained writes
can keep the run going indefinitely. If you used to call `run_projection`
in a loop to drain one page at a time, remove that loop. Use `EventReader`
directly if you need to limit a job to one page.

Continuous mode uses the same page size. After processing a nonempty page
it sleeps for `poll_interval` (100 ms by default), and after
a poll that returned none it sleeps for `empty_poll_backoff` (50 ms by
default). The second replaces the first where its name suggests it adds to
it, a known defect ([#96](https://github.com/jwilger/eventcore/issues/96)),
so with the defaults ten idle projections can make about two hundred page
reads a second, plus leadership checks on PostgreSQL. Set both values
yourself. `empty_poll_backoff` controls the delay before an idle runner polls
again. `poll_interval` caps a projection that is behind at one page per
interval, so lower it to work through a backlog. The other settings are in
[Configuration and defaults](../concepts/projections.md#configuration-and-defaults).

## Supervise the task

A continuous `run_projection` returns only with a
[`ProjectionError`](../reference/errors.md#projectionerror). Decide what to
do by matching the variant:

| Returned | Meaning | What to do |
| --- | --- | --- |
| `LeadershipBusy { projector }` | Another holder has the named lock | [Stand by and retry later](#run-more-than-one-instance) |
| `CoordinationFailed(source)` | The coordinator could not acquire leadership | Report the source and check the coordinator before restarting |
| `LeadershipLost(source)` | A leadership check failed during the run | Report the source. Restart only by acquiring leadership again; expect possible replay |
| `Failed` during decoding | `on_decode_error` answered `Fatal` | Fix the decoder before restarting |
| `Failed` during `apply` | `on_error` answered `Fatal` or exhausted its retries | Inspect the projector error at the reported position |
| `Failed` during storage access | The initial checkpoint load failed, or a poll or checkpoint save exhausted its retries | Check the store and restart with a delay |

**Upgrading from 3.1.0:** `ProjectionError::LeadershipError(String)` was
removed. Replace matches on that variant or its message with the three
leadership cases above. Only `LeadershipBusy` is normal on a standby.

`Failed(String)` remains a diagnostic, not a protocol. A terminal `apply`
failure now includes the projector name, position and `Debug` output of the
error, both in the message and in an ERROR log. Remove exact matches on the
old fixed strings. Back off between automatic restarts and alert on repeated
failures at the same position.

For a failed poll, `read_events operation failed` identifies a global read,
not a stream read or a checkpoint load. The runner formats the reader error
as text. To [diagnose the cause](observability.md#diagnose-a-store-failure),
check backend logs or inspect the source in a reader wrapper.

Nothing in EventCore watches the task. If its `JoinHandle` is dropped and
never awaited, a stopped projection looks like an idle one, and the service
keeps answering from a read model that no longer changes. Await the handle,
log what it returns, and measure
[lag](observability.md#measure-projection-lag), which catches the same
failure from outside.

## Run more than one instance

Each instance of a service starts the same projections, and
[leadership](../concepts/projections.md#leadership) lets one of them run
each. A contender gets `ProjectionError::LeadershipBusy` and, left alone,
never takes over when the leader dies. Retry only that variant in the
standby loop and return other errors to the supervisor:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:standby}}
```

Once the lock is free, the standby that acquires it resumes from the stored
checkpoint. The projector is built afresh for each attempt because
`run_projection` consumes it. Takeover is useful only if the read model
outlives the instance that built it; see
[the next section](#keep-the-read-model-and-the-checkpoint-together).

[How far the lock reaches](../concepts/projections.md#leadership) depends on
the backend. For a SQLite file, upgrade all runners and have them open the
same canonical database path on a shared local filesystem on one machine.
Keep the [lock directory](sqlite.md#projector-leadership) writable and leave
its files in place, even after a crash. The lock protects leadership, not
appends. SQLite's [database write lock](sqlite.md#how-writers-share-a-file)
serializes appends and checkpoint saves across connections.

On PostgreSQL, [size the pool](postgres.md#size-it-for-what-holds-connections)
for one dedicated session per running projector. Use direct connections or
session pooling. [Stop old legacy runners before upgrading](postgres.md#projector-leadership):
their lock key changed to match the transactional runner's. The lock is
shared only in the same database, not across a source and a separate
destination.

The legacy runner checks the session after reads, saves and sleeps, and
writes checkpoints only on that session. A failed check stops the run even
if it has retries left. Losing the session cannot interrupt `apply` or undo
an external effect, so [make replay safe](#make-apply-idempotent).

## Keep the read model and the checkpoint together

The runner resumes from the stored checkpoint and cannot notice that the read
model it is feeding is not the one the checkpoint describes. Where the
checkpoint lives is fixed by the backend:

| Backend | Checkpoint storage | Survives a restart |
| --- | --- | --- |
| PostgreSQL | Table `eventcore_subscription_versions` in the event store's database | Yes |
| SQLite | Table `eventcore_subscription_versions` in the database file | Yes |
| File | `<root>/checkpoints/<hex of the projector's name>.json` | Yes |
| In-memory | Inside the store value | No |

(The schema calls a projector a subscription.) A read model in process
memory on a durable backend is therefore wrong after every restart: it is
empty and the checkpoint says it is current. Store the read model durably,
ideally in the same database as the checkpoint. For a read model you do want
in memory, give the projector a name that is new in each process, such as a
fixed prefix plus an identifier generated at startup, so that it has no
checkpoint and replays from the first event. That leaves one unused
checkpoint record behind per process start, and every instance leads its own
projector.

After each successful `apply` or explicit skip, the runner must save that
position before processing the next event. If the save fails, it retries
**only the save**, at the same position. It uses `poll_failure_backoff`
(100 ms by default) and `max_consecutive_poll_failures` (five retries by
default), but each save has its own budget, independent of polls and other
saves. A sixth failed attempt with the defaults ends the run with
`ProjectionError::Failed`. A restart can redeliver the event if its position
was not saved, even though `apply` already changed the read model.

## Make `apply` idempotent

Delivery is
[at least once](../concepts/projections.md#checkpoints-and-the-delivery-guarantee),
and `FailureStrategy::Retry` calls `apply` again for an event that may be
half applied, so every projector sees repeats sooner or later.

A projector whose updates set values is idempotent already: the catalog sets
a copy to "out, due 23 March", and doing so twice changes nothing. A
projector that accumulates is not. Make it idempotent by storing the position
of the last event applied beside the data and ignoring anything at or before
it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:loan_tally}}
```

The comparison works because a store delivers events in increasing position.
The position and the data it protects must be written together, under one
lock here and in one transaction for a database, or a crash between the two
writes brings the duplicate back. Compare positions only within one delivery
history. If a file checkout or index rebuild changes history while the model
might be ahead of its checkpoint, [rebuild both](file-store.md#recover-a-file-projection)
instead of carrying the last-applied position forward.

## Choose what happens when an event cannot be applied

An event that makes `apply` fail every time is a poison event. Your
[`on_error`](https://docs.rs/eventcore/latest/eventcore/trait.Projector.html#method.on_error)
decides what the runner does with a failure, and its default answer is
`Fatal`. [When `apply` fails](../concepts/projections.md#when-apply-fails)
gives the mechanics of each strategy; which to choose depends on the kind of
failure.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:due_list_projector}}
```

This projector separates its failures by cause. A failure of the read model's
storage says nothing about the event and is worth another attempt. A failure
to interpret the event will repeat forever, and retrying it only delays the
choice between the other two:

| Choose | When | Cost |
| --- | --- | --- |
| `Retry` | The fault is outside the event and likely to pass | Everything behind the event waits: 700 ms across three retries by default, then the run fails |
| `Fatal` | A wrong read model is worse than a stale one | The projection stops at that event on every start until code changes, and the read model goes stale for everyone |
| `Skip` | The read model is acceptable without this event | The runner warns and saves the position. Once saved, a restart will not revisit the event. |

`on_error` receives the error, the position and the retry count, not the
event. Include enough context in the error to diagnose a failure, but keep
sensitive data out of its `Debug` output.
[Test for conflicts and failures](testing-failures.md#test-a-projectors-failure-strategy)
shows a test for each branch.

### When the event cannot be decoded

If a selected payload does not deserialize, neither `apply` nor `on_error`
runs for it. The runner calls `Projector::on_decode_error` with an
`&EventDecodeError` containing the position, stream ID, stored type name and
decoder detail. The default `DecodeFailureStrategy::Fatal` stops the run
with `ProjectionError::Failed`. Earlier events on the page stay checkpointed;
the bad event and everything after it remain pending. Fix the decoder and
restart under the same name.

Return `DecodeFailureStrategy::Skip` only if you know the read model is
correct without that event. The runner warns and saves its position before
continuing. There is no decode retry strategy. For example, if an older
catalog cannot decode `CopyWithdrawn`, skipping it could leave a withdrawn
copy on the shelf.
[Deploy the reader first](schema-evolution.md#make-an-additive-change) instead.

## Rebuild a read model

Rebuild when a change to `apply` alters what past events should have
produced, or when the read model is lost or wrong. `run_projection` has no
reset operation, and the checkpoint interface can only load and save a
position ([#74](https://github.com/jwilger/eventcore/issues/74)). On every
backend you can rebuild under a new name, with no downtime:

1. Create empty storage for the new read model beside the existing one.
2. Start the projector under a new name, in continuous mode, writing to the
   new storage and counting what it applies. Having no checkpoint, it starts
   from the first event. The old projection keeps running and the service
   keeps reading the old model.
3. Wait until the new projector has applied every stored event of its type.
4. Switch readers to the new read model.
5. Stop the old projection and delete its read model. Its checkpoint record
   stays in the store, unused.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:rebuild}}
```

In production, watch the task while waiting in step 3: if the projector
fails, the counts may never agree. A successful batch run or zero
[lag](observability.md#measure-projection-lag) tells you no later selected
events were visible at the last read, not that every event was applied. A
checkpoint can also cover explicit skips. `Counted` wraps the projector
and counts each position it applies once, with the guard from
[above](#make-apply-idempotent):

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:counted}}
```

`stored_events` counts what the store holds under the projector's type name,
reading through a type that
[accepts any JSON](observability.md#measure-projection-lag) so the count
includes events the projector cannot decode. (On PostgreSQL and SQLite,
`SELECT count(*) FROM eventcore_events WHERE event_type = 'LibraryEvent'`
gives the same number.) This example uses one routing key. If the event type
has [previous names](schema-evolution.md#recover-history-written-under-an-earlier-name),
include each distinct name once in both counts of stored events, for example
with `WHERE event_type IN ('LibraryEvent', 'CatalogEvent')`. The rebuild is
complete when the stored and applied counts agree:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:stored_events}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/projections.rs:applied_everything}}
```

The check passes only at a moment when the projection has applied the newest
event and nothing was written while the log was counted, so poll it. If it
keeps failing while lag reads zero, check for skips and, on PostgreSQL,
late commits. Fix the cause and start again under another name. The check
does not show that `apply` did the right thing with each event, and it
describes one instant: on PostgreSQL an event can still commit afterwards
at a position the projection has passed.

To rebuild in place under the same name you need downtime for that read model
and direct access to the checkpoint storage, since no API deletes a
checkpoint. Stop every instance of the projection, empty the read model,
remove the checkpoint, and start the projection again:

| Backend | Remove the checkpoint |
| --- | --- |
| PostgreSQL, SQLite | `DELETE FROM eventcore_subscription_versions WHERE subscription_name = 'catalog';` |
| File | Delete the projector's file under `<root>/checkpoints/` |
| In-memory | Not possible; use a new name or a new store value |

Keep that order. A projection that is still running when its checkpoint
disappears holds its position in memory and writes the checkpoint back with
the next event it applies.

## Shut down gracefully

For the PostgreSQL **transactional** runner,
[cancel its token and await the task](postgres-transactional-projections.md#run-continuously)
so the current transaction and after-commit action can finish.

`run_projection` takes no cancellation token and returns no handle. A
continuous run ends when it fails or when its future is dropped, so stop one
by dropping the future: race it against a shutdown signal with
`tokio::select!`, as `spawn_projection` does, or call `abort` on the task's
`JoinHandle`.

`apply` is synchronous, so a drop never cuts it off halfway. If the drop
lands after an `apply` and before its checkpoint write, that event is
delivered again on the next start.

When a run finishes successfully or with an error after taking leadership,
`run_projection` waits for the coordinator to release it. On PostgreSQL that
means explicitly unlocking and closing the connection, even on a current-thread
runtime. A [release warning](observability.md#projections) does not change the
outcome.

Dropping the future instead drops the guard. On the in-memory, SQLite and
file stores the lock is free when the drop returns. The PostgreSQL guard
discards its session synchronously without returning it to the pool. It
spawns no unlock task and is safe to drop outside a runtime. A standby may have to
retry until PostgreSQL notices the disconnect.
