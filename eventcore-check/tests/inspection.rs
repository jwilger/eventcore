#![cfg(feature = "experimental-check")]

use std::collections::BTreeSet;
use std::sync::LazyLock;

use eventcore_check::{Application, Binding, Example, Fact, Outcome, Scope};
use eventcore_types::{
    CommandError, CommandLogic, CommandStreams, Event, NewEvents, Projector, StreamDeclarations,
    StreamId, StreamPosition,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

static STREAM: LazyLock<StreamId> = LazyLock::new(|| StreamId::try_new("jobs".to_owned()).unwrap());

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
enum Job {
    Started,
    Scheduled {
        #[serde(rename(serialize = "priority", deserialize = "level"))]
        priority: u8,
    },
    #[serde(rename(serialize = "Final", deserialize = "Ended"))]
    Ended,
    Queued {
        rank: Option<u8>,
    },
}

impl Event for Job {
    fn stream_id(&self) -> &StreamId {
        &STREAM
    }
    fn event_type_name() -> &'static str {
        "job"
    }
}

#[derive(Debug, Serialize, JsonSchema, thiserror::Error)]
enum Failure {
    #[error("already started")]
    #[serde(rename(serialize = "Busy", deserialize = "Taken"))]
    AlreadyStarted,
}

#[derive(Deserialize, JsonSchema)]
struct Start {
    #[serde(rename(serialize = "unused", deserialize = "priority"))]
    #[serde(default)]
    level: u8,
}

impl CommandStreams for Start {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(STREAM.clone())
    }
}

impl CommandLogic for Start {
    type State = bool;
    type Event = Job;
    fn apply(&self, _: bool, _: &Job) -> bool {
        true
    }
    fn handle(&self, started: bool) -> Result<NewEvents<Job>, CommandError> {
        if started && self.level == 0 {
            return Err(CommandError::business_rule_violated(
                Failure::AlreadyStarted,
            ));
        }
        Ok(vec![Job::Started].into())
    }
}

struct Jobs;
impl Projector for Jobs {
    type Event = Job;
    type Context = bool;
    type Error = &'static str;
    fn name(&self) -> &str {
        "jobs"
    }
    fn apply(&mut self, _: Job, _: StreamPosition, state: &mut bool) -> Result<(), Self::Error> {
        *state = true;
        Ok(())
    }
}

#[derive(Serialize, JsonSchema)]
struct Status {
    #[serde(rename(serialize = "active", deserialize = "running"))]
    started: bool,
    #[serde(skip_serializing)]
    _private: bool,
}

#[derive(Serialize, JsonSchema)]
enum Work<T> {
    #[serde(rename(serialize = "Start", deserialize = "Other"))]
    Launch { priority: T },
}

fn scope(output: &str) -> Scope {
    Scope {
        history: BTreeSet::from(["Started".into()]),
        outputs: BTreeSet::from([output.into()]),
        sources: BTreeSet::from(["automation:Scheduler".into()]),
        no_op: false,
    }
}

fn register_change(app: &mut Application) {
    app.register(
        "handler",
        Binding::command::<Start, Failure>("Start", scope("Started")).unwrap(),
    )
    .unwrap();
}

#[test]
fn a_handler_needs_the_named_automation_issuing_that_command() {
    // Given a handler whose only authorized source is Scheduler.
    let mut app = Application::default();
    register_change(&mut app);
    let missing = "missing automation:Scheduler issuing Start";
    assert_eq!(app.inspect()[0].message, missing);
    // When another automation can issue the right command, and the
    // Scheduler itself is present but doesn't issue this one.
    for (name, source, commands) in [
        ("other", "automation:Other", true),
        ("idle", "automation:Scheduler", false),
    ] {
        let mut limits = scope("Start");
        limits.sources = [source.into()].into();
        if !commands {
            limits.outputs.clear();
        }
        app.register(
            name,
            Binding::automation(limits, || Jobs, |_| Ok(Vec::<Work<u8>>::new())).unwrap(),
        )
        .unwrap();
    }
    // Then neither direction of the mismatch is hidden by matching schemas.
    let issues = app.inspect();
    assert!(
        issues
            .iter()
            .any(|i| i.at == "handler" && i.message == missing)
    );
    assert!(
        issues
            .iter()
            .any(|i| i.at == "other" && i.message.contains("automation:Other"))
    );
}

