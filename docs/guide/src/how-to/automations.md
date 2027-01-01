# Run automations in production

The tutorial's [Automations](../tutorial/06-automations.md) chapter reserves a
returned copy for the next member waiting, with a to-do list held in memory
and a store that forgets everything when the process ends. This guide turns
that automation into one you can deploy: its to-do list survives a restart,
its loop fails in ways you can reason about, it runs as several instances,
it handles work triggered by time and effects in other systems, and you can
tell when it has stopped. Read the tutorial chapter and
[Run projections in production](projections-in-production.md) first.

EventCore has no automation API. An automation is a pattern you build from
two functions: `run_projection` keeps a read model that lists outstanding
work, and `execute` does one item of it. Use the pattern when the reaction
depends on something the triggering command cannot see, such as time passing
or another system; when one command has all the information,
[let it record both facts](../concepts/design-guidelines.md#choose-between-one-command-and-an-automation).

## Keep the to-do list as durable as its checkpoint

On a durable backend the to-do projector's checkpoint
[survives a restart](projections-in-production.md#keep-the-read-model-and-the-checkpoint-together),
and a to-do list in process memory does not. After the restart the
projection resumes from the checkpoint, so the events that would refill the
list are never delivered again:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:lost_todo}}
```

The copy stays on the shelf unreserved until someone notices.
`run_projection` has no operation that moves a checkpoint back ([#74]), so
the list has to last as long as the checkpoint does. Here it is two tables:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:todo_table}}
```

