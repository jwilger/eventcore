use std::num::NonZeroU32;

use eventcore_types::{BackoffMultiplier, MaxConsecutiveFailures, MaxRetryAttempts, StreamId};
use serde::{Deserialize, Serialize};

use super::*;

#[derive(Clone, Deserialize, Serialize)]
struct Recorded(StreamId);

impl Event for Recorded {
    fn stream_id(&self) -> &StreamId {
        &self.0
    }

    fn event_type_name() -> &'static str {
        "recorded"
    }
}

struct Retry;

impl Projector for Retry {
    type Event = Recorded;
    type Context = ();
    type Error = ();

    fn name(&self) -> &str {
        "retry"
    }

    fn apply(&mut self, _: Recorded, _: StreamPosition, _: &mut ()) -> Result<(), ()> {
        Err(())
    }

    fn on_error(&mut self, _: FailureContext<'_, ()>) -> FailureStrategy {
        FailureStrategy::Retry
    }
}

#[test]
fn empty_pages_finish_batches_and_back_off_continuous_runs() {
    for mode in [PollMode::Batch, PollMode::Continuous] {
        let mut pipeline = ProjectionPipeline::new(
            Retry,
            mode,
            PollConfig::default(),
            EventRetryConfig::default(),
        );
        pipeline.phase = ProjectionPhase::AwaitingEvents {
            last_checkpoint: None,
            ctx: (),
            consecutive_failures: 0,
        };
        let step = pipeline.resume(ProjectionEffectResult::EventsRead(Ok(Vec::new())));
        match mode {
            PollMode::Batch => assert!(matches!(step, ProjectionStep::Done(Ok(())))),
            PollMode::Continuous => assert!(
                matches!(step, ProjectionStep::Yield(ProjectionEffect::Sleep { duration }) if duration == Duration::from_secs(1))
            ),
        }
    }
}

// Seed the counter directly rather than performing billions of calls to apply.
fn retry_after(retry_count: u32, base: Duration, factor: f64) -> ProjectionStep {
    let mut pipeline = ProjectionPipeline::new(
        Retry,
        PollMode::Batch,
        PollConfig::default(),
        EventRetryConfig {
            max_retry_attempts: MaxRetryAttempts::new(u32::MAX),
            retry_delay: base,
            retry_backoff_multiplier: BackoffMultiplier::try_new(factor).expect("factor"),
            ..EventRetryConfig::default()
        },
    );
    let event = Recorded(StreamId::try_new("item").expect("stream"));
    pipeline.phase = ProjectionPhase::ProcessingEvents {
        events: vec![Ok((event, StreamPosition::new(uuid::Uuid::now_v7())))],
        event_index: 0,
        retry_count,
        last_checkpoint: None,
        ctx: (),
    };
    pipeline.step()
}

#[test]
fn retry_delay_stays_capped_across_the_signed_boundary() {
    for retries in [i32::MAX as u32, i32::MAX as u32 + 1, u32::MAX - 1] {
        for (base, factor, expected) in [(1, 2.0, 5000), (0, 2.0, 0), (7, 1.0, 7)] {
            let ProjectionStep::Yield(ProjectionEffect::Sleep { duration }) =
                retry_after(retries, Duration::from_millis(base), factor)
            else {
                panic!("expected another retry");
            };
            assert_eq!(duration, Duration::from_millis(expected));
        }
    }
    assert!(matches!(
        retry_after(u32::MAX, Duration::ZERO, 2.0),
        ProjectionStep::Done(Err(ProjectionError::Failed(_)))
    ));
}

#[test]
fn retry_delay_truncates_to_whole_milliseconds_before_capping() {
    let config = EventRetryConfig {
        retry_delay: Duration::from_micros(1_111_900),
        retry_backoff_multiplier: BackoffMultiplier::try_new(1.5).expect("factor"),
        max_retry_delay: Duration::from_micros(1_666_100),
        ..EventRetryConfig::default()
    };
    assert_eq!(config.delay_after(0), Duration::from_millis(1111));
    assert_eq!(config.delay_after(1), Duration::from_millis(1666));
    assert_eq!(config.delay_after(2), config.max_retry_delay);
}

#[test]
#[tracing_test::traced_test]
fn final_failed_poll_reports_the_initial_read_plus_all_retries() {
    let mut pipeline = ProjectionPipeline::new(
        Retry,
        PollMode::Batch,
        PollConfig {
            max_consecutive_poll_failures: MaxConsecutiveFailures::new(NonZeroU32::MAX),
            ..PollConfig::default()
        },
        EventRetryConfig::default(),
    );
    pipeline.phase = ProjectionPhase::AwaitingEvents {
        last_checkpoint: None,
        ctx: (),
        consecutive_failures: u32::MAX,
    };
    let step = pipeline.resume(ProjectionEffectResult::EventsRead(Err("offline".into())));
    assert!(matches!(
        step,
        ProjectionStep::Done(Err(ProjectionError::Failed(_)))
    ));
    assert!(logs_contain("consecutive_failures=4294967296"));
}
