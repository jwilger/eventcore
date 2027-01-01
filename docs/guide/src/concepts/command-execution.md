# How a command executes

One call to
[`execute`](https://docs.rs/eventcore/latest/eventcore/fn.execute.html) reads
streams, calls your `apply` and `handle`, appends, and sometimes does all of
it again. The sections below follow that call from start to finish: the order
of the steps, how many times your code runs, and what has been checked by the
time the call returns. Read
[Streams and consistency boundaries](streams.md) first. The tutorial chapter
[State and business rules](../tutorial/02-state-and-rules.md) is the gentler
introduction to the same machinery.

## The shape of a command

A command is a value that implements
[`CommandLogic`](https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html).
The trait asks for two types and two functions. `Event` is the type of event
the command reads and writes. `State` is the command state: whatever the
command needs to know to make its decision. `apply` takes a state and one past
event and returns the next state. `handle` takes the final state and returns
either the new events to record or an error.

The library's `LendCopy` is the running example:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/domain.rs:lend_copy}}
```

`CopyStatus` and `HoldQueue` are small folds of their own, written once and
used inside the states of several commands:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/domain.rs:copy_folds}}
```

`LendCopy::apply` ends its match with a wildcard arm, `_ => {}`. That is the
normal way to write a fold, because a command cares about a few of the event
type's variants. Its cost is that a variant added to `LibraryEvent` later is
ignored by every such fold without a compiler error, so adding one means
reviewing each `apply` by hand. `CopyStatus::apply` and `HoldQueue::apply`
list every variant instead, and the compiler points at them when the enum
grows. [Events](events.md#designing-event-types) discusses the choice.

`execute(store, command, policy)` takes an event store (by value or by
reference), the command by value, and a
[`RetryPolicy`](https://docs.rs/eventcore/latest/eventcore/struct.RetryPolicy.html),
and returns `Result<ExecutionResponse, CommandError>`.

## The lifecycle of one attempt

An attempt is one pass from reading to appending. `execute` makes one attempt
and, if the store rejects the append because of a concurrent write, makes
further attempts as the policy allows. Each attempt runs these steps:

1. **Start the queue.** EventCore calls `stream_declarations()` and places the
   declared streams on a queue in declaration order. State starts as
   `State::default()`.
2. **Read and fold one stream.** EventCore takes the stream at the front of
   the queue and reads it from the store, first event to last. It passes each
   event to `apply` as the store hands it over and keeps no buffer of its own.
   When the stream ends, EventCore records how many events it folded. That
   count is the version it will expect the stream to still have at the append.
3. **Discover.** If the command has a
   [stream resolver](streams.md#discovering-streams-at-run-time), EventCore
   calls it with the state so far and adds any new streams to the back of the
   queue.
4. **Repeat** steps 2 and 3 until the queue is empty.
5. **Decide.** EventCore calls `handle` with the final state. If `handle`
   returns an error, `execute` returns that error immediately. Nothing is
   written, and nothing is retried.
6. **Build the write.** Every stream read in this attempt is registered with
   its expected version, whether or not the command wrote to it. Each returned
   event is then [routed to its stream](streams.md#how-events-reach-streams).
   An event that cannot be serialized to JSON, or that targets a stream
   outside the boundary, ends execution with an error here.
7. **Append.** The whole write goes to the store in one call. The store
   compares every registered stream's current version with the expected one.
   If all match, it stores all the events and the attempt has committed. If
   any differ, it stores nothing and rejects the append with a version
   conflict. A write that carries no events is the exception: only the
   in-memory store checks it, as
   [Commands that emit nothing](#commands-that-emit-nothing) describes.
8. **Retry or finish.** On success `execute` returns. On a version conflict it
   waits for the backoff delay and starts again at step 1, unless the policy's
   retries are used up, in which case it returns
   `CommandError::ConcurrencyError`. Any other store failure is returned as
   `CommandError::EventStoreError` without a retry.

A retry repeats everything. The queue is rebuilt from the declarations, state
starts again from `State::default()`, every stream is read again in full, and
`handle` is called again, so the new decision is made against the history that
won the race. [Concurrency and retries](concurrency.md) covers the retry
policy.

A command that reads five streams makes five reads one after another, and
every event in those streams passes through `apply`, on every attempt.
EventCore sets no limit on the number of streams a command reads or on their
length. How much memory a read takes depends on the backend. SQLite and
PostgreSQL stream rows to the fold, so a long stream costs time and little
memory. The in-memory store and the file store build the whole stream as a
list before the fold sees its first event, a known defect ([#107]), so on
those two a stream of a million events is a million events in memory.

A command that opts into [command-state snapshots](snapshots.md) replaces
steps 1 to 4 with a shorter reconstruction that arrives at the same state and
the same expected versions. To an operator that path differs from this one:
it can fail on a snapshot read or write before `handle` runs, and it reports
retries less completely ([#63]).

## The order of the fold

`apply` is called stream by stream in queue order, and within each stream from
the oldest event to the newest. As soon as a command reads two streams, that
is a different order from the one in which the events were recorded.

Suppose a member joins, then a copy is acquired, then the copy is lent to the
member, which records `CopyLent` and `LoanOpened` together. A command that
declares the copy first and the member second does not see those four events
in that order. The probe below records what `apply` receives and reports it
through `handle`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/command_execution.rs:fold_order_probe}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/command_execution.rs:fold_order}}
```

`MemberJoined` was the first thing that happened, and `apply` sees it third.
`CopyLent` and `LoanOpened` were recorded in the same append, and `apply` sees
another event between them.

EventCore folds this way because a per-stream order is the only order every
backend supplies cheaply and identically. Reading stream by stream needs one
indexed range scan per stream. A merged order would require every backend to
agree on a total order across streams, and the
[positions table](streams.md#versions-and-positions) shows that they do not.

Write `apply` so that the order of streams cannot matter. Treat state as a
set of independent summaries, one per stream or per kind of stream, and let
each event update only the summary it belongs to. `LendCopy` keeps the copy's
status and the member's loan count side by side and combines them only in
`handle`. An `apply` arm for `LoanOpened` that looked up something an earlier
`CopyLent` had stored would work with one declaration order and break with the
other. Within a single stream you can rely on order freely: a copy's
`CopyReturned` always follows the `CopyLent` it ends.

With dynamic discovery the queue holds the declared streams first, then
discovered streams in the order the resolver returned them, and the same
advice applies. [Design guidelines](design-guidelines.md#keep-apply-independent-of-stream-order)
names the design that most often breaks it.

## Why `apply` and `handle` are plain functions

Neither function is `async`, and neither receives the store. They take values
and return values, and the rest of the design depends on that.

The decision can be repeated. A version conflict runs `apply` and `handle`
again with new history, so code that sent an email or charged a card there
would do it once per attempt. The signatures do not stop you from reaching a
global, a clock or a random number generator, so the rule is yours to keep:
`apply` and `handle` compute from their arguments and the command's fields and
touch nothing else. A `handle` that generates a UUID produces a different one
on each attempt and a different one again when a test replays the history.

The decision is made on checked facts. `handle` has no way to read a stream
outside the boundary or query a read model, so it cannot base an accepted
decision on something EventCore does not verify at the append. Anything else
the decision needs arrives as a field of the command. `LendCopy` has a `today`
field for this reason: the caller reads the clock once, and the due date is
computed from the value it passes in.

The logic is testable without a store. `handle(apply(apply(State::default(),
&e1), &e2))` is an ordinary expression. [Testing](../tutorial/07-testing.md)
shows both that style and the store-backed style.

Work with side effects therefore lives outside the command. Gather inputs
before calling `execute`, and react to recorded events afterwards, from an
automation. The tutorial [builds one](../tutorial/06-automations.md), and
[Run automations in production](../how-to/automations.md) covers what it takes
to operate one.

## What `State::default()` means

State must implement `Default` and `Send`. The default value is the state of a
command that has seen no events, which is also what a stream that does not
exist produces: EventCore has no "stream not found" condition and no step that
creates a stream. `JoinLibrary` for a new member reads an empty stream, starts
from the default, and appends the first event with an expected version of 0.
If a command needs to tell "never created" from "created", the state must
carry that. `LendingState` does it twice: `is_member` is false until a
`MemberJoined` has been folded, and `CopyStatus` defaults to `Unknown` until a
`CopyAcquired` has.

## What `handle` can rely on

When `execute` returns `Ok` after writing events, the state `handle` decided
on was the true state of every stream in the boundary at the moment of the
append. That is the guarantee of
[the consistency boundary](streams.md#the-consistency-boundary), and it covers
accepted decisions only.

A refusal carries no such guarantee, a known defect ([#72]). When `handle`
returns an error, `execute` returns it at step 5 without going to the store,
so the state behind the refusal is never verified. Streams are read one after
another and not at a single instant. If another command changes two of your
streams together while your attempt is between them, `handle` sees the old
contents of the first stream and the new contents of the second, a
combination that never existed. Had `handle` accepted, the append would have
been rejected and the retry would have decided again. A refusal is returned as
it stands.

In the library, suppose Ada has two loans open and two desks scan Dune for her
at the same moment. The second desk's `LendCopy` reads `copy-7` and finds Dune
on the shelf. The first desk's command then commits, writing `CopyLent` to
`copy-7` and `LoanOpened` to `member-12`. The second command now reads
`member-12`, finds three open loans, and refuses with `LoanLimitReached`. No
moment existed at which Dune was on the shelf and Ada had three loans. Against
the real history the command would have been refused with `CopyNotOnShelf`.
Here the caller receives the wrong reason for a refusal that was due anyway.
In a model where one command improves one stream while worsening another, the
same interleaving can refuse a command that every real state would have
accepted.

The cost is that a refusal is not a fact about the system. Treat it as "not
possible given a recent reading of the history", let the caller try again if
it has reason to, and do not record a refusal, alert on it or make a further
decision from it as though it had been checked. A rule that depends on one
stream is unaffected, because each stream on its own is always read whole. The
torn reading needs a rule that compares two streams which another command
writes together.

## Commands that emit nothing

`handle` may return an empty list of events, `Ok(NewEvents::default())`, which
is the natural result for a command that finds nothing to do. The library's
`ReserveCopy` sets a returned copy aside for the member who is first in line,
and when the copy is not on the shelf or nobody is waiting it records nothing:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/command_execution.rs:reserve_copy}}
```

Such a command succeeds and leaves the store unchanged. Whether its expected
versions are still checked depends on the backend, a known defect ([#58]). The
in-memory store checks them, so a concurrent change to a stream the command
read causes a retry. The SQLite, PostgreSQL and file stores return success for
an empty write before they look at any version.

The two tests below run one scenario against two backends. Dune is out with
Grace waiting for it, and the desk takes it back after `ReserveCopy` has read
the copy's stream and before its empty append:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/command_execution.rs:empty_command}}
```

Nothing is written in either case, so no stored data is wrong. What differs is
what `Ok` tells you. On the in-memory store it means the decision to do
nothing was made against current history. On the other three it means the
decision was made against the history as read, which another writer may
already have extended. In the second test the call returns `Ok`, Dune is on
the shelf, Grace is waiting, and nothing has reserved the copy for her.

The tutorial's automation is not harmed by this, because it runs `ReserveCopy`
once for every `CopyReturned` it observes, and the run triggered by this
return finds the copy on the shelf. A caller that runs the command once and
takes `Ok` to mean "every waiting member who could be served has been" has no
such cover. Your tests see the difference too: `attempts()` and retry counts
for empty commands are higher on the in-memory store than they will be in
production.

## What `execute` returns

On success you get an
[`ExecutionResponse`](https://docs.rs/eventcore/latest/eventcore/struct.ExecutionResponse.html).
It has one accessor, `attempts()`, which is 1 when the first attempt committed
and higher when conflicts forced retries. It does not carry the events that
were written, their versions, or their positions. If the caller needs to report what was decided (the due date of a
loan, for instance), compute it from the command's inputs, or read it from a
read model. Because no position is returned, a caller also cannot wait for a
specific projection to catch up to its own write.
[Call EventCore from a web handler](../how-to/web-handlers.md#let-a-client-read-its-own-write)
shows how to design around that.

On failure you get a [`CommandError`](errors.md), which says whether the cause
was your rule, a lost race, or the store.

[#58]: https://github.com/jwilger/eventcore/issues/58
[#63]: https://github.com/jwilger/eventcore/issues/63
[#72]: https://github.com/jwilger/eventcore/issues/72
[#107]: https://github.com/jwilger/eventcore/issues/107
