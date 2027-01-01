use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, StreamResolver,
    execute,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{CommandStateSnapshotId, EventStore, StreamVersion, StreamWrites};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
enum AccountEvent {
    Deposited { account_id: StreamId },
}

impl Event for AccountEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::Deposited { account_id } => account_id,
        }
    }

    fn event_type_name() -> &'static str {
        "command-state-snapshot-test.account-event"
    }
}

#[derive(Clone, Command)]
struct ObserveAccount {
    #[stream]
    account_id: StreamId,
    applied_events: Arc<AtomicUsize>,
}

impl CommandLogic for ObserveAccount {
    type Event = AccountEvent;
    type State = ();

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        let _ = self.applied_events.fetch_add(1, Ordering::Relaxed);
        state
    }

    fn handle(&self, _state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        Ok(NewEvents::default())
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        Some(
            CommandStateSnapshotId::try_new(format!(
                "command-state-snapshot-test::{}",
                self.account_id
            ))
            .expect("valid snapshot id"),
        )
    }

    fn serialize_command_state_snapshot(
        &self,
        _state: &Self::State,
    ) -> Result<serde_json::Value, CommandError> {
        Ok(serde_json::Value::Null)
    }

    fn deserialize_command_state_snapshot(
        &self,
        _state: serde_json::Value,
    ) -> Result<Self::State, CommandError> {
        Ok(())
    }
}

#[tokio::test]
async fn execute_reuses_a_durable_command_state_snapshot_after_the_refresh_threshold() {
    let store = InMemoryEventStore::new();
    let account_id =
        StreamId::try_new("accounts::snapshot-threshold".to_string()).expect("valid stream id");
    let writes = (0..100).fold(
        StreamWrites::new()
            .register_stream(account_id.clone(), StreamVersion::new(0))
            .expect("stream registration succeeds"),
        |writes, _| {
            writes
                .append(AccountEvent::Deposited {
                    account_id: account_id.clone(),
                })
                .expect("event append declaration succeeds")
        },
    );
    let _ = store
        .append_events(writes)
        .await
        .expect("seed events persist");

    let applied_events = Arc::new(AtomicUsize::new(0));
    let command = ObserveAccount {
        account_id,
        applied_events: Arc::clone(&applied_events),
    };

    let _ = execute(&store, command.clone(), RetryPolicy::new())
        .await
        .expect("initial command execution succeeds");
    assert_eq!(applied_events.load(Ordering::Relaxed), 100);

    applied_events.store(0, Ordering::Relaxed);

    let _ = execute(&store, command, RetryPolicy::new())
        .await
        .expect("subsequent command execution succeeds");

    assert_eq!(
        applied_events.load(Ordering::Relaxed),
        0,
        "the durable snapshot should avoid replaying the already-snapshotted history"
    );
}

#[tokio::test]
async fn an_unaccounted_stream_in_the_cached_versions_cannot_expand_the_read_set() {
    // Given a cached account fold with an extra stream but no checkpoint for it
    let store = InMemoryEventStore::new();
    let account_id = StreamId::try_new("account").unwrap();
    let command = ObserveAccount {
        account_id: account_id.clone(),
        applied_events: Default::default(),
    };
    let writes = StreamWrites::new()
        .register_stream(account_id.clone(), StreamVersion::new(0))
        .unwrap()
        .append(AccountEvent::Deposited {
            account_id: account_id.clone(),
        })
        .unwrap();
    let _ = store.append_events(writes).await.unwrap();
    let versions = std::collections::HashMap::from([(account_id.clone(), StreamVersion::new(1))]);
    let checkpoint = eventcore::CommandStateReplayCheckpoint {
        stream_id: account_id,
        state: serde_json::Value::Null,
        stream_versions: versions.clone(),
    };
    let mut snapshot = eventcore::CommandStateSnapshot::new(serde_json::Value::Null, versions)
        .with_replay_checkpoints(vec![checkpoint]);
    let _ = snapshot.stream_versions.insert(
        StreamId::try_new("unrelated").unwrap(),
        StreamVersion::new(1),
    );
    store
        .save_command_state_snapshot(command.command_state_snapshot_id().unwrap(), snapshot)
        .await
        .unwrap();

    // When the budget would allow either stream count
    let _ = execute(&store, command.clone(), RetryPolicy::new().max_streams(3))
        .await
        .unwrap();

    // Then replay just the declared account; do not validate an unrelated version at append.
    assert_eq!(command.applied_events.load(Ordering::Relaxed), 1);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum TransferEvent {
    Recorded { stream_id: StreamId, label: String },
}

impl Event for TransferEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::Recorded { stream_id, .. } => stream_id,
        }
    }

    fn event_type_name() -> &'static str {
        "command-state-snapshot-test.transfer-event"
    }
}

