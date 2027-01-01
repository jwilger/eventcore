use super::*;
use eventcore_types::collect_events;
use eventcore_types::{CommandStateSnapshot, CommandStateSnapshotId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tempfile::TempDir;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TestEvent {
    stream_id: StreamId,
    data: String,
}

impl Event for TestEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "TestEvent"
    }
}

fn stream(name: &str) -> StreamId {
    StreamId::try_new(name).expect("valid stream id")
}

async fn append_one(store: &FileEventStore, stream_id: &StreamId, expected: usize, data: &str) {
    let writes = StreamWrites::new()
        .register_stream(stream_id.clone(), StreamVersion::new(expected))
        .and_then(|writes| {
            writes.append(TestEvent {
                stream_id: stream_id.clone(),
                data: data.to_string(),
            })
        })
        .expect("build writes");
    let _ = store.append_events(writes).await.expect("append succeeds");
}

fn transaction_files(events_dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(events_dir)
        .expect("read events dir")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .collect();
    files.sort();
    files
}

// Faults are one-shot and keyed by private tempdir paths. Unlike permission
// bits they also exercise the failure path as root, including on worker threads.
static FLUSH_FAULTS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub(super) fn fail_next_flush(dir: &Path) {
    FLUSH_FAULTS.lock().expect("faults").push(dir.to_owned());
}

pub(super) fn check_flush(dir: &Path) -> std::io::Result<()> {
    let mut faults = FLUSH_FAULTS.lock().expect("faults");
    if let Some(i) = faults.iter().position(|path| path == dir) {
        let _ = faults.swap_remove(i);
        return Err(std::io::Error::other("directory flush failed"));
    }
    Ok(())
}

#[test]
fn full_open_requires_directory_sync_through_new_root_components() {
    let dir = TempDir::new().expect("root");
    for component in [
        "",
        "new",
        "new/store",
        "new/store/events",
        "new/store/index",
        "new/store/.eventcore/snapshots",
    ] {
        let base = dir.path().join(Uuid::now_v7().to_string());
        fs::create_dir(&base).expect("base");
        let root = base.join("new/store");
        fail_next_flush(&base.join(component));
        assert!(
            matches!(
                FileEventStore::open(&root),
                Err(FsEventStoreError::InitFailed { .. })
            ),
            "{component}"
        );
    }
    let root = dir.path().join("more/new/store");
    fail_next_flush(dir.path());
    assert!(matches!(
        FileCheckpointStore::open(&root),
        Err(FsCheckpointError::Io(_))
    ));
    fail_next_flush(&root.join("checkpoints"));
    let _store =
        FileCheckpointStore::open_with_config(FsConfig::new(&root).with_fsync(FsyncPolicy::None))
            .expect("no flush");
    assert!(matches!(
        FileCheckpointStore::open(&root),
        Err(FsCheckpointError::Io(_))
    ));
}

fn first_write() -> StreamWrites {
    let account = stream("account");
    StreamWrites::new()
        .register_stream(account.clone(), StreamVersion::new(0))
        .and_then(|writes| {
            writes.append(TestEvent {
                stream_id: account,
                data: "first".into(),
            })
        })
        .expect("writes")
}

#[tokio::test]
async fn a_poisoned_index_reports_read_stream_at_open_and_during_replay() {
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    let _ = store.append_events(first_write()).await.expect("append");
    let events = store
        .read_stream::<TestEvent>(stream("account"))
        .await
        .expect("stream");

    let index = store.current_index().expect("index");
    assert!(
        std::thread::spawn(move || {
            let _writer = index.write().expect("index");
            panic!("poison the index");
        })
        .join()
        .is_err()
    );

    let Err(open) = store.read_stream::<TestEvent>(stream("account")).await else {
        panic!("opened a poisoned index");
    };
    let replay = collect_events(events).await.expect_err("replay");
    for error in [open, replay] {
        assert!(matches!(error, EventStoreError::StoreFailure {
            operation: Operation::ReadStream,
            source: Some(cause),
        } if cause.to_string().contains("index lock poisoned")));
    }
}

