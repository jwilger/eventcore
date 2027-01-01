//! The polling projection runner.
//!
//! [`run_projection`] feeds stored events to a
//! [`Projector`], [`ProjectionConfig`] holds its
//! settings, and [`ProjectionError`] is what it returns when a run ends in
//! failure. The crate root re-exports all three. The private
//! `ProjectionRunner` connects the pure state machine in
//! `projection_pipeline` to the backend traits.

use eventcore_types::{
    BackoffMultiplier, CheckpointStore, Event, EventReader, MaxConsecutiveFailures,
    MaxRetryAttempts, Projector, StreamPosition,
};
use std::time::Duration;

/// Polling settings of a projection run, taken from [`ProjectionConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PollConfig {
    /// Sleep after a page that contained events. Continuous mode only.
    pub(crate) poll_interval: Duration,
    /// Sleep after an empty page. Used in place of `poll_interval`, not added
    /// to it. Continuous mode only.
    pub(crate) empty_poll_backoff: Duration,
    /// Sleep after a failed read, before the read is tried again.
    pub(crate) poll_failure_backoff: Duration,
    /// Failed reads in a row that are tolerated. The next one ends the run.
    pub(crate) max_consecutive_poll_failures: MaxConsecutiveFailures,
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(100),
            empty_poll_backoff: Duration::from_millis(50),
            poll_failure_backoff: Duration::from_millis(100),
            max_consecutive_poll_failures: MaxConsecutiveFailures::new(
                std::num::NonZeroU32::new(5).expect("5 is non-zero"),
            ),
        }
    }
}

/// How an event is retried after the projector answers
/// [`FailureStrategy::Retry`](eventcore_types::FailureStrategy::Retry), taken
/// from [`ProjectionConfig`].
///
/// The projector decides whether to retry. These settings decide how often
/// and how long to wait.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EventRetryConfig {
    /// Retries allowed for one event before the run fails.
    pub(crate) max_retry_attempts: MaxRetryAttempts,
    /// Delay before the first retry.
    pub(crate) retry_delay: Duration,
    /// Factor applied to the delay for each further retry.
    pub(crate) retry_backoff_multiplier: BackoffMultiplier,
    /// Upper bound on every retry delay.
    pub(crate) max_retry_delay: Duration,
}

impl Default for EventRetryConfig {
    fn default() -> Self {
        Self {
            max_retry_attempts: MaxRetryAttempts::new(3),
            retry_delay: Duration::from_millis(100),
            retry_backoff_multiplier: BackoffMultiplier::try_new(2.0)
                .expect("2.0 is a valid BackoffMultiplier value"),
            max_retry_delay: Duration::from_secs(5),
        }
    }
}

/// Whether a run ends on an empty page or keeps polling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PollMode {
    /// Drain pages until a read returns no selected events.
    Batch,
    /// Keep polling until an error ends the run.
    Continuous,
}

/// Drives a `ProjectionPipeline` for one projector, dispatching the effects it
/// yields to an event reader and an optional checkpoint store.
///
/// [`run_projection`] is the public entry point. It acquires leadership and
/// then builds and runs one of these.
pub(crate) struct ProjectionRunner<E, R, P, C>
where
    E: Event,
    R: EventReader,
    P: Projector<Event = E>,
    C: CheckpointStore,
{
    projector: P,
    store: R,
    checkpoint_store: Option<C>,
    poll_mode: PollMode,
    poll_config: PollConfig,
    event_retry_config: EventRetryConfig,
    _event: std::marker::PhantomData<E>,
}

/// A checkpoint store that loads nothing and saves nothing.
///
/// It is the type parameter of a runner built without a checkpoint store.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NoCheckpointStore;

/// The error type of [`NoCheckpointStore`], which never returns it.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("no checkpoint store configured")]
pub(crate) struct NoCheckpointError;

impl CheckpointStore for NoCheckpointStore {
    type Error = NoCheckpointError;

