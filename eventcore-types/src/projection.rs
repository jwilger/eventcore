//! The projection side of the vocabulary: the [`Projector`] an application
//! writes, the three traits a backend implements so that a runner can feed it
//! ([`EventReader`], [`CheckpointStore`], [`ProjectorCoordinator`]), and the
//! small value types their signatures and configuration use.

use crate::store::{StreamPattern, StreamPrefix};
use nutype::nutype;
use std::future::Future;
use uuid::Uuid;

/// What a projector is told about a failed [`Projector::apply`] call.
///
/// The runner builds one and passes it to [`Projector::on_error`], which
/// answers with a [`FailureStrategy`]. On [`FailureStrategy::Fatal`] or
/// exhausted retries, `run_projection` logs and returns the projector name,
/// position and `Debug` representation of the error. Keep secrets out of it.
#[derive(Debug)]
pub struct FailureContext<'a, E> {
    /// The error `apply` returned.
    pub error: &'a E,
    /// The position of the event that `apply` failed on.
    pub position: StreamPosition,
    /// How many times this event has already been retried: 0 on its first
    /// failure, 1 after the first retry failed, and so on.
    pub retry_count: RetryCount,
}

/// A projector's answer to a failed [`Projector::apply`] call: stop, skip the
/// event, or try it again.
///
/// [`Projector::on_error`] returns one of these each time `apply` fails. The
/// descriptions below are what `run_projection` in the `eventcore` crate does
/// with each answer. The guide section
/// [When `apply` fails](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/projections.md#when-apply-fails)
/// discusses how to choose.
///
/// # Examples
///
/// A projector that retries a busy database twice and skips events it can
/// never apply:
///
/// ```
/// use eventcore_types::{FailureContext, FailureStrategy, RetryCount, StreamPosition};
///
/// #[derive(Debug)]
/// enum CatalogError {
///     DatabaseBusy,
///     UnknownCopy,
///     SchemaMismatch,
/// }
///
/// fn on_error(ctx: FailureContext<'_, CatalogError>) -> FailureStrategy {
///     match ctx.error {
///         CatalogError::DatabaseBusy if ctx.retry_count < RetryCount::new(2) => {
///             FailureStrategy::Retry
///         }
///         CatalogError::UnknownCopy => FailureStrategy::Skip,
///         CatalogError::DatabaseBusy | CatalogError::SchemaMismatch => FailureStrategy::Fatal,
///     }
/// }
///
/// let position = StreamPosition::new(uuid::Uuid::now_v7());
/// let context = |error, retries| FailureContext {
///     error,
///     position,
///     retry_count: RetryCount::new(retries),
/// };
///
/// assert_eq!(on_error(context(&CatalogError::DatabaseBusy, 0)), FailureStrategy::Retry);
/// assert_eq!(on_error(context(&CatalogError::DatabaseBusy, 2)), FailureStrategy::Fatal);
/// assert_eq!(on_error(context(&CatalogError::UnknownCopy, 0)), FailureStrategy::Skip);
/// assert_eq!(on_error(context(&CatalogError::SchemaMismatch, 0)), FailureStrategy::Fatal);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureStrategy {
    /// End the run with an error.
    ///
    /// The runner does not save the failed event's position. Ordinary resume
    /// encounters it again. A replay that fails before saving any progress
    /// leaves the previous, possibly later checkpoint intact: restart that
    /// rebuild with `ProjectionConfig::from_beginning`. Choose this strategy
    /// when continuing would leave the read model wrong. The diagnostic
    /// includes the error and position.
    Fatal,

    /// Give up on this event and continue with the next.
    ///
    /// The runner logs a warning and saves the failed event's position as
    /// the checkpoint, so the event is never applied. Choose this only when
    /// the read model is still correct without the event.
    Skip,

    /// Wait, then call `apply` again with the same event.
    ///
    /// The runner waits according to its retry settings and consults
    /// `on_error` again after every failure, with
    /// [`FailureContext::retry_count`] one higher, so the projector can change
    /// its answer. Once the configured maximum number of retries has been
    /// made, another `Retry` ends the run with an error. No later event is
    /// processed while one is being retried, which suits faults that pass on
    /// their own and only postpones the decision for an event that can never
    /// be applied.
    Retry,
}

/// The place of an event in the order an [`EventReader`] delivers events
/// across all streams.
///
/// A position wraps a UUID and compares as one. A projector receives the
/// position of each event with the event, and a checkpoint is the position of
/// the last event a projector finished with. Treat the value as opaque: it is
/// meaningful only to the store that issued it, and it says nothing about
/// when the event happened or about order across different stores.
///
/// Backend authors create positions with `StreamPosition::new` and read the
/// UUID back with `into_inner`. The in-memory, SQLite and PostgreSQL backends
/// use the UUIDv7 they generate for each event at append time, and the
/// filesystem backend combines a clone-local sequence with a fingerprint of
/// the visible event IDs through that sequence. Rebuilding or changing the
/// history can change file positions. The PostgreSQL UUID is not a commit
/// frontier: a later commit can
/// have a smaller ID. See [`EventReader`] for the ordering contract.
///
/// A [`StreamVersion`](crate::StreamVersion), by contrast, places an event
/// within its own stream.
///
/// # Examples
///
/// ```
/// use eventcore_types::StreamPosition;
/// use uuid::Uuid;
///
/// let earlier = StreamPosition::new(Uuid::from_u128(1));
/// let later = StreamPosition::new(Uuid::from_u128(2));
/// assert!(earlier < later);
/// assert_eq!(later.into_inner(), Uuid::from_u128(2));
/// ```
#[nutype(derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, Into))]
pub struct StreamPosition(Uuid);

