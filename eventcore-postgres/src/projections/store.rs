use std::num::NonZeroU64;

use eventcore_types::{DeliveryPosition, DeliverySourceId, ProjectionSelectionId, ProjectorName};
use sqlx_facade::{
    Acquire, Pool, Postgres, Row, Transaction,
    pool::PoolConnection,
    postgres::{PgPoolOptions, PgRow},
    query, query_scalar,
};

use super::{TransactionalProjectionError, migration::run_component_migration};
use crate::PostgresConfig;

const PROJECTION_DESTINATION_COMPONENT: &str = "projection-destination";
const PROJECTION_DESTINATION_VERSION: i64 = 2;
const PROJECTION_DESTINATION_MIGRATION: &str =
    include_str!("../../projection-migrations/0002_projection_destination.sql");
const PROJECTION_LEADER_NAMESPACE: &str = "eventcore:transactional-projection:";

/// How far a transactional projector has got, as stored beside its read model.
///
/// Returned by [`PostgresProjectionStore::progress`]. The row is written in the
/// same transaction as each event's effect, so the read model reflects exactly
/// the selected events up to [`position`](Self::position).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionProgress {
    source_id: DeliverySourceId,
    selection_id: ProjectionSelectionId,
    position: DeliveryPosition,
}

impl ProjectionProgress {
    /// Returns the identifier of the source the position refers to.
    pub fn source_id(&self) -> &DeliverySourceId {
        &self.source_id
    }

    /// Returns the identifier of the selection the projector ran with.
    pub fn selection_id(&self) -> &ProjectionSelectionId {
        &self.selection_id
    }

    /// Returns the delivery position of the last event committed or skipped.
    pub fn position(&self) -> DeliveryPosition {
        self.position
    }
}

/// The read-model side of a transactional projection: the database that holds
/// your read-model tables and one row of progress per projector.
///
/// The runner takes one connection from this store's pool per running
/// projector and keeps it for the whole run, holding the projector's leadership
/// lock on it and running every read-model transaction through it. Size the
/// pool for one such connection per projector plus your own queries, and
/// connect directly or through a pooler in session mode. The leadership lock is
/// a session-scoped advisory lock derived from the projector name; it is not
/// the lock `eventcore::run_projection` takes for the same name.
///
/// Call [`migrate`](Self::migrate) once before the first run. A clone shares
/// the pool.
#[derive(Debug, Clone)]
pub struct PostgresProjectionStore {
    pool: Pool<Postgres>,
}

