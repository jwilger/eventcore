# Write an event store backend

When none of the shipped backends covers your database, implement
EventCore's storage traits yourself and hold the result to the contract suite
the shipped stores pass. You need to know what `execute` asks of a store
([How a command executes](../concepts/command-execution.md)), how version
checks produce conflicts
([Concurrency and retries](../concepts/concurrency.md)) and what a projection
runner needs ([Projections](../concepts/projections.md)).

The guide builds a complete store, `LedgerStore`, that keeps one log in
memory behind a mutex. A store for a real database has the same shape, with
a transaction where this one has a lock.

## Dependencies

A backend depends on `eventcore-types`, which holds the traits and the types
in their signatures, and does not need `eventcore`. Applications can import
`EventStore` from `eventcore`; it is the same trait. Use the same revision
for the backend, the application and the contract suite. These examples
use the development branch after 3.1.0.

```toml
[dependencies]
eventcore-types = { git = "https://github.com/jwilger/eventcore", branch = "main" }
futures = "0.3"
serde_json = "1"
thiserror = "2"
uuid = "1"

[dev-dependencies]
eventcore-testing = { git = "https://github.com/jwilger/eventcore", branch = "main" }
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync"] }
```

If you validate configuration or identifiers in a backend, import the
constructor errors alongside their types from `eventcore_types`:
`StreamIdError`, `StreamPrefixError`, `StreamPatternError`,
`CommandStateSnapshotIdError` and `BackoffMultiplierError`. Applications can
import the same errors from `eventcore` and propagate them without first
turning them into strings.

## The four traits

| Trait | Used by | What it must provide |
| --- | --- | --- |
| [`EventStore`][event-store] | `execute` | Read one stream in order. Append to several streams atomically with a version check. Optionally keep command-state snapshots. |
| [`EventReader`][event-reader] | `run_projection` | Read events of all streams in one order, in pages, after a position, with filters. |
| [`CheckpointStore`][checkpoint-store] | `run_projection` | Save and load one position per projector name. |
| [`ProjectorCoordinator`][projector-coordinator] | `run_projection` | Grant leadership of a projector name to one runner at a time. |

Only `EventStore` is needed to run commands. Implement the other three on the
same type if you want [`run_projection`][run-projection] to work with your
store, because it takes a single value that provides all of them. After
3.1.0, you need no extra wrapper to share a `Send + Sync` backend between
tasks. `Arc<T>` forwards the traits your backend implements, including
its snapshot methods, per-row read results and leadership hooks.

## Decide how events are stored

Each event needs a version, its place within its stream, counted from one.
An empty or unknown stream is at version zero.