#[tokio::test]
async fn view_and_automation_wire_to_a_separately_registered_command() {
    // Given a view and automation with no registered command handler
    let mut app = Application::default();
    app.register(
        "status",
        Binding::view(
            "Status",
            scope("Started").history,
            || Jobs,
            |started| {
                Ok(Status {
                    started,
                    _private: false,
                })
            },
        )
        .unwrap(),
    )
    .unwrap();
    app.register(
        "schedule",
        Binding::automation(
            scope("Start"),
            || Jobs,
            |_| Ok(vec![Work::Launch { priority: 0u8 }]),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(app.inspect().iter().any(|f| f.at == "schedule"
        && f.message.contains("for Start")
        && f.message.contains("handler")));
    // When a different slice handles the serialized command name
    register_change(&mut app);
    assert_eq!(app.inspect(), []);
    let Outcome::Success(work) = app
        .run("schedule", Example::default())
        .await
        .unwrap()
        .outcome
    else {
        panic!("expected work")
    };
    let mut example = Example {
        given: vec![],
        when: Some(work[0].clone()),
    };
    // Then unit events can be committed and replayed, including by a view
    let started = Fact::new("Started", json!({}));
    assert_eq!(
        app.run("handler", example.clone()).await.unwrap().outcome,
        Outcome::Success(vec![started.clone()])
    );
    example.given.push(started);
    assert_eq!(
        app.run("handler", example.clone()).await.unwrap().outcome,
        Outcome::Rejected(Fact::new("Busy", json!({})))
    );
    example.when = None;
    assert_eq!(
        app.run("status", example).await.unwrap().outcome,
        Outcome::Success(vec![Fact::new("Status", json!({"active": true}))])
    );
}

#[tokio::test]
async fn supplied_given_data_cannot_disappear_but_optional_fields_can_default() {
    // Given two asymmetric encodings and one optional property.
    let mut app = Application::default();
    let mut limits = scope("Started");
    limits.history = ["Scheduled".into(), "Ended".into(), "Queued".into()].into();
    app.register(
        "handler",
        Binding::command::<Start, Failure>("Start", limits).unwrap(),
    )
    .unwrap();
    for (name, payload) in [
        ("Scheduled", json!({"level": 1})),
        ("Ended", json!({})),
        ("Queued", json!({})),
    ] {
        // When each logical event is prepared for replay.
        let result = app
            .run(
                "handler",
                Example {
                    given: vec![Fact::new(name, payload)],
                    when: Some(Fact::new("Start", json!({}))),
                },
            )
            .await;
        // Then changing a name or a supplied property is not a default.
        if name == "Queued" {
            assert!(result.is_ok());
        } else {
            assert_eq!(
                result.err(),
                Some(format!("constructing {name} changed Given data"))
            );
        }
    }
}

#[test]
fn the_same_logical_event_is_not_enough_if_the_store_filter_differs() {
    #[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
    enum OtherJob {
        Started,
    }
    impl Event for OtherJob {
        fn stream_id(&self) -> &StreamId {
            &STREAM
        }
        fn event_type_name() -> &'static str {
            "another-job"
        }
    }
    struct OtherJobs;
    impl Projector for OtherJobs {
        type Event = OtherJob;
        type Context = ();
        type Error = &'static str;
        fn name(&self) -> &str {
            "other"
        }
        fn apply(&mut self, _: OtherJob, _: StreamPosition, _: &mut ()) -> Result<(), Self::Error> {
            Ok(())
        }
    }
    // Given a job producer and a view with an identical logical contract.
    let mut app = Application::default();
    let mut external = scope("Started");
    external.sources = ["system:Jobs".into()].into();
    app.register(
        "handler",
        Binding::command::<Start, Failure>("Start", external).unwrap(),
    )
    .unwrap();
    // When the consumer uses a different persisted type name.
    app.register(
        "status",
        Binding::view(
            "Status",
            scope("Started").history,
            || OtherJobs,
            |()| {
                Ok(Status {
                    started: false,
                    _private: false,
                })
            },
        )
        .unwrap(),
    )
    .unwrap();
    // Then the default reader would filter it out.
    let issues = app.inspect();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].at, "status");
    assert_eq!(
        issues[0].message,
        "missing or incompatible producer for Started"
    );
}