/// A selected row that could not be decoded into the requested event type.
///
/// The position identifies the row even when the event itself is unavailable.
/// The detail can contain data from the payload; treat it as application data.
#[derive(Debug, Clone, thiserror::Error)]
#[error("cannot decode {event_type} in stream {stream_id} at {position}: {detail}")]
pub struct EventDecodeError {
    /// Position a deliberate skip must checkpoint.
    pub position: StreamPosition,
    /// Stream the stored event belongs to.
    pub stream_id: crate::StreamId,
    /// Stored type name selected by the filter.
    pub event_type: String,
    /// Decoder diagnostic.
    pub detail: String,
}

impl EventDecodeError {
    /// Attaches a selected row's metadata to the result of decoding its JSON.
    /// A successful decode does not allocate diagnostic strings.
    ///
    /// # Errors
    ///
    /// A payload mismatch becomes an inner error. If even the failing row's
    /// stream ID is invalid, the outer error fails the poll instead.
    pub fn at_position<E>(
        position: StreamPosition,
        stream_id: &str,
        event_type: &str,
        decoded: serde_json::Result<E>,
    ) -> Result<EventRead<E>, crate::EventStoreError> {
        match decoded {
            Ok(event) => Ok(Ok((event, position))),
            Err(error) => Ok(Err(Self {
                position,
                stream_id: crate::StreamId::try_new(stream_id).map_err(|error| {
                    crate::EventStoreError::store_failure(crate::Operation::ReadEvents, error)
                })?,
                event_type: event_type.to_owned(),
                detail: error.to_string(),
            })),
        }
    }
}

impl From<EventDecodeError> for crate::EventStoreError {
    fn from(error: EventDecodeError) -> Self {
        Self::DeserializationFailed {
            detail: format!(
                "{} at {}: {}",
                error.event_type, error.position, error.detail
            ),
            stream_id: error.stream_id,
        }
    }
}

/// One selected row, including its position even on a decoding failure.
pub type EventRead<E> = Result<(E, StreamPosition), EventDecodeError>;

/// Whether to stop at an incompatible event or deliberately advance past it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeFailureStrategy {
    /// Stop the run with an error, leaving the event pending.
    Fatal,
    /// Warn and checkpoint this position without calling `apply`.
    Skip,
}

/// Turns events into updates of a read model, one event at a time.
///
/// An application implements `Projector` and hands the value to a runner,
/// normally `run_projection` in the `eventcore` crate. The runner takes the
/// leadership lock for the projector's [`name`](Self::name), loads the
/// checkpoint stored under that name, reads the events of type
/// [`Event`](Self::Event) after the checkpoint from every stream, and calls
/// [`apply`](Self::apply) for each in position order, saving the checkpoint
/// after every event.
///
/// Delivery is at least once only if the reader satisfies [`EventReader`]'s
/// ordering guarantees. The legacy PostgreSQL reader does not; use its
/// transactional runner instead. The checkpoint is saved separately from
/// whatever `apply` does, so an event can be applied again after a crash, and
/// `apply` should leave the read model unchanged when it sees an event a
/// second time.
///
/// `run_projection` requires more than the trait does: `Event` must implement
/// [`Event`](crate::Event) and `Clone`, `Context` must implement `Default`,
/// and `Error` must implement `Debug`. The runner takes the projector by
/// value, which is why the trait requires `Send + 'static` and why a read
/// model that the rest of the application queries is usually held behind a
/// shared handle, as below.
///
/// The guide chapter
/// [Projections](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/projections.md)
/// describes a run step by step, including the known defects that can leave a
/// read model incomplete.
///
/// # Examples
///
/// ```
/// use std::collections::HashMap;
/// use std::convert::Infallible;
/// use std::sync::{Arc, Mutex};
///
/// use eventcore_types::{Event, Projector, StreamId, StreamPosition};
/// # use serde::{Deserialize, Serialize};
///
/// # #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// # enum LibraryEvent {
/// #     CopyAcquired { copy: StreamId, title: String },
/// #     CopyLent { copy: StreamId, member: StreamId },
/// #     CopyReturned { copy: StreamId },
/// # }
/// #
/// # impl Event for LibraryEvent {
/// #     fn stream_id(&self) -> &StreamId {
/// #         match self {
/// #             LibraryEvent::CopyAcquired { copy, .. }
/// #             | LibraryEvent::CopyLent { copy, .. }
/// #             | LibraryEvent::CopyReturned { copy } => copy,
/// #         }
/// #     }
/// #
/// #     fn event_type_name() -> &'static str {
/// #         "LibraryEvent"
/// #     }
/// # }
/// #
/// /// Which copies are on the shelf, by stream.
/// type Shelf = Arc<Mutex<HashMap<StreamId, bool>>>;
///
/// struct ShelfProjector {
///     shelf: Shelf,
/// }
///
/// impl Projector for ShelfProjector {
///     type Event = LibraryEvent;
///     type Error = Infallible;
///     type Context = ();
///
///     fn apply(
///         &mut self,
///         event: Self::Event,
///         _position: StreamPosition,
///         _ctx: &mut Self::Context,
///     ) -> Result<(), Self::Error> {
///         let mut shelf = self.shelf.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
///         // Setting a value, unlike counting, gives the same result when an
///         // event is applied twice.
///         match event {
///             LibraryEvent::CopyAcquired { copy, .. } | LibraryEvent::CopyReturned { copy } => {
///                 shelf.insert(copy, true);
///             }
///             LibraryEvent::CopyLent { copy, .. } => {
///                 shelf.insert(copy, false);
///             }
///         }
///         Ok(())
///     }
///
///     fn name(&self) -> &str {
///         "shelf"
///     }
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let shelf = Shelf::default();
/// let mut projector = ShelfProjector { shelf: Arc::clone(&shelf) };
/// let copy = StreamId::try_new("copy-0042")?;
///
/// // A runner makes these calls, with positions issued by the store.
/// let position = StreamPosition::new(uuid::Uuid::now_v7());
/// let acquired = LibraryEvent::CopyAcquired { copy: copy.clone(), title: "Middlemarch".into() };
/// let lent = LibraryEvent::CopyLent {
///     copy: copy.clone(),
///     member: StreamId::try_new("member-1001")?,
/// };
/// projector.apply(acquired, position, &mut ())?;
/// projector.apply(lent, position, &mut ())?;
///
/// assert_eq!(shelf.lock().unwrap().get(&copy), Some(&false));
/// # Ok(())
/// # }
/// ```
pub trait Projector: Send + 'static {
    /// The event type this projector consumes.
    ///
    /// The runner selects events by this type's
    /// [`event_type_name`](crate::Event::event_type_name) and declared previous
    /// names, from every stream, and delivers every variant. The projector
    /// ignores those it has no use for.
    type Event;

    /// The error [`apply`](Self::apply) returns. Use
    /// [`Infallible`](std::convert::Infallible) when it cannot fail.
    type Error;

    /// Scratch space for one run.
    ///
    /// The runner creates a value with `Default::default()` when a run starts
    /// and passes it to every `apply` call. The caller neither supplies it nor
    /// gets it back, so most projectors use `()`.
    type Context;

    /// Updates the read model for one event.
    ///
    /// Events arrive one at a time in increasing `position`. Use it to
    /// identify retries within one delivery history, not as a permanent
    /// event ID. File positions can change after a checkout or rebuild.
    /// Suppress external effects during replay or deduplicate them with
    /// a stable identifier carried in the event.
    ///
    /// The method is synchronous and cannot await. A projector that must
    /// await, for example to write to a database through an async client,
    /// needs to hand the event to a task that owns the connection.
    ///
    /// # Errors
    ///
    /// Return an error when the event could not be applied. The runner then
    /// calls [`on_error`](Self::on_error) to learn what to do, and does not
    /// move the checkpoint past the event unless the answer is
    /// [`FailureStrategy::Skip`].
    fn apply(
        &mut self,
        event: Self::Event,
        position: StreamPosition,
        ctx: &mut Self::Context,
    ) -> Result<(), Self::Error>;

    /// Returns the projector's identity.
    ///
    /// The runner stores the checkpoint under this name and takes the
    /// leadership lock under it. Two projectors with the same name on the
    /// same store share one checkpoint, whatever their types. Leadership is
    /// exclusive only while the lock remains valid. After session loss a
    /// successor can start before an in-flight callback finishes.
    /// To rebuild an empty model under the same name, run with
    /// `ProjectionConfig::from_beginning`. For a side-by-side rebuild,
    /// use a fresh name and a separate model. The old checkpoint stays
    /// under the old name.
    fn name(&self) -> &str;

    /// Decides what to do with an incompatible selected row. By default the
    /// run stops before advancing its checkpoint. Return [`DecodeFailureStrategy::Skip`]
    /// only if the read model remains correct without this event. This is
    /// separate from [`on_error`](Self::on_error) because `apply` never ran
    /// and there is no `Self::Error` or decoded event to retry.
    fn on_decode_error(&mut self, _error: &EventDecodeError) -> DecodeFailureStrategy {
        DecodeFailureStrategy::Fatal
    }

    /// Decides what the runner does after [`apply`](Self::apply) failed.
    ///
    /// The default returns [`FailureStrategy::Fatal`] for every error, which
    /// stops the run and never leaves a read model silently wrong. Override
    /// it to skip events that can be done without or to retry temporary
    /// faults. [`FailureStrategy`] describes each answer and shows an
    /// implementation.
    fn on_error(&mut self, _ctx: FailureContext<'_, Self::Error>) -> FailureStrategy {
        FailureStrategy::Fatal
    }
}

