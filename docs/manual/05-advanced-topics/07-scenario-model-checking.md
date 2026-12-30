# Chapter 5.7: Scenario Model Checking

If Ben is already a member of the north tenant, what should happen when he
signs in to the empty south tenant? Both a correct command and one that always
reads north can have identical input and event types. A scenario can tell them
apart: Ben should become the first administrator of south.

`eventcore-check` is an experimental companion for testing a selected set of
commands, views and automations. You can test Rust bindings alone, review a
TEML workflow without Rust bindings, or run the workflow's examples against
those bindings. **The CLI checks the document, not your application.**

## Install independently

From the 3.0 release, a workshop can install the CLI without an EventCore
checkout or an application:

```sh
cargo install eventcore-check --features experimental-teml --locked
eventcore-check path/to/workflow.teml.yaml
```

For tests use `cargo add --dev eventcore-check --features experimental-teml`.
Use `experimental-check` instead for Rust-only inspection. No APIs are enabled
by default. The pre-publication `teml` flag is now `experimental-teml`. Pin the exact
checker version when reproducibility matters; this companion is experimental.

## Try the fixtures

Run these commands from the EventCore workspace root. `experimental-teml`
adds the workflow API and the CLI. The CLI takes one root file:

```sh
cargo run -q -p eventcore-check --features experimental-teml -- eventcore-check/tests/fixtures/admission.teml.yaml
cargo run -q -p eventcore-check --features experimental-teml -- eventcore-check/tests/fixtures/approval.teml.yaml
```

Look for the revision fingerprint, scenario count and structural findings.
Admission has four scenarios and approval has three. Both exit `0` (no
findings). Exit `1` means the checker found issues to review. Exit `2` means
incorrect usage or input it could not load or accept. Findings go to stderr;
the revision and summary go to stdout.

Try a workflow that deliberately leaves a question open:

```sh
cargo run -q -p eventcore-check --features experimental-teml -- eventcore-check/tests/fixtures/release.teml.yaml
```

Expect four scenarios, one finding and exit `1`. At `AnnounceRelease`, the
automation selects `PublishRelease`. That does not show that its handler
commits `ReleasePublished`. Don't change the automation's `then` to an event
to silence the finding. Test the handler separately.

For a larger workshop, try `eventcore-check --grouped ROOT.teml.yaml`.
This prints each distinct message once with all affected locations beneath
it. Identical wording can refer to different decisions: read the locations
before treating them as one problem. The total count, truncation warning
and exit status are unchanged. Combine with `--exact-givens` in either order.

Now run the executable examples:

```sh
cargo test -p eventcore-check --features experimental-teml --test admission --test approval --test release
```

The tests pass by checking both good results and expected discrepancies.
Read the corresponding files in `eventcore-check/tests/`:

- `admission.rs`: both stream choices pass contract comparison. Always reading
  north fails one of four scenarios. In the isolation case the wrong command
  applies Given entries `[0, 1]`; the correct command applies neither.
- `approval.rs`: evidence for `rev-1` permits approval of `rev-1`, not `rev-2`.
  The latter request expects the typed rejection `MissingEvidence`.
- `release.rs`: substituting commit time for deployment time breaks the view
  and the nonempty automation result. All four examples pass with the correct
  timestamp, even though the CLI's handler question remains open.

## Write a scenario that distinguishes two behaviors

Start with a decision someone could get wrong. Give competing sources different
values, then assert the value that matters. Here is the isolation case from
`admission.teml.yaml`, inside the `SignIn` slice:

```yaml
specs:
  - name: membership elsewhere is not membership here
    given:
      - FirstAdmin: {tenant: north, person: ada}
      - MemberJoined: {tenant: north, person: ben}
    when: {Admit: {tenant: south, person: ben}}
    then:
      - FirstAdmin: {tenant: south, person: ben}
```

Pair it with the same history and `tenant: north` in `when`. Now `then: []`
means successful completion without a new event, not rejection. Each scenario
starts fresh. A previous scenario or an earlier slice on the board does not
supply history.

Use `apiVersion: teml.org/v-beta-001`. Follow TEML sections 12 and 13 for
`slices` and `specs`. A change slice declares `events`; a view slice names a
single `view`. Use a unique producer for each event name. Give each scenario a
`name`, optional `given` list of prior events and required `then` list. Write
each instance as one name mapped to its example properties.

| Slice | `when` | `then` |
| --- | --- | --- |
| Ordinary change | One command, e.g. `Admit`, not necessarily the slice name | Newly committed events in order, or a single `- error: MissingEvidence` for a rejection |
| Automation-triggered change | Omit | Commands selected by the automation, in order; `[]` for no work |
| View | Omit | Exactly one instance of the named view after replay |

For a checkable workflow:

