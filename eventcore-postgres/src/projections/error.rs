use std::error::Error;

use eventcore_types::{DeliveryPosition, DeliverySourceId, ProjectionSelectionId, ProjectorName};
use thiserror::Error;

// An absent or malformed SQLSTATE is not proof of rollback. Neither are
// success, connection exceptions (class 08) or completion unknown (40003).
fn rejection_code(code: &str) -> bool {
    code.len() == 5
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && !code.starts_with("00")
        && !code.starts_with("08")
        && code != "40003"
}

pub(super) fn commit_rejected(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|db| db.try_downcast_ref::<sqlx_postgres::PgDatabaseError>())
        .is_some_and(|db| {
            db.severity() == sqlx_postgres::PgSeverity::Error && rejection_code(db.code())
        })
}

/// A boxed error of any type, used as the `source` of the projection error
/// variants.
///
/// The runner cannot name your projector's error type or the source's in its
/// own error enum, so it boxes them. Recover the original with
/// `downcast_ref` when you need to inspect
/// it.
pub type BoxedProjectionError = Box<dyn Error + Send + Sync>;

/// Why a transactional projection run ended without a
/// [`ProjectionRunOutcome`](crate::projections::ProjectionRunOutcome).
///
/// Returned by [`run_transactional_projection`](crate::projections::run_transactional_projection)
/// and by the methods of [`PostgresProjectionStore`](crate::projections::PostgresProjectionStore).
/// Every variant ends the run; the runner retries nothing except an event
/// whose `on_error` or `on_commit_error` asks for it. Unless a
/// variant says otherwise, the transaction of the event in progress was rolled
/// back, the stored progress still points before that event, and the next run
/// starts there. The enum is `#[non_exhaustive]`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TransactionalProjectionError {
    /// Another runner holds the leadership lock for this projector name.
    ///
    /// This is the normal result on a standby instance. Try again later.
    #[error("transactional projection leadership is busy")]
    LeadershipBusy,
    /// The connection that holds the leadership lock failed.
    ///
    /// Raised when that connection cannot be obtained from the destination
    /// pool (after the pool's acquire timeout when the pool is exhausted), when
    /// the lock query or a `BEGIN` fails, or when a rollback fails. The lock
    /// and the ability to write are tied to the same connection. Run again;
    /// if the pool was exhausted, enlarge it. A failure during final lock
    /// release is logged instead of replacing the run's result.
    #[error("transactional projection leadership was lost")]
    LeadershipLost {
        /// Underlying database error.
        #[source]
        source: BoxedProjectionError,
    },
    /// The source could not report its high-water mark or return a page of
    /// events.
    ///
    /// `source` is the [`ProjectionSource::Error`](eventcore_types::ProjectionSource::Error),
    /// for [`PostgresProjectionSource`](crate::projections::PostgresProjectionSource) a
    /// [`PostgresProjectionSourceError`](crate::projections::PostgresProjectionSourceError). A
    /// missing delivery table means the source migration has not run.
    #[error("transactional projection source failed")]
    Source {
        /// Underlying source error.
        #[source]
        source: BoxedProjectionError,
    },
    /// [`PostgresProjector::decode`](crate::projections::PostgresProjector::decode) returned
    /// an error for the selected event at `position`.
    ///
    /// The error is not offered to `on_error`, and every later run fails at the
    /// same event until a `decode` that accepts the stored payload is deployed.
    #[error("transactional projection could not decode event at position {position:?}")]
    Decode {
        /// Position of the malformed selected envelope.
        position: DeliveryPosition,
        /// Underlying deserialization error.
        #[source]
        source: BoxedProjectionError,
    },
    /// `apply` failed for the event at `position` and `on_error` answered
    /// [`Fatal`](crate::projections::ProjectionFailureDecision::Fatal), which is the default.
    ///
    /// `source` is the projector's error. Fix the cause and run again.
    #[error("transactional projection application failed at position {position:?}")]
    Application {
        /// Failed position.
        position: DeliveryPosition,
        /// Underlying application error.
        #[source]
        source: BoxedProjectionError,
    },
    /// A failure hook answered [`Retry`](crate::projections::ProjectionFailureDecision::Retry)
    /// when the [`ProjectionRetryPolicy`](crate::projections::ProjectionRetryPolicy) had no
    /// retries left.
    ///
    /// With the default policy of zero retries this happens on the first
    /// `Retry`, with `attempts` equal to 1.
    #[error("transactional projection retries exhausted at position {position:?} after {attempts} attempt(s){}", if *.attempts == 1 { " (max_retries = 0; configure with_retry_policy to enable retries)" } else { "" })]
    RetryExhausted {
        /// Failed position.
        position: DeliveryPosition,
        /// Total application invocations, including the initial attempt.
        attempts: u32,
        /// Last application or commit error.
        #[source]
        source: BoxedProjectionError,
    },
    /// The progress row could not be read or written while the event at
    /// `position` was being processed.
    ///
    /// `source` is the database error. A missing
    /// `eventcore_projection_progress` table means the destination migration
    /// has not run.
    #[error("transactional projection progress operation failed at position {position:?}")]
    Progress {
        /// Delivery position whose transaction remains pending.
        position: DeliveryPosition,
        /// Underlying database error.
        #[source]
        source: BoxedProjectionError,
    },
    /// The destination schema migration failed. Check privileges and the database error.
    #[error("failed to migrate projection destination")]
    MigrationFailed {
        /// Original SQLx error.
        #[source]
        source: sqlx::Error,
    },
    /// A progress operation outside any event's transaction failed.
    ///
    /// The run returns it when loading the stored progress at startup fails.
    /// [`PostgresProjectionStore::new`](crate::projections::PostgresProjectionStore::new)
    /// returns it when the pool cannot connect, and
    /// [`progress`](crate::projections::PostgresProjectionStore::progress) when the
    /// query fails or the stored row is invalid.
    #[error("transactional projection progress storage operation failed")]
    ProgressStore {
        /// Underlying database error.
        #[source]
        source: BoxedProjectionError,
    },
    /// PostgreSQL rejected the event commit and `on_commit_error` returned
    /// `Fatal`, or the commit recording a skip was itself rejected. Neither
    /// the effect nor progress was committed. No after-commit action ran.
    #[error("transactional projection commit rejected at position {position:?}")]
    CommitRejected {
        /// Failed position.
        position: DeliveryPosition,
        /// The database's response to `COMMIT`.
        #[source]
        source: sqlx::Error,
    },
    /// The connection failed or the server could not confirm the outcome of
    /// `COMMIT`. Neither failure hook runs; no automatic retry is safe.
    ///
    /// A fresh run checks durable progress. An application commits its effect
    /// and progress together; a skip commits only progress. The runner discards
    /// this attempt's after-commit action. If progress did not advance, a new
    /// attempt may still apply the event and run its own action.
    #[error("transactional projection commit acknowledgement is indeterminate")]
    CommitIndeterminate {
        /// Position whose transaction may or may not have committed.
        position: DeliveryPosition,
        /// Underlying database error.
        #[source]
        source: BoxedProjectionError,
    },
    /// The stored progress was recorded under a different
    /// [`DeliverySourceId`](eventcore_types::DeliverySourceId) than this run
    /// was given.
    ///
    /// Positions from one source mean nothing in another, so the runner refuses
    /// to continue. Correct the configured source, or reset the projection
    /// under the persisted identifiers with
    /// [`reset_transactional_projection`](crate::projections::reset_transactional_projection).
    #[error("transactional projection source identity does not match {projector}")]
    SourceIdentityMismatch {
        /// Projector whose durable identity was incompatible.
        projector: ProjectorName,
        /// Source identity persisted with durable progress.
        persisted: DeliverySourceId,
        /// Source identity configured for this invocation.
        configured: DeliverySourceId,
    },
    /// The stored progress was recorded under a different
    /// [`ProjectionSelectionId`](eventcore_types::ProjectionSelectionId) than
    /// this run's selection has.
    ///
    /// Correct the selection, or, to move the projector to the new selection,
    /// reset it under the persisted identifiers with
    /// [`reset_transactional_projection`](crate::projections::reset_transactional_projection)
    /// and run again.
    #[error("transactional projection selection identity does not match {projector}")]
    SelectionIdentityMismatch {
        /// Projector whose durable identity was incompatible.
        projector: ProjectorName,
        /// Selection identity persisted with durable progress.
        persisted: ProjectionSelectionId,
        /// Selection identity configured for this invocation.
        configured: ProjectionSelectionId,
    },
    /// The event at `committed_position` was committed, and its
    /// [`AfterCommit`](crate::projections::AfterCommit) action then returned an error.
    ///
    /// Unlike the other variants, progress has moved past the event: the read
    /// model is current through `committed_position`, and no later run repeats
    /// the action. Make up for the missed action yourself if it matters.
    #[error(
        "transactional projection after-commit action failed at position {committed_position:?}"
    )]
    AfterCommitFailed {
        /// Already committed position.
        committed_position: DeliveryPosition,
        /// Underlying hook error.
        #[source]
        source: BoxedProjectionError,
    },
}