/// The maximum number of events in one page of an [`EventReader`] read.
///
/// Any `usize` is accepted. Zero is valid and asks for an empty page.
/// `run_projection` always asks for pages of 1,000.
///
/// # Examples
///
/// ```
/// use eventcore_types::BatchSize;
///
/// let page_size = BatchSize::new(100);
/// assert_eq!(page_size.into_inner(), 100);
/// ```
#[nutype(derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, Into))]
pub struct BatchSize(usize);

/// How many times a projection runner retries one event before it gives up.
///
/// This is the argument of `ProjectionConfig::event_retry_max_attempts` in
/// the `eventcore` crate, whose default is 3. The count is of retries, not of
/// calls to `apply`: with a value of 3 an event is applied at most four
/// times, and a projector that still answers [`FailureStrategy::Retry`] after
/// the fourth failure ends the run. With 0 the first `Retry` answer ends the
/// run. Any `u32` is accepted.
///
/// # Examples
///
/// ```
/// use eventcore_types::MaxRetryAttempts;
///
/// let no_retries = MaxRetryAttempts::new(0);
/// let patient = MaxRetryAttempts::new(10);
/// assert!(no_retries < patient);
/// ```
#[nutype(derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, Into))]
pub struct MaxRetryAttempts(u32);

/// The factor by which the wait between retries of one event grows.
///
/// This is the argument of `ProjectionConfig::event_retry_backoff_multiplier`
/// in the `eventcore` crate, whose default is 2.0. Each further retry of an
/// event waits this many times as long as the one before, up to the
/// configured maximum delay; `ProjectionConfig::event_retry_delay` gives the
/// formula. A multiplier of 1.0 keeps the wait constant.
///
/// `BackoffMultiplier::try_new` accepts only finite values of 1.0 or more
/// so the wait never shrinks.
///
/// # Examples
///
/// ```
/// use eventcore_types::BackoffMultiplier;
///
/// let doubling = BackoffMultiplier::try_new(2.0)?;
/// assert_eq!(doubling.into_inner(), 2.0);
///
/// assert!(BackoffMultiplier::try_new(1.0).is_ok());
/// assert!(BackoffMultiplier::try_new(0.5).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[nutype(
    validate(finite, greater_or_equal = 1.0),
    derive(Debug, Clone, Copy, PartialEq, PartialOrd, Display, Into)
)]
pub struct BackoffMultiplier(f64);