#[test]
fn cancelled_append_still_publishes_before_retry() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .expect("runtime");
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    runtime.block_on(async {
        // Keep the only blocking thread busy until the caller has gone away.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let worker = tokio::task::spawn_blocking(move || { let _ = wait.recv(); });
        let mut pending = Box::pin(store.append_events(first_write()));
        assert!(futures::poll!(&mut pending).is_pending());
        drop(pending);
        assert!(store.shared.append_lock.try_lock().is_err());
        let mut retry = Box::pin(store.append_events(first_write()));
        assert!(futures::poll!(&mut retry).is_pending());
        drop(release);
        worker.await.expect("worker");
        assert!(matches!(retry.await, Err(EventStoreError::VersionConflict { actual, .. }) if actual == StreamVersion::new(1)));
        assert_eq!(transaction_files(&dir.path().join("events")).len(), 1);
    });
}

#[test]
fn cancelled_refresh_excludes_stale_reads_and_publishes_before_the_next_append() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .expect("runtime");
    let dir = TempDir::new().expect("root");
    let remote = TempDir::new().expect("remote");
    let store = FileEventStore::open(dir.path()).expect("open");
    let writer = store.clone();
    let events = dir.path().join("events");
    runtime.block_on(async {
        let stale = first_write();
        let other = FileEventStore::open(remote.path()).expect("other");
        let _ = other.append_events(first_write()).await.expect("remote write");
        for file in transaction_files(&remote.path().join("events")) {
            let _ = fs::copy(&file, events.join(file.file_name().expect("name"))).expect("merge");
        }

        // Do not let the refresh worker start until the caller has gone away.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let worker = tokio::task::spawn_blocking(move || { let _ = wait.recv(); });
        let mut refresh = Box::pin(store.refresh());
        assert!(futures::poll!(&mut refresh).is_pending());
        drop(refresh);
        assert!(writer.status().is_err(), "disable stale index before dispatch");
        assert!(writer.shared.append_lock.try_lock().is_err());
        let mut write = Box::pin(writer.append_events(stale));
        assert!(futures::poll!(&mut write).is_pending());
        drop(release);
        worker.await.expect("worker");
        assert!(matches!(write.await, Err(EventStoreError::VersionConflict { stream_id, expected, actual })
            if stream_id == stream("account") && expected == StreamVersion::new(0) && actual == StreamVersion::new(1)));
        assert_eq!(transaction_files(&events).len(), 1);
        append_one(&writer, &stream("account"), 1, "second").await;
        assert_eq!(transaction_files(&events).len(), 2);
        store.refresh().await.expect("rescan");
        assert!(store.status().expect("status").is_clean());
    });
}

#[test]
fn cancelled_file_writes_keep_the_directory_locked_until_finished() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .expect("runtime");
    for snapshot in [true, false] {
        let dir = TempDir::new().expect("root");
        runtime.block_on(async {
            let store = FileEventStore::open(dir.path()).expect("open");
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let worker = tokio::task::spawn_blocking(move || {
                let _ = wait.recv();
            });
            if snapshot {
                let mut save = Box::pin(store.save_command_state_snapshot(
                    CommandStateSnapshotId::try_new("state").expect("id"),
                    CommandStateSnapshot::new(serde_json::json!(0), HashMap::new()),
                ));
                assert!(futures::poll!(&mut save).is_pending());
            } else {
                let mut write = Box::pin(store.append_events(first_write()));
                assert!(futures::poll!(&mut write).is_pending());
            }
            drop(store);
            let reopen = FileEventStore::open(dir.path());
            drop(release);
            worker.await.expect("worker");
            tokio::task::spawn_blocking(|| ()).await.expect("drain");
            assert!(matches!(reopen, Err(FsEventStoreError::StoreLocked { .. })));
            let _store = FileEventStore::open(dir.path()).expect("released on completion");
        });
    }
}

