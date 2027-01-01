//! Test helpers for applications built on EventCore and for event store
//! backends.
//!
//! Application authors add this crate as a development dependency to write
//! Given/When/Then tests of a command ([`TestScenario`]), to read back what a
//! store holds ([`EventCollector`]), and to make a store misbehave on purpose
//! ([`DeterministicConflictStore`], [`ChaosEventStore`]). Backend authors use
//! it to hold their store to the behavior the shipped backends have
//! ([`backend_contract_tests!`]).
//!
//! ```toml
//! [dev-dependencies]
//! eventcore-testing = "3.1"
//! eventcore-memory = "3.1"
//! tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
//! ```
//!
//! These are the additions for tests. The example below also uses `eventcore`,
//! `serde` with its `derive` feature, and `thiserror`, which an application
//! built on EventCore already has among its dependencies.
//!
//! The crate has no feature flags.
//!
//! # Example
//!
//! The command below puts a copy of a book on a library's shelf and refuses to
//! do it twice. The first scenario specifies the refusal: given the fact that
//! the copy was acquired, when it is acquired again, then the command fails
//! with that rule and the store still holds one event. The second part runs the
//! same command through a store that reports two version conflicts, to show
//! that [`execute`](eventcore::execute) retries until the append is accepted.
//!
//! ```
//! use eventcore::{
//!     Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, execute,
//!     require,
//! };
//! use eventcore_memory::InMemoryEventStore;
//! use eventcore_testing::{DeterministicConflictStore, TestScenario};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
//! enum LibraryEvent {
//!     CopyAcquired { copy: StreamId, title: String },
//! }
//!
//! impl Event for LibraryEvent {
//!     fn stream_id(&self) -> &StreamId {
//!         match self {
//!             LibraryEvent::CopyAcquired { copy, .. } => copy,
//!         }
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "LibraryEvent"
//!     }
//! }
//!
//! #[derive(Debug, thiserror::Error)]
//! #[error("this copy is already in the library")]
//! struct CopyAlreadyAcquired;
//!
//! impl From<CopyAlreadyAcquired> for CommandError {
//!     fn from(error: CopyAlreadyAcquired) -> Self {
//!         CommandError::business_rule_violated(error)
//!     }
//! }
//!
//! #[derive(Command)]
//! struct AcquireCopy {
//!     #[stream]
//!     copy: StreamId,
//!     title: String,
//! }
//!
//! impl CommandLogic for AcquireCopy {
//!     type Event = LibraryEvent;
//!     type State = bool;
//!
//!     fn apply(&self, already_acquired: bool, event: &LibraryEvent) -> bool {
//!         already_acquired || matches!(event, LibraryEvent::CopyAcquired { .. })
//!     }
//!
//!     fn handle(&self, already_acquired: bool) -> Result<NewEvents<LibraryEvent>, CommandError> {
//!         require!(!already_acquired, CopyAlreadyAcquired);
//!         Ok(vec![LibraryEvent::CopyAcquired {
//!             copy: self.copy.clone(),
//!             title: self.title.clone(),
//!         }]
//!         .into())
//!     }
//! }
//!
//! # #[tokio::main]
//! # async fn main() {
//! let dune = StreamId::try_new("copy-7").expect("a valid stream ID");
//! let acquire = || AcquireCopy {
//!     copy: dune.clone(),
//!     title: "Dune".to_string(),
//! };
//! let acquired = LibraryEvent::CopyAcquired {
//!     copy: dune.clone(),
//!     title: "Dune".to_string(),
//! };
//!
//! // Given a copy that is already in the library, when it is acquired
//! // again, then the command is refused and nothing is recorded.
//! let _ = TestScenario::new()
//!     .given_events(dune.clone(), vec![acquired.clone()])
//!     .await
//!     .when(acquire())
//!     .await
//!     .failed_with(CopyAlreadyAcquired)
//!     .then_events(vec![acquired]);
//!
//! // Given a store whose first two appends report a version conflict, when
//! // the command runs, then its third attempt succeeds.
//! let store = DeterministicConflictStore::new(InMemoryEventStore::new(), 2);
//! let response = execute(&store, acquire(), RetryPolicy::new())
//!     .await
//!     .expect("the third attempt succeeds");
//! assert_eq!(response.attempts(), 3);
//! # }
//! ```
//!
//! # What is in the crate
//!
//! Every public item is re-exported from the crate root.
//!
//! | Module | Main items | Use it to |
//! | --- | --- | --- |
//! | [`scenario`] | [`TestScenario`], [`ScenarioResult`] | Specify one command as Given events, When command, Then events or refusal. |
//! | [`event_collector`] | [`EventCollector`] | Read the events of all streams through a projection. |
//! | [`deterministic`] | [`DeterministicConflictStore`] | Make the next *n* appends report a version conflict, to test retries and retry exhaustion. |
//! | [`chaos`] | [`ChaosEventStore`], [`ChaosConfig`], [`ChaosEventStoreExt`] | Fail stream reads and appends at random, to test what a command leaves behind when the store fails. |
//! | [`contract`] | [`backend_contract_tests!`] and the functions behind it | Check that a backend's `EventStore`, `EventReader`, `CheckpointStore` and `ProjectorCoordinator` behave as EventCore requires. |
//! | [`projection_contract`] | [`transactional_projection_contract`] and related functions | Check a runner that commits a projector's effect and its progress in one transaction. |
//!
//! # Limits to know before relying on a green test
//!
//! - The backend contract suite never runs two appends at the same time, so a
//!   store that checks versions and then writes without a lock passes it
//!   ([#108](https://github.com/jwilger/eventcore/issues/108)). The
//!   [`contract`] module lists what else it leaves untested.
//! - [`DeterministicConflictStore`] and [`ChaosEventStore`] do not forward the
//!   snapshot methods of `EventStore`, so a command that uses command-state
//!   snapshots runs without them when wrapped
//!   ([#92](https://github.com/jwilger/eventcore/issues/92)).
//! - Every [`EventCollector`] has the same projector name, so a second
//!   collector run against the same store receives only the events recorded
//!   since the first
//!   ([#65](https://github.com/jwilger/eventcore/issues/65)).
//! - [`TestScenario`] and [`EventCollector`] read through one batch-mode
//!   projection run, which delivers at most 1,000 events
//!   ([#56](https://github.com/jwilger/eventcore/issues/56)).
//!
//! # Guide
//!
//! - [Testing](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/tutorial/07-testing.md)
//!   introduces [`TestScenario`], [`EventCollector`] and
//!   [`DeterministicConflictStore`] and says which kind of test answers which
//!   question.
//! - [Test for conflicts and failures](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/testing-failures.md)
//!   covers forced conflicts, store failures and racing commands.
//! - [Write an event store backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/custom-backend.md)
//!   explains the obligations the contract suite checks.

pub mod chaos;
pub mod contract;
pub mod deterministic;
pub mod event_collector;
pub mod projection_contract;
pub mod scenario;

pub use chaos::*;
pub use contract::*;
pub use deterministic::*;
pub use event_collector::*;
pub use projection_contract::*;
pub use scenario::*;

#[cfg(test)]
#[path = "projection_contract.test.rs"]
mod projection_contract_tests;