/// How many consecutive failures a runner tolerates per read or checkpoint save.
///
/// This is the argument of `ProjectionConfig::max_consecutive_poll_failures`
/// in the `eventcore` crate, whose default is 5. The runner retries a failed
/// read of a page after a pause, and ends the run on the failure after this
/// many consecutive ones: with 5, the sixth. A successful read resets the
/// count. The value wraps a `NonZeroU32`, so zero cannot be expressed.
///
/// # Examples
///
/// ```
/// use eventcore_types::MaxConsecutiveFailures;
/// use std::num::NonZeroU32;
///
/// let strict = MaxConsecutiveFailures::new(NonZeroU32::MIN);
/// let lenient = MaxConsecutiveFailures::new(NonZeroU32::new(10).expect("10 is not zero"));
/// assert!(strict < lenient);
/// assert_eq!(lenient.into_inner().get(), 10);
/// ```
#[nutype(derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, AsRef, Into
))]
pub struct MaxConsecutiveFailures(std::num::NonZeroU32);

/// How many times a command is retried after a version conflict.
///
/// The `eventcore` crate keeps the limit of its `RetryPolicy` in this type.
/// `RetryPolicy::max_retries` takes a plain `u32`, so application code has no
/// need to construct one. Zero means a command is attempted once and the
/// first conflict is reported.
///
/// # Examples
///
/// ```
/// use eventcore_types::MaxRetries;
///
/// assert_eq!(MaxRetries::new(4).into_inner(), 4);
/// ```
#[nutype(derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, Into))]
pub struct MaxRetries(u32);

/// A length of time in whole milliseconds.
///
/// The `eventcore` crate uses it for the delays of `BackoffStrategy` and
/// reports the delay before each retry in `RetryContext::delay_ms`. Any `u64`
/// is accepted.
///
/// # Examples
///
/// ```
/// use eventcore_types::DelayMilliseconds;
/// use std::time::Duration;
///
/// let delay = DelayMilliseconds::new(250);
/// assert_eq!(Duration::from_millis(delay.into_inner()), Duration::from_millis(250));
/// ```
#[nutype(derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, Into))]
pub struct DelayMilliseconds(u64);

/// The number of an attempt at executing a command, counted from one.
///
/// The `eventcore` crate reports it in `RetryContext::attempt`, where it is
/// the number of the attempt that has just ended in a version conflict: 1
/// before the first retry. The value wraps a `NonZeroU32`, so zero cannot be
/// expressed.
///
/// # Examples
///
/// ```
/// use eventcore_types::AttemptNumber;
/// use std::num::NonZeroU32;
///
/// let first = AttemptNumber::new(NonZeroU32::MIN);
/// assert_eq!(first.into_inner().get(), 1);
/// ```
#[nutype(derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, AsRef, Into
))]
pub struct AttemptNumber(std::num::NonZeroU32);

/// How many times a projection runner has already retried an event.
///
/// A runner reports it in [`FailureContext::retry_count`]. It is 0 when an
/// event fails for the first time and rises by one with each retry, so a
/// projector can compare it with a limit of its own.
///
/// # Examples
///
/// ```
/// use eventcore_types::RetryCount;
///
/// let first_failure = RetryCount::new(0);
/// assert!(first_failure < RetryCount::new(3));
/// ```
#[nutype(derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, Into))]
pub struct RetryCount(u32);

/// Which part of the delivery order an [`EventReader`] read returns: the
/// position to start after, and the maximum number of events.
///
/// Reading in pages keeps a reader from loading a whole store into memory.
/// Start with [`first`](Self::first), and continue with
/// [`next_from_results`](Self::next_from_results) until a page comes back
/// empty. A runner that resumes from a checkpoint starts with
/// [`after`](Self::after).
///
/// # Examples
///
/// ```
/// use eventcore_types::{BatchSize, EventPage, StreamPosition};
/// use uuid::Uuid;
///
/// let page = EventPage::first(BatchSize::new(100));
/// assert_eq!(page.after_position(), None);
///
/// // Pretend a reader returned two events for that page.
/// let last = StreamPosition::new(Uuid::from_u128(2));
/// let results = vec![("first event", StreamPosition::new(Uuid::from_u128(1))), ("second", last)];
///
/// let next = page.next_from_results(&results).expect("the page was not empty");
/// assert_eq!(next.after_position(), Some(last));
/// assert_eq!(next.limit(), BatchSize::new(100));
///
/// // An empty page yields no successor: the reader has caught up.
/// let nothing: Vec<(&str, StreamPosition)> = Vec::new();
/// assert_eq!(next.next_from_results(&nothing), None);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventPage {
    after_position: Option<StreamPosition>,
    limit: BatchSize,
}

impl EventPage {
    /// Creates a page that starts at the first event in the delivery order.
    pub fn first(limit: BatchSize) -> Self {
        Self {
            after_position: None,
            limit,
        }
    }

    /// Creates a page of the events positioned strictly after `position`.
    ///
    /// The event at `position` itself is excluded, which is what resuming
    /// from a checkpoint needs.
    pub fn after(position: StreamPosition, limit: BatchSize) -> Self {
        Self {
            after_position: Some(position),
            limit,
        }
    }

    /// Returns the page that follows `events`, or `None` when `events` is
    /// empty.
    ///
    /// The new page starts after the position of the last element and keeps
    /// this page's limit. `events` is expected to be the result of reading
    /// this page, in the order the reader returned it. With a positive page
    /// limit, an empty result means nothing more was available.
    pub fn next_from_results<E>(&self, events: &[(E, StreamPosition)]) -> Option<Self> {
        events.last().map(|(_, pos)| Self {
            after_position: Some(*pos),
            limit: self.limit,
        })
    }

    /// Returns a page that starts after `last_position` and keeps this page's
    /// limit.
    pub fn next(&self, last_position: StreamPosition) -> Self {
        Self {
            after_position: Some(last_position),
            limit: self.limit,
        }
    }

