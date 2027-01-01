//! The contract suite for event store backends.
//!
//! A backend implements up to four traits from `eventcore-types`: `EventStore`
//! for commands, and `EventReader`, `CheckpointStore` and
//! `ProjectorCoordinator` for projections. This module holds one test function
//! for each behavior EventCore relies on, and [`backend_contract_tests!`],
//! which turns the required checks into `#[tokio::test]` functions for one backend.
//! The shipped in-memory, SQLite, PostgreSQL and file backends run the same
//! suite.
//!
//! # Running the suite
//!
//! Invoke the macro in a test file of the backend crate, giving it a name for
//! the generated module and three factories:
//!
//! ```
//! use eventcore_memory::InMemoryEventStore;
//! use eventcore_testing::backend_contract_tests;
//!
//! backend_contract_tests! {
//!     suite = in_memory,
//!     make_store = InMemoryEventStore::new,
//!     make_checkpoint_store = InMemoryEventStore::new,
//!     make_coordinator = InMemoryEventStore::new,
//! }
//! # fn main() {}
//! ```
//!
//! Factory expressions can name functions and imports in the enclosing module.
//! If your store uses the default snapshot methods, add `snapshots = disabled`
//! after `make_coordinator`. The default is `snapshots = persistent`.
//!
//! Every function takes a factory instead of a store and calls it to get a
//! store of its own. The `EventReader` tests read with an unfiltered or
//! loosely filtered query and count the results, so they fail if the store
//! already holds events from another test: a durable backend's factory must
//! return a store on fresh storage, such as a new temporary directory or a
//! newly created database or schema. The factories are synchronous. If
//! creating a store is asynchronous, block inside the factory with
//! `tokio::task::block_in_place` and the current runtime handle, which the
//! multi-threaded test runtime permits.
//!
//! The functions can also be called one at a time, which is how to leave one
//! out or to run the suite under a different test harness:
//!
//! ```
//! use eventcore_memory::InMemoryEventStore;
//! use eventcore_testing::contract::{test_basic_read_write, test_conflict_preserves_atomicity};
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), eventcore_testing::ContractTestFailure> {
//! test_basic_read_write(InMemoryEventStore::new).await?;
//! test_conflict_preserves_atomicity(InMemoryEventStore::new).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # What passing establishes
//!
//! | Trait | Behavior checked |
//! | --- | --- |
//! | `EventStore` | A stream reads back what was appended, and only that stream's events. An unknown stream reads as empty. An append with a stale expected version on any registered stream, including one that receives no event, fails with `VersionConflict` and writes nothing to any stream. Stored JSON that does not decode into the requested type is an error and not an empty stream. `read_stream_after` leaves out the events up to the given version. A missing snapshot loads as `None`. Persistent snapshots round-trip without regression; disabled snapshots still load as `None` after saving. |
//! | `EventReader` | `read_events` fails rather than omitting a selected row it cannot decode. Events of all streams come back in the order they were appended. `after_position` is exclusive. Current and previous names share a page limit unless an explicit name overrides them. Prefixes match literally and case-sensitively at the start of the stream ID. Glob patterns support `*`, `?` and character classes and are applied before the limit. |
//! | `CheckpointStore` | A saved position loads back, a later save replaces it, an unknown name loads as `None`, and names are independent. |
//! | `ProjectorCoordinator` | Leadership of a name is granted once, refused without waiting while held, independent between names, and available again after the guard is dropped. |
//!
//! [`test_concurrent_single_stream_appends`] and
//! [`test_concurrent_multi_stream_appends`] release several writers together
//! at a barrier, first on an empty stream and then at successive versions.
//! In each round exactly one append must succeed. Every loser must report the
//! shared stream and the correct expected and actual versions. Only the
//! winner's events may appear, including on the writers' private streams.
//!
//! # What passing does not establish
//!
//! The macro checks page-level failures. For readers that support per-row
//! decisions, also run [`test_positioned_decode_failure`] separately.
//!
//! The races share one store instance. Repeated rounds sample different
//! schedules, but cannot prove atomicity under every interleaving. If your
//! backend supports separate handles to the same storage, also race appends
//! through independently opened handles.
//!
//! The suite also does not restart the store, use a second process, interrupt
//! an append, attempt to modify a stored event, or
//! check that a position assigned later compares greater when appends overlap.
//! Durability, crash recovery and leadership across processes need tests of
//! the backend's own.
//!
//! [Write an event store backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/custom-backend.md)
//! explains each obligation and shows a racing test.

use std::collections::HashMap;

use eventcore_types::{
    BatchSize, CheckpointStore, CommandStateReplayCheckpoint, CommandStateSnapshot,
    CommandStateSnapshotId, Event, EventFilter, EventPage, EventReader, EventStore,
    EventStoreError, ProjectorCoordinator, StreamId, StreamPattern, StreamPosition, StreamPrefix,
    StreamVersion, StreamWrites, collect_events,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod concurrent;

pub use concurrent::{test_concurrent_multi_stream_appends, test_concurrent_single_stream_appends};

/// The reason a contract test failed.
///
/// Its `Display` text is `[scenario] detail`, where the scenario is the test's
/// name without the `test_` prefix and the detail says what the store did that
/// the contract does not allow, or which store call returned an unexpected
/// error.
#[derive(Debug, thiserror::Error)]
#[error("[{scenario}] {detail}")]
pub struct ContractTestFailure {
    scenario: &'static str,
    detail: String,
}

impl ContractTestFailure {
    fn new(scenario: &'static str, detail: impl Into<String>) -> Self {
        Self {
            scenario,
            detail: detail.into(),
        }
    }

    fn builder_error(scenario: &'static str, phase: &'static str, error: EventStoreError) -> Self {
        Self::new(scenario, format!("builder failure during {phase}: {error}"))
    }

    fn store_error(
        scenario: &'static str,
        operation: &'static str,
        error: EventStoreError,
    ) -> Self {
        Self::new(
            scenario,
            format!("{operation} operation returned unexpected error: {error}"),
        )
    }

    fn assertion(scenario: &'static str, detail: impl Into<String>) -> Self {
        Self::new(scenario, detail)
    }
}

/// What every contract test returns: `Ok(())` if the backend behaved as
/// required, or the first violation found.
pub type ContractTestResult = Result<(), ContractTestFailure>;

/// The event the contract tests append and read back.
///
/// It carries only its stream ID and is stored under the type name
/// `ContractTestEvent`. It is public so that a backend's own tests, such as a
/// racing append, can write events without defining a type.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractTestEvent {
    stream_id: StreamId,
}

impl ContractTestEvent {
    /// Creates an event that belongs to `stream_id`.
    pub fn new(stream_id: StreamId) -> Self {
        Self { stream_id }
    }
}

impl Event for ContractTestEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "ContractTestEvent"
    }
}

fn contract_stream_id(
    scenario: &'static str,
    label: &str,
) -> Result<StreamId, ContractTestFailure> {
    // Include UUID for parallel test execution against shared database
    let raw = format!("contract::{}::{}::{}", scenario, label, Uuid::now_v7());

    StreamId::try_new(raw.clone()).map_err(|error| {
        ContractTestFailure::assertion(
            scenario,
            format!("unable to construct stream id `{}`: {}", raw, error),
        )
    })
}

fn contract_snapshot_id(
    scenario: &'static str,
) -> Result<CommandStateSnapshotId, ContractTestFailure> {
    let raw = format!("contract::snapshot::{scenario}::{}", Uuid::now_v7());
    CommandStateSnapshotId::try_new(raw.clone()).map_err(|error| {
        ContractTestFailure::assertion(
            scenario,
            format!("unable to construct snapshot id `{raw}`: {error}"),
        )
    })
}

fn contract_snapshot(
    primary_stream: &StreamId,
    secondary_stream: &StreamId,
    primary_version: usize,
    secondary_version: usize,
    balance: u64,
) -> CommandStateSnapshot {
    let stream_versions = HashMap::from([
        (primary_stream.clone(), StreamVersion::new(primary_version)),
        (
            secondary_stream.clone(),
            StreamVersion::new(secondary_version),
        ),
    ]);
    CommandStateSnapshot::new(
        serde_json::json!({ "balance": balance }),
        stream_versions.clone(),
    )
    .with_replay_checkpoints(vec![
        CommandStateReplayCheckpoint {
            stream_id: primary_stream.clone(),
            state: serde_json::json!({ "balance": balance - 1 }),
            stream_versions: HashMap::from([(
                primary_stream.clone(),
                StreamVersion::new(primary_version),
            )]),
        },
        CommandStateReplayCheckpoint {
            stream_id: secondary_stream.clone(),
            state: serde_json::json!({ "balance": balance }),
            stream_versions,
        },
    ])
}

/// Checks that loading a command-state snapshot that was never saved returns
/// `Ok(None)`.
///
/// A store that keeps the trait's default snapshot methods passes this test.
pub async fn test_command_state_snapshot_load_missing<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "command_state_snapshot_load_missing";

    let snapshot = make_store()
        .load_command_state_snapshot(contract_snapshot_id(SCENARIO)?)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "load_snapshot", error))?;
    if snapshot.is_some() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "a missing snapshot unexpectedly returned a projection",
        ));
    }
    Ok(())
}

/// Checks that saving succeeds but loading the same ID still returns `None`.
/// Use this for stores that rely on full replay rather than snapshot storage.
pub async fn test_command_state_snapshot_disabled<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "command_state_snapshot_disabled";
    let store = make_store();
    let id = contract_snapshot_id(SCENARIO)?;
    let (snapshot, _) = seed_snapshot_history(&store, SCENARIO).await?;
    store
        .save_command_state_snapshot(id.clone(), snapshot)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "save_snapshot", error))?;
    let loaded = store
        .load_command_state_snapshot(id)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "load_snapshot", error))?;
    if loaded.is_some() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "store declared snapshots disabled but returned a saved snapshot",
        ));
    }
    Ok(())
}

