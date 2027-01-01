//! The contract for transactional projection runners.
//!
//! A transactional runner commits each event's change to a read model in the
//! same transaction as the projector's progress, so an event changes the read
//! model exactly once. The runner in `eventcore-postgres` is the one shipped
//! implementation, and its tests run every function in this module. The
//! contract is written against traits and not against that runner so that
//! another backend offering the same guarantee can be held to it.
//!
//! This module is for backend authors. Applications that use the PostgreSQL
//! runner do not need it; see
//! [Project transactionally in PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md).
//!
//! # How the contract is organized
//!
//! A contract function cannot drive a runner directly, because it has to
//! inject faults (a failed progress write, a lost commit acknowledgement, a
//! terminated session) that only the backend's own test code can produce.
//! Each function therefore works through a *fixture*, a test double the
//! backend author writes, which owns an event source, a read model that
//! counts non-idempotent effects, and a runner. The function tells the fixture
//! what to append and how the projector should behave, asks it to run, and
//! asserts on what the fixture reports.
//!
//! | Fixture trait | Covers | Contract functions |
//! | --- | --- | --- |
//! | [`TransactionalProjectionFixture`] | Atomic effect and progress, rollback, retries, skip, stop, fatal failures, identity checks, after-commit actions | [`transactional_projection_contract`] through [`after_commit_failure_contract`] |
//! | [`TransactionalProjectionExecutionFixture`] | Paging, the captured frontier of a batch-mode run, leadership and fencing | [`multi_page_batch_drain_contract`] through [`fixed_high_watermark_contract`] |
//! | [`TransactionalProjectionContinuousFixture`] | Continuous polling and cancellation | [`continuous_delivery_contract`], [`continuous_idle_cancellation_contract`] |
//! | [`TransactionalProjectionResetFixture`] | Reset, and reset followed by replay | [`reset_busy_contract`] through [`legacy_checkpoint_reset_replay_contract`] |
//!
//! The observation types ([`ProjectionRunOutcome`],
//! [`ProjectionFailureObservation`], [`ProjectionProgressObservation`] and the
//! rest) are the vocabulary a fixture translates its backend's results into.
//!
//! # Terms
//!
//! The contract functions and the observation types use these words in one
//! fixed sense.
//!
//! A *source* delivers events in one sequence and numbers them with
//! [`DeliveryPosition`]s. Its *source identity* ([`DeliverySourceId`]) names
//! that sequence, because a position means nothing in any other.
//!
//! A *selection* is the set of streams and event types a projector receives,
//! and an event in that set is *selected*. The *selection identity*
//! ([`ProjectionSelectionId`]) is the name the application gives to one
//! definition of that set. Changing which events are selected without changing
//! the identity is the application's error; changing the identity tells the
//! runner that positions stored under the old one no longer describe what the
//! read model contains.
//!
//! *Progress* is the stored record of how far a projector has got: the
//! position of the last event whose transaction committed, together with the
//! source identity and selection identity it was reached under. A run that
//! finds progress stored under a different identity fails instead of
//! continuing from a position that no longer applies.
//!
//! The *pending position* is the position of the first selected event after
//! the stored progress, the one the next run will be handed first. A failure
//! that names a position names the pending one: that event's transaction did
//! not commit, so the event is delivered again.
//!
//! An *effect* is the change one applied event makes to the fixture's read
//! model. It is deliberately not idempotent, so applying an event twice is
//! visible. An *after-commit action* is the value a projector returns from a
//! successful application for the runner to execute once the event's
//! transaction has committed.
//!
//! The *frontier* is the position of the last event in the source at some
//! moment, selected or not. A batch-mode run reads the frontier once, when it
//! starts. That value is its *captured frontier*: the run delivers every
//! selected event up to it and then ends, and events appended later wait for
//! the next run. [`ProjectionRunOutcome::CaughtUp`] reports it as `through`.
//!
//! *Leadership* is the exclusive right to run one projector name, held by one
//! database session at a time. *Fencing* is the guarantee that a run which has
//! lost that session can no longer store anything, so that it cannot write
//! beside the run that took its place. The PostgreSQL runner achieves it by
//! writing every effect and every progress record through the session that
//! holds leadership: when the session ends, so do its uncommitted writes.
//!
//! # Calling a contract function
//!
//! Every function takes `&mut` to a fixture and expects it fresh: an empty
//! source, no progress, no effects. Build a new fixture for each call.
//!
//! A violated contract is a panic from an `assert!`, with a message that states
//! the requirement. The `Err` of the returned `Result` carries only the
//! fixture's own error, such as a failure to reach the database, and says
//! nothing about conformance.
//!
//! There is no macro that runs all of them; a backend writes one test per
//! function.

use std::error::Error;
use std::future::Future;
use std::time::Duration;

use eventcore_types::{
    BatchSize, DeliveryPosition, DeliverySourceId, ProjectionSelectionId, ProjectorName,
};
use serde_json::Value;

/// What the fixture's projector does when the runner hands it an event.
///
/// A contract function chooses a behavior with
/// [`TransactionalProjectionFixture::select_application_behavior`] or a sequence
/// of them with
/// [`select_application_script`](TransactionalProjectionFixture::select_application_script).
/// Every failing behavior except [`Fail`](Self::Fail) writes the effect first, so
/// that a read model left unchanged afterwards shows the runner rolled the write
/// back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionApplicationBehavior {
    /// Writes the effect and succeeds, returning an after-commit action that adds
    /// [`ProjectionHookLogEntry::Committed`] to the hook log.
    Apply,
    /// Returns an error without writing anything. No contract function selects it
    /// today; [`ApplyThenFail`](Self::ApplyThenFail) is the stricter case.
    Fail,
    /// Writes the effect, returns an error, and classifies the error as fatal. The
    /// fixture reports the run as
    /// [`ProjectionFailureObservation::ApplicationFatal`].
    ApplyThenFail,
    /// Writes the effect, returns an error, and asks the runner to retry, on every
    /// attempt at the event.
    Retry,
    /// Behaves as [`Retry`](Self::Retry) on the first invocation and as
    /// [`Apply`](Self::Apply) on the next.
    RetryThenApply,
    /// Writes the effect, then commits progress for the event's position through a
    /// separate connection, as a second runner would have, and finally returns an
    /// error and asks for a retry.
    RetryWithExternallyCommittedProgress,
    /// Writes the effect, returns an error, and asks the runner to skip the event.
    Skip,
    /// Writes the effect, returns an error, and asks the runner to stop.
    Stop,
    /// Writes the effect, returns an error, and classifies the error as fatal. The
    /// fixture reports the run as [`ProjectionFailureObservation::Application`].
    Fatal,
    /// Writes the effect and succeeds, returning an after-commit action that fails
    /// with [`AFTER_COMMIT_FAILURE_SENTINEL`] and adds nothing to the hook log.
    AfterCommitFail,
}

/// One entry in the hook log, the record the fixture's after-commit actions
/// leave behind.
///
/// An action may add its entry only after it has read, through a connection of
/// its own, the effect and the progress of the event it belongs to. The log
/// therefore shows both that the action ran and that it ran after the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionHookLogEntry {
    /// The action for the event at this position ran and found that event's effect
    /// and progress already stored.
    Committed(DeliveryPosition),
}

/// The three things a contract function reads from a fixture after a run,
/// gathered into one value so that two runs can be compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionContractObservation {
    /// The result of [`TransactionalProjectionFixture::effect_count`].
    pub effect_count: u64,
    /// The result of [`TransactionalProjectionFixture::progress`].
    pub progress: Option<ProjectionProgressObservation>,
    /// The result of [`TransactionalProjectionFixture::hook_log`].
    pub hook_log: Vec<ProjectionHookLogEntry>,
}

/// A projector's stored [progress](crate::projection_contract#terms), read back
/// through a connection that is not the runner's.
///
/// The contract compares all three fields, so a backend that stores the right
/// position under the wrong identity fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionProgressObservation {
    /// The source identity stored with the position.
    pub source_id: DeliverySourceId,
    /// The [selection identity](crate::projection_contract#terms) stored with the position.
    pub selection_id: ProjectionSelectionId,
    /// The position of the last event whose transaction committed.
    pub position: DeliveryPosition,
}

/// Why a run failed, in terms that do not depend on a backend's error type.
///
/// A fixture maps each error its runner returns to one variant. The contract
/// functions name the variant they require, so the mapping must keep apart the
/// cases the contract keeps apart: the two identity mismatches, a failure with
/// its position and the same failure without one. The three variants that mean
/// "the backend lost information" ([`ProgressWithoutPosition`](Self::ProgressWithoutPosition),
/// [`CommitIndeterminateWithoutPosition`](Self::CommitIndeterminateWithoutPosition),
/// [`UndifferentiatedIdentityMismatch`](Self::UndifferentiatedIdentityMismatch))
/// and [`Other`](Self::Other) are never expected, so returning one fails the
/// function that receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionFailureObservation {
    /// Another run for the same projector name held
    /// [leadership](crate::projection_contract#terms), so this one did nothing.
    LeadershipBusy,
    /// The run lost the session that held its leadership and stopped. Nothing it
    /// had not yet committed was stored.
    LeadershipLost,
    /// The projector wrote its effect and then returned an error it classified as
    /// fatal ([`ProjectionApplicationBehavior::ApplyThenFail`]).
    ApplicationFatal {
        /// Position left pending by the failed application mutation.
        position: DeliveryPosition,
    },
    /// The projector returned an error it classified as fatal
    /// ([`ProjectionApplicationBehavior::Fatal`]). A backend with one error for
    /// both cases tells them apart by the behavior the fixture selected.
    Application {
        /// Position left pending by the fatal application failure.
        position: DeliveryPosition,
    },
    /// The projector asked for a retry on every attempt the retry policy allowed.
    RetryExhausted {
        /// Position left pending after all attempts rolled back.
        position: DeliveryPosition,
        /// How many times the projector was invoked, counting the first attempt.
        attempts: u32,
    },
    /// The transaction could not store progress, and was rolled back with the
    /// effect in it.
    Progress {
        /// Position whose effect and progress transaction was rolled back.
        position: DeliveryPosition,
    },
    /// Progress could not be stored and the backend's error did not say for which
    /// position. No contract function accepts this.
    ProgressWithoutPosition,
    /// A selected event's stored payload could not be decoded into the projector's
    /// event type.
    Decode {
        /// Position left pending by the malformed selected envelope.
        position: DeliveryPosition,
    },
    /// Stored progress belongs to a different source identity than the run was
    /// configured with.
    SourceIdentityMismatch,
    /// Stored progress belongs to a different
    /// [selection identity](crate::projection_contract#terms) than the run was
    /// configured with.
    SelectionIdentityMismatch,
    /// The commit was sent and no answer came back, so the runner cannot say
    /// whether the event's transaction was stored.
    CommitIndeterminate {
        /// Position whose commit acknowledgement was lost.
        position: DeliveryPosition,
    },
    /// A commit went unanswered and the backend's error did not say for which
    /// position. No contract function accepts this.
    CommitIndeterminateWithoutPosition,
    /// The event's transaction committed and its after-commit action then failed.
    AfterCommitFailed {
        /// Position already committed before the action ran.
        committed_position: DeliveryPosition,
        /// The text of the error the action returned.
        source: String,
    },
    /// Stored progress did not match the run's configuration and the backend's
    /// error did not say whether the source or the selection differed. No contract
    /// function accepts this.
    UndifferentiatedIdentityMismatch,
    /// Any error the variants above do not describe, and any run that succeeded
    /// where the fixture had staged a failure. No contract function accepts this.
    Other,
}

