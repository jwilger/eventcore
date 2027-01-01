//! Public contract tests for transactional PostgreSQL projections.

#[path = "common/fixture_lifecycle.rs"]
mod fixture_lifecycle;

use std::collections::VecDeque;
use std::env;
use std::future::Future;
use std::num::{NonZeroU32, NonZeroU64};
use std::panic::resume_unwind;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eventcore_postgres::{
    AfterCommit, BoxedProjectionError, NoopAfterCommit, PostgresProjectionConfig,
    PostgresProjectionMode, PostgresProjectionSource, PostgresProjectionSourceError,
    PostgresProjectionStore, PostgresProjector, ProjectionConfigurationError,
    ProjectionFailureContext, ProjectionFailureDecision, ProjectionPollSleeper,
    ProjectionRetryPolicy, ProjectionRetrySleeper, ProjectionRunOutcome,
    TransactionalProjectionError, run_transactional_projection,
};
use eventcore_testing::{
    AFTER_COMMIT_FAILURE_SENTINEL, ProjectionApplicationBehavior, ProjectionAttemptObservation,
    ProjectionFailureObservation, ProjectionFixedHighWaterObservation, ProjectionHookLogEntry,
    ProjectionLeadershipLossObservation, ProjectionLeadershipObservation,
    ProjectionProgressObservation, ProjectionRunOutcome as ContractRunOutcome,
    TransactionalProjectionExecutionFixture, TransactionalProjectionFixture,
    after_commit_failure_contract, after_commit_ordering_and_rollback_contract,
    commit_acknowledgement_loss_contract, empty_source_identity_validation_contract,
    empty_source_selection_identity_validation_contract, explicit_skip_contract,
    exponential_retry_backoff_contract, fatal_leaves_position_pending_contract,
    finite_overflow_retry_backoff_contract, fixed_high_watermark_contract,
    initially_empty_batch_contract, leadership_loss_fencing_contract,
    malformed_selected_input_contract, multi_page_batch_drain_contract,
    mutation_failure_rolls_back_contract, no_match_batch_contract,
    no_match_identity_validation_contract, no_match_selection_identity_validation_contract,
    overlapping_leadership_contract, progress_failure_rolls_back_contract,
    restart_resumes_from_committed_position_contract, retry_exhaustion_contract,
    retry_reloads_progress_contract, selection_identity_mismatch_contract,
    source_identity_mismatch_contract, stop_leaves_position_pending_contract,
    trailing_unselected_frontier_contract, transactional_projection_contract,
    transient_retry_success_contract,
};
use eventcore_types::{
    AttemptNumber, BatchSize, DeliveryPosition, DeliverySourceId, DeliveryUpperBound, Event,
    EventStore, EventTypeName, PersistedEventEnvelope, ProjectionSelection, ProjectionSelectionId,
    ProjectionSource, ProjectionStreamFilter, ProjectorCoordinator, ProjectorName, StreamId,
    StreamVersion, StreamWrites,
};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Postgres, Transaction, postgres::PgPoolOptions, query, query_scalar};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Barrier, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;

const RUN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct IsolatedTestDatabase {
    pool: Option<Pool<Postgres>>,
    schema: String,
    connection_string: String,
}

impl IsolatedTestDatabase {
    fn pool(&self) -> &Pool<Postgres> {
        self.pool
            .as_ref()
            .expect("isolated database should be initialized")
    }

    fn clone_pool(&self) -> Pool<Postgres> {
        self.pool().clone()
    }

    fn plan() -> Self {
        let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".to_string());
        let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".to_string());
        Self {
            pool: None,
            schema: format!("eventcore_transactional_test_{}", Uuid::now_v7().simple()),
            connection_string: format!("postgres://postgres:postgres@{host}:{port}/postgres"),
        }
    }

    async fn initialize(&mut self) -> Result<(), sqlx::Error> {
        let admin_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.connection_string)
            .await?;
        let _ = query(&format!("CREATE SCHEMA {}", self.schema))
            .execute(&admin_pool)
            .await?;
        admin_pool.close().await;
        let schema_for_pool = self.schema.clone();
        self.pool = Some(
            PgPoolOptions::new()
                .max_connections(10)
                .after_connect(move |connection, _metadata| {
                    let schema = schema_for_pool.clone();
                    Box::pin(async move {
                        let _ = query("SELECT set_config('search_path', $1, false)")
                            .bind(schema)
                            .execute(connection)
                            .await?;
                        Ok(())
                    })
                })
                .connect(&self.connection_string)
                .await?,
        );
        Ok(())
    }

    async fn cleanup(&mut self) -> Result<(), sqlx::Error> {
        if let Some(pool) = self.pool.take() {
            pool.close().await;
        }
        let cleanup_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.connection_string)
            .await?;
        let _ = query(&format!("DROP SCHEMA IF EXISTS {} CASCADE", self.schema))
            .execute(&cleanup_pool)
            .await?;
        cleanup_pool.close().await;
        Ok(())
    }
}

fn selection() -> ProjectionSelection {
    ProjectionSelection::try_new(
        ProjectionSelectionId::try_new("invoice-effects-v1")
            .expect("fixture selection identity should be valid"),
        ProjectionStreamFilter::All,
        vec![EventTypeName::try_new("invoice-issued").expect("fixture event type should be valid")],
    )
    .expect("fixture selection should be valid")
}

fn source_id() -> DeliverySourceId {
    DeliverySourceId::try_new("postgres-primary").expect("fixture source ID should be valid")
}

#[derive(Clone, Deserialize, Serialize)]
struct InvoiceIssued {
    stream_id: StreamId,
}

impl Event for InvoiceIssued {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "invoice-issued"
    }
}

