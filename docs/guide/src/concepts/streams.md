# Streams and consistency boundaries

EventCore's guarantees are stated in terms of streams: which ones a command
reads, which it writes, and what is checked about them when it commits. This
chapter defines those terms exactly, so that you can say what a command is
protected against and which commands will conflict. It assumes you have built
the [multi-stream](../tutorial/03-multi-stream.md) and
[dynamic discovery](../tutorial/04-dynamic-streams.md) steps of the tutorial,
or know event sourcing well enough to read the lending-library examples cold.

## What a stream is

A stream is an ordered, append-only sequence of events that share a stream
ID. In the library, `member-12` holds everything that happened to one member
and `copy-7` holds everything that happened to one barcoded copy. EventCore
attaches no other meaning to a stream. It has no schema, no owner type, and no
lifecycle: a stream that has never been written reads as an empty sequence,
and the first append to it creates it. EventCore has no operation that
updates, deletes, truncates or closes a stream.

A stream is the unit of reading, because a command always reads a stream from
its first event to its last. It is also the unit of conflict detection,
because EventCore detects concurrent change by comparing how long a stream
was when a command read it with how long it is when the command writes. Both
facts shape how you draw streams, as
[Concurrency and retries](concurrency.md#stream-design-decides-contention)
shows.

## Stream IDs

A [`StreamId`](https://docs.rs/eventcore/latest/eventcore/struct.StreamId.html)
is a validated string. `StreamId::try_new` trims surrounding whitespace, then
returns an error if the result is empty, longer than 255 characters, or
contains any of the characters `*`, `?`, `[` or `]`. Those four are reserved
so that a stream ID can never be mistaken for a glob pattern when a backend
filters streams by pattern.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/streams.rs:stream_id_rules}}
```

Everything else about the ID is yours to decide. The book uses a `kind-number`
convention (`member-12`, `copy-7`) because a shared prefix lets you recognise
a stream's purpose at a glance, but EventCore does not parse it. Two commands
refer to the same stream exactly when their IDs are equal strings, so build
IDs in one place. `EventFilter::prefix` compares literally and respects case
on all shipped backends: `copy_` matches `copy_7`, not `Copy_7` or `copy-7`.
A `%` in the prefix also stands for itself.

A parser can return `Result<StreamId, StreamIdError>` with both types imported
from `eventcore`. Match `StreamIdError::NotEmptyViolated` for a blank ID,
`LenCharMaxViolated` for a long one and `PredicateViolated` for a reserved
character. The [constructor errors](../reference/errors.md#constructor-errors-of-value-types)
also cover prefixes and patterns.

## Versions and positions

An event has a place in its own stream and a place in the sequence that
projections read.

A stream version is an event's place within its own stream. The first event
in a stream has version 1, the next has version 2, and the version of the
stream as a whole is the number of events in it, with 0 for a stream that does
not exist yet. The store assigns versions at append time with no gaps, and
they are what optimistic concurrency compares. A file store recomputes
versions from the transaction history on open or refresh. A git merge can insert an
event earlier in the stream, changing the versions of later events.
`execute` tracks versions for you. For a [direct append](../how-to/custom-backend.md#append_events),
import `EventStore`, `StreamVersion` and `StreamWrites` from `eventcore` and
register each stream with the version you expect.

A [`StreamPosition`](https://docs.rs/eventcore/latest/eventcore/struct.StreamPosition.html),
called a position in this book, is an event's place in the sequence a store
delivers to [projections](projections.md), across all streams. A projector
receives the position of each event, and the runner stores the last one as a
checkpoint so that it can resume. A position is opaque. It wraps a UUID, which
`into_inner()` returns and `StreamPosition::new` accepts, so you can store one
next to a read model; it implements `Ord` and `Display` but not the serde
traits. Comparing two positions from the same store is the only operation
that means anything.

What a position orders depends on the backend:

| Backend | What the position is | What its order means |
| --- | --- | --- |
| `eventcore-memory` | The event's UUIDv7 ID, generated during the append | The order in which events were appended |
| `eventcore-sqlite` | The same | Append order through one store value. The [write lock](../how-to/sqlite.md#how-writers-share-a-file) does not guarantee UUID order across processes |
| `eventcore-postgres` | The same, generated in the application process that writes, before its transaction commits | The order in which IDs were generated, by each writing process's clock. It is not commit order |
| `eventcore-fs` | A clone-local sequence number and a fingerprint of the visible event IDs through that number | The order in which this clone first saw each event; another clone of the same history numbers them differently |

Never compare positions taken from different stores or from different clones
of a file store, or across a change in its delivery history. A file reader
rejects an unverifiable checkpoint, including one from 3.1.0; see
[Recover a file projection](../how-to/file-store.md#recover-a-file-projection).
Never treat position order as the order in which things
happened in the business: it is a delivery order for one reader. If a read
model needs to know when a copy was lent, that date belongs in the `CopyLent`
event. The PostgreSQL row has a serious consequence for projections, which
[Projections](projections.md#ordering-and-the-postgresql-caveat) explains.

## Declaring the streams a command uses

Before EventCore can run a command it must know which streams to read. A
command supplies them by implementing
[`CommandStreams`](https://docs.rs/eventcore/latest/eventcore/trait.CommandStreams.html),
whose single method returns a
[`StreamDeclarations`](https://docs.rs/eventcore/latest/eventcore/struct.StreamDeclarations.html):
a non-empty list of distinct stream IDs.

Most commands derive it. `#[derive(Command)]` generates the implementation
from the fields you mark with `#[stream]`, in the order the fields are
written:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/domain.rs:lend_copy_struct}}
```

The derive works on structs with named fields, including structs with lifetime,
type and const parameters. Mark at least one field with `#[stream]`, without
arguments. Each marked field must implement `eventcore::StreamIdentity`.
`StreamId` does so directly. To distinguish a member ID from a copy ID at
compile time, wrap each in a single-field struct such as
`#[derive(eventcore::StreamIdentity)] struct CopyId(StreamId);`. The derive
is available with the default `macros` feature. If the field is a type
parameter, give it a `StreamIdentity` bound. The generated code clones the
stream ID, not the wrapper.

