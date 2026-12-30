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
