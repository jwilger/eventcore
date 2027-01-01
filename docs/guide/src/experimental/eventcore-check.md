# Checking scenarios with eventcore-check

`eventcore-check` checks a written event model for structural gaps, compares it
with your real commands, and runs its Given/When/Then examples against them.
This chapter shows each step, how to read the output, and what a clean result
does not prove. You need ordinary EventCore
[commands](../concepts/command-execution.md) and the idea of a
[Given/When/Then scenario](../foundations/event-modeling.md), but not the
[modeling layer](modeling.md).

The crate is a library and a command-line program of the same name, and all of
it is [experimental](overview.md). It has no role at run time, so keep it in
`[dev-dependencies]` or install it as a tool.

## Three checks, three kinds of evidence

A scenario is one example of a slice's behavior: the events already recorded
(Given), the command issued (When), and the expected result (Then). The tool
makes three separate checks with scenarios.

| Check | Needs | Tests whether |
| --- | --- | --- |
| Design check (`Workflow::check`, the CLI) | The model document | The examples hang together: each Given event is produced by some example, and each asserted value has a visible source |
| Contract comparison (`Workflow::compare`) | The document and bound Rust types | The document's commands, events, refusals and triggers match what the code declares |
| Scenario run (`Workflow::run`, `Application::run`) | Bound Rust code; a document is optional | The real command or projector, given this history, produces this result |

## The TEML subset it reads

