//! The stress scenarios, one module each. Every `run` function builds a store for the chosen backend and returns a report.

use eventcore::{CommandLogic, Event, RetryPolicy, StreamId, collect_events, execute};
use eventcore_types::{EventStore, EventStoreError};

use crate::metrics::RetryCounter;
use crate::runner::OperationResult;

pub mod contention;
pub mod pool_saturation;
pub mod projection;
pub mod throughput;
pub mod transfers;

#[cfg(test)]
#[path = "mod.test.rs"]
mod test_support;

/// Count retries for just this command, including retries before a final error.
async fn execute_counting_retries(
    store: &impl EventStore,
    command: impl CommandLogic,
) -> OperationResult {
    let counter = RetryCounter::new();
    let policy = RetryPolicy::new()
        .max_retries(20)
        .with_metrics_hook(counter.clone());
    let result = execute(store, command, policy).await;
    OperationResult {
        success: result.is_ok(),
        retries: counter.count(),
    }
}

/// Read the whole stream for verification, propagating both open and decode errors.
async fn read_for_check<E: Event>(
    store: &impl EventStore,
    id: StreamId,
) -> Result<Vec<E>, EventStoreError> {
    collect_events(store.read_stream(id).await?).await
}
