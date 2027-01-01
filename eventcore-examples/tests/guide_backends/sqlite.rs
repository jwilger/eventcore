//! Examples for "Run on SQLite".

use std::sync::{Arc, Mutex};

use eventcore::sqlite::rusqlite::OptionalExtension;
use eventcore::sqlite::{
    SqliteCheckpointStore, SqliteConfig, SqliteEventStore, SqliteEventStoreError, rusqlite,
};
use eventcore::{
    ProjectionConfig, ProjectionError, Projector, RetryPolicy, StreamPosition, execute,
    run_projection,
};
use eventcore_types::CheckpointStore;

use crate::domain::{
    AcquireCopy, Availability, Catalog, CatalogProjector, JoinLibrary, LendCopy, LibraryError,
    availability, copy_stream, due_day, lending_day, member_stream, refusal,
};

#[tokio::test]
async fn a_database_file_keeps_the_history_between_runs() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("library.db");

    // Given: a store opened on a file, with EventCore's tables created
    // ANCHOR: open_file
    let store = SqliteEventStore::new(SqliteConfig {
        path: path.clone(),
        encryption_key: None,
    })?;
    store.migrate().await?;
    // ANCHOR_END: open_file

    // When: a copy is acquired and the process "restarts"
    let _ = execute(
        &store,
        AcquireCopy {
            copy: copy_stream("7"),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    drop(store);

    let reopened = SqliteEventStore::new(SqliteConfig {
        path,
        encryption_key: None,
    })?;
    reopened.migrate().await?;

    // Then: the reopened store still knows the copy, so acquiring it again
    // breaks the rule
    let second = execute(
        &reopened,
        AcquireCopy {
            copy: copy_stream("7"),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await;
    let error = second.expect_err("the copy is already in the library");
    assert_eq!(refusal(&error), Some(&LibraryError::CopyAlreadyAcquired));
    Ok(())
}

#[tokio::test]
async fn migration_protects_existing_events_on_other_connections()
-> Result<(), Box<dyn std::error::Error>> {
    // Given a pre-trigger database, with an event already stored.
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("library.db");
    let editor = rusqlite::Connection::open(&path)?;
    editor.execute_batch(
        "CREATE TABLE eventcore_events (
        event_id TEXT PRIMARY KEY, stream_id TEXT NOT NULL, stream_version INTEGER NOT NULL,
        event_type TEXT NOT NULL, event_data TEXT NOT NULL, metadata TEXT NOT NULL DEFAULT '{}',
        created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
        INSERT INTO eventcore_events (rowid, event_id, stream_id, stream_version, event_type, event_data)
        VALUES (1, 'original', 'copy', 1, 'Acquired', 'Dune'),
               (-1, 'legacy', 'copy', 2, 'Returned', 'Dune');",
    )?;
    let store = SqliteEventStore::from_connection(rusqlite::Connection::open(&path)?);
    store.migrate().await?;
    store.migrate().await?;

    // When another connection attempts to edit, erase or replace history, even
    // with recursive triggers disabled, each statement must fail atomically.
    editor.pragma_update(None, "recursive_triggers", false)?;
    for sql in [
        "UPDATE eventcore_events SET event_data = 'changed'",
        "DELETE FROM eventcore_events",
        "INSERT OR REPLACE INTO eventcore_events (event_id, stream_id, stream_version, event_type, event_data) VALUES ('original', 'different', 1, 'New', 'changed')",
        "REPLACE INTO eventcore_events (event_id, stream_id, stream_version, event_type, event_data) VALUES ('new', 'copy', 1, 'New', 'changed')",
        "REPLACE INTO eventcore_events (rowid, event_id, stream_id, stream_version, event_type, event_data) VALUES (1, 'new', 'different', 1, 'New', 'changed')",
        "REPLACE INTO eventcore_events (rowid, event_id, stream_id, stream_version, event_type, event_data) VALUES (-1, 'new', 'different', 1, 'New', 'changed')",
    ] {
        let error = editor.execute(sql, []).expect_err(sql);
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation)
        );
        assert!(error.to_string().contains("immutable"), "{error}");
    }
    // Then the original is intact and an ordinary append still works.
    let payload: String = editor.query_row(
        "SELECT event_data FROM eventcore_events WHERE event_id = 'original'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(payload, "Dune");
    // With a legacy rowid of -1, an unassigned NEW.rowid in a BEFORE
    // trigger would look like a collision. Exercise the real append path.
    let _ = execute(
        &store,
        JoinLibrary {
            member: member_stream("12"),
            name: "Ada".to_owned(),
        },
        RetryPolicy::new(),
    )
    .await?;
    // A newly assigned rowid is protected too, not just those at upgrade.
    let replacement = editor.execute(
        "REPLACE INTO eventcore_events (rowid, event_id, stream_id, stream_version, event_type, event_data)
         SELECT max(rowid), 'new', 'different', 1, 'New', 'changed' FROM eventcore_events",
        [],
    );
    assert!(
        replacement
            .expect_err("replace appended row")
            .to_string()
            .contains("immutable")
    );
    drop(store);
    let readonly =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    SqliteEventStore::from_connection(readonly)
        .migrate()
        .await?;
    Ok(())
}

#[tokio::test]
async fn an_in_memory_database_needs_no_file() -> Result<(), Box<dyn std::error::Error>> {
    // ANCHOR: open_in_memory
    let store = SqliteEventStore::in_memory()?;
    store.migrate().await?;
    // ANCHOR_END: open_in_memory

    let response = execute(
        &store,
        JoinLibrary {
            member: member_stream("12"),
            name: "Ada".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    assert_eq!(response.attempts(), 1);
    Ok(())
}

#[tokio::test]
async fn the_store_accepts_a_connection_you_configured() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("library.db");

    // ANCHOR: own_connection
    let connection = rusqlite::Connection::open(&path)?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    connection.busy_timeout(std::time::Duration::from_secs(2))?;

    let store = SqliteEventStore::from_connection(connection);
    store.migrate().await?;
    // ANCHOR_END: own_connection

    let _ = execute(
        &store,
        JoinLibrary {
            member: member_stream("12"),
            name: "Ada".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;

    // Then: the pragmas set before the hand-over are the ones in force
    let inspector = rusqlite::Connection::open(&path)?;
    let journal_mode: String = inspector.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    assert_eq!(journal_mode, "wal");
    Ok(())
}

#[tokio::test]
async fn a_projection_resumes_from_its_checkpoint() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let config = SqliteConfig {
        path: directory.path().join("projection.db"),
        encryption_key: None,
    };
    let store = SqliteEventStore::new(config.clone())?;
    store.migrate().await?;
    let catalog = Catalog::default();
    let applied = Arc::new(Mutex::new(0));

    // Given: a copy on the shelf and a member, projected once
    let _ = execute(
        &store,
        AcquireCopy {
            copy: copy_stream("7"),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    let _ = execute(
        &store,
        JoinLibrary {
            member: member_stream("12"),
            name: "Ada".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    // ANCHOR: projection
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await?;
    // ANCHOR_END: projection
    assert_eq!(*applied.lock().expect("counter lock"), 2);

    // When: the copy is lent and the projection runs again
    let _ = execute(
        &store,
        LendCopy {
            copy: copy_stream("7"),
            member: member_stream("12"),
            today: lending_day(),
        },
        RetryPolicy::new(),
    )
    .await?;
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &store,
        ProjectionConfig::default(),
    )
    .await?;

    // Then: only the two new events were applied, and the catalog is current
    assert_eq!(*applied.lock().expect("counter lock"), 4);
    assert_eq!(
        availability(&catalog, &copy_stream("7")),
        Some(Availability::Out { due: due_day() })
    );
    // When the process restarts without the catalog, the durable checkpoint remains
    drop(store);
    let store = SqliteEventStore::new(config)?;
    let rebuilt = Catalog::default();
    let seen = Arc::new(Mutex::new(0));
    let project = || CatalogProjector::new(&rebuilt, &seen);
    run_projection(project(), &store, ProjectionConfig::default()).await?;
    assert_eq!(*seen.lock().expect("counter lock"), 0);

    // Then explicit replay rebuilds under the same name; normal runs resume again
    run_projection(
        project(),
        &store,
        ProjectionConfig::default().from_beginning(),
    )
    .await?;
    assert_eq!(*seen.lock().expect("counter lock"), 4);
    assert_eq!(
        availability(&rebuilt, &copy_stream("7")),
        Some(Availability::Out { due: due_day() })
    );
    run_projection(project(), &store, ProjectionConfig::default()).await?;
    assert_eq!(*seen.lock().expect("counter lock"), 4);

    // When replay stops at the second event, the first save must have moved
    // the original checkpoint backwards, not merely ignored it for this run.
    struct StopAtSecond(Arc<Mutex<Vec<StreamPosition>>>);
    impl Projector for StopAtSecond {
        type Event = crate::domain::LibraryEvent;
        type Context = ();
        type Error = &'static str;

        fn name(&self) -> &str {
            "catalog"
        }

        fn apply(
            &mut self,
            _: Self::Event,
            position: StreamPosition,
            _: &mut (),
        ) -> Result<(), Self::Error> {
            let mut positions = self.0.lock().expect("positions");
            positions.push(position);
            if positions.len() == 2 {
                return Err("interrupt replay");
            }
            Ok(())
        }
    }
    let positions = Arc::new(Mutex::new(Vec::new()));
    let probe = || StopAtSecond(positions.clone());
    let replay = run_projection(
        probe(),
        &store,
        ProjectionConfig::default().from_beginning(),
    )
    .await;
    assert!(matches!(replay, Err(ProjectionError::Failed(_))));
    let attempted = positions.lock().expect("positions").clone();
    assert_eq!(attempted.len(), 2);
    assert_eq!(store.load("catalog").await?, Some(attempted[0]));

    // Then ordinary resume retries event two and processes the remaining two.
    run_projection(probe(), &store, ProjectionConfig::default()).await?;
    let resumed = positions.lock().expect("positions");
    assert_eq!(resumed.len(), 5);
    assert_eq!(resumed[2], attempted[1]);
    Ok(())
}

/// Check the linked engine independently of Cargo feature unification.
fn sqlcipher_version() -> rusqlite::Result<Option<String>> {
    let probe = rusqlite::Connection::open_in_memory()?;
    probe
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .optional()
}

#[tokio::test]
async fn a_keyed_store_requires_sqlcipher() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("library.db");

    // Given: a key is configured, regardless of the linked engine
    let key = "test-key".to_string();
    let config = SqliteConfig {
        path: path.clone(),
        encryption_key: Some(key.clone()),
    };

    // When: plain SQLite is linked, both constructors must fail before migration
    if sqlcipher_version()?.is_none() {
        for result in [
            SqliteEventStore::new(config.clone()).map(drop),
            SqliteCheckpointStore::new(config).map(drop),
        ] {
            let err = result.expect_err("a key must never be ignored");
            assert!(matches!(err, SqliteEventStoreError::ConnectionFailed(_)));
            assert!(err.to_string().contains("SQLCipher"));
            assert!(!format!("{err:?}").contains(&key));
        }
        assert!(!path.exists() || path.metadata()?.len() == 0);
        return Ok(());
    }

    // When: SQLCipher is linked, open and migrate with the configured key
    // ANCHOR: encrypted
    let store = SqliteEventStore::new(SqliteConfig {
        path: path.clone(),
        encryption_key: Some(key),
    })?;
    store.migrate().await?;
    // ANCHOR_END: encrypted
    drop(store);

    // Then: both stores can reopen the file with that key, but not without it
    drop(SqliteEventStore::new(config.clone())?);
    drop(SqliteCheckpointStore::new(config.clone())?);
    let wrong_key = SqliteConfig {
        encryption_key: Some("wrong-key".to_string()),
        ..config
    };
    assert!(SqliteEventStore::new(wrong_key.clone()).is_err());
    assert!(SqliteCheckpointStore::new(wrong_key).is_err());
    let without_key = rusqlite::Connection::open(&path)?.query_row(
        "SELECT count(*) FROM eventcore_events",
        [],
        |row| row.get::<_, i64>(0),
    );
    assert_eq!(
        without_key.unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::NotADatabase)
    );
    Ok(())
}
