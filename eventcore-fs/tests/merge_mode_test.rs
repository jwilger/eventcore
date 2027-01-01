//! Layer 2 merge mode: deterministic convergence after a simulated `git merge`.
//!
//! A `git merge` of two clones' `events/` directories is a pure additive union
//! of immutable, uniquely named files. These tests reproduce that union by
//! copying transaction files between store roots and assert the ADR-0039
//! convergence guarantee: every clone holding the same file set computes the
//! identical canonical order.

use std::fs;
use std::path::Path;

use eventcore_fs::{FileEventStore, FsConfig, FsEventStoreError, FsyncPolicy, ResolutionOutcome};
use eventcore_types::{Event, EventStore, StreamId, StreamVersion, StreamWrites, collect_events};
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
    fs::create_dir_all(&dst_events).expect("dst events dir");
    for entry in fs::read_dir(src.join("events")).expect("read src events") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            let name = path.file_name().expect("file name");
            let target = dst_events.join(name);
            if !target.exists() {
                let _ = fs::copy(&path, &target).expect("copy transaction file");
            }
        }
    }
}

/// The canonical per-stream order of a stream's events. Convergence is a
/// property of canonical linearized state (ADR-0039), which the public API
/// exposes through `read_stream` — not through the `EventReader` cursor, which
/// now tracks per-replica local-ingestion order (ADR-0043(c)) and therefore
/// legitimately differs between clones.
async fn canonical_texts(store: &FileEventStore, stream: &StreamId) -> Vec<String> {
    let event_stream = store
        .read_stream::<Note>(stream.clone())
        .await
        .expect("read_stream");
    let notes: Vec<Note> = collect_events(event_stream).await.expect("collect");
    notes.iter().map(|note| note.text.clone()).collect()
}

async fn canonical_order(root: &Path, stream: &StreamId) -> Vec<String> {
    let store = FileEventStore::open(root).expect("open");
    canonical_texts(&store, stream).await
}

#[tokio::test]
async fn reads_a_pre_raw_payload_transaction_with_its_original_integrity_anchor() {
    // Given: a fixed v2 envelope, independent of the current writer.
    let root = TempDir::new().expect("root");
    let events = root.path().join("events");
    fs::create_dir(&events).expect("events");
    let path = events.join("01937777-1111-7222-8333-444444444443.jsonl");
    let transaction = concat!(
        r#"{"record":"header","format_version":2,"transaction_id":"01937777-1111-7222-8333-444444444443","replica_id":"01937777-1111-7222-8333-444444444442","parent_transaction_ids":[],"created_at":"2024-11-30T00:00:00Z","stream_bases":{"legacy":0},"content_hash":"b68470309db7df1d9cb83e13dc56924b47fe35f84ae16f9c40e9ac56fe2d7c88"}"#,
        "\n",
        r#"{"record":"event","event_id":"01937777-1111-7222-8333-444444444444","stream_id":"legacy","stream_version":1,"event_type":"Note","event_data":{"stream_id":"legacy","text":"hello"},"metadata":{}}"#,
        "\n",
    );
    fs::write(&path, transaction).expect("transaction");
    // When: opening and replaying the existing transaction.
    let stream = StreamId::try_new("legacy").expect("stream");
    let texts = canonical_order(root.path(), &stream).await;
    // Then: no conversion or rewrite is needed.
    assert_eq!(texts, ["hello"]);
    assert_eq!(fs::read_to_string(path).expect("read back"), transaction);
}

