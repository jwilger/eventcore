//! Backend contract suite for PostgresEventStore.
//!
//! Uses the unified `backend_contract_tests!` macro to run ALL contract tests.
//! When new tests are added to eventcore-testing, they automatically run here.

use std::env;
use std::error::Error;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use eventcore_postgres::{PostgresCheckpointError, PostgresCheckpointStore, PostgresEventStore};
use eventcore_testing::contract::ContractTestEvent;
use eventcore_types::{
    BatchSize, CheckpointStore, CommandError, CommandStateSnapshot, CommandStateSnapshotId, Event,
    EventFilter, EventPage, EventReader, EventStore, EventStoreError, Operation, StreamId,
    StreamPosition, StreamVersion, StreamWrites, collect_events,
};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use uuid::Uuid;

/// Singleton to ensure container is started only once across all tests.
static POSTGRES_CONTAINER: OnceLock<()> = OnceLock::new();

fn ensure_postgres_running() {
    let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".to_string());
    let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".to_string());
    let connection_string = format!("postgres://postgres:postgres@{}:{}/postgres", host, port);

    if can_connect_to_postgres(&connection_string) {
        eprintln!("Postgres already available at {}", connection_string);
        return;
    }

    eprintln!("Postgres not accessible, attempting to start via docker-compose...");

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let project_root = std::path::Path::new(manifest_dir)
        .parent()
        .expect("should have parent directory");

    let result = Command::new("docker")
        .args(["compose", "up", "-d", "--wait"])
        .current_dir(project_root)
        .output();

    match result {
        Ok(output) if output.status.success() => {
            eprintln!("Started postgres via docker-compose");
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.contains("already in use") && !stderr.contains("already exists") {
                eprintln!("Warning: docker-compose failed: {}", stderr);
            }
        }
        Err(e) => {
            eprintln!("Warning: docker command not available: {}", e);
        }
    }

    let max_retries = 30;
    let retry_delay = Duration::from_millis(500);
    for attempt in 0..max_retries {
        if can_connect_to_postgres(&connection_string) {
            eprintln!("Postgres is now accessible");
            return;
        }
        if attempt < max_retries - 1 {
            std::thread::sleep(retry_delay);
        }
    }

    panic!(
        "Postgres is not accessible at {} after {} retries.",
        connection_string, max_retries
    );
}

fn can_connect_to_postgres(connection_string: &str) -> bool {
    let connection_string = connection_string.to_string();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().ok()?;
        rt.block_on(async {
            PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(2))
                .connect(&connection_string)
                .await
                .ok()
        })
    })
    .join()
    .ok()
    .flatten()
    .is_some()
}

/// Owned only after CREATE succeeds. Keep the admin pool outside the schema so
/// cleanup still works if connecting or migrating the scoped pool fails.
struct ContractSchema {
    admin: PgPool,
    name: String,
}

impl ContractSchema {
    async fn create() -> Self {
        let _ = POSTGRES_CONTAINER.get_or_init(ensure_postgres_running);
        let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".into());
        let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".into());
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&format!(
                "postgres://postgres:postgres@{host}:{port}/postgres"
            ))
            .await
            .expect("connect to test database");
        let name = format!("contract_{}", Uuid::now_v7().simple());
        let _ = sqlx::query(&format!("CREATE SCHEMA {name}"))
            .execute(&admin)
            .await
            .expect("create isolated contract schema");
        Self { admin, name }
    }
}

impl Drop for ContractSchema {
    fn drop(&mut self) {
        // The generated tests use multi-thread Tokio runtimes. Finish cleanup
        // before they shut down, including when the contract unwinds.
        let result = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(30),
                    sqlx::query(&format!("DROP SCHEMA {} CASCADE", self.name)).execute(&self.admin),
                )
                .await
            })
        });
        if !matches!(result, Ok(Ok(_))) {
            if std::thread::panicking() {
                eprintln!("cleanup failed for {}: {result:?}", self.name);
            } else {
                panic!("cleanup failed for {}: {result:?}", self.name);
            }
        }
    }
}

impl ContractSchema {
    /// Keep the schema guard on the caller's side of the contract's `.await.expect(...)`
    /// statement, not inside the closure dropped before `expect`. This preserves
    /// the contract failure if cleanup also fails. Scope every pooled connection.
    async fn factory<S>(&self, from_pool: fn(PgPool) -> S) -> impl Fn() -> S + Clone + use<S> {
        let options: PgConnectOptions = self.admin.connect_options().as_ref().clone();
        let pool = PgPoolOptions::new()
            .connect_with(options.options([("search_path", self.name.as_str())]))
            .await
            .expect("connect to isolated contract schema");
        PostgresEventStore::from_pool(pool.clone()).migrate().await;
        move || from_pool(pool.clone())
    }
}

