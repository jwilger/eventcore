//! Operations that interleave on one connection or contend for the same file.

use std::time::Duration;

use eventcore_sqlite::{SqliteConfig, SqliteEventStore, rusqlite};
use eventcore_types::{
    CheckpointStore, Event, EventStore, EventStoreError, Operation, StreamId, StreamVersion,
    StreamWrites, collect_events,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    stream: StreamId,
    number: usize,
}

impl Event for Entry {
    fn stream_id(&self) -> &StreamId {
        &self.stream
    }

    fn event_type_name() -> &'static str {
        "Entry"
    }
}

fn batch(stream: &StreamId, expected: usize, count: usize) -> StreamWrites {
    let mut writes = StreamWrites::new()
        .register_stream(stream.clone(), StreamVersion::new(expected))
        .expect("register");
    for number in expected + 1..=expected + count {
        writes = writes
            .append(Entry {
                stream: stream.clone(),
                number,
            })
            .expect("append");
    }
    writes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_writers_report_the_winning_version() {
    // Given independent connections to one WAL database
    let dir = tempfile::tempdir().expect("directory");
    let config = SqliteConfig {
        path: dir.path().join("events.db"),
        encryption_key: None,
    };
    let left = SqliteEventStore::new(config.clone()).expect("left");
    left.migrate().await.expect("schema");
    let right = SqliteEventStore::new(config).expect("right");
    let id = StreamId::try_new("shared").expect("stream");

    // When both connections race to extend the same head repeatedly
    for expected in 0..64 {
        let (a, b) = tokio::join!(
            left.append_events(batch(&id, expected, 1)),
            right.append_events(batch(&id, expected, 1)),
        );
        // Then only the loser sees a conflict, with the new committed version
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(
            a.err().or(b.err()),
            Some(EventStoreError::VersionConflict {
                stream_id: id.clone(),
                expected: StreamVersion::new(expected),
                actual: StreamVersion::new(expected + 1),
            })
        );
    }
    let history = collect_events(right.read_stream::<Entry>(id).await.expect("read"))
        .await
        .expect("history");
    assert!(history.iter().map(|e| e.number).eq(1..=64));
}

#[tokio::test]
async fn a_busy_writer_is_not_a_version_conflict_or_a_barrier_to_validation() {
    // Given an independent writer holding the lock without advancing this stream
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("events.db");
    let conn = rusqlite::Connection::open(&path).expect("open");
    conn.busy_timeout(Duration::ZERO).expect("no wait");
    let store = SqliteEventStore::from_connection(conn);
    store.migrate().await.expect("schema");
    let id = StreamId::try_new("held").expect("stream");
    let writer = rusqlite::Connection::open(path).expect("writer");
    writer.execute_batch("BEGIN IMMEDIATE").expect("reserve");

    // When validation and then an actual append run on the other connection
    let _ = store
        .append_events(batch(&id, 0, 0))
        .await
        .expect("read-only validation");
    let failure = store
        .append_events(batch(&id, 0, 1))
        .await
        .err()
        .expect("busy");

    // Then the write failed taking the lock, before it could check versions
    assert!(matches!(
        failure,
        EventStoreError::StoreFailure {
            operation: Operation::BeginTransaction,
            ..
        }
    ));
    assert_eq!(
        std::error::Error::source(&failure)
            .and_then(|e| e.downcast_ref::<rusqlite::Error>())
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
}

#[tokio::test]
async fn a_unique_constraint_is_not_a_conflict_when_the_version_matches() {
    // Given an application-specific constraint that forbids a second event of this type
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("events.db");
    let store = SqliteEventStore::new(SqliteConfig {
        path: path.clone(),
        encryption_key: None,
    })
    .expect("open");
    store.migrate().await.expect("schema");
    rusqlite::Connection::open(path)
        .expect("connection")
        .execute_batch("CREATE UNIQUE INDEX one_per_type ON eventcore_events (event_type)")
        .expect("unique index");
    let id = StreamId::try_new("constrained").expect("stream");
    let _ = store.append_events(batch(&id, 0, 1)).await.expect("seed");

    // When the second append uses the current version
    let failure = store
        .append_events(batch(&id, 1, 1))
        .await
        .err()
        .expect("constraint");

    // Then a retry cannot help, and the caller can inspect the original error
    assert!(matches!(
        failure,
        EventStoreError::StoreFailure {
            operation: Operation::AppendEvents,
            ..
        }
    ));
    assert_eq!(
        std::error::Error::source(&failure)
            .and_then(|e| e.downcast_ref::<rusqlite::Error>())
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    );
}

#[tokio::test]
async fn a_paused_read_releases_the_connection_and_keeps_its_original_end() {
    // Given full and suffix reads spanning several pages, including an exact page boundary
    let store = SqliteEventStore::in_memory().expect("open");
    store.migrate().await.expect("schema");
    let id = StreamId::try_new("long").expect("stream");
    let _ = store.append_events(batch(&id, 0, 200)).await.expect("seed");
    let mut full = store.read_stream::<Entry>(id.clone()).await.expect("read");
    assert_eq!(full.next().await.expect("first").expect("event").number, 1);

    // When a suffix read, checkpoint load and append run while the full reader is paused
    let suffix = timeout(Duration::from_secs(3), async {
        let mut suffix = store
            .read_stream_after::<Entry>(id.clone(), StreamVersion::new(72))
            .await
            .expect("suffix");
        assert_eq!(
            suffix.next().await.expect("first").expect("event").number,
            73
        );
        assert_eq!(store.load("idle").await.expect("checkpoint"), None);
        let _ = store
            .append_events(batch(&id, 200, 1))
            .await
            .expect("append");
        suffix
    })
    .await
    .expect("paused readers must not block other calls");

    // Then both reads end at 200, without missing or repeating a page boundary
    assert!(
        collect_events(full)
            .await
            .expect("full")
            .iter()
            .map(|e| e.number)
            .eq(2..=200)
    );
    assert!(
        collect_events(suffix)
            .await
            .expect("suffix")
            .iter()
            .map(|e| e.number)
            .eq(74..=200)
    );
}

#[tokio::test]
async fn an_unreadable_row_does_not_hide_the_valid_prefix_of_its_page() {
    // Given two valid rows and then a BLOB where a JSON text column is expected
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("events.db");
    let store = SqliteEventStore::new(SqliteConfig {
        path: path.clone(),
        encryption_key: None,
    })
    .expect("open");
    store.migrate().await.expect("schema");
    let id = StreamId::try_new("mixed").expect("stream");
    let _ = store.append_events(batch(&id, 0, 2)).await.expect("seed");
    rusqlite::Connection::open(path).expect("connection").execute_batch(
        "INSERT INTO eventcore_events (event_id, stream_id, stream_version, event_type, event_data)
         VALUES ('0194ac71-0220-7103-a2d1-020304050607', 'mixed', 3, 'Entry', x'ff')",
    ).expect("bad row");

    // When reading the suffix starting at the second row
    let mut stream = store
        .read_stream_after::<Entry>(id, StreamVersion::new(1))
        .await
        .expect("read");

    // Then the valid event arrives before the row error, and the stream ends
    assert_eq!(
        stream.next().await.expect("second").expect("valid").number,
        2
    );
    let error = stream
        .next()
        .await
        .expect("third")
        .expect_err("invalid column");
    assert!(matches!(
        error,
        EventStoreError::StoreFailure {
            operation: Operation::ReadStream,
            ..
        }
    ));
    assert!(matches!(
        std::error::Error::source(&error).and_then(|e| e.downcast_ref::<rusqlite::Error>()),
        Some(rusqlite::Error::InvalidColumnType(..))
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn an_unpolled_reader_does_not_reserve_the_connection_or_freeze_the_head() {
    // Given a reader whose first page has not been requested
    let store = SqliteEventStore::in_memory().expect("open");
    store.migrate().await.expect("schema");
    let id = StreamId::try_new("unread").expect("stream");
    let _ = store.append_events(batch(&id, 0, 65)).await.expect("seed");
    let stream = store.read_stream::<Entry>(id.clone()).await.expect("read");

    // When another operation uses the store before the first poll
    timeout(Duration::from_secs(3), async {
        assert_eq!(store.load("idle").await.expect("checkpoint"), None);
        let _ = store
            .append_events(batch(&id, 65, 1))
            .await
            .expect("append");
    })
    .await
    .expect("unpolled reader must not block other calls");

    // Then the first poll sees the new head
    assert!(
        collect_events(stream)
            .await
            .expect("full")
            .iter()
            .map(|e| e.number)
            .eq(1..=66)
    );
}
