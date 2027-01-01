# Evolve event schemas

Events are stored for good, and the code that reads them keeps changing. This
guide sorts changes to an event type into those that are safe once events of
that type are in a production store and those that break reads, and shows how
to make a breaking change without breaking a read. It builds on
[Events](../concepts/events.md), which specifies what is stored and how each
read path behaves, and on [Projections](../concepts/projections.md).

## What a change has to preserve

An event is stored as its `serde_json` form beside the string returned by
[`Event::event_type_name`](https://docs.rs/eventcore/latest/eventcore/trait.Event.html#tymethod.event_type_name).
The examples use the library's event enum cut down to one variant, so that
successive releases of it fit on a page:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:v1_event}}
```

A `CopyAcquired` event for `copy-7` is stored as this JSON, with
`LibraryEvent` as its type name:

```json
{"CopyAcquired":{"copy":"copy-7","title":"Dune"}}
```

The variant name is the outer key and the fields are its object. The
document carries no version number, and the type name belongs to the enum,
not the variant.

The two read paths fail differently when that JSON no longer fits the Rust
type. A command deserializes every event in the streams it reads, whatever
type name they were stored under; one that fails ends the command with
`EventStoreError::DeserializationFailed`, and every later command on that
stream fails the same way until the code is fixed. A projection receives
only events stored under its type name and never sees the ones that fail to
deserialize: the reader drops them without an error or a log line, a known
defect ([#66](https://github.com/jwilger/eventcore/issues/66)), and once the
checkpoint has passed a dropped event it is not delivered again
([Which events a projector receives](../concepts/projections.md#which-events-a-projector-receives)).

A change is therefore safe when every JSON document already in the store
still deserializes into the new type and still means what it meant.

| Change | Commands | Projections |
| --- | --- | --- |
| Add a variant | Read old events as before | Read old events as before |
| Add a field with `#[serde(default)]` | Old events get the default | Old events get the default |
| Add a required field (no default, and not an `Option`) | Fail on old events | Never receive old events |
| Rename or remove a variant or field | Fail on old events | Never receive old events |
| Change a field's type | Fail on old events, unless the old JSON happens to fit | Never receive them, with the same exception |
| Change what a field means | Read old events with the new meaning | Read old events with the new meaning |
| Change `event_type_name` | Read old events as before | Receive none of the old events |

## Make an additive change

Adding a variant, or a field that has a default, leaves every stored document
readable. The second release records where a copy is shelved and lets a copy
be withdrawn (`CopyWithdrawn` is an addition to the tutorial's model):

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:v2_event}}
```

`#[serde(default)]` makes the new field safe: the key is absent from older
events, and serde fills in `Default::default()`. Use
`#[serde(default = "path")]` when the right value for old events is something
else. Serde already reads a missing `Option` as `None`, so here the attribute
only states the intent; for any other type it is required. A command from
the second release then folds a stream written by the first:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:additive_read}}
```

An additive change is safe for old data and not necessarily for old code.
While two releases run side by side, in a rolling deployment or after a
rollback, the older one meets JSON it has never seen. An unknown field is
harmless, because serde ignores unknown keys unless the type says
`#[serde(deny_unknown_fields)]`. An unknown variant fails the command:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:unknown_variant_command}}
```

> **Warning:** A projection running old code never receives the new variant.
> Upgrading it later does not bring those events back; its read model stays
> wrong until you
> [rebuild it](projections-in-production.md#rebuild-a-read-model). If a whole
> page of 1,000 consecutive events is dropped, the projection stalls behind
> it without reporting an error
> ([#57](https://github.com/jwilger/eventcore/issues/57)).

To introduce a variant without either problem, ship it in two steps. First
release code that knows the variant, in every `apply` that needs it and in
every projector, but never emits it. Once no older release is running,
release the code whose `handle` emits it.

## Rename in Rust without renaming in storage

The names in the JSON are the stored schema. Renaming a variant or field in
Rust changes what serde looks for, so old events stop matching. Keep the
stored name and change only the Rust name:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:v3_event}}
```

`#[serde(rename = "...")]` on a variant fixes its stored name for reading and
writing. `#[serde(alias = "...")]` on a field accepts the old key when reading
while new events are written under the new one. After an alias the store
holds both keys, so the alias stays for as long as the old events do.

`event_type_name` needs the same care. Projections select events by it, so
changing the string cuts every projection over that type off from the events
stored before the change, with no error, a known defect
([#73](https://github.com/jwilger/eventcore/issues/73)). Choose the name
once, keep it when the type moves or is renamed, and never give two event
types the same name.

## Make an incompatible change

Some changes cannot be expressed as a default: a field's type changes, a
field is split in two, or the event now records a different fact. Do not edit
the existing variant. Add a new one for the new shape and leave the old one
in place, the approach recorded in
[ADR-0035](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0035-event-schema-evolution-via-enum-variants.md).

1. Add the new variant beside the old one, for example `CopyLentV2` next to
   `CopyLent`. Give it a name you are content to see in storage forever.
2. Handle both variants in every `apply` and projector that reads the old
   one. The compiler finds those places only where a `match` names every
   variant. An `apply` normally ends in `_ => state`, because a command folds
   only the events its decision needs, and such a fold ignores the new
   variant silently: search for the old variant's name and review each use.
3. Deploy that code everywhere, as for
   [any new variant](#make-an-additive-change).
4. Change `handle` to emit only the new variant, and deploy again.

Changing what a field means without changing its shape is the one breaking
change nothing detects. If `title` held the title as printed and now holds a
normalized form for sorting, old events deserialize without complaint and are
misread. Treat a change of meaning as an incompatible change and add a
variant.

## Retire a variant

A variant is retired when no code emits it any more. It is still part of the
schema, because events of that shape are in the store and every replay reads
them. Remove it from every `handle`, keep it in the enum, in `apply` and in
projectors, and mark it in a doc comment as read-only history.

Removing it from the enum has the effect of an
[unknown variant](#make-an-additive-change): commands over any stream that
contains it fail, and projections never receive it. You could drop it only
if no stored event used it, and EventCore has no tool that rewrites or
deletes stored events. The gaps in the backends' protection of stored events
([#79](https://github.com/jwilger/eventcore/issues/79) on PostgreSQL,
[#89](https://github.com/jwilger/eventcore/issues/89) on SQLite) are not a
supported way to remove them.

## What EventCore does not provide

EventCore has no schema version on stored events, no upcasting hook that
transforms old JSON before deserialization, no registry from type names to
Rust types, and no migration tool for stored events. For a transformation
that serde attributes and new variants cannot express, write a custom
`Deserialize` implementation for the field or variant; it runs on both read
paths, because both go through serde.

Command-state snapshots are a second stored schema with their own versioning
rule; see [Command-state snapshots](../concepts/snapshots.md).

## Test a schema change before you ship it

Test that JSON written by released code still reads. Capture that JSON as a
literal string in a test when you release, and assert that the current type
deserializes it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:fixture_test}}
```

A test that builds the event from today's Rust type and round-trips it says
nothing about yesterday's events, so the fixture must be text.

> **Warning:** `InMemoryEventStore` cannot stand in for a real store here.
> Its stream reads return the Rust value they were given and never parse
> JSON ([#101](https://github.com/jwilger/eventcore/issues/101);
> [Events](../concepts/events.md) explains), so a compatible change can fail
> and an incompatible one can pass. For an end-to-end test of a schema change
> use a backend that stores JSON: `SqliteEventStore::in_memory()` needs no
> files and no server ([Run on SQLite](sqlite.md)).