/// The result of [`TransactionalProjectionFixture::run_batch_attempt`]: a run
/// that returned an outcome, or one that returned an error the fixture has
/// classified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionAttemptObservation {
    /// The run returned an outcome. This includes a run the projector stopped.
    Completed(ProjectionRunOutcome),
    /// The run returned an error.
    Failed(ProjectionFailureObservation),
}

/// The controls and observations the core contract functions need from a
/// backend's test fixture.
///
/// An implementation owns an event source, a runner, and a read model in which
/// every applied event adds one to a count that applying it twice would add
/// twice. It exposes what a user of the runner could observe (outcomes,
/// errors, the read model, stored progress) and may use backend internals such
/// as a connection pool or a fault-injecting proxy to bring the required
/// failures about.
///
/// The module's [terms](crate::projection_contract#terms) define "selected",
/// "progress", "pending" and "captured frontier" as the methods below use them.
pub trait TransactionalProjectionFixture {
    /// The error a fixture method returns when the fixture itself cannot do its
    /// job, for example when the database is unreachable. A contract function
    /// passes it through unchanged.
    type Error: Error + Send + Sync + 'static;

    /// Appends one selected event per value, in order, and returns their positions
    /// in the same order.
    ///
    /// The contract functions pass empty JSON objects; only the number of events
    /// matters to them.
    fn append_values(
        &mut self,
        values: &[Value],
    ) -> impl Future<Output = Result<Vec<DeliveryPosition>, Self::Error>> + Send;

    /// Stores `input` as the payload of an event the projector's selection
    /// includes, bypassing the event type's serializer, and returns its position.
    ///
    /// The text is valid JSON that is not a valid event, so the runner selects the
    /// event and then fails to decode it.
    fn append_malformed_input(
        &mut self,
        input: &str,
    ) -> impl Future<Output = Result<DeliveryPosition, Self::Error>> + Send;

    /// Sets what the projector does with the next event it is handed, replacing
    /// any behavior or script selected earlier.
    ///
    /// [`Retry`](ProjectionApplicationBehavior::Retry) must hold for every attempt
    /// at that event and
    /// [`RetryThenApply`](ProjectionApplicationBehavior::RetryThenApply) spans two
    /// attempts; every other behavior covers one invocation. With nothing selected,
    /// and once a selection is used up, the projector behaves as
    /// [`Apply`](ProjectionApplicationBehavior::Apply).
    fn select_application_behavior(&mut self, behavior: ProjectionApplicationBehavior);

    /// Sets one behavior per projector invocation: the first invocation uses
    /// `behaviors[0]`, the second `behaviors[1]`, and so on.
    ///
    /// A retry is a new invocation and consumes the next entry. The fixture must
    /// keep the whole sequence; storing only the last entry does not satisfy the
    /// functions that use a script.
    fn select_application_script(&mut self, behaviors: &[ProjectionApplicationBehavior]);

    /// Sets the retry policy for later runs.
    ///
    /// `max_retries` counts retries after the first attempt. The delay before the
    /// first retry is `initial_delay`, each later delay is the previous one times
    /// `multiplier`, and no delay exceeds `maximum_delay`. The fixture must also
    /// give the runner a sleeper that records each requested delay and returns at
    /// once, because the contract functions configure delays of up to an hour and
    /// read them back through
    /// [`retry_sleep_requests`](Self::retry_sleep_requests).
    fn configure_retry_policy(
        &mut self,
        max_retries: u32,
        initial_delay: Duration,
        multiplier: f64,
        maximum_delay: Duration,
    );