#[tokio::test]
async fn an_ingestion_failure_does_not_undo_a_committed_append_or_issue_unstable_positions() {
    use eventcore_types::BatchSize;
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    let log = dir.path().join("index/ingestion.log");
    fs::create_dir(&log).expect("block log creation");
    let _ = store.append_events(first_write()).await.expect("committed");
    assert!(matches!(
        store.append_events(first_write()).await,
        Err(EventStoreError::VersionConflict { .. })
    ));
    fs::remove_dir(&log).expect("repair");
    append_one(&store, &stream("account"), 1, "second").await;
    let history = collect_events(
        store
            .read_stream::<TestEvent>(stream("account"))
            .await
            .expect("stream"),
    )
    .await
    .expect("events");
    assert_eq!(history.len(), 2);
    let page = EventPage::first(BatchSize::new(10));
    assert!(
        store
            .read_events::<TestEvent>(EventFilter::all(), page)
            .await
            .is_err()
    );
    store.refresh().await.expect("recover without reopening");
    let recovered = store
        .read_events::<TestEvent>(EventFilter::all(), page)
        .await
        .expect("reassigned positions");
    drop(store);
    let reopened = FileEventStore::open(dir.path()).expect("recover");
    let events = reopened
        .read_events::<TestEvent>(EventFilter::all(), page)
        .await
        .expect("positions");
    assert_eq!(events, recovered);
    assert_eq!(
        events
            .into_iter()
            .map(|(event, _)| event)
            .collect::<Vec<_>>(),
        history
    );
}

#[tokio::test]
async fn failed_directory_flush_still_publishes_the_renamed_transaction() {
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    let events = dir.path().join("events");
    fail_next_flush(&events);
    assert!(matches!(
        store.append_events(first_write()).await,
        Err(EventStoreError::StoreFailure {
            operation: Operation::AppendEvents,
            source: Some(cause),
        }) if cause.source().is_some_and(|error| error.is::<std::io::Error>())
    ));
    assert!(matches!(
        store.append_events(first_write()).await,
        Err(EventStoreError::VersionConflict { .. })
    ));
    assert_eq!(transaction_files(&events).len(), 1);
}

#[tokio::test]
async fn failed_resolution_flush_still_settles_the_fork_and_tail_repair_keeps_merge_order() {
    let local = TempDir::new().expect("local");
    let remote = TempDir::new().expect("remote");
    let account = stream("account");
    for (dir, text) in [(&remote, "earlier"), (&local, "later")] {
        let store = FileEventStore::open(dir.path()).expect("open");
        append_one(&store, &account, 0, text).await;
    }
    let other = transaction_files(&remote.path().join("events")).remove(0);
    let (mut header, entries) = parse_transaction(&other).expect("read");
    header.created_at = "2000-01-01T00:00:00Z".into();
    let events = local.path().join("events");
    fs::write(
        events.join(other.file_name().expect("name")),
        serialize_transaction(&header, &entries).expect("body"),
    )
    .expect("merge");
    let store = FileEventStore::open(local.path()).expect("merged");
    assert_eq!(store.detect_forks().expect("before").len(), 1);
    fail_next_flush(&events);
    let result = store
        .reconcile::<TestEvent, _>(|_| {
            ResolutionOutcome::Resolve(vec![TestEvent {
                stream_id: account.clone(),
                data: "settled".into(),
            }])
        })
        .await;
    assert!(matches!(result, Err(FsEventStoreError::InitFailed { path, .. }) if path == events));
    assert!(store.status().expect("after").is_clean());
    drop(store);
    let log = local.path().join("index/ingestion.log");
    let valid = fs::read(&log).expect("log");
    fs::write(&log, &valid[..valid.len() - 10]).expect("tear");
    let store = FileEventStore::open(local.path()).expect("repair");
    assert!(store.status().expect("reopen").is_clean());
    assert_eq!(fs::read(log).expect("repaired"), valid);
    let history = collect_events(store.read_stream::<TestEvent>(account).await.expect("read"))
        .await
        .expect("history");
    assert_eq!(history[0].data, "earlier");
}

