# Testing

Each part of an EventCore application has a kind of test that fits it. This
chapter adds two to the one you have been using, a test of a decision with no
store and a test of a read model with no projection, and shows what the
helpers in `eventcore-testing` check and what they leave unchecked. You need
the crate from [Automations](06-automations.md).

Since [State and business rules](02-state-and-rules.md) you have tested by
executing commands against an `InMemoryEventStore` and reading streams back.
That style exercises everything, including reads, folds, the version check
and the append, and it remains the right default.

## Test a decision with no store

`apply` and `handle` are plain synchronous methods, and the specifications in
[Modeling the library](../foundations/modeling-the-library.md) are written in
terms of them: given these events, when this command, then these events or
this refusal. You can run a specification by calling the two methods
yourself. Add the module to `src/lib.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_ch7}}
```

Start `src/testing_test.rs` with the imports for the whole chapter and the
first test:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:imports}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:pure_refused}}
```

The Given is a list of events, folded with the command's own `apply` from
`State::default()`, and the When is `handle`. No store, no runtime and no
`async` are involved, so this is an ordinary `#[test]`. You can call
`expect_err` or `unwrap_err` directly on the result of `handle`: after
3.1.0, `NewEvents<E>` implements `Debug` whenever `E` does. `LibraryEvent`
derives it, so a failed assertion can print the unexpected events.

The three loans in the Given name copies 1, 2 and 3 without acquiring those
copies or recording their `CopyLent` events. A specification lists the facts
the decision reads and nothing else, which a test through `execute` cannot
do: there, the only way to open a loan is to lend a real copy.

For a specification that succeeds, convert the returned `NewEvents` into a
`Vec` to compare it. Add to `src/testing_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:pure_allowed}}
```

A read model can be tested the same way, because its fold is a plain method
too. The Given is a list of events and the Then is what the read model
answers:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:pure_read_model}}
```

Tests at this level do not prove that a command declares the right streams,
that its resolver finds what it should, or that its events go to streams it
read. A command that builds correct events for a stream it never declared
passes here and fails in `execute`. Keep some tests that go through `execute`
for every command, and some that go through `run_projection` for every
projector.

## Given, when, then with `TestScenario`

Add the testing crate as a development dependency. The dependency sections of
`Cargo.toml` now read:

```toml
[dependencies]
chrono = { version = "0.4", features = ["serde"] }
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main" }
eventcore-types = { git = "https://github.com/jwilger/eventcore", branch = "main" }
serde = { version = "1", features = ["derive"] }
thiserror = "2"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync", "time"] }

[dev-dependencies]
eventcore-memory = { git = "https://github.com/jwilger/eventcore", branch = "main" }
eventcore-testing = { git = "https://github.com/jwilger/eventcore", branch = "main" }
```

[`TestScenario`](https://docs.rs/eventcore-testing/latest/eventcore_testing/struct.TestScenario.html)
runs one specification through `execute`. It owns an in-memory store, appends
the Given events to it directly, executes the command with the default retry
policy, and collects the store's events for the assertions. Add both tests to
`src/testing_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:scenario_success}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:scenario_refused}}
```

`TestScenario` suits a specification of one command. `then_events` compares
against the collected events of the command's event type in storage order,
so the expected list starts with the Givens. `failed_with` compares the two
errors' `Display` text and not their types, so it passes for any error whose
message matches. For a sequence of commands, or to assert on a read model,
use a store directly.

The collector reads in batch mode until a page comes back empty. **After
3.1.0**, if the projection fails, `when` panics with the error rather than letting
an assertion pass on partial history. This is distinct from a command refusal:
`failed_with` cannot match it. To test a decoding or delivery error itself,
run the collector directly and check the result of `run_projection`.

## Collect events with `EventCollector`

[`EventCollector`](https://docs.rs/eventcore-testing/latest/eventcore_testing/struct.EventCollector.html)
is a projector that appends every event it receives to a shared `Vec`. It is
how `TestScenario` gathers events, and you can use it on any store to see the
events of all streams in delivery order.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:collector}}
```

**After 3.1.0**, `EventCollector::new` gives each collector a fresh name and
`named` lets you choose one. Two collectors with different names can
read the same history independently, even at the same time. Use a fresh vector
for each assertion: a collector appends to the vector you give it.

To collect only new events, use `EventCollector::named("loans", collected.clone())`
for both runs. By default the second run resumes from the first run's
checkpoint, even with an empty vector. To reread the whole history under
that name, use a fresh vector and `ProjectionConfig::default().from_beginning()`.
The two runs share a leadership lock, so run them in sequence.

Version 3.1.0 used `"event-collector"` for every collector. Specify
that name only to resume a compatible checkpoint. For the file store,
[rebuild instead](../how-to/file-store.md#recover-a-file-projection).

## Force conflicts with `DeterministicConflictStore`

The `RacingStore` of
[One decision, two streams](03-multi-stream.md#two-desks-at-once) produced a
real conflict by changing a stream. When a test only needs a command to be
retried a known number of times,
[`DeterministicConflictStore`](https://docs.rs/eventcore-testing/latest/eventcore_testing/struct.DeterministicConflictStore.html)
is simpler. It reports a version conflict on the first *n* appends that
register a stream. Checking a version without writing any events counts;
an append with no streams registered does not. Reads and later appends go
through to the store. The last test in `src/testing_test.rs` uses it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/testing_test.rs:injected_conflicts}}
```

The injected conflict is not caused by any change to a stream, so on the
retry the command sees the same history as before. That makes this store
suitable for testing retry limits and whatever your application does with
`ConcurrencyError`, and unsuitable for testing that a rule holds under
concurrency, where something has to change between the read and the write.

**After 3.1.0**, the wrapper preserves
[command-state snapshots](../concepts/snapshots.md). To check what committed,
pass `&store` to `run_projection` with an `EventCollector` as above. With a
backend such as `InMemoryEventStore` that supports projections, the wrapper
passes the whole run through without injecting faults. To inspect the
backend directly, call `store.inner()`.

## Which test for which question

| Question | Test |
| --- | --- |
| Does this decision follow the specification? | `apply` and `handle` directly |
| Does this read model show the right thing? | Its fold directly, then `run_projection` on a store |
| Does the command read and write the right streams? | `execute` on `InMemoryEventStore`, or `TestScenario` for one command |
| Does a rule hold when two commands race? | A wrapper such as `RacingStore` for one chosen interleaving; tasks released by a barrier for many |
| Does my code cope with retries running out? | `DeterministicConflictStore` |
| Does it work on the real database? | The same tests against that store, as in [A durable store](08-durable-store.md) |

`eventcore-testing` also contains `ChaosEventStore`, which injects random
store failures and conflicts, and contract test suites for people writing
their own store.
[Test for conflicts and failures](../how-to/testing-failures.md) and
[Write an event store backend](../how-to/custom-backend.md) cover those.

`cargo test` now runs twenty-seven tests:

```text
test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s
```

Everything so far disappears when the process exits.
[A durable store](08-durable-store.md) changes that.
