# Discovering streams at run time

A return starts from a barcode and nothing else. The command that records it
has to find the borrower's stream in the copy's history and bring that stream
into the same atomic decision, which EventCore calls dynamic stream discovery.
You need the crate from [One decision, two streams](03-multi-stream.md).

The outcome must include `LoanClosed` in the borrower's stream, or that member
would stay at their loan limit forever. The desk does not know who the
borrower is, and the copy's stream does: its latest `CopyLent` names the
member.
[Modeling the library](../foundations/modeling-the-library.md#return-a-copy)
works through why the model is shaped this way.

## Declare what you know

The command marks the one stream it can name up front, and its state holds
what it needs to learn from that stream. Start `src/return_copy.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/return_copy.rs:command}}
```

## Say what else to read

A command adds streams to its boundary by implementing
[`StreamResolver`](https://docs.rs/eventcore/latest/eventcore/trait.StreamResolver.html)
on itself, with its state type as the trait's parameter. The one method
receives the state folded so far and returns the streams that state says are
also needed. Add it to `src/return_copy.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/return_copy.rs:resolver}}
```

If the copy is out, the resolver returns the borrower's stream. If it is not,
there is nothing more to read and it returns an empty list.

The resolver takes effect only if the command hands it to EventCore, through
the `stream_resolver` method of `CommandLogic`. The default implementation
returns `None`, so the command's logic, which completes the file, overrides
it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/return_copy.rs:logic}}
```

## When discovery runs

`execute` runs `ReturnCopy` like this:

1. It reads the declared stream, the copy's, and folds its events. The state
   now holds the borrower.
2. It calls `discover_related_streams` with that state and receives the
   member's stream, which it queues for reading.
3. It reads the member's stream and folds those events through the same
   `apply`. `ReturnCopy` has no use for them, so they fall through the
   wildcard arm.
4. It calls the resolver again, as it does after every stream it finishes,
   declared or discovered, so that a newly read history can lead to further
   streams. The answer is the member's stream once more. That stream has
   already been read, so nothing is queued.
5. With no streams left, it calls `handle`.
6. It appends both events with the versions of both streams, exactly as it
   did for lending.

A discovered stream joins the consistency boundary on the same terms as a
declared one. It is read in full, its version is checked when the command
writes, and the command may write to it. `ReturnCopy` reads the member's
stream for that reason alone: its decision needs nothing from the member's
history, but a command can only write to a stream it has read, and reading is
what gives EventCore a version to check the write against.

## What a resolver may depend on

A resolver sees the command's own fields, through `self`, and the state folded
so far. It has no store, cannot wait, and is called several times in one
execution, so write it as a pure function of those two inputs.
Returning a stream that is already in the boundary is harmless.

"Folded so far" matters when a command declares more than one stream. The
first call comes after the first declared stream, before the others have been
read, so the state is partial. A resolver must return what it can from a
partial state and rely on being asked again.

> **Warning:** Nothing limits discovery. Each call may name new streams, each
> new stream is read, and each read triggers another call. A resolver that
> never stops naming new streams keeps `execute` reading forever, with no
> error and no timeout. This is a known defect
> ([#69](https://github.com/jwilger/eventcore/issues/69)). Until it is fixed,
> make sure the set of streams a resolver can name is finite for any history:
> `ReturnCopy` can name one.
> [Streams and consistency boundaries](../concepts/streams.md#discovering-streams-at-run-time)
> states the semantics in full.

Discover a stream only when the caller cannot name it. Lending takes the
member as input because the desk has the member's card in hand; a return
discovers the member because the desk has only the copy.
[Design guidelines](../concepts/design-guidelines.md#record-each-fact-once-in-the-stream-whose-decisions-need-it)
discusses the choice.

## Test it

Add the chapter's modules to `src/lib.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_ch4}}
```

The tests go in `src/returning_test.rs`. The first never passes Ada's stream
to `ReturnCopy`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/returning_test.rs:imports}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/returning_test.rs:return_by_barcode}}
```

A return for a copy that is not out finds no borrower, reads nothing further,
and is refused:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/returning_test.rs:return_not_out}}
```

Discovery is part of each attempt. After a version conflict the command
starts over from its declared streams, and the resolver answers from the new
state. In the last test, another desk takes the copy back and lends it to
Grace between this desk's read and its write. The append conflicts on the
copy's stream, the second attempt's fold names Grace, and her loan is the one
closed. Ada's stream, read during the abandoned attempt, plays no part in the
second.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/returning_test.rs:rediscovery}}
```

`cargo test` now runs twelve tests:

```text
test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
```

The library can record everything that happens at the desk. Answering
questions about it is the subject of [Read models](05-read-models.md).
