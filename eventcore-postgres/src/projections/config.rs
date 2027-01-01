use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use eventcore_types::{BatchSize, ProjectionSelection};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

/// How the transactional runner waits before it retries an event.
///
/// The runner calls [`sleep`](Self::sleep) once before each retry, with the
/// delay the [`ProjectionRetryPolicy`] computed, and awaits the returned future
/// before it applies the event again. The default,
/// [`TokioProjectionRetrySleeper`], sleeps on the Tokio timer. Implement the
/// trait to record the requested delays and return at once in a test; pausing
/// Tokio's clock instead would also stall the database I/O the runner is
/// waiting on. Install an implementation with
/// [`PostgresProjectionConfig::with_retry_sleeper`].
///
/// # Examples
///
/// ```
/// use std::future::Future;
/// use std::pin::Pin;
/// use std::sync::{Arc, Mutex};
/// use std::time::Duration;
///
/// use eventcore_postgres::projections::ProjectionRetrySleeper;
///
/// /// Records each requested delay and does not wait.
/// #[derive(Debug, Clone, Default)]
/// struct RecordingSleeper {
///     delays: Arc<Mutex<Vec<Duration>>>,
/// }
///
/// impl ProjectionRetrySleeper for RecordingSleeper {
///     fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
///         self.delays.lock().expect("not poisoned").push(duration);
///         Box::pin(std::future::ready(()))
///     }
/// }
/// ```
pub trait ProjectionRetrySleeper: std::fmt::Debug + Send + Sync {
    /// Returns a future that completes when the runner may retry.
    ///
    /// `duration` is the delay the retry policy asks for. The runner holds no
    /// transaction while it awaits the future. A continuous run drops the
    /// future if shutdown arrives during the delay.
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// How a continuous transactional run waits between polls once it has caught
/// up.
///
/// The runner calls [`sleep`](Self::sleep) with
/// [`PostgresProjectionConfig::continuous_poll_interval`] after each catch-up
/// cycle and races the returned future against the cancellation token. The
/// default, [`TokioProjectionPollSleeper`], sleeps on the Tokio timer. Install
/// another implementation with [`PostgresProjectionConfig::with_poll_sleeper`],
/// for example one that returns when a test signals it.
pub trait ProjectionPollSleeper: std::fmt::Debug + Send + Sync {
    /// Returns a future that completes when the runner should poll again.
    ///
    /// The future is dropped without completing if the run is cancelled first.
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// The default [`ProjectionRetrySleeper`]: waits with [`tokio::time::sleep`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioProjectionRetrySleeper;

impl ProjectionRetrySleeper for TokioProjectionRetrySleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// The default [`ProjectionPollSleeper`]: waits with [`tokio::time::sleep`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioProjectionPollSleeper;

impl ProjectionPollSleeper for TokioProjectionPollSleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// How often and how fast the transactional runner retries an event.
///
/// The policy applies only when [`PostgresProjector::on_error`](crate::projections::PostgresProjector::on_error)
/// or [`on_commit_error`](crate::projections::PostgresProjector::on_commit_error)
/// answers [`Retry`](crate::projections::ProjectionFailureDecision::Retry); it never causes a
/// retry by itself. The default policy inside [`PostgresProjectionConfig`]
/// allows zero retries, so with it the first `Retry` ends the run with
/// [`RetryExhausted`](crate::projections::TransactionalProjectionError::RetryExhausted).
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use eventcore_postgres::projections::ProjectionRetryPolicy;
///
/// // Up to three retries, waiting 100 ms, 200 ms and 400 ms, never more than 5 s.
/// let policy = ProjectionRetryPolicy::new(
///     3,
///     Duration::from_millis(100),
///     2.0,
///     Duration::from_secs(5),
/// )?;
///
/// assert_eq!(policy.max_retries(), 3);
/// # Ok::<(), eventcore_postgres::projections::ProjectionConfigurationError>(())
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectionRetryPolicy {
    max_retries: u32,
    initial_delay: Duration,
    multiplier: f64,
    maximum_delay: Duration,
}

impl ProjectionRetryPolicy {
    /// Creates a retry policy with capped exponential delays.
    ///
    /// `max_retries` counts retries after the first attempt, so an event is
    /// applied at most `max_retries + 1` times. The delay before retry *n*,
    /// counting from 1, is `initial_delay * multiplier^(n - 1)`, capped at
    /// `maximum_delay`; a result too large to represent also uses the cap.
    /// Either duration may be zero, and a zero `initial_delay` means no delay
    /// before any retry.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectionConfigurationError::TooManyRetries`] if
    /// `max_retries` is [`u32::MAX`], because the runner counts the first
    /// attempt in the same `u32`, and
    /// [`ProjectionConfigurationError::InvalidRetryMultiplier`] if `multiplier`
    /// is not finite or is below `1.0`.
    pub fn new(
        max_retries: u32,
        initial_delay: Duration,
        multiplier: f64,
        maximum_delay: Duration,
    ) -> Result<Self, ProjectionConfigurationError> {
        if max_retries == u32::MAX {
            return Err(ProjectionConfigurationError::TooManyRetries);
        }
        if !multiplier.is_finite() || multiplier < 1.0 {
            return Err(ProjectionConfigurationError::InvalidRetryMultiplier);
        }

        Ok(Self {
            max_retries,
            initial_delay,
            multiplier,
            maximum_delay,
        })
    }