#[derive(Clone, Command)]
struct ObserveTransfer {
    #[stream]
    source_stream: StreamId,
    #[stream]
    destination_stream: StreamId,
    applied_events: Arc<AtomicUsize>,
    observed_state: Arc<Mutex<Vec<String>>>,
}

impl StreamResolver<Vec<String>> for ObserveTransfer {
    fn discover_related_streams(&self, state: &Vec<String>) -> Vec<StreamId> {
        state
            .iter()
            .filter_map(|label| label.strip_prefix("related:"))
            .map(|id| StreamId::try_new(id.to_owned()).unwrap())
            .collect()
    }
}

impl CommandLogic for ObserveTransfer {
    type Event = TransferEvent;
    type State = Vec<String>;

    fn stream_resolver(&self) -> Option<&(dyn StreamResolver<Self::State> + Sync)> {
        Some(self)
    }

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        let _ = self.applied_events.fetch_add(1, Ordering::Relaxed);
        let TransferEvent::Recorded { label, .. } = event;
        if label == "clear-related" {
            state.retain(|item| !item.starts_with("related:"));
        }
        state.push(label.clone());
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        *self
            .observed_state
            .lock()
            .expect("observation mutex is not poisoned") = state;
        Ok(NewEvents::default())
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        Some(
            CommandStateSnapshotId::try_new(format!(
                "command-state-snapshot-test::{}::{}",
                self.source_stream, self.destination_stream
            ))
            .expect("valid snapshot id"),
        )
    }

    fn serialize_command_state_snapshot(
        &self,
        state: &Self::State,
    ) -> Result<serde_json::Value, CommandError> {
        serde_json::to_value(state)
            .map_err(|error| CommandError::ValidationError(error.to_string()))
    }

    fn deserialize_command_state_snapshot(
        &self,
        state: serde_json::Value,
    ) -> Result<Self::State, CommandError> {
        serde_json::from_value(state)
            .map_err(|error| CommandError::ValidationError(error.to_string()))
    }
}

#[tokio::test]
async fn execute_catches_up_an_early_stream_before_replaying_later_streams() {
    let store = InMemoryEventStore::new();
    let source_stream = StreamId::try_new("transfers::source".to_string()).expect("valid stream");
    let destination_stream =
        StreamId::try_new("transfers::destination".to_string()).expect("valid stream");

    for (stream_id, prefix) in [
        (source_stream.clone(), "source"),
        (destination_stream.clone(), "destination"),
    ] {
        let writes = (0..100).fold(
            StreamWrites::new()
                .register_stream(stream_id.clone(), StreamVersion::new(0))
                .expect("stream registration succeeds"),
            |writes, index| {
                writes
                    .append(TransferEvent::Recorded {
                        stream_id: stream_id.clone(),
                        label: format!("{prefix}-{index}"),
                    })
                    .expect("event append declaration succeeds")
            },
        );
        let _ = store
            .append_events(writes)
            .await
            .expect("seed events persist");
    }

    let applied_events = Arc::new(AtomicUsize::new(0));
    let observed_state = Arc::new(Mutex::new(Vec::new()));
    let command = ObserveTransfer {
        source_stream: source_stream.clone(),
        destination_stream: destination_stream.clone(),
        applied_events: Arc::clone(&applied_events),
        observed_state: Arc::clone(&observed_state),
    };

    let _ = execute(&store, command.clone(), RetryPolicy::new())
        .await
        .expect("initial command execution succeeds");
    assert_eq!(applied_events.load(Ordering::Relaxed), 200);

    let tail = StreamWrites::new()
        .register_stream(source_stream.clone(), StreamVersion::new(100))
        .and_then(|writes| {
            writes.append(TransferEvent::Recorded {
                stream_id: source_stream,
                label: "source-tail".to_string(),
            })
        })
        .expect("tail event declaration succeeds");
    let _ = store
        .append_events(tail)
        .await
        .expect("tail event persists");

    applied_events.store(0, Ordering::Relaxed);
    let _ = execute(&store, command, RetryPolicy::new())
        .await
        .expect("caught-up command execution succeeds");

    assert_eq!(applied_events.load(Ordering::Relaxed), 101);
    let observed = observed_state
        .lock()
        .expect("observation mutex is not poisoned")
        .clone();
    assert_eq!(observed[100], "source-tail");
    assert_eq!(observed[101], "destination-0");
}

