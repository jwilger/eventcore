# Test for conflicts and failures

The tests in this guide make things go wrong on purpose: a command loses a
race, a store fails, commands run at the same moment, a projector meets an
event it cannot apply, an automation is interrupted. The tutorial's
[Testing](../tutorial/07-testing.md) chapter covers the other half, a
command's decisions given a history, with `TestScenario`; read it first.
`TestScenario` owns its store and retry policy, so it has nowhere to inject a
fault, and these tests instead call
[`execute`](https://docs.rs/eventcore/latest/eventcore/fn.execute.html) and
[`run_projection`](https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html)
against stores you assemble.

## Set up

The fault-injecting stores are in `eventcore-testing`. Use the same Git
revision for all EventCore crates as in the [tutorial](../tutorial/01-first-command.md#set-up-the-project).
After 3.1.0 you can import `EventStore`, `EventStoreError`, `Operation` and
the projector's `MaxRetryAttempts` directly from `eventcore`.

```toml
[dev-dependencies]
eventcore-testing = { git = "https://github.com/jwilger/eventcore", branch = "main" }
eventcore-memory = { git = "https://github.com/jwilger/eventcore", branch = "main" }
```

Give tests a retry policy with a short fixed delay. The default backs off
exponentially with jitter, which makes a test that exhausts its retries slow
and its timing variable:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:fast_policy}}
```

Run the command through `DeterministicConflictStore` or `ChaosEventStore`
and inspect the underlying store. **After 3.1.0**, both wrappers expose
`inner() -> &S`, even when you moved the backend into the wrapper. Use
`store.inner()` to seed history or check a snapshot without triggering the
wrapper's faults.

The tests read back what was written with `recorded`, a helper that runs a
one-off projector under a name you choose and returns the events it received.
Batch mode drains pages of up to 1,000 events until it reads an empty page.
Finish the writes before calling `recorded` if you want to assert an exact
count: a batch is not a snapshot.

**After 3.1.0**, you can also use a fresh
[`EventCollector::new`](../tutorial/07-testing.md#collect-events-with-eventcollector)
for each independent read. Check `run_projection` succeeded before inspecting the vector:
a failed run may have collected only part of the history. Reusing a name with
`EventCollector::named` (also new after 3.1.0) resumes from that name's
checkpoint instead.

Both wrappers forward each projection trait the wrapped type implements,
without injecting faults. When it implements all three, pass the wrapper
itself by reference to `run_projection`:

- `EventReader` preserves both page reads and per-row decode results, as
  well as the backend's deprecation warning.
- `CheckpointStore` loads and saves the same checkpoints as the backend.
- `ProjectorCoordinator` forwards `try_acquire`, `is_contention`,
  `check_leadership`, `save_checkpoint_on_session` and `release`.

To test a failure in those steps,
[wrap the relevant operation yourself](#test-decoding-and-checkpoint-writes-separately).

## Force a version conflict

[`DeterministicConflictStore`](https://docs.rs/eventcore-testing/latest/eventcore_testing/deterministic/struct.DeterministicConflictStore.html)
rejects the first *n* appends that register at least one stream, then passes
later appends through. That exercises the retry loop of `execute` without
any concurrency:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:forced_conflicts}}
```

`attempts()` counts every attempt, so two conflicts give three. The wrapper
shares its conflict budget across commands, so build one per command under test.
A validation-only append counts: it registers expected versions even though
it writes no events. An empty `StreamWrites::new()` with no registrations
uses up no conflicts.

Both test stores report `VersionConflict` for the **first registered stream**,
even if all the events go to another stream. `expected` is the version you
registered. Only `actual` is invented: it is `expected + 1`, wrapping to
zero at `usize::MAX`. Neither wrapper consults the backend to produce it.

Set the count above the retry limit to test exhaustion:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:exhaustion}}
```

The number inside `ConcurrencyError` is the policy's retry limit. A test of
the calling code, such as a handler that must answer 503, needs no more.

An injected conflict leaves the streams unchanged. Without another writer,
the retry sees the same history and makes the same decision. This tests the
retry loop, not how the command responds to a change in its streams.

## Interleave a rival write

To test that decision, let a second command commit between the first one's
read and its append. No library type does this; build it on
[`eventcore::EventStore`](custom-backend.md#implement-eventstore):

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:racing_store}}
```

