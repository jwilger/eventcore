//! An event store wrapper that fails command-store operations at random.
//!
//! [`ChaosEventStore`] wraps any `EventStore` and, before passing a call on,
//! decides from the probabilities in a [`ChaosConfig`] whether to return an
//! error instead. It serves two kinds of test. With a probability of `1.0` it
//! is a store that always fails, which is how to test what calling code does
//! with [`CommandError::EventStoreError`](eventcore_types::CommandError). With
//! a probability between zero and one it supports a soak test: run many
//! commands and assert a property that must hold whatever faults occurred, such
//! as "a command that reported success wrote its events and one that reported
//! failure wrote nothing".
//!
//! The wrapper rejects a call before the wrapped store sees it. It never
//! simulates an append that commits and then reports failure, it adds no delay,
//! and it forwards projection operations without injecting faults.
//!
//! # Examples
//!
//! A store that fails every command operation ends a command on its first read.
//! [`execute`](eventcore::execute) retries version conflicts only, so the retry
//! policy does not come into it.
//!
//! ```
//! use eventcore::{
//!     Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, execute,
//! };
//! use eventcore_memory::InMemoryEventStore;
//! use eventcore_testing::chaos::{ChaosConfig, ChaosEventStoreExt};
//! use serde::{Deserialize, Serialize};
//!
//! # #[derive(Debug, Clone, Serialize, Deserialize)]
//! # struct CopyAcquired {
//! #     copy: StreamId,
//! # }
//! #
//! # impl Event for CopyAcquired {
//! #     fn stream_id(&self) -> &StreamId {
//! #         &self.copy
//! #     }
//! #
//! #     fn event_type_name() -> &'static str {
//! #         "CopyAcquired"
//! #     }
//! # }
//! #
//! #[derive(Command)]
//! struct AcquireCopy {
//!     #[stream]
//!     copy: StreamId,
//! }
//!
//! impl CommandLogic for AcquireCopy {
//!     type Event = CopyAcquired;
//!     type State = ();
//!
//!     fn apply(&self, _state: (), _event: &CopyAcquired) {}
//!
//!     fn handle(&self, _state: ()) -> Result<NewEvents<CopyAcquired>, CommandError> {
//!         Ok(vec![CopyAcquired { copy: self.copy.clone() }].into())
//!     }
//! }
//!
//! # #[tokio::main]
//! # async fn main() {
//! let store = InMemoryEventStore::new()
//!     .with_chaos(ChaosConfig::deterministic().with_failure_probability(1.0));
//! let command = AcquireCopy {
//!     copy: StreamId::try_new("copy-7").expect("a valid stream ID"),
//! };
//!
//! let error = execute(&store, command, RetryPolicy::new())
//!     .await
//!     .expect_err("the store fails every read");
//!
//! assert!(matches!(error, CommandError::EventStoreError(_)));
//! # }
//! ```
//!
//! [Test for conflicts and failures](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/testing-failures.md)
//! shows a soak test built on this wrapper.

use std::{future::Future, sync::Mutex};

use eventcore_types::{
    CommandStateSnapshot, CommandStateSnapshotId, Event, EventStore, EventStoreError, EventStream,
    EventStreamSlice, Operation, StreamId, StreamVersion, StreamWrites,
};
use nutype::nutype;
use rand::{RngExt, SeedableRng, random, rngs::StdRng};

/// The chance, from `0.0` to `1.0`, that a [`ChaosEventStore`] fails an
/// `EventStore` method, including command-state snapshot loads and saves.
///
/// `0.0` never injects and `1.0` always does. [`ChaosConfig`] builds this value
/// from a plain `f32` in [`ChaosConfig::with_failure_probability`], so tests
/// rarely construct it themselves.
///
/// `try_new` accepts only finite values in `0.0..=1.0`.
///
/// # Examples
///
/// ```
/// use eventcore_testing::chaos::FailureProbability;
///
/// let half = FailureProbability::try_new(0.5).expect("0.5 is in range");
/// assert_eq!(half.into_inner(), 0.5);
///
/// // Values outside 0.0..=1.0 are rejected.
/// assert!(FailureProbability::try_new(1.5).is_err());
/// assert!(FailureProbability::try_new(-0.1).is_err());
/// ```
#[nutype(
    validate(finite, greater_or_equal = 0.0, less_or_equal = 1.0),
    derive(Debug, Clone, Copy, PartialEq, PartialOrd, Display, Into)
)]
pub struct FailureProbability(f32);

/// The chance, from `0.0` to `1.0`, that a [`ChaosEventStore`] fails an append
/// with at least one registered stream with a version conflict.
///
/// `0.0` never injects and `1.0` always does. [`ChaosConfig`] builds this value
/// from a plain `f32` in [`ChaosConfig::with_version_conflict_probability`].
///
/// `try_new` accepts only finite values in `0.0..=1.0`.
///
/// # Examples
///
/// ```
/// use eventcore_testing::chaos::VersionConflictProbability;
///
/// let half = VersionConflictProbability::try_new(0.5).expect("0.5 is in range");
/// assert_eq!(half.into_inner(), 0.5);
///
/// // Values outside 0.0..=1.0 are rejected.
/// assert!(VersionConflictProbability::try_new(1.5).is_err());
/// assert!(VersionConflictProbability::try_new(-0.1).is_err());
/// ```
#[nutype(
    validate(finite, greater_or_equal = 0.0, less_or_equal = 1.0),
    derive(Debug, Clone, Copy, PartialEq, PartialOrd, Display, Into)
)]
pub struct VersionConflictProbability(f32);

