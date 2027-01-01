# Event sourcing from first principles

Event sourcing rests on one decision: store what happened, and compute
everything else from it. This chapter follows that decision from a single
database row to the design question that EventCore answers in its own way.
When you finish it you can explain what an event-sourced system stores, how it
makes decisions and answers queries, what that buys you, and what it costs.
You need only to have built an application on a database of mutable rows; the
chapter uses no EventCore API. Its examples come from the public library that
runs through the whole book, which lends physical copies of books to members.

## Two ways to store the same thing

A conventional design gives the library a `copies` table with one row per
physical copy and a `status` column. When a member borrows copy 7, the
application updates the row:

| id | title | status | borrower | due |
| --- | --- | --- | --- | --- |
| 7 | Dune | out | member 12 | 23 March |

The row is the current state, and the update destroyed the previous one. The
table can tell you that copy 7 is out. It cannot tell you how often it has been
borrowed, who had it last month, or whether it was ever returned late, unless
someone anticipated those questions and added columns or an audit table for
them.

An event-sourced design stores what happened to copy 7 and nothing else:

```text
copy-7
  1  CopyAcquired   title: Dune
  2  CopyLent       member: member-12, due: 2 March
  3  CopyReturned
  4  CopyLent       member: member-12, due: 23 March
```

Nothing here says "status: out". You reach that conclusion by reading the
list: the copy was acquired, and the last thing that happened to it was a loan
with no return after it. The list is the record, and the current state is
computed from it.

## Events

An **event** is an immutable record of something that happened in the domain,
named in the past tense. `CopyLent` states a fact: this copy went out to this
member with this due date. This book says "fact" for the thing that happened
and "event" for its stored record. Because a fact lies in the past, an event is
never edited or deleted. If a loan was recorded by mistake, the correction is a
new event that says so, as an accountant reverses an entry with another entry
and leaves the ledger intact.

A good event carries the facts of the moment that cannot be recovered later:
who, what, and any value that was decided or supplied at the time. The due date
is in `CopyLent` because it was fixed when the copy went out. Recomputing it
later from a loan period would give the wrong answer the day the library
changes its loan period.

## Streams and versions

A **stream** is an ordered, append-only sequence of events that share a
subject, identified by a name, its **stream ID**. `copy-7` above is a stream,
and it holds everything that has happened to that one copy. Member 12 has a
stream of their own, `member-12`. Every event belongs to exactly one stream.

An **event store** is the storage that holds the streams. At its core it
appends events to the end of a stream and reads a stream back in order. It
need not be a special product: tables in a relational database you already run
can be an event store, and so can a directory of files or, for tests, a
structure in memory.

A stream's **version** is the number of events it holds. An empty stream is at
version 0, and `copy-7` above is at version 4. The version gives a precise way
to say "the history as I saw it", which becomes important as soon as two people
act at once.

Order within a stream is exact and permanent. An event store also places the
events of all streams in one overall order, so that a reader that wants every
event in the system, as the read models later in this chapter do, can work
through them in sequence.

## Deriving state by folding

**State** is whatever you compute from events in order to answer a question.
You compute it with a **fold**: start from an empty value, then take each event
in order and produce the next value from the previous value and that event.

To learn whether copy 7 can be lent, start with "unknown copy" and walk the
stream:

| After event | State |
| --- | --- |
| (start) | unknown copy |
| `CopyAcquired` | on the shelf |
| `CopyLent` | out |
| `CopyReturned` | on the shelf |
| `CopyLent` | out |

The fold is an ordinary function with no I/O, so it is easy to test: give it
events, check the value that comes out.

The state is chosen to fit the question. Deciding whether a copy can be lent
needs only "on the shelf or not", and a report on popular titles would fold
the same events into a count of loans.

## Commands

A **command** is a request to change the system, named in the imperative:
`LendCopy`, `ReturnCopy`. Where an event states what happened, a command asks
for something to happen, and it can be refused.

