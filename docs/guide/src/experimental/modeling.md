# The modeling layer and model check

The modeling layer lets you write a command, an event and a projection whose
every field has a declared source, and the model check is a test that reports
any field without one. This chapter shows how to use both and states what a
passing check tells you. You need the stable API
([commands](../concepts/command-execution.md) and
[projections](../concepts/projections.md)) and the vocabulary of
[Event Modeling](../foundations/event-modeling.md). Both features are
[experimental](overview.md).

## The problem: information completeness

An event model is information complete when every piece of data in it can be
traced to where it came from. The title in the library's catalog comes from a
`CopyAcquired` event, which got it from an `AcquireCopy` command, which got it
from a form filled in at the desk. A value that nothing supplies is a hole, and
it becomes a bug when somebody fills it with a guess.

Rust follows none of those arrows: a struct literal accepts any value of the
right type. The modeling layer makes each arrow a named *mapping* from one or
more source fields to one target field, which is also the function that
computes the value at run time. The *model check* reads the mappings and
reports every field that no arrow reaches.

> **What a passing check establishes.** `Verified` and `Assumed` say that the
> declared fields and mappings form a complete graph: structural provenance and
> nothing more. They do **not** say that a mapping computes the right value,
> that a business rule is correct, that the application built its values
> through the mappings, or that the declarations cover your whole application.
> [What the result establishes](#what-the-result-establishes) has the exact
> statement and a test that invents a value while the check reports `Verified`.

## Enable the features

The modeling layer is the `experimental-modeling` feature of `eventcore`, and
the model check is `experimental-model-check`. [Pin the same revision](overview.md#the-rule)
for both entries and enable the check only for tests:

```toml
[dependencies]
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["experimental-modeling"] }

[dev-dependencies]
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["experimental-model-check"] }
```

Cargo's version 2 feature resolver keeps dev-dependency features, and so the
check code and its `inventory` dependency, out of a release build. In a virtual workspace, set
`resolver = "2"` (or later) in the root `[workspace]` table; the edition
default does not apply there.

The docs.rs build enables `experimental-model-check` for this revision.
The published 3.1.0 pages omit `eventcore::model`. To see the API for the
revision you use, build the pages in your own project:

```sh
cargo doc -p eventcore --open
```

Cargo documents `eventcore` with the features your `[dependencies]` entry
enables, so the check types appear only while `experimental-model-check` is
listed there and not only under `[dev-dependencies]`.

The examples use these imports:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:imports}}
```

## Model a command

The example is the library's acquisition slice: the desk enters a barcode and a
title, and the library records that it owns the copy.

A modeled command's `#[stream]` fields may be any type that implements
`eventcore::StreamIdentity`, the same trait as for `#[derive(Command)]`.
The earlier `eventcore::model::StreamIdentity` path still works.
`StreamId` implements it; a newtype per
kind of stream makes a copy's stream and a member's stream different Rust
types. Derive the trait on a single-field struct that wraps a `StreamId` or
another `StreamIdentity`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:stream_identity}}
```

A *root* is a field the check accepts without a mapping, because its value
comes from outside the model. Declare such values on a struct that derives
`ModelInput`, with `#[model(origin)]` on each field:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:input}}
```

`#[model(origin)]` is written bare or with one of four labels: `external`,
`actor`, `session` or `generated`. The label is for the reader: the macro
checks its spelling and discards it.

You can declare modeled types inside a function, including in a test.
Struct fields and enum payloads can use types local to that function.

Every `Model*` derive on a struct generates a builder, `Type::model_builder()`,
with one setter per field. `build()` exists only when every field is set, so a
forgotten field is a compile error. Setters for origins and
[assumed fields](#assumptions) take plain values. Every other setter takes
only a value produced for that exact field, usually by a mapping.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:command}}
```

`#[derive(ModelCommand)]` requires at least one `#[stream]` field and
implements `CommandStreams` from them; two fields that hold the same stream at
run time declare it once. `mapping!` declares one arrow:

```text
mapping! { Name: SOURCES => Owner.field using TRANSFORM; }
```

`Name` becomes a unit struct with one function, `Name::apply`. Both are
`pub(crate)` by default. To export a mapping, write `mapping! { pub Name: … }`
and expose its owners and any error type. To narrow visibility, put a
restriction such as `pub(super)` before `Name`. Source and target owners can
be imported, renamed or qualified: the checker uses the original type's name
regardless of the alias.