#[derive(Debug, Error)]
enum FixtureError {
    #[error("event store operation failed")]
    EventStore(#[from] eventcore_types::EventStoreError),
    #[error("postgres operation failed")]
    Sql(#[from] sqlx::Error),
    #[error("fixture transport operation failed")]
    Io(#[from] std::io::Error),
    #[error("projection source operation failed")]
    Source(#[from] PostgresProjectionSourceError),
    #[error("transactional projection run failed")]
    Runner(#[from] TransactionalProjectionError),
    #[error("transactional projection run exceeded its fixture timeout")]
    TimedOut,
    #[error("commit acknowledgement proxy failed: {0}")]
    CommitAcknowledgementProxy(String),
    #[error("fixture task failed")]
    Task(#[from] tokio::task::JoinError),
}

struct AbortOnDrop<T> {
    task: Option<JoinHandle<T>>,
}

impl<T> AbortOnDrop<T> {
    fn new(task: JoinHandle<T>) -> Self {
        Self { task: Some(task) }
    }

    fn task_mut(&mut self) -> &mut JoinHandle<T> {
        self.task.as_mut().expect("owned task should be present")
    }

    async fn abort_and_join(&mut self) {
        let Some(task) = self.task.take() else {
            return;
        };
        task.abort();
        let _ = timeout(RUN_TIMEOUT, task).await;
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

struct CommitObservation {
    pool: Pool<Postgres>,
    projector_name: ProjectorName,
    source_id: DeliverySourceId,
    selection_id: ProjectionSelectionId,
    position: DeliveryPosition,
}

struct CommitAcknowledgementProxy {
    backend_pid: i32,
    store: PostgresProjectionStore,
    confirmation: tokio::sync::Mutex<Option<oneshot::Receiver<Result<(), String>>>>,
    task: AbortOnDrop<()>,
}

impl CommitAcknowledgementProxy {
    async fn start(
        database: &IsolatedTestDatabase,
        observation: CommitObservation,
    ) -> Result<Self, FixtureError> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let proxy_address = listener.local_addr()?;
        let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".to_string());
        let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".to_string());
        let target = format!("{host}:{port}");
        let (confirmation_sender, confirmation_receiver) = oneshot::channel();
        let task = AbortOnDrop::new(tokio::spawn(async move {
            let result = run_commit_acknowledgement_proxy(listener, target, observation).await;
            let _ = confirmation_sender.send(result);
        }));

        let schema = database.schema.clone();
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .after_connect(move |connection, _metadata| {
                let schema = schema.clone();
                Box::pin(async move {
                    let _ = query("SELECT set_config('search_path', $1, false)")
                        .bind(schema)
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&format!(
                "postgres://postgres:postgres@{proxy_address}/postgres?sslmode=disable"
            ))
            .await?;

        let backend_pid = query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&pool)
            .await?;
        Ok(Self {
            backend_pid,
            store: PostgresProjectionStore::from_pool(pool),
            confirmation: tokio::sync::Mutex::new(Some(confirmation_receiver)),
            task,
        })
    }

    async fn await_committed_observation(&self) -> Result<(), FixtureError> {
        let receiver = self.confirmation.lock().await.take().ok_or_else(|| {
            FixtureError::CommitAcknowledgementProxy(
                "commit acknowledgement observation was awaited more than once".to_string(),
            )
        })?;
        let result = timeout(RUN_TIMEOUT, receiver)
            .await
            .map_err(|_| FixtureError::TimedOut)?
            .map_err(|_| {
                FixtureError::CommitAcknowledgementProxy(
                    "proxy exited without a commit acknowledgement observation".to_string(),
                )
            })?;
        result.map_err(FixtureError::CommitAcknowledgementProxy)
    }

    async fn shutdown(mut self) {
        self.task.abort_and_join().await;
    }
}

// Closing the proxy's socket does not synchronously release the server's
// session advisory lock. Observe the single proxied backend from a direct
// connection before attempting recovery, without retrying the runner.
async fn wait_for_disconnect(
    observer: &Pool<Postgres>,
    backend_pid: i32,
) -> Result<(), FixtureError> {
    timeout(RUN_TIMEOUT, async {
        while query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pid = $1)")
            .bind(backend_pid)
            .fetch_one(observer)
            .await?
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    })
    .await
    .map_err(|_| FixtureError::TimedOut)?
}

async fn run_commit_acknowledgement_proxy(
    listener: TcpListener,
    target: String,
    observation: CommitObservation,
) -> Result<(), String> {
    let (client, _) = listener
        .accept()
        .await
        .map_err(|error| format!("proxy did not accept runner connection: {error}"))?;
    let server = TcpStream::connect(target)
        .await
        .map_err(|error| format!("proxy did not connect to PostgreSQL: {error}"))?;
    // Each PostgreSQL message is forwarded in small writes (tag, length,
    // payload). Don't spend the runner's deadline waiting for delayed ACKs.
    for socket in [&client, &server] {
        socket
            .set_nodelay(true)
            .map_err(|error| format!("proxy could not enable TCP_NODELAY: {error}"))?;
    }
    let (client_reader, client_writer) = client.into_split();
    let (server_reader, server_writer) = server.into_split();
    let (commit_sender, mut commit_receiver) = oneshot::channel();
    let mut frontend = AbortOnDrop::new(tokio::spawn(forward_postgres_frontend(
        client_reader,
        server_writer,
        commit_sender,
    )));

    let result = forward_postgres_backend(
        server_reader,
        client_writer,
        &mut commit_receiver,
        observation,
    )
    .await;
    frontend.abort_and_join().await;
    result
}

async fn forward_postgres_frontend(
    mut client: tokio::net::tcp::OwnedReadHalf,
    mut server: tokio::net::tcp::OwnedWriteHalf,
    commit_sender: oneshot::Sender<()>,
) -> Result<(), String> {
    let startup_length = client
        .read_u32()
        .await
        .map_err(|error| format!("proxy could not read startup length: {error}"))?;
    let mut startup = vec![0; checked_postgres_payload_length(startup_length)?];
    let _ = client
        .read_exact(&mut startup)
        .await
        .map_err(|error| format!("proxy could not read startup payload: {error}"))?;
    server
        .write_u32(startup_length)
        .await
        .map_err(|error| format!("proxy could not forward startup length: {error}"))?;
    server
        .write_all(&startup)
        .await
        .map_err(|error| format!("proxy could not forward startup payload: {error}"))?;
    server
        .flush()
        .await
        .map_err(|error| format!("proxy could not flush startup packet: {error}"))?;

    let mut commit_sender = Some(commit_sender);
    loop {
        let tag = client
            .read_u8()
            .await
            .map_err(|error| format!("proxy could not read frontend tag: {error}"))?;
        let length = client
            .read_u32()
            .await
            .map_err(|error| format!("proxy could not read frontend length: {error}"))?;
        let mut payload = vec![0; checked_postgres_payload_length(length)?];
        let _ = client
            .read_exact(&mut payload)
            .await
            .map_err(|error| format!("proxy could not read frontend payload: {error}"))?;
        server
            .write_u8(tag)
            .await
            .map_err(|error| format!("proxy could not forward frontend tag: {error}"))?;
        server
            .write_u32(length)
            .await
            .map_err(|error| format!("proxy could not forward frontend length: {error}"))?;
        server
            .write_all(&payload)
            .await
            .map_err(|error| format!("proxy could not forward frontend payload: {error}"))?;
        server
            .flush()
            .await
            .map_err(|error| format!("proxy could not flush frontend packet: {error}"))?;
        if tag == b'Q' && payload == b"COMMIT\0" {
            let _ = commit_sender
                .take()
                .expect("commit sender should be present")
                .send(());
        }
    }
}

async fn forward_postgres_backend(
    mut server: tokio::net::tcp::OwnedReadHalf,
    mut client: tokio::net::tcp::OwnedWriteHalf,
    commit_receiver: &mut oneshot::Receiver<()>,
    observation: CommitObservation,
) -> Result<(), String> {
    loop {
        // Do not place this read in `select!`: cancelling after a partial PostgreSQL frame
        // would desynchronize the transport before the next frame is decoded.
        let (tag, length, payload) = read_postgres_message(&mut server).await?;
        if tag == b'C' && payload == b"COMMIT\0" {
            timeout(RUN_TIMEOUT, &mut *commit_receiver)
                .await
                .map_err(|_| {
                    "proxy did not observe forwarded COMMIT before its completion".to_string()
                })?
                .map_err(|_| "proxy frontend ended before forwarding COMMIT".to_string())?;
            timeout(
                RUN_TIMEOUT,
                observe_committed_effect_and_progress(observation),
            )
            .await
            .map_err(|_| {
                "direct commit observer did not complete before its timeout".to_string()
            })??;
            return Ok(());
        }
        client
            .write_u8(tag)
            .await
            .map_err(|error| format!("proxy could not forward backend tag: {error}"))?;
        client
            .write_u32(length)
            .await
            .map_err(|error| format!("proxy could not forward backend length: {error}"))?;
        client
            .write_all(&payload)
            .await
            .map_err(|error| format!("proxy could not forward backend payload: {error}"))?;
        client
            .flush()
            .await
            .map_err(|error| format!("proxy could not flush backend packet: {error}"))?;
    }
}

async fn read_postgres_message(
    server: &mut tokio::net::tcp::OwnedReadHalf,
) -> Result<(u8, u32, Vec<u8>), String> {
    let tag = server
        .read_u8()
        .await
        .map_err(|error| format!("proxy could not read backend tag: {error}"))?;
    let length = server
        .read_u32()
        .await
        .map_err(|error| format!("proxy could not read backend length: {error}"))?;
    let mut payload = vec![0; checked_postgres_payload_length(length)?];
    let _ = server
        .read_exact(&mut payload)
        .await
        .map_err(|error| format!("proxy could not read backend payload: {error}"))?;
    Ok((tag, length, payload))
}

fn checked_postgres_payload_length(length: u32) -> Result<usize, String> {
    let length = length.checked_sub(4).ok_or_else(|| {
        "PostgreSQL protocol frame length was shorter than its header".to_string()
    })?;
    usize::try_from(length)
        .map_err(|_| "PostgreSQL protocol frame length did not fit usize".to_string())
}

async fn observe_committed_effect_and_progress(
    observation: CommitObservation,
) -> Result<(), String> {
    let effect_count = query_scalar::<_, i64>("SELECT total FROM invoice_projection_effect")
        .fetch_one(&observation.pool)
        .await
        .map_err(|error| format!("direct observer could not read committed effect: {error}"))?;
    let position = i64::try_from(observation.position.get())
        .map_err(|error| format!("fixture position did not fit BIGINT: {error}"))?;
    let matching_progress: bool = query_scalar(
        "SELECT EXISTS(SELECT 1 FROM eventcore_projection_progress \
         WHERE projector_name = $1 AND source_id = $2 AND selection_id = $3 AND last_position = $4)",
    )
    .bind(observation.projector_name.as_ref())
    .bind(observation.source_id.as_ref())
    .bind(observation.selection_id.as_ref())
    .bind(position)
    .fetch_one(&observation.pool)
    .await
    .map_err(|error| format!("direct observer could not read committed progress: {error}"))?;
    if effect_count == 1 && matching_progress {
        Ok(())
    } else {
        Err(format!(
            "COMMIT acknowledgement was withheld without observing atomic committed state: effect_count={effect_count}, matching_progress={matching_progress}",
        ))
    }
}

struct IncrementProjector {
    name: ProjectorName,
    behaviors: VecDeque<ProjectionApplicationBehavior>,
    last_failure_decision: ProjectionFailureDecision,
    apply_gate: Option<ApplyGate>,
    application_attempts: Arc<AtomicU64>,
    application_attempt_transactions: Arc<Mutex<Vec<String>>>,
    destination_pool: Pool<Postgres>,
    source_id: DeliverySourceId,
    selection_id: ProjectionSelectionId,
    hook_log: Arc<Mutex<Vec<ProjectionHookLogEntry>>>,
    hook_attempts: Arc<AtomicU64>,
    leader_pid_sender: Option<oneshot::Sender<i32>>,
    disconnect_after_commit: bool,
    on_database_error:
        Option<fn(ProjectionFailureContext<'_, sqlx::Error>) -> ProjectionFailureDecision>,
    cancel_in_apply: Option<tokio_util::sync::CancellationToken>,
}

#[derive(Clone)]
struct ApplyGate {
    entered: Arc<Barrier>,
    release: Option<Arc<Barrier>>,
}

struct RecordingAfterCommit {
    position: DeliveryPosition,
    projector_name: ProjectorName,
    destination_pool: Pool<Postgres>,
    hook_log: Arc<Mutex<Vec<ProjectionHookLogEntry>>>,
    hook_attempts: Arc<AtomicU64>,
    should_fail: bool,
    disconnect_pid: Option<i32>,
}

#[derive(Debug, Error)]
enum FixtureAfterCommitError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("{0}")]
    Sentinel(&'static str),
}

impl AfterCommit for RecordingAfterCommit {
    type Error = FixtureAfterCommitError;

    async fn execute(self) -> Result<(), Self::Error> {
        let _ = self.hook_attempts.fetch_add(1, Ordering::SeqCst);
        let position = i64::try_from(self.position.get())
            .expect("fixture position should fit PostgreSQL BIGINT");
        let committed: bool = query_scalar(
            "SELECT EXISTS(SELECT 1 FROM projection_attempts WHERE position = $1) AND \
             EXISTS(SELECT 1 FROM eventcore_projection_progress \
             WHERE projector_name = $2 AND last_position = $1)",
        )
        .bind(position)
        .bind(self.projector_name.as_ref())
        .fetch_one(&self.destination_pool)
        .await?;
        if !committed {
            return Err(FixtureAfterCommitError::Database(sqlx::Error::Protocol(
                "after-commit action observed uncommitted effect or progress".to_owned(),
            )));
        }
        if let Some(pid) = self.disconnect_pid {
            let terminated: bool = query_scalar("SELECT pg_terminate_backend($1, 2000)")
                .bind(pid)
                .fetch_one(&self.destination_pool)
                .await?;
            assert!(
                terminated,
                "the committed transaction's session must be gone"
            );
        }
        if self.should_fail {
            return Err(FixtureAfterCommitError::Sentinel(
                AFTER_COMMIT_FAILURE_SENTINEL,
            ));
        }
        self.hook_log
            .lock()
            .expect("fixture hook log mutex should not be poisoned")
            .push(ProjectionHookLogEntry::Committed(self.position));
        Ok(())
    }
}

impl PostgresProjector for IncrementProjector {
    type Event = InvoiceIssued;
    type Error = sqlx::Error;
    type AfterCommit = RecordingAfterCommit;

    fn name(&self) -> &ProjectorName {
        &self.name
    }

    async fn apply<'a, 'c>(
        &'a mut self,
        _event: &'a Self::Event,
        position: DeliveryPosition,
        transaction: &'a mut Transaction<'c, Postgres>,
    ) -> Result<Self::AfterCommit, Self::Error>
    where
        'c: 'a,
    {
        let _ = self.application_attempts.fetch_add(1, Ordering::SeqCst);
        if let Some(token) = &self.cancel_in_apply {
            token.cancel();
        }
        if let Some(sender) = self.leader_pid_sender.take() {
            let pid = query_scalar::<_, i32>("SELECT pg_backend_pid()")
                .fetch_one(&mut **transaction)
                .await?;
            let _ = sender.send(pid);
        }
        let transaction_token = query_scalar::<_, String>("SELECT txid_current()::text")
            .fetch_one(&mut **transaction)
            .await?;
        self.application_attempt_transactions
            .lock()
            .expect("fixture transaction-token mutex should not be poisoned")
            .push(transaction_token);
        let behavior = self
            .behaviors
            .pop_front()
            .unwrap_or(ProjectionApplicationBehavior::Apply);
        if let Some(gate) = &self.apply_gate {
            let _ = gate.entered.wait().await;
            if let Some(release) = &gate.release {
                let _ = release.wait().await;
            }
        }
        if behavior == ProjectionApplicationBehavior::Fail {
            return Err(sqlx::Error::Protocol(
                "fixture application mutation failure".to_owned(),
            ));
        }
        let numeric_position =
            i64::try_from(position.get()).expect("fixture position should fit PostgreSQL BIGINT");
        let _ = query("INSERT INTO projection_attempts (position) VALUES ($1)")
            .bind(numeric_position)
            .execute(&mut **transaction)
            .await?;
        let _ = query("UPDATE invoice_projection_effect SET total = total + 1")
            .execute(&mut **transaction)
            .await?;
        if behavior == ProjectionApplicationBehavior::RetryWithExternallyCommittedProgress {
            let _ = query(
                "INSERT INTO eventcore_projection_progress \
                 (projector_name, source_id, selection_id, last_position) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT (projector_name) DO UPDATE \
                 SET source_id = EXCLUDED.source_id, selection_id = EXCLUDED.selection_id, \
                 last_position = EXCLUDED.last_position, updated_at = NOW()",
            )
            .bind(self.name.as_ref())
            .bind(self.source_id.as_ref())
            .bind(self.selection_id.as_ref())
            .bind(numeric_position)
            .execute(&self.destination_pool)
            .await?;
        }
        self.last_failure_decision = match behavior {
            ProjectionApplicationBehavior::Retry
            | ProjectionApplicationBehavior::RetryThenApply
            | ProjectionApplicationBehavior::RetryWithExternallyCommittedProgress => {
                ProjectionFailureDecision::Retry
            }
            ProjectionApplicationBehavior::Skip => ProjectionFailureDecision::Skip,
            ProjectionApplicationBehavior::Stop => ProjectionFailureDecision::Stop,
            _ => ProjectionFailureDecision::Fatal,
        };
        if matches!(
            behavior,
            ProjectionApplicationBehavior::ApplyThenFail
                | ProjectionApplicationBehavior::Retry
                | ProjectionApplicationBehavior::RetryThenApply
                | ProjectionApplicationBehavior::RetryWithExternallyCommittedProgress
                | ProjectionApplicationBehavior::Skip
                | ProjectionApplicationBehavior::Stop
                | ProjectionApplicationBehavior::Fatal
        ) {
            return Err(sqlx::Error::Protocol(
                "fixture application mutation failed after applying its effect".to_owned(),
            ));
        }
        let disconnect_pid = if self.disconnect_after_commit {
            Some(
                query_scalar("SELECT pg_backend_pid()")
                    .fetch_one(&mut **transaction)
                    .await?,
            )
        } else {
            None
        };
        Ok(RecordingAfterCommit {
            disconnect_pid,
            position,
            projector_name: self.name.clone(),
            destination_pool: self.destination_pool.clone(),
            hook_log: self.hook_log.clone(),
            hook_attempts: self.hook_attempts.clone(),
            should_fail: behavior == ProjectionApplicationBehavior::AfterCommitFail,
        })
    }

    fn on_error(
        &mut self,
        failure: ProjectionFailureContext<'_, Self::Error>,
    ) -> ProjectionFailureDecision {
        if let Some(decide) = self.on_database_error {
            return decide(failure);
        }
        self.last_failure_decision
    }
}

#[derive(Debug, Clone)]
struct RecordingRetrySleeper {
    requests: Arc<Mutex<Vec<Duration>>>,
}

#[derive(Debug, Clone)]
struct RecordingPollSleeper {
    requests: Arc<Mutex<Vec<Duration>>>,
}

impl ProjectionPollSleeper for RecordingPollSleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let requests = self.requests.clone();
        Box::pin(async move {
            requests
                .lock()
                .expect("fixture poll-sleep mutex should not be poisoned")
                .push(duration);
        })
    }
}

impl ProjectionRetrySleeper for RecordingRetrySleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let requests = self.requests.clone();
        Box::pin(async move {
            requests
                .lock()
                .expect("fixture retry-sleep mutex should not be poisoned")
                .push(duration);
        })
    }
}

struct PostgresAtomicFixture {
    database: IsolatedTestDatabase,
    event_store: eventcore_postgres::PostgresEventStore,
    source: PostgresProjectionSource,
    store: PostgresProjectionStore,
    source_id: DeliverySourceId,
    selection: ProjectionSelection,
    projector_name: ProjectorName,
    behaviors: VecDeque<ProjectionApplicationBehavior>,
    retry_policy: ProjectionRetryPolicy,
    batch_size: BatchSize,
    apply_gate: Option<ApplyGate>,
    application_attempts: Arc<AtomicU64>,
    application_attempt_transactions: Arc<Mutex<Vec<String>>>,
    retry_sleep_requests: Arc<Mutex<Vec<Duration>>>,
    hook_log: Arc<Mutex<Vec<ProjectionHookLogEntry>>>,
    hook_attempts: Arc<AtomicU64>,
    commit_acknowledgement_proxy: Option<CommitAcknowledgementProxy>,
}

impl PostgresAtomicFixture {
    async fn new(database: &IsolatedTestDatabase) -> Result<Self, FixtureError> {
        let database = database.clone();
        let event_store = eventcore_postgres::PostgresEventStore::from_pool(database.clone_pool());
        event_store.migrate().await;
        let source_id = source_id();
        let source = PostgresProjectionSource::from_pool(database.clone_pool(), source_id.clone());
        source.migrate().await?;
        let store = PostgresProjectionStore::from_pool(database.clone_pool());
        store.migrate().await?;
        let _ = query("CREATE TABLE invoice_projection_effect (total BIGINT NOT NULL)")
            .execute(database.pool())
            .await?;
        let _ = query("INSERT INTO invoice_projection_effect (total) VALUES (0)")
            .execute(database.pool())
            .await?;
        let _ = query("CREATE TABLE projection_attempts (position BIGINT NOT NULL)")
            .execute(database.pool())
            .await?;
        let projector_name = ProjectorName::try_new(format!("invoice-effect-{}", database.schema))
            .expect("schema-derived fixture projector name should be valid");
        Ok(Self {
            database,
            event_store,
            source,
            store,
            source_id,
            selection: selection(),
            projector_name,
            behaviors: VecDeque::from([ProjectionApplicationBehavior::Apply]),
            retry_policy: ProjectionRetryPolicy::new(
                0,
                Duration::from_millis(100),
                2.0,
                Duration::from_secs(30),
            )
            .expect("default fixture retry policy should be valid"),
            batch_size: BatchSize::new(100),
            apply_gate: None,
            application_attempts: Arc::new(AtomicU64::new(0)),
            application_attempt_transactions: Arc::new(Mutex::new(Vec::new())),
            retry_sleep_requests: Arc::new(Mutex::new(Vec::new())),
            hook_log: Arc::new(Mutex::new(Vec::new())),
            hook_attempts: Arc::new(AtomicU64::new(0)),
            commit_acknowledgement_proxy: None,
        })
    }

    async fn cleanup(self) -> Result<(), FixtureError> {
        let Self {
            database,
            event_store,
            source,
            store,
            commit_acknowledgement_proxy,
            ..
        } = self;
        if let Some(proxy) = commit_acknowledgement_proxy {
            proxy.shutdown().await;
        }
        drop(event_store);
        drop(source);
        drop(store);
        drop(database);
        Ok(())
    }

    fn with_apply_barrier(&mut self, barrier: Arc<Barrier>) {
        self.apply_gate = Some(ApplyGate {
            entered: barrier,
            release: None,
        });
    }

    fn clear_apply_barrier(&mut self) {
        self.apply_gate = None;
    }

    fn projector(
        &self,
        apply_gate: Option<ApplyGate>,
        leader_pid_sender: Option<oneshot::Sender<i32>>,
    ) -> IncrementProjector {
        IncrementProjector {
            name: self.projector_name.clone(),
            behaviors: self.behaviors.clone(),
            last_failure_decision: ProjectionFailureDecision::Fatal,
            apply_gate,
            application_attempts: self.application_attempts.clone(),
            application_attempt_transactions: self.application_attempt_transactions.clone(),
            destination_pool: self.database.clone_pool(),
            source_id: self.source_id.clone(),
            selection_id: self.selection.id().clone(),
            hook_log: self.hook_log.clone(),
            hook_attempts: self.hook_attempts.clone(),
            leader_pid_sender,
            disconnect_after_commit: false,
            on_database_error: None,
            cancel_in_apply: None,
        }
    }

    async fn run_with_timeout(
        &self,
        config: PostgresProjectionConfig,
    ) -> Result<ProjectionRunOutcome, FixtureError> {
        let config = config.with_retry_sleeper(RecordingRetrySleeper {
            requests: self.retry_sleep_requests.clone(),
        });
        let source = self.source.clone();
        let store = self
            .commit_acknowledgement_proxy
            .as_ref()
            .map_or_else(|| self.store.clone(), |proxy| proxy.store.clone());
        let projector = self.projector(self.apply_gate.clone(), None);
        match timeout(
            RUN_TIMEOUT,
            run_transactional_projection(projector, &source, &store, config),
        )
        .await
        {
            Ok(result) => Ok(result?),
            // Dropping the timed-out future also drops its transaction and leader connection;
            // both are configured for PostgreSQL rollback/close cleanup.
            Err(_) => Err(FixtureError::TimedOut),
        }
    }

    async fn run_batch_attempt_with_timeout(
        &self,
    ) -> Result<ProjectionAttemptObservation, FixtureError> {
        let mut config = PostgresProjectionConfig::new(self.selection.clone())
            .with_batch_size(self.batch_size)
            .expect("fixture batch size should be positive")
            .with_retry_policy(self.retry_policy.clone());
        if self.commit_acknowledgement_proxy.is_some() {
            config = config.with_retry_policy(
                ProjectionRetryPolicy::new(
                    1,
                    Duration::from_millis(1),
                    1.0,
                    Duration::from_millis(1),
                )
                .expect("fixture retry policy should be valid"),
            );
        }
        let result = self.run_with_timeout(config).await;
        if let Some(proxy) = &self.commit_acknowledgement_proxy {
            proxy.await_committed_observation().await?;
        }
        let requested_behavior = self.behaviors.front().copied();
        match result {
            Ok(outcome) => Ok(ProjectionAttemptObservation::Completed(convert_outcome(
                outcome,
            ))),
            Err(FixtureError::Runner(error)) => Ok(ProjectionAttemptObservation::Failed(
                classify_runner_error(error, requested_behavior),
            )),
            Err(error) => Err(error),
        }
    }
}

fn classify_runner_error(
    error: TransactionalProjectionError,
    requested_behavior: Option<ProjectionApplicationBehavior>,
) -> ProjectionFailureObservation {
    match error {
        TransactionalProjectionError::Application { position, .. } => {
            if requested_behavior == Some(ProjectionApplicationBehavior::Fatal) {
                ProjectionFailureObservation::Application { position }
            } else {
                ProjectionFailureObservation::ApplicationFatal { position }
            }
        }
        TransactionalProjectionError::RetryExhausted {
            position, attempts, ..
        } => ProjectionFailureObservation::RetryExhausted { position, attempts },
        TransactionalProjectionError::Progress { position, .. } => {
            ProjectionFailureObservation::Progress { position }
        }
        TransactionalProjectionError::Decode { position, .. } => {
            ProjectionFailureObservation::Decode { position }
        }
        TransactionalProjectionError::CommitIndeterminate { position, .. } => {
            ProjectionFailureObservation::CommitIndeterminate { position }
        }
        TransactionalProjectionError::AfterCommitFailed {
            committed_position,
            source,
        } => ProjectionFailureObservation::AfterCommitFailed {
            committed_position,
            source: source.to_string(),
        },
        TransactionalProjectionError::SourceIdentityMismatch { .. } => {
            ProjectionFailureObservation::SourceIdentityMismatch
        }
        TransactionalProjectionError::SelectionIdentityMismatch { .. } => {
            ProjectionFailureObservation::SelectionIdentityMismatch
        }
        TransactionalProjectionError::LeadershipBusy => {
            ProjectionFailureObservation::LeadershipBusy
        }
        TransactionalProjectionError::LeadershipLost { .. } => {
            ProjectionFailureObservation::LeadershipLost
        }
        _ => ProjectionFailureObservation::Other,
    }
}

impl TransactionalProjectionFixture for PostgresAtomicFixture {
    type Error = FixtureError;

    async fn append_values(
        &mut self,
        values: &[serde_json::Value],
    ) -> Result<Vec<DeliveryPosition>, Self::Error> {
        let before = self.source.high_watermark().await?;
        let stream_id = StreamId::try_new(format!("invoice::{}", Uuid::now_v7()))
            .expect("fixture stream ID should be valid");
        let mut writes =
            StreamWrites::new().register_stream(stream_id.clone(), StreamVersion::new(0))?;
        for value in values {
            assert!(
                value.is_object(),
                "fixture values must use object event payloads"
            );
            writes = writes.append(InvoiceIssued {
                stream_id: stream_id.clone(),
            })?;
        }
        let _ = self.event_store.append_events(writes).await?;
        let through = self
            .source
            .high_watermark()
            .await?
            .expect("public append should advance the public delivery frontier");
        let envelopes = self
            .source
            .read_envelopes(
                &self.selection,
                before,
                DeliveryUpperBound::Inclusive(through),
                BatchSize::new(values.len()),
            )
            .await?;
        for envelope in &envelopes {
            let _: InvoiceIssued = serde_json::from_str(envelope.payload().get()).expect(
                "EventCore public append payload must decode into the public projector event",
            );
        }
        Ok(envelopes
            .iter()
            .map(|envelope| envelope.position())
            .collect())
    }

    async fn append_malformed_input(
        &mut self,
        input: &str,
    ) -> Result<DeliveryPosition, Self::Error> {
        let _ = query(
            "INSERT INTO eventcore_events (event_id, stream_id, event_type, event_data, metadata) \
             VALUES ($1, $2, $3, CAST($4 AS JSONB), $5)",
        )
        .bind(Uuid::now_v7())
        .bind(format!("invoice::malformed::{}", Uuid::now_v7()))
        .bind("invoice-issued")
        .bind(input)
        .bind(serde_json::json!({}))
        .execute(self.database.pool())
        .await?;
        self.source.high_watermark().await?.ok_or_else(|| {
            FixtureError::Sql(sqlx::Error::Protocol(
                "malformed input was not assigned a delivery position".to_owned(),
            ))
        })
    }

    fn select_application_behavior(&mut self, behavior: ProjectionApplicationBehavior) {
        self.behaviors = match behavior {
            ProjectionApplicationBehavior::Retry => VecDeque::from([
                ProjectionApplicationBehavior::Retry,
                ProjectionApplicationBehavior::Retry,
                ProjectionApplicationBehavior::Retry,
            ]),
            ProjectionApplicationBehavior::RetryThenApply => VecDeque::from([
                ProjectionApplicationBehavior::RetryThenApply,
                ProjectionApplicationBehavior::Apply,
            ]),
            behavior => VecDeque::from([behavior]),
        };
    }

    fn select_application_script(&mut self, behaviors: &[ProjectionApplicationBehavior]) {
        self.behaviors = behaviors.iter().copied().collect();
    }

    fn configure_retry_policy(
        &mut self,
        max_retries: u32,
        initial_delay: Duration,
        multiplier: f64,
        maximum_delay: Duration,
    ) {
        self.retry_policy =
            ProjectionRetryPolicy::new(max_retries, initial_delay, multiplier, maximum_delay)
                .expect("contract retry policy should be valid");
    }

    async fn run_batch(&mut self) -> Result<ContractRunOutcome, Self::Error> {
        Ok(convert_outcome(
            self.run_with_timeout(
                PostgresProjectionConfig::new(self.selection.clone())
                    .with_batch_size(self.batch_size)
                    .expect("fixture batch size should be positive")
                    .with_retry_policy(self.retry_policy.clone()),
            )
            .await?,
        ))
    }

    async fn run_batch_attempt(&mut self) -> Result<ProjectionAttemptObservation, Self::Error> {
        self.run_batch_attempt_with_timeout().await
    }

    async fn inject_progress_failure(&mut self) -> Result<(), Self::Error> {
        let _ = query(
            "CREATE OR REPLACE FUNCTION fixture_fail_projection_progress() RETURNS trigger \
             LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture progress failure'; END; $$",
        )
        .execute(self.database.pool())
        .await?;
        let _ = query(
            "CREATE TRIGGER fixture_fail_projection_progress BEFORE INSERT OR UPDATE ON \
             eventcore_projection_progress FOR EACH ROW EXECUTE FUNCTION fixture_fail_projection_progress()",
        )
        .execute(self.database.pool())
        .await?;
        Ok(())
    }

    async fn inject_commit_acknowledgement_loss(&mut self) -> Result<(), Self::Error> {
        let position = self
            .source
            .high_watermark()
            .await?
            .expect("commit acknowledgement fault requires a pending event");
        let proxy = CommitAcknowledgementProxy::start(
            &self.database,
            CommitObservation {
                pool: self.database.clone_pool(),
                projector_name: self.projector_name.clone(),
                source_id: self.source_id.clone(),
                selection_id: self.selection.id().clone(),
                position,
            },
        )
        .await?;
        self.commit_acknowledgement_proxy = Some(proxy);
        Ok(())
    }

    async fn recover_after_commit_acknowledgement_loss(
        &mut self,
    ) -> Result<ContractRunOutcome, Self::Error> {
        if let Some(proxy) = self.commit_acknowledgement_proxy.take() {
            let backend_pid = proxy.backend_pid;
            proxy.shutdown().await;
            wait_for_disconnect(self.database.pool(), backend_pid).await?;
        }
        self.run_batch().await
    }

    async fn effect_count(&self) -> Result<u64, Self::Error> {
        let count = query_scalar::<_, i64>("SELECT total FROM invoice_projection_effect")
            .fetch_one(self.database.pool())
            .await?;
        Ok(u64::try_from(count).expect("fixture effect count should be nonnegative"))
    }

    async fn application_attempt_count(&self) -> Result<u64, Self::Error> {
        Ok(self.application_attempts.load(Ordering::SeqCst))
    }

    async fn application_attempt_transaction_tokens(&self) -> Result<Vec<String>, Self::Error> {
        Ok(self
            .application_attempt_transactions
            .lock()
            .expect("fixture transaction-token mutex should not be poisoned")
            .clone())
    }

    async fn retry_sleep_requests(&self) -> Result<Vec<Duration>, Self::Error> {
        Ok(self
            .retry_sleep_requests
            .lock()
            .expect("fixture retry-sleep mutex should not be poisoned")
            .clone())
    }

    async fn transaction_attempt_row_count(&self) -> Result<u64, Self::Error> {
        let count = query_scalar::<_, i64>("SELECT COUNT(*) FROM projection_attempts")
            .fetch_one(self.database.pool())
            .await?;
        Ok(u64::try_from(count).expect("fixture attempt row count should be nonnegative"))
    }

    async fn progress(&self) -> Result<Option<ProjectionProgressObservation>, Self::Error> {
        let progress = self.store.progress(&self.projector_name).await?;
        Ok(progress.map(|progress| ProjectionProgressObservation {
            source_id: progress.source_id().clone(),
            selection_id: progress.selection_id().clone(),
            position: progress.position(),
        }))
    }

    async fn hook_log(&self) -> Result<Vec<ProjectionHookLogEntry>, Self::Error> {
        Ok(self
            .hook_log
            .lock()
            .expect("fixture hook log mutex should not be poisoned")
            .clone())
    }

    async fn hook_attempt_count(&self) -> Result<u64, Self::Error> {
        Ok(self.hook_attempts.load(Ordering::SeqCst))
    }

    fn source_id(&self) -> &DeliverySourceId {
        &self.source_id
    }

    fn selection_id(&self) -> &ProjectionSelectionId {
        self.selection.id()
    }

    async fn seed_progress_identity(
        &mut self,
        source_id: DeliverySourceId,
        selection_id: ProjectionSelectionId,
        position: DeliveryPosition,
    ) -> Result<(), Self::Error> {
        let position = i64::try_from(position.get()).expect("fixture position should fit BIGINT");
        let _ = query(
            "INSERT INTO eventcore_projection_progress \
             (projector_name, source_id, selection_id, last_position) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.projector_name.as_ref())
        .bind(source_id.as_ref())
        .bind(selection_id.as_ref())
        .bind(position)
        .execute(self.database.pool())
        .await?;
        Ok(())
    }
}

impl TransactionalProjectionExecutionFixture for PostgresAtomicFixture {
    fn configure_batch_size(&mut self, batch_size: BatchSize) {
        self.batch_size = batch_size;
    }

    async fn append_unselected(&mut self) -> Result<DeliveryPosition, Self::Error> {
        let stream_id = StreamId::try_new(format!("invoice::unselected::{}", Uuid::now_v7()))
            .expect("fixture stream ID should be valid");
        let writes = StreamWrites::new()
            .register_stream(stream_id.clone(), StreamVersion::new(0))?
            .append(UnselectedEvent { stream_id })?;
        let _ = self.event_store.append_events(writes).await?;
        self.source.high_watermark().await?.ok_or_else(|| {
            FixtureError::Sql(sqlx::Error::Protocol(
                "unselected append did not advance the global frontier".to_owned(),
            ))
        })
    }

    async fn observe_overlapping_leadership(
        &mut self,
    ) -> Result<ProjectionLeadershipObservation, Self::Error> {
        let _ = self.append_values(&[serde_json::json!({})]).await?;
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let source = self.source.clone();
        let store = self.store.clone();
        let projector = self.projector(
            Some(ApplyGate {
                entered: entered.clone(),
                release: Some(release.clone()),
            }),
            None,
        );
        let config = PostgresProjectionConfig::new(self.selection.clone());
        let mut leader_task = AbortOnDrop::new(tokio::spawn(async move {
            run_transactional_projection(projector, &source, &store, config).await
        }));

        if timeout(RUN_TIMEOUT, entered.wait()).await.is_err() {
            abort_and_join(&mut leader_task).await;
            return Err(FixtureError::TimedOut);
        }
        let competing = timeout(
            RUN_TIMEOUT,
            run_transactional_projection(
                self.projector(None, None),
                &self.source,
                &self.store,
                PostgresProjectionConfig::new(self.selection.clone()),
            ),
        )
        .await;
        if timeout(RUN_TIMEOUT, release.wait()).await.is_err() {
            abort_and_join(&mut leader_task).await;
            return Err(FixtureError::TimedOut);
        }
        let leader_result = join_with_timeout(&mut leader_task).await?;
        let competing_failure = match competing {
            Ok(Err(error)) => classify_runner_error(error, None),
            Ok(Ok(_)) => ProjectionFailureObservation::Other,
            Err(_) => return Err(FixtureError::TimedOut),
        };

        Ok(ProjectionLeadershipObservation {
            competing_failure,
            leader_outcome: convert_outcome(leader_result?),
        })
    }

    async fn observe_leadership_loss(
        &mut self,
    ) -> Result<ProjectionLeadershipLossObservation, Self::Error> {
        let _ = self.append_values(&[serde_json::json!({})]).await?;
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (pid_sender, pid_receiver) = oneshot::channel();
        let source = self.source.clone();
        let store = self.store.clone();
        let projector = self.projector(
            Some(ApplyGate {
                entered: entered.clone(),
                release: Some(release.clone()),
            }),
            Some(pid_sender),
        );
        let config = PostgresProjectionConfig::new(self.selection.clone());
        let mut leader_task = AbortOnDrop::new(tokio::spawn(async move {
            run_transactional_projection(projector, &source, &store, config).await
        }));

        let pid = match timeout(RUN_TIMEOUT, pid_receiver).await {
            Ok(Ok(pid)) => pid,
            Ok(Err(_)) | Err(_) => {
                abort_and_join(&mut leader_task).await;
                return Err(FixtureError::TimedOut);
            }
        };
        if timeout(RUN_TIMEOUT, entered.wait()).await.is_err() {
            abort_and_join(&mut leader_task).await;
            return Err(FixtureError::TimedOut);
        }
        let terminated: bool = match query_scalar("SELECT pg_terminate_backend($1)")
            .bind(pid)
            .fetch_one(self.database.pool())
            .await
        {
            Ok(terminated) => terminated,
            Err(error) => {
                abort_and_join(&mut leader_task).await;
                return Err(error.into());
            }
        };
        if !terminated {
            abort_and_join(&mut leader_task).await;
            return Err(FixtureError::Sql(sqlx::Error::Protocol(
                "fixture did not terminate the exact signalled leader PID".to_owned(),
            )));
        }
        if timeout(RUN_TIMEOUT, release.wait()).await.is_err() {
            abort_and_join(&mut leader_task).await;
            return Err(FixtureError::TimedOut);
        }
        let result = join_with_timeout(&mut leader_task).await?;
        let failure = match result {
            Err(error) => classify_runner_error(error, None),
            Ok(_) => ProjectionFailureObservation::Other,
        };

        Ok(ProjectionLeadershipLossObservation {
            failure,
            effect_count: self.effect_count().await?,
            progress: self.progress().await?,
        })
    }

    async fn observe_fixed_high_watermark(
        &mut self,
    ) -> Result<ProjectionFixedHighWaterObservation, Self::Error> {
        let initial_position = self.append_values(&[serde_json::json!({})]).await?[0];
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let source = self.source.clone();
        let store = self.store.clone();
        let projector = self.projector(
            Some(ApplyGate {
                entered: entered.clone(),
                release: Some(release.clone()),
            }),
            None,
        );
        let config = PostgresProjectionConfig::new(self.selection.clone());
        let mut first_task = AbortOnDrop::new(tokio::spawn(async move {
            run_transactional_projection(projector, &source, &store, config).await
        }));

        if timeout(RUN_TIMEOUT, entered.wait()).await.is_err() {
            abort_and_join(&mut first_task).await;
            return Err(FixtureError::TimedOut);
        }
        let appended_position = match self.append_values(&[serde_json::json!({})]).await {
            Ok(positions) => positions[0],
            Err(error) => {
                abort_and_join(&mut first_task).await;
                return Err(error);
            }
        };
        if timeout(RUN_TIMEOUT, release.wait()).await.is_err() {
            abort_and_join(&mut first_task).await;
            return Err(FixtureError::TimedOut);
        }
        let first_outcome = join_with_timeout(&mut first_task).await??;
        let progress_after_first = self.progress().await?;
        let second_outcome = self.run_batch().await?;

        Ok(ProjectionFixedHighWaterObservation {
            initial_position,
            appended_position,
            first_outcome: convert_outcome(first_outcome),
            progress_after_first,
            second_outcome,
        })
    }
}

async fn join_with_timeout<T>(task: &mut AbortOnDrop<T>) -> Result<T, FixtureError> {
    match timeout(RUN_TIMEOUT, task.task_mut()).await {
        Ok(result) => Ok(result?),
        Err(_) => {
            abort_and_join(task).await;
            Err(FixtureError::TimedOut)
        }
    }
}

async fn abort_and_join<T>(task: &mut AbortOnDrop<T>) {
    task.abort_and_join().await;
}

// Break caught: keeping the frontend child as a raw JoinHandle lets cancellation of its proxy
// parent detach that child with its PostgreSQL-side socket still open.
#[tokio::test]
async fn cancelling_transactional_proxy_task_closes_frontend_connection() {
    let proxy_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("proxy listener should bind");
    let proxy_address = proxy_listener
        .local_addr()
        .expect("proxy listener should have an address");
    let target_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("target listener should bind");
    let target_address = target_listener
        .local_addr()
        .expect("target listener should have an address");
    let mut proxy_task = AbortOnDrop::new(tokio::spawn(run_commit_acknowledgement_proxy(
        proxy_listener,
        target_address.to_string(),
        CommitObservation {
            pool: PgPoolOptions::new()
                .connect_lazy("postgres://postgres:postgres@127.0.0.1/postgres")
                .expect("literal connection string should be valid"),
            projector_name: ProjectorName::try_new("cancellation-probe")
                .expect("literal projector name should be valid"),
            source_id: source_id(),
            selection_id: selection().id().clone(),
            position: DeliveryPosition::new(
                NonZeroU64::new(1).expect("fixture position should be positive"),
            ),
        },
    )));
    let mut client = timeout(RUN_TIMEOUT, TcpStream::connect(proxy_address))
        .await
        .expect("client connection should complete before its timeout")
        .expect("client should connect to proxy");
    let (mut target, _) = timeout(RUN_TIMEOUT, target_listener.accept())
        .await
        .expect("target accept should complete before its timeout")
        .expect("proxy should connect to target");

    client
        .write_u32(8)
        .await
        .expect("client should write startup length");
    client
        .write_all(b"test")
        .await
        .expect("client should write startup payload");
    client.flush().await.expect("client should flush startup");
    let mut startup = [0_u8; 8];
    let _ = timeout(RUN_TIMEOUT, target.read_exact(&mut startup))
        .await
        .expect("frontend forwarding should complete before its timeout")
        .expect("frontend should forward startup bytes");

    proxy_task.abort_and_join().await;
    let error = timeout(RUN_TIMEOUT, target.read_u8())
        .await
        .expect("target connection should close before its timeout")
        .expect_err("cancelled proxy must close its target connection");
    assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
}

fn convert_outcome(outcome: ProjectionRunOutcome) -> ContractRunOutcome {
    match outcome {
        ProjectionRunOutcome::CaughtUp {
            processed,
            skipped,
            through,
        } => ContractRunOutcome::CaughtUp {
            processed,
            skipped,
            through,
        },
        ProjectionRunOutcome::Stopped {
            position,
            processed,
            skipped,
        } => ContractRunOutcome::Stopped {
            position,
            processed,
            skipped,
        },
        ProjectionRunOutcome::Cancelled { processed, skipped } => {
            ContractRunOutcome::Cancelled { processed, skipped }
        }
        unknown => panic!("unsupported projection run outcome: {unknown:?}"),
    }
}

type FixtureContractFuture<'a> = Pin<Box<dyn Future<Output = Result<(), FixtureError>> + 'a>>;

struct AtomicFixtureOwner {
    database: IsolatedTestDatabase,
    fixture: Option<PostgresAtomicFixture>,
}

impl AtomicFixtureOwner {
    fn plan() -> Self {
        Self {
            database: IsolatedTestDatabase::plan(),
            fixture: None,
        }
    }

    async fn initialize(&mut self) -> Result<(), FixtureError> {
        self.database.initialize().await?;
        self.fixture = Some(PostgresAtomicFixture::new(&self.database).await?);
        Ok(())
    }

    async fn cleanup(&mut self) -> Result<(), FixtureError> {
        if let Some(fixture) = self.fixture.take() {
            fixture.cleanup().await?;
        }
        self.database.cleanup().await?;
        Ok(())
    }
}

fn initialize_atomic_fixture(owner: &mut AtomicFixtureOwner) -> FixtureContractFuture<'_> {
    Box::pin(async move { owner.initialize().await })
}

fn cleanup_atomic_fixture(owner: &mut AtomicFixtureOwner) -> FixtureContractFuture<'_> {
    Box::pin(async move { owner.cleanup().await })
}

async fn assert_fixture_contract(
    contract: impl for<'a> FnOnce(&'a mut PostgresAtomicFixture) -> FixtureContractFuture<'a> + 'static,
) {
    let result = fixture_lifecycle::run_fixture(
        AtomicFixtureOwner::plan(),
        fixture_lifecycle::FixtureTimeouts::new(Duration::from_secs(15)),
        initialize_atomic_fixture,
        |owner| {
            Box::pin(async move {
                contract(
                    owner
                        .fixture
                        .as_mut()
                        .expect("atomic fixture should be initialized"),
                )
                .await
            })
        },
        cleanup_atomic_fixture,
    )
    .await;
    if let Err(error) = result {
        match error {
            fixture_lifecycle::FixtureLifecycleError::InitializationPanicked(payload)
            | fixture_lifecycle::FixtureLifecycleError::BodyPanicked(payload)
            | fixture_lifecycle::FixtureLifecycleError::CleanupPanicked(payload) => {
                resume_unwind(payload)
            }
            other => panic!("transactional fixture lifecycle failed: {other:?}"),
        }
    }
}

// Break caught: changing documented defaults or the public mode/retry builders would make
// projection polling, batching, or backoff behavior unexpectedly incompatible.
#[test]
fn transactional_projection_config_validates_and_preserves_every_builder_value() {
    let defaults = PostgresProjectionConfig::new(selection());
    assert_eq!(usize::from(defaults.batch_size()), 100);
    assert!(matches!(defaults.mode(), PostgresProjectionMode::Batch));
    assert_eq!(defaults.retry_policy().max_retries(), 0);
    assert_eq!(
        defaults.retry_policy().initial_delay(),
        Duration::from_millis(100)
    );
    assert_eq!(defaults.retry_policy().multiplier(), 2.0);
    assert_eq!(
        defaults.retry_policy().maximum_delay(),
        Duration::from_secs(30)
    );
    assert_eq!(defaults.continuous_poll_interval(), Duration::from_secs(1));

    let retry =
        ProjectionRetryPolicy::new(3, Duration::from_millis(7), 3.0, Duration::from_secs(9))
            .expect("valid retry policy should construct");
    let cancellation = tokio_util::sync::CancellationToken::new();
    let config = PostgresProjectionConfig::new(selection())
        .with_batch_size(BatchSize::new(23))
        .expect("positive batch size should construct")
        .with_retry_policy(retry.clone())
        .with_continuous_poll_interval(Duration::from_millis(11))
        .expect("positive poll interval should construct")
        .continuous(cancellation);

    assert_eq!(usize::from(config.batch_size()), 23);
    assert_eq!(config.selection(), &selection());
    assert_eq!(config.retry_policy(), &retry);
    assert_eq!(config.retry_policy().max_retries(), 3);
    assert_eq!(
        config.retry_policy().initial_delay(),
        Duration::from_millis(7)
    );
    assert_eq!(config.retry_policy().multiplier(), 3.0);
    assert_eq!(
        config.retry_policy().maximum_delay(),
        Duration::from_secs(9)
    );
    assert_eq!(config.continuous_poll_interval(), Duration::from_millis(11));
    assert!(matches!(
        config.mode(),
        PostgresProjectionMode::Continuous(_)
    ));
    assert!(matches!(
        PostgresProjectionConfig::new(selection()).with_continuous_poll_interval(Duration::ZERO),
        Err(ProjectionConfigurationError::ZeroContinuousPollInterval)
    ));
    assert_eq!(
        ProjectionRetryPolicy::new(0, Duration::ZERO, f64::INFINITY, Duration::ZERO),
        Err(ProjectionConfigurationError::InvalidRetryMultiplier),
    );
    assert_eq!(
        ProjectionRetryPolicy::new(0, Duration::ZERO, 0.5, Duration::ZERO),
        Err(ProjectionConfigurationError::InvalidRetryMultiplier),
    );
    assert_eq!(
        ProjectionRetryPolicy::new(u32::MAX, Duration::ZERO, 1.0, Duration::ZERO),
        Err(ProjectionConfigurationError::TooManyRetries),
    );
}

// Break caught: allowing zero would make an empty source page look like successful catch-up while
// selected committed envelopes remain unapplied.
#[test]
fn transactional_projection_config_rejects_zero_batch_size() {
    let result = PostgresProjectionConfig::new(selection()).with_batch_size(BatchSize::new(0));

    assert!(matches!(
        result,
        Err(ProjectionConfigurationError::ZeroBatchSize)
    ));
}

// Break caught: recording at future construction, dropping the configured sleeper during config
// cloning, or bypassing the public accessor would make awaited retry-delay observation untruthful.
#[tokio::test]
async fn retry_sleeper_builder_and_clone_route_requested_durations() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let config =
        PostgresProjectionConfig::new(selection()).with_retry_sleeper(RecordingRetrySleeper {
            requests: requests.clone(),
        });
    let cloned = config.clone();

    drop(config.retry_sleeper().sleep(Duration::from_millis(11)));
    assert!(
        requests
            .lock()
            .expect("fixture retry-sleep mutex should not be poisoned")
            .is_empty(),
        "constructing and dropping an unpolled sleep future must not record a delay",
    );
    config
        .retry_sleeper()
        .sleep(Duration::from_millis(17))
        .await;
    cloned
        .retry_sleeper()
        .sleep(Duration::from_millis(29))
        .await;

    assert_eq!(
        *requests
            .lock()
            .expect("fixture retry-sleep mutex should not be poisoned"),
        vec![Duration::from_millis(17), Duration::from_millis(29)],
    );
    assert!(format!("{config:?}").contains("RecordingRetrySleeper"));
}

// Break caught: bypassing or losing the configured poll sleeper would make continuous-mode idle
// waits unobservable and prevent deterministic no-busy-loop contract tests.
#[tokio::test]
async fn poll_sleeper_builder_and_clone_route_requested_durations() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let config =
        PostgresProjectionConfig::new(selection()).with_poll_sleeper(RecordingPollSleeper {
            requests: requests.clone(),
        });
    let cloned = config.clone();