#[tokio::test]
async fn merge_resolver_reads_and_emits_wide_integers_without_rounding() {
    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Balance {
        stream: StreamId,
        amount: u128,
    }
    impl Event for Balance {
        fn stream_id(&self) -> &StreamId {
            &self.stream
        }
        fn event_type_name() -> &'static str {
            "Balance"
        }
    }
    // Given: independent writes to the same stream, both outside u64.
    let a = TempDir::new().expect("a");
    let b = TempDir::new().expect("b");
    let stream = StreamId::try_new("balance").expect("id");
    for (dir, amount) in [(&a, u128::MAX), (&b, u128::MAX - 1)] {
        let store = FileEventStore::open(dir.path()).expect("open");
        let writes = StreamWrites::new()
            .register_stream(stream.clone(), StreamVersion::new(0))
            .expect("register")
            .append(Balance {
                stream: stream.clone(),
                amount,
            })
            .expect("write");
        let _ = store.append_events(writes).await.expect("append");
    }
    union_events(b.path(), a.path());
    // When: the resolver selects the higher balance.
    let store = FileEventStore::open(a.path()).expect("merged");
    let report = store
        .reconcile::<Balance, _>(|context| {
            let mut rows: Vec<_> = context.branches().iter().flat_map(|b| b.events()).collect();
            rows.sort_by_key(|event| event.amount);
            assert_eq!([rows[0].amount, rows[1].amount], [u128::MAX - 1, u128::MAX]);
            ResolutionOutcome::Resolve(vec![rows[1].clone()])
        })
        .await
        .expect("resolve");
    assert_eq!(report.resolved_count(), 1);
    drop(store);
    // Then: the separately serialized resolution survives reopening.
    let reopened = FileEventStore::open(a.path()).expect("reopen");
    let rows = collect_events(
        reopened
            .read_stream::<Balance>(stream)
            .await
            .expect("stream"),
    )
    .await
    .expect("replay");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].amount, u128::MAX);
}

#[tokio::test]
async fn two_clones_converge_after_union_merge() {
    let dir_a = TempDir::new().expect("temp a");
    let dir_b = TempDir::new().expect("temp b");
    let account = StreamId::try_new("account-1").expect("stream id");

    // A writes the shared ancestor.
    {
        let a = FileEventStore::open(dir_a.path()).expect("open a");
        append(&a, &account, 0, "opened").await;
    }
    // B "clones" A by unioning A's events, then both diverge offline from v1.
    union_events(dir_a.path(), dir_b.path());
    {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a");
        append(&a, &account, 1, "from-A").await;
    }
    {
        let b = FileEventStore::open(dir_b.path()).expect("open b");
        append(&b, &account, 1, "from-B").await;
    }

    // Merge both directions — git merge unions the files.
    union_events(dir_a.path(), dir_b.path());
    union_events(dir_b.path(), dir_a.path());

    let order_a = canonical_order(dir_a.path(), &account).await;
    let order_b = canonical_order(dir_b.path(), &account).await;

    assert_eq!(
        order_a, order_b,
        "clones holding the same file set must converge to identical canonical order"
    );
    assert_eq!(order_a.len(), 3, "ancestor plus both divergent events");
    assert_eq!(order_a[0], "opened", "the causal ancestor sorts first");
}

#[tokio::test]
async fn convergence_is_independent_of_merge_direction() {
    // Build a fork, then assert that a clone which received the files in the
    // opposite order still computes the same canonical order as the forward
    // case — order depends only on file content, never on arrival order.
    let dir_a = TempDir::new().expect("temp a");
    let dir_b = TempDir::new().expect("temp b");
    let stream = StreamId::try_new("doc-1").expect("stream id");

    {
        let a = FileEventStore::open(dir_a.path()).expect("open a");
        append(&a, &stream, 0, "root").await;
    }
    union_events(dir_a.path(), dir_b.path());
    {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a");
        append(&a, &stream, 1, "branch-A").await;
    }
    {
        let b = FileEventStore::open(dir_b.path()).expect("open b");
        append(&b, &stream, 1, "branch-B").await;
    }
    union_events(dir_a.path(), dir_b.path());
    union_events(dir_b.path(), dir_a.path());

    // A third clone receives the files via B, not A.
    let dir_c = TempDir::new().expect("temp c");
    union_events(dir_b.path(), dir_c.path());

    let order_a = canonical_order(dir_a.path(), &stream).await;
    let order_c = canonical_order(dir_c.path(), &stream).await;
    assert_eq!(order_a, order_c, "canonical order is content-determined");
}