Handling a command takes three steps:

1. Read the relevant history and fold it into the state the decision needs.
2. Decide. Either the request breaks a rule and is refused, or it is accepted.
   An accepted request can produce new events or find nothing left to do.
3. Append any new events to their streams.

For `LendCopy` on copy 7, step 1 folds `copy-7` into "out", and step 2 refuses:
a copy that is out cannot be lent. Nothing is appended.

Step 1 runs for every command, which sounds expensive and usually is not. A
stream holds the history of one copy or one member, so a fold covers tens or
hundreds of events, fetched in one read. Where a stream does grow long enough
to matter, the folded state can be saved with the version it was computed at,
so that the next fold reads only the events after it.
[Command-state snapshots](../concepts/snapshots.md) describes how EventCore
does this and when it is not worth doing.

The decision in step 2 depends only on the command's inputs and the folded
state, so anything else it needs must arrive as an input. The date a loan
falls due is computed from a date supplied with the command, never from the
clock read in the middle of the decision, so that the same inputs and the same
history always produce the same events. Repeatable decisions matter for tests
and, as the next section shows, for retries.

## Two writers and the version check

Suppose copy 7 has come back, so `copy-7` ends with a `CopyReturned` at
version 5. Two librarians at different desks scan it for two different members
in the same second. Both commands read `copy-7` while it says "on the shelf",
both decide to lend, and both try to append `CopyLent`. If both appends
succeed, the history says one copy went out twice without coming back, a state
the rule was written to prevent. Each decision was correct for the history it
read; the fault is that the second was made against a history that was no
longer current.

A system built on mutable rows often prevents this with a lock: the first
writer locks the row and the second waits. Event-sourced systems usually use
**optimistic concurrency** instead: nobody waits, and each writer proves at the
moment of writing that nothing changed since it read.

The proof is the **expected version**. Step 1 of handling a command notes the
version of the stream it read. Step 3 tells the event store: add these events
only if the stream is still at that version. The store performs the comparison
and the append as one indivisible step.

```text
Desk A reads copy-7 at version 5 (on the shelf)
Desk B reads copy-7 at version 5 (on the shelf)
Desk A appends CopyLent, expecting version 5   -> appended, stream is at 6
Desk B appends CopyLent, expecting version 5   -> version conflict, stream is at 6
```

The store declines desk B's append. That is a **version conflict**: the store
reporting that the history moved. It says nothing about the library's rules,
so the response is to run the command again from step 1. On the second
attempt desk B reads version 6, folds it into "out", and the decision refuses
the loan for the real reason. Because decisions are repeatable functions of
input and history, a retry is always safe.

Optimistic concurrency costs nothing when writers do not collide, which is the
common case when streams are small and specific. Under heavy contention on one
stream it costs repeated work, which is a reason to keep streams narrow.
[Concurrency and retries](../concepts/concurrency.md) describes how EventCore
detects conflicts and retries.

## Read models

Folding one stream answers a question about one subject. The library's catalog
page needs every copy's title and availability, and folding ten thousand
streams to render a page is not an option.

A **read model** is data derived from events and shaped for one kind of query:
a table, a document, an in-memory map, a search index. A **projector** is the
code that says how each event changes a read model, and a **projection** is
the process of running that code over the stored events, in order, to build
the read model and keep it current. The catalog projector inserts a row on
`CopyAcquired`, marks it out with a due date on `CopyLent`, and marks it on
the shelf again on `CopyReturned`. The catalog read model ends up looking much
like the `copies` table from the start of this chapter, with one important
difference: it is disposable.

Because a read model is computed entirely from events, you can delete it and
run the projection again from the first event to get it back. Each read model
can use whatever storage suits its query, and a mistake in a projector is
repaired by fixing the code and rebuilding.

### Eventual consistency