#[test]
fn inspection_rejects_events_that_cannot_round_trip_through_history() {
    // Given an event whose producer writes priority but whose fold expects level
    let mut app = Application::default();
    let mut limits = scope("Scheduled");
    limits.sources = ["system:Jobs".into()].into();
    limits.history = BTreeSet::from(["Scheduled".into()]);
    app.register(
        "handler",
        Binding::command::<Start, Failure>("Start", limits).unwrap(),
    )
    .unwrap();

    // When inspecting the connection back to the same command
    let issues = app.inspect();

    // Then the shared variant name and record representation are insufficient
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].at, "handler");
    assert_eq!(
        issues[0].message,
        "missing or incompatible producer for Scheduled"
    );
}

#[test]
fn duplicate_registration_preserves_the_original_contract() {
    // Given a handler already registered under this slice
    let mut app = Application::default();
    register_change(&mut app);

    // When a different command tries to claim the same slice
    let replacement = Binding::command::<Start, Failure>("Restart", scope("Started")).unwrap();
    assert_eq!(
        app.register("handler", replacement).unwrap_err(),
        "duplicate binding: handler"
    );

    // Then both lookup and enumeration still describe the original command
    let contract = app.contract("handler").unwrap();
    assert_eq!(contract.input.as_ref().unwrap().0, "Start");
    assert_eq!(
        app.contracts().map(|(name, _)| name).collect::<Vec<_>>(),
        ["handler"]
    );
}

#[tokio::test]
async fn empty_work_requires_an_explicit_no_op_declaration() {
    // Given two schedulers that find no work, only one of which permits that outcome
    let mut app = Application::default();
    for (name, no_op) in [("required", false), ("optional", true)] {
        let limits = Scope {
            no_op,
            ..scope("Start")
        };
        app.register(
            name,
            Binding::automation(limits, || Jobs, |_| Ok(Vec::<Work<u8>>::new())).unwrap(),
        )
        .unwrap();
    }

    // When both run on an empty history, then only the optional scheduler succeeds
    assert_eq!(
        app.run("required", Example::default()).await.err().unwrap(),
        "undeclared no-op"
    );
    assert_eq!(
        app.run("optional", Example::default())
            .await
            .unwrap()
            .outcome,
        Outcome::Success(vec![])
    );
}

#[test]
fn inspection_does_not_wire_a_wide_integer_to_a_narrow_input() {
    // Given matching logical int fields but different Rust widths
    let mut app = Application::default();
    register_change(&mut app);
    // When the automation may exceed the input range
    app.register(
        "schedule",
        Binding::automation(
            scope("Start"),
            || Jobs,
            |_| Ok(vec![Work::Launch { priority: 300u64 }]),
        )
        .unwrap(),
    )
    .unwrap();
    // Then the command connection fails inspection
    let issues = app.inspect();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].at, "schedule");
    assert!(issues[0].message.contains("Start"));
}

#[tokio::test]
async fn defaulted_input_allows_absence_but_not_a_nullable_automation_output() {
    // Given a handler that accepts a missing priority
    let mut app = Application::default();
    register_change(&mut app);
    let example = Example {
        when: Some(Fact::new("Start", json!({}))),
        ..Example::default()
    };
    assert!(app.run("handler", example).await.is_ok());
    // When the automation can explicitly send null
    app.register(
        "schedule",
        Binding::automation(
            scope("Start"),
            || Jobs,
            |_| {
                Ok(vec![Work::Launch {
                    priority: None::<u8>,
                }])
            },
        )
        .unwrap(),
    )
    .unwrap();
    // Then equal logical int? labels are not proof of compatibility
    let issues = app.inspect();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].at, "schedule");
}

#[tokio::test]
async fn observed_payloads_must_match_the_declared_fields() {
    // Given a view that serializes a different type than its schema promises
    #[derive(JsonSchema, Serialize)]
    struct BadView {
        #[schemars(with = "Vec<bool>")]
        flags: Vec<String>,
    }
    let mut app = Application::default();
    app.register(
        "bad",
        Binding::view(
            "Status",
            BTreeSet::new(),
            || Jobs,
            |_| {
                Ok(BadView {
                    flags: vec!["private".into()],
                })
            },
        )
        .unwrap(),
    )
    .unwrap();
    // When the mismatched list is observed
    let error = app.run("bad", Example::default()).await.err().unwrap();
    // Then identify the field without revealing its value
    assert!(error.contains("flags"));
    assert!(!error.contains("private"));
}
