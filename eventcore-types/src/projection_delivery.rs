//! The vocabulary of transactional projections: a [`ProjectionSource`] that
//! delivers stored events in commit order without loss, the
//! [`ProjectionSelection`] that says which events a projector wants, and the
//! [`PersistedEventEnvelope`] each event arrives in. Nothing here depends on a
//! storage system. The PostgreSQL implementation and the runner that uses it
//! live in `eventcore-postgres`.

use crate::{BatchSize, StreamId, StreamPattern, StreamPrefix, StreamVersion};
use serde_json::value::RawValue;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::future::Future;
use std::num::NonZeroU64;
use uuid::Uuid;

/// The error returned when an identity is empty or contains only whitespace.
///
/// [`DeliverySourceId`], [`ProjectorName`], [`ProjectionSelectionId`] and
/// [`EventTypeName`] share this error. Its message names the type that
/// rejected the value, for example `ProjectorName cannot be blank`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind} cannot be blank")]
pub struct DeliveryIdentityError {
    kind: &'static str,
}

impl DeliveryIdentityError {
    fn blank(kind: &'static str) -> Self {
        Self { kind }
    }
}

macro_rules! delivery_identity {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            /// Creates a value from `value` with leading and trailing
            /// whitespace removed.
            ///
            /// Nothing else is checked: any non-blank text of any length is
            /// accepted. The text is available again through `AsRef<str>` and
            /// `Display`.
            ///
            /// # Errors
            ///
            /// Returns [`DeliveryIdentityError`] when nothing is left after
            /// trimming.
            pub fn try_new(value: impl Into<String>) -> Result<Self, DeliveryIdentityError> {
                let value = value.into();
                let value = value.trim();

                if value.is_empty() {
                    return Err(DeliveryIdentityError::blank(stringify!($name)));
                }

                Ok(Self(value.to_owned()))
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Display for $name {
            fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

delivery_identity!(
    DeliverySourceId,
    "The name of one delivery sequence: the events of one event store in the order a \
     [`ProjectionSource`] delivers them.\n\n\
     The application chooses the name when it creates a source. A transactional runner stores it \
     with each projector's progress and refuses to continue from progress recorded under a \
     different name, because a [`DeliveryPosition`] means nothing outside the sequence that \
     issued it. Keep the name stable for as long as the sequence is the same, and choose a new \
     one when the events are moved or the sequence is rebuilt."
);
delivery_identity!(
    ProjectorName,
    "The identity of a transactional projector.\n\n\
     A transactional runner stores the projector's progress and takes its leadership lock under \
     this name, as the polling runner does with \
     [`Projector::name`](crate::Projector::name). Transactional runners using the same name \
     and progress table share progress. PostgreSQL legacy and transactional runners share \
     the leadership lock in the same destination database, but not progress."
);
delivery_identity!(
    ProjectionSelectionId,
    "The identity of a [`ProjectionSelection`].\n\n\
     A transactional runner stores it with each projector's progress and refuses to continue \
     from progress recorded under a different one. Give a selection a new identity whenever its \
     stream filter or event types change, because progress made under the old selection says \
     nothing about events only the new one selects."
);
delivery_identity!(
    EventTypeName,
    "An event type name as it is stored with each event: the value \
     [`Event::event_type_name`](crate::Event::event_type_name) returned when the event was \
     appended.\n\n\
     A [`ProjectionSelection`] lists the names it wants delivered, and a \
     [`PersistedEventEnvelope`] reports the name of the event it carries, which tells the \
     receiver what type to decode the payload into."
);

/// The place of an event in one [`ProjectionSource`]'s delivery sequence: a
/// positive integer.
///
/// Positions increase in delivery order and are unique within the sequence
/// named by a [`DeliverySourceId`]. They need not be consecutive, and a
/// position from one source means nothing to another. This is a different
/// type from [`StreamPosition`](crate::StreamPosition), which the polling
/// [`EventReader`](crate::EventReader) uses.
///
/// # Examples
///
/// ```
/// use eventcore_types::DeliveryPosition;
/// use std::num::NonZeroU64;
///
/// let first = DeliveryPosition::new(NonZeroU64::MIN);
/// let later = DeliveryPosition::new(NonZeroU64::new(42).expect("42 is not zero"));
/// assert!(first < later);
/// assert_eq!(later.get(), 42);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeliveryPosition(NonZeroU64);

impl DeliveryPosition {
    /// Wraps a value issued by a source.
    pub fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    /// Returns the position as an integer, which is never zero.
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

/// The identifier a store gave an event when it was appended: a UUID.
///
/// The identifier stays the same for the life of the event and is the same
/// from every source that delivers it, so it serves as a deduplication key
/// for effects outside the projection's transaction. A
/// [`DeliveryPosition`], by contrast, belongs to one delivery sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PersistedEventId(Uuid);

impl PersistedEventId {
    /// Wraps the UUID a store assigned to an event.
    pub fn new(value: Uuid) -> Self {
        Self(value)
    }

    /// Returns the UUID.
    pub fn get(self) -> Uuid {
        self.0
    }
}

/// Where a [`ProjectionSource::read_envelopes`] call stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryUpperBound {
    /// Return events up to and including this position.
    ///
    /// Pass a value obtained from [`ProjectionSource::high_watermark`] to
    /// drain a fixed range: an empty page then means that every selected
    /// event through the bound has been read.
    Inclusive(DeliveryPosition),
    /// Return events up to whatever the source has committed when it
    /// answers.
    Unbounded,
}

/// The streams a [`ProjectionSelection`] takes events from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionStreamFilter {
    /// Every stream.
    All,
    /// Streams whose ID starts with the prefix, compared exactly and with
    /// regard to case.
    Prefix(StreamPrefix),
    /// Streams whose whole ID matches the glob pattern, as
    /// [`StreamPattern::matches`] decides.
    Pattern(StreamPattern),
}

/// The reason [`ProjectionSelection::try_new`] rejected a list of event
/// types.
///
/// The enum is `#[non_exhaustive]`, so a `match` on it needs a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProjectionSelectionError {
    /// The list was empty. A selection must name at least one event type,
    /// since it would otherwise deliver nothing.
    #[error("projection selection must include at least one event type")]
    EmptyEventTypes,
    /// The list named this event type more than once.
    #[error("projection selection contains duplicate event type `{0}`")]
    DuplicateEventType(EventTypeName),
}

/// The events a transactional projector wants delivered: a stream filter and
/// a list of event type names, under an identity of their own.
///
/// A [`ProjectionSource`] delivers an event when its stream passes the
/// [`ProjectionStreamFilter`] and its stored type name is one of the listed
/// [`EventTypeName`]s. Unlike an [`EventFilter`](crate::EventFilter), a
/// selection can name several event types, and it never falls back to the
/// name of a Rust type.
///
/// The [`ProjectionSelectionId`] identifies this combination to the runner,
/// which stores it with the projector's progress.
///
/// # Examples
///
/// ```
/// use eventcore_types::{
///     EventTypeName, ProjectionSelection, ProjectionSelectionError, ProjectionSelectionId,
///     ProjectionStreamFilter, StreamPrefix,
/// };
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let selection = ProjectionSelection::try_new(
///     ProjectionSelectionId::try_new("catalog-v1")?,
///     ProjectionStreamFilter::Prefix(StreamPrefix::try_new("copy-")?),
///     vec![EventTypeName::try_new("LibraryEvent")?],
/// )?;
/// assert_eq!(selection.id().as_ref(), "catalog-v1");
/// assert_eq!(selection.event_types().len(), 1);
///
/// let no_types = ProjectionSelection::try_new(
///     ProjectionSelectionId::try_new("catalog-v1")?,
///     ProjectionStreamFilter::All,
///     Vec::new(),
/// );
/// assert_eq!(no_types, Err(ProjectionSelectionError::EmptyEventTypes));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionSelection {
    id: ProjectionSelectionId,
    stream_filter: ProjectionStreamFilter,
    event_types: Vec<EventTypeName>,
}

impl ProjectionSelection {
    /// Creates a selection from an identity, a stream filter and one or more
    /// distinct event type names.
    ///
    /// The order of `event_types` is kept and has no effect on what is
    /// delivered.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectionSelectionError::EmptyEventTypes`] when
    /// `event_types` is empty, and
    /// [`ProjectionSelectionError::DuplicateEventType`] naming the first type
    /// that appears twice.
    pub fn try_new(
        id: ProjectionSelectionId,
        stream_filter: ProjectionStreamFilter,
        event_types: Vec<EventTypeName>,
    ) -> Result<Self, ProjectionSelectionError> {
        if event_types.is_empty() {
            return Err(ProjectionSelectionError::EmptyEventTypes);
        }

        for (index, event_type) in event_types.iter().enumerate() {
            if event_types[..index].contains(event_type) {
                return Err(ProjectionSelectionError::DuplicateEventType(
                    event_type.clone(),
                ));
            }
        }

        Ok(Self {
            id,
            stream_filter,
            event_types,
        })
    }

    /// Returns the identity of this selection.
    pub fn id(&self) -> &ProjectionSelectionId {
        &self.id
    }

    /// Returns the streams this selection takes events from.
    pub fn stream_filter(&self) -> &ProjectionStreamFilter {
        &self.stream_filter
    }

    /// Returns the selected event type names, in the order given to
    /// [`try_new`](Self::try_new).
    pub fn event_types(&self) -> &[EventTypeName] {
        &self.event_types
    }
}

/// One stored event as a [`ProjectionSource`] delivers it: where it came
/// from, where it sits, and its JSON exactly as stored.
///
/// The envelope does not decode the event. The receiver looks at
/// [`event_type`](Self::event_type) and deserializes
/// [`payload`](Self::payload) into the matching application type, which lets
/// one projector consume several event types and lets a decoding failure be
/// reported instead of hidden. Sources construct envelopes, and application
/// code only reads them.
#[derive(Debug)]
pub struct PersistedEventEnvelope {
    source_id: DeliverySourceId,
    position: DeliveryPosition,
    event_id: PersistedEventId,
    stream_id: StreamId,
    stream_version: StreamVersion,
    event_type: EventTypeName,
    payload: Box<RawValue>,
    metadata: Box<RawValue>,
}

impl PersistedEventEnvelope {
    /// Assembles an envelope from the stored fields of one event.
    ///
    /// A source calls this for each row it delivers. `payload` and `metadata`
    /// should be the stored JSON text, unchanged.
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        source_id: DeliverySourceId,
        position: DeliveryPosition,
        event_id: PersistedEventId,
        stream_id: StreamId,
        stream_version: StreamVersion,
        event_type: EventTypeName,
        payload: Box<RawValue>,
        metadata: Box<RawValue>,
    ) -> Self {
        Self {
            source_id,
            position,
            event_id,
            stream_id,
            stream_version,
            event_type,
            payload,
            metadata,
        }
    }

    /// Returns the identity of the delivery sequence this envelope came from.
    pub fn source_id(&self) -> &DeliverySourceId {
        &self.source_id
    }

    /// Returns the event's position in that delivery sequence.
    pub fn position(&self) -> DeliveryPosition {
        self.position
    }

    /// Returns the identifier the store gave the event when it was appended.
    pub fn event_id(&self) -> PersistedEventId {
        self.event_id
    }

    /// Returns the ID of the stream the event belongs to.
    pub fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    /// Returns the event's version within its stream, counted from one.
    pub fn stream_version(&self) -> StreamVersion {
        self.stream_version
    }

    /// Returns the type name the event was stored under.
    pub fn event_type(&self) -> &EventTypeName {
        &self.event_type
    }

    /// Returns the event's stored JSON, unparsed.
    ///
    /// `payload().get()` is the text, and `serde_json::from_str` turns it
    /// into an application event.
    pub fn payload(&self) -> &RawValue {
        &self.payload
    }

    /// Returns the event's stored metadata as unparsed JSON.
    ///
    /// EventCore writes an empty JSON object as the metadata of every event
    /// and offers no way to set it.
    pub fn metadata(&self) -> &RawValue {
        &self.metadata
    }
}