`SOURCES` is one
`Owner.field` or a parenthesised, comma-separated list of them. `TRANSFORM` is
one of:

| Transform | Meaning | `apply` returns |
| --- | --- | --- |
| `clone` | Clone the single source field | `FieldValue<Target>` |
| `copy` | Copy the single source field (dereference) | `FieldValue<Target>` |
| a function path | Call the function with a reference to each source field, in order | `FieldValue<Target>` |
| `try path, error = E` | Call a function that returns `Result<T, E>` | `Result<FieldValue<Target>, E>` |

A bare `clone` or `copy` always means the built-in transform and is a compile
error with more than one source. To call your own function of that name, write
a qualified path such as `domain::clone`.

`apply` takes a reference to the source's owner (`&AcquisitionForm` here), or a
tuple of references for several sources. The `FieldValue` it returns is tagged
with the target field, so passing it to any other setter is a type error:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:build_command}}
```

The command builder's `build()` returns `ModeledCommand<AcquireCopy>`, the type
you pass to `execute`. `FormTitle` is a fallible mapping, so a blank title
fails with the mapping's own error type before a command exists.

## Model an event and the decision

An event derives `ModelEvent` in addition to implementing `Event`. Neither
field here is a root or an assumption, so each needs a mapping:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:event}}
```

`CopyAcquired` is a struct here, where the tutorial's `LibraryEvent` is an
enum, because `ModelEvent` and `ModelEffect` accept an enum only if each
variant is a unit variant or carries exactly one unnamed payload. A payload
variant counts as one field named after the variant, built with
`Event::model_variant_<lowercased variant name>`, and can be the target of a
mapping but not a source.

The command state derives `ModelState`, and every field must say how it starts:
`#[model(absence)]` starts an `Option` at `None`, and `#[model(default)]`
starts a field at `Default::default()`. (`#[model(constant)]` behaves exactly
like `default` and takes no value.) State fields are roots. A mapping into one declares how an event changes it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:state}}
```

The business logic implements `ModelCommandLogic` where a stable command
implements `CommandLogic`: `evolve` replaces `apply`, `decide` replaces
`handle`, state is wrapped in `Modeled`, and new events are returned as
`ModeledEvents`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:command_logic}}
```

`ModeledEvents::one(event)` returns a single event, `push` appends more, and
`ModeledEvents::none("reason")` returns none. If the list stays empty, the
adapter emits the static reason at DEBUG for each attempt, before the store
validates versions. Use a non-sensitive label. This is a decision trace, not
a committed event or a model-check result. To
[discover streams at run time](../tutorial/04-dynamic-streams.md), override
`ModelCommandLogic::discover_related_streams`, which replaces `StreamResolver`.

### Reuse a command-state snapshot

The default is full replay. To opt into [command-state snapshots](../concepts/snapshots.md),
implement `command_state_snapshot_id`, `serialize_command_state_snapshot`
and `deserialize_command_state_snapshot` on `ModelCommandLogic`. The codecs
receive `&Self::State` and return `Self::State`, respectively. The adapter
unwraps and rewraps `Modeled` for you. Use an ID that covers the streams,
fold inputs and schema version. Reject incompatible JSON to trigger full
replay; the model check cannot verify that the codec preserved the state.

## Model a projection

A modeled projection separates three steps: deciding what an event means for
the read model (an *effect*), applying the effect to the previous read model,
and storing the result.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:read_model}}
```

`Catalog.titles` is not a root, so the empty catalog needs a source too, which
the `EmptyCatalog` input provides. The new list of titles depends on the old
one, and `Catalog.titles => Catalog.titles` would be a cycle.
`previous(Owner.field)` marks a source as the value from before this step,
which breaks the cycle. The check then requires that the field can also be
produced without any `previous` source (here, by `StartEmpty`). `previous` is
allowed only on sources and cannot be nested.

The projection turns an event into an effect, or ignores it with
`ProjectionAction::Ignore(ModeledIgnore::new("reason"))`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:projection}}
```

`checked_projection(projection, sink)` adapts a `ModelProjection` and a
`ProjectionSink` into an ordinary `Projector` for `run_projection`. A
`ProjectionSink<E>` has one method, `apply(effect, position)`, where your
database write goes. `InMemoryProjectionSink<R>` is a sink for tests that holds
one read model value and applies effects through
`ModelEffectApplication::apply_to`.