#[tokio::test]
async fn detect_forks_reports_divergent_stream() {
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
    union_events(dir_b.path(), dir_a.path());

    let store = FileEventStore::open(dir_a.path()).expect("open merged");
    let forks = store.detect_forks().expect("detect forks");
    assert_eq!(forks.len(), 1, "exactly one diverged stream");
    assert_eq!(forks[0].stream_id().as_ref(), "account-1");
    assert_eq!(forks[0].base_version(), StreamVersion::new(1));
    assert_eq!(
        forks[0].transactions().len(),
        2,
        "two concurrent transactions extended the stream from v1"
    );

    let status = store.status().expect("status");
    assert!(!status.is_clean(), "a forked store is not clean");
    assert_eq!(status.forks().len(), 1);
}

#[tokio::test]
async fn linear_history_has_no_forks() {
    let dir = TempDir::new().expect("temp dir");
    let stream = StreamId::try_new("ledger-1").expect("stream id");
    let store = FileEventStore::open(dir.path()).expect("open");
    append(&store, &stream, 0, "first").await;
    append(&store, &stream, 1, "second").await;

    assert!(
        store.detect_forks().expect("detect").is_empty(),
        "a linear single-writer history never forks"
    );
    assert!(store.status().expect("status").is_clean());
}

#[tokio::test]
async fn joined_histories_keep_branch_events_until_an_explicit_decision() {
    // Given: one side continued writing before the merge, including an unrelated event.
    let a = TempDir::new().expect("a");
    let b = TempDir::new().expect("b");
    let stream = StreamId::try_new("orders").expect("stream");
    let other = StreamId::try_new("other").expect("other");
    {
        let store = FileEventStore::open(a.path()).expect("a");
        append(&store, &stream, 0, "A1").await;
        append(&store, &other, 0, "not an order").await;
        append(&store, &stream, 1, "A2").await;
        let peer = FileEventStore::open(b.path()).expect("b");
        append(&peer, &stream, 0, "B1").await;
    }
    union_events(b.path(), a.path());
    let store = FileEventStore::open(a.path()).expect("merged");
    let report = store
        .reconcile::<Note, _>(|context| {
            let mut histories = context
                .branches()
                .iter()
                .map(|branch| {
                    branch
                        .events()
                        .iter()
                        .map(|note| note.text.as_str())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            histories.sort();
            assert_eq!(histories, [vec!["A1", "A2"], vec!["B1"]]);
            ResolutionOutcome::Unresolvable("needs review".into())
        })
        .await
        .expect("decline");
    assert_eq!(report.unresolved_streams(), std::slice::from_ref(&stream));

    // When: the first ordinary append joins both sides, followed by a shared suffix.
    append(&store, &other, 1, "joins tips").await;
    append(&store, &stream, 3, "shared").await;
    drop(store);
    let store = FileEventStore::open(a.path()).expect("reopened");

    // Then: no shared event belongs to either divergent branch, and an empty
    // decision, unlike an ordinary join, settles this fork on every clone.
    assert_eq!(store.detect_forks().expect("detect").len(), 1);
    let report = store
        .reconcile::<Note, _>(|context| {
            assert_eq!(
                context
                    .branches()
                    .iter()
                    .map(|b| b.events().len())
                    .sum::<usize>(),
                3
            );
            ResolutionOutcome::Resolve(Vec::new())
        })
        .await
        .expect("resolve");
    assert_eq!(report.resolved_count(), 1);
    assert!(store.status().expect("status").is_clean());
    union_events(a.path(), b.path());
    let peer = FileEventStore::open(b.path()).expect("peer");
    assert!(peer.status().expect("status").is_clean());
    assert_eq!(canonical_texts(&peer, &stream).await.len(), 4);
}

#[tokio::test]
async fn a_late_branch_extension_needs_a_new_decision() {
    // Given: a resolver has seen A1 and B1, but not the offline A2.
    let a = TempDir::new().expect("a");
    let b = TempDir::new().expect("b");
    let stream = StreamId::try_new("orders").expect("stream");
    let offline = FileEventStore::open(a.path()).expect("offline");
    append(&offline, &stream, 0, "A1").await;
    let peer = FileEventStore::open(b.path()).expect("peer");
    append(&peer, &stream, 0, "B1").await;
    drop(peer);
    union_events(a.path(), b.path());
    let peer = FileEventStore::open(b.path()).expect("merged");
    let _ = peer
        .reconcile::<Note, _>(|_| ResolutionOutcome::Resolve(vec![]))
        .await
        .expect("decide");
    drop(peer);

    // When: the other branch sends the rest of its events.
    append(&offline, &stream, 1, "A2").await;
    union_events(a.path(), b.path());
    let peer = FileEventStore::open(b.path()).expect("reopen");
    // Then: the resolver gets the new evidence, but only until it confirms it.
    let report = peer
        .reconcile::<Note, _>(|fork| {
            assert!(
                fork.branches()
                    .iter()
                    .any(|b| b.events().iter().any(|e| e.text == "A2"))
            );
            ResolutionOutcome::Resolve(vec![])
        })
        .await
        .expect("review");
    assert_eq!(report.resolved_count(), 1);
    drop(peer);
    assert!(
        FileEventStore::open(b.path())
            .expect("reopen")
            .status()
            .expect("status")
            .is_clean()
    );
}

#[tokio::test]
async fn each_decision_covers_only_the_reviewed_writers_of_one_stream() {
    // Given: the same pair of transactions forked two streams.
    let a = TempDir::new().expect("a");
    let b = TempDir::new().expect("b");
    let c = TempDir::new().expect("c");
    let x = StreamId::try_new("x").expect("x");
    let y = StreamId::try_new("y").expect("y");
    for root in [&a, &b] {
        let store = FileEventStore::open(root.path()).expect("open");
        let mut writes = StreamWrites::new();
        for stream in [&x, &y] {
            writes = writes
                .register_stream(stream.clone(), StreamVersion::new(0))
                .expect("register")
                .append(Note {
                    stream_id: stream.clone(),
                    text: "branch".into(),
                })
                .expect("append");
        }
        let _ = store.append_events(writes).await.expect("commit");
    }
    union_events(b.path(), a.path());
    let store = FileEventStore::open(a.path()).expect("merge");
    // When: only the first fork is resolved.
    let first = store
        .reconcile::<Note, _>(|ctx| {
            if ctx.stream_id() == &x {
                ResolutionOutcome::Resolve(Vec::new())
            } else {
                ResolutionOutcome::Unresolvable("later".into())
            }
        })
        .await
        .expect("first");
    assert_eq!(first.resolved_count(), 1);
    drop(store);
    // Then: the other stream still needs a decision in a separate call.
    let store = FileEventStore::open(a.path()).expect("reopen");
    let forks = store.detect_forks().expect("detect");
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0].stream_id(), &y);
    let second = store
        .reconcile::<Note, _>(|_| ResolutionOutcome::Resolve(Vec::new()))
        .await
        .expect("second");
    assert_eq!(second.resolved_count(), 1);
    assert!(store.status().expect("clean").is_clean());
    drop(store);
    let store = FileEventStore::open(a.path()).expect("reopen");
    assert!(store.status().expect("clean after reopen").is_clean());
    assert!(
        store
            .status()
            .expect("local chain")
            .replica_conflicts()
            .is_empty()
    );
    drop(store);

    // And: a third competing writer wasn't covered by the old decision.
    let late = FileEventStore::open(c.path()).expect("late");
    append(&late, &x, 0, "late").await;
    union_events(c.path(), a.path());
    let store = FileEventStore::open(a.path()).expect("reopen with third writer");
    let forks = store.detect_forks().expect("late fork");
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0].stream_id(), &x);
    assert_eq!(forks[0].transactions().len(), 3);
}

