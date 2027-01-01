//! The shared vocabulary of EventCore: the types and traits that commands,
//! projectors and storage backends have in common.
//!
//! EventCore is a library for event sourcing in which one command can read
//! and write several streams atomically. Its pieces live in separate crates,
//! and this one holds what they all need to agree on. It contains no executor
//! and no storage.
//!
//! Application authors normally depend on the `eventcore` crate, which
//! re-exports the items used to write commands and projectors and adds
//! `execute`, `run_projection`, `#[derive(Command)]` and `require!`. Depend on
//! `eventcore-types` directly in two cases:
//!
//! - You are writing a backend. The traits a backend implements
//!   ([`EventStore`], [`EventReader`], [`CheckpointStore`],
//!   [`ProjectorCoordinator`]) are documented here as its specification, and a
//!   backend needs nothing from `eventcore`.
//! - You need a projection backend trait such as [`EventReader`] in a
//!   generic bound. For direct stream reads, error handling and projector
//!   configuration, `eventcore` re-exports the application vocabulary.
//!
//! The crate has no Cargo features.
//!
//! # Example
//!
//! An event type, a command over it, and by hand the steps that `execute`
//! performs with them: fold the history into state, decide, and build the
//! write a store would receive.
//!
//! ```
//! use eventcore_types::{
//!     CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations,
//!     StreamId, StreamVersion, StreamWrites,
//! };
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
//! enum LibraryEvent {
//!     MemberJoined { member: StreamId, name: String },
//! }
//!
//! impl Event for LibraryEvent {
//!     fn stream_id(&self) -> &StreamId {
//!         match self {
//!             LibraryEvent::MemberJoined { member, .. } => member,
//!         }
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "LibraryEvent"
//!     }
//! }
//!
//! struct JoinLibrary {
//!     member: StreamId,
//!     name: String,
//! }
//!
//! impl CommandStreams for JoinLibrary {
//!     fn stream_declarations(&self) -> StreamDeclarations {
//!         StreamDeclarations::single(self.member.clone())
//!     }
//! }
//!
//! impl CommandLogic for JoinLibrary {
//!     type Event = LibraryEvent;
//!     /// Whether the member has already joined.
//!     type State = bool;
//!
//!     fn apply(&self, joined: Self::State, event: &Self::Event) -> Self::State {
//!         joined || matches!(event, LibraryEvent::MemberJoined { .. })
//!     }
//!
//!     fn handle(&self, joined: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
//!         if joined {
//!             return Err("already a member".into());
//!         }
//!         Ok(vec![LibraryEvent::MemberJoined {
//!             member: self.member.clone(),
//!             name: self.name.clone(),
//!         }]
//!         .into())
//!     }
//! }
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let member = StreamId::try_new("member-1001")?;
//! let command = JoinLibrary { member: member.clone(), name: "Ada".to_string() };
//!
//! // The member's stream is empty, so the state is the default and the
//! // expected version is 0.
//! let events: Vec<LibraryEvent> = command.handle(false)?.into();
//! let writes = events.iter().cloned().try_fold(
//!     StreamWrites::new().register_stream(member.clone(), StreamVersion::new(0))?,
//!     StreamWrites::append,
//! )?;
//! assert_eq!(writes.into_entries().len(), 1);
//!
//! // Once that event is in the stream, the same command is refused.
//! let joined = events.iter().fold(false, |state, event| command.apply(state, event));
//! let refused = command.handle(joined);
//! assert!(matches!(refused, Err(CommandError::BusinessRuleViolation(_))));
//! # Ok(())
//! # }
//! ```
//!
//! # What is in the crate
//!
//! | Area | Items |
//! | --- | --- |
//! | Writing commands | [`Event`], [`CommandLogic`], [`CommandStreams`], [`StreamDeclarations`], [`StreamResolver`], [`NewEvents`] |
//! | Command errors | [`CommandError`], [`BusinessRuleMessage`], [`StreamDeclarationsError`] |
//! | Streams | [`StreamId`], [`StreamVersion`], [`StreamPrefix`], [`StreamPattern`] |
//! | Event store contract | [`EventStore`], [`StreamWrites`], [`StreamWriteEntry`], [`EventStream`], [`collect_events`], [`EventStreamSlice`], [`EventStoreError`], [`Operation`] |
//! | Command-state snapshots | [`CommandStateSnapshotId`], [`CommandStateSnapshot`], [`CommandStateReplayCheckpoint`] |
//! | Writing projectors | [`Projector`], [`FailureContext`], [`FailureStrategy`], [`StreamPosition`], [`RetryCount`] |
//! | Projection backend contract | [`EventReader`], [`EventFilter`], [`EventPage`], [`BatchSize`], [`CheckpointStore`], [`ProjectorCoordinator`] |
//! | Configuration values | [`MaxRetries`], [`MaxRetryAttempts`], [`MaxConsecutiveFailures`], [`BackoffMultiplier`], [`DelayMilliseconds`], [`AttemptNumber`] |
//! | Transactional projections | [`ProjectionSource`], [`ProjectionSelection`], [`ProjectionStreamFilter`], [`PersistedEventEnvelope`], [`DeliveryPosition`], [`DeliveryUpperBound`], [`DeliverySourceId`], [`ProjectorName`], [`ProjectionSelectionId`], [`EventTypeName`], [`PersistedEventId`], [`DeliveryIdentityError`], [`ProjectionSelectionError`] |
//!
//! # Where to read more
//!
//! The [EventCore guide](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/SUMMARY.md)
//! teaches the library from first principles. For the items in this crate,
//! the most relevant chapters are
//! [Streams and consistency boundaries](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/streams.md),
//! [How a command executes](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/command-execution.md),
//! [Projections](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/projections.md),
//! [Errors](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/errors.md)
//! and, for backend authors,
//! [Write an event store backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/custom-backend.md).

mod command;
mod errors;
mod projection;
mod projection_delivery;
mod snapshot;
mod store;
mod validation;

#[cfg(test)]
#[path = "projection_delivery.test.rs"]
mod projection_delivery_tests;

pub use command::{
    CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations, StreamDeclarationsError,
    StreamResolver,
};
pub use errors::{BusinessRuleMessage, CommandError};
pub use projection::{
    AttemptNumber, BackoffMultiplier, BackoffMultiplierError, BatchSize, CheckpointStore,
    DecodeFailureStrategy, DelayMilliseconds, EventDecodeError, EventFilter, EventPage, EventRead,
    EventReader, FailureContext, FailureStrategy, MaxConsecutiveFailures, MaxRetries,
    MaxRetryAttempts, Projector, ProjectorCoordinator, RetryCount, StreamPosition,
};
pub use projection_delivery::{
    DeliveryIdentityError, DeliveryPosition, DeliverySourceId, DeliveryUpperBound, EventTypeName,
    PersistedEventEnvelope, PersistedEventId, ProjectionSelection, ProjectionSelectionError,
    ProjectionSelectionId, ProjectionSource, ProjectionStreamFilter, ProjectorName,
};
pub use snapshot::{
    CommandStateReplayCheckpoint, CommandStateSnapshot, CommandStateSnapshotId,
    CommandStateSnapshotIdError,
};
pub use store::{
    EventStore, EventStoreError, EventStream, EventStreamSlice, Operation, StreamId, StreamIdError,
    StreamPattern, StreamPatternError, StreamPrefix, StreamPrefixError, StreamVersion,
    StreamWriteEntry, StreamWrites, collect_events,
};
