use std::collections::HashMap;
use std::error::Error;

use eventcore_sqlite::{SqliteEventStore, rusqlite};
use eventcore_testing::contract::ContractTestEvent;
use eventcore_types::{
    BatchSize, CommandStateSnapshot, CommandStateSnapshotId, Event, EventFilter, EventPage,
    EventReader, EventStore, EventStoreError, Operation, StreamId, StreamVersion, StreamWrites,
    collect_events,
};

fn assert_failure<C: Error + 'static>(error: &EventStoreError, expected: Operation) {
    let EventStoreError::StoreFailure { operation, .. } = error else {
        panic!("expected a store failure, got {error:?}");
    };
    assert_eq!(*operation, expected);
    assert!(
        error.source().is_some_and(|cause| cause.is::<C>()),
        "{error:?}"
    );
}

#[tokio::test]
async fn missing_tables_preserve_the_sqlite_error_and_identify_the_operation() {
    // Given a store that has not been migrated
    let store = SqliteEventStore::in_memory().expect("open");
    let stream_id = StreamId::try_new("accounts::one").expect("stream ID");
    let snapshot_id = CommandStateSnapshotId::try_new("accounts::state").expect("snapshot ID");
    let writes = StreamWrites::new()
        .register_stream(stream_id.clone(), StreamVersion::new(0))
        .expect("register stream");

    // When each operation encounters a missing table
    let stream = store
        .read_stream::<ContractTestEvent>(stream_id)
        .await
        .expect("start read");
    let read = collect_events(stream).await.expect_err("missing events");
    let global = store
        .read_events::<ContractTestEvent>(EventFilter::all(), EventPage::first(BatchSize::new(1)))
        .await
        .expect_err("missing events");
    let append = store
        .append_events(writes)
        .await
        .err()
        .expect("missing events");
    let load = store
        .load_command_state_snapshot(snapshot_id.clone())
        .await
        .expect_err("missing snapshots");
    let save = store
        .save_command_state_snapshot(
            snapshot_id,
            CommandStateSnapshot::new(serde_json::json!({}), HashMap::new()),
        )
        .await
        .expect_err("missing snapshots");

    // Then callers can distinguish the operations and inspect the driver error
    assert_failure::<rusqlite::Error>(&read, Operation::ReadStream);
    assert_failure::<rusqlite::Error>(&global, Operation::ReadEvents);
    assert_failure::<rusqlite::Error>(&append, Operation::AppendEvents);
    assert_failure::<rusqlite::Error>(&load, Operation::LoadCommandStateSnapshot);
    assert_failure::<rusqlite::Error>(&save, Operation::SaveCommandStateSnapshot);
}

#[tokio::test]
async fn snapshot_and_append_failures_are_distinct_when_beginning_a_transaction() {
    // Given a connection already in a transaction, so a nested BEGIN will fail
    let conn = rusqlite::Connection::open_in_memory().expect("open");
    conn.execute_batch("BEGIN").expect("begin");
    let store = SqliteEventStore::from_connection(conn);

    // When both writes try to start a transaction
    let save = store
        .save_command_state_snapshot(
            CommandStateSnapshotId::try_new("accounts::state").expect("snapshot ID"),
            CommandStateSnapshot::new(serde_json::json!({}), HashMap::new()),
        )
        .await
        .expect_err("nested transaction");
    let append = store
        .append_events(StreamWrites::new())
        .await
        .err()
        .expect("nested transaction");

    // Then only the append reports the append transaction step
    assert_failure::<rusqlite::Error>(&save, Operation::SaveCommandStateSnapshot);
    assert_failure::<rusqlite::Error>(&append, Operation::BeginTransaction);
}

#[tokio::test]
async fn snapshot_commit_failure_still_identifies_the_snapshot_save() {
    // Given a constraint SQLite will check only at commit, not at insert
    let conn = rusqlite::Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE allowed_snapshots (id TEXT PRIMARY KEY);
         CREATE TABLE eventcore_command_state_snapshots (
             snapshot_id TEXT PRIMARY KEY REFERENCES allowed_snapshots(id) DEFERRABLE INITIALLY DEFERRED,
             snapshot_data TEXT, updated_at TEXT
         );",
    )
    .expect("create schema");
    let store = SqliteEventStore::from_connection(conn);

    // When committing a snapshot with no matching parent
    let error = store
        .save_command_state_snapshot(
            CommandStateSnapshotId::try_new("accounts::state").expect("snapshot ID"),
            CommandStateSnapshot::new(serde_json::json!({}), HashMap::new()),
        )
        .await
        .expect_err("deferred constraint");

    // Then the operation identifies the snapshot save, not an append commit
    assert_failure::<rusqlite::Error>(&error, Operation::SaveCommandStateSnapshot);
    assert_eq!(
        error
            .source()
            .and_then(|e| e.downcast_ref::<rusqlite::Error>())
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::ConstraintViolation),
    );
}

