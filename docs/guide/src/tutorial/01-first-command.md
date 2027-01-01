# Record a first event

This chapter starts a Rust project that records one fact, "the library
acquired this copy", in an event store and reads it back. You need the ideas
from [Event sourcing from first principles](../foundations/event-sourcing.md)
(events, streams and commands) and Rust 1.88 or later. No EventCore crate
declares that minimum, a known defect
([#109](https://github.com/jwilger/eventcore/issues/109)), so on an older
toolchain the build fails inside `eventcore` with an error about let chains
and cargo does not say which version is needed.

The tutorial builds the library designed in
[Modeling the library](../foundations/modeling-the-library.md), one slice per
chapter. Every chapter ends with tests that pass, and everything you type is
shown in the chapter, together with the file it belongs in. Until the last
chapter the library is exercised only by its tests;
[A durable store](08-durable-store.md) puts it behind a program you can run.

## Set up the project

Create a library crate.

```sh
cargo new --lib lending-library
cd lending-library
```

This tutorial uses the development version **after 3.1.0**. Use the same Git
source for every EventCore crate, including those added in later chapters.
Commit `Cargo.lock` to keep them at the same revision as you work through
the book. Give `Cargo.toml` these dependency sections:

```toml
[dependencies]
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main" }
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync", "time"] }

[dev-dependencies]
eventcore-memory = { git = "https://github.com/jwilger/eventcore", branch = "main" }
```

`eventcore` is the crate your application code uses. `eventcore-memory`
provides an event store that keeps everything in memory. It is a development
dependency because the tutorial uses it only in tests;
[A durable store](08-durable-store.md) adds one that writes to disk.

EventCore is asynchronous and runs on Tokio. It waits between retries on
Tokio's timer, which is why the runtime needs the `time` feature. The
tutorial's own code uses `sync` from
[One decision, two streams](03-multi-stream.md) on.

Leave the generated `src/lib.rs` as it is for now and put this chapter's code
in a new file, `tests/first_command.rs`. It starts with these imports:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/first_command.rs:imports}}
```

## Name the stream

The copy with barcode `7` gets its own stream, and a stream is identified by a
[`StreamId`](https://docs.rs/eventcore/latest/eventcore/struct.StreamId.html):
a non-empty string that `StreamId::try_new` has checked
([Streams and consistency boundaries](../concepts/streams.md#stream-ids) lists
the rules). The library gives a copy's stream the ID `copy-` followed by the
barcode.

You do not create a stream. A stream exists once an event has been appended to
it, and reading a stream nobody has written to yields no events.

## Define the event

An event type is an ordinary Rust type that implements the
[`Event`](https://docs.rs/eventcore/latest/eventcore/trait.Event.html) trait.
An enum is the usual choice, because a stream holds several kinds of fact and
each becomes a variant. There is one kind so far. Add it to
`tests/first_command.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/first_command.rs:event}}
```

`stream_id` says which stream a given event belongs to, so every event carries
the `StreamId` of its stream as data. `event_type_name` gives the name that is
stored beside each event. It identifies the Rust type and not the variant:
every `LibraryEvent` is stored under the name `LibraryEvent`. Projections find
their events by that name, as [Read models](05-read-models.md) shows, so choose
one you will not need to change.

Every event is serialized to JSON when it is appended, which is why the type
derives `Serialize` and `Deserialize`, and `Event` requires `Clone`. `Debug`,
`PartialEq` and `Eq` let tests print and compare events.

## Define the command

A command is a struct holding the input to one decision. Acquiring a copy
needs to know which copy and what its title is. This also goes in
`tests/first_command.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/first_command.rs:command}}
```

`#[derive(Command)]` reads the `#[stream]` attributes and generates the code
that tells EventCore which streams this command works with. The derive applies
to a struct with named fields, at least one field must be marked `#[stream]`,
and each marked field must implement `StreamIdentity`. Here we use `StreamId`
directly; [typed IDs](../concepts/streams.md#declaring-the-streams-a-command-uses)
work too.

[`CommandLogic`](https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html)
is the part you write. `Event` is the type of the events in the command's
streams. `State` is whatever the command needs to know about the past in order
to decide, and `apply` builds it from the events already in the stream. This
first command decides without looking at the past, so its state is `()` and
`apply` has nothing to do. `handle` makes the decision and returns the events
to record, here always one.
[`NewEvents`](https://docs.rs/eventcore/latest/eventcore/struct.NewEvents.html)
is the list of events to append, and a `Vec` of events converts into it with
`.into()`.

## Execute it and read the stream back

[`execute`](https://docs.rs/eventcore/latest/eventcore/fn.execute.html) runs a
command against a store. It reads the command's streams, passes each event to
`apply`, calls `handle` with the resulting state, and appends the events that
`handle` returns. The third argument is a
[`RetryPolicy`](https://docs.rs/eventcore/latest/eventcore/struct.RetryPolicy.html),
which says how persistently to start again when someone else changes a stream
in the meantime; [One decision, two streams](03-multi-stream.md) makes that
happen. Finish `tests/first_command.rs` with a test:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/first_command.rs:test}}
```

On success `execute` returns an
[`ExecutionResponse`](https://docs.rs/eventcore/latest/eventcore/struct.ExecutionResponse.html),
whose `attempts` method reports how many attempts the command took.

The second half of the test looks at what was stored. Import
`eventcore::EventStore` to bring the trait's `read_stream` method into scope.
Its type parameter says what to decode the stream's events as. It returns an
asynchronous stream of events, oldest first, which
[`collect_events`](https://docs.rs/eventcore/latest/eventcore/fn.collect_events.html)
gathers into a `Vec`. Application code does not normally read streams this way,
because `execute` reads them for commands and projections read them for
queries; here it shows what the command did.

Run the test with its output visible:

```sh
cargo test --test first_command -- --nocapture
```

```text
running 1 test
attempts: 1
[
    CopyAcquired {
        copy: StreamId(
            "copy-7",
        ),
        title: "Dune",
    },
]
test acquiring_a_copy_records_the_fact ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

The stream `copy-7` now holds one event. Nothing in the program stores "the
current state of copy 7" anywhere. Because the store is in memory, the record
lasts as long as the `store` value does.

Executing the same command twice against one store would leave two
`CopyAcquired` events for one barcode, which cannot be right for a physical
object. The command has no way to know, because it never looks at the
stream's history. [State and business rules](02-state-and-rules.md) fixes
that.