#[tokio::test]
async fn consecutive_reads_of_the_same_version_never_fork() {
    // Given: a shared stream and two commands that only read it.
    let dir = TempDir::new().expect("root");
    let store = FileEventStore::open(dir.path()).expect("open");
    let shared = StreamId::try_new("shared").expect("shared");
    append(&store, &shared, 0, "base").await;
    for name in ["first", "second"] {
        let stream = StreamId::try_new(name).expect("name");
        let writes = StreamWrites::new()
            .register_stream(shared.clone(), StreamVersion::new(1))
            .expect("read")
            .register_stream(stream.clone(), StreamVersion::new(0))
            .expect("write")
            .append(Note {
                stream_id: stream,
                text: name.to_string(),
            })
            .expect("append");
        let _ = store.append_events(writes).await.expect("commit");
    }
    // When checking the live store and the same files on reopen, neither
    // view should have anything to reconcile.
    assert!(store.status().expect("live").is_clean());
    drop(store);
    assert!(
        FileEventStore::open(dir.path())
            .expect("reopen")
            .status()
            .expect("status")
            .is_clean()
    );
}

#[tokio::test]
async fn routine_merge_checks_are_fast_on_a_linear_history() {
    // Given: 3,000 writes by one replica, including a full index rebuild.
    let dir = TempDir::new().expect("root");
    let store =
        FileEventStore::open_with_config(FsConfig::new(dir.path()).with_fsync(FsyncPolicy::None))
            .expect("open");
    let stream = StreamId::try_new("ledger").expect("stream");
    for version in 0..3_000 {
        append(&store, &stream, version, "next").await;
    }
    drop(store);
    let store = FileEventStore::open(dir.path()).expect("reopen");
    // When inspecting the same history repeatedly, no ancestry scans are needed.
    let start = std::time::Instant::now();
    for _ in 0..10 {
        assert!(store.status().expect("status").is_clean());
        assert!(store.detect_forks().expect("detect").is_empty());
        let report = store
            .reconcile::<Note, _>(|_| panic!("linear history"))
            .await
            .expect("inspect");
        assert_eq!(report.resolved_count(), 0);
    }
    // Then: even debug builds have ample headroom below the old multi-minute check.
    assert!(start.elapsed() < std::time::Duration::from_millis(500));
}

