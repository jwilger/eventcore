# Workshop evidence: qualification record

## Reference run

Build `1a68ba9a2daaf56fe56df75249f223a9c52b0cbb` (#52) with
`nix develop -c cargo build --locked --release -p eventcore-check --features experimental-teml`.
Run `target/release/eventcore-check ROOT.teml.yaml` on the read-only roots below.
Check the reported revision (includes all parts); count occurrences, not distinct
messages. Both exit 1. Private models and payloads are not shipped here.

| Root | Revision | Cases | Source questions | Other findings | Total |
| --- | --- | ---: | ---: | ---: | ---: |
| Corliss `corliss.teml.yaml` | `764015f55176aa912ac341543b2b750c35c0904791bed2d8ec3495ea0e7c01d2` | 11 | 18 | 29 | 47 |
| Tiber `capacity-forecast.teml.yaml` | `a312f7e8e005eaaaa523463357e85ff61f0f5c5ab59346977929ec3ebb5b32aa` | 148 | 187 | 162 | 349 |

- Corliss: 16 producer/history grounding questions, 6 screen origins, 3 absent
  triggers, 2 missing scenarios and 2 unasserted outputs. Of 18 view source
  questions, 16 follow ungrounded histories. `ShowWorkshopDraft` alone asks
  about six properties twice; `SaveWorkshopDraft` has no trigger. The other
  two (`conversations/discovery.teml.yaml:130–146`) look like renames:
  `participant` → `proposedBy`, `thread` → `sourceThread`.
- Tiber: 66 screen origins, 61 type-profile limits, 34 unasserted outputs,
  one disconnected Given. That last case (`planning/scenarios-and-history.teml.yaml:1157–1196`)
  illustrates intentional isolation: later settings shouldn't change bookmarked
  dates. No automatic inference that an absent update is a bug or deliberate.
- Of Tiber's 106 event and 81 view source questions, compare `AddItem`
  (`planning/items.teml.yaml:95–225`, defaults vary with kind; today becomes
  createdOn), flow medians (`planning/forecast-and-tour.teml.yaml:1358–1413`)
  and `CheckFit` (same file, 203–258). The description names trial parameters;
  the example contains no independent request for size, unit or specificity.
  A calculation and an omitted query can look identical without that prose.
  Also, #52 is silent about `ItemAdded.name`: a pool name exists but differs.

## Choosing evidence, not guessing intent

| Paired cases | What fails | Decision |
| --- | --- | --- |
| Actor renamed author / incidental same literal in a reviewer field | Name-only misses one; automatic substitution blesses the other. | Show the compatible equal-value field as a **possible** rename. Multiple matches are ambiguous. Keep the question open. |
| Different effort defaults by kind / missing configuration correlated with kind | A fitted formula, or accepting every output of a command with some input, hides the omission. | Contrast a successful example with up to eight earlier nonempty successes of the slice: identical history, only one supplied When field changed, same output position and kind. Show the varying control and whether this assertion changed. Ask about defaults or missing inputs, not causality. |
| Computed median / missing trial size | History may exist in both. A reader name is not a request. | Without stronger evidence show the eligible history and ask for a calculation **or** the absent query. Identical inputs with conflicting outputs remain a separate finding. |
| Copied revision / same name on another subject, or wrong revision | #52 accepts matching shapes even when examples disagree. | Require matching example value for direct support. Don't borrow from a history record with conflicting shared context. Ask rather than infer identity from field names. |
| Later settings deliberately ignored / missing update declaration | Requiring every Given to be applied rejects isolation; using all events invents access. | Keep the disconnected-edge question, exclude the event from view evidence, and keep real reads and applied history separate. |

Only the supplied property at the eligible boundary is supported, never the
business rule. An explicit empty-history view is initial evidence. A missing
producer, ungrounded event, missing update or unobserved reader cannot provide
a shortcut. Keep automation scoped to its own observed views and exact history.
No parsing prose, fitting formulas, author-maintained maps, or cross-slice state.
Contrasts are optional hints, not a search over all pairs. Bound comparisons
and diagnostics and never print example values.

## What changed

On the same revisions, match source questions by scenario location and target
property, and compare other findings as a multiset. All 205 original source
questions remain open; all 191 other findings are unchanged. The columns
below classify those previously generic questions and the new ones. These are
counts of explanations, not counts of defects or verified transformations.

| Explanation | Corliss (original) | Tiber (original) | Tiber (new) |
| --- | ---: | ---: | ---: |
| Missing path | 16 | 0 | 0 |
| Possible rename | 2 | 38 | 4 |
| Ambiguous matches | 0 | 8 | 1 |
| Possible derivation | 0 | 9 | 6 |
| Possible default | 0 | 8 | 1 |
| Insufficient: conflicting context | 0 | 11 | 22 |
| Insufficient: same name, mismatch | 0 | 6 | 25 |
| Insufficient: other available input | 0 | 107 | 0 |
| Total | 18 | 187 | 59 |

Corliss stays at 47 findings. Twelve source questions now point to
`SaveWorkshopDraft`, four to `ReviseWorkflow`; the remaining two identify
`CandidateWorkflowIdentified.participant` and `.thread`. Tiber rises to
408 (165 event questions, 81 view questions, 162 other findings). With
`--sources`, the CLI separately lists 40 and 203 local candidates respectively,
without truncation. Both workshops still exit 1.

- `AddItem.today` is a possible source for `createdOn`. Changing only
  `kind` changes `effort` and `name` but can leave `unit` unchanged. Ask
  what sets those defaults. A pool name no longer silently explains an item name.
- `FitResult.size` and `FlowPage.medianCycleDays` both have available history
  but insufficient evidence. Ask for a trial input in the first case and the
  calculation in the second. Those distinctions come from reading the model,
  not from the checker. `FitResult.specificity` even matches a historical
  level; that coincidence must not discharge the query question.
- The extra questions include false alarms. For example, clamping work hours
  (`planning/people-and-time.teml.yaml:488–504`) changes a shared property
  and casts doubt on the source of `person` too. With no declared identity
  key the checker cannot safely distinguish an edit from another subject.
  Later settings in the bookmarked forecast still prompt an isolation question,
  not a requirement that the implementation consume them.

## Cost and execution checks

Warm release CLI process medians in milliseconds, including startup, parsing
and diagnostics (stderr discarded). Two warm-ups per binary, then 30 pairs
alternating launch order on one logical CPU. These are local measurements,
not performance guarantees or production runtime costs.

| Model | #52 | New | #52 exact | New exact |
| --- | ---: | ---: | ---: | ---: |
| Corliss | 1.163 | 1.212 | 1.186 | 1.221 |
| Tiber | 9.994 | 10.371 | 10.342 | 10.716 |

Separately, private scratch adapters selected scenarios from the pinned Tiber
revision and ran real decisions against the local EventCore 3 workspace.
`RecordAdmissionLoss` passed its one example (one read, two history applications,
one commit). Moving the timestamp one second failed the original Then.
`ChangeMemberAccess` passed five examples (five reads, fourteen applications,
one commit and four typed refusals). Weakening the stale revision guard from
`!=` to `<` produced a commit instead of a refusal. Both decisions passed
again after restoring the copies. The sixth access example checks a viewer
mismatch at HTTP entry and was **not** run at the decision boundary. These
probes used synthetic trust and clock inputs, not live services or a production
store. They don't verify the design hints or all 148 scenarios.

For public regression examples, run `cargo test -p eventcore-check --features
experimental-teml --test availability --test source_cli --test admission`.
