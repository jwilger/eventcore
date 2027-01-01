//! Projection behaviour after a structural merge (ADR-0043).
//!
//! A `git merge` can union in a transaction whose canonical linearized position
//! falls *earlier* than a cursor a projection has already advanced past. A naive
//! cursor keyed on canonical position (the per-event UUID7) would silently skip
//! that event — read-model corruption. ADR-0043(c) requires the `EventReader`
//! cursor on the file store to track *local-ingestion order* instead: a
//! merge-introduced event is new to this replica, so it receives a fresh, larger
//! local-ingestion position and the cursor reaches it without ever rewinding.
//!
//! These tests drive a real cursor-based projection loop through the public
//! `EventReader` API and assert the no-miss / no-rewind guarantee, plus the
//! topology-generation rebuild safety net (ADR-0043(b)).

use std::path::Path;

use eventcore_fs::{FileCheckpointStore, FileEventStore, ResolutionOutcome};
use eventcore_types::{
    BatchSize, CheckpointStore, Event, EventFilter, EventPage, EventReader, EventStore,
    EventStoreError, Operation, StreamId, StreamPosition, StreamVersion, StreamWrites,
};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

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

/// Copy every transaction file from `src/events` into `dst/events` (the union a
/// `git merge` performs), skipping files already present.
fn union_events(src: &Path, dst: &Path) {
    let dst_events = dst.join("events");
    std::fs::create_dir_all(&dst_events).expect("dst events dir");
    for entry in std::fs::read_dir(src.join("events")).expect("read src events") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            let name = path.file_name().expect("file name");
            let target = dst_events.join(name);
            if !target.exists() {
                let _ = std::fs::copy(&path, &target).expect("copy transaction file");
            }
        }
    }
}

/// Drain a projection's view forward from `cursor`, returning the texts observed
/// (in delivery order) and the new cursor. Models one poll of a cursor-based
/// projection runner reading through the public `EventReader` API.
async fn drain(
    store: &FileEventStore,
    mut cursor: Option<StreamPosition>,
) -> (Vec<String>, Option<StreamPosition>) {
    let mut texts: Vec<String> = Vec::new();
    loop {
        let page = match cursor {
            None => EventPage::first(BatchSize::new(1000)),
            Some(position) => EventPage::after(position, BatchSize::new(1000)),
        };
        let batch = store
            .read_events::<Note>(EventFilter::all(), page)
            .await
            .expect("read_events");
        if batch.is_empty() {
            break;
        }
        for (note, position) in &batch {
            texts.push(note.text.clone());
            cursor = Some(*position);
        }
    }
    (texts, cursor)
}

async fn assert_rebuild_required(store: &FileEventStore, position: StreamPosition) {
    let page = EventPage::after(position, BatchSize::new(1));
    let filter = EventFilter::all().with_event_type("not-present".to_string());
    assert!(
        matches!(
            store.read_events::<Note>(filter, page).await,
            Err(EventStoreError::StoreFailure {
                operation: Operation::ReadEvents,
                source: Some(cause),
            }) if cause.to_string().contains("checkpoint")
        ),
        "validate before filtering"
    );
    assert!(
        matches!(
            store
                .read_event_results::<Note>(EventFilter::all(), page)
                .await,
            Err(EventStoreError::StoreFailure {
                operation: Operation::ReadEvents,
                source: Some(cause),
            }) if cause.to_string().contains("checkpoint")
        ),
        "the runner must also stop"
    );
}