    drop(config.poll_sleeper().sleep(Duration::from_millis(11)));
    assert!(
        requests
            .lock()
            .expect("fixture poll-sleep mutex should not be poisoned")
            .is_empty(),
        "constructing and dropping an unpolled sleep future must not record a wait",
    );
    config.poll_sleeper().sleep(Duration::from_millis(17)).await;
    cloned.poll_sleeper().sleep(Duration::from_millis(29)).await;

    assert_eq!(
        *requests
            .lock()
            .expect("fixture poll-sleep mutex should not be poisoned"),
        vec![Duration::from_millis(17), Duration::from_millis(29)],
    );
    assert!(format!("{config:?}").contains("RecordingPollSleeper"));
}

// Break caught: hardcoding the fixture sentinel in the adapter classifier would discard the
// actual application hook source and make distinct operational failures indistinguishable.
#[test]
fn after_commit_error_classifier_forwards_distinct_sources() {
    let position = DeliveryPosition::new(NonZeroU64::new(7).expect("positive test position"));
    for source_message in ["hook source alpha", "hook source beta"] {
        assert_eq!(
            classify_runner_error(
                TransactionalProjectionError::AfterCommitFailed {
                    committed_position: position,
                    source: Box::new(std::io::Error::other(source_message)),
                },
                Some(ProjectionApplicationBehavior::AfterCommitFail),
            ),
            ProjectionFailureObservation::AfterCommitFailed {
                committed_position: position,
                source: source_message.to_owned(),
            },
        );
    }
}