#[tokio::test]
async fn reconcile_collapses_fork_and_converges() {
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
    union_events(dir_b.path(), dir_a.path());

    let store = FileEventStore::open(dir_a.path()).expect("open merged");
    assert_eq!(
        store.detect_forks().expect("detect").len(),
        1,
        "fork present"
    );

    // Domain-owned resolution: keep both notes and append a merge note.
    let report = store
        .reconcile::<Note, _>(|context| {
            let texts: Vec<String> = context
                .branches()
                .iter()
                .flat_map(|branch| branch.events().iter().map(|note| note.text.clone()))
                .collect();
            ResolutionOutcome::Resolve(vec![Note {
                stream_id: context.stream_id().clone(),
                text: format!("merged:{}", texts.join("+")),
            }])
        })
        .await
        .expect("reconcile");

    assert_eq!(report.resolved_count(), 1);
    assert!(report.unresolved_streams().is_empty());
    assert!(
        store.detect_forks().expect("detect after").is_empty(),
        "the fork is resolved by the merge transaction"
    );

    let event_stream = store
        .read_stream::<Note>(account.clone())
        .await
        .expect("read stream");
    let notes: Vec<Note> = collect_events(event_stream).await.expect("collect");
    assert_eq!(notes.len(), 4, "ancestor + both branches + resolution");
    let stream_texts: Vec<String> = notes.iter().map(|note| note.text.clone()).collect();
    assert_eq!(stream_texts[0], "opened");
    assert!(
        stream_texts[3].starts_with("merged:"),
        "resolution event sorts last"
    );
    assert!(
        stream_texts[3].contains("from-A") && stream_texts[3].contains("from-B"),
        "the resolver saw both branches' events: {}",
        stream_texts[3]
    );

    // The merge transaction replicates to B (git union); B sees it resolved
    // and converges to the identical canonical order.
    union_events(dir_a.path(), dir_b.path());
    let b = FileEventStore::open(dir_b.path()).expect("reopen b");
    assert!(
        b.detect_forks().expect("detect b").is_empty(),
        "B also sees the fork resolved"
    );
    assert_eq!(
        canonical_texts(&store, &account).await,
        canonical_texts(&b, &account).await,
        "both clones converge after reconcile"
    );
}

