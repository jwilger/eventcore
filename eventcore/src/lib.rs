//! EventCore is a library for event-sourced systems. An application records
//! what happened as events in append-only streams, and changes state only by
//! executing commands. A command declares the streams it reads and writes,
//! and [`execute`] gives it one atomic, optimistically concurrent write across
//! all of them: either every event the command produced is stored and no
//! declared stream changed while it decided, or nothing is stored and the
//! command decides again.
//!
//! This is the crate an application depends on. It provides [`execute`] and
//! the retry policy, the [`require!`] macro and `#[derive(Command)]`, and it
//! re-exports the types an application names from `eventcore-types`. It also
//! provides [`run_projection`], which feeds stored events to a projector: the
//! code that builds a read model, a view of the events shaped for queries.
//! Event stores are separate crates. On PostgreSQL only, [`run_projection`]
//! is deprecated because its UUID cursor can miss events. Use
//! `eventcore::postgres::projections::run_transactional_projection` instead.
//!
//! # A first command
//!
//! A lending library lends a copy of a book to a member. The decision depends
//! on two histories, the copy's and the member's, and records one event in
//! each. The example runs against the in-memory store and needs `eventcore`,
//! `eventcore-memory`, `serde` with its `derive` feature, and `tokio` with
//! its `macros` and `rt-multi-thread` features in `Cargo.toml`.
//!
//! ```
//! use eventcore::{
//!     Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, execute,
//!     require,
//! };
//! use eventcore_memory::InMemoryEventStore;
//! use serde::{Deserialize, Serialize};
//!
//! // 1. Events are facts. Each one names the stream it belongs to.
//! #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
//! enum LibraryEvent {
//!     CopyLent { copy: StreamId, member: StreamId },
//!     LoanOpened { member: StreamId, copy: StreamId },
//! }
//!
//! impl Event for LibraryEvent {
//!     fn stream_id(&self) -> &StreamId {
//!         match self {
//!             LibraryEvent::CopyLent { copy, .. } => copy,
//!             LibraryEvent::LoanOpened { member, .. } => member,
//!         }
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "LibraryEvent"
//!     }
//! }
//!
//! // 2. A command declares the streams its decision depends on.
//! #[derive(Command)]
//! struct LendCopy {
//!     #[stream]
//!     copy: StreamId,
//!     #[stream]
//!     member: StreamId,
//! }
//!
//! // 3. Command state is what the decision needs to know about the past.
//! #[derive(Default)]
//! struct LendingState {
//!     copy_is_out: bool,
//!     open_loans: usize,
//! }
//!
//! impl CommandLogic for LendCopy {
//!     type Event = LibraryEvent;
//!     type State = LendingState;
//!
//!     // `apply` folds one past event into the state.
//!     fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
//!         match event {
//!             LibraryEvent::CopyLent { .. } => state.copy_is_out = true,
//!             LibraryEvent::LoanOpened { .. } => state.open_loans += 1,
//!         }
//!         state
//!     }
//!
//!     // `handle` decides: refuse, or return the events to record.
//!     fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
//!         require!(!state.copy_is_out, "the copy is not on the shelf");
//!         require!(state.open_loans < 3, "the member already has three open loans");
//!
//!         Ok(vec![
//!             LibraryEvent::CopyLent {
//!                 copy: self.copy.clone(),
//!                 member: self.member.clone(),
//!             },
//!             LibraryEvent::LoanOpened {
//!                 member: self.member.clone(),
//!                 copy: self.copy.clone(),
//!             },
//!         ]
//!         .into())
//!     }
//! }
//!
//! // 4. `execute` reads both streams, calls `apply` and `handle`, and appends.
//! #[tokio::main]
//! async fn main() {
//!     let store = InMemoryEventStore::new();
//!     let copy = StreamId::try_new("copy-7").expect("valid stream id");
//!     let member = StreamId::try_new("member-12").expect("valid stream id");
//!     let lend = || LendCopy {
//!         copy: copy.clone(),
//!         member: member.clone(),
//!     };
//!
//!     // Both events are stored together, one in each stream.
//!     let response = execute(&store, lend(), RetryPolicy::new())
//!         .await
//!         .expect("the copy is on the shelf");
//!     assert_eq!(response.attempts(), 1);
//!
//!     // The same command now reads that history and is refused.
//!     let refusal = execute(&store, lend(), RetryPolicy::new())
//!         .await
//!         .expect_err("the copy is out");
//!     assert!(matches!(refusal, CommandError::BusinessRuleViolation(_)));
//!     assert_eq!(refusal.to_string(), "the copy is not on the shelf");
//! }
//! ```
//!
//! Had another command appended to `copy-7` or `member-12` between the read
//! and the append, the store would have rejected the write with a version
//! conflict and [`execute`] would have read, folded and decided again. The
//! [`execute`] documentation describes that cycle in full.
//!
//! # Main items
//!
//! | Item | Purpose |
//! | --- | --- |
//! | [`execute`] | Runs one command: read, fold, decide, append, and retry on a version conflict |
//! | [`RetryPolicy`], [`BackoffStrategy`], [`MetricsHook`], [`RetryContext`] | How many times [`execute`] retries, how long it waits, and how to observe it |
//! | [`ExecutionResponse`] | What a successful [`execute`] returns |
//! | [`CommandLogic`], [`CommandStreams`], [`StreamDeclarations`], [`StreamResolver`] | The traits and types a command implements |
//! | `#[derive(Command)]` with `#[stream]` | Implements [`CommandStreams`] from a command's [`StreamId`] fields. Needs the `macros` feature |
//! | [`require!`] | Refuses a command from `handle` when a condition is false |
//! | [`Event`], [`NewEvents`], [`StreamId`] | The trait an event type implements, the events a command returns, and the name of a stream |
//! | [`CommandError`] | Every way [`execute`] can fail |
//! | [`run_projection`], [`ProjectionConfig`], [`ProjectionError`] | The polling runner that feeds events to a projector, its settings and its errors |
//! | [`Projector`], [`FailureContext`], [`FailureStrategy`], [`StreamPosition`] | The trait a projector implements and the types in its signatures |
//! | [`EventStream`], [`collect_events`] | The events of one stream, read lazily or gathered into a `Vec` |
//! | [`CommandStateSnapshotId`], [`CommandStateSnapshot`], [`CommandStateReplayCheckpoint`], [`COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD`] | Command-state snapshots, which let a command with long streams skip most of the replay |
//! | [`AttemptNumber`], [`DelayMilliseconds`] | Value types used by [`RetryContext`] and [`BackoffStrategy`] |
//!
//! # What is not re-exported
//!
//! The traits a backend implements live in `eventcore-types` and are not
//! re-exported here: [`eventcore_types::EventStore`],
//! [`EventReader`](eventcore_types::EventReader),
//! [`CheckpointStore`](eventcore_types::CheckpointStore) and
//! [`ProjectorCoordinator`](eventcore_types::ProjectorCoordinator). An
//! application that only calls [`execute`] and [`run_projection`] never names
//! them.
//!
//! Some items that an application does name are missing too
//! ([#64](https://github.com/jwilger/eventcore/issues/64)), and using them
//! takes a direct dependency on `eventcore-types` at the same version:
//!
//! - [`eventcore_types::EventStore`], to write a function that is
//!   generic over the store or to call `read_stream` on one.
//! - [`eventcore_types::EventStoreError`], to match on the
//!   value inside [`CommandError::EventStoreError`].
//! - [`MaxConsecutiveFailures`](eventcore_types::MaxConsecutiveFailures),
//!   [`MaxRetryAttempts`](eventcore_types::MaxRetryAttempts) and
//!   [`BackoffMultiplier`](eventcore_types::BackoffMultiplier), the argument
//!   types of three [`ProjectionConfig`] setters.
//!
//! # Feature flags
//!
//! | Feature | Default | Effect |
//! | --- | --- | --- |
//! | `macros` | On | Re-exports `#[derive(Command)]` from `eventcore-macros` |
//! | `postgres` | Off | Adds the `eventcore::postgres` module, a re-export of the `eventcore-postgres` crate |
//! | `sqlite` | Off | Adds the `eventcore::sqlite` module, a re-export of the `eventcore-sqlite` crate with its default features |
//! | `sqlite-encryption` | Off | Enables `sqlite` and `eventcore-sqlite/encryption` to link SQLCipher for encryption at rest |
//! | `experimental-modeling` | Off | Adds the `eventcore::model` module, the `Model*` and `StreamIdentity` derives and the `mapping!` macro. Enables `macros` |
//! | `experimental-model-check` | Off | Adds the model check, `eventcore::model::check`, and the `inventory` dependency. Enables `experimental-modeling` |
//!
//! The APIs behind a feature whose name starts with `experimental-` are
//! outside EventCore's compatibility guarantee and may change or be removed
//! in any release. docs.rs builds this crate with its default features, so it
//! shows none of the feature-gated items
//! ([#100](https://github.com/jwilger/eventcore/issues/100)); run
//! `cargo doc -p eventcore` in a project that enables them to read their
//! documentation.
//!
//! # Event stores
//!
//! [`execute`] works with any [`eventcore_types::EventStore`].
//! `eventcore-memory` keeps events in process memory and suits tests and
//! examples; `eventcore-fs` keeps them in files that git can version and
//! merge. Both are separate crates that an application adds beside this one.
//! The PostgreSQL and SQLite stores are reached through the `postgres` and
//! `sqlite` features. [Choose a backend] compares them.
//!
//! # Reading a stream directly
//!
//! [`execute`] reads streams for a command, and a projector receives events
//! from [`run_projection`], so most applications never read a stream by hand.
//! A test or a tool that wants one stream's history calls `read_stream`, a
//! method of the [`eventcore_types::EventStore`] trait in
//! `eventcore-types`. It returns an [`EventStream`], which yields the events
//! in the order they were appended, and [`collect_events`] gathers one into a
//! `Vec`.
//!
//! ```
//! use eventcore::{StreamId, collect_events};
//! use eventcore_memory::InMemoryEventStore;
//! use eventcore_types::EventStore;
//! # use eventcore::Event;
//! # use serde::{Deserialize, Serialize};
//! # #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
//! # struct CopyAcquired {
//! #     copy: StreamId,
//! # }
//! # impl Event for CopyAcquired {
//! #     fn stream_id(&self) -> &StreamId {
//! #         &self.copy
//! #     }
//! #     fn event_type_name() -> &'static str {
//! #         "CopyAcquired"
//! #     }
//! # }
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), eventcore_types::EventStoreError> {
//! let store = InMemoryEventStore::new();
//! let copy = StreamId::try_new("copy-7").expect("valid stream id");
//!
//! let stream = store.read_stream::<CopyAcquired>(copy).await?;
//! let events = collect_events(stream).await?;
//!
//! // A stream nobody has written to reads as empty; it is not an error.
//! assert!(events.is_empty());
//! # Ok(())
//! # }
//! ```
//!
//! # Errors
//!
//! [`execute`] returns [`CommandError`], whose four variants separate a
//! refusal by the command's own rules, a lost race that outlasted the retry
//! policy, a failure of the store, and a malformed command. [`run_projection`]
//! returns [`ProjectionError`]. Each function documents every error it can
//! return.
//!
//! # The guide
//!
//! The EventCore guide teaches the library from first principles and is the
//! place for anything longer than an API description:
//!
//! - [Tutorial: record a first event] builds the lending library step by step.
//! - [How a command executes] and [Concurrency and retries] explain
//!   [`execute`].
//! - [Projections] explains [`run_projection`] and its guarantees.
//! - [Errors] says what a caller should do with each error.
//! - [Crates and feature flags] lists every crate and export.
//! - [What experimental means] covers the `experimental-` features.
//!
//! [Choose a backend]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md
//! [Tutorial: record a first event]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/tutorial/01-first-command.md
//! [How a command executes]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/command-execution.md
//! [Concurrency and retries]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/concurrency.md
//! [Projections]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/projections.md
//! [Errors]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/errors.md
//! [Crates and feature flags]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/reference/crates.md
//! [What experimental means]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/overview.md

use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroU32;
use std::sync::Arc;

mod effects;
mod execute_pipeline;
mod projection;
mod projection_pipeline;

#[cfg(feature = "experimental-modeling")]
pub mod model;

// Re-export application-developer types from eventcore-types
pub use eventcore_types::{
    AttemptNumber, CommandError, CommandLogic, CommandStateReplayCheckpoint, CommandStateSnapshot,
    CommandStateSnapshotId, CommandStreams, DecodeFailureStrategy, DelayMilliseconds, Event,
    EventDecodeError, EventStream, FailureContext, FailureStrategy, NewEvents, Projector,
    StreamDeclarations, StreamId, StreamPosition, StreamResolver, collect_events,
};

// Internal imports for types used by this crate but not re-exported
use eventcore_types::{EventStore, EventStoreError, MaxRetries, StreamVersion, StreamWrites};

/// The number of replayed events at which [`execute`] saves a command's first
/// command-state snapshot.
///
/// The constant applies to a command that returns a snapshot ID from
/// [`CommandLogic::command_state_snapshot_id`] and has no usable snapshot
/// stored under it. Such an attempt replays every stream in full, and if the
/// events folded across all of the command's streams number at least this
/// many, the resulting state is saved. When catching up a usable snapshot
/// the threshold no longer applies: any attempt that finds new events saves a
/// replacement, however few they are.
///
/// The value is fixed and cannot be configured. [Command-state snapshots] in
/// the guide explains when a snapshot pays for itself.
///
/// [Command-state snapshots]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/snapshots.md
pub const COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD: usize = 100;

// Re-export projection public API
pub use projection::{ProjectionConfig, ProjectionError, run_projection};

// Re-export Command derive macro when the "macros" feature is enabled (default)
// Users can disable with: eventcore = { version = "...", default-features = false }
#[cfg(feature = "macros")]
pub use eventcore_macros::Command;

#[cfg(feature = "experimental-modeling")]
pub use eventcore_macros::{
    ModelCommand, ModelEffect, ModelEvent, ModelInput, ModelOutput, ModelReadModel, ModelState,
    StreamIdentity,
};

#[cfg(feature = "experimental-modeling")]
pub use eventcore_macros::mapping;

/// Registration hook emitted by experimental model macros when the checker is
/// unavailable. Keeping this a macro avoids evaluating checker-only tokens in
/// ordinary production builds.
#[cfg(all(
    feature = "experimental-modeling",
    not(feature = "experimental-model-check")
))]
#[doc(hidden)]
#[macro_export]
macro_rules! __eventcore_register_model_descriptor {
    ($($tokens:tt)*) => {};
}