async fn repeat_decision(stale_stage: bool, decision_seen_first: bool) {
    use std::fs;

    // Given: two branches and a deterministic decision, kept across checkouts.
    let root = TempDir::new().expect("root");
    let peer = TempDir::new().expect("peer");
    let stream = StreamId::try_new("notes").expect("stream");
    for (dir, text) in [(&root, "one"), (&peer, "two")] {
        let store = FileEventStore::open(dir.path()).expect("open");
        append(&store, &stream, 0, text).await;
    }
    union_events(peer.path(), root.path());
    let resolve = |_: &eventcore_fs::ForkContext<Note>| {
        ResolutionOutcome::Resolve(vec![Note {
            stream_id: stream.clone(),
            text: "decision".into(),
        }])
    };
    let store = FileEventStore::open(root.path()).expect("merged");
    let _ = store.reconcile(resolve).await.expect("decide");
    let original = drain(&store, None).await;
    drop(store);
    let events = root.path().join("events");
    let file = fs::read_dir(&events)
        .expect("files")
        .map(|entry| entry.expect("entry").path())
        .find(|path| {
            fs::read_to_string(path)
                .expect("transaction")
                .contains("decision")
        })
        .expect("decision");
    if decision_seen_first {
        // A partial checkout first exposed the child without its parents.
        fs::remove_dir_all(root.path().join("index")).expect("clear local order");
        let hidden = root.path().join("hidden");
        fs::rename(&events, &hidden).expect("hide history");
        fs::create_dir(&events).expect("events");
        let _ = fs::copy(hidden.join(file.file_name().expect("name")), &file).expect("copy");
        drop(FileEventStore::open(root.path()).expect("partial checkout"));
        fs::remove_dir_all(&events).expect("remove partial checkout");
        fs::rename(&hidden, &events).expect("restore");
    }
    fs::remove_file(&file).expect("switch to pre-decision history");
    if stale_stage {
        let stage = root
            .path()
            .join("tmp")
            .join(file.file_name().expect("name"))
            .with_extension("jsonl.tmp");
        fs::write(stage, b"partial transaction").expect("simulate crash");
    }
    // When: the same resolution is recorded again, followed by an append.
    let store = FileEventStore::open(root.path()).expect("checkout");
    let before = drain(&store, None).await.1.expect("two originals");
    let _ = store.reconcile(resolve).await.expect("repeat decision");
    assert!(file.exists());
    if decision_seen_first {
        assert_rebuild_required(&store, before).await;
        assert_eq!(drain(&store, None).await.0[0], "decision");
    } else {
        assert_eq!(drain(&store, None).await, original);
    }
    append(&store, &stream, 3, "after").await;
    let live = drain(&store, None).await;
    assert_eq!(live.0.len(), 4);
    assert_eq!(live.0.last().expect("last"), "after");
    drop(store);
    // Then: no duplicate log assignment, and the live cursor survives reopen.
    let reopened = FileEventStore::open(root.path()).expect("consistent ingestion log");
    assert_eq!(drain(&reopened, None).await, live);
}

#[tokio::test]
async fn repeated_decision_keeps_its_ingestion_assignment() {
    repeat_decision(false, false).await;
}

#[tokio::test]
async fn repeated_decision_can_precede_visible_events_in_delivery_order() {
    repeat_decision(false, true).await;
}

#[tokio::test]
async fn repeated_decision_is_not_blocked_by_an_abandoned_temporary_file() {
    repeat_decision(true, false).await;
}

#[tokio::test]
async fn rebuilding_an_index_only_preserves_cursors_with_the_same_delivered_prefix() {
    // Given: two independent histories, one with a deeper local transaction.
    let local = TempDir::new().expect("local");
    let remote = TempDir::new().expect("remote");
    let account = StreamId::try_new("account").expect("stream");
    let other = StreamId::try_new("other").expect("stream");
    let checkpoints = FileCheckpointStore::open(local.path()).expect("checkpoints");
    let a = FileEventStore::open(local.path()).expect("local store");
    append(&a, &account, 0, "a1").await;
    append(&a, &account, 1, "a2").await;
    let (_, cursor) = drain(&a, None).await;
    let cursor = cursor.expect("checkpoint");
    checkpoints.save("notes", cursor).await.expect("save");
    append(&a, &account, 2, "a3").await;
    drop(a);
    std::fs::remove_dir_all(local.path().join("index")).expect("delete index");
    let a = FileEventStore::open(local.path()).expect("same order");
    assert_eq!(drain(&a, Some(cursor)).await.0, ["a3"]);
    drop(a);
    let b = FileEventStore::open(remote.path()).expect("other store");
    append(&b, &other, 0, "b1").await;
    drop(b);

    // When: b1 at depth zero sorts before a2 on a canonical rebuild.
    union_events(remote.path(), local.path());
    std::fs::remove_dir_all(local.path().join("index")).expect("lose local order");
    let a = FileEventStore::open(local.path()).expect("new order");
    let saved = checkpoints
        .load("notes")
        .await
        .expect("load")
        .expect("saved");

    // Then: reject the old position instead of skipping b1 or repeating a2.
    assert_rebuild_required(&a, saved).await;
    let (mut all, _) = drain(&a, None).await;
    all.sort();
    assert_eq!(all, ["a1", "a2", "a3", "b1"]);
}

