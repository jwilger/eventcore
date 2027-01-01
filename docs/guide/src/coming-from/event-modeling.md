# EventCore for event modelers

You arrive with an event model: slices, each with its Given/When/Then. This
chapter turns each of the four Event Modeling patterns into EventCore code and
each specification into a test, and it names the one design decision the model
leaves open: the stream each event is stored in. It assumes you read Rust.
[Crates and feature flags](../reference/crates.md#which-crates-to-depend-on)
lists what to add to `Cargo.toml`, and
[EventCore for event sourcers](event-sourcing.md) lists what EventCore leaves
out.

## The translation

| In the model | In EventCore |
| --- | --- |
| Event | A variant of an enum that implements [`Event`]. Its fields are the event's data, and one of them is the ID of the stream it belongs to. |
| State change slice | A command: a struct that implements [`CommandLogic`], run with [`execute`]. |
| Given (of a state change) | The events in the streams the command declares, folded into the command's state by `apply`. |
| When | The command struct's fields. |
| Then | The events `handle` returns, or the error it returns when the command is refused. |
| State view slice | A [`Projector`], run with [`run_projection`], that writes a read model. |
| Automation | A projector that keeps a to-do list, and application code that calls `execute` for each item. EventCore has no automation type. |
| Translation | An adapter you write: it parses external input into a command's fields and calls `execute`. Sending information out to another system is an automation. |
| Screen, lane | Nothing. These stay in the model. |

## A state change becomes a command

The slice is "lend a copy" in a lending library. Its specification reads:

```text
Given  CopyAcquired (copy 7, "Dune")
       MemberJoined (member 12, "Ada")
When   LendCopy (copy 7, member 12, today 2026-03-02)
Then   CopyLent   (copy 7, member 12, due 2026-03-23)
       LoanOpened (member 12, copy 7, due 2026-03-23)
```

The events come first, because every slice shares them, as variants of one
enum:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/library.rs:events}}
```

**When** is a struct. Its `#[stream]` fields say which streams hold the Given,
and its other fields are the rest of the command's input:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:command}}
```

**Given** is a state type and a fold. The state holds only what this slice's
rules read. `CopyStatus` and `HoldQueue` are small folds that lending and
reserving both embed in their own state:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:state}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/library.rs:copy_status}}
```

**Then** is `handle`: the rules, and the events to record when they pass. Each
scenario in which the command is refused is a variant of an error enum:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/library.rs:errors}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:logic}}
```

Nothing registers the slice and it extends no base class. Code that receives
the request builds a `LendCopy` and passes it to `execute` with a store.

Slices are not fully independent in code, because they share the event enum.
Most folds read a few variants and end in a wildcard arm, `_ => {}`, as
`LendCopy::apply` does, so they compile when you add a variant and ignore the
new event silently: every `apply` has to be reviewed. A match with no wildcard
arm, such as `CopyStatus::apply`, stops compiling until you decide what the
new event means there.

## A Given/When/Then becomes a test

[`TestScenario`], in `eventcore-testing`, has the three steps of a
specification as methods. The specification above is this test:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:scenario_accepts}}
```

And the scenario in which the loan limit refuses the command:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/lend_copy.rs:scenario_refuses}}
```

`given_events` takes one stream ID and the events for that stream, so a Given
that spans two streams is two calls. `when` runs the real `execute` against an
in-memory store, so the test takes the same read, fold, decide and append path
as production.

A Then cannot be transcribed on its own. `then_events` compares with the
collected events of the command's event type in append order, the Given
events included. That is why the test builds its expected list from Given
plus Then. `failed_with` compares the display text of two errors, so give
every refusal its own message.

[Testing](../tutorial/07-testing.md) goes further, and
[Test for conflicts and failures](../how-to/testing-failures.md) covers what a
Given/When/Then cannot express: concurrent writers and failing stores.

## A state view becomes a projector

The catalog slice shows each copy's title and where it is. Its read model is
plain data with a function from one event to one update:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/catalog.rs:read_model}}
```

The projector hands each event to it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/catalog.rs:projector}}
```

A projector receives every event of its event type, from every stream, in the
store's delivery order, and ignores the ones its read model does not use. It
does not receive the stream version, a timestamp or any metadata: a read model
can show only what is in the events' fields.

A state view's specification is Given/Then. `TestScenario` has nothing for it:
record the Given events, run the projection once, and assert on the read
model.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/catalog.rs:view_test}}
```

By default `run_projection` reads pages of up to 1,000 events until it finds
an empty page. One batch run therefore covers the whole Given, however many
pages it spans. Check that the run succeeded before asserting on the view:
by default an event that cannot be decoded stops the run before `apply`.
A deployed read model can run the same projector in continuous mode and is
eventually consistent with the events.
[Read models](../tutorial/05-read-models.md) builds the catalog, and
[Projections](../concepts/projections.md) states the delivery and checkpoint
semantics.

## An automation becomes a projector and a command

The automation in the model is: when a copy with a waiting hold is returned,
reserve it for the member who is next in line. The model draws a to-do list, a
processor (the robot, in some Event Modeling material) and a command. The code
has the same three parts.