    /// Returns the number of retries allowed after the first attempt.
    pub fn max_retries(&self) -> u32 {
        self.max_retries
    }

    /// Returns the delay before the first retry.
    pub fn initial_delay(&self) -> Duration {
        self.initial_delay
    }

    /// Returns the factor by which the delay grows from one retry to the next.
    pub fn multiplier(&self) -> f64 {
        self.multiplier
    }

    /// Returns the upper bound on every retry delay.
    pub fn maximum_delay(&self) -> Duration {
        self.maximum_delay
    }
}

/// Whether a transactional run returns once it has caught up or keeps polling.
///
/// Read it with [`PostgresProjectionConfig::mode`]; select continuous mode with
/// [`PostgresProjectionConfig::continuous`]. The enum is `#[non_exhaustive]`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PostgresProjectionMode {
    /// Apply every selected event up to the source's high-water mark captured
    /// when the run starts, then return
    /// [`ProjectionRunOutcome::CaughtUp`](crate::projections::ProjectionRunOutcome::CaughtUp).
    ///
    /// Events committed after that mark are left for the next run. The whole
    /// backlog is drained, however many pages it takes.
    Batch,
    /// After each catch-up, wait for the poll interval, capture a new
    /// high-water mark and repeat, until the token is cancelled.
    ///
    /// Cancellation interrupts poll and retry delays. The runner checks for
    /// shutdown between pages and events, never interrupting an in-flight
    /// query, `apply`, commit or after-commit action.
    Continuous(CancellationToken),
}

/// A setting that [`ProjectionRetryPolicy::new`] or a `with_` method of
/// [`PostgresProjectionConfig`] refused.
///
/// Invalid settings are rejected when the configuration is built, so they never
/// reach a run. The enum is `#[non_exhaustive]`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ProjectionConfigurationError {
    /// [`PostgresProjectionConfig::with_batch_size`] was given 0. Pass 1 or
    /// more.
    #[error("transactional projection batch size must be positive")]
    ZeroBatchSize,
    /// [`PostgresProjectionConfig::with_continuous_poll_interval`] was given a
    /// zero duration. Pass a duration greater than zero.
    #[error("continuous poll interval must be positive")]
    ZeroContinuousPollInterval,
    /// [`ProjectionRetryPolicy::new`] was given a multiplier that is NaN,
    /// infinite or below `1.0`. Pass a finite value of `1.0` or more.
    #[error("retry multiplier must be finite and at least one")]
    InvalidRetryMultiplier,
    /// [`ProjectionRetryPolicy::new`] was given `u32::MAX` retries. Pass a
    /// smaller number.
    #[error("retry count is too large to represent the initial attempt plus retries")]
    TooManyRetries,
}