impl PostgresProjectionStore {
    /// Connects to the read-model database with the default
    /// [`PostgresConfig`]: 10 connections, a 30 second acquire timeout and a
    /// 600 second idle timeout.
    ///
    /// There is no `with_config`; for other settings build the pool yourself
    /// and use [`from_pool`](Self::from_pool). The schema is not touched.
    ///
    /// # Errors
    ///
    /// Returns [`TransactionalProjectionError::ProgressStore`] if the pool
    /// cannot connect.
    pub async fn new<S: Into<String>>(
        connection_string: S,
    ) -> Result<Self, TransactionalProjectionError> {
        let config = PostgresConfig::default();
        let max_connections: std::num::NonZeroU32 = config.max_connections.into();
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.get())
            .acquire_timeout(config.acquire_timeout)
            .idle_timeout(config.idle_timeout)
            .connect(&connection_string.into())
            .await
            .map_err(progress_error)?;
        Ok(Self::from_pool(pool))
    }

    /// Wraps an `sqlx` pool that you built, without connecting.
    ///
    /// Pass the pool your application already uses for the read model to share
    /// it, keeping in mind the connection each running projector pins.
    pub fn from_pool(pool: Pool<Postgres>) -> Self {
        Self { pool }
    }

    /// Creates the `eventcore_projection_progress` table if it does not exist.
    ///
    /// The migration is recorded in `eventcore_projection_schema_versions`,
    /// apart from the SQLx ledger, and changes nothing when already applied.
    /// The connecting role must be allowed to create tables even then, because
    /// the ledger table is created with `CREATE TABLE IF NOT EXISTS` before
    /// the check ([#143](https://github.com/jwilger/eventcore/issues/143)); calling it on
    /// every start is safe only under such a role. It does not create your
    /// read-model tables. At run time the application's role needs `SELECT`, `INSERT`,
    /// `UPDATE` and `DELETE` on the progress table.
    ///
    /// # Errors
    ///
    /// Returns [`TransactionalProjectionError::ProgressStore`] if a statement
    /// fails; the transaction is rolled back.
    pub async fn migrate(&self) -> Result<(), TransactionalProjectionError> {
        run_component_migration(
            &self.pool,
            PROJECTION_DESTINATION_COMPONENT,
            PROJECTION_DESTINATION_VERSION,
            PROJECTION_DESTINATION_MIGRATION,
        )
        .await
        .map_err(progress_error)
    }

    /// Returns the stored progress of `projector`, or `None` if it has not yet
    /// committed or skipped an event, or was reset.
    ///
    /// The query does not take leadership, so it is safe to call for
    /// monitoring while the projector runs.
    ///
    /// # Errors
    ///
    /// Returns [`TransactionalProjectionError::ProgressStore`] if the query
    /// fails, which includes a destination that was not migrated, or if the
    /// stored row holds an invalid identifier or position.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use eventcore_postgres::projections::{PostgresProjectionStore, ProjectorName};
    ///
    /// # async fn example(destination: PostgresProjectionStore) -> Result<(), Box<dyn std::error::Error>> {
    /// let name = ProjectorName::try_new("catalog-v1")?;
    /// match destination.progress(&name).await? {
    ///     Some(progress) => println!("applied through {}", progress.position().get()),
    ///     None => println!("nothing applied yet"),
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn progress(
        &self,
        projector: &ProjectorName,
    ) -> Result<Option<ProjectionProgress>, TransactionalProjectionError> {
        let row = query(
            "SELECT source_id, selection_id, last_position \
             FROM eventcore_projection_progress WHERE projector_name = $1",
        )
        .bind(projector.as_ref())
        .fetch_optional(&self.pool)
        .await
        .map_err(progress_error)?;

        row.map(progress_from_row).transpose()
    }

    pub(crate) async fn acquire_leader(
        &self,
        projector: &ProjectorName,
    ) -> Result<ProjectionLeader, TransactionalProjectionError> {
        let mut connection = self.pool.acquire().await.map_err(leadership_error)?;
        connection.close_on_drop();
        let lock_key = projection_lock_key(projector);
        let acquired: bool = query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(lock_key)
            .fetch_one(&mut *connection)
            .await
            .map_err(leadership_error)?;
        if !acquired {
            let _ = connection.close().await;
            return Err(TransactionalProjectionError::LeadershipBusy);
        }

        Ok(ProjectionLeader {
            connection: Some(connection),
            lock_key,
        })
    }
}

pub(crate) struct ProjectionLeader {
    connection: Option<PoolConnection<Postgres>>,
    lock_key: i64,
}