#[cfg(feature = "experimental-model-check")]
#[doc(hidden)]
pub mod __private {
    pub use inventory;
}

/// Registration hook emitted by experimental model macros when checking is
/// enabled. The generated metadata is intentionally absent without the feature.
#[cfg(feature = "experimental-model-check")]
#[doc(hidden)]
#[macro_export]
macro_rules! __eventcore_register_model_descriptor {
    (field, $role:expr, $owner:expr, $field:expr, $root:expr $(,)?) => {
        $crate::__private::inventory::submit! {
            $crate::model::Descriptor::field_at(
                $role,
                concat!($owner, ".", $field),
                $root,
                concat!(file!(), ":", line!()),
            )
        }
    };
    (mapping, $name:expr, $sources:expr, $target:expr, $temporal_sources:expr $(,)?) => {
        $crate::__private::inventory::submit! {
            $crate::model::Descriptor::mapping_at(
                $name,
                $sources,
                $target,
                $temporal_sources,
                concat!(file!(), ":", line!()),
            )
        }
    };
    (assumption, $name:expr, $target:expr $(,)?) => {
        $crate::__private::inventory::submit! {
            $crate::model::Descriptor::assumption_at(
                $name,
                $target,
                concat!(file!(), ":", line!()),
            )
        }
    };
}