    /// Runs the projector once in batch mode, as a new runner would after a
    /// restart, and returns its outcome.
    ///
    /// A runner error is returned as `Err`; use
    /// [`run_batch_attempt`](Self::run_batch_attempt) where a contract function
    /// expects the run to fail.
    fn run_batch(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionRunOutcome, Self::Error>> + Send;

    /// Runs the projector once in batch mode and returns either its outcome or the
    /// classification of the error it returned.
    ///
    /// `Err` is reserved for failures of the fixture itself.
    fn run_batch_attempt(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionAttemptObservation, Self::Error>> + Send;

    /// Arranges for the next attempt to store progress to fail inside the event's
    /// transaction, after the projector has written its effect.
    fn inject_progress_failure(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Arranges for the next event's transaction to commit on the server while the
    /// runner never receives the answer.
    ///
    /// The fault must take effect only once the commit is stored, since
    /// [`commit_acknowledgement_loss_contract`] then expects to find the effect and
    /// the progress in place. The PostgreSQL fixture does this with a proxy that
    /// drops the connection after it sees the committed row.
    fn inject_commit_acknowledgement_loss(
        &mut self,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes the fault set by
    /// [`inject_commit_acknowledgement_loss`](Self::inject_commit_acknowledgement_loss)
    /// and runs the projector again in batch mode over a working connection.
    fn recover_after_commit_acknowledgement_loss(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionRunOutcome, Self::Error>> + Send;

    /// Returns how many effects the read model holds, read through a connection
    /// that is not the runner's.
    ///
    /// Each successful application adds one, and applying an event twice adds two,
    /// so the count exposes both a lost effect and a repeated one.
    fn effect_count(&self) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Returns how many times the runner has invoked the projector since the
    /// fixture was built, counting invocations that failed or were rolled back.
    fn application_attempt_count(&self) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Returns, for each projector invocation in order, a token that identifies
    /// the database transaction the runner passed to it.
    ///
    /// Two invocations in the same transaction must yield equal tokens and two in
    /// different transactions unequal ones; a savepoint inside one transaction does
    /// not count as a new transaction. The PostgreSQL fixture uses
    /// `txid_current()`.
    fn application_attempt_transaction_tokens(
        &self,
    ) -> impl Future<Output = Result<Vec<String>, Self::Error>> + Send;

    /// Returns every delay the runner asked its sleeper for before a retry, in
    /// order.
    fn retry_sleep_requests(
        &self,
    ) -> impl Future<Output = Result<Vec<Duration>, Self::Error>> + Send;

    /// Returns how many attempt rows are stored.
    ///
    /// The projector inserts one such row through the runner's transaction each
    /// time it writes its effect, so the count is the number of invocations whose
    /// transaction committed. A rolled-back attempt leaves none.
    fn transaction_attempt_row_count(
        &self,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Returns the projector's stored progress, or `None` when none has been
    /// stored, read through a connection that is not the runner's.
    fn progress(
        &self,
    ) -> impl Future<Output = Result<Option<ProjectionProgressObservation>, Self::Error>> + Send;

    /// Returns the entries the after-commit actions have added, in the order they
    /// ran. See [`ProjectionHookLogEntry`].
    fn hook_log(
        &self,
    ) -> impl Future<Output = Result<Vec<ProjectionHookLogEntry>, Self::Error>> + Send;

    /// Returns how many after-commit actions the runner has invoked, including
    /// those that failed and so left no entry in the hook log.
    fn hook_attempt_count(&self) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Returns the source identity the fixture's runs are configured with.
    fn source_id(&self) -> &DeliverySourceId;

    /// Returns the [selection identity](crate::projection_contract#terms) the
    /// fixture's runs are configured with.
    fn selection_id(&self) -> &ProjectionSelectionId;

    /// Stores progress for the fixture's projector directly, with the given
    /// identities and position, replacing any that exists.
    ///
    /// The contract functions use it to plant progress that a different source or
    /// selection left behind.
    fn seed_progress_identity(
        &mut self,
        source_id: DeliverySourceId,
        selection_id: ProjectionSelectionId,
        position: DeliveryPosition,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// What [`TransactionalProjectionExecutionFixture::observe_overlapping_leadership`]
/// saw when a second run started while the first was still applying an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionLeadershipObservation {
    /// How the second run failed, or [`ProjectionFailureObservation::Other`] if it
    /// did not fail.
    pub competing_failure: ProjectionFailureObservation,
    /// The first run's outcome once the fixture let it continue.
    pub leader_outcome: ProjectionRunOutcome,
}

/// What [`TransactionalProjectionExecutionFixture::observe_leadership_loss`] saw
/// after it ended the session that held a run's leadership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionLeadershipLossObservation {
    /// How the run failed, or [`ProjectionFailureObservation::Other`] if it
    /// returned an outcome.
    pub failure: ProjectionFailureObservation,
    /// The effect count after the run returned.
    pub effect_count: u64,
    /// The stored progress after the run returned.
    pub progress: Option<ProjectionProgressObservation>,
}

/// What [`TransactionalProjectionExecutionFixture::observe_fixed_high_watermark`]
/// saw when an event was appended in the middle of a batch-mode run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionFixedHighWaterObservation {
    /// The position of the one event stored before the first run started.
    pub initial_position: DeliveryPosition,
    /// The position of the event appended while the first run was inside the projector.
    pub appended_position: DeliveryPosition,
    /// The first run's outcome.
    pub first_outcome: ProjectionRunOutcome,
    /// The stored progress after the first run and before the second.
    pub progress_after_first: Option<ProjectionProgressObservation>,
    /// The outcome of a second batch-mode run started after the first returned.
    pub second_outcome: ProjectionRunOutcome,
}

/// Additional controls for the contracts about paging, the frontier of a
/// batch-mode run, and leadership.
///
/// The three `observe_*` methods each stage a race that the contract function
/// cannot arrange from outside: the fixture holds the projector inside
/// `apply`, performs the competing action, releases the projector, and
/// reports what each party saw.
pub trait TransactionalProjectionExecutionFixture: TransactionalProjectionFixture {
    /// Sets how many events later runs read from the source per page.
    fn configure_batch_size(&mut self, batch_size: BatchSize);

    /// Appends one event that the projector's selection excludes and returns its
    /// position in the source.
    fn append_unselected(
        &mut self,
    ) -> impl Future<Output = Result<DeliveryPosition, Self::Error>> + Send;

    /// Starts two runs for the same projector name so that they overlap.
    ///
    /// The fixture appends one selected event, starts a run, and holds the
    /// projector inside its invocation. While it is held, the fixture starts a
    /// second run and records how it ends. It then releases the projector and
    /// records the first run's outcome.
    fn observe_overlapping_leadership(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionLeadershipObservation, Self::Error>> + Send;

    /// Ends the session that holds a run's leadership while that run is applying
    /// an event.
    ///
    /// The fixture appends one selected event, starts a run, and holds the
    /// projector inside its invocation, before the event's transaction can commit.
    /// It ends the leadership session from outside (the PostgreSQL fixture calls
    /// `pg_terminate_backend` on the session the projector reports), releases the
    /// projector, waits for the run to return, and then reads the effect count and
    /// progress through another connection.
    fn observe_leadership_loss(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionLeadershipLossObservation, Self::Error>> + Send;

    /// Appends an event while a batch-mode run is under way, then runs again.
    ///
    /// The fixture appends one selected event, starts a run, and holds the
    /// projector inside its invocation, by which point the run has already
    /// [captured its frontier](crate::projection_contract#terms). It appends a
    /// second selected event, releases the projector, and records the run's
    /// outcome and the stored progress. A second run supplies the last field.
    fn observe_fixed_high_watermark(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionFixedHighWaterObservation, Self::Error>> + Send;
}

/// What a staged continuous-mode run did, from start to cancellation.
///
/// An *idle wait* is the pause a continuous runner takes when it has delivered
/// everything in the source and before it looks again. The fixture gives the
/// runner a sleeper that records each wait, so the contract can see both how
/// often the runner paused and what was stored when it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionContinuousObservation {
    /// The run's outcome after cancellation.
    pub outcome: ProjectionRunOutcome,
    /// The position of the last event stored before the run started, or `None`
    /// when the source was empty.
    pub initial_through: Option<DeliveryPosition>,
    /// The positions of the events appended after the run's first idle wait began,
    /// in order.
    pub appended_positions: Vec<DeliveryPosition>,
    /// The effect count after the run returned.
    pub effect_count: u64,
    /// The stored progress after the run returned.
    pub progress: Option<ProjectionProgressObservation>,
    /// The length of every idle wait the runner began, in order.
    pub poll_sleep_requests: Vec<Duration>,
    /// What was stored at the start of each idle wait, in the same order.
    pub idle_boundaries: Vec<ProjectionIdleBoundaryObservation>,
}

/// The effect count and progress stored at the moment a continuous runner began
/// an idle wait, read through a connection that is not the runner's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionIdleBoundaryObservation {
    /// The effect count when the wait began.
    pub effect_count: u64,
    /// The stored progress when the wait began.
    pub progress: Option<ProjectionProgressObservation>,
}

/// Controls for the contracts about a runner in continuous mode, which polls
/// for new events until it is cancelled.
///
/// Each method runs a whole staged sequence and returns what was observed,
/// because the contract function cannot time appends and cancellation against
/// the runner's polling from outside.
pub trait TransactionalProjectionContinuousFixture {
    /// The error a fixture method returns when the fixture itself cannot do its
    /// job. A contract function passes it through unchanged.
    type Error: Error + Send + Sync + 'static;

    /// Runs a continuous runner over events stored before it started and events
    /// appended while it is idle, then cancels it.
    ///
    /// The fixture stores five selected events and configures a page size below
    /// five and a poll delay of 17 ms. It starts the run and waits for the first
    /// idle wait to begin, appends three more selected events, lets the wait end,
    /// waits for the second idle wait to begin, and cancels. It records the effect
    /// count and progress at the start of each wait.
    /// [`continuous_delivery_contract`] depends on exactly these numbers.
    fn observe_delivery_after_initial_catch_up(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionContinuousObservation, Self::Error>> + Send;

    /// Runs a continuous runner over an empty source and cancels it during its
    /// first idle wait.
    ///
    /// The fixture configures a poll delay of 17 ms, starts the run, waits until
    /// the runner has begun one idle wait that has not yet ended, and cancels.
    /// [`continuous_idle_cancellation_contract`] expects exactly one recorded
    /// wait.
    fn observe_idle_cancellation(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionContinuousObservation, Self::Error>> + Send;
}

/// What the fixture's reset callback does inside the reset transaction.
///
/// A reset passes the application a callback in which to empty or rebuild its
/// read model; the runner deletes the projector's progress in the same
/// transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionResetBehavior {
    /// Sets the read model's total to zero and succeeds.
    Succeed,
    /// Changes the read model's total and then fails with
    /// [`RESET_CALLBACK_FAILURE_SENTINEL`].
    MutateThenFail,
}

/// Why a reset failed, in terms that do not depend on a backend's error type.
///
/// The fixture maps each reset error to one variant. Unlike
/// [`ProjectionFailureObservation`], the identity variants carry the values
/// involved, and the contract compares them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionResetFailureObservation {
    /// A run for the same projector name held
    /// [leadership](crate::projection_contract#terms), so the reset did nothing.
    Busy,
    /// Stored progress belongs to a different source identity than the reset was
    /// configured with.
    SourceIdentityMismatch {
        /// The projector whose stored progress did not match.
        projector: ProjectorName,
        /// The source identity stored with the progress.
        persisted: DeliverySourceId,
        /// Source identity configured for this reset.
        configured: DeliverySourceId,
    },
    /// Stored progress belongs to a different
    /// [selection identity](crate::projection_contract#terms) than the reset was
    /// configured with.
    SelectionIdentityMismatch {
        /// The projector whose stored progress did not match.
        projector: ProjectorName,
        /// The selection identity stored with the progress.
        persisted: ProjectionSelectionId,
        /// Selection identity configured for this reset.
        configured: ProjectionSelectionId,
    },
    /// The reset callback returned an error.
    Callback {
        /// The text of the error the callback returned.
        source: String,
    },
    /// The stored progress could not be checked or deleted, and the reset
    /// transaction was rolled back.
    Progress,
    /// The reset's commit was sent and no answer came back. No contract function
    /// expects this.
    CommitIndeterminate,
    /// Any other error. No contract function accepts this.
    Other,
}

/// The result of one reset: completed, or failed with a classified error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionResetAttemptObservation {
    /// The reset committed.
    Completed,
    /// The reset returned an error.
    Failed(ProjectionResetFailureObservation),
}

/// The reset fixture's read model and stored progress, read through a
/// connection that is not the runner's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionResetStateObservation {
    /// The sum of the values of the events applied to the read model. A reset
    /// sets it to zero.
    pub model_total: i64,
    /// The projector's stored progress, or `None` after a reset.
    pub progress: Option<ProjectionProgressObservation>,
}

/// What [`TransactionalProjectionResetFixture::observe_reset_replay_leadership`]
/// saw between the two halves of a reset followed by replay.
///
/// A *waiter* here is a session the fixture opens solely to request the
/// projector's leadership and block until it is free. Whether that session is
/// still blocked can be read from the database, which shows that leadership was
/// held continuously and not released and taken again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionResetReplayLeadershipObservation {
    /// The read model and progress while the replay was held before its first
    /// read of the source.
    pub state_while_gated: ProjectionResetStateObservation,
    /// Whether the waiter was blocked before the reset callback finished.
    pub waiter_queued_before_reset_commit: bool,
    /// Whether the same waiter was still blocked while the replay was held.
    pub waiter_queued_during_replay: bool,
    /// A token for the database session the reset callback ran in.
    pub reset_session_token: String,
    /// A token for the database session the projector ran in during replay.
    pub replay_session_token: String,
    /// How a batch-mode run for the same projector name failed when started while
    /// the replay was held, or [`ProjectionFailureObservation::Other`] if it did
    /// not fail.
    pub competing_failure: ProjectionFailureObservation,
    /// The replay's outcome once the fixture let it continue.
    pub replay_outcome: ProjectionRunOutcome,
}

/// The error text of the fixture's failing reset callback
/// ([`ProjectionResetBehavior::MutateThenFail`]).
///
/// [`reset_callback_failure_rolls_back_contract`] expects it back in
/// [`ProjectionResetFailureObservation::Callback`], which shows the runner
/// passes the application's error on.
pub const RESET_CALLBACK_FAILURE_SENTINEL: &str = "fixture reset callback failed after mutation";

/// Controls for the contracts about reset, which reinitializes a read model
/// and deletes its progress in one transaction, and about reset followed by
/// replay.
///
/// The fixture's read model here is a running total of integer-valued events,
/// so a replay that applies an event twice or not at all produces a wrong
/// total.
pub trait TransactionalProjectionResetFixture {
    /// The error a fixture method returns when the fixture itself cannot do its
    /// job. A contract function passes it through unchanged.
    type Error: Error + Send + Sync + 'static;

    /// Appends one selected event per value, in order, and returns their
    /// positions. Applying an event adds its value to the read model's total.
    fn append_reset_values(
        &mut self,
        values: &[i64],
    ) -> impl Future<Output = Result<Vec<DeliveryPosition>, Self::Error>> + Send;

    /// Runs the projector once in batch mode, so that the read model holds a total
    /// and progress is stored before a reset is attempted.
    fn run_reset_fixture_batch(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionRunOutcome, Self::Error>> + Send;

    /// Resets the projector with a callback that behaves as `behavior` says, and
    /// returns whether the reset completed or how it failed.
    fn reset_attempt(
        &mut self,
        behavior: ProjectionResetBehavior,
    ) -> impl Future<Output = Result<ProjectionResetAttemptObservation, Self::Error>> + Send;

    /// Arranges for the next attempt to delete the projector's progress to fail
    /// inside the reset transaction, after the callback has run.
    fn inject_reset_progress_deletion_failure(
        &mut self,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Attempts a reset while a run for the same projector name is applying an
    /// event.
    ///
    /// The fixture appends an event, starts a run, holds the projector inside its
    /// invocation, attempts the reset with
    /// [`ProjectionResetBehavior::Succeed`], and then releases the run.
    fn observe_reset_while_runner_owns_leadership(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionResetAttemptObservation, Self::Error>> + Send;

    /// Resets the projector and, under the same leadership, runs it in batch mode
    /// from the start of the source. Returns the outcome of that run.
    fn reset_and_replay(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionRunOutcome, Self::Error>> + Send;

    /// Performs a reset followed by replay and inspects it at the point between
    /// the two.
    ///
    /// The fixture starts a waiter, starts the reset and replay, and holds the
    /// replay after the reset transaction has committed and before the replay
    /// reads the source. There it reads the state, checks the waiter, and starts a
    /// competing batch-mode run. It then releases the replay. See
    /// [`ProjectionResetReplayLeadershipObservation`] for what it reports.
    fn observe_reset_replay_leadership(
        &mut self,
    ) -> impl Future<Output = Result<ProjectionResetReplayLeadershipObservation, Self::Error>> + Send;

    /// Returns the read model's total and the projector's stored progress.
    fn reset_state(
        &self,
    ) -> impl Future<Output = Result<ProjectionResetStateObservation, Self::Error>> + Send;

    /// Returns how many times the runner has invoked the reset callback, including
    /// invocations that failed.
    fn reset_callback_attempt_count(&self)
    -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Stores progress for the fixture's projector directly, with the given
    /// identities and position, replacing any that exists.
    fn seed_reset_progress_identity(
        &mut self,
        source_id: DeliverySourceId,
        selection_id: ProjectionSelectionId,
        position: DeliveryPosition,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Saves a checkpoint for the same projector name through the backend's
    /// polling-runner checkpoint store.
    ///
    /// A polling runner's checkpoint is a `StreamPosition`, which a transactional
    /// runner cannot convert into a delivery position. The PostgreSQL fixture
    /// saves one with `PostgresCheckpointStore`.
    fn seed_legacy_checkpoint(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Sets the read model's total to `total` directly, standing in for what a
    /// polling runner had projected before the application moved to the
    /// transactional runner.
    fn seed_stale_legacy_model(
        &mut self,
        total: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Returns whether the checkpoint saved by
    /// [`seed_legacy_checkpoint`](Self::seed_legacy_checkpoint) still holds the
    /// value it was saved with.
    fn legacy_checkpoint_is_unchanged(
        &self,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// Returns the source identity the fixture's runs and resets are configured with.
    fn reset_source_id(&self) -> &DeliverySourceId;

    /// Returns the [selection identity](crate::projection_contract#terms) the
    /// fixture's runs and resets are configured with.
    fn reset_selection_id(&self) -> &ProjectionSelectionId;

    /// Returns the projector name the fixture's runs and resets use.
    fn reset_projector_name(&self) -> &ProjectorName;
}

/// How a run ended when it did not fail, in terms that do not depend on a
/// backend's outcome type.
///
/// `processed` counts events whose effect and progress committed in this run,
/// and `skipped` counts events whose progress committed without an effect
/// because the projector asked to skip them. An event that a run finds already
/// behind the stored progress is counted in neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionRunOutcome {
    /// A batch-mode run delivered every selected event up to its
    /// [captured frontier](crate::projection_contract#terms).
    CaughtUp {
        /// Number of committed effects.
        processed: u64,
        /// Number of explicit skips.
        skipped: u64,
        /// The captured frontier: the last position in the source when the run
        /// started, whether or not that event was selected. `None` when the
        /// source was empty.
        through: Option<DeliveryPosition>,
    },
    /// The projector asked the runner to stop at an event, which stays
    /// [pending](crate::projection_contract#terms).
    Stopped {
        /// Pending position.
        position: DeliveryPosition,
        /// Number of committed effects.
        processed: u64,
        /// Number of explicit skips.
        skipped: u64,
    },
    /// A continuous-mode run was cancelled.
    Cancelled {
        /// Number of committed effects.
        processed: u64,
        /// Number of explicit skips.
        skipped: u64,
    },
}

/// The error text of the fixture's failing after-commit action
/// ([`ProjectionApplicationBehavior::AfterCommitFail`]).
///
/// [`after_commit_failure_contract`] expects it back in
/// [`ProjectionFailureObservation::AfterCommitFailed`], which shows the runner
/// passes the action's error on.
pub const AFTER_COMMIT_FAILURE_SENTINEL: &str = "fixture after-commit sentinel";

/// Checks that an event's effect and its progress are stored together and that
/// a second run does not apply the event again.
///
/// The function appends one event and runs the projector in batch mode. It
/// requires one effect, progress at the event's position under the fixture's
/// source and selection identities, and an outcome of one event processed
/// through that position. It then runs again and requires the effect count and
/// the progress to be unchanged and the outcome to report nothing processed. A
/// passing backend applies each event exactly once across restarts.
pub async fn transactional_projection_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let positions = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?;
    assert_eq!(
        positions.len(),
        1,
        "one appended value must have one delivery position"
    );
    let position = positions[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Apply);
    let first_outcome = fixture.run_batch().await?;
    let after_first_run = ProjectionContractObservation {
        effect_count: fixture.effect_count().await?,
        progress: fixture.progress().await?,
        hook_log: fixture.hook_log().await?,
    };
    assert_eq!(
        after_first_run.effect_count, 1,
        "first delivery must commit the non-idempotent effect",
    );
    assert_eq!(
        after_first_run.progress,
        Some(ProjectionProgressObservation {
            source_id: fixture.source_id().clone(),
            selection_id: fixture.selection_id().clone(),
            position,
        }),
        "first delivery must commit progress with its source and selection identity",
    );
    assert_eq!(
        first_outcome,
        ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(position),
        },
        "first batch must report exactly one committed event through its frontier",
    );

    let second_outcome = fixture.run_batch().await?;
    let after_redelivery = ProjectionContractObservation {
        effect_count: fixture.effect_count().await?,
        progress: fixture.progress().await?,
        hook_log: fixture.hook_log().await?,
    };
    assert_eq!(
        after_redelivery.effect_count, 1,
        "durable progress must suppress redelivery of the non-idempotent effect",
    );
    assert_eq!(
        after_redelivery.progress, after_first_run.progress,
        "redelivery must leave durable progress unchanged",
    );
    assert_eq!(
        second_outcome,
        ProjectionRunOutcome::CaughtUp {
            processed: 0,
            skipped: 0,
            through: Some(position),
        },
        "redelivery batch must be caught up without processing the committed event",
    );
    Ok(())
}

/// Checks that an effect written before the projector fails is not kept.
///
/// The function appends one event and selects
/// [`ApplyThenFail`](ProjectionApplicationBehavior::ApplyThenFail), so the
/// projector writes its effect and then returns a fatal error. It requires the
/// run to fail with [`ApplicationFatal`](ProjectionFailureObservation::ApplicationFatal)
/// naming the event's position, the effect count to be zero and no progress to
/// be stored. A passing backend rolls back everything the projector wrote in a
/// failed invocation.
pub async fn mutation_failure_rolls_back_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::ApplyThenFail);
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::ApplicationFatal {
            position,
        }),
        "an application mutation failure must be a typed terminal failure",
    );
    assert_eq!(
        fixture.effect_count().await?,
        0,
        "a mutation applied before the error must still roll back its effect"
    );
    assert_eq!(
        fixture.progress().await?,
        None,
        "failed mutation must not advance progress"
    );
    Ok(())
}

/// Checks that an effect is not kept when its progress cannot be stored.
///
/// The function appends one event, selects a successful application and makes
/// the write of progress fail. It requires the run to fail with
/// [`Progress`](ProjectionFailureObservation::Progress) naming the event's
/// position, the effect count to be zero and no progress to be stored. A
/// passing backend never stores an effect without the progress that prevents
/// its repetition.
pub async fn progress_failure_rolls_back_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Apply);
    fixture.inject_progress_failure().await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::Progress { position }),
        "a progress write failure must identify its exact pending position",
    );
    assert_eq!(
        fixture.effect_count().await?,
        0,
        "failed progress must roll back the effect"
    );
    assert_eq!(
        fixture.progress().await?,
        None,
        "failed progress must remain absent"
    );
    Ok(())
}

