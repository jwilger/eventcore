//! The experimental modeling layer and model check.
//!
//! **Everything in this module is experimental.** It exists only with the
//! `experimental-modeling` feature, the items of the model check only with
//! `experimental-model-check`, and all of it is outside EventCore's
//! compatibility guarantee: any release may change or remove it. Pin the
//! exact EventCore version in a project that uses it. The docs.rs build
//! enables both features; applications must opt in.
//!
//! # What it is for
//!
//! An event model is information complete when every piece of data in it can
//! be traced to where it came from: the title in a catalog comes from an
//! event, which got it from a command, which got it from a form. The modeling
//! layer makes each of those arrows a named *mapping* from source fields to
//! one target field, declared with `mapping!`, which is also the function
//! that computes the value at run time. The model check reads the declared
//! fields and mappings and reports every field that no arrow reaches.
//!
//! # The modeling layer
//!
//! A modeled type derives one of the component derives re-exported at the
//! crate root: `ModelInput`, `ModelCommand`, `ModelEvent`, `ModelState`,
//! `ModelReadModel`, `ModelEffect` or `ModelOutput`. Each derive implements
//! the marker trait of the same name in this module and generates a builder,
//! `Type::model_builder()`. Setters for origins and named assumptions take
//! plain values. Other setters accept only a [`FieldValue`] produced for
//! that exact field. A value that came out of a builder is
//! wrapped in [`Modeled`], or in [`ModeledCommand`] for a command.
//!
//! A modeled command implements [`ModelCommandLogic`] where an ordinary
//! command implements [`CommandLogic`], and its
//! [`ModeledCommand`] wrapper is what [`execute`](crate::execute) accepts. A
//! modeled projection implements [`ModelProjection`] and writes through a
//! [`ProjectionSink`]; [`checked_projection`] adapts the pair into a
//! [`Projector`] for [`run_projection`](crate::run_projection).
//!
//! ```
//! use eventcore::model::{ModelCommandLogic, Modeled, ModeledCommand, ModeledEvents};
//! use eventcore::{
//!     CommandError, Event, ModelCommand, ModelEvent, ModelInput, ModelState, RetryPolicy,
//!     StreamId, execute, mapping, require,
//! };
//! use eventcore_memory::InMemoryEventStore;
//! use serde::{Deserialize, Serialize};
//!
//! // What the acquisitions desk types in. Both values enter the model here.
//! #[derive(ModelInput)]
//! struct AcquisitionForm {
//!     #[model(origin = external)]
//!     copy: StreamId,
//!     #[model(origin = external)]
//!     title: String,
//! }
//!
//! #[derive(ModelCommand)]
//! struct AcquireCopy {
//!     #[stream]
//!     copy: StreamId,
//!     title: String,
//! }
//!
//! #[derive(Clone, Serialize, Deserialize, ModelEvent)]
//! struct CopyAcquired {
//!     copy: StreamId,
//!     title: String,
//! }
//!
//! impl Event for CopyAcquired {
//!     fn stream_id(&self) -> &StreamId {
//!         &self.copy
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "CopyAcquired"
//!     }
//! }
//!
//! #[derive(ModelState)]
//! struct ShelfState {
//!     #[model(absence)]
//!     title: Option<String>,
//! }
//!
//! fn recorded_title(title: &str) -> Option<String> {
//!     Some(title.to_owned())
//! }
//!
//! // One mapping per arrow: form to command, command to event, event to state.
//! mapping! { FormCopy: AcquisitionForm.copy => AcquireCopy.copy using clone; }
//! mapping! { FormTitle: AcquisitionForm.title => AcquireCopy.title using clone; }
//! mapping! { CommandCopy: AcquireCopy.copy => CopyAcquired.copy using clone; }
//! mapping! { CommandTitle: AcquireCopy.title => CopyAcquired.title using clone; }
//! mapping! { AcquiredTitle: CopyAcquired.title => ShelfState.title using recorded_title; }
//!
//! impl ModelCommandLogic for AcquireCopy {
//!     type Event = CopyAcquired;
//!     type State = ShelfState;
//!
//!     fn evolve(&self, _state: Modeled<ShelfState>, event: &CopyAcquired) -> Modeled<ShelfState> {
//!         ShelfState::model_builder()
//!             .title(AcquiredTitle::apply(event))
//!             .build()
//!     }
//!
//!     fn decide(
//!         &self,
//!         state: Modeled<ShelfState>,
//!     ) -> Result<ModeledEvents<CopyAcquired>, CommandError> {
//!         require!(
//!             state.as_ref().title.is_none(),
//!             "this copy is already in the library"
//!         );
//!         Ok(ModeledEvents::one(
//!             CopyAcquired::model_builder()
//!                 .copy(CommandCopy::apply(self))
//!                 .title(CommandTitle::apply(self))
//!                 .build(),
//!         ))
//!     }
//! }
//!
//! fn acquire(copy: &str, title: &str) -> ModeledCommand<AcquireCopy> {
//!     let form = AcquisitionForm::model_builder()
//!         .copy(StreamId::try_new(copy).expect("valid stream id"))
//!         .title(title.to_owned())
//!         .build();
//!     AcquireCopy::model_builder()
//!         .copy(FormCopy::apply(form.as_ref()))
//!         .title(FormTitle::apply(form.as_ref()))
//!         .build()
//! }
//!
//! #[tokio::main]
//! async fn main() {
//!     let store = InMemoryEventStore::new();
//!
//!     execute(&store, acquire("copy-7", "Dune"), RetryPolicy::new())
//!         .await
//!         .expect("the copy is new to the library");
//!
//!     // `evolve` rebuilds the state from the stored event, so a repeat is refused.
//!     let refusal = execute(&store, acquire("copy-7", "Dune"), RetryPolicy::new())
//!         .await
//!         .expect_err("the copy is already in the library");
//!     assert!(matches!(refusal, CommandError::BusinessRuleViolation(_)));
//! }
//! ```
//!
//! # The model check
//!
//! With `experimental-model-check`, each derive and each `mapping!` registers
//! a descriptor in the program image, and `check` validates the graph that
//! the descriptors linked into the running binary form. Enable the feature
//! for tests only, and call `check` from a test.
//!
//! A passing check is structural evidence about the declarations and nothing
//! more. It does not run a mapping, does not show that the application built
//! its values through the mappings, and says nothing about business rules.
//! `CheckStatus` states the limits.
//!
//! # Known limitations
//!
//! Modeled types cannot be generic. The model check does not verify snapshot
//! codecs or the effects of a projection's error policy.
//! Nothing in EventCore calls [`ModelView::render`].
//!
//! The guide chapter [The modeling layer and model check] is the full
//! description, and [What experimental means] states the policy.
//!
//! [The modeling layer and model check]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/modeling.md
//! [What experimental means]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/overview.md

use std::{
    marker::PhantomData,
    sync::{Arc, Mutex},
};

use eventcore_types::{
    CommandError, CommandLogic, CommandStateSnapshotId, CommandStreams, Event, FailureContext,
    FailureStrategy, NewEvents, Projector, StreamId, StreamPosition, StreamResolver,
};
use thiserror::Error;