// Re-export PostgreSQL backend when the "postgres" feature is enabled
#[cfg(feature = "postgres")]
pub use eventcore_postgres as postgres;

// Re-export SQLite backend when the "sqlite" feature is enabled
#[cfg(feature = "sqlite")]
pub use eventcore_sqlite as sqlite;

/// Returns a refusal from the enclosing function when a condition is false.
///
/// `require!` states a business rule in one line of
/// [`CommandLogic::handle`]. When the condition is true it does nothing. When
/// the condition is false it runs `return Err(error)`, where the error is a
/// [`CommandError`] built from the remaining arguments. The enclosing
/// function or closure must therefore return `Result<_, CommandError>`
/// exactly, because the macro does not convert into any other error type.
/// The error arguments are evaluated only when the condition is false.
///
/// # Forms
///
/// `require!(condition, error)` accepts any expression whose type implements
/// `Into<CommandError>`:
///
/// - A string literal or a `String`. The result is a
///   [`CommandError::BusinessRuleViolation`] that carries only that text.
/// - A domain error type with a `From` implementation for [`CommandError`],
///   normally written with [`CommandError::business_rule_violated`]. The
///   caller of [`execute`] can downcast the refusal back to the domain type,
///   so prefer this form for any rule a caller may treat differently from
///   another.
/// - A [`CommandError`] value, which is returned unchanged.
///
/// `require!(condition, "format string", arg, ...)` takes a format string
/// followed by at least one positional argument, formats them as
/// [`format!`] does, and refuses with the resulting text.
///
/// Both forms allow a trailing comma.
///
/// A string with no argument after it is the first form and is **not**
/// formatted, so a captured identifier is not interpolated
/// ([#117](https://github.com/jwilger/eventcore/issues/117)):
/// `require!(ok, "have {balance}")` refuses with the text `have {balance}`.
/// Named arguments (`balance = balance`) are not accepted either. Pass the
/// value positionally, or format it yourself and use the first form.
///
/// # Examples
///
/// A typed refusal, which a caller can tell apart from any other:
///
/// ```
/// use eventcore::{CommandError, require};
///
/// #[derive(Debug, PartialEq, thiserror::Error)]
/// enum LibraryError {
///     #[error("the member already has three open loans")]
///     LoanLimitReached,
/// }
///
/// impl From<LibraryError> for CommandError {
///     fn from(error: LibraryError) -> Self {
///         CommandError::business_rule_violated(error)
///     }
/// }
///
/// fn check_loan_limit(open_loans: usize) -> Result<(), CommandError> {
///     require!(open_loans < 3, LibraryError::LoanLimitReached);
///     Ok(())
/// }
///
/// assert!(check_loan_limit(2).is_ok());
///
/// let Err(CommandError::BusinessRuleViolation(rule)) = check_loan_limit(3) else {
///     panic!("three open loans is a refusal");
/// };
/// assert_eq!(
///     rule.downcast_ref::<LibraryError>(),
///     Some(&LibraryError::LoanLimitReached)
/// );
/// ```
///
/// A refusal that carries only text, written three ways:
///
/// ```
/// use eventcore::{CommandError, require};
///
/// fn literal(open_loans: usize) -> Result<(), CommandError> {
///     require!(open_loans < 3, "the member already has three open loans");
///     Ok(())
/// }
///
/// fn positional(open_loans: usize) -> Result<(), CommandError> {
///     require!(open_loans < 3, "{} loans are open, and the limit is {}", open_loans, 3);
///     Ok(())
/// }
///
/// fn preformatted(open_loans: usize) -> Result<(), CommandError> {
///     require!(open_loans < 3, format!("{open_loans} loans are open"));
///     Ok(())
/// }
///
/// let text = |result: Result<(), CommandError>| result.expect_err("a refusal").to_string();
/// assert_eq!(text(literal(3)), "the member already has three open loans");
/// assert_eq!(text(positional(3)), "3 loans are open, and the limit is 3");
/// assert_eq!(text(preformatted(3)), "3 loans are open");
/// ```
///
/// A string without arguments is not a format string:
///
/// ```
/// use eventcore::{CommandError, require};
///
/// fn unformatted(open_loans: usize) -> Result<(), CommandError> {
///     require!(open_loans < 3, "{open_loans} loans are open");
///     Ok(())
/// }
///
/// let refusal = unformatted(3).expect_err("a refusal");
/// assert_eq!(refusal.to_string(), "{open_loans} loans are open");
/// ```
#[macro_export]
macro_rules! require {
    ($condition:expr, $error:expr $(,)?) => {
        if !$condition {
            return ::core::result::Result::Err(
                ::core::convert::Into::<$crate::CommandError>::into($error),
            );
        }
    };
    ($condition:expr, $format:expr, $($arg:expr),+ $(,)?) => {
        if !$condition {
            let message = ::std::format!($format, $($arg),+);
            return ::core::result::Result::Err(
                ::core::convert::Into::<$crate::CommandError>::into(message),
            );
        }
    };
}

