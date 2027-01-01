//! `eventcore-check` against the lending library: three commands bound to the
//! slices of `library.teml.yaml`, compared with the document and run against
//! its scenarios.
//!
//! The model follows the tutorial's (`tests/library`) with only the events
//! these three commands need. It uses separate refusal enums; applications
//! with a shared enum can instead select variants via `Binding::with_rejections`.

use std::collections::BTreeSet;

use chrono::{Days, NaiveDate};
// ANCHOR: imports
use eventcore::{Command, CommandError, CommandLogic, Event, NewEvents, StreamId, require};
use eventcore_check::teml::Workflow;
use eventcore_check::{Application, Binding, Example, Fact, Outcome, Scope, probe};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
// ANCHOR_END: imports

// ANCHOR: events
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) enum LibraryEvent {
    MemberJoined {
        #[schemars(with = "String")]
        member: StreamId,
        name: String,
    },
    LoanOpened {
        #[schemars(with = "String")]
        member: StreamId,
        #[schemars(with = "String")]
        copy: StreamId,
        #[schemars(with = "String", extend("format" = "date"))]
        due: NaiveDate,
    },
    CopyAcquired {
        #[schemars(with = "String")]
        copy: StreamId,
        title: String,
    },
    CopyLent {
        #[schemars(with = "String")]
        copy: StreamId,
        #[schemars(with = "String")]
        member: StreamId,
        #[schemars(with = "String", extend("format" = "date"))]
        due: NaiveDate,
    },
}

impl Event for LibraryEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::MemberJoined { member, .. } | Self::LoanOpened { member, .. } => member,
            Self::CopyAcquired { copy, .. } | Self::CopyLent { copy, .. } => copy,
        }
    }

    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}
// ANCHOR_END: events

/// A member may have at most this many loans open at once.
const LOAN_LIMIT: usize = 3;

/// A loan is due this long after the day the copy goes out.
const LOAN_PERIOD: Days = Days::new(21);

#[derive(Command, Deserialize, JsonSchema)]
pub(crate) struct AcquireCopy {
    #[stream]
    #[schemars(with = "String")]
    copy: StreamId,
    title: String,
}

#[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
pub(crate) enum AcquireCopyError {
    #[error("this copy is already in the library")]
    CopyAlreadyAcquired,
}

impl From<AcquireCopyError> for CommandError {
    fn from(error: AcquireCopyError) -> Self {
        CommandError::business_rule_violated(error)
    }
}

impl CommandLogic for AcquireCopy {
    type Event = LibraryEvent;
    /// Whether this copy is already in the library.
    type State = bool;

    fn apply(&self, already_acquired: bool, event: &LibraryEvent) -> bool {
        already_acquired || matches!(event, LibraryEvent::CopyAcquired { .. })
    }

    fn handle(&self, already_acquired: bool) -> Result<NewEvents<LibraryEvent>, CommandError> {
        require!(!already_acquired, AcquireCopyError::CopyAlreadyAcquired);
        Ok(vec![LibraryEvent::CopyAcquired {
            copy: self.copy.clone(),
            title: self.title.clone(),
        }]
        .into())
    }
}

#[derive(Command, Deserialize, JsonSchema)]
pub(crate) struct JoinLibrary {
    #[stream]
    #[schemars(with = "String")]
    member: StreamId,
    name: String,
}

#[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
pub(crate) enum JoinLibraryError {
    #[error("already a member")]
    AlreadyAMember,
}

impl From<JoinLibraryError> for CommandError {
    fn from(error: JoinLibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}

impl CommandLogic for JoinLibrary {
    type Event = LibraryEvent;
    /// Whether this member has already joined.
    type State = bool;

    fn apply(&self, already_joined: bool, event: &LibraryEvent) -> bool {
        already_joined || matches!(event, LibraryEvent::MemberJoined { .. })
    }

    fn handle(&self, already_joined: bool) -> Result<NewEvents<LibraryEvent>, CommandError> {
        require!(!already_joined, JoinLibraryError::AlreadyAMember);
        Ok(vec![LibraryEvent::MemberJoined {
            member: self.member.clone(),
            name: self.name.clone(),
        }]
        .into())
    }
}

// ANCHOR: commands
#[derive(Command, Deserialize, JsonSchema)]
pub(crate) struct LendCopy {
    #[stream]
    #[schemars(with = "String")]
    copy: StreamId,
    #[stream]
    #[schemars(with = "String")]
    member: StreamId,
    #[schemars(with = "String", extend("format" = "date"))]
    today: NaiveDate,
}

/// The refusals of `LendCopy`, and of no other command.
#[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
pub(crate) enum LendCopyError {
    #[error("not a member")]
    NotAMember,
    #[error("the copy is not on the shelf")]
    CopyNotOnShelf,
    #[error("the member already has three open loans")]
    LoanLimitReached,
}

impl From<LendCopyError> for CommandError {
    fn from(error: LendCopyError) -> Self {
        CommandError::business_rule_violated(error)
    }
}

/// Where a copy is, as far as lending needs to know.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum CopyStatus {
    #[default]
    Unknown,
    OnShelf,
    Out {
        member: StreamId,
    },
}

