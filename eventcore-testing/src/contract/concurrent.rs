use std::sync::Arc;

use eventcore_types::{
    Event, EventStore, EventStoreError, StreamId, StreamVersion, StreamWrites, collect_events,
};
use serde::{Deserialize, Serialize};
use tokio::{sync::Barrier, task::JoinSet};

use super::{
    ContractTestFailure, ContractTestResult, builder_step, contract_stream_id,
    register_contract_stream,
};

const WRITERS: usize = 4;
const ROUNDS: usize = 16;

/// Races appends at the same expected version of one stream.
///
/// Each round must produce exactly one success and a `VersionConflict` for
/// every other writer, naming the stream and both versions. The whole stream
/// must contain the winning events in round order, not merely the right count.
///
/// Run on a multi-threaded Tokio runtime. All tasks share one store returned
/// by `make_store`; this does not test independent handles to the same storage.
pub async fn test_concurrent_single_stream_appends<S: EventStore + Send + 'static>(
    make_store: impl FnOnce() -> S,
) -> ContractTestResult {
    race_appends("concurrent_single_stream_appends", make_store(), false).await
}

/// Races batches that each write to a private stream and one shared stream.
///
/// In addition to the checks in [`test_concurrent_single_stream_appends`],
/// each round must add the winner's event to its private stream and leave
/// every loser's private history unchanged. Run on a multi-threaded Tokio
/// runtime; the tasks share one store returned by `make_store`.
pub async fn test_concurrent_multi_stream_appends<S: EventStore + Send + 'static>(
    make_store: impl FnOnce() -> S,
) -> ContractTestResult {
    race_appends("concurrent_multi_stream_appends", make_store(), true).await
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RaceEvent {
    stream_id: StreamId,
    round: usize,
    writer: usize,
}

impl Event for RaceEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "RaceEvent"
    }
}

struct RaceStream {
    id: StreamId,
    history: Vec<RaceEvent>,
}

impl RaceStream {
    fn new(scenario: &'static str, label: &str) -> Result<Self, ContractTestFailure> {
        Ok(Self {
            id: contract_stream_id(scenario, label)?,
            history: Vec::new(),
        })
    }

    fn event(&self, round: usize, writer: usize) -> RaceEvent {
        RaceEvent {
            stream_id: self.id.clone(),
            round,
            writer,
        }
    }

    fn add_to_batch(
        &self,
        scenario: &'static str,
        writes: StreamWrites,
        round: usize,
        writer: usize,
    ) -> Result<StreamWrites, ContractTestFailure> {
        let version = StreamVersion::new(self.history.len());
        let writes = register_contract_stream(scenario, writes, &self.id, version)?;
        builder_step(scenario, "append", writes.append(self.event(round, writer)))
    }

    async fn check(
        &self,
        scenario: &'static str,
        store: &impl EventStore,
        round: usize,
    ) -> ContractTestResult {
        let read_error = |error| ContractTestFailure::store_error(scenario, "read_stream", error);
        let stream = store
            .read_stream::<RaceEvent>(self.id.clone())
            .await
            .map_err(read_error)?;
        let actual = collect_events(stream).await.map_err(read_error)?;
        if actual != self.history {
            return Err(ContractTestFailure::assertion(
                scenario,
                format!(
                    "round {round}: history mismatch on {}: expected {:?}, got {actual:?}",
                    self.id, self.history
                ),
            ));
        }
        Ok(())
    }
}

async fn race_appends(
    scenario: &'static str,
    store: impl EventStore + Send + 'static,
    multi_stream: bool,
) -> ContractTestResult {
    let store = Arc::new(store);
    let mut shared = RaceStream::new(scenario, "shared")?;
    let mut private = Vec::new();
    if multi_stream {
        for writer in 0..WRITERS {
            private.push(RaceStream::new(scenario, &format!("private-{writer}"))?);
        }
    }

    for round in 0..ROUNDS {
        let barrier = Arc::new(Barrier::new(WRITERS));
        let mut tasks = JoinSet::new();
        for writer in 0..WRITERS {
            let mut writes = StreamWrites::new();
            if let Some(stream) = private.get(writer) {
                // Put the private event first so a store that writes as it
                // validates can leak it before finding the shared conflict.
                writes = stream.add_to_batch(scenario, writes, round, writer)?;
            }
            let writes = shared.add_to_batch(scenario, writes, round, writer)?;
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let _ = tasks.spawn(async move {
                let _ = barrier.wait().await;
                (writer, store.append_events(writes).await)
            });
        }

        let conflict = EventStoreError::VersionConflict {
            stream_id: shared.id.clone(),
            expected: StreamVersion::new(round),
            actual: StreamVersion::new(round + 1),
        };
        let mut winners = Vec::new();
        while let Some(task) = tasks.join_next().await {
            let (writer, result) = task.map_err(|error| {
                ContractTestFailure::new(
                    scenario,
                    format!("round {round}: writer task failed: {error}"),
                )
            })?;
            match result {
                Ok(_) => winners.push(writer),
                Err(error) if error == conflict => {}
                Err(error) => {
                    return Err(ContractTestFailure::assertion(
                        scenario,
                        format!("round {round}, writer {writer}: expected {conflict}, got {error}"),
                    ));
                }
            }
        }
        let &[winner] = winners.as_slice() else {
            return Err(ContractTestFailure::assertion(
                scenario,
                format!("round {round}: expected exactly one winner, got {winners:?}"),
            ));
        };

        shared.history.push(shared.event(round, winner));
        if let Some(stream) = private.get_mut(winner) {
            stream.history.push(stream.event(round, winner));
        }
        shared.check(scenario, store.as_ref(), round).await?;
        for stream in &private {
            stream.check(scenario, store.as_ref(), round).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "concurrent.test.rs"]
mod tests;
