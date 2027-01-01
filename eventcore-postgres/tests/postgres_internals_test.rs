//! Integration tests for PostgreSQL internal behavior.
//!
//! These tests verify low-level PostgreSQL functionality specific to our schema:
//! - Database trigger behavior for version assignment
//! - Advisory lock behavior for coordination

mod common;

use eventcore_postgres::PostgresProjectorCoordinator;
use eventcore_types::{ProjectorCoordinator, StreamPosition};
use sqlx::Row;
use uuid::Uuid;

#[tokio::test]
async fn trigger_assigns_sequential_versions() {
    // Given: A Postgres database with the eventcore schema
    let _store = common::create_test_store().await;
    let connection_string = common::connection_string();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&connection_string)
        .await
        .expect("should connect to test database");

    let stream_id = format!("trigger-test-{}", Uuid::now_v7());

    // Set expected version via session config
    let config_query = format!(
        "SELECT set_config('eventcore.expected_versions', '{{\"{}\":0}}', true)",
        stream_id
    );
    let _ = sqlx::query(&config_query)
        .execute(&pool)
        .await
        .expect("should set expected versions");

    // When: Developer inserts first event directly into the events table
    let result = sqlx::query(
        "INSERT INTO eventcore_events (event_id, stream_id, event_type, event_data, metadata)
         VALUES ($1, $2, $3, $4, $5) RETURNING stream_version",
    )
    .bind(Uuid::now_v7())
    .bind(&stream_id)
    .bind("TestEvent")
    .bind(serde_json::json!({"n": 1}))
    .bind(serde_json::json!({}))
    .fetch_one(&pool)
    .await;

    // Then: The database trigger assigns version 1 to the first event
    match &result {
        Ok(row) => {
            let version: i64 = row.get("stream_version");
            assert_eq!(version, 1, "first event should have version 1");
        }
        Err(e) => panic!("insert failed: {}", e),
    }
}

#[tokio::test]
async fn trigger_prevents_update_on_event_log() {
    // Given: A Postgres database with events appended to a stream
    let _store = common::create_test_store().await;
    let connection_string = common::connection_string();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&connection_string)
        .await
        .expect("should connect to test database");

    let stream_id = format!("immutability-test-{}", Uuid::now_v7());

    // Insert an event to have something to update
    let _ = sqlx::query(&format!(
        "SELECT set_config('eventcore.expected_versions', '{{\"{}\":0}}', true)",
        stream_id
    ))
    .execute(&pool)
    .await
    .expect("should set expected versions");

    let event_id = Uuid::now_v7();
    let _ = sqlx::query(
        "INSERT INTO eventcore_events (event_id, stream_id, event_type, event_data, metadata)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event_id)
    .bind(&stream_id)
    .bind("TestEvent")
    .bind(serde_json::json!({"original": true}))
    .bind(serde_json::json!({}))
    .execute(&pool)
    .await
    .expect("should insert event");

    // When: User attempts UPDATE on the events table via raw SQL
    let update_result =
        sqlx::query("UPDATE eventcore_events SET event_data = $1 WHERE event_id = $2")
            .bind(serde_json::json!({"tampered": true}))
            .bind(event_id)
            .execute(&pool)
            .await;

    // Then: Database raises error preventing the update with clear message
    let error =
        update_result.expect_err("UPDATE on event log should be prevented by database trigger");
    let error_message = error.to_string();
    assert!(
        error_message.contains("immutable"),
        "Error message should clearly indicate immutability violation, got: {}",
        error_message
    );
}