    async fn load(&self, _name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        Ok(None)
    }

    async fn save(&self, _name: &str, _position: StreamPosition) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl<P, R> ProjectionRunner<P::Event, R, P, NoCheckpointStore>
where
    P: Projector,
    P::Event: Event + Clone,
    P::Context: Default,
    R: EventReader,
{
    /// Creates a batch-mode runner with default settings and no checkpoint
    /// store.
    pub(crate) fn new(projector: P, store: R) -> Self {
        Self {
            projector,
            store,
            checkpoint_store: None,
            poll_mode: PollMode::Batch,
            poll_config: PollConfig::default(),
            event_retry_config: EventRetryConfig::default(),
            _event: std::marker::PhantomData,
        }
    }

    /// Adds a checkpoint store, so the run resumes after the stored position
    /// and saves a position after each event.
    pub(crate) fn with_checkpoint_store<C: CheckpointStore>(
        self,
        checkpoint_store: C,
    ) -> ProjectionRunner<P::Event, R, P, C> {
        ProjectionRunner {
            projector: self.projector,
            store: self.store,
            checkpoint_store: Some(checkpoint_store),
            poll_mode: self.poll_mode,
            poll_config: self.poll_config,
            event_retry_config: self.event_retry_config,
            _event: std::marker::PhantomData,
        }
    }
}

impl<E, R, P, C> ProjectionRunner<E, R, P, C>
where
    E: Event + Clone,
    R: EventReader,
    P: Projector<Event = E>,
    P::Context: Default,
    C: CheckpointStore,
{
    /// Sets whether the run ends on an empty page or keeps polling.
    pub(crate) fn with_poll_mode(mut self, mode: PollMode) -> Self {
        self.poll_mode = mode;
        self
    }

    /// Sets the polling delays and the tolerance for failed reads.
    pub(crate) fn with_poll_config(mut self, config: PollConfig) -> Self {
        self.poll_config = config;
        self
    }

    /// Sets how an event is retried after the projector answers `Retry`.
    pub(crate) fn with_event_retry_config(mut self, config: EventRetryConfig) -> Self {
        self.event_retry_config = config;
        self
    }

    /// Runs the projection until the pipeline finishes.
    ///
    /// The pipeline yields effects (load or save a checkpoint, read a page,
    /// sleep) and this loop performs them. [`run_projection`] documents the
    /// behavior and the errors.
    pub(crate) async fn run(self) -> Result<(), ProjectionError>
    where
        P::Error: std::fmt::Debug,
        R::Error: std::fmt::Display,
    {
        use crate::projection_pipeline::{
            ProjectionEffect, ProjectionEffectResult, ProjectionPipeline, ProjectionStep,
        };

        let mut pipeline = ProjectionPipeline::new(
            self.projector,
            self.poll_mode,
            self.poll_config,
            self.event_retry_config,
        );
        let mut step = pipeline.step();

        loop {
            match step {
                ProjectionStep::Done(result) => return result,
                ProjectionStep::Yield(ProjectionEffect::LoadCheckpoint { name }) => {
                    let result = match &self.checkpoint_store {
                        Some(cs) => cs.load(&name).await.map_err(|e| e.to_string()),
                        None => Ok(None),
                    };
                    step = pipeline.resume(ProjectionEffectResult::CheckpointLoaded(result));
                }
                ProjectionStep::Yield(ProjectionEffect::ReadEvents { filter, page }) => {
                    let result = self
                        .store
                        .read_event_results(filter, page)
                        .await
                        .map_err(|e| e.to_string());
                    step = pipeline.resume(ProjectionEffectResult::EventsRead(result));
                }
                ProjectionStep::Yield(ProjectionEffect::SaveCheckpoint { name, position }) => {
                    let result = match &self.checkpoint_store {
                        Some(cs) => cs.save(&name, position).await.map_err(|e| e.to_string()),
                        None => Ok(()),
                    };
                    step = pipeline.resume(ProjectionEffectResult::CheckpointSaved(result));
                }
                ProjectionStep::Yield(ProjectionEffect::Sleep { duration }) => {
                    tokio::time::sleep(duration).await;
                    step = pipeline.resume(ProjectionEffectResult::Slept);
                }
            }
        }
    }
}

/// Why a call to [`run_projection`] ended in failure.
///
/// Both variants carry a message for a person to read. Neither carries a
/// structured cause, so a caller that must tell causes apart has only the
/// variant and the message text.
#[derive(thiserror::Error, Debug)]
pub enum ProjectionError {
    /// The run stopped after leadership was acquired.
    ///
    /// The message identifies the cause:
    ///
    /// - `projector apply failed`: the projector answered
    ///   [`FailureStrategy::Fatal`](eventcore_types::FailureStrategy::Fatal)
    ///   for a failed event.
    /// - `projector apply failed after max retries`: the projector kept
    ///   answering
    ///   [`FailureStrategy::Retry`](eventcore_types::FailureStrategy::Retry)
    ///   until [`ProjectionConfig::event_retry_max_attempts`] retries had
    ///   been made.
    /// - `failed to load checkpoint for projector '<name>': <error>`: the
    ///   checkpoint could not be read at the start of the run. No event was
    ///   read or applied.
    /// - `failed to read events after max retries: <error>`: reading a page
    ///   failed more times in a row than
    ///   [`ProjectionConfig::max_consecutive_poll_failures`] allows.
    ///
    /// - `cannot decode`: the projector did not opt to skip a selected row.
    ///   The message identifies the projector, stream, event type and position.
    /// - `failed to save checkpoint`: retries were exhausted for a position
    ///   after applying or explicitly skipping the event.
    ///
    /// Both `apply` failures include the projector name, position and `Debug`
    /// error in the message and error log. Keep secrets out of that rendering.
    /// A restart resumes after the last stored checkpoint.
    #[error("projection failed: {0}")]
    Failed(String),

