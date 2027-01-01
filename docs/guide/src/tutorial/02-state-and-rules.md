# State and business rules

Your commands are about to look at what has already happened before they
decide, refuse what the library's rules forbid, and tell the caller why in a
form the caller can act on. You need the project from
[Record a first event](01-first-command.md).

## Lay out the crate

The library now grows past one file, so give it the shape it keeps for the
rest of the tutorial: a library crate with one module per command, and test
modules beside them.

```text
lending-library/
├── Cargo.toml
└── src/
    ├── lib.rs             module declarations
    ├── domain.rs          how streams are named
    ├── events.rs          every fact the library records
    ├── errors.rs          the rules a command can refuse to break
    ├── acquire_copy.rs    one command per file
    ├── join_library.rs
    ├── support.rs         helpers for tests
    └── acquiring_test.rs  this chapter's tests
```

Delete `tests/first_command.rs`, which has done its job, then replace the
contents of `src/lib.rs` with these declarations:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_ch2}}
```

The tests are modules inside the crate, compiled only for `cargo test`, and
not files under `tests/`, so that they can share the helpers in `support.rs`
and refer to the library with the same `crate::` paths its own code uses.

The code in this book is compiled and tested in the EventCore repository, in
[`eventcore-examples/tests/library`](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests/library).
Each file there is the file of the same name in your `src/`, so a listing is
what you type, unchanged. Listings contain `let _ =` in a few places where a
return value is discarded on purpose; the repository's lint settings require
that to be explicit, and yours need not.

Two more dependencies join `Cargo.toml`: `chrono` for the due dates in the
events, and `thiserror` for error types. The dependency sections now read:

```toml
[dependencies]
chrono = { version = "0.4", features = ["serde"] }
eventcore = "3.1"
eventcore-types = "3.1"
serde = { version = "1", features = ["derive"] }
thiserror = "2"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync", "time"] }

[dev-dependencies]
eventcore-memory = "3.1"
```

### Stream IDs

Every stream in the library belongs to a member or to a physical copy. The
functions that build their IDs go in `src/domain.rs`, so the scheme is written
down once:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/domain.rs:stream_ids}}
```

There are two of each because identifiers come from two places. A barcode
from a scanner or a form can be anything, so code at the edge of the program
calls a `try_` function and reports the failure. A barcode written in a test
is known to be good, and the plain functions save the test from handling an
error that cannot happen. `StreamId::try_new` returns an error type that no
EventCore crate exports, so it cannot be named in a signature (a known
defect, [#75](https://github.com/jwilger/eventcore/issues/75)); the `try_`
functions convert it to a type of the library's own on the spot.

The library uses the `StreamId` itself as the member's and the copy's identity:
it is the value events carry and commands take. A larger system would often
give each its own type (a `MemberId`, a `Barcode`) and derive the `StreamId`
from it; [Design guidelines](../concepts/design-guidelines.md) discusses the
choice.

### All the events

[Modeling the library](../foundations/modeling-the-library.md) lists eight
facts. Write them all now, in `src/events.rs`, so that later chapters only add
commands.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/events.rs:events}}
```

Member facts and copy facts share one enum because a command names a single
`Event` type, and EventCore decodes every stream the command reads as that
type. Lending, in the next chapter, reads a member's stream and a copy's stream
in one decision, so its event type must decode both histories. The rule of
thumb is one event enum for each set of streams that any command reads
together, which for this library is one enum for everything.
[Events](../concepts/events.md) covers how that scales.

The cost is that the type system no longer separates the two kinds of stream.
Nothing stops a command from building a `CopyLent` whose `copy` field holds a
member's `StreamId`. What routes an event is the value `stream_id` returns, so
the functions in `domain.rs` and the tests in this tutorial are what keep
facts in the right streams.

## Give rules a type

A command that breaks one of the library's rules is *refused*. The rules get
an enum of their own, in `src/errors.rs`, so that callers can tell them apart
by matching and not by comparing text.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/errors.rs:errors}}
```