#[cfg(feature = "experimental-model-check")]
use std::collections::{BTreeMap, BTreeSet};

// Deliberate binary marker used by the feature-isolation acceptance script.
// `#[used]` keeps the positive control observable without exporting another
// public API item from this experimental module.
#[used]
static EXPERIMENTAL_MODELING_RUNTIME_SENTINEL: &[u8] = b"EVENTCORE_EXPERIMENTAL_MODELING_RUNTIME";

// Preserve the original path for applications using modeled commands.
pub use crate::StreamIdentity;

/// A type that stands for one field of one modeled type.
///
/// The modeling derives generate an implementor for every field, in a hidden
/// module beside the type. [`FieldValue`] uses it to tie a value to the field
/// it was produced for. Applications do not implement this trait.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelField {
    /// The field's declared type.
    type Value;
}

/// Resolves a generated field marker through the owner, even if imported
/// under another name. Indices are internal to one expansion, not stable IDs.
#[doc(hidden)]
pub trait ModelFieldAt<const INDEX: usize> {
    /// The distinct marker used by this field's builder or enum constructor.
    type Marker: ModelField;
}

/// Typestate used by generated modeled builders before a field is assigned.
#[doc(hidden)]
pub struct Unset;

/// Typestate used by generated modeled builders after a field is assigned.
#[doc(hidden)]
pub struct Set<T>(T);

impl<T> Set<T> {
    /// Wraps an assigned builder value.
    #[doc(hidden)]
    #[must_use]
    pub fn new(value: T) -> Self {
        Self(value)
    }

    /// Extracts an assigned builder value.
    #[doc(hidden)]
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0
    }
}

/// A value produced for one particular field of one modeled type.
///
/// `Name::apply` of a `mapping!` returns a `FieldValue` tagged with the
/// mapping's target, and only that field's builder setter accepts it. Passing
/// it to any other setter is a type error, which is how the builders keep a
/// value from reaching a field no mapping declared for it.
///
/// Mappings are the supported way to obtain one. For `#[model(origin)]`
/// and `#[model(assumption = "...")]`, pass the plain field value directly
/// to the setter instead.
///
/// **Experimental:** see the [module documentation](self).
#[repr(transparent)]
pub struct FieldValue<F: ModelField> {
    value: F::Value,
    marker: PhantomData<F>,
}

impl<F: ModelField> FieldValue<F> {
    /// Constructs a field value for generated modeled builders.
    ///
    /// This is public solely so derive and mapping macro expansions in an
    /// application crate can construct values. Application code should use
    /// generated builders and mappings instead.
    #[doc(hidden)]
    #[must_use]
    pub fn from_value(value: F::Value) -> Self {
        Self {
            value,
            marker: PhantomData,
        }
    }

    /// Unwraps the value, discarding the tie to its field.
    #[must_use]
    pub fn into_inner(self) -> F::Value {
        self.value
    }
}

/// The bound on a mapped field's builder setter: a value that can become the
/// [`FieldValue`] of field `F`.
///
/// The only implementor is `FieldValue<F>` itself. A setter called with a
/// plain value fails with rustc's E0277, naming this trait.
///
/// **Experimental:** see the [module documentation](self).
pub trait IntoFieldValue<F: ModelField> {
    /// Converts the value into the field's [`FieldValue`].
    fn into_field_value(self) -> FieldValue<F>;
}

impl<F: ModelField> IntoFieldValue<F> for FieldValue<F> {
    fn into_field_value(self) -> FieldValue<F> {
        self
    }
}

/// A modeled value that came out of a generated builder.
///
/// `Type::model_builder()...build()` returns `Modeled<Type>`, as do the
/// `model_variant_*` constructors of a modeled enum and
/// [`ModelState::initial`]. Read the value through [`AsRef`], and take it out
/// with [`into_inner`](Self::into_inner) where it leaves the modeled part of
/// the application. `Modeled<S>` implements [`Default`] for a [`ModelState`]
/// by calling `S::initial()`.
///
/// The wrapper records intent and is not a proof: a constructor hidden from
/// this documentation wraps any value, and the model check cannot tell
/// whether a given value was built through mappings.
///
/// **Experimental:** see the [module documentation](self).
#[repr(transparent)]
pub struct Modeled<T>(T);

impl<T> Modeled<T> {
    /// Constructs a modeled value for generated builders.
    #[doc(hidden)]
    #[must_use]
    pub fn from_built(value: T) -> Self {
        Self(value)
    }

    /// Unwraps the value.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> AsRef<T> for Modeled<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> Clone for Modeled<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Modeled<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("Modeled").field(&self.0).finish()
    }
}

/// Marks a modeled input: a type whose fields enter the model from outside.
///
/// Implemented by `#[derive(ModelInput)]`.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelInput {}

/// Marks a modeled command.
///
/// Implemented by `#[derive(ModelCommand)]`, which also implements
/// [`CommandStreams`] from the type's `#[stream]` fields.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelCommand {}

/// Marks a modeled event.
///
/// Implemented by `#[derive(ModelEvent)]`. The event type of a
/// [`ModelCommandLogic`] or a [`ModelProjection`] must implement it together
/// with [`Event`].
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelEvent {}

/// A modeled command state with a declared starting value.
///
/// Implemented by `#[derive(ModelState)]`, which requires every field to say
/// how it starts: `#[model(default)]` or `#[model(constant)]` for
/// `Default::default()`, and `#[model(absence)]` for `None`.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelState: Send + Sized + 'static {
    /// Returns the state of a command that has seen no events.
    ///
    /// [`execute`](crate::execute) starts here unless it restores a snapshot.
    fn initial() -> Modeled<Self>;
}

impl<S: ModelState> Default for Modeled<S> {
    fn default() -> Self {
        S::initial()
    }
}

/// Marks a modeled effect: the change one event makes to a read model.
///
/// Implemented by `#[derive(ModelEffect)]`. A [`ModelProjection`] turns an
/// event into an effect, and a [`ProjectionSink`] stores it.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelEffect: Send + Sized + 'static {}

/// An effect that can compute the next value of read model `R` from the
/// previous one.
///
/// Implement it by hand for an effect that an [`InMemoryProjectionSink`]
/// should apply. A sink that writes to a database interprets the effect
/// itself and does not need it.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelEffectApplication<R: ModelReadModel>: ModelEffect {
    /// Returns the read model as it is after this effect, given the read
    /// model as it was before.
    ///
    /// Build the result with the read model's builder and mappings, using
    /// `previous(...)` sources for fields that carry over.
    fn apply_to(self, previous: Modeled<R>) -> Modeled<R>;
}

/// Marks a modeled read model.
///
/// Implemented by `#[derive(ModelReadModel)]`.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelReadModel {}

/// Marks a modeled output: what a screen or an API response shows.
///
/// Implemented by `#[derive(ModelOutput)]`.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelOutput {}

