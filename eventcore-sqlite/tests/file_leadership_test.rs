use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use eventcore_sqlite::{SqliteConfig, SqliteCoordinationError, SqliteEventStore, rusqlite};
use eventcore_types::ProjectorCoordinator;
use wait_timeout::ChildExt;

fn open(path: &Path) -> SqliteEventStore {
    SqliteEventStore::new(SqliteConfig {
        path: path.to_owned(),
        encryption_key: None,
    })
    .expect("open file store")
}

const NAME: &str = "../loans/overdue:本";

#[tokio::test]
async fn independent_connections_share_leadership_until_the_guard_drops() {
    // Given two openers of the same database, one using a supplied connection.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let store = open(&path);
    let other = SqliteEventStore::from_connection(rusqlite::Connection::open(&path).unwrap());

    // When a leader outlives the store that granted it,
    let leader = store.try_acquire(NAME).await.unwrap();
    drop(store);

    // Then exclusion is specific to that database and the exact name.
    assert!(matches!(
        other.try_acquire(NAME).await,
        Err(SqliteCoordinationError::LeadershipNotAcquired { subscription_name })
            if subscription_name == NAME
    ));
    let _different_name = other.try_acquire("../loans_overdue:本").await.unwrap();
    let _different_file = open(&dir.path().join("library.sqlite"))
        .try_acquire(NAME)
        .await
        .unwrap();
    drop(leader);
    let _successor = other.try_acquire(NAME).await.unwrap();
}

#[tokio::test]
async fn another_process_observes_leadership_and_exit_releases_it() {
    const CHILD_DB: &str = "EVENTCORE_SQLITE_LEADERSHIP_CHILD_DB";
    if let Some(path) = std::env::var_os(CHILD_DB) {
        let store = open(Path::new(&path));
        assert!(matches!(
            store.try_acquire(NAME).await,
            Err(SqliteCoordinationError::LeadershipNotAcquired { .. })
        ));
        let _held_at_exit = store.try_acquire("second").await.unwrap();
        // Exit without running destructors. A distinctive code also proves the test ran.
        std::process::exit(42);
    }

    // Given a leader in this process,
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let store = open(&path);
    let _leader = store.try_acquire(NAME).await.unwrap();

    // When another process opens the same file and tries both names,
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "another_process_observes_leadership_and_exit_releases_it",
            "--nocapture",
        ])
        .env(CHILD_DB, path)
        .spawn()
        .unwrap();
    let Some(status) = child.wait_timeout(Duration::from_secs(15)).unwrap() else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("child blocked on a nonblocking acquisition");
    };

    // Then only the other name was available. Unlike explicit guard drop,
    // cleanup on process death may be delayed by the operating system.
    assert_eq!(status.code(), Some(42));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match store.try_acquire("second").await {
            Ok(_successor) => break,
            Err(SqliteCoordinationError::LeadershipNotAcquired { .. })
                if Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("leadership unavailable after process exit: {error}"),
        }
    }
}

#[cfg(feature = "encryption")]
#[tokio::test]
async fn encrypted_connections_share_the_same_file_lock() {
    // Given a keyed database with an encrypted schema,
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("encrypted.db");
    let connect = || {
        SqliteEventStore::new(SqliteConfig {
            path: path.clone(),
            encryption_key: Some("test-only passphrase".into()),
        })
        .unwrap()
    };
    let first = connect();
    first.migrate().await.unwrap();
    assert!(
        !std::fs::read(&path)
            .unwrap()
            .starts_with(b"SQLite format 3\0")
    );
    let second = connect();

    // When one connection takes leadership, the other cannot.
    let guard = first.try_acquire(NAME).await.unwrap();
    assert!(matches!(
        second.try_acquire(NAME).await,
        Err(SqliteCoordinationError::LeadershipNotAcquired { .. })
    ));

    // Then dropping the guard lets the other connection take over immediately.
    drop(guard);
    let _next = second.try_acquire(NAME).await.unwrap();
}

#[tokio::test]
async fn lock_directory_failure_must_not_grant_local_leadership() {
    // Given a file where the sidecar directory should be,
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir.path().join("library.db"));
    let obstruction = dir.path().join("library.db.eventcore-locks");
    std::fs::write(&obstruction, "not a directory").unwrap();

    // When acquisition fails, it is neither contention nor a local success.
    let error = store.try_acquire(NAME).await.unwrap_err();
    assert!(matches!(error, SqliteCoordinationError::Io(_)));
    assert!(!SqliteEventStore::is_contention(&error));
    assert!(!eventcore_sqlite::SqliteProjectorCoordinator::is_contention(&error));

    // Then correcting the directory permits a retry.
    std::fs::remove_file(obstruction).unwrap();
    let _leader = store.try_acquire(NAME).await.unwrap();
}

#[tokio::test]
async fn private_databases_coordinate_only_their_own_callers() {
    // Given two private databases,
    let first = SqliteEventStore::in_memory().unwrap();
    let second = SqliteEventStore::in_memory().unwrap();

    // When both run the same projector,
    let leader = first.try_acquire(NAME).await.unwrap();
    let _independent = second.try_acquire(NAME).await.unwrap();

    // Then only the first store's guard prevents a second local acquisition.
    assert!(matches!(
        first.try_acquire(NAME).await,
        Err(SqliteCoordinationError::LeadershipNotAcquired { .. })
    ));
    drop(leader);
    let _successor = first.try_acquire(NAME).await.unwrap();
}
