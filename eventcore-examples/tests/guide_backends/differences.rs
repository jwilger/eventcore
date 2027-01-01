//! Every backend must reject a stale decision even if it records nothing.

use eventcore::sqlite::SqliteEventStore;
use eventcore::{RetryPolicy, execute};
use eventcore_fs::FileEventStore;
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{EventStore, EventStoreError, StreamVersion, StreamWrites};

use crate::domain::{AcquireCopy, copy_stream};

// ANCHOR: stale_no_op
/// Plays a command that read the copy's stream while it was empty, decided to
/// record nothing, and reached the store after another command had acquired
/// the copy.
pub(crate) async fn append_nothing_after_a_stale_read<S: EventStore>(
    store: &S,
) -> Result<(), Box<dyn std::error::Error>> {
    let _ = execute(
        store,
        AcquireCopy {
            copy: copy_stream("7"),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;

    let nothing_to_record =
        StreamWrites::new().register_stream(copy_stream("7"), StreamVersion::new(0))?;
    let _ = store.append_events(nothing_to_record).await?;
    Ok(())
}
// ANCHOR_END: stale_no_op

pub(crate) fn is_version_conflict(result: &Result<(), Box<dyn std::error::Error>>) -> bool {
    result.as_ref().is_err_and(|error| {
        matches!(
            error.downcast_ref::<EventStoreError>(),
            Some(EventStoreError::VersionConflict { .. })
        )
    })
}

#[tokio::test]
async fn the_memory_store_rejects_a_stale_read_that_records_nothing() {
    let store = InMemoryEventStore::new();

    let result = append_nothing_after_a_stale_read(&store).await;

    assert!(is_version_conflict(&result));
}

#[tokio::test]
async fn sqlite_rejects_a_stale_read_that_records_nothing() -> Result<(), Box<dyn std::error::Error>>
{
    let store = SqliteEventStore::in_memory()?;
    store.migrate().await?;

    let result = append_nothing_after_a_stale_read(&store).await;

    assert!(is_version_conflict(&result));
    Ok(())
}

#[tokio::test]
async fn the_file_store_rejects_a_stale_read_that_records_nothing()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = FileEventStore::open(directory.path())?;

    let result = append_nothing_after_a_stale_read(&store).await;

    assert!(is_version_conflict(&result));
    // A successful check also leaves just the original transaction file.
    let current = StreamWrites::new().register_stream(copy_stream("7"), StreamVersion::new(1))?;
    let _ = store.append_events(current).await?;
    assert_eq!(
        std::fs::read_dir(directory.path().join("events"))?.count(),
        1
    );
    Ok(())
}