/// The events a modeled command decided to record.
///
/// [`ModelCommandLogic::decide`] returns this where
/// [`CommandLogic::handle`] returns [`NewEvents`]. It accepts only events
/// wrapped in [`Modeled`], so each one came out of a builder. The events are
/// appended in the order they were added.
///
/// **Experimental:** see the [module documentation](self).
pub struct ModeledEvents<E: Event> {
    events: Vec<Modeled<E>>,
    empty_reason: Option<&'static str>,
}

impl<E: Event> ModeledEvents<E> {
    /// Creates a list that holds one event.
    #[must_use]
    pub fn one(event: Modeled<E>) -> Self {
        Self {
            events: vec![event],
            empty_reason: None,
        }
    }

    /// Creates an empty list, for a command that finds nothing to record.
    ///
    /// If the decision stays empty, [`ModeledCommand`] emits `reason` at
    /// DEBUG for each attempt before version validation. Use a non-sensitive
    /// label. It is not persisted as an event or included in a model check.
    #[must_use]
    pub fn none(reason: &'static str) -> Self {
        Self {
            events: Vec::new(),
            empty_reason: Some(reason),
        }
    }

    /// Adds an event after those already in the list.
    pub fn push(&mut self, event: Modeled<E>) {
        self.empty_reason = None;
        self.events.push(event);
    }

    fn into_new_events(self) -> NewEvents<E> {
        self.events
            .into_iter()
            .map(Modeled::into_inner)
            .collect::<Vec<_>>()
            .into()
    }
}

/// The decision logic of a modeled command.
///
/// This trait takes the place of [`CommandLogic`] for a type that derives
/// `ModelCommand`. [`evolve`](Self::evolve) corresponds to `apply` and
/// [`decide`](Self::decide) to `handle`, with state and events wrapped in
/// [`Modeled`] so that both are assembled through builders. The same rules
/// apply to them: [`execute`](crate::execute) may run both once per attempt,
/// so they must compute only from their arguments and the command's fields.
///
/// The command's builder returns a [`ModeledCommand`], which implements
/// [`CommandLogic`] by delegating to this trait and is what `execute`
/// accepts. The [module documentation](self) has a complete example.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelCommandLogic: CommandStreams + Send + Sync + Sized + 'static {
    /// The event type the command reads and records.
    type Event: Event + ModelEvent;

    /// The command state, initially [`ModelState::initial`] before any replay.
    type State: ModelState;

    /// Folds one past event into the state and returns the next state.
    ///
    /// Called for events not covered by a restored snapshot, stream by
    /// stream, oldest event first within a stream.
    fn evolve(&self, state: Modeled<Self::State>, event: &Self::Event) -> Modeled<Self::State>;

    /// Decides what to record, given the state folded from every stream.
    ///
    /// # Errors
    ///
    /// Return a [`CommandError`] to refuse the command, normally a
    /// [`CommandError::BusinessRuleViolation`] through
    /// [`require!`](crate::require). `execute` returns the error unchanged
    /// and writes nothing.
    fn decide(
        &self,
        state: Modeled<Self::State>,
    ) -> Result<ModeledEvents<Self::Event>, CommandError>;

    /// Opts into [command-state snapshots](CommandLogic::command_state_snapshot_id).
    /// The default is full replay. An ID must identify the complete fold,
    /// including stream discovery, inputs and state schema version. Override
    /// both codec methods when returning `Some`.
    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        None
    }

    /// Saves the inner state as JSON, including at stream boundaries.
    ///
    /// # Errors
    ///
    /// Serialization failures abort execution before `decide`. The default
    /// fails if snapshots are enabled without providing a codec.
    fn serialize_command_state_snapshot(
        &self,
        _state: &Self::State,
    ) -> Result<serde_json::Value, CommandError> {
        Err(CommandError::ValidationError(
            "command declared a snapshot id without serializing its state".into(),
        ))
    }

    /// Restores the inner state. The adapter wraps it in [`Modeled`] before
    /// resuming the fold. The checker cannot validate a restored value.
    ///
    /// # Errors
    ///
    /// Reject an incompatible payload rather than guessing. An error (the
    /// default) causes the executor to discard the snapshot and replay.
    fn deserialize_command_state_snapshot(
        &self,
        _state: serde_json::Value,
    ) -> Result<Self::State, CommandError> {
        Err(CommandError::ValidationError(
            "command declared a snapshot id without deserializing its state".into(),
        ))
    }

    /// Names further streams to read, given the state folded so far.
    ///
    /// This is the modeled form of [`StreamResolver`]. `execute` calls it
    /// after each stream has been folded and reads any returned stream it
    /// has not already read. The default returns none.
    fn discover_related_streams(&self, _state: &Modeled<Self::State>) -> Vec<StreamId> {
        Vec::new()
    }
}

/// A modeled command, ready to pass to [`execute`](crate::execute).
///
/// The builder that `#[derive(ModelCommand)]` generates returns this wrapper.
/// For a `C` that implements [`ModelCommandLogic`] it implements
/// [`CommandLogic`], with `Modeled<C::State>` as its state, and
/// [`CommandStreams`] by delegating to `C`. Read the command's fields
/// through [`AsRef`].
///
/// The wrapper forwards the snapshot ID and codecs to [`ModelCommandLogic`].
/// Commands replay in full unless they opt into snapshots.
///
/// **Experimental:** see the [module documentation](self).
#[repr(transparent)]
pub struct ModeledCommand<C>(C);

impl<C> ModeledCommand<C> {
    /// Constructs the wrapper from a generated modeled command builder.
    #[doc(hidden)]
    #[must_use]
    pub fn from_built(command: C) -> Self {
        Self(command)
    }
}

impl<C> AsRef<C> for ModeledCommand<C> {
    fn as_ref(&self) -> &C {
        &self.0
    }
}

impl<C: CommandStreams> CommandStreams for ModeledCommand<C> {
    fn stream_declarations(&self) -> eventcore_types::StreamDeclarations {
        self.0.stream_declarations()
    }
}

impl<C: ModelCommandLogic> StreamResolver<Modeled<C::State>> for ModeledCommand<C> {
    fn discover_related_streams(&self, state: &Modeled<C::State>) -> Vec<StreamId> {
        self.0.discover_related_streams(state)
    }
}

impl<C: ModelCommandLogic> CommandLogic for ModeledCommand<C> {
    type Event = C::Event;
    type State = Modeled<C::State>;

    fn apply(&self, state: Self::State, event: &Self::Event) -> Self::State {
        self.0.evolve(state, event)
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        let decision = self.0.decide(state)?;
        if let Some(reason) = decision.empty_reason {
            tracing::debug!(
                command_type = std::any::type_name::<C>(),
                reason,
                "modeled command decided to record no events"
            );
        }
        Ok(decision.into_new_events())
    }

    fn stream_resolver(&self) -> Option<&(dyn StreamResolver<Self::State> + Sync)> {
        Some(self)
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        self.0.command_state_snapshot_id()
    }