/// Checks that a later run starts after the stored progress.
///
/// The function appends one event and runs the projector, appends a second
/// event and runs again. It requires the second run to report one event
/// processed through the second position, the effect count to be two, and
/// progress to stand at the second position. A passing backend reads its
/// starting point from stored progress and does not keep it in the runner.
pub async fn restart_resumes_from_committed_position_contract<F>(
    fixture: &mut F,
) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let first = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Apply);
    let _ = fixture.run_batch().await?;
    let second = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    assert_eq!(
        fixture.run_batch().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(second),
        },
        "restart must apply only the event after committed progress",
    );
    assert_eq!(
        fixture.effect_count().await?,
        2,
        "restart must not duplicate the first effect"
    );
    assert_eq!(
        fixture.progress().await?,
        Some(ProjectionProgressObservation {
            source_id: fixture.source_id().clone(),
            selection_id: fixture.selection_id().clone(),
            position: second,
        }),
        "restart must durably advance from the first committed position",
    );
    assert_ne!(
        first, second,
        "separate persisted events must have distinct positions"
    );
    Ok(())
}

/// Checks that a selected event that cannot be decoded stops the run before
/// the projector is invoked.
///
/// The function stores a selected event whose payload is not a valid event and
/// runs the projector. It requires the run to fail with
/// [`Decode`](ProjectionFailureObservation::Decode) naming that position, and
/// requires no projector invocation, no effect and no progress. A passing
/// backend leaves an undecodable event
/// [pending](crate::projection_contract#terms) and does not pass over it.
pub async fn malformed_selected_input_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture.append_malformed_input("{\"stream_id\": 7}").await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::Decode { position }),
        "selected malformed input must return its exact decode position",
    );
    assert_eq!(
        fixture.effect_count().await?,
        0,
        "malformed input must not apply an effect"
    );
    assert_eq!(
        fixture.application_attempt_count().await?,
        0,
        "malformed selected input must fail before application code runs"
    );
    assert_eq!(
        fixture.progress().await?,
        None,
        "malformed input must not advance progress"
    );
    Ok(())
}

/// Checks that a run refuses progress stored under another source identity.
///
/// The function appends one event and plants progress at its position under
/// the source identity `different-source` and the fixture's own selection
/// identity. It requires the run to fail with
/// [`SourceIdentityMismatch`](ProjectionFailureObservation::SourceIdentityMismatch),
/// with no projector invocation and no effect. A passing backend compares the
/// stored source identity before it delivers anything, so a position is never
/// read against a sequence it did not come from.
pub async fn source_identity_mismatch_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture
        .seed_progress_identity(
            DeliverySourceId::try_new("different-source").expect("test source ID should be valid"),
            fixture.selection_id().clone(),
            position,
        )
        .await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::SourceIdentityMismatch),
        "source identity mismatch must be distinguished from selection mismatch",
    );
    assert_eq!(
        fixture.application_attempt_count().await?,
        0,
        "identity check must precede apply"
    );
    assert_eq!(
        fixture.effect_count().await?,
        0,
        "identity mismatch must not expose an effect"
    );
    Ok(())
}

/// Checks that a run refuses progress stored under another
/// [selection identity](crate::projection_contract#terms).
///
/// The function appends one event and plants progress at its position under
/// the fixture's own source identity and the selection identity
/// `different-selection`. It requires the run to fail with
/// [`SelectionIdentityMismatch`](ProjectionFailureObservation::SelectionIdentityMismatch),
/// with no projector invocation and no effect. A passing backend notices when
/// a projector's selection has been redefined since its progress was stored.
pub async fn selection_identity_mismatch_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture
        .seed_progress_identity(
            fixture.source_id().clone(),
            ProjectionSelectionId::try_new("different-selection")
                .expect("test selection ID should be valid"),
            position,
        )
        .await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(
            ProjectionFailureObservation::SelectionIdentityMismatch
        ),
        "selection identity mismatch must be distinguished from source mismatch",
    );
    assert_eq!(
        fixture.application_attempt_count().await?,
        0,
        "identity check must precede apply"
    );
    assert_eq!(
        fixture.effect_count().await?,
        0,
        "identity mismatch must not expose an effect"
    );
    Ok(())
}

/// Checks that a commit whose answer is lost is reported as unknown and is
/// neither retried nor repeated.
///
/// The function appends one event and arranges for its transaction to commit
/// on the server while the runner receives no answer. It requires the run to
/// fail with [`CommitIndeterminate`](ProjectionFailureObservation::CommitIndeterminate)
/// naming the event's position, one projector invocation, an empty hook log,
/// and the effect and progress that the commit in fact stored. It then runs
/// again over a working connection and requires an outcome of nothing
/// processed through that position, with the effect count, the invocation
/// count, the progress and the empty hook log all unchanged. A passing backend
/// does not claim a rollback it cannot prove, recovers by reading stored
/// progress, and does not run the after-commit action of an event whose commit
/// it could not confirm.
pub async fn commit_acknowledgement_loss_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Apply);
    fixture.inject_commit_acknowledgement_loss().await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::CommitIndeterminate {
            position,
        }),
        "lost commit acknowledgement must never be reported as a proven rollback",
    );
    assert_eq!(
        fixture.application_attempt_count().await?,
        1,
        "an indeterminate commit must not retry the same in-memory delivery",
    );
    assert!(
        fixture.hook_log().await?.is_empty(),
        "after-commit must not run without acknowledgement"
    );
    assert_eq!(
        fixture.effect_count().await?,
        1,
        "the committed/lost-ack fixture must expose exactly one non-idempotent effect",
    );
    let expected_progress = Some(ProjectionProgressObservation {
        source_id: fixture.source_id().clone(),
        selection_id: fixture.selection_id().clone(),
        position,
    });
    assert_eq!(
        fixture.progress().await?,
        expected_progress,
        "the committed/lost-ack fixture must expose matching durable progress",
    );
    assert_eq!(
        fixture.recover_after_commit_acknowledgement_loss().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 0,
            skipped: 0,
            through: Some(position),
        },
        "a later normal invocation must recover by rereading durable progress",
    );
    assert_eq!(
        fixture.effect_count().await?,
        1,
        "recovery must not duplicate the committed non-idempotent effect",
    );
    assert_eq!(
        fixture.application_attempt_count().await?,
        1,
        "recovery must suppress application code for the already committed position",
    );
    assert_eq!(
        fixture.progress().await?,
        expected_progress,
        "recovery must retain the exact committed progress binding",
    );
    assert!(
        fixture.hook_log().await?.is_empty(),
        "recovery must not replay the after-commit hook missed by the unknown acknowledgement"
    );
    Ok(())
}