/// Delivers the events of an event store in commit order, without loss, to a
/// transactional projection runner.
///
/// `ProjectionSource` is the stricter counterpart of
/// [`EventReader`](crate::EventReader). Both must account for every selected
/// row. The PostgreSQL reader can let an event appear behind a projector's
/// checkpoint ([#67](https://github.com/jwilger/eventcore/issues/67)).
/// A source must also prevent that gap, which allows a transactional runner to
/// promise that every selected event changes a read model exactly once. The
/// shipped implementation is `PostgresProjectionSource` in
/// `eventcore-postgres`, and the guide chapter
/// [Project transactionally in PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md)
/// shows it in use.
///
/// # What an implementation must guarantee
///
/// - **A stable sequence.** Every stored event has exactly one
///   [`DeliveryPosition`] in the sequence named by
///   [`source_id`](Self::source_id), and the position never changes.
/// - **Stream order is kept.** Two events of the same stream are delivered in
///   version order.
/// - **Only committed events are visible.**
/// - **Nothing arrives late.** Once
///   [`high_watermark`](Self::high_watermark) has returned a position, no
///   event may later become visible at or below it. A runner that has
///   drained the sequence through a high-water mark has therefore seen
///   everything up to it.
/// - **No silent loss.** A selected event that cannot be represented as a
///   [`PersistedEventEnvelope`] is an error, not an omission.
///
/// The transactional projection contract functions in
/// `eventcore_testing::projection_contract` exercise a source together with a
/// runner. `&T` implements the trait whenever `T` does.
pub trait ProjectionSource: Sync {
    /// The error returned when the delivery sequence cannot be read, or when
    /// a stored value cannot be represented in an envelope.
    type Error: Error + Send + Sync + 'static;

