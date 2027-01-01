//! Infrastructure errors through the public file-store traits.

use std::error::Error;
use std::{fs, io};

use eventcore_fs::{FileEventStore, FsEventStoreError};
use eventcore_testing::contract::ContractTestEvent;
use eventcore_types::{
    BatchSize, CommandStateSnapshot, CommandStateSnapshotId, EventFilter, EventPage, EventReader,
    EventStore, EventStoreError, Operation, StreamId, StreamVersion, StreamWrites,
};
use tempfile::TempDir;

fn first_write() -> StreamWrites {
    let stream = StreamId::try_new("copy-1").expect("stream");
    StreamWrites::new()
        .register_stream(stream.clone(), StreamVersion::new(0))
        .and_then(|writes| writes.append(ContractTestEvent::new(stream)))
        .expect("writes")
}

fn io_cause(error: &EventStoreError, expected: Operation) -> &io::Error {
    assert!(
        matches!(error, EventStoreError::StoreFailure { operation, .. } if *operation == expected)
    );
    std::iter::successors(error.source(), |&cause| cause.source())
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .expect("filesystem error in the source chain")
}

#[tokio::test]
async fn append_preserves_the_file_write_error() {
    // Given a store whose staging directory has disappeared
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    fs::remove_dir(dir.path().join("tmp")).expect("remove staging directory");

    // When the writer cannot create the transaction file
    let Err(error) = store.append_events(first_write()).await else {
        panic!("append succeeded without a staging directory");
    };

    // Then the failure identifies the staging file, not the final event file
    assert!(matches!(
        error.source().and_then(|e| e.downcast_ref::<FsEventStoreError>()),
        Some(FsEventStoreError::InitFailed { path, .. }) if path.parent() == Some(dir.path().join("tmp").as_path())
    ));
    assert_eq!(
        io_cause(&error, Operation::AppendEvents).kind(),
        io::ErrorKind::NotFound
    );
}

#[tokio::test]
#[tracing_test::traced_test]
async fn snapshot_read_errors_identify_the_callers_operation() {
    // Given a snapshot whose file has been replaced by a directory
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    let id = CommandStateSnapshotId::try_new("copy").expect("id");
    let snapshot = CommandStateSnapshot::new(serde_json::json!(0), Default::default());
    store
        .save_command_state_snapshot(id.clone(), snapshot.clone())
        .await
        .expect("save");
    let file = fs::read_dir(dir.path().join(".eventcore/snapshots"))
        .expect("snapshots")
        .next()
        .expect("snapshot exists")
        .expect("entry")
        .path();
    fs::remove_file(&file).expect("remove snapshot");
    fs::create_dir(&file).expect("block reads");

    // When loading directly or checking the old snapshot before replacement
    let load = store
        .load_command_state_snapshot(id.clone())
        .await
        .expect_err("load");
    let save = store
        .save_command_state_snapshot(id, snapshot)
        .await
        .expect_err("save");

    // Then both operations are logged and retain the underlying filesystem error
    assert!(logs_contain("operation=load_command_state_snapshot"));
    assert!(logs_contain("operation=save_command_state_snapshot"));
    let kind = fs::read(file).expect_err("cannot read a directory").kind();
    assert_eq!(
        io_cause(&load, Operation::LoadCommandStateSnapshot).kind(),
        kind
    );
    assert_eq!(
        io_cause(&save, Operation::SaveCommandStateSnapshot).kind(),
        kind
    );
}

#[tokio::test]
#[tracing_test::traced_test]
async fn snapshot_write_preserves_the_file_creation_error() {
    // Given no snapshot directory to write into
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    fs::remove_dir(dir.path().join(".eventcore/snapshots")).expect("remove snapshots");

    // When saving a new snapshot
    let error = store
        .save_command_state_snapshot(
            CommandStateSnapshotId::try_new("copy").expect("id"),
            CommandStateSnapshot::new(serde_json::json!(0), Default::default()),
        )
        .await
        .expect_err("save");

    // Then the missing file on lookup was a cache miss, but creation failed
    assert!(logs_contain("operation=save_command_state_snapshot"));
    assert_eq!(
        io_cause(&error, Operation::SaveCommandStateSnapshot).kind(),
        io::ErrorKind::NotFound
    );
}

#[tokio::test]
async fn global_reads_retain_the_ingestion_log_failure_until_reopen() {
    // Given a committed append whose ingestion order could not be persisted
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    let log = dir.path().join("index/ingestion.log");
    fs::create_dir(&log).expect("block log creation");
    let _ = store.append_events(first_write()).await.expect("committed");
    fs::remove_dir(log).expect("repair");

    // When polling either global read API before reopening
    let page = EventPage::first(BatchSize::new(1));
    let read = store
        .read_events::<ContractTestEvent>(EventFilter::all(), page)
        .await
        .expect_err("read");
    let results = store
        .read_event_results::<ContractTestEvent>(EventFilter::all(), page)
        .await
        .expect_err("results");

    // Then neither poll consumes the original I/O cause
    assert_eq!(
        io_cause(&read, Operation::ReadEvents).kind(),
        io_cause(&results, Operation::ReadEvents).kind()
    );
}