TEML is a YAML format for event models, published at
[teml.org](https://teml.org/). `eventcore-check` reads TEML version beta-001
(the document must declare `apiVersion: teml.org/v-beta-001`) and only the
parts it checks, so run the official TEML validator as well. It reads:

- `systems`, `screens`, `automations`: the named things that can trigger a
  command (any of the three) or read a view (screens and automations only).
- `views` and `types`: each view's properties, named enums (`{enum: [...]}`)
  and named records.
- `slices`: each slice's `trigger`, `command`, `events` and the `views` it
  updates or, for a view slice, the `view` it shows and its `readBy` list; and
  its `specs`, the scenarios.
- `include`: other files to read as part of the same model.

Other root keys, including `metadata` and root-level `x-` extensions, are
ignored. On slices, the checker reads `x-eventcore-origins`,
`x-eventcore-derived` and `x-eventcore-handler` as described below. Property types are the TEML short names `s` (string),
`bool`, `int`, `date`, `dt` (date-time) and `g` (a UUID), with a `?` suffix for
optional and `[]` for a list. `dec`, `any` and inline nested objects are
reported as "outside the checking profile".

The chapter's model has three command slices of the lending library:

```yaml
{{#include ../../../../eventcore-examples/tests/guide_experimental/library.teml.yaml}}
```

A slice with a `view` key is a view slice. Every other slice must list
`events`; it is an automation slice if its only trigger is an `automation`, and
a change slice otherwise. Each event name may be produced by only one slice.
The kind fixes the shape of a scenario:

| Kind | `when` | `then` |
| --- | --- | --- |
| Change | Required: one instance of the slice's command | The events committed, in order, or a single `- error: Name` for a refusal. `[]` means the command succeeded and committed nothing |
| View | Not allowed | Exactly one instance of the view |
| Automation | Not allowed | The commands the automation selects, in order. `[]` means no work |

## Check a model from the command line

The binary is built only with the `experimental-teml` feature. The output
format and checks are experimental, so install it from the root of an
EventCore checkout at the [revision you use for tests](overview.md#the-rule):

```sh
cargo install --path eventcore-check --features experimental-teml --locked
```

```text
eventcore-check [--exact-givens] [--grouped] [--sources] [--] ROOT.teml.yaml
```

Run `eventcore-check --help` (`-h`) for the options and exit statuses, or
`eventcore-check --version` (`-V`) for the installed version. Both write to
standard output without reading a model. To check a model, supply exactly one
file. Flags can precede or follow it. Put `--` before a name starting with
`-`, as in `eventcore-check --sources -- -draft.yaml`. Unknown flags and
missing or extra paths print usage to standard error and exit with `2`.

```console
$ eventcore-check library.teml.yaml
revision 2884411cccc20f174f19c20418540e3efd3ea539588a4c41ffa0ff8e150f26ef (8 scenarios)
"<root>:slices.LendCopy.specs[0] a copy on the shelf is lent for 21 days": "CopyLent.due: no direct source in When or grounded Given events; insufficient evidence: When LendCopy available; calculated or initialized, or is a control input missing?"
"<root>:slices.LendCopy.specs[0] a copy on the shelf is lent for 21 days": "LoanOpened.due: no direct source in When or grounded Given events; insufficient evidence: When LendCopy available; calculated or initialized, or is a control input missing?"
2 findings in structural scenario checks; subject identity, joint reachability, undocumented inputs and business rules are not proved
```

The first line gives the *revision*, a SHA-256 fingerprint of the exact bytes
of the root file and every included file, so any change, including a comment,
changes it. The last line is the summary. Both go to standard output; findings
go to standard error, one per line.

| Exit code | Meaning |
| --- | --- |
| `0` | No findings, or help or version printed |
| `1` | The file loaded and there is at least one finding to review |
| `2` | Wrong usage, or the input could not be read or was rejected |

### Reading findings

A finding is a location (the file, as `<root>` or the include path, then the
slice, the zero-based scenario index and the scenario's name) and a message.
The message is a question, because the tool cannot tell a mistake from a
legitimate calculation.

For each property a Then asserts, the tool looks for a *direct source*: a
property with the same name, declared type and example value in the When or in
a Given event. `CopyLent.due` is `2026-03-23` and nothing in the scenario
carries that value, because the command supplies `today` and `LendCopy` adds
the 21-day loan period. The answer to both findings is "calculated", and the
model is right.

To record that answer, add this mapping alongside `command` on the `LendCopy`
slice. This and the other `x-eventcore-` declarations below are experimental
extensions introduced after 3.1.0.

```yaml
x-eventcore-derived:
  CopyLent: {due: [today]}
  LoanOpened: {due: [today]}
```

The plain check now exits `0`. The tool checks that each input names a command
property and is present in every When whose Then asserts the computed field.
It does not check the formula. Keep testing the actual dates against the code.
The edit changes the revision: review the new model before updating the pin.
The test below keeps the original revision to show the two open questions.

Three flags change what is reported. `--grouped` and `--sources` change
neither the findings nor the exit code.

| Flag | Effect |
| --- | --- |
| `--grouped` | Prints each distinct message once, with its number of occurrences and every location beneath it, and adds an `N distinct messages` line to standard output |
| `--sources` | Lists up to 500 source candidates on standard output, including declared origins and derivations. Neither a declaration nor an example match proves actual use |
| `--exact-givens` | Adds a stricter pass, which can add findings. By default an event is *grounded*, and may appear in any Given, once some successful scenario with a grounded history produces an event of that name. With this flag each Given event must also match, property for property, an event asserted in such a scenario's Then. Here it adds four findings, because no scenario lends `copy-8`, for example. Use it when examples are meant to chain; it is noise when they use independent sample data |

### What the design check looks for

Besides missing sources, the check asks about boundaries (a command with no
trigger or no declared properties, an undeclared trigger or reader), grounding
(a Given event that no slice produces, a view that no slice updates), shape (a
value that does not fit its declared type, an unexpected or missing property),
coverage (a slice with no scenarios, a declared property that no Then asserts)
and contradiction (the same Given and When with conflicting Thens). The message
texts are not a stable interface, so do not match on them.

A screen name alone does not say where command inputs come from. Declare
`entered`, `observed` or `displayed` on each screen trigger, not on a view's
`readBy` entry. Each screen still gets a finding for its unanswered fields.

```yaml
trigger:
  screen: Desk
  x-eventcore-origins: {member: entered, copy: displayed, today: observed}
```

Selecting a command does not ground an event. Give the handler a separate
change scenario under the automation slice, alongside its selection `specs`.
For example, in the [release fixture](https://github.com/jwilger/eventcore/blob/main/eventcore-check/tests/fixtures/release.teml.yaml),
add this to `AnnounceRelease`:

```yaml
x-eventcore-handler:
  name: PublishHandler
  specs:
    - name: publish selected work
      given: []
      when: {PublishRelease: {release: v1, deployed_at: '2026-11-30T10:00:00Z'}}
      then: [{ReleasePublished: {release: v1, deployed_at: '2026-11-30T10:00:00Z'}}]
```

The handler uses the slice's command, automation trigger, events and view
updates. Its unique `name` identifies the separate command binding. Put any
`x-eventcore-derived` mapping for these events inside `x-eventcore-handler`.
To ground `ReleasePublished`, both the selection of `PublishRelease` and
its successful decision need grounded histories. A selector that needs
`ReleasePublished` to select its first command cannot start that cycle.
With `--exact-givens`, the selected command's values must also match the
handler's When to support a downstream Given. Running the selection scenario
still does not dispatch the command: the handler example runs independently.

In Rust, `Workflow::check()` returns the findings of the plain CLI,
`Workflow::check_exact_givens()` those of `--exact-givens`, and
`Workflow::design_report(exact)` findings and sources together.

## Bind the application in a test

Add `eventcore-check` as a dev-dependency from the same source as `eventcore`,
with `schemars` for the schema derives. `experimental-check` in place of
`experimental-teml` leaves out the YAML reader and everything in
`eventcore_check::teml`.

```toml
[dev-dependencies]
eventcore-check = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["experimental-teml"] }
schemars = "1.2"
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:imports}}
```

### What the bound types must provide

The checker learns your contracts from the JSON Schema that `schemars`
generates for your types, and rejects shapes it does not recognise:

- The event type is an externally tagged enum (serde's default) deriving
  `Serialize`, `Deserialize` and `JsonSchema`. Each variant name is the event
  name in the model.
- A command derives `Deserialize` and `JsonSchema`, and its fields are the
  command's properties. If the real command cannot be deserialized directly,
  bind an input struct and a translation function with `Binding::command_from`.
- A command's refusals are one enum that implements `std::error::Error` (for
  example with `thiserror`) and derives `Serialize` and `JsonSchema`, returned
  through `CommandError::BusinessRuleViolation`. The checker recognises a
  refusal by downcasting to this type, never by its message. A string passed
  to `require!` produces an `eventcore::BusinessRuleMessage`, not a variant of
  your refusal enum.
- Fields are strings, booleans, integers, lists of those, and `Option`s of
  those. A string with JSON Schema format `uuid`, `date` or `date-time` is the
  TEML type `g`, `date` or `dt`, and every Rust integer type is `int`.
  Floating-point numbers, maps and nested structs are rejected.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:events}}
```

`StreamId` and `NaiveDate` do not implement `JsonSchema` here, so each field
says what it looks like on the wire: `with = "String"` for a plain string, and
`extend("format" = "date")` for a TEML `date`. The enum holds the four events
these slices use; the tutorial's `LibraryEvent` has four more.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:commands}}
```

`LendCopy` is an ordinary stable-API command with the tutorial's rules, and
`AcquireCopy` and `JoinLibrary` are written the same way. Where the tutorial
has a single `LibraryError`, this example has one refusal enum per command. The
checker asks for a scenario for each variant by default. To share an enum,
bind the real error type and narrow each command's contract before registering
it, for example `binding.with_rejections(["AlreadyLent".into()].into())?`.
Use the serialized variant names. An empty set declares no refusals. An unknown
name fails at setup, and returning an excluded variant fails the run.

### Register bindings with a scope

An `Application` is the set of bindings you choose to check, each registered
under the name of the slice it implements. Nothing is discovered automatically.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:application}}
```

`Binding::command::<C, D>(name, scope)` takes the command type `C`, its refusal
type `D`, and the command's name as used in a When. The `Scope` states what the
binding is allowed to do. Write it from the implementation, independently of
the examples.

| `Scope` field | Meaning |
| --- | --- |
| `history` | Event names allowed to reach the command's or projector's `apply`, including events it ignores |
| `outputs` | Event names the command may commit, or command names an automation may select |
| `sources` | Who may trigger it, as `system:Name`, `screen:Name` or `automation:Name` |
| `no_op` | Whether succeeding without committing anything is permitted |

A run fails if the code steps outside its scope: an event outside `history`
reaching `apply`, an output outside `outputs`, an empty result without `no_op`,
or a refusal outside the declared variants of `D`.

Two more constructors bind the read side. `Binding::view(name, history,
create, query)` replays the Given events through a fresh projector made by
`create` and passes its context to `query`, which returns the view as a
serializable record. `Binding::automation(scope, create, select_work)` does the
same and returns the commands the automation would issue, without dispatching
them; each of those commands needs its own change binding with the same name.
The repository's
[`release.rs`](https://github.com/jwilger/eventcore/blob/main/eventcore-check/tests/release.rs)
test shows all three kinds.

`Application::inspect()` returns findings about the wiring among the bindings:
two that handle the same command or produce the same event, one with no
declared source, a history event that no bound command produces, an automation
whose command has no handler. `Application::contracts()` and
`Application::contract(slice)` return what the checker extracted from each
type.

### Run one example

`Application::run(slice, example)` executes one example against the real code:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:single_example}}
```

