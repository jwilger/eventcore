use eventcore_types::{DeliverySourceId, ProjectionSelectionId, ProjectionSource, ProjectorName};

use super::{
    Postgres, PostgresProjectionConfig, PostgresProjectionReset, PostgresProjectionStore,
    PostgresProjector, ProjectionLeader, ProjectionResetAndReplayError, ProjectionResetError,
    ProjectionRunOutcome, Transaction, TransactionalProjectionError,
    runner::run_transactional_projection_with_leader,
};

/// Empties a read model and deletes its projector's progress in one
/// transaction, so that the next run starts from the first event.
///
/// The function takes the projector's leadership lock, which fails at once if
/// a runner is active, and then, in a single transaction on the leader
/// connection: checks that any stored progress was recorded under `source_id`
/// and `selection_id`, calls [`reset.reset`](PostgresProjectionReset::reset),
/// deletes the progress row, and commits. Leadership is released before the
/// function returns. When no progress row exists the identifier check is
/// skipped and the reset still runs.
///
/// Pass the identifiers the progress was recorded under, not the ones you
/// intend to use next. That makes this function the way to move a projector to
/// a new selection or source: reset under the old identifiers, then run with
/// the new ones. Between the two calls nothing holds leadership, so make sure
/// no instance with the old configuration can start in that gap.
///
/// A rejected reset waits for lock release after a confirmed rollback. If
/// cleanup fails, it logs a warning and returns the original reset error.
///
/// To reset and replay under one leadership grant, use
/// [`reset_and_replay_transactional_projection`].
///
/// # Errors
///
/// Returns a [`ProjectionResetError`]: `Busy` while another runner or reset
/// holds the name, a mismatch variant when an identifier differs from the
/// stored one, `Callback` when `reset` fails, and `LeadershipLost`, `Progress`,
/// `CommitRejected` or `CommitIndeterminate` for database failures. Inspect
/// durable state after `CommitIndeterminate` or a `LeadershipLost` during
/// final release: the reset may already have committed.
///
/// # Examples
///
/// ```no_run
/// use eventcore_postgres::projections::{
///     DeliverySourceId, Postgres, PostgresProjectionReset, PostgresProjectionStore,
///     ProjectionSelectionId, ProjectorName, Transaction, reset_transactional_projection,
/// };
///
/// struct EmptyCatalog;
///
/// impl PostgresProjectionReset for EmptyCatalog {
///     type Error = sqlx::Error;
///
///     async fn reset<'a, 'c>(
///         &'a mut self,
///         tx: &'a mut Transaction<'c, Postgres>,
///     ) -> Result<(), Self::Error>
///     where
///         'c: 'a,
///     {
///         sqlx::query("DELETE FROM catalog").execute(&mut **tx).await?;
///         Ok(())
///     }
/// }
///
/// # async fn example(destination: PostgresProjectionStore) -> Result<(), Box<dyn std::error::Error>> {
/// reset_transactional_projection(
///     &mut EmptyCatalog,
///     &ProjectorName::try_new("catalog-v1")?,
///     &DeliverySourceId::try_new("library-events")?,
///     &ProjectionSelectionId::try_new("copy-streams-v1")?,
///     &destination,
/// )
/// .await?;
/// # Ok(())
/// # }
/// ```
#[expect(
    clippy::manual_async_fn,
    reason = "public future must be Send for backend-neutral fixture traits"
)]
pub fn reset_transactional_projection<'a, R>(
    reset: &'a mut R,
    projector_name: &'a ProjectorName,
    source_id: &'a DeliverySourceId,
    selection_id: &'a ProjectionSelectionId,
    store: &'a PostgresProjectionStore,
) -> impl Future<Output = Result<(), ProjectionResetError>> + Send + 'a
where
    R: PostgresProjectionReset + 'a,
{
    async move {
        let mut leader = store
            .acquire_leader(projector_name)
            .await
            .map_err(map_leadership_error)?;
        if let Err(error) =
            reset_with_leader(reset, projector_name, source_id, selection_id, &mut leader).await
        {
            release_after_reset_error(leader, projector_name, &error).await;
            return Err(error);
        }
        leader.release().await.map_err(map_leadership_error)
    }
}

