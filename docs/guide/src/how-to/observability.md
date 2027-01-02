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
`eventcore_sqlite`, `eventcore_fs` or `eventcore_memory`.

### Commands

| Kind | Level | Name or message | Fields | Emitted |
| --- | --- | --- | --- | --- |
| Span | INFO | `execute` | `command_type`, `declared_streams`, `attempts`, `outcome` | Around each command execution |
| Event | DEBUG | `modeled command decided to record no events` | `command_type`, `reason` | For each [modeled command](../experimental/modeling.md) attempt returning an empty decision, before version validation; not proof of success |
| Event | INFO | `command execution succeeded` | none | After the append commits and the command succeeds |
| Event | WARN | `retrying command after concurrency conflict` | `attempt`, `delay_ms`, `streams` | Before each retry's backoff sleep |
| Event | ERROR | `command failed after exhausting retries` | `max_retries`, `streams` | When the last permitted attempt conflicts |

After 3.1.0, group traces by `command_type` (the Rust type name). The span
records `declared_streams` from the first attempt. The retry and exhaustion
events list the failed attempt's entire read set, including discovered streams.
Stream IDs may contain sensitive or high-cardinality data; restrict access and
do not use them as metric labels.

On return, `attempts` includes the initial attempt. `outcome` is `success`,
`refused`, `validation_error`, `store_error`, `exhausted` or `concurrency_error`
(the last is a concurrency error returned by the command itself). Use a
subscriber that collects span updates to see these fields on calls that
emit no final event.