/// Why [`reset_transactional_projection`](crate::projections::reset_transactional_projection)
/// failed.
///
/// Unless a variant says otherwise, the reset transaction was rolled back and
/// the read model and progress are unchanged. The enum is `#[non_exhaustive]`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ProjectionResetError {
    /// Another runner or reset holds the leadership lock for this projector
    /// name.
    ///
    /// Stop the running projection first, then reset.
    #[error("transactional projection reset leadership is busy")]
    Busy,
    /// The connection that holds the leadership lock failed while the reset
    /// was starting, rolling back, or releasing the lock.
    ///
    /// The release happens after the commit, so this variant does not prove
    /// that the reset was rolled back. Check the read model and the progress
    /// row before deciding what to do next.
    #[error("transactional projection reset leadership was lost")]
    LeadershipLost {
        /// Underlying database error.
        #[source]
        source: BoxedProjectionError,
    },
    /// The stored progress was recorded under a different source identifier
    /// than the reset was given. Nothing was reset.
    ///
    /// Pass the persisted identifier, which the variant carries.
    #[error("transactional projection reset source identity does not match {projector}")]
    SourceIdentityMismatch {
        /// Projector whose durable identity was incompatible.
        projector: ProjectorName,
        /// Source identity persisted with durable progress.
        persisted: DeliverySourceId,
        /// Source identity configured for this reset.
        configured: DeliverySourceId,
    },
    /// The stored progress was recorded under a different selection identifier
    /// than the reset was given. Nothing was reset.
    ///
    /// Pass the persisted identifier, which the variant carries.
    #[error("transactional projection reset selection identity does not match {projector}")]
    SelectionIdentityMismatch {
        /// Projector whose durable identity was incompatible.
        projector: ProjectorName,
        /// Selection identity persisted with durable progress.
        persisted: ProjectionSelectionId,
        /// Selection identity configured for this reset.
        configured: ProjectionSelectionId,
    },
    /// Your [`PostgresProjectionReset::reset`](crate::projections::PostgresProjectionReset::reset)
    /// returned an error.
    ///
    /// Its changes were rolled back with the rest of the transaction. `source`
    /// is the error it returned.
    #[error("transactional projection reset callback failed")]
    Callback {
        /// Underlying application error.
        #[source]
        source: BoxedProjectionError,
    },
    /// Reading or deleting the progress row failed before the commit.
    ///
    /// Run the reset again.
    #[error("transactional projection reset progress operation failed")]
    Progress {
        /// Underlying database error.
        #[source]
        source: BoxedProjectionError,
    },
    /// PostgreSQL rejected `COMMIT`. Neither the read model nor progress was reset.
    #[error("transactional projection reset commit rejected")]
    CommitRejected {
        /// The database's response to `COMMIT`.
        #[source]
        source: sqlx::Error,
    },
    /// The connection failed or PostgreSQL could not confirm the outcome of the reset.
    ///
    /// The read model and the progress are either both reset or both untouched.
    /// Inspect both before retrying. A missing progress row alone tells you
    /// nothing if there was no row before the reset.
    #[error("transactional projection reset commit acknowledgement is indeterminate")]
    CommitIndeterminate {
        /// Underlying database error.
        #[source]
        source: BoxedProjectionError,
    },
}