/// Empties a read model and rebuilds it from the first event without giving up
/// leadership in between.
///
/// The reset phase is that of [`reset_transactional_projection`], with the
/// projector's name, the source's identifier and the selection identifier from
/// `config`. The replay phase is a
/// [`run_transactional_projection`](crate::projections::run_transactional_projection) that
/// reuses the same leadership lock, so no other runner can project into the
/// half-empty tables. `config` decides how the replay ends: in batch mode the
/// call returns when it has caught up, and in continuous mode it keeps running
/// as the live projector until cancelled. Cancellation observed before starting
/// the reset leaves the model untouched. Once started, the reset can commit
/// even if shutdown arrives, leaving the model empty or partly rebuilt. Resume
/// with `run_transactional_projection` rather than resetting again.
///
/// Stop the live projector first; while it holds the name the call fails with
/// `Reset(Busy)`. Readers see the read model fill up during the replay, and
/// after-commit actions run again for every replayed event.
///
/// The identifiers in `config` and `source` must match the stored progress, so
/// this function cannot move a projector to a new selection; use
/// [`reset_transactional_projection`] for that.
///
/// # Errors
///
/// Returns [`ProjectionResetAndReplayError::Reset`] if the reset phase fails,
/// in which case the replay did not start, and
/// [`ProjectionResetAndReplayError::Replay`] if the reset was committed and the
/// replay then failed.
///
/// # Examples
///
/// ```no_run
/// use eventcore_postgres::projections::{
///     PostgresProjectionConfig, PostgresProjectionReset, PostgresProjectionSource,
///     PostgresProjectionStore, PostgresProjector, ProjectionSelection,
///     reset_and_replay_transactional_projection,
/// };
///
/// # async fn example<P, R>(
/// #     projector: P,
/// #     mut empty_catalog: R,
/// #     source: PostgresProjectionSource,
/// #     destination: PostgresProjectionStore,
/// #     selection: ProjectionSelection,
/// # ) -> Result<(), Box<dyn std::error::Error>>
/// # where
/// #     P: PostgresProjector,
/// #     R: PostgresProjectionReset,
/// # {
/// let outcome = reset_and_replay_transactional_projection(
///     projector,
///     &mut empty_catalog,
///     &source,
///     &destination,
///     PostgresProjectionConfig::new(selection),
/// )
/// .await?;
/// println!("rebuilt: {outcome:?}");
/// # Ok(())
/// # }
/// ```
#[expect(
    clippy::manual_async_fn,
    reason = "public future must be Send for backend-neutral fixture traits and spawned recovery"
)]
pub fn reset_and_replay_transactional_projection<'a, P, R, S>(
    projector: P,
    reset: &'a mut R,
    source: &'a S,
    store: &'a PostgresProjectionStore,
    config: PostgresProjectionConfig,
) -> impl Future<Output = Result<ProjectionRunOutcome, ProjectionResetAndReplayError>> + Send + 'a
where
    P: PostgresProjector + 'a,
    R: PostgresProjectionReset + 'a,
    S: ProjectionSource + 'a,
{
    async move {
        let projector_name = projector.name().clone();
        let mut leader = store
            .acquire_leader(&projector_name)
            .await
            .map_err(map_leadership_error)
            .map_err(ProjectionResetAndReplayError::Reset)?;
        if config.is_cancelled() {
            leader.release_best_effort(&projector_name).await;
            return Ok(ProjectionRunOutcome::Cancelled {
                processed: 0,
                skipped: 0,
            });
        }
        if let Err(error) = reset_with_leader(
            reset,
            &projector_name,
            source.source_id(),
            config.selection().id(),
            &mut leader,
        )
        .await
        {
            release_after_reset_error(leader, &projector_name, &error).await;
            return Err(ProjectionResetAndReplayError::Reset(error));
        }

        run_transactional_projection_with_leader(projector, source, config, leader)
            .await
            .map_err(ProjectionResetAndReplayError::Replay)
    }
}

