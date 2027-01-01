// ANCHOR: support
//! Helpers shared by the library's tests.

use eventcore::{CommandError, CommandLogic, RetryPolicy, StreamId, collect_events, execute};
use eventcore_types::EventStore;

use crate::events::LibraryEvent;

/// Execute a command with the default retry policy.
pub(crate) async fn run<S, C>(store: &S, command: C) -> Result<(), CommandError>
where
    S: EventStore,
    C: CommandLogic,
{
    execute(store, command, RetryPolicy::new())
        .await
        .map(|_| ())
}

/// Every event in one stream, oldest first.
pub(crate) async fn history<S: EventStore>(store: &S, stream: &StreamId) -> Vec<LibraryEvent> {
    let events = store
        .read_stream::<LibraryEvent>(stream.clone())
        .await
        .expect("the stream opens");
    collect_events(events).await.expect("every event decodes")
}
// ANCHOR_END: support