By default a projection or sink error stops the run. Override
`ModelProjection::on_error<S>` to [choose a strategy](../concepts/projections.md#when-apply-fails).
Its `FailureContext<'_, CheckedProjectionError<Self::Error, S>>` contains the
position, retry count and either `Projection` with your error or `Sink` with
the paired sink's error. The hook must accept any `S`, so it cannot match
specific sink error variants. `Retry` runs the projection again, so make sink
writes idempotent. `Skip` advances the checkpoint without retrying or undoing
any partial write. Decode failures occur before `project` and remain fatal.
The adapter's context is `()`.

What a screen or API response shows is a `ModelOutput`, rendered from a read
model by a `ModelView`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:output}}
```

The pieces run through the stable entry points:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:run}}
```

## Run the model check

Each derive and each `mapping!` registers a *descriptor*: a static record of
one field, one mapping or one assumption. `eventcore::model::check()` collects
every descriptor linked into the running binary and validates the graph they
form. Call it from a test:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:check}}
```

One call covers every modeled type in that test target. Integration tests in
separate files are separate binaries, each with its own descriptors.

To check a graph in isolation, pass a slice of `eventcore::model::Descriptor`
values and `CheckOptions` to `eventcore::model::check_descriptors`. It applies
the same checks as `check_with` but ignores the linked descriptors. Build the
slice with these constructors:

- `Descriptor::field(role, field, root)` declares a field such as
  `"AcquisitionForm.title"`. The roles are `"input"`, `"command"`, `"state"`,
  `"event"`, `"effect"`, `"read_model"` and `"output"`. Only inputs and state
  can be roots.
- `Descriptor::mapping(name, sources, target, temporal_sources)` declares a
  mapping. Supply at least one source field and one flag per source, in the
  same order: `true` means `previous(...)`, `false` means the current step.
- `Descriptor::assumption(name, target)` declares an assumption for one field.
  As with a mapping, declare the target field separately.

### Reading the report

`check()` returns `Result<CheckReport, CheckError>`. On success,
`CheckReport::status` is `CheckStatus::Verified` or `CheckStatus::Assumed`, and
`CheckReport::warnings` lists non-fatal diagnostics.

To see which fields rely on trust, look up `Type.field` in
`CheckReport::field_status`, a `BTreeMap<&'static str, CheckStatus>`. A field
is `Assumed` if it has an approved assumption or depends on one through any
chain of mappings. This includes `previous(...)` sources and applies even if
another mapping can produce the same field without the assumption. Every
other field is `Verified`, even when the report as a whole is `Assumed`.

On failure, `CheckError::diagnostics` lists the errors. `CheckError` displays
only as "event model is incomplete", so print the diagnostics. Both lists are
sorted by code, then subject.

A `CheckDiagnostic` has a `code`, a `subject` (for example a field, mapping or assumption name), a
`message`, a `help` line, a `trace` (up to eight fields showing where the
subject is consumed) and, for every error except `ECM001`, the `location` of
the derive or `mapping!` that registered the subject, or `<explicit descriptor>`
for the constructors above. Warnings carry no location. The library example
passes with two warnings, which display as:

```text
ECM102: ShelfState.title
  modeled origin is not consumed by any mapping
help: remove the unused field or add an executable mapping that consumes it

ECM103: CopyAcquired.copy
  modeled event field is not consumed downstream
help: consume a struct field in a downstream mapping; enum payloads are targets only
```

Both show the limits of the graph: `ShelfState.title` is read by `decide` to
enforce a rule, `CopyAcquired.copy` identifies the stream, and neither use is a
mapping. A warning cannot be acknowledged, so assert the exact list you have
reviewed, as the test does, and a new one fails it.

### Diagnostic codes

The check stops after the first stage that finds errors, so fixing one group
can reveal the next.

| Code | Stage | Meaning |
| --- | --- | --- |
| `ECM001` | 1 | No descriptors were found: the binary links no modeled types or the explicit slice is empty |
| `ECM002` | 2 | A field identifier, mapping name or assumption `(name, target)` pair is repeated. Field identifiers use the type's bare name (`Type.field`), so fields can collide across modules or crates. Assumptions have their own namespace |
| `ECM009` | 2 | A descriptor is malformed. Only hand-built descriptors produce it; the derives and `mapping!` do not |
| `ECM003` | 3 | A non-root field has no mapping and no assumption |
| `ECM004` | 3 | A mapping names a source that is not a modeled field |
| `ECM005` | 3 | A mapping or assumption names a target that is not a modeled field |
| `ECM006` | 3 | Mappings form a cycle without `previous`. The trace lists the fields on the cycle |
| `ECM007` | 3 | A `previous(...)` source has no seed: the field cannot be produced from roots or permitted assumptions without using `previous` |
| `ECM008` | 3 | A field is marked as an assumption and the check was not told to allow it |