/// Settings for one call to
/// [`run_transactional_projection`](crate::projections::run_transactional_projection) or
/// [`reset_and_replay_transactional_projection`](crate::projections::reset_and_replay_transactional_projection).
///
/// Start from [`new`](Self::new), which needs only the selection of events to
/// deliver, and adjust it with the builder methods. The two that can reject a
/// value return a `Result`.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use eventcore_postgres::projections::{
///     EventTypeName, PostgresProjectionConfig, PostgresProjectionMode, ProjectionRetryPolicy,
///     ProjectionSelection, ProjectionSelectionId, ProjectionStreamFilter,
/// };
/// use eventcore_types::BatchSize;
/// use tokio_util::sync::CancellationToken;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let selection = ProjectionSelection::try_new(
///     ProjectionSelectionId::try_new("all-streams-v1")?,
///     ProjectionStreamFilter::All,
///     vec![EventTypeName::try_new("LibraryEvent")?],
/// )?;
///
/// let shutdown = CancellationToken::new();
/// let config = PostgresProjectionConfig::new(selection)
///     .continuous(shutdown.clone())
///     .with_batch_size(BatchSize::new(500))?
///     .with_continuous_poll_interval(Duration::from_millis(250))?
///     .with_retry_policy(ProjectionRetryPolicy::new(
///         3,
///         Duration::from_millis(100),
///         2.0,
///         Duration::from_secs(5),
///     )?);
///
/// assert!(matches!(config.mode(), PostgresProjectionMode::Continuous(_)));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct PostgresProjectionConfig {
    selection: ProjectionSelection,
    batch_size: BatchSize,
    mode: PostgresProjectionMode,
    retry_policy: ProjectionRetryPolicy,
    retry_sleeper: Arc<dyn ProjectionRetrySleeper>,
    poll_sleeper: Arc<dyn ProjectionPollSleeper>,
    continuous_poll_interval: Duration,
}

impl PostgresProjectionConfig {
    /// Creates a configuration that delivers the events `selection` describes,
    /// with every other setting at its default.
    ///
    /// The defaults are batch mode, pages of 100 events, no retries, a 1 second
    /// idle poll interval, and Tokio-backed sleepers. The default retry policy
    /// also carries a 100 millisecond initial delay, a multiplier of 2.0 and a
    /// 30 second cap, which have no effect while it allows no retries.
    ///
    /// The selection's identifier is stored with the projector's progress. A
    /// later run whose selection has a different identifier fails instead of
    /// continuing from a position that meant something else, so give a changed
    /// filter or type list a new identifier.
    pub fn new(selection: ProjectionSelection) -> Self {
        Self {
            selection,
            batch_size: BatchSize::new(100),
            mode: PostgresProjectionMode::Batch,
            retry_policy: ProjectionRetryPolicy {
                max_retries: 0,
                initial_delay: Duration::from_millis(100),
                multiplier: 2.0,
                maximum_delay: Duration::from_secs(30),
            },
            retry_sleeper: Arc::new(TokioProjectionRetrySleeper),
            poll_sleeper: Arc::new(TokioProjectionPollSleeper),
            continuous_poll_interval: Duration::from_secs(1),
        }
    }

    /// Selects continuous mode: the run keeps polling for new events until
    /// `cancellation` is cancelled.
    ///
    /// Keep a clone of the token and cancel it to stop the run, which then
    /// returns [`ProjectionRunOutcome::Cancelled`](crate::projections::ProjectionRunOutcome::Cancelled).
    /// The runner checks the token between pages and events and while waiting
    /// to poll or retry. It finishes the current transaction and any after-commit
    /// action before stopping. The default is batch mode.
    pub fn continuous(mut self, cancellation: CancellationToken) -> Self {
        self.mode = PostgresProjectionMode::Continuous(cancellation);
        self
    }

