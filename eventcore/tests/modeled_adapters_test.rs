#![cfg(feature = "experimental-modeling")]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use eventcore::{
    CommandError, CommandLogic, CommandStateSnapshotId, Event, EventStore, FailureContext,
    FailureStrategy, ModelCommand, ModelEffect, ModelEvent, ModelState, Projector, RetryCount,
    RetryPolicy, StreamId, StreamIdentity, StreamPosition, StreamVersion, StreamWrites, execute,
    model::{
        CheckedProjectionError, ModelCommandLogic, ModelProjection, Modeled, ModeledEvents,
        ProjectionAction, ProjectionSink, checked_projection,
    },
};
use eventcore_memory::InMemoryEventStore;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, ModelEvent)]
struct Posted {
    #[model(assumption = "ledger")]
    account: StreamId,
}

impl Event for Posted {
    fn stream_id(&self) -> &StreamId {
        &self.account
    }
    fn event_type_name() -> &'static str {
        "modeled.posted"
    }
}

#[derive(Clone, Debug, PartialEq, Eq, StreamIdentity)]
struct Account(StreamId);

#[derive(ModelState)]
struct Balance {
    #[model(default)]
    total: u64,
}

fn increment(total: &u64) -> u64 {
    total + 1
}

eventcore::mapping! { Increment: previous(Balance.total) => Balance.total using increment; }

#[derive(ModelCommand)]
struct CheckBalance {
    #[stream]
    #[model(assumption = "ledger")]
    account: Account,
    #[model(assumption = "observer")]
    folds: Arc<AtomicUsize>,
    #[model(assumption = "ledger")]
    expected: u64,
}

impl ModelCommandLogic for CheckBalance {
    type Event = Posted;
    type State = Balance;

    fn evolve(&self, state: Modeled<Balance>, _event: &Posted) -> Modeled<Balance> {
        let _ = self.folds.fetch_add(1, Ordering::Relaxed);
        Balance::model_builder()
            .total(Increment::apply(state.as_ref()))
            .build()
    }

    fn decide(&self, state: Modeled<Balance>) -> Result<ModeledEvents<Posted>, CommandError> {
        assert_eq!(state.as_ref().total, self.expected);
        if self.expected == 0 {
            let mut events = ModeledEvents::none("superseded reason");
            events.push(
                Posted::model_builder()
                    .account(self.account.0.clone())
                    .build(),
            );
            return Ok(events);
        }
        Ok(ModeledEvents::none("balance already confirmed"))
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        Some(CommandStateSnapshotId::try_new(format!("balance-v1:{}", self.account.0)).unwrap())
    }

    fn serialize_command_state_snapshot(&self, state: &Balance) -> Result<Value, CommandError> {
        Ok(Value::from(state.total))
    }

    fn deserialize_command_state_snapshot(&self, state: Value) -> Result<Balance, CommandError> {
        Ok(Balance {
            total: state
                .as_u64()
                .ok_or_else(|| CommandError::ValidationError("bad total".into()))?,
        })
    }
}

fn id() -> StreamId {
    StreamId::try_new("ledger-1").unwrap()
}

#[tokio::test]
#[tracing_test::traced_test]
async fn modeled_commands_restore_a_snapshot_and_trace_the_final_empty_decision() {
    // Given a command whose stream is large enough to snapshot.
    let store = InMemoryEventStore::new();
    let seed = |version, count| {
        (0..count).fold(
            StreamWrites::new()
                .register_stream(id(), StreamVersion::new(version))
                .unwrap(),
            |writes, _| writes.append(Posted { account: id() }).unwrap(),
        )
    };
    let _ = store.append_events(seed(0, 100)).await.unwrap();
    let folds = Arc::new(AtomicUsize::new(0));
    let command = |expected| {
        CheckBalance::model_builder()
            .account(Account(id()))
            .expected(expected)
            .folds(Arc::clone(&folds))
            .build()
    };
    let _ = execute(&store, command(100), RetryPolicy::new())
        .await
        .unwrap();
    assert_eq!(folds.load(Ordering::Relaxed), 100);
    // When a new event arrives and the same command runs again.
    let _ = store.append_events(seed(100, 1)).await.unwrap();
    let _ = execute(&store, command(101), RetryPolicy::new())
        .await
        .unwrap();
    // Then only the tail is folded, and an empty decision is visible per attempt.
    assert_eq!(folds.load(Ordering::Relaxed), 101);
    logs_assert(|lines| {
        match lines
            .iter()
            .filter(|line| {
                line.contains("balance already confirmed") && line.contains("CheckBalance")
            })
            .count()
        {
            2 => Ok(()),
            count => Err(format!("expected two no-op decisions, found {count}")),
        }
    });
    // But adding a real event to a formerly empty decision cancels its reason.
    let events = command(0).handle(Default::default()).unwrap();
    assert_eq!(Vec::from(events).len(), 1);
    assert!(!logs_contain("superseded reason"));
}

