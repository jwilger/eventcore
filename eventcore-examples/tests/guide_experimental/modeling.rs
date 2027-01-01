//! The modeling layer and model check, applied to the lending library's
//! "acquire a copy" slice: a form is turned into a command, the command
//! records `CopyAcquired`, and a projection lists the title in the catalog.

use std::convert::Infallible;

// ANCHOR: imports
use eventcore::model::{
    CheckStatus, InMemoryProjectionSink, ModelCommandLogic, ModelEffectApplication,
    ModelProjection, ModelView, Modeled, ModeledEvents, ProjectionAction,
    StreamIdentity as AsStreamId, check, checked_projection,
};
use eventcore::{
    CommandError, Event, ModelCommand, ModelEffect, ModelEvent, ModelInput, ModelOutput,
    ModelReadModel, ModelState, ProjectionConfig, RetryPolicy, StreamId, StreamIdentity,
    StreamPosition, execute, mapping, require, run_projection,
};
// ANCHOR_END: imports
use eventcore_memory::InMemoryEventStore;
use serde::{Deserialize, Serialize};

// ANCHOR: stream_identity
/// The stream of one physical copy, `copy-<id>`.
#[derive(Clone, Debug, PartialEq, Eq, StreamIdentity)]
pub(crate) struct CopyStream(StreamId);
// ANCHOR_END: stream_identity

// ANCHOR: input
/// What the acquisitions desk types in. Both values enter the system here.
#[derive(ModelInput)]
pub(crate) struct AcquisitionForm {
    #[model(origin = external)]
    copy: CopyStream,
    #[model(origin = external)]
    title: String,
}
// ANCHOR_END: input

// ANCHOR: command
#[derive(ModelCommand)]
pub(crate) struct AcquireCopy {
    #[stream]
    copy: CopyStream,
    title: String,
}

#[derive(Debug, thiserror::Error)]
#[error("a title cannot be blank")]
pub(crate) struct BlankTitle;

fn non_blank_title(title: &str) -> Result<String, BlankTitle> {
    let title = title.trim();
    if title.is_empty() {
        return Err(BlankTitle);
    }
    Ok(title.to_owned())
}

mapping! { FormCopy: AcquisitionForm.copy => AcquireCopy.copy using clone; }
mapping! {
    FormTitle: AcquisitionForm.title => AcquireCopy.title
        using try non_blank_title, error = BlankTitle;
}
// ANCHOR_END: command

// ANCHOR: event
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ModelEvent)]
pub(crate) struct CopyAcquired {
    copy: StreamId,
    title: String,
}

impl Event for CopyAcquired {
    fn stream_id(&self) -> &StreamId {
        &self.copy
    }

    fn event_type_name() -> &'static str {
        "CopyAcquired"
    }
}

fn copy_stream_id(copy: &CopyStream) -> StreamId {
    copy.as_stream_id().clone()
}

mapping! { CommandCopy: AcquireCopy.copy => CopyAcquired.copy using copy_stream_id; }
mapping! { CommandTitle: AcquireCopy.title => CopyAcquired.title using clone; }
// ANCHOR_END: event

// ANCHOR: state
#[derive(ModelState)]
pub(crate) struct ShelfState {
    #[model(absence)]
    title: Option<String>,
}

fn recorded_title(title: &str) -> Option<String> {
    Some(title.to_owned())
}

mapping! { AcquiredTitle: CopyAcquired.title => ShelfState.title using recorded_title; }
// ANCHOR_END: state

/// A business rule that a command refused to break.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LibraryError {
    #[error("this copy is already in the library")]
    CopyAlreadyAcquired,
}

impl From<LibraryError> for CommandError {
    fn from(error: LibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}

// ANCHOR: command_logic
impl ModelCommandLogic for AcquireCopy {
    type Event = CopyAcquired;
    type State = ShelfState;

    fn evolve(&self, _state: Modeled<ShelfState>, event: &CopyAcquired) -> Modeled<ShelfState> {
        ShelfState::model_builder()
            .title(AcquiredTitle::apply(event))
            .build()
    }

    fn decide(
        &self,
        state: Modeled<ShelfState>,
    ) -> Result<ModeledEvents<CopyAcquired>, CommandError> {
        require!(
            state.as_ref().title.is_none(),
            LibraryError::CopyAlreadyAcquired
        );
        Ok(ModeledEvents::one(
            CopyAcquired::model_builder()
                .copy(CommandCopy::apply(self))
                .title(CommandTitle::apply(self))
                .build(),
        ))
    }
}
// ANCHOR_END: command_logic

// ANCHOR: read_model
/// The catalog starts empty. A generated input gives that starting value a
/// declared source.
#[derive(ModelInput)]
pub(crate) struct EmptyCatalog {
    #[model(origin = generated)]
    titles: Vec<String>,
}

#[derive(Clone, ModelReadModel)]
pub(crate) struct Catalog {
    titles: Vec<String>,
}

mapping! { StartEmpty: EmptyCatalog.titles => Catalog.titles using clone; }

/// The change one `CopyAcquired` makes to the catalog.
#[derive(ModelEffect)]
pub(crate) struct TitleShelved {
    title: String,
}

fn with_title(titles: &[String], title: &str) -> Vec<String> {
    let mut titles = titles.to_vec();
    titles.push(title.to_owned());
    titles
}

mapping! { ShelvedTitle: CopyAcquired.title => TitleShelved.title using clone; }
mapping! {
    AddTitle: (previous(Catalog.titles), TitleShelved.title) => Catalog.titles
        using with_title;
}

impl ModelEffectApplication<Catalog> for TitleShelved {
    fn apply_to(self, previous: Modeled<Catalog>) -> Modeled<Catalog> {
        Catalog::model_builder()
            .titles(AddTitle::apply((previous.as_ref(), &self)))
            .build()
    }
}
// ANCHOR_END: read_model

// ANCHOR: projection
pub(crate) struct CatalogProjection;

impl ModelProjection for CatalogProjection {
    type Event = CopyAcquired;
    type Effect = TitleShelved;
    type Error = Infallible;

