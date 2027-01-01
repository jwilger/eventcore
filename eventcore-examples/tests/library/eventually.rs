// ANCHOR: eventually
//! Waiting, in tests, for work that happens on another task.

use std::time::Duration;

/// Bound the whole wait, including time spent checking the condition.
pub(crate) async fn eventually(mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the condition did not become true within 15 seconds");
}
// ANCHOR_END: eventually
