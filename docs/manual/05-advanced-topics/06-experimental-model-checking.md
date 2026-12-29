# Chapter 5.6: Experimental Model Checking

The legacy checker asks a narrow question: **do the registered field recipes
satisfy the graph rules?** It does not run those recipes or inspect how the
application builds values. For checks based on scenarios, see
[Scenario Model Checking](07-scenario-model-checking.md).

Both features are opt-in and experimental. Enable `experimental-modeling` on
`eventcore` for the derives, builders, mappings and runtime adapters. Enable
`experimental-model-check` on the test dependency to include modeling plus
registration and checking. The feature is not restricted to test builds.

`eventcore::model::check()` reads the descriptors linked into the current
binary. Different integration tests can see different graphs. `check_with()`
uses the same registry with explicit options. `check_descriptors()` checks
only the descriptors you supply, which need not correspond to Rust code.
None of these calls knows which application components should be present.

## Declaring fields and recipes

The derives support non-generic named-field structs. `ModelEvent` and
`ModelEffect` also support enums with unit or single-payload tuple variants.
A unit variant contributes no field. Nested values, including options and
collections, count as single fields, not separate recipes for their contents.

- On `ModelInput`, `#[model(origin)]` marks a root and allows a raw builder
  value. The optional role in `#[model(origin = actor)]` must be `external`,
  `actor`, `session` or `generated`. The role does not authenticate the source.
- On `ModelState`, every field needs an initialization recipe. `#[model(absence)]`
  initializes with `Option::None`. Both `#[model(default)]` and
  `#[model(constant)]` call `Default::default()`; the latter does not enforce
  a constant result. These fields are roots even when they also have updates.
- A field can have at most one model marker. For an opaque source, a field
  such as a `ModelReadModel` balance can declare
  `#[model(assumption = "native-sql-account-history")]`. This is an explicit
  premise, not something the checker infers from a sink.
- `ModelCommand` requires at least one `#[stream]` field. Use the bare marker
  once per participating field. The graph does not check whether the command
  chose the right streams.

For non-origin fields, generated struct builders take a `FieldValue` typed
for the target field. `mapping!` generates a callable transformation and,
with checking enabled, registers its sources and target. Rust type-checks
that code. Registration does not require anyone to call it.

## Upgrading existing experimental models

Older experimental derives accepted some markers they didn't enforce. Remove
custom origin roles or choose a supported one. Use an `Option` for absence,
not a sentinel value. Give each state field one initialization recipe; don't
combine a default with an opaque assumption. Use `#[stream]` with a command
derive, not `ModelInput` alone. A standalone input can still carry a stream
ID as an ordinary field.

Use `previous(...)` only once on a source, never on a target. Only bare
`copy` and `clone` select the built-ins. A qualified path such as
`domain::copy` calls the named function; check existing code for unintended
behavior changes.

The linked registry has one identifier namespace. Field labels use
`Owner.field`, not the full Rust path. Two modules defining `Request.amount`
collide, as do repeated mapping or assumption names. Use distinct labels or
check separate registries. Multi-crate applications can instead compose the
[scenario checker](07-scenario-model-checking.md) by slice name.

## Reading a check result

The checker rejects an empty registry (`ECM001`), duplicate identifiers
(`ECM002`) and malformed descriptors (`ECM009`), such as a mapping without
one temporal flag per source. It then checks the graph, including fields
that no output uses:

1. Each non-root needs a mapping or assumption (`ECM003`). Mapping sources
   and registration targets must exist (`ECM004`, `ECM005`). A root or
   accepted assumption does not exempt other recipes for that field.
2. Same-step dependencies across all mappings must be acyclic (`ECM006`),
   even if another recipe could initialize a field in the cycle.
3. Each `previous(...)` source needs an independent initial value (`ECM007`).
   Start with roots and accepted assumptions. Repeatedly add a target when
   **one** mapping uses no previous values and **all** its sources are already
   available. A delayed dependency cannot seed itself through an intermediate
   field. This rule checks declarations, not the existence of stored history.
4. Strict `check()` rejects every assumption (`ECM008`). To accept the balance
   premise above, pass `CheckOptions::default().allow_assumption("native-sql-account-history")`
   to `check_with()`. Other assumptions still need approval.

A successful report is `Verified` if no assumptions were registered and
`Assumed` if any were registered and accepted. Failure returns a `CheckError`
with status `Incomplete`. Read the warnings even on success: no output field
(`ECM101`), an unused root (`ECM102`) or an unconsumed event field (`ECM103`)
does not fail the check.

## What the tests demonstrate

In `eventcore/tests/modeled_graph_soundness_test.rs`, a registered recipe
copies a request amount to a receipt. The test supplies **25** as input but
builds the receipt with `FieldValue::from_value(999)`. The graph still reports
`Verified`. Even an acyclic field graph need not give a construction order:
a recipe for one receipt field could require a reference to the whole receipt
before the first receipt exists.

`eventcore/tests/model_checker_assumption_test.rs` exercises both strict
rejection and explicit acceptance of the named balance assumption. Run these
integration tests from the workspace root:

```sh
cargo test -p eventcore --features experimental-model-check --test modeled_graph_soundness_test --test model_checker_assumption_test
```

Test behavior separately. `ModeledCommand` works with `execute`, and
`checked_projection` adapts a `ModelProjection` and `ProjectionSink` to
`Projector`. Neither the adapters nor the graph establish purity, correct
branch decisions, use of declared inputs, or persistence by a sink.

`eventcore-examples/tests/experimental_modeling_test.rs` checks the graph,
executes a transfer against the in-memory store and observes a projected
balance of 25. It tests rendering with a separately constructed balance, not
with the sink's state. Run it with:

```sh
cargo test -p eventcore-examples --test experimental_modeling_test
```
