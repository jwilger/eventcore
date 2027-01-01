use std::convert::Infallible;
use std::error::Error;
use std::future::Future;

use eventcore_types::{AttemptNumber, DeliveryPosition, PersistedEventEnvelope, ProjectorName};
use serde::de::DeserializeOwned;
use sqlx_facade::{Postgres, Transaction};

use super::error::BoxedProjectionError;

/// Work to do once an event's read-model transaction has committed.
///
/// [`PostgresProjector::apply`] returns a value of this kind, and the runner
/// calls [`execute`](Self::execute) after PostgreSQL has acknowledged the
/// commit. Use it for effects that must not announce a change that later rolls
/// back, such as invalidating a cache or waking a websocket. A projector with
/// nothing to do uses [`NoopAfterCommit`].
///
/// An action runs at most once. If it fails, or the process dies between the
/// commit and the action, no later run repeats it, because progress has
/// already moved past the event. Use it only for notifications that may be
/// lost; for work that must happen, insert a row into an outbox table inside
/// `apply`, where it commits with the read model.
///
/// # Examples
///
/// ```
/// use std::convert::Infallible;
///
/// use eventcore_postgres::projections::AfterCommit;
/// use eventcore_types::StreamId;
/// use tokio::sync::mpsc;
///
/// /// Tells the desk terminals which catalog row changed.
/// struct AnnounceChange {
///     copy: StreamId,
///     desks: mpsc::UnboundedSender<StreamId>,
/// }
///
/// impl AfterCommit for AnnounceChange {
///     type Error = Infallible;
///
///     async fn execute(self) -> Result<(), Self::Error> {
///         // A desk that has gone away is no reason to stop projecting.
///         let _ = self.desks.send(self.copy);
///         Ok(())
///     }
/// }
/// ```
pub trait AfterCommit: Send + 'static {
    /// Error returned by the after-commit action.
    type Error: Error + Send + Sync + 'static;

    /// Performs the action. The event's transaction is already committed.
    ///
    /// An error ends the run with
    /// [`AfterCommitFailed`](crate::projections::TransactionalProjectionError::AfterCommitFailed)
    /// and does not undo the commit. Return `Ok` for failures that should not
    /// stop the projection.
    fn execute(self) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// The [`AfterCommit`] action that does nothing, for projectors with no work
/// after the commit.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopAfterCommit;

impl AfterCommit for NoopAfterCommit {
    type Error = Infallible;

    async fn execute(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// What the runner should do after a failed application or rejected commit,
/// as answered by [`PostgresProjector::on_error`] or [`PostgresProjector::on_commit_error`].
///
/// Whatever the answer, the failed attempt's transaction is rolled back first.
/// The enum is `#[non_exhaustive]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProjectionFailureDecision {
    /// Wait as the [`ProjectionRetryPolicy`](crate::projections::ProjectionRetryPolicy)
    /// prescribes and apply the event again in a new transaction.
    ///
    /// Fits failures that pass by themselves, such as a serialization failure
    /// or a deadlock. When the policy has no retries left, the run ends with
    /// [`RetryExhausted`](crate::projections::TransactionalProjectionError::RetryExhausted);
    /// the default policy allows none.
    Retry,
    /// Commit progress past the event without any effect, and count it in
    /// `skipped`.
    ///
    /// The event is not delivered again short of a reset, so choose this only
    /// for an event the read model can do without.
    Skip,
    /// End the run with [`ProjectionRunOutcome::Stopped`](crate::projections::ProjectionRunOutcome::Stopped),
    /// leaving progress before the event.
    ///
    /// The next run begins at the same event. Fits an orderly pause.
    Stop,
    /// End the run with
    /// [`TransactionalProjectionError::Application`](crate::projections::TransactionalProjectionError::Application)
    /// or [`CommitRejected`](crate::projections::TransactionalProjectionError::CommitRejected),
    /// leaving progress before the event.
    ///
    /// The next run begins at the same event. This is the default answer.
    Fatal,
}

/// What a failure hook is told about a failed application or rejected commit: the
/// event's position, the error and which attempt this was.
///
/// The runner builds the value; [`new`](Self::new) is public so that a test
/// can call `on_error` directly.
#[derive(Debug)]
pub struct ProjectionFailureContext<'a, E> {
    position: DeliveryPosition,
    error: &'a E,
    attempt: AttemptNumber,
}

impl<'a, E> ProjectionFailureContext<'a, E> {
    /// Creates a failure context, for calling `on_error` in a test.
    pub fn new(position: DeliveryPosition, error: &'a E, attempt: AttemptNumber) -> Self {
        Self {
            position,
            error,
            attempt,
        }
    }

    /// Returns the delivery position of the event that failed.
    pub fn position(&self) -> DeliveryPosition {
        self.position
    }

    /// Returns the error from `apply` or `COMMIT`.
    pub fn error(&self) -> &'a E {
        self.error
    }

    /// Returns which attempt at this event failed, counting from 1.
    pub fn attempt(&self) -> AttemptNumber {
        self.attempt
    }
}