    fn serialize_command_state_snapshot(
        &self,
        state: &Self::State,
    ) -> Result<serde_json::Value, CommandError> {
        self.0.serialize_command_state_snapshot(state.as_ref())
    }

    fn deserialize_command_state_snapshot(
        &self,
        state: serde_json::Value,
    ) -> Result<Self::State, CommandError> {
        self.0
            .deserialize_command_state_snapshot(state)
            .map(Modeled::from_built)
    }
}

/// What a [`ModelProjection`] decided to do with one event.
///
/// **Experimental:** see the [module documentation](self).
pub enum ProjectionAction<E: ModelEffect> {
    /// Pass this effect to the [`ProjectionSink`].
    Apply(Modeled<E>),
    /// Do nothing for this event. The projector counts it as applied, so
    /// the checkpoint moves past it.
    Ignore(ModeledIgnore),
}

/// A stated reason for a projection to ignore an event.
///
/// Wrap it in [`ProjectionAction::Ignore`]. The reason documents the
/// decision in the code. [`CheckedProjector`] does not store or log it.
///
/// **Experimental:** see the [module documentation](self).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeledIgnore {
    reason: &'static str,
}

impl ModeledIgnore {
    /// Creates an ignore decision with the given reason.
    #[must_use]
    pub const fn new(reason: &'static str) -> Self {
        Self { reason }
    }

    /// Returns the reason given to [`new`](Self::new).
    #[must_use]
    pub const fn reason(self) -> &'static str {
        self.reason
    }
}

/// A projection that turns each event into a modeled effect.
///
/// A modeled projection separates deciding what an event means for the read
/// model, which is this trait, from storing the result, which is a
/// [`ProjectionSink`]. Pass both to [`checked_projection`] to obtain a
/// [`Projector`] that [`run_projection`](crate::run_projection) can run.
///
/// ```
/// use std::convert::Infallible;
///
/// use eventcore::model::{
///     InMemoryProjectionSink, ModelEffectApplication, ModelProjection, Modeled,
///     ProjectionAction, checked_projection,
/// };
/// use eventcore::{
///     Event, ModelEffect, ModelEvent, ModelInput, ModelReadModel, ProjectionConfig, StreamId,
///     StreamPosition, mapping, run_projection,
/// };
/// use eventcore_memory::InMemoryEventStore;
/// use serde::{Deserialize, Serialize};
/// # use eventcore_types::{EventStore, StreamVersion, StreamWrites};
///
/// #[derive(Clone, Serialize, Deserialize, ModelEvent)]
/// struct CopyAcquired {
///     copy: StreamId,
///     title: String,
/// }
/// # impl Event for CopyAcquired {
/// #     fn stream_id(&self) -> &StreamId {
/// #         &self.copy
/// #     }
/// #     fn event_type_name() -> &'static str {
/// #         "CopyAcquired"
/// #     }
/// # }
///
/// // The change one `CopyAcquired` makes to the catalog.
/// #[derive(ModelEffect)]
/// struct TitleShelved {
///     title: String,
/// }
///
/// #[derive(Clone, ModelReadModel)]
/// struct Catalog {
///     titles: Vec<String>,
/// }
///
/// // The empty catalog needs a declared source too.
/// #[derive(ModelInput)]
/// struct EmptyCatalog {
///     #[model(origin = generated)]
///     titles: Vec<String>,
/// }
///
/// fn with_title(titles: &[String], title: &str) -> Vec<String> {
///     let mut titles = titles.to_vec();
///     titles.push(title.to_owned());
///     titles
/// }
///
/// mapping! { ShelvedTitle: CopyAcquired.title => TitleShelved.title using clone; }
/// mapping! { StartEmpty: EmptyCatalog.titles => Catalog.titles using clone; }
/// mapping! {
///     AddTitle: (previous(Catalog.titles), TitleShelved.title) => Catalog.titles
///         using with_title;
/// }
///
/// struct CatalogProjection;
///
/// impl ModelProjection for CatalogProjection {
///     type Event = CopyAcquired;
///     type Effect = TitleShelved;
///     type Error = Infallible;
///
///     fn name(&self) -> &str {
///         "catalog"
///     }
///
///     fn project(
///         &mut self,
///         event: CopyAcquired,
///         _position: StreamPosition,
///     ) -> Result<ProjectionAction<TitleShelved>, Infallible> {
///         Ok(ProjectionAction::Apply(
///             TitleShelved::model_builder()
///                 .title(ShelvedTitle::apply(&event))
///                 .build(),
///         ))
///     }
/// }
///
/// impl ModelEffectApplication<Catalog> for TitleShelved {
///     fn apply_to(self, previous: Modeled<Catalog>) -> Modeled<Catalog> {
///         Catalog::model_builder()
///             .titles(AddTitle::apply((previous.as_ref(), &self)))
///             .build()
///     }
/// }
///
/// #[tokio::main]
/// async fn main() {
///     let store = InMemoryEventStore::new();
///     // One copy has been acquired: "Dune".
/// #     let copy = StreamId::try_new("copy-7").expect("valid stream id");
/// #     let acquired = CopyAcquired { copy: copy.clone(), title: "Dune".to_owned() };
/// #     let writes = StreamWrites::new()
/// #         .register_stream(copy, StreamVersion::new(0))
/// #         .and_then(|writes| writes.append(acquired))
/// #         .expect("the write is well formed");
/// #     store.append_events(writes).await.expect("the stream is empty");
///
///     let seed = EmptyCatalog::model_builder().titles(Vec::new()).build();
///     let empty = Catalog::model_builder()
///         .titles(StartEmpty::apply(seed.as_ref()))
///         .build();
///     let sink = InMemoryProjectionSink::new(empty);
///
///     run_projection(
///         checked_projection(CatalogProjection, sink.clone()),
///         &store,
///         ProjectionConfig::default(),
///     )
///     .await
///     .expect("the projection runs");
///
///     // `project` turned the event into an effect, and `apply_to` shelved it.
///     assert_eq!(sink.state().as_ref().titles, ["Dune"]);
/// }
/// ```
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelProjection: Send + 'static {
    /// The event type the projection consumes.
    type Event: Event + ModelEvent;

    /// The effect the projection produces for an event it does not ignore.
    type Effect: ModelEffect + Send + 'static;

    /// The error [`project`](Self::project) returns. It must implement
    /// [`Debug`](std::fmt::Debug) for the projection to be run by
    /// [`run_projection`](crate::run_projection).
    type Error;

    /// Returns the projection's name, which becomes [`Projector::name`]: the
    /// key of its checkpoint and of its leadership lock. Changing it makes
    /// the projection start again from the first event.
    fn name(&self) -> &str;

    /// Decides what one event means for the read model.
    ///
    /// Return [`ProjectionAction::Apply`] with an effect for the sink, or
    /// [`ProjectionAction::Ignore`] for an event the read model does not
    /// reflect.
    ///
    /// # Errors
    ///
    /// An error fails the event. Run through [`checked_projection`], it
    /// becomes [`CheckedProjectionError::Projection`] for [`Self::on_error`].
    fn project(
        &mut self,
        event: Self::Event,
        position: StreamPosition,
    ) -> Result<ProjectionAction<Self::Effect>, Self::Error>;

    /// Chooses how the runner handles a failed projection or sink write.
    /// As with [`Projector::on_error`], the default is [`FailureStrategy::Fatal`].
    /// The hook must work with any paired sink, so it can distinguish a sink
    /// failure from a projection failure but cannot match a specific `S`.
    /// A retry reruns `project` and may attempt the write again. Skip advances
    /// the checkpoint without retrying or undoing any partial write.
    fn on_error<S>(
        &mut self,
        _ctx: FailureContext<'_, CheckedProjectionError<Self::Error, S>>,
    ) -> FailureStrategy {
        FailureStrategy::Fatal
    }
}

