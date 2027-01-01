use super::*;
use eventcore_memory::InMemoryEventStore;
use eventcore_types::StreamVersion;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PassthroughEvent {
    stream_id: StreamId,
}

impl Event for PassthroughEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "PassthroughEvent"
    }
}

#[test]
fn failure_probability_rejects_non_finite_values() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(
            matches!(
                FailureProbability::try_new(value),
                Err(FailureProbabilityError::FiniteViolated)
            ),
            "{value}"
        );
    }
}

#[test]
fn version_conflict_probability_rejects_non_finite_values() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(
            matches!(
                VersionConflictProbability::try_new(value),
                Err(VersionConflictProbabilityError::FiniteViolated)
            ),
            "{value}"
        );
    }
}

#[test]
fn probability_setters_clamp_to_unit_interval_and_reset_nan_to_zero() {
    for (input, expected) in [
        (f32::NEG_INFINITY, 0.0),
        (-0.25, 0.0),
        (0.25, 0.25),
        (1.25, 1.0),
        (f32::INFINITY, 1.0),
        (f32::NAN, 0.0),
    ] {
        let config = ChaosConfig::deterministic()
            .with_failure_probability(1.0)
            .with_version_conflict_probability(1.0)
            .with_failure_probability(input)
            .with_version_conflict_probability(input);

        assert_eq!(config.failure_probability.into_inner(), expected, "{input}");
        assert_eq!(
            config.version_conflict_probability.into_inner(),
            expected,
            "{input}"
        );
    }
}

#[test]
fn deterministic_config_sets_seed() {
    let default_is_none = ChaosConfig::default().deterministic_seed.is_none();
    let deterministic_is_some = ChaosConfig::deterministic().deterministic_seed.is_some();

    assert!(default_is_none && deterministic_is_some);
}

#[tokio::test]
async fn zero_probability_passthrough_allows_normal_operations() {
    assert_passthrough(ChaosConfig::default()).await;
}

#[tokio::test]
async fn nan_probabilities_allow_appends_and_reads_without_panicking() {
    let config = ChaosConfig::deterministic()
        .with_failure_probability(f32::NAN)
        .with_version_conflict_probability(f32::NAN);
    assert_passthrough(config).await;
}

async fn assert_passthrough(config: ChaosConfig) {
    let stream_id = StreamId::try_new("zero-probability-stream").expect("valid stream id");
    let append_writes = StreamWrites::new()
        .register_stream(stream_id.clone(), StreamVersion::new(0))
        .and_then(|writes| {
            writes.append(PassthroughEvent {
                stream_id: stream_id.clone(),
            })
        })
        .expect("writes builder should succeed");

    let base_store = InMemoryEventStore::new();
    let chaos_store = base_store.with_chaos(config);
    let append_result = chaos_store.append_events(append_writes).await;
    let read_result = chaos_store.read_stream::<PassthroughEvent>(stream_id).await;

    assert!(append_result.is_ok() && read_result.is_ok());
}

#[test]
fn deterministic_half_probability_does_not_inject_immediately() {
    let chaos_store = ChaosEventStore::new(
        InMemoryEventStore::new(),
        ChaosConfig::deterministic().with_failure_probability(0.5),
    );

    assert!(!chaos_store.should_inject(FailureProbability::try_new(0.5).expect("0.5 is valid")));
}