    pub(super) fn is_cancelled(&self) -> bool {
        matches!(&self.mode, PostgresProjectionMode::Continuous(token) if token.is_cancelled())
    }

    /// Sets how many events the runner reads from the source per page.
    /// Default: 100.
    ///
    /// The page size bounds memory and the length of one source query; it does
    /// not change how often progress is committed, which is once per event.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectionConfigurationError::ZeroBatchSize`] for a size of 0,
    /// since an always-empty page would look like having caught up.
    pub fn with_batch_size(
        mut self,
        batch_size: BatchSize,
    ) -> Result<Self, ProjectionConfigurationError> {
        if usize::from(batch_size) == 0 {
            return Err(ProjectionConfigurationError::ZeroBatchSize);
        }

        self.batch_size = batch_size;
        Ok(self)
    }

    /// Sets the policy that bounds retries and spaces them out.
    ///
    /// The default allows no retries. See [`ProjectionRetryPolicy`].
    pub fn with_retry_policy(mut self, retry_policy: ProjectionRetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
    }

    /// Replaces the implementation that waits before a retry.
    /// Default: [`TokioProjectionRetrySleeper`].
    pub fn with_retry_sleeper(
        mut self,
        retry_sleeper: impl ProjectionRetrySleeper + 'static,
    ) -> Self {
        self.retry_sleeper = Arc::new(retry_sleeper);
        self
    }

    /// Replaces the implementation that waits between polls in continuous mode.
    /// Default: [`TokioProjectionPollSleeper`].
    pub fn with_poll_sleeper(mut self, poll_sleeper: impl ProjectionPollSleeper + 'static) -> Self {
        self.poll_sleeper = Arc::new(poll_sleeper);
        self
    }

    /// Sets how long a continuous run waits after catching up before it looks
    /// for new events. Default: 1 second.
    ///
    /// The interval bounds how stale the read model is when the system is
    /// otherwise idle. It is not a delay between events or between pages of one
    /// catch-up. Batch mode ignores it.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectionConfigurationError::ZeroContinuousPollInterval`] for
    /// a zero duration.
    pub fn with_continuous_poll_interval(
        mut self,
        continuous_poll_interval: Duration,
    ) -> Result<Self, ProjectionConfigurationError> {
        if continuous_poll_interval.is_zero() {
            return Err(ProjectionConfigurationError::ZeroContinuousPollInterval);
        }

        self.continuous_poll_interval = continuous_poll_interval;
        Ok(self)
    }

    /// Returns the selection of events this configuration delivers.
    pub fn selection(&self) -> &ProjectionSelection {
        &self.selection
    }

    /// Returns the number of events read from the source per page.
    pub fn batch_size(&self) -> BatchSize {
        self.batch_size
    }

    /// Returns whether the run is batch or continuous.
    pub fn mode(&self) -> &PostgresProjectionMode {
        &self.mode
    }

    /// Returns the retry policy.
    pub fn retry_policy(&self) -> &ProjectionRetryPolicy {
        &self.retry_policy
    }

    /// Returns the implementation that waits before a retry.
    pub fn retry_sleeper(&self) -> &(dyn ProjectionRetrySleeper + 'static) {
        self.retry_sleeper.as_ref()
    }

    /// Returns the implementation that waits between polls in continuous mode.
    pub fn poll_sleeper(&self) -> &(dyn ProjectionPollSleeper + 'static) {
        self.poll_sleeper.as_ref()
    }

    /// Returns how long a continuous run waits after catching up.
    pub fn continuous_poll_interval(&self) -> Duration {
        self.continuous_poll_interval
    }
}