#[test]
fn directory_sync_failure_is_reported_after_rename_only_under_full() {
    let dir = TempDir::new().expect("root");
    let tmp = dir.path().join("tmp");
    let target = dir.path().join("event");
    let missing = dir.path().join("unavailable");
    assert!(replace_file(&tmp, &target, &missing, b"event", FsyncPolicy::Full).is_err());
    assert_eq!(fs::read_to_string(&target).expect("renamed"), "event");
    replace_file(&tmp, &target, &missing, b"next", FsyncPolicy::None).expect("no sync");
    fs::write(&tmp, "another writer").expect("competing file");
    assert!(matches!(
        replace_file(&tmp, &target, &missing, b"lost", FsyncPolicy::None),
        Err(WriteFailure::BeforeRename { path, .. }) if path == tmp
    ));
    assert_eq!(
        fs::read_to_string(tmp).expect("unmodified"),
        "another writer"
    );
}

#[tokio::test]
async fn a_torn_ingestion_tail_is_repaired_but_a_broken_complete_record_is_not() {
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    append_one(&store, &stream("account"), 0, "one").await;
    append_one(&store, &stream("account"), 1, "two").await;
    drop(store);
    let log = dir.path().join("index/ingestion.log");
    let valid = fs::read(&log).expect("read");
    for lost in [10, 1] {
        fs::write(&log, &valid[..valid.len() - lost]).expect("tear");
        drop(FileEventStore::open(dir.path()).expect("recover tail"));
        assert_eq!(fs::read(&log).expect("read"), valid);
    }
    fs::write(&log, [b"{\n".as_slice(), &valid].concat()).expect("corrupt");
    assert!(matches!(
        FileEventStore::open(dir.path()),
        Err(FsEventStoreError::Corrupted { .. })
    ));
}

#[tokio::test]
async fn repeated_transaction_or_event_ids_do_not_define_a_delivery_order() {
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    append_one(&store, &stream("notes"), 0, "first").await;
    drop(store);
    let events = dir.path().join("events");
    let original = transaction_files(&events).remove(0);
    let (mut header, mut entries) = parse_transaction(&original).expect("transaction");
    let id = Uuid::now_v7();
    let other = events.join(format!("{id}.jsonl"));
    let log = dir.path().join("index/ingestion.log");
    fs::remove_file(&log).expect("force rebuild");
    let assert_corruption = |kind: &str| {
        assert!(
            matches!(FileEventStore::open(dir.path()), Err(FsEventStoreError::Corrupted { path, detail }) if path == events && detail.contains(kind)),
            "{kind}"
        );
        assert!(!log.exists());
    };
    let _ = fs::copy(&original, &other).expect("duplicate transaction");
    assert_corruption("duplicate transaction");
    header.transaction_id = id;
    fs::write(
        &other,
        serialize_transaction(&header, &entries).expect("body"),
    )
    .expect("duplicate event");
    assert_corruption("duplicate event");
    fs::remove_file(&original).expect("remove original");
    entries.push(entries[0].clone());
    fs::write(
        &other,
        serialize_transaction(&header, &entries).expect("body"),
    )
    .expect("repeat within transaction");
    assert_corruption("duplicate event");
}

#[tokio::test]
async fn transaction_file_records_reserved_header_fields() {
    let dir = TempDir::new().expect("temp dir");
    let store = FileEventStore::open(dir.path()).expect("open");
    let account = stream("account-1");
    append_one(&store, &account, 0, "first").await;

    let files = transaction_files(&dir.path().join("events"));
    assert_eq!(files.len(), 1, "exactly one transaction file");
    let (header, events) = parse_transaction(&files[0]).expect("parse");

    // Header reserved fields.
    assert_eq!(header.format_version, FORMAT_VERSION);
    let stem = files[0].file_stem().and_then(|s| s.to_str()).expect("stem");
    assert_eq!(
        header.transaction_id,
        Uuid::parse_str(stem).expect("uuid stem")
    );
    assert!(
        header.parent_transaction_ids.is_empty(),
        "first transaction has no parents"
    );
    let mut expected_bases = BTreeMap::new();
    let _ = expected_bases.insert("account-1".to_string(), 0usize);
    assert_eq!(header.stream_bases, expected_bases);
    assert!(
        chrono::DateTime::parse_from_rfc3339(&header.created_at).is_ok(),
        "created_at is rfc3339"
    );
    // replica_id is the persisted machine-local identity.
    let persisted =
        fs::read_to_string(dir.path().join(".eventcore/replica_id")).expect("replica id file");
    assert_eq!(
        header.replica_id,
        Uuid::parse_str(persisted.trim()).expect("replica uuid")
    );

    // Event envelope.
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].stream_id, "account-1");
    assert_eq!(events[0].stream_version, 1);
    assert_eq!(events[0].event_type, "TestEvent");
    assert_eq!(events[0].metadata, serde_json::json!({}));
}