// A failed rollback or lost commit acknowledgement leaves the session in
// doubt. Only issue an explicit unlock after a confirmed rollback.
async fn release_after_reset_error(
    leader: ProjectionLeader,
    projector_name: &ProjectorName,
    error: &ProjectionResetError,
) {
    if !matches!(
        error,
        ProjectionResetError::LeadershipLost { .. }
            | ProjectionResetError::CommitIndeterminate { .. }
    ) {
        leader.release_best_effort(projector_name).await;
    }
}

async fn reset_with_leader<R>(
    reset: &mut R,
    projector_name: &ProjectorName,
    source_id: &DeliverySourceId,
    selection_id: &ProjectionSelectionId,
    leader: &mut ProjectionLeader,
) -> Result<(), ProjectionResetError>
where
    R: PostgresProjectionReset,
{
    let mut transaction = leader.begin().await.map_err(map_leadership_error)?;
    let progress = match ProjectionLeader::load_progress(&mut transaction, projector_name).await {
        Ok(progress) => progress,
        Err(error) => {
            return Err(
                rollback_preserving_reset_error(transaction, map_progress_error(error)).await,
            );
        }
    };

    if let Some(progress) = &progress {
        if progress.source_id() != source_id {
            let error = ProjectionResetError::SourceIdentityMismatch {
                projector: projector_name.clone(),
                persisted: progress.source_id().clone(),
                configured: source_id.clone(),
            };
            return Err(rollback_preserving_reset_error(transaction, error).await);
        }
        if progress.selection_id() != selection_id {
            let error = ProjectionResetError::SelectionIdentityMismatch {
                projector: projector_name.clone(),
                persisted: progress.selection_id().clone(),
                configured: selection_id.clone(),
            };
            return Err(rollback_preserving_reset_error(transaction, error).await);
        }
    }

    if let Err(source) = reset.reset(&mut transaction).await {
        return Err(rollback_preserving_reset_error(
            transaction,
            ProjectionResetError::Callback {
                source: Box::new(source),
            },
        )
        .await);
    }
    if let Err(error) = ProjectionLeader::delete_progress(&mut transaction, projector_name).await {
        return Err(rollback_preserving_reset_error(transaction, map_progress_error(error)).await);
    }
    transaction.commit().await.map_err(|source| {
        if super::error::commit_rejected(&source) {
            ProjectionResetError::CommitRejected { source }
        } else {
            ProjectionResetError::CommitIndeterminate {
                source: Box::new(source),
            }
        }
    })
}

async fn rollback_preserving_reset_error(
    transaction: Transaction<'_, Postgres>,
    error: ProjectionResetError,
) -> ProjectionResetError {
    match transaction.rollback().await {
        Ok(()) => error,
        Err(source) => ProjectionResetError::LeadershipLost {
            source: Box::new(source),
        },
    }
}

fn map_progress_error(error: TransactionalProjectionError) -> ProjectionResetError {
    match error {
        TransactionalProjectionError::ProgressStore { source }
        | TransactionalProjectionError::Progress { source, .. } => {
            ProjectionResetError::Progress { source }
        }
        TransactionalProjectionError::LeadershipLost { source } => {
            ProjectionResetError::LeadershipLost { source }
        }
        error => ProjectionResetError::Progress {
            source: Box::new(error),
        },
    }
}

fn map_leadership_error(error: TransactionalProjectionError) -> ProjectionResetError {
    match error {
        TransactionalProjectionError::LeadershipBusy => ProjectionResetError::Busy,
        TransactionalProjectionError::LeadershipLost { source } => {
            ProjectionResetError::LeadershipLost { source }
        }
        error => ProjectionResetError::LeadershipLost {
            source: Box::new(error),
        },
    }
}