Each statement inserts or deletes a row by its key, so the list comes out the
same when an event is
[delivered twice](projections-in-production.md#make-apply-idempotent). An
item leaves the list only when a projected event says the work is done.

The list has a SQLite file of its own. A second connection to the event
store's file would compete with the store's appends for SQLite's write lock,
and the store reports a lost lock as a `StoreFailure` ([#88]; see
[Run on SQLite](sqlite.md#concurrency-one-process-one-store-value)). On
PostgreSQL, put the tables in the event store's database and feed them with
the [transactional runner](postgres-transactional-projections.md):
`run_projection` can miss an event there
([the ordering caveat](../concepts/projections.md#ordering-and-the-postgresql-caveat)),
and for an automation a missed event is work that is never done.

The projector retries every failure, because `apply` can fail only when the
to-do database does, and that says nothing about the event:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:todo_projector}}
```

## Observe and act in separate loops

`Projector::apply` is synchronous and has no store, so it cannot issue a
command. The automation therefore has two halves: a continuous projection
that observes, and a loop that reads the list and acts.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:act}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/automations.rs:run}}
```

`run_reservations` returns when either half fails. Spawn it on a task and
supervise it as you would
[a projection](projections-in-production.md#supervise-the-task): log what it
returns and start it again after a delay. In the worst case an event waits
one sleep of the projection and then `pause` before its command is issued.

A `ConcurrencyError` from `execute` means the copy's stream was busy; the
copy is still listed and the next pass tries again. Any other error ends the
pass. `ReserveCopy` is never refused, so a refusal here is a defect worth
stopping for. If your command can be refused, decide what each refusal means
before you deploy: an item whose command is refused on every pass stays on
the list for good. Either the command should succeed and record nothing when
the work no longer applies, or it should record an event that takes the item
off the list.

## Know what a crash can do

The process can stop between any two steps. If it stops after the projection
listed a copy and before the loop acted, the copy is still listed after the
restart and the next pass issues the command. That is what the durable list
buys.

If it stops after the command committed and before the projection applied
`CopyReserved`, the copy is still listed and the command is issued a second
time. The same happens without a crash whenever a pass runs before the
projection has caught up. The command must therefore be safe to repeat:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/library.rs:reserve_copy}}
```

The second execution folds the first one's `CopyReserved`, finds the copy no
longer on the shelf, and records nothing.
[Test for conflicts and failures](testing-failures.md#test-an-automations-crash-windows)
shows a test for each gap.

Recording nothing has a cost on durable backends. An append with no events is
not version-checked by the SQLite, PostgreSQL or file store, a known defect
([#58]; see
[Commands that emit nothing](../concepts/command-execution.md#commands-that-emit-nothing)),
so "nothing to do" can be decided on a stream that changed after it was
read, and `execute` does not retry it. This automation loses nothing by
that. Whatever changed the stream was an event, the projection applies it,
and if it leaves the copy on the shelf with a hold waiting, the copy is
listed and a later pass reserves it. The protection would fail if the loop
treated `Ok` from `execute` as "done" and removed the item itself. Let
events, and nothing else, take items off the list.

## Run more than one instance

The observing half is covered by projector
[leadership](../concepts/projections.md#leadership): a second instance's
`run_projection` returns `ProjectionError::LeadershipError`, and because
`run_reservations` ends when either half ends, that instance stops acting
too. Wrap the call in the same
[standby loop](projections-in-production.md#run-more-than-one-instance) you
use for projections and one instance takes over when another stops.

The acting half has no coordination of its own. Nothing in EventCore stops
two processes from reading one to-do table and issuing the same commands, and
tying the loop to the projection narrows that without closing it: a standby
can finish a pass before its projection is turned away, and SQLite leadership
does not reach across processes ([#68]). Two loops acting at once are safe
here only because `ReserveCopy` is safe to repeat; the cost is duplicate reads
and version conflicts. If an item's work must not overlap, as with a call to
another system, add your own exclusion, such as a row lock or a lease column
on the to-do table.

## Trigger work by time

Nothing in EventCore fires at a time, and a loan becoming overdue records no
event for a projector to see. Time is
[an input to commands](../concepts/design-guidelines.md#pass-time-randomness-and-new-ids-in-as-command-fields),
so work triggered by time needs a scheduler of your own that supplies it.

For overdue notices, keep a durable read model of open loans with their due
dates, built from `LoanOpened` and `LoanClosed`. On each tick of a timer or a
cron job, read the clock once, select the loans due before that date, and
issue a command for each that carries the date, say
`SendOverdueNotice { member, copy, today }` recording `OverdueNoticeSent`
(both additions to the tutorial's model). The command decides from the
member's stream and `today`: it records the notice if the loan is open, past
due and not yet noticed, and records nothing otherwise. The projector removes
the loan from the list when it sees the notice.

Select by state ("due before today, no notice recorded") and not by interval
("became due since the last tick"). A scheduler that was down for a day then
catches up on its next tick, and a tick that runs twice issues commands that
record nothing.

## Act on other systems

EventCore has no outbox, and an append and a call to another system cannot
be made atomic, so pick the order and accept what it implies. If the loop sends
the email and then executes the command that records it, a crash between the
two sends the email again: delivery is at least once, and the receiver must
recognize a repeat. Give it a key derived from the item, such as the copy and
its due date, which is the same on every attempt. If the loop records first
and sends second, a crash loses the email, and nothing lists it again.

On PostgreSQL the
[transactional runner](postgres-transactional-projections.md#act-after-the-commit)
supplies an outbox. Its projector writes read-model rows in the same
transaction as its progress, so an outbox row is written once for each event.
A dispatcher then sends the rows, at least once. The runner's after-commit
action runs at most once and can be lost, so use it to wake the dispatcher and
never as the delivery itself.

## See that it is stuck

An automation that has stopped produces no errors; work stops being done.
The value `run_reservations` returns is the only report of a failed half, so
log it where you supervise the task.
[Projection lag](observability.md#measure-projection-lag) for the to-do
projector shows an observing half that is running and behind. The age of the
oldest item on the list shows an acting half that is failing or an item that
can never be completed: store the time an item was first listed in its row
and alert when the oldest exceeds what the business tolerates.

None of these sees an event the projector was never given. A reader drops a
stored event it cannot deserialize before the projector is called ([#66]), so
the item is never listed. The count comparison in
[Rebuild a read model](projections-in-production.md#rebuild-a-read-model)
detects that, and [Evolve event schemas](schema-evolution.md) explains how to
avoid it.

[#58]: https://github.com/jwilger/eventcore/issues/58
[#66]: https://github.com/jwilger/eventcore/issues/66
[#68]: https://github.com/jwilger/eventcore/issues/68
[#74]: https://github.com/jwilger/eventcore/issues/74
[#88]: https://github.com/jwilger/eventcore/issues/88