The to-do list is a read model fed by a projector:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/reserve_copy.rs:todo_list}}
```

The command is an ordinary state change slice whose only input is the copy.
Who is next in line is part of its Given, read from the copy's stream:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/reserve_copy.rs:command}}
```

The processor is application code. One pass brings the to-do list up to date
and issues the command for each item:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/reserve_copy.rs:automation}}
```

`Projector::apply` is synchronous and cannot call `execute`, which is why the
projector records work and separate code performs it. A projector can see an
event more than once, and the to-do list can be out of date by the time the
command runs, so the command takes only the copy's identity from the list and
decides from its own Given. When there is nothing to reserve it records
nothing and succeeds, because "already done" is a normal outcome and not a
broken rule. The test runs two passes and expects one reservation:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/reserve_copy.rs:automation_test}}
```

On the SQLite, PostgreSQL and file stores, a command that returns no events is
not version-checked, a known defect ([#58]) that
[How a command executes](../concepts/command-execution.md#commands-that-emit-nothing)
explains. For `ReserveCopy` it means that a return or a hold that lands while
the command is deciding "nothing to do" goes unnoticed by that run. The event
puts the copy on the to-do list, and the next pass reserves it.

An automation is the right pattern when the reaction depends on something
outside the triggering command's boundary, such as time passing or another
system. This one only shows the pattern: the hold queue is in the copy's own
stream, so the command that returns a copy could record `CopyReserved` itself,
and one command is the better design whenever it has the information.
[Automations](../tutorial/06-automations.md) builds the same pattern, and
[Run automations in production](../how-to/automations.md) covers deploying
one.

## A translation becomes an adapter

A translation slice brings information in from outside: a webhook, a message
from another team's system, a file import. In code it is the function that
receives that input: it parses the payload into the types a command's fields
use, turns away input that does not parse, and calls `execute`. What the
command records is a fact in your own vocabulary, so nothing downstream
depends on the external format.
[Call EventCore from a web handler](../how-to/web-handlers.md) shows such an
adapter for HTTP.

## Choosing streams: the step the model leaves open

An event model says which events exist and which slices read and write them.
It does not say which stream each event is stored in. A lane usually gives you
the kind of stream (`member-`, `copy-`). It does not give you the instance,
and it does not tell you when one event on the board must become two.
EventCore needs the answer: every event is stored in exactly one stream, a
command folds every event of every stream it reads, and it may append only to
streams it read, running again if any of them changed in the meantime.

Work from the slices' Givens. For each state change, list the events its Given
draws on and ask what identifies the set it needs: "the events about this
copy" and "the events about this member" for lending. Each such identity is a
stream the command declares. If a Given needs events that can be named only
after reading others (returning a copy needs the stream of whoever borrowed
it), the command discovers that stream at run time, as
[Discovering streams at run time](../tutorial/04-dynamic-streams.md) shows.

When two slices need the same fact under different identities, it becomes two
events. "Copy lent" is a fact about the copy and a fact about the member. The
loan limit reads only the member's stream and shelf status reads only the
copy's, and each must find the fact where it reads, so the command records
`CopyLent` in the copy's stream and `LoanOpened` in the member's, atomically.
When you make that split, update the model so that both events appear on it.

[Design guidelines](../concepts/design-guidelines.md) gives the trade-offs
between wide and narrow streams, and the pattern for a rule that is not about
one thing, such as a value that must be unique across members.

## Where information completeness shows up

A model is information complete when every field of every event and read model
can be traced to where its value comes from. The two traits hold you to that
in code.

`handle` has two inputs: the command's own fields and the state folded from
the Given. It is synchronous, and it is not handed the store, a clock or any
service. Every field of every event it returns is therefore built from the
When or the Given, and a field you cannot build from them is a gap in the
model that you find while writing the function. The due date on `CopyLent` is
the clearest case. The decision has no clock, so `today` is a field of
`LendCopy`, the model must show the screen that supplies it, and the due date
is computed from it. Rust will not stop you from reading the system clock
inside `handle`;
[Design guidelines](../concepts/design-guidelines.md#pass-time-randomness-and-new-ids-in-as-command-fields)
explains why that breaks the command.

`Projector::apply` has one input that carries data, the event. A column in a
read model that no event field can fill is a gap in the model, and you find it
when you try to write the projector.

The compiler checks that a value of the right type exists for each field. It
does not check that the value is the intended one.

## Experimental tooling for models

EventCore has experimental tools for event modelers: a modeling layer that
records where each field's value comes from, a check of those records, and
`eventcore-check`, which reads a model written in TEML and can run its
scenarios against your code. All are off by default and outside the stable
compatibility guarantee; see
[What experimental means](../experimental/overview.md).

[`Event`]: https://docs.rs/eventcore/latest/eventcore/trait.Event.html
[`CommandLogic`]: https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html
[`execute`]: https://docs.rs/eventcore/latest/eventcore/fn.execute.html
[`Projector`]: https://docs.rs/eventcore/latest/eventcore/trait.Projector.html
[`run_projection`]: https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html
[`TestScenario`]: https://docs.rs/eventcore-testing/latest/eventcore_testing/struct.TestScenario.html
[#58]: https://github.com/jwilger/eventcore/issues/58
