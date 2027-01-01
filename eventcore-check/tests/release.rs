#![cfg(feature = "experimental-teml")]

use eventcore_check::{Application, Binding, Scope, teml::Workflow};
use eventcore_types::{
    CommandError, CommandLogic, CommandStreams, Event, NewEvents, Projector, StreamDeclarations,
    StreamId, StreamPosition,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
struct RecordRelease {
    #[schemars(with = "String")]
    release: StreamId,
    committed_at: String,
    deployed_at: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
struct PublishRelease {
    #[schemars(with = "String")]
    release: StreamId,
    deployed_at: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
enum ReleaseEvent {
    ReleaseRecorded(RecordRelease),
    ReleasePublished(PublishRelease),
}

impl Event for ReleaseEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::ReleaseRecorded(record) => &record.release,
            Self::ReleasePublished(publication) => &publication.release,
        }
    }
    fn event_type_name() -> &'static str {
        "ReleaseEvent"
    }
}

#[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
enum NoRejection {}

struct Append(ReleaseEvent);

impl CommandStreams for Append {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.0.stream_id().clone())
    }
}

impl CommandLogic for Append {
    type Event = ReleaseEvent;
    type State = ();

    fn apply(&self, (): (), _: &ReleaseEvent) {}

    fn handle(&self, (): ()) -> Result<NewEvents<ReleaseEvent>, CommandError> {
        Ok(vec![self.0.clone()].into())
    }
}

struct LatestRelease<const USE_COMMIT_TIME: bool>;

impl<const USE_COMMIT_TIME: bool> Projector for LatestRelease<USE_COMMIT_TIME> {
    type Event = ReleaseEvent;
    type Context = Option<PublishRelease>;
    type Error = std::convert::Infallible;

    fn name(&self) -> &str {
        "LatestRelease"
    }

    fn apply(
        &mut self,
        event: ReleaseEvent,
        _: StreamPosition,
        latest: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        if let ReleaseEvent::ReleaseRecorded(record) = event {
            *latest = Some(PublishRelease {
                release: record.release,
                deployed_at: if USE_COMMIT_TIME {
                    record.committed_at
                } else {
                    record.deployed_at
                },
            });
        }
        Ok(())
    }
}

#[derive(Serialize, JsonSchema)]
enum Work {
    PublishRelease(PublishRelease),
}

fn application<const USE_COMMIT_TIME: bool>() -> Result<Application, String> {
    let mut app = Application::default();
    app.register(
        "RecordRelease",
        Binding::command_from::<RecordRelease, Append, NoRejection>(
            "RecordRelease",
            Scope {
                outputs: ["ReleaseRecorded".into()].into(),
                sources: ["system:Pipeline".into()].into(),
                ..Scope::default()
            },
            |record| Ok(Append(ReleaseEvent::ReleaseRecorded(record))),
        )?,
    )?;
    let history = std::collections::BTreeSet::from(["ReleaseRecorded".into()]);
    app.register(
        "ShowRelease",
        Binding::view(
            "LatestRelease",
            history.clone(),
            || LatestRelease::<USE_COMMIT_TIME>,
            |latest| latest.ok_or_else(|| "no release".into()),
        )?,
    )?;
    let sources = std::collections::BTreeSet::from(["automation:Announcer".into()]);
    app.register(
        "AnnounceRelease",
        Binding::automation(
            Scope {
                history,
                sources: sources.clone(),
                outputs: ["PublishRelease".into()].into(),
                no_op: true,
            },
            || LatestRelease::<USE_COMMIT_TIME>,
            |latest| Ok(latest.into_iter().map(Work::PublishRelease).collect()),
        )?,
    )?;
    app.register(
        "PublishHandler",
        Binding::command_from::<PublishRelease, Append, NoRejection>(
            "PublishRelease",
            Scope {
                sources,
                outputs: ["ReleasePublished".into()].into(),
                ..Scope::default()
            },
            |publication| Ok(Append(ReleaseEvent::ReleasePublished(publication))),
        )?,
    )?;
    Ok(app)
}

const WITH_HANDLER: &str = "      x-eventcore-handler:
        name: PublishHandler
        specs:
          - name: publish selected work
            given: []
            when: {PublishRelease: {release: v1, deployed_at: '2026-11-30T10:00:00Z'}}
            then: [{ReleasePublished: {release: v1, deployed_at: '2026-11-30T10:00:00Z'}}]
";

#[tokio::test]
async fn a_separate_automation_decision_grounds_history_and_runs_the_real_handler()
-> Result<(), String> {
    // Given separate selection and handler examples on one automation slice,
    let source = format!(
        "{}\n{WITH_HANDLER}",
        include_str!("fixtures/release.teml.yaml")
    );
    let workflow = Workflow::parse(&source)?;
    let app = application::<false>()?;
    // When checking the design, contracts and executable examples independently,
    assert_eq!(workflow.check_exact_givens(), []);
    assert_eq!(workflow.compare(&app), []);
    let report = workflow.run(&app, workflow.revision()).await?;
    // Then the fifth example exercised the handler, not a second selection.
    assert_eq!(report.findings, []);
    assert_eq!((report.passed, report.total), (5, 5));
    assert!(
        report
            .traces
            .contains_key(&("PublishHandler".to_owned(), 0))
    );
    assert!(report.coverage.iter().all(|v| v.passed));
    let wrong = Workflow::parse(&source.replace(
        "then: [{ReleasePublished: {release: v1",
        "then: [{ReleasePublished: {release: v2",
    ))?;
    let failures = wrong.run(&app, wrong.revision()).await?.findings;
    assert_eq!(failures.len(), 1);
    assert!(failures[0].at.contains("x-eventcore-handler"));
    Ok(())
}

