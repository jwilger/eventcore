//! Contract coverage for durable command-state snapshots in PostgreSQL.

mod common;

use std::collections::HashMap;

use eventcore_postgres::PostgresEventStore;
use eventcore_types::{
    CommandStateReplayCheckpoint, CommandStateSnapshot, CommandStateSnapshotId, Event, EventStore,
    EventStoreError, Operation, StreamId, StreamVersion, StreamWrites, collect_events,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct SnapshotTestEvent {
    stream_id: StreamId,
    sequence: usize,
}

impl Event for SnapshotTestEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "SnapshotTestEvent"
    }
}

fn snapshot_id() -> CommandStateSnapshotId {
    CommandStateSnapshotId::try_new(format!("snapshot::{}", uuid::Uuid::now_v7()))
        .expect("generated snapshot id is valid")
}

fn stream_id() -> StreamId {
    StreamId::try_new(format!("snapshot-stream::{}", uuid::Uuid::now_v7()))
        .expect("generated stream id is valid")
}

#[tokio::test]
async fn command_state_snapshots_round_trip_and_never_regress_their_version_vector() {
    // Given: a durable snapshot that includes two reconstructed streams.
    let store = common::create_test_store().await;
    let snapshot_id = snapshot_id();
    let primary_stream = stream_id();
    let related_stream = stream_id();
    let newer = CommandStateSnapshot::new(
        json!({ "balance": 200 }),
        HashMap::from([
            (primary_stream.clone(), StreamVersion::new(10)),
            (related_stream.clone(), StreamVersion::new(4)),
        ]),
    )
    .with_replay_checkpoints(vec![CommandStateReplayCheckpoint {
        stream_id: primary_stream.clone(),
        state: json!({ "balance": 160 }),
        stream_versions: HashMap::from([(primary_stream.clone(), StreamVersion::new(10))]),
    }]);
    store
        .save_command_state_snapshot(snapshot_id.clone(), newer)
        .await
        .expect("new snapshot should persist");

    // When: a concurrent attempt finishes with a stale projection that omits
    // a stream and trails the primary stream version.
    let stale = CommandStateSnapshot::new(
        json!({ "balance": 100 }),
        HashMap::from([(primary_stream.clone(), StreamVersion::new(9))]),
    );
    store
        .save_command_state_snapshot(snapshot_id.clone(), stale)
        .await
        .expect("stale write should be safely ignored");

    // Then: the durable projection still contains the newer complete vector.
    let stored = store
        .load_command_state_snapshot(snapshot_id)
        .await
        .expect("snapshot read should succeed")
        .expect("snapshot should exist");
    assert_eq!(stored.state, json!({ "balance": 200 }));
    assert_eq!(
        stored.stream_versions.get(&primary_stream),
        Some(&StreamVersion::new(10))
    );
    assert_eq!(
        stored.stream_versions.get(&related_stream),
        Some(&StreamVersion::new(4))
    );
    assert_eq!(stored.replay_checkpoints.len(), 1);
    assert_eq!(
        stored.replay_checkpoints[0].state,
        json!({ "balance": 160 })
    );
}