#[tokio::test]
async fn legacy_read_registrations_are_ignored_without_rewriting_history() {
    // Given: two old transaction files whose headers also recorded a read.
    let dir = TempDir::new().expect("temp dir");
    let store = FileEventStore::open(dir.path()).expect("open");
    for name in ["first", "second"] {
        append_one(&store, &stream(name), 0, name).await;
    }
    drop(store);
    let mut originals = Vec::new();
    for file in transaction_files(&dir.path().join("events")) {
        let (mut header, events) = parse_transaction(&file).expect("read");
        let _ = header.stream_bases.insert("shared".to_string(), 0);
        let body = serialize_transaction(&header, &events).expect("legacy file");
        fs::write(&file, &body).expect("fixture");
        originals.push((file, body));
    }
    // When the legacy store is opened, the two read-only registrations
    // are not competing writes, and the files stay byte-for-byte intact.
    let store = FileEventStore::open(dir.path()).expect("upgrade");
    assert!(store.status().expect("status").is_clean());
    for (file, body) in originals {
        assert_eq!(fs::read_to_string(file).expect("unchanged"), body);
    }
}

#[tokio::test]
async fn legacy_compensation_can_be_confirmed_without_repeating_it() {
    // Given a legacy compensation joining both writers without a decision marker.
    let local = TempDir::new().expect("local");
    let remote = TempDir::new().expect("remote");
    let account = stream("account");
    for dir in [&local, &remote] {
        let store = FileEventStore::open(dir.path()).expect("open");
        append_one(&store, &account, 0, "withdrawn").await;
    }
    let other = transaction_files(&remote.path().join("events")).remove(0);
    let events = local.path().join("events");
    let _ = fs::copy(&other, events.join(other.file_name().expect("name"))).expect("merge");
    let store = FileEventStore::open(local.path()).expect("merged");
    // This has the same header, parents and payload as an old two-head resolution.
    append_one(&store, &account, 2, "refunded").await;
    drop(store);

    // When upgrading, the compensation is not itself proof of a decision.
    let store = FileEventStore::open(local.path()).expect("upgrade");
    assert_eq!(store.detect_forks().expect("forks").len(), 1);
    let report = store
        .reconcile::<TestEvent, _>(|_| ResolutionOutcome::Resolve(vec![]))
        .await
        .expect("acknowledge");
    assert_eq!(report.resolved_count(), 1);
    drop(store);

    // Then the marker survives reopen and no second refund was emitted.
    let store = FileEventStore::open(local.path()).expect("reopen");
    assert!(store.status().expect("status").is_clean());
    let history = collect_events(store.read_stream::<TestEvent>(account).await.expect("read"))
        .await
        .expect("collect");
    assert_eq!(
        history
            .iter()
            .map(|event| event.data.as_str())
            .collect::<Vec<_>>(),
        ["withdrawn", "withdrawn", "refunded"]
    );
}

