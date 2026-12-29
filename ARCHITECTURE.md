# EventCore Architecture

EventCore keeps its stable runtime intentionally small: commands implement
`CommandLogic`, `execute` coordinates stream reads and atomic appends, and
projectors implement `Projector`. Store adapters live behind that boundary.

The optional experimental modeling lane is additive. With
`experimental-modeling`, derives create typed field occurrences, semantic
stream identities, builders, and runtime wrappers. A modeled command still
enters the unchanged `execute` function through `ModeledCommand`; a modeled
projection still enters the unchanged `Projector` contract through
`checked_projection`.

`experimental-model-check` adds an in-process check of the linked field
recipes. Use it on test dependencies. It checks registration, grounding and
cycles, not whole-object construction or whether a command calls a recipe.
See [ADR-033](docs/adr/ADR-033-experimental-runtime-coupled-model-checking.md).

The experimental `eventcore-check` workspace tool depends on the runtime,
never the reverse. Its application bindings exercise real decisions and
projectors against fresh in-memory histories. The optional `teml` feature
checks design examples without application code, compares the selected
bindings with the workflow and runs its scenarios against an independently
pinned revision. These are separate results: there is no whole-program
verification flag. See [ADR-052](docs/adr/ADR-0052-scenario-model-checking.md).