    /// Leadership for the projector's name was not acquired, so nothing was
    /// read or applied.
    ///
    /// Usually another runner with the same name holds the lock, which is
    /// the expected result for a standby instance: exit and let a supervisor
    /// restart the process, or sleep and call [`run_projection`] again. A
    /// lock request that failed for another reason, such as a database
    /// error, is reported as this variant too, with only the message to tell
    /// them apart
    /// ([#94](https://github.com/jwilger/eventcore/issues/94)). Do not treat
    /// it as proof that a leader exists.
    #[error("failed to acquire leadership: {0}")]
    LeadershipError(String),
}

/// Settings for one call to [`run_projection`]: the mode, the polling delays,
/// and how failed reads and failed events are retried.
///
/// Start from [`ProjectionConfig::default`] and chain the setters for what
/// you want to change. The defaults are:
///
/// | Setting | Default |
/// | --- | --- |
/// | Mode | Batch: read until an empty page |
/// | [`poll_interval`](Self::poll_interval) | 100 ms |
/// | [`empty_poll_backoff`](Self::empty_poll_backoff) | 50 ms |
/// | [`poll_failure_backoff`](Self::poll_failure_backoff) | 100 ms |
/// | [`max_consecutive_poll_failures`](Self::max_consecutive_poll_failures) | 5 |
/// | [`event_retry_max_attempts`](Self::event_retry_max_attempts) | 3 |
/// | [`event_retry_delay`](Self::event_retry_delay) | 100 ms |
/// | [`event_retry_backoff_multiplier`](Self::event_retry_backoff_multiplier) | 2.0 |
/// | [`event_retry_max_delay`](Self::event_retry_max_delay) | 5 s |
///
/// The page size of 1,000 events and the selection of events by type name
/// are fixed and cannot be configured.
///
/// Three setters take value types that this crate does not re-export
/// ([#64](https://github.com/jwilger/eventcore/issues/64)), so calling them
/// needs a direct dependency on `eventcore-types`.
///
/// # Examples
///
/// ```
/// use std::num::NonZeroU32;
/// use std::time::Duration;
///
/// use eventcore::ProjectionConfig;
/// use eventcore_types::{MaxConsecutiveFailures, MaxRetryAttempts};
///
/// // Drain all available pages, then return.
/// let batch = ProjectionConfig::default();
///
/// // Follow the store: poll every 250 ms whether or not events arrived,
/// // tolerate ten failed reads in a row, and retry a failing event twice.
/// let follow = ProjectionConfig::default()
///     .continuous()
///     .poll_interval(Duration::from_millis(250))
///     .empty_poll_backoff(Duration::from_millis(250))
///     .max_consecutive_poll_failures(MaxConsecutiveFailures::new(
///         NonZeroU32::new(10).expect("10 is not zero"),
///     ))
///     .event_retry_max_attempts(MaxRetryAttempts::new(2));
/// # let _ = (batch, follow);
/// ```
#[derive(Debug, Clone)]
pub struct ProjectionConfig {
    continuous: bool,
    poll_interval: Duration,
    empty_poll_backoff: Duration,
    poll_failure_backoff: Duration,
    max_consecutive_poll_failures: MaxConsecutiveFailures,
    event_retry_max_attempts: MaxRetryAttempts,
    event_retry_delay: Duration,
    event_retry_backoff_multiplier: BackoffMultiplier,
    event_retry_max_delay: Duration,
}

impl Default for ProjectionConfig {
    fn default() -> Self {
        let poll_defaults = PollConfig::default();
        let retry_defaults = EventRetryConfig::default();
        Self {
            continuous: false,
            poll_interval: poll_defaults.poll_interval,
            empty_poll_backoff: poll_defaults.empty_poll_backoff,
            poll_failure_backoff: poll_defaults.poll_failure_backoff,
            max_consecutive_poll_failures: poll_defaults.max_consecutive_poll_failures,
            event_retry_max_attempts: retry_defaults.max_retry_attempts,
            event_retry_delay: retry_defaults.retry_delay,
            event_retry_backoff_multiplier: retry_defaults.retry_backoff_multiplier,
            event_retry_max_delay: retry_defaults.max_retry_delay,
        }
    }
}

impl ProjectionConfig {
    /// Selects continuous mode, in which [`run_projection`] keeps polling for
    /// new events and returns only when an error ends the run.
    ///
    /// The default is batch mode, which reads pages of up to 1,000 events
    /// until a page is empty. There is no setter that selects batch mode again.
    pub fn continuous(mut self) -> Self {
        self.continuous = true;
        self
    }