If two marked fields hold the same ID at run time, the generated code keeps
the first and drops the repeat. A command with two copy fields, such as one
that moves a hold from one copy to another, therefore does not fail when both
fields name the same copy, and your `handle` must decide whether that case
makes sense.

When the number of streams is not fixed by the shape of the struct, implement
`CommandStreams` by hand. `StreamDeclarations::single` builds a declaration
for one stream, and `StreamDeclarations::try_from_streams` builds one from any
iterator, returning an error if the iterator is empty or repeats an ID.
Because `stream_declarations` itself cannot fail, do that validation when the
command is constructed. `AcquireCopies`, an addition to the tutorial's model,
shelves several copies of one title in one command:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/streams.rs:manual_streams}}
```

To tell an empty list from a duplicate, return
`Result<Self, StreamDeclarationsError>` from the constructor and propagate
`try_from_streams` failures with `?`. Import
[`StreamDeclarationsError`](../reference/errors.md#streamdeclarationserror)
from `eventcore`.

The order of the declaration is the order in which EventCore reads the
streams, and therefore the order in which your `apply` sees their events, as
[How a command executes](command-execution.md#the-order-of-the-fold)
explains.

## The consistency boundary

A command's consistency boundary is the set of streams it read: the streams
it declared plus any it discovered. The guarantee is this:

> When `execute` returns `Ok`, every stream in the boundary was still at its
> expected version at the instant of the append. The store appended any new
> events atomically with that check.

Atomically means all of the command's events are stored or none are, across
every stream they target. If another writer slipped an event into any stream
between its read and the append, the store reports a version conflict, even
for [commands that emit nothing](command-execution.md#commands-that-emit-nothing).
The command runs again if the retry policy allows it.

If `handle` returns an error, `execute` checks the same boundary with an
empty append unless the command read just one distinct stream. The check
covers only the instant of the append, not what happens afterwards. See
[What `handle` can rely on](command-execution.md#what-handle-can-rely-on).

The boundary includes streams the command reads and does not write, which
lets a rule span streams without recording a fact in each of them. The
tutorial's [`PlaceHold`](../tutorial/03-multi-stream.md) declares the copy's
stream and the member's stream. It records one fact, `HoldPlaced`, in the
copy's stream, and reads the member's stream for one rule: only a member may
place a hold. The member's stream is a read-only stream of that command.

The test below arranges for another desk to lend a different copy to the same
member after `PlaceHold` has read its streams and before it appends. That loan
writes `LoanOpened` to `member-30`. `PlaceHold` writes nothing there, yet its
first append is rejected, because a stream it based its decision on has
changed. `RacingStore` is a test helper in the example crate: a store wrapper
that runs one other piece of work immediately before the first append.
[Test for conflicts and failures](../how-to/testing-failures.md) covers the
tools for provoking conflicts in tests.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/streams.rs:read_only_conflict}}
```