#[tokio::test]
async fn unreadable_snapshots_are_cache_misses_and_can_be_replaced() {
    // Given malformed JSON, invalid UTF-8, a bad version and an invalid checkpoint
    let conn = rusqlite::Connection::open_in_memory().expect("open");
    conn.execute_batch(
        r#"CREATE TABLE eventcore_command_state_snapshots (
               snapshot_id TEXT PRIMARY KEY, snapshot_data TEXT NOT NULL, updated_at TEXT
           );
           INSERT INTO eventcore_command_state_snapshots (snapshot_id, snapshot_data) VALUES
               ('syntax', 'not JSON'),
               ('encoding', CAST(x'ff' AS TEXT)),
               ('version', '{"state":{},"stream_versions":{"one":-1}}'),
               ('checkpoint', '{"state":{},"stream_versions":{"one":99},"replay_checkpoints":[{}]}');"#,
    ).expect("import snapshots");
    let store = SqliteEventStore::from_connection(conn);
    let rebuilt = CommandStateSnapshot::new(
        serde_json::json!({"balance": 12}),
        HashMap::from([(
            StreamId::try_new("one").expect("stream ID"),
            StreamVersion::new(1),
        )]),
    );
    for key in ["syntax", "encoding", "version", "checkpoint"] {
        let id = CommandStateSnapshotId::try_new(key).expect("snapshot ID");
        // When loading the record directly, it is absent rather than a store failure
        assert!(
            store
                .load_command_state_snapshot(id.clone())
                .await
                .expect("load")
                .is_none()
        );

        // Then even a lower version replaces the unreadable snapshot
        store
            .save_command_state_snapshot(id.clone(), rebuilt.clone())
            .await
            .expect("repair");
        let loaded = store
            .load_command_state_snapshot(id)
            .await
            .expect("load")
            .expect("repaired");
        assert_eq!(loaded.state, rebuilt.state);
        assert_eq!(loaded.stream_versions, rebuilt.stream_versions);
    }
}

#[tokio::test]
async fn snapshot_column_type_errors_are_not_cache_misses() {
    // Given an incompatible column instead of the expected JSON text
    let conn = rusqlite::Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "CREATE TABLE eventcore_command_state_snapshots (
             snapshot_id TEXT PRIMARY KEY, snapshot_data INTEGER, updated_at TEXT
         );
         INSERT INTO eventcore_command_state_snapshots VALUES ('accounts::state', 42, NULL);",
    )
    .expect("incompatible schema");
    let store = SqliteEventStore::from_connection(conn);
    let id = CommandStateSnapshotId::try_new("accounts::state").expect("snapshot ID");

    // When reading or comparing the row
    let load = store
        .load_command_state_snapshot(id.clone())
        .await
        .expect_err("wrong type");
    let save = store
        .save_command_state_snapshot(
            id,
            CommandStateSnapshot::new(serde_json::json!({}), HashMap::new()),
        )
        .await
        .expect_err("wrong type");

    // Then the driver errors retain their operation
    assert_failure::<rusqlite::Error>(&load, Operation::LoadCommandStateSnapshot);
    assert_failure::<rusqlite::Error>(&save, Operation::SaveCommandStateSnapshot);
}

#[tokio::test]
async fn malformed_global_position_preserves_uuid_error() {
    // Given an imported event with an invalid position
    let conn = rusqlite::Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "CREATE TABLE eventcore_events (event_id TEXT, stream_id TEXT, event_type TEXT, event_data TEXT);
         INSERT INTO eventcore_events VALUES ('not a UUID', 'import', 'ContractTestEvent', '{}');",
    ).expect("import event");
    let store = SqliteEventStore::from_connection(conn);

    // When reading a page with per-event decode results
    let error = store
        .read_event_results::<ContractTestEvent>(
            EventFilter::all(),
            EventPage::first(BatchSize::new(1)),
        )
        .await
        .expect_err("invalid position");

    // Then this is a global read failure, not a payload decode failure
    assert_failure::<uuid::Error>(&error, Operation::ReadEvents);
}

#[test]
fn a_cancelled_stream_reader_must_not_report_successful_eof() {
    // Given a runtime that can no longer accept work on its blocking pool
    let store = SqliteEventStore::in_memory().expect("open");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let handle = runtime.handle().clone();
    drop(runtime);
    let _context = handle.enter();

    // When a reader is cancelled before it can start
    let error = futures::executor::block_on(async {
        let stream = store
            .read_stream::<ContractTestEvent>(StreamId::try_new("copy").expect("stream"))
            .await
            .expect("open stream");
        collect_events(stream).await.expect_err("cancelled reader")
    });

    // Then the caller sees a failed read, not an empty history
    assert_failure::<tokio::task::JoinError>(&error, Operation::ReadStream);
}

#[tokio::test]
async fn failed_global_read_task_preserves_join_error() {
    // Given an event whose routing key panics in the blocking read task
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    struct BrokenEvent(StreamId);
    impl Event for BrokenEvent {
        fn stream_id(&self) -> &StreamId {
            &self.0
        }

        fn event_type_name() -> &'static str {
            panic!("routing key unavailable")
        }
    }
    let store = SqliteEventStore::in_memory().expect("open");

    // When the task fails before issuing its query
    let error = store
        .read_events::<BrokenEvent>(EventFilter::all(), EventPage::first(BatchSize::new(1)))
        .await
        .expect_err("task panicked");

    // Then the caller can identify the task failure without parsing logs
    assert_failure::<tokio::task::JoinError>(&error, Operation::ReadEvents);
}