    fn name(&self) -> &str {
        "catalog"
    }

    fn project(
        &mut self,
        event: CopyAcquired,
        _position: StreamPosition,
    ) -> Result<ProjectionAction<TitleShelved>, Infallible> {
        Ok(ProjectionAction::Apply(
            TitleShelved::model_builder()
                .title(ShelvedTitle::apply(&event))
                .build(),
        ))
    }
}
// ANCHOR_END: projection

// ANCHOR: output
#[derive(ModelOutput)]
pub(crate) struct CatalogListing {
    titles: Vec<String>,
}

mapping! { ListedTitles: Catalog.titles => CatalogListing.titles using clone; }

pub(crate) struct CatalogPage;

impl ModelView for CatalogPage {
    type ReadModel = Catalog;
    type Output = CatalogListing;

    fn render(&self, model: &Modeled<Catalog>) -> Modeled<CatalogListing> {
        CatalogListing::model_builder()
            .titles(ListedTitles::apply(model.as_ref()))
            .build()
    }
}
// ANCHOR_END: output

fn copy_stream(id: &str) -> CopyStream {
    CopyStream(StreamId::try_new(format!("copy-{id}")).expect("valid stream id"))
}

// ANCHOR: build_command
fn acquire(
    copy: CopyStream,
    title: &str,
) -> Result<eventcore::model::ModeledCommand<AcquireCopy>, BlankTitle> {
    let form = AcquisitionForm::model_builder()
        .copy(copy)
        .title(title.to_owned())
        .build();
    Ok(AcquireCopy::model_builder()
        .copy(FormCopy::apply(form.as_ref()))
        .title(FormTitle::apply(form.as_ref())?)
        .build())
}
// ANCHOR_END: build_command

fn empty_catalog() -> Modeled<Catalog> {
    let seed = EmptyCatalog::model_builder().titles(Vec::new()).build();
    Catalog::model_builder()
        .titles(StartEmpty::apply(seed.as_ref()))
        .build()
}

#[tokio::test]
async fn a_modeled_command_and_projection_run_through_the_stable_api() {
    // Given an empty library
    let store = InMemoryEventStore::new();

    // When the desk acquires a copy through the modeled command
    // ANCHOR: run
    let command = acquire(copy_stream("7"), "  Dune ").expect("the title is not blank");
    let response = execute(&store, command, RetryPolicy::new())
        .await
        .expect("the copy is new to the library");
    assert_eq!(response.attempts(), 1);

    let sink = InMemoryProjectionSink::new(empty_catalog());
    run_projection(
        checked_projection(CatalogProjection, sink.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the catalog projection catches up");

    let listing = CatalogPage.render(&sink.state());
    assert_eq!(listing.as_ref().titles, ["Dune"]);
    // ANCHOR_END: run

    // And the same copy cannot be acquired twice, which shows that `evolve`
    // rebuilt the state from the stored event
    let again = acquire(copy_stream("7"), "Dune").expect("the title is not blank");
    let error = execute(&store, again, RetryPolicy::new())
        .await
        .expect_err("the copy is already in the library");
    assert!(matches!(error, CommandError::BusinessRuleViolation(_)));
}

#[test]
fn a_fallible_mapping_rejects_the_value_before_a_command_exists() {
    // Given a form with a blank title
    // When the command is assembled
    let result = acquire(copy_stream("8"), "   ");

    // Then the mapping's own error type is returned and no command was built
    assert!(matches!(result, Err(BlankTitle)));
}

#[test]
fn the_model_check_verifies_the_graph_and_reports_two_warnings() {
    // Given the model declared in this test binary
    // When the check runs over every linked descriptor
    // ANCHOR: check
    let report = check().expect("every modeled field has a declared source");
    assert_eq!(report.status, CheckStatus::Verified);

    let warnings: Vec<(&str, &str)> = report
        .warnings
        .iter()
        .map(|warning| (warning.code, warning.subject.as_str()))
        .collect();
    assert_eq!(
        warnings,
        [
            ("ECM102", "ShelfState.title"),
            ("ECM103", "CopyAcquired.copy"),
        ]
    );
    // ANCHOR_END: check
}

#[test]
fn a_verified_graph_does_not_constrain_how_values_are_built() {
    // Given a listing assembled without any mapping
    // ANCHOR: bypass
    let invented = Modeled::from_built(CatalogListing {
        titles: vec!["A title nobody acquired".to_owned()],
    });
    assert_eq!(invented.as_ref().titles.len(), 1);

    let report = check().expect("the declared graph is unchanged");
    assert_eq!(report.status, CheckStatus::Verified);
    // ANCHOR_END: bypass
}