#[tokio::test]
async fn snapshot_discovery_obeys_the_current_budget_during_replay_and_catch_up() {
    // Given two declared streams and a saved fold that also discovered a third
    let store = InMemoryEventStore::new();
    let command = ObserveTransfer {
        source_stream: StreamId::try_new("source").unwrap(),
        destination_stream: StreamId::try_new("destination").unwrap(),
        applied_events: Default::default(),
        observed_state: Default::default(),
    };
    let id = command.command_state_snapshot_id().unwrap();
    let mut writes = StreamWrites::new()
        .register_stream(command.source_stream.clone(), StreamVersion::new(0))
        .unwrap();
    for _ in 0..100 {
        writes = writes
            .append(TransferEvent::Recorded {
                stream_id: command.source_stream.clone(),
                label: "related:old".into(),
            })
            .unwrap();
    }
    let _ = store.append_events(writes).await.unwrap();
    let _ = execute(&store, command.clone(), RetryPolicy::new().max_streams(3))
        .await
        .unwrap();
    let saved = store
        .load_command_state_snapshot(id.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.replay_checkpoints.len(), 3);
    command.applied_events.store(0, Ordering::Relaxed);
    let _ = execute(&store, command.clone(), RetryPolicy::new().max_streams(3))
        .await
        .unwrap();
    assert_eq!(
        command.applied_events.load(Ordering::Relaxed),
        0,
        "reuse at the exact limit"
    );
    command.observed_state.lock().unwrap().clear();

    // When the limit is reduced, neither declarations nor cached discoveries bypass it
    for (limit, excess) in [(1, "destination"), (2, "old")] {
        let result = execute(
            &store,
            command.clone(),
            RetryPolicy::new().max_streams(limit),
        )
        .await;
        assert!(matches!(result, Err(CommandError::ValidationError(message))
            if message.contains(excess) && message.contains(&format!("limit of {limit}"))));
    }
    // And a new tail references one more stream than the original budget allows
    let tail = StreamWrites::new()
        .register_stream(command.source_stream.clone(), StreamVersion::new(100))
        .unwrap()
        .append(TransferEvent::Recorded {
            stream_id: command.source_stream.clone(),
            label: "related:new".into(),
        })
        .unwrap();
    let _ = store.append_events(tail).await.unwrap();
    let result = execute(&store, command.clone(), RetryPolicy::new().max_streams(3)).await;

    // Then no decision or partial cache write is made
    assert!(matches!(result, Err(CommandError::ValidationError(message))
        if message.contains("limit of 3") && message.contains("new")));
    assert!(command.observed_state.lock().unwrap().is_empty());
    let current = store
        .load_command_state_snapshot(id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.stream_versions, saved.stream_versions);
    assert_eq!(current.state, saved.state);

    // When a later event removes both dependencies, the old three-stream
    // cache alone must not prevent replay under a two-stream budget.
    let tail = StreamWrites::new()
        .register_stream(command.source_stream.clone(), StreamVersion::new(101))
        .unwrap()
        .append(TransferEvent::Recorded {
            stream_id: command.source_stream.clone(),
            label: "clear-related".into(),
        })
        .unwrap();
    let _ = store.append_events(tail).await.unwrap();
    command.applied_events.store(0, Ordering::Relaxed);
    let _ = execute(&store, command.clone(), RetryPolicy::new().max_streams(2))
        .await
        .unwrap();
    assert_eq!(command.applied_events.load(Ordering::Relaxed), 102);
    assert_eq!(*command.observed_state.lock().unwrap(), ["clear-related"]);
}