/// Where a modeled projection's effects are stored.
///
/// Implement it for the adapter that writes the read model, for example to a
/// database. The write happens outside the modeling layer, so the model check
/// does not see it unless the affected fields are declared as assumptions.
/// [`InMemoryProjectionSink`] is an implementation for tests.
///
/// **Experimental:** see the [module documentation](self).
pub trait ProjectionSink<E: ModelEffect>: Send + 'static {
    /// The error [`apply`](Self::apply) returns.
    type Error;

    /// Stores one effect. `position` is the position of the event that
    /// produced it.
    ///
    /// [`run_projection`](crate::run_projection) delivers events at least
    /// once, so the same effect can arrive again with the same position
    /// after a restart. Use the position to make the write repeatable.
    ///
    /// # Errors
    ///
    /// An error fails the event. Run through [`checked_projection`], it
    /// becomes [`CheckedProjectionError::Sink`] for [`ModelProjection::on_error`].
    fn apply(&mut self, effect: E, position: StreamPosition) -> Result<(), Self::Error>;
}

/// A [`ProjectionSink`] that keeps one read model value in memory.
///
/// It holds a `Modeled<R>` and replaces it with
/// [`ModelEffectApplication::apply_to`] for each effect, ignoring the
/// position. Clones share the same value, so keep one clone to read the
/// state and give another to [`checked_projection`]. It is meant for tests
/// and examples: an effect that is delivered twice is applied twice.
///
/// **Experimental:** see the [module documentation](self).
pub struct InMemoryProjectionSink<R: ModelReadModel> {
    state: Arc<Mutex<Option<Modeled<R>>>>,
}

impl<R: ModelReadModel> Clone for InMemoryProjectionSink<R> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<R: ModelReadModel> InMemoryProjectionSink<R> {
    /// Creates a sink that holds `initial` until the first effect arrives.
    #[must_use]
    pub fn new(initial: Modeled<R>) -> Self {
        Self {
            state: Arc::new(Mutex::new(Some(initial))),
        }
    }

    /// Returns a clone of the read model as it is now.
    ///
    /// # Panics
    ///
    /// Panics if an earlier [`ModelEffectApplication::apply_to`] call
    /// panicked while this sink was applying an effect.
    #[must_use]
    pub fn state(&self) -> Modeled<R>
    where
        R: Clone,
    {
        self.state
            .lock()
            .expect("in-memory projection sink mutex poisoned")
            .as_ref()
            .expect("in-memory projection sink always retains a state")
            .clone()
    }
}

impl<R, E> ProjectionSink<E> for InMemoryProjectionSink<R>
where
    R: ModelReadModel + Send + 'static,
    E: ModelEffectApplication<R>,
{
    type Error = std::convert::Infallible;

    fn apply(&mut self, effect: E, _position: StreamPosition) -> Result<(), Self::Error> {
        let mut state = self
            .state
            .lock()
            .expect("in-memory projection sink mutex poisoned");
        let previous = state
            .take()
            .expect("in-memory projection sink always retains a state");
        *state = Some(effect.apply_to(previous));
        Ok(())
    }
}

/// Why a [`CheckedProjector`] failed to apply an event.
///
/// The message names the side that failed and does not include the inner
/// error, so match on the variant to reach it.
///
/// **Experimental:** see the [module documentation](self).
#[derive(Debug, Error)]
pub enum CheckedProjectionError<P, S> {
    /// [`ModelProjection::project`] returned this error.
    #[error("modeled projection failed")]
    Projection(P),
    /// [`ProjectionSink::apply`] returned this error.
    #[error("modeled projection sink failed")]
    Sink(S),
}

/// A [`Projector`] made from a [`ModelProjection`] and a [`ProjectionSink`].
///
/// Create one with [`checked_projection`]. For each event it calls
/// [`ModelProjection::project`] and passes a resulting effect to the sink.
/// Its name is the projection's name and its context type is `()`. It forwards
/// projection and sink failures to [`ModelProjection::on_error`]. Decoding
/// failures remain fatal because no modeled event is available.
///
/// **Experimental:** see the [module documentation](self).
pub struct CheckedProjector<P, S> {
    projection: P,
    sink: S,
}

/// Combines a modeled projection and a sink into a [`Projector`] that
/// [`run_projection`](crate::run_projection) can run.
///
/// [`ModelProjection`] has a complete example.
///
/// **Experimental:** see the [module documentation](self).
#[must_use]
pub fn checked_projection<P, S>(projection: P, sink: S) -> CheckedProjector<P, S>
where
    P: ModelProjection,
    S: ProjectionSink<P::Effect>,
{
    CheckedProjector { projection, sink }
}

impl<P, S> CheckedProjector<P, S> {
    /// Returns the projection and the sink the adapter was built from.
    #[must_use]
    pub fn into_parts(self) -> (P, S) {
        (self.projection, self.sink)
    }
}

impl<P, S> Projector for CheckedProjector<P, S>
where
    P: ModelProjection,
    S: ProjectionSink<P::Effect>,
{
    type Event = P::Event;
    type Error = CheckedProjectionError<P::Error, S::Error>;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        position: StreamPosition,
        _context: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        match self
            .projection
            .project(event, position)
            .map_err(CheckedProjectionError::Projection)?
        {
            ProjectionAction::Apply(effect) => self
                .sink
                .apply(effect.into_inner(), position)
                .map_err(CheckedProjectionError::Sink),
            ProjectionAction::Ignore(_) => Ok(()),
        }
    }

    fn name(&self) -> &str {
        self.projection.name()
    }

    fn on_error(&mut self, ctx: FailureContext<'_, Self::Error>) -> FailureStrategy {
        self.projection.on_error(ctx)
    }
}

/// Renders a modeled output from a modeled read model.
///
/// The trait is a convention for the last arrow of a model, from read model
/// to screen or response. Nothing in EventCore calls
/// [`render`](Self::render); the application does.
///
/// **Experimental:** see the [module documentation](self).
pub trait ModelView {
    /// The read model the view reads.
    type ReadModel: ModelReadModel;

    /// The output the view produces.
    type Output: ModelOutput;

    /// Builds the output from the read model, through the output's builder
    /// and mappings.
    fn render(&self, model: &Modeled<Self::ReadModel>) -> Modeled<Self::Output>;
}