/// A read model maintained by the transactional runner.
///
/// An implementor names the projection, says how a stored event is decoded,
/// and applies one event through a transaction the runner owns. The runner
/// calls [`decode`](Self::decode) once per pending event, then
/// [`apply`](Self::apply) once per attempt, in delivery order and never concurrently.
///
/// The runner guarantees that everything `apply` writes through the given
/// transaction commits together with the projector's progress, so an event
/// takes effect exactly once. In return, `apply` must not commit or roll back
/// that transaction and must not write to the read model through any other
/// connection. A rollback does not undo what `apply` changed in `self`, so keep
/// decisions in the database, or restore in-memory state in
/// [`on_error`](Self::on_error) and [`on_commit_error`](Self::on_commit_error).
///
/// The [module documentation](crate::projections) has a complete implementation.
pub trait PostgresProjector: Send {
    /// The type [`decode`](Self::decode) produces and [`apply`](Self::apply)
    /// consumes.
    ///
    /// With the default `decode` it is deserialized from the stored JSON
    /// payload, so it is usually the event type the commands write, or a type
    /// with the same serialized shape.
    type Event: DeserializeOwned + Send + Sync;
    /// The error [`apply`](Self::apply) returns, typically `sqlx::Error`.
    type Error: Error + Send + Sync + 'static;
    /// The action [`apply`](Self::apply) hands back for the runner to execute
    /// after the commit. Use [`NoopAfterCommit`] when there is none.
    type AfterCommit: AfterCommit;

    /// Returns the projection's name, which must never change.
    ///
    /// The name is the key of the progress row and of the leadership lock.
    /// Under a different name the projector starts from the first event and
    /// leaves the old progress row behind.
    fn name(&self) -> &ProjectorName;

    /// Turns a stored event into [`Self::Event`].
    ///
    /// The default deserializes the envelope's JSON payload and ignores the
    /// rest. Override it to choose a decoding by the stored event type name,
    /// the stream ID or the metadata, which the envelope also carries.
    ///
    /// # Errors
    ///
    /// Any error ends the run with
    /// [`TransactionalProjectionError::Decode`](crate::projections::TransactionalProjectionError::Decode)
    /// and is not offered to [`on_error`](Self::on_error). Every later run
    /// fails at the same event until `decode` accepts the stored payload.
    fn decode(
        &self,
        envelope: &PersistedEventEnvelope,
    ) -> Result<Self::Event, BoxedProjectionError> {
        serde_json::from_str(envelope.payload().get())
            .map_err(|error| -> BoxedProjectionError { Box::new(error) })
    }

    /// Applies one event to the read model through `tx`.
    ///
    /// `position` is the event's place in the source's delivery sequence. Run
    /// your SQL against `tx`; the runner then stores the new progress in the
    /// same transaction and commits. Because an effect is never committed twice,
    /// the SQL needs no idempotency guard such as `ON CONFLICT`. The returned
    /// action runs after the commit.
    ///
    /// # Errors
    ///
    /// An error rolls the transaction back and is passed to
    /// [`on_error`](Self::on_error), whose answer decides what happens next.
    fn apply<'a, 'c>(
        &'a mut self,
        event: &'a Self::Event,
        position: DeliveryPosition,
        tx: &'a mut Transaction<'c, Postgres>,
    ) -> impl Future<Output = Result<Self::AfterCommit, Self::Error>> + Send + 'a
    where
        'c: 'a;

    /// Decides what the runner does after [`apply`](Self::apply) failed.
    ///
    /// The default answers [`ProjectionFailureDecision::Fatal`]. The context
    /// carries the error, the position and the attempt number, so an
    /// implementation can, for example, retry a serialization failure and fail
    /// on everything else. The method is also the place to restore in-memory
    /// state that the failed `apply` changed.
    fn on_error(
        &mut self,
        failure: ProjectionFailureContext<'_, Self::Error>,
    ) -> ProjectionFailureDecision {
        let _ = failure;
        ProjectionFailureDecision::Fatal
    }

    /// Decides what to do when PostgreSQL definitively rejects the commit
    /// after a successful `apply`, for example on a deferred constraint.
    /// The failed attempt has rolled back. A retry shares the same budget
    /// and attempt counter as [`on_error`](Self::on_error).
    ///
    /// For `Error = sqlx::Error` the default delegates to `on_error`. Other
    /// error types default to [`ProjectionFailureDecision::Fatal`]; override
    /// this hook to classify database errors separately. Neither hook runs
    /// for an indeterminate commit or a failed commit of a skip.
    fn on_commit_error(
        &mut self,
        failure: ProjectionFailureContext<'_, sqlx::Error>,
    ) -> ProjectionFailureDecision {
        let error: &dyn std::any::Any = failure.error();
        match error.downcast_ref::<Self::Error>() {
            Some(error) => self.on_error(ProjectionFailureContext::new(
                failure.position(),
                error,
                failure.attempt(),
            )),
            None => ProjectionFailureDecision::Fatal,
        }
    }
}

/// The statements that empty a read model so that it can be rebuilt.
///
/// [`reset_transactional_projection`](crate::projections::reset_transactional_projection) and
/// [`reset_and_replay_transactional_projection`](crate::projections::reset_and_replay_transactional_projection)
/// call [`reset`](Self::reset) inside the transaction that also deletes the
/// projector's progress, so the read model is never empty with old progress or
/// full with none.
///
/// # Examples
///
/// ```
/// use eventcore_postgres::projections::{Postgres, PostgresProjectionReset, Transaction};
///
/// /// Empties the `catalog` table.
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
/// ```
pub trait PostgresProjectionReset: Send {
    /// The error [`reset`](Self::reset) returns, typically `sqlx::Error`.
    type Error: Error + Send + Sync + 'static;

    /// Empties or reinitializes the read model through `tx`.
    ///
    /// Do not commit or roll back `tx`. It runs also when the projector has no
    /// progress yet.
    ///
    /// # Errors
    ///
    /// An error rolls the transaction back, leaving the read model and the
    /// progress untouched, and is reported as
    /// [`ProjectionResetError::Callback`](crate::projections::ProjectionResetError::Callback).
    fn reset<'a, 'c>(
        &'a mut self,
        tx: &'a mut Transaction<'c, Postgres>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a
    where
        'c: 'a;
}