/// Checks that a saved command-state snapshot loads back intact and is not
/// replaced by an older one.
///
/// The test populates two streams, saves a snapshot covering both, then saves
/// under the same ID a second snapshot whose stream versions are all lower.
/// On load the store must return the first snapshot's state, stream versions
/// and replay checkpoints.
///
/// For stores using the trait defaults, run [`test_command_state_snapshot_disabled`] instead.
pub async fn test_command_state_snapshot_round_trip_and_monotonic<F, S>(
    make_store: F,
) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "command_state_snapshot_round_trip_and_monotonic";

    let store = make_store();
    let snapshot_id = contract_snapshot_id(SCENARIO)?;
    let (newer, stale) = seed_snapshot_history(&store, SCENARIO).await?;

    store
        .save_command_state_snapshot(snapshot_id.clone(), newer.clone())
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "save_snapshot", error))?;
    store
        .save_command_state_snapshot(snapshot_id.clone(), stale)
        .await
        .map_err(|error| {
            ContractTestFailure::store_error(SCENARIO, "save_stale_snapshot", error)
        })?;
    let loaded = store
        .load_command_state_snapshot(snapshot_id)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "load_snapshot", error))?
        .ok_or_else(|| ContractTestFailure::assertion(SCENARIO, "saved snapshot was missing"))?;

    if loaded.state != newer.state
        || loaded.stream_versions != newer.stream_versions
        || loaded.replay_checkpoints.len() != newer.replay_checkpoints.len()
        || loaded.replay_checkpoints[1].state != newer.replay_checkpoints[1].state
    {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "snapshot round-trip lost projection data or allowed a stale vector to regress it",
        ));
    }
    Ok(())
}

// Backends can bind snapshots to the actual history they cover.
async fn seed_snapshot_history(
    store: &impl EventStore,
    scenario: &'static str,
) -> Result<(CommandStateSnapshot, CommandStateSnapshot), ContractTestFailure> {
    let primary = contract_stream_id(scenario, "primary")?;
    let secondary = contract_stream_id(scenario, "secondary")?;
    let mut writes = StreamWrites::new();
    for (stream, count) in [(&primary, 4), (&secondary, 9)] {
        writes = register_contract_stream(scenario, writes, stream, StreamVersion::new(0))?;
        for _ in 0..count {
            writes = append_contract_event(scenario, writes, stream)?;
        }
    }
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(scenario, "append_events", error))?;
    Ok((
        contract_snapshot(&primary, &secondary, 4, 9, 200),
        contract_snapshot(&primary, &secondary, 3, 8, 100),
    ))
}

/// Checks that `read_stream_after` returns only the events above the given
/// version.
///
/// The test appends three events to a stream and reads after version 2, and
/// expects exactly one event. The trait's default implementation passes if
/// `read_stream` is correct; the test matters for a store that overrides it to
/// seek.
pub async fn test_read_stream_after_excludes_reconstructed_events<F, S>(
    make_store: F,
) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "read_stream_after_excludes_reconstructed_events";

    let store = make_store();
    let stream_id = contract_stream_id(SCENARIO, "history")?;
    let mut writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_id,
        StreamVersion::new(0),
    )?;
    for _ in 0..3 {
        writes = append_contract_event(SCENARIO, writes, &stream_id)?;
    }
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;
    let events = collect_events(
        store
            .read_stream_after::<ContractTestEvent>(stream_id, StreamVersion::new(2))
            .await
            .map_err(|error| {
                ContractTestFailure::store_error(SCENARIO, "read_stream_after", error)
            })?,
    )
    .await
    .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream_after", error))?;
    if events.len() != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected one event after version 2, observed {}",
                events.len()
            ),
        ));
    }
    Ok(())
}

fn builder_step(
    scenario: &'static str,
    phase: &'static str,
    result: Result<StreamWrites, EventStoreError>,
) -> Result<StreamWrites, ContractTestFailure> {
    result.map_err(|error| ContractTestFailure::builder_error(scenario, phase, error))
}

fn register_contract_stream(
    scenario: &'static str,
    writes: StreamWrites,
    stream_id: &StreamId,
    expected_version: StreamVersion,
) -> Result<StreamWrites, ContractTestFailure> {
    builder_step(
        scenario,
        "register_stream",
        writes.register_stream(stream_id.clone(), expected_version),
    )
}

fn append_contract_event(
    scenario: &'static str,
    writes: StreamWrites,
    stream_id: &StreamId,
) -> Result<StreamWrites, ContractTestFailure> {
    let event = ContractTestEvent::new(stream_id.clone());
    builder_step(scenario, "append", writes.append(event))
}

/// Checks that an event appended to a new stream at expected version 0 can be
/// read back, and that the stream then holds exactly one event.
pub async fn test_basic_read_write<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "basic_read_write";

    let store = make_store();
    let stream_id = contract_stream_id(SCENARIO, "single");

    let stream_id = stream_id?;

    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_id,
        StreamVersion::new(0),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &stream_id)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    let stream = store
        .read_stream::<ContractTestEvent>(stream_id.clone())
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    let events = collect_events(stream)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;

    let len = events.len();
    let empty = events.is_empty();

    if empty {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected stream to contain events but it was empty",
        ));
    }

    if len != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected stream to contain exactly one event, observed len={}",
                len
            ),
        ));
    }

    Ok(())
}

/// Checks that an append with a stale expected version fails with
/// `VersionConflict`.
///
/// The test appends one event to a stream at expected version 0 and then
/// appends again, still expecting version 0. The appends run in sequence;
/// see [`test_concurrent_single_stream_appends`] for competing writers.
pub async fn test_stale_expected_version_is_rejected<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "stale_expected_version_is_rejected";

    let store = make_store();
    let stream_id = contract_stream_id(SCENARIO, "shared")?;

    let first_writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_id,
        StreamVersion::new(0),
    )?;
    let first_writes = append_contract_event(SCENARIO, first_writes, &stream_id)?;

    let _ = store
        .append_events(first_writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    let conflicting_writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_id,
        StreamVersion::new(0),
    )?;
    let conflicting_writes = append_contract_event(SCENARIO, conflicting_writes, &stream_id)?;

    match store.append_events(conflicting_writes).await {
        Err(EventStoreError::VersionConflict { .. }) => Ok(()),
        Err(error) => Err(ContractTestFailure::store_error(
            SCENARIO,
            "append_events",
            error,
        )),
        Ok(_) => Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected version conflict but append succeeded",
        )),
    }
}

/// Former name of [`test_stale_expected_version_is_rejected`]. The two
/// appends are sequential, not concurrent.
#[deprecated(note = "use test_stale_expected_version_is_rejected for this sequential check")]
pub async fn test_concurrent_version_conflicts<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    test_stale_expected_version_is_rejected(make_store).await
}

/// Checks that an append with no events validates the whole read set and
/// leaves every stream at the same version, even when repeated.
pub async fn test_empty_append_validates_versions<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S,
    S: EventStore,
{
    const SCENARIO: &str = "empty_append_validates_versions";
    let store = make_store();
    let changed = contract_stream_id(SCENARIO, "changed")?;
    let untouched = contract_stream_id(SCENARIO, "untouched")?;
    let zero = StreamVersion::new(0);
    let one = StreamVersion::new(1);
    let read_set = |version| {
        let writes = register_contract_stream(SCENARIO, StreamWrites::new(), &untouched, zero)?;
        register_contract_stream(SCENARIO, writes, &changed, version)
    };

    // Given one stream that advanced while another stayed empty
    let seed = append_contract_event(SCENARIO, read_set(zero)?, &changed)?;
    let _ = store
        .append_events(seed)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "seed", error))?;

    // When a stale decision emits nothing, it still conflicts on that stream
    match store.append_events(read_set(zero)?).await {
        Err(EventStoreError::VersionConflict {
            stream_id,
            expected,
            actual,
        }) if (&stream_id, expected, actual) == (&changed, zero, one) => {}
        _ => {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                "expected conflict on changed stream at version 1, expected 0",
            ));
        }
    }

    // Then checking a fresh decision succeeds without advancing either stream
    for _ in 0..2 {
        let _ = store
            .append_events(read_set(one)?)
            .await
            .map_err(|error| ContractTestFailure::store_error(SCENARIO, "validate", error))?;
    }
    Ok(())
}

/// Checks that a stale expected version on a stream that receives no event
/// still fails the whole append.
///
/// A command registers every stream in its consistency boundary, including
/// streams it only read. The test registers one such stream at a version it
/// has moved past and a second stream at the right version with an event for
/// it. The store must return `VersionConflict` and leave the second stream
/// empty.
pub async fn test_read_only_participant_conflict_preserves_atomicity<F, S>(
    make_store: F,
) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "read_only_participant_conflict_preserves_atomicity";

    let store = make_store();
    let participant_stream = contract_stream_id(SCENARIO, "participant")?;
    let target_stream = contract_stream_id(SCENARIO, "target")?;

    // Seed the participant to version one. The subsequent command will read it
    // at version zero but emit an event only for the target stream.
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &participant_stream,
        StreamVersion::new(0),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &participant_stream)?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &participant_stream,
        StreamVersion::new(0),
    )?;
    let writes = register_contract_stream(SCENARIO, writes, &target_stream, StreamVersion::new(0))?;
    let writes = append_contract_event(SCENARIO, writes, &target_stream)?;

    match store.append_events(writes).await {
        Err(EventStoreError::VersionConflict { .. }) => {}
        Err(error) => {
            return Err(ContractTestFailure::store_error(
                SCENARIO,
                "append_events",
                error,
            ));
        }
        Ok(_) => {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                "expected stale read-only participant to reject the append",
            ));
        }
    }

    let target_events = store
        .read_stream::<ContractTestEvent>(target_stream)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    let target_events = collect_events(target_events)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    if !target_events.is_empty() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "target stream received events despite a read-only participant conflict",
        ));
    }

    Ok(())
}