#[tokio::test]
async fn restored_branch_changes_the_prefix_even_when_the_checkpoint_event_is_unchanged() {
    // Given: a feature event that is ingested but not yet projected.
    let root = TempDir::new().expect("local");
    let events = root.path().join("events");
    let store = FileEventStore::open(root.path()).expect("feature");
    append(
        &store,
        &StreamId::try_new("feature").expect("stream"),
        0,
        "feature",
    )
    .await;
    let (_, feature) = drain(&store, None).await;
    drop(store);
    let file = std::fs::read_dir(&events)
        .expect("events")
        .next()
        .expect("entry")
        .expect("file")
        .path();
    let parked = root.path().join("parked");
    std::fs::rename(&file, &parked).expect("switch to main");
    let store = FileEventStore::open(root.path()).expect("main");
    assert_rebuild_required(&store, feature.expect("feature position")).await;
    append(
        &store,
        &StreamId::try_new("main").expect("stream"),
        0,
        "main",
    )
    .await;
    let (seen, main) = drain(&store, None).await;
    assert_eq!(seen, ["main"]);
    let main = main.expect("main position");
    drop(store);
    let store = FileEventStore::open(root.path()).expect("still main");
    assert!(drain(&store, Some(main)).await.0.is_empty());
    drop(store);

    // When: the feature returns behind the very same main event and sequence.
    std::fs::rename(parked, file).expect("merge feature");
    let store = FileEventStore::open(root.path()).expect("merged");

    // Then: the old model needs a replay, not a successful empty poll.
    assert_rebuild_required(&store, main).await;
    let (seen, merged) = drain(&store, None).await;
    assert_eq!(seen, ["feature", "main"]);
    assert_ne!(merged, Some(main));
}

#[tokio::test]
async fn a_legacy_sequence_alone_is_not_evidence_of_a_matching_prefix() {
    // Given: an event and a pre-upgrade checkpoint for its sequence.
    let root = TempDir::new().expect("root");
    let store = FileEventStore::open(root.path()).expect("store");
    append(
        &store,
        &StreamId::try_new("notes").expect("stream"),
        0,
        "one",
    )
    .await;
    let legacy = StreamPosition::new(uuid::Uuid::from_u128(1 << 64));
    // When / Then: resume fails closed; a fresh replay gives usable progress.
    assert_rebuild_required(&store, legacy).await;
    let (_, current) = drain(&store, None).await;
    assert!(drain(&store, current).await.0.is_empty());
}