#[tokio::test]
#[tracing_test::traced_test]
async fn unreadable_snapshot_fields_are_cache_misses_and_can_be_replaced() {
    // Given JSONB accepted by the table but not by the snapshot decoder
    let store = common::create_test_store().await;
    let pool = sqlx::PgPool::connect(&common::connection_string())
        .await
        .expect("connect");
    let rebuilt = CommandStateSnapshot::new(
        json!({"balance": 12}),
        HashMap::from([(
            StreamId::try_new("one").expect("stream ID"),
            StreamVersion::new(1),
        )]),
    );
    for (state, versions, checkpoints) in [
        ("{}", json!({"one": "bad"}), json!([])),
        ("{}", json!({"invalid*": 99}), json!([])),
        ("{}", json!({"one": 99}), json!([{}])),
        ("1e400", json!({"one": 99}), json!([])),
    ] {
        let id = snapshot_id();
        let _ = sqlx::query(
            "INSERT INTO eventcore_command_state_snapshots
                 (snapshot_id, state, stream_versions, replay_checkpoints)
             VALUES ($1, $2::text::jsonb, $3, $4)",
        )
        .bind(id.as_ref())
        .bind(state)
        .bind(versions)
        .bind(checkpoints)
        .execute(&pool)
        .await
        .expect("import snapshot");

        // When loading the row directly, it is absent and the warning identifies it
        assert!(
            store
                .load_command_state_snapshot(id.clone())
                .await
                .expect("load")
                .is_none()
        );
        let field = format!("snapshot_id={id}");
        logs_assert(|lines| {
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("WARN") && line.contains(&field))
            );
            Ok(())
        });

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
async fn concurrent_saves_cannot_regress_an_existing_snapshot() {
    // Given an already populated row that both refreshes cover
    let store = common::create_test_store().await;
    let id = snapshot_id();
    let stream = stream_id();
    let at = |version| {
        CommandStateSnapshot::new(
            json!({"balance": version}),
            HashMap::from([(stream.clone(), StreamVersion::new(version))]),
        )
    };
    store
        .save_command_state_snapshot(id.clone(), at(1))
        .await
        .expect("seed");

    // When both writers refresh the same snapshot concurrently
    let (newer, stale) = tokio::join!(
        store.save_command_state_snapshot(id.clone(), at(3)),
        store.save_command_state_snapshot(id.clone(), at(2)),
    );
    newer.expect("newer save");
    stale.expect("stale save");

    // Then the newer snapshot wins regardless of lock order
    let loaded = store
        .load_command_state_snapshot(id)
        .await
        .expect("load")
        .expect("saved");
    assert_eq!(loaded.state, at(3).state);
    assert_eq!(loaded.stream_versions, at(3).stream_versions);
}

#[tokio::test]
async fn snapshot_column_type_errors_are_not_cache_misses() {
    // Given an incompatible temporary table local to a single connection
    common::ensure_postgres_running();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&common::connection_string())
        .await
        .expect("connect");
    let _ = sqlx::query(
        "CREATE TEMP TABLE eventcore_command_state_snapshots (
             snapshot_id TEXT PRIMARY KEY, state TEXT, stream_versions JSONB,
             replay_checkpoints JSONB, updated_at TIMESTAMPTZ
         )",
    )
    .execute(&pool)
    .await
    .expect("incompatible schema");
    let id = snapshot_id();
    let _ = sqlx::query(
        "INSERT INTO eventcore_command_state_snapshots VALUES ($1, 'not JSON', '{}', '[]', NOW())",
    )
    .bind(id.as_ref())
    .execute(&pool)
    .await
    .expect("seed");
    let store = PostgresEventStore::from_pool(pool);

    // When loading or comparing the row
    let load = store
        .load_command_state_snapshot(id.clone())
        .await
        .expect_err("wrong type");
    let save = store
        .save_command_state_snapshot(id, CommandStateSnapshot::new(json!({}), HashMap::new()))
        .await
        .expect_err("wrong type");

    // Then neither operation treats the schema error as a broken cache entry
    assert!(matches!(
        load,
        EventStoreError::StoreFailure {
            operation: Operation::LoadCommandStateSnapshot,
            ..
        }
    ));
    assert!(matches!(
        save,
        EventStoreError::StoreFailure {
            operation: Operation::SaveCommandStateSnapshot,
            ..
        }
    ));
}

#[tokio::test]
async fn read_stream_after_seeks_past_the_reconstructed_version() {
    // Given: a stream with a complete history and a snapshot that covers its
    // first two events.
    let store = common::create_test_store().await;
    let stream_id = stream_id();
    let writes = (0..4).try_fold(
        StreamWrites::new()
            .register_stream(stream_id.clone(), StreamVersion::new(0))
            .expect("stream registration should succeed"),
        |writes, sequence| {
            writes.append(SnapshotTestEvent {
                stream_id: stream_id.clone(),
                sequence,
            })
        },
    );
    let _ = store
        .append_events(writes.expect("events should build"))
        .await
        .expect("events should append");

    // When: reconstruction asks for only events after version two.
    let events = collect_events(
        store
            .read_stream_after::<SnapshotTestEvent>(stream_id, StreamVersion::new(2))
            .await
            .expect("stream tail should open"),
    )
    .await
    .expect("stream tail should decode");

    // Then: PostgreSQL returns exactly the remaining suffix.
    assert_eq!(
        events
            .into_iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        vec![2, 3]
    );
}