#[tokio::test]
async fn topology_generation_increases_when_a_merge_is_recorded() {
    let dir_a = TempDir::new().expect("temp a");
    let dir_b = TempDir::new().expect("temp b");
    let account = StreamId::try_new("account-5").expect("stream id");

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
    union_events(dir_b.path(), dir_a.path());

    let store = FileEventStore::open(dir_a.path()).expect("open merged");
    assert_eq!(
        store.topology_generation().expect("generation"),
        0,
        "no merges recorded yet, even though a fork exists"
    );

    let _ = store
        .reconcile::<Note, _>(|context| {
            ResolutionOutcome::Resolve(vec![Note {
                stream_id: context.stream_id().clone(),
                text: "merged".to_string(),
            }])
        })
        .await
        .expect("reconcile");

    assert_eq!(
        store.topology_generation().expect("generation"),
        1,
        "recording the merge transaction bumps the topology generation"
    );
}

#[tokio::test]
async fn reconcile_can_decline_a_fork() {
    let dir_a = TempDir::new().expect("temp a");
    let dir_b = TempDir::new().expect("temp b");
    let stream = StreamId::try_new("doc-9").expect("stream id");

    {
        let a = FileEventStore::open(dir_a.path()).expect("open a");
        append(&a, &stream, 0, "base").await;
    }
    union_events(dir_a.path(), dir_b.path());
    {
        let a = FileEventStore::open(dir_a.path()).expect("reopen a");
        append(&a, &stream, 1, "a").await;
    }
    {
        let b = FileEventStore::open(dir_b.path()).expect("open b");
        append(&b, &stream, 1, "b").await;
    }
    union_events(dir_b.path(), dir_a.path());

    let store = FileEventStore::open(dir_a.path()).expect("open merged");
    let report = store
        .reconcile::<Note, _>(|_context| {
            ResolutionOutcome::Unresolvable("needs a human".to_string())
        })
        .await
        .expect("reconcile");

    assert_eq!(report.resolved_count(), 0);
    assert_eq!(report.unresolved_streams().len(), 1);
    assert!(
        !store.detect_forks().expect("detect").is_empty(),
        "a declined fork remains unresolved"
    );
}