#[tokio::test]
async fn trigger_prevents_delete_on_event_log() {
    // Given: A Postgres database with events appended to a stream
    let _store = common::create_test_store().await;
    let connection_string = common::connection_string();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&connection_string)
        .await
        .expect("should connect to test database");

    let stream_id = format!("delete-prevention-test-{}", Uuid::now_v7());

    // Insert an event to have something to delete
    let _ = sqlx::query(&format!(
        "SELECT set_config('eventcore.expected_versions', '{{\"{}\":0}}', true)",
        stream_id
    ))
    .execute(&pool)
    .await
    .expect("should set expected versions");

    let event_id = Uuid::now_v7();
    let _ = sqlx::query(
        "INSERT INTO eventcore_events (event_id, stream_id, event_type, event_data, metadata)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event_id)
    .bind(&stream_id)
    .bind("TestEvent")
    .bind(serde_json::json!({"data": "to be deleted"}))
    .bind(serde_json::json!({}))
    .execute(&pool)
    .await
    .expect("should insert event");

    // When: User attempts DELETE on the events table via raw SQL
    let delete_result = sqlx::query("DELETE FROM eventcore_events WHERE event_id = $1")
        .bind(event_id)
        .execute(&pool)
        .await;

    // Then: Database raises error preventing the deletion with clear message
    let error =
        delete_result.expect_err("DELETE on event log should be prevented by database trigger");
    let error_message = error.to_string();
    assert!(
        error_message.contains("immutable"),
        "Error message should clearly indicate immutability violation, got: {}",
        error_message
    );
}

/// Helper to compute advisory lock key from subscription name (same FNV-1a algorithm as production code)
fn compute_lock_key(subscription_name: &str) -> i64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001B3;

    let mut hash = FNV_OFFSET_BASIS;
    for byte in format!("eventcore:transactional-projection:{subscription_name}").as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash as i64
}

/// Helper to check if an advisory lock is held by querying pg_locks
async fn is_advisory_lock_held(pool: &sqlx::Pool<sqlx::Postgres>, lock_key: i64) -> bool {
    let result = sqlx::query(
        "SELECT COUNT(*) as count FROM pg_locks
         WHERE locktype = 'advisory' AND objsubid = 1 AND granted
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND classid::bigint = $1 AND objid::bigint = $2",
    )
    .bind((lock_key >> 32) & 0xffff_ffff)
    .bind(lock_key & 0xffff_ffff)
    .fetch_one(pool)
    .await
    .expect("should query pg_locks");

    let count: i64 = result.get("count");
    count > 0
}

#[test]
fn leadership_drop_outside_tokio_discards_the_session() {
    // Given a checked-out guard from a runtime that is no longer being driven,
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let name = format!("outside-{}", Uuid::now_v7());
    let (pool, guard) = runtime.block_on(async {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .connect(&common::connection_string())
            .await
            .unwrap();
        let coordinator = PostgresProjectorCoordinator::from_pool(pool.clone());
        let guard = coordinator.try_acquire(&name).await.unwrap();
        (pool, guard)
    });

    // When dropped on a plain thread, not even pool maintenance can rely on Tokio.
    drop(guard);

    // Then no session is recycled or left waiting for a spawned task to run.
    assert_eq!(pool.size(), 0);
    drop(runtime);
}

#[test]
fn leadership_release_can_be_cancelled_outside_tokio() {
    // Given a current-thread reactor and a pool that schedules maintenance,
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (pool, release) = runtime.block_on(async {
        // A fast server may reply during a single poll. Relay all traffic on
        // this same thread: the relay cannot forward the unlock until we yield.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let target = common::connection_string()
            .parse::<sqlx::postgres::PgConnectOptions>()
            .unwrap();
        let options = target.clone().host("127.0.0.1").port(address.port());
        let _relay = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut server = tokio::net::TcpStream::connect((target.get_host(), target.get_port()))
                .await
                .unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut server)
                .await
                .unwrap();
        });
        let pool = sqlx::postgres::PgPoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let coordinator = PostgresProjectorCoordinator::from_pool(pool.clone());
        let guard = coordinator
            .try_acquire(&format!("cancel-{}", Uuid::now_v7()))
            .await
            .unwrap();
        // Do not yield to the relay between starting release and returning.
        let mut release = Box::pin(guard.release());
        assert!(futures::poll!(&mut release).is_pending());
        (pool, release)
    });
    // When the release is abandoned on a plain thread after shutdown,
    drop(runtime);
    drop(release);
    // Then the checked-out session is discarded without scheduling an unlock.
    assert_eq!(pool.size(), 0);
}