/// Checks that a run gives up after the configured number of retries and keeps
/// nothing from any attempt.
///
/// The function appends one event, selects
/// [`Retry`](ProjectionApplicationBehavior::Retry) and allows two retries. It
/// requires the run to fail with
/// [`RetryExhausted`](ProjectionFailureObservation::RetryExhausted) naming the
/// event's position and three attempts, three projector invocations each in a
/// different transaction, and no attempt row, effect, progress or after-commit
/// action. A passing backend counts the first attempt in the total and rolls
/// back each failed attempt in full before the next begins.
pub async fn retry_exhaustion_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Retry);
    fixture.configure_retry_policy(2, Duration::from_secs(60 * 60), 3.0, Duration::ZERO);
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::RetryExhausted {
            position,
            attempts: 3,
        }),
        "retry exhaustion must report the exact pending position and initial-plus-retry count",
    );
    assert_eq!(fixture.application_attempt_count().await?, 3);
    let transaction_tokens = fixture.application_attempt_transaction_tokens().await?;
    assert_eq!(transaction_tokens.len(), 3);
    assert!(
        transaction_tokens
            .iter()
            .enumerate()
            .all(|(index, token)| transaction_tokens[..index].iter().all(|seen| seen != token)),
        "every failed retry must use a distinct top-level transaction",
    );
    assert_eq!(fixture.transaction_attempt_row_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    assert_eq!(fixture.progress().await?, None);
    assert!(fixture.hook_log().await?.is_empty());
    assert_eq!(fixture.hook_attempt_count().await?, 0);
    Ok(())
}

/// Checks that an event that fails once and then succeeds is stored once.
///
/// The function appends one event, selects
/// [`RetryThenApply`](ProjectionApplicationBehavior::RetryThenApply) and
/// configures an initial delay of one hour with a maximum of 50 ms. It requires
/// an outcome of one event processed, two projector invocations in different
/// transactions, a single requested delay of 50 ms, one attempt row, one
/// effect, progress at the event's position, and one after-commit action
/// logged for it. A passing backend starts a new transaction for a retry, not
/// a savepoint, applies the maximum to the first delay as well, and waits
/// through the sleeper it was given.
pub async fn transient_retry_success_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::RetryThenApply);
    fixture.configure_retry_policy(
        2,
        Duration::from_secs(60 * 60),
        2.0,
        Duration::from_millis(50),
    );
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Completed(ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(position),
        }),
    );
    assert_eq!(fixture.application_attempt_count().await?, 2);
    let transaction_tokens = fixture.application_attempt_transaction_tokens().await?;
    assert_eq!(transaction_tokens.len(), 2);
    assert_ne!(
        transaction_tokens[0], transaction_tokens[1],
        "a retry must begin a fresh top-level transaction, not a savepoint",
    );
    assert_eq!(
        fixture.retry_sleep_requests().await?,
        vec![Duration::from_millis(50)],
        "retry must request the exact capped nonzero delay through the configured sleeper",
    );
    assert_eq!(
        fixture.transaction_attempt_row_count().await?,
        1,
        "only the successful fresh transaction may retain its attempt row",
    );
    assert_eq!(fixture.effect_count().await?, 1);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(position),
    );
    assert_eq!(
        fixture.hook_log().await?,
        vec![ProjectionHookLogEntry::Committed(position)],
    );
    assert_eq!(fixture.hook_attempt_count().await?, 1);
    Ok(())
}

/// Checks that retry delays multiply from the initial delay up to the maximum.
///
/// The function appends one event, scripts three retries followed by a
/// success, and configures an initial delay of 10 ms, a multiplier of 2 and a
/// maximum of 25 ms. It requires the requested delays to be 10 ms, 20 ms and
/// 25 ms, four projector invocations in four different transactions, and
/// exactly one attempt row, effect, progress record and after-commit action. A
/// passing backend computes each delay from the previous one and limits it to
/// the maximum.
pub async fn exponential_retry_backoff_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_script(&[
        ProjectionApplicationBehavior::Retry,
        ProjectionApplicationBehavior::Retry,
        ProjectionApplicationBehavior::Retry,
        ProjectionApplicationBehavior::Apply,
    ]);
    fixture.configure_retry_policy(3, Duration::from_millis(10), 2.0, Duration::from_millis(25));

    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Completed(ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(position),
        }),
    );
    assert_eq!(fixture.application_attempt_count().await?, 4);
    assert_eq!(
        fixture.retry_sleep_requests().await?,
        vec![
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(25),
        ],
    );
    let transaction_tokens = fixture.application_attempt_transaction_tokens().await?;
    assert_eq!(transaction_tokens.len(), 4);
    assert!(
        transaction_tokens
            .iter()
            .enumerate()
            .all(|(index, token)| transaction_tokens[..index].iter().all(|seen| seen != token)),
        "every retry and successful application must use a distinct top-level transaction",
    );
    assert_eq!(fixture.transaction_attempt_row_count().await?, 1);
    assert_eq!(fixture.effect_count().await?, 1);
    assert_eq!(
        fixture.progress().await?,
        Some(ProjectionProgressObservation {
            source_id: fixture.source_id().clone(),
            selection_id: fixture.selection_id().clone(),
            position,
        }),
    );
    assert_eq!(
        fixture.hook_log().await?,
        vec![ProjectionHookLogEntry::Committed(position)],
    );
    assert_eq!(fixture.hook_attempt_count().await?, 1);
    Ok(())
}

/// Checks that a multiplier too large for the delay type yields the maximum
/// delay and not a panic or a wrapped value.
///
/// The function repeats [`exponential_retry_backoff_contract`] with a
/// multiplier of `f64::MAX`. It requires the requested delays to be 10 ms,
/// 25 ms and 25 ms and the event to be stored once after four invocations in
/// four different transactions. A passing backend saturates an overflowing
/// delay at the configured maximum.
pub async fn finite_overflow_retry_backoff_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_script(&[
        ProjectionApplicationBehavior::Retry,
        ProjectionApplicationBehavior::Retry,
        ProjectionApplicationBehavior::Retry,
        ProjectionApplicationBehavior::Apply,
    ]);
    fixture.configure_retry_policy(
        3,
        Duration::from_millis(10),
        f64::MAX,
        Duration::from_millis(25),
    );

    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Completed(ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(position),
        }),
    );
    assert_eq!(fixture.application_attempt_count().await?, 4);
    assert_eq!(
        fixture.retry_sleep_requests().await?,
        vec![
            Duration::from_millis(10),
            Duration::from_millis(25),
            Duration::from_millis(25),
        ],
        "finite exponential overflow must saturate at the configured maximum",
    );
    let transaction_tokens = fixture.application_attempt_transaction_tokens().await?;
    assert_eq!(transaction_tokens.len(), 4);
    assert!(
        transaction_tokens
            .iter()
            .enumerate()
            .all(|(index, token)| transaction_tokens[..index].iter().all(|seen| seen != token)),
    );
    assert_eq!(fixture.transaction_attempt_row_count().await?, 1);
    assert_eq!(fixture.effect_count().await?, 1);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(position),
    );
    assert_eq!(fixture.hook_attempt_count().await?, 1);
    Ok(())
}

/// Checks that a retry reads stored progress again before it invokes the
/// projector.
///
/// The function appends one event and selects
/// [`RetryWithExternallyCommittedProgress`](ProjectionApplicationBehavior::RetryWithExternallyCommittedProgress):
/// the projector writes its effect, progress for the event is committed
/// through another connection, and the projector asks for a retry. The function
/// requires an outcome of nothing processed and nothing skipped through the
/// event's position, one projector invocation, no attempt row, no effect, no
/// after-commit action, and progress at the event's position. A passing
/// backend does not apply an event that something else has marked as done
/// while it was retrying.
pub async fn retry_reloads_progress_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(
        ProjectionApplicationBehavior::RetryWithExternallyCommittedProgress,
    );
    fixture.configure_retry_policy(2, Duration::ZERO, 1.0, Duration::ZERO);
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Completed(ProjectionRunOutcome::CaughtUp {
            processed: 0,
            skipped: 0,
            through: Some(position),
        }),
    );
    assert_eq!(fixture.application_attempt_count().await?, 1);
    assert_eq!(fixture.transaction_attempt_row_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(position),
    );
    assert_eq!(fixture.hook_attempt_count().await?, 0);
    Ok(())
}

/// Checks that skipping an event advances progress and keeps nothing the
/// projector wrote.
///
/// The function appends one event and selects
/// [`Skip`](ProjectionApplicationBehavior::Skip), so the projector writes its
/// effect, fails, and asks the runner to skip. It requires an outcome of
/// nothing processed and one event skipped, one projector invocation, no
/// attempt row, no effect, no after-commit action, and progress at the event's
/// position. A passing backend rolls back the failed invocation and then
/// stores progress alone, so the skipped event is not delivered again.
pub async fn explicit_skip_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Skip);
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Completed(ProjectionRunOutcome::CaughtUp {
            processed: 0,
            skipped: 1,
            through: Some(position),
        }),
    );
    assert_eq!(fixture.application_attempt_count().await?, 1);
    assert_eq!(fixture.transaction_attempt_row_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(position),
    );
    assert!(fixture.hook_log().await?.is_empty());
    assert_eq!(fixture.hook_attempt_count().await?, 0);
    Ok(())
}

/// Checks that a stop ends the run at the event that caused it and keeps the
/// work done before it.
///
/// The function appends three events and scripts a success, a skip and a stop.
/// It requires an outcome of [`Stopped`](ProjectionRunOutcome::Stopped) at the
/// third position with one event processed and one skipped, three projector
/// invocations, one attempt row, one effect, progress at the second position,
/// and a hook log holding only the first position. A passing backend leaves
/// the stopped event [pending](crate::projection_contract#terms) for the next
/// run and reports the counts accumulated up to it.
pub async fn stop_leaves_position_pending_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let positions = fixture
        .append_values(&[
            Value::Object(Default::default()),
            Value::Object(Default::default()),
            Value::Object(Default::default()),
        ])
        .await?;
    fixture.select_application_script(&[
        ProjectionApplicationBehavior::Apply,
        ProjectionApplicationBehavior::Skip,
        ProjectionApplicationBehavior::Stop,
    ]);
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Completed(ProjectionRunOutcome::Stopped {
            position: positions[2],
            processed: 1,
            skipped: 1,
        }),
    );
    assert_eq!(fixture.application_attempt_count().await?, 3);
    assert_eq!(fixture.transaction_attempt_row_count().await?, 1);
    assert_eq!(fixture.effect_count().await?, 1);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(positions[1]),
    );
    assert_eq!(
        fixture.hook_log().await?,
        vec![ProjectionHookLogEntry::Committed(positions[0])],
    );
    assert_eq!(fixture.hook_attempt_count().await?, 1);
    Ok(())
}