    /// Sets how long a continuous run sleeps after a page that contained
    /// events. The default is 100 ms.
    ///
    /// The sleep happens even when the page was full, so a continuous run
    /// applies at most 1,000 events per interval plus the time `apply`
    /// takes. Lower it, to zero if need be, when rebuilding a large read
    /// model. Batch mode does not use it.
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Sets how long a continuous run sleeps after a page that contained no
    /// events. The default is 50 ms.
    ///
    /// This delay is used in place of [`poll_interval`](Self::poll_interval)
    /// and is not added to it, so with the defaults an idle projector polls
    /// twice as often as a busy one
    /// ([#96](https://github.com/jwilger/eventcore/issues/96)). Set both
    /// values deliberately. Batch mode does not use it.
    pub fn empty_poll_backoff(mut self, backoff: Duration) -> Self {
        self.empty_poll_backoff = backoff;
        self
    }

    /// Sets the wait before retrying a page read or checkpoint save.
    /// The default is 100 ms.
    ///
    /// The delay is the same for every failure in a row; it does not grow.
    /// It applies in both modes.
    pub fn poll_failure_backoff(mut self, backoff: Duration) -> Self {
        self.poll_failure_backoff = backoff;
        self
    }

    /// Sets the retry limit for a page read or checkpoint save. The default is 5.
    ///
    /// The run ends with [`ProjectionError::Failed`] on the next consecutive
    /// failure: with 5, on the sixth. Each operation gets its own budget.
    /// Retrying a save does not call `apply` again.
    ///
    /// The argument type is
    /// [`eventcore_types::MaxConsecutiveFailures`].
    pub fn max_consecutive_poll_failures(mut self, max: MaxConsecutiveFailures) -> Self {
        self.max_consecutive_poll_failures = max;
        self
    }