    /// Returns the exclusive lower bound of this page, or `None` for a page
    /// that starts at the first event.
    pub fn after_position(&self) -> Option<StreamPosition> {
        self.after_position
    }

    /// Returns the maximum number of events in this page.
    pub fn limit(&self) -> BatchSize {
        self.limit
    }
}

/// Which events an [`EventReader`] read selects: from which streams, and
/// stored under which event type name.
///
/// A filter has a stream criterion and an event type criterion. The stream
/// criterion is one of three, fixed by the constructor: every stream
/// ([`all`](Self::all)), streams whose ID starts with a literal prefix
/// ([`prefix`](Self::prefix)), or streams whose ID matches a glob pattern
/// ([`pattern`](Self::pattern)).
///
/// The event type criterion is always present. By default a read selects the
/// current and previous names of the type it deserializes into. An explicit
/// [`with_event_type`](Self::with_event_type) selects only that one name.
/// No filter therefore selects events of every type.
///
/// # Examples
///
/// ```
/// use eventcore_types::{EventFilter, StreamPattern, StreamPrefix};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let everything = EventFilter::all();
/// assert!(everything.stream_prefix().is_none() && everything.stream_pattern().is_none());
///
/// let members = EventFilter::prefix(StreamPrefix::try_new("member-")?);
/// assert_eq!(members.stream_prefix().map(AsRef::as_ref), Some("member-"));
///
/// let copies = EventFilter::pattern(StreamPattern::try_new("copy-00[0-9][0-9]")?)
///     .with_event_type("LibraryEvent".to_string());
/// assert_eq!(copies.event_type(), Some("LibraryEvent"));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct EventFilter {
    stream_prefix: Option<StreamPrefix>,
    stream_pattern: Option<StreamPattern>,
    event_type: Option<String>,
}

impl EventFilter {
    /// Creates a filter that selects events from every stream.
    ///
    /// The read still selects by event type, as the type-level documentation explains.
    pub fn all() -> Self {
        Self {
            stream_prefix: None,
            stream_pattern: None,
            event_type: None,
        }
    }

    /// Creates a filter that selects events from streams whose ID starts with
    /// `prefix`.
    ///
    /// [`StreamPrefix`] describes how the shipped backends compare.
    pub fn prefix(prefix: StreamPrefix) -> Self {
        Self {
            stream_prefix: Some(prefix),
            stream_pattern: None,
            event_type: None,
        }
    }

    /// Creates a filter that selects events from streams whose whole ID
    /// matches `pattern`.
    ///
    /// [`StreamPattern`] describes the glob syntax.
    pub fn pattern(pattern: StreamPattern) -> Self {
        Self {
            stream_prefix: None,
            stream_pattern: Some(pattern),
            event_type: None,
        }
    }

    /// Selects only `event_type` instead of the current and previous names of
    /// the type being read.
    ///
    /// The name is compared exactly with the value
    /// [`Event::event_type_name`](crate::Event::event_type_name) returned when
    /// each event was appended. Backends apply it before the page limit, so
    /// events of other types do not use up a page. A later call replaces the
    /// name set by an earlier one.
    pub fn with_event_type(mut self, event_type: String) -> Self {
        self.event_type = Some(event_type);
        self
    }

    /// Returns the prefix set by [`prefix`](Self::prefix), if this filter was
    /// built that way.
    pub fn stream_prefix(&self) -> Option<&StreamPrefix> {
        self.stream_prefix.as_ref()
    }

    /// Returns the pattern set by [`pattern`](Self::pattern), if this filter
    /// was built that way.
    pub fn stream_pattern(&self) -> Option<&StreamPattern> {
        self.stream_pattern.as_ref()
    }

    /// Returns the event type name set by
    /// [`with_event_type`](Self::with_event_type).
    ///
    /// `None` does not mean "every type": a backend then selects the events
    /// stored under the current and previous names of the type it is asked to read.
    pub fn event_type(&self) -> Option<&str> {
        self.event_type.as_deref()
    }

    /// Routing keys a backend must match before applying the page limit.
    ///
    /// An explicit name overrides both [`Event::event_type_name`](crate::Event::event_type_name)
    /// and [`Event::PREVIOUS_EVENT_TYPE_NAMES`](crate::Event::PREVIOUS_EVENT_TYPE_NAMES).
    /// Treat the result as a membership test: a repeated name never duplicates a row.
    pub fn event_type_names<E: crate::Event>(&self) -> Vec<&str> {
        if let Some(name) = self.event_type() {
            return vec![name];
        }
        let mut names = vec![E::event_type_name()];
        names.extend_from_slice(E::PREVIOUS_EVENT_TYPE_NAMES);
        names
    }
}

