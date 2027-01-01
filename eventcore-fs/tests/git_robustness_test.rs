//! Git-integration robustness: read-time fsck and dangling-transaction
//! handling (ADR-0046).
//!
//! `merge=union` keeps a `git merge` of `events/` conflict-free for the additive
//! case, but it can *mask* an illegal in-place edit of a JSONL file. A read-time
//! content-hash fsck catches that: a transaction whose payload no longer matches
//! the integrity anchor in its header is rejected and surfaced via `status()`.
//! Separately, a partial or aborted `git merge` can leave a transaction whose
//! `parent_transaction_ids` reference files that did not arrive; such a
//! transaction is reported as a `DanglingTransaction` rather than crashing or
//! being silently dropped.

use std::path::{Path, PathBuf};

use eventcore_fs::{FileEventStore, FsConfig, FsEventStoreError, FsyncPolicy, TransactionId};
use eventcore_types::{
    Event, EventStore, EventStoreError, Operation, StreamId, StreamVersion, StreamWrites,
    collect_events,
};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    stream_id: StreamId,
    text: String,
}

impl Event for Note {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "Note"
    }
}

async fn append(store: &FileEventStore, stream_id: &StreamId, expected: usize, text: &str) {
    let writes = StreamWrites::new()
        .register_stream(stream_id.clone(), StreamVersion::new(expected))
        .and_then(|writes| {
            writes.append(Note {
                stream_id: stream_id.clone(),
                text: text.to_string(),
            })
        })
        .expect("build writes");
    let _ = store.append_events(writes).await.expect("append succeeds");
}

fn transaction_files(events_dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(events_dir)
        .expect("read events dir")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .collect();
    files.sort();
    files
}

fn transaction_id_of(path: &Path) -> TransactionId {
    let stem = path.file_stem().and_then(|s| s.to_str()).expect("stem");
    TransactionId::new(Uuid::parse_str(stem).expect("uuid stem"))
}

#[tokio::test]
async fn failed_refresh_blocks_stale_decisions_until_the_merge_is_repaired() {
    // Given a malformed incoming file and a second handle to the old index
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    let handle = store.clone();
    let id = StreamId::try_new("account").expect("stream");
    append(&store, &id, 0, "opened").await;
    let bad = dir.path().join("events/bad.jsonl");
    std::fs::write(&bad, "not a transaction\n").expect("incomplete file");

    // When the refresh fails, the caller gets the cause, not a cached success
    assert!(
        matches!(store.refresh().await, Err(FsEventStoreError::Corrupted { path, .. }) if path == bad)
    );
    assert!(handle.status().is_err());
    assert!(handle.read_stream::<Note>(id.clone()).await.is_err());
    let stale = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(1))
        .expect("expected");
    assert!(matches!(
        handle.append_events(stale).await,
        Err(EventStoreError::StoreFailure {
            operation: Operation::AppendEvents,
            ..
        })
    ));

    // Then a successful rescan lets every handle use the store again
    std::fs::remove_file(bad).expect("repair");
    handle.refresh().await.expect("refresh");
    append(&store, &id, 1, "recovered").await;
    assert!(store.status().expect("status").is_clean());
}

#[tokio::test]
async fn open_reports_a_parent_cycle_instead_of_returning_partial_history() {
    // Given one valid root and a second transaction with a circular parent link
    let dir = TempDir::new().expect("temp dir");
    let account = StreamId::try_new("account-1").expect("stream id");
    {
        let store = FileEventStore::open(dir.path()).expect("open");
        append(&store, &account, 0, "root").await;
        append(&store, &account, 1, "child").await;
    }
    let files = transaction_files(&dir.path().join("events"));
    let child = &files[1];
    let contents = std::fs::read_to_string(child).expect("read transaction");
    let cycle = contents.replace(
        &transaction_id_of(&files[0]).to_string(),
        &transaction_id_of(child).to_string(),
    );
    std::fs::write(child, cycle).expect("change parent");

    // When reopening the store, even the valid prefix must not be served
    let result = FileEventStore::open(dir.path());
    // Then the caller can distinguish an invalid graph from missing parents
    assert!(
        matches!(result, Err(FsEventStoreError::Corrupted { detail, .. }) if detail.contains("cycle"))
    );
}

async fn assert_incomplete_history_is_read_only(
    store: &FileEventStore,
    account: &StreamId,
    version: usize,
) {
    let writes = StreamWrites::new()
        .register_stream(account.clone(), StreamVersion::new(version))
        .and_then(|writes| {
            writes.append(Note {
                stream_id: account.clone(),
                text: "unsafe".into(),
            })
        })
        .expect("build writes");
    assert!(matches!(
        store.append_events(writes).await,
        Err(EventStoreError::StoreFailure {
            operation: Operation::AppendEvents,
            source: Some(cause),
        }) if cause.to_string().contains("incomplete history")
    ));
    assert!(
        matches!(store.reconcile::<Note, _>(|_| panic!("resolver ran on incomplete history")).await,
        Err(FsEventStoreError::Corrupted { detail, .. }) if detail.contains("incomplete"))
    );
}

