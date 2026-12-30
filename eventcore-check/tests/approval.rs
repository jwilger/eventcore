#![cfg(feature = "experimental-check")]

use eventcore_check::{Application, Binding, Example, Fact, Outcome, Scope};
use eventcore_types::{
    CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations, StreamId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
enum ChangeEvent {
    EvidenceRecorded {
        #[schemars(with = "String")]
        change: StreamId,
        revision: String,
    },
    RevisionApproved {
        #[schemars(with = "String")]
        change: StreamId,
        revision: String,
    },
}

impl Event for ChangeEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::EvidenceRecorded { change, .. } | Self::RevisionApproved { change, .. } => change,
        }
    }

    fn event_type_name() -> &'static str {
        "ChangeEvent"
    }
}

#[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
enum NoRejection {}

#[derive(Deserialize, JsonSchema)]
struct RecordEvidence {
    #[schemars(with = "String")]
    change: StreamId,
    revision: String,
}

impl CommandStreams for RecordEvidence {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.change.clone())
    }
}

impl CommandLogic for RecordEvidence {
    type Event = ChangeEvent;
    type State = ();

    fn apply(&self, (): (), _: &ChangeEvent) {}

    fn handle(&self, (): ()) -> Result<NewEvents<ChangeEvent>, CommandError> {
        Ok(vec![ChangeEvent::EvidenceRecorded {
            change: self.change.clone(),
            revision: self.revision.clone(),
        }]
        .into())
    }
}

#[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
enum ApprovalError {
    #[error("no passing checks for this revision")]
    MissingEvidence,
}

#[derive(Deserialize, JsonSchema)]
struct ApproveRevision {
    #[schemars(with = "String")]
    change: StreamId,
    revision: String,
}

impl CommandStreams for ApproveRevision {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.change.clone())
    }
}

impl CommandLogic for ApproveRevision {
    type Event = ChangeEvent;
    type State = bool;

    fn apply(&self, checked: bool, event: &ChangeEvent) -> bool {
        checked
            || matches!(event, ChangeEvent::EvidenceRecorded { revision, .. } if revision == &self.revision)
    }

    fn handle(&self, checked: bool) -> Result<NewEvents<ChangeEvent>, CommandError> {
        if !checked {
            return Err(CommandError::business_rule_violated(
                ApprovalError::MissingEvidence,
            ));
        }
        Ok(vec![ChangeEvent::RevisionApproved {
            change: self.change.clone(),
            revision: self.revision.clone(),
        }]
        .into())
    }
}

fn application() -> Result<Application, String> {
    let mut app = Application::default();
    app.register(
        "RecordEvidence",
        Binding::command::<RecordEvidence, NoRejection>(
            "RecordEvidence",
            Scope {
                outputs: ["EvidenceRecorded".into()].into(),
                sources: ["system:BuildServer".into()].into(),
                ..Scope::default()
            },
        )?,
    )?;
    app.register(
        "ApproveRevision",
        Binding::command::<ApproveRevision, ApprovalError>(
            "ApproveRevision",
            Scope {
                history: ["EvidenceRecorded".into()].into(),
                outputs: ["RevisionApproved".into()].into(),
                sources: ["system:ReviewService".into()].into(),
                ..Scope::default()
            },
        )?,
    )?;
    Ok(app)
}

fn fact(name: &str, revision: &str) -> Fact {
    Fact::new(name, json!({"change": "change-1", "revision": revision}))
}

#[tokio::test]
async fn only_matching_evidence_authorizes_approval() -> Result<(), String> {
    // Given a checked revision from the registered producer
    let app = application()?;
    assert_eq!(app.inspect(), []);
    let approval = app.contract("ApproveRevision").ok_or("missing approval")?;
    assert_eq!(approval.history["EvidenceRecorded"]["revision"], "s");
    assert!(approval.rejections.contains_key("MissingEvidence"));
    let recorded = app
        .run(
            "RecordEvidence",
            Example {
                given: vec![],
                when: Some(fact("RecordEvidence", "rev-1")),
            },
        )
        .await?;
    let Outcome::Success(given) = recorded.outcome else {
        panic!("expected evidence")
    };
    assert_eq!(given, [fact("EvidenceRecorded", "rev-1")]);

    // When the same history is replayed for two different requested revisions
    for (revision, expected) in [
        (
            "rev-1",
            Outcome::Success(vec![fact("RevisionApproved", "rev-1")]),
        ),
        (
            "rev-2",
            Outcome::Rejected(Fact::new("MissingEvidence", json!({}))),
        ),
    ] {
        let result = app
            .run(
                "ApproveRevision",
                Example {
                    given: given.clone(),
                    when: Some(fact("ApproveRevision", revision)),
                },
            )
            .await?;
        // Then both decisions read the evidence, but only the first succeeds
        assert_eq!(result.trace.applied, [0]);
        assert_eq!(result.outcome, expected);
    }
    Ok(())
}

#[tokio::test]
async fn even_ignored_history_must_be_in_scope() -> Result<(), String> {
    // Given a producer scoped to an empty history
    let app = application()?;
    // When an earlier check reaches its fold
    let result = app
        .run(
            "RecordEvidence",
            Example {
                given: vec![fact("EvidenceRecorded", "rev-1")],
                when: Some(fact("RecordEvidence", "rev-2")),
            },
        )
        .await;
    // Then ignoring the fact does not bypass the scope check
    assert_eq!(
        result.err().as_deref(),
        Some("undeclared history reached fold: EvidenceRecorded")
    );
    Ok(())
}

#[cfg(feature = "experimental-teml")]
#[tokio::test]
async fn approval_specs_detect_wrong_revision() -> Result<(), String> {
    use eventcore_check::teml::Workflow;

    // Given a workflow matching the executable contracts
    let app = application()?;
    let yaml = include_str!("fixtures/approval.teml.yaml");
    let workflow = Workflow::parse(yaml)?;
    assert_eq!(workflow.check(), []);
    assert_eq!(workflow.compare(&app), []);
    // When run against a pin from outside the candidate (fixture only; real
    // approvals should be controlled separately from the code under test).
    const REVIEWED: &str = "e9a49c5f10ee4411deb8e393ef4dd68bb1b29a72c1351ded4063e86bee869604";
    let report = workflow.run(&app, REVIEWED).await?;
    // Then all examples pass, including the rejection
    assert_eq!(report.findings, []);
    assert_eq!((report.passed, report.total), (3, 3));
    assert!(report.unexercised_history.is_empty());
    assert!(report.coverage.iter().all(|row| row.passed));

    // Request an unchecked revision but keep the original success expectation.
    let mutated = Workflow::parse(&yaml.replace(
        "ApproveRevision: {change: change-1, revision: rev-1}",
        "ApproveRevision: {change: change-1, revision: rev-2}",
    ))?;
    assert_ne!(mutated.revision(), workflow.revision());
    assert!(mutated.run(&app, REVIEWED).await.is_err());
    let report = mutated.run(&app, mutated.revision()).await?;
    assert_eq!((report.passed, report.total), (2, 3));
    assert!(!report.findings.is_empty());
    Ok(())
}
