# What experimental means

Some EventCore APIs are published without a compatibility promise. This chapter
names them, says what the label commits the project to, and helps you decide
whether to adopt one. It assumes you know the stable API: commands,
[`execute`](../concepts/command-execution.md) and
[projections](../concepts/projections.md).

## The rule

An experimental feature is an API reachable only through a Cargo feature flag
whose name starts with `experimental-`.
[ADR-034](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-034-stable-releases-for-experimental-features.md)
fixes what that means:

1. **It is off by default.** No experimental flag is in any crate's default
   features, and a build that does not name one contains none of the
   experimental code.
2. **It is outside the compatibility guarantee.** EventCore follows semantic
   versioning for its stable API. An API behind an `experimental-` flag may
   change or be removed without a major version bump.
3. **It ships in ordinary releases.** Experimental APIs are published in the
   same `X.Y.Z` versions as everything else, with no prerelease channel.

Declaring one of these APIs stable requires a new ADR. Until then, pin an
exact release or Git revision and review changes before upgrading. The
examples use the development branch after 3.1.0. Use the same Git source for
every EventCore dependency and commit `Cargo.lock` to pin the revision.
Mixing Git and crates.io copies can give you two incompatible `CommandLogic`
traits even when the version numbers match.

## The experimental features

| Crate | Flag | Also enables | What it adds |
| --- | --- | --- | --- |
| `eventcore` | `experimental-modeling` | `macros` | The modeling layer: the `eventcore::model` module, the `Model*` and `StreamIdentity` derives, and the `mapping!` macro |
| `eventcore` | `experimental-model-check` | `experimental-modeling` | The model check: `eventcore::model::check` and its report types. Adds the `inventory` dependency |
| `eventcore-check` | `experimental-check` | | The library API: bind real commands and projectors, inspect their contracts, and run Given/When/Then examples against them |
| `eventcore-check` | `experimental-teml` | `experimental-check` | Reading and checking TEML event model documents, comparing them with a bound application, and the `eventcore-check` command-line program |

`eventcore-macros` has its own `experimental-modeling` flag, which the
`eventcore` flag of the same name turns on; you never name it yourself.
`eventcore-check` has no default features: without a flag the crate is empty.

docs.rs renders the `eventcore-check` API but not `eventcore::model`, a known
defect ([#100](https://github.com/jwilger/eventcore/issues/100)); the
[modeling chapter](modeling.md#enable-the-features) gives the command that
builds those pages locally.

## Two independent tools

[The modeling layer and model check](modeling.md), in `eventcore`, test whether
information is complete: every field that a command, event, read model or
rendered output carries has a declared recipe naming the fields it is computed
from. [`eventcore-check`](eventcore-check.md), a separate crate that does not
use the modeling layer, tests whether behavior matches examples: given this
history and this command, the real code commits these events or refuses with
this error.

Neither replaces the other. A model check that passes says nothing about what a
decision does with its inputs, and a scenario that passes says nothing about
fields the scenario did not assert.
[ADR-0052](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0052-scenario-model-checking.md),
which introduced `eventcore-check`, has the status "Proposed", so the
relationship between the two may still change. Both run at development and test
time and add nothing to a production build that does not ask for them.

## Deciding whether to adopt one

The cost of an experimental feature is the rework when it changes, and the two
tools differ greatly in that cost.

The modeling layer changes how you write commands, events and projections: the
types derive `Model*` traits, values are assembled through generated builders,
and command logic implements `ModelCommandLogic` in place of `CommandLogic`. If
the API changes, that code changes with it. Adopt it for a bounded part of an
application where the completeness question is worth that exposure.

`eventcore-check` sits beside your code. Commands and projectors stay ordinary
EventCore code and the checker is confined to tests, so an API change means
rewriting test setup. Its price is that the types you bind must derive a JSON
Schema.

A passing result from either tool is narrower than it looks. Each chapter
states what its check does and does not establish; read that section before you
rely on a green run.
