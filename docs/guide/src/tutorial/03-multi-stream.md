# One decision, two streams

Lending is one decision that depends on two histories and records a fact in
each. Building it shows what EventCore guarantees about such a decision: both
facts are written or neither is, and two desks working at the same moment
cannot break a rule between them. You need the crate from
[State and business rules](02-state-and-rules.md).

[Modeling the library](../foundations/modeling-the-library.md#lend-a-copy)
specifies the slice: whether the copy is on the shelf is in the copy's stream,
whether the member has fewer than three open loans is in the member's, and
the outcome is `CopyLent` in the first and `LoanOpened` in the second.

## Declare both streams

A command that depends on two streams marks two fields. Start
`src/lend_copy.rs` with the command and the two numbers its rules use:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lend_copy.rs:command}}
```

The streams a command reads are its
[consistency boundary](../concepts/streams.md#the-consistency-boundary): when
the command writes, the store checks that none of them has changed since it
was read. If two marked fields hold the same `StreamId`, the derive lists
that stream only once. If you build the list yourself instead,
`StreamDeclarations::try_from_streams` rejects duplicates and empty lists.
Import `StreamDeclarations` and `StreamDeclarationsError` from `eventcore`.

`today` is the third input. `handle` has no clock, so the caller supplies the
date and the decision computes the due date from it.

## What a copy's history says

Several commands need to know where a copy is and who is waiting for it. Each
question gets a small type with its own fold, which the commands use inside
their states. Both go in `src/copy_status.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/copy_status.rs:copy_status}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/copy_status.rs:hold_queue}}
```

Holds and reservations are recorded by commands you have not written yet.
The folds handle their events now because the events already exist in
`LibraryEvent`, and lending has to respect them.

Both matches list every variant, with no wildcard arm, so adding a ninth
event to `LibraryEvent` stops these functions compiling until you decide what
the new event means for a copy.

## Fold two histories into one state

Lending's state holds what its rules ask about. Add it to `src/lend_copy.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lend_copy.rs:state}}
```

The logic completes the file:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lend_copy.rs:logic}}
```

There is one state and one `apply`, and events from both streams pass through
it. EventCore reads one stream at a time, in the order the fields are
declared, and folds each stream's events oldest first. `apply` here sees the
copy's whole history, then the member's whole history, never the two merged
into the order in which things happened.

> **Warning:** Do not write an `apply` whose result depends on how events from
> different streams interleave in time. That order is not available to a
> command. Keep the part of the state fed by each stream independent of the
> others, as `LendingState` does, and combine them in `handle`.
> [The order of the fold](../concepts/command-execution.md#the-order-of-the-fold)
> has the details.

`LendingState` can tell the streams apart by the kind of event because member
facts and copy facts are different variants. A command that reads two streams
of the same kind, two copies for example, has to look at `event.stream_id()`
to know which one an event belongs to.

This `apply` ends its match with `_ => {}`, unlike the folds in
`copy_status.rs`. A wildcard arm is the norm in a command's `apply`, because a
command folds only the events its decision needs and the shared enum has many
others. Its cost is that a variant added later is silently ignored by every
command that has one, so adding a variant means reviewing each `apply`.

## Decide once, record twice

`handle` checks each rule against the combined state. The member must have
joined. The copy must be on the shelf or reserved, and in either case not
spoken for by someone else: a reserved copy goes to the member it is reserved
for, and a copy on the shelf with holds waiting goes to the member whose hold
is next ([Automations](06-automations.md) returns to that rule). The member
must be under the loan limit. The last check turns a date that `chrono`
cannot represent into a refusal with a message, where an unchecked addition
would panic.

It then returns two events. Each event names its own stream through
`stream_id`, so the vector can mix streams freely. The one restriction is
that every event must belong to a stream the command read. An event for any
other stream makes `execute` fail with `CommandError::EventStoreError`
wrapping an `UndeclaredStream` error, and nothing is written.

The two events are appended in a single operation on the store. With them,
EventCore sends the version at which it read each stream, and the store
writes the events only if every one of those streams is still at that
version. The outcome is all of the events or none of them: no state exists in
which the copy is out and the member has no loan.

## Test it

Add this chapter's modules to `src/lib.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_ch3}}
```

Two of these files, `racing_store.rs` and `place_hold.rs`, are written further
down, so the crate compiles again only at the end of the chapter.

Tests from here on need copies and members to exist before the interesting
part starts. Those helpers go in `src/fixtures.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/fixtures.rs:fixtures}}
```

The tests go in `src/lending_test.rs`. The imports cover every test in this
chapter, and the first test lends a copy:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lending_test.rs:imports}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lending_test.rs:lend}}
```