/// Checks that a fatal error ends the run and stores nothing for its event.
///
/// The function appends one event and selects
/// [`Fatal`](ProjectionApplicationBehavior::Fatal). It requires the run to
/// fail with [`Application`](ProjectionFailureObservation::Application) naming
/// the event's position, after one projector invocation, with no attempt row,
/// effect, progress or after-commit action. A passing backend leaves the event
/// [pending](crate::projection_contract#terms) and names it in the error.
pub async fn fatal_leaves_position_pending_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Fatal);
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::Application {
            position,
        }),
    );
    assert_eq!(fixture.application_attempt_count().await?, 1);
    assert_eq!(fixture.transaction_attempt_row_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    assert_eq!(fixture.progress().await?, None);
    assert!(fixture.hook_log().await?.is_empty());
    assert_eq!(fixture.hook_attempt_count().await?, 0);
    Ok(())
}

/// Checks that an after-commit action runs after its event's transaction has
/// committed and not at all when the transaction is rolled back.
///
/// The function appends one event, applies it, and requires the hook log to
/// hold that position; the fixture's action adds the entry only once it has
/// read the committed effect and progress through another connection. The
/// function then appends a second event, makes its application fail after
/// writing, and requires the count of invoked actions and the hook log to be
/// unchanged. A passing backend never runs an action for work that was not
/// stored.
pub async fn after_commit_ordering_and_rollback_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let first = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::Apply);
    let _ = fixture.run_batch().await?;
    assert_eq!(
        fixture.hook_log().await?,
        vec![ProjectionHookLogEntry::Committed(first)],
        "the hook may log success only after observing committed effect and progress",
    );

    let _second = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::ApplyThenFail);
    let _ = fixture.run_batch_attempt().await?;
    assert_eq!(fixture.hook_attempt_count().await?, 1);
    assert_eq!(fixture.hook_log().await?.len(), 1);
    Ok(())
}

/// Checks that a failing after-commit action is reported without undoing the
/// commit and is not run again.
///
/// The function appends one event and selects
/// [`AfterCommitFail`](ProjectionApplicationBehavior::AfterCommitFail). It
/// requires the run to fail with
/// [`AfterCommitFailed`](ProjectionFailureObservation::AfterCommitFailed)
/// carrying the event's position and [`AFTER_COMMIT_FAILURE_SENTINEL`], with
/// one effect, progress at that position, one projector invocation and one
/// invoked action. It then runs again and requires nothing processed and every
/// count unchanged. A passing backend delivers an after-commit action at most
/// once: an application that must not lose the action's work has to make the
/// action itself recoverable.
pub async fn after_commit_failure_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionFixture,
{
    let position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    fixture.select_application_behavior(ProjectionApplicationBehavior::AfterCommitFail);
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::AfterCommitFailed {
            committed_position: position,
            source: AFTER_COMMIT_FAILURE_SENTINEL.to_owned(),
        }),
    );
    assert_eq!(fixture.effect_count().await?, 1);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(position),
    );
    assert_eq!(fixture.application_attempt_count().await?, 1);
    assert_eq!(fixture.hook_attempt_count().await?, 1);
    assert!(fixture.hook_log().await?.is_empty());

    fixture.select_application_behavior(ProjectionApplicationBehavior::Apply);
    assert_eq!(
        fixture.run_batch().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 0,
            skipped: 0,
            through: Some(position),
        },
    );
    assert_eq!(fixture.effect_count().await?, 1);
    assert_eq!(fixture.application_attempt_count().await?, 1);
    assert_eq!(fixture.hook_attempt_count().await?, 1);
    assert!(fixture.hook_log().await?.is_empty());
    Ok(())
}

/// Checks that a batch-mode run reads page after page until it reaches its
/// [captured frontier](crate::projection_contract#terms).
///
/// The function sets a page size of two, appends five events and runs once. It
/// requires an outcome of five events processed through the fifth position,
/// five effects, and progress at the fifth position. A passing backend does
/// not end a batch-mode run after one page.
pub async fn multi_page_batch_drain_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    fixture.configure_batch_size(BatchSize::new(2));
    let positions = fixture
        .append_values(&[
            Value::Object(Default::default()),
            Value::Object(Default::default()),
            Value::Object(Default::default()),
            Value::Object(Default::default()),
            Value::Object(Default::default()),
        ])
        .await?;
    let through = positions[4];
    assert_eq!(
        fixture.run_batch().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 5,
            skipped: 0,
            through: Some(through),
        },
        "a finite run must drain all selected pages, not stop after the configured page size",
    );
    assert_eq!(fixture.effect_count().await?, 5);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(through),
    );
    Ok(())
}

/// Checks that a batch-mode run over an empty source ends at once.
///
/// The function runs the projector with nothing appended and requires an
/// outcome of nothing processed with no frontier (`through` is `None`), no
/// effect and no progress. A passing backend neither waits for events nor
/// stores progress when there is nothing to deliver.
pub async fn initially_empty_batch_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    assert_eq!(
        fixture.run_batch().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 0,
            skipped: 0,
            through: None,
        },
    );
    assert_eq!(fixture.effect_count().await?, 0);
    assert_eq!(fixture.progress().await?, None);
    Ok(())
}

/// Checks that a batch-mode run ends when the source holds only events the
/// projector does not select.
///
/// The function appends one unselected event and runs once. It requires an
/// outcome of nothing processed through the unselected event's position, no
/// effect and no progress. A passing backend reports the
/// [captured frontier](crate::projection_contract#terms) of the whole source
/// and stores progress only for events it delivered.
pub async fn no_match_batch_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    let through = fixture.append_unselected().await?;
    assert_eq!(
        fixture.run_batch().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 0,
            skipped: 0,
            through: Some(through),
        },
    );
    assert_eq!(fixture.effect_count().await?, 0);
    assert_eq!(fixture.progress().await?, None);
    Ok(())
}

/// Checks that unselected events after the last selected one do not keep a
/// batch-mode run from finishing.
///
/// The function appends a selected event followed by an unselected one and
/// runs once. It requires an outcome of one event processed through the
/// unselected event's position, one effect, and progress at the selected
/// event's position. A passing backend treats a page with no selected events
/// as the end of the run, reports the frontier it captured, and leaves progress
/// at the last event it delivered.
pub async fn trailing_unselected_frontier_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    let selected_position = fixture
        .append_values(&[Value::Object(Default::default())])
        .await?[0];
    let through = fixture.append_unselected().await?;
    assert!(
        through > selected_position,
        "the unselected event must trail the selected event in the global sequence",
    );
    assert_eq!(
        fixture.run_batch().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(through),
        },
        "an empty bounded page must certify catch-up beyond trailing unselected events",
    );
    assert_eq!(fixture.effect_count().await?, 1);
    assert_eq!(
        fixture.progress().await?.map(|progress| progress.position),
        Some(selected_position),
        "durable progress must remain at the last selected event, below the global frontier",
    );
    Ok(())
}

/// Checks that stored progress is compared with the run's configuration even
/// when the source is empty.
///
/// The function plants progress at position 1 under a foreign source identity
/// and a foreign [selection identity](crate::projection_contract#terms), with
/// nothing appended, and runs once. It requires the run to fail with
/// [`SourceIdentityMismatch`](ProjectionFailureObservation::SourceIdentityMismatch),
/// with no projector invocation and no effect. A passing backend performs the
/// check before it looks for events, and reports the source when both
/// identities differ.
pub async fn empty_source_identity_validation_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    fixture
        .seed_progress_identity(
            DeliverySourceId::try_new("incompatible-empty-source")
                .expect("contract source identity should be valid"),
            ProjectionSelectionId::try_new("incompatible-empty-selection")
                .expect("contract selection identity should be valid"),
            DeliveryPosition::new(
                std::num::NonZeroU64::new(1).expect("contract position should be positive"),
            ),
        )
        .await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::SourceIdentityMismatch),
        "source identity must be checked first even when no source frontier exists",
    );
    assert_eq!(fixture.application_attempt_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    Ok(())
}

/// Checks that a foreign selection identity is reported when the source is
/// empty.
///
/// The function plants progress at position 1 under the fixture's own source
/// identity and a foreign
/// [selection identity](crate::projection_contract#terms), with nothing
/// appended, and runs once. It requires the run to fail with
/// [`SelectionIdentityMismatch`](ProjectionFailureObservation::SelectionIdentityMismatch),
/// with no projector invocation and no effect.
pub async fn empty_source_selection_identity_validation_contract<F>(
    fixture: &mut F,
) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    fixture
        .seed_progress_identity(
            fixture.source_id().clone(),
            ProjectionSelectionId::try_new("incompatible-empty-selection-only")
                .expect("contract selection identity should be valid"),
            DeliveryPosition::new(
                std::num::NonZeroU64::new(1).expect("contract position should be positive"),
            ),
        )
        .await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(
            ProjectionFailureObservation::SelectionIdentityMismatch,
        ),
    );
    assert_eq!(fixture.application_attempt_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    Ok(())
}

/// Checks that stored progress is compared with the run's configuration when
/// the source holds no selected event.
///
/// The function appends one unselected event and plants progress at its
/// position under a foreign source identity and a foreign
/// [selection identity](crate::projection_contract#terms). It requires the run
/// to fail with
/// [`SourceIdentityMismatch`](ProjectionFailureObservation::SourceIdentityMismatch),
/// with no projector invocation and no effect. A passing backend performs the
/// check even when its first page is empty, and reports the source when both
/// identities differ.
pub async fn no_match_identity_validation_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    let position = fixture.append_unselected().await?;
    fixture
        .seed_progress_identity(
            DeliverySourceId::try_new("incompatible-no-match-source")
                .expect("contract source identity should be valid"),
            ProjectionSelectionId::try_new("incompatible-no-match-selection")
                .expect("contract selection identity should be valid"),
            position,
        )
        .await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(ProjectionFailureObservation::SourceIdentityMismatch),
        "source mismatch must win before selection mismatch on an empty selected page",
    );
    assert_eq!(fixture.application_attempt_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    Ok(())
}