    /// Returns the name of the delivery sequence this source reads.
    ///
    /// The value must be the same on every run that reads the same sequence
    /// with the same positions, and must differ when the positions would
    /// mean something else, since progress recorded under one name is only
    /// valid for that sequence.
    fn source_id(&self) -> &DeliverySourceId;

    /// Returns the greatest committed position in the whole sequence, or
    /// `None` when the source holds no committed event.
    ///
    /// The result does not depend on any [`ProjectionSelection`]: it covers
    /// events of every stream and type. Once a position has been returned,
    /// every event at or below it must already be readable, and no event may
    /// be added at or below it afterwards.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the sequence cannot be read.
    fn high_watermark(
        &self,
    ) -> impl Future<Output = Result<Option<DeliveryPosition>, Self::Error>> + Send;

    /// Returns one page of the selected events, in strictly ascending
    /// position order.
    ///
    /// The page holds the events that `selection` selects, whose position is
    /// greater than `after` when that is set, and not greater than the bound
    /// of a [`DeliveryUpperBound::Inclusive`]. At most `limit` events are
    /// returned, taken from the low end of that range, and the selection is
    /// applied before the limit so that events it excludes do not use up the
    /// page. A `limit` of zero returns an empty page.
    ///
    /// With a positive `limit`, an empty page means that no selected event
    /// remains in the requested range. When `through` is a position that
    /// [`high_watermark`](Self::high_watermark) returned earlier, that answer
    /// is final: nothing can be added to the range later.
    ///
    /// Each envelope must carry the event's fields as they are stored. The
    /// source does not decode payloads, which is the receiver's job.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the sequence cannot be read, and also when
    /// a selected event has a stored field that an envelope cannot represent,
    /// such as a stream ID that is not a valid
    /// [`StreamId`]. Such an event must not be skipped.
    fn read_envelopes(
        &self,
        selection: &ProjectionSelection,
        after: Option<DeliveryPosition>,
        through: DeliveryUpperBound,
        limit: BatchSize,
    ) -> impl Future<Output = Result<Vec<PersistedEventEnvelope>, Self::Error>> + Send;
}

impl<T: ProjectionSource + ?Sized> ProjectionSource for &T {
    type Error = T::Error;

    fn source_id(&self) -> &DeliverySourceId {
        T::source_id(*self)
    }

    fn high_watermark(
        &self,
    ) -> impl Future<Output = Result<Option<DeliveryPosition>, Self::Error>> + Send {
        T::high_watermark(*self)
    }

    fn read_envelopes(
        &self,
        selection: &ProjectionSelection,
        after: Option<DeliveryPosition>,
        through: DeliveryUpperBound,
        limit: BatchSize,
    ) -> impl Future<Output = Result<Vec<PersistedEventEnvelope>, Self::Error>> + Send {
        T::read_envelopes(*self, selection, after, through, limit)
    }
}
