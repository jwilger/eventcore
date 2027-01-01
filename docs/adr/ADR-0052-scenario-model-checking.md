# ADR-052: Scenario model checking

## Status

Proposed, experimental. Complements [ADR-033](ADR-033-experimental-runtime-coupled-model-checking.md).
Does not stabilize an API or change [ADR-034](ADR-034-stable-releases-for-experimental-features.md).

## Context

During Event Modeling, ask “What would you need to know?” and “How would
you know that?” A historical fact in a Given can be essential even if none
of its fields appear in the Then. It can also be a counterexample: membership
in another tenant must not affect this decision. Capturing scenarios is
useful before a line of application code exists.

A passing graph of registered field recipes answers neither question. For
example, a registered copy of 25 can coexist with a decision emitting 999.
Even an acyclic recipe from one output field to another might need a reference
to the whole output before it exists. Keep useful graph diagnostics, but
narrow `Verified` to the descriptors inspected. Check same-step cycles even
behind assumptions. Only roots, permitted assumptions and recipes grounded
without previous values can initialize a temporal source. A cycle through an
uninitialized previous value must not pass because of traversal order.

## Decision

Distribute an experimental **offline** companion separately on crates.io
in the workspace release. A workshop can install the CLI without checking
out EventCore; a Rust application can use a dev-dependency without enabling
TEML. Publication does not stabilize either API. There is no checking middleware,
YAML dependency or tracing hook added to `execute`. Deployments need not link
the companion. Application checks do not require TEML or the field derives.
Use three independent sources of evidence; do not combine them into a single
claim of application correctness.

### Workshop evidence

Read the existing [TEML beta-001](https://teml.org/) slices and scenarios,
not a second list of business rules. Each successful ordinary change example
with an identified trigger gives one rule: all its Given event types together
support its Then event types. Seed from empty histories and propagate until
nothing else is established. A rejection, a view and an automation selecting
work do not create historical facts. Check instance shapes and setup gaps,
producer and reader paths, authority declarations, contradictory examples and
assertion coverage separately. A screen alone doesn't identify the source of
its inputs. Ask about them rather than inferring authority from field names.

The experimental reader accepts explicit answers: per-screen input origins,
named When inputs for computed event properties, and separate decision
examples for an automated handler. The first two are declarations, not proof
of authority or of a formula. Only the handler's decision examples can ground
its events, and only once some grounded example selects the command.
Selection and decision have independent histories and bindings.

A prototype on a workshop snapshot with 148 examples grounded only 55 of 75
event types when it unioned the histories required across a slice. Separate
rules grounded 75: a first sign-in doesn't require the history of a returning
member. These counts describe the prototype, not a verdict on that workflow.
An optional stricter pass uses whole example facts instead of names. This
catches cycles seeded only for a different revision. It also flags legitimate
partial examples and different sample data. Don't require it by default.
Neither pass proves multiplicity, order, joint reachability or subject identity.

### Implementation evidence

Each slice supplies a binding to real code and its own operational scope.
Inspect logical contracts from types in the direction in which they are used.
Compare the selected application with the workflow in both directions,
including extra bindings and dependencies with no example. Application
composition, translations, schemas and narrowed scopes are explicit trust
boundaries. An example exceeding a permitted outcome or fold scope fails.
An unused declaration does not establish runtime use. A command may narrow
its shared refusal enum to a set of variants. Require examples for the
selected set and reject an observed refusal outside it.

A command's decision state stays private. Fold actual history with its
`CommandLogic`, including dynamic stream discovery. Do not reconstruct a
shared aggregate, infer a physical stream from a TEML `agg`, or assume global
log order is command replay order. Keep declared streams, actual reads
(including empty reads) and applied occurrences distinct. Permission to observe
an event is not evidence of having acted on it. Positive and negative examples
must discriminate the relevant situations.

### Execution evidence

Pin the reviewed document and its parts independently of the code. Execute
each scenario from scratch. Compare the committed delta, typed refusal, query
result or selected work with the original assertions. No-op is not rejection;
store and projector errors are not business outcomes. TEML names a refusal,
not its payload or an exhaustive error vocabulary. Count exercised variants
and history separately. A selected command is not evidence its handler ran.

The probe uses a fresh in-memory store and a single attempt. It does not
qualify a production store, retry path, snapshots, a projection sink or an
external effect. Run adapter and concurrency contracts separately. Supply
clocks, IDs and identities through explicit inputs. Rust code, including a
translator or selector, can read ambient state; run trusted code in isolation
without production connections. A digest identifies content, not authority.

## Alternatives and consequences

- A universal transformation DSL duplicates business logic. Instead, let
  decisions and projectors do the calculation. A release fixture uses distinct
  commit and deployment times: switching the source passes shape checks but
  fails both the view and automation examples.
- A registry generated entirely from the workflow cannot expose independent
  contract drift. Use actual application types and functions. A route omitted
  from both the application bindings and the specification is still invisible.
- A shared approval-state projection would couple autonomous decisions. Share
  facts instead. An approval example for a different revision can establish
  isolation without requiring the implementation to read an unrelated stream.
- A second general graph language would conflate bootstrap rules for field
  recipes with alternative scenario histories. Keep the algorithms small and
  separate. Revisit after more consumers need common semantics.

Before stabilization, require independent downstream trials, bounded large
model tests, deterministic diagnostics, adversarial qualification fixtures,
feature isolation, mutation checks and repeatable runtime comparisons. Resolve
scope attestation, unsupported schema forms, observation authority and the
limits of automation and rejection assertions before promising stronger
coverage. Require a follow-up ADR. See the [guide](../guide/src/experimental/eventcore-check.md)
for executable examples, migration and trust boundaries.