/// Reads events of one type from all streams, in one order, a page at a time.
///
/// A projection runner uses this trait to feed a projector: `run_projection`
/// in the `eventcore` crate repeatedly asks for the page after the
/// projector's checkpoint. A backend implements it next to
/// [`EventStore`](crate::EventStore), and all four shipped event stores do.
///
/// # What an implementation must guarantee
///
/// 1. **One total order.** Every stored event has a [`StreamPosition`] stable
///    within one delivery history. [`read_events`](Self::read_events) returns
///    events in ascending position. A filesystem checkout or index rebuild
///    can change that history. A file reader rejects a missing or mismatched
///    prefix and legacy sequence-only positions; rebuild the model and
///    checkpoint together. A matching prefix says nothing about updates
///    applied but not yet checkpointed.
/// 2. **Nothing appears behind a reader.** An event that becomes readable
///    later must have a greater position than every event that a read could
///    already have returned. A runner resumes strictly after its checkpoint
///    and never sees an event that turns up below it. The PostgreSQL backend
///    assigns positions before commit and breaks this rule with overlapping
///    appends to disjoint streams or, with clock skew, even sequential writes
///    to one stream. Its use with `run_projection`
///    is deprecated ([#67](https://github.com/jwilger/eventcore/issues/67)).
/// 3. **Append order within a store.** Events appended through one store
///    value are returned in the order they were appended, which keeps the
///    events of a stream in version order and the events of one command in
///    the order it emitted them. The filesystem backend orders events by
///    when a clone first read them in, so after a git merge its order can
///    differ from the order within a stream.
/// 4. **Selection before the limit.** The stream criterion, the event type
///    criterion and the lower bound of the page are applied first, and the
///    limit counts only events that passed them.
///
/// # Events that cannot be decoded
///
/// Never drop a selected event. [`read_events`](Self::read_events) fails the
/// page if any selected row cannot be decoded. The shipped backends also
/// implement [`read_event_results`](Self::read_event_results) to report each
/// such row at its own position. This lets the runner apply earlier events
/// and consult [`Projector::on_decode_error`] at the first bad row.
///
/// # Testing an implementation
///
/// The `backend_contract_tests!` macro in `eventcore-testing` checks ordering
/// across streams, resumption after a position, prefix and pattern filtering,
/// and the page limit. The guide chapter
/// [Write an event store backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/custom-backend.md)
/// walks through an implementation.
///
/// `&T` implements the trait whenever `T` does.
pub trait EventReader {
    /// A warning for `run_projection` to emit once when a run starts, if the
    /// reader is deprecated for checkpointed projections. Wrappers should
    /// forward their underlying reader's warning.
    const PROJECTION_DEPRECATION: Option<&'static str> = None;

    /// The error a failed read returns.
    ///
    /// `run_projection` requires it to implement `Display`. The shipped
    /// backends use [`EventStoreError`](crate::EventStoreError).
    type Error;

    /// Returns one page of events of type `E`, each with its position, in
    /// ascending position order.
    ///
    /// The page holds the events that satisfy all of the following, up to
    /// [`page.limit()`](EventPage::limit) of them, taken from the start of the
    /// order:
    ///
    /// - the position is greater than
    ///   [`page.after_position()`](EventPage::after_position), when that is
    ///   set;
    /// - the stream ID starts with
    ///   [`filter.stream_prefix()`](EventFilter::stream_prefix) or matches
    ///   [`filter.stream_pattern()`](EventFilter::stream_pattern), when one of
    ///   them is set;
    /// - the stored event type name is in
    ///   [`filter.event_type_names::<E>()`](EventFilter::event_type_names).
    ///   Use one order and one limit across all matching names.
    ///
    /// With a positive limit, an empty vector means no selected event lies
    /// after the lower bound. A limit of zero returns an empty vector.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when storage cannot be read or a selected event
    /// cannot be decoded. Shipped stores return
    /// [`DeserializationFailed`](crate::EventStoreError::DeserializationFailed)
    /// for the latter, with the stream, event type and position.
    ///
    /// # Examples
    ///
    /// Reading every event of a type, page by page:
    ///
    /// ```
    /// use eventcore_types::{BatchSize, Event, EventFilter, EventPage, EventReader};
    ///
    /// async fn read_all<E: Event, R: EventReader>(reader: &R) -> Result<Vec<E>, R::Error> {
    ///     let mut all = Vec::new();
    ///     let mut page = EventPage::first(BatchSize::new(500));
    ///     loop {
    ///         let events = reader.read_events::<E>(EventFilter::all(), page).await?;
    ///         let Some(next) = page.next_from_results(&events) else {
    ///             return Ok(all);
    ///         };
    ///         all.extend(events.into_iter().map(|(event, _position)| event));
    ///         page = next;
    ///     }
    /// }
    /// ```
    fn read_events<E: crate::Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> impl Future<Output = Result<Vec<(E, StreamPosition)>, Self::Error>> + Send;

    /// Reads the same selection as [`read_events`](Self::read_events), keeping
    /// each selected row in order, including individual decoding errors.
    ///
    /// The default wraps a successful page and propagates page errors. Override
    /// this in backends and forward it in wrappers to support per-row decisions.
    ///
    /// # Errors
    ///
    /// An outer error fails the poll, for example when a position is unreadable.
    /// An inner error goes to [`Projector::on_decode_error`].
    fn read_event_results<E: crate::Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> impl Future<Output = Result<Vec<EventRead<E>>, Self::Error>> + Send {
        let read = self.read_events(filter, page);
        async move { Ok(read.await?.into_iter().map(Ok).collect()) }
    }
}

/// Forwards to the referenced reader, so that `&reader` can be passed
/// wherever an [`EventReader`] is expected.
// cargo-mutants: skip (trivial forwarding impl)
impl<T: EventReader + Sync> EventReader for &T {
    const PROJECTION_DEPRECATION: Option<&'static str> = T::PROJECTION_DEPRECATION;

    type Error = T::Error;

    async fn read_events<E: crate::Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        (*self).read_events(filter, page).await
    }

    async fn read_event_results<E: crate::Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<EventRead<E>>, Self::Error> {
        (*self).read_event_results(filter, page).await
    }
}