/// Checks that a registered stream that receives no event does not block an
/// append when its expected version is current.
///
/// The counterpart of
/// [`test_read_only_participant_conflict_preserves_atomicity`]: the test
/// registers one stream at its true version without writing to it, writes one
/// event to a second stream, and expects that event to be stored.
pub async fn test_current_read_only_participant_allows_write<F, S>(
    make_store: F,
) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "current_read_only_participant_allows_write";

    let store = make_store();
    let participant_stream = contract_stream_id(SCENARIO, "participant")?;
    let target_stream = contract_stream_id(SCENARIO, "target")?;

    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &participant_stream,
        StreamVersion::new(0),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &participant_stream)?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &participant_stream,
        StreamVersion::new(1),
    )?;
    let writes = register_contract_stream(SCENARIO, writes, &target_stream, StreamVersion::new(0))?;
    let writes = append_contract_event(SCENARIO, writes, &target_stream)?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    let target_events = store
        .read_stream::<ContractTestEvent>(target_stream)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    let target_events = collect_events(target_events)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    if target_events.len() != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected target stream to contain one event, observed {}",
                target_events.len()
            ),
        ));
    }

    Ok(())
}

/// Checks that reading a stream returns that stream's events and no others.
///
/// The test writes one event to each of two streams in a single append, then
/// reads each stream and expects one event that carries its own stream ID.
pub async fn test_stream_isolation<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "stream_isolation";

    let store = make_store();
    let left_stream = contract_stream_id(SCENARIO, "left")?;
    let right_stream = contract_stream_id(SCENARIO, "right")?;

    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &left_stream,
        StreamVersion::new(0),
    )?;
    let writes = register_contract_stream(SCENARIO, writes, &right_stream, StreamVersion::new(0))?;
    let writes = append_contract_event(SCENARIO, writes, &left_stream)?;
    let writes = append_contract_event(SCENARIO, writes, &right_stream)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    let left_stream_events = store
        .read_stream::<ContractTestEvent>(left_stream.clone())
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    let left_events = collect_events(left_stream_events)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;

    let right_stream_events = store
        .read_stream::<ContractTestEvent>(right_stream.clone())
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    let right_events = collect_events(right_stream_events)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;

    let left_len = left_events.len();
    if left_len != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "left stream expected exactly one event but observed {}",
                left_len
            ),
        ));
    }

    if left_events
        .iter()
        .any(|event| event.stream_id() != &left_stream)
    {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "left stream read events belonging to another stream",
        ));
    }

    let right_len = right_events.len();
    if right_len != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "right stream expected exactly one event but observed {}",
                right_len
            ),
        ));
    }

    if right_events
        .iter()
        .any(|event| event.stream_id() != &right_stream)
    {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "right stream read events belonging to another stream",
        ));
    }

    Ok(())
}

/// Checks that reading a stream nothing was ever appended to succeeds and
/// yields no events.
pub async fn test_missing_stream_reads<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "missing_stream_reads";

    let store = make_store();
    let stream_id = contract_stream_id(SCENARIO, "ghost")?;

    let stream = store
        .read_stream::<ContractTestEvent>(stream_id.clone())
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;
    let events = collect_events(stream)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "read_stream", error))?;

    if !events.is_empty() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected read_stream to succeed with no events for an untouched stream",
        ));
    }

    Ok(())
}

/// Checks that a version conflict on one stream prevents the write to every
/// stream in the append.
///
/// With two streams at version 1, the test appends one event to each,
/// expecting version 0 for the first and the correct version 1 for the second.
/// The store must return `VersionConflict` and both streams must still hold
/// one event.
pub async fn test_conflict_preserves_atomicity<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "conflict_preserves_atomicity";

    let store = make_store();
    let left_stream = contract_stream_id(SCENARIO, "left")?;
    let right_stream = contract_stream_id(SCENARIO, "right")?;

    // Seed one event per stream so we can introduce a single-stream conflict later.
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &left_stream,
        StreamVersion::new(0),
    )?;
    let writes = register_contract_stream(SCENARIO, writes, &right_stream, StreamVersion::new(0))?;
    let writes = append_contract_event(SCENARIO, writes, &left_stream)?;
    let writes = append_contract_event(SCENARIO, writes, &right_stream)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // Build a batch where the left stream has a stale expected version and the right stream is current.
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &left_stream,
        StreamVersion::new(0),
    )?;
    let writes = register_contract_stream(SCENARIO, writes, &right_stream, StreamVersion::new(1))?;
    let writes = append_contract_event(SCENARIO, writes, &left_stream)?;
    let writes = append_contract_event(SCENARIO, writes, &right_stream)?;

    match store.append_events(writes).await {
        Err(EventStoreError::VersionConflict { .. }) => {
            let left_stream_events = store
                .read_stream::<ContractTestEvent>(left_stream.clone())
                .await
                .map_err(|error| {
                    ContractTestFailure::store_error(SCENARIO, "read_stream", error)
                })?;
            let left_events = collect_events(left_stream_events).await.map_err(|error| {
                ContractTestFailure::store_error(SCENARIO, "read_stream", error)
            })?;
            if left_events.len() != 1 {
                return Err(ContractTestFailure::assertion(
                    SCENARIO,
                    format!(
                        "expected left stream to remain at len=1 after failed append, observed {}",
                        left_events.len()
                    ),
                ));
            }

            let right_stream_events = store
                .read_stream::<ContractTestEvent>(right_stream.clone())
                .await
                .map_err(|error| {
                    ContractTestFailure::store_error(SCENARIO, "read_stream", error)
                })?;
            let right_events = collect_events(right_stream_events).await.map_err(|error| {
                ContractTestFailure::store_error(SCENARIO, "read_stream", error)
            })?;
            if right_events.len() != 1 {
                return Err(ContractTestFailure::assertion(
                    SCENARIO,
                    format!(
                        "expected right stream to remain at len=1 after failed append, observed {}",
                        right_events.len()
                    ),
                ));
            }

            Ok(())
        }
        Err(error) => Err(ContractTestFailure::store_error(
            SCENARIO,
            "append_events",
            error,
        )),
        Ok(_) => Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected version conflict but append succeeded",
        )),
    }
}

/// Checks that full and suffix reads decode stored JSON, not the original
/// Rust value or a type selected by the projection routing name.
///
/// The writer omits a required field. Its stored events fit [`ContractTestEvent`]
/// but can no longer be read as the writer's own type.
pub async fn test_read_stream_decodes_stored_json<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "read_stream_decodes_stored_json";

    #[derive(Clone, Serialize, Deserialize)]
    struct Writer {
        stream_id: StreamId,
        #[serde(skip_serializing)]
        required: u32,
    }

    impl Event for Writer {
        fn stream_id(&self) -> &StreamId {
            &self.stream_id
        }
        fn event_type_name() -> &'static str {
            "Writer"
        }
    }

    let store = make_store();
    let id = contract_stream_id(SCENARIO, "json")?;
    let mut writes =
        register_contract_stream(SCENARIO, StreamWrites::new(), &id, StreamVersion::new(0))?;
    for required in [1, 2] {
        writes = writes
            .append(Writer {
                stream_id: id.clone(),
                required,
            })
            .map_err(|error| ContractTestFailure::builder_error(SCENARIO, "append", error))?;
    }
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    for (skip, expected) in [(0, 2), (1, 1)] {
        let compatible = if skip == 0 {
            store.read_stream::<ContractTestEvent>(id.clone()).await
        } else {
            store
                .read_stream_after::<ContractTestEvent>(id.clone(), StreamVersion::new(skip))
                .await
        };
        let events = collect_events(compatible.map_err(|error| {
            ContractTestFailure::store_error(SCENARIO, "open compatible stream", error)
        })?)
        .await
        .map_err(|error| {
            ContractTestFailure::store_error(SCENARIO, "decode compatible JSON", error)
        })?;
        if events.len() != expected || events.iter().any(|event| event.stream_id() != &id) {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                format!("expected {expected} compatible events for {id}"),
            ));
        }

        let original = if skip == 0 {
            store.read_stream::<Writer>(id.clone()).await
        } else {
            store
                .read_stream_after::<Writer>(id.clone(), StreamVersion::new(skip))
                .await
        };
        let result = match original {
            Ok(stream) => collect_events(stream).await,
            Err(error) => Err(error),
        };
        match result {
            Err(EventStoreError::DeserializationFailed { stream_id, .. }) if stream_id == id => {}
            Err(other) => {
                return Err(ContractTestFailure::store_error(
                    SCENARIO,
                    "decode incomplete JSON",
                    other,
                ));
            }
            Ok(events) => {
                return Err(ContractTestFailure::assertion(
                    SCENARIO,
                    format!(
                        "missing required field went unnoticed: {:?}",
                        events.first().map(|event| event.required)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// An event type whose JSON shape differs from [`ContractTestEvent`] by one
/// required field.
///
/// [`test_read_stream_errors_on_type_mismatch`] reads a stored
/// `ContractTestEvent` as this type to provoke a decoding failure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MismatchedEvent {
    stream_id: StreamId,
    extra_field: String,
}

impl Event for MismatchedEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "MismatchedEvent"
    }
}

/// Checks that a stored event that does not decode into the requested type is
/// reported as `DeserializationFailed`.
///
/// The test appends a [`ContractTestEvent`] and reads the stream as
/// [`MismatchedEvent`], which requires a field the stored JSON lacks. The error
/// may come from `read_stream` itself or as an item of the returned stream.
/// Returning an empty stream, or skipping the event, fails the test: a command
/// that rebuilt its state from a history with a gap would decide on false
/// premises.
///
/// The mismatch is detected through the JSON shape, not the routing name.
/// See [`test_read_stream_decodes_stored_json`] for the compatible case.
pub async fn test_read_stream_errors_on_type_mismatch<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "read_stream_errors_on_type_mismatch";

    let store = make_store();
    let stream_id = contract_stream_id(SCENARIO, "mismatched")?;

    // Write an event using ContractTestEvent
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_id,
        StreamVersion::new(0),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &stream_id)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // Read the same stream but request a different event type. Opening the
    // stream may succeed; the type mismatch surfaces as a per-event decode
    // failure when the stream is consumed. Either path (an open-time error or
    // an item-level error during collection) is acceptable, but the stream
    // must not silently skip an incompatible payload.
    let result = match store.read_stream::<MismatchedEvent>(stream_id).await {
        Ok(stream) => collect_events(stream).await,
        Err(error) => Err(error),
    };

    match result {
        Err(EventStoreError::DeserializationFailed { .. }) => Ok(()),
        Err(other) => Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected DeserializationFailed error, got different error: {}",
                other
            ),
        )),
        Ok(events) if events.is_empty() => Err(ContractTestFailure::assertion(
            SCENARIO,
            "read_stream silently returned empty results instead of erroring on type mismatch",
        )),
        Ok(events) => Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "read_stream returned {} events instead of erroring on type mismatch",
                events.len()
            ),
        )),
    }
}

