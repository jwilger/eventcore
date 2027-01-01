# Automations

When a copy comes back while a member is waiting for it, the library should
set it aside for that member with nobody at a desk involved. This chapter
builds that reaction from a read model, a command and a loop, shows why it
survives being interrupted at any point, and says when a reaction like this
should have been part of the original command instead. You need the crate
from [Read models](05-read-models.md).

An [automation](../foundations/event-modeling.md#automation) reacts to
recorded events by issuing a command. EventCore has no automation type, no
event handlers, and no subscription callback that can execute a command. You
build an automation from a projection, which notices that work exists, and
`execute`, which does the work.

## The three parts

Issuing the command from inside a projector, when `CopyReturned` arrives, does
not work. `Projector::apply` is synchronous and is given no store, and
`execute` is asynchronous and needs one. Handing the event to another task
through a channel fails differently: the checkpoint advances when the event
is handed over, and a process that stops before the other task acts has lost
the work for good.

The design that holds is the one
[Modeling the library](../foundations/modeling-the-library.md#reserve-a-returned-copy)
specifies:

1. A read model that lists outstanding work: a *to-do list*. Here, the copies
   that are back on the shelf while a hold is waiting.
2. A command that does one item of work and is safe to issue when the work
   has already been done.
3. A loop that brings the list up to date, then issues the command for each
   item on it.

An item leaves the list when the event that completes it is recorded and
projected. Until then every pass of the loop issues the command again.

## The to-do list

This is the first chapter where the library names the three traits a store
needs to run a projection. Add this line under `[dependencies]` in
`Cargo.toml`, using the same source as `eventcore`:

```toml
eventcore-types = { git = "https://github.com/jwilger/eventcore", branch = "main" }
```

Start `src/automation.rs` with the read model:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation.rs:todo_list}}
```

A copy is on the list while it is on the shelf and at least one member is
waiting. `CopyReserved` takes it off, and so does `CopyLent`, for a copy that
went out before a reservation was made. Members are kept in a set so that an
event delivered twice changes nothing, as
[What a projector must tolerate](05-read-models.md#what-a-projector-must-tolerate)
requires.

The projector is the same wrapper as before, under its own name. Add it to
`src/automation.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation.rs:todo_projector}}
```

## A command that is safe to repeat

`ReserveCopy` carries only the copy, and it does not trust the to-do list.
Like every command it decides from the stream, and the list is only the
reason it was issued. It goes in `src/reserve_copy.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/reserve_copy.rs:reserve_copy}}
```

If the copy is on the shelf and somebody is waiting, `handle` records
`CopyReserved` for the first in line. In every other case it returns
`NewEvents::default()`, an empty list: the command succeeds and writes
nothing. It is never refused for having nothing to do, because an automation
that asks for a reservation that already exists has done nothing wrong.

Issuing the command twice therefore leaves the same history as issuing it
once. That property is called *idempotency*, and the command gets it from the
stream, with no bookkeeping of which events the automation has already
handled.

Even when `handle` returns an empty list, the store checks the copy's
version. If the desk takes the copy back between the read and the empty
append, the attempt conflicts and `execute` retries. The next attempt can
reserve the copy. A return *after* the check is work for a later pass of the
automation, so the list still matters.
[Commands that emit nothing](../concepts/command-execution.md#commands-that-emit-nothing)
shows the race in a test.

## One pass

The automation's second half executes the command for each listed copy. Add
to `src/automation.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation.rs:reserve_copies}}
```

A pass joins the two halves, which completes the file except for the loop:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation.rs:pass}}
```

A pass runs the to-do projection in batch mode, reading from the last
checkpoint until a page comes back empty. Only then does it copy the list
and issue `ReserveCopy` for each entry. If writes keep the projection busy
indefinitely, the pass never gets to the commands. For a busy library, run
the projection continuously on a separate task and check the list on a timer.

Each command goes through `execute` with a retry policy like any other, so a
desk lending the same copy at the same moment is handled by the version check.