A refusal writes nothing, whichever history caused it. A member with three
loans asks for a fourth copy. The copy is on the shelf, so the copy's history
has no objection; the member's history does. Add to `src/lending_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lending_test.rs:loan_limit}}
```

The same holds the other way round: when the copy is out, the member's stream
is left alone. Since `LendCopy` read two streams, `execute` checks both
versions before returning either refusal. It does that with an *empty
append*: the store compares the versions but records no events. With just
one stream, as in `AcquireCopy`, a refusal goes straight back to the caller.

## Two desks at once

Two librarians scan the same copy for two different members at the same
moment. Each desk's command reads the copy's stream, finds the copy on the
shelf, and decides to lend it. If both wrote, the copy would be out twice.

The version check prevents this. Whichever append reaches the store first
succeeds and moves the copy's stream to a new version. The other arrives with
a version that is no longer current, and the store answers it with a *version
conflict*. `execute` does not report the conflict. It starts the command again
from the beginning: reads both streams afresh, folds them, and calls `handle`
with the new state, which now shows the copy is out, so the command is refused
for the right reason. This is the optimistic concurrency control described in
[Two writers and the version check](../foundations/event-sourcing.md#two-writers-and-the-version-check),
applied to every stream in the boundary at once. It is also what stops the
double `AcquireCopy` that [State and business rules](02-state-and-rules.md)
ended on.

To watch this happen, a test has to put one desk's write inside the gap
between another desk's read and its write. Nothing in `eventcore-testing`
does that, so the tutorial writes a small store of its own. An event store is
any type that implements the `EventStore` trait, and a wrapper can forward to
a real store while doing something extra on the way. The trait and the types
in its signatures, including `StreamWrites` and `EventStreamSlice`, all come
from `eventcore`. Put this wrapper in `src/racing_store.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/racing_store.rs:racing_store}}
```

You do not need the details of the trait to use the wrapper;
[Write an event store backend](../how-to/custom-backend.md) explains them. The
test that follows runs on one thread, so it is deterministic: the second
desk's whole command runs at the one moment that matters, after the first desk
has read and before it writes. Add it to `src/lending_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lending_test.rs:two_desks}}
```

The next test is the opposite kind. Eight desks run on separate tasks of a
multi-threaded runtime and are released together by a barrier, so their reads
and writes overlap however the scheduler arranges. The test cannot say which
desk wins or how many of the others had to retry. It asserts what must hold
whatever happened: one loan, and seven refusals for the right reason.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lending_test.rs:eight_desks}}
```

A conflict does not always end in a refusal. Suppose the other desk lent Ada
a different copy in the gap. Her stream changed, so this desk's command
conflicts and runs again, but the second time round she has one open loan,
which is under the limit, and the loan goes through. The caller sees a success
and can tell from `attempts` that it took two.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lending_test.rs:retry_succeeds}}
```

This is why the member's stream is part of the boundary. Without it, two
desks could each lend a copy to a member who has two loans, and each would
count two.

Because of the retry, `apply` and `handle` can run more than once for one
call to `execute`, which is the reason they must not have side effects.
Retrying has a limit. The default `RetryPolicy` retries up to four times with
a growing pause; if the last retry also conflicts, `execute` returns
`CommandError::ConcurrencyError` and nothing has been written.
[Concurrency and retries](../concepts/concurrency.md) describes how to tune
the policy and how to observe retries.

## Read a stream without writing to it

A member who wants a copy they cannot borrow now can place a hold on it. The
command records `HoldPlaced` in the copy's stream only, but one of its rules,
that only a member can place a hold, needs the member's stream. So `PlaceHold`
reads two streams and writes to one. It goes in `src/place_hold.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/place_hold.rs:place_hold}}
```

A stream that a command reads is part of its boundary whether or not the
command writes to it. The version of the member's stream is checked when
`HoldPlaced` is appended, and if anything has been added to that stream since
the command read it, the command runs again. The last test in
`src/lending_test.rs` arranges exactly that: a loan opens for Grace, on a
different copy, between the hold's read and its write.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/lending_test.rs:hold_reads_member}}
```

The retry here was unnecessary in business terms, because a new loan does not
change whether Grace is a member. EventCore cannot know that. It knows only
that the decision was made from a history that has since changed, so it makes
the decision again. A wide boundary therefore costs more conflicts and more
retries on busy streams. Declare a stream when the decision depends on its
history, and leave it out when it does not.

`cargo test` now runs nine tests:

```text
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
```

Lending names both of its streams in the command's input.
[Discovering streams at run time](04-dynamic-streams.md) handles a decision
that starts out knowing only one.