#[tokio::test]
async fn leadership_release_reports_a_lost_session_through_both_coordinators() {
    // Given each public coordinator pinned to a single known session,
    let observer = sqlx::PgPool::connect(&common::connection_string())
        .await
        .unwrap();
    for standalone in [true, false] {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&common::connection_string())
            .await
            .unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let coordinator = PostgresProjectorCoordinator::from_pool(pool.clone());
        let store = eventcore_postgres::PostgresEventStore::from_pool(pool.clone());
        let name = format!("lost-session-{}", Uuid::now_v7());
        let mut guard = if standalone {
            coordinator.try_acquire(&name).await
        } else {
            store.try_acquire(&name).await
        }
        .unwrap();

        coordinator.check_leadership(&mut guard).await.unwrap();
        store.check_leadership(&mut guard).await.unwrap();
        // When the server closes this session before the explicit handoff,
        let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 2000)")
            .bind(pid)
            .fetch_one(&observer)
            .await
            .unwrap();
        assert!(terminated);
        let failure = if standalone {
            coordinator.check_leadership(&mut guard).await.unwrap_err()
        } else {
            store.check_leadership(&mut guard).await.unwrap_err()
        };
        // Then neither coordinator mistakes a broken session for contention.
        assert!(!PostgresProjectorCoordinator::is_contention(&failure));
        assert!(!eventcore_postgres::PostgresEventStore::is_contention(
            &failure
        ));
        let result = if standalone {
            coordinator.release(guard).await
        } else {
            store.release(guard).await
        };

        // Then release cannot be confirmed, and the session cannot be recycled.
        assert!(matches!(
            result,
            Err(eventcore_postgres::CoordinationError::DatabaseError(_))
        ));
        assert_eq!(pool.size(), 0);
    }
}

#[tokio::test]
async fn standalone_leadership_never_authorizes_a_pooled_checkpoint_write() {
    // Given a standalone lock with no associated checkpoint store,
    let coordinator = PostgresProjectorCoordinator::new(common::connection_string())
        .await
        .unwrap();
    let name = format!("standalone-{}", Uuid::now_v7());
    let mut guard = coordinator.try_acquire(&name).await.unwrap();
    // When an adapter delegates the session checkpoint hook to it,
    let result = coordinator
        .save_checkpoint_on_session(&mut guard, &name, StreamPosition::new(Uuid::now_v7()))
        .await;
    coordinator.release(guard).await.unwrap();
    // Then the runner gets a failure rather than permission to use an unrelated session.
    assert!(matches!(
        result,
        Some(Err(eventcore_postgres::CoordinationError::DatabaseError(_)))
    ));
}

#[tokio::test]
async fn leadership_only_authorizes_its_own_checkpoint() {
    use eventcore_types::CheckpointStore;
    // Given one projector's live guard,
    let store = common::create_test_store().await;
    let name = format!("own-{}", Uuid::now_v7());
    let other = format!("other-{}", Uuid::now_v7());
    let position = StreamPosition::new(Uuid::now_v7());
    let mut guard = store.try_acquire(&name).await.unwrap();
    // When another store attempts to route a write through that guard,
    let other_store = common::create_test_store().await;
    let wrapped = std::sync::Arc::new(eventcore_testing::DeterministicConflictStore::new(
        eventcore_testing::ChaosEventStore::new(&store, eventcore_testing::ChaosConfig::default()),
        0,
    ));
    assert!(
        other_store
            .save_checkpoint_on_session(&mut guard, &name, position)
            .await
            .is_some_and(|result| result.is_err())
    );
    assert_eq!(store.load(&name).await.unwrap(), None);
    // And nested adapters preserve session-bound writes for both names,
    wrapped
        .save_checkpoint_on_session(&mut guard, &name, position)
        .await
        .expect("must not fall back to a pooled connection")
        .unwrap();
    let rejected = wrapped
        .save_checkpoint_on_session(&mut guard, &other, position)
        .await
        .expect("must not fall back to a pooled connection");
    wrapped.release(guard).await.unwrap();
    // Then progress is recorded only for the guarded name.
    assert!(rejected.is_err());
    assert_eq!(store.load(&name).await.unwrap(), Some(position));
    assert_eq!(store.load(&other).await.unwrap(), None);

    // An explicit, unguarded save is still available outside the runner.
    store.save(&other, position).await.unwrap();
    assert_eq!(store.load(&other).await.unwrap(), Some(position));
}