#[cfg(feature = "experimental-model-check")]
mod graph;

/// Which assumptions a model check accepts.
///
/// A field marked `#[model(assumption = "name")]` may receive values from
/// outside the model, even if it also has a mapping. The default options
/// accept none, so every such field is the error `ECM008`. Permit them by
/// name or all at once and pass the options to [`check_with`].
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
#[derive(Debug, Clone, Default)]
pub struct CheckOptions {
    allow_all_assumptions: bool,
    allowed_assumptions: BTreeSet<&'static str>,
}

#[cfg(feature = "experimental-model-check")]
impl CheckOptions {
    /// Accepts every registered assumption, whatever its name.
    #[must_use]
    pub fn allow_assumptions(mut self) -> Self {
        self.allow_all_assumptions = true;
        self
    }

    /// Accepts every field's assumption registered under `name`.
    ///
    /// Call it once per name. A name that no field uses is ignored.
    #[must_use]
    pub fn allow_assumption(mut self, name: &'static str) -> Self {
        let _ = self.allowed_assumptions.insert(name);
        self
    }
}

/// Structural evidence for a successful model check or an individual field.
///
/// The variants below describe the overall result. For individual fields,
/// see [`CheckReport::field_status`].
///
/// Either status means that, among the descriptors checked, every field that
/// is not a root is the target of at least one mapping or is a permitted
/// assumption, every mapping's sources and target are declared fields, the
/// sources not wrapped in `previous` form no cycle, and every `previous`
/// source can also be produced without one.
///
/// Neither status means that a mapping computes the right value, that the
/// application built its values through the mappings, that a business rule
/// is correct, or that the descriptors cover the whole application. The check
/// never runs a mapping. Warnings do not affect the status.
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    /// The graph is complete and no assumption is registered.
    Verified,
    /// The graph is complete, and at least one assumption is registered and
    /// was permitted. Part of the graph was taken on trust.
    Assumed,
}

/// The status of a model check that found errors, returned by
/// [`CheckError::status`].
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFailureStatus {
    /// At least one error diagnostic was reported.
    Incomplete,
}

/// One finding of the model check: an error in [`CheckError::diagnostics`] or
/// a warning in [`CheckReport::warnings`].
///
/// Its [`Display`](std::fmt::Display) output is the code and subject, the
/// message, a `help:` line, and `trace:` and `location:` lines when those
/// are present.
///
/// The check runs in stages and stops after the first stage that reports an
/// error, so fixing one group can reveal the next.
///
/// | Code | Stage | Meaning |
/// | --- | --- | --- |
/// | `ECM001` | 1 | No descriptors were found: the running binary links no modeled types |
/// | `ECM002` | 2 | A repeated identifier in the shared namespace of `Type.field` labels and mapping names, or a repeated assumption `(name, target)` pair |
/// | `ECM009` | 2 | A descriptor is malformed. Only hand-built descriptors produce it |
/// | `ECM003` | 3 | A field that is not a root has no mapping and no assumption |
/// | `ECM004` | 3 | A mapping names a source that is not a modeled field |
/// | `ECM005` | 3 | A mapping or assumption names a target that is not a modeled field |
/// | `ECM006` | 3 | Mappings form a cycle without `previous`. The trace lists the fields on the cycle |
/// | `ECM007` | 3 | A `previous(...)` source cannot be produced from roots or permitted assumptions without using `previous` |
/// | `ECM008` | 3 | A field is an assumption that the options do not permit |
/// | `ECM101` | warning | No modeled field has the output role |
/// | `ECM102` | warning | A root field is not the source of any mapping |
/// | `ECM103` | warning | An event field is not the source of any mapping |
///
/// Supply missing event payloads through a mapping. Named struct fields can
/// also declare an assumption. To resolve `ECM103`, consume the struct field
/// in a downstream mapping. Enum payloads are targets only; review their
/// warnings or model the data as a struct to use it as a source.
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckDiagnostic {
    /// The diagnostic code, such as `ECM003`. The table above lists them.
    pub code: &'static str,
    /// What the finding is about: a field as `Type.field`, a mapping name,
    /// an assumption name, or `registry` or `model` for a finding about the
    /// whole set.
    pub subject: String,
    /// What is wrong.
    pub message: String,
    /// A suggested fix.
    pub help: String,
    /// Up to eight entries that show where the subject sits in the graph:
    /// the chain of fields that consume it, or the fields on a cycle, with
    /// `...` standing for the middle of a cycle too long to list. Empty for
    /// warnings and for errors that have no path to show.
    pub trace: Vec<String>,
    /// The `file:line` of the derive or `mapping!` that registered the
    /// subject. Present on every error except `ECM001`, and absent on
    /// warnings.
    pub location: Option<String>,
}

#[cfg(feature = "experimental-model-check")]
impl std::fmt::Display for CheckDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}: {}\n  {}\nhelp: {}",
            self.code, self.subject, self.message, self.help
        )?;
        if !self.trace.is_empty() {
            write!(formatter, "\ntrace: {}", self.trace.join(" -> "))?;
        }
        if let Some(location) = &self.location {
            write!(formatter, "\nlocation: {location}")?;
        }
        Ok(())
    }
}

/// What a model check returns when it finds no errors.
///
/// A warning cannot be acknowledged or suppressed. To keep a reviewed set of
/// warnings from growing unnoticed, assert the exact list in the test that
/// runs the check.
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// Whether the graph passed outright or with permitted assumptions.
    pub status: CheckStatus,
    /// Structural status by field label. A field is `Assumed` if it is an
    /// assumption target or any of its producers depends on one, even through
    /// `previous` or an alternative mapping. All other fields are `Verified`.
    /// This describes possible dependencies, not the path taken at run time.
    pub field_status: BTreeMap<&'static str, CheckStatus>,
    /// The warnings, sorted by code and then by subject.
    pub warnings: Vec<CheckDiagnostic>,
}

/// What a model check returns when it finds errors.
///
/// Its [`Display`](std::fmt::Display) output is always
/// `event model is incomplete`, so print
/// [`diagnostics`](Self::diagnostics) to see what failed.
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
#[derive(Debug, Error)]
#[error("event model is incomplete")]
pub struct CheckError {
    /// The errors of the first stage that failed, sorted by code and then
    /// by subject. Never empty.
    pub diagnostics: Vec<CheckDiagnostic>,
}

#[cfg(feature = "experimental-model-check")]
impl CheckError {
    /// Returns [`CheckFailureStatus::Incomplete`], the only failure status.
    #[must_use]
    pub const fn status(&self) -> CheckFailureStatus {
        CheckFailureStatus::Incomplete
    }
}