/// Why [`reset_and_replay_transactional_projection`](crate::projections::reset_and_replay_transactional_projection)
/// failed, and in which of its two phases.
///
/// The enum is `#[non_exhaustive]`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ProjectionResetAndReplayError {
    /// The reset phase failed, so the replay never started.
    ///
    /// See the inner [`ProjectionResetError`] for whether anything changed.
    #[error("transactional projection reset phase failed")]
    Reset(#[source] ProjectionResetError),
    /// The reset was committed and the replay then failed.
    ///
    /// The read model holds the events replayed so far and the progress row
    /// says how far that is. Fix the cause and finish with
    /// [`run_transactional_projection`](crate::projections::run_transactional_projection);
    /// do not reset again unless you want to start over.
    #[error("transactional projection replay phase failed")]
    Replay(#[source] TransactionalProjectionError),
}

#[cfg(test)]
mod tests {
    use super::rejection_code;

    #[test]
    fn a_missing_or_malformed_sqlstate_cannot_confirm_rollback() {
        for code in [
            "", "2350", "235050", "23_05", "xx000", "00000", "08007", "40003",
        ] {
            assert!(!rejection_code(code), "unexpected rejection: {code:?}");
        }
        for code in ["40001", "23505", "P0001", "XX000"] {
            assert!(rejection_code(code), "missed rejection: {code:?}");
        }
    }
}