// Break caught: changing the component ledger identity can make destination migration state
// collide with another projection component or cause this migration to run unexpectedly.
#[tokio::test]
async fn destination_migration_records_its_exact_component_ledger_row() {
    assert_isolated_database_contract(|database| {
        Box::pin(async move {
            let store = PostgresProjectionStore::from_pool(database.clone_pool());
            store
                .migrate()
                .await
                .expect("destination migration should succeed");
            assert_eq!(
                query_scalar::<_, i64>(
                    "SELECT version FROM eventcore_projection_schema_versions WHERE component = $1",
                )
                .bind("projection-destination")
                .fetch_one(database.pool())
                .await
                .expect("destination ledger row should be observable"),
                2,
            );
        })
    })
    .await;
}

// Break caught: reporting the global frontier as stopped without checking the selected page
// would block a projection whose source contains only unselected events.
#[tokio::test]
async fn batch_catches_up_when_the_frontier_contains_only_unselected_events() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            let stream_id = StreamId::try_new("invoice::unselected").expect("valid stream ID");
            let writes = StreamWrites::new()
                .register_stream(stream_id.clone(), StreamVersion::new(0))?
                .append(UnselectedEvent { stream_id })?;
            let _ = fixture.event_store.append_events(writes).await?;
            let through = fixture.source.high_watermark().await?;
            assert_eq!(
                fixture
                    .run_batch()
                    .await
                    .expect("batch run should complete"),
                ContractRunOutcome::CaughtUp {
                    processed: 0,
                    skipped: 0,
                    through,
                },
            );
            Ok(())
        })
    })
    .await;
}

