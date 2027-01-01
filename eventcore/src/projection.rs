//! The polling projection runner.
//!
//! [`run_projection`] feeds stored events to a
//! [`Projector`], [`ProjectionConfig`] holds its
//! settings, and [`ProjectionError`] is what it returns when a run ends in
//! failure. The crate root re-exports all three. The private
//! `run_as_leader` connects the pure state machine in
//! `projection_pipeline` to the backend traits.

use eventcore_types::{
    BackoffMultiplier, CheckpointStore, Event, EventReader, MaxConsecutiveFailures,
    MaxRetryAttempts, Projector, ProjectorCoordinator,
};
use std::time::Duration;

/// Polling settings of a projection run, taken from [`ProjectionConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PollConfig {
    /// Sleep after a nonempty short page. Continuous mode only.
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
            empty_poll_backoff: Duration::from_secs(1),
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

/// Keep the guard with the backend that owns both the lock and the checkpoint.
async fn run_as_leader<P, B>(
    projector: P,
    backend: &B,
    guard: &mut B::Guard,
    config: ProjectionConfig,
) -> Result<(), ProjectionError>
where
    P: Projector,
    P::Event: Event + Clone,
    P::Context: Default,
    P::Error: std::fmt::Debug,
    B: EventReader + CheckpointStore + ProjectorCoordinator,
    <B as EventReader>::Error: std::fmt::Display,
{
    use crate::projection_pipeline::{
        ProjectionEffect, ProjectionEffectResult, ProjectionPipeline, ProjectionStep,
    };

    let mut pipeline = ProjectionPipeline::new(
        projector,
        config.to_poll_mode(),
        config.to_poll_config(),
        config.to_event_retry_config(),
    );
    let mut step = pipeline.step();
    loop {
        let result = match step {
            ProjectionStep::Done(result) => return result,
            ProjectionStep::Yield(ProjectionEffect::LoadCheckpoint { name }) => {
                let checkpoint = if config.from_beginning {
                    Ok(None)
                } else {
                    backend.load(&name).await.map_err(|e| e.to_string())
                };
                ProjectionEffectResult::CheckpointLoaded(checkpoint)
            }
            ProjectionStep::Yield(ProjectionEffect::ReadEvents { filter, page }) => {
                ProjectionEffectResult::EventsRead(
                    backend
                        .read_event_results(filter, page)
                        .await
                        .map_err(|e| e.to_string()),
                )
            }
            ProjectionStep::Yield(ProjectionEffect::SaveCheckpoint { name, position }) => {
                let saved = match backend
                    .save_checkpoint_on_session(guard, &name, position)
                    .await
                {
                    Some(result) => result.map_err(|e| e.to_string()),
                    None => backend
                        .save(&name, position)
                        .await
                        .map_err(|e| e.to_string()),
                };
                ProjectionEffectResult::CheckpointSaved(saved)
            }
            ProjectionStep::Yield(ProjectionEffect::YieldToScheduler) => {
                tokio::task::yield_now().await;
                ProjectionEffectResult::Resumed
            }
            ProjectionStep::Yield(ProjectionEffect::Sleep { duration }) => {
                tokio::time::sleep(duration).await;
                ProjectionEffectResult::Resumed
            }
        };
        // Resuming can synchronously apply the next event (including retries).
        backend
            .check_leadership(guard)
            .await
            .map_err(|e| ProjectionError::LeadershipLost(Box::new(e)))?;
        step = pipeline.resume(result);
    }
}