/// What [`execute`] returns when a command commits.
///
/// A value of this type means the command's events were appended, or the
/// command returned no events and the append of nothing succeeded. It reports
/// how many attempts that took and nothing else: the events written, their
/// versions and their positions are not included. A caller that needs to
/// report what was decided computes it from the command's inputs or reads it
/// from a read model.
#[derive(Debug)]
pub struct ExecutionResponse {
    attempts: NonZeroU32,
}

impl ExecutionResponse {
    fn after_retries(retries: u32) -> Self {
        Self {
            attempts: NonZeroU32::new(retries.saturating_add(1)).expect("attempts start at one"),
        }
    }

    /// Returns how many attempts [`execute`] made, counting the one that
    /// committed.
    ///
    /// The value is 1 when the first attempt committed and grows by one for
    /// each version conflict that forced a retry. The count saturates at
    /// `u32::MAX` if all `u32::MAX` permitted retries were needed.
    pub fn attempts(&self) -> u32 {
        self.attempts.get()
    }
}

/// How long [`execute`] waits before each retry after a version conflict.
///
/// Set it with [`RetryPolicy::backoff_strategy`]. The default policy uses
/// [`Exponential`](BackoffStrategy::Exponential) with a base of 10 ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackoffStrategy {
    /// Waits exactly `delay_ms` before every retry, with no jitter.
    ///
    /// The delays a command can add are bounded by `max_retries × delay_ms`,
    /// which suits tests and callers that need a predictable worst case. A
    /// delay of zero retries immediately.
    ///
    /// ```
    /// use eventcore::{BackoffStrategy, DelayMilliseconds, RetryPolicy};
    ///
    /// let policy = RetryPolicy::new()
    ///     .max_retries(10)
    ///     .backoff_strategy(BackoffStrategy::Fixed {
    ///         delay_ms: DelayMilliseconds::new(50),
    ///     });
    /// ```
    Fixed {
        /// The wait before each retry, in milliseconds.
        delay_ms: DelayMilliseconds,
    },

    /// Doubles the wait before each successive retry and adds jitter.
    ///
    /// The wait before retry *n*, counting from 1, is `base_ms × 2^(n − 1)`
    /// multiplied by a random factor drawn uniformly from 0.8 to 1.2. With
    /// the default base of 10 ms the four default retries wait about 10, 20,
    /// 40 and 80 ms. The jitter keeps commands that conflicted together from
    /// retrying in step and conflicting again.
    ///
    /// [`RetryPolicy::max_delay`] caps each wait **after** jitter, at 5,000 ms
    /// by default. This is not a deadline for the whole command.
    ///
    /// ```
    /// use eventcore::{BackoffStrategy, DelayMilliseconds, RetryPolicy};
    ///
    /// let policy = RetryPolicy::new().backoff_strategy(BackoffStrategy::Exponential {
    ///     base_ms: DelayMilliseconds::new(25),
    /// });
    /// ```
    Exponential {
        /// The wait before the first retry, in milliseconds, before jitter.
        base_ms: DelayMilliseconds,
    },
}

/// A callback that [`execute`] invokes before each retry.
///
/// Implement it to count or time retries in a metrics system, and install it
/// with [`RetryPolicy::with_metrics_hook`]. One hook value may be shared by
/// many concurrent commands, which is why the method takes `&self` and the
/// trait requires `Send + Sync`.
///
/// ```
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicU64, Ordering};
///
/// use eventcore::{MetricsHook, RetryContext, RetryPolicy};
///
/// struct RetryCounter(Arc<AtomicU64>);
///
/// impl MetricsHook for RetryCounter {
///     fn on_retry_attempt(&self, _ctx: &RetryContext) {
///         self.0.fetch_add(1, Ordering::Relaxed);
///     }
/// }
///
/// let retries = Arc::new(AtomicU64::new(0));
/// let policy = RetryPolicy::new().with_metrics_hook(RetryCounter(Arc::clone(&retries)));
/// # let _ = policy;
/// ```
pub trait MetricsHook: Send + Sync {
    /// Records that an attempt ended in a version conflict and a retry will
    /// follow.
    ///
    /// [`execute`] calls this once per retry, after the conflict and before
    /// it sleeps for the backoff delay. It is not called for the first
    /// attempt, and it is not called when the last permitted attempt
    /// conflicts and [`execute`] gives up. The call is synchronous on the
    /// task that runs the command, so an implementation should record and
    /// return; a panic here unwinds through [`execute`].
    fn on_retry_attempt(&self, ctx: &RetryContext);
}

/// What a [`MetricsHook`] is told about one retry.
///
/// [`execute`] builds a value for each retry and passes it by reference to
/// [`MetricsHook::on_retry_attempt`]. It does not say which stream
/// conflicted.
#[derive(Debug, Clone)]
pub struct RetryContext {
    /// The streams the failed attempt read, in the order it read them:
    /// declared streams first, then any that a [`StreamResolver`] added.
    /// Never empty.
    ///
    /// For a command that uses command-state snapshots this holds the
    /// declared streams only
    /// ([#63](https://github.com/jwilger/eventcore/issues/63)).
    pub streams: Vec<StreamId>,
    /// The number of the retry about to be made: 1 for the first retry, which
    /// is the command's second attempt.
    pub attempt: AttemptNumber,
    /// How long [`execute`] will sleep before that retry, in milliseconds,
    /// with jitter already applied.
    pub delay_ms: DelayMilliseconds,
}

/// How [`execute`] responds to a version conflict: how many times it retries,
/// how long it waits, and what it reports.
///
/// A version conflict means another command appended to one of the streams
/// this command read, after the read and before the append. Nothing was
/// written, so [`execute`] can run the whole command again against the new
/// history. This includes conflicts while validating a no-op or multi-stream
/// refusal. The policy does not retry a refusal itself or other store errors.
///
/// Build a policy with [`RetryPolicy::new`] and adjust it with the chained
/// setters. A policy is cheap to clone, so build one and clone it for each
/// call.
///
/// ```
/// use eventcore::{BackoffStrategy, DelayMilliseconds, RetryPolicy};
///
/// // The defaults: up to 4 retries, exponential backoff from 10 ms.
/// let default_policy = RetryPolicy::new();
///
/// // At most 3 attempts, 50 ms apart.
/// let bounded = RetryPolicy::new()
///     .max_retries(2)
///     .backoff_strategy(BackoffStrategy::Fixed {
///         delay_ms: DelayMilliseconds::new(50),
///     });
///
/// // No retries: the first conflict is returned to the caller.
/// let caller_retries = RetryPolicy::new().max_retries(0);
/// # let _ = (default_policy, bounded, caller_retries);
/// ```
#[derive(Clone)]
pub struct RetryPolicy {
    max_retries: MaxRetries,
    max_streams: usize,
    max_delay: DelayMilliseconds,
    backoff_strategy: BackoffStrategy,
    metrics_hook: Option<Arc<dyn MetricsHook>>,
}