#[tokio::test]
#[tracing_test::traced_test]
async fn unreadable_snapshot_state_or_checkpoint_replays_from_scratch_and_repairs_the_cache() {
    // Given a saved two-stream fold, with a checkpoint or final state from an old schema
    for case in ["versions", "checkpoint", "final", "tail", "dynamic"] {
        let dynamic = case == "dynamic";
        let tail = case == "tail" || dynamic;
        let store = InMemoryEventStore::new();
        let command = ObserveTransfer {
            source_stream: StreamId::try_new(format!("source-{case}")).unwrap(),
            destination_stream: StreamId::try_new("destination").unwrap(),
            applied_events: Default::default(),
            observed_state: Default::default(),
        };
        let id = command.command_state_snapshot_id().unwrap();
        for stream in [&command.source_stream, &command.destination_stream] {
            let mut writes = StreamWrites::new()
                .register_stream(stream.clone(), StreamVersion::new(0))
                .unwrap();
            for index in 0..50 {
                writes = writes
                    .append(TransferEvent::Recorded {
                        stream_id: stream.clone(),
                        label: if dynamic && stream == &command.source_stream && index == 49 {
                            "related:original".into()
                        } else {
                            stream.to_string()
                        },
                    })
                    .unwrap();
            }
            let _ = store.append_events(writes).await.unwrap();
        }
        let _ = execute(&store, command.clone(), RetryPolicy::new())
            .await
            .unwrap();
        let mut stored = store
            .load_command_state_snapshot(id.clone())
            .await
            .unwrap()
            .unwrap();
        let obsolete = serde_json::json!({"secret-state": true});
        match case {
            "versions" => {
                // State already includes the 50th event: trusting 49 would fold it twice.
                let _ = stored.replay_checkpoints[0]
                    .stream_versions
                    .insert(command.source_stream.clone(), StreamVersion::new(49));
            }
            "dynamic" => {
                assert_eq!(stored.replay_checkpoints[2].stream_id.as_ref(), "original");
                stored.replay_checkpoints[2].state = obsolete;
            }
            "checkpoint" => stored.replay_checkpoints[1].state = obsolete,
            _ => stored.state = obsolete,
        }
        store
            .save_command_state_snapshot(id.clone(), stored)
            .await
            .unwrap();
        if tail {
            let writes = StreamWrites::new()
                .register_stream(command.source_stream.clone(), StreamVersion::new(50))
                .unwrap()
                .append(TransferEvent::Recorded {
                    stream_id: command.source_stream.clone(),
                    label: if dynamic { "related:new" } else { "tail" }.into(),
                })
                .unwrap();
            let _ = store.append_events(writes).await.unwrap();
        }
        command.applied_events.store(0, Ordering::Relaxed);
        command.observed_state.lock().unwrap().clear();

        // When the same command runs without changing the snapshot key
        let _ = execute(&store, command.clone(), RetryPolicy::new())
            .await
            .expect("rebuild from events");

        // Then it folds both streams in order, warns without logging the state, and repairs the cache
        let count = 100 + usize::from(tail);
        assert_eq!(command.applied_events.swap(0, Ordering::Relaxed), count);
        let state = command.observed_state.lock().unwrap().clone();
        assert_eq!(state.len(), count);
        assert_eq!(state[0], command.source_stream.to_string());
        if dynamic {
            assert_eq!(state[50], "related:new");
            let repaired = store
                .load_command_state_snapshot(id.clone())
                .await
                .unwrap()
                .unwrap();
            let order: Vec<&str> = repaired
                .replay_checkpoints
                .iter()
                .map(|checkpoint| checkpoint.stream_id.as_ref())
                .collect();
            assert_eq!(order, ["source-dynamic", "destination", "original", "new"]);
        } else {
            assert_eq!(state[50], if tail { "tail" } else { "destination" });
        }
        assert_eq!(state[count - 1], "destination");
        let field = format!("snapshot_id={id}");
        logs_assert(|lines| {
            if lines
                .iter()
                .any(|line| line.contains("WARN") && line.contains(&field))
            {
                Ok(())
            } else {
                Err(format!("missing warning for {id}"))
            }
        });
        assert!(!logs_contain("secret-state"));
        let _ = execute(&store, command.clone(), RetryPolicy::new())
            .await
            .unwrap();
        assert_eq!(command.applied_events.load(Ordering::Relaxed), 0);
    }
}