`RacingStore` runs the rival once, immediately before the first append,
against the store it wraps. The append that follows carries stale versions, the real
store reports a version conflict, and the retry reads what the rival wrote:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:rival_write}}
```

The test is deterministic and needs one thread. Use `RacingStore` when you
know which interleaving threatens a rule and want to pin it down, the forced
conflict when only the retry loop or the caller is under test, and
[concurrent tasks](#race-real-commands) when you want to know that a rule
holds under whatever interleavings a real runtime produces.

Like `RacingStore`, both library wrappers now forward all five `EventStore`
methods unless they inject a fault. In a wrapper of your own, forward
`read_stream_after`, `load_command_state_snapshot` and
`save_command_state_snapshot` as well as `read_stream` and `append_events`.
Otherwise the defaults can silently turn a test of
[command-state snapshots](../concepts/snapshots.md#which-backends-store-snapshots)
into a test of full replay.

## Inject store failures

[`ChaosEventStore`](https://docs.rs/eventcore-testing/latest/eventcore_testing/chaos/struct.ChaosEventStore.html)
fails operations at random, according to a
[`ChaosConfig`](https://docs.rs/eventcore-testing/latest/eventcore_testing/chaos/struct.ChaosConfig.html).
`with_failure_probability` can produce `EventStoreError::StoreFailure` on
any of the five `EventStore` methods, including a tail read, a snapshot load
or save, or an append with no registrations. `with_version_conflict_probability`
applies only to [appends with registered streams](#force-a-version-conflict).
If both faults are chosen, the conflict wins. Both probabilities default to zero.

`ChaosConfig::deterministic()` fixes the seed, not the order in which
concurrent calls arrive. To reproduce a failure, use the same build and
make the calls in the same order.

Both setters clamp values to 0.0 through 1.0, including infinities, and turn
`NaN` into zero. That can silently disable the fault you meant to test. To
catch a bad calculation, check the result with `FailureProbability::try_new`
or `VersionConflictProbability::try_new` first. Both reject nonfinite values
and numbers outside the inclusive range.

Set the failure probability to 1.0 to fail every command-store call:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:store_failure}}
```

Here the first stream read fails before the real store runs, so the injected
failure has `source: None`. Match `StoreFailure { operation: Operation::ReadStream, .. }`
to check the step. A command with a snapshot ID would fail earlier, at
`Operation::LoadCommandStateSnapshot`. To test that a backend preserved a
cause, inspect `Error::source` separately: equality ignores the source.

`execute` retries version conflicts and nothing else. A store failure ends
the command whatever the retry policy says. Only retry a command yourself
when it is [safe to repeat](../concepts/concurrency.md#idempotency).

Between zero and one, the wrapper supports a soak test: run many commands and
assert a property that must hold whatever faults occurred. Here, a command
that reported success wrote its event and one that reported failure wrote
nothing:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:chaos_soak}}
```

Assert that the faults did occur, or probabilities set too low will let the
test pass without testing anything. The wrapper fails an operation before
the real store sees it, so it never simulates an append that commits and then
reports failure. It adds no delay, and it cannot disturb a projection's reads
or checkpoint writes.

## Race real commands

To test that a rule holds under concurrency, run real commands at the same
moment against one store. The loan limit spans many copy streams and one
member stream: five loans to one member, started together, must end with
three.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:concurrent_tasks}}
```

The multi-threaded runtime runs the tasks in parallel, and the `Barrier`
releases all five into `execute` together. Assert on the invariant and never
on the schedule: which three loans commit differs from run to run. A loser
here is refused by the rule and does not run out of retries, because each
retry reads the loans that beat it.

The in-memory store is enough to test the rule. All four backends check
every expected version even on an empty append. To test a decision that
records nothing, use `RacingStore` to change a stream just before that
check. For a no-op or a refusal after reading multiple distinct streams,
assert that the retry decides from the new state. A single-stream refusal
makes no append, so it will not trigger the rival write.