#[derive(Clone, Deserialize, Serialize)]
struct UnselectedEvent {
    stream_id: StreamId,
}

impl Event for UnselectedEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "invoice-voided"
    }
}

// Break caught: committing only the application effect or only durable progress would either
// redeliver a non-idempotent increment or permanently lose an event after restart.
#[tokio::test]
async fn effect_and_progress_commit_atomically() {
    assert_fixture_contract(|fixture| Box::pin(transactional_projection_contract(fixture))).await;
}

// Break caught: applying a non-idempotent read-model mutation outside the runner transaction
// would make an application error visible even though its position remains pending.
#[tokio::test]
async fn application_mutation_failure_rolls_back_effect_and_progress() {
    assert_fixture_contract(|fixture| Box::pin(mutation_failure_rolls_back_contract(fixture)))
        .await;
}

// Break caught: persisting progress through another connection, or committing the mutation first,
// would leave a non-idempotent effect visible when the progress write fails.
#[tokio::test]
async fn progress_failure_rolls_back_effect_and_progress() {
    assert_fixture_contract(|fixture| Box::pin(progress_failure_rolls_back_contract(fixture)))
        .await;
}

// Break caught: restarting from a source cursor instead of durable destination progress would
// reapply the first non-idempotent event before it reaches the newly appended event.
#[tokio::test]
async fn restart_resumes_from_last_committed_position() {
    assert_fixture_contract(|fixture| {
        Box::pin(restart_resumes_from_committed_position_contract(fixture))
    })
    .await;
}

// Break caught: dropping a selected decode failure or advancing past it would permanently lose
// malformed persisted input instead of returning a typed error at the pending position.
#[tokio::test]
async fn malformed_selected_input_returns_decode_and_does_not_advance() {
    assert_fixture_contract(|fixture| Box::pin(malformed_selected_input_contract(fixture))).await;
}

// Break caught: collapsing identity violations loses the operator-visible distinction between a
// new source and a changed selection, and either mismatch must stop before application code.
#[tokio::test]
async fn source_identity_mismatch_stops_before_application_code() {
    assert_fixture_contract(|fixture| Box::pin(source_identity_mismatch_contract(fixture))).await;
}

// Break caught: collapsing identity violations loses the operator-visible distinction between a
// changed selection and a new source, and either mismatch must stop before application code.
#[tokio::test]
async fn selection_identity_mismatch_stops_before_application_code() {
    assert_fixture_contract(|fixture| Box::pin(selection_identity_mismatch_contract(fixture)))
        .await;
}

#[tokio::test]
async fn legacy_leader_excludes_the_transactional_runner_in_the_same_database() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given a legacy projector leading this name,
            let _guard = fixture
                .event_store
                .try_acquire(fixture.projector_name.as_ref())
                .await
                .expect("legacy leadership");
            // When the transactional runner starts under that name,
            let outcome = run_transactional_projection(
                fixture.projector(None, None),
                &fixture.source,
                &fixture.store,
                PostgresProjectionConfig::new(fixture.selection.clone()),
            )
            .await;
            // Then it must not start a second independent read model.
            assert!(
                matches!(outcome, Err(TransactionalProjectionError::LeadershipBusy)),
                "{outcome:?}"
            );
            Ok(())
        })
    })
    .await;
}

#[tokio::test]
async fn recovery_waits_for_the_failed_session_but_not_other_connections() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given a backend still alive on the server and an independent observer
            let pool = fixture.database.pool();
            let mut session = pool.acquire().await?;
            let pid = query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *session)
                .await?;
            let mut recovery = std::pin::pin!(wait_for_disconnect(pool, pid));

            // When the runner is ready before PostgreSQL notices the disconnect
            assert!(
                timeout(Duration::from_millis(50), &mut recovery)
                    .await
                    .is_err()
            );
            session.close().await?;

            // Then recovery can proceed even though the observer is still connected
            recovery.await
        })
    })
    .await;
}

// Break caught: treating a failed commit acknowledgement as a proven rollback can cause an
// in-memory retry or an after-commit action to duplicate work after PostgreSQL committed it.
#[tokio::test]
async fn commit_acknowledgement_loss_is_indeterminate_without_after_commit_or_retry() {
    assert_fixture_contract(|fixture| Box::pin(commit_acknowledgement_loss_contract(fixture)))
        .await;
}

// Break caught: an unbounded retry loop, an off-by-one retry count, or retaining a failed
// transaction would exceed the configured attempts or expose its transaction-scoped rows.
#[tokio::test]
async fn retry_exhaustion_is_bounded_and_rolls_back_every_attempt() {
    assert_fixture_contract(|fixture| Box::pin(retry_exhaustion_contract(fixture))).await;
}

// Break caught: retrying in the failed transaction, or ignoring the maximum-delay cap, would
// retain both attempt rows or exceed the fixture's bound before the successful application.
#[tokio::test]
async fn transient_retry_uses_a_fresh_transaction_and_capped_delay() {
    assert_fixture_contract(|fixture| Box::pin(transient_retry_success_contract(fixture))).await;
}

// Break caught: returning `initial.min(maximum)` for every retry would flatten exponential
// backoff instead of requesting 10 ms, 20 ms, then the capped 25 ms.
#[tokio::test]
async fn retry_backoff_grows_exponentially_then_caps_at_the_maximum() {
    assert_fixture_contract(|fixture| Box::pin(exponential_retry_backoff_contract(fixture))).await;
}

// Break caught: multiplying a finite policy into infinity without saturating can panic, hang, or
// pass a non-representable duration instead of capping later retries at 25 ms.
#[tokio::test]
async fn retry_backoff_saturates_finite_multiplier_overflow_without_panicking() {
    assert_fixture_contract(|fixture| Box::pin(finite_overflow_retry_backoff_contract(fixture)))
        .await;
}

// Break caught: reapplying from an in-memory cursor without reloading durable progress would
// duplicate application work after another invocation committed the pending position.
#[tokio::test]
async fn retry_reloads_progress_before_reapplying() {
    assert_fixture_contract(|fixture| Box::pin(retry_reloads_progress_contract(fixture))).await;
}

// Break caught: committing the failed application transaction, or counting skip as processed,
// would expose its mutation instead of advancing only progress in a fresh transaction.
#[tokio::test]
async fn skip_rolls_back_application_work_and_advances_only_progress() {
    assert_fixture_contract(|fixture| Box::pin(explicit_skip_contract(fixture))).await;
}

// Break caught: advancing the stopped position or losing prior run counters would make a caller
// unable to resume the exact pending event with truthful processed and skipped totals.
#[tokio::test]
async fn stop_leaves_exact_position_pending_with_prior_counts() {
    assert_fixture_contract(|fixture| Box::pin(stop_leaves_position_pending_contract(fixture)))
        .await;
}

// Break caught: treating fatal as retry, skip, or stop would lose its typed application failure
// or advance durable progress for a transaction that must remain pending.
#[tokio::test]
async fn fatal_returns_application_failure_without_progress_or_hook() {
    assert_fixture_contract(|fixture| Box::pin(fatal_leaves_position_pending_contract(fixture)))
        .await;
}

// Break caught: invoking the hook before commit or on a rollback path would let it observe
// missing durable state or run for an event whose application transaction failed.
#[tokio::test]
async fn after_commit_observes_committed_state_and_is_suppressed_on_rollback() {
    assert_fixture_contract(|fixture| {
        Box::pin(after_commit_ordering_and_rollback_contract(fixture))
    })
    .await;
}

// Break caught: reapplying an event or replaying a failed in-process hook after its transaction
// committed would duplicate non-idempotent application or notification work.
#[tokio::test]
async fn after_commit_failure_reports_committed_position_without_replay() {
    assert_fixture_contract(|fixture| Box::pin(after_commit_failure_contract(fixture))).await;
}