#[tokio::test]
async fn a_foreign_branch_blocks_all_callbacks_and_writes_before_reconciliation() {
    #[derive(Clone, Serialize, Deserialize)]
    struct Count {
        stream: StreamId,
        value: u64,
    }
    impl Event for Count {
        fn stream_id(&self) -> &StreamId {
            &self.stream
        }
        fn event_type_name() -> &'static str {
            "Count"
        }
    }
    // Given: both forks have decodable roots, but one branch continues
    // with a different schema after its root.
    let a = TempDir::new().expect("a");
    let b = TempDir::new().expect("b");
    let notes = StreamId::try_new("a/notes").expect("id");
    let counts = StreamId::try_new("b/counts").expect("id");
    for root in [&a, &b] {
        let store = FileEventStore::open(root.path()).expect("open");
        append(&store, &notes, 0, "note").await;
        append(&store, &counts, 0, "root").await;
    }
    let continuation = {
        let store = FileEventStore::open(a.path()).expect("a");
        let writes = StreamWrites::new()
            .register_stream(counts.clone(), StreamVersion::new(1))
            .expect("register")
            .append(Count {
                stream: counts.clone(),
                value: 1,
            })
            .expect("append");
        let _ = store.append_events(writes).await.expect("commit");
        fs::read_dir(a.path().join("events"))
            .expect("files")
            .map(|file| file.expect("file").path())
            .find(|path| {
                fs::read_to_string(path)
                    .expect("read")
                    .contains("\"Count\"")
            })
            .expect("continuation")
    };
    union_events(b.path(), a.path());
    let store = FileEventStore::open(a.path()).expect("merge");
    let before = store.detect_forks().expect("before");
    assert_eq!(before.len(), 2);
    // When: a resolver requests Note for every fork.
    let calls = std::cell::Cell::new(0);
    let error: FsEventStoreError = store
        .reconcile::<Note, _>(|_| {
            calls.set(calls.get() + 1);
            ResolutionOutcome::Resolve(Vec::new())
        })
        .await
        .expect_err("not a Note");
    // Then: even the first fork is untouched and the files are intact.
    assert_eq!(calls.get(), 0, "unexpected callback before {error}");
    assert!(
        matches!(error, FsEventStoreError::BranchDecode { stream_id, transaction_id, source }
        if stream_id == counts && continuation.ends_with(format!("{transaction_id}.jsonl")) && source.is_data())
    );
    store.refresh().await.expect("refresh");
    assert_eq!(store.detect_forks().expect("after"), before);
    assert_eq!(
        fs::read_dir(a.path().join("events"))
            .expect("files")
            .count(),
        5
    );
}

#[tokio::test]
async fn declines_retain_distinct_reasons_for_each_fork_on_one_stream() {
    // Given: two conflicting versions of the same stream.
    let a = TempDir::new().expect("a");
    let b = TempDir::new().expect("b");
    let stream = StreamId::try_new("notes").expect("stream");
    for root in [&a, &b] {
        let store = FileEventStore::open(root.path()).expect("open");
        append(&store, &stream, 0, "start").await;
        append(&store, &stream, 1, "end").await;
    }
    union_events(b.path(), a.path());
    let store = FileEventStore::open(a.path()).expect("merge");
    let forks = store.detect_forks().expect("forks");
    // When: the resolver declines each for a different reason.
    let report = store
        .reconcile::<Note, _>(|fork| {
            ResolutionOutcome::Unresolvable(format!(
                "inspect version {}",
                fork.base_version().into_inner()
            ))
        })
        .await
        .expect("decline");
    // Then: the report preserves both reasons without persisting decisions.
    assert_eq!(report.unresolved_streams(), &[stream.clone(), stream]);
    assert_eq!(report.unresolved_forks().len(), 2);
    for (i, refusal) in report.unresolved_forks().iter().enumerate() {
        assert_eq!(refusal.fork(), &forks[i]);
        assert_eq!(refusal.reason(), format!("inspect version {i}"));
    }
    store.refresh().await.expect("refresh");
    assert_eq!(store.detect_forks().expect("after"), forks);
}