#[tokio::test]
async fn an_incomplete_merge_does_not_call_the_resolver_even_for_a_visible_fork() {
    // Given two competing writes and an unrelated missing ancestor on one branch
    let local = TempDir::new().expect("local");
    let other = TempDir::new().expect("other");
    let account = StreamId::try_new("account").expect("stream id");
    let unrelated = StreamId::try_new("unrelated").expect("stream id");
    {
        let left = FileEventStore::open(local.path()).expect("left");
        let right = FileEventStore::open(other.path()).expect("right");
        append(&left, &account, 0, "left").await;
        append(&right, &unrelated, 0, "absent").await;
        append(&right, &account, 0, "right").await;
    }
    let events = local.path().join("events");
    let child = &transaction_files(&other.path().join("events"))[1];
    let _ = std::fs::copy(child, events.join(child.file_name().expect("name"))).expect("merge");

    // When reopened, the fork is visible for diagnosis
    let store = FileEventStore::open(local.path()).expect("partial merge");
    assert_eq!(store.detect_forks().expect("forks").len(), 1);
    // Then neither the writer nor the resolver can act on it
    assert_incomplete_history_is_read_only(&store, &account, 2).await;
    assert_eq!(transaction_files(&events).len(), 2);
}

#[tokio::test]
async fn a_hand_edited_transaction_file_is_rejected_by_fsck() {
    let dir = TempDir::new().expect("temp dir");
    let account = StreamId::try_new("account-1").expect("stream id");

    {
        // No fsync keeps the test fast; integrity is independent of durability.
        let store = FileEventStore::open_with_config(
            FsConfig::new(dir.path()).with_fsync(FsyncPolicy::None),
        )
        .expect("open");
        append(&store, &account, 0, "genuine").await;
    }

    // Hand-edit the event payload, leaving the header's integrity anchor stale —
    // exactly the illegal edit a union merge would silently splice in.
    let events_dir = dir.path().join("events");
    let file = transaction_files(&events_dir).remove(0);
    let original = std::fs::read_to_string(&file).expect("read txn");
    let tampered = original.replace("genuine", "tampered");
    assert_ne!(original, tampered, "the edit changed the payload");
    std::fs::write(&file, &tampered).expect("write tampered");

    // Reopening must not crash. The tampered transaction is rejected and
    // surfaced via status(), not parsed as trustworthy.
    let store = FileEventStore::open(dir.path()).expect("reopen does not crash");
    let status = store.status().expect("status");
    assert_eq!(
        status.integrity_failures().len(),
        1,
        "the hand-edited transaction is reported as an integrity failure"
    );
    assert_eq!(
        status.integrity_failures()[0].transaction_id(),
        transaction_id_of(&file),
        "the failure names the tampered transaction"
    );
    assert!(
        !status.is_clean(),
        "a store with a tampered file is not clean"
    );

    // When the entire rejected history is absent from the index, no new root is safe.
    assert_incomplete_history_is_read_only(&store, &account, 0).await;
    assert_eq!(transaction_files(&events_dir).len(), 1);
    let event_stream = store
        .read_stream::<Note>(account)
        .await
        .expect("read does not panic");
    let notes: Vec<Note> = collect_events(event_stream).await.expect("collect");
    assert_eq!(
        notes.len(),
        0,
        "the tampered transaction is excluded from the linearized history"
    );
}

#[tokio::test]
async fn a_transaction_referencing_an_absent_parent_is_reported_as_dangling() {
    let dir = TempDir::new().expect("temp dir");
    let account = StreamId::try_new("account-1").expect("stream id");

    {
        let store = FileEventStore::open_with_config(
            FsConfig::new(dir.path()).with_fsync(FsyncPolicy::None),
        )
        .expect("open");
        append(&store, &account, 0, "first").await;
        append(&store, &account, 1, "second").await;
    }

    // Simulate a partial/aborted git merge: the parent transaction's file did
    // not come across, but its child did.
    let events_dir = dir.path().join("events");
    let files = transaction_files(&events_dir);
    let parent_id = transaction_id_of(&files[0]);
    let child_id = transaction_id_of(&files[1]);
    let missing = dir.path().join("pending");
    std::fs::rename(&files[0], &missing).expect("set aside parent file");

    let store = FileEventStore::open(dir.path()).expect("reopen does not crash");
    let status = store.status().expect("status");
    let dangling = status.dangling();
    assert_eq!(dangling.len(), 1, "exactly one dangling transaction");
    assert_eq!(
        dangling[0].transaction_id(),
        child_id,
        "the child whose parent is absent is reported as dangling"
    );
    assert!(
        dangling[0].missing_parents().contains(&parent_id),
        "the dangling report names the absent parent"
    );

    // When an append would reuse the child's base, reject it rather than
    // producing a fork that only appears on reopen. Reads remain available.
    assert_incomplete_history_is_read_only(&store, &account, 1).await;
    assert_eq!(transaction_files(&events_dir).len(), 1);
    let event_stream = store
        .read_stream::<Note>(account.clone())
        .await
        .expect("read does not panic");
    let notes: Vec<Note> = collect_events(event_stream).await.expect("collect");
    assert!(
        notes.iter().any(|note| note.text == "second"),
        "the dangling transaction's events are not silently dropped"
    );
    // Then a refresh restores normal appends without changing an existing reader.
    let old = store
        .read_stream::<Note>(account.clone())
        .await
        .expect("old reader");
    std::fs::rename(missing, &files[0]).expect("complete merge");
    store.refresh().await.expect("complete history");
    assert_eq!(collect_events(old).await.expect("original view"), notes);
    append(&store, &account, 2, "third").await;
    assert!(store.status().expect("status").is_clean());
}