#[derive(Debug, Default)]
pub(crate) struct LendingState {
    copy: CopyStatus,
    is_member: bool,
    open_loans: usize,
}

impl CommandLogic for LendCopy {
    type Event = LibraryEvent;
    type State = LendingState;

    fn apply(&self, mut state: LendingState, event: &LibraryEvent) -> LendingState {
        match event {
            LibraryEvent::MemberJoined { .. } => state.is_member = true,
            LibraryEvent::LoanOpened { .. } => state.open_loans += 1,
            LibraryEvent::CopyAcquired { .. } => state.copy = CopyStatus::OnShelf,
            LibraryEvent::CopyLent { member, .. } => {
                state.copy = CopyStatus::Out {
                    member: member.clone(),
                };
            }
        }
        state
    }

    fn handle(&self, state: LendingState) -> Result<NewEvents<LibraryEvent>, CommandError> {
        require!(state.is_member, LendCopyError::NotAMember);
        require!(
            state.copy == CopyStatus::OnShelf,
            LendCopyError::CopyNotOnShelf
        );
        require!(
            state.open_loans < LOAN_LIMIT,
            LendCopyError::LoanLimitReached
        );
        let Some(due) = self.today.checked_add_days(LOAN_PERIOD) else {
            return Err("the due date is beyond the calendar".into());
        };
        Ok(vec![
            LibraryEvent::CopyLent {
                copy: self.copy.clone(),
                member: self.member.clone(),
                due,
            },
            LibraryEvent::LoanOpened {
                member: self.member.clone(),
                copy: self.copy.clone(),
                due,
            },
        ]
        .into())
    }
}
// ANCHOR_END: commands

// ANCHOR: application
fn library() -> Result<Application, String> {
    let desk: BTreeSet<String> = ["system:CirculationDesk".into()].into();
    let mut app = Application::default();
    app.register(
        "AcquireCopy",
        Binding::command::<AcquireCopy, AcquireCopyError>(
            "AcquireCopy",
            Scope {
                history: ["CopyAcquired".into()].into(),
                outputs: ["CopyAcquired".into()].into(),
                sources: desk.clone(),
                no_op: false,
            },
        )?,
    )?;
    app.register(
        "JoinLibrary",
        Binding::command::<JoinLibrary, JoinLibraryError>(
            "JoinLibrary",
            Scope {
                history: ["MemberJoined".into()].into(),
                outputs: ["MemberJoined".into()].into(),
                sources: desk.clone(),
                no_op: false,
            },
        )?,
    )?;
    app.register(
        "LendCopy",
        Binding::command::<LendCopy, LendCopyError>(
            "LendCopy",
            Scope {
                history: [
                    "MemberJoined".into(),
                    "LoanOpened".into(),
                    "CopyAcquired".into(),
                    "CopyLent".into(),
                ]
                .into(),
                outputs: ["CopyLent".into(), "LoanOpened".into()].into(),
                sources: desk,
                no_op: false,
            },
        )?,
    )?;
    Ok(app)
}
// ANCHOR_END: application

// ANCHOR: pinned
const LIBRARY_TEML: &str = include_str!("library.teml.yaml");

/// The fingerprint the CLI printed for the reviewed document. In a real
/// project this value comes from outside the repository under test.
const REVIEWED: &str = "2884411cccc20f174f19c20418540e3efd3ea539588a4c41ffa0ff8e150f26ef";
// ANCHOR_END: pinned

#[tokio::test]
async fn one_example_runs_against_the_real_command_and_reports_what_it_read() -> Result<(), String>
{
    // Given the application bindings, a member, a copy on the shelf and a
    // second member whose history the decision must not see
    // ANCHOR: single_example
    let app = library()?;
    assert_eq!(app.inspect(), []);

    let lend = app.contract("LendCopy").ok_or("LendCopy is not bound")?;
    assert_eq!(lend.history["CopyLent"]["due"], "date");
    assert!(lend.rejections.contains_key("LoanLimitReached"));

    // When the example is run on a fresh in-memory store
    let execution = app
        .run(
            "LendCopy",
            Example {
                given: vec![
                    Fact::new(
                        "MemberJoined",
                        json!({"member": "member-12", "name": "Ada"}),
                    ),
                    Fact::new("CopyAcquired", json!({"copy": "copy-7", "title": "Dune"})),
                    Fact::new(
                        "MemberJoined",
                        json!({"member": "member-30", "name": "Grace"}),
                    ),
                ],
                when: Some(Fact::new(
                    "LendCopy",
                    json!({"copy": "copy-7", "member": "member-12", "today": "2026-03-02"}),
                )),
            },
        )
        .await?;

    // Then both facts were committed, in order, with the computed due date
    let loan = json!({"copy": "copy-7", "member": "member-12", "due": "2026-03-23"});
    assert_eq!(
        execution.outcome,
        Outcome::Success(vec![
            Fact::new("CopyLent", loan.clone()),
            Fact::new("LoanOpened", loan),
        ])
    );
    // And the command read its two streams and never saw the other member
    let streams: Vec<&str> = execution.trace.reads.iter().map(AsRef::as_ref).collect();
    assert_eq!(streams, ["copy-7", "member-12"]);
    assert_eq!(execution.trace.applied, [1, 0]);
    // ANCHOR_END: single_example
    Ok(())
}