/// Checks every modeled type linked into the running binary, accepting no
/// assumptions.
///
/// Each modeling derive and each `mapping!` registers descriptors when the
/// `experimental-model-check` feature is on, and this function validates the
/// graph they form. Call it from a test: one call covers every modeled type
/// in that test binary, and each integration test file is a separate binary
/// with its own descriptors. It is equivalent to [`check_with`] with default
/// [`CheckOptions`].
///
/// [`CheckStatus`] states what a passing result does and does not establish.
///
/// # Errors
///
/// Returns [`CheckError`] with the diagnostics of the first stage that found
/// a problem. [`CheckDiagnostic`] lists the codes. A field marked as an
/// assumption is the error `ECM008` here.
///
/// # Examples
///
/// ```standalone_crate
/// use eventcore::model::{CheckStatus, check};
/// use eventcore::{ModelInput, ModelOutput, mapping};
///
/// #[derive(ModelInput)]
/// struct AcquisitionForm {
///     #[model(origin = external)]
///     title: String,
/// }
///
/// #[derive(ModelOutput)]
/// struct CatalogListing {
///     title: String,
/// }
///
/// mapping! { ListedTitle: AcquisitionForm.title => CatalogListing.title using clone; }
///
/// fn main() {
///     let report = check().expect("every field has a declared source");
///     assert_eq!(report.status, CheckStatus::Verified);
///     assert!(report.warnings.is_empty());
/// }
/// ```
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
pub fn check() -> Result<CheckReport, CheckError> {
    check_with(CheckOptions::default())
}

/// Checks every modeled type linked into the running binary, accepting the
/// assumptions that `options` permits.
///
/// It behaves as [`check`] does, except that a permitted assumption counts
/// as a source for its field. When any assumption is registered, a passing
/// result has the status [`CheckStatus::Assumed`] and never
/// [`CheckStatus::Verified`].
///
/// # Errors
///
/// Returns [`CheckError`] with the diagnostics of the first stage that found
/// a problem, including `ECM008` for each assumption that `options` does not
/// permit.
///
/// # Examples
///
/// ```standalone_crate
/// use eventcore::ModelOutput;
/// use eventcore::model::{CheckOptions, CheckStatus, check, check_with};
///
/// // The title is filled in by a SQL view that the model cannot follow.
/// #[derive(ModelOutput)]
/// struct CatalogListing {
///     #[model(assumption = "catalog-view")]
///     title: String,
/// }
///
/// fn main() {
///     let error = check().expect_err("assumptions are rejected by default");
///     assert_eq!(error.diagnostics[0].code, "ECM008");
///
///     let options = CheckOptions::default().allow_assumption("catalog-view");
///     let report = check_with(options).expect("the assumption is permitted");
///     assert_eq!(report.status, CheckStatus::Assumed);
/// }
/// ```
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
pub fn check_with(options: CheckOptions) -> Result<CheckReport, CheckError> {
    check_references(inventory::iter::<Descriptor>.into_iter().collect(), options)
}

/// Checks an explicit set of descriptors and ignores those registered by the
/// running binary.
///
/// The rules and the result are those of [`check_with`]. Use [`Descriptor`]
/// to check a small graph independently of the types linked into the binary.
///
/// ```
/// use eventcore::model::{CheckOptions, CheckStatus, Descriptor, check_descriptors};
///
/// let graph = [
///     Descriptor::field("read_model", "Row.balance", false),
///     Descriptor::assumption("sql", "Row.balance"),
///     Descriptor::field("output", "View.amount", false),
///     Descriptor::mapping("Show", &["Row.balance"], "View.amount", &[false]),
/// ];
/// let report = check_descriptors(&graph, CheckOptions::default().allow_assumption("sql"))?;
/// assert_eq!(report.field_status["View.amount"], CheckStatus::Assumed);
/// # Ok::<(), eventcore::model::CheckError>(())
/// ```
///
/// # Errors
///
/// Returns [`CheckError`] as [`check_with`] does. An empty slice is the
/// error `ECM001`, and a malformed descriptor is `ECM009`.
///
/// **Experimental**, behind `experimental-model-check`: see the
/// [module documentation](self).
#[cfg(feature = "experimental-model-check")]
pub fn check_descriptors(
    descriptors: &[Descriptor],
    options: CheckOptions,
) -> Result<CheckReport, CheckError> {
    check_references(descriptors.iter().collect(), options)
}

#[cfg(feature = "experimental-model-check")]
fn check_references(
    mut descriptors: Vec<&Descriptor>,
    options: CheckOptions,
) -> Result<CheckReport, CheckError> {
    descriptors.sort_by_key(|descriptor| (descriptor.stable_id(), descriptor.location()));

    if descriptors.is_empty() {
        return Err(CheckError {
            diagnostics: vec![diagnostic(
                "ECM001",
                "registry",
                "no modeled descriptors were supplied for checking",
                "enable `experimental-model-check` and link the application model, or supply descriptors to check_descriptors",
            )],
        });
    }

    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut fields = BTreeMap::new();
    let mut mappings: BTreeMap<&str, Vec<&Descriptor>> = BTreeMap::new();
    let mut assumptions: BTreeMap<&str, Vec<&Descriptor>> = BTreeMap::new();
    let mut identifiers = BTreeSet::new();
    let mut assumption_pairs = BTreeSet::new();

    for descriptor in descriptors {
        if let Some(reason) = graph::invalid_descriptor(descriptor) {
            errors.push(diagnostic_at(
                "ECM009",
                descriptor.stable_id(),
                reason,
                "correct the malformed field, mapping or assumption declaration",
                descriptor.location(),
            ));
        }
        if let DescriptorKind::Assumption { name, target, .. } = descriptor.kind {
            if !assumption_pairs.insert((name, target)) {
                errors.push(diagnostic_at(
                    "ECM002",
                    name,
                    format!("duplicate assumption registration for `{target}`"),
                    "register this assumption only once for this field",
                    descriptor.location(),
                ));
            }
        } else if !identifiers.insert(descriptor.stable_id()) {
            errors.push(diagnostic_at(
                "ECM002",
                descriptor.stable_id(),
                "duplicate modeled descriptor registration",
                "give the component or mapping a unique name",
                descriptor.location(),
            ));
        }
        match descriptor.kind {
            DescriptorKind::Field { field, .. } => {
                let _ = fields.insert(field, descriptor);
            }
            DescriptorKind::Mapping { target, .. } => {
                mappings.entry(target).or_default().push(descriptor);
            }
            DescriptorKind::Assumption { target, .. } => {
                assumptions.entry(target).or_default().push(descriptor);
            }
        }
    }

    // Do not evaluate an ambiguous graph or pair sources with an invalid mask.
    if !errors.is_empty() {
        sort_diagnostics(&mut errors);
        return Err(CheckError {
            diagnostics: errors,
        });
    }

    for (target, descriptors) in mappings.iter().chain(&assumptions) {
        if fields.contains_key(target) {
            continue;
        }
        for descriptor in descriptors {
            errors.push(diagnostic_at(
                "ECM005",
                descriptor.stable_id(),
                format!("registration target `{target}` is not a modeled field"),
                "derive a modeled component for the target owner or correct the target path",
                descriptor.location(),
            ));
        }
    }

    let consumers = graph::consumers(&mappings);
    graph::validate(
        &fields,
        &mappings,
        &assumptions,
        &consumers,
        &options,
        &mut errors,
    );
    if !errors.is_empty() {
        sort_diagnostics(&mut errors);
        return Err(CheckError {
            diagnostics: errors,
        });
    }

    let field_status = graph::field_status(
        fields.keys().copied(),
        &consumers,
        assumptions.keys().copied(),
    );
    for (field, descriptor) in &fields {
        let DescriptorKind::Field { root, role, .. } = descriptor.kind else {
            continue;
        };
        if root && !consumers.contains_key(field) {
            warnings.push(diagnostic(
                "ECM102",
                *field,
                "modeled origin is not consumed by any mapping",
                "remove the unused field or add an executable mapping that consumes it",
            ));
        }
        if role == "event" && !consumers.contains_key(field) {
            warnings.push(diagnostic(
                "ECM103",
                *field,
                "modeled event field is not consumed downstream",
                "consume a struct field in a downstream mapping; enum payloads are targets only",
            ));
        }
    }

    let output_exists = fields.values().any(|descriptor| {
        matches!(
            descriptor.kind,
            DescriptorKind::Field { role: "output", .. }
        )
    });
    if !output_exists {
        warnings.push(diagnostic(
            "ECM101",
            "model",
            "the linked model has no modeled output",
            "declare a ModelOutput with at least one field when this model renders a view",
        ));
    }

    sort_diagnostics(&mut warnings);
    Ok(CheckReport {
        field_status,
        status: if assumptions.is_empty() {
            CheckStatus::Verified
        } else {
            CheckStatus::Assumed
        },
        warnings,
    })
}

