# Configuration and defaults

This page lists every configuration type, tunable value, public constant and
environment variable in development after 3.1.0, with its default and the values it
accepts. [Concurrency and retries](../concepts/concurrency.md) and
[Projections](../concepts/projections.md) explain what the values mean.

Where a doc comment in the source disagrees with the code, this page describes
the code. An issue number in a row marks a tracked defect that affects it.

## Command execution

### `RetryPolicy`

[`RetryPolicy`](https://docs.rs/eventcore/3.1.0/eventcore/struct.RetryPolicy.html)
is the third argument to `execute`. `RetryPolicy::new()` and
`RetryPolicy::default()` produce the same value.

| Setting | Method | Default | Valid values |
| --- | --- | --- | --- |
| Maximum retries | `max_retries(u32)` | 4 | Any. `0` disables retries |
| Distinct streams per attempt | `max_streams(usize)` | 1,024 | Any. `0` allows no streams |
| Backoff strategy | `backoff_strategy(BackoffStrategy)` | `Exponential { base_ms: DelayMilliseconds::new(10) }` | Either variant |
| Jitter for fixed delays | `fixed_jitter(bool)` | `false` | `true` varies each fixed delay by ±20% |
| Maximum exponential delay after jitter | `max_delay(DelayMilliseconds)` | 5,000 ms | Any. `0` removes the wait, not the retries |
| Metrics hook | `with_metrics_hook(impl MetricsHook)` | None | Any [`MetricsHook`](https://docs.rs/eventcore/3.1.0/eventcore/trait.MetricsHook.html) |

The default policy makes at most five attempts: one plus four retries.
EventCore retries only when an append reports a version conflict. The same
policy applies to empty appends, whether the command emitted no events or
`handle` returned an error after the command read multiple distinct streams.
When the retries run out, `execute` returns `CommandError::ConcurrencyError`
carrying the `max_retries` value. On success `ExecutionResponse::attempts()`
counts the initial attempt too, saturating at `u32::MAX`.

`max_streams` counts declared and [dynamically discovered](../concepts/streams.md#discovering-streams-at-run-time)
streams together, once per distinct ID, even with snapshots. Exceeding it
returns `CommandError::ValidationError` naming the limit and first excess
stream. `execute` does not call `handle` on partial state, write or retry.

**Upgrading from 3.1.0:** Check commands that can touch more than 1,024
streams in one attempt and policies that rely on exponential waits longer
than five seconds. Set explicit limits if the defaults are too low.

### `BackoffStrategy`

Both fields of
[`BackoffStrategy`](https://docs.rs/eventcore/3.1.0/eventcore/enum.BackoffStrategy.html)
are `DelayMilliseconds`, built with `DelayMilliseconds::new(u64)` and
re-exported by `eventcore`.

| Variant | Field | Base calculation for retry *n* (first retry is *n* = 1) | Adjustment |
| --- | --- | --- | --- |
| `Fixed` | `delay_ms: DelayMilliseconds` | `delay_ms` | None unless `fixed_jitter(true)` draws a fresh factor from 0.8 to 1.2 |
| `Exponential` | `base_ms: DelayMilliseconds` | `base_ms` × 2<sup>*n* − 1</sup> | Multiply by a random factor from 0.8 to 1.2, then cap at `max_delay` |

With the default policy the four delays are 10, 20, 40 and 80 milliseconds
before jitter. `max_delay` applies to each exponential wait, not to their
sum. It has no effect on `Fixed`, with or without jitter. Jittered waits
truncate to whole milliseconds and saturate at `u64::MAX`. A fixed delay
of zero stays zero.

### `COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD`

| Constant | Type | Value |
| --- | --- | --- |
| [`eventcore::COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD`](https://docs.rs/eventcore/3.1.0/eventcore/constant.COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD.html) | `usize` | 100 |

This fixed threshold counts events across all streams in a full replay,
including a [replay after a snapshot fails to decode](../concepts/snapshots.md#when-a-snapshot-cannot-be-decoded).
Catching up a usable snapshot takes only one new event to trigger a save.

## Polling projections

### `ProjectionConfig`

`ProjectionConfig` is the third argument to `run_projection`. The
[3.1.0 API](https://docs.rs/eventcore/3.1.0/eventcore/struct.ProjectionConfig.html)
predates `from_beginning()` and the polling changes below.

| Setting | Method | Default | Valid values | Behavior |
| --- | --- | --- | --- | --- |
| Batch mode | None | On | | `run_projection` drains pages without sleeping between them and returns `Ok` on the first empty page. Sustained writes can keep it running |
| Continuous mode | `continuous()` | Off | Calling it selects continuous mode | `run_projection` polls until an error stops it. There is no stop signal: drop or abort the future |
| Starting position | `from_beginning()` | Resume | Calling it skips the checkpoint load for this run | Start before the first event under ordinary leadership. Does not delete the checkpoint or clear the model |
| Poll interval | `poll_interval(Duration)` | 100 ms | Any; zero means no wait | Continuous only: wait after 1–999 selected events. Read again immediately after a full page of 1,000 |
| Empty-poll backoff | `empty_poll_backoff(Duration)` | 1 s | Any; zero means no wait | Continuous only: wait after an empty page **instead of** `poll_interval` |
| Poll-failure backoff | `poll_failure_backoff(Duration)` | 100 ms | Any | Sleep before retrying a read or a checkpoint save |
| Consecutive poll failures | `max_consecutive_poll_failures(MaxConsecutiveFailures)` | 5 | 1 or more | Each page read and each checkpoint save has its own retry limit. With 5 retries, the sixth consecutive failure ends the run |
| Event retries | `event_retry_max_attempts(MaxRetryAttempts)` | 3 | Any | Retries after the first failed apply when the projector returns `FailureStrategy::Retry`. With 3, an event is applied at most four times |
| Event retry delay | `event_retry_delay(Duration)` | 100 ms | Any; truncated to whole milliseconds | Delay before the first retry |
| Event retry multiplier | `event_retry_backoff_multiplier(BackoffMultiplier)` | 2.0 | Finite and at least 1.0 | Delay before retry *n* is the event retry delay × multiplier<sup>*n* − 1</sup> |
| Event retry maximum delay | `event_retry_max_delay(Duration)` | 5 s | Any | Upper bound on every retry delay |

**Upgrading from 3.1.0:** continuous runs no longer pause after full pages.
The default empty-page wait rose from 50 ms to 1 second, as specified in
[ADR-027](https://github.com/jwilger/eventcore/blob/main/docs/adr/ADR-027-projector-poll-and-retry-configuration.md).
Set `empty_poll_backoff` explicitly if you need a shorter idle wait.

For a [rebuild](../how-to/projections-in-production.md#rebuild-in-place),
isolate and empty the read model before using `from_beginning()`. Saves still
replace the checkpoint under the guard after each successful apply or explicit
skip. An empty first page or a failure before the first save leaves the old
position intact. Keep the flag set until the rebuild succeeds and saves
progress; use it on every restart with a fresh in-memory model and a durable
store.

Event retry exponents and poll failure logging now work across the full `u32`
retry range. As before, the runner takes whole milliseconds from the base,
truncates the scaled result to whole milliseconds and then caps it. A zero
base stays zero regardless of the multiplier or retry count.

Import `MaxConsecutiveFailures`, `MaxRetryAttempts` and `BackoffMultiplier`
from `eventcore` for the setters above. `FailureContext::retry_count` uses
`eventcore::RetryCount`, not `MaxRetryAttempts`.

### Fixed values in `run_projection`

None of these can be configured.

| Fixed value | Setting |
| --- | --- |
| Page size | 1,000 events |
| Event filter | Events matching `Event::event_type_name()` or any of `Event::PREVIOUS_EVENT_TYPE_NAMES` (empty by default) |
| Leadership acquisition | One attempt. Confirmed contention returns `ProjectionError::LeadershipBusy`; other acquisition errors return `ProjectionError::CoordinationFailed` |
| Leadership check | After each read, checkpoint operation or sleep, before resuming. Failure returns `ProjectionError::LeadershipLost` without retrying |
| Checkpoint save failure | While leadership holds, retry the same position without reapplying or moving on. Exhaustion returns `ProjectionError::Failed` |
| Checkpoint saves | After each applied or explicitly skipped event, even with `from_beginning()` |

### Value types

`eventcore-types` defines these types. The last column shows the
[development exports](crates.md#exports-of-eventcore) after 3.1.0. `new`
accepts every value of the inner type, and `try_new` returns an error for an
invalid one.

| Type | Inner type | Constructor | Valid values | Re-exported by `eventcore` |
| --- | --- | --- | --- | --- |
| `BatchSize` | `usize` | `new` | Any | Yes |
| `MaxRetries` | `u32` | `new` | Any | No |
| `MaxRetryAttempts` | `u32` | `new` | Any | Yes |
| `MaxConsecutiveFailures` | `NonZeroU32` | `new` | 1 or more | Yes |
| `BackoffMultiplier` | `f64` | `try_new` | Finite and at least 1.0 | Yes |
| `RetryCount` | `u32` | `new` | Any | Yes |
| `StreamVersion` | `usize` | `new` | Any | Yes |
| `DelayMilliseconds` | `u64` | `new` | Any | Yes |
| `AttemptNumber` | `NonZeroU32` | `new` | 1 or more | Yes |
| `StreamPosition` | `Uuid` | `new` | Any | Yes |
| `DeliveryPosition` | `NonZeroU64` | `new` | 1 or more | By `eventcore_postgres::projections` |
| `PersistedEventId` | `Uuid` | `new` | Any | By `eventcore_postgres::projections` |

`BackoffMultiplier::try_new` returns `eventcore::BackoffMultiplierError`
on failure. `BatchSize` configures the PostgreSQL transactional runner,
not the fixed page size in `run_projection`.

### Identifier types

Every constructor trims leading and trailing whitespace first, so `" a "`
equals `"a"` and a whitespace-only string is rejected as empty.

| Type | Constructor | Valid values | Re-exported by `eventcore` |
| --- | --- | --- | --- |
| `StreamId` | `try_new` | Not empty, at most 255 characters, none of `*`, `?`, `[`, `]` | Yes |
| `StreamPrefix` | `try_new` | Same as `StreamId`. `EventFilter::prefix` matches literally and case-sensitively, including `_` and `%` | Yes |
| `StreamPattern` | `try_new` | Not empty, at most 255 characters, a valid glob pattern | Yes |
| `CommandStateSnapshotId` | `try_new` | Not empty, at most 255 characters | Yes |
| `ProjectorName`, `DeliverySourceId`, `ProjectionSelectionId`, `EventTypeName` | `try_new` | Not empty. No length limit | By `eventcore_postgres::projections` |

Import the first four [constructor errors](errors.md#constructor-errors-of-value-types)
from `eventcore` or `eventcore_types`: `StreamIdError`, `StreamPrefixError`,
`StreamPatternError` and `CommandStateSnapshotIdError`, respectively. The
constructors in the last row return `DeliveryIdentityError`.

## PostgreSQL

### `PostgresConfig`

[`PostgresConfig`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/struct.PostgresConfig.html)
has public fields and implements `Default`.

| Field | Type | Default | Valid values |
| --- | --- | --- | --- |
| `max_connections` | `MaxConnections`, built with `MaxConnections::new(NonZeroU32)` | 10 | 1 or more |
| `acquire_timeout` | `Duration` | 30 s | Any |
| `idle_timeout` | `Duration` | 600 s | Any |

No PostgreSQL constructor runs migrations. Put the target schema first in
`search_path` for both migration and application connections.

| Type | `new(url)` | `with_config(url, config)` | `from_pool(pool)` | Explicit schema setup |
| --- | --- | --- | --- | --- |
| `PostgresEventStore` | Defaults | Yes | Ignores `PostgresConfig` | `try_migrate` or `migrate` |
| `PostgresCheckpointStore` | Defaults | Yes | Ignores `PostgresConfig` | `try_migrate` or `migrate` runs the same full set of event-store migrations |
| `PostgresProjectorCoordinator` | Defaults | Yes | Ignores `PostgresConfig` | Needs none |
| `PostgresProjectionSource` | Defaults; also takes a `DeliverySourceId` | Yes; also takes a `DeliverySourceId` | Ignores `PostgresConfig` | `migrate` after the event-store migrations |
| `PostgresProjectionStore` | Defaults | Not available | Ignores `PostgresConfig` | `migrate` |

Each `from_pool` takes a `PgPool`, the SQLx alias for `Pool<Postgres>`.
Import these types from `eventcore::postgres` or `eventcore_postgres`.
[Running your own queries](crates.md#postgresql-imports) still requires a
direct dependency on SQLx 0.8.

See [upgrading from 3.1.0](../how-to/postgres.md#upgrade-a-310-database) for the
ledger change and the removal of automatic checkpoint migrations. On current
schemas, startup checks need `USAGE` on the schema and `SELECT` on the
relevant [event-store](../how-to/postgres.md#give-the-application-a-restricted-role)
or [projection](../how-to/postgres-transactional-projections.md#the-two-sides)
ledger, not `CREATE`.

Of the nine embedded event-store migrations, only 1 through 7 can be
adopted from the legacy SQLx ledger. Migration 8 blocks `TRUNCATE`. After
migration 9, keep only `SELECT` and `INSERT` on `eventcore_events` for the
application role. Revoke `UPDATE`, `DELETE` and `TRUNCATE` on that table,
not the separate grants for checkpoints, snapshots or projection delivery.

For [projector leadership](../how-to/postgres.md#projector-leadership),
connect directly or use session pooling, never transaction pooling. The
legacy coordinators, transactional runner and resets lock the same projector
name only within one database. For transactional operations that database
is the destination (`PostgresProjectionStore`), not necessarily the source.

### `PostgresProjectionConfig`

[`PostgresProjectionConfig::new(selection)`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/struct.PostgresProjectionConfig.html)
configures `run_transactional_projection`. The two `with_` methods that
validate return a `ProjectionConfigurationError` for an invalid value.

| Setting | Method | Default | Valid values |
| --- | --- | --- | --- |
| Selection | `new(ProjectionSelection)` | Required | A `ProjectionSelection` |
| Mode | `continuous(CancellationToken)` | `PostgresProjectionMode::Batch`: catch up and return | `continuous` selects `PostgresProjectionMode::Continuous` |
| Batch size | `with_batch_size(BatchSize)` | 100 | 1 or more. `0` returns `ZeroBatchSize` |
| Retry policy | `with_retry_policy(ProjectionRetryPolicy)` | See the next table | |
| Continuous poll interval | `with_continuous_poll_interval(Duration)` | 1 s | Greater than zero. Zero returns `ZeroContinuousPollInterval` |
| Retry sleeper | `with_retry_sleeper(impl ProjectionRetrySleeper)` | `TokioProjectionRetrySleeper` | Any implementation; replace it to control time in tests |
| Poll sleeper | `with_poll_sleeper(impl ProjectionPollSleeper)` | `TokioProjectionPollSleeper` | Any implementation |

`PostgresProjectionMode` is `#[non_exhaustive]`. In continuous mode the runner
checks the token between envelopes and between pages. Cancellation interrupts
poll and retry waits, not in-flight SQL or after-commit actions.
[The cancelled outcome](../how-to/postgres-transactional-projections.md#run-continuously)
counts only committed applications and skips.

Import `BatchSize`, `StreamPrefix` and `StreamPattern` from `eventcore` and
the selection types from `eventcore::postgres::projections`.
`ProjectionSelection::try_new(id, stream_filter, event_types)` takes a
`ProjectionSelectionId`, a `ProjectionStreamFilter` (`All`, `Prefix(StreamPrefix)`
or `Pattern(StreamPattern)`) and at least one `EventTypeName`, with no
duplicates.

### `ProjectionRetryPolicy`

[`ProjectionRetryPolicy::new(max_retries, initial_delay, multiplier, maximum_delay)`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/struct.ProjectionRetryPolicy.html)
returns a `ProjectionConfigurationError` for invalid arguments.

| Argument | Type | Default in `PostgresProjectionConfig` | Valid values |
| --- | --- | --- | --- |
| `max_retries` | `u32` | 0 | Less than `u32::MAX`. `u32::MAX` returns `TooManyRetries` |
| `initial_delay` | `Duration` | 100 ms | Any |
| `multiplier` | `f64` | 2.0 | Finite and 1.0 or more. Otherwise `InvalidRetryMultiplier` |
| `maximum_delay` | `Duration` | 30 s | Any |

`max_retries` counts retries **after** the first attempt. `on_error` (failed
`apply`) and `on_commit_error` (definitive rejection of the event's `COMMIT`)
share that limit for each event. Either hook must request `Retry` for a retry
to happen. With the default of zero, the first such request returns
`RetryExhausted { attempts: 1, .. }` without sleeping or trying again.

The delay before retry *n* is `initial_delay` × `multiplier`<sup>*n* − 1</sup>,
capped at `maximum_delay`. Switching hooks does not restart the delay sequence.
An unknown commit outcome never triggers a retry. See
[how to choose a failure decision](../how-to/postgres-transactional-projections.md#decide-what-happens-when-an-event-fails).

## SQLite

### `SqliteConfig`

[`SqliteConfig`](https://docs.rs/eventcore-sqlite/3.1.0/eventcore_sqlite/struct.SqliteConfig.html)
has public fields and no `Default`. `SqliteEventStore::new(config)` and
`SqliteCheckpointStore::new(config)` accept it. Both types also have
`in_memory()` and `from_connection(rusqlite::Connection)`, which take no
configuration.

| Field | Type | Default | Valid values |
| --- | --- | --- | --- |
| `path` | `PathBuf` | Required | The database file's path |
| `encryption_key` | `Option<String>` | Required | `None` for a plain database, or a SQLCipher key. With a key, both store constructors return `ConnectionFailed` if SQLCipher is unavailable. Enable `sqlite-encryption` on `eventcore` |

| Fixed value | Setting |
| --- | --- |
| Journal mode | Write-ahead log, set by `new` and `in_memory` |
| Append transaction | [`BEGIN IMMEDIATE`](../how-to/sqlite.md#how-writers-share-a-file) before checking versions for writes; a deferred read transaction suffices for empty validation |
| Stream reads | [`read_stream` and `read_stream_after`](../how-to/sqlite.md#read-a-stream-without-holding-the-connection) fix the last version in the first query and fetch at most 64 rows per page on demand, releasing the connection before yielding |
| Schema creation | Not automatic. Call `SqliteEventStore::migrate` even on a 3.1.0 file to install the [append-only triggers](../how-to/sqlite.md#protect-stored-events) |
| Projector coordination | For a file, `SqliteEventStore` uses one [advisory lock](../how-to/sqlite.md#projector-leadership) per name in `<canonical database path>.eventcore-locks`, shared across processes on one machine. Private in-memory and temporary stores coordinate only within one store value |
| Standalone coordinator | `SqliteProjectorCoordinator::new()` and its clones share a set in memory, independent of the store and of other calls to `new` |

## File store

### `FsConfig`

[`FsConfig::new(root)`](https://docs.rs/eventcore-fs/3.1.0/eventcore_fs/struct.FsConfig.html)
configures `FileEventStore::open_with_config`. `FileEventStore::open(root)`
uses the defaults. `FileCheckpointStore::open_with_config` takes the same
configuration but uses only the root and flush policy. Its `open(root)`
defaults to `Full` independently. `Full` flushes transaction files, snapshots,
ingestion order and checkpoints as well as their containing directories.
`Full` requires directory sync on Unix. If unavailable, including on Windows,
opening either store fails rather than falling back to `None`.

| Setting | Method | Default | Valid values |
| --- | --- | --- | --- |
| Root directory | `new` | Required | A directory path. Created if absent |
| Fsync policy | `with_fsync(FsyncPolicy)` | `FsyncPolicy::Full` | `Full`, or `None` to skip syncing to disk |
| Replica identity for ordinary appends | `with_replica_id(Uuid)` | Generated and recorded in `<root>/.eventcore/replica_id` | Any `Uuid`. An explicit value is used as given |

[Fork resolutions](../how-to/file-store.md#when-two-clones-resolve-the-same-fork)
use a synthetic replica ID and timestamp, independent of this setting and the
local clock. There is no stream selector for `FileEventStore::reconcile`.

A generated replica identity is regenerated when the fingerprint in
`<root>/.eventcore/replica_fingerprint` no longer matches. The fingerprint is
the machine id, the canonical path of the root and the inode of
`<root>/.git`, so moving or copying the directory on one machine also
regenerates it. The machine id is the content of `/etc/machine-id` or
`/var/lib/dbus/machine-id`; where neither exists it is the `HOSTNAME`
environment variable or the literal `unknown`. On non-Unix platforms the inode
part is always `none`.

Give independent writers distinct IDs. An explicit `with_replica_id` bypasses
fingerprint-based selection. If `StoreStatus::replica_conflicts()` reports
concurrent writes under one ID, check for shared configuration or a copied
`.eventcore/` directory. [Branches in one clone](../how-to/file-store.md#replica-identity-and-copied-directories)
can also produce this warning; it does not affect `is_clean()`.

| Fixed location | Path | Committed to git |
| --- | --- | --- |
| Transactions, including fork decisions with no events | `<root>/events` | Yes |
| Transactions being written | `<root>/tmp` | No |
| Local ingestion order used by checkpoints | `<root>/index` | No |
| Command-state snapshots, replica identity and fingerprint | `<root>/.eventcore` | No |
| Checkpoints, used by `FileCheckpointStore::open(root)` | `<root>/checkpoints` | No |
| Projector locks, used by `FileProjectorCoordinator::open(root)` | `<root>/locks` | No |
| Store lock | `<root>/.lock` | No |
| Generated on first open, if absent | `<root>/.gitignore`, `<root>/.gitattributes` | Yes |

Keep the local ingestion log with your checkpoints. Losing it can change
which events a position covers. The reader rejects mismatched checkpoints
and sequence-only positions from 3.1.0. See [Recover a file projection](../how-to/file-store.md#recover-a-file-projection).

## Test stores

### `ChaosConfig`

[`ChaosConfig`](https://docs.rs/eventcore-testing/3.1.0/eventcore_testing/chaos/struct.ChaosConfig.html)
configures `ChaosEventStore` in `eventcore-testing`, through
`ChaosEventStore::new(store, config)` or `store.with_chaos(config)`.

| Setting | Method | Default | Valid values |
| --- | --- | --- | --- |
| Seed | `ChaosConfig::deterministic()` | Random (`ChaosConfig::default()`) | `deterministic()` fixes the seed at `0` |
| Store failure probability | `with_failure_probability(f32)` | 0.0 | Any `f32`, adjusted as below |
| Version conflict probability | `with_version_conflict_probability(f32)` | 0.0 | Any `f32`, adjusted as below |

Both setters map `NaN` to 0.0 and clamp all other inputs to 0.0 through
1.0, including negative infinity to 0.0 and positive infinity to 1.0.
To reject invalid input instead, use `FailureProbability::try_new` or
`VersionConflictProbability::try_new`. Both require a finite `f32` in the
inclusive range 0.0 to 1.0.

**Upgrading from 3.1.0:** If you match `FailureProbabilityError` or
`VersionConflictProbabilityError` exhaustively, add an arm for `FiniteViolated`.
The constructors now return it for NaN and both infinities.

The failure probability applies to all five `EventStore` methods: `read_stream`,
`read_stream_after`, `append_events`, `load_command_state_snapshot` and
`save_command_state_snapshot`. A version conflict takes precedence over a
store failure on the same append.

### Conflict injection

`DeterministicConflictStore::new(store, conflict_count)` rejects the next
`conflict_count` (`u32`) appends with at least one registered stream.
`ChaosEventStore` uses its conflict probability on those same appends.
Validation-only appends qualify. An append with no registrations neither
triggers an injected conflict nor reduces the number left to inject.

**Upgrading from 3.1.0:** Replace assertions on placeholder stream IDs and
fixed versions. Both wrappers now report the first registered stream, its
expected version and a synthetic actual version one higher, wrapping to zero
at `usize::MAX`. Both forward tail reads and command-state snapshots, so
recheck seeded chaos tests: the sequence of calls can change. Use `inner()`
to inspect the backend directly. Neither wrapper injects faults into
[projection operations](../how-to/testing-failures.md#set-up).

### Contract suite constants

Both are used by the transactional projection contract fixtures.

| Constant | Type | Value |
| --- | --- | --- |
| `eventcore_testing::RESET_CALLBACK_FAILURE_SENTINEL` | `&str` | `"fixture reset callback failed after mutation"` |
| `eventcore_testing::AFTER_COMMIT_FAILURE_SENTINEL` | `&str` | `"fixture after-commit sentinel"` |

## Environment variables

Connection strings, paths and policies are passed as arguments. The only
environment variable a library crate reads for configuration is the fallback
in the first row.

| Variable | Read by | Purpose | Default |
| --- | --- | --- | --- |
| `HOSTNAME` | `eventcore-fs` | Input to the replica fingerprint when neither machine-id file can be read | `unknown` |
| `DATABASE_URL` | `eventcore-demo` | PostgreSQL connection string for the demonstration application | `postgres://postgres:postgres@localhost:5433/postgres` |
| `POSTGRES_HOST` | Workspace tests, benchmarks and `eventcore-stress` | PostgreSQL host | `localhost` |
| `POSTGRES_PORT` | Workspace tests, benchmarks, `eventcore-stress` and `docker-compose.yml` | PostgreSQL port | `5433` |
| `POSTGRES_USER` | `eventcore-stress` | PostgreSQL user | `postgres` |
| `POSTGRES_PASSWORD` | `eventcore-stress` | PostgreSQL password | `postgres` |
| `POSTGRES_DB` | `eventcore-stress` | PostgreSQL database | `postgres` |
| `POSTGRES_VERSION` | `docker-compose.yml` | PostgreSQL image tag | `17` |

The rows from `DATABASE_URL` down apply only to work in the EventCore
repository. Both tools print the host, port and database, not the connection
string. In the demo's `DATABASE_URL`, use `postgres://` or `postgresql://`
and percent-encode reserved characters in credentials and any `@` in the
database name. Supply `POSTGRES_PASSWORD` to `eventcore-stress` as plain text.
For connection failures, check the settings and server logs. The tools do not
print the server's authentication response.

Use a test database for `eventcore-stress`. Create it first and give the
stress role `CREATE` **on the database**. For each PostgreSQL scenario the
development tool creates a disposable `eventcore_stress_<uuid>` schema,
runs migrations and the scenario there, then drops that schema. Each
projection run also has a unique name because PostgreSQL advisory locks
span schemas. The tool no longer clears existing events or checkpoints as
the 3.1.0 tool did. An abrupt exit
can leave a schema behind. Confirm the run has stopped and the schema belongs
to that run before removing it.

For a timed stress scenario, `--duration 2m30s` runs for 150 seconds. A
positive `--iterations` overrides the duration with a total across all
workers. `projection` takes only an iteration count **per worker** (default
100): `--concurrency 20 --iterations 60` writes 1,200 deposits and checks
the applied count and every stream's balance across pages. Only applied
events count toward projection throughput, not setup or runner errors.
`run-all` uses 100 deposits per worker for this step. The other steps use the requested
duration. All scenarios honor positive `--concurrency` values, and
`transfers` needs at least two accounts. Standalone `pool-saturation`
defaults to 100 workers; `run-all` uses its own worker count throughout.

In `contention` and `transfers`, `Retries` counts retries once per command,
including retries before failure. A failed check, a lost worker or no
successful operations makes the CLI exit with status 1. `run-all` finishes
the remaining checks without discarding an earlier failure. Setup or cleanup
errors stop the run. Invalid arguments exit with status 2.