#[test]
fn the_loan_period_is_a_declared_derivation_not_a_copy() -> Result<(), String> {
    // Given both due dates depend on the day the command supplies,
    let source = LIBRARY_TEML.replace(
        "  - LendCopy:",
        "  - LendCopy:\n      x-eventcore-derived:\n        CopyLent: {due: [today]}\n        LoanOpened: {due: [today]}",
    );
    // When checking the revised design without executing it,
    let workflow = Workflow::parse(&source)?;
    // Then no questions remain, but the old review no longer covers this model.
    assert_eq!(workflow.check(), []);
    assert_ne!(workflow.revision(), REVIEWED);
    Ok(())
}

#[tokio::test]
async fn the_reviewed_workflow_matches_the_application_and_every_scenario_passes()
-> Result<(), String> {
    // Given the bindings and the document the library staff reviewed
    // ANCHOR: workflow
    let app = library()?;
    let workflow = Workflow::parse(LIBRARY_TEML)?;

    // When the document is checked, compared and run
    let questions = workflow.check();
    let contract_findings = workflow.compare(&app);
    let report = workflow.run(&app, REVIEWED).await?;

    // Then the design check asks only the two reviewed questions about the
    // computed due date, the contracts agree, and every scenario passes
    assert_eq!(questions.len(), 2);
    assert!(
        questions[0]
            .message
            .starts_with("CopyLent.due: no direct source")
    );
    assert!(
        questions[1]
            .message
            .starts_with("LoanOpened.due: no direct source")
    );
    assert_eq!(contract_findings, []);
    assert_eq!(report.findings, []);
    assert_eq!((report.passed, report.total), (8, 8));
    assert!(report.unexercised_history.is_empty());
    assert!(report.coverage.iter().all(|row| row.passed));
    // ANCHOR_END: workflow

    // And a revision other than the reviewed one is refused before any code runs
    assert!(
        workflow
            .run(&app, "not-the-reviewed-revision")
            .await
            .is_err()
    );
    Ok(())
}

// ANCHOR: private_adapter
fn event(fact: &Fact) -> Result<LibraryEvent, String> {
    serde_json::from_value(json!({ fact.name.as_str(): fact.data }))
        .map_err(|error| format!("{}: {error}", fact.name))
}

fn logical(event: &LibraryEvent) -> Result<Fact, String> {
    match serde_json::to_value(event).map_err(|error| error.to_string())? {
        serde_json::Value::Object(tagged) if tagged.len() == 1 => tagged
            .into_iter()
            .next()
            .map(|(name, data)| Fact::new(name, data))
            .ok_or_else(|| "empty event".to_owned()),
        _ => Err("expected an externally tagged event".to_owned()),
    }
}

async fn lend(example: &Example) -> Result<Outcome, String> {
    let when = example.when.as_ref().ok_or("LendCopy needs a When")?;
    let command: LendCopy =
        serde_json::from_value(when.data.clone()).map_err(|error| error.to_string())?;
    let given = example.given.iter().map(event).collect::<Result<_, _>>()?;

    let observation = probe::command(command, given).await?;
    match observation.result {
        Ok(committed) => committed
            .iter()
            .map(logical)
            .collect::<Result<_, _>>()
            .map(Outcome::Success),
        Err(CommandError::BusinessRuleViolation(error)) => {
            let refusal = error
                .downcast_ref::<LendCopyError>()
                .ok_or("unexpected rejection type")?;
            let name = serde_json::to_value(refusal).map_err(|error| error.to_string())?;
            Ok(Outcome::Rejected(Fact::new(
                name.as_str().ok_or("expected a unit variant")?,
                json!({}),
            )))
        }
        Err(other) => Err(other.to_string()),
    }
}

#[tokio::test]
async fn a_hand_written_adapter_checks_one_slice_of_the_reviewed_workflow() -> Result<(), String> {
    // Given the reviewed workflow
    let workflow = Workflow::parse(LIBRARY_TEML)?;

    // When each LendCopy scenario is run through the adapter
    let scenarios = workflow.scenarios("LendCopy", REVIEWED)?;
    assert_eq!(scenarios.len(), 4);
    for scenario in scenarios {
        let actual = lend(scenario.input()).await?;

        // Then the committed result matches what the scenario asserts
        scenario
            .check_outcome(&actual)
            .map_err(|message| format!("{}: {message}", scenario.location()))?;
    }
    Ok(())
}
// ANCHOR_END: private_adapter
