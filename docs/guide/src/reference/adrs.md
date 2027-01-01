# Design decisions

EventCore records each significant design decision as an architecture decision
record (ADR): a Markdown file in the repository's
[`docs/adr/`](https://github.com/jwilger/eventcore/tree/main/docs/adr)
directory, indexed by the
[`README.md`](https://github.com/jwilger/eventcore/blob/main/docs/adr/README.md)
there. This page says how to read a record and which to read first. The
Concepts part, from
[Streams and consistency boundaries](../concepts/streams.md) on, describes the
design as it is; a record states the context, the decision, the alternatives
that were turned down, and the consequences, so read one when you want to know
why an API has the shape it has.

## How to read a record

Check the `Status` section at the top of a record before you rely on it.

| Status | Meaning |
| --- | --- |
| Proposed | A draft that is open for discussion |
| Accepted | In effect |
| Superseded | Replaced by a later record, which the status line names. Read it for history only |
| Deprecated | No longer recommended |

An accepted record is not always current in full. A later record can replace
part of it and say so in its own `Supersedes` or `Supersession` section; the
table below names those cases. A record also describes the design on the day
it was written, so an accepted record can name a type or module that was later
renamed or moved, as ADR-008 and ADR-013 do. When a record and this book
disagree about an API name, the source code decides.

The superseded records are ADR-016, 018, 019, and 020 (replaced by ADR-021),
ADR-023 (by ADR-026), ADR-024 (by ADR-027 and ADR-026), and ADR-0036 (by
ADR-0037). They do not describe the current design.

## Records to read first

Each record in this table has the status Accepted unless its row says
otherwise.

| Record | Decision |
| --- | --- |
| [ADR-001](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-001-multi-stream-atomicity.md) | A command's events are written to all of its streams in one backend transaction, or not at all |
| [ADR-007](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-007-optimistic-concurrency-control.md) | Conflicts are detected by comparing stream versions at append time, without locks |
| [ADR-008](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-008-command-executor-retry-logic.md) | `execute` reruns a command automatically when an append reports a version conflict. The [current retry policy](configuration.md#retrypolicy) caps exponential waits, not total execution time |
| [ADR-014](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-014-queue-based-stream-discovery.md) | A command can discover more streams from its state through `StreamResolver`, and `execute` reads them from a queue. The [current stream limit](../concepts/streams.md#discovering-streams-at-run-time) covers declared and discovered streams together. Supersedes ADR-009 |
| [ADR-0035](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0035-event-schema-evolution-via-enum-variants.md) | An incompatible change to an event adds a new enum variant; there is no upcasting |
| [ADR-021](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-021-poll-based-projector-trait.md) | Projectors poll the store for events |
| [ADR-027](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-027-projector-poll-and-retry-configuration.md) | Polling and event retry are configured separately for each projector |
| [ADR-0050](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0050-transactional-postgresql-projections.md) and [ADR-0051](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0051-lossless-global-projection-delivery.md) | `eventcore-postgres` offers an opt-in runner that commits a read-model change and its progress in one transaction, reading from a strict, lossless delivery sequence. For that runner they supersede parts of ADR-021, 026, 029, 030, and 0037, which still govern `run_projection` |
| [ADR-030](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-030-layered-crate-public-api.md) | Applications depend on `eventcore`; backend implementers depend on `eventcore-types` |
| [ADR-013](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-013-eventstore-contract-testing.md) and [ADR-015](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-015-testing-crate-scope.md) | Store semantics are enforced by a reusable contract test suite that every backend runs. ADR-015 supersedes the packaging guidance of ADR-013 and places the suite in `eventcore-testing` |
| [ADR-034](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-034-stable-releases-for-experimental-features.md) | Experimental features ship in stable releases behind `experimental-` feature flags |
| [ADR-0038](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0038-file-based-event-store-format.md) to [ADR-0046](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0046-git-integration-contract.md) | Nine records explain the file store's immutable transaction files, read-time ordering and git integration. [ADR-0053](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0053-explicit-file-store-decisions.md) amends 0038, 0041, 0042 and 0044: only writes can fork, [settlement](../how-to/file-store.md#merge-two-clones) requires an explicit decision and replica conflicts are advisory. The guide explains [when independent resolutions produce identical files](../how-to/file-store.md#when-two-clones-resolve-the-same-fork) |
| [ADR-0054](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0054-file-snapshot-prefixes.md) and [ADR-0055](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0055-file-delivery-prefixes.md) | A file command snapshot must match canonical stream history. A file projection checkpoint must match the visible local delivery history; [rebuild the model and checkpoint](../how-to/file-store.md#recover-a-file-projection) if they diverge |
| [ADR-033](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-033-experimental-runtime-coupled-model-checking.md) | Describes the modeling layer and the model check. Superseded in part by ADR-034, which replaces its distribution policy |
| [ADR-0052](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-0052-scenario-model-checking.md) | Describes scenario checking with `eventcore-check`. Status: Proposed, experimental |
