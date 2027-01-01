# Error reference

This page covers the development version after 3.1.0: each variant, the
condition that produces it, whether EventCore retries it, and what the caller
can do. [Errors](../concepts/errors.md) explains how the types fit together and
how to design your own.

"Retried" means EventCore retries the operation itself before returning the
error to you; a table without that column lists errors that are never retried.
Links to the published 3.1.0 API predate the [new imports](crates.md#exports-of-eventcore).
An issue number in a row marks a tracked defect that affects it.

## Command execution

### `CommandError`

[`CommandError`](https://docs.rs/eventcore/3.1.0/eventcore/enum.CommandError.html) is returned by
`execute` and by your `CommandLogic::handle`. It is defined in
`eventcore-types` and re-exported by `eventcore`.

| Variant | Occurs when | Retried | What to do |
| --- | --- | --- | --- |
| `BusinessRuleViolation(Box<dyn Error + Send + Sync>)` | `handle` refuses the command, through `require!`, through `?` on a `String` or `&str`, or by boxing your own error type | Only on a version conflict during the check below | Report the refusal to the user. Downcast the boxed error to recover your own type |
| `ConcurrencyError(u32)` | Every attempt allowed by the `RetryPolicy` ended in a version conflict. The number is the policy's `max_retries` | Already retried | Try again later, raise `max_retries`, or reduce contention on the stream |
| `EventStoreError(EventStoreError)` | The store failed to read or append for a reason other than a version conflict, or a storage operation failed while loading or saving a command-state snapshot | No | Match on the inner variant, listed in the next table |
| `ValidationError(String)` | The attempt exceeds `RetryPolicy::max_streams`, the command uses the default `serialize_command_state_snapshot`, or your serializer or `handle` returns this error | No | Check the stream limit, declarations and resolver, or fix the command |

On exceeding [the stream limit](configuration.md#retrypolicy), the message
names the limit and the first excess stream. With or without snapshots,
`execute` stops before `handle` and writes nothing. This is not a version
conflict; increasing `max_retries` will not help.

An undecodable [command-state snapshot](../concepts/snapshots.md#when-a-snapshot-cannot-be-decoded)
triggers a warning and a full replay in the same attempt. Neither a malformed
snapshot record nor an error decoding saved state or a replay checkpoint
reaches the caller. Event decoding, snapshot serialization and replacement
write failures still do.

If `handle` returns an error after the command read more than one distinct
stream, `execute` checks all the versions with an empty append. This applies
with or without a command-state snapshot. If the check succeeds, `execute`
returns the original error, preserving its type. The streams can change
again immediately after the check. On a version conflict, `execute` discards
the decision and retries under the usual policy, or returns `ConcurrencyError`
if the policy is exhausted. Any other store error reaches the caller instead
of the `handle` error. For a single-stream refusal, `execute` skips the check.

The string forms of `require!` and conversions from `String` or `&str` box
an `eventcore::BusinessRuleMessage` inside `BusinessRuleViolation`. If
`source.downcast_ref::<BusinessRuleMessage>()` returns `Some(message)`,
`message.as_str()` borrows the text. To distinguish rules, return a typed
error through `CommandError::business_rule_violated` and downcast to that
type instead of matching on the text.

### `EventStoreError`

`EventStore` methods and the shipped `EventReader` implementations return
`EventStoreError`. Import it, `Operation` and `StreamVersion` from `eventcore`
to match the variants and their fields. The retry column describes `execute`, which
wraps non-conflict store errors in `CommandError::EventStoreError`.
`run_projection` has its own [poll retries](#projectionerror).

| Variant | Occurs when | Retried | What to do |
| --- | --- | --- | --- |
| `VersionConflict { stream_id, expected, actual }` | An append finds a stream at a different version than the command read, even if there are no events to write. A PostgreSQL unique violation or trigger exception alone is not evidence of a version conflict | Yes, by `execute` | Do nothing under `execute`, which rereads and reruns the command. Reread and retry yourself when you call a store directly |
| `ConflictingExpectedVersions { stream_id, first_version, second_version }` | One write batch registers the same stream with two different expected versions | No | Fix the code that builds `StreamWrites`. Applications that use `execute` never build it |
| `UndeclaredStream { stream_id }` | A write batch holds an event for a stream that was not registered with an expected version. Through `execute`, `handle` emitted an event to a stream the command did not declare | No | Declare the stream with `#[stream]` or discover it through a `StreamResolver` |
| `SerializationFailed { stream_id, detail }` | An event could not be serialized for storage | No | Fix the event type's `Serialize` implementation |
| `DeserializationFailed { stream_id, detail }` | On all four stores, `read_stream` and `read_stream_after` yield this error when stored JSON cannot decode into the requested type, not merely because the writer's Rust type or stored event type name differs. `EventReader::read_events` also returns it for a selected event it cannot decode. `read_event_results` reports that row as an `EventDecodeError` instead | No | Make the event type match the stored data, as [Evolve event schemas](../how-to/schema-evolution.md) describes |
| `StoreFailure { operation, source }` | The backend failed: a dropped connection, an I/O error, a failed transaction. On PostgreSQL, an unexpected column type fails a global read. On SQLite, a selected event ID that is not a lowercase, hyphenated UUID fails the read. SQLite busy errors, lock timeouts and unrelated constraint violations also arrive here. The file store rejects appends on missing parents or rejected files before writing; inspect `status()`, restore the files and refresh or reopen. A failed directory flush can leave a visible transaction. An ingestion log failure stops global reads, not the committed append; fix storage and refresh or reopen. A file checkpoint with a changed or unverifiable history also fails the read; [rebuild the model and checkpoint](../how-to/file-store.md#recover-a-file-projection) | No | Inspect the source and backend logs privately. Retry at the application level only if the operation is safe to repeat |

`StoreFailure` holds `operation: Operation` and
`source: Option<Box<dyn std::error::Error + Send + Sync>>`.
`std::error::Error::source` on `CommandError::EventStoreError` returns the
`EventStoreError`. On `StoreFailure` the next link is the underlying error,
if available. Keep [these diagnostics](../how-to/observability.md#diagnose-a-store-failure)
private. `Display` still reports only the step, for example `read_events
operation failed`. Two `StoreFailure` values compare equal if their operations
match, regardless of source.

| `Operation` variant | Display | Step |
| --- | --- | --- |
| `ReadStream` | `read_stream` | Reading one stream, including a suffix |
| `ReadEvents` | `read_events` | Reading a global page with `read_events` or `read_event_results` |
| `LoadCommandStateSnapshot` | `load_command_state_snapshot` | Loading a command-state snapshot |
| `SaveCommandStateSnapshot` | `save_command_state_snapshot` | Saving a command-state snapshot, including its transaction |
| `BeginTransaction` | `begin_transaction` | Starting an append transaction |
| `SetExpectedVersions` | `set_expected_versions` | Recording expected versions before the append |
| `AppendEvents` | `append_events` | Checking versions or writing events |
| `CommitTransaction` | `commit_transaction` | Committing the append |

**Upgrading from 3.1.0:** Both enums have breaking changes. Match
`EventStoreError::StoreFailure { operation, .. }` if you only need the step. Construct
failures with `EventStoreError::store_failure(operation, err)` or, for a
synthetic failure, `EventStoreError::StoreFailure { operation, source: None }`.
Add `ReadEvents`, `LoadCommandStateSnapshot` and `SaveCommandStateSnapshot`
to exhaustive matches on `Operation`.
Update alerts that counted global reads and snapshot loads as `read_stream`
or snapshot saves as `append_events`. On SQLite, snapshot saves also used
`begin_transaction` and `commit_transaction` for failures at those steps.
Append operations are unchanged.

### `StreamDeclarationsError`

`StreamDeclarations::try_from_streams` returns
`eventcore::StreamDeclarationsError` on failure. Check it when constructing
a [command with a variable number of streams](../concepts/streams.md#declaring-the-streams-a-command-uses).
`#[derive(Command)]` removes duplicates before building the declaration.

| Variant | Occurs when | What to do |
| --- | --- | --- |
| `Empty` | The list of streams is empty | Declare at least one stream |
| `DuplicateStream { duplicate }` | The same `StreamId` appears twice | Remove the duplicate |

### Constructor errors of value types

Both `eventcore` and `eventcore_types` export these five errors. Return them
from a parser, convert them with `#[from]` in a `thiserror` enum, or match
on the variants rather than parsing the message.

| Constructor | Error | Variants |
| --- | --- | --- |
| `StreamId::try_new` | `StreamIdError` | `NotEmptyViolated`, `LenCharMaxViolated`, `PredicateViolated` (reserved character) |
| `StreamPrefix::try_new` | `StreamPrefixError` | Same checks as `StreamIdError` |
| `StreamPattern::try_new` | `StreamPatternError` | `NotEmptyViolated`, `LenCharMaxViolated`, `PredicateViolated` (invalid glob) |
| `CommandStateSnapshotId::try_new` | `CommandStateSnapshotIdError` | `NotEmptyViolated`, `LenCharMaxViolated` |
| `BackoffMultiplier::try_new` | `BackoffMultiplierError` | `FiniteViolated` (`NaN` or infinity), `GreaterOrEqualViolated` (below 1.0) |

The [identifier checks](configuration.md#identifier-types) apply after
trimming. Use a [multiplier](configuration.md#projectionconfig) of 1.0 for a
constant retry delay.

## Polling projections

### `ProjectionError`

`run_projection` returns `eventcore::ProjectionError`. The
[3.1.0 enum](https://docs.rs/eventcore/3.1.0/eventcore/enum.ProjectionError.html)
had a single `LeadershipError(String)` variant for acquisition errors.
[Update matches](../how-to/projections-in-production.md#supervise-the-task)
to handle the three leadership variants below. `Failed(String)` is unchanged.

`CoordinationFailed` and `LeadershipLost` each hold the coordinator error
as a `Box<dyn Error + Send + Sync>` and expose it through `Error::source`.
A failure to release leadership is not a `ProjectionError`: the runner
[logs a warning](../how-to/observability.md#projections) and returns the
original result.

| Variant | Occurs when | Retried | What to do |
| --- | --- | --- | --- |
| `LeadershipBusy { projector: String }` | `is_contention` confirmed another holder has the named lock | No | Stand by and call `run_projection` again later |
| `CoordinationFailed(source)` | `try_acquire` failed without confirmed contention | No | Inspect the source and restore coordination before restarting |
| `LeadershipLost(source)` | `check_leadership` failed during the run | No | Inspect the source. A new run must acquire leadership and may repeat work since the last checkpoint |
| `Failed("projector apply failed for projector ...")` | `Projector::on_error` returned `FailureStrategy::Fatal` | No | Inspect the projector name, position and error, fix the cause and restart |
| `Failed("projector apply failed after max retries ...")` | `on_error` returned `Retry` more times than `event_retry_max_attempts` allows | Already retried | Fix the cause before restarting |
| `Failed("projector '...': cannot decode ...")` | A selected row could not be decoded and `on_decode_error` returned `Fatal` (the default) | No | Check the stream, position and event type. Restore schema compatibility. Choose `DecodeFailureStrategy::Skip` only if the model can safely omit this event |
| `Failed("failed to read events after max retries: ...")` | Reads from the store failed more times in a row than `max_consecutive_poll_failures` allows | Already retried | Check the store's availability |
| `Failed("failed to load checkpoint for projector ...")` | The checkpoint store failed to load the starting position | No | Check the checkpoint store. `from_beginning()` skips the load but still needs working saves |
| `Failed("failed to save checkpoint for projector ...")` | Saving an applied or skipped event's position exceeded the poll retry limit | Already retried, without reapplying | Repair the checkpoint store before restarting. The last event may be delivered again |

Terminal `apply` failures include the projector name, position and the
error's `Debug` representation in the message and the error log. Keep
sensitive data out of that representation.

### `DeliveryIdentityError` and `ProjectionSelectionError`

Both are defined in `eventcore-types` and re-exported by
`eventcore_postgres::projections`. Both are returned by constructors and are
never retried. `ProjectionSelectionError` is `#[non_exhaustive]`.

| Type | Variant | Occurs when | What to do |
| --- | --- | --- | --- |
| [`DeliveryIdentityError`](https://docs.rs/eventcore-types/3.1.0/eventcore_types/struct.DeliveryIdentityError.html) | (struct) | A `ProjectorName`, `DeliverySourceId`, `ProjectionSelectionId`, or `EventTypeName` is built from a blank string | Supply a non-blank value |
| [`ProjectionSelectionError`](https://docs.rs/eventcore-types/3.1.0/eventcore_types/enum.ProjectionSelectionError.html) | `EmptyEventTypes` | A selection names no event types | Name at least one event type |
| `ProjectionSelectionError` | `DuplicateEventType(EventTypeName)` | A selection names the same event type twice | Remove the duplicate |

## PostgreSQL

### Store, checkpoint, and coordination errors

`subscription_name` in these types, and in the SQLite, file store, and
in-memory types below, holds the projector's name. "Subscription" is the
schema's older word for a projector's checkpoint.

| Type | Variant | Occurs when | Retried | What to do |
| --- | --- | --- | --- | --- |
| [`PostgresEventStoreError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/enum.PostgresEventStoreError.html) | `ConnectionFailed(sqlx::Error)` | `PostgresEventStore::new` or `with_config` could not create the pool | No | Check the connection string and that the server is reachable |
| [`PostgresCheckpointError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/enum.PostgresCheckpointError.html) | `ConnectionFailed(sqlx::Error)` | `PostgresCheckpointStore::new` or `with_config` could not create the pool | No | Check the connection string and that the server is reachable |
| `PostgresCheckpointError` | `DatabaseError(sqlx::Error)` | A checkpoint query failed or a stored position could not be decoded as a UUID | No | Read the wrapped error |
| [`CoordinationError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/enum.CoordinationError.html) | `LeadershipNotAcquired { subscription_name }` | Another session holds the advisory lock for this projector | No | Treat as normal on a standby instance |
| `CoordinationError` | `DatabaseError(sqlx::Error)` | Pool creation, connection acquisition, the lock query, a leadership ping or explicit guard release failed | No | Inspect the wrapped error. `run_projection` reports acquisition errors as `CoordinationFailed`, failed pings as `LeadershipLost` and release errors as warnings |

Neither store migrates during construction. `PostgresEventStore::try_migrate`
and `PostgresCheckpointStore::try_migrate` both apply the full set of
event-store migrations and return `sqlx::migrate::MigrateError` on failure,
not a store or checkpoint error. Check [the ledger and privileges](../how-to/postgres.md#failure-modes)
before retrying. Both stores' `migrate` methods panic on failure.
`PostgresEventStore::try_ping` returns `sqlx::Error` on failure; `ping` panics.
Import `MigrateError` and `Error` from `eventcore::postgres` or
`eventcore_postgres` to name these SQLx failures without a separate `sqlx`
dependency. See [PostgreSQL imports](crates.md#postgresql-imports) for pools,
transactions and queries.

For direct SQL against `eventcore_events`, distinguish two refusals:

- `42501` means insufficient privilege. PostgreSQL rejects the restricted
  role's `UPDATE`, `DELETE` or `TRUNCATE` before any trigger runs. If an
  **append** fails with `StoreFailure` and the log reports permission denied,
  check [migration 9 and the runtime grants](../how-to/postgres.md#give-the-application-a-restricted-role),
  including delivery grants if you use transactional projections.
- `P0002` means an EventCore trigger refused an otherwise permitted change
  to an event row or, since migration 8, a `TRUNCATE` statement. Append a
  correction instead. Neither SQLSTATE is a version conflict.

### `ProjectionConfigurationError`

[`ProjectionConfigurationError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/enum.ProjectionConfigurationError.html)
is returned by `ProjectionRetryPolicy::new`,
`PostgresProjectionConfig::with_batch_size`, and
`PostgresProjectionConfig::with_continuous_poll_interval`.
`PostgresProjectionConfig::new` cannot fail. The enum is `#[non_exhaustive]`.

| Variant | Occurs when | What to do |
| --- | --- | --- |
| `ZeroBatchSize` | `with_batch_size` receives 0 | Pass 1 or more |
| `ZeroContinuousPollInterval` | `with_continuous_poll_interval` receives a zero duration | Pass a duration greater than zero |
| `InvalidRetryMultiplier` | The retry multiplier is not finite or is less than 1.0 | Pass a finite multiplier of 1.0 or more |
| `TooManyRetries` | `max_retries` is `u32::MAX` | Pass a smaller `max_retries` |

### `PostgresProjectionSourceError`

[`PostgresProjectionSourceError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/enum.PostgresProjectionSourceError.html)
is returned by `PostgresProjectionSource`. The enum is `#[non_exhaustive]`.

| Variant | Occurs when | What to do |
| --- | --- | --- |
| `ConnectionFailed(sqlx::Error)` | The source could not create its pool | Check the connection string and that the server is reachable |
| `MigrationFailed(sqlx::Error)` | The source's migration failed | Read the wrapped error |
| `ReadFailed(sqlx::Error)` | Reading the committed delivery sequence failed | Run the projection again |
| `InvalidPersistedValue { field, detail }` | A stored delivery value cannot be represented by the public types | Treat the stored data as damaged or written by an incompatible version |

### `TransactionalProjectionError`

[`TransactionalProjectionError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/enum.TransactionalProjectionError.html)
is returned by `run_transactional_projection` and by
`PostgresProjectionStore::new`, `migrate`, and `progress`. Any error returned
by the runner ends the run. The enum is `#[non_exhaustive]`. Most `source` fields hold a
[`BoxedProjectionError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/type.BoxedProjectionError.html),
an alias for `Box<dyn std::error::Error + Send + Sync + 'static>`.

[Cancelling a continuous run](../how-to/postgres-transactional-projections.md#run-continuously)
returns `Ok(ProjectionRunOutcome::Cancelled { processed, skipped })`, not an
error. Both counts cover committed work only.

> **Upgrading from 3.1.0 (breaking change):** Remove match arms for
> `TransactionalProjectionError::Configuration`. The runner could never
> return it. Keep handling [`ProjectionConfigurationError`](#projectionconfigurationerror)
> when you build the configuration. Check for `CommitRejected` in both the
> run and reset errors: 3.1.0 reported even definite rejections as
> `CommitIndeterminate`.

| Variant | Occurs when | Retried | What to do |
| --- | --- | --- | --- |
| `LeadershipBusy` | Another session holds the projector's [shared lock](../how-to/postgres.md#projector-leadership) in the destination database, possibly for a legacy run or a reset | No | Treat as normal on a standby instance |
| `LeadershipLost { source }` | The runner could not obtain the leader session, acquire the lock, begin a transaction or roll back. A final release failure only logs a warning; it does not replace the run result | No | Check pool capacity and connectivity, then run again |
| `Source { source }` | The event source could not provide a page or a high-water mark | No | Run again |
| `Decode { position, source }` | `PostgresProjector::decode` returned an error for a selected event | No | Fix `decode` or the stored payload, then run again |
| `Application { position, source }` | `apply` failed and `on_error` returned `Fatal`, which is the default | No | Fix the cause and run again. The event's transaction was rolled back |
| `RetryExhausted { position, attempts, source }` | `on_error` or `on_commit_error` requested `Retry` with no retries left. `attempts` includes the initial call to `apply` | Up to `max_retries` (default 0) | Check the cause and the [shared retry budget](configuration.md#projectionretrypolicy). With `attempts: 1`, the diagnostic explicitly reports zero configured retries |
| `Progress { position, source }` | Progress could not be loaded or advanced for the position being processed | No | Run again |
| `MigrationFailed { source }` | `PostgresProjectionStore::migrate` failed. In 3.1.0 this was `ProgressStore { source }` | No | Inspect the underlying error and [destination grants](../how-to/postgres-transactional-projections.md#the-two-sides). Apply pending migrations as the owner |
| `ProgressStore { source }` | A progress operation outside an event transaction failed or `PostgresProjectionStore::new` could not connect | No | Check the connection, then run again |
| `CommitRejected { position, source }` | PostgreSQL rejected the event transaction and `on_commit_error` returned `Fatal`, or PostgreSQL rejected the progress-only commit for a skip | No | Inspect `source` and fix the cause. Progress still precedes the event |
| `CommitIndeterminate { position, source }` | A transport failure, fatal session error or ambiguous response left the event or skip commit in doubt | No hook or retry | Start a fresh run to reload durable progress. Do not assume rollback or replay the event yourself |
| `SourceIdentityMismatch { projector, persisted, configured }` | Stored progress belongs to a different delivery source | No | Correct the configured source, or reset the projection |
| `SelectionIdentityMismatch { projector, persisted, configured }` | Stored progress belongs to a different projection selection | No | Correct the selection ID, or reset the projection |
| `AfterCommitFailed { committed_position, source }` | The event committed and its after-commit action then failed | No | Handle the missed action yourself. The read model is current through `committed_position` |

For a rejected application commit, `on_commit_error` can request a retry
instead of returning `Fatal`. A rejected skip commit goes straight to the
caller. Neither a rejected nor an indeterminate commit runs the after-commit
action. See [failure decisions](../how-to/postgres-transactional-projections.md#decide-what-happens-when-an-event-fails)
for the default `on_commit_error` behavior.

### `ProjectionResetError` and `ProjectionResetAndReplayError`

[`ProjectionResetError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/enum.ProjectionResetError.html)
is returned by `reset_transactional_projection`, and
[`ProjectionResetAndReplayError`](https://docs.rs/eventcore-postgres/3.1.0/eventcore_postgres/projections/enum.ProjectionResetAndReplayError.html)
by `reset_and_replay_transactional_projection`. Both enums are
`#[non_exhaustive]`.

| Type | Variant | Occurs when | What to do |
| --- | --- | --- | --- |
| `ProjectionResetError` | `Busy` | Another run (legacy or transactional) or reset holds the same name in the destination database | Stop the running projection first |
| `ProjectionResetError` | `LeadershipLost { source }` | The leader session was lost while starting, rolling back, or releasing the reset. It can occur after the reset committed | Do not assume the reset rolled back. Check the read model and progress |
| `ProjectionResetError` | `SourceIdentityMismatch { .. }` | Stored progress belongs to a different delivery source | Correct the configured source |
| `ProjectionResetError` | `SelectionIdentityMismatch { .. }` | Stored progress belongs to a different selection | Correct the selection ID |
| `ProjectionResetError` | `Callback { source }` | Your reset code failed. Its transaction was rolled back | Fix the reset code |
| `ProjectionResetError` | `Progress { source }` | Progress validation or deletion failed before the commit | Run the reset again |
| `ProjectionResetError` | `CommitRejected { source }` | PostgreSQL rejected the reset's commit. The read model and progress are unchanged | Fix the cause before resetting again. No projector hook runs |
| `ProjectionResetError` | `CommitIndeterminate { source }` | The reset may or may not have committed | Check the read model and progress before deciding whether to reset again |
| `ProjectionResetAndReplayError` | `Reset(ProjectionResetError)` | The reset phase failed | Handle the inner `ProjectionResetError` |
| `ProjectionResetAndReplayError` | `Replay(TransactionalProjectionError)` | The reset committed and the replay then failed | Handle the inner error, then run the projection to finish the replay |

## SQLite

An append with events [takes the write lock](../how-to/sqlite.md#how-writers-share-a-file)
before checking versions. If another connection has advanced a stream,
`VersionConflict` reports the expected and actual versions. If SQLite
cannot acquire the lock, the append returns `StoreFailure` at
`BeginTransaction`. A caller's own timeout is different: a write already
submitted to the blocking pool can still commit.

After [migrating the event store](../how-to/sqlite.md#protect-stored-events),
SQLite aborts direct updates, deletes and replacements of stored events.
Before inserting, SQLite checks the event ID and stream/version pair. Even
a plain `INSERT` that collides on either can report `Events are immutable
and cannot be replaced` instead of a unique constraint error. A second
trigger checks the assigned `rowid` and aborts the statement on reuse. The SQL caller sees a
trigger error, not an EventCore `VersionConflict`.

None of the following errors is retried.

| Type | Variant | Occurs when | What to do |
| --- | --- | --- | --- |
| [`SqliteEventStoreError`](https://docs.rs/eventcore-sqlite/3.1.0/eventcore_sqlite/enum.SqliteEventStoreError.html) | `ConnectionFailed(rusqlite::Error)` | The event or checkpoint store could not open or configure the file. A key was supplied but SQLCipher was unavailable, or the key did not unlock the file | Check the path and permissions. For a keyed database, [enable SQLCipher](../how-to/sqlite.md#encrypt-the-database) and verify the key |
| `SqliteEventStoreError` | `MigrationFailed(rusqlite::Error)` | `migrate` failed | Read the wrapped error |
| `SqliteEventStoreError` | `TaskFailed(String)` | The blocking task that runs the database call panicked or was cancelled | Read the message |
| [`SqliteCheckpointError`](https://docs.rs/eventcore-sqlite/3.1.0/eventcore_sqlite/enum.SqliteCheckpointError.html) | `DatabaseError(rusqlite::Error)` | A checkpoint query failed | Read the wrapped error |
| `SqliteCheckpointError` | `CorruptedCheckpoint { position, source }` | A stored checkpoint is not a valid position | Restore a position that matches the model or [rebuild both](../how-to/projections-in-production.md#rebuild-in-place) with `from_beginning()` |
| `SqliteCheckpointError` | `TaskFailed(String)` | The blocking task panicked or was cancelled | Read the message |
| [`SqliteCoordinationError`](https://docs.rs/eventcore-sqlite/3.1.0/eventcore_sqlite/enum.SqliteCoordinationError.html) | `LeadershipNotAcquired { subscription_name }` | Another runner holds the projector's lock. For a database file this can be another store value or process using the same canonical path on the same machine | Treat as normal on a standby instance |
| `SqliteCoordinationError` | `Io(std::io::Error)` | The store could not determine the database path, set up the [projector's lock file](../how-to/sqlite.md#projector-leadership) or request the lock. It does not fall back to in-memory coordination | Check the path, directory permissions and filesystem support for advisory locks. Do not delete the lock file |
| `SqliteCoordinationError` | `LockPoisoned { message }` | A thread panicked while holding the in-memory coordinator's lock | Restart the process |

## File store

None of these errors is retried. The linked 3.1.0 `FsEventStoreError`
predates `BranchDecode`; that version reported a branch type mismatch as
`Corrupted`.

| Type | Variant | Occurs when | What to do |
| --- | --- | --- | --- |
| [`FsEventStoreError`](https://docs.rs/eventcore-fs/3.1.0/eventcore_fs/enum.FsEventStoreError.html) | `InitFailed { path, source }` | A directory or file could not be created, read or written, including a resolution file | Check the path, permissions and free space |
| `FsEventStoreError` | `StoreLocked { path }` | Another process or handle holds the store's root lock | Share one `FileEventStore` for the root instead of opening a second |
| `FsEventStoreError` | `BranchDecode { stream_id, transaction_id, source }` | `reconcile::<E, _>` could not decode a branch event's JSON as `E`. No resolver ran and this call wrote nothing | Inspect `source` and the event in the named stream and transaction. Use an `E` that can read all forked branches; a type mismatch does not mean the file is corrupt |
| `FsEventStoreError` | `Corrupted { path, detail }` | A persisted file could not be parsed, transaction parents form a cycle, an internal lock was poisoned, a resolution could not be serialized or ingestion assignments were malformed, repeated or out of sequence. `reconcile` rejects incomplete history before calling the resolver. A failed `refresh` disables the stale index until a successful rescan | Read `detail` before restoring files. For missing parents or rejected files, restore them and refresh or reopen. A cycle or duplicate transaction or event ID names `events/`; restore the intended transactions, not the index |
| `FsEventStoreError` | `ReplicaIdentityConflict { first, second, replica_id }` | Legacy variant. In 3.1.0 concurrent transactions with one replica ID blocked merge operations. They now produce an advisory `ReplicaConflict` instead | Inspect `StoreStatus::replica_conflicts()` even when `is_clean()` is true. Check for [copied identity or shared configuration](../how-to/file-store.md#replica-identity-and-copied-directories) |
| [`FsCheckpointError`](https://docs.rs/eventcore-fs/3.1.0/eventcore_fs/enum.FsCheckpointError.html) | `Io(std::io::Error)` | A checkpoint read, write, rename or flush failed | Check the path and permissions. A failed directory flush can leave the new position visible; retry the same save |
| `FsCheckpointError` | `Corrupted { path, detail }` | A checkpoint file holds an unparseable position | Restore a matching model and checkpoint or [rebuild against this clone's history](../how-to/file-store.md#recover-a-file-projection) |
| [`FsCoordinationError`](https://docs.rs/eventcore-fs/3.1.0/eventcore_fs/enum.FsCoordinationError.html) | `LeadershipNotAcquired { subscription_name }` | Another instance holds the projector's lock file | Treat as normal on a standby instance |
| `FsCoordinationError` | `Io(std::io::Error)` | A filesystem operation failed | Check the path and permissions |

[`reconcile`](../how-to/file-store.md#settle-forks-with-a-resolver) prepares
all fork contexts before the first callback or write. After that, a
serialization or I/O error can leave earlier decisions in place. A failed
directory flush can even leave the last decision visible. Check `status()`
and the streams before retrying.

A fork is not an error. On success, inspect `ReconcileReport::unresolved_forks()`:
each `UnresolvedFork` pairs `fork()` with the resolver's `reason()` for
returning `Unresolvable`. Only the report retains the reason.
`unresolved_streams()` still lists the stream IDs. Replica warnings do not
block resolution. When [upgrading](../how-to/file-store.md#upgrading-an-existing-store)
from 3.1.0, add `BranchDecode` to exhaustive matches and review earlier
settlements before emitting new events.

## In-memory store

None of these errors is retried.

| Type | Variant | Occurs when | What to do |
| --- | --- | --- | --- |
| [`InMemoryCheckpointError`](https://docs.rs/eventcore-memory/3.1.0/eventcore_memory/enum.InMemoryCheckpointError.html) | `LockFailed(String)` | A thread panicked while holding the checkpoint lock | Fix the test that panicked first |
| [`InMemoryCoordinationError`](https://docs.rs/eventcore-memory/3.1.0/eventcore_memory/enum.InMemoryCoordinationError.html) | `LeadershipNotAcquired { subscription_name }` | Another guard for the same projector is alive | Drop the other guard |
| `InMemoryCoordinationError` | `LockPoisoned { message }` | A thread panicked while holding the coordinator lock | Fix the test that panicked first |

## Testing utilities

These types are defined in `eventcore-testing`. None is retried.

| Type | Variant | Occurs when | What to do |
| --- | --- | --- | --- |
| [`ContractTestFailure`](https://docs.rs/eventcore-testing/3.1.0/eventcore_testing/contract/struct.ContractTestFailure.html) | (struct) | A contract test function found that a backend broke the contract. It displays as `[scenario] detail`. Every public contract function returns it through the alias `ContractTestResult` | Fix the backend behavior the scenario names |
| [`FailureProbabilityError`](https://docs.rs/eventcore-testing/3.1.0/eventcore_testing/chaos/enum.FailureProbabilityError.html) | Generated by `nutype` | `FailureProbability::try_new` receives `NaN`, either infinity or a value outside 0.0 to 1.0 | Supply a finite value in range |
| [`VersionConflictProbabilityError`](https://docs.rs/eventcore-testing/3.1.0/eventcore_testing/chaos/enum.VersionConflictProbabilityError.html) | Generated by `nutype` | `VersionConflictProbability::try_new` receives `NaN`, either infinity or a value outside 0.0 to 1.0 | Supply a finite value in range |

The [two `ChaosConfig` setters](configuration.md#chaosconfig) never return
these errors. They map `NaN` to zero and clamp other inputs to the range.

## Experimental modeling

These types exist only with the `experimental-modeling` or
`experimental-model-check` feature, which docs.rs does not render ([#100]).
[The modeling layer and model check](../experimental/modeling.md) lists the
diagnostic codes `ECM001` through `ECM009` and `ECM101` through `ECM103`.

| Type | Variant | Occurs when | What to do |
| --- | --- | --- | --- |
| `eventcore::model::CheckError` | (struct) | The model check found at least one error diagnostic. Its `diagnostics` field holds them | Fix each diagnostic |
| `eventcore::model::CheckedProjectionError<P, S>` | `Projection(P)` | The checked projection's own logic failed | Handle it as your projection's error |
| `eventcore::model::CheckedProjectionError<P, S>` | `Sink(S)` | The projection sink failed to store the read model | Handle it as a storage failure |

`eventcore-check` defines no error type. Its functions return `String` errors
for invalid input and a list of `Finding` values for scenario mismatches, both
covered in
[Checking scenarios with eventcore-check](../experimental/eventcore-check.md).

[#100]: https://github.com/jwilger/eventcore/issues/100