impl ProjectionLeader {
    pub(crate) async fn begin(
        &mut self,
    ) -> Result<Transaction<'_, Postgres>, TransactionalProjectionError> {
        self.connection_mut()?
            .begin()
            .await
            .map_err(leadership_error)
    }

    pub(crate) async fn load_progress(
        transaction: &mut Transaction<'_, Postgres>,
        projector: &ProjectorName,
    ) -> Result<Option<ProjectionProgress>, TransactionalProjectionError> {
        let row = query(
            "SELECT source_id, selection_id, last_position \
             FROM eventcore_projection_progress WHERE projector_name = $1 FOR UPDATE",
        )
        .bind(projector.as_ref())
        .fetch_optional(&mut **transaction)
        .await
        .map_err(progress_error)?;
        row.map(progress_from_row).transpose()
    }

    pub(crate) async fn advance_progress(
        transaction: &mut Transaction<'_, Postgres>,
        projector: &ProjectorName,
        source_id: &DeliverySourceId,
        selection_id: &ProjectionSelectionId,
        position: DeliveryPosition,
    ) -> Result<(), TransactionalProjectionError> {
        let position = i64::try_from(position.get()).map_err(|error| {
            TransactionalProjectionError::ProgressStore {
                source: Box::new(error),
            }
        })?;
        let _ = query(
            "INSERT INTO eventcore_projection_progress \
             (projector_name, source_id, selection_id, last_position) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (projector_name) DO UPDATE SET \
             source_id = EXCLUDED.source_id, selection_id = EXCLUDED.selection_id, \
             last_position = EXCLUDED.last_position, updated_at = NOW()",
        )
        .bind(projector.as_ref())
        .bind(source_id.as_ref())
        .bind(selection_id.as_ref())
        .bind(position)
        .execute(&mut **transaction)
        .await
        .map_err(progress_error)?;
        Ok(())
    }

    pub(crate) async fn delete_progress(
        transaction: &mut Transaction<'_, Postgres>,
        projector: &ProjectorName,
    ) -> Result<(), TransactionalProjectionError> {
        let _ = query("DELETE FROM eventcore_projection_progress WHERE projector_name = $1")
            .bind(projector.as_ref())
            .execute(&mut **transaction)
            .await
            .map_err(progress_error)?;
        Ok(())
    }

    pub(crate) async fn release_best_effort(self, projector: &ProjectorName) {
        if let Err(error) = self.release().await {
            tracing::warn!(projector = %projector, error = ?error, "Failed to release projection leadership");
        }
    }

    pub(crate) async fn release(mut self) -> Result<(), TransactionalProjectionError> {
        let Some(mut connection) = self.connection.take() else {
            return Ok(());
        };
        let _: bool = query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(self.lock_key)
            .fetch_one(&mut *connection)
            .await
            .map_err(leadership_error)?;
        connection.close().await.map_err(leadership_error)
    }

    fn connection_mut(
        &mut self,
    ) -> Result<&mut PoolConnection<Postgres>, TransactionalProjectionError> {
        self.connection
            .as_mut()
            .ok_or_else(|| TransactionalProjectionError::LeadershipLost {
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "projection leader connection is unavailable",
                )),
            })
    }
}

fn progress_from_row(row: PgRow) -> Result<ProjectionProgress, TransactionalProjectionError> {
    let source_id: String = row.try_get("source_id").map_err(progress_error)?;
    let selection_id: String = row.try_get("selection_id").map_err(progress_error)?;
    let position: i64 = row.try_get("last_position").map_err(progress_error)?;
    let source_id = DeliverySourceId::try_new(source_id).map_err(|error| {
        TransactionalProjectionError::ProgressStore {
            source: Box::new(error),
        }
    })?;
    let selection_id = ProjectionSelectionId::try_new(selection_id).map_err(|error| {
        TransactionalProjectionError::ProgressStore {
            source: Box::new(error),
        }
    })?;
    let position = u64::try_from(position)
        .ok()
        .and_then(NonZeroU64::new)
        .map(DeliveryPosition::new)
        .ok_or_else(|| TransactionalProjectionError::ProgressStore {
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "projection progress position must be positive",
            )),
        })?;

    Ok(ProjectionProgress {
        source_id,
        selection_id,
        position,
    })
}

fn progress_error(error: sqlx::Error) -> TransactionalProjectionError {
    TransactionalProjectionError::ProgressStore {
        source: Box::new(error),
    }
}

fn leadership_error(error: sqlx::Error) -> TransactionalProjectionError {
    TransactionalProjectionError::LeadershipLost {
        source: Box::new(error),
    }
}

fn projection_lock_key(projector: &ProjectorName) -> i64 {
    stable_fnv1a(&format!("{PROJECTION_LEADER_NAMESPACE}{projector}"))
}

fn stable_fnv1a(value: &str) -> i64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001B3;

    let mut hash = FNV_OFFSET_BASIS;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash as i64
}

#[cfg(test)]
mod tests {
    use eventcore_types::ProjectorName;

    use super::projection_lock_key;

    // Break caught: combining bytes with OR instead of XOR maps these two ordinary projector
    // names to the same database-wide advisory lock and creates a false leadership conflict.
    #[test]
    fn distinct_projector_names_do_not_share_their_leadership_key() {
        let left = ProjectorName::try_new("b").expect("left projector name should be valid");
        let right = ProjectorName::try_new("c").expect("right projector name should be valid");

        assert_ne!(projection_lock_key(&left), projection_lock_key(&right));
    }
}
