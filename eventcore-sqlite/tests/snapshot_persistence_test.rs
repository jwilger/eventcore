use std::collections::HashMap;

use eventcore_sqlite::{SqliteConfig, SqliteEventStore};
use eventcore_testing::contract::ContractTestEvent;
use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, EventStore, StreamId, StreamVersion,
    StreamWrites, collect_events,
};
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn command_state_snapshots_survive_reopen_and_do_not_regress() {
    // Given: a file-backed, migrated store and a newer command-state projection.
    let path = std::env::temp_dir().join(format!("eventcore-snapshot-{}.db", Uuid::now_v7()));
    let config = SqliteConfig {
        path: path.clone(),
        encryption_key: None,
    };
    let snapshot_id = CommandStateSnapshotId::try_new("accounts::command-state".to_string())
        .expect("valid snapshot id");
    let stream_id = StreamId::try_new("accounts::one".to_string()).expect("valid stream id");
    let newer = CommandStateSnapshot::new(
        json!({"balance": 42}),
        HashMap::from([(stream_id.clone(), StreamVersion::new(4))]),
    );

    let store = SqliteEventStore::new(config.clone()).expect("store opens");
    store.migrate().await.expect("migration succeeds");
    store
        .save_command_state_snapshot(snapshot_id.clone(), newer.clone())
        .await
        .expect("newer projection persists");
    drop(store);

    // When: another process reopens the database and attempts to save an older
    // projection for the same consistency boundary.
    let reopened = SqliteEventStore::new(config).expect("store reopens");
    let stale = CommandStateSnapshot::new(
        json!({"balance": 10}),
        HashMap::from([(stream_id, StreamVersion::new(2))]),
    );
    reopened
        .save_command_state_snapshot(snapshot_id.clone(), stale)
        .await
        .expect("stale save is harmless");

    // Then: the durable, more-complete projection remains available.
    let loaded = reopened
        .load_command_state_snapshot(snapshot_id)
        .await
        .expect("snapshot loads")
        .expect("snapshot exists");
    assert_eq!(loaded.state, newer.state);
    assert_eq!(loaded.stream_versions, newer.stream_versions);

    drop(reopened);
    std::fs::remove_file(path).expect("temporary database is removable");
}

#[tokio::test]
async fn concurrent_repairs_from_independent_connections_keep_the_newer_snapshot() {
    // Given two stores sharing a file with an unreadable snapshot
    let dir = tempfile::tempdir().expect("temporary directory");
    let config = SqliteConfig {
        path: dir.path().join("snapshots.db"),
        encryption_key: None,
    };
    let first = SqliteEventStore::new(config.clone()).expect("open");
    first.migrate().await.expect("migrate");
    let second = SqliteEventStore::new(config.clone()).expect("second connection");
    let id = CommandStateSnapshotId::try_new("accounts::state").expect("snapshot ID");
    let _ = rusqlite::Connection::open(config.path)
        .expect("open for import")
        .execute(
            "INSERT INTO eventcore_command_state_snapshots (snapshot_id, snapshot_data, updated_at)
             VALUES (?1, 'not JSON', CURRENT_TIMESTAMP)",
            [id.as_ref()],
        )
        .expect("import snapshot");
    let stream = StreamId::try_new("one").expect("stream ID");
    let at = |version| {
        CommandStateSnapshot::new(
            json!({"balance": version}),
            HashMap::from([(stream.clone(), StreamVersion::new(version))]),
        )
    };

    // When both writers try to repair the same row
    let (newer, stale) = tokio::join!(
        first.save_command_state_snapshot(id.clone(), at(3)),
        second.save_command_state_snapshot(id.clone(), at(2)),
    );
    newer.expect("newer save");
    stale.expect("stale save");

    // Then the second writer compared against the first writer's repair
    let loaded = first
        .load_command_state_snapshot(id)
        .await
        .expect("load")
        .expect("repaired");
    assert_eq!(loaded.state, at(3).state);
    assert_eq!(loaded.stream_versions, at(3).stream_versions);
}

#[tokio::test]
async fn read_stream_after_seeks_past_the_exclusive_version() {
    // Given: a stream with three persisted events.
    let store = SqliteEventStore::in_memory().expect("store opens");
    store.migrate().await.expect("migration succeeds");
    let stream_id = StreamId::try_new("accounts::one".to_string()).expect("valid stream id");
    let writes = StreamWrites::new()
        .register_stream(stream_id.clone(), StreamVersion::new(0))
        .expect("stream registers")
        .append(ContractTestEvent::new(stream_id.clone()))
        .expect("first event appends")
        .append(ContractTestEvent::new(stream_id.clone()))
        .expect("second event appends")
        .append(ContractTestEvent::new(stream_id.clone()))
        .expect("third event appends");
    let _ = store.append_events(writes).await.expect("events persist");

    // When: the first two versions have already been folded into a projection.
    let stream = store
        .read_stream_after::<ContractTestEvent>(stream_id, StreamVersion::new(2))
        .await
        .expect("stream opens");

    // Then: only the subsequent event is replayed.
    let events = collect_events(stream).await.expect("events decode");
    assert_eq!(events.len(), 1);
}