To test the backend's locking, [race real appends](custom-backend.md#what-passing-does-not-prove)
through separate connections. On SQLite, open the same file twice and
append one event per writer at the same expected version. Expect one
success, one `VersionConflict` with the new version and one new event.
Test a [lock timeout](sqlite.md#how-writers-share-a-file) separately: it
must return `StoreFailure`, not a conflict.

## Test a projector's failure strategy

Each branch of a projector's
[`on_error`](https://docs.rs/eventcore/latest/eventcore/trait.Projector.html#method.on_error)
is a decision about a production incident
([how to choose](projections-in-production.md#choose-what-happens-when-an-event-cannot-be-applied)),
so test each. This projector lists lent copies with their titles and due
dates, and fails in two ways:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:due_list_projector}}
```

The test needs both failures on demand. The table is a stand-in that can be
told to fail writes, and the poison event is appended directly, because no
command will record a loan of a copy that was never acquired:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:due_list_table}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:poison_setup}}
```

For a skip, assert that the run succeeds, that later events are applied, and
that the poison event is not seen again. A stricter projector under the same
name shows the last: it could not succeed if the event were delivered to it.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:skip_test}}
```

For a fatal stop, assert that nothing after the poison event was applied and
that a second run fails the same way, which is what a restart does in
production. Match `ProjectionError::Failed` and check the diagnostic for the
projector and the cause rather than comparing it with a fixed string. It
includes the position and the `Debug` form of the projector's error, here
`UnknownCopy` with the missing copy's ID.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:fatal_test}}
```

For retries, count calls to `apply`, here through the stand-in's write
counter. Shorten `event_retry_delay`, which starts at 100 ms and doubles up
to five seconds:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:fast_event_retries}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/testing_failures.rs:retry_test}}
```

`event_retry_max_attempts` counts retries and not attempts: a limit of two
allows three calls to `apply`. Exhausted retries have a message of their own.

### Test decoding and checkpoint writes separately

An incompatible payload never reaches `apply`. Store a good event, one with
an unknown variant under the same type name, then another good event. With
the default `on_decode_error`, assert that the run fails, the checkpoint
stays at the first event and a restart fails at the same position. If you
opt into `DecodeFailureStrategy::Skip`, assert that the last event is
applied and a restart does not revisit the skipped row.

For a checkpoint failure, wrap `ProjectorCoordinator::save_checkpoint_on_session`
to return `Some(Err(error))` on its first call and record each position it
receives. `None` would ask the runner to save normally. Pass the guard
on later calls and [forward the other coordinator hooks](custom-backend.md#implement-projectorcoordinator).
Wrapping only `CheckpointStore::save` misses backends that write directly
through the guard.

Assert that the runner tries to save the same position twice but calls
`apply` only once. Then fail every save: with
the defaults, the initial attempt and five retries must end in
`ProjectionError::Failed` before the next event is applied. Restart against
the working store to check that redelivery leaves the read model correct.

Test leadership loss separately. Have `check_leadership` fail after a retry
sleep. Expect `ProjectionError::LeadershipLost` with the original source
and no further attempt, even with retries left.

### Test a PostgreSQL commit rejection

For a [transactional projection](postgres-transactional-projections.md#decide-what-happens-when-an-event-fails),
test a failure that occurs **after** `apply` succeeds. Give the read-model
table a `UNIQUE` constraint declared `DEFERRABLE INITIALLY DEFERRED` and
project three events that insert keys 1, 1 and 2. PostgreSQL rejects the
second event at `COMMIT`, not at `INSERT`.

Have `on_commit_error` choose `Skip` for that constraint. Assert that the run
reports two processed events and one skip, the table contains keys 1 and 2,
and only the first and third events ran their after-commit actions. A second
run should have nothing left to process. This tests a definite rejection;
dropping the connection during `COMMIT` can leave the outcome unknown and
must not trigger a skip.

## Test an automation's crash windows

An [automation](automations.md) can be interrupted between observing work and
acting on it, and between acting and observing the result. A test creates
each window by stopping at the step before it and starting again from what is
on disk, which takes a store that survives being closed: here SQLite in a
temporary directory, opened by a helper that a restart calls again.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:open}}
```

Stopped after observing, the restarted automation must still find the work:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:crash_before_acting}}
```

Stopped after acting, it acts again, and the command must record nothing the
second time:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:acting_twice}}
```

Neither test can be written against the in-memory store, which loses its
events and checkpoints when it is closed, along with the list.