A command runs through the real `execute`, once, with retries disabled, on a
fresh `InMemoryEventStore` that holds the Given events. The result is
`Outcome::Success` with the newly committed events as named `Fact`s, or
`Outcome::Rejected` with the refusal as a `Fact` named after its variant. A
store failure, a decoding failure or any other `CommandError` is returned as
`Err` and never reported as a refusal.

The `Execution` also carries a `Trace`: `declared` lists the streams the
command declared statically (empty for projections), `reads` every stream
actually read, including empty and dynamically discovered ones, and `applied`
the zero-based indices into the Given list in the order the events reached
`apply`. The trace makes isolation testable: the example puts a second member
in the Given at index 2 and asserts that `applied` is `[1, 0]`, the copy's
event and then the borrower's.

## Compare and run a reviewed model

With a document and an application, one test runs all three checks:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:pinned}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:workflow}}
```

`Workflow::parse` reads one self-contained string. `Workflow::load(path)` reads
a root file and its `include`d parts from disk.

`Workflow::compare(&app)` runs `Application::inspect()` and then compares each
slice with the binding of the same name: kind, triggers, command properties,
committed events and refusals. It reports in both directions: a slice with no
binding and a binding that is not in the document, a refusal the code declares
that no scenario covers, and a history event the binding allows that never
appears in a Given.

`Workflow::run(&app, approved_revision)` runs every scenario and returns a
`Report`. It does not call `check` or `compare` and runs scenarios even if they
would report findings, so collect all three results, as the example does.

| `Report` field | Contents |
| --- | --- |
| `passed`, `total` | Scenario counts |
| `findings` | One finding per failed scenario, with its location |
| `traces` | The `Trace` of each executed scenario, keyed by slice name and zero-based scenario index |
| `coverage` | One row per output event, refusal and no-op that a binding declares: whether a scenario specified it and whether such a scenario passed |
| `unexercised_history` | (Binding, event) pairs that the scope allows into `apply` and that no passing scenario caused to arrive there |

A Then is compared as a set of assertions. The number, names and order of the
results must match. Within each result, every property the scenario lists must
be present with exactly that value, and properties it omits are not checked. A
refusal is matched by name only.

### The approved revision

`run` returns an error and executes nothing unless its second argument equals
the document's revision. If the scenarios can be edited in the same commit as
the code, a green run says only that the two agree with each other; the
revision stops a test from passing against a model that changed without review.

The revision does not record who approved what. Review the model with the
people who own the examples, take the revision the CLI prints for that
snapshot, and supply it from somewhere the code change cannot also change, such
as a protected CI variable. The constant in the example sits next to the code
only to keep the test self-contained, and passing `workflow.revision()` back to
`run` defeats the check.

### One slice through your own adapter

Some commands cannot be bound directly: one borrows a clock, another is stored
in a form that differs from the model. `Workflow::scenarios(slice,
approved_revision)` hands you the scenarios of one slice to run your own way
with the same comparison:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_experimental/scenarios.rs:private_adapter}}
```