- Declare the command's property map explicitly, even when its name matches
  the slice. Name the trigger and declare its screen, system or automation.
  An automation must be the only trigger. Link producers to views with `views`
  and views to readers with `readBy`. A screen trigger alone doesn't say
  which values were entered, observed or displayed.
- For a view example, if all the relevant Given producers list specific
  update properties, the checker asks about each asserted property missing
  from their union. A different scenario's producers cannot fill the gap.
  A bare view name leaves the selection unspecified, not evidence that
  every field was set. Even a listed property can be a lookup key.
- For every asserted event property, look in **that scenario's** When and
  Given. The checker asks about a missing direct candidate: a supplied
  property with the same name, declared type and example value in
  the command or a Given event of a grounded type. For example, if
  `EvidenceRecorded` asserts a revision not supplied to `RecordEvidence`,
  repeating that event in another Given cannot explain its origin. A
  successful first decision with `given: []` can establish an event type;
  this alone does not account for its payload.
- A view update is not data. For each assertion after a nonempty history,
  the checker looks for a direct candidate: a Given event of a grounded
  type that can touch that property and supplies it under the same name,
  declared type and example value. `Deployed: {}` cannot supply a
  timestamp just by listing `deployed_at` in a view update. An event
  restricted to updating `release` cannot supply that update either.
  Missing candidates raise a question, **not** a claim that a calculation
  is impossible. Names can change and totals can be calculated. Use
  examples to explain those cases and empty histories for initial values.
  A candidate doesn't establish a copy, identity or authority. No field mappings are required.
- For an automation, look for each asserted command property in an input
  view **observed by that automation for the same Given**. The history
  comparison uses the entire parsed example, including event order. A raw
  deployment event cannot supply `PublishRelease.deployed_at` if the
  automation reads a view showing only the release ID. A view assertion
  must have a candidate through its updates, or be an explicit initial
  observation for empty history. A different sample history or a partial
  view assertion can therefore prompt a question even for valid behavior.
  These checks never infer that the selector actually used a candidate.
- Two observations of the same view and history must agree on properties
  asserted for a common reader. Adding a second reader doesn't hide a
  conflict. Disjoint audiences are checked separately, and two observations
  without named readers are compared together.
- TEML permits partial examples. For execution, supply all required `given`
  and `when` values. Don't invent missing inputs in an adapter. In `then`,
  omitted properties are unasserted; explicit `null` requires a present key.
  Supplied property values are compared exactly, including lists. The number,
  names and order of results must match. Assert each output property in at
  least one example.
- Include a first success without prior history, then cases that depend on
  it. Cover each declared output, rejection and allowed no-op. If identical
  inputs require contradictory results, ask which fact distinguishes them.
  If the distinction is time or identity, make it explicit in the example.

## Read a source question

To see the local evidence alongside the questions, run this from the checkout:

```sh
cargo run -q -p eventcore-check --features experimental-teml -- --sources eventcore-check/tests/fixtures/approval.teml.yaml
```

`--sources` adds candidate locations to stdout without changing the exit code
or findings on stderr. Combine it with `--grouped` or `--exact-givens`.
In Rust, use `workflow.design_report(false)` for `sources` and `findings`
together, or pass `true` to add the exact history check. A candidate is a
local witness, not proof that the value reached the decision. Check grounding,
schema and authority questions separately, even for a listed candidate.
`Given[0]` means the first listed event, not necessarily the first event read.
Repeated outputs include their zero-based `Then` position.

For example, suppose a view asserts `Card.author` and the event is
`Saved: {tenant: north, actor: ada}`:

- **Possible rename:** `author: ada` with compatible type suggests
  `Given[0] Saved.actor`. Another match makes this ambiguous. Change one
  input and ask whose name should appear. The checker shows at most three
  alternatives. Equal literals can be coincidences, even for a unique match.
- **Missing path:** if `Save` updates only `Card.tenant`, no supplied field
  on that event can explain `Card.author` through this update. Check the
  producer, the update selection, or an initial condition. Don't add an
  edge just to silence an intentional isolation example.
- **Insufficient evidence:** with `tenant: south` on the card, the actor
  match is suspect. A different value on **any** shared property of the
  input record and the When or output blocks that record as a direct source.
  This catches wrong revisions, but legitimate edits can also cause conflicts.
  If history is available but doesn't explain an assertion, ask what calculation
  or missing request parameter distinguishes this case.
- **Possible derivation or default:** for commands, give two examples with
  identical history and vary just one supplied When property. Compare the
  assertion at the same output position and event name. A change suggests
  a dependency; no change suggests a default. Ask whether an unmodeled control
  input could also explain it. The checker samples the first eight earlier
  successes with nonempty outputs, using a separate 100,000-unit comparison
  budget for hints. Order can affect which comparison you see. Exhausting
  the sample or budget leaves the question open; it never establishes a source.