    /// Sets how many times one event is retried when the projector answers
    /// [`FailureStrategy::Retry`](eventcore_types::FailureStrategy::Retry).
    /// The default is 3.
    ///
    /// If the projector answers `Retry` again after the last retry, the run
    /// ends with [`ProjectionError::Failed`]. The argument type,
    /// [`eventcore_types::MaxRetryAttempts`], describes how retries are
    /// counted.
    pub fn event_retry_max_attempts(mut self, max: MaxRetryAttempts) -> Self {
        self.event_retry_max_attempts = max;
        self
    }

    /// Sets the delay before the first retry of a failed event. The default
    /// is 100 ms.
    ///
    /// The delay before retry *n*, counting from 1, is this value multiplied
    /// by the [backoff multiplier](Self::event_retry_backoff_multiplier)
    /// raised to *n* − 1, truncated to whole milliseconds and limited by
    /// [`event_retry_max_delay`](Self::event_retry_max_delay). There is no
    /// jitter.
    pub fn event_retry_delay(mut self, delay: Duration) -> Self {
        self.event_retry_delay = delay;
        self
    }

    /// Sets the factor by which the retry delay grows with each further
    /// retry of the same event. The default is 2.0, which with the other
    /// defaults gives delays of 100, 200 and 400 ms.
    ///
    /// The argument type, [`eventcore_types::BackoffMultiplier`], accepts
    /// 1.0 or more, and 1.0 keeps the delay constant. It also accepts NaN
    /// ([#116](https://github.com/jwilger/eventcore/issues/116)), which
    /// removes the wait from every retry after the first.
    pub fn event_retry_backoff_multiplier(mut self, multiplier: BackoffMultiplier) -> Self {
        self.event_retry_backoff_multiplier = multiplier;
        self
    }

    /// Sets the upper bound on the delay before any retry of a failed event.
    /// The default is 5 seconds.
    pub fn event_retry_max_delay(mut self, max_delay: Duration) -> Self {
        self.event_retry_max_delay = max_delay;
        self
    }

    fn to_poll_config(&self) -> PollConfig {
        PollConfig {
            poll_interval: self.poll_interval,
            empty_poll_backoff: self.empty_poll_backoff,
            poll_failure_backoff: self.poll_failure_backoff,
            max_consecutive_poll_failures: self.max_consecutive_poll_failures,
        }
    }

    fn to_event_retry_config(&self) -> EventRetryConfig {
        EventRetryConfig {
            max_retry_attempts: self.event_retry_max_attempts,
            retry_delay: self.event_retry_delay,
            retry_backoff_multiplier: self.event_retry_backoff_multiplier,
            max_retry_delay: self.event_retry_max_delay,
        }
    }