// NOTE: The old fragmented macros (event_store_contract_tests!, event_reader_contract_tests!)
// have been removed. Use backend_contract_tests! for the required contracts.

/// Generates the whole backend contract suite as Tokio tests for one backend.
///
/// ```
/// use eventcore_memory::InMemoryEventStore;
/// use eventcore_testing::backend_contract_tests;
///
/// fn make_store() -> InMemoryEventStore { InMemoryEventStore::new() }
///
/// backend_contract_tests! {
///     suite = in_memory,
///     make_store = make_store,
///     make_checkpoint_store = || InMemoryEventStore::new(),
///     make_coordinator = InMemoryEventStore::new,
///     snapshots = persistent,
/// }
/// # fn main() {}
/// ```
///
/// # Arguments
///
/// Give these arguments in order. The first four are required. A trailing
/// comma is optional.
///
/// | Argument | Accepts | Requirement |
/// | --- | --- | --- |
/// | `suite` | An identifier | Becomes the name of the generated module, so it must be unique in the enclosing module. |
/// | `make_store` | An expression callable with no arguments | Its result must implement `EventStore` and `EventReader`. |
/// | `make_checkpoint_store` | An expression callable with no arguments | Its result must implement `CheckpointStore`. |
/// | `make_coordinator` | An expression callable with no arguments | Its result must implement `ProjectorCoordinator`. |
/// | `snapshots` | `persistent` (default) or `disabled` | Choose `disabled` if saving succeeds but the store always loads `None`. |
///
/// Each factory expression is a closure or a function path. It must be
/// `Fn() -> T + Send + Sync + Clone + 'static` and its result
/// `Send + Sync + 'static`. One type may serve all three roles. The expression
/// is pasted into every test that uses it, and each test calls it once, so a
/// factory for a durable backend must return a store on fresh storage every
/// time; the [module documentation](crate::contract) says why.
///
/// The generated module imports its parent's items. A factory can name a
/// neighboring function or an imported type. Explicit `self::` and `super::`
/// paths still start inside the generated module.
///
/// # What is generated
///
/// The macro expands to `mod <suite>` containing 34 functions marked
/// `#[tokio::test(flavor = "multi_thread")]`, one per required contract.
/// Run [`test_positioned_decode_failure`](crate::contract::test_positioned_decode_failure)
/// separately for readers that support per-row errors. A generated test is named after the
/// function it calls, without the `test_` prefix and with `_contract`
/// appended: `test_basic_read_write` becomes
/// `<suite>::basic_read_write_contract`. Each one panics with the
/// [`ContractTestFailure`](crate::contract::ContractTestFailure) if the check
/// fails. Later releases may add tests, and a backend that uses the macro then
/// runs them without a change to its test file.
///
/// `snapshots = disabled` replaces the round-trip and monotonicity check with
/// [`test_command_state_snapshot_disabled`](crate::contract::test_command_state_snapshot_disabled).
/// Both modes check missing snapshots, suffix reads and all other contracts.
///
/// The concurrent append tests share a single `make_store()` result between
/// tasks. The [module documentation](crate::contract) lists what a green run
/// leaves unproven.
///
/// # Compile errors
///
/// - An unresolved `tokio` in the expansion: the generated tests name
///   `tokio` directly. Add it to the calling crate's development
///   dependencies with the `macros` and `rt-multi-thread` features.
/// - `no rules expected ...`: an argument is missing, misspelled or out of
///   order.
/// - An unsatisfied trait bound naming `EventStore`, `EventReader`,
///   `CheckpointStore` or `ProjectorCoordinator`: the factory's result does
///   not implement the trait that argument requires.
#[macro_export]
macro_rules! backend_contract_tests {
    (suite = $suite:ident, make_store = $make_store:expr, make_checkpoint_store = $make_checkpoint_store:expr, make_coordinator = $make_coordinator:expr $(, snapshots = $snapshots:ident)? $(,)?) => {
        #[allow(non_snake_case)]
        mod $suite {
            // Callers using only absolute paths need no names from the parent.
            #[allow(unused_imports)]
            use super::*;
            use $crate::contract::{
                test_basic_read_write, test_batch_limiting,
                test_checkpoint_independent_subscriptions,
                test_checkpoint_load_missing_returns_none, test_checkpoint_save_and_load,
                test_checkpoint_update_overwrites, test_command_state_snapshot_load_missing,
                test_concurrent_multi_stream_appends, test_concurrent_single_stream_appends,
                test_conflict_preserves_atomicity, test_coordination_acquire_leadership,
                test_coordination_independent_subscriptions,
                test_coordination_leadership_released_on_guard_drop,
                test_coordination_second_instance_blocked,
                test_current_read_only_participant_allows_write,
                test_empty_append_validates_versions, test_event_ordering_across_streams,
                test_event_type_aliases, test_literal_stream_prefix, test_missing_stream_reads,
                test_position_based_resumption,
                test_read_only_participant_conflict_preserves_atomicity,
                test_read_stream_after_excludes_reconstructed_events,
                test_read_stream_decodes_stored_json, test_read_stream_errors_on_type_mismatch,
                test_selected_decode_failure, test_stale_expected_version_is_rejected,
                test_stream_isolation, test_stream_pattern_char_class,
                test_stream_pattern_filtering, test_stream_pattern_single_char,
                test_stream_prefix_filtering, test_stream_prefix_requires_prefix_match,
            };

            #[tokio::test(flavor = "multi_thread")]
            async fn basic_read_write_contract() {
                test_basic_read_write($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn stale_expected_version_is_rejected_contract() {
                test_stale_expected_version_is_rejected($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn concurrent_single_stream_appends_contract() {
                test_concurrent_single_stream_appends($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn concurrent_multi_stream_appends_contract() {
                test_concurrent_multi_stream_appends($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn empty_append_validates_versions_contract() {
                test_empty_append_validates_versions($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn read_only_participant_conflict_preserves_atomicity_contract() {
                test_read_only_participant_conflict_preserves_atomicity($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn current_read_only_participant_allows_write_contract() {
                test_current_read_only_participant_allows_write($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn stream_isolation_contract() {
                test_stream_isolation($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn missing_stream_reads_contract() {
                test_missing_stream_reads($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn conflict_preserves_atomicity_contract() {
                test_conflict_preserves_atomicity($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn read_stream_decodes_stored_json_contract() {
                test_read_stream_decodes_stored_json($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn read_stream_errors_on_type_mismatch_contract() {
                test_read_stream_errors_on_type_mismatch($make_store)
                    .await
                    .expect("event store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn event_type_aliases_contract() {
                test_event_type_aliases($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn literal_stream_prefix_contract() {
                test_literal_stream_prefix($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn selected_decode_failure_contract() {
                test_selected_decode_failure($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn event_ordering_across_streams_contract() {
                test_event_ordering_across_streams($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn position_based_resumption_contract() {
                test_position_based_resumption($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn stream_prefix_filtering_contract() {
                test_stream_prefix_filtering($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn stream_prefix_requires_prefix_match_contract() {
                test_stream_prefix_requires_prefix_match($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn stream_pattern_filtering_contract() {
                test_stream_pattern_filtering($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn stream_pattern_single_char_contract() {
                test_stream_pattern_single_char($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn stream_pattern_char_class_contract() {
                test_stream_pattern_char_class($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn batch_limiting_contract() {
                test_batch_limiting($make_store)
                    .await
                    .expect("event reader contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn command_state_snapshot_load_missing_contract() {
                test_command_state_snapshot_load_missing($make_store)
                    .await
                    .expect("command state snapshot contract failed");
            }

            $crate::backend_contract_tests!(@snapshot $make_store $(, $snapshots)?);

            #[tokio::test(flavor = "multi_thread")]
            async fn read_stream_after_excludes_reconstructed_events_contract() {
                test_read_stream_after_excludes_reconstructed_events($make_store)
                    .await
                    .expect("event store contract failed");
            }

            // CheckpointStore contract tests
            #[tokio::test(flavor = "multi_thread")]
            async fn checkpoint_save_and_load_contract() {
                test_checkpoint_save_and_load($make_checkpoint_store)
                    .await
                    .expect("checkpoint store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn checkpoint_update_overwrites_contract() {
                test_checkpoint_update_overwrites($make_checkpoint_store)
                    .await
                    .expect("checkpoint store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn checkpoint_load_missing_returns_none_contract() {
                test_checkpoint_load_missing_returns_none($make_checkpoint_store)
                    .await
                    .expect("checkpoint store contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn checkpoint_independent_subscriptions_contract() {
                test_checkpoint_independent_subscriptions($make_checkpoint_store)
                    .await
                    .expect("checkpoint store contract failed");
            }

            // ProjectorCoordinator contract tests
            #[tokio::test(flavor = "multi_thread")]
            async fn coordination_acquire_leadership_contract() {
                test_coordination_acquire_leadership($make_coordinator)
                    .await
                    .expect("coordinator contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn coordination_second_instance_blocked_contract() {
                test_coordination_second_instance_blocked($make_coordinator)
                    .await
                    .expect("coordinator contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn coordination_independent_subscriptions_contract() {
                test_coordination_independent_subscriptions($make_coordinator)
                    .await
                    .expect("coordinator contract failed");
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn coordination_leadership_released_on_guard_drop_contract() {
                test_coordination_leadership_released_on_guard_drop($make_coordinator)
                    .await
                    .expect("coordinator contract failed");
            }
        }
    };
    (@snapshot $make_store:expr $(, persistent)?) => {
        #[tokio::test(flavor = "multi_thread")]
        async fn command_state_snapshot_round_trip_and_monotonic_contract() {
            $crate::contract::test_command_state_snapshot_round_trip_and_monotonic($make_store)
                .await
                .expect("command state snapshot contract failed");
        }
    };
    (@snapshot $make_store:expr, disabled) => {
        #[tokio::test(flavor = "multi_thread")]
        async fn command_state_snapshot_disabled_contract() {
            $crate::contract::test_command_state_snapshot_disabled($make_store)
                .await
                .expect("disabled snapshot contract failed");
        }
    };
}

pub use backend_contract_tests;

/// Checks that previous and current routing names share one ordered cursor.
pub async fn test_event_type_aliases<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S,
    S: EventStore + EventReader,
{
    const SCENARIO: &str = "event_type_aliases";
    #[derive(Clone, Serialize, Deserialize)]
    struct Current(ContractTestEvent);

    impl Event for Current {
        fn stream_id(&self) -> &StreamId {
            self.0.stream_id()
        }
        fn event_type_name() -> &'static str {
            "Current"
        }
        const PREVIOUS_EVENT_TYPE_NAMES: &'static [&'static str] =
            &["Older", "ContractTestEvent", "Current", "ContractTestEvent"];
    }

    // Given compatible JSON under an unrelated name, then old, current and old names
    let store = make_store();
    let stream = contract_stream_id(SCENARIO, "mixed")?;
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream,
        StreamVersion::new(0),
    )?;
    let writes = builder_step(
        SCENARIO,
        "unrelated",
        writes.append(MismatchedEvent {
            stream_id: stream.clone(),
            extra_field: String::new(),
        }),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &stream)?;
    let writes = builder_step(
        SCENARIO,
        "current",
        writes.append(Current(ContractTestEvent::new(stream.clone()))),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &stream)?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|e| ContractTestFailure::store_error(SCENARIO, "append_events", e))?;
    let failed = || {
        ContractTestFailure::assertion(
            SCENARIO,
            "routing keys did not share a single ordered page and cursor",
        )
    };
    let page = EventPage::first(BatchSize::new(2));

    // When reading two selected rows, then resuming from the second
    let first = store
        .read_events::<Current>(EventFilter::all(), page)
        .await
        .map_err(|_| failed())?;
    let [(_, a), (_, b)] = first.as_slice() else {
        return Err(failed());
    };
    let rest = store
        .read_events::<Current>(EventFilter::all(), EventPage::after(*b, BatchSize::new(2)))
        .await
        .map_err(|_| failed())?;
    let [(_, c)] = rest.as_slice() else {
        return Err(failed());
    };

    // Then explicit names still select just one key, and unrelated JSON never matched
    let old = store
        .read_events::<Current>(
            EventFilter::all().with_event_type("ContractTestEvent".into()),
            page,
        )
        .await
        .map_err(|_| failed())?;
    let current = store
        .read_events::<Current>(EventFilter::all().with_event_type("Current".into()), page)
        .await
        .map_err(|_| failed())?;
    let [(_, first_old), (_, last_old)] = old.as_slice() else {
        return Err(failed());
    };
    let [(_, only_current)] = current.as_slice() else {
        return Err(failed());
    };
    if [a, b, c] != [first_old, only_current, last_old] {
        return Err(failed());
    }
    if ![a, b, c].is_sorted_by(|left, right| left.cmp(right).is_lt()) {
        return Err(failed());
    }
    Ok(())
}

/// Checks case-sensitive literal prefix matching before the page limit.
pub async fn test_literal_stream_prefix<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S,
    S: EventStore + EventReader,
{
    const SCENARIO: &str = "literal_stream_prefix";
    let store = make_store();
    // Given near misses for each wildcard and case, before the only match
    for id in ["copyX%1", "copy_abc1", "Copy_%1", "copy_%1"] {
        let stream = StreamId::try_new(id)
            .map_err(|_| ContractTestFailure::assertion(SCENARIO, "invalid stream"))?;
        let writes = register_contract_stream(
            SCENARIO,
            StreamWrites::new(),
            &stream,
            StreamVersion::new(0),
        )?;
        let _ = store
            .append_events(append_contract_event(SCENARIO, writes, &stream)?)
            .await
            .map_err(|e| ContractTestFailure::store_error(SCENARIO, "append_events", e))?;
    }
    // When reading a single event with a prefix containing both SQL wildcards
    let prefix = StreamPrefix::try_new("copy_%")
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "invalid prefix"))?;
    let events = store
        .read_events::<ContractTestEvent>(
            EventFilter::prefix(prefix),
            EventPage::first(BatchSize::new(1)),
        )
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "prefix read failed"))?;
    // Then only the literal, case-sensitive match takes the first slot
    if let [(event, _)] = events.as_slice()
        && event.stream_id().as_ref() == "copy_%1"
    {
        return Ok(());
    }
    Err(ContractTestFailure::assertion(
        SCENARIO,
        format!("expected copy_%1 alone, got {events:?}"),
    ))
}

/// Checks that a page of incompatible selected events is not reported as empty.
pub async fn test_selected_decode_failure<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "selected_decode_failure";
    // Given a selected row without the field required by the new decoder
    let store = make_store();
    let stream = contract_stream_id(SCENARIO, "decode")?;
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream,
        StreamVersion::new(0),
    )?;
    let _ = store
        .append_events(append_contract_event(SCENARIO, writes, &stream)?)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;
    let filter =
        EventFilter::all().with_event_type(ContractTestEvent::event_type_name().to_owned());
    let page = EventPage::first(BatchSize::new(1));

    // When the reader uses the incompatible type for the same selection
    let result = store.read_events::<MismatchedEvent>(filter, page).await;

    // Then the bad row must not disappear or look like the end of the log
    if result.is_ok() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected a decode error for a selected row",
        ));
    }
    Ok(())
}

/// Checks that a decoding error keeps its historical name, position and both neighbors.
///
/// Run this in addition to [`backend_contract_tests!`] when the backend supports
/// per-row decisions. The default [`EventReader::read_event_results`] can only
/// propagate a page failure, so it is not expected to pass this check.
pub async fn test_positioned_decode_failure<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S,
    S: EventStore + EventReader,
{
    const SCENARIO: &str = "positioned_decode_failure";
    #[derive(Clone, Serialize, Deserialize)]
    struct RevisedEvent {
        stream_id: StreamId,
        revision: u32,
    }
    impl Event for RevisedEvent {
        fn stream_id(&self) -> &StreamId {
            &self.stream_id
        }
        fn event_type_name() -> &'static str {
            "RevisedEvent"
        }
        const PREVIOUS_EVENT_TYPE_NAMES: &'static [&'static str] = &["ContractTestEvent"];
    }

    // Given two current rows surrounding a historical one without a revision
    let store = make_store();
    let stream = contract_stream_id(SCENARIO, "mixed")?;
    let event = |revision| RevisedEvent {
        stream_id: stream.clone(),
        revision,
    };
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream,
        StreamVersion::new(0),
    )?;
    let writes = builder_step(SCENARIO, "first", writes.append(event(1)))?;
    let writes = append_contract_event(SCENARIO, writes, &stream)?;
    let writes = builder_step(SCENARIO, "last", writes.append(event(3)))?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;
    let page = EventPage::first(BatchSize::new(3));
    let originals = |name: &str| {
        store.read_events::<ContractTestEvent>(
            EventFilter::all().with_event_type(name.to_owned()),
            page,
        )
    };
    let failed = || ContractTestFailure::assertion(SCENARIO, "failed to read original positions");
    let current = originals("RevisedEvent").await.map_err(|_| failed())?;
    let historical = originals("ContractTestEvent").await.map_err(|_| failed())?;
    let ([(_, before), (_, after)], [(_, middle)]) = (current.as_slice(), historical.as_slice())
    else {
        return Err(failed());
    };

    // When reading through the alias with a decoder that requires revision
    let rows = store
        .read_event_results::<RevisedEvent>(EventFilter::all(), page)
        .await
        .map_err(|_| {
            ContractTestFailure::assertion(
                SCENARIO,
                "expected a positioned error, not a failed page",
            )
        })?;

    // Then even the error identifies exactly the original row
    if let [Ok((first, a)), Err(error), Ok((last, c))] = rows.as_slice()
        && [first.revision, last.revision] == [1, 3]
        && error.stream_id == stream
        && error.event_type == ContractTestEvent::event_type_name()
        && !error.detail.is_empty()
        && [a, &error.position, c] == [before, middle, after]
    {
        return Ok(());
    }
    Err(ContractTestFailure::assertion(
        SCENARIO,
        "expected a positioned error between both valid events",
    ))
}

/// Checks that `read_events` returns events of all streams in the order they
/// were appended.
///
/// The test appends one event to each of three streams in three separate
/// appends, reads the first page with no filter, and expects exactly those
/// three events in append order. It therefore fails on a store that already
/// holds events.
pub async fn test_event_ordering_across_streams<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "event_ordering_across_streams";

    let store = make_store();

    // Given: Three streams with events appended in specific order
    let stream_a = contract_stream_id(SCENARIO, "stream-a")?;
    let stream_b = contract_stream_id(SCENARIO, "stream-b")?;
    let stream_c = contract_stream_id(SCENARIO, "stream-c")?;

    // Append event to stream A
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_a,
        StreamVersion::new(0),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &stream_a)?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // Append event to stream B
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_b,
        StreamVersion::new(0),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &stream_b)?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // Append event to stream C
    let writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream_c,
        StreamVersion::new(0),
    )?;
    let writes = append_contract_event(SCENARIO, writes, &stream_c)?;
    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // When: Reading all events via EventReader with no position filter
    let filter = EventFilter::all();
    let page = EventPage::first(BatchSize::new(100));
    let events = store
        .read_events::<ContractTestEvent>(filter, page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(SCENARIO, "read_events failed to read events")
        })?;

    // Then: Events are returned in global append order (A, B, C)
    if events.len() != 3 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!("expected 3 events but got {}", events.len()),
        ));
    }

    // And: Verify complete ordering across all three streams
    let (first_event, _) = &events[0];
    if first_event.stream_id() != &stream_a {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected first event from stream_a but got from {:?}",
                first_event.stream_id()
            ),
        ));
    }

    let (second_event, _) = &events[1];
    if second_event.stream_id() != &stream_b {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected second event from stream_b but got from {:?}",
                second_event.stream_id()
            ),
        ));
    }

    let (third_event, _) = &events[2];
    if third_event.stream_id() != &stream_c {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected third event from stream_c but got from {:?}",
                third_event.stream_id()
            ),
        ));
    }

    Ok(())
}

/// Checks that a page read after a position starts with the next event.
///
/// The test appends five events, takes the position of the third from an
/// unfiltered first page, and reads after it. It expects the remaining two
/// events, each at a position greater than the one given and in ascending
/// order. A projector resumes from its checkpoint this way, so an inclusive
/// bound would deliver its last event twice.
pub async fn test_position_based_resumption<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "position_based_resumption";

    let store = make_store();

    // Given: Events at positions 0, 1, 2, 3, 4 (5 events total)
    let stream = contract_stream_id(SCENARIO, "stream")?;

    let mut writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream,
        StreamVersion::new(0),
    )?;

    // Append 5 events
    for _ in 0..5 {
        writes = append_contract_event(SCENARIO, writes, &stream)?;
    }

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // Get position of third event (index 2, position 2)
    let filter = EventFilter::all();
    let page = EventPage::first(BatchSize::new(100));
    let all_events = store
        .read_events::<ContractTestEvent>(filter.clone(), page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(SCENARIO, "read_events failed to read events")
        })?;

    let (_third_event, third_position) = &all_events[2];

    // When: Reading events after position 2
    let page_after = EventPage::after(*third_position, BatchSize::new(100));
    let events_after = store
        .read_events::<ContractTestEvent>(filter, page_after)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(
                SCENARIO,
                "read_events failed when reading after position",
            )
        })?;

    // Then: Only events at positions 3 and 4 are returned (2 events)
    if events_after.len() != 2 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected 2 events after position {} but got {}",
                third_position,
                events_after.len()
            ),
        ));
    }

    // And: Position 2 event is NOT included (verify exclusivity)
    for (_event, position) in events_after.iter() {
        if *position == *third_position {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                format!(
                    "expected position {} to be excluded but it was included in results",
                    third_position
                ),
            ));
        }
    }

    // And: Returned event positions are greater than third_position and in ascending order
    let (_event1, pos1) = &events_after[0];
    let (_event2, pos2) = &events_after[1];

    if *pos1 <= *third_position {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected first returned position to be > {} but got {}",
                third_position, pos1
            ),
        ));
    }

    if *pos2 <= *pos1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected positions to be in ascending order but {} <= {}",
                pos2, pos1
            ),
        ));
    }

    Ok(())
}

