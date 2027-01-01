# Events

To EventCore an event is a value of one Rust type, stored as JSON under a
type name, and read back in two different ways: commands read whole streams,
and projectors select by type name. The design advice in the second half of
this chapter follows from those mechanics. You should already have defined an
event type, as in [Record a first event](../tutorial/01-first-command.md).

## The `Event` trait

An event is a value of a type that implements
[`Event`](https://docs.rs/eventcore/latest/eventcore/trait.Event.html). In the
library, one enum covers every fact:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/domain.rs:library_event}}
```

`stream_id(&self)` returns the stream this event belongs to. EventCore calls
it on every event a command returns, to
[route the event](streams.md#how-events-reach-streams). The event carries its
own stream ID as data, which is why each variant above has a `member` or
`copy` field.

`event_type_name()` returns a name for the type as a whole. It takes no
`self`, because the name belongs to the Rust type and every variant shares it:
each `LibraryEvent` is stored under the name `"LibraryEvent"`.
[How projections read events](#how-projections-read-events) explains what the
name is used for and why it must not change.

The trait's bounds are `Clone + Send + Serialize + DeserializeOwned +
'static`. The serde bounds exist because the stored form of an event is its
JSON serialization. `Clone`, `Send` and `'static` let backends keep events and
pass them between threads.

## What is stored

When a command commits, each event is stored with the value of `stream_id()`,
the value of `event_type_name()`, and a payload, which is the `serde_json`
serialization of the event value. The store also fixes the event's place in
its stream and its position.

The payload is exactly what `serde_json` produces for your type, so serde
attributes on the type control the stored form. An enum with serde's default
representation is stored with the variant name as the single key:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/events.rs:stored_payload}}
```

The variant name appears only there, inside the payload. No backend stores it
as a field of its own, so you cannot ask a store for "all `CopyLent` events",
and a query against the SQL tables has to look inside the JSON.

Serialization happens once, when the write is built. An event that cannot be
represented as JSON (a map whose keys are structs or tuples, for example)
fails the command with a serialization error before anything is appended.

Beyond those parts the backends differ. The in-memory, SQLite and PostgreSQL
stores give each event a UUIDv7 during the append, which is also its
position. The file store keeps events in transaction files and assigns
positions when a clone reads those files in. SQLite and PostgreSQL have a
metadata column and a created-at column, and the file store records metadata
for each event and a created-at time for each transaction. The in-memory store
keeps neither.

None of that reaches your code. EventCore always writes the metadata as an
empty JSON object and offers no way to set or read it. The created-at time is
passed neither to `apply` nor to a projector. Both receive the event value (a
projector also receives its [position](streams.md#versions-and-positions)) and
nothing else.

So anything your application will ever need to know about a fact must be a
field of the event. Who did it, when it happened in business terms, and which
request caused it are all payload. `LendCopy` works out the due date and
stores it in `CopyLent` for this reason.

## How commands read events

A command names one event type, `CommandLogic::Event`, and EventCore reads
every stream in the command's boundary as that type. It reads the whole
stream: every stored event, whatever type name it was stored under, is decoded
into the command's event type, and if one cannot be, the read fails and so
does the command. The event type name plays no part in a command's read.

Suppose a stock-taking feature is added with its own event type, and it
records a fact in a copy's stream. `ConditionChecked` is not part of the
tutorial's model:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/events.rs:second_event_type}}
```

From then on, no command that reads that copy's stream as `LibraryEvent` can
execute:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/events.rs:mixed_stream}}
```

The failure is `CommandError::EventStoreError`, it is not retried, and it
persists until the code can read the stream, because the offending event is
permanent.

The backends disagree about which events can be read this way, a known defect
([#62], [#101]). The SQLite, PostgreSQL and file stores deserialize the stored
JSON into the command's type. They do not check which type wrote it, so an
event of another type whose JSON happens to fit is read as the command's type
with no error. The in-memory store never deserializes on a command's read. It
keeps the original Rust value and fails the read if that value is of any
other type, even one whose JSON would have fitted.

A command test against the in-memory store cannot tell you whether a changed
event type still reads old data, because no JSON is decoded. It also fails
on a mixed stream that a durable store might accept. Keep to one
event type per stream, which behaves the same everywhere, and run any test
that is about reading stored events against `SqliteEventStore::in_memory()`
or the backend you deploy.

## How projections read events

A [projector](projections.md) also names one event type, but the selection
works the other way round. The runner asks the store for events from all
streams whose stored event type equals the projector's `event_type_name()`,
and decodes only those:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/events.rs:projector_selects_by_type}}
```