The `From` implementation wraps a rule in
`CommandError::BusinessRuleViolation`, the variant of
[`CommandError`](https://docs.rs/eventcore/latest/eventcore/enum.CommandError.html)
that means "the command was refused", which boxes any error type. The enum
lists every rule in the tutorial; the variants nothing uses yet belong to later
chapters.

## Fold the past into state

So far, acquiring the same barcode twice records the fact twice. To refuse the
second attempt, the command has to know whether the copy's stream already
contains a `CopyAcquired`, which is the job of `State` and `apply`. The
command moves to `src/acquire_copy.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/acquire_copy.rs:acquire_copy}}
```

When you execute this command, EventCore starts from `State::default()`, which
for `bool` is `false`, and calls `apply` once for each event in the stream,
oldest first, passing the state returned by the previous call. This is the fold
described in
[Deriving state by folding](../foundations/event-sourcing.md#deriving-state-by-folding).
After the last event, the state says whether the copy has been acquired.

`apply` takes the state by value and returns the next state. You can mutate
the value you were given and hand it back, as later commands in this tutorial
do, or compute a new one as this command does.

`apply` cannot fail: its return type is the state, with no `Result`. Events
are facts that were accepted when they were recorded, so a fold has no
business refusing one. If your state cannot represent some sequence of
events, that is a gap in the state type to close.

The state belongs to this command alone. It is not stored anywhere and is
rebuilt each time the command executes. `AcquireCopy` needs one bit about the
copy, so one bit is all it keeps, and a different command reading the same
stream defines its own state holding what its own decision needs. Streams in
this tutorial stay short, so rebuilding is cheap; for a stream that grows long,
a command can opt into [command-state snapshots](../concepts/snapshots.md).

## Decide

`handle` receives the finished state and returns either the events to record
or an error. It is an ordinary synchronous function: no `.await`, no store, no
clock. Everything it may use is in `self`, the command's input, and in the
state. That restriction is what lets EventCore run it again safely when
another writer forces a retry, and it is what makes a decision testable
without infrastructure, as [Testing](07-testing.md) shows.

The [`require!`](https://docs.rs/eventcore/latest/eventcore/macro.require.html)
macro states a rule. If the condition is false, `handle` returns early with
the second argument converted into a `CommandError`. Otherwise execution
continues to the `Ok` at the end, and the events in it are appended to the
stream.

`require!` also accepts a message in place of a typed error, with optional
format arguments. `JoinLibrary`, which enrolls a member, uses both forms. It
goes in `src/join_library.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/join_library.rs:join_library}}
```

The first rule checks the command's own input and needs no state at all. (The
model does not mention it; the tutorial adds it to show the message form.) The
second has the same shape as the rule for copies.

## Tell a refusal from a failure

`execute` returns `Result<ExecutionResponse, CommandError>`. One variant of
`CommandError` is a refusal and the other three are failures, and the two
call for different responses. After `BusinessRuleViolation`, nothing was
written, and sending the same command again gives the same answer until the
history changes, so the caller reports the rule to the user.
`ConcurrencyError` means other writers kept changing the command's streams
until the retry policy gave up; nothing was written, and trying again later
is reasonable. `EventStoreError` and `ValidationError` are faults in the
infrastructure or the program that no user can fix.
[Errors](../concepts/errors.md) covers each variant in full.

To get the typed rule back out of a `BusinessRuleViolation`, downcast its
boxed source. A small function keeps that in one place, and a second turns
any outcome into what the lending desk's terminal shows. Add both to
`src/errors.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/errors.rs:refusal}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/errors.rs:desk_message}}
```

## See the rules hold

The tests in this tutorial execute many commands and read many streams, so
two helpers go in `src/support.rs`: `run` executes a command with the default
retry policy and drops the response, and `history` is the read-back you wrote
in [Record a first event](01-first-command.md).

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/support.rs:support}}
```

Both are generic over the store through the `EventStore` trait, so they keep
working when the store changes. A reference to a store is itself a store,
which is why `execute` accepts `store` here even though `store` is a `&S`.

The chapter's tests go in `src/acquiring_test.rs`, which starts with its
imports:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/acquiring_test.rs:imports}}
```

The first test acquires one barcode twice. The second execution reads the
stream, folds its one event into `true`, and `handle` refuses. The stream is
unchanged.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/acquiring_test.rs:acquire_twice}}
```

A rule written as a message has no type of yours inside it, so `refusal`
returns `None` for it and only the text is available. Use typed errors for
rules a caller might handle, and keep message rules for conditions that only
need to be shown to someone.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/acquiring_test.rs:message_rule}}
```

The last test shows the desk's wording for a success, a refusal and two
failures:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/acquiring_test.rs:desk_test}}
```

Run everything:

```sh
cargo test
```

```text
running 3 tests
test acquiring_test::a_rule_written_as_a_message_has_no_type_to_match ... ok
test acquiring_test::acquiring_the_same_copy_twice_is_refused ... ok
test acquiring_test::the_desk_tells_a_refusal_from_a_failure ... ok

test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

The rule holds for commands that run one after another. Two desks could still
each read an empty stream at the same moment, each decide the copy is new,
and each try to append `CopyAcquired`. The store accepts only one of those
appends, and [One decision, two streams](03-multi-stream.md) shows how, with a
decision where more is at stake.