#[tokio::test]
async fn deferred_unique_violation_is_skipped_and_the_next_event_commits() {
    assert_fixture_contract(|fixture| Box::pin(async move {
        // Given a duplicate at position two detected only on COMMIT
        let positions = fixture.append_values(&[serde_json::json!({}), serde_json::json!({}), serde_json::json!({})]).await?;
        let _ = query("ALTER TABLE projection_attempts ADD CONSTRAINT once_per_position UNIQUE (position) DEFERRABLE INITIALLY DEFERRED")
            .execute(fixture.database.pool()).await?;
        let _ = query("INSERT INTO projection_attempts VALUES (2)").execute(fixture.database.pool()).await?;
        let mut projector = fixture.projector(None, None);
        projector.on_database_error = Some(|failure| {
            assert_eq!(failure.error().as_database_error().unwrap().code().as_deref(), Some("23505"));
            assert_eq!(failure.position().get(), 2);
            assert_eq!(failure.attempt().into_inner().get(), 1);
            ProjectionFailureDecision::Skip
        });
        // When the same policy that handles immediate violations skips the rejected effect
        let outcome = run_transactional_projection(projector, &fixture.source, &fixture.store,
            PostgresProjectionConfig::new(fixture.selection.clone())).await?;
        // Then only the accepted events run their hooks, and progress reaches the third event
        assert_eq!(outcome, ProjectionRunOutcome::CaughtUp { processed: 2, skipped: 1, through: Some(positions[2]) });
        assert_eq!(fixture.progress().await?.unwrap().position, positions[2]);
        assert_eq!(fixture.effect_count().await?, 2);
        assert_eq!(fixture.hook_log().await?, [ProjectionHookLogEntry::Committed(positions[0]), ProjectionHookLogEntry::Committed(positions[2])]);
        Ok(())
    })).await;
}

#[tokio::test]
async fn ambiguous_server_responses_never_authorize_retries_or_skips() {
    for code in ["08007", "40003"] {
        assert_fixture_contract(move |fixture| {
            Box::pin(async move {
                // Given a server response that does not confirm rollback
                let expected = fixture.append_values(&[serde_json::json!({})]).await?[0];
                let _ = sqlx::raw_sql(&format!(
                    "CREATE FUNCTION ambiguous() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                     RAISE EXCEPTION 'unknown outcome' USING ERRCODE = '{code}'; END $$;
                     CREATE CONSTRAINT TRIGGER ambiguous AFTER INSERT ON projection_attempts
                     DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION ambiguous();"
                ))
                .execute(fixture.database.pool())
                .await?;
                let mut projector = fixture.projector(None, None);
                projector.on_database_error = Some(|_| panic!("uncertain commit reached policy"));
                // When COMMIT returns the ambiguous response
                let error = run_transactional_projection(
                    projector,
                    &fixture.source,
                    &fixture.store,
                    PostgresProjectionConfig::new(fixture.selection.clone()),
                )
                .await
                .unwrap_err();
                // Then no hook ran and the diagnostic preserves SQLSTATE
                let TransactionalProjectionError::CommitIndeterminate { position, source } = error
                else {
                    panic!("expected an indeterminate commit, got {error:?}");
                };
                assert_eq!(position, expected);
                assert_eq!(
                    source
                        .downcast_ref::<sqlx::Error>()
                        .unwrap()
                        .as_database_error()
                        .unwrap()
                        .code()
                        .as_deref(),
                    Some(code)
                );
                assert_eq!(fixture.hook_attempt_count().await?, 0);
                Ok(())
            })
        })
        .await;
    }
}

#[tokio::test]
async fn fatal_commit_rejection_preserves_the_database_error() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given an event that violates a deferred constraint
            let expected = fixture.append_values(&[serde_json::json!({})]).await?[0];
            let _ = sqlx::raw_sql(
                "ALTER TABLE projection_attempts ADD UNIQUE (position) DEFERRABLE INITIALLY DEFERRED;
                 INSERT INTO projection_attempts VALUES (1);",
            ).execute(fixture.database.pool()).await?;
            // When the default decision is fatal
            let error = run_transactional_projection(fixture.projector(None, None), &fixture.source,
                &fixture.store, PostgresProjectionConfig::new(fixture.selection.clone())).await.unwrap_err();
            // Then it was the commit, not apply, that failed
            let TransactionalProjectionError::CommitRejected { position, source } = error else {
                panic!("expected rejected commit, got {error:?}");
            };
            assert_eq!(position, expected);
            assert_eq!(source.as_database_error().unwrap().code().as_deref(), Some("23505"));
            assert_eq!(fixture.progress().await?, None);
            assert_eq!(fixture.hook_attempt_count().await?, 0);
            Ok(())
        })
    }).await;
}

#[tokio::test]
async fn rejecting_the_skip_commit_does_not_consult_the_failure_hook_again() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given a progress constraint checked only at commit
            let expected = fixture.append_values(&[serde_json::json!({})]).await?[0];
            let _ = sqlx::raw_sql(
                "CREATE TABLE allowed (position BIGINT PRIMARY KEY);
                 ALTER TABLE eventcore_projection_progress ADD FOREIGN KEY (last_position)
                 REFERENCES allowed(position) DEFERRABLE INITIALLY DEFERRED;",
            )
            .execute(fixture.database.pool())
            .await?;
            fixture.select_application_behavior(ProjectionApplicationBehavior::Skip);
            let mut projector = fixture.projector(None, None);
            projector.on_database_error = Some(|failure| {
                assert!(
                    matches!(failure.error(), sqlx::Error::Protocol(_)),
                    "only apply may consult the policy"
                );
                ProjectionFailureDecision::Skip
            });
            // When the application fails and PostgreSQL rejects the requested skip
            let error = run_transactional_projection(
                projector,
                &fixture.source,
                &fixture.store,
                PostgresProjectionConfig::new(fixture.selection.clone()),
            )
            .await
            .unwrap_err();
            // Then the event remains pending with no effect or hook
            let TransactionalProjectionError::CommitRejected { position, source } = error else {
                panic!("expected rejected skip, got {error:?}");
            };
            assert_eq!(position, expected);
            assert_eq!(
                source.as_database_error().unwrap().code().as_deref(),
                Some("23503")
            );
            assert_eq!(fixture.progress().await?, None);
            assert_eq!(fixture.effect_count().await?, 0);
            assert_eq!(fixture.hook_attempt_count().await?, 0);
            Ok(())
        })
    })
    .await;
}

#[tokio::test]
async fn commit_rejection_shares_the_application_retry_budget() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given an application failure followed by a commit rejection
            let expected = fixture.append_values(&[serde_json::json!({})]).await?[0];
            let _ = sqlx::raw_sql(
                "ALTER TABLE projection_attempts ADD UNIQUE (position) DEFERRABLE INITIALLY DEFERRED;
                 INSERT INTO projection_attempts VALUES (1);",
            ).execute(fixture.database.pool()).await?;
            fixture.select_application_behavior(ProjectionApplicationBehavior::RetryThenApply);
            let mut projector = fixture.projector(None, None);
            projector.on_database_error = Some(|failure| {
                let attempt = if failure.error().as_database_error().is_some() { 2 } else { 1 };
                assert_eq!(failure.attempt().into_inner().get(), attempt);
                ProjectionFailureDecision::Retry
            });
            // When only one retry is available across both hooks
            let config = PostgresProjectionConfig::new(fixture.selection.clone())
                .with_retry_policy(ProjectionRetryPolicy::new(1, Duration::ZERO, 1.0, Duration::ZERO).unwrap());
            let error = run_transactional_projection(projector, &fixture.source, &fixture.store, config).await.unwrap_err();
            // Then the second failure is terminal and not misreported as disabled retries
            assert!(!error.to_string().contains("max_retries = 0"));
            let TransactionalProjectionError::RetryExhausted { position, attempts: 2, source } = error else {
                panic!("expected exhausted retries, got {error:?}");
            };
            assert_eq!(position, expected);
            assert!(source.downcast_ref::<sqlx::Error>().unwrap().as_database_error().is_some());
            assert_eq!(fixture.progress().await?, None);
            assert_eq!(fixture.effect_count().await?, 0);
            assert_eq!(fixture.hook_attempt_count().await?, 0);
            Ok(())
        })
    }).await;
}

#[tokio::test]
async fn deferred_serialization_failure_retries_in_a_new_transaction() {
    assert_fixture_contract(|fixture| Box::pin(async move {
        // Given a deferred trigger returning 40001 only on the first commit (sequences don't roll back)
        let position = fixture.append_values(&[serde_json::json!({})]).await?[0];
        let _ = sqlx::raw_sql("CREATE SEQUENCE calls;
            CREATE FUNCTION reject_once() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                IF nextval('calls') = 1 THEN RAISE serialization_failure; END IF; RETURN NEW; END $$;
            CREATE CONSTRAINT TRIGGER conflict AFTER INSERT ON projection_attempts
            DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_once();")
            .execute(fixture.database.pool()).await?;
        let mut projector = fixture.projector(None, None);
        projector.on_database_error = Some(|failure| {
            assert_eq!(failure.error().as_database_error().unwrap().code().as_deref(), Some("40001"));
            assert_eq!(failure.attempt().into_inner().get(), 1);
            ProjectionFailureDecision::Retry
        });
        // When a retry is available
        let config = PostgresProjectionConfig::new(fixture.selection.clone())
            .with_retry_policy(ProjectionRetryPolicy::new(1, Duration::from_millis(7), 1.0, Duration::from_secs(1)).unwrap())
            .with_retry_sleeper(RecordingRetrySleeper { requests: fixture.retry_sleep_requests.clone() });
        let outcome = run_transactional_projection(projector, &fixture.source, &fixture.store, config).await?;
        // Then the new attempt alone produces a durable effect and a hook
        assert_eq!(outcome, ProjectionRunOutcome::CaughtUp { processed: 1, skipped: 0, through: Some(position) });
        assert_eq!(fixture.retry_sleep_requests().await?, [Duration::from_millis(7)]);
        let transactions = fixture.application_attempt_transaction_tokens().await?;
        assert_eq!(transactions.len(), 2);
        assert_ne!(transactions[0], transactions[1]);
        assert_eq!(fixture.effect_count().await?, 1);
        assert_eq!(fixture.hook_attempt_count().await?, 1);
        Ok(())
    })).await;
}

#[tokio::test]
async fn cancellation_in_apply_finishes_the_hook_but_not_the_page() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given two events in one page and shutdown requested during the first apply
            let positions = fixture
                .append_values(&[serde_json::json!({}), serde_json::json!({})])
                .await?;
            let token = tokio_util::sync::CancellationToken::new();
            let mut projector = fixture.projector(None, None);
            projector.cancel_in_apply = Some(token.clone());
            // When continuous delivery stops
            let outcome = run_transactional_projection(
                projector,
                &fixture.source,
                &fixture.store,
                PostgresProjectionConfig::new(fixture.selection.clone()).continuous(token),
            )
            .await?;
            // Then the first hook runs and the next batch resumes at the second event
            assert_eq!(
                outcome,
                ProjectionRunOutcome::Cancelled {
                    processed: 1,
                    skipped: 0
                }
            );
            assert_eq!(
                fixture.hook_log().await?,
                [ProjectionHookLogEntry::Committed(positions[0])]
            );
            let resumed = fixture
                .run_with_timeout(PostgresProjectionConfig::new(fixture.selection.clone()))
                .await?;
            assert_eq!(
                resumed,
                ProjectionRunOutcome::CaughtUp {
                    processed: 1,
                    skipped: 0,
                    through: Some(positions[1])
                }
            );
            Ok(())
        })
    })
    .await;
}

#[derive(Debug)]
struct CancelDuringSleep(tokio_util::sync::CancellationToken);

impl ProjectionRetrySleeper for CancelDuringSleep {
    fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {
            self.0.cancel();
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn cancellation_interrupts_retry_wait_without_advancing_progress() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given a failed attempt with an indefinite retry wait
            let _ = fixture.append_values(&[serde_json::json!({})]).await?;
            fixture.select_application_behavior(ProjectionApplicationBehavior::RetryThenApply);
            let token = tokio_util::sync::CancellationToken::new();
            let config = PostgresProjectionConfig::new(fixture.selection.clone())
                .continuous(token.clone())
                .with_retry_policy(
                    ProjectionRetryPolicy::new(
                        1,
                        Duration::from_secs(1),
                        1.0,
                        Duration::from_secs(1),
                    )
                    .unwrap(),
                )
                .with_retry_sleeper(CancelDuringSleep(token));
            // When shutdown arrives inside the sleeper
            let outcome = timeout(
                RUN_TIMEOUT,
                run_transactional_projection(
                    fixture.projector(None, None),
                    &fixture.source,
                    &fixture.store,
                    config,
                ),
            )
            .await
            .expect("shutdown must interrupt the wait")?;
            // Then the event is pending without another attempt
            assert_eq!(
                outcome,
                ProjectionRunOutcome::Cancelled {
                    processed: 0,
                    skipped: 0
                }
            );
            assert_eq!(fixture.application_attempts.load(Ordering::SeqCst), 1);
            assert_eq!(fixture.progress().await?, None);
            Ok(())
        })
    })
    .await;
}

#[tokio::test]
async fn first_retry_explains_when_retries_are_disabled() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given the default policy and a transient failure
            let _ = fixture.append_values(&[serde_json::json!({})]).await?;
            fixture.select_application_behavior(ProjectionApplicationBehavior::RetryThenApply);
            // When the projector asks to retry
            let error = run_transactional_projection(
                fixture.projector(None, None),
                &fixture.source,
                &fixture.store,
                PostgresProjectionConfig::new(fixture.selection.clone()),
            )
            .await
            .unwrap_err();
            // Then the diagnostic identifies the setting, without silently changing the policy
            assert!(matches!(
                error,
                TransactionalProjectionError::RetryExhausted { attempts: 1, .. }
            ));
            assert!(error.to_string().contains("max_retries = 0"), "{error}");
            Ok(())
        })
    })
    .await;
}

#[tokio::test]
#[tracing_test::traced_test]
async fn final_release_failure_preserves_the_committed_batch_outcome() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given a hook that closes only its own leader session after the final commit
            let through = fixture.append_values(&[serde_json::json!({})]).await?[0];
            let mut projector = fixture.projector(None, None);
            projector.disconnect_after_commit = true;

            // When the run finishes without another destination write
            let outcome = run_transactional_projection(
                projector,
                &fixture.source,
                &fixture.store,
                PostgresProjectionConfig::new(fixture.selection.clone()),
            )
            .await?;

            // Then the caller gets the actual outcome, and cleanup is observable
            assert_eq!(
                outcome,
                ProjectionRunOutcome::CaughtUp {
                    processed: 1,
                    skipped: 0,
                    through: Some(through)
                }
            );
            assert_eq!(fixture.effect_count().await?, 1);
            assert_eq!(
                fixture
                    .store
                    .progress(&fixture.projector_name)
                    .await?
                    .expect("committed")
                    .position(),
                through
            );
            Ok(())
        })
    })
    .await;
    assert!(logs_contain("Failed to release projection leadership"));
}