impl RetryPolicy {
    /// Creates the default policy, which is also what [`Default`] returns.
    ///
    /// The default allows 4 retries after the first attempt, so at most 5
    /// attempts. It waits with [`BackoffStrategy::Exponential`] from a base
    /// of 10 ms (about 10, 20, 40 and 80 ms, each with ±20% jitter), capped
    /// at 5,000 ms per retry. Each attempt can read up to 1,024 distinct
    /// streams. There is no metrics hook.
    pub fn new() -> Self {
        Self {
            max_retries: MaxRetries::new(4),
            max_streams: 1024,
            max_delay: DelayMilliseconds::new(5000),
            backoff_strategy: BackoffStrategy::Exponential {
                base_ms: DelayMilliseconds::new(10),
            },
            metrics_hook: None,
        }
    }

    /// Sets how many times [`execute`] retries after a version conflict.
    ///
    /// The count excludes the first attempt, so `max_retries(2)` permits 3
    /// attempts. The default is 4. Zero disables retrying: the first conflict
    /// is returned as [`CommandError::ConcurrencyError`], which is the right
    /// setting when the caller has its own retry loop. Any `u32` is accepted.
    /// The delay cap applies per retry, not to the sum of the waits.
    pub fn max_retries(mut self, retries: u32) -> Self {
        self.max_retries = MaxRetries::new(retries);
        self
    }

    /// Limits distinct streams per attempt, including declarations and
    /// resolver discoveries. The default is 1,024; zero rejects every command.
    /// Repeated IDs do not count again. The first excess ID produces a
    /// non-retryable [`CommandError::ValidationError`] before `handle` or append.
    /// This does not bound the work a resolver does before returning IDs.
    pub fn max_streams(mut self, limit: usize) -> Self {
        self.max_streams = limit;
        self
    }

    /// Caps each exponential retry delay after jitter (default 5,000 ms).
    /// Zero removes the delay. [`BackoffStrategy::Fixed`] is unaffected.
    pub fn max_delay(mut self, delay: DelayMilliseconds) -> Self {
        self.max_delay = delay;
        self
    }

    /// Sets how long [`execute`] waits before each retry.
    ///
    /// The default is [`BackoffStrategy::Exponential`] with a base of 10 ms.
    pub fn backoff_strategy(mut self, strategy: BackoffStrategy) -> Self {
        self.backoff_strategy = strategy;
        self
    }

