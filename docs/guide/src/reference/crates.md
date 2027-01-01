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
| An application | `eventcore` with the [features](#feature-flags) for the stores you use: `memory`, `fs`, `postgres` or `sqlite` |
| Tests for an application | The above, plus `eventcore-testing` as a dev-dependency |
| An event store backend | `eventcore-types`, plus `eventcore-testing` as a dev-dependency for the contract suite |
| Scenario checks (experimental) | `eventcore-check` as a dev-dependency |

Only `macros` is on by default. You can enable more than one store. For
example, to prototype in memory and save events to files, use:

```toml
[dependencies]
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["memory", "fs"] }
```

Import the stores with `use eventcore::memory::InMemoryEventStore;` and
`use eventcore::fs::FileEventStore;`. You can still depend on any backend
crate directly, for example to keep `eventcore-memory` in
[dev-dependencies](#versioning). The published 3.1.0 release lacks the
`memory` and `fs` features; on that release, use `eventcore-memory` and
`eventcore-fs` directly and import from `eventcore_memory` and `eventcore_fs`.

An application never depends on `eventcore-macros` directly: the `macros`
feature of `eventcore` re-exports the derives.

Import `eventcore::EventStore` to write a generic store bound or call
`read_stream` or `append_events` directly. The [facade](#exports-of-eventcore)
also exports the store errors and the values that configure
[`ProjectionConfig`](configuration.md#projectionconfig). If you added
`eventcore-types` for these imports in 3.1.0, you can drop that dependency
after upgrading unless you also name [backend types](#types-only-in-eventcore-types)
such as `EventReader`.

## Workspace crates

| Crate | Purpose | Direct dependents | Published |
| --- | --- | --- | --- |
| `eventcore` | Facade: `execute`, `run_projection`, retry policy, derives, and re-exports of the types an application names | Applications | Yes |
| `eventcore-types` | Shared vocabulary: the `EventStore`, `EventReader`, `CheckpointStore`, and `ProjectorCoordinator` traits and every type in their signatures | Backend implementers; applications in the cases above | Yes |
| `eventcore-macros` | Procedural macros: `Command`, `StreamIdentity` and the experimental modeling derives | Nobody directly; reached through `eventcore` | Yes |
| `eventcore-memory` | In-memory event store, checkpoint store, and projector coordinator. Needs no external service | Applications through the `memory` feature of `eventcore` or directly for tests | Yes |
| `eventcore-fs` | File-based event store that a `git` repository can version and merge | Applications, usually through the `fs` feature of `eventcore` | Yes |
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
| `eventcore` | `macros` | On | Re-exports the `Command` and `StreamIdentity` derives from `eventcore-macros` |
| `eventcore` | `memory` | Off | Adds the `eventcore::memory` module, a re-export of `eventcore-memory` |
| `eventcore` | `fs` | Off | Adds the `eventcore::fs` module, a re-export of `eventcore-fs` |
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

For [SQLite encryption](../how-to/sqlite.md#encrypt-the-database),
use `sqlite-encryption` instead of `sqlite`. `eventcore-check` compiles to
an empty library with its default features.

Features that begin with `experimental-` are outside the semantic versioning
guarantee. [What experimental means](../experimental/overview.md) explains
that policy. The docs.rs configuration on `main` enables `memory`, `fs`,
`postgres`, `sqlite` and `experimental-model-check` on `eventcore`,
`experimental-modeling` on `eventcore-macros` and `experimental-teml` on
`eventcore-check`. These are not the defaults for applications. SQLCipher
adds no API to document.

## Exports of `eventcore`

These are the application imports at the crate root in development after
3.1.0. No feature flag is needed unless shown.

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
| `Command`, `StreamIdentity` | Derive macros | `eventcore-macros` | `macros` |
| `StreamIdentity` | Trait | `eventcore` | |
| `CommandLogic` | Trait | `eventcore-types` | |
| `CommandStreams` | Trait | `eventcore-types` | |
| `CommandError` | Enum | `eventcore-types` | |
| `BusinessRuleMessage` | Struct | `eventcore-types` | |
| `StreamDeclarations` | Struct | `eventcore-types` | |
| `StreamDeclarationsError` | Enum | `eventcore-types` | |
| `StreamResolver` | Trait | `eventcore-types` | |
| `Event` | Trait | `eventcore-types` | |
| `NewEvents` | Struct | `eventcore-types` | |
| `EventStore` | Trait | `eventcore-types` | |
| `EventStoreError`, `Operation` | Enums | `eventcore-types` | |
| `StreamWrites`, `StreamWriteEntry`, `StreamVersion` | Structs | `eventcore-types` | |
| `StreamId`, `StreamPrefix`, `StreamPattern` | Structs | `eventcore-types` | |
| `StreamIdError`, `StreamPrefixError`, `StreamPatternError` | Enums | `eventcore-types` | |
| `StreamPosition` | Struct | `eventcore-types` | |
| `CommandStateSnapshot` | Struct | `eventcore-types` | |
| `CommandStateSnapshotId` | Struct | `eventcore-types` | |
| `CommandStateSnapshotIdError` | Enum | `eventcore-types` | |
| `CommandStateReplayCheckpoint` | Struct | `eventcore-types` | |
| `Projector` | Trait | `eventcore-types` | |
| `FailureContext` | Struct | `eventcore-types` | |
| `FailureStrategy` | Enum | `eventcore-types` | |
| `EventDecodeError` | Struct | `eventcore-types` | |
| `DecodeFailureStrategy` | Enum | `eventcore-types` | |
| `BatchSize`, `MaxConsecutiveFailures`, `MaxRetryAttempts` | Structs | `eventcore-types` | |
| `BackoffMultiplier`, `RetryCount` | Structs | `eventcore-types` | |
| `BackoffMultiplierError` | Enum | `eventcore-types` | |
| `AttemptNumber` | Struct | `eventcore-types` | |
| `DelayMilliseconds` | Struct | `eventcore-types` | |
| `EventStream`, `EventStreamSlice` | Structs | `eventcore-types` | |
| `collect_events` | Function | `eventcore-types` | |
| `memory` | Module | `eventcore-memory` | `memory` |
| `fs` | Module | `eventcore-fs` | `fs` |
| `postgres` | Module | `eventcore-postgres` | `postgres` |
| `sqlite` | Module | `eventcore-sqlite` | `sqlite` |
| `model` | Module | `eventcore` | `experimental-modeling` |
| `ModelInput`, `ModelCommand`, `ModelEvent`, `ModelState`, `ModelReadModel`, `ModelEffect`, `ModelOutput` | Derive macros | `eventcore-macros` | `experimental-modeling` |
| `mapping!` | Macro | `eventcore-macros` | `experimental-modeling` |

## Types only in `eventcore-types`

`eventcore` does not re-export these public items. Import them from
`eventcore_types`.

| Group | Items |
| --- | --- |
| Projection backend traits | `EventReader`, `CheckpointStore`, `ProjectorCoordinator` |
| Reading for projections | `EventFilter`, `EventPage`, `EventRead` |
| Retry limit | `MaxRetries` |

## PostgreSQL imports

For [transactional PostgreSQL projections](../how-to/postgres-transactional-projections.md),
import the following `eventcore-types` items from
`eventcore::postgres::projections` or `eventcore_postgres::projections`:

| Group | Items |
| --- | --- |
| Delivery | `DeliveryPosition`, `DeliverySourceId`, `DeliveryUpperBound`, `DeliveryIdentityError`, `EventTypeName`, `PersistedEventEnvelope`, `PersistedEventId` |
| Selection and source | `ProjectionSelection`, `ProjectionSelectionError`, `ProjectionSelectionId`, `ProjectionSource`, `ProjectionStreamFilter`, `ProjectorName` |

With the `postgres` feature, import `Pool`, `PgPool`, `Error`, `MigrateError`,
`Postgres` and `Transaction` from `eventcore::postgres`. If you depend on
`eventcore-postgres` directly, use `eventcore_postgres` instead. These are
SQLx's own types. You don't need a separate dependency to name them, but to
run queries such as `sqlx::query` against a pool or transaction, add `sqlx`
0.8 to match the backend. `Postgres` and `Transaction` remain available under
`projections` too.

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

Use the same version for every EventCore crate in your `Cargo.toml`. For the
development API described here, use one checkout rather than the published
3.1.0 crates. For example, with the repository in `../eventcore`:

```toml
[dependencies]
eventcore = { path = "../eventcore/eventcore", features = ["postgres"] }

[dev-dependencies]
eventcore-memory = { path = "../eventcore/eventcore-memory" }
eventcore-testing = { path = "../eventcore/eventcore-testing" }
```

## Rust version

Every crate declares Rust 1.95 as its minimum supported Rust version. CI
builds the workspace with all features on 1.95.0 and runs the test suite
on stable. The repository's `rust-toolchain.toml` selects `stable` for
development. Use at least 1.95 in your build image as well.
