use eventcore_types::{
    AttemptNumber, DeliveryPosition, DeliveryUpperBound, PersistedEventEnvelope, ProjectionSource,
};
use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;

use super::{
    AfterCommit, Postgres, PostgresProjectionConfig, PostgresProjectionMode,
    PostgresProjectionStore, PostgresProjector, ProjectionFailureContext,
    ProjectionFailureDecision, ProjectionLeader, Transaction, TransactionalProjectionError,
};

enum EnvelopeResult {
    Processed,
    Skipped,
    Suppressed,
    Stopped,
    Cancelled,
}

enum DrainCycleOutcome {
    CaughtUp(Option<DeliveryPosition>),
    Stopped(DeliveryPosition),
    Cancelled,
}

/// How a transactional projection run ended when it did not fail.
///
/// In every variant `processed` counts events whose effect was committed
/// during this run and `skipped` counts events passed over because
/// `on_error` or `on_commit_error` answered
/// [`Skip`](crate::projections::ProjectionFailureDecision::Skip). The enum is
/// `#[non_exhaustive]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProjectionRunOutcome {
    /// A batch run applied every selected event up to the high-water mark it
    /// captured when it started.
    ///
    /// Events committed after that mark are left for the next run.
    CaughtUp {
        /// Events whose effect was committed.
        processed: u64,
        /// Events skipped by a failure hook.
        skipped: u64,
        /// The captured high-water mark of the whole source, or `None` when
        /// the source held no events.
        ///
        /// It can be greater than the projector's stored progress, which
        /// moves only when a selected event is committed or skipped.
        through: Option<DeliveryPosition>,
    },
    /// A failure hook answered [`Stop`](crate::projections::ProjectionFailureDecision::Stop), in
    /// either mode.
    ///
    /// Progress stays before the event at `position`, and the next run begins
    /// with it.
    Stopped {
        /// The event whose failure stopped the run; it remains unapplied.
        position: DeliveryPosition,
        /// Events whose effect was committed before the stop.
        processed: u64,
        /// Events skipped before the stop.
        skipped: u64,
    },
    /// A continuous run stopped at a cancellation boundary. Counts include
    /// work committed while shutdown was pending.
    Cancelled {
        /// Events whose effect was committed before cancellation.
        processed: u64,
        /// Events skipped before cancellation.
        skipped: u64,
    },
}