    fn to_poll_mode(&self) -> PollMode {
        if self.continuous {
            PollMode::Continuous
        } else {
            PollMode::Batch
        }
    }
}

/// Feeds stored events to a projector, in position order, resuming from the
/// projector's checkpoint.
///
/// A projector builds a read model from events that commands have recorded.
/// **Deprecated on PostgreSQL only.** This runner can permanently miss events
/// there. Use `eventcore::postgres::projections::run_transactional_projection`
/// and [replay into an empty read model](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md#move-from-run_projection).
/// A PostgreSQL UUID checkpoint cannot be converted safely.
///
/// This polling runner takes the projector by value and borrows a backend that can read events
/// across streams ([`EventReader`]), store checkpoints ([`CheckpointStore`])
/// and grant leadership
/// ([`ProjectorCoordinator`](eventcore_types::ProjectorCoordinator)). The
/// in-memory, SQLite and PostgreSQL stores each provide all three, so the
/// store itself is the backend. The filesystem backend splits them across
/// three types, which an application wraps in one struct that forwards to
/// each. Because the projector is consumed and must be
/// `'static`, keep the read model somewhere the rest of the application can
/// reach: behind a shared handle, or in a database.
///
/// # One run
///
/// 1. **Acquire leadership.** The backend is asked for the lock named by
///    [`Projector::name`]. If it is not granted, the function returns
///    [`ProjectionError::LeadershipError`] at once; it does not wait. The
///    lock is held until the function returns or its future is dropped, so
///    at most one runner per name applies events at a time. How far the lock
///    reaches (one store value, one machine, or every process on a database)
///    depends on the backend.
/// 2. **Load the checkpoint** stored under the projector's name. With no
///    checkpoint the run starts before the first event. The projector's
///    `Context` is created with `Default::default()` here and the same value
///    is passed to every `apply` call of the run.
/// 3. **Read a page** of at most 1,000 events that come after the
///    checkpoint.
/// 4. **Apply the page.** Each event is passed to [`Projector::apply`] with
///    its position, one at a time and in increasing position. After each
///    successful `apply` the event's position is saved as the new
///    checkpoint.
/// 5. **Finish or poll again**, depending on the mode. After acquiring
///    leadership the runner awaits [`release`](eventcore_types::ProjectorCoordinator::release) before
///    returning success or failure. A release error is logged as a warning
///    and does not change the outcome.
///
/// # Batch and continuous mode
///
/// In batch mode, the default, the runner immediately reads the next page
/// after each nonempty page. It returns `Ok(())` on the first empty page.
/// This is not a snapshot: events appended during the run may be included,
/// and sustained writes can keep the run busy indefinitely.
///
/// In continuous mode, selected with [`ProjectionConfig::continuous`], step 5
/// sleeps and returns to step 3. The sleep is
/// [`poll_interval`](ProjectionConfig::poll_interval) after a page that
/// contained events and
/// [`empty_poll_backoff`](ProjectionConfig::empty_poll_backoff) after an
/// empty one. A continuous run never returns `Ok`. It ends only with an
/// error, and it has no shutdown signal: to stop one, drop or abort its
/// future, which drops the guard. A remote store may need time to notice
/// the disconnect and release leadership. An event whose `apply` had returned
/// when the future was dropped may be applied again by the next run.
///
/// # Which events are delivered
///
/// The projector receives events from every stream under the current and
/// [previous routing names](eventcore_types::Event::PREVIOUS_EVENT_TYPE_NAMES)
/// of `P::Event`. Ignore unwanted streams in `apply`. Keep `event_type_name`
/// stable. If it already changed, declare the old names and rebuild affected
/// models from the beginning: existing checkpoints do not rewind.
///
/// The shipped stores report a selected row that cannot decode into
/// `P::Event` to [`Projector::on_decode_error`]. By default the run fails
/// before advancing past it. Only return [`DecodeFailureStrategy::Skip`](eventcore_types::DecodeFailureStrategy::Skip)
/// if the model is correct without that event. The runner warns and saves
/// its position, so even an entire page of skips makes progress.
///
/// PostgreSQL orders by writer-generated UUID, not commit order. Overlapping
/// appends to disjoint streams can put a new event behind the checkpoint.
/// With clock skew, even sequential appends to one stream can do this.
/// This runner never reads the missed event
/// ([#67](https://github.com/jwilger/eventcore/issues/67)). It warns once at
/// startup with `PostgresEventStore`; it does not detect individual omissions.
///
/// # Checkpoints and at-least-once delivery
///
/// The checkpoint is saved after every event, as a separate operation from
/// `apply`. With a reader that meets the [`EventReader`] ordering contract
/// (not the legacy PostgreSQL reader), delivery is at least once: an event is
/// passed to `apply` until `apply` succeeds for it, and it can be applied
/// again when the process stops between `apply` and the save. Write `apply`
/// so that applying an event twice leaves the read model as it was after the
/// first time.
///
/// If saving fails after an apply or skip, the runner retries only the save
/// at that position, using the same delay and retry limit as for page reads.
/// It never processes a later event until the save succeeds. Exhaustion
/// ends the run; the next run may see the same event again.
///
/// The checkpoint and the read model must share a lifetime. A projector
/// whose read model was lost but whose checkpoint survived resumes after the
/// checkpoint and never sees the earlier events. No API resets a checkpoint
/// ([#74](https://github.com/jwilger/eventcore/issues/74)); to rebuild a
/// read model, run a projector with a new name against an empty one.
///
/// # When `apply` fails
///
/// The runner calls [`Projector::on_error`] with the error, the event's
/// position and a retry count that is 0 on the first failure of that event.
/// The [`FailureStrategy`](eventcore_types::FailureStrategy) it returns
/// decides what happens:
///
/// - `Fatal`, the default, ends the run with [`ProjectionError::Failed`].
///   The checkpoint stays before the event, so every later run meets it
///   again first.
/// - `Skip` logs a warning, saves the event's position as the checkpoint and
///   moves on. The event is never applied.
/// - `Retry` sleeps and calls `apply` again with the same event. The delays
///   are set by the `event_retry_*` settings of [`ProjectionConfig`]: 100,
///   200 and 400 ms by default. `on_error` is asked again after every
///   failure, with the retry count increased, and may change its answer. If
///   it still answers `Retry` once
///   [`event_retry_max_attempts`](ProjectionConfig::event_retry_max_attempts)
///   retries have been made, the run ends with [`ProjectionError::Failed`].
///   Nothing behind the event is processed while it is retried.
///
/// # Errors
///
/// Returns [`ProjectionError::LeadershipError`] when leadership was not
/// acquired. Nothing was read or applied. The cause is usually another
/// runner with the same name, but any failure of the lock request is
/// reported the same way
/// ([#94](https://github.com/jwilger/eventcore/issues/94)).
///
/// Returns [`ProjectionError::Failed`] when:
///
/// - the checkpoint could not be loaded;
/// - reading a page failed more times in a row than
///   [`max_consecutive_poll_failures`](ProjectionConfig::max_consecutive_poll_failures)
///   allows (each failed read is logged as a warning and retried after
///   [`poll_failure_backoff`](ProjectionConfig::poll_failure_backoff), in
///   both modes);
/// - saving the checkpoint exceeded the same retry limit;
/// - the projector did not opt to skip an undecodable row;
/// - the projector answered `Fatal` for a failed event;
/// - the projector answered `Retry` after the last permitted retry.
///
/// [`ProjectionError::Failed`] describes the diagnostics for each cause.
///
/// # Examples
///
/// A catalog of titles, built from the `CopyAcquired` events of every copy:
///
/// ```
/// use std::convert::Infallible;
/// use std::sync::{Arc, Mutex};
///
/// use eventcore::{ProjectionConfig, Projector, StreamPosition, run_projection};
/// use eventcore_memory::InMemoryEventStore;
/// # use eventcore::{
/// #     Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, execute,
/// # };
/// # use serde::{Deserialize, Serialize};
/// #
/// # #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// # struct CopyAcquired {
/// #     copy: StreamId,
/// #     title: String,
/// # }
/// #
/// # impl Event for CopyAcquired {
/// #     fn stream_id(&self) -> &StreamId {
/// #         &self.copy
/// #     }
/// #     fn event_type_name() -> &'static str {
/// #         "CopyAcquired"
/// #     }
/// # }
/// #
/// # #[derive(Command)]
/// # struct AcquireCopy {
/// #     #[stream]
/// #     copy: StreamId,
/// #     title: String,
/// # }
/// #
/// # impl CommandLogic for AcquireCopy {
/// #     type Event = CopyAcquired;
/// #     type State = ();
/// #     fn apply(&self, state: (), _event: &CopyAcquired) {
/// #         state
/// #     }
/// #     fn handle(&self, _state: ()) -> Result<NewEvents<CopyAcquired>, CommandError> {
/// #         Ok(vec![CopyAcquired {
/// #             copy: self.copy.clone(),
/// #             title: self.title.clone(),
/// #         }]
/// #         .into())
/// #     }
/// # }
///
/// struct Catalog {
///     titles: Arc<Mutex<Vec<String>>>,
/// }
///
/// impl Projector for Catalog {
///     type Event = CopyAcquired;
///     type Error = Infallible;
///     type Context = ();
///
///     fn apply(
///         &mut self,
///         event: CopyAcquired,
///         _position: StreamPosition,
///         _ctx: &mut (),
///     ) -> Result<(), Infallible> {
///         self.titles.lock().expect("catalog lock").push(event.title);
///         Ok(())
///     }
///
///     fn name(&self) -> &str {
///         "catalog"
///     }
/// }
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let store = InMemoryEventStore::new();
/// # for (id, title) in [("copy-7", "Dune"), ("copy-8", "Emma")] {
/// #     let command = AcquireCopy {
/// #         copy: StreamId::try_new(id).expect("valid stream id"),
/// #         title: title.to_owned(),
/// #     };
/// #     execute(&store, command, RetryPolicy::new()).await?;
/// # }
/// // Two copies have been acquired: "Dune" and then "Emma".
/// let titles = Arc::new(Mutex::new(Vec::new()));
/// let catalog = Catalog {
///     titles: Arc::clone(&titles),
/// };
///
/// // Batch mode drains all available pages.
/// run_projection(catalog, &store, ProjectionConfig::default()).await?;
/// assert_eq!(*titles.lock().expect("catalog lock"), ["Dune", "Emma"]);
///
/// // A second run resumes after the checkpoint and finds nothing new.
/// let again = Catalog {
///     titles: Arc::clone(&titles),
/// };
/// run_projection(again, &store, ProjectionConfig::default()).await?;
/// assert_eq!(titles.lock().expect("catalog lock").len(), 2);
/// # Ok(())
/// # }
/// ```
///
/// The guide chapter [Projections] explains the guarantees at length, and
/// [Run projections in production] covers deployment, shutdown and rebuilds.
///
/// [Projections]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/projections.md
/// [Run projections in production]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/projections-in-production.md
pub async fn run_projection<P, B>(
    projector: P,
    backend: &B,
    config: ProjectionConfig,
) -> Result<(), ProjectionError>
where
    P: Projector,
    P::Event: Event + Clone,
    P::Context: Default,
    P::Error: std::fmt::Debug,
    B: EventReader + CheckpointStore + eventcore_types::ProjectorCoordinator,
    <B as EventReader>::Error: std::fmt::Display,
{
    if let Some(warning) = B::PROJECTION_DEPRECATION {
        tracing::warn!(projector = projector.name(), "{warning}");
    }

    // Acquire leadership for this projector
    let guard = backend
        .try_acquire(projector.name())
        .await
        .map_err(|e| ProjectionError::LeadershipError(e.to_string()))?;

    // Build and run the projection using the internal ProjectionRunner
    let runner = ProjectionRunner::new(projector, backend)
        .with_checkpoint_store(backend)
        .with_poll_mode(config.to_poll_mode())
        .with_poll_config(config.to_poll_config())
        .with_event_retry_config(config.to_event_retry_config());

    let outcome = runner.run().await;
    if let Err(error) = backend.release(guard).await {
        tracing::warn!(error = %error, "failed to release projection leadership");
    }
    outcome
}