/// Checks that a stream-prefix filter returns the events of matching streams
/// only.
///
/// With events on two streams that begin with `account-` and one that begins
/// with `order-`, a read filtered by the prefix `account-` must return exactly
/// the two account events.
pub async fn test_stream_prefix_filtering<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "stream_prefix_filtering";

    let store = make_store();

    // Given: Events on streams with IDs that actually start with "account-" or "order-"
    let account_1 = StreamId::try_new(format!("account-1-{}", Uuid::now_v7())).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;
    let account_2 = StreamId::try_new(format!("account-2-{}", Uuid::now_v7())).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;
    let order_1 = StreamId::try_new(format!("order-1-{}", Uuid::now_v7())).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;

    let mut writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &account_1,
        StreamVersion::new(0),
    )?;
    writes = register_contract_stream(SCENARIO, writes, &account_2, StreamVersion::new(0))?;
    writes = register_contract_stream(SCENARIO, writes, &order_1, StreamVersion::new(0))?;

    writes = append_contract_event(SCENARIO, writes, &account_1)?;
    writes = append_contract_event(SCENARIO, writes, &account_2)?;
    writes = append_contract_event(SCENARIO, writes, &order_1)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // When: Reading with prefix filter "account-"
    let prefix = StreamPrefix::try_new("account-").map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("failed to create stream prefix: {}", e))
    })?;
    let filter = EventFilter::prefix(prefix);
    let page = EventPage::first(BatchSize::new(100));
    let events = store
        .read_events::<ContractTestEvent>(filter, page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(SCENARIO, "read_events failed with stream prefix filter")
        })?;

    // Then: Only events from account-1 and account-2 are returned
    if events.len() != 2 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected 2 events from account-* streams but got {}",
                events.len()
            ),
        ));
    }

    // And: All events are from streams starting with "account-"
    for (event, _) in events.iter() {
        let stream_id_str = event.stream_id().as_ref();
        if !stream_id_str.starts_with("account-") {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                format!(
                    "expected all events from streams starting with 'account-' but found event from {}",
                    stream_id_str
                ),
            ));
        }
    }

    // And: order-1 events are filtered out (verified by length check above)

    Ok(())
}