fn write_at(id: &StreamId, version: usize) -> StreamWrites {
    StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(version))
        .expect("register stream")
        .append(ContractTestEvent::new(id.clone()))
        .expect("build append")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_application_unique_violation_is_not_a_version_conflict() {
    // Given an application rule allowing only one event per stream
    let schema = ContractSchema::create().await;
    let pool = (schema.factory(std::convert::identity).await)();
    let _ = sqlx::query("CREATE UNIQUE INDEX app_once ON eventcore_events (stream_id)")
        .execute(&pool)
        .await
        .expect("create application index");
    let store = PostgresEventStore::from_pool(pool);
    let id = StreamId::try_new("once").expect("id");
    let _ = store
        .append_events(write_at(&id, 0))
        .await
        .expect("first event");
    // When a second event violates the index at the correct version
    let result = store.append_events(write_at(&id, 1)).await.map(|_| ());
    // Then execute must not retry this permanent failure
    assert!(
        matches!(
            result,
            Err(EventStoreError::StoreFailure {
                operation: Operation::AppendEvents,
                ..
            })
        ),
        "{result:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_application_trigger_is_not_a_version_conflict() {
    // Given an application trigger raising PostgreSQL's default P0001
    let schema = ContractSchema::create().await;
    let pool = (schema.factory(std::convert::identity).await)();
    let _ = sqlx::raw_sql(
        "CREATE FUNCTION app_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.stream_id = 'unchanged' THEN
                RAISE EXCEPTION 'version_conflict: stream \"unchanged\" expected version 0, actual 1';
            END IF;
            RAISE EXCEPTION 'not allowed';
        END $$;
        CREATE TRIGGER app_refuse BEFORE INSERT ON eventcore_events
        FOR EACH ROW EXECUTE FUNCTION app_refuse()",
    )
    .execute(&pool)
    .await
    .expect("create application trigger");
    let store = PostgresEventStore::from_pool(pool);
    for stream in ["forbidden", "unchanged"] {
        // When the trigger rejects an append to an empty stream
        let id = StreamId::try_new(stream).expect("id");
        let result = store.append_events(write_at(&id, 0)).await.map(|_| ());
        // Then even a well-formed conflict message is not evidence of contention
        assert!(
            matches!(
                result,
                Err(EventStoreError::StoreFailure {
                    operation: Operation::AppendEvents,
                    ..
                })
            ),
            "{stream}: {result:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_racing_direct_insert_reports_the_real_version_conflict() {
    // Given a direct writer that does not take EventCore's advisory lock
    let schema = ContractSchema::create().await;
    let pool = (schema.factory(std::convert::identity).await)();
    let store = PostgresEventStore::from_pool(pool.clone());
    let id = StreamId::try_new(schema.name.clone()).expect("id");
    let mut writer = pool.begin().await.expect("direct transaction");
    let _ = sqlx::query(
        "INSERT INTO eventcore_events (event_id, stream_id, event_type, event_data)
         VALUES ($1, $2, 'External', '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(id.as_ref())
    .execute(&mut *writer)
    .await
    .expect("pending insert");
    // When the store passes validation and blocks on the stream-version index
    let append = store.append_events(write_at(&id, 0));
    let commit = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            // pg_stat_activity caches the backend list for the transaction;
            // pg_locks also sees a store connection established after our first poll.
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
                 AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
            )
            .fetch_one(&mut *writer)
            .await
            .expect("observe blocked insert")
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("store waited for direct writer");
        writer.commit().await.expect("direct writer wins");
    };
    let (result, ()) = tokio::join!(append, commit);
    // Then the loser reports the stream and versions, not a placeholder
    assert_eq!(
        result.map(|_| ()).expect_err("lost race"),
        EventStoreError::VersionConflict {
            stream_id: id,
            expected: StreamVersion::new(0),
            actual: StreamVersion::new(1),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn positioned_decode_failure() {
    let schema = ContractSchema::create().await;
    eventcore_testing::contract::test_positioned_decode_failure(
        schema.factory(PostgresEventStore::from_pool).await,
    )
    .await
    .expect("positioned decode failure");
}

#[tokio::test(flavor = "multi_thread")]
async fn read_stream_preserves_wide_jsonb_integers() {
    #[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
    struct Wide {
        id: StreamId,
        amount: u128,
    }
    impl Event for Wide {
        fn stream_id(&self) -> &StreamId {
            &self.id
        }
        fn event_type_name() -> &'static str {
            "Wide"
        }
    }
    // Given: JSONB can represent integer values beyond the range of u64.
    let schema = ContractSchema::create().await;
    let store = (schema.factory(PostgresEventStore::from_pool).await)();
    let id = StreamId::try_new("wide").expect("id");
    let event = Wide {
        id: id.clone(),
        amount: u128::MAX,
    };
    let writes = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(0))
        .expect("register")
        .append(event.clone())
        .expect("first")
        .append(event)
        .expect("second");
    let _ = store.append_events(writes).await.expect("append");
    // When: replaying the full stream and the suffix.
    let full = store.read_stream::<Wide>(id.clone()).await.expect("full");
    let suffix = store
        .read_stream_after::<Wide>(id, StreamVersion::new(1))
        .await
        .expect("suffix");
    // Then: neither path converts the integer to a float.
    for (stream, count) in [(full, 2), (suffix, 1)] {
        let rows = collect_events(stream).await.expect("decode");
        assert_eq!(rows.len(), count);
        assert!(rows.iter().all(|row| row.amount == u128::MAX));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_decode_failure_in_deep_json_is_positioned_between_valid_rows() {
    // Given a payload accepted by JSONB but deeper than serde_json's Value limit
    let schema = ContractSchema::create().await;
    let pool = (schema.factory(std::convert::identity).await)();
    for (version, payload) in [
        (1, "{\"stream_id\":\"first\"}".to_owned()),
        (2, format!("{}0{}", "[".repeat(150), "]".repeat(150))),
        (3, "{\"stream_id\":\"last\"}".to_owned()),
    ] {
        let _ = sqlx::query("INSERT INTO eventcore_events (event_id, stream_id, stream_version, event_type, event_data) VALUES ($1, 'deep', $2, 'ContractTestEvent', $3::jsonb)")
            .bind(Uuid::from_u128(version)).bind(i64::try_from(version).expect("small version")).bind(payload)
            .execute(&pool).await.expect("insert JSONB");
    }
    // When reading the whole page
    let rows = PostgresEventStore::from_pool(pool)
        .read_event_results::<ContractTestEvent>(
            EventFilter::all(),
            EventPage::first(BatchSize::new(3)),
        )
        .await
        .expect("readable columns");
    // Then only the middle row fails, without losing its position
    let [Ok((_, first)), Err(error), Ok((_, last))] = rows.as_slice() else {
        panic!("{rows:?}")
    };
    assert_eq!(
        [*first, error.position, *last],
        [1, 2, 3].map(|n| StreamPosition::new(Uuid::from_u128(n)))
    );
    assert_eq!(error.stream_id.as_ref(), "deep");
}

#[tokio::test(flavor = "multi_thread")]
async fn command_failure_preserves_the_missing_relation_in_its_source_chain() {
    // Given a migrated schema whose events table is unavailable
    let schema = ContractSchema::create().await;
    let pool = (schema.factory(std::convert::identity).await)();
    let _ = sqlx::query("ALTER TABLE eventcore_events RENAME TO unavailable")
        .execute(&pool)
        .await
        .expect("rename table");
    // When the command's stream read fails
    let store = PostgresEventStore::from_pool(pool);
    let events = store
        .read_stream::<ContractTestEvent>(StreamId::try_new("missing").unwrap())
        .await
        .unwrap();
    let error = CommandError::EventStoreError(collect_events(events).await.unwrap_err());
    // Then the chain exposes the driver error without putting it in Display
    assert_eq!(
        error.to_string(),
        "event store error: read_stream operation failed"
    );
    let store = error
        .source()
        .unwrap()
        .downcast_ref::<EventStoreError>()
        .unwrap();
    let cause = store
        .source()
        .unwrap()
        .downcast_ref::<sqlx::Error>()
        .unwrap();
    let database = cause.as_database_error().unwrap();
    assert_eq!(database.code().as_deref(), Some("42P01"));
    assert!(database.message().contains("eventcore_events"));
}

#[tokio::test]
async fn snapshot_failures_identify_the_request_and_preserve_the_pool_error() {
    // Given a pool closed before either request
    let pool = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new());
    pool.close().await;
    let store = PostgresEventStore::from_pool(pool);
    let id = CommandStateSnapshotId::try_new("snapshot".to_owned()).unwrap();
    let snapshot = CommandStateSnapshot::new(serde_json::Value::Null, Default::default());
    // When loading and saving a snapshot
    let load = store
        .load_command_state_snapshot(id.clone())
        .await
        .unwrap_err();
    let save = store
        .save_command_state_snapshot(id, snapshot)
        .await
        .unwrap_err();
    // Then neither is attributed to the event log
    for (error, request) in [
        (load, "load_command_state_snapshot"),
        (save, "save_command_state_snapshot"),
    ] {
        assert_eq!(error.to_string(), format!("{request} operation failed"));
        assert!(matches!(
            error.source().unwrap().downcast_ref::<sqlx::Error>(),
            Some(sqlx::Error::PoolClosed)
        ));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_drift_is_a_read_error_not_a_payload_error_or_panic() {
    // Given a migrated database whose event_data column no longer holds JSONB
    let schema = ContractSchema::create().await;
    let pool = (schema.factory(std::convert::identity).await)();
    let _ = sqlx::query(
        "ALTER TABLE eventcore_events ALTER COLUMN event_data TYPE text USING event_data::text",
    )
    .execute(&pool)
    .await
    .expect("change column type");
    let _ = sqlx::query("INSERT INTO eventcore_events (event_id, stream_id, stream_version, event_type, event_data) VALUES ($1, 'drift', 1, 'ContractTestEvent', '{}')")
        .bind(Uuid::now_v7()).execute(&pool).await.expect("insert row");
    // When reading a selected row
    let result = PostgresEventStore::from_pool(pool)
        .read_events::<ContractTestEvent>(EventFilter::all(), EventPage::first(BatchSize::new(1)))
        .await;
    // Then the column error fails the global read, not a stream read
    let error = result.unwrap_err();
    assert_eq!(error.to_string(), "read_events operation failed");
    assert!(matches!(
        error.source().unwrap().downcast_ref::<sqlx::Error>(),
        Some(sqlx::Error::ColumnDecode { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_drift_is_a_database_error_for_both_checkpoint_readers() {
    // Given a saved checkpoint in a column changed from UUID to text
    let schema = ContractSchema::create().await;
    let pool = (schema.factory(std::convert::identity).await)();
    let store = PostgresEventStore::from_pool(pool.clone());
    store
        .save("drift", StreamPosition::new(Uuid::now_v7()))
        .await
        .expect("save");
    let _ = sqlx::query("ALTER TABLE eventcore_subscription_versions ALTER COLUMN last_position TYPE text USING last_position::text")
        .execute(&pool).await.expect("change column type");
    // When loading through either public checkpoint store
    let separate = PostgresCheckpointStore::from_pool(pool);
    for result in [store.load("drift").await, separate.load("drift").await] {
        // Then the wrapped error identifies the column, without unwinding the task
        assert!(matches!(
            result,
            Err(PostgresCheckpointError::DatabaseError(
                sqlx::Error::ColumnDecode { .. }
            ))
        ));
    }
}

mod postgres_contract_suite {
    use eventcore_testing::contract::backend_contract_tests;

    backend_contract_tests! {
        suite = postgres,
        make_store = crate::ContractSchema::create().await.factory(eventcore_postgres::PostgresEventStore::from_pool).await,
        make_checkpoint_store = crate::ContractSchema::create().await.factory(eventcore_postgres::PostgresCheckpointStore::from_pool).await,
        make_coordinator = crate::ContractSchema::create().await.factory(eventcore_postgres::PostgresProjectorCoordinator::from_pool).await,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_contract_drops_only_its_own_schema() {
    // Given two migrated factories, each with its own search path
    let survivor = ContractSchema::create().await;
    let make_store = survivor.factory(PostgresEventStore::from_pool).await;
    let failed = ContractSchema::create().await;
    let failed_name = failed.name.clone();

    // When a contract unwinds after querying its own migrated tables
    let result = tokio::spawn(async move {
        let make_pool = failed.factory(std::convert::identity).await;
        let schema: String = sqlx::query_scalar("SELECT schemaname FROM pg_tables WHERE tablename = 'eventcore_events' AND schemaname = current_schema()")
            .fetch_one(&make_pool())
            .await
            .expect("query migrated table");
        assert_eq!(schema, failed.name);
        panic!("simulated contract failure");
    })
    .await;
    let panic = result.expect_err("test body should panic").into_panic();
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"simulated contract failure")
    );

    // Then only the failed schema is gone and the other store remains usable
    eventcore_testing::contract::test_basic_read_write(make_store)
        .await
        .expect("surviving contract");
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT nspname FROM pg_namespace WHERE nspname IN ($1, $2)")
            .bind(failed_name)
            .bind(&survivor.name)
            .fetch_all(&survivor.admin)
            .await
            .expect("inspect remaining schemas");
    assert_eq!(remaining, std::slice::from_ref(&survivor.name));
}
