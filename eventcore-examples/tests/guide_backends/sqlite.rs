//! Examples for "Run on SQLite".

use std::sync::{Arc, Mutex};

use eventcore::sqlite::rusqlite::OptionalExtension;
use eventcore::sqlite::{
    SqliteCheckpointStore, SqliteConfig, SqliteEventStore, SqliteEventStoreError, rusqlite,
};
use eventcore::{ProjectionConfig, RetryPolicy, execute, run_projection};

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
    let store = SqliteEventStore::in_memory()?;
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