#[derive(ModelEffect)]
enum Update {
    Add,
}

struct Ledger;
impl ModelProjection for Ledger {
    type Event = Posted;
    type Effect = Update;
    type Error = &'static str;
    fn name(&self) -> &str {
        "ledger"
    }
    fn project(
        &mut self,
        event: Posted,
        _: StreamPosition,
    ) -> Result<ProjectionAction<Update>, Self::Error> {
        if event.account == id() {
            return Ok(ProjectionAction::Apply(Update::model_variant_add()));
        }
        Err("unneeded")
    }
    fn on_error<S>(
        &mut self,
        ctx: FailureContext<'_, CheckedProjectionError<Self::Error, S>>,
    ) -> FailureStrategy {
        match ctx.error {
            CheckedProjectionError::Projection("unneeded") => FailureStrategy::Skip,
            CheckedProjectionError::Sink(_) if ctx.retry_count == RetryCount::new(0) => {
                FailureStrategy::Retry
            }
            _ => FailureStrategy::Fatal,
        }
    }
}

struct Sink;
impl ProjectionSink<Update> for Sink {
    type Error = u8;
    fn apply(&mut self, _: Update, _: StreamPosition) -> Result<(), u8> {
        Err(5)
    }
}

#[test]
fn a_modeled_projector_without_a_policy_still_stops_on_failure() {
    // Given a projection that has not opted into skipping or retrying.
    struct DefaultPolicy;
    impl ModelProjection for DefaultPolicy {
        type Event = Posted;
        type Effect = Update;
        type Error = &'static str;
        fn name(&self) -> &str {
            "default-policy"
        }
        fn project(
            &mut self,
            _: Posted,
            _: StreamPosition,
        ) -> Result<ProjectionAction<Update>, Self::Error> {
            Err("failed")
        }
    }
    let mut projector = checked_projection(DefaultPolicy, Sink);
    let position = StreamPosition::new(uuid::Uuid::now_v7());
    // When the projection fails.
    let error = projector
        .apply(Posted { account: id() }, position, &mut ())
        .unwrap_err();
    // Then the original fatal default is preserved.
    assert!(matches!(
        projector.on_error(FailureContext {
            error: &error,
            position,
            retry_count: RetryCount::new(0),
        }),
        FailureStrategy::Fatal
    ));
}

#[test]
fn modeled_failure_policy_receives_both_error_kinds_and_the_retry_count() {
    // Given a projector with separate policies for a refused event and a failing sink.
    let mut projector = checked_projection(Ledger, Sink);
    let position = StreamPosition::new(uuid::Uuid::now_v7());
    let refused = projector
        .apply(
            Posted {
                account: StreamId::try_new("other").unwrap(),
            },
            position,
            &mut (),
        )
        .unwrap_err();
    let failed_write = projector
        .apply(Posted { account: id() }, position, &mut ())
        .unwrap_err();
    // When the runner supplies the error and its retry count.
    let mut policy = |error, retries| {
        projector.on_error(FailureContext {
            error,
            position,
            retry_count: RetryCount::new(retries),
        })
    };
    // Then the decision is not replaced by an unconditional fatal error.
    assert!(matches!(policy(&refused, 0), FailureStrategy::Skip));
    assert!(matches!(policy(&failed_write, 0), FailureStrategy::Retry));
    assert!(matches!(policy(&failed_write, 1), FailureStrategy::Fatal));
}
