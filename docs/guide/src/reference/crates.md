# Crates and feature flags

This page lists every crate in the development workspace after 3.1.0, who depends on
it, which Cargo features it defines, and what `eventcore` exports.
[Choose a backend](../how-to/choose-a-backend.md) explains how to pick a store,
and the [glossary](glossary.md) defines the terms used here.

## Which crates to depend on

EventCore splits its public API into two layers
([ADR-030](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-030-layered-crate-public-api.md)):
`eventcore` for applications and `eventcore-types` for backends.

| You are writing | Depend on |
| --- | --- |
| An application | `eventcore`, plus a store: `eventcore-memory`, `eventcore-fs`, or the `postgres` or `sqlite` feature of `eventcore` |
| Tests for an application | The above, plus `eventcore-testing` as a dev-dependency |
| An event store backend | `eventcore-types`, plus `eventcore-testing` as a dev-dependency for the contract suite |
| Scenario checks (experimental) | `eventcore-check` as a dev-dependency |

An application never depends on `eventcore-macros` directly: the `macros`
feature of `eventcore` re-exports the derives.

An application needs `eventcore-types` as a direct dependency when it names
one of the items listed under
[Types only in `eventcore-types`](#types-only-in-eventcore-types)
([#64]). The common cases are the `EventStore` trait in a generic function
signature, the same trait brought into scope to call `read_stream` or
`append_events` on a store, and the value types taken by the
[`ProjectionConfig`](configuration.md#projectionconfig) builder methods.

## Workspace crates

| Crate | Purpose | Direct dependents | Published |
| --- | --- | --- | --- |
| `eventcore` | Facade: `execute`, `run_projection`, retry policy, derives, and re-exports of the types an application names | Applications | Yes |
| `eventcore-types` | Shared vocabulary: the `EventStore`, `EventReader`, `CheckpointStore`, and `ProjectorCoordinator` traits and every type in their signatures | Backend implementers; applications in the cases above | Yes |
| `eventcore-macros` | Procedural macros: `#[derive(Command)]` and the experimental modeling derives | Nobody directly; reached through `eventcore` | Yes |
| `eventcore-memory` | In-memory event store, checkpoint store, and projector coordinator. Needs no external service | Applications, for tests and development | Yes |
| `eventcore-fs` | File-based event store that a `git` repository can version and merge | Applications | Yes |
| `eventcore-postgres` | PostgreSQL event store, checkpoint store, advisory-lock coordinator, and transactional projection runner | Applications, usually through the `postgres` feature of `eventcore` | Yes |
| `eventcore-sqlite` | SQLite event store, checkpoint store, and [projector coordination](../how-to/sqlite.md#projector-leadership) by file lock or in memory, with optional SQLCipher encryption | Applications, usually through the `sqlite` feature of `eventcore` | Yes |
| `eventcore-testing` | Backend contract suites, a chaos store, a deterministic conflict store, an event collector, and a Given/When/Then scenario helper | Applications and backend implementers, as a dev-dependency | Yes |
| `eventcore-check` | Experimental scenario checker: a library and the `eventcore-check` command-line tool | Applications, as a dev-dependency or installed binary | Yes |
| `eventcore-examples` | Integration tests and the compiled examples this book includes. The library target is empty | Nobody | Yes |

The backend crates depend only on `eventcore-types`. `eventcore-testing`
depends on `eventcore`, `eventcore-memory`, and `eventcore-types`. The
workspace also holds four unpublished crates that no application depends on:
`eventcore-demo`, `eventcore-bench`, `eventcore-stress`, and a model check
test fixture.

## Feature flags

A crate that does not appear in this table defines no features.

| Crate | Feature | Default | Effect |
| --- | --- | --- | --- |
| `eventcore` | `macros` | On | Re-exports `#[derive(Command)]` from `eventcore-macros` |
| `eventcore` | `postgres` | Off | Adds the `eventcore::postgres` module, a re-export of `eventcore-postgres` |
| `eventcore` | `sqlite` | Off | Adds the `eventcore::sqlite` module, a re-export of `eventcore-sqlite` with its default features |
| `eventcore` | `sqlite-encryption` | Off | Enables `sqlite` and `eventcore-sqlite/encryption` for encryption at rest |
| `eventcore` | `experimental-modeling` | Off | Adds the `eventcore::model` module, the modeling derives, and `mapping!`. Enables `macros` |
| `eventcore` | `experimental-model-check` | Off | Adds the model check. Enables `experimental-modeling` |
| `eventcore-macros` | `experimental-modeling` | Off | Compiles the modeling derives. Set it through `eventcore` |
| `eventcore-sqlite` | `bundled` | On | Compiles SQLite from source instead of linking a system library |
| `eventcore-sqlite` | `encryption` | Off | Compiles SQLCipher with a vendored OpenSSL for use with `SqliteConfig::encryption_key` |
| `eventcore-check` | `experimental-check` | Off | Compiles the library API: `Application`, `Binding`, `Scope`, and the `probe` module |
| `eventcore-check` | `experimental-teml` | Off | Adds the `teml` module and the `eventcore-check` binary. Enables `experimental-check` |

`eventcore` has no feature for `eventcore-fs` or `eventcore-memory`; add those
crates as direct dependencies. For [SQLite encryption](../how-to/sqlite.md#encrypt-the-database),
use `sqlite-encryption` instead of `sqlite`. `eventcore-check` compiles to
an empty library with its default features.

Features that begin with `experimental-` are outside the semantic versioning
guarantee, and docs.rs does not render the API they gate ([#100]).
[What experimental means](../experimental/overview.md) explains the policy.

## Exports of `eventcore`

The crate root of `eventcore` exports these items and no others.

| Item | Kind | Defined in | Requires feature |
| --- | --- | --- | --- |
| `execute` | Function | `eventcore` | |
| `ExecutionResponse` | Struct | `eventcore` | |
| `RetryPolicy` | Struct | `eventcore` | |
| `BackoffStrategy` | Enum | `eventcore` | |
| `MetricsHook` | Trait | `eventcore` | |
| `RetryContext` | Struct | `eventcore` | |
| `COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD` | Constant | `eventcore` | |
| `run_projection` | Function | `eventcore` | Deprecated on PostgreSQL only; [move to the transactional runner](../how-to/postgres-transactional-projections.md#move-from-run_projection) |
| `ProjectionConfig` | Struct | `eventcore` | |
| `ProjectionError` | Enum | `eventcore` | |
| `require!` | Macro | `eventcore` | |
| `Command` | Derive macro | `eventcore-macros` | `macros` |
| `CommandLogic` | Trait | `eventcore-types` | |
| `CommandStreams` | Trait | `eventcore-types` | |
| `CommandError` | Enum | `eventcore-types` | |
| `StreamDeclarations` | Struct | `eventcore-types` | |
| `StreamResolver` | Trait | `eventcore-types` | |
| `Event` | Trait | `eventcore-types` | |
| `NewEvents` | Struct | `eventcore-types` | |
| `StreamId` | Struct | `eventcore-types` | |
| `StreamPosition` | Struct | `eventcore-types` | |
| `CommandStateSnapshot` | Struct | `eventcore-types` | |
| `CommandStateSnapshotId` | Struct | `eventcore-types` | |
| `CommandStateReplayCheckpoint` | Struct | `eventcore-types` | |
| `Projector` | Trait | `eventcore-types` | |
| `FailureContext` | Struct | `eventcore-types` | |
| `FailureStrategy` | Enum | `eventcore-types` | |
| `AttemptNumber` | Struct | `eventcore-types` | |
| `DelayMilliseconds` | Struct | `eventcore-types` | |
| `EventStream` | Struct | `eventcore-types` | |
| `collect_events` | Function | `eventcore-types` | |
| `postgres` | Module | `eventcore-postgres` | `postgres` |
| `sqlite` | Module | `eventcore-sqlite` | `sqlite` |
| `model` | Module | `eventcore` | `experimental-modeling` |
| `ModelInput`, `ModelCommand`, `ModelEvent`, `ModelState`, `ModelReadModel`, `ModelEffect`, `ModelOutput`, `StreamIdentity` | Derive macros | `eventcore-macros` | `experimental-modeling` |
| `mapping!` | Macro | `eventcore-macros` | `experimental-modeling` |

## Types only in `eventcore-types`

`eventcore` does not re-export these public items. Import them from
`eventcore_types`.

| Group | Items |
| --- | --- |
| Store traits | `EventStore`, `EventReader`, `CheckpointStore`, `ProjectorCoordinator` |
| Store errors | `EventStoreError`, `Operation`, `StreamDeclarationsError` |
| Writes and versions | `StreamWrites`, `StreamWriteEntry`, `StreamVersion`, `EventStreamSlice` |
| Reading for projections | `EventFilter`, `EventPage`, `BatchSize`, `StreamPattern`, `StreamPrefix` |
| Projection retry values | `MaxRetries`, `MaxRetryAttempts`, `MaxConsecutiveFailures`, `BackoffMultiplier`, `RetryCount` |
| Projection delivery | `DeliveryPosition`, `DeliverySourceId`, `DeliveryUpperBound`, `DeliveryIdentityError`, `EventTypeName`, `PersistedEventEnvelope`, `PersistedEventId`, `ProjectionSelection`, `ProjectionSelectionError`, `ProjectionSelectionId`, `ProjectionSource`, `ProjectionStreamFilter`, `ProjectorName` |
| Business rule text | `BusinessRuleMessage` |

`eventcore_postgres::projections` re-exports the projection delivery types, so
code that uses
[transactional PostgreSQL projections](../how-to/postgres-transactional-projections.md)
can import them from `eventcore::postgres::projections`.

The error types returned by `StreamId::try_new`, `StreamPrefix::try_new`,
`StreamPattern::try_new`, `CommandStateSnapshotId::try_new`, and
`BackoffMultiplier::try_new` are exported by no crate, so code cannot name
them ([#75]).

## Modules of `eventcore-testing`

| Module | Main items | Use |
| --- | --- | --- |
| `contract` | `backend_contract_tests!` | Run the event store contract suite against a backend |
| `projection_contract` | `transactional_projection_contract` and related functions | Run the transactional projection contract against a backend |
| `chaos` | `ChaosEventStore`, `ChaosConfig`, `ChaosEventStoreExt` | Fail command-store operations at random or inject version conflicts on registered streams |
| `deterministic` | `DeterministicConflictStore` | Reject a fixed number of appends that register at least one stream |
| `event_collector` | `EventCollector` | Collect events through a projector for assertions |
| `scenario` | `TestScenario`, `ScenarioResult` | Write Given/When/Then tests for commands |

[Testing](../tutorial/07-testing.md) and
[Test for conflicts and failures](../how-to/testing-failures.md) show these in
use.

## Versioning

Every crate inherits one version number from the workspace manifest, so all
published crates carry the same version, and a change that requires a minor or
major bump in one crate bumps all of them.
[ADR-025](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-025-release-management-and-versioning-policy.md)
records the decision, and
[`docs/RELEASE_PROCESS.md`](https://github.com/jwilger/eventcore/blob/main/docs/RELEASE_PROCESS.md)
describes the release automation.

Use the same version for every EventCore crate in your `Cargo.toml`:

```toml
[dependencies]
eventcore = { version = "3.1", features = ["postgres"] }

[dev-dependencies]
eventcore-memory = "3.1"
eventcore-testing = "3.1"
```

## Rust version

An application that depends on `eventcore` needs Rust 1.88 or later: the 2024
edition needs Rust 1.85, and `eventcore`, `eventcore-macros`, `eventcore-fs`,
and `eventcore-check` use let-chains, which need Rust 1.88. No manifest
declares `rust-version`, a known defect ([#109]), so an older toolchain fails
with a syntax error inside `eventcore` where Cargo would otherwise report the
required version. The repository's `rust-toolchain.toml` selects the `stable`
channel without pinning a release, so only the stable compiler current at each
release is tested.

[#64]: https://github.com/jwilger/eventcore/issues/64
[#75]: https://github.com/jwilger/eventcore/issues/75
[#100]: https://github.com/jwilger/eventcore/issues/100
[#109]: https://github.com/jwilger/eventcore/issues/109