/// Checks that a foreign selection identity is reported when the source holds
/// no selected event.
///
/// The function appends one unselected event and plants progress at its
/// position under the fixture's own source identity and a foreign
/// [selection identity](crate::projection_contract#terms). It requires the run
/// to fail with
/// [`SelectionIdentityMismatch`](ProjectionFailureObservation::SelectionIdentityMismatch),
/// with no projector invocation and no effect.
pub async fn no_match_selection_identity_validation_contract<F>(
    fixture: &mut F,
) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    let position = fixture.append_unselected().await?;
    fixture
        .seed_progress_identity(
            fixture.source_id().clone(),
            ProjectionSelectionId::try_new("incompatible-no-match-selection-only")
                .expect("contract selection identity should be valid"),
            position,
        )
        .await?;
    assert_eq!(
        fixture.run_batch_attempt().await?,
        ProjectionAttemptObservation::Failed(
            ProjectionFailureObservation::SelectionIdentityMismatch,
        ),
    );
    assert_eq!(fixture.application_attempt_count().await?, 0);
    assert_eq!(fixture.effect_count().await?, 0);
    Ok(())
}

/// Checks that a second run for the same projector name fails while the first
/// is at work.
///
/// The function has the fixture start one run, hold it inside the projector,
/// and start another
/// ([`observe_overlapping_leadership`](TransactionalProjectionExecutionFixture::observe_overlapping_leadership)).
/// It requires the second run to fail with
/// [`LeadershipBusy`](ProjectionFailureObservation::LeadershipBusy) and the
/// first to finish with one event processed. A passing backend lets one run at
/// a time hold [leadership](crate::projection_contract#terms) and makes the
/// others fail at once, without waiting.
pub async fn overlapping_leadership_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    let observation = fixture.observe_overlapping_leadership().await?;
    assert_eq!(
        observation.competing_failure,
        ProjectionFailureObservation::LeadershipBusy,
    );
    assert!(matches!(
        observation.leader_outcome,
        ProjectionRunOutcome::CaughtUp { processed: 1, .. }
    ));
    Ok(())
}

/// Checks that a run whose leadership session has ended cannot store anything.
///
/// The function has the fixture hold a run inside the projector, end the
/// session that holds the run's leadership, and let the run continue
/// ([`observe_leadership_loss`](TransactionalProjectionExecutionFixture::observe_leadership_loss)).
/// It requires the run to fail with
/// [`LeadershipLost`](ProjectionFailureObservation::LeadershipLost), the effect
/// count to be zero and no progress to be stored. A passing backend provides
/// [fencing](crate::projection_contract#terms): a run that is no longer leader
/// cannot commit an effect or progress beside the run that replaced it.
///
/// The contract does not cover a session that is lost only after the last
/// event has committed. The PostgreSQL runner reports that case as
/// `LeadershipLost` as well, although everything is stored
/// ([#123](https://github.com/jwilger/eventcore/issues/123)).
pub async fn leadership_loss_fencing_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    let observation = fixture.observe_leadership_loss().await?;
    assert_eq!(
        observation.failure,
        ProjectionFailureObservation::LeadershipLost,
    );
    assert_eq!(observation.effect_count, 0, "stale effect must not commit");
    assert_eq!(observation.progress, None, "stale progress must not commit");
    Ok(())
}

/// Checks that a batch-mode run ends at the frontier it captured when it
/// started.
///
/// The function has the fixture append one event, start a run, append a
/// second event while the projector is applying the first, and then run again
/// ([`observe_fixed_high_watermark`](TransactionalProjectionExecutionFixture::observe_fixed_high_watermark)).
/// It requires the first run to report one event processed through the first
/// position and to leave progress there, and the second run to report one
/// event processed through the second position. A passing backend reads its
/// [captured frontier](crate::projection_contract#terms) once, so a batch-mode
/// run finishes even while writers keep appending.
pub async fn fixed_high_watermark_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionExecutionFixture,
{
    let observation = fixture.observe_fixed_high_watermark().await?;
    assert_eq!(
        observation.first_outcome,
        ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(observation.initial_position),
        },
    );
    assert_eq!(
        observation
            .progress_after_first
            .map(|progress| progress.position),
        Some(observation.initial_position),
        "the append beyond the captured frontier must remain pending after the first run",
    );
    assert_eq!(
        observation.second_outcome,
        ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(observation.appended_position),
        },
    );
    Ok(())
}

/// Checks that a continuous-mode run delivers what is stored, waits, delivers
/// what arrives, and ends normally when cancelled.
///
/// The function has the fixture stage five stored events read in several
/// pages, three events appended during the first idle wait, and cancellation
/// during the second
/// ([`observe_delivery_after_initial_catch_up`](TransactionalProjectionContinuousFixture::observe_delivery_after_initial_catch_up)).
/// It requires an outcome of [`Cancelled`](ProjectionRunOutcome::Cancelled)
/// with eight events processed, eight effects, progress at the last appended
/// position, and exactly two idle waits of 17 ms each. At the start of the
/// first wait five effects and progress at the fifth position must already be
/// stored, and at the start of the second all eight. A passing backend waits
/// only when it has delivered everything, never between two non-empty pages,
/// and waits for the configured delay.
pub async fn continuous_delivery_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionContinuousFixture,
{
    let observation = fixture.observe_delivery_after_initial_catch_up().await?;
    assert_eq!(
        observation.outcome,
        ProjectionRunOutcome::Cancelled {
            processed: 8,
            skipped: 0,
        },
        "cancellation is a normal outcome after delivering the post-catch-up event",
    );
    let initial_through = observation
        .initial_through
        .expect("continuous multi-page scenario must start with selected events");
    let appended_through = *observation
        .appended_positions
        .last()
        .expect("continuous scenario must append events after initial catch-up");
    assert_eq!(observation.appended_positions.len(), 3);
    assert_eq!(observation.effect_count, 8);
    assert_eq!(
        observation.progress.map(|progress| progress.position),
        Some(appended_through),
    );
    assert_eq!(
        observation.poll_sleep_requests,
        vec![Duration::from_millis(17), Duration::from_millis(17)],
        "continuous mode must await the configured delay exactly at both idle boundaries",
    );
    assert_eq!(observation.idle_boundaries.len(), 2);
    assert_eq!(observation.idle_boundaries[0].effect_count, 5);
    assert_eq!(
        observation.idle_boundaries[0]
            .progress
            .as_ref()
            .map(|progress| progress.position),
        Some(initial_through),
        "the first sleep must not begin between non-empty initial pages",
    );
    assert_eq!(observation.idle_boundaries[1].effect_count, 8);
    assert_eq!(
        observation.idle_boundaries[1]
            .progress
            .as_ref()
            .map(|progress| progress.position),
        Some(appended_through),
        "the second sleep must not begin between non-empty appended pages",
    );
    Ok(())
}

/// Checks that an idle continuous-mode run waits instead of polling in a loop
/// and ends when cancelled.
///
/// The function has the fixture run over an empty source and cancel during the
/// first idle wait
/// ([`observe_idle_cancellation`](TransactionalProjectionContinuousFixture::observe_idle_cancellation)).
/// It requires an outcome of [`Cancelled`](ProjectionRunOutcome::Cancelled)
/// with nothing processed, no effect, no progress, and exactly one idle wait of
/// 17 ms, begun with nothing stored. A passing backend responds to
/// cancellation while it is waiting and does not treat it as an error.
pub async fn continuous_idle_cancellation_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionContinuousFixture,
{
    let observation = fixture.observe_idle_cancellation().await?;
    assert_eq!(
        observation.outcome,
        ProjectionRunOutcome::Cancelled {
            processed: 0,
            skipped: 0,
        },
    );
    assert_eq!(observation.effect_count, 0);
    assert_eq!(observation.progress, None);
    assert_eq!(observation.initial_through, None);
    assert!(observation.appended_positions.is_empty());
    assert_eq!(
        observation.poll_sleep_requests,
        vec![Duration::from_millis(17)],
        "an idle runner must await exactly one configured poll delay instead of spinning",
    );
    assert_eq!(
        observation.idle_boundaries,
        vec![ProjectionIdleBoundaryObservation {
            effect_count: 0,
            progress: None,
        }],
    );
    Ok(())
}

/// Checks that a reset fails while a run for the same projector name holds
/// leadership.
///
/// The function has the fixture attempt a reset while a run is inside the
/// projector
/// ([`observe_reset_while_runner_owns_leadership`](TransactionalProjectionResetFixture::observe_reset_while_runner_owns_leadership))
/// and requires [`Busy`](ProjectionResetFailureObservation::Busy). A passing
/// backend never empties a read model underneath a run that is writing to it.
pub async fn reset_busy_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    assert_eq!(
        fixture.observe_reset_while_runner_owns_leadership().await?,
        ProjectionResetAttemptObservation::Failed(ProjectionResetFailureObservation::Busy),
        "reset must return Busy while the same named normal runner owns leadership",
    );
    Ok(())
}

/// Checks that a reset whose callback fails changes nothing.
///
/// The function appends events worth 2 and 3, runs the projector, and confirms
/// a total of 5 with progress at the second position. It then resets with
/// [`MutateThenFail`](ProjectionResetBehavior::MutateThenFail). It requires
/// the reset to fail with
/// [`Callback`](ProjectionResetFailureObservation::Callback) carrying
/// [`RESET_CALLBACK_FAILURE_SENTINEL`], one more callback invocation than
/// before, and the total and progress exactly as they were. A passing backend
/// runs the callback inside the reset transaction and rolls back what it wrote
/// when it fails.
pub async fn reset_callback_failure_rolls_back_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let positions = fixture.append_reset_values(&[2, 3]).await?;
    let _ = fixture.run_reset_fixture_batch().await?;
    let before = fixture.reset_state().await?;
    let callbacks_before = fixture.reset_callback_attempt_count().await?;

    assert_eq!(
        fixture
            .reset_attempt(ProjectionResetBehavior::MutateThenFail)
            .await?,
        ProjectionResetAttemptObservation::Failed(ProjectionResetFailureObservation::Callback {
            source: RESET_CALLBACK_FAILURE_SENTINEL.to_owned(),
        }),
        "callback failure must remain distinct from leadership and identity failures",
    );
    assert_eq!(
        fixture.reset_state().await?,
        before,
        "a failed callback must preserve the exact old model and progress",
    );
    assert_eq!(
        fixture.reset_callback_attempt_count().await?,
        callbacks_before + 1,
        "the rollback must follow a real application mutation attempt",
    );
    assert_eq!(
        before,
        ProjectionResetStateObservation {
            model_total: 5,
            progress: Some(ProjectionProgressObservation {
                source_id: fixture.reset_source_id().clone(),
                selection_id: fixture.reset_selection_id().clone(),
                position: positions[1],
            }),
        },
        "the rollback assertion must start from independently derived non-empty state",
    );
    Ok(())
}

/// Checks that a successful reset empties the read model and deletes the
/// progress.
///
/// The function appends events worth 7 and 11, runs the projector, and resets
/// with [`Succeed`](ProjectionResetBehavior::Succeed). It requires the reset
/// to complete and the state afterwards to be a total of zero with no
/// progress. A passing backend leaves the projector ready to be run again from
/// the start of the source.
pub async fn successful_reset_is_atomic_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let _ = fixture.append_reset_values(&[7, 11]).await?;
    let _ = fixture.run_reset_fixture_batch().await?;
    assert_eq!(
        fixture
            .reset_attempt(ProjectionResetBehavior::Succeed)
            .await?,
        ProjectionResetAttemptObservation::Completed,
    );
    assert_eq!(
        fixture.reset_state().await?,
        ProjectionResetStateObservation {
            model_total: 0,
            progress: None,
        },
        "the confirmed reset commit must expose the new model and no matching progress",
    );
    Ok(())
}