    /// Installs a [`MetricsHook`] that [`execute`] calls before each retry.
    ///
    /// A policy holds at most one hook, and a second call replaces the first.
    /// The default policy has none. Clones of the policy share the same hook
    /// value. [`MetricsHook`] shows an implementation.
    pub fn with_metrics_hook<H: MetricsHook + 'static>(mut self, hook: H) -> Self {
        self.metrics_hook = Some(Arc::new(hook));
        self
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// Calculate jitter factor from a random value in [0.0, 1.0].
///
/// Converts a uniformly distributed random value into a jitter factor
/// that provides ±20% variation around 1.0.
///
/// # Formula
///
/// `jitter_factor = 1.0 + (random_value - 0.5) * 0.4`
///
/// This produces a range of [0.8, 1.2]:
/// - When random_value = 0.0: jitter = 1.0 + (-0.5 * 0.4) = 0.8
/// - When random_value = 0.5: jitter = 1.0 + (0.0 * 0.4) = 1.0
/// - When random_value = 1.0: jitter = 1.0 + (0.5 * 0.4) = 1.2
///
/// # Arguments
///
/// * `random_value` - A uniformly distributed random value in [0.0, 1.0]
///
/// # Returns
///
/// A jitter factor in the range [0.8, 1.2]
fn calculate_jitter_factor(random_value: f64) -> f64 {
    1.0 + (random_value - 0.5) * 0.4
}

/// Multiplies a delay in milliseconds by a jitter factor.
///
/// The result is truncated to whole milliseconds and saturates at `u64::MAX`.
fn apply_jitter(base_delay: u64, jitter_factor: f64) -> u64 {
    (base_delay as f64 * jitter_factor) as u64
}

/// A multi-stream decision can combine reads that never coexisted. Keep the
/// original refusal only if the store confirms the entire read set together.
fn prepare_decision<E: Event>(
    decision: Result<NewEvents<E>, CommandError>,
    expected_versions: HashMap<StreamId, StreamVersion>,
) -> Result<(StreamWrites, Option<CommandError>), CommandError> {
    let (events, refusal) = match decision {
        Ok(events) => (Vec::from(events), None),
        Err(error) if expected_versions.len() > 1 => (Vec::new(), Some(error)),
        Err(error) => return Err(error),
    };
    let writes = expected_versions
        .into_iter()
        .try_fold(
            StreamWrites::new(),
            |writes, (stream_id, expected_version)| {
                writes.register_stream(stream_id, expected_version)
            },
        )
        .and_then(|writes| {
            events
                .into_iter()
                .try_fold(writes, |writes, event| writes.append(event))
        })
        .map_err(CommandError::EventStoreError)?;
    Ok((writes, refusal))
}

impl RetryPolicy {
    fn retry_delay(&self, attempt: u32) -> DelayMilliseconds {
        match self.backoff_strategy {
            BackoffStrategy::Fixed { delay_ms } => delay_ms,
            BackoffStrategy::Exponential { base_ms } => {
                let delay = base_ms
                    .into_inner()
                    .saturating_mul(2_u64.saturating_pow(attempt));
                let jitter = calculate_jitter_factor(rand::random());
                DelayMilliseconds::new(apply_jitter(delay, jitter)).min(self.max_delay)
            }
        }
    }
}

/// Executes a command: reads its streams, folds them into command state, lets
/// the command decide, and appends the events it returns in one atomic write.
///
/// `store` is any [`eventcore_types::EventStore`], passed by
/// value or by reference; `execute(&store, ...)` is the usual call because a
/// reference to a store is itself a store. The command is consumed. `policy`
/// decides what happens on a version conflict, and [`RetryPolicy::new`] gives
/// the defaults.
///
/// # One attempt
///
/// An attempt is one pass from reading to appending:
///
/// 1. **Start.** The streams from
///    [`CommandStreams::stream_declarations`] are queued in declaration
///    order, and state starts as `State::default()`.
/// 2. **Read and fold.** The stream at the front of the queue is read from
///    its first event to its last, and each event is passed to
///    [`CommandLogic::apply`] as it arrives. A stream that has never been
///    written to reads as empty. The number of events folded becomes the
///    version the stream is expected to still have at the append.
/// 3. **Discover.** If [`CommandLogic::stream_resolver`] returns a resolver,
///    it is called with the state so far, and any stream it names that is
///    not already known joins the back of the queue. Steps 2 and 3 repeat
///    until the queue is empty. [`RetryPolicy::max_streams`] bounds the
///    distinct streams per attempt, including declarations and discoveries
///    during snapshot catch-up. The default is 1,024.
/// 4. **Decide.** [`CommandLogic::handle`] receives the final state. An
///    error after reading just one stream is returned immediately. After
///    reading multiple distinct streams, `execute` holds the error until
///    the store validates all their versions with an empty append.
/// 5. **Validate and append.** Every stream read in this attempt is registered with its
///    expected version, whether or not an event is written to it. Each
///    returned event is routed to the stream named by [`Event::stream_id`],
///    and the whole write goes to the store in one call. The store stores
///    every event if every registered stream still has its expected version,
///    and otherwise stores nothing and reports a version conflict.
///
/// The fold order is stream by stream in queue order, oldest event first
/// within a stream. It is not the order in which the events were recorded
/// across streams, so write `apply` so that the order of streams does not
/// matter.
///
/// # Retries
///
/// A version conflict at step 5 is the only failure `execute` retries. It
/// waits for the delay the policy's [`BackoffStrategy`] gives and then runs a
/// complete new attempt: the queue is rebuilt, state starts again from the
/// default, every stream is read again in full, and `handle` decides again
/// against the history that won the race. The second decision may differ from
/// the first, and a refusal on a later attempt is returned as a refusal.
///
/// Because `apply` and `handle` can run once per attempt, they must compute
/// only from their arguments and the command's fields. Code in them that
/// sends a message or reads a clock does so once per attempt.
///
/// When the attempt that uses the policy's last retry also conflicts,
/// `execute` returns [`CommandError::ConcurrencyError`].
///
/// # What a result means
///
/// `Ok` after a write means the state `handle` decided on was the state of
/// every stream the attempt read at the moment of the append. The returned
/// [`ExecutionResponse`] reports only the number of attempts.
///
/// A successful no-op and a multi-stream refusal record no events, but
/// their reads must agree at the same instant. If validation succeeds,
/// `execute` returns the original decision, including any typed error. A
/// conflict discards it and follows the same retry policy as a write. A
/// different validation failure returns the store error instead. Streams
/// can change again immediately after the check.
///
/// `execute` has no timeout and no cancellation signal. Dropping its future
/// during the append leaves the outcome unknown to the caller: the events may
/// or may not have been stored.
///
/// # Command-state snapshots
///
/// If [`CommandLogic::command_state_snapshot_id`] returns an ID, steps 1 to 3
/// are replaced by a shorter reconstruction. `execute` loads the snapshot
/// stored under the ID, restores the state with
/// [`CommandLogic::deserialize_command_state_snapshot`], and reads only the
/// events after the versions the snapshot recorded. Without a usable
/// snapshot it replays in full, as above. It saves a new snapshot before
/// calling `handle` when a full replay folded at least
/// [`COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD`] events, or when an existing
/// snapshot was behind. The state and the expected versions are the same as
/// a full replay would give, and the decision, append and retries are
/// unchanged.
///
/// If the saved state or any checkpoint cannot be decoded, or its replay
/// order or version vector is inconsistent, `execute` warns with `snapshot_id`
/// and replays from scratch. The full replay threshold applies. Store access,
/// event decoding and serialization errors still fail the command.
///
/// # Errors
///
/// | Error | Cause | Retried |
/// | --- | --- | --- |
/// | An error from `handle`, normally [`CommandError::BusinessRuleViolation`] | The command refused. No events were written | Only on a conflict validating a multi-stream decision |
/// | [`CommandError::ConcurrencyError`]`(n)` | Every permitted attempt ended in a version conflict. `n` is the policy's `max_retries`. Nothing was written | It is the result of retrying |
/// | [`CommandError::EventStoreError`] holding `StoreFailure` | The store could not complete a read, the append, or a snapshot load or save. After a failed append the outcome is unknown if the failure hit the commit itself | No |
/// | [`CommandError::EventStoreError`] holding `DeserializationFailed` | A stored event in a stream the command read could not be decoded as the command's event type | No |
/// | [`CommandError::EventStoreError`] holding `SerializationFailed` | An event returned by `handle` could not be serialized to JSON | No |
/// | [`CommandError::EventStoreError`] holding `UndeclaredStream` | An event returned by `handle` names a stream the attempt did not read: one that is neither declared nor discovered | No |
/// | [`CommandError::ValidationError`] | The distinct stream limit was exceeded (names the limit and first excess ID), or snapshot serialization failed | No |
///
/// The inner values are variants of
/// [`eventcore_types::EventStoreError`]. Its
/// `VersionConflict` variant never reaches the caller, because `execute`
/// turns conflicts into retries and finally into `ConcurrencyError`.
///
/// # Observability
///
/// `execute` runs inside a `tracing` span named `execute`, which has no
/// fields. It emits an INFO event when the append commits, a WARN event
/// before each retry with the fields `attempt`, `delay_ms` and `streams`, and
/// an ERROR event with `max_retries` and `streams` and no message when
/// retries run out
/// ([#93](https://github.com/jwilger/eventcore/issues/93)). A refusal or a
/// store failure emits nothing. A command that uses snapshots emits the span
/// and the cache warnings described above, but none of the retry or success events
/// ([#63](https://github.com/jwilger/eventcore/issues/63)). For metrics,
/// install a [`MetricsHook`].
///
/// # Examples
///
/// ```
/// use eventcore::{CommandError, RetryPolicy, StreamId, execute};
/// use eventcore_memory::InMemoryEventStore;
/// # use eventcore::{Command, CommandLogic, Event, NewEvents, require};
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
/// # /// Records that the library owns a copy. A copy can be acquired once.
/// # #[derive(Command)]
/// # struct AcquireCopy {
/// #     #[stream]
/// #     copy: StreamId,
/// #     title: String,
/// # }
/// #
/// # impl CommandLogic for AcquireCopy {
/// #     type Event = CopyAcquired;
/// #     type State = bool;
/// #
/// #     fn apply(&self, _already_acquired: bool, _event: &CopyAcquired) -> bool {
/// #         true
/// #     }
/// #
/// #     fn handle(&self, already_acquired: bool) -> Result<NewEvents<CopyAcquired>, CommandError> {
/// #         require!(!already_acquired, "this copy is already in the library");
/// #         Ok(vec![CopyAcquired {
/// #             copy: self.copy.clone(),
/// #             title: self.title.clone(),
/// #         }]
/// #         .into())
/// #     }
/// # }
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), CommandError> {
/// let store = InMemoryEventStore::new();
/// let acquire = || AcquireCopy {
///     copy: StreamId::try_new("copy-7").expect("valid stream id"),
///     title: "Dune".to_owned(),
/// };
///
/// // The copy's stream is empty, so the command is accepted.
/// let response = execute(&store, acquire(), RetryPolicy::new()).await?;
/// assert_eq!(response.attempts(), 1);
///
/// // The second execution reads the first one's event and is refused.
/// match execute(&store, acquire(), RetryPolicy::new()).await {
///     Ok(_) => panic!("a copy can be acquired once"),
///     Err(CommandError::BusinessRuleViolation(rule)) => {
///         assert_eq!(rule.to_string(), "this copy is already in the library");
///     }
///     Err(CommandError::ConcurrencyError(retries)) => {
///         panic!("still conflicting after {retries} retries");
///     }
///     Err(other) => return Err(other),
/// }
/// # Ok(())
/// # }
/// ```
///
/// The guide chapters [How a command executes] and
/// [Concurrency and retries] cover the same ground at length.
///
/// [How a command executes]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/command-execution.md
/// [Concurrency and retries]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/concurrency.md
#[tracing::instrument(name = "execute", skip_all, fields())]
pub async fn execute<C, S>(
    store: S,
    command: C,
    policy: RetryPolicy,
) -> Result<ExecutionResponse, CommandError>
where
    C: CommandLogic,
    S: EventStore,
{
    if let Some(snapshot_id) = command.command_state_snapshot_id() {
        return execute_with_snapshot(&store, &command, policy, snapshot_id).await;
    }

    use effects::{StoreEffect, StoreEffectResult};
    use execute_pipeline::{ExecutePipeline, PipelineOutcome, PipelineStep};

    let mut pipeline = ExecutePipeline::new(command, policy);
    let mut step = pipeline.step();

    loop {
        match step {
            PipelineStep::Done(PipelineOutcome::Success(response)) => return Ok(response),
            PipelineStep::Done(PipelineOutcome::Error(err)) => return Err(err),
            PipelineStep::WaitForResult => {
                // The pipeline folded a streamed event and is ready for the
                // next item; the surrounding `ReadStream` arm owns the pump
                // loop, so reaching this arm at top level is a logic error.
                unreachable!("WaitForResult is consumed inside the ReadStream pump loop")
            }
            PipelineStep::Yield(StoreEffect::ReadStream { stream_id }) => {
                // Open the stream, then push events into the pipeline one at a
                // time so the fold happens incrementally. The whole stream is
                // never collected into a Vec here — that is the point of #364.
                step = pump_stream_reads::<C, S>(&store, &mut pipeline, stream_id).await;
            }
            PipelineStep::Yield(StoreEffect::AppendEvents { writes }) => {
                let result = store.append_events(writes).await;
                step = pipeline.resume(StoreEffectResult::EventsAppended(result));
            }
            PipelineStep::Yield(StoreEffect::Sleep { duration }) => {
                tokio::time::sleep(duration).await;
                step = pipeline.resume(StoreEffectResult::Slept);
            }
        }
    }
}

/// Runs the attempt loop for a command that returned a snapshot ID.
async fn execute_with_snapshot<C, S>(
    store: &S,
    command: &C,
    policy: RetryPolicy,
    snapshot_id: CommandStateSnapshotId,
) -> Result<ExecutionResponse, CommandError>
where
    C: CommandLogic,
    S: EventStore,
{
    let mut attempt = 0;

    loop {
        let streams = StreamQueue::new(&command.stream_declarations(), policy.max_streams)?;
        let stored_snapshot = store
            .load_command_state_snapshot(snapshot_id.clone())
            .await
            .map_err(CommandError::EventStoreError)?;

        let (state, expected_versions, snapshot_to_persist) =
            reconstruct_command_snapshot(store, command, &streams, &snapshot_id, stored_snapshot)
                .await?;

        if let Some(snapshot) = snapshot_to_persist {
            store
                .save_command_state_snapshot(snapshot_id.clone(), snapshot)
                .await
                .map_err(CommandError::EventStoreError)?;
        }

        let (writes, refusal) = prepare_decision(command.handle(state), expected_versions)?;

        match store.append_events(writes).await {
            Ok(_) => {
                if let Some(error) = refusal {
                    return Err(error);
                }
                return Ok(ExecutionResponse::after_retries(attempt));
            }
            Err(EventStoreError::VersionConflict { .. }) if attempt < policy.max_retries.into() => {
                let delay_ms = policy.retry_delay(attempt);
                let attempt_number = attempt + 1;
                let attempt_number_domain = AttemptNumber::new(
                    NonZeroU32::new(attempt_number).expect("attempt number is non-zero"),
                );
                if let Some(hook) = &policy.metrics_hook {
                    hook.on_retry_attempt(&RetryContext {
                        streams: streams.pending.iter().cloned().collect(),
                        attempt: attempt_number_domain,
                        delay_ms,
                    });
                }
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms.into())).await;
            }
            Err(EventStoreError::VersionConflict { .. }) => {
                return Err(CommandError::ConcurrencyError(policy.max_retries.into()));
            }
            Err(error) => return Err(CommandError::EventStoreError(error)),
        }
    }
}

