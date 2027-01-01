# EventCore for event sourcers

You have built event-sourced systems in which each aggregate owns one stream.
This chapter shows which of those habits carry over, what EventCore replaces,
what it leaves out, and how to translate an aggregate-based design. It assumes
you read Rust.
[Crates and feature flags](../reference/crates.md#which-crates-to-depend-on)
lists what to add to `Cargo.toml`.

## The difference that matters

EventCore has no aggregate. A stream is a named, ordered sequence of events
with no class, owner or handler attached. The unit you write is the command,
and each command chooses its own consistency boundary:

1. The command declares the streams its decision depends on.
2. [`execute`] reads each of those streams in full and folds their events into
   one state value that belongs to this command alone.
3. The command returns events or an error. Each event names its stream,
   which must be one of the streams that were read. An error after reading
   just one stream returns immediately. After reading several streams,
   `execute` holds the error until it has checked the decision.
4. The store checks every expected version and appends any events in one
   atomic operation. It checks even an empty append, whether the command
   found nothing to do or refused.
5. If any stream has changed, nothing is written and `execute` runs the
   command again from step 1, up to the limit in its retry policy.

The streams a command read are its consistency boundary.
[Streams and consistency boundaries](../concepts/streams.md#the-consistency-boundary)
states the guarantee. It holds at the instant of the check, not beyond it.

Take the rule "a member has at most three open loans, and a copy is out to at
most one member". With one stream per aggregate and single-stream appends, you
enlarge an aggregate until it holds both sides, reserve one side before
confirming the other, or run a saga with a compensation. Here one command
reads both histories and records a fact in each, and no intermediate state is
stored. Some event stores can also append to several streams in one
transaction. What EventCore adds is that this is the only unit of work, that
the folded state belongs to the command, and that streams a command only read
are version-checked too.

## One decision, two streams

The library keeps one stream for each member (`member-<id>`) and one for each
physical copy (`copy-<id>`). All its events are variants of one enum, and each
variant knows its stream:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/library.rs:events}}
```

Lending is a struct whose `#[stream]` fields are the consistency boundary. The
third field is input: the desk supplies today's date and the decision computes
the due date from it.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:command}}
```

The state is private to this command and holds only what this decision reads.
`CopyStatus` and `HoldQueue` are small folds that other commands share:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:state}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/library.rs:copy_status}}
```

[`CommandLogic`] supplies the fold and the decision. `apply` receives events
from both streams through one function, and `handle` returns one event for
each stream:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:logic}}
```

`LibraryError` is a `thiserror` enum with a `From` conversion into
`CommandError::BusinessRuleViolation`, which is what [`require!`] returns when
its condition is false. A refusal records no events.

In the next test two desks lend different copies to a member who already has
two loans. The commands append to different copy streams, and both read the
member's stream. `RacingStore`, a test wrapper in the example crate, runs desk
B's command after desk A has read its streams and before it appends.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:two_desks}}
```

