# Command-state snapshots

A command-state snapshot saves a command's folded state so that later
executions fold only the events recorded since. It is an optional
optimization with real costs and several known defects, and most commands
should leave it off. This chapter covers how a command opts in, exactly when
a snapshot is written and used, and how to tell whether a command needs one.
It depends on [How a command executes](command-execution.md), in particular
[the order of the fold](command-execution.md#the-order-of-the-fold).

## The problem

Every attempt of every command reads each of its streams from the first event
and calls `apply` once per event, so the cost of a command grows with the
length of the streams it reads. For most streams that never matters: a
member's stream holds a few dozen events. It starts to matter for a stream
that lives for years and is read often. A popular copy is lent and returned
again and again, and the automation that reserves a returned copy for the next
member in line runs after every return, folding the whole history each time to
learn two things: whether the copy is on the shelf and who is waiting.

A command-state snapshot is a stored copy of a command's state together with
the version of each stream that state covers. With one available, EventCore
restores the state and reads only the events after those versions.

A snapshot is a cache of a fold. The events remain the only record of what
happened, and a snapshot that is lost costs one full replay. It is also
private to a command: it holds that command's `State` type and is of no use to
any other reader of the stream.

## Opting in

A command opts in by overriding three methods of
[`CommandLogic`](https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html)
that have defaults. The listing is the tutorial's `ReserveCopy` with those
three methods added and serde derives on its state:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/snapshots.rs:reserve_copy}}
```

`command_state_snapshot_id` returns the key the snapshot is stored under, or
`None` (the default) for ordinary full replay. A
[`CommandStateSnapshotId`](https://docs.rs/eventcore/latest/eventcore/struct.CommandStateSnapshotId.html)
is a trimmed, non-empty string of at most 255 characters. Returning `None`
when the key would be too long, as `.ok()` does here, falls back to full
replay for that execution.

`serialize_command_state_snapshot` and `deserialize_command_state_snapshot`
convert the state to and from a `serde_json::Value`, and deserializing what
was serialized must give a state that behaves identically. Both defaults
return `ValidationError`. Leaving the default serializer in place fails even
a short replay: EventCore serializes a checkpoint after each stream. Leaving
the default deserializer in place forces a full replay whenever EventCore
tries to restore saved state.

### Choosing the snapshot ID

Two executions that return the same snapshot ID share a snapshot, so the ID
must determine everything that shapes the state.

It names the identity of every stream the command reads. `ReserveCopy` reads
one copy's stream, so the copy is in the key, and a two-stream command needs
both stream IDs. It names any other command field that `apply` or the stream
resolver consults: if `apply` compared events with `self.member`, then
`member` would shape the state and belong in the key. It names the command,
because two different commands over the same stream have different `State`
types, hence the `reserve-copy` prefix. And it carries a version of the
state's shape, hence `v1`.

Change `v1` to `v2` when you make an incompatible change to `ReservationState`
or change what `apply` computes from earlier events. EventCore can recover
when the old state fails to decode. It cannot tell that a field which still
decodes now means something different. A new key forces a replay rather than
silently using the wrong state. Old snapshots stay in the store, unused.

## When a snapshot is written and used

With a snapshot ID in hand, `execute` replaces the read phase of each attempt
with these steps:

1. **Load** the snapshot stored under the ID.
2. **If there is no usable snapshot**, replay all streams in the usual order. If the total
   number of events folded, across all streams, is at least
   [`COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD`](https://docs.rs/eventcore/latest/eventcore/constant.COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD.html)
   (100), save a snapshot of the result.
3. **If it is usable**, restore it and read, for each stream, only the events
   after the version the snapshot recorded. If any stream has new events, fold
   them in and save a replacement snapshot. If none has, use the stored state
   as it is and save nothing.
4. **Continue as usual**: call `handle` and follow the same
   [append and retry rules](command-execution.md#the-lifecycle-of-one-attempt)
   as for a full replay.

The threshold applies to a full replay, including one that rebuilds an
unusable snapshot. When catching up a usable snapshot, even one new event
triggers a save.

The snapshot is saved before `handle` runs, and it is kept whatever `handle`
then decides. It records how far the command read in each stream, even if
this command is refused, returns no events, or loses a race. The test below
runs `ReserveCopy` twice against a copy with a long history. The second run
records nothing, and the snapshot still moves forward:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/snapshots.rs:snapshot_lifecycle}}
```

### Several streams and replay checkpoints

