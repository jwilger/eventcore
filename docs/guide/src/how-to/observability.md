# Observe execution

EventCore reports on itself through `tracing` spans and events, a callback
on each command retry, and the values returned by
[`execute`](https://docs.rs/eventcore/latest/eventcore/fn.execute.html) and
[`run_projection`](https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html).
It exports no metrics. This guide lists what each source emits, turns that
into metrics and alerts, and says where nothing is reported and you have to
measure yourself. It assumes a service that executes commands
([Concurrency and retries](../concepts/concurrency.md)) and runs a projection
([Run projections in production](projections-in-production.md)).

## Collect the tracing output

EventCore emits through the [`tracing`](https://docs.rs/tracing) crate and
installs no subscriber; without one, the output is discarded. A filter can
target each crate by its module path: `eventcore`, `eventcore_postgres`,
`eventcore_sqlite` or `eventcore_memory`.

### Commands

| Kind | Level | Name or message | Fields | Emitted |
| --- | --- | --- | --- | --- |
| Span | INFO | `execute` | none | Around every `execute` call |
| Event | INFO | `command execution succeeded` | none | After the append commits |
| Event | WARN | `retrying command after concurrency conflict` | `attempt`, `delay_ms`, `streams` | Before each retry's backoff sleep |
| Event | ERROR | no message | `max_retries`, `streams` | When the last permitted attempt conflicts |

The span records neither the command's type nor its streams, and the ERROR
event has no message, both known defects
([#93](https://github.com/jwilger/eventcore/issues/93)). To tell commands
apart in traces, open your own span around the call with the fields you want;
the `execute` span and the backend's output nest inside it.

A command that is refused or fails on a store error emits nothing from the
`eventcore` crate; the error is returned and logging it is up to you.
Commands that use
[command-state snapshots](../concepts/snapshots.md) emit the `execute` span
and none of the three events, a known defect
([#63](https://github.com/jwilger/eventcore/issues/63)).

### Projections

`run_projection` opens no span. It emits these events, all at WARN:

| Message | Fields | Emitted |
| --- | --- | --- |
| `Skipping failed event` | `projector`, `position`, `error` | `on_error` returned `FailureStrategy::Skip` |
| `Poll failure reading events` | `projector`, `error`, `consecutive_failures`, `max_failures` | A read from the store failed |
| `Failed to save checkpoint after successful event processing` | `projector`, `position`, `error` | The checkpoint write failed; the run continues ([#60](https://github.com/jwilger/eventcore/issues/60)) |
| `Failed to save checkpoint after skipping event` | `projector`, `position`, `error` | As above, after a skip |

Nothing is emitted when a projection starts, acquires leadership or is
turned away, applies or retries an event, drops an event it cannot
deserialize, or stops. A fatal stop returns an error without the projector's
own error and logs nothing, a known defect
([#59](https://github.com/jwilger/eventcore/issues/59)), so your `on_error`
is the one place that sees every failure with its cause: log and count there.

The transactional PostgreSQL runner emits `Failed to release projection
leadership` at WARN with `projector` and `error` when final cleanup fails.
The same warning can follow a rejected reset. The call returns its original
outcome or error. A standalone reset that committed but failed to release
leadership returns `ProjectionResetError::LeadershipLost` instead.

### Backends

The PostgreSQL store opens the spans `postgres.read_stream`,
`postgres.read_stream_after` and `postgres.append_events`. The SQLite store
opens `sqlite.` spans for the same three calls and for `read_events`,
checkpoint loads and saves, leadership acquisition, and snapshot loads and
saves. Both emit the events below, in which `<b>` is `postgres` or `sqlite`.
At INFO a command that reads two streams produces four lines, so filter these
targets to WARN in production. The file store emits nothing, and the
in-memory store emits one ERROR, when a poisoned lock prevents releasing
leadership.

| Event | Level | Fields |
| --- | --- | --- |
| `[<b>.read_stream] reading events from <b>` | INFO | `stream` |
| `[<b>.append_events] appending events to <b>` | INFO | `stream_count`, `event_count` |
| `[<b>.version_conflict] optimistic concurrency check failed` | WARN | `stream`, `expected`, `actual`; on PostgreSQL, `error` alone when the database reports the conflict |
| `[postgres.database_error] database operation failed` | ERROR | `error`, `operation` |
| `failed to release advisory lock on drop` (PostgreSQL) | WARN | `lock_key`, `error` |
| `[sqlite.<operation>] ... failed`, one per failed database step | ERROR | `error` |
| `[sqlite] spawn_blocking task failed` | ERROR | `error`, `operation` |
| `[sqlite.coordination_guard] lock poisoned, cannot release leadership` | ERROR | `subscription` |

Reads through `read_stream_after`, which snapshot-enabled commands use, log
nothing, and neither does an append that carries no events.

`EventStoreError::StoreFailure { operation }` names the step that failed and
drops the cause ([#95](https://github.com/jwilger/eventcore/issues/95)). For
a failed read or append, the backend's ERROR event is the only place the
database error appears, so do not filter these targets out entirely.

## Count retries with a metrics hook

[`MetricsHook`](https://docs.rs/eventcore/latest/eventcore/trait.MetricsHook.html)
has one method, `on_retry_attempt`. Attach an implementation to a
[`RetryPolicy`](https://docs.rs/eventcore/latest/eventcore/struct.RetryPolicy.html)
and `execute` calls it before each retry of a command. The atomic counters
here stand in for those of your metrics library.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/observability.rs:metrics}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/observability.rs:hook}}
```

The hook receives a
[`RetryContext`](https://docs.rs/eventcore/latest/eventcore/struct.RetryContext.html).
`streams` lists every stream the failed attempt read, declared and
discovered, in the order they were read (for a snapshot-enabled command, the
declared streams only). `attempt` is the number of the retry, starting at 1.
`delay_ms` is the exact delay the command is about to sleep for, which for
exponential backoff is the value after jitter.

The hook runs synchronously on the task executing the command, before the
sleep, so it must return quickly. It is not called for a first attempt, on
success, or when the final attempt fails.

## Count outcomes around `execute`

No callback reports command start, completion, failure or duration. All of
that is in what `execute` returns, so a thin wrapper gives you the rest:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/observability.rs:observed_execute}}
```

On success,
[`ExecutionResponse::attempts`](https://docs.rs/eventcore/latest/eventcore/struct.ExecutionResponse.html#method.attempts)
is 1 when the first attempt committed and one more for each retry; a
histogram of it shows how contended your streams are. The number inside
`ConcurrencyError` is the policy's retry limit, one less than the attempts
made. Time the call in the same wrapper, and keep refusals out of your error
rate: a refused command is the system working.

## What to alert on

Alert on retry exhaustion: any `ConcurrencyError` is a command abandoned
after every attempt conflicted. A steady rate means many commands contend for
one stream; the `streams` field of the ERROR event or of the hook's context
says which, and
[Concurrency and retries](../concepts/concurrency.md#stream-design-decides-contention)
has the remedies. Retries per executed command is the early warning, because
it rises well before commands start failing. On PostgreSQL a command that
exhausts its retries every time may be hitting a database error that the
store [misreports as a conflict](postgres.md#failure-modes)
([#105](https://github.com/jwilger/eventcore/issues/105)).

Alert on store errors. `EventStoreError::StoreFailure` is usually an
infrastructure failure; on SQLite it is also how an append that lost a race
between two connections is reported
([#88](https://github.com/jwilger/eventcore/issues/88)). Any other
`EventStoreError` from `execute` is a defect, most often an event that no
longer deserializes, and repeats on every command over that stream.

Alert on a projection that has stopped. A fatal stop logs nothing, so the
value `run_projection` returns is the whole signal, and whatever
[supervises the task](projections-in-production.md#supervise-the-task) must
log and count it.

A projection that is running and falling behind returns nothing and logs
nothing, so alert on its lag, which you have to measure.

## Measure projection lag

EventCore has no lag metric, but every backend exposes what lag is made of: a
projector's checkpoint, through
[`CheckpointStore::load`](https://docs.rs/eventcore-types/latest/eventcore_types/trait.CheckpointStore.html),
and the events after a position, through
[`EventReader::read_events`](https://docs.rs/eventcore-types/latest/eventcore_types/trait.EventReader.html).
Both traits are in `eventcore-types`, so add that crate as a dependency.

A reader silently drops every event it cannot deserialize into the type you
ask for ([#66](https://github.com/jwilger/eventcore/issues/66);
[Which events a projector receives](../concepts/projections.md#which-events-a-projector-receives)
has the details), so counting through the projector's own event type would
leave out the events most likely to be the problem. Count through a type
that deserializes from anything:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/observability.rs:stored}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/observability.rs:lag}}
```

`events_behind` returns how many events are stored under that type name after
the projector's checkpoint, counting at most `cap`. Publish it as a gauge on
a timer. It reads the pending events to count them, so a `cap` of a few
hundred, enough for an alert threshold, keeps it cheap. On the file store,
load from the `FileCheckpointStore` and read from the `FileEventStore`.

Zero means the checkpoint has reached the newest stored event of that type.
It does not mean every event before the checkpoint was applied: dropped
events and events skipped through `FailureStrategy::Skip` are behind it too,
and on PostgreSQL so is an event that committed late at a lower position
([#67](https://github.com/jwilger/eventcore/issues/67)).
[Rebuild a read model](projections-in-production.md#rebuild-a-read-model)
shows a stricter check. A count that stays above zero while the projection is
running and idle points at events it cannot deserialize at the end of the
log, which the checkpoint never passes; a full page of 1,000 of them stops
the projection for good
([#57](https://github.com/jwilger/eventcore/issues/57)).

On PostgreSQL and SQLite you can also read the checkpoints directly (the
schema calls a projector a subscription):

```sql
SELECT subscription_name, last_position, updated_at
FROM eventcore_subscription_versions;
```

`updated_at` is when the checkpoint last moved. An old timestamp alone is not
lag, since an idle projection does not move its checkpoint; with a count
above zero it is a projection that has stopped or stalled.

Neither method covers the transactional PostgreSQL runner, which keeps its
progress in tables of its own; see
[Monitor progress](postgres-transactional-projections.md#monitor-progress).