The `where` clause names the traits the pass needs. `eventcore::EventStore`
lets it execute commands. For `run_projection`, import `EventReader`,
`CheckpointStore` and `ProjectorCoordinator` from `eventcore_types` to read
across streams, keep checkpoints and grant leadership. You only need those
imports because the pass is generic over the store; calling `run_projection`
with a concrete store does not require them.

## Test it

Add the chapter's modules to `src/lib.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_ch6}}
```

The tests go in `src/automation_test.rs`. They all start from the situation
the automation exists for, so after the imports comes a helper that sets it
up:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation_test.rs:imports}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation_test.rs:returned_copy_with_a_hold}}
```

The first test issues the command twice. The second runs two passes: the
first records `CopyReserved`, and the second's projection delivers that event
to the to-do list, which removes the copy, so no command is issued.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation_test.rs:acting_twice}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation_test.rs:reserve_on_return}}
```

## What happens when it is interrupted

The process can stop at any point in a pass, and each case ends the same way.

If it stops after the projection saw the return and before the command was
issued, the copy is on the to-do list, and the next pass issues the command.
The test below builds that state directly: a list that has seen the return,
and no reservation.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation_test.rs:work_already_listed}}
```

If it stops after the command committed and before the projection saw
`CopyReserved`, the copy is still on the list, the next pass issues
`ReserveCopy` again, and the command finds the copy reserved and records
nothing. If it stops halfway through the list, the remaining copies are still
listed. In each case the work is done at least once and recorded exactly
once. The first half of that comes from the to-do list, the second from the
command.

All of this assumes the to-do list survives the interruption. Here the list
and the store are both in memory, so a stopped process loses them together.
With a durable store the list must be durable too, which
[A durable store](08-durable-store.md) arranges.

The guarantee covers events. If an automation's work happens outside the event
store, such as sending an email, "done at least once" means the email can be
sent twice.
[Run automations in production](../how-to/automations.md#act-on-other-systems)
covers that case, along with running more than one instance and work triggered
by time.

## One command or an automation

`ReturnCopy` could have recorded the reservation itself. The hold queue is in
the copy's stream, which `ReturnCopy` already reads, so its `handle` has
everything it needs to return `CopyReserved` beside `CopyReturned` and
`LoanClosed`. That would have been the better design. A single command has no
in-between: the three facts are recorded together or not at all, with no list,
no loop and nothing to fail halfway.

An automation always leaves a gap between the fact that triggers it and the
fact it records. Here, for a short while after `CopyReturned`, Grace is
waiting and no `CopyReserved` exists, the gap that
[Modeling the library](../foundations/modeling-the-library.md#the-gap-an-automation-leaves)
describes. The library closes it in the decision itself: `LendCopy` treats a
copy on the shelf as spoken for by the member whose hold is next, reservation
or no reservation. This is the rule the `HoldQueue` was for.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation_test.rs:spoken_for}}
```

What remains of the gap is cosmetic: until the automation runs, the catalog
lists the copy as on the shelf.

The tutorial keeps the automation because the pattern is the point of this
chapter, and because some reactions cannot be folded into the command that
triggers them. Use one command whenever one command has the information. Use
an automation when the reaction depends on something outside the triggering
command's boundary: time passing (a reservation that expires after a week),
another system (a payment provider, an email service), or a set of streams too
large or too busy to put in one boundary. When you do, ask what can happen in
the gap, and make the commands that could exploit it refuse.
[Design guidelines](../concepts/design-guidelines.md#choose-between-one-command-and-an-automation)
has more on the choice.

## Run it continuously

The automation is a pass repeated with a pause. The loop completes
`src/automation.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation.rs:run_reservations}}
```

The function returns only when a pass fails, with the error. Whether to
restart it, and how often, is your application's decision. The last test in
`src/automation_test.rs` runs it on a task of its own:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/automation_test.rs:background}}
```

`cargo test` now runs twenty tests:

```text
test result: ok. 20 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
```

[Testing](07-testing.md) looks back over the tests you have been writing and
adds the tools EventCore provides for them.