/// Reconstructs command state from a stored snapshot or a full replay, and
/// returns a snapshot to save when a full replay reached the threshold or the
/// stored snapshot was behind.
///
/// A replay checkpoint holds the state after one completed stream. If an
/// earlier stream has new events, every later stream is replayed in full, so
/// the fold keeps the executor's discovery and replay order and is never
/// treated as commutative.
async fn reconstruct_command_snapshot<C, S>(
    store: &S,
    command: &C,
    streams: &StreamQueue,
    snapshot_id: &CommandStateSnapshotId,
    stored_snapshot: Option<CommandStateSnapshot>,
) -> Result<
    (
        C::State,
        HashMap<StreamId, StreamVersion>,
        Option<CommandStateSnapshot>,
    ),
    CommandError,
>
where
    C: CommandLogic,
    S: EventStore,
{
    let restored = stored_snapshot.and_then(|snapshot| {
        let restored = restore_snapshot(command, streams.clone(), snapshot);
        if restored.is_none() {
            tracing::warn!(%snapshot_id, "ignoring unusable command-state snapshot; replaying from events");
        }
        restored
    });
    if let Some(RestoredSnapshot {
        snapshot,
        states,
        final_state,
    }) = restored
    {
        let mut replay = ReplayProgress::new(streams.clone());
        for (checkpoint, state) in snapshot.replay_checkpoints.into_iter().zip(states) {
            let stream_id = &checkpoint.stream_id;
            let _ = replay.streams.pending.pop_front();
            let base_version = checkpoint.stream_versions[stream_id];
            let (state, tail_count) =
                apply_command_stream(store, command, state, stream_id.clone(), Some(base_version))
                    .await?;

            replay.streams.discover(command, &state)?;
            if tail_count == 0 {
                replay.checkpoints.push(checkpoint);
                continue;
            }

            replay.expected_versions = checkpoint.stream_versions;
            let _ = replay.expected_versions.insert(
                stream_id.clone(),
                StreamVersion::new(base_version.into_inner() + tail_count),
            );
            replay.checkpoints.push(CommandStateReplayCheckpoint {
                stream_id: stream_id.clone(),
                state: command.serialize_command_state_snapshot(&state)?,
                stream_versions: replay.expected_versions.clone(),
            });
            replay.state = state;

            let ReplayProgress {
                state,
                expected_versions,
                checkpoints,
                ..
            } = replay_remaining_streams(store, command, replay).await?;

            let replacement = CommandStateSnapshot::new(
                command.serialize_command_state_snapshot(&state)?,
                expected_versions.clone(),
            )
            .with_replay_checkpoints(checkpoints);
            return Ok((state, expected_versions, Some(replacement)));
        }

        return Ok((final_state, snapshot.stream_versions, None));
    }

    let ReplayProgress {
        state,
        expected_versions,
        checkpoints,
        ..
    } = replay_remaining_streams(store, command, ReplayProgress::new(streams.clone())).await?;

    let replayed_events: usize = expected_versions
        .values()
        .map(|version| version.into_inner())
        .sum();
    let snapshot = if replayed_events >= COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD {
        Some(
            CommandStateSnapshot::new(
                command.serialize_command_state_snapshot(&state)?,
                expected_versions.clone(),
            )
            .with_replay_checkpoints(checkpoints),
        )
    } else {
        None
    };
    Ok((state, expected_versions, snapshot))
}

