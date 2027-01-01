// ANCHOR: eventually
//! Waiting, in tests, for work that happens on another task.

use std::time::Duration;

/// Wait, for up to two seconds, until a condition that depends on background
/// work becomes true.
pub(crate) async fn eventually(mut condition: impl AsyncFnMut() -> bool) {
    for _ in 0..400 {
        if condition().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the condition did not become true within two seconds");
}
// ANCHOR_END: eventually