Desk A's append carries an out-of-date version for `member-12`, so the store
rejects it. `execute` runs desk A again, and the second attempt counts three
open loans. Before returning the refusal, `execute` checks both streams with
an empty append. If either had changed again, that too would have been a
version conflict. See
[What `handle` can rely on](../concepts/command-execution.md#what-handle-can-rely-on).

## What maps to what

| You know | EventCore |
| --- | --- |
| Aggregate, aggregate root, repository | Nothing. A stream has no class or behavior, each command carries its own state type, and [`execute`] does the reading and appending. |
| Command handler, command bus | A struct that implements [`CommandLogic`], passed to `execute(store, command, retry_policy)`. There is no bus, registry or middleware. |
| `evolve` | [`CommandLogic::apply`]`(&self, state, &event) -> state`, defined for each command, so two commands that read one stream have two folds. |
| `decide` | [`CommandLogic::handle`]`(&self, state) -> Result<NewEvents<Event>, CommandError>`. |
| Expected version | Computed by `execute` for every stream it read. A caller cannot supply one, and there is no unchecked append and no "stream must not exist" flag: an unwritten stream reads as empty, at version 0. |
| Saga, process manager | No type. One that only keeps streams consistent becomes a single command. One that spans time or other systems remains, as an automation you write ([below](#translating-an-existing-design)). |
| Subscription, catch-up projection, category and by-type streams | A [`Projector`] run by [`run_projection`], which polls and delivers every event of one Rust event type, from all streams ([below](#projections-poll-one-event-at-a-time)). |
| Global position | [`StreamPosition`], an opaque value passed to `Projector::apply`. On PostgreSQL only the transactional runner reads in commit order. |
| Snapshot | An opt-in [cache of one command's folded state](../concepts/snapshots.md). An undecodable snapshot triggers a full replay; an undecodable event fails the command. |
| Upcaster | Nothing. [Schema changes](../how-to/schema-evolution.md) are serde attributes and new variants. |
| Event type name | [`Event::event_type_name`], one name for the whole Rust type. The variant is inside the payload. |
| Given/When/Then test fixture | [`TestScenario`] in `eventcore-testing`; see [Testing](../tutorial/07-testing.md). |

## What will surprise you

### State is folded one stream at a time

`execute` reads the declared streams in declaration order, each from its first
event to its last, and then any discovered streams in the order they were
discovered. `LendCopy::apply` sees the whole copy stream and then the whole
member stream, never the two interleaved by time. If events from different
streams update the same part of the state, the result depends on declaration
order and not on when things happened.
[How a command executes](../concepts/command-execution.md#the-order-of-the-fold)
gives the reason.

### One event type for each command

`CommandLogic` has one associated `Event` type. Every event in every stream
the command reads is deserialized into it, and one that does not deserialize
fails the command with `CommandError::EventStoreError`. Only the JSON has to
fit: the store checks neither the original Rust type nor the stored type name.
A common design is one enum for streams a command might read together. The
stored name routes the whole enum to projectors; the variant is in the JSON
payload (`{"CopyLent": {...}}`).

A command folds a few of the variants, so `apply` usually ends in a wildcard
arm, and a variant added later is then ignored by that fold without a compiler
error. [Events](../concepts/events.md) covers both sides.

### `apply` cannot fail and `handle` cannot wait

`apply` returns the next state and has no `Result`, so a fold has to tolerate
every event it meets: record the surprise in the state and let `handle`
refuse. `handle` is a synchronous function of the command's fields and the
folded state. Neither receives the store, a clock or any context, because the
version check covers only what was read from the streams. Whatever else a
decision needs is a field of the command, which is why `LendCopy` carries
`today`. Both functions run again on every retry.

### Streams you only read still guard the write

A change to a stream the command only read still causes the append to fail
its version check. Conversely, an event addressed to a stream the command
did not read fails the command with
`EventStoreError::UndeclaredStream`. The cost is that conflicts are per
stream: a change between read and append can force another attempt even if
the new event does not matter to your decision.
[Concurrency and retries](../concepts/concurrency.md) gives the retry defaults
and what happens when they run out.

### The set of streams can depend on what was read

A command can implement [`StreamResolver`]. After each stream is read,
`execute` passes it the state so far and queues any stream ID it returns that
is new. Discovered streams are read, folded, version-checked and writable like
declared ones.

Returning a copy is the library's case: the desk scans a barcode, the copy's
history says which member has it, and the command adds that member's stream to
its boundary so that it can append `LoanClosed` there. With one stream per
aggregate, the usual design looks the member up in a read model and sends a
second command, accepting that the lookup may be out of date. Here the lookup
is inside the version check.

`RetryPolicy::max_streams` limits each attempt to 1,024 distinct streams by
default, counting declared and discovered streams together. Exceeding it
returns `CommandError::ValidationError` rather than running `handle` on a
partial history.
[Discovering streams at run time](../tutorial/04-dynamic-streams.md) builds
the command.

### Projections poll, one event at a time

[`run_projection`] takes leadership for the projector's name, loads its
checkpoint by default and reads pages of up to 1,000 events whose stored type name
matches the current or [previous names](../how-to/schema-evolution.md#recover-history-written-under-an-earlier-name)
of the projector's event type. Batch mode, the default,
reads until a page comes back empty. There is no high-water mark: sustained
writes can keep a batch running indefinitely. Continuous mode polls again
immediately after a full page. By default it waits 100 ms after a shorter
nonempty page and 1 second instead after an empty page.

To [rebuild](../how-to/projections-in-production.md#rebuild-a-read-model),
`from_beginning()` skips the checkpoint load for one run without giving up
leadership or per-event saves. Start with an empty, isolated read model.
Until the first save the old checkpoint is still there.

A selected payload that cannot be decoded stops the run by default without
checkpointing that row. Only an explicit `Skip` from
`Projector::on_decode_error` lets the runner warn and checkpoint it without
calling `apply`. If a checkpoint write fails, the runner retries only the
save and stops when retries run out. A restart can still repeat an update:
the read model and the checkpoint are written separately.

A projector cannot select a stream, a category or a variant, so with one
application enum every projector deserializes every event in the store.
Delivery is at least once. Throughput is bounded by the loop: one leader and
one poll loop for each projector name, applying and checkpointing one event
at a time. Leadership reaches as far as the backend's lock. For a
[SQLite file](../how-to/sqlite.md#projector-leadership) that includes other
processes on the same machine using the same canonical database path on
local disk. There are no partitions, no competing consumers, and no
projections that commit with the append.

> **Deprecated on PostgreSQL:** `run_projection` uses a UUID position generated
> before commit. With overlapping appends or clock skew an event can
> sort below an already saved checkpoint and never be delivered ([#67]). The
> [transactional runner](../how-to/postgres-transactional-projections.md)
> reads in commit order and commits read-model changes with progress.
> [Projections](../concepts/projections.md) has the full semantics.

## What EventCore does not have

These features are absent in the development version after 3.1.0. Here is
what you can do instead.

**Event metadata, correlation and causation IDs.** No API. `execute` takes no
metadata, and the metadata column in the SQLite and PostgreSQL tables is
always written as `{}`. A command's `apply` receives the event and a
projector's receives the event and its position: no stream version, event ID
or timestamp. When something happened, who did it and which request caused it
belong in event fields. [Events](../concepts/events.md) lists what each
backend stores.

**Idempotency keys and command deduplication.** EventCore does not remember
which commands it has run. A repeat is made harmless by the decision: the
second run reads the fact the first one recorded and is refused or records
nothing.
[Call EventCore from a web handler](../how-to/web-handlers.md#make-retried-requests-harmless)
shows the pattern.

**A result from `execute` beyond the attempt count.**
`ExecutionResponse::attempts()` is all a caller learns: no events, versions or
position. A caller therefore cannot wait for a read model to reach its own
write by position;
[the same guide](../how-to/web-handlers.md#let-a-client-read-its-own-write)
shows what to do instead.

**An outbox, or effects delivered exactly once.** A projector or automation
that calls another system does so at least once. On PostgreSQL, a
[transactional projection](../how-to/postgres-transactional-projections.md)
commits a read model and its progress together and runs after-commit actions
at most once; for delivery that must happen, insert an outbox row in its
`apply` and deliver from that table.
[Run automations in production](../how-to/automations.md) covers the rest.

**Erasure.** There is no deletion, truncation, archiving, retention period,
tombstone or crypto-shredding. With the current migrations, both SQL
backends reject updates and deletes of event rows. [PostgreSQL](../how-to/postgres.md#what-the-migrations-create)
also blocks `TRUNCATE` and [SQLite](../how-to/sqlite.md#protect-stored-events)
blocks conflicting `INSERT OR REPLACE`. Under an erasure obligation such as
GDPR's, keep personal data out of events, stream IDs and command-state
snapshots: store a reference to a record you can delete, or encrypt the fields
yourself with a key you can destroy.

**Multi-tenancy, uniqueness constraints, closed streams.** There is no tenant
concept, no unique index across streams, and no way to close or archive a
stream. Each has a pattern built from stream IDs and the consistency boundary,
with costs:
[Design guidelines](../concepts/design-guidelines.md#enforce-uniqueness-with-a-stream-for-each-claimed-value)
has all three.

**Timers, a scheduler, saga state.** None. Work that depends on time is your
scheduler issuing a command that carries the date.

**A general query language.** To inspect one stream, import
`eventcore::EventStore` and call `read_stream`. Consume the returned
`EventStream` lazily or gather it with `eventcore::collect_events`. For
queries across streams, build a [read model](../concepts/projections.md).
The lower-level [global reader](../how-to/custom-backend.md#implement-eventreader)
is a separate trait, `eventcore_types::EventReader`.

## How this relates to Dynamic Consistency Boundaries

EventCore calls its boundaries dynamic in the plain sense: each command picks
its own, at run time. It shares the motivation of the Dynamic Consistency
Boundary (DCB) pattern, which is to stop treating the aggregate as the fixed
unit of consistency. It does not implement the DCB specification.

In DCB, events live in one sequence and carry tags. A decision queries that
sequence by event type and tag, and its append is conditional on no event
matching the same query having been added since the decision read. One event
can carry several tags and so take part in several boundaries.

In EventCore, every event belongs to exactly one stream, a boundary is a set
of whole streams chosen by each command, and the condition is one expected
version for each stream. A fact that two kinds of decision need is recorded as
two events by one command (`CopyLent` and `LoanOpened`), where DCB records one
event with two tags. The condition is coarser: any append to a stream in the
boundary is a conflict, where a DCB condition matches only the events queried.
And a DCB query can select events that no stream design anticipated, while an
EventCore decision reads only facts that were put in a stream it can name or
discover. In exchange EventCore has a simpler condition, an integer for each
stream, and ordinary stream reads. Neither approach needs a special kind of
store.

## Translating an existing design

Start from your commands. For each one, write down which facts its decision
reads and which facts it records. The streams follow from that list.

**Keep one stream per aggregate instance where every decision about the thing
needs most of its history.** A physical copy of a book works as a stream as
it worked as an aggregate. Each method becomes a command with its own state
type, holding what that method read.

**Split an aggregate that was large for the sake of an invariant.** A parent
that holds a collection so that a rule across it can be enforced, such as a
`Branch` containing every copy, makes every command read the whole history
and conflict with every other command. Give each independently changing thing
its own stream and let the commands that enforce the rule name the streams
they need. When one fact then matters to decisions in two streams, one command
records it in both;
[Design guidelines](../concepts/design-guidelines.md#record-each-fact-once-in-the-stream-whose-decisions-need-it)
says when.

**Collapse a saga into one command when its only job is consistency between
streams in one store.** The signs are a reserve, confirm and compensate
sequence, and intermediate events such as `LoanRequested` that nobody in the
business asked for. The streams must be few, and known when the command is
built or discoverable from the first one.

**Keep sagas and process managers for processes that span time or systems.**
Waiting for a due date, calling a payment provider and notifying an unbounded
set of members are what those patterns are for, and a wider command is the
wrong tool. EventCore has no type for one. You build it as an automation: a
projector keeps a to-do read model, which is where a process manager's state
goes, and a loop issues an idempotent command for each item.
[Automations](../tutorial/06-automations.md) builds one,
[Run automations in production](../how-to/automations.md) covers running one,
and
[Design guidelines](../concepts/design-guidelines.md#choose-between-one-command-and-an-automation)
gives the test for choosing between one command and an automation.

**Import existing events by appending them.** There is no import tool. Write
the history through a command that records what it is given, or through
`eventcore::EventStore::append_events`. For the latter, build
[`StreamWrites`](../how-to/custom-backend.md#append_events) with the expected
`StreamVersion` of each stream. Both types come from `eventcore`. The store
assigns new versions, event IDs and positions and has nowhere to put metadata, so original
timestamps, IDs and correlation data survive only as payload fields. Import
from one writer, one event after another: the order you append in is then the
order projections deliver.

## How to check its maturity

[Experimental features](../experimental/overview.md) are outside the stable
API's compatibility promise. The `backend_contract_tests!` macro in
`eventcore-testing` runs the same 34 tests against all four backends
(in-memory, SQLite, PostgreSQL and file), including checks for JSON round
trips, reads through compatible types, stale versions on empty appends and
selected payloads that fail to decode. It also races writers on one shared
store, both on a single stream and on overlapping sets of streams. Test
[separate connections and processes](../how-to/custom-backend.md#what-passing-does-not-prove)
on the backend you deploy.

The contribution rules require zero surviving mutants under `cargo mutants`,
which CI runs on release pull requests. The sources need Rust 1.88, which no crate declares as its
`rust-version` ([#109]). Known defects are tracked as
[open issues](https://github.com/jwilger/eventcore/issues), and this book
links the issue wherever it describes the behavior.

[`execute`]: https://docs.rs/eventcore/latest/eventcore/fn.execute.html
[`CommandLogic`]: https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html
[`CommandLogic::apply`]: https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html#tymethod.apply
[`CommandLogic::handle`]: https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html#tymethod.handle
[`require!`]: https://docs.rs/eventcore/latest/eventcore/macro.require.html
[`Projector`]: https://docs.rs/eventcore/latest/eventcore/trait.Projector.html
[`run_projection`]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[`StreamPosition`]: https://docs.rs/eventcore/latest/eventcore/struct.StreamPosition.html
[`StreamResolver`]: https://docs.rs/eventcore/latest/eventcore/trait.StreamResolver.html
[`Event::event_type_name`]: https://docs.rs/eventcore/latest/eventcore/trait.Event.html#tymethod.event_type_name
[`TestScenario`]: https://docs.rs/eventcore-testing/latest/eventcore_testing/struct.TestScenario.html
[#67]: https://github.com/jwilger/eventcore/issues/67
[#109]: https://github.com/jwilger/eventcore/issues/109