In `run_projection` this is the only use of the event type name, and it is
why the name must be stable. The name is written with every event at append
time. If you later change what `event_type_name()` returns, commands continue
to work, since they do not consult it, but every projector for that type stops
receiving the events stored under the old name. Nothing reports it: no error,
no log line, a read model that quietly stops at the rename. EventCore has no
alias for an old name and no check that a name is still in use, a known defect
([#73]). Choose a name that does not depend on the module path
or on anything else you might refactor, treat it as part of your storage
format, and if you must rename the Rust type, keep returning the old string.

A matching name with an incompatible payload is different: the row is
selected, but decoding fails. All four shipped stores deserialize JSON for
projection reads, including the in-memory store. If you use `EventReader`
directly, choose how you want that failure reported:

- `read_events` fails the whole page with
  `EventStoreError::DeserializationFailed` if a selected payload cannot be
  decoded.
- `read_event_results` returns one `EventRead<E>` per selected row, in order:
  either `Ok((event, position))` or `Err(EventDecodeError)` carrying the
  position, stream ID, stored type name and decoder diagnostic. Failure to
  read the page itself is still an outer error.

`run_projection` uses the second method so the projector can
[stop or skip](projections.md#when-an-event-cannot-be-decoded) at that row.
If you wrap a reader, forward `read_event_results` too. Its default
implementation calls `read_events`, so a decode failure would reach the
runner as a failed poll rather than a decision about one row.

## Designing event types

`LendCopy` reads a copy stream and a member stream in one execution, and a
command has one event type, so member facts and copy facts must be variants of
the same type. Following that relation outward, any two streams that some
command reads together must share a type, which usually yields one enum for
an application or for each independent subsystem. A projector that builds a
read model from several kinds of fact needs them in one type for the same
reason.

One enum has costs. Every projector for the type receives every event of the
type, and the store deserializes each one before the projector discards the
variants it does not want, so a projector interested in `CopyLent` still pays
for every `MemberJoined`. Every exhaustive match over the enum must be edited
when a variant is added. Split the enum only along a line that no command and
no projector will ever need to cross, because a stream holding two types
cannot be read by a command at all.

The enum grows by adding variants. Each command matches the variants it cares
about in `apply` and ignores the rest with a wildcard arm. The arm means a new
variant costs existing commands nothing to compile, and it also means every
one of them silently ignores the new variant, so adding one calls for a review
of each `apply` to decide whether its decision should see the new fact. A fold
that lists every variant, as `CopyStatus::apply` does, turns that review into
a compile error at the price of an edit for every new variant, a price that is
lowest for a fold many commands share.

Record what happened and leave what to do about it to the reader. An event is
read by commands and projections that do not exist yet. `CopyLent { copy,
member, due }` can feed a catalog, an overdue report and a statistics job.
`CatalogRowUpdated` could feed only the catalog.
[Design guidelines](design-guidelines.md#design-events-for-readers-that-do-not-exist-yet)
and [Event modeling](../foundations/event-modeling.md) develop the point.

## Changing event types over time

Events are never rewritten, and reading is plain serde deserialization into
the current Rust type, so a change is compatible exactly when every stored
payload still deserializes. EventCore has no upcasting hook and no event
version number of its own.

A command fails if it cannot read its stream. By default a projection stops
at the first selected event it cannot decode, even if `apply` would have
ignored that variant. Test old payloads against new code before you ship it.
[Evolve event schemas](../how-to/schema-evolution.md)
lists which changes are compatible and gives the procedure for the ones that
are not.

[#62]: https://github.com/jwilger/eventcore/issues/62
[#73]: https://github.com/jwilger/eventcore/issues/73
[#101]: https://github.com/jwilger/eventcore/issues/101