/// How often, and how reproducibly, a [`ChaosEventStore`] injects faults.
///
/// A config holds two probabilities and the choice of random seed. Both
/// probabilities start at zero, so a config injects nothing until one is
/// raised. Start from [`ChaosConfig::deterministic`] when a failing run has to
/// be reproducible, or from [`ChaosConfig::default`] when each run should see
/// different faults, and raise the probabilities with
/// [`with_failure_probability`](ChaosConfig::with_failure_probability) and
/// [`with_version_conflict_probability`](ChaosConfig::with_version_conflict_probability).
///
/// # Examples
///
/// ```
/// use eventcore_testing::chaos::ChaosConfig;
///
/// // One eligible append in ten conflicts and one command operation in four fails, with
/// // the same faults on every run.
/// let config = ChaosConfig::deterministic()
///     .with_failure_probability(0.25)
///     .with_version_conflict_probability(0.1);
/// # let _ = config;
/// ```
#[derive(Debug, Clone)]
pub struct ChaosConfig {
    deterministic_seed: Option<u64>,
    failure_probability: FailureProbability,
    version_conflict_probability: VersionConflictProbability,
}

fn clamp_probability(probability: f32) -> f32 {
    if probability.is_nan() {
        0.0
    } else {
        probability.clamp(0.0, 1.0)
    }
}

impl ChaosConfig {
    /// Returns a config with a fixed random seed and both probabilities at zero.
    ///
    /// A store built from it draws from a generator seeded with `0`, so the same
    /// sequence of store calls meets the same faults on every run of the same
    /// build. The sequence is per store: each [`ChaosEventStore`] starts it from
    /// the beginning. Calls that race each other on several tasks reach the
    /// generator in an order the scheduler chooses, so which call receives which
    /// fault is reproducible only when the calls are made in a fixed order.
    pub fn deterministic() -> Self {
        Self {
            deterministic_seed: Some(0),
            ..Self::default()
        }
    }

    /// Sets the chance that a stream read, snapshot operation or append fails with
    /// [`EventStoreError::StoreFailure`].
    ///
    /// NaN resets the probability to its default of `0.0`. All other values,
    /// including infinities, are clamped to `0.0..=1.0`. At `0.0` no failure
    /// is injected and at `1.0` every command-store call fails.
    pub fn with_failure_probability(mut self, probability: f32) -> Self {
        self.failure_probability = FailureProbability::try_new(clamp_probability(probability))
            .expect("clamped value is always valid");
        self
    }

    /// Sets the chance that an append with registered streams fails with
    /// [`EventStoreError::VersionConflict`].
    ///
    /// NaN resets the probability to its default of `0.0`. All other values,
    /// including infinities, are clamped to `0.0..=1.0`. Stream reads are
    /// never affected.
    ///
    /// An injected conflict changes nothing in the wrapped store, so when
    /// [`execute`](eventcore::execute) retries, the command reads the same history
    /// and makes the same decision. At `1.0` every eligible append conflicts, and a
    /// command ends with
    /// [`CommandError::ConcurrencyError`](eventcore_types::CommandError) when
    /// its retries run out.
    pub fn with_version_conflict_probability(mut self, probability: f32) -> Self {
        self.version_conflict_probability =
            VersionConflictProbability::try_new(clamp_probability(probability))
                .expect("clamped value is always valid");
        self
    }
}

impl Default for ChaosConfig {
    /// Returns a config with both probabilities at zero and a seed drawn at
    /// random for each store built from it, so two runs of a test see
    /// different faults.
    fn default() -> Self {
        Self {
            deterministic_seed: None,
            failure_probability: FailureProbability::try_new(0.0)
                .expect("0.0 is valid probability"),
            version_conflict_probability: VersionConflictProbability::try_new(0.0)
                .expect("0.0 is valid probability"),
        }
    }
}

/// Adds [`with_chaos`](ChaosEventStoreExt::with_chaos) to every event store.
///
/// The trait is implemented for every `EventStore` that is `Sync`, and also for
/// a shared reference to one. Wrapping a reference keeps the original store
/// available to the test, which can then read back what the command wrote
/// without going through the fault injection.
///
/// # Examples
///
/// ```
/// use eventcore_memory::InMemoryEventStore;
/// use eventcore_testing::chaos::{ChaosConfig, ChaosEventStoreExt};
///
/// let store = InMemoryEventStore::new();
/// let flaky = (&store).with_chaos(ChaosConfig::deterministic().with_failure_probability(0.3));
/// // Run commands through `flaky`, then inspect `store`.
/// # let _ = flaky;
/// ```
pub trait ChaosEventStoreExt: Sized {
    /// Wraps the store in a [`ChaosEventStore`] that injects faults as `config`
    /// describes.
    fn with_chaos(self, config: ChaosConfig) -> ChaosEventStore<Self>;
}