The `eventcore` crate emits no event for a refusal or store failure itself;
logging the returned error is up to you. You can still see retry warnings
if an earlier attempt conflicted, even on an empty append.
Commands that use [command-state snapshots](../concepts/snapshots.md) emit
the same span and events. They also emit a WARN with `snapshot_id` if saved
state or a replay checkpoint cannot be decoded.
It signals a [full replay](../concepts/snapshots.md#when-a-snapshot-cannot-be-decoded),
not a concurrency retry or a failed command.

### Projections

`run_projection` opens no span. It emits these events:

| Level | Message | Fields | Emitted |
| --- | --- | --- | --- |
| WARN | `Skipping failed event` | `projector`, `position`, `error` | `on_error` returned `FailureStrategy::Skip` |
| ERROR | `projector apply failed` | `projector`, `position`, `error` | `on_error` returned `FailureStrategy::Fatal` |
| ERROR | `projector apply failed after max retries` | `projector`, `position`, `error` | `apply` exhausted its retries |
| ERROR | `Cannot decode selected event` | `projector`, `position`, `stream_id`, `event_type` | `on_decode_error` returned `Fatal` (the default) |
| WARN | `Skipping undecodable event` | `projector`, `position`, `stream_id`, `event_type` | `on_decode_error` returned `Skip` |
| WARN | `Poll failure reading events` | `projector`, `error`, `consecutive_failures`, `max_failures` | A read from the store failed |
| WARN | `Retrying checkpoint save` | `projector`, `position`, `error`, `retry` | The runner will retry the save, not `apply` |
| ERROR | `Checkpoint save retries exhausted` | `projector`, `position`, `error` | The runner stops without processing the next event |
| WARN | `failed to release projection leadership` | `error` (display text) | The coordinator's `release` failed. The runner returns the original success or error |

`consecutive_failures` counts failed reads starting at one; `max_failures`
is the number of retries allowed. Expect a warning even for the final failed
read. After 3.1.0 the counter no longer overflows when the retry limit is
`u32::MAX`.

With `PostgresEventStore` the runner logs `run_projection on PostgreSQL is
deprecated` at WARN with `projector` once per call, before acquiring leadership.
It cannot detect which events a UUID checkpoint has missed. See
[Move from `run_projection`](postgres-transactional-projections.md#move-from-run_projection).

The runner does not otherwise log startup, leadership decisions, successful applies or
individual `apply` retries. Count failed attempts in `on_error` if you need
that detail. Terminal `apply` failures include the error's `Debug` output
in both the log and the returned `ProjectionError::Failed` message. Decode
errors include the decoder detail in the returned message, not the tracing
fields. Treat both kinds of diagnostics as potentially sensitive.

The transactional PostgreSQL runner emits `Failed to release projection
leadership` at WARN with `projector` and `error` when final cleanup fails.
The same warning can follow a rejected reset. The call returns its original
outcome or error. A standalone reset that committed but failed to release
leadership returns `ProjectionResetError::LeadershipLost` instead.

### Backends

The PostgreSQL store opens the spans `postgres.read_stream`,
`postgres.read_stream_after` and `postgres.append_events`. The SQLite store
opens `sqlite.` spans for the same three calls, checkpoint loads and saves,
leadership acquisition, and snapshot loads and saves. Its two `EventReader`
methods share the `sqlite.read_events` span. The two stores emit the events
below, in which `<b>` is `postgres` or `sqlite`.
At INFO a command that reads two streams produces four lines, so filter these
targets to WARN in production. The file store logs append I/O failures and
[ingestion and checkpoint problems](file-store.md#recover-a-file-projection).
It logs snapshot I/O failures at ERROR with `operation` and `error`. A missing
snapshot is a normal cache miss. PostgreSQL, SQLite and the file store warn
when they cannot parse a snapshot record and treat it as missing. The file
store also warns for legacy snapshot files.
The in-memory store emits one ERROR, when a poisoned lock prevents releasing
leadership.

| Event | Level | Fields |
| --- | --- | --- |
| `[<b>.read_stream] reading events from <b>` | INFO | `stream` |
| `[<b>.append_events] appending events to <b>` | INFO | `stream_count`, `event_count` |
| `[<b>.version_conflict] optimistic concurrency check failed` | WARN | `stream`, `expected`, `actual` |
| `[postgres.database_error] database operation failed` | ERROR | `error`, `operation` |
| `[sqlite.<operation>] ... failed`, one per failed database step | ERROR | `error` |
| `[sqlite] spawn_blocking task failed` | ERROR | `error`, `operation` |
| `[sqlite.coordination_guard] lock poisoned, cannot release leadership` (in-memory coordination only) | ERROR | `subscription` |

The PostgreSQL [event-store migrator](postgres.md#when-to-run-them) emits
`waiting for the EventCore event-store migration lock` at INFO **before**
requesting its transaction-scoped advisory lock. The projection migrator logs
`waiting for the EventCore projection migration lock` with `component` at the
same point. Neither message implies contention or a stalled startup.

Reads through `read_stream_after`, which snapshot-enabled commands use,
omit the INFO event for `read_stream`. Do not count appends as events
written: an empty append checks versions without recording an event.

## Diagnose a store failure

Import `EventStoreError` and `Operation` from `eventcore`.
Match `EventStoreError::StoreFailure { operation, .. }` and use the
[operation's display name](../reference/errors.md#eventstoreerror) as a
metric label. For example, `read_stream` identifies a single-stream read,
`read_events` a global projection read. Count `load_command_state_snapshot`
and `save_command_state_snapshot` separately from reads and appends.

If `err` is a `CommandError::EventStoreError`, bring `std::error::Error`
into scope. `err.source()` gives you the store error;
`err.source().and_then(|store| store.source())` gives you the cause, if
present. For example, if PostgreSQL denies permission to insert an event,
you can downcast the cause to `eventcore::postgres::Error` without a direct
SQLx dependency or a tracing subscriber. The store error's `Display` says
only `append_events operation failed`.
Keep source chains and `Debug` output in restricted diagnostics:
they can contain database details, paths or application data. Do not send
them to clients or use them as metric labels.

For a direct `EventReader` call, inspect the returned store error's source.
`run_projection` instead formats the page error for its poll warning and
`ProjectionError::Failed` message. Keep the backend's error logs or capture
the source in a reader wrapper if you need the cause there.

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
discovered, in read order, including snapshot tail reads.
`attempt` is the number of the retry, starting at 1.
`delay_ms` is the exact delay the command is about to sleep for, which for
exponential backoff is the value after jitter and the `max_delay` cap.
For fixed delays the hook reports the wait after any opt-in `fixed_jitter`;
`max_delay` never caps it.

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
histogram of it shows how contended your streams are. When the executor
exhausts retries, the number inside `ConcurrencyError` is the policy's retry
limit, one less than the attempts made. Time the call in the same wrapper, and keep refusals out of your error
rate: a refused command is the system working.

## What to alert on

Alert on the `command failed after exhausting retries` event or the span's
`outcome="exhausted"`. A command can return `ConcurrencyError` itself, so
counting that variant alone can overstate contention. A steady rate of
exhaustion suggests many commands contend for one stream. The `streams`
field lists the candidates, not the particular stream that conflicted, and
[Concurrency and retries](../concepts/concurrency.md#stream-design-decides-contention)
has the remedies. Retries per executed command is the early warning, because
it rises well before commands start failing. PostgreSQL logs an application
constraint or trigger rejection as `[postgres.database_error]`, not as a
[version conflict](postgres.md#failure-modes).

Alert on store errors. `EventStoreError::StoreFailure` is usually an
infrastructure failure. On SQLite, keep busy errors and lock timeouts
separate from version conflicts. After upgrading from 3.1.0, count stale
appends across connections with [other conflicts](sqlite.md#how-writers-share-a-file),
not as store failures. Any other
`EventStoreError` from `execute` is a defect, most often an event that no
longer deserializes, and repeats on every command over that stream.

Have the [task supervisor](projections-in-production.md#supervise-the-task)
count and alert on failed runs. Count `ProjectionError::LeadershipBusy`
separately: a standby expects it. Report `CoordinationFailed` and
`LeadershipLost` with their source errors. Not every stop emits an ERROR:
a failed initial checkpoint load, for example, is only returned by the
runner. If your alerts watched for the old checkpoint warnings, switch them to
`Retrying checkpoint save` and `Checkpoint save retries exhausted`. Watch
both skip warnings too: a projection can catch up while omitting work.

A healthy projection can still fall behind without reporting an error, so
alert on its lag, which you have to measure.

## Measure projection lag

EventCore has no lag metric, but every backend exposes what lag is made of: a
projector's checkpoint, through
[`CheckpointStore::load`](https://docs.rs/eventcore-types/latest/eventcore_types/trait.CheckpointStore.html),
and the events after a position, through
[`EventReader::read_events`](https://docs.rs/eventcore-types/latest/eventcore_types/trait.EventReader.html).
Add `eventcore-types` from the same revision as `eventcore` for these two
traits and for `EventFilter` and `EventPage`. Import `BatchSize` from
`eventcore`.

On the shipped stores, `read_events` fails the page with
`EventStoreError::DeserializationFailed` if even one selected event does
not decode. To keep the gauge working when a new variant stops a projector,
select by the projector's stored type name but read into a type that accepts
any JSON:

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

This helper selects a single stored name. If your projector accepts
[previous names](schema-evolution.md#recover-history-written-under-an-earlier-name),
measure each distinct name, including the current one. With a positive
`cap`, zero across all names means no selected event was visible after the
checkpoint. It does not prove every earlier event was applied: an explicit
skip advances the checkpoint too, and on PostgreSQL an event can commit
at a lower position because of overlapping writes or clock skew ([#67](https://github.com/jwilger/eventcore/issues/67)).
During a [rebuild in place](projections-in-production.md#rebuild-in-place),
`from_beginning()` leaves the old checkpoint visible until the first save.
Lag can read zero before replay starts, then jump as an earlier position
replaces the old one. [Count applied events](projections-in-production.md#rebuild-side-by-side)
for a stricter check.

To investigate a decode failure, call `read_event_results` with the
projector's event type and the same filter and page. The shipped readers
return one result per selected row. Each `EventDecodeError` identifies the
position, stream and stored type, so you can locate incompatible payloads
without mistaking a page of errors for the end of the log.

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