/// Runs a projector so that each event's read-model change and the projector's
/// progress commit in one transaction.
///
/// The run proceeds as follows.
///
/// 1. It takes the leadership lock for the projector's name on one connection
///    from `store`'s pool and keeps that connection for the whole run. Every
///    read-model transaction runs on it, so losing the connection loses the
///    lock and the ability to write together.
/// 2. It loads the stored progress and checks that it was recorded under the
///    same source and selection identifiers as this run.
/// 3. It captures the source's high-water mark and reads the selected events
///    after the stored progress up to that mark, a page at a time.
/// 4. For each event it begins a transaction, locks the progress row, decodes
///    the event, calls [`apply`](crate::projections::PostgresProjector::apply), writes the
///    event's position as the new progress, commits, and then executes the
///    returned [`AfterCommit`] action. A failed `apply` is rolled back and
///    handled as [`on_error`](crate::projections::PostgresProjector::on_error) decides.
///    If PostgreSQL rejects the commit, [`on_commit_error`](crate::projections::PostgresProjector::on_commit_error)
///    decides instead. An unknown commit outcome stops the run without retry.
/// 5. In batch mode, the default, it releases the lock and returns
///    [`ProjectionRunOutcome::CaughtUp`]. In continuous mode it waits for
///    the poll interval, captures a new mark and repeats from step 3 until the
///    token is cancelled.
///
/// After a completed run or a clean rollback, the runner waits for leadership
/// release before returning. A final unlock or close failure emits a warning
/// without replacing the outcome or the original error. A broken session or
/// indeterminate commit is discarded instead; a replacement runner may see
/// `LeadershipBusy` until PostgreSQL notices the disconnect.
///
/// `source` and `store` may use the same database and even the same pool. The
/// run pins one `store` connection for its whole life and borrows a `source`
/// connection for each page, so a shared pool needs at least two connections
/// for each running projector. Progress is committed once per event, never per
/// page.
///
/// In continuous mode the runner checks for cancellation between events and
/// pages and while waiting to poll or retry. It finishes in-flight SQL and
/// after-commit actions. Prefer this to aborting the future: aborting during
/// commit can leave the outcome unknown and miss the after-commit action.
///
/// Do not run one projector name under both this function and
/// `eventcore::run_projection`. The two runners exclude each other when
/// the legacy coordinator connects to this destination database, but keep
/// independent progress. Stop legacy runners from 3.1.0 before upgrading:
/// they use a different lock.
///
/// # Errors
///
/// Returns a [`TransactionalProjectionError`]; each variant documents its cause
/// and what state it leaves. The ones a supervisor sees most are
/// `LeadershipBusy` on a standby instance, `Application` and `RetryExhausted`
/// for a failing `apply`, and `Decode` for a payload the projector cannot read.
///
/// # Examples
///
/// The [module documentation](crate::projections) shows a batch run from start to finish. A
/// continuous run differs only in its configuration and in how it ends:
///
/// ```no_run
/// use eventcore_postgres::projections::{
///     PostgresProjectionConfig, PostgresProjectionSource, PostgresProjectionStore,
///     PostgresProjector, ProjectionRunOutcome, ProjectionSelection,
///     run_transactional_projection,
/// };
/// use tokio_util::sync::CancellationToken;
///
/// # async fn example<P>(
/// #     projector: P,
/// #     source: PostgresProjectionSource,
/// #     destination: PostgresProjectionStore,
/// #     selection: ProjectionSelection,
/// # ) -> Result<(), Box<dyn std::error::Error>>
/// # where
/// #     P: PostgresProjector + 'static,
/// # {
/// let shutdown = CancellationToken::new();
/// let config = PostgresProjectionConfig::new(selection).continuous(shutdown.clone());
///
/// let runner = tokio::spawn(async move {
///     run_transactional_projection(projector, &source, &destination, config).await
/// });
///
/// // Later, at shutdown:
/// shutdown.cancel();
/// let outcome = runner.await??;
/// assert!(matches!(outcome, ProjectionRunOutcome::Cancelled { .. }));
/// # Ok(())
/// # }
/// ```
#[expect(
    clippy::manual_async_fn,
    reason = "public future must be Send for backend-neutral fixture traits"
)]
pub fn run_transactional_projection<P, S>(
    projector: P,
    source: &S,
    store: &PostgresProjectionStore,
    config: PostgresProjectionConfig,
) -> impl Future<Output = Result<ProjectionRunOutcome, TransactionalProjectionError>> + Send
where
    P: PostgresProjector,
    S: ProjectionSource,
{
    async move {
        let projector_name = projector.name().clone();
        let leader = store.acquire_leader(&projector_name).await?;
        run_transactional_projection_with_leader(projector, source, config, leader).await
    }
}

pub(crate) async fn run_transactional_projection_with_leader<P, S>(
    mut projector: P,
    source: &S,
    config: PostgresProjectionConfig,
    mut leader: ProjectionLeader,
) -> Result<ProjectionRunOutcome, TransactionalProjectionError>
where
    P: PostgresProjector,
    S: ProjectionSource,
{
    let projector_name = projector.name().clone();
    let result = run_cycles(
        &mut projector,
        source,
        &config,
        &mut leader,
        &projector_name,
    )
    .await;
    // Do not send more SQL when transaction completion is uncertain. The
    // connection is already marked close-on-drop, never returned to the pool.
    if !matches!(
        result,
        Err(TransactionalProjectionError::LeadershipLost { .. }
            | TransactionalProjectionError::CommitIndeterminate { .. })
    ) {
        leader.release_best_effort(&projector_name).await;
    }
    result
}