/// Checks that a stream-prefix filter matches at the start of the stream ID
/// and not anywhere inside it.
///
/// With events on `account-123-…`, `my-account-456-…` and `order-789-…`, the
/// prefix `account-` must return the first stream's event alone.
///
/// [`test_literal_stream_prefix`] covers `_`, `%` and letter case.
pub async fn test_stream_prefix_requires_prefix_match<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "stream_prefix_requires_prefix_match";

    let store = make_store();

    // Given: Three streams with actual prefixes: "account-123", "my-account-456", "order-789"
    // We want to verify that prefix "account-" matches ONLY "account-123", not "my-account-456"
    let account_stream =
        StreamId::try_new(format!("account-123-{}", Uuid::now_v7())).map_err(|e| {
            ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
        })?;
    let my_account_stream = StreamId::try_new(format!("my-account-456-{}", Uuid::now_v7()))
        .map_err(|e| {
            ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
        })?;
    let order_stream = StreamId::try_new(format!("order-789-{}", Uuid::now_v7())).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;

    let mut writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &account_stream,
        StreamVersion::new(0),
    )?;
    writes = register_contract_stream(SCENARIO, writes, &my_account_stream, StreamVersion::new(0))?;
    writes = register_contract_stream(SCENARIO, writes, &order_stream, StreamVersion::new(0))?;

    writes = append_contract_event(SCENARIO, writes, &account_stream)?;
    writes = append_contract_event(SCENARIO, writes, &my_account_stream)?;
    writes = append_contract_event(SCENARIO, writes, &order_stream)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // When: Reading with prefix filter "account-"
    let prefix = StreamPrefix::try_new("account-").map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("failed to create stream prefix: {}", e))
    })?;
    let filter = EventFilter::prefix(prefix);
    let page = EventPage::first(BatchSize::new(100));
    let events = store
        .read_events::<ContractTestEvent>(filter, page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(SCENARIO, "read_events failed with stream prefix filter")
        })?;

    // Then: ONLY "account-123" stream should be returned (not "my-account-456")
    if events.len() != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected exactly 1 event from account-* prefix but got {} (bug: implementation uses contains() instead of starts_with())",
                events.len()
            ),
        ));
    }

    // And: The event must be from a stream starting with "account-123"
    let (event, _) = &events[0];
    let stream_id_str = event.stream_id().as_ref();
    if !stream_id_str.starts_with("account-123") {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected event from stream starting with 'account-123' but got from {}",
                stream_id_str
            ),
        ));
    }

    // And: Verify it's NOT from my-account-456 (proves we're not doing substring matching)
    if stream_id_str.starts_with("my-account-456") {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "BUG EXPOSED: got event from stream starting with 'my-account-456' when filtering for prefix 'account-' - implementation must use prefix matching from the start of the stream ID",
        ));
    }

    Ok(())
}