/// Checks that a reset that cannot delete the progress keeps the read model as
/// it was.
///
/// The function appends events worth 31 and 37, runs the projector, confirms a
/// total of 68 with progress at the second position, and makes deletion of the
/// progress fail. It then resets with a callback that succeeds. It requires the
/// reset to fail with [`Progress`](ProjectionResetFailureObservation::Progress),
/// one more callback invocation than before, and the total and progress exactly
/// as they were. A passing backend never commits an emptied read model together
/// with progress that says its events were already applied.
pub async fn reset_progress_failure_rolls_back_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let positions = fixture.append_reset_values(&[31, 37]).await?;
    let _ = fixture.run_reset_fixture_batch().await?;
    let before = fixture.reset_state().await?;
    assert_eq!(
        before,
        ProjectionResetStateObservation {
            model_total: 68,
            progress: Some(ProjectionProgressObservation {
                source_id: fixture.reset_source_id().clone(),
                selection_id: fixture.reset_selection_id().clone(),
                position: positions[1],
            }),
        },
        "progress-failure recovery must start from exact non-empty committed state",
    );
    let callbacks_before = fixture.reset_callback_attempt_count().await?;
    fixture.inject_reset_progress_deletion_failure().await?;

    assert_eq!(
        fixture
            .reset_attempt(ProjectionResetBehavior::Succeed)
            .await?,
        ProjectionResetAttemptObservation::Failed(ProjectionResetFailureObservation::Progress),
        "a deterministic progress DELETE failure must retain its typed reset classification",
    );
    assert_eq!(
        fixture.reset_callback_attempt_count().await?,
        callbacks_before + 1,
        "the successful callback mutation must execute before progress deletion fails",
    );
    assert_eq!(
        fixture.reset_state().await?,
        before,
        "progress deletion failure must roll the callback mutation and deletion back together",
    );
    Ok(())
}

/// Checks that a reset refuses progress stored under another source identity
/// before it invokes the callback.
///
/// The function appends an event worth 13, runs the projector, and replaces
/// the stored progress with one under the source identity
/// `incompatible-reset-source`. It requires the reset to fail with
/// [`SourceIdentityMismatch`](ProjectionResetFailureObservation::SourceIdentityMismatch)
/// naming the projector, the stored identity and the configured one, with no
/// callback invocation and the total and progress unchanged. A passing backend
/// does not let a misconfigured reset erase another projector's read model.
pub async fn reset_source_identity_validation_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let positions = fixture.append_reset_values(&[13]).await?;
    let _ = fixture.run_reset_fixture_batch().await?;
    let incompatible = DeliverySourceId::try_new("incompatible-reset-source")
        .expect("literal source identity should be valid");
    fixture
        .seed_reset_progress_identity(
            incompatible.clone(),
            fixture.reset_selection_id().clone(),
            positions[0],
        )
        .await?;
    let before = fixture.reset_state().await?;
    let callbacks_before = fixture.reset_callback_attempt_count().await?;

    assert_eq!(
        fixture
            .reset_attempt(ProjectionResetBehavior::Succeed)
            .await?,
        ProjectionResetAttemptObservation::Failed(
            ProjectionResetFailureObservation::SourceIdentityMismatch {
                projector: fixture.reset_projector_name().clone(),
                persisted: incompatible.clone(),
                configured: fixture.reset_source_id().clone(),
            },
        ),
    );
    assert_eq!(
        before,
        ProjectionResetStateObservation {
            model_total: 13,
            progress: Some(ProjectionProgressObservation {
                source_id: incompatible,
                selection_id: fixture.reset_selection_id().clone(),
                position: positions[0],
            }),
        },
    );
    assert_eq!(fixture.reset_state().await?, before);
    assert_eq!(
        fixture.reset_callback_attempt_count().await?,
        callbacks_before,
        "source mismatch must be rejected before invoking application reset code",
    );
    Ok(())
}

/// Checks that a reset refuses progress stored under another
/// [selection identity](crate::projection_contract#terms) before it invokes
/// the callback.
///
/// The function appends an event worth 17, runs the projector, and replaces
/// the stored progress with one under the selection identity
/// `incompatible-reset-selection`. It requires the reset to fail with
/// [`SelectionIdentityMismatch`](ProjectionResetFailureObservation::SelectionIdentityMismatch)
/// naming the projector, the stored identity and the configured one, with no
/// callback invocation and the total and progress unchanged.
pub async fn reset_selection_identity_validation_contract<F>(
    fixture: &mut F,
) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let positions = fixture.append_reset_values(&[17]).await?;
    let _ = fixture.run_reset_fixture_batch().await?;
    let incompatible = ProjectionSelectionId::try_new("incompatible-reset-selection")
        .expect("literal selection identity should be valid");
    fixture
        .seed_reset_progress_identity(
            fixture.reset_source_id().clone(),
            incompatible.clone(),
            positions[0],
        )
        .await?;
    let before = fixture.reset_state().await?;
    let callbacks_before = fixture.reset_callback_attempt_count().await?;

    assert_eq!(
        fixture
            .reset_attempt(ProjectionResetBehavior::Succeed)
            .await?,
        ProjectionResetAttemptObservation::Failed(
            ProjectionResetFailureObservation::SelectionIdentityMismatch {
                projector: fixture.reset_projector_name().clone(),
                persisted: incompatible.clone(),
                configured: fixture.reset_selection_id().clone(),
            },
        ),
    );
    assert_eq!(
        before,
        ProjectionResetStateObservation {
            model_total: 17,
            progress: Some(ProjectionProgressObservation {
                source_id: fixture.reset_source_id().clone(),
                selection_id: incompatible,
                position: positions[0],
            }),
        },
    );
    assert_eq!(fixture.reset_state().await?, before);
    assert_eq!(
        fixture.reset_callback_attempt_count().await?,
        callbacks_before,
        "selection mismatch must be rejected before invoking application reset code",
    );
    Ok(())
}

/// Checks that a reset followed by replay rebuilds the read model from the
/// whole source.
///
/// The function appends events worth 2, 3 and 5, runs the projector, and then
/// performs a reset and replay. It requires the replay to report three events
/// processed through the third position, and the state afterwards to be a
/// total of 10 with progress at the third position. A passing backend applies
/// every event once during replay: a total above 10 would mean the reset kept
/// old effects, and one below would mean the replay started from old progress.
pub async fn reset_and_replay_reconstructs_model_contract<F>(
    fixture: &mut F,
) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let positions = fixture.append_reset_values(&[2, 3, 5]).await?;
    let _ = fixture.run_reset_fixture_batch().await?;
    assert_eq!(
        fixture.reset_and_replay().await?,
        ProjectionRunOutcome::CaughtUp {
            processed: 3,
            skipped: 0,
            through: Some(positions[2]),
        },
    );
    assert_eq!(
        fixture.reset_state().await?,
        ProjectionResetStateObservation {
            model_total: 10,
            progress: Some(ProjectionProgressObservation {
                source_id: fixture.reset_source_id().clone(),
                selection_id: fixture.reset_selection_id().clone(),
                position: positions[2],
            }),
        },
        "replay must reconstruct each non-idempotent contribution exactly once",
    );
    Ok(())
}

/// Checks that a reset followed by replay holds leadership without a break
/// from before the reset until the replay ends.
///
/// The function appends an event worth 19, runs the projector, and has the
/// fixture inspect a reset and replay held between its two halves
/// ([`observe_reset_replay_leadership`](TransactionalProjectionResetFixture::observe_reset_replay_leadership)).
/// At that point it requires a total of zero with no progress, which shows the
/// reset has committed, a competing run failing with
/// [`LeadershipBusy`](ProjectionFailureObservation::LeadershipBusy), and a
/// waiter for the projector's leadership that was blocked before the reset
/// finished and is blocked still. It also requires the reset callback and the
/// replay's projector to have run in the same database session, and the replay
/// to report one event processed. A passing backend gives no other run a
/// moment between reset and replay in which to take
/// [leadership](crate::projection_contract#terms) and project into the
/// emptied read model.
pub async fn reset_and_replay_retains_leadership_contract<F>(
    fixture: &mut F,
) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let positions = fixture.append_reset_values(&[19]).await?;
    let _ = fixture.run_reset_fixture_batch().await?;
    let observation = fixture.observe_reset_replay_leadership().await?;
    assert_eq!(
        observation.state_while_gated,
        ProjectionResetStateObservation {
            model_total: 0,
            progress: None,
        },
        "the gate must be reached after the reset transaction has committed and before replay",
    );
    assert_eq!(
        observation.competing_failure,
        ProjectionFailureObservation::LeadershipBusy,
        "a competitor must remain fenced while replay is gated after the reset commit",
    );
    assert!(
        observation.waiter_queued_before_reset_commit,
        "the exact-key waiter must be DB-observably queued before reset callback completion",
    );
    assert!(
        observation.waiter_queued_during_replay,
        "the exact-key waiter must remain queued at the post-reset replay gate",
    );
    assert!(!observation.reset_session_token.is_empty());
    assert_eq!(
        observation.replay_session_token, observation.reset_session_token,
        "reset callback and replay application must use the same leader-owned PostgreSQL session",
    );
    assert_eq!(
        observation.replay_outcome,
        ProjectionRunOutcome::CaughtUp {
            processed: 1,
            skipped: 0,
            through: Some(positions[0]),
        },
    );
    Ok(())
}

/// Checks that a projector moved from the polling runner is rebuilt from the
/// start of the source and that its old checkpoint is left alone.
///
/// The function appends events worth 23 and 29, saves a polling-runner
/// checkpoint for the projector's name, sets the read model's total to 9,999,
/// and performs a reset and replay. It requires the replay to report two
/// events processed through the second position, the old checkpoint to hold
/// its original value, and the state afterwards to be a total of 52 with
/// progress at the second position. A passing backend does not read a polling
/// checkpoint as a delivery position, and neither deletes nor rewrites it.
pub async fn legacy_checkpoint_reset_replay_contract<F>(fixture: &mut F) -> Result<(), F::Error>
where
    F: TransactionalProjectionResetFixture,
{
    let positions = fixture.append_reset_values(&[23, 29]).await?;
    fixture.seed_legacy_checkpoint().await?;
    fixture.seed_stale_legacy_model(9_999).await?;
    assert_eq!(
        fixture.reset_state().await?.model_total,
        9_999,
        "legacy adoption must begin with stale nonzero model state",
    );
    let outcome = fixture.reset_and_replay().await?;
    assert_eq!(
        outcome,
        ProjectionRunOutcome::CaughtUp {
            processed: 2,
            skipped: 0,
            through: Some(positions[1]),
        },
        "legacy UUID state must not be interpreted as a global delivery cursor",
    );
    assert!(
        fixture.legacy_checkpoint_is_unchanged().await?,
        "reset/replay adoption must leave the unrelated legacy checkpoint opaque and unchanged",
    );
    assert_eq!(
        fixture.reset_state().await?,
        ProjectionResetStateObservation {
            model_total: 52,
            progress: Some(ProjectionProgressObservation {
                source_id: fixture.reset_source_id().clone(),
                selection_id: fixture.reset_selection_id().clone(),
                position: positions[1],
            }),
        },
    );
    Ok(())
}
