mod sqlite_contract_suite {
    use eventcore_sqlite::{SqliteCheckpointStore, SqliteEventStore, SqliteProjectorCoordinator};
    use eventcore_testing::contract::backend_contract_tests;

    fn make_store() -> SqliteEventStore {
        let store = SqliteEventStore::in_memory().expect("should create in-memory SQLite store");
        // Use block_in_place to run async migrate in sync context
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                store.migrate().await.expect("migration should succeed");
            });
        });
        store
    }

    fn make_checkpoint_store() -> SqliteCheckpointStore {
        let store =
            SqliteCheckpointStore::in_memory().expect("should create in-memory checkpoint store");
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                store.migrate().await.expect("migration should succeed");
            });
        });
        store
    }

    fn make_coordinator() -> SqliteProjectorCoordinator {
        SqliteProjectorCoordinator::new()
    }

    #[tokio::test]
    async fn a_noncanonical_imported_id_cannot_repeat_after_its_own_checkpoint() {
        use eventcore_testing::contract::ContractTestEvent;
        use eventcore_types::{
            BatchSize, EventFilter, EventPage, EventReader, EventStoreError, Operation,
            StreamPosition,
        };
        use uuid::Uuid;

        // Given an imported row whose text sorts after its own canonical checkpoint
        let conn = rusqlite::Connection::open_in_memory().expect("open");
        let id = Uuid::now_v7();
        conn.execute_batch("CREATE TABLE eventcore_events (event_id TEXT PRIMARY KEY, stream_id TEXT, event_type TEXT, event_data TEXT)").expect("import schema");
        let _ = conn.execute("INSERT INTO eventcore_events VALUES (?1, 'import', 'ContractTestEvent', '{\"stream_id\":\"import\"}')", [id.simple().to_string()]).expect("import event");
        let store = SqliteEventStore::from_connection(conn);
        // When reading from the beginning or resuming an old checkpoint
        let size = BatchSize::new(1);
        for page in [
            EventPage::first(size),
            EventPage::after(StreamPosition::new(id), size),
        ] {
            let result = store
                .read_events::<ContractTestEvent>(EventFilter::all(), page)
                .await;
            // Then fail rather than delivering the same event indefinitely
            assert!(matches!(
                result,
                Err(EventStoreError::StoreFailure {
                    operation: Operation::ReadEvents,
                    source: Some(ref cause),
                }) if cause.to_string().contains("noncanonical event ID")
            ));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn positioned_decode_failure() {
        eventcore_testing::contract::test_positioned_decode_failure(make_store)
            .await
            .expect("positioned decode failure");
    }

    backend_contract_tests! {
        suite = sqlite,
        make_store = || {
            crate::sqlite_contract_suite::make_store()
        },
        make_checkpoint_store = || {
            crate::sqlite_contract_suite::make_checkpoint_store()
        },
        make_coordinator = || {
            crate::sqlite_contract_suite::make_coordinator()
        },
    }
}