#[tokio::test]
async fn independent_matching_decisions_write_identical_files_and_distinct_event_ids() {
    // Given: two unrelated replicas that have exchanged all their files.
    let a = TempDir::new().expect("a");
    let b = TempDir::new().expect("b");
    let account = StreamId::try_new("account").expect("id");
    for root in [&a, &b] {
        let store = FileEventStore::open(root.path()).expect("open");
        append(&store, &account, 0, "opened").await;
        append(&store, &account, 1, "follow-up").await;
    }
    union_events(a.path(), b.path());
    union_events(b.path(), a.path());

    // When: both settle the first fork with two equal events, the next with none.
    for root in [&a, &b] {
        let store = FileEventStore::open(root.path()).expect("merged");
        let report = store
            .reconcile::<Note, _>(|fork| {
                let n = if fork.base_version() == StreamVersion::new(0) {
                    2
                } else {
                    0
                };
                ResolutionOutcome::Resolve(vec![
                    Note {
                        stream_id: account.clone(),
                        text: "credit".into()
                    };
                    n
                ])
            })
            .await
            .expect("resolve");
        assert_eq!(report.resolved_count(), 2);
        let live = canonical_texts(&store, &account).await;
        store.refresh().await.expect("unique identities");
        assert_eq!(canonical_texts(&store, &account).await, live);
        assert_eq!(live.iter().filter(|text| *text == "credit").count(), 2);
        let status = store.status().expect("status");
        assert!(status.is_clean());
        assert!(status.replica_conflicts().is_empty());
    }
    // Then: even Git's add/add comparison sees the very same paths and bytes.
    let files = |root: &Path| {
        fs::read_dir(root.join("events"))
            .expect("files")
            .map(|file| {
                let file = file.expect("entry");
                (file.file_name(), fs::read(file.path()).expect("read"))
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let left = files(a.path());
    let right = files(b.path());
    assert_eq!(left.len(), 6);
    assert_eq!(
        left.keys().collect::<Vec<_>>(),
        right.keys().collect::<Vec<_>>()
    );
    assert!(left == right, "same file names but different bytes");
}

#[tokio::test]
async fn merge_of_merges_converges_and_terminates() {
    let dir_a = TempDir::new().expect("temp a");
    let dir_b = TempDir::new().expect("temp b");
    let account = StreamId::try_new("account-2").expect("stream id");

    // Shared ancestor, then a fork visible to both clones.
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
    union_events(dir_a.path(), dir_b.path());
    union_events(dir_b.path(), dir_a.path());

    // Different decisions on the same fork must remain distinguishable.
    {
        let a = FileEventStore::open(dir_a.path()).expect("a");
        let _ = a
            .reconcile::<Note, _>(|context| {
                ResolutionOutcome::Resolve(vec![Note {
                    stream_id: context.stream_id().clone(),
                    text: "merged".to_string(),
                }])
            })
            .await
            .expect("a reconcile");
    }
    {
        let b = FileEventStore::open(dir_b.path()).expect("b");
        let _ = b
            .reconcile::<Note, _>(|context| {
                ResolutionOutcome::Resolve(vec![Note {
                    stream_id: context.stream_id().clone(),
                    text: "alternative".to_string(),
                }])
            })
            .await
            .expect("b reconcile");
    }

    // Union the two independent merges — a fork of merge nodes.
    union_events(dir_a.path(), dir_b.path());
    union_events(dir_b.path(), dir_a.path());

    let store = FileEventStore::open(dir_a.path()).expect("merged");
    assert!(
        !store.detect_forks().expect("detect").is_empty(),
        "two independent reconciliations are themselves a fork"
    );

    let texts = canonical_texts(&store, &account).await;
    for decision in ["merged", "alternative"] {
        assert_eq!(texts.iter().filter(|text| *text == decision).count(), 1);
    }

    // Reconciling recursively terminates at a single resolved head.
    let _ = store
        .reconcile::<Note, _>(|context| {
            ResolutionOutcome::Resolve(vec![Note {
                stream_id: context.stream_id().clone(),
                text: "final".to_string(),
            }])
        })
        .await
        .expect("reconcile merges");
    assert!(
        store.detect_forks().expect("detect again").is_empty(),
        "recursion terminates: a single resolved head remains"
    );

    union_events(dir_a.path(), dir_b.path());
    let b = FileEventStore::open(dir_b.path()).expect("reopen b");
    assert_eq!(
        canonical_texts(&store, &account).await,
        canonical_texts(&b, &account).await,
        "merge-of-merges converges across clones"
    );
}