/// Remembers, for each projector name, the position of the last event that
/// projector finished with.
///
/// By default `run_projection` loads the checkpoint and resumes strictly
/// after it. `ProjectionConfig::from_beginning` skips this load. Both modes
/// save a checkpoint after every applied or explicitly skipped event. A backend usually implements the trait on its event store, so
/// that checkpoints live with the events. The filesystem backend provides a
/// separate `FileCheckpointStore`.
///
/// # What an implementation must guarantee
///
/// - [`load`](Self::load) returns the position most recently saved under the
///   name, or `None` when nothing has been saved under it.
/// - [`save`](Self::save) replaces whatever was stored under the name,
///   whether the new position is greater or not.
/// - Names are independent: saving under one never changes another.
/// - A saved checkpoint is as durable as the store's events, since a
///   checkpoint that is lost makes a projector apply every event again. The
///   filesystem backend's `FileCheckpointStore` flushes both file and
///   directory by default, independently of the event store's flush policy.
///
/// Replay does not delete the old position: the first save replaces it,
/// even if the new position is earlier. If no save occurs, the previous
/// checkpoint remains. Before continuing, `run_projection` retries a
/// failed save at the same position up to the configured poll retry limit,
/// then stops with an error. Make repeated saves of a position idempotent.
/// The `backend_contract_tests!` macro in `eventcore-testing`
/// checks the first three guarantees, the second only for a save of a later
/// position.
///
/// # Examples
///
/// A checkpoint store that lives in process memory:
///
/// ```
/// use std::collections::HashMap;
/// use std::convert::Infallible;
/// use std::sync::Mutex;
///
/// use eventcore_types::{CheckpointStore, StreamPosition};
///
/// #[derive(Default)]
/// struct MemoryCheckpoints {
///     positions: Mutex<HashMap<String, StreamPosition>>,
/// }
///
/// impl CheckpointStore for MemoryCheckpoints {
///     type Error = Infallible;
///
///     async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
///         let positions = self.positions.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
///         Ok(positions.get(name).copied())
///     }
///
///     async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
///         let mut positions = self.positions.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
///         positions.insert(name.to_string(), position);
///         Ok(())
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Infallible> {
/// let checkpoints = MemoryCheckpoints::default();
/// assert_eq!(checkpoints.load("catalog").await?, None);
///
/// let position = StreamPosition::new(uuid::Uuid::now_v7());
/// checkpoints.save("catalog", position).await?;
/// assert_eq!(checkpoints.load("catalog").await?, Some(position));
/// assert_eq!(checkpoints.load("overdue-report").await?, None);
/// # Ok(())
/// # }
/// ```
pub trait CheckpointStore: Send + Sync {
    /// The error a failed load or save returns.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Returns the position last saved under `name`, or `None` when there is
    /// none.
    ///
    /// `name` is a [`Projector::name`]. A runner that receives `None` starts
    /// before the first event.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the checkpoint cannot be read.
    /// `run_projection` ends the run in that case.
    fn load(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Option<StreamPosition>, Self::Error>> + Send;

    /// Stores `position` under `name`, replacing any position stored there.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the checkpoint cannot be written. The
    /// previously stored position should then still be in place.
    fn save(
        &self,
        name: &str,
        position: StreamPosition,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Forwards to the referenced store, so that `&store` can be passed wherever
/// a [`CheckpointStore`] is expected.
// cargo-mutants: skip (trivial forwarding impl)
impl<T: CheckpointStore + Sync> CheckpointStore for &T {
    type Error = T::Error;

    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        (*self).load(name).await
    }

    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        (*self).save(name, position).await
    }
}

/// Grants leadership of a projector name to one runner at a time.
///
/// Events have to be applied in order by a single runner. Two runners working
/// under one name would interleave their updates and overwrite each other's
/// checkpoints. A runner therefore asks the coordinator for leadership of its
/// projector's name before it reads anything, and holds the returned guard
/// for as long as it runs.
///
/// # What an implementation must guarantee
///
/// - **Mutual exclusion.** While a guard for a name remains valid,
///   [`try_acquire`](Self::try_acquire) for that name fails. Different names
///   do not affect each other.
/// - **No waiting.** `try_acquire` answers at once whether or not the name is
///   free. `run_projection` calls it once and returns an error if it fails,
///   and the caller decides whether to exit, or to sleep and try again as a
///   standby.
/// - **Release.** After [`release`](Self::release) succeeds the name is
///   available again. Dropping the guard without awaiting release must
///   also relinquish leadership, but remote cleanup can take time.
/// - **Release on death.** If the holder's process dies without running
///   `Drop`, the storage must release the lock itself, as a database session
///   lock or an operating-system file lock does. A row that says "taken"
///   stays taken after a crash.
///
/// The exclusion should reach every runner that can see the same events. The
/// in-memory coordinators cover the runners sharing one value, which is all
/// that can share an in-memory store. File-backed SQLite stores use OS
/// advisory locks shared by processes on one machine opening the same
/// canonical database path. The standalone SQLite coordinator is local. The
/// PostgreSQL backend uses a session advisory lock that reaches every process
/// connected to the database, and the filesystem backend an operating-system
/// file lock that reaches every process on the same machine using the
/// directory, and no process on another machine. On PostgreSQL, await
/// `release` for immediate handoff: after cancellation, PostgreSQL has to
/// notice the session ended before another runner can acquire the name.
///
/// The `backend_contract_tests!` macro in `eventcore-testing` checks the
/// first three guarantees through a single coordinator value in one process.
///
/// # Examples
///
/// A coordinator for runners that share one value in one process:
///
/// ```
/// use std::collections::HashSet;
/// use std::sync::{Arc, Mutex};
///
/// use eventcore_types::ProjectorCoordinator;
///
/// #[derive(Debug, thiserror::Error)]
/// #[error("another runner leads projector {0:?}")]
/// struct AlreadyLed(String);
///
/// #[derive(Clone, Default)]
/// struct LocalCoordinator {
///     leaders: Arc<Mutex<HashSet<String>>>,
/// }
///
/// struct Leadership {
///     name: String,
///     leaders: Arc<Mutex<HashSet<String>>>,
/// }
///
/// impl Drop for Leadership {
///     fn drop(&mut self) {
///         let mut leaders = self.leaders.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
///         leaders.remove(&self.name);
///     }
/// }
///
/// impl ProjectorCoordinator for LocalCoordinator {
///     type Error = AlreadyLed;
///     type Guard = Leadership;
///
///     fn is_contention(_: &AlreadyLed) -> bool { true }
///
///     async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
///         let mut leaders = self.leaders.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
///         if !leaders.insert(subscription_name.to_string()) {
///             return Err(AlreadyLed(subscription_name.to_string()));
///         }
///         Ok(Leadership {
///             name: subscription_name.to_string(),
///             leaders: Arc::clone(&self.leaders),
///         })
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), AlreadyLed> {
/// let coordinator = LocalCoordinator::default();
///
/// let guard = coordinator.try_acquire("catalog").await?;
/// assert!(coordinator.try_acquire("catalog").await.is_err());
/// assert!(coordinator.try_acquire("overdue-report").await.is_ok());
///
/// drop(guard);
/// assert!(coordinator.try_acquire("catalog").await.is_ok());
/// # Ok(())
/// # }
/// ```
pub trait ProjectorCoordinator {
    /// The error [`try_acquire`](Self::try_acquire) returns.
    ///
    /// An implementation should let a caller tell "another runner holds the
    /// lock" from "the lock could not be requested", for example with two
    /// variants, since only the first is a normal outcome for a standby.
    /// Implement [`is_contention`](Self::is_contention) to identify the first.
    type Error: std::error::Error + Send + Sync + 'static;

    /// The proof of leadership, which ends leadership when it is dropped.
    ///
    /// It must be `Send` because a runner holds it across await points.
    type Guard: Send;

    /// Takes leadership of `subscription_name` if no other guard for that
    /// name exists.
    ///
    /// `subscription_name` is a [`Projector::name`]. The call must not wait
    /// for a current holder to finish.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when another holder has the name, and also when
    /// the request itself failed, for example because the database could not
    /// be reached. Nothing is held after an error.
    fn try_acquire(
        &self,
        subscription_name: &str,
    ) -> impl Future<Output = Result<Self::Guard, Self::Error>> + Send;

    /// Returns true only when another holder prevented acquisition. Unknown
    /// failures default to an operational error, never a healthy standby.
    fn is_contention(_error: &Self::Error) -> bool {
        false
    }

    /// Confirms that this guard is still valid. The runner calls this after
    /// each read, checkpoint operation and sleep, before processing its result.
    /// The default suits locks that cannot expire while the guard lives.
    /// Wrappers around session-based coordinators must forward this check.
    ///
    /// # Errors
    ///
    /// Return an error if leadership can no longer be confirmed. This ends the
    /// run without retrying. It cannot undo a projector's external effects.
    fn check_leadership(
        &self,
        _guard: &mut Self::Guard,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(Ok(()))
    }

    /// Writes progress through the lock-owning session when required.
    ///
    /// The default `None` asks the runner to use [`CheckpointStore::save`].
    /// This keeps standalone coordinators independent of checkpoint storage.
    /// If leadership can expire independently, always return `Some`, writing
    /// through the owning session or otherwise fencing stale writers. Wrappers
    /// must forward this hook even when they provide their own `save`.
    ///
    /// # Errors
    ///
    /// Return `Some(Err(error))` on failure, never `None`: the runner must
    /// not retry an unsuccessful fenced write through an unfenced connection.
    fn save_checkpoint_on_session(
        &self,
        _guard: &mut Self::Guard,
        _name: &str,
        _position: StreamPosition,
    ) -> impl Future<Output = Option<Result<(), Self::Error>>> + Send {
        std::future::ready(None)
    }

    /// Relinquishes leadership before the runner returns, even on an error.
    ///
    /// The default drops a synchronous guard. Override this when the store
    /// needs an acknowledgement, and forward it when wrapping a coordinator.
    /// Cancellation can drop the guard or this future at any point.
    ///
    /// # Errors
    ///
    /// Returns an error if release could not be confirmed. `run_projection`
    /// logs the error without changing the outcome of the run.
    fn release(&self, guard: Self::Guard) -> impl Future<Output = Result<(), Self::Error>> + Send {
        async move {
            drop(guard);
            Ok(())
        }
    }
}

/// Shares the reader without losing individual row errors or startup warnings.
impl<T: EventReader> EventReader for std::sync::Arc<T> {
    type Error = T::Error;
    const PROJECTION_DEPRECATION: Option<&'static str> = T::PROJECTION_DEPRECATION;

    fn read_events<E: crate::Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> impl Future<Output = Result<Vec<(E, StreamPosition)>, Self::Error>> + Send {
        self.as_ref().read_events(filter, page)
    }

    fn read_event_results<E: crate::Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> impl Future<Output = Result<Vec<EventRead<E>>, Self::Error>> + Send {
        self.as_ref().read_event_results(filter, page)
    }
}

impl<T: CheckpointStore> CheckpointStore for std::sync::Arc<T> {
    type Error = T::Error;

    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        self.as_ref().load(name).await
    }

    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        self.as_ref().save(name, position).await
    }
}