These hints leave questions open. They require no mapping syntax. Keep each
command's reconstructed state private: use actual applied history and negative
controls to test which facts matter. See the [workshop comparison](../../scenarios/availability.md)
for examples of where these distinctions work and where they still fail.

## Follow history across slices

The structural check follows **event names** from successful ordinary change
examples with known triggers. Once all Given names for one such example have
producers reachable this way, its Then names become available too. A cycle
with no starting example cannot supply its own history. This does not prove
that the required events can occur together, in order, for the right tenant
or revision. Nor does matching a field name establish where its value came
from.

If the workshop deliberately reuses the same example records across slices,
try `Workflow::check_exact_givens()` or:

```sh
cargo run -p eventcore-check --features experimental-teml -- --exact-givens eventcore-check/tests/fixtures/approval.teml.yaml
```

This adds a second pass with the *entire parsed event* as the key. Evidence
for revision 1 cannot seed a cycle requiring evidence for revision 2. A
partial Then and a more detailed Given do not match, even if both could be
true. Treat gaps as questions about examples, not impossible histories. It
still doesn't compare the revision in the Given with the one in the When:
the final approval scenario intentionally uses different revisions and
expects a rejection. That distinction belongs in the executable example.

## Bind your application in a test

Keep `eventcore-check` in dev-dependencies or a separate test tool. Enable
`experimental-teml` there only if you need documents. To start without YAML, run:

```sh
cargo test -p eventcore-check --features experimental-check --test approval
```

Use `application()` and `only_matching_evidence_authorizes_approval` in
`eventcore-check/tests/approval.rs` as a template. The test runs the producer,
then supplies its actual output as history to the approval command.

1. Create `Application::default()` and register each `Binding` under the
   **slice name**. Pass the logical command name to `Binding::command::<C, D>`.
   `C` implements `CommandLogic`; `D` is the domain rejection enum. Use
   `Binding::command_from::<I, C, D>` to translate a logical input record into
   a command, as `admission.rs` does for `Member` and `Admit`. The translator
   receives the When, not the expected result.
2. Set `Scope` from the implementation, independently of the examples.
   `history` permits variants that may reach `apply`, even if ignored;
   `outputs` permits committed events or selected commands. Use qualified
   `sources` such as `system:Directory` and set `no_op` for empty success.
   Use plain input and view records, externally tagged event enums, and
   Serde and `JsonSchema` representations that agree. Use the same persisted
   `Event::event_type_name()` for producers and consumers: the default log
   reader filters on it before decoding. Custom routing isn't modeled. A
   supplied Given property must survive construction unchanged; a missing
   optional property may acquire its default. Treat decoding and translation
   of the When as part of the trusted input boundary.
3. For a view, supply `Binding::view` with a fresh projector factory and a
   query over its context. For `Binding::automation`, supply a projector and
   a selector returning intended commands. Register a separate command
   handler under its own key with the matching logical input name. See
   `PublishHandler` in `release.rs`. Set the same `automation:Announcer`
   source on the selector and the handler. Inspection checks both directions:
   the handler must allow the issuer and each declared `automation:` source
   must have a binding issuing that command. Selection does not dispatch it.
4. Inspect `app.contracts()` and check `app.inspect()` for wiring findings.
   Run `app.run(slice, Example { given, when }).await` with named `Fact` values.
   Assert `Outcome::Success` or `Outcome::Rejected`. A store, decoding or
   projector failure is not an expected business rejection.

When routing matters, assert the trace too. `declared` lists static stream
choices, `reads` includes empty and dynamically discovered reads, and `applied`
indexes the original Given list from zero in actual fold order. An unread
fixture event can be evidence of isolation. An `apply` call alone doesn't
show that the decision used the event's contents.

## Run an independently approved revision

Review the root and its included parts with the people who own the examples.
Record the CLI's revision for that reviewed snapshot in a separately controlled
place, such as a protected CI variable. Supply that value to the test, not a
value recomputed from the candidate. The fingerprint identifies content; it
doesn't identify an approver or pin the Rust code.

For example, this helper requires all three checks to be clean. Pass the
reviewed fingerprint as `approved` and the file path as `root`:

```rust,no_run
use std::path::Path;
use eventcore_check::{Application, teml::Workflow};

async fn check_reviewed(
    app: &Application,
    root: &Path,
    approved: &str,
) -> Result<(), String> {
    let workflow = Workflow::load(root)?;
    assert_eq!(workflow.check(), []);
    assert_eq!(workflow.compare(app), []);
    let report = workflow.run(app, approved).await?;
    assert_eq!(report.findings, []);
    assert_eq!(report.passed, report.total);
    assert!(report.unexercised_history.is_empty());
    assert!(report.coverage.iter().all(|row| row.passed));
    Ok(())
}
```