The conflict in that test protected nothing: a new loan does not change
whether Grace is a member. The version check works on streams, not on the
facts a decision used, so even an unrelated change can force a retry.
Declare the streams the decision needs and no others;
[Concurrency and retries](concurrency.md#stream-design-decides-contention)
weighs the cost of reading a stream that is written often.

The boundary belongs to one command: two commands executed one after the other
are two separate atomic units, and nothing ties them together. It also belongs
to one store: a command cannot span two event stores, or an event store and
another database.

For the file store that means **one clone**. If two offline desks each
place a hold for the same member on different copies, both check the member
stream locally. Neither writes to it, so merging the files does not report
a fork on that stream. If instead they both write to the same copy from
the same version, both writes survive and the store reports a
[fork](../how-to/file-store.md#what-a-fork-is) until explicitly settled.
Merging cannot run the original version checks across clones.

## Discovering streams at run time

Sometimes the streams a decision needs are not known until some history has
been read. Returning a copy starts from a barcode; the borrower, and so the
member stream to update, is recorded in the copy's own events. A command
handles this by returning a
[`StreamResolver`](https://docs.rs/eventcore/latest/eventcore/trait.StreamResolver.html)
from `CommandLogic::stream_resolver`. The tutorial chapter
[Discovering streams at run time](../tutorial/04-dynamic-streams.md) builds
that command, and [Design guidelines](design-guidelines.md) discusses when to
discover a stream and when to require its ID as input.

After EventCore finishes reading each stream, it calls
`discover_related_streams` with the command state folded so far. Every ID the
resolver returns that has not been scheduled before is added to the back of
the queue of streams to read. IDs already read or already queued are ignored,
so returning the same stream repeatedly is harmless. The resolver is called
again after each newly discovered stream, which lets discovery chain: a
stream found in the first round can reveal another. A discovered stream is in
the consistency boundary on the same terms as a declared one. It is read
completely, its version is checked at the append, and the command may write
to it.

The resolver is first called after the first declared stream, before the
others have been read, so it sees partial state and must cope with it.
Discovery is also part of each attempt: after a version conflict the command
starts over from its declared streams, and the resolver may discover a
different set the second time.

`RetryPolicy::max_streams(usize)` limits each attempt to 1,024 distinct
streams by default. Declared and discovered streams share the limit. An ID
already queued or read costs nothing more. Zero allows no streams, so even
the first declaration fails.

If adding a stream would exceed the limit, `execute` returns
`CommandError::ValidationError` naming the limit and that first excess
stream. It does not call `handle` with a partial history, write anything or
retry. The same rule applies with [snapshots](snapshots.md).

The limit bounds the number of streams EventCore schedules, not the work a
resolver does before returning its list. Keep that work finite and cheap:
`max_streams` cannot interrupt a resolver or set a deadline for `execute`.

## How events reach streams

A command does not say where its events go. Each event says it for itself,
through [`Event::stream_id`](https://docs.rs/eventcore/latest/eventcore/trait.Event.html#tymethod.stream_id).
When `handle` returns, EventCore takes each event in order, asks it for its
stream, and adds it to the pending write for that stream. Events for the same
stream keep the order they had in the returned list.

An event may only target a stream inside the consistency boundary. If an
event names any other stream, EventCore has no version to check for it, so
the whole write fails before anything reaches the store:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/streams.rs:undeclared_stream}}
```

This is a programming error, returned as `CommandError::EventStoreError`
wrapping `EventStoreError::UndeclaredStream` and not retried. It usually
means a `#[stream]` attribute is missing, or an event's `stream_id` returns
a different field than the one you intended.
