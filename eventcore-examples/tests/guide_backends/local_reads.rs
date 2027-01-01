//! Local reads capture a prefix without decoding or cloning the entire stream.

use std::cell::{Cell, RefCell};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use eventcore_fs::{FileEventStore, FsConfig, FsyncPolicy};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{
    BatchSize, Event, EventFilter, EventPage, EventReader, EventStore, StreamId, StreamVersion,
    StreamWrites, collect_events,
};
use futures::StreamExt;
use serde::{Deserialize, Deserializer, Serialize};

thread_local! {
    static DECODES: Cell<usize> = const { Cell::new(0) };
    static ON_DECODE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

fn count_decode<'de, D: Deserializer<'de>>(input: D) -> Result<usize, D::Error> {
    DECODES.set(DECODES.get() + 1);
    if let Some(callback) = ON_DECODE.take() {
        callback();
    }
    usize::deserialize(input)
}

#[derive(Clone, Serialize, Deserialize)]
struct Numbered {
    id: StreamId,
    #[serde(deserialize_with = "count_decode")]
    number: usize,
}

impl Event for Numbered {
    fn stream_id(&self) -> &StreamId {
        &self.id
    }

    fn event_type_name() -> &'static str {
        "Numbered"
    }
}

async fn append(store: &impl EventStore, id: &StreamId, start: usize, end: usize) {
    let mut writes = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(start))
        .expect("register");
    for number in start..end {
        writes = writes
            .append(Numbered {
                id: id.clone(),
                number,
            })
            .expect("write");
    }
    let _ = store.append_events(writes).await.expect("append");
}

async fn check_local_reads(store: impl EventStore + Send + 'static) {
    let store = Arc::new(store);
    // Given: a full read and a suffix opened on the same stream.
    let id = StreamId::try_new("counted").expect("stream id");
    append(store.as_ref(), &id, 0, 500).await;
    DECODES.set(0);
    let mut full = store
        .read_stream::<Numbered>(id.clone())
        .await
        .expect("full");
    let mut tail = store
        .read_stream_after::<Numbered>(id.clone(), StreamVersion::new(498))
        .await
        .expect("tail");
    assert_eq!(DECODES.get(), 0);

    // When: a writer appends during deserialization, before the first poll returns.
    let writer = store.clone();
    ON_DECODE.set(Some(Box::new(move || {
        let (done, receive) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime");
            runtime.block_on(append(writer.as_ref(), &id, 500, 501));
            done.send(()).expect("writer done");
        });
        receive
            .recv_timeout(Duration::from_secs(5))
            .expect("decode must not block appends");
        thread.join().expect("writer");
    })));
    assert_eq!(full.next().await.expect("first").expect("decode").number, 0);
    assert_eq!(DECODES.get(), 1);

    // Then: only requested events were decoded; the later append is excluded.
    for expected in [498, 499] {
        assert_eq!(
            tail.next().await.expect("next").expect("decode").number,
            expected
        );
    }
    assert!(tail.next().await.is_none());
    assert_eq!(DECODES.get(), 3);
    assert_eq!(
        collect_events(full).await.expect("remaining prefix").len(),
        499
    );
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Wide {
    id: StreamId,
    number: u128,
    extra: Box<serde_json::value::RawValue>,
}

impl Event for Wide {
    fn stream_id(&self) -> &StreamId {
        &self.id
    }
    fn event_type_name() -> &'static str {
        "Wide"
    }
}

#[tokio::test]
async fn file_replays_wide_integers_without_breaking_json_lines() {
    // Given: an integer outside u64 and a raw field with literal line breaks.
    let root = tempfile::tempdir().expect("tempdir");
    let id = StreamId::try_new("wide").expect("id");
    let store = FileEventStore::open(root.path()).expect("open");
    let event = Wide {
        id: id.clone(),
        number: u128::MAX,
        extra: serde_json::from_str("[\n1,\r\n2,\"a\\nb\"]").expect("raw field"),
    };
    let writes = StreamWrites::new()
        .register_stream(id.clone(), StreamVersion::new(0))
        .expect("register")
        .append(event.clone())
        .expect("first")
        .append(event)
        .expect("second");
    let _ = store.append_events(writes).await.expect("append");
    let live = collect_events(
        store
            .read_stream::<Wide>(id.clone())
            .await
            .expect("open live"),
    )
    .await
    .expect("decode live");
    assert_eq!(live[0].extra.get(), r#"[1,2,"a\nb"]"#);
    drop(store);
    // When: replaying the immutable transaction after reopening.
    let store = FileEventStore::open(root.path()).expect("reopen");
    let full = store.read_stream::<Wide>(id.clone()).await.expect("full");
    let suffix = store
        .read_stream_after::<Wide>(id, StreamVersion::new(1))
        .await
        .expect("suffix");
    // Then: neither command nor projection reads have rounded the integer.
    for (stream, count) in [(full, 2), (suffix, 1)] {
        let rows = collect_events(stream).await.expect("decode");
        assert_eq!(rows.len(), count);
        assert!(rows.iter().all(|row| row.number == u128::MAX));
        assert_eq!(rows[0].extra.get(), live[0].extra.get());
    }
    let page = store
        .read_events::<Wide>(EventFilter::all(), EventPage::first(BatchSize::new(2)))
        .await
        .expect("project");
    assert_eq!(page.len(), 2);
    assert_eq!(page[1].0.number, u128::MAX);
}

#[tokio::test]
async fn memory_reads_decode_only_the_requested_prefix_items() {
    check_local_reads(InMemoryEventStore::new()).await;
}

#[tokio::test]
async fn file_reads_decode_only_the_requested_prefix_items() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = FsConfig::new(root.path()).with_fsync(FsyncPolicy::None);
    check_local_reads(FileEventStore::open_with_config(config).expect("open")).await;
}