#[tokio::test]
async fn current_thread_coordination_contracts() {
    // Given the standalone coordinator without a background worker thread,
    use eventcore_testing::contract::*;
    let coordinator = PostgresProjectorCoordinator::new(common::connection_string())
        .await
        .unwrap();
    let make = move || coordinator.clone();
    // When the same four contracts are exercised, leadership still excludes
    // competitors and is released even without a multi-thread runtime.
    test_coordination_acquire_leadership(make.clone())
        .await
        .unwrap();
    test_coordination_second_instance_blocked(make.clone())
        .await
        .unwrap();
    test_coordination_independent_subscriptions(make.clone())
        .await
        .unwrap();
    test_coordination_leadership_released_on_guard_drop(make)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn advisory_lock_released_on_guard_drop_verifies_pg_locks() {
    let _store = common::create_test_store().await;
    let connection_string = common::connection_string();

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&connection_string)
        .await
        .expect("should connect to test database");

    let coordinator = PostgresProjectorCoordinator::from_pool(pool.clone());
    let subscription_name = format!("pg-locks-test-{}", Uuid::now_v7());
    let lock_key = compute_lock_key(&subscription_name);

    // When: We acquire leadership
    let guard = coordinator
        .try_acquire(&subscription_name)
        .await
        .expect("should acquire leadership");

    // Then: The advisory lock should be visible in pg_locks
    assert!(
        is_advisory_lock_held(&pool, lock_key).await,
        "advisory lock should be held after acquiring leadership"
    );

    // Force pool churn
    for _ in 0..10 {
        let _conn = pool.acquire().await.expect("should acquire connection");
    }

    // When: We drop the guard (releasing leadership)
    drop(guard);

    // Then: PostgreSQL releases it as soon as it sees the socket close.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while is_advisory_lock_held(&pool, lock_key).await {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("guard drop left the lock held");
}

#[tokio::test]
async fn postgres_event_store_saves_and_loads_checkpoint() {
    use eventcore_types::CheckpointStore;
    let store = common::create_test_store().await;

    let position = StreamPosition::new(Uuid::now_v7());
    let subscription_name = format!("event-store-checkpoint-test-{}", Uuid::now_v7());
    store
        .save(&subscription_name, position)
        .await
        .expect("should save checkpoint");

    let loaded = store
        .load(&subscription_name)
        .await
        .expect("should load checkpoint");
    assert_eq!(loaded, Some(position));
}

#[tokio::test(flavor = "multi_thread")]
async fn advisory_lock_held_blocks_second_acquisition_verified_via_pg_locks() {
    let _store = common::create_test_store().await;
    let connection_string = common::connection_string();

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&connection_string)
        .await
        .expect("should connect to test database");

    let coordinator = PostgresProjectorCoordinator::from_pool(pool.clone());
    let subscription_name = format!("pg-locks-blocking-test-{}", Uuid::now_v7());
    let lock_key = compute_lock_key(&subscription_name);

    assert!(
        !is_advisory_lock_held(&pool, lock_key).await,
        "no advisory lock should be held initially"
    );

    let guard = coordinator
        .try_acquire(&subscription_name)
        .await
        .expect("should acquire leadership");

    assert!(
        is_advisory_lock_held(&pool, lock_key).await,
        "advisory lock should be held after first acquisition"
    );

    let second_result = coordinator.try_acquire(&subscription_name).await;
    assert!(
        second_result.is_err(),
        "second acquisition should fail while lock is held"
    );

    coordinator.release(guard).await.expect("confirmed release");

    assert!(
        !is_advisory_lock_held(&pool, lock_key).await,
        "advisory lock should be gone immediately after release"
    );

    let third_guard = coordinator
        .try_acquire(&subscription_name)
        .await
        .expect("should acquire leadership after explicit release");

    drop(third_guard);
}

#[tokio::test]
async fn postgres_event_store_implements_projector_coordinator() {
    use eventcore_types::ProjectorCoordinator;
    let store = common::create_test_store().await;

    let guard = store.try_acquire("test-projector").await;
    assert!(guard.is_ok(), "should acquire leadership");
}