/// An `EventStore` that fails some calls and passes the rest to the store it
/// wraps.
///
/// Build one with [`ChaosEventStoreExt::with_chaos`] and pass it to
/// [`execute`](eventcore::execute) in place of the wrapped store.
///
/// Every `EventStore` call, including tail reads and snapshot loads and saves,
/// can return [`EventStoreError::StoreFailure`] with the corresponding
/// [`Operation`] instead of calling the store. Injected snapshot storage
/// failures abort execution. Only an absent or unusable snapshot, not a
/// failed storage operation, makes the executor replay history.
///
/// On appends with registered streams (including validation-only appends),
/// a conflict takes precedence over a generic failure. It reports the first
/// registration's stream and expected version, with a synthetic actual
/// version one higher, wrapping to zero at `usize::MAX`.
///
/// The decision is made when the method is called, before the returned future
/// is first polled.
///
/// Projection reads, checkpoints and coordination pass through without
/// consuming random draws. Use [`Self::inner`] to bypass fault injection.
pub struct ChaosEventStore<S> {
    store: S,
    config: ChaosConfig,
    rng: Mutex<StdRng>,
}

impl<S> ChaosEventStore<S> {
    /// Wraps `store` so that it injects faults as `config` describes.
    ///
    /// The random generator is created here: seeded with a fixed value if the
    /// config came from [`ChaosConfig::deterministic`], and with a random one
    /// otherwise. [`ChaosEventStoreExt::with_chaos`] does the same and reads
    /// better in a chain.
    pub fn new(store: S, config: ChaosConfig) -> Self {
        let rng = match config.deterministic_seed {
            Some(seed) => StdRng::seed_from_u64(seed),
            None => StdRng::seed_from_u64(random()),
        };

        Self {
            store,
            config,
            rng: Mutex::new(rng),
        }
    }

    /// Borrows the underlying store without injecting faults.
    pub fn inner(&self) -> &S {
        &self.store
    }

    fn failure(&self, operation: Operation) -> Result<(), EventStoreError> {
        if self.should_inject(self.config.failure_probability) {
            return Err(EventStoreError::StoreFailure {
                operation,
                source: None,
            });
        }
        Ok(())
    }

    fn should_inject<P: Into<f32>>(&self, probability: P) -> bool {
        let prob_f32: f32 = probability.into();

        if prob_f32 <= 0.0 {
            return false;
        }

        if prob_f32 >= 1.0 {
            return true;
        }

        let mut rng = self
            .rng
            .lock()
            .expect("chaos RNG mutex should not be poisoned");

        rng.random_bool(prob_f32 as f64)
    }
}

impl<S> EventStore for ChaosEventStore<S>
where
    S: EventStore + Sync,
{
    fn read_stream<E: Event>(
        &self,
        stream_id: StreamId,
    ) -> impl Future<Output = Result<EventStream<E>, EventStoreError>> + Send {
        let check = self.failure(Operation::ReadStream);
        async move {
            check?;
            self.store.read_stream(stream_id).await
        }
    }

    fn read_stream_after<E: Event>(
        &self,
        id: StreamId,
        version: StreamVersion,
    ) -> impl Future<Output = Result<EventStream<E>, EventStoreError>> + Send {
        let check = self.failure(Operation::ReadStream);
        async move {
            check?;
            self.store.read_stream_after(id, version).await
        }
    }

    fn load_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
    ) -> impl Future<Output = Result<Option<CommandStateSnapshot>, EventStoreError>> + Send {
        let check = self.failure(Operation::LoadCommandStateSnapshot);
        async move {
            check?;
            self.store.load_command_state_snapshot(id).await
        }
    }

    fn save_command_state_snapshot(
        &self,
        id: CommandStateSnapshotId,
        snapshot: CommandStateSnapshot,
    ) -> impl Future<Output = Result<(), EventStoreError>> + Send {
        let check = self.failure(Operation::SaveCommandStateSnapshot);
        async move {
            check?;
            self.store.save_command_state_snapshot(id, snapshot).await
        }
    }

    fn append_events(
        &self,
        writes: StreamWrites,
    ) -> impl Future<Output = Result<EventStreamSlice, EventStoreError>> + Send {
        let conflict = writes
            .first_registration()
            .filter(|_| self.should_inject(self.config.version_conflict_probability))
            .map(crate::wrappers::conflict);
        let check = self.failure(Operation::AppendEvents);
        async move {
            if let Some(error) = conflict {
                return Err(error);
            }
            check?;
            self.store.append_events(writes).await
        }
    }
}

impl<S> ChaosEventStoreExt for S
where
    S: EventStore + Sync,
{
    fn with_chaos(self, config: ChaosConfig) -> ChaosEventStore<Self> {
        ChaosEventStore::new(self, config)
    }
}

#[cfg(test)]
#[path = "chaos.test.rs"]
mod tests;