With more than one stream, a single saved state is not enough, because of the
fold order. State is built stream by stream: all of the first stream, then all
of the second on top of it. Suppose a snapshot covers stream A through version
40 and stream B through version 10, and A then gains an event. The correct
state is A's 41 events followed by B's 10. The saved state is A's 40 followed
by B's 10, and A's new event cannot be applied on top of it, because that
would apply it after B's events, an order a full replay would never produce.
EventCore does not assume your `apply` gives the same result in both orders.

A snapshot therefore also stores a replay checkpoint after each stream: the
state as it stood when that stream had been folded, and the versions covered
so far. Catching up walks the streams in replay order. For each stream,
EventCore restores the checkpoint taken after it and reads the stream's new
events. If there are none, it moves to the next stream. At the first stream
that has new events, it folds them onto that stream's checkpoint and then
replays every later stream in full, discarding and rebuilding their
checkpoints.

A change in the last stream costs only its tail, and a change in the first
costs a full replay of every stream after it, so declaring the streams that
change most often last keeps the common case cheap. Reordering a declaration
also changes the fold order, so it is safe only for an `apply` that gives the
same state in either order, as
[the order of the fold](command-execution.md#the-order-of-the-fold) advises.

Dynamically discovered streams go through the same mechanism. Before using a
snapshot, EventCore derives the replay order again from the declarations and
the resolver, using the checkpoint states, and checks that it matches the
order the snapshot was built in. Each checkpoint must list exactly the
streams folded so far, at the versions recorded in the final snapshot.
Otherwise, a checkpoint that reports version 49 for a state that already
includes event 50 could cause event 50 to be folded twice. A mismatch in
order or versions triggers a warning and a full replay. This check cannot
detect arbitrary changes to the state that still decode successfully.

The [stream limit](streams.md#discovering-streams-at-run-time) applies even
when a snapshot covers the whole history. Declared and discovered streams
count once per distinct ID in the attempt. A cached stream set that exceeds
`RetryPolicy::max_streams` triggers full replay: newer events may have changed
which streams are needed. If the actual declarations or discoveries exceed
the limit, `execute` returns `CommandError::ValidationError` without calling
`handle`, saving a snapshot, appending events or retrying.

### When a snapshot cannot be decoded

Return an error from `deserialize_command_state_snapshot` if you cannot
interpret the saved state. For example, return `CommandError::ValidationError`
for an unsupported schema. Unlike in 3.1.0, `execute` logs a warning with
`snapshot_id` and discards the entire snapshot for this attempt. This applies
to the final state and to any replay checkpoint, including one decoded to
check the replay order or reconstruct which streams the resolver discovered.

The fold starts over from `State::default()` and the declared streams.
EventCore reads each stream from its first event and discovers related
streams afresh. At 100 or more events in total it saves the rebuilt snapshot
under the same ID, subject to the [coverage check](#conflicts-and-correctness).
Below 100 it saves nothing, so a later execution may warn and replay again.

The store can also fail to parse the snapshot record itself, before the
command sees any state. PostgreSQL, SQLite and the file store warn and treat
such a record as absent, both on load and when comparing versions for a
save. There are no usable versions to protect in that case.

The fallback is specific to the cache. An I/O or database failure, an
undecodable **event**, an error from `serialize_command_state_snapshot` or
a failed replacement write still stops the command before `handle` runs.

## Conflicts and correctness

A snapshot does not weaken the consistency guarantee. The expected versions
sent with the append are the
snapshot's versions plus the events read since, so they are the true versions
as of this attempt's read, and the store checks them exactly as it does for a
full replay. The tail is always read. The file store also checks that a
[merge has not changed the saved prefix](#which-backends-store-snapshots).

The store checks every expected version even when `handle` returns no
events. If `handle` returns an error, `execute` makes the same check with an
empty append whenever the attempt read more than one distinct stream. A
version conflict in either case follows the usual retry policy. Each retry
loads the snapshot again and catches up from the first changed stream.

For a valid record, the replacement must cover at least the stored version
of every stream in that record. This holds even if the command cannot decode
the state inside it. A slow attempt that read older history therefore cannot
overwrite a newer snapshot with an older one.
The rule has a consequence for snapshot IDs: if two executions under one key
read different sets of streams, the snapshot from one may never be replaced by
the other, which is one more reason the key must determine the streams.

### What the snapshot path does not report

A command with a snapshot ID is observed less well than one without, a known
defect ([#63]). The [metrics hook](concurrency.md#observing-retries) is called
with the declared streams only and not the discovered ones, and no `tracing`
events are emitted for retries, for success or for exhausted retries, so a
dashboard built on EventCore's retry warnings shows a snapshotted command as
never conflicting. Until that is fixed, count retries for these commands from
`ExecutionResponse::attempts()` and from `ConcurrencyError` at the call site.

## Which backends store snapshots

| Backend | Storage | Lifetime |
| --- | --- | --- |
| `eventcore-memory` | A map inside the store value | Until the store is dropped |
| `eventcore-sqlite` | Table `eventcore_command_state_snapshots`, created by `migrate()` | Durable |
| `eventcore-postgres` | Table `eventcore_command_state_snapshots`, created by the migrations | Durable |
| `eventcore-fs` | One file per snapshot under `.eventcore/snapshots/` | Durable on this machine; gitignored, never merged |

An event store that does not implement snapshot storage inherits default
methods that load nothing and save nothing, so a command with a snapshot ID
still works there and replays in full every time.

**After 3.1.0**, `DeterministicConflictStore` and `ChaosEventStore` forward
`read_stream_after`, `load_command_state_snapshot` and
`save_command_state_snapshot` to the wrapped store. To test reuse, seed 100
events and [force one conflict](../how-to/testing-failures.md#force-a-version-conflict).
The first attempt can save a snapshot before its append is rejected. With
no other writes, the retry can restore it without folding those events
again. Use `inner()` to inspect the saved record without risking an injected
failure: `ChaosEventStore` can fail snapshot loads, saves and tail reads.

For a custom store that keeps the defaults, pass `snapshots = disabled` to
[`backend_contract_tests!`](../how-to/custom-backend.md#prove-it-with-the-contract-suite).
The suite checks that a save succeeds but a subsequent load still returns
`None`. Otherwise it checks that the newest snapshot survives a stale save.

Snapshot storage is on the execution path. A storage failure stops the
command before `handle` runs, even if all events are readable. Look for
`Operation::LoadCommandStateSnapshot` or `Operation::SaveCommandStateSnapshot`
on the [store failure](../reference/errors.md#eventstoreerror). A storage
failure reading the stream after the snapshot still reports
`Operation::ReadStream`.

A file-store merge can change which events are the first 100 in a stream.
Suppose a hold from another desk lands before the hundredth event. Restoring
state at version 100 and reading only the tail would miss the hold and fold
one of the original events twice. The file store checks a fingerprint of the
ordered event IDs through each saved version. If any prefix changed or is
now shorter, the entire snapshot counts as absent, including for the next
save. A command replays in full and can save a replacement even at lower
versions. A new event *after* the saved prefix only requires normal catch-up.

Files written by EventCore 3.1.0 lack these fingerprints and are ignored.
[Pause work before merging](../how-to/file-store.md#prepare-the-directory),
then refresh or reopen the store to check snapshots against the new history.

## What must not go in a snapshot

A snapshot is the serialized `State`, so these are constraints on the state of
a command that opts in.

Do not include secrets. The state is stored as plain JSON next to the events,
once per stream as well as once overall, protected only by whatever protects
the store.

Do not include anything that is not a function of the events and the fields
named in the snapshot ID. State that depends on the time of execution, on
configuration, or on a command field missing from the key will be wrong for
the next execution that restores it.

Do not include more than `handle` needs, because the state is serialized and
deserialized often. A full replay serializes it once per stream to build the
replay checkpoints, whether or not a snapshot ends up being saved, and an
execution that uses a snapshot decodes the final state and all checkpoints
before reading any tails. It serializes again if it finds new events. A state that keeps every past loan
so as to count the open ones turns a cheap fold into an expensive snapshot.

## When to leave snapshots off

Leave them off by default. A snapshot pays for itself when a command runs
often, against streams that hold hundreds of events or more, with the same
set of streams each time. Take away any one of those and it costs more than
it saves.

On short streams the first snapshot is never written, because the total stays
below the threshold of 100 events. The command still pays on every execution
for a snapshot lookup and for one serialization of the state per stream.

When the stream set rarely repeats, snapshots are written and not read.
`LendCopy` reads one copy and one member, so its key would name both, and a
snapshot would be reused only when the same member borrows the same copy
again. Almost every execution would replay in full and then save a snapshot
nobody loads.

When the streams change between nearly every execution, each run pays for a
load, a tail read per stream and a save. That is worth paying to avoid
folding thousands of events and not worth paying to avoid folding fifty.

A snapshot shortens one command's read and does nothing else. The stream is as
long as before for every other command and every projector, and contention on
it is unchanged. EventCore has no operation that closes, archives or truncates
a stream, so a history that grows without end is bounded only by how you
choose stream IDs.
[Design guidelines](design-guidelines.md#bound-a-long-history-by-starting-a-new-stream)
shows how to start a new stream for each period.

[#63]: https://github.com/jwilger/eventcore/issues/63