For `ECM003`, the suggested fix depends on the field's role. Only a
`ModelInput` field can declare `#[model(origin)]`. Only a `ModelState` field
can declare an initial value with `default`, `absence` or `constant` (the
state derive already requires one). For other roles, supply a mapping.
A named struct field can instead declare an [assumption](#assumptions);
an enum payload cannot.

Warnings do not change the status.

| Code | Meaning | How to resolve it |
| --- | --- | --- |
| `ECM101` | No modeled field has the output role | If the model renders a view, declare a `ModelOutput` with at least one field and map the data it displays |
| `ECM102` | A root field is not the source of any mapping | Remove the unused field or add a mapping that consumes it |
| `ECM103` | An event field is not the source of any mapping | Consume the struct field in a downstream mapping. For an enum payload, review the warning or use a modeled struct instead if the data must be a source |

### Assumptions

Some values are produced where the modeling layer cannot follow: a SQL view, a
third-party service, a hand-written sink. Mark such a field with
`#[model(assumption = "name")]` on any modeled struct except a `ModelState`.
Pass the value directly to the builder, just as you would for an origin. If
upgrading from 3.1.0, remove the `FieldValue::from_value` wrapper from calls
to assumed fields' setters. If you were supplying a mapping result, pass
`Name::apply(source).into_inner()` to extract the plain value instead.

```rust,ignore
{{#include ../../../../eventcore/tests/model_checker_assumption_test.rs:assumption_field}}

{{#include ../../../../eventcore/tests/model_checker_assumption_test.rs:build_assumed}}
```

The plain `check()` rejects every assumption with `ECM008`. To accept a
trusted source, call `check_with`:

```rust,ignore
{{#include ../../../../eventcore/tests/model_checker_assumption_test.rs:allow_assumption}}
```

One call to `allow_assumption(name)` approves every field marked with that
name, here both `balance` and `updated_at`. A mapping can use the same name
without a collision. For assumptions, only a repeated `(name, target)` pair
is a duplicate (`ECM002`).
`allow_assumptions()` permits all names. A successful check reports `Assumed`
whenever the graph contains an assumption, not merely because the options
allow one.

## What the result establishes

The check is a graph analysis over declarations. It never runs a mapping and
never observes your application.

An overall `Verified` means that among the descriptors checked, every non-root
field is the target of at least one mapping, every mapping's sources
and target are declared fields, mappings without `previous` form no cycle,
every `previous` source has a seed, and no assumption is registered. `Assumed`
means at least one assumption was permitted and can stand in for a mapping
on its target field. The other checks still apply.

Neither status means any of the following.

**The values are right.** If `ShelvedTitle` called a function that returned
some other title, the graph would be identical and the check would pass.

**The application used the mappings.** The generated code calls public
constructors that your code can call too (`Modeled::from_built`,
`FieldValue::from_value`, `ModeledCommand::from_built`; hidden from the
documentation, not from the compiler), code in the same module can write a
struct literal, and `Name::apply` does not require its source to have come from
a builder. This test passes:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/modeling.rs:bypass}}
```

**One field has one source.** A field may be the target of several mappings.
The check is satisfied if any exists and does not know which one a construction
site used.

**Rules and identities are accounted for.** Reading state in `decide`, choosing
which stream to write, and deciding whether to emit an event are not mappings
and do not appear in the graph.

**The graph is your application.** Code that uses the stable API directly, or
modeled types in a crate the test binary does not link, is not checked.

Use the check as a cheap, deterministic test that no declared field lost its
source when the model changed. To test what a decision does, write examples
(see [Testing](../tutorial/07-testing.md) and
[eventcore-check](eventcore-check.md)).

## Known limitations

- **No generics.** `Model*` and `StreamIdentity` derives reject generic types.
- **Structs with named fields only**, apart from the enum form described
  above. `#[model(...)]` and `#[stream]` are rejected on enum variants.
- **A real sink is outside the graph.** Writes made by your own
  `ProjectionSink` are not checked unless you declare an assumption.
- **`ModelView` is a convention.** Nothing in EventCore calls `render`.

The design is recorded in
[ADR-033](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-033-experimental-runtime-coupled-model-checking.md)
and narrowed by
[ADR-0052](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0052-scenario-model-checking.md).