#[tokio::test]
async fn second_transaction_links_to_first_and_advances_base() {
    let dir = TempDir::new().expect("temp dir");
    let store = FileEventStore::open(dir.path()).expect("open");
    let account = stream("account-7");
    append_one(&store, &account, 0, "first").await;
    append_one(&store, &account, 1, "second").await;

    let files = transaction_files(&dir.path().join("events"));
    assert_eq!(files.len(), 2);
    // Files sort by UUID7 filename = write order.
    let (first, _) = parse_transaction(&files[0]).expect("parse first");
    let (second, second_events) = parse_transaction(&files[1]).expect("parse second");

    assert_eq!(
        second.parent_transaction_ids,
        vec![first.transaction_id],
        "second transaction links to the first as its parent"
    );
    let mut expected_bases = BTreeMap::new();
    let _ = expected_bases.insert("account-7".to_string(), 1usize);
    assert_eq!(second.stream_bases, expected_bases);
    assert_eq!(second_events[0].stream_version, 2);
}

#[tokio::test]
async fn reopen_rebuilds_index_from_events() {
    let dir = TempDir::new().expect("temp dir");
    let account = stream("account-9");
    {
        let store = FileEventStore::open(dir.path()).expect("open");
        append_one(&store, &account, 0, "alpha").await;
        append_one(&store, &account, 1, "beta").await;
    }
    let reopened = FileEventStore::open(dir.path()).expect("reopen");
    let stream = reopened
        .read_stream::<TestEvent>(account.clone())
        .await
        .expect("read");
    let events = collect_events(stream).await.expect("collect");
    let data: Vec<String> = events.iter().map(|event| event.data.clone()).collect();
    assert_eq!(data, vec!["alpha".to_string(), "beta".to_string()]);
}

#[tokio::test]
async fn read_stream_after_reads_only_events_after_the_requested_version() {
    let dir = TempDir::new().expect("temp dir");
    let store = FileEventStore::open(dir.path()).expect("open");
    let account = stream("account-incremental-read");
    append_one(&store, &account, 0, "first").await;
    append_one(&store, &account, 1, "second").await;

    let events = collect_events(
        store
            .read_stream_after::<TestEvent>(account, StreamVersion::new(1))
            .await
            .expect("read after"),
    )
    .await
    .expect("collect");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, "second");
}

#[tokio::test]
async fn command_state_snapshots_are_durable_local_and_monotonic() {
    let dir = TempDir::new().expect("temp dir");
    let snapshot_id = CommandStateSnapshotId::try_new("account-state").expect("snapshot id");
    let account = stream("account-snapshot");
    let currency = stream("currency-snapshot");

    let store = FileEventStore::open(dir.path()).expect("open");
    for (id, count) in [(&account, 2), (&currency, 5)] {
        for version in 0..count {
            append_one(&store, id, version, "event").await;
        }
    }
    let originals = transaction_files(&dir.path().join("events"));
    let newer = CommandStateSnapshot::new(
        serde_json::json!({ "balance": 2 }),
        HashMap::from([
            (account.clone(), StreamVersion::new(2)),
            (currency.clone(), StreamVersion::new(5)),
        ]),
    );
    store
        .save_command_state_snapshot(snapshot_id.clone(), newer)
        .await
        .expect("save newer snapshot");
    store
        .save_command_state_snapshot(
            snapshot_id.clone(),
            CommandStateSnapshot::new(
                serde_json::json!({ "balance": 1 }),
                HashMap::from([(account.clone(), StreamVersion::new(1))]),
            ),
        )
        .await
        .expect("stale save is ignored");
    drop(store);

    let reopened = FileEventStore::open(dir.path()).expect("reopen");
    let snapshot = reopened
        .load_command_state_snapshot(snapshot_id)
        .await
        .expect("load snapshot")
        .expect("snapshot exists");
    assert_eq!(snapshot.state, serde_json::json!({ "balance": 2 }));
    assert_eq!(
        snapshot.stream_versions.get(&account),
        Some(&StreamVersion::new(2))
    );
    assert_eq!(
        snapshot.stream_versions.get(&currency),
        Some(&StreamVersion::new(5))
    );
    assert_eq!(
        transaction_files(&dir.path().join("events")),
        originals,
        "local snapshots must not create replicated event history"
    );
}