A projection usually runs after the events are stored, as a separate step. For
a short interval a read model can therefore lag behind the events it is derived
from. This is **eventual consistency**: the read model will reflect every
stored event, and at any given instant it may not yet reflect the latest ones.
The same is true of anything else that works from a read model, including the
automations of the [next chapter](event-modeling.md#automation).

The consequence lands in the user interface. A librarian lends copy 7, the
command succeeds, and a catalog page fetched immediately afterwards may still
show the copy on the shelf. The interface has to be designed for this: the
command's own outcome already tells the screen that the loan succeeded, so the
screen can say so without consulting the catalog, or it can wait for the read
model to catch up before it refreshes.

A stale read model cannot cause a wrong decision, because commands decide
against streams, protected by the version check, and never against read
models. If a second librarian sees the stale catalog and tries to lend copy 7,
the command reads the copy's real history and refuses.
[Projections](../concepts/projections.md) covers how EventCore runs projections
and what it guarantees about delivery.

## What you gain

The history is the audit log, and it is complete by construction, because
there is no other way to change the system than to append an event.

You can ask temporal questions: which copies were out on the first of January,
how long the average loan lasted last year, whether member 12 has ever returned
anything late. The answer is a fold over events up to the date you care about.

New read models of old data are cheap. A question nobody thought of at launch
can be answered for the system's whole life by writing a projector and running
it from the first event, and the read model is populated as though it had
always existed.

When a copy ends up in a state that should be impossible, its stream shows the
exact sequence that led there, and the same events fed to the fold in a test
reproduce the problem.

## What it costs

Events are permanent, so their shape is a long-term commitment. Ten years from
now the system must still read the `CopyLent` events written today. Changing an
event's fields takes care and a deliberate technique;
[Evolve event schemas](../how-to/schema-evolution.md) describes the one
EventCore uses.

Permanence also collides with any duty to erase data. An event that contains a
member's name keeps it for as long as the events are kept, and EventCore has no
operation that deletes or rewrites a stored event. Decide before the first
event is written which personal data belongs in events at all. A common answer
is to hold it in ordinary mutable storage and put only an identifier in the
event. The library in this book records a member's name in an event only to
keep the example short.

Eventual consistency has to be designed for. Every screen that reads a read
model after a write needs an answer to "what if the model is behind".

There are more moving parts. Where a mutable-row system has tables and
queries, an event-sourced system has streams, commands, projections that must
be kept running, and the progress each projection has made.

Ad hoc queries are harder. A new question cannot be answered with a quick
`SELECT` against the event store as it can against a table of current state.
You query a read model, and if no read model has the data, you build one
first.

These costs are worth paying when the history itself has value, when rules
depend on what happened and in what order, or when the system must explain how
it reached its current state. For a settings page or a lookup table, mutable
rows remain the better tool, and the two approaches can live in the same
application.

## The unit of consistency

So far each decision has involved one stream. In a relational database the
question of what happens when a decision involves two hardly comes up: you open
a transaction, read both rows, update both, and the database makes the whole
exchange atomic whichever tables it touches. The version check gives a narrower
guarantee, for one stream: append these events if this stream is still as I
read it. A decision that depends on two histories needs that guarantee for
both at once, so something has to say which streams belong to a decision, and
the event store has to check and write all of them in one step.

A decision's **consistency boundary** is the set of streams it read, every one
of which is checked for changes at the moment its events are written. The
central design question in event sourcing is who chooses that set, and when.

### The traditional answer: the aggregate

The simplest boundary is one stream, and the classic pattern, which comes from
the design approach called domain-driven design, is built on it. An
**aggregate** is a cluster of domain objects (a copy and the loans made of it,
say) that is loaded, changed, and saved as a unit, with one stream per
aggregate instance. A command addresses exactly one aggregate. The aggregate's
stream is read, the aggregate decides, and new events go to that stream alone
under one version check. The stream and the consistency boundary are the same
thing, fixed when you design the aggregate.

This works well while every rule concerns a single aggregate. "A copy that is
out cannot be lent" is a rule about one copy, and a `Copy` aggregate enforces
it.

### When one decision needs two histories

The library has a second rule: a member may have at most three open loans.
Lending copy 7 to member 12 is one decision that depends on two histories: the
copy's says whether the copy is on the shelf, and the member's says how many
loans the member has open. The outcome belongs in both: the copy is now out,
and the member now has one more loan.

With one stream per aggregate, `Copy` and `Member` are separate consistency
boundaries, and no single aggregate can check both rules and record both
outcomes. A design that stays inside the pattern has two ways out.

The first is a **saga**: a sequence of single-aggregate steps coordinated by
extra code. Lend the copy first, then try to open the loan on the member. If
the member turns out to be at the limit, issue a compensating action that
undoes the first step, such as cancelling the loan on the copy. This works, and
it has a price. For a moment the system holds a state the business considers
impossible, a copy lent to someone who may not borrow it, and anything reading
during that window can see it. You must design and test the compensation, the
coordinator must survive a crash between steps, and the event history gains
events that exist only to support the mechanism.

A saga is the right tool when a process does span time or separate systems.
Ordering a replacement copy from a supplier and waiting a week for it to arrive
cannot be one atomic decision, however the events are stored. The price is
not worth paying when the business sees one instantaneous decision and the
steps exist only because the boundary was drawn too small to hold it.

The second way out is to enlarge the aggregate until it contains everything
the rule touches, for example one `Library` aggregate holding all members and
all copies. Now the rule can be checked in one place, and every loan in the
building contends on a single stream and a single version. Two librarians
serving unrelated members conflict with each other, and every decision folds
the history of the entire library.

Both come from the same constraint: the consistency boundary was drawn once,
around a noun, before the rules that cross it were known. Where the event
store can append to several streams in one step, a design can also leave the
pattern and write to both streams at once. That is sound only if both streams
were read and are version-checked as part of the one decision, which is the
approach of the next section.

### Letting the command name its streams

The alternative is to let each command state the set of streams its decision
must be consistent with. `LendCopy` names two: `copy-7` and `member-12`.
Handling it follows the same three steps as before, applied to the set:

1. Read both streams, noting each one's version, and fold them into one state
   that holds what this decision needs: whether the copy is on the shelf and
   how many loans the member has open.
2. Decide once, against both facts.
3. Append `CopyLent` to `copy-7` and `LoanOpened` to `member-12` as one atomic
   write, on condition that both streams are still at the versions read.

If either stream moved, nothing is written and the command runs again. No
impossible state is ever stored, there is no compensation to design, and the
streams stay small: a loan to member 12 conflicts only with other activity on
that member or that copy.

The version check covers every stream the decision read, including one it
appends nothing to. EventCore makes the check even when a command succeeds
without recording an event. It also checks a refusal if the command read
several streams. Otherwise a loan recorded between two reads could leave the
desk seeing the copy still on the shelf but the loan already on the member's
record. If the command read just one stream, a refusal needs no second check.

Sometimes the set of streams is not known when the command arrives. When a book
comes back, the desk scans a barcode and knows only the copy; which member
borrowed it is recorded in the copy's history. The command therefore starts
from `copy-7`, learns the member from what it reads, and only then can include
that member's stream in the same decision. A boundary that is chosen per
command can be extended in the middle of reading; one that is fixed by an
aggregate cannot.

This approach has its own requirements. The event store must be able to check
several stream versions and append to several streams as one atomic operation.
A command that reads many busy streams conflicts more often than one that reads
few, so the set should contain only what the decision needs.
[Design guidelines](../concepts/design-guidelines.md) gives guidance on
choosing streams and boundaries.

This is the model EventCore implements.
[Streams and consistency boundaries](../concepts/streams.md#the-consistency-boundary)
states exactly what it guarantees, and if you already work with aggregates and
sagas, [EventCore for event sourcers](../coming-from/event-sourcing.md) maps
your existing vocabulary onto it.
