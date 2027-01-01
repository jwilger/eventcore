// ANCHOR: racing_store
//! A store for tests that need another writer to get in first.

use std::future::Future;
use std::pin::Pin;

use eventcore::{Event, EventStream, StreamId};
use eventcore_types::{EventStore, EventStoreError, EventStreamSlice, StreamWrites};
use tokio::sync::Mutex;

type Rival<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Passes reads and appends through to `inner`, except that the rival's work
/// runs to completion immediately before the first append. The command being
/// executed has read its streams by then, so its append arrives with versions
/// that the rival has made out of date.
pub(crate) struct RacingStore<'a, S> {
    inner: &'a S,
    rival: Mutex<Option<Rival<'a>>>,
}

impl<'a, S> RacingStore<'a, S> {
    pub(crate) fn new(inner: &'a S, rival: impl Future<Output = ()> + Send + 'a) -> Self {
        Self {
            inner,
            rival: Mutex::new(Some(Box::pin(rival))),
        }
    }
}

impl<S: EventStore> EventStore for RacingStore<'_, S> {
    async fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> Result<EventStream<E>, EventStoreError> {
        self.inner.read_stream(stream_id).await
    }

    async fn append_events(
        &self,
        writes: StreamWrites,
    ) -> Result<EventStreamSlice, EventStoreError> {
        let rival = self.rival.lock().await.take();
        if let Some(rival) = rival {
            rival.await;
        }
        self.inner.append_events(writes).await
    }
}
// ANCHOR_END: racing_store