#[tokio::test]
async fn changing_an_interior_event_invalidates_a_snapshot_with_the_same_last_event() {
    // Given three independent roots in canonical order A, B, C
    let dir = TempDir::new().expect("local");
    let account = stream("account");
    let mut roots = Vec::new();
    for value in ["first", "second", "third"] {
        let branch = TempDir::new().expect("branch");
        let store = FileEventStore::open(branch.path()).expect("open");
        append_one(&store, &account, 0, value).await;
        let path = transaction_files(&branch.path().join("events")).remove(0);
        let (header, _) = parse_transaction(&path).expect("transaction");
        roots.push((
            (header.created_at, header.replica_id, header.transaction_id),
            path,
            branch,
        ));
    }
    roots.sort_by_key(|(key, _, _)| key.clone());
    let events = dir.path().join("events");
    fs::create_dir(&events).expect("events");
    let install = |source: &Path| {
        let target = events.join(source.file_name().expect("name"));
        let _ = fs::copy(source, &target).expect("install branch");
        target
    };
    let a = install(&roots[0].1);
    let _ = install(&roots[2].1);
    let id = CommandStateSnapshotId::try_new("interior").expect("id");
    let store = FileEventStore::open(dir.path()).expect("A, C");
    let snapshot = CommandStateSnapshot::new(
        serde_json::json!(2),
        HashMap::from([(account, StreamVersion::new(2))]),
    );
    store
        .save_command_state_snapshot(id.clone(), snapshot)
        .await
        .expect("save");
    drop(store);

    // When switching from [A, C] to [B, C]
    fs::remove_file(a).expect("remove A");
    let _ = install(&roots[1].1);
    let store = FileEventStore::open(dir.path()).expect("B, C");
    // Then version 2 and the event there still match, but the fold does not.
    assert!(
        store
            .load_command_state_snapshot(id)
            .await
            .expect("load")
            .is_none()
    );
}

#[tokio::test]
async fn a_shorter_branch_can_replace_a_snapshot_even_when_other_streams_match() {
    // Given a snapshot and a later event outside the covered prefix
    let dir = TempDir::new().expect("temp dir");
    let store = FileEventStore::open(dir.path()).expect("open");
    let id = CommandStateSnapshotId::try_new("branch").expect("id");
    let first = stream("first");
    let second = stream("second");
    let snapshot = |n| {
        CommandStateSnapshot::new(
            serde_json::json!(n),
            HashMap::from([
                (first.clone(), StreamVersion::new(1)),
                (second.clone(), StreamVersion::new(n)),
            ]),
        )
    };
    append_one(&store, &first, 0, "first").await;
    append_one(&store, &second, 0, "second").await;
    append_one(&store, &second, 1, "branch").await;
    store
        .save_command_state_snapshot(id.clone(), snapshot(2))
        .await
        .expect("save");
    append_one(&store, &second, 2, "suffix").await;
    drop(store);
    let store = FileEventStore::open(dir.path()).expect("reopen");
    assert!(
        store
            .load_command_state_snapshot(id.clone())
            .await
            .expect("load")
            .is_some()
    );
    drop(store);

    // When switching to an earlier branch with only the first two transactions
    for path in &transaction_files(&dir.path().join("events"))[2..] {
        fs::remove_file(path).expect("switch branch");
    }
    let store = FileEventStore::open(dir.path()).expect("earlier branch");
    assert!(
        store
            .load_command_state_snapshot(id.clone())
            .await
            .expect("miss")
            .is_none()
    );
    // Then the invalid record no longer blocks a shorter snapshot
    store
        .save_command_state_snapshot(id.clone(), snapshot(1))
        .await
        .expect("save");
    assert_eq!(
        store
            .load_command_state_snapshot(id)
            .await
            .expect("load")
            .expect("replacement")
            .state,
        serde_json::json!(1)
    );
}