#[test]
fn an_automation_cannot_supply_the_history_needed_to_select_its_own_command() {
    // Given a selector whose only nonempty choice depends on the handler's event,
    let cycle = r#"apiVersion: teml.org/v-beta-001
automations: [{Worker: {}}]
views: [{Queue: {id: s}}]
slices:
  - Observe:
      view: Queue
      readBy: [{automation: Worker}]
      specs:
        - name: observe processed work
          given: [{Processed: {id: one}}]
          then: [{Queue: {id: one}}]
  - Select:
      trigger: {automation: Worker}
      command: {Process: {id: s}}
      events: [{Processed: {id: s}}]
      views: [Queue]
      specs:
        - name: no work
          given: []
          then: []
        - name: process again
          given: [{Processed: {id: one}}]
          then: [{Process: {id: one}}]
      x-eventcore-handler:
        name: Handle
        specs:
          - name: process work
            given: []
            when: {Process: {id: one}}
            then: [{Processed: {id: one}}]"#;
    // When the decision itself has no prerequisites, neither the empty selection
    // nor the decision establishes the missing first selection.
    let workflow = Workflow::parse(cycle).unwrap();
    assert!(
        workflow
            .check()
            .iter()
            .any(|f| f.message.contains("Processed: no grounded"))
    );
    assert!(
        workflow
            .check_exact_givens()
            .iter()
            .any(|f| f.message.contains("Processed: no grounded Then"))
    );
}

#[test]
fn automated_history_requires_a_grounded_decision_not_just_work_selection() {
    // Given a command that depends on the result of a selected command,
    let source = format!(
        "{}\n{WITH_HANDLER}  - Archive:
      trigger: {{system: Pipeline}}
      command: {{Archive: {{release: s}}}}
      events: [{{Archived: {{release: s}}}}]
      specs:
        - name: archive publication
          given: [{{ReleasePublished: {{release: v1, deployed_at: '2026-11-30T10:00:00Z'}}}}]
          when: {{Archive: {{release: v1}}}}
          then: [{{Archived: {{release: v1}}}}]",
        include_str!("fixtures/release.teml.yaml")
    );
    // Then only an actual handler decision supplies the exact Given.
    let workflow = Workflow::parse(&source).unwrap();
    assert_eq!(workflow.check(), []);
    assert_eq!(workflow.check_exact_givens(), []);
    // A different selection still grounds the command by name, but not the
    // exact decision used to establish the downstream history.
    let mismatch = Workflow::parse(&source.replace(
        "            - PublishRelease: {release: v1",
        "            - PublishRelease: {release: v2",
    ))
    .unwrap();
    assert!(
        !mismatch
            .check()
            .iter()
            .any(|f| f.message.contains("ReleasePublished: no grounded"))
    );
    assert!(
        mismatch
            .check_exact_givens()
            .iter()
            .any(|f| f.message.contains("ReleasePublished: no grounded Then"))
    );
    let cycle = source.replace(
        "            given: []\n            when: {PublishRelease",
        "            given: [{Archived: {release: v1}}]\n            when: {PublishRelease",
    );
    assert!(
        Workflow::parse(&cycle)
            .unwrap()
            .check()
            .iter()
            .any(|f| f.message.contains("ReleasePublished: no grounded"))
    );
    for invalid in [
        source.replace("name: PublishHandler", "name: Archive"),
        source.replace("name: PublishHandler", "name: AnnounceRelease"),
        source.replace("when: {PublishRelease", "when: {Wrong"),
        source.replace("then: [{ReleasePublished", "then: [{PublishRelease"),
        source.replace(
            "        name: PublishHandler",
            "        wrong: PublishHandler",
        ),
    ] {
        assert!(Workflow::parse(&invalid).is_err());
    }
}

#[tokio::test]
async fn release_examples_catch_the_wrong_timestamp_source() -> Result<(), String> {
    // Given two equally well-wired applications
    let workflow = Workflow::parse(include_str!("fixtures/release.teml.yaml"))?;
    let correct = application::<false>()?;
    let wrong = application::<true>()?;
    assert_eq!(workflow.compare(&correct), []);
    assert_eq!(workflow.compare(&wrong), []);

    // When the view and automation replay the same workflow
    let good = workflow.run(&correct, workflow.revision()).await?;
    let bad = workflow.run(&wrong, workflow.revision()).await?;

    // Then only the view and nonempty work selection expose the wrong source
    assert_eq!(good.findings, []);
    assert_eq!(good.total, 4);
    assert_eq!(good.passed, good.total);
    assert_eq!(bad.passed + 2, good.total);
    assert_eq!(bad.findings.len(), 2, "{:?}", bad.findings);
    for slice in ["ShowRelease", "AnnounceRelease"] {
        assert!(
            bad.findings.iter().any(
                |finding| finding.at.contains(slice) && finding.message.contains("deployed_at")
            )
        );
    }
    Ok(())
}