struct RestoredSnapshot<State> {
    snapshot: CommandStateSnapshot,
    states: Vec<State>,
    final_state: State,
}

// Decode the whole cache before reading any tails. Only cache interpretation
// can fall back; a failed read or serialization must reach the caller.
fn restore_snapshot<C: CommandLogic>(
    command: &C,
    mut streams: StreamQueue,
    mut snapshot: CommandStateSnapshot,
) -> Option<RestoredSnapshot<C::State>> {
    if snapshot.stream_versions.len() > streams.limit
        || snapshot.stream_versions.len() != snapshot.replay_checkpoints.len()
    {
        return None;
    }
    let final_state = command
        .deserialize_command_state_snapshot(snapshot.state.take())
        .ok()?;
    let mut prefix = HashMap::new();
    let mut states = Vec::with_capacity(snapshot.replay_checkpoints.len());
    for checkpoint in &snapshot.replay_checkpoints {
        let stream_id = streams.pending.pop_front()?;
        let version = *snapshot.stream_versions.get(&stream_id)?;
        if stream_id != checkpoint.stream_id
            || prefix.insert(stream_id, version).is_some()
            || checkpoint.stream_versions != prefix
        {
            return None;
        }
        let state = command
            .deserialize_command_state_snapshot(checkpoint.state.clone())
            .ok()?;
        // A stale cache may require more streams than live history. Only
        // reject the command if reconstruction from events also exceeds the limit.
        streams.discover(command, &state).ok()?;
        states.push(state);
    }
    streams.pending.is_empty().then_some(RestoredSnapshot {
        snapshot,
        states,
        final_state,
    })
}

struct ReplayProgress<State> {
    state: State,
    streams: StreamQueue,
    expected_versions: HashMap<StreamId, StreamVersion>,
    checkpoints: Vec<CommandStateReplayCheckpoint>,
}

impl<State: Default> ReplayProgress<State> {
    fn new(streams: StreamQueue) -> Self {
        Self {
            state: State::default(),
            streams,
            expected_versions: HashMap::new(),
            checkpoints: Vec::new(),
        }
    }
}

/// A stream stays scheduled after being read, so cycles cost no extra budget.
#[derive(Clone)]
struct StreamQueue {
    pending: VecDeque<StreamId>,
    scheduled: HashSet<StreamId>,
    limit: usize,
}

impl StreamQueue {
    fn new(declared: &StreamDeclarations, limit: usize) -> Result<Self, CommandError> {
        let mut streams = Self {
            pending: VecDeque::new(),
            scheduled: HashSet::new(),
            limit,
        };
        streams.enqueue(declared.iter().cloned())?;
        Ok(streams)
    }

    fn enqueue(&mut self, ids: impl Iterator<Item = StreamId>) -> Result<(), CommandError> {
        for id in ids {
            if self.scheduled.insert(id.clone()) {
                if self.scheduled.len() > self.limit {
                    return Err(CommandError::ValidationError(format!(
                        "command stream limit of {} exceeded by stream {id}",
                        self.limit
                    )));
                }
                self.pending.push_back(id);
            }
        }
        Ok(())
    }

    fn discover<C: CommandLogic>(
        &mut self,
        command: &C,
        state: &C::State,
    ) -> Result<(), CommandError> {
        if let Some(resolver) = command.stream_resolver() {
            self.enqueue(resolver.discover_related_streams(state).into_iter())?;
        }
        Ok(())
    }
}

async fn replay_remaining_streams<C, S>(
    store: &S,
    command: &C,
    mut replay: ReplayProgress<C::State>,
) -> Result<ReplayProgress<C::State>, CommandError>
where
    C: CommandLogic,
    S: EventStore,
{
    while let Some(stream_id) = replay.streams.pending.pop_front() {
        let (next_state, count) =
            apply_command_stream(store, command, replay.state, stream_id.clone(), None).await?;
        replay.state = next_state;
        let _ = replay
            .expected_versions
            .insert(stream_id.clone(), StreamVersion::new(count));
        replay.checkpoints.push(CommandStateReplayCheckpoint {
            stream_id: stream_id.clone(),
            state: command.serialize_command_state_snapshot(&replay.state)?,
            stream_versions: replay.expected_versions.clone(),
        });
        replay.streams.discover(command, &replay.state)?;
    }
    Ok(replay)
}

async fn apply_command_stream<C, S>(
    store: &S,
    command: &C,
    mut state: C::State,
    stream_id: StreamId,
    after: Option<StreamVersion>,
) -> Result<(C::State, usize), CommandError>
where
    C: CommandLogic,
    S: EventStore,
{
    use futures::StreamExt;

    let mut events = match after {
        Some(version) => {
            store
                .read_stream_after::<C::Event>(stream_id, version)
                .await
        }
        None => store.read_stream::<C::Event>(stream_id).await,
    }
    .map_err(CommandError::EventStoreError)?;
    let mut count = 0;
    while let Some(event) = events.next().await {
        state = command.apply(state, &event.map_err(CommandError::EventStoreError)?);
        count += 1;
    }
    Ok((state, count))
}

/// Opens a stream and pushes its events into the pipeline one at a time.
///
/// Each event is folded into the in-progress command state as it arrives, so
/// this function never collects the stream.
///
/// Returns the step the pipeline reaches once the stream ends, or a
/// `Done(Error)` step if opening the stream or decoding an event failed.
async fn pump_stream_reads<C, S>(
    store: &S,
    pipeline: &mut execute_pipeline::ExecutePipeline<C>,
    stream_id: StreamId,
) -> execute_pipeline::PipelineStep
where
    C: CommandLogic,
    S: EventStore,
{
    use effects::StoreEffectResult;
    use execute_pipeline::PipelineStep;
    use futures::StreamExt;

    let mut events = match store.read_stream::<C::Event>(stream_id).await {
        Ok(events) => events,
        Err(e) => return pipeline.resume(StoreEffectResult::StreamReadError(e)),
    };

    while let Some(item) = events.next().await {
        match item {
            Ok(event) => {
                let step = pipeline.resume(StoreEffectResult::StreamEvent(event));
                debug_assert!(matches!(step, PipelineStep::WaitForResult));
            }
            Err(e) => return pipeline.resume(StoreEffectResult::StreamReadError(e)),
        }
    }

    pipeline.resume(StoreEffectResult::StreamEnded)
}

#[cfg(test)]
#[path = "lib.test.rs"]
mod tests;