/// Why a call to [`run_projection`] ended in failure.
///
/// When upgrading from 3.1.0, replace `LeadershipError` matches with
/// [`LeadershipBusy`](Self::LeadershipBusy) for standby retries. Report
/// coordination failures and lost leadership separately.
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

    /// Another runner held the lock. No events were read or applied.
    #[error("another runner leads projector '{projector}'")]
    LeadershipBusy {
        /// The name requested by the standby.
        projector: String,
    },

    /// The lock request failed before reading or applying any events.
    #[error("failed to acquire leadership: {0}")]
    CoordinationFailed(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// Leadership could no longer be confirmed. An event may be replayed.
    #[error("lost projection leadership: {0}")]
    LeadershipLost(#[source] Box<dyn std::error::Error + Send + Sync>),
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
/// | Starting position | Resume the named checkpoint unless [`from_beginning`](Self::from_beginning) is set |
/// | [`poll_interval`](Self::poll_interval) | 100 ms |
/// | [`empty_poll_backoff`](Self::empty_poll_backoff) | 1 s |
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
/// // Follow the store: wait 250 ms after each less-than-full page,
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
    from_beginning: bool,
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
            from_beginning: false,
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

    /// Replays from the first selected event instead of loading the saved
    /// checkpoint. Works in batch and continuous mode. Each call with this
    /// configuration starts over, under the same leadership lock.
    ///
    /// Stop other writers and clear or replace the read model first. Use this
    /// on every restart if the model is in memory but its checkpoint is durable.
    /// Suppress or deduplicate external effects during replay.
    ///
    /// This does not delete the checkpoint. Each successful apply or explicit
    /// skip saves progress as usual, replacing any old position. If nothing is
    /// saved (including on an empty read), the old checkpoint remains. Do not
    /// resume normally until the stored position matches the rebuilt model.
    pub fn from_beginning(mut self) -> Self {
        self.from_beginning = true;
        self
    }

    /// Sets the delay after a continuous run reads 1 to 999 events. The
    /// default is 100 ms. A full page prompts another read immediately.
    /// Batch mode does not use this delay.
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Sets how long a continuous run sleeps after a page that contained no
    /// events. The default is 1 second (50 ms in 3.1.0).
    ///
    /// This delay replaces [`poll_interval`](Self::poll_interval) for that
    /// poll. Zero requests no delay and can overload an idle store. Batch
    /// mode does not use it.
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
    /// The delay before retry *n*, counting from 1, is this value in whole
    /// milliseconds multiplied by the
    /// [backoff multiplier](Self::event_retry_backoff_multiplier)
    /// raised to *n* − 1, truncated to whole milliseconds and limited by
    /// [`event_retry_max_delay`](Self::event_retry_max_delay). A zero base
    /// stays zero even at the maximum retry count. There is no jitter.
    pub fn event_retry_delay(mut self, delay: Duration) -> Self {
        self.event_retry_delay = delay;
        self
    }

    /// Sets the factor by which the retry delay grows with each further
    /// retry of the same event. The default is 2.0, which with the other
    /// defaults gives delays of 100, 200 and 400 ms.
    ///
    /// [`eventcore_types::BackoffMultiplier`] accepts only finite values of
    /// 1.0 or more. A multiplier of 1.0 keeps the delay constant.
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

/// Feeds stored events to a projector in position order. By default the run
/// resumes from the projector's checkpoint.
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
/// ([`ProjectorCoordinator`]). The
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
///    [`Projector::name`]. The runner does not wait for another leader to
///    finish. The lock's scope depends on the backend. The runner checks
///    leadership after every read, checkpoint operation and sleep. PostgreSQL
///    uses the lock session for these checks and checkpoint writes. A lost
///    session cannot write progress through another connection, but the check
///    cannot fence application code or undo effects already in flight.
/// 2. **Choose the starting position.** Load the named checkpoint unless
///    [`ProjectionConfig::from_beginning`] was set. With no checkpoint or
///    on explicit replay the run starts before the first event. The projector's
///    `Context` is created with `Default::default()` here and the same value
///    is passed to every `apply` call of the run.
/// 3. **Read a page** of at most 1,000 selected events from that point.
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
/// During catch-up, both modes yield to the executor between pages without
/// waiting for a timer. In batch mode, the default, the runner reads again
/// after each nonempty page. It returns `Ok(())` on the first empty page.
/// This is not a snapshot: events appended during the run may be included,
/// and sustained writes can keep the run busy indefinitely.
///
/// In continuous mode, selected with [`ProjectionConfig::continuous`], step 5
/// returns to step 3 immediately after a full page. The runner sleeps for
/// [`poll_interval`](ProjectionConfig::poll_interval) after a short,
/// nonempty page and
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
/// If the read model was lost but its checkpoint survived, use
/// [`ProjectionConfig::from_beginning`] to rebuild an empty model under the
/// same name. For a side-by-side rebuild, use a fresh name and a separate
/// model. Neither approach resets the model or undoes external effects.
///
/// # When `apply` fails
///
/// The runner calls [`Projector::on_error`] with the error, the event's
/// position and a retry count that is 0 on the first failure of that event.
/// The [`FailureStrategy`](eventcore_types::FailureStrategy) it returns
/// decides what happens:
///
/// - `Fatal`, the default, ends the run with [`ProjectionError::Failed`].
///   Ordinary resume encounters the event again. If replay fails before its
///   first save, the old checkpoint may still be ahead of the event; restart
///   that rebuild with [`ProjectionConfig::from_beginning`].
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
/// Returns [`ProjectionError::LeadershipBusy`] for confirmed contention or
/// [`ProjectionError::CoordinationFailed`] for any other acquisition error.
/// Neither reads nor applies events. [`ProjectionError::LeadershipLost`]
/// stops an active run as soon as a leadership check fails.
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
    B: EventReader + CheckpointStore + ProjectorCoordinator,
    <B as EventReader>::Error: std::fmt::Display,
{
    if let Some(warning) = B::PROJECTION_DEPRECATION {
        tracing::warn!(projector = projector.name(), "{warning}");
    }

    let mut guard = backend
        .try_acquire(projector.name())
        .await
        .map_err(|error| {
            if B::is_contention(&error) {
                ProjectionError::LeadershipBusy {
                    projector: projector.name().to_owned(),
                }
            } else {
                ProjectionError::CoordinationFailed(Box::new(error))
            }
        })?;
    let outcome = run_as_leader(projector, backend, &mut guard, config).await;
    if let Err(error) = backend.release(guard).await {
        tracing::warn!(error = %error, "failed to release projection leadership");
    }
    outcome
}