#[cfg(feature = "experimental-model-check")]
fn diagnostic(
    code: &'static str,
    subject: impl Into<String>,
    message: impl Into<String>,
    help: impl Into<String>,
) -> CheckDiagnostic {
    CheckDiagnostic {
        code,
        subject: subject.into(),
        message: message.into(),
        help: help.into(),
        trace: Vec::new(),
        location: None,
    }
}

#[cfg(feature = "experimental-model-check")]
fn diagnostic_at(
    code: &'static str,
    subject: impl Into<String>,
    message: impl Into<String>,
    help: impl Into<String>,
    location: &'static str,
) -> CheckDiagnostic {
    CheckDiagnostic {
        code,
        subject: subject.into(),
        message: message.into(),
        help: help.into(),
        trace: Vec::new(),
        location: Some(location.to_owned()),
    }
}

#[cfg(feature = "experimental-model-check")]
fn diagnostic_with_trace_at(
    code: &'static str,
    subject: impl Into<String>,
    message: impl Into<String>,
    help: impl Into<String>,
    trace: Vec<String>,
    location: &'static str,
) -> CheckDiagnostic {
    CheckDiagnostic {
        code,
        subject: subject.into(),
        message: message.into(),
        help: help.into(),
        trace,
        location: Some(location.to_owned()),
    }
}

#[cfg(feature = "experimental-model-check")]
fn sort_diagnostics(diagnostics: &mut [CheckDiagnostic]) {
    diagnostics.sort_by(|left, right| {
        left.code
            .cmp(right.code)
            .then_with(|| left.subject.cmp(&right.subject))
            .then_with(|| left.message.cmp(&right.message))
    });
}

/// Checker descriptor registered automatically by modeled derives and mappings.
#[cfg(feature = "experimental-model-check")]
#[doc(hidden)]
pub enum DescriptorKind {
    Field {
        role: &'static str,
        field: &'static str,
        root: bool,
        location: &'static str,
    },
    Mapping {
        name: &'static str,
        sources: &'static [&'static str],
        target: &'static str,
        temporal_sources: &'static [bool],
        location: &'static str,
    },
    Assumption {
        name: &'static str,
        target: &'static str,
        location: &'static str,
    },
}

/// A declaration for [`check_descriptors`]. Derives and mappings register
/// equivalent declarations automatically for [`check`].
///
/// All names must be nonblank. Field labels and mapping names must be unique
/// across both kinds of declaration. Assumptions have their own namespace.
/// Construction does not validate the graph; the checker reports errors.
///
/// **Experimental**, behind `experimental-model-check`.
#[cfg(feature = "experimental-model-check")]
pub struct Descriptor {
    kind: DescriptorKind,
}

#[cfg(feature = "experimental-model-check")]
impl Descriptor {
    /// Declares a field. `role` is `input`, `state`, `command`, `event`,
    /// `read_model`, `effect` or `output`. Use `Owner.field` as the field
    /// label, matching the derive's bare type name and field name. Only
    /// inputs and state may be roots (available without a producer).
    /// A root's registered updates are still checked.
    #[must_use]
    pub const fn field(role: &'static str, field: &'static str, root: bool) -> Self {
        Self::field_at(role, field, root, "<explicit descriptor>")
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn field_at(
        role: &'static str,
        field: &'static str,
        root: bool,
        location: &'static str,
    ) -> Self {
        Self {
            kind: DescriptorKind::Field {
                role,
                field,
                root,
                location,
            },
        }
    }

    /// Declares a named mapping from one or more source labels to `target`.
    /// Declare each field separately. Supply one `temporal_sources` flag per
    /// source, in order: `true` for `previous(...)`, `false` for this step.
    /// A previous value needs a seed independent of previous values.
    #[must_use]
    pub const fn mapping(
        name: &'static str,
        sources: &'static [&'static str],
        target: &'static str,
        temporal_sources: &'static [bool],
    ) -> Self {
        Self::mapping_at(
            name,
            sources,
            target,
            temporal_sources,
            "<explicit descriptor>",
        )
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn mapping_at(
        name: &'static str,
        sources: &'static [&'static str],
        target: &'static str,
        temporal_sources: &'static [bool],
        location: &'static str,
    ) -> Self {
        Self {
            kind: DescriptorKind::Mapping {
                name,
                sources,
                target,
                temporal_sources,
                location,
            },
        }
    }

    /// Declares that the field labeled `target` relies on the named source.
    /// One [`CheckOptions::allow_assumption`] approves every target using
    /// `name`. Register each `(name, target)` pair only once.
    #[must_use]
    pub const fn assumption(name: &'static str, target: &'static str) -> Self {
        Self::assumption_at(name, target, "<explicit descriptor>")
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn assumption_at(
        name: &'static str,
        target: &'static str,
        location: &'static str,
    ) -> Self {
        Self {
            kind: DescriptorKind::Assumption {
                name,
                target,
                location,
            },
        }
    }

    fn stable_id(&self) -> &'static str {
        match self.kind {
            DescriptorKind::Field { field, .. } => field,
            DescriptorKind::Mapping { name, .. } => name,
            DescriptorKind::Assumption { name, .. } => name,
        }
    }

    fn location(&self) -> &'static str {
        match self.kind {
            DescriptorKind::Field { location, .. }
            | DescriptorKind::Mapping { location, .. }
            | DescriptorKind::Assumption { location, .. } => location,
        }
    }
}

#[cfg(feature = "experimental-model-check")]
inventory::collect!(Descriptor);

#[cfg(test)]
#[path = "model.test.rs"]
mod tests;