/// Checks that a glob pattern with `*` selects matching streams, and that the
/// pattern is applied before the page limit.
///
/// The test appends fifty events on `order-…` streams followed by two on
/// `account-…` streams, then reads with the pattern `account-*` and a limit of
/// ten. It expects the two account events. A store that takes the first ten
/// events and filters afterwards returns none.
pub async fn test_stream_pattern_filtering<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "stream_pattern_filtering";

    let store = make_store();
    let run = Uuid::now_v7();

    // Given: many non-matching "order-*" streams followed by two matching
    // "account-*" streams. The non-matching events alone exceed the page limit.
    let mut writes = StreamWrites::new();
    let mut order_streams = Vec::new();
    for _ in 0..50 {
        let order = StreamId::try_new(format!("order-{}", Uuid::now_v7())).map_err(|e| {
            ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
        })?;
        writes = register_contract_stream(SCENARIO, writes, &order, StreamVersion::new(0))?;
        order_streams.push(order);
    }

    let account_1 = StreamId::try_new(format!("account-1-{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;
    let account_2 = StreamId::try_new(format!("account-2-{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;
    writes = register_contract_stream(SCENARIO, writes, &account_1, StreamVersion::new(0))?;
    writes = register_contract_stream(SCENARIO, writes, &account_2, StreamVersion::new(0))?;

    for order in &order_streams {
        writes = append_contract_event(SCENARIO, writes, order)?;
    }
    writes = append_contract_event(SCENARIO, writes, &account_1)?;
    writes = append_contract_event(SCENARIO, writes, &account_2)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // When: Reading with glob pattern "account-*" and a page limit smaller than
    // the number of non-matching events that precede the matches.
    let pattern = StreamPattern::try_new("account-*").map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("failed to create stream pattern: {}", e))
    })?;
    let filter = EventFilter::pattern(pattern);
    let page = EventPage::first(BatchSize::new(10));
    let events = store
        .read_events::<ContractTestEvent>(filter, page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(
                SCENARIO,
                "read_events failed with stream pattern filter",
            )
        })?;

    // Then: exactly the two "account-*" events are returned. If the limit were
    // applied before filtering, this would be zero.
    if events.len() != 2 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected exactly 2 events matching glob 'account-*' but got {} (pattern filter must be applied before the page limit)",
                events.len()
            ),
        ));
    }

    for (event, _) in events.iter() {
        let stream_id_str = event.stream_id().as_ref();
        if !stream_id_str.starts_with("account-") {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                format!(
                    "expected all events from streams matching 'account-*' but found event from {}",
                    stream_id_str
                ),
            ));
        }
    }

    Ok(())
}

/// Checks that `?` in a glob pattern matches exactly one character.
///
/// The pattern `account-?<suffix>` must match the stream with one character
/// between `account-` and the suffix, and neither the stream with two nor a
/// stream that begins with `order-`.
pub async fn test_stream_pattern_single_char<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "stream_pattern_single_char";

    let store = make_store();
    let run = Uuid::now_v7();

    // Given: one single-char-suffix stream, one two-char-suffix stream, one order.
    let account_x = StreamId::try_new(format!("account-x{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;
    let account_xy = StreamId::try_new(format!("account-xy{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;
    let order = StreamId::try_new(format!("order-z{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;

    let mut writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &account_x,
        StreamVersion::new(0),
    )?;
    writes = register_contract_stream(SCENARIO, writes, &account_xy, StreamVersion::new(0))?;
    writes = register_contract_stream(SCENARIO, writes, &order, StreamVersion::new(0))?;

    writes = append_contract_event(SCENARIO, writes, &account_x)?;
    writes = append_contract_event(SCENARIO, writes, &account_xy)?;
    writes = append_contract_event(SCENARIO, writes, &order)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // When: Reading with glob pattern "account-?{run}" (single char between
    // "account-" and the run suffix).
    let pattern = StreamPattern::try_new(format!("account-?{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("failed to create stream pattern: {}", e))
    })?;
    let filter = EventFilter::pattern(pattern);
    let page = EventPage::first(BatchSize::new(100));
    let events = store
        .read_events::<ContractTestEvent>(filter, page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(
                SCENARIO,
                "read_events failed with stream pattern filter",
            )
        })?;

    // Then: only "account-x{run}" matches (single char). "account-xy{run}" has
    // two chars; "order-z{run}" has the wrong prefix.
    if events.len() != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected exactly 1 event matching glob 'account-?{run}' but got {}",
                events.len()
            ),
        ));
    }

    let (event, _) = &events[0];
    let stream_id_str = event.stream_id().as_ref();
    if stream_id_str != account_x.as_ref() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected the single-character match {} but got {}",
                account_x.as_ref(),
                stream_id_str
            ),
        ));
    }

    Ok(())
}

/// Checks that a bracketed character class in a glob pattern matches one
/// character from the set.
///
/// The pattern `account-[0-9]*` must match `account-7-…` and not `account-a-…`.
/// Also compares class punctuation, ranges and recursive components against
/// [`StreamPattern::matches`] so backends cannot substitute a different dialect.
pub async fn test_stream_pattern_char_class<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "stream_pattern_char_class";

    let store = make_store();
    let run = Uuid::now_v7().simple().to_string();

    // Given: a digit-prefixed account stream and a letter-prefixed account stream.
    let digit_stream = StreamId::try_new(format!("account-7-{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;
    let letter_stream = StreamId::try_new(format!("account-a-{run}")).map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("invalid stream id: {}", e))
    })?;

    let mut writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &digit_stream,
        StreamVersion::new(0),
    )?;
    writes = register_contract_stream(SCENARIO, writes, &letter_stream, StreamVersion::new(0))?;

    writes = append_contract_event(SCENARIO, writes, &digit_stream)?;
    writes = append_contract_event(SCENARIO, writes, &letter_stream)?;

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // When: Reading with glob pattern "account-[0-9]*".
    let pattern = StreamPattern::try_new("account-[0-9]*").map_err(|e| {
        ContractTestFailure::assertion(SCENARIO, format!("failed to create stream pattern: {}", e))
    })?;
    let filter = EventFilter::pattern(pattern);
    let page = EventPage::first(BatchSize::new(100));
    let events = store
        .read_events::<ContractTestEvent>(filter, page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(
                SCENARIO,
                "read_events failed with stream pattern filter",
            )
        })?;

    // Then: only the digit-prefixed stream matches.
    if events.len() != 1 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected exactly 1 event matching glob 'account-[0-9]*' but got {}",
                events.len()
            ),
        ));
    }

    let (event, _) = &events[0];
    let stream_id_str = event.stream_id().as_ref();
    if stream_id_str != digit_stream.as_ref() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected the digit-prefixed match {} but got {}",
                digit_stream.as_ref(),
                stream_id_str
            ),
        ));
    }

    // Given punctuation, Unicode and paths that distinguish glob dialects,
    let mut streams = Vec::new();
    let mut writes = StreamWrites::new();
    for suffix in [
        "0", "1", "!", "^", "a", "B", "\\", "d", "-", ":", "é", "💡", "x", "a/x", "a/b/x", "ax",
        "a/", "a/b",
    ] {
        let id = StreamId::try_new(format!("{run}/{suffix}"))
            .map_err(|e| ContractTestFailure::assertion(SCENARIO, e.to_string()))?;
        writes = register_contract_stream(SCENARIO, writes, &id, StreamVersion::new(0))?;
        streams.push(id);
    }
    for id in &streams {
        writes = append_contract_event(SCENARIO, writes, id)?;
    }
    let _ = store
        .append_events(writes)
        .await
        .map_err(|e| ContractTestFailure::store_error(SCENARIO, "append_events", e))?;

    // When reading these streams through a backend's query language,
    for glob in [
        "[!0]",
        "[^0]",
        "[!-0]",
        r"[\d]",
        r"[a\-]",
        "[[:alpha:]]",
        "[]0]",
        "[!]0]",
        "[0-9-]",
        "[a-z]",
        "[à-ÿ]",
        "[💡]",
        "[z-a]",
        "[!z-a]",
        "[z-a0]",
        // PostgreSQL cannot bind a literal NUL in a text parameter.
        "x\0",
        "[\x000]",
        // *x includes ax; */x requires the separator; **/x also includes x.
        "*x",
        "*/x",
        "**/x",
        "a/**/x",
        "a/**",
        "?",
    ] {
        let pattern = StreamPattern::try_new(format!("{run}/{glob}"))
            .map_err(|e| ContractTestFailure::assertion(SCENARIO, e.to_string()))?;
        let mut expected: Vec<_> = streams
            .iter()
            .map(StreamId::as_ref)
            .filter(|id| pattern.matches(id))
            .collect();
        let events = store
            .read_events::<ContractTestEvent>(EventFilter::pattern(pattern), page)
            .await
            .map_err(|_| {
                ContractTestFailure::assertion(SCENARIO, format!("read failed for {glob:?}"))
            })?;
        let mut actual: Vec<_> = events
            .iter()
            .map(|(event, _)| event.stream_id().as_ref())
            .collect();
        // Then compare membership, not the order of independent streams.
        expected.sort();
        actual.sort();
        if actual != expected {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                format!("{glob:?}: expected {expected:?}, got {actual:?}"),
            ));
        }
    }
    Ok(())
}

/// Checks that `read_events` returns no more events than the page limit.
///
/// With twenty events stored, a first page limited to ten must contain exactly
/// ten. The test counts the events and does not check which ten were returned.
pub async fn test_batch_limiting<F, S>(make_store: F) -> ContractTestResult
where
    F: Fn() -> S + Send + Sync + Clone + 'static,
    S: EventStore + EventReader + Send + Sync + 'static,
{
    const SCENARIO: &str = "batch_limiting";

    let store = make_store();

    // Given: 20 events in the store
    let stream = contract_stream_id(SCENARIO, "stream")?;

    let mut writes = register_contract_stream(
        SCENARIO,
        StreamWrites::new(),
        &stream,
        StreamVersion::new(0),
    )?;

    // Append 20 events
    for _ in 0..20 {
        writes = append_contract_event(SCENARIO, writes, &stream)?;
    }

    let _ = store
        .append_events(writes)
        .await
        .map_err(|error| ContractTestFailure::store_error(SCENARIO, "append_events", error))?;

    // When: Read events with limit of 10
    let filter = EventFilter::all();
    let page = EventPage::first(BatchSize::new(10));
    let events = store
        .read_events::<ContractTestEvent>(filter, page)
        .await
        .map_err(|_error| {
            ContractTestFailure::assertion(SCENARIO, "read_events failed with limit")
        })?;

    // Then: Exactly 10 events are returned
    if events.len() != 10 {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!("expected exactly 10 events but got {}", events.len()),
        ));
    }

    // And: Events are the FIRST 10 in global order
    // (We verify this by checking we got exactly 10 events - the implementation
    // must return events in order, so if we got 10 events they must be the first 10)

    Ok(())
}