#[tokio::test]
async fn unbound_snapshots_are_ignored_and_do_not_block_replacement() {
    // Given an old cache with a version beyond the current head
    let dir = TempDir::new().expect("temp dir");
    let store = FileEventStore::open(dir.path()).expect("open");
    let id = CommandStateSnapshotId::try_new("legacy").expect("id");
    let account = stream("account");
    let snapshot = |n| {
        CommandStateSnapshot::new(
            serde_json::json!(n),
            HashMap::from([(account.clone(), StreamVersion::new(n))]),
        )
    };
    let path = store.shared.roots.snapshot_path(&snapshot_filename(&id));
    for bytes in [
        b"{".to_vec(),
        vec![0xff],
        serde_json::to_vec(&serde_json::json!({"snapshot": snapshot(0), "prefixes": {}}))
            .expect("missing fingerprint"),
        serde_json::to_vec(&snapshot(7)).expect("legacy snapshot"),
    ] {
        fs::write(&path, bytes).expect("write");
        assert!(
            store
                .load_command_state_snapshot(id.clone())
                .await
                .expect("load unbound")
                .is_none()
        );
    }

    // When a replacement covers an empty stream, it remains valid after an append
    store
        .save_command_state_snapshot(id.clone(), snapshot(0))
        .await
        .expect("replace");
    append_one(&store, &account, 0, "new").await;
    // Then a nonexistent version cannot displace a usable snapshot
    assert!(matches!(
        store.save_command_state_snapshot(id.clone(), snapshot(5)).await,
        Err(EventStoreError::StoreFailure {
            operation: Operation::SaveCommandStateSnapshot,
            source: Some(cause),
        }) if cause.to_string().contains("stream head")
    ));
    assert_eq!(
        store
            .load_command_state_snapshot(id)
            .await
            .expect("load")
            .expect("cached")
            .state,
        serde_json::json!(0)
    );
}

#[tokio::test]
async fn store_lock_blocks_second_open_on_same_root() {
    let dir = TempDir::new().expect("temp dir");
    let _first = FileEventStore::open(dir.path()).expect("first open");
    let second = FileEventStore::open(dir.path());
    assert!(
        matches!(second, Err(FsEventStoreError::StoreLocked { .. })),
        "second open of a locked root must fail with StoreLocked, got {second:?}"
    );
}

#[tokio::test]
async fn non_jsonl_files_in_events_dir_are_ignored() {
    let dir = TempDir::new().expect("temp dir");
    let account = stream("account-3");
    {
        let store = FileEventStore::open(dir.path()).expect("open");
        append_one(&store, &account, 0, "only").await;
    }
    // A stray non-transaction file must not break the scan.
    fs::write(dir.path().join("events/README.txt"), "not a transaction").expect("write stray");
    let reopened = FileEventStore::open(dir.path()).expect("reopen ignores stray");
    let stream = reopened
        .read_stream::<TestEvent>(account)
        .await
        .expect("read");
    let events = collect_events(stream).await.expect("collect");
    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn open_writes_git_metadata_keeping_replica_id_out_of_git() {
    let dir = TempDir::new().expect("temp dir");
    let _store = FileEventStore::open(dir.path()).expect("open");

    let gitignore = fs::read_to_string(dir.path().join(".gitignore")).expect("gitignore");
    assert!(
        gitignore.contains("/.eventcore/"),
        "replica id must be gitignored to avoid the copy trap"
    );
    assert!(gitignore.contains("/.lock"));
    let attributes = fs::read_to_string(dir.path().join(".gitattributes")).expect("gitattributes");
    assert!(attributes.contains("merge=union"));
}

#[tokio::test]
async fn open_preserves_existing_git_metadata() {
    let dir = TempDir::new().expect("temp dir");
    {
        let _store = FileEventStore::open(dir.path()).expect("open");
    }
    fs::write(dir.path().join(".gitignore"), "custom\n").expect("write custom");
    {
        let _store = FileEventStore::open(dir.path()).expect("reopen");
    }
    assert_eq!(
        fs::read_to_string(dir.path().join(".gitignore")).expect("read"),
        "custom\n",
        "existing git metadata is preserved, not overwritten"
    );
}