#[tokio::test]
#[tracing_test::traced_test]
async fn final_release_failure_preserves_the_original_hook_error() {
    assert_fixture_contract(|fixture| {
        Box::pin(async move {
            // Given a hook that fails after closing its leader session
            let position = fixture.append_values(&[serde_json::json!({})]).await?[0];
            fixture.select_application_behavior(ProjectionApplicationBehavior::AfterCommitFail);
            let mut projector = fixture.projector(None, None);
            projector.disconnect_after_commit = true;

            // When both the hook and the subsequent release fail
            let error = run_transactional_projection(
                projector,
                &fixture.source,
                &fixture.store,
                PostgresProjectionConfig::new(fixture.selection.clone()),
            )
            .await
            .expect_err("the hook failure must reach the caller");

            // Then the caller can still identify the committed work and the cause
            let TransactionalProjectionError::AfterCommitFailed {
                committed_position,
                source,
            } = error
            else {
                panic!("expected hook error, got {error:?}");
            };
            assert_eq!(committed_position, position);
            assert_eq!(source.to_string(), AFTER_COMMIT_FAILURE_SENTINEL);
            Ok(())
        })
    })
    .await;
    assert!(logs_contain("Failed to release projection leadership"));
}

// Break caught: deriving fixture projector names from a constant lets independent schemas collide
// on PostgreSQL's database-wide advisory-lock namespace under parallel nextest execution.
#[tokio::test]
async fn independent_schema_fixtures_acquire_distinct_leadership_and_retain_their_identity() {
    let result = fixture_lifecycle::run_fixture(
        [AtomicFixtureOwner::plan(), AtomicFixtureOwner::plan()],
        fixture_lifecycle::FixtureTimeouts::new(Duration::from_secs(15)),
        initialize_atomic_fixture_pair,
        |owners| {
            Box::pin(async move {
                let [left_owner, right_owner] = owners;
                let left = left_owner
                    .fixture
                    .as_mut()
                    .expect("left fixture should initialize");
                let right = right_owner
                    .fixture
                    .as_mut()
                    .expect("right fixture should initialize");
                let left_name = left.projector_name.clone();
                let right_name = right.projector_name.clone();
                assert_ne!(
                    left_name, right_name,
                    "fixture identities must be schema-specific"
                );

                let _ = left.append_values(&[serde_json::json!({})]).await?;
                let _ = right.append_values(&[serde_json::json!({})]).await?;
                let barrier = Arc::new(Barrier::new(2));
                left.with_apply_barrier(barrier.clone());
                right.with_apply_barrier(barrier);
                let (left_run, right_run) = tokio::join!(left.run_batch(), right.run_batch());
                assert!(matches!(
                    left_run?,
                    ContractRunOutcome::CaughtUp { processed: 1, .. }
                ));
                assert!(matches!(
                    right_run?,
                    ContractRunOutcome::CaughtUp { processed: 1, .. }
                ));

                left.clear_apply_barrier();
                assert!(matches!(
                    left.run_batch().await?,
                    ContractRunOutcome::CaughtUp { processed: 0, .. }
                ));
                assert_eq!(
                    left.projector_name, left_name,
                    "fixture identity must persist across runs"
                );
                assert_eq!(
                    right.projector_name, right_name,
                    "fixture identity must persist across runs"
                );
                Ok(())
            })
        },
        cleanup_atomic_fixture_pair,
    )
    .await;
    if let Err(error) = result {
        match error {
            fixture_lifecycle::FixtureLifecycleError::InitializationPanicked(payload)
            | fixture_lifecycle::FixtureLifecycleError::BodyPanicked(payload)
            | fixture_lifecycle::FixtureLifecycleError::CleanupPanicked(payload) => {
                resume_unwind(payload)
            }
            other => panic!("two-fixture lifecycle failed: {other:?}"),
        }
    }
}

fn initialize_atomic_fixture_pair(
    owners: &mut [AtomicFixtureOwner; 2],
) -> fixture_lifecycle::FixtureFuture<'_, Result<(), FixtureError>> {
    Box::pin(async move {
        owners[0].initialize().await?;
        owners[1].initialize().await?;
        Ok(())
    })
}

fn cleanup_atomic_fixture_pair(
    owners: &mut [AtomicFixtureOwner; 2],
) -> fixture_lifecycle::FixtureFuture<'_, Result<(), FixtureError>> {
    Box::pin(async move {
        let [left_owner, right_owner] = owners;
        let (left, right) = fixture_lifecycle::cleanup_pair(
            RUN_TIMEOUT,
            left_owner.cleanup(),
            right_owner.cleanup(),
        )
        .await;
        left.map_err(|_| FixtureError::TimedOut)??;
        right.map_err(|_| FixtureError::TimedOut)??;
        Ok(())
    })
}

// Break caught: stopping after one non-empty page would strand selected events behind the page
// boundary while falsely reporting the captured frontier as caught up.
#[tokio::test]
async fn batch_drains_more_than_one_page() {
    assert_fixture_contract(|fixture| Box::pin(multi_page_batch_drain_contract(fixture))).await;
}

// Break caught: treating a missing source frontier as an error or manufacturing progress would
// prevent a newly deployed projection from completing cleanly before its first event.
#[tokio::test]
async fn batch_catches_up_when_source_is_initially_empty() {
    assert_fixture_contract(|fixture| Box::pin(initially_empty_batch_contract(fixture))).await;
}

// Break caught: requiring a selected event to certify completion would hang when the global
// source contains events but none satisfy the projection selection.
#[tokio::test]
async fn batch_catches_up_when_selection_matches_nothing() {
    assert_fixture_contract(|fixture| Box::pin(no_match_batch_contract(fixture))).await;
}

// Break caught: requiring durable progress to equal the global frontier would keep polling when
// a selected event is followed by an unselected event in the captured finite range.
#[tokio::test]
async fn batch_catches_up_through_a_trailing_unselected_frontier() {
    assert_fixture_contract(|fixture| Box::pin(trailing_unselected_frontier_contract(fixture)))
        .await;
}

// Break caught: returning early on an empty source before loading durable progress silently
// reuses a cursor bound to a different source and selection.
#[tokio::test]
async fn initially_empty_batch_validates_saved_identity_with_source_precedence() {
    assert_fixture_contract(|fixture| Box::pin(empty_source_identity_validation_contract(fixture)))
        .await;
}

// Break caught: returning early on an empty source before validating selection identity silently
// accepts a changed projection definition when its source identity is unchanged.
#[tokio::test]
async fn initially_empty_batch_validates_selection_only_mismatch() {
    assert_fixture_contract(|fixture| {
        Box::pin(empty_source_selection_identity_validation_contract(fixture))
    })
    .await;
}

// Break caught: validating identity only while applying an envelope silently accepts incompatible
// saved progress whenever a non-empty global frontier yields an empty selected page.
#[tokio::test]
async fn no_match_batch_validates_saved_identity_with_source_precedence() {
    assert_fixture_contract(|fixture| Box::pin(no_match_identity_validation_contract(fixture)))
        .await;
}

// Break caught: validating selection identity only while applying an event accepts a changed
// selection whenever the captured global range contains no selected envelope.
#[tokio::test]
async fn no_match_batch_validates_selection_only_mismatch() {
    assert_fixture_contract(|fixture| {
        Box::pin(no_match_selection_identity_validation_contract(fixture))
    })
    .await;
}

// Break caught: releasing leadership before the event transaction finishes permits two writers
// to race the same non-idempotent read model for one projector identity.
#[tokio::test]
async fn leadership_rejects_overlapping_second_writer_while_leader_is_active() {
    assert_fixture_contract(|fixture| Box::pin(overlapping_leadership_contract(fixture))).await;
}

// Break caught: classifying a terminated leader connection as recoverable progress failure, or
// writing through another pooled connection, lets a stale runner mutate effect or progress.
#[tokio::test]
async fn leadership_loss_of_exact_backend_fences_all_stale_writes() {
    assert_fixture_contract(|fixture| Box::pin(leadership_loss_fencing_contract(fixture))).await;
}

// Break caught: refreshing the finite frontier between pages would consume events appended after
// the run began and could prevent batch mode from ever terminating under sustained writes.
#[tokio::test]
async fn batch_captures_high_watermark_once_despite_concurrent_append() {
    assert_fixture_contract(|fixture| Box::pin(fixed_high_watermark_contract(fixture))).await;
}

type IsolatedDatabaseContractFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

async fn assert_isolated_database_contract(
    contract: impl for<'a> FnOnce(&'a IsolatedTestDatabase) -> IsolatedDatabaseContractFuture<'a>
    + 'static,
) {
    let result = fixture_lifecycle::run_fixture(
        IsolatedTestDatabase::plan(),
        fixture_lifecycle::FixtureTimeouts::new(Duration::from_secs(15)),
        initialize_isolated_database,
        |database| {
            Box::pin(async move {
                contract(database).await;
                Ok(())
            })
        },
        cleanup_isolated_database,
    )
    .await;
    if let Err(error) = result {
        match error {
            fixture_lifecycle::FixtureLifecycleError::InitializationPanicked(payload)
            | fixture_lifecycle::FixtureLifecycleError::BodyPanicked(payload)
            | fixture_lifecycle::FixtureLifecycleError::CleanupPanicked(payload) => {
                resume_unwind(payload)
            }
            other => panic!("isolated database fixture lifecycle failed: {other:?}"),
        }
    }
}

fn initialize_isolated_database(
    database: &mut IsolatedTestDatabase,
) -> fixture_lifecycle::FixtureFuture<'_, Result<(), sqlx::Error>> {
    Box::pin(async move { database.initialize().await })
}

fn cleanup_isolated_database(
    database: &mut IsolatedTestDatabase,
) -> fixture_lifecycle::FixtureFuture<'_, Result<(), sqlx::Error>> {
    Box::pin(async move { database.cleanup().await })
}

#[derive(Clone, Deserialize, Serialize)]
struct LedgerPayload {
    stream_id: StreamId,
    amount: i64,
}

#[derive(Clone, Deserialize, Serialize)]
struct LedgerCredit(LedgerPayload);

impl Event for LedgerCredit {
    fn stream_id(&self) -> &StreamId {
        &self.0.stream_id
    }

    fn event_type_name() -> &'static str {
        "ledger-credit"
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct LedgerDebit(LedgerPayload);

impl Event for LedgerDebit {
    fn stream_id(&self) -> &StreamId {
        &self.0.stream_id
    }

    fn event_type_name() -> &'static str {
        "ledger-debit"
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct UnsupportedLedgerEntry(LedgerPayload);

impl Event for UnsupportedLedgerEntry {
    fn stream_id(&self) -> &StreamId {
        &self.0.stream_id
    }

    fn event_type_name() -> &'static str {
        "ledger-unsupported"
    }
}

#[derive(Deserialize)]
enum LedgerApplicationEvent {
    Credit(i64),
    Debit(i64),
}

#[derive(Debug, Error)]
#[error("unsupported persisted event type {0}")]
struct UnsupportedLedgerEventType(String);

struct LedgerProjector {
    name: ProjectorName,
    applications: Arc<AtomicU64>,
    policy_invocations: Arc<AtomicU64>,
}

impl PostgresProjector for LedgerProjector {
    type Event = LedgerApplicationEvent;
    type Error = sqlx::Error;
    type AfterCommit = NoopAfterCommit;

    fn name(&self) -> &ProjectorName {
        &self.name
    }

    fn decode(
        &self,
        envelope: &PersistedEventEnvelope,
    ) -> Result<Self::Event, BoxedProjectionError> {
        let payload: LedgerPayload = serde_json::from_str(envelope.payload().get())
            .map_err(|error| -> BoxedProjectionError { Box::new(error) })?;
        match envelope.event_type().as_ref() {
            "ledger-credit" => Ok(LedgerApplicationEvent::Credit(payload.amount)),
            "ledger-debit" => Ok(LedgerApplicationEvent::Debit(payload.amount)),
            other => Err(Box::new(UnsupportedLedgerEventType(other.to_owned()))),
        }
    }

    async fn apply<'a, 'c>(
        &'a mut self,
        event: &'a Self::Event,
        _position: DeliveryPosition,
        transaction: &'a mut Transaction<'c, Postgres>,
    ) -> Result<Self::AfterCommit, Self::Error>
    where
        'c: 'a,
    {
        let delta = match event {
            LedgerApplicationEvent::Credit(amount) => *amount,
            LedgerApplicationEvent::Debit(amount) => -*amount,
        };
        let _ = query("UPDATE ledger_projection SET total = total + $1")
            .bind(delta)
            .execute(&mut **transaction)
            .await?;
        let _ = self.applications.fetch_add(1, Ordering::SeqCst);
        Ok(NoopAfterCommit)
    }