#[tokio::test]
async fn live_projection_does_not_miss_a_merge_introduced_earlier_event() {
    let dir_a = TempDir::new().expect("temp a");
    let dir_b = TempDir::new().expect("temp b");
    let account = StreamId::try_new("account-1").expect("stream id");

    // Shared ancestor written by A, cloned to B.
    {
        let a = FileEventStore::open(dir_a.path()).expect("open a");
        append(&a, &account, 0, "opened").await;
    }
    union_events(dir_a.path(), dir_b.path());

    // B writes its divergent event FIRST (earlier wall-clock => smaller UUID7),
    // so the event the merge later introduces on A is canonically *behind* the
    // cursor A will have advanced past. The sleep forces distinct millisecond
    // timestamps so the adverse ordering is deterministic.
    {
        let b = FileEventStore::open(dir_b.path()).expect("open b");
        append(&b, &account, 1, "from-B").await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a");
        append(&a, &account, 1, "from-A").await;
    }

    // A's live projection consumes everything it currently has.
    let a = FileEventStore::open(dir_a.path()).expect("reopen a for projection");
    let cursor = {
        let (seen, cursor) = drain(&a, None).await;
        assert_eq!(
            seen,
            vec!["opened".to_string(), "from-A".to_string()],
            "A's projection sees its own history in local-ingestion order"
        );
        cursor
    };

    // The merge: B's files arrive at A, and A reconciles the fork, appending a
    // compensation event as a new head.
    union_events(dir_b.path(), dir_a.path());
    a.refresh().await.expect("ingest remote");
    a.refresh().await.expect("rescan unchanged files");
    assert_eq!(a.status().expect("status").forks().len(), 1);
    assert_eq!(a.detect_forks().expect("forks").len(), 1);
    {
        let _ = a
            .reconcile::<Note, _>(|context| {
                ResolutionOutcome::Resolve(vec![Note {
                    stream_id: context.stream_id().clone(),
                    text: "merged".to_string(),
                }])
            })
            .await
            .expect("reconcile");
    }

    // A's projection polls again from its saved cursor. The merge-introduced
    // "from-B" is canonically earlier and has a smaller UUID7 than the cursor,
    // but its local-ingestion position is larger, so the projection must still
    // observe it — and must not reprocess already-seen events.
    {
        assert_eq!(a.topology_generation().expect("joined both tips"), 1);
        let (more, after) = drain(&a, cursor).await;
        assert_eq!(more, ["from-B", "merged"]);
        drop(a);
        let reopened = FileEventStore::open(dir_a.path()).expect("reopen");
        assert!(drain(&reopened, after).await.0.is_empty());
        assert!(
            more.contains(&"from-B".to_string()),
            "the merge-introduced earlier event must not be missed, saw {more:?}"
        );
        assert!(
            more.iter().any(|text| text == "merged"),
            "the compensation head event is observed, saw {more:?}"
        );
        assert!(
            !more.contains(&"opened".to_string()) && !more.contains(&"from-A".to_string()),
            "already-projected events are not reprocessed, saw {more:?}"
        );
    }
}

#[tokio::test]
async fn topology_rebuild_projection_matches_the_live_projection_state() {
    let dir_a = TempDir::new().expect("temp a");
    let dir_b = TempDir::new().expect("temp b");
    let account = StreamId::try_new("account-1").expect("stream id");

    {
        let a = FileEventStore::open(dir_a.path()).expect("open a");
        append(&a, &account, 0, "opened").await;
    }
    union_events(dir_a.path(), dir_b.path());
    {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a");
        append(&a, &account, 1, "from-A").await;
    }
    {
        let b = FileEventStore::open(dir_b.path()).expect("open b");
        append(&b, &account, 1, "from-B").await;
    }

    // A live projection consumes A's history before the merge, recording the
    // topology generation it has caught up to.
    let (mut live_state, mut cursor) = {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a for projection");
        let (seen, cursor) = drain(&a, None).await;
        (seen, cursor)
    };
    let generation_before = {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a for generation");
        a.topology_generation().expect("generation")
    };

    // The merge arrives and is reconciled — a structural merge.
    union_events(dir_b.path(), dir_a.path());
    {
        let a = FileEventStore::open(dir_a.path()).expect("reopen merged a");
        let _ = a
            .reconcile::<Note, _>(|context| {
                ResolutionOutcome::Resolve(vec![Note {
                    stream_id: context.stream_id().clone(),
                    text: "merged".to_string(),
                }])
            })
            .await
            .expect("reconcile");
    }

    // Live projection (a): advances forward over the new events via its cursor.
    let generation_after = {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a after merge");
        let (more, _) = drain(&a, cursor.take()).await;
        live_state.extend(more);
        a.topology_generation().expect("generation")
    };

    // Rebuild projection (b): detects the topology generation changed and
    // rebuilds from zero against the full history.
    assert!(
        generation_after > generation_before,
        "a structural merge must bump the topology generation"
    );
    let rebuilt_state = {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a for rebuild");
        let (all, _) = drain(&a, None).await;
        all
    };

    // Both read models reach the same final state (order-independent): the
    // compensation makes the result correct whether or not the diverged events
    // were already projected (the app-author constraint, ADR-0043).
    let mut live_sorted = live_state.clone();
    live_sorted.sort();
    let mut rebuilt_sorted = rebuilt_state.clone();
    rebuilt_sorted.sort();
    assert_eq!(
        live_sorted, rebuilt_sorted,
        "live and rebuild-on-topology projections reach identical state"
    );
    assert_eq!(
        live_sorted,
        vec![
            "from-A".to_string(),
            "from-B".to_string(),
            "merged".to_string(),
            "opened".to_string(),
        ],
        "every event is observed exactly once"
    );
}
