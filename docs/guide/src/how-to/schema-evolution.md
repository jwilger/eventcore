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

Commands and projections fail differently when that JSON no longer fits the
Rust type. A command deserializes every event in the streams it reads, whatever
type name they were stored under; one that fails ends the command with
`EventStoreError::DeserializationFailed`, and every later command on that
stream fails the same way until the code is fixed.

`run_projection` selects events stored under the current or declared previous
names of the projector's event type.
If one fails to decode, the default `Projector::on_decode_error` stops the
run with `ProjectionError::Failed` before saving that position. A projector
can [skip the event](projections-in-production.md#when-the-event-cannot-be-decoded),
but once that position is saved, fixing the decoder will not bring it back.

For the file store, also check the [fork resolver](file-store.md#settle-forks-with-a-resolver).
`reconcile::<E, _>` needs one `E` that can decode every open fork's branch
events. One incompatible payload returns `FsEventStoreError::BranchDecode`
before any callback or write. A change that preserves readability but
changes serialized key order can still cause two versions of a resolver to
[write different decisions](file-store.md#when-two-clones-resolve-the-same-fork).

A safe change preserves the stored type name, keeps every old document
readable and preserves its meaning. The table assumes the default decode
policy.

| Change | Commands | Projections |
| --- | --- | --- |
| Add a variant | Read old events as before | Read old events as before |
| Add a field with `#[serde(default)]` | Old events get the default | Old events get the default |
| Add a required field (no default, and not an `Option`) | Fail on old events | Stop at the first incompatible event |
| Rename or remove a variant, or rename a required field without an alias | Fail on affected events | Stop at the first affected event |
| Remove a field | Ignore the old key unless unknown fields are denied | Same as commands |
| Change a field's type | Fail unless the old JSON still fits | Stop unless the old JSON still fits |
| Change what a field means | Read old events with the new meaning | Read old events with the new meaning |
| Change `event_type_name` without declaring previous names | Read old events as before | Silently miss events under the previous names |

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

This works on `InMemoryEventStore` too. The two releases use different Rust
types, but the second can read the first's JSON: `shelf_mark` comes back as
`None`, and `WithdrawCopy` sees that the library owns the copy.

An additive change is safe for old data and not necessarily for old code.
While two releases run side by side, in a rolling deployment or after a
rollback, the older one meets JSON it has never seen. An unknown field is
harmless, because serde ignores unknown keys unless the type says
`#[serde(deny_unknown_fields)]`. An unknown variant fails the command:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:unknown_variant_command}}
```

A projector built against the first release stops at `CopyWithdrawn` by
default, even if the next event is a `CopyAcquired` it could read. Deploy a
decoder that understands both variants and restart under the same name. The
checkpoint still precedes `CopyWithdrawn`, so the projector resumes there.

> **Upgrading EventCore:** Earlier readers could silently drop incompatible
> events. If a checkpoint may already have passed one, upgrading alone will
> not repair the gap.
> [Rebuild the read model](projections-in-production.md#rebuild-a-read-model)
> with a decoder that understands the full history.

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

`event_type_name` is a routing key, separate from the JSON. Choose it once,
never change it after writing events, and never reuse it for another type.
Renaming the Rust type or moving it to another module is safe if you keep
returning the same string.

## Recover history written under an earlier name

Suppose a release already changed `LibraryEvent` to `CatalogEvent`. Commands
still read the old events, but a rebuilt projector misses them without an
error. Declare the old name in the current `impl Event`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:previous_names}}
```

New events use only `CatalogEvent`. `run_projection` reads both names in
one ordered history. Keep the old name and a decoder for its JSON as long as
those events exist. A direct read with `with_event_type` selects exactly the
specified name instead, which is useful for checking the old records.

[Rebuild the read model](projections-in-production.md#rebuild-a-read-model)
if a checkpoint could have passed a missed event. Adding a name does not
rewind it. For [transactional PostgreSQL projections](postgres-transactional-projections.md),
list both names explicitly in the selection and use a new selection identity
when rebuilding. Custom backends must [match all the names](custom-backend.md)
before limiting a page.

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
contains it fail, and projections stop when they reach it by default. You
can drop it only if no stored event uses it. EventCore has no tool that
rewrites or deletes stored events. The [PostgreSQL](postgres.md#what-the-migrations-create)
and [SQLite](sqlite.md#protect-stored-events) migrations after 3.1.0 install
triggers to prevent direct SQL edits. Keep the old variant readable rather
than disabling those protections.

## What EventCore does not provide

EventCore has no schema version on stored events, no upcasting hook that
transforms old JSON before deserialization, no registry from type names to
Rust types, and no migration tool for stored events. For a transformation
that serde attributes and new variants cannot express, write a custom
`Deserialize` implementation for the field or variant; it runs on both read
paths, because both go through serde.

Unlike an event, a [command-state snapshot](../concepts/snapshots.md) can
be rebuilt if it fails to decode. Still bump the shape version in the
[snapshot ID](../concepts/snapshots.md#choosing-the-snapshot-id) when old
state could decode successfully but mean something different.

## Test a schema change before you ship it

Test that JSON written by released code still reads. Capture that JSON as a
literal string in a test when you release, and assert that the current type
deserializes it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/schema_evolution.rs:fixture_test}}
```

A test that builds the event from today's Rust type and round-trips it says
nothing about yesterday's events, so the fixture must be text.

Also test the command end to end: write an event with the old type, then
run the new command against the same `InMemoryEventStore`, as in the
[additive change](#make-an-additive-change). Check the decision, not just
that decoding succeeded.

## Upgrading in-memory tests from 3.1.0

`InMemoryEventStore` used to return the original Rust values on command
reads. Rerun tests that append events and then read them back. Two results
may change:

- A read of the **same type** may now fail with `DeserializationFailed` or
  return a different value. Check that `Serialize` writes everything
  `Deserialize` needs. For example, if `#[serde(skip_serializing)]` omits a
  required field, store the field or supply a default that preserves the
  meaning of the event.
- A read of a **different type** may now succeed. Neither the writer's Rust
  type nor `event_type_name` protects against a mix-up. If a test needs to
  distinguish two facts, give them distinct tags in the JSON, for example
  by making them variants of one enum. To test a decode failure, use a
  payload the reader actually rejects.