async fn run_cycles<P: PostgresProjector, S: ProjectionSource>(
    projector: &mut P,
    source: &S,
    config: &PostgresProjectionConfig,
    leader: &mut ProjectionLeader,
    projector_name: &eventcore_types::ProjectorName,
) -> Result<ProjectionRunOutcome, TransactionalProjectionError> {
    let mut after = load_validated_progress(
        leader,
        projector_name,
        source.source_id(),
        config.selection().id(),
    )
    .await?;
    let mut processed = 0;
    let mut skipped = 0;

    loop {
        let cycle = drain_cycle(
            projector,
            leader,
            projector_name,
            source,
            config,
            &mut after,
            &mut processed,
            &mut skipped,
        )
        .await?;
        let through = match cycle {
            DrainCycleOutcome::CaughtUp(through) => through,
            DrainCycleOutcome::Cancelled => {
                return Ok(ProjectionRunOutcome::Cancelled { processed, skipped });
            }
            DrainCycleOutcome::Stopped(position) => {
                return Ok(ProjectionRunOutcome::Stopped {
                    position,
                    processed,
                    skipped,
                });
            }
        };

        match config.mode() {
            PostgresProjectionMode::Batch => {
                return Ok(ProjectionRunOutcome::CaughtUp {
                    processed,
                    skipped,
                    through,
                });
            }
            PostgresProjectionMode::Continuous(cancellation) => {
                tokio::select! {
                    () = config
                        .poll_sleeper()
                        .sleep(config.continuous_poll_interval()) => {}
                    () = cancellation.cancelled() => {
                        return Ok(ProjectionRunOutcome::Cancelled { processed, skipped });
                    }
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the drain cycle makes runner ownership and cumulative state explicit"
)]
async fn drain_cycle<P, S>(
    projector: &mut P,
    leader: &mut ProjectionLeader,
    projector_name: &eventcore_types::ProjectorName,
    source: &S,
    config: &PostgresProjectionConfig,
    after: &mut Option<DeliveryPosition>,
    processed: &mut u64,
    skipped: &mut u64,
) -> Result<DrainCycleOutcome, TransactionalProjectionError>
where
    P: PostgresProjector,
    S: ProjectionSource,
{
    if config.is_cancelled() {
        return Ok(DrainCycleOutcome::Cancelled);
    }
    let through = source.high_watermark().await.map_err(source_error)?;
    let Some(through) = through else {
        return Ok(DrainCycleOutcome::CaughtUp(None));
    };

    loop {
        if config.is_cancelled() {
            return Ok(DrainCycleOutcome::Cancelled);
        }
        let envelopes = source
            .read_envelopes(
                config.selection(),
                *after,
                DeliveryUpperBound::Inclusive(through),
                config.batch_size(),
            )
            .await
            .map_err(source_error)?;
        if envelopes.is_empty() {
            return Ok(DrainCycleOutcome::CaughtUp(Some(through)));
        }

        for envelope in envelopes {
            if config.is_cancelled() {
                return Ok(DrainCycleOutcome::Cancelled);
            }
            let position = envelope.position();
            match process_envelope(projector, leader, projector_name, source, config, envelope)
                .await?
            {
                EnvelopeResult::Processed => *processed += 1,
                EnvelopeResult::Skipped => *skipped += 1,
                EnvelopeResult::Suppressed => {}
                EnvelopeResult::Stopped => return Ok(DrainCycleOutcome::Stopped(position)),
                EnvelopeResult::Cancelled => return Ok(DrainCycleOutcome::Cancelled),
            }
            *after = Some(position);
        }
    }
}

async fn load_validated_progress(
    leader: &mut ProjectionLeader,
    projector_name: &eventcore_types::ProjectorName,
    source_id: &eventcore_types::DeliverySourceId,
    selection_id: &eventcore_types::ProjectionSelectionId,
) -> Result<Option<DeliveryPosition>, TransactionalProjectionError> {
    let mut transaction = leader.begin().await?;
    let progress = match ProjectionLeader::load_progress(&mut transaction, projector_name).await {
        Ok(progress) => progress,
        Err(error) => return Err(rollback_preserving_error(transaction, error).await),
    };
    let validation = progress.as_ref().map_or(Ok(()), |progress| {
        if progress.source_id() != source_id {
            return Err(TransactionalProjectionError::SourceIdentityMismatch {
                projector: projector_name.clone(),
                persisted: progress.source_id().clone(),
                configured: source_id.clone(),
            });
        }
        if progress.selection_id() != selection_id {
            return Err(TransactionalProjectionError::SelectionIdentityMismatch {
                projector: projector_name.clone(),
                persisted: progress.selection_id().clone(),
                configured: selection_id.clone(),
            });
        }
        Ok(())
    });
    if let Err(error) = validation {
        return Err(rollback_preserving_error(transaction, error).await);
    }
    transaction.rollback().await.map_err(leadership_lost)?;
    Ok(progress.map(|progress| progress.position()))
}

async fn process_envelope<P, S>(
    projector: &mut P,
    leader: &mut ProjectionLeader,
    projector_name: &eventcore_types::ProjectorName,
    source: &S,
    config: &PostgresProjectionConfig,
    envelope: PersistedEventEnvelope,
) -> Result<EnvelopeResult, TransactionalProjectionError>
where
    P: PostgresProjector,
    S: ProjectionSource,
{
    let position = envelope.position();
    let mut transaction = leader
        .begin()
        .await
        .map_err(|error| progress_at_position(position, error))?;
    let pending =
        match position_is_pending(&mut transaction, projector_name, source, config, position).await
        {
            Ok(pending) => pending,
            Err(error) => return Err(rollback_preserving_error(transaction, error).await),
        };
    if !pending {
        transaction.rollback().await.map_err(leadership_lost)?;
        return Ok(EnvelopeResult::Suppressed);
    }
    let event = match projector.decode(&envelope) {
        Ok(event) => event,
        Err(source) => {
            let error = TransactionalProjectionError::Decode { position, source };
            return Err(rollback_preserving_error(transaction, error).await);
        }
    };
    let mut attempt = NonZeroU32::MIN;

    loop {
        let number = AttemptNumber::new(attempt);
        let (decision, error): (_, super::BoxedProjectionError) = match projector
            .apply(&event, position, &mut transaction)
            .await
        {
            Ok(after_commit) => {
                match commit_progress(transaction, projector_name, source, config, position).await {
                    Ok(()) => {
                        after_commit.execute().await.map_err(|source| {
                            TransactionalProjectionError::AfterCommitFailed {
                                committed_position: position,
                                source: Box::new(source),
                            }
                        })?;
                        return Ok(EnvelopeResult::Processed);
                    }
                    Err(TransactionalProjectionError::CommitRejected { source: error, .. }) => {
                        drop(after_commit);
                        let decision = projector.on_commit_error(ProjectionFailureContext::new(
                            position, &error, number,
                        ));
                        if decision == ProjectionFailureDecision::Fatal {
                            return Err(TransactionalProjectionError::CommitRejected {
                                position,
                                source: error,
                            });
                        }
                        (decision, Box::new(error))
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => {
                let decision =
                    projector.on_error(ProjectionFailureContext::new(position, &error, number));
                transaction.rollback().await.map_err(leadership_lost)?;
                (decision, Box::new(error))
            }
        };
        match decision {
            ProjectionFailureDecision::Skip => {
                return skip_position(leader, projector_name, source, config, position).await;
            }
            ProjectionFailureDecision::Stop => return Ok(EnvelopeResult::Stopped),
            ProjectionFailureDecision::Fatal => {
                return Err(TransactionalProjectionError::Application {
                    position,
                    source: error,
                });
            }
            ProjectionFailureDecision::Retry => {
                if attempt.get() > config.retry_policy().max_retries() {
                    return Err(TransactionalProjectionError::RetryExhausted {
                        position,
                        attempts: attempt.get(),
                        source: error,
                    });
                }
            }
        }
        if !wait_for_retry(config, attempt.get()).await {
            return Ok(EnvelopeResult::Cancelled);
        }
        // The validated retry limit is strictly below u32::MAX.
        attempt = attempt.saturating_add(1);
        transaction = leader
            .begin()
            .await
            .map_err(|error| progress_at_position(position, error))?;
        match position_is_pending(&mut transaction, projector_name, source, config, position).await
        {
            Ok(true) => {}
            Ok(false) => {
                transaction.rollback().await.map_err(leadership_lost)?;
                return Ok(EnvelopeResult::Suppressed);
            }
            Err(error) => return Err(rollback_preserving_error(transaction, error).await),
        }
    }
}

async fn wait_for_retry(config: &PostgresProjectionConfig, attempt: u32) -> bool {
    let sleep = config.retry_sleeper().sleep(retry_delay(config, attempt));
    match config.mode() {
        PostgresProjectionMode::Batch => sleep.await,
        PostgresProjectionMode::Continuous(token) => tokio::select! {
            biased;
            () = token.cancelled() => return false,
            () = sleep => {}
        },
    }
    !config.is_cancelled()
}

async fn skip_position<S>(
    leader: &mut ProjectionLeader,
    projector_name: &eventcore_types::ProjectorName,
    source: &S,
    config: &PostgresProjectionConfig,
    position: DeliveryPosition,
) -> Result<EnvelopeResult, TransactionalProjectionError>
where
    S: ProjectionSource,
{
    let mut transaction = leader
        .begin()
        .await
        .map_err(|error| progress_at_position(position, error))?;
    let pending =
        match position_is_pending(&mut transaction, projector_name, source, config, position).await
        {
            Ok(pending) => pending,
            Err(error) => return Err(rollback_preserving_error(transaction, error).await),
        };
    if !pending {
        transaction.rollback().await.map_err(leadership_lost)?;
        return Ok(EnvelopeResult::Suppressed);
    }
    commit_progress(transaction, projector_name, source, config, position).await?;
    Ok(EnvelopeResult::Skipped)
}

async fn commit_progress(
    mut transaction: Transaction<'_, Postgres>,
    projector_name: &eventcore_types::ProjectorName,
    source: &impl ProjectionSource,
    config: &PostgresProjectionConfig,
    position: DeliveryPosition,
) -> Result<(), TransactionalProjectionError> {
    if let Err(error) = ProjectionLeader::advance_progress(
        &mut transaction,
        projector_name,
        source.source_id(),
        config.selection().id(),
        position,
    )
    .await
    .map_err(|error| progress_at_position(position, error))
    {
        return Err(rollback_preserving_error(transaction, error).await);
    }
    transaction.commit().await.map_err(|source| {
        if super::error::commit_rejected(&source) {
            TransactionalProjectionError::CommitRejected { position, source }
        } else {
            TransactionalProjectionError::CommitIndeterminate {
                position,
                source: Box::new(source),
            }
        }
    })
}

async fn rollback_preserving_error(
    transaction: Transaction<'_, Postgres>,
    error: TransactionalProjectionError,
) -> TransactionalProjectionError {
    match transaction.rollback().await {
        Ok(()) => error,
        Err(source) => leadership_lost(source),
    }
}

fn leadership_lost(source: sqlx::Error) -> TransactionalProjectionError {
    TransactionalProjectionError::LeadershipLost {
        source: Box::new(source),
    }
}

async fn position_is_pending<S>(
    transaction: &mut Transaction<'_, Postgres>,
    projector_name: &eventcore_types::ProjectorName,
    source: &S,
    config: &PostgresProjectionConfig,
    position: DeliveryPosition,
) -> Result<bool, TransactionalProjectionError>
where
    S: ProjectionSource,
{
    let progress = ProjectionLeader::load_progress(transaction, projector_name)
        .await
        .map_err(|error| progress_at_position(position, error))?;
    let Some(progress) = progress else {
        return Ok(true);
    };
    if progress.source_id() != source.source_id() {
        return Err(TransactionalProjectionError::SourceIdentityMismatch {
            projector: projector_name.clone(),
            persisted: progress.source_id().clone(),
            configured: source.source_id().clone(),
        });
    }
    if progress.selection_id() != config.selection().id() {
        return Err(TransactionalProjectionError::SelectionIdentityMismatch {
            projector: projector_name.clone(),
            persisted: progress.selection_id().clone(),
            configured: config.selection().id().clone(),
        });
    }
    Ok(position > progress.position())
}

fn retry_delay(config: &PostgresProjectionConfig, retry_number: u32) -> Duration {
    let policy = config.retry_policy();
    let initial = policy.initial_delay();
    let maximum = policy.maximum_delay();
    if initial.is_zero() {
        return initial;
    }

    let factor = policy
        .multiplier()
        .powf(f64::from(retry_number.saturating_sub(1)));
    let scaled_seconds = initial.as_secs_f64() * factor;
    if !scaled_seconds.is_finite() || scaled_seconds >= maximum.as_secs_f64() {
        maximum
    } else {
        Duration::from_secs_f64(scaled_seconds)
    }
}

fn progress_at_position(
    position: DeliveryPosition,
    error: TransactionalProjectionError,
) -> TransactionalProjectionError {
    match error {
        TransactionalProjectionError::ProgressStore { source } => {
            TransactionalProjectionError::Progress { position, source }
        }
        error => error,
    }
}

fn source_error(
    error: impl std::error::Error + Send + Sync + 'static,
) -> TransactionalProjectionError {
    TransactionalProjectionError::Source {
        source: Box::new(error),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use eventcore_types::{
        EventTypeName, ProjectionSelection, ProjectionSelectionId, ProjectionStreamFilter,
    };

    use super::{PostgresProjectionConfig, retry_delay};
    use crate::ProjectionRetryPolicy;

    // Break caught: removing the zero-delay guard lets an overflowing exponential factor turn
    // `0 * infinity` into NaN and incorrectly sleep for the configured maximum.
    #[test]
    fn zero_initial_retry_delay_remains_zero_when_the_multiplier_overflows() {
        let selection = ProjectionSelection::try_new(
            ProjectionSelectionId::try_new("retry-delay-test")
                .expect("test selection ID should be valid"),
            ProjectionStreamFilter::All,
            vec![EventTypeName::try_new("retry-event").expect("test event type should be valid")],
        )
        .expect("test selection should be valid");
        let policy = ProjectionRetryPolicy::new(
            u32::MAX - 1,
            Duration::ZERO,
            f64::MAX,
            Duration::from_secs(1),
        )
        .expect("test retry policy should be valid");
        let config = PostgresProjectionConfig::new(selection).with_retry_policy(policy);

        assert_eq!(retry_delay(&config, u32::MAX), Duration::ZERO);
    }
}