    fn on_error(
        &mut self,
        _failure: ProjectionFailureContext<'_, Self::Error>,
    ) -> ProjectionFailureDecision {
        let _ = self.policy_invocations.fetch_add(1, Ordering::SeqCst);
        ProjectionFailureDecision::Retry
    }
}

// Break caught: payload-only decoding cannot route selected persisted event types whose JSON
// representations are intentionally identical, and hides unsupported discriminators from the
// application's public decode boundary.
#[tokio::test]
async fn projector_decode_routes_by_persisted_event_type_and_rejects_unsupported_discriminator() {
    assert_isolated_database_contract(|database| {
        Box::pin(async move {
            // Given: three public EventCore event types share an identical persisted JSON shape.
            let event_store =
                eventcore_postgres::PostgresEventStore::from_pool(database.clone_pool());
            event_store.migrate().await;
            let delivery_source_id = source_id();
            let source = PostgresProjectionSource::from_pool(
                database.clone_pool(),
                delivery_source_id.clone(),
            );
            source
                .migrate()
                .await
                .expect("projection source migration should succeed");
            let store = PostgresProjectionStore::from_pool(database.clone_pool());
            store
                .migrate()
                .await
                .expect("projection destination migration should succeed");
            let _ = query("CREATE TABLE ledger_projection (total BIGINT NOT NULL)")
                .execute(database.pool())
                .await
                .expect("ledger read model should initialize");
            let _ = query("INSERT INTO ledger_projection (total) VALUES (0)")
                .execute(database.pool())
                .await
                .expect("ledger read model should have an initial row");

            let stream_id = StreamId::try_new(format!("ledger::{}", Uuid::now_v7()))
                .expect("ledger stream ID should be valid");
            let writes = StreamWrites::new()
                .register_stream(stream_id.clone(), StreamVersion::new(0))
                .expect("ledger stream should register")
                .append(LedgerCredit(LedgerPayload {
                    stream_id: stream_id.clone(),
                    amount: 7,
                }))
                .expect("credit should append")
                .append(LedgerDebit(LedgerPayload {
                    stream_id: stream_id.clone(),
                    amount: 2,
                }))
                .expect("debit should append")
                .append(UnsupportedLedgerEntry(LedgerPayload {
                    stream_id,
                    amount: 100,
                }))
                .expect("unsupported public event should append");
            let _ = event_store
                .append_events(writes)
                .await
                .expect("public EventCore append should succeed");

            let selection = ProjectionSelection::try_new(
                ProjectionSelectionId::try_new("ledger-routing-v1")
                    .expect("ledger selection identity should be valid"),
                ProjectionStreamFilter::All,
                ["ledger-credit", "ledger-debit", "ledger-unsupported"]
                    .into_iter()
                    .map(|event_type| {
                        EventTypeName::try_new(event_type)
                            .expect("ledger event type should be valid")
                    })
                    .collect(),
            )
            .expect("ledger selection should be valid");
            let through = source
                .high_watermark()
                .await
                .expect("ledger high-water read should succeed")
                .expect("ledger append should establish a high-water mark");
            let envelopes = source
                .read_envelopes(
                    &selection,
                    None,
                    DeliveryUpperBound::Inclusive(through),
                    BatchSize::new(10),
                )
                .await
                .expect("ledger delivery page should load");
            assert_eq!(envelopes.len(), 3);
            let credit_position = envelopes[0].position();
            let debit_position = envelopes[1].position();
            let unsupported_position = envelopes[2].position();
            assert!(credit_position < debit_position);
            assert!(debit_position < unsupported_position);

            let projector_name =
                ProjectorName::try_new(format!("ledger-routing-{}", database.schema))
                    .expect("ledger projector name should be valid");
            let applications = Arc::new(AtomicU64::new(0));
            let policy_invocations = Arc::new(AtomicU64::new(0));
            let retry_sleep_requests = Arc::new(Mutex::new(Vec::new()));
            let retry_policy = ProjectionRetryPolicy::new(
                2,
                Duration::from_millis(1),
                2.0,
                Duration::from_millis(2),
            )
            .expect("decode routing should have a nonzero retry allowance");

            // When: the public runner reaches the selected unsupported discriminator.
            let result = timeout(
                RUN_TIMEOUT,
                run_transactional_projection(
                    LedgerProjector {
                        name: projector_name.clone(),
                        applications: applications.clone(),
                        policy_invocations: policy_invocations.clone(),
                    },
                    &source,
                    &store,
                    PostgresProjectionConfig::new(selection.clone())
                        .with_retry_policy(retry_policy)
                        .with_retry_sleeper(RecordingRetrySleeper {
                            requests: retry_sleep_requests.clone(),
                        }),
                ),
            )
            .await
            .expect("ledger projection run should remain bounded");

            // Then: both supported meanings committed exactly, while the unsupported envelope
            // remains pending with its application-owned decode source intact.
            match result {
                Err(TransactionalProjectionError::Decode { position, source }) => {
                    assert_eq!(position, unsupported_position);
                    let unsupported = source
                        .downcast_ref::<UnsupportedLedgerEventType>()
                        .expect("decode must retain the application-owned discriminator error");
                    assert_eq!(
                        unsupported.to_string(),
                        "unsupported persisted event type ledger-unsupported"
                    );
                }
                other => {
                    panic!("expected exact unsupported discriminator decode failure: {other:?}")
                }
            }
            assert_eq!(
                query_scalar::<_, i64>("SELECT total FROM ledger_projection")
                    .fetch_one(database.pool())
                    .await
                    .expect("ledger read model should remain observable"),
                5
            );
            assert_eq!(applications.load(Ordering::SeqCst), 2);
            assert_eq!(policy_invocations.load(Ordering::SeqCst), 0);
            assert!(
                retry_sleep_requests
                    .lock()
                    .expect("decode retry-sleep log mutex should not be poisoned")
                    .is_empty(),
                "terminal decode failures must not invoke application retry sleeping"
            );
            let progress = store
                .progress(&projector_name)
                .await
                .expect("ledger progress should remain readable")
                .expect("the prior supported event should have committed progress");
            assert_eq!(progress.position(), debit_position);
            assert_eq!(progress.source_id(), &delivery_source_id);
            assert_eq!(progress.selection_id(), selection.id());
        })
    })
    .await;
}

#[derive(Clone, Deserialize, Serialize)]
struct ContextEvent {
    stream_id: StreamId,
    sequence: u8,
}

impl Event for ContextEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "projection-context-event"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
enum ContextApplicationError {
    #[error("first event transient failure")]
    FirstTransient,
    #[error("second event initial failure")]
    SecondInitial,
    #[error("second event final failure")]
    SecondFinal,
}

#[derive(Debug, PartialEq, Eq)]
struct RecordedFailureContext {
    position: DeliveryPosition,
    attempt: AttemptNumber,
    error: ContextApplicationError,
    message: String,
}

struct FailureContextProjector {
    name: ProjectorName,
    first_position: DeliveryPosition,
    second_position: DeliveryPosition,
    first_attempts: u32,
    second_attempts: u32,
    contexts: Arc<Mutex<Vec<RecordedFailureContext>>>,
}

impl PostgresProjector for FailureContextProjector {
    type Event = ContextEvent;
    type Error = ContextApplicationError;
    type AfterCommit = NoopAfterCommit;

    fn name(&self) -> &ProjectorName {
        &self.name
    }

    async fn apply<'a, 'c>(
        &'a mut self,
        event: &'a Self::Event,
        _position: DeliveryPosition,
        transaction: &'a mut Transaction<'c, Postgres>,
    ) -> Result<Self::AfterCommit, Self::Error>
    where
        'c: 'a,
    {
        let _ = query("UPDATE failure_context_projection SET total = total + 1")
            .execute(&mut **transaction)
            .await
            .expect("failure-context mutation should execute");
        match event.sequence {
            1 => {
                self.first_attempts += 1;
                if self.first_attempts == 1 {
                    return Err(ContextApplicationError::FirstTransient);
                }
                Ok(NoopAfterCommit)
            }
            2 => {
                self.second_attempts += 1;
                if self.second_attempts == 1 {
                    Err(ContextApplicationError::SecondInitial)
                } else {
                    Err(ContextApplicationError::SecondFinal)
                }
            }
            sequence => panic!("unexpected failure-context event sequence {sequence}"),
        }
    }

    fn on_error(
        &mut self,
        failure: ProjectionFailureContext<'_, Self::Error>,
    ) -> ProjectionFailureDecision {
        let error = *failure.error();
        let (expected_position, expected_attempt, expected_message) = match error {
            ContextApplicationError::FirstTransient => (
                self.first_position,
                AttemptNumber::new(NonZeroU32::new(1).expect("one is nonzero")),
                "first event transient failure",
            ),
            ContextApplicationError::SecondInitial => (
                self.second_position,
                AttemptNumber::new(NonZeroU32::new(1).expect("one is nonzero")),
                "second event initial failure",
            ),
            ContextApplicationError::SecondFinal => (
                self.second_position,
                AttemptNumber::new(NonZeroU32::new(2).expect("two is nonzero")),
                "second event final failure",
            ),
        };
        let message = failure.error().to_string();
        let decision = if failure.position() == expected_position
            && failure.attempt() == expected_attempt
            && message == expected_message
        {
            ProjectionFailureDecision::Retry
        } else {
            ProjectionFailureDecision::Fatal
        };
        self.contexts
            .lock()
            .expect("failure-context log mutex should not be poisoned")
            .push(RecordedFailureContext {
                position: failure.position(),
                attempt: failure.attempt(),
                error,
                message,
            });
        decision
    }
}

// Break caught: failure callbacks and terminal retry errors must retain the exact pending
// position, one-based attempt, and most recent borrowed application error across fresh
// transactions and subsequent events.
#[tokio::test]
async fn failure_context_and_retry_exhaustion_retain_exact_position_attempt_and_error() {
    assert_isolated_database_contract(|database| {
        Box::pin(async move {
            // Given: one transient event followed by an event that exhausts its retry budget.
            let event_store =
                eventcore_postgres::PostgresEventStore::from_pool(database.clone_pool());
            event_store.migrate().await;
            let delivery_source_id = source_id();
            let source = PostgresProjectionSource::from_pool(
                database.clone_pool(),
                delivery_source_id.clone(),
            );
            source
                .migrate()
                .await
                .expect("projection source migration should succeed");
            let store = PostgresProjectionStore::from_pool(database.clone_pool());
            store
                .migrate()
                .await
                .expect("projection destination migration should succeed");
            let _ = query("CREATE TABLE failure_context_projection (total BIGINT NOT NULL)")
                .execute(database.pool())
                .await
                .expect("failure-context read model should initialize");
            let _ = query("INSERT INTO failure_context_projection (total) VALUES (0)")
                .execute(database.pool())
                .await
                .expect("failure-context read model should have an initial row");

            let stream_id = StreamId::try_new(format!("projection-context::{}", Uuid::now_v7()))
                .expect("failure-context stream ID should be valid");
            let writes = StreamWrites::new()
                .register_stream(stream_id.clone(), StreamVersion::new(0))
                .expect("failure-context stream should register")
                .append(ContextEvent {
                    stream_id: stream_id.clone(),
                    sequence: 1,
                })
                .expect("first context event should append")
                .append(ContextEvent {
                    stream_id,
                    sequence: 2,
                })
                .expect("second context event should append");
            let _ = event_store
                .append_events(writes)
                .await
                .expect("public EventCore append should succeed");

            let selection = ProjectionSelection::try_new(
                ProjectionSelectionId::try_new("failure-context-v1")
                    .expect("failure-context selection identity should be valid"),
                ProjectionStreamFilter::All,
                vec![
                    EventTypeName::try_new(ContextEvent::event_type_name())
                        .expect("failure-context event type should be valid"),
                ],
            )
            .expect("failure-context selection should be valid");
            let through = source
                .high_watermark()
                .await
                .expect("failure-context high-water read should succeed")
                .expect("failure-context append should establish a high-water mark");
            let envelopes = source
                .read_envelopes(
                    &selection,
                    None,
                    DeliveryUpperBound::Inclusive(through),
                    BatchSize::new(10),
                )
                .await
                .expect("failure-context delivery page should load");
            assert_eq!(envelopes.len(), 2);
            let first_position = envelopes[0].position();
            let second_position = envelopes[1].position();

            let projector_name =
                ProjectorName::try_new(format!("failure-context-{}", database.schema))
                    .expect("failure-context projector name should be valid");
            let contexts = Arc::new(Mutex::new(Vec::new()));
            let retry_policy = ProjectionRetryPolicy::new(1, Duration::ZERO, 1.0, Duration::ZERO)
                .expect("one immediate retry should be valid");

            // When: each failure crosses the public on_error boundary.
            let result = timeout(
                RUN_TIMEOUT,
                run_transactional_projection(
                    FailureContextProjector {
                        name: projector_name.clone(),
                        first_position,
                        second_position,
                        first_attempts: 0,
                        second_attempts: 0,
                        contexts: contexts.clone(),
                    },
                    &source,
                    &store,
                    PostgresProjectionConfig::new(selection.clone())
                        .with_retry_policy(retry_policy),
                ),
            )
            .await
            .expect("failure-context projection run should remain bounded");

            // Then: contexts are exact and ordered, and the public terminal source is the last
            // failure rather than an earlier attempt.
            match result {
                Err(TransactionalProjectionError::RetryExhausted {
                    position,
                    attempts,
                    source,
                }) => {
                    assert_eq!(position, second_position);
                    assert_eq!(attempts, 2);
                    assert_eq!(
                        source.downcast_ref::<ContextApplicationError>().copied(),
                        Some(ContextApplicationError::SecondFinal)
                    );
                    assert_eq!(source.to_string(), "second event final failure");
                }
                other => panic!("expected exact retry exhaustion failure: {other:?}"),
            }
            assert_eq!(
                *contexts
                    .lock()
                    .expect("failure-context log mutex should not be poisoned"),
                vec![
                    RecordedFailureContext {
                        position: first_position,
                        attempt: AttemptNumber::new(NonZeroU32::new(1).expect("one is nonzero")),
                        error: ContextApplicationError::FirstTransient,
                        message: "first event transient failure".to_owned(),
                    },
                    RecordedFailureContext {
                        position: second_position,
                        attempt: AttemptNumber::new(NonZeroU32::new(1).expect("one is nonzero")),
                        error: ContextApplicationError::SecondInitial,
                        message: "second event initial failure".to_owned(),
                    },
                    RecordedFailureContext {
                        position: second_position,
                        attempt: AttemptNumber::new(NonZeroU32::new(2).expect("two is nonzero")),
                        error: ContextApplicationError::SecondFinal,
                        message: "second event final failure".to_owned(),
                    },
                ]
            );
            assert_eq!(
                query_scalar::<_, i64>("SELECT total FROM failure_context_projection")
                    .fetch_one(database.pool())
                    .await
                    .expect("failure-context read model should remain observable"),
                1,
                "all failed-attempt mutations must roll back"
            );
            let progress = store
                .progress(&projector_name)
                .await
                .expect("failure-context progress should remain readable")
                .expect("the first event should have committed progress");
            assert_eq!(progress.position(), first_position);
            assert_eq!(progress.source_id(), &delivery_source_id);
            assert_eq!(progress.selection_id(), selection.id());
        })
    })
    .await;
}