Each event needs a
[position](../concepts/streams.md#versions-and-positions), a
[`StreamPosition`][stream-position] that places it in one order across all
streams. `StreamPosition` wraps a UUID and compares as one. An event
appended later must compare greater than every event a reader could already
have been given. If your database lets a transaction obtain its position
before it commits, a later position can become visible first, and a
projector that has moved past it never sees the earlier one. The shipped
PostgreSQL UUID reader has this defect ([#67]). Its use with `run_projection`
is deprecated. Forward `EventReader::PROJECTION_DEPRECATION` if you wrap it.
For a new backend, assign positions in commit order.

Each event is stored as JSON plus its type name. EventCore serializes the
event before it calls you and hands you the text.

`LedgerStore` gets all three from one vector: an event's index in the log is
its position, and its version is its rank among the events of its stream.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/custom_backend.rs:storage}}
```

## Implement `EventStore`

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/custom_backend.rs:event_store}}
```

Preserve backend errors with `EventStoreError::store_failure(operation, err)`.
The constructor takes an `Operation` and a source that implements
`Into<Box<dyn std::error::Error + Send + Sync>>`. Pass the error itself,
not its display string, so the caller can inspect its type through
`Error::source`. If there is no underlying error, construct
`EventStoreError::StoreFailure { operation, source: None }`. See the
[operation table and migration notes](../reference/errors.md#eventstoreerror).

### `read_stream`

Return the events of one stream, oldest first, as an
[`EventStream<E>`][event-stream]. `EventStream::new` wraps any
`futures::Stream` of `Result<E, EventStoreError>` that is `Send + 'static`,
so a database cursor can be streamed row by row if the stream owns its
connection. `execute` folds events as they arrive. For simplicity the example
`LedgerStore` collects them into a vector first, which costs memory in
proportion to stream length. For a long-lived store, follow the shipped
in-memory and file stores instead: record the end of the stream when the
read opens, then fetch one payload per poll and decode it outside the lock.
If the stream shares a connection with other calls, do not hold it while
waiting for the consumer. [SQLite](sqlite.md#read-a-stream-without-holding-the-connection)
fixes the end in the first query and releases the connection after fetching
each bounded page. Once fixed, the end must not move with later appends.

A stream that does not exist is an empty stream: return `Ok` with no items.
If the stream cannot be opened at all, return
`Err(EventStoreError::store_failure(Operation::ReadStream, err))`. Use the
same operation for `read_stream_after`. If a stored event does not
deserialize into `E`, yield
`Err(EventStoreError::DeserializationFailed { .. })` as an item. Do not skip
the event: a command that rebuilt its state from a history with a hole in it
would decide on false premises.

For both `read_stream` and `read_stream_after`, deserialize the stored JSON
into `E` even if you have the original Rust value. Accept any payload that
`E` can decode. Do not compare Rust types or filter by `event_type`: the
stored name routes events to projections, not commands.

The number of events `execute` receives from `read_stream` is the version it
will expect when it appends, so `read_stream` and the version check in
`append_events` must count the same way.

`read_stream_after`, used when a command resumes from a
[snapshot](../concepts/snapshots.md), has a default implementation that
calls `read_stream` and discards a prefix. Override it when your storage can
seek to a version directly.

### `append_events`

This method carries the guarantees the rest of EventCore builds on. It
receives a [`StreamWrites`][stream-writes], which gives you:

- `expected_versions()` maps every stream in the command's
  [consistency boundary](../concepts/streams.md#the-consistency-boundary) to
  the `StreamVersion` the command saw, including streams it read and did not write.
- `into_entries()` returns a `Vec<StreamWriteEntry>` in the order the command
  emitted the events, each with its `stream_id`, its `event_type` name and its
  payload in `event_data`, a `serde_json` raw value whose `get()` returns
  the JSON text.

An implementation must do all of the following.

1. **Check every stream in the map.** On any mismatch between expected and
   current version, return `EventStoreError::VersionConflict` with the
   stream and both versions, and write nothing. Streams that receive no
   event count too: a command that read a member's stream to check the loan
   limit, and writes only to a copy's stream, must still fail if the
   member's stream moved.
2. **Write all or nothing**, across all streams.
3. **Make the check and the write one atomic step.** No other append may
   change one of those streams in between. A `SELECT` of the current version
   followed by an `INSERT`, in a transaction at the default isolation level
   of most databases, does not satisfy this, because two transactions can
   both pass the check. Use a lock per stream or a serializable transaction.
   A unique constraint on `(stream_id, version)` alone cannot protect a
   stream that receives no insert.
4. **Assign versions without gaps**, and positions in commit order.
5. **Report other failures as `StoreFailure`**, with the cause and the step
   that failed: `BeginTransaction`, `SetExpectedVersions`, `AppendEvents`
   or `CommitTransaction`.
   `execute` retries only `VersionConflict`, so a lost race reported as
   `StoreFailure` reaches the caller as an error where a retry would have
   succeeded, and an unrelated error reported as `VersionConflict` is
   retried to no purpose. For a duplicate key error, check which constraint
   failed and verify that a registered stream changed before reporting a
   conflict. [SQLite](sqlite.md#how-writers-share-a-file) takes the write
   lock before checking versions rather than inferring a conflict from a
   busy database.

`LedgerStore` satisfies all five by holding one mutex from the first check to
the last push. The return value, `EventStreamSlice`, is a unit struct.

Do not return early when there are no events. Check all expected versions
atomically and return success without writing only if they all match.
`execute` uses this empty append both for
[commands that emit nothing](../concepts/command-execution.md#commands-that-emit-nothing)
and for errors from `handle` after reading more than one distinct stream.
A `VersionConflict` in either case lets `execute` retry the decision.

Enforce the trait's append-only rule in the database too. Check more than
`UPDATE` and `DELETE`: [PostgreSQL](postgres.md#what-the-migrations-create)
needs a separate statement trigger for `TRUNCATE`, and
[SQLite](sqlite.md#protect-stored-events) can replace a row on insert.
Test that these operations fail and leave the original events intact.

### Snapshot methods

`load_command_state_snapshot` and `save_command_state_snapshot` default to
loading nothing and saving nothing, and commands that opt into snapshots
then rebuild their state from the first event every time.

To support snapshots, store one `CommandStateSnapshot` per
`CommandStateSnapshotId`, and replace a stored snapshot only when the new
one `covers` it, meaning its recorded stream versions are all at least as
high. That keeps a command that lost a retry race from overwriting a newer
snapshot with an older one. If merging or switching histories can change
which events a version covers, verify the ordered prefixes on load. Treat a
mismatch as no snapshot, including when comparing versions before a save.
If you can read the stored bytes but cannot decode a `CommandStateSnapshot`,
warn with `snapshot_id`, return `Ok(None)` on load and treat the record as
absent when saving. Otherwise an invalid record can block its own replacement.
Leave the state and checkpoint payloads to the command. If it cannot decode
them, `execute` [replays in full](../concepts/snapshots.md#when-a-snapshot-cannot-be-decoded),
but the record's versions still count for `covers`.

Do not turn storage failures into cache misses. Report them as `StoreFailure`
with `Operation::LoadCommandStateSnapshot` or `Operation::SaveCommandStateSnapshot`,
not as stream reads or appends.

## Implement `EventReader`

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/custom_backend.rs:event_reader}}
```

Both `EventReader` methods select the same page from all streams in
ascending position order. From the
[`EventPage`][event-page], honor `after_position()` as an exclusive lower
bound and `limit()` as the maximum number of events. `run_projection` asks
for pages of 1,000 with `EventFilter::all()`. It leaves `event_type()` unset
so the reader selects the routing keys declared by the projector's event type.

Honor the [`EventFilter`][event-filter]'s `stream_prefix()` or
`stream_pattern()` when present. Compare a prefix literally and
case-sensitively, including `_` and `%`. Match the whole stream ID exactly
as `StreamPattern::matches` does. For example, `[!0]` excludes `0`, `[^0]`
selects `^` or `0`, and `**/x` includes `x` as well as `a/x`. A database's
native glob or regex operator may use different rules. The contract suite
compares your reader's selections with the Rust matcher.

Use `filter.event_type_names::<E>()` for the routing keys. It returns the
explicit override alone or, by default, the current and previous names of
`E`. Test membership, not multiplicity: even if a name is repeated, return
each matching row once. Use one order, cursor and limit across all names.

Filter before applying the limit. A row stored under another type name does
not take a slot. A selected row that fails to decode **does** take a slot:
never drop it. Otherwise a page of incompatible events looks like the end of
the log, and a later good event can hide a gap in a projector's history.

Implement `read_event_results` first, as `LedgerStore` does. Return one
`EventRead<E>` per selected row: `Ok((event, position))` or an
`Err(EventDecodeError)` with the position, stream ID, stored type name and
decoder detail. `EventDecodeError::at_position` attaches that metadata to a
JSON decode result. If you cannot read the page or identify a row's
position, return an outer error instead. If your reader uses `EventStoreError`,
report storage failures in either method with `Operation::ReadEvents`, even
when the filter selects only one stream. The runner retries a failed poll;
it offers individual decode errors to `Projector::on_decode_error` in order.

For `read_events`, collect those results into a single `Result`. One
incompatible row must fail the page. Like the shipped readers, `LedgerStore`
converts the first `EventDecodeError` into
`EventStoreError::DeserializationFailed`.

If you are upgrading an existing backend, the default `read_event_results`
wraps successes from `read_events` and propagates page errors. It cannot
recover missing rows or turn a page error into a per-row decision. Override
it in the backend and forward it in [wrappers](file-store.md#run-a-projection).

`run_projection` requires the associated `Error` type to implement
`Display`. The error types of the next two traits must implement
`std::error::Error + Send + Sync + 'static`.

## Implement `CheckpointStore`

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/custom_backend.rs:checkpoints}}
```

`load` returns the position last saved under a name, or `None`, and `save`
replaces it. The runner saves after each applied or explicitly skipped
event. Make `save` cheap and safe to repeat: if a write commits but its
acknowledgment is lost, the runner retries the same position. It does not
reapply the event or process the next one while retrying. Exhaustion fails
the run; by default a restart resumes from whatever `load` returns.

With `from_beginning()` the runner acquires leadership but skips `load`.
The first guarded save can replace a later position with an earlier one.
Do not implement saves as a maximum of old and new positions: that would
hide progress during a [rebuild](projections-in-production.md#rebuild-in-place).
With no save, the old position remains.

## Implement `ProjectorCoordinator`

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/custom_backend.rs:coordinator}}
```

`try_acquire` returns a guard or an error. Do not wait for another holder to
let go. The runner tries once. Implement the following hooks to tell it
what happened and how to keep working under the guard:

- `is_contention(error: &Self::Error) -> bool` defaults to `false`. Return
  `true` only when the error confirms another holder has the lock. The runner
  then returns `ProjectionError::LeadershipBusy { projector }`. Otherwise it
  returns `ProjectionError::CoordinationFailed` with the error as its source.
  If you keep the default, even a busy lock looks like a failure to a standby.
- `check_leadership(&self, guard: &mut Self::Guard)` defaults to `Ok(())`.
  Override it if leadership can lapse while the guard lives. The runner
  checks after each read, checkpoint operation or sleep, before resuming
  the pipeline. An error stops the run with `ProjectionError::LeadershipLost`
  and preserves the error as its source.
- `save_checkpoint_on_session(&self, guard: &mut Self::Guard, name: &str, position: StreamPosition)`
  returns `None` by default. That tells the runner to call `CheckpointStore::save`.
  A standalone coordinator need not implement `CheckpointStore`. If leadership
  can lapse, tie the write itself to the guard, including on retries. Return
  `Some(Ok(()))` on success and `Some(Err(error))` with the coordinator error
  on failure. **Never return `None` on failure.** PostgreSQL writes through
  the session holding the lock. A check followed by a write on a different
  session leaves a window for another runner to take over. The runner retries
  the save only if the leadership check succeeds.

After acquiring leadership, `run_projection` awaits `backend.release(guard)`
before returning either success or failure. The default implementation drops
the guard synchronously, which is enough for `LedgerStore`. Override
`ProjectorCoordinator::release` if unlocking takes asynchronous work. Return
any error to the runner: it [logs a warning](observability.md#projections)
without changing the run result.

**Upgrading a wrapper:** Forward `try_acquire`, `is_contention`,
`check_leadership`, `save_checkpoint_on_session` and `release` to the wrapped
backend. The defaults let an old wrapper compile while silently dropping
its backend's contention classification, session checks or guarded writes.

Cancellation can drop the guard without finishing `release`. Make `Drop`
safe without a runtime or a spawned task. For example, [PostgreSQL](postgres.md#projector-leadership)
discards the session rather than recycling a connection that may still hold
the lock. The server can take time to notice. A killed process may never run
`Drop`, so the storage system must also release the lock on its own. A row
in a table that says "taken" stays taken after a crash.

`LedgerStore`'s coordinator, like the in-memory store's, knows only about
runners that share the same store value. If several processes can reach your
storage, they must also share the lock. For example, a file-backed
[SQLite store](sqlite.md#projector-leadership) locks a file next to the
database, one per projector name.

## Prove it with the contract suite

`eventcore-testing` packages the behavior every backend must have as one
macro. Give it a name for the generated test module and three factories,
each an expression that can be called with no arguments. Factories can
use imported types or functions defined next to the macro. Absolute paths
work too. Explicit `super::` paths start inside the generated module.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/custom_backend.rs:contract_suite}}
```

[`backend_contract_tests!`][contract-suite] expands to 34 Tokio tests on a
multi-threaded runtime, and later releases may add more. Each test calls a
factory and expects a store to itself, so a durable backend's factory must
return a store on fresh storage, such as a new temporary directory or a
newly created database. The factories are synchronous: if creating your
store is asynchronous, block inside the factory with
`tokio::task::block_in_place` and the current runtime handle.

### What passing proves

The suite checks ordered stream reads, `VersionConflict` for a stale
expected version on any stream in the map, all-or-nothing multi-stream
appends, errors for incompatible events in
`read_stream` and `read_events`, paging and filtering, round trips for snapshots
and checkpoints with no older snapshot replacing a newer one, and leadership
that is granted once without blocking and can be acquired again after release.
The suite also checks that an append with no events rejects a stale expected
version and succeeds with current versions.

One test appends twice in sequence and expects the second append to fail
with a stale version. Two more tests repeatedly release writers together
at a barrier on one shared store. One races appends to a single stream;
the other races multi-stream batches that overlap on one stream. Exactly
one append must succeed per race and every other writer must get
`VersionConflict`. Only the winner's events may appear, with no partial
writes to the losers' other streams.

`read_stream_decodes_stored_json_contract` checks both full and suffix reads.
The writer omits a required field when serializing, so reading the event as
the writer's own type must fail. A compatible type with a different name
must be able to read the same JSON.

For a store that uses the default snapshot methods, change the last argument
to `snapshots = disabled`. Instead of testing persistence and monotonicity,
the suite checks that saving succeeds and loading the same ID still returns
`None`. Both modes check missing snapshots and suffix reads. If you omit the
argument, the macro still checks persistence, as it did in 3.1.0.

### What passing does not prove

A barrier starts the writers together but cannot force a particular
interleaving. Sharing one store does not guarantee separate connections:
a mutex inside the store can hide a race between two instances. Here is a
single-stream race you can adapt. The `LedgerStore` clones share one lock:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/custom_backend.rs:racing_appends}}
```

For a database backend, give each writer a separate connection to the same
database. Repeat both races across processes too if your backend supports
that. Read back every affected stream to catch partial writes.

**Upgrading from 3.1.0:** Rerun the macro; the old suite tested stale
versions only in sequence ([#108]). If you call contract functions by hand,
add both races as well as keeping the sequential check.

`selected_decode_failure_contract` checks that `read_events` fails rather
than returning an empty page. The extra test in the example calls
`test_positioned_decode_failure` to check `read_event_results` with a bad
row between two good ones. It compares all three positions with a compatible
reader's page and checks that only the middle result is an error. This test
is separate because the default method only supports page-level errors.

The suite also does not start a second process, restart your store, cut a
connection in mid-transaction or try to modify a stored event. Durability,
crash recovery and cross-process leadership need tests of your own;
[Test for conflicts and failures](testing-failures.md) shows the wrappers
that inject store failures into commands.

Last, run your application's commands and a projection on the store through
`execute` and `run_projection`, the path your users take.

[event-store]: https://docs.rs/eventcore-types/latest/eventcore_types/trait.EventStore.html
[event-reader]: https://docs.rs/eventcore-types/latest/eventcore_types/trait.EventReader.html
[checkpoint-store]: https://docs.rs/eventcore-types/latest/eventcore_types/trait.CheckpointStore.html
[projector-coordinator]: https://docs.rs/eventcore-types/latest/eventcore_types/trait.ProjectorCoordinator.html
[run-projection]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[stream-position]: https://docs.rs/eventcore-types/latest/eventcore_types/struct.StreamPosition.html
[event-stream]: https://docs.rs/eventcore-types/latest/eventcore_types/struct.EventStream.html
[stream-writes]: https://docs.rs/eventcore-types/latest/eventcore_types/struct.StreamWrites.html
[event-page]: https://docs.rs/eventcore-types/latest/eventcore_types/struct.EventPage.html
[event-filter]: https://docs.rs/eventcore-types/latest/eventcore_types/struct.EventFilter.html
[contract-suite]: https://docs.rs/eventcore-testing/latest/eventcore_testing/contract/index.html
[#67]: https://github.com/jwilger/eventcore/issues/67
[#108]: https://github.com/jwilger/eventcore/issues/108