`check()` reviews the document. `compare()` includes application inspection
and compares bindings, schemas, sources and scenario coverage. `run()` refuses
a revision mismatch before executing examples. It does **not** enforce the
other two checks. To investigate a workflow like `release.teml.yaml`, collect
all three results separately and review outstanding findings. In the run
report, `coverage` distinguishes a variant being specified from an example
passing; neither proves all combinations. `unexercised_history` lists allowed
history variants that never reached the binding's `apply` in a passing case.
Look up `traces` by slice name and zero-based scenario index. A failed
post-execution scope check retains the trace, but a failure constructing
history may leave no trace at all. An automation scenario
doesn't exercise the receiving handler. A TEML `error` checks the typed
variant name, not the contents of its payload. Use `Application::run` to
assert the rejection payload in an additional Rust test when that matters.

The fixture tests sometimes pass `workflow.revision()` straight back to
`run()` to exercise a particular input, including deliberately changed input.
**That is not independent approval.** Even a comment change alters the
fingerprint. Review changes before updating the approved value.

### Test one private command without a second YAML reader

If the command borrows a clock or uses a different storage representation,
select the slice from the same pinned workflow instead of copying its cases
into Rust. This helper leaves the translation and execution to your test:

```rust,no_run
use eventcore_check::{Example, Outcome, teml::Workflow};

fn check_slice(
    model: &Workflow,
    slice: &str,
    approved: &str,
    mut execute: impl FnMut(&Example) -> Result<Outcome, String>,
) -> Result<(), String> {
    for case in model.scenarios(slice, approved)? {
        let actual = execute(case.input())?;
        case.check_outcome(&actual)
            .map_err(|e| format!("{}: {e}", case.location()))?;
    }
    Ok(())
}
```

`scenarios` rejects a changed revision, an unknown slice or an empty case
list. Inside an async test you can instead await `probe::command` in the
loop. Create independent history for each case, check the observed trace and
translate **committed** records or typed domain refusals to `Outcome`. Return
infrastructure errors separately. Never construct the observed result from
`then`. If a case depends on a check performed before the command runs, test
that boundary separately and report it as uncovered here.

This tests the selected examples, not the adapter itself. It neither compares
contracts nor grants `Workflow::run` coverage. See `selected_scenarios.rs`
for the selection and assertion API and `probe.rs` for real execution.

## Operating limits

- Use the official TEML validator as well. This is a checking subset, not a
  compliance verdict. Prefer flat records. The structural profile recognizes
  `s`, `bool`, `int`, `g`, `date`, `dt`, named enums, named records, lists
  and optional values. It checks named record declarations once, follows
  concrete values (including list elements) and asks about missing required
  setup fields. Direct source candidates are still top-level properties, not
  evidence for every nested field. Assertions compare each supplied top-level
  value as a whole; a nested object is not a wildcard pattern.
- Date and ID strings aren't format proofs. Inline object declarations,
  `any` and exact `dec` values are outside the profile. These limitations
  are reported separately from unresolved type names and bad example values.
  Don't rely on rounded JSON numbers to check money. Rust schema inspection
  does not infer named TEML records or verify arbitrary constraints or custom
  serialization behavior.
- Use `Workflow::parse` for self-contained text. For `Workflow::load` and the
  CLI, use a stable checkout with direct, relative `include` paths beneath
  the root directory. No nested or symlinked includes. Allow at most 64 files
  including the root, 1 MiB per file and 4 MiB total. The revision covers the
  original UTF-8 contents and include labels in declaration order.
- The design pass caps findings at 500 plus an overflow notice and samples
  up to 500 sources independently (`sources_truncated`). A shared comparison
  budget limits fan-out and nested comparisons. Treat any limit finding as
  incomplete analysis. Names and scenario labels appear in diagnostics; use
  synthetic labels too.
- Run only trusted bindings with synthetic data, no production credentials
  and no live integrations. Fresh in-memory stores and projector contexts
  do not sandbox Rust code. Constructors, selectors and projectors can still
  perform I/O. Keep external effects out of the test process. Test persistence,
  delivery and concurrency separately.

## Migrate from the legacy checker

Keep [legacy field-recipe checks](06-experimental-model-checking.md) while
moving one decision at a time. `eventcore-check` doesn't discover linked
model descriptors or execute registered mappings automatically. Register the
real command and its producers explicitly. Turn a recipe into an example with
observable inputs and expected outputs, then add a contrasting case that would
fail if the command used the wrong source. Add views and automations where
those outputs are consumed. Introduce TEML only if you want a shared document.

Keep any graph checks you still need. Passing examples don't establish graph
properties, and a verified recipe graph doesn't establish that a command
followed a recipe. Neither check discovers application routes you left out.