macro_rules! forward_coordination {
    ($wrapper:ty) => {
        impl<T: ProjectorCoordinator> ProjectorCoordinator for $wrapper {
            type Guard = T::Guard;
            type Error = <T as ProjectorCoordinator>::Error;

            fn try_acquire(
                &self,
                name: &str,
            ) -> impl Future<Output = Result<Self::Guard, Self::Error>> + Send {
                (**self).try_acquire(name)
            }

            fn is_contention(error: &Self::Error) -> bool {
                T::is_contention(error)
            }

            fn check_leadership(
                &self,
                guard: &mut Self::Guard,
            ) -> impl Future<Output = Result<(), Self::Error>> + Send {
                (**self).check_leadership(guard)
            }

            fn save_checkpoint_on_session(
                &self,
                guard: &mut Self::Guard,
                name: &str,
                position: StreamPosition,
            ) -> impl Future<Output = Option<Result<(), Self::Error>>> + Send {
                (**self).save_checkpoint_on_session(guard, name, position)
            }

            fn release(
                &self,
                guard: Self::Guard,
            ) -> impl Future<Output = Result<(), Self::Error>> + Send {
                (**self).release(guard)
            }
        }
    };
}

forward_coordination!(&T);
forward_coordination!(std::sync::Arc<T>);

#[cfg(test)]
#[path = "projection.test.rs"]
mod tests;