// ============================================================================
// CheckpointStore Contract Tests
// ============================================================================

/// Checks that a position saved under a projector name is the position loaded
/// for that name.
pub async fn test_checkpoint_save_and_load<F, CS>(make_checkpoint_store: F) -> ContractTestResult
where
    F: Fn() -> CS + Send + Sync + Clone + 'static,
    CS: CheckpointStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "checkpoint_save_and_load";

    let store = make_checkpoint_store();

    // Given: A subscription name and position
    let subscription_name = format!("contract::{}::{}", SCENARIO, Uuid::now_v7());
    let position = StreamPosition::new(Uuid::now_v7());

    // When: Saving the checkpoint
    store
        .save(&subscription_name, position)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "save failed"))?;

    // Then: Loading returns the saved position
    let loaded = store
        .load(&subscription_name)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "load failed"))?;

    if loaded != Some(position) {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected loaded position {:?} but got {:?}",
                Some(position),
                loaded
            ),
        ));
    }

    Ok(())
}

/// Checks that saving a second position under the same name replaces the
/// first.
pub async fn test_checkpoint_update_overwrites<F, CS>(
    make_checkpoint_store: F,
) -> ContractTestResult
where
    F: Fn() -> CS + Send + Sync + Clone + 'static,
    CS: CheckpointStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "checkpoint_update_overwrites";

    let store = make_checkpoint_store();

    // Given: A subscription with an initial checkpoint
    let subscription_name = format!("contract::{}::{}", SCENARIO, Uuid::now_v7());
    let first_position = StreamPosition::new(Uuid::now_v7());

    store
        .save(&subscription_name, first_position)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "first save failed"))?;

    // When: Saving a new position
    let second_position = StreamPosition::new(Uuid::now_v7());
    store
        .save(&subscription_name, second_position)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "second save failed"))?;

    // Then: Loading returns the new position, not the old one
    let loaded = store
        .load(&subscription_name)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "load failed"))?;

    if loaded != Some(second_position) {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "expected updated position {:?} but got {:?}",
                Some(second_position),
                loaded
            ),
        ));
    }

    Ok(())
}

/// Checks that loading a name nothing was saved under returns `Ok(None)` and
/// not an error.
///
/// A projector that has never run starts from the beginning on this answer.
pub async fn test_checkpoint_load_missing_returns_none<F, CS>(
    make_checkpoint_store: F,
) -> ContractTestResult
where
    F: Fn() -> CS + Send + Sync + Clone + 'static,
    CS: CheckpointStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "checkpoint_load_missing_returns_none";

    let store = make_checkpoint_store();

    // Given: A subscription name that has never been saved
    let subscription_name = format!("contract::{}::ghost::{}", SCENARIO, Uuid::now_v7());

    // When: Loading the checkpoint
    let loaded = store
        .load(&subscription_name)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "load failed"))?;

    // Then: None is returned
    if loaded.is_some() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!("expected None for missing checkpoint but got {:?}", loaded),
        ));
    }

    Ok(())
}

/// Checks that positions saved under two names do not affect each other.
pub async fn test_checkpoint_independent_subscriptions<F, CS>(
    make_checkpoint_store: F,
) -> ContractTestResult
where
    F: Fn() -> CS + Send + Sync + Clone + 'static,
    CS: CheckpointStore + Send + Sync + 'static,
{
    const SCENARIO: &str = "checkpoint_independent_subscriptions";

    let store = make_checkpoint_store();

    // Given: Two subscription names
    let subscription_a = format!("contract::{}::sub-a::{}", SCENARIO, Uuid::now_v7());
    let subscription_b = format!("contract::{}::sub-b::{}", SCENARIO, Uuid::now_v7());

    let position_a = StreamPosition::new(Uuid::now_v7());
    let position_b = StreamPosition::new(Uuid::now_v7());

    // When: Saving different positions for each
    store
        .save(&subscription_a, position_a)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "save A failed"))?;

    store
        .save(&subscription_b, position_b)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "save B failed"))?;

    // Then: Each subscription loads its own position
    let loaded_a = store
        .load(&subscription_a)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "load A failed"))?;

    let loaded_b = store
        .load(&subscription_b)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "load B failed"))?;

    if loaded_a != Some(position_a) {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "subscription A: expected {:?} but got {:?}",
                Some(position_a),
                loaded_a
            ),
        ));
    }

    if loaded_b != Some(position_b) {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            format!(
                "subscription B: expected {:?} but got {:?}",
                Some(position_b),
                loaded_b
            ),
        ));
    }

    Ok(())
}

// ============================================================================
// ProjectorCoordinator Contract Tests
// ============================================================================

/// Checks that `try_acquire` grants leadership of a name that nobody holds.
pub async fn test_coordination_acquire_leadership<F, C>(make_coordinator: F) -> ContractTestResult
where
    F: Fn() -> C + Send + Sync + Clone + 'static,
    C: ProjectorCoordinator + Send + Sync + 'static,
{
    const SCENARIO: &str = "coordination_acquire_leadership";

    let coordinator = make_coordinator();

    // Given: A unique subscription name (no existing leadership)
    let subscription_name = format!("contract::{}::{}", SCENARIO, Uuid::now_v7());

    // When: Attempting to acquire leadership
    let result = coordinator.try_acquire(&subscription_name).await;

    // Then: Acquisition succeeds (returns Ok with guard)
    if result.is_err() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected first instance to acquire leadership successfully, but try_acquire failed",
        ));
    }

    Ok(())
}

/// Checks that `try_acquire` reports contention, not an operational error,
/// while another guard for the same name is alive.
///
/// Both attempts go through one coordinator value in one process. The call
/// must return: a `try_acquire` that waits for the holder hangs this test. The
/// test says nothing about two coordinator values or two processes. Test
/// that scope separately, as the SQLite file leadership tests do.
pub async fn test_coordination_second_instance_blocked<F, C>(
    make_coordinator: F,
) -> ContractTestResult
where
    F: Fn() -> C + Send + Sync + Clone + 'static,
    C: ProjectorCoordinator + Send + Sync + 'static,
{
    const SCENARIO: &str = "coordination_second_instance_blocked";

    let coordinator = make_coordinator();

    // Given: A unique subscription name
    let subscription_name = format!("contract::{}::{}", SCENARIO, Uuid::now_v7());

    // And: First instance acquires leadership
    let _first_guard = coordinator
        .try_acquire(&subscription_name)
        .await
        .map_err(|_| {
            ContractTestFailure::assertion(SCENARIO, "first instance failed to acquire leadership")
        })?;

    // When: Second instance attempts to acquire leadership while first holds it
    let second_result = coordinator.try_acquire(&subscription_name).await;

    // Then: Standby is distinguishable from an unavailable coordinator.
    if !second_result.is_err_and(|error| C::is_contention(&error)) {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected the coordinator to report another leader via is_contention",
        ));
    }

    Ok(())
}

/// Checks that holding leadership of one name does not prevent acquiring
/// another.
pub async fn test_coordination_independent_subscriptions<F, C>(
    make_coordinator: F,
) -> ContractTestResult
where
    F: Fn() -> C + Send + Sync + Clone + 'static,
    C: ProjectorCoordinator + Send + Sync + 'static,
{
    const SCENARIO: &str = "coordination_independent_subscriptions";

    let coordinator = make_coordinator();

    // Given: Two unique subscription names (different projectors)
    let subscription_a = format!("contract::{}::projector-A::{}", SCENARIO, Uuid::now_v7());
    let subscription_b = format!("contract::{}::projector-B::{}", SCENARIO, Uuid::now_v7());

    // And: First projector acquires leadership for subscription A
    let _guard_a = coordinator
        .try_acquire(&subscription_a)
        .await
        .map_err(|_| {
            ContractTestFailure::assertion(
                SCENARIO,
                "projector-A failed to acquire leadership for its subscription",
            )
        })?;

    // When: Second projector attempts to acquire leadership for subscription B
    // (while first projector still holds leadership for A)
    let result_b = coordinator.try_acquire(&subscription_b).await;

    // Then: Second acquisition succeeds (different subscriptions are independent)
    if result_b.is_err() {
        return Err(ContractTestFailure::assertion(
            SCENARIO,
            "expected projector-B to acquire leadership for its own subscription, but try_acquire failed - different projectors should have independent coordination",
        ));
    }

    Ok(())
}

/// Checks immediate handoff after explicit release and eventual handoff
/// after dropping a guard. Process death without `Drop` is not simulated.
pub async fn test_coordination_leadership_released_on_guard_drop<F, C>(
    make_coordinator: F,
) -> ContractTestResult
where
    F: Fn() -> C + Send + Sync + Clone + 'static,
    C: ProjectorCoordinator + Send + Sync + 'static,
{
    const SCENARIO: &str = "coordination_leadership_released_on_guard_drop";

    let coordinator = make_coordinator();

    // Given: A unique subscription name
    let subscription_name = format!("contract::{}::{}", SCENARIO, Uuid::now_v7());

    // When: The owner waits for an acknowledged release
    let guard = coordinator
        .try_acquire(&subscription_name)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "first acquisition failed"))?;
    coordinator
        .release(guard)
        .await
        .map_err(|_| ContractTestFailure::assertion(SCENARIO, "explicit release failed"))?;

    // Then: The next attempt must succeed immediately.
    let successor = coordinator
        .try_acquire(&subscription_name)
        .await
        .map_err(|_| {
            ContractTestFailure::assertion(SCENARIO, "name still held after explicit release")
        })?;

    // And: A cancelled owner's disconnect may take time to reach a server.
    drop(successor);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if coordinator.try_acquire(&subscription_name).await.is_ok() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(ContractTestFailure::assertion(
                SCENARIO,
                "name still held after guard drop",
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}