`Scenario::input()` gives the Given and When, `Scenario::check_outcome`
compares your translated result with the Then, and `Scenario::location()`
labels a failure. `scenarios` returns an error for a revision mismatch, an
unknown slice, or a slice with no scenarios, so a typo cannot produce an empty
loop that passes.

`probe::command(command, given)`, the function underneath `Application::run`,
takes a typed command and typed events and returns the committed events or the
`CommandError`, with the trace. `probe::project(projector, given)` does the
same for a projector and returns its context. Build the observed outcome from
what the command committed, never from the scenario's `then`. This route
compares no contracts and contributes nothing to a `Report`.

## Limits

A model file that breaks one of these limits is a load error (exit code 2 from
the CLI, `Err` from `Workflow::load` or `Workflow::parse`).

| Limit | Value |
| --- | --- |
| Size of one file | 1 MiB |
| Total size of root and includes | 4 MiB |
| Number of files, including the root | 64 |
| YAML nesting depth | 32 |
| YAML nodes per file | 50,000 |
| YAML documents per file | 1 |
| Length of a name (slice, event, property, scenario) | 256 bytes, no control characters |
| Length of an include path | 4,096 bytes |

YAML anchors, aliases, merge keys, custom tags and duplicate keys are rejected.
Include paths must be relative, use `/`, and stay beneath the root file's
directory: no `..`, no `:` or `\`, no symbolic links at any level, and no file
named twice. An included file cannot include further files and cannot contain
`metadata` or `apiVersion`. `Workflow::parse` rejects a non-empty `include`.

The design check returns up to 500 ordinary findings. Two extra findings can
appear together: `diagnostic limit exceeded` means the report omitted further
findings, and `incomplete analysis` means the comparison budget ran out before
the check finished. Both count toward exit status 1, even with `--exact-givens`.
The separate 500-source limit sets `DesignReport::sources_truncated` and does
not affect exit status.

## What the checks prove, and what they do not

The CLI's summary line states the first limit on every run. In its terms,
*subject identity* is whether two properties with the same value refer to the
same thing, *joint reachability* is whether the events in a Given can occur
together and in that order, and an *undocumented input* is something the
implementation reads that the model does not show. No result below proves any
of these, or any business rule.

**The design check** reasons about names, types and example values in a
document. A clean result means the examples are shaped consistently. It does
not mean that a listed source is where the implementation gets the value, or
that the rules are the right rules, and it says nothing about conformance to
TEML.

**Contract comparison** shows that the bound types and scopes agree with the
document. It trusts the scope you wrote and the schema your derives generated,
and it sees only the bindings you registered. A route that is in neither the
document nor the `Application` is invisible.

**A scenario run** shows that for these specific inputs the real code produced
these specific results, once, on a fresh in-memory store, with one attempt. It
says nothing about other inputs, your production store, concurrent writers and
[retries](../concepts/concurrency.md),
[command-state snapshots](../concepts/snapshots.md), or a projection's
persistence and delivery. An automation scenario checks which commands were
selected and does not run their handlers. A view scenario replays a projector
in memory and does not exercise the read model's storage. Full `coverage` in
the `Report` still covers one example of each outcome.

**Nothing here is a sandbox.** Bindings execute your real constructors, command
logic, projectors and selectors. If that code opens a connection or calls a
service, it does so during the check. Run trusted code with synthetic data and
no production credentials.

The design and the conditions for stabilizing the tool are in
[ADR-0052](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0052-scenario-model-checking.md).
The API documentation is on
[docs.rs](https://docs.rs/eventcore-check/latest/eventcore_check/).
