#![cfg(feature = "experimental-teml")]

use std::collections::BTreeSet;
use std::sync::LazyLock;

use eventcore_check::{Application, Binding, Scope, teml::Workflow};
use eventcore_types::{
    CommandError, CommandLogic, CommandStreams, Event, NewEvents, Projector, StreamDeclarations,
    StreamId, StreamPosition,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const MODEL: &str = r"apiVersion: teml.org/v-beta-001
slices:
  - Dispatch:
      trigger: {automation: Queue}
      command: {Send: {recipient: s, note: 's?'}}
      events: [{Sent: {}}]
      specs:
        - name: two recipients
          given: []
          then: [{Send: {recipient: Ada}}, {Send: {recipient: Ben, note: null}}]
";

static STREAM: LazyLock<StreamId> = LazyLock::new(|| StreamId::try_new("mail".to_owned()).unwrap());

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
enum Mail {
    Sent,
    Deferred,
}

impl Event for Mail {
    fn stream_id(&self) -> &StreamId {
        &STREAM
    }
    fn event_type_name() -> &'static str {
        "Mail"
    }
}

#[derive(Debug, Serialize, JsonSchema, thiserror::Error)]
enum Failure {
    #[error("duplicate")]
    Duplicate,
    #[error("already deferred")]
    AlreadyDeferred,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct Send {
    recipient: String,
    note: Option<String>,
}

impl CommandStreams for Send {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(STREAM.clone())
    }
}

impl CommandLogic for Send {
    type State = bool;
    type Event = Mail;
    fn apply(&self, _: bool, _: &Mail) -> bool {
        true
    }
    fn handle(&self, sent: bool) -> Result<NewEvents<Mail>, CommandError> {
        if sent {
            return Err(CommandError::business_rule_violated(Failure::Duplicate));
        }
        Ok(vec![Mail::Sent].into())
    }
}

#[derive(Deserialize, JsonSchema)]
struct Defer {}

impl CommandStreams for Defer {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(STREAM.clone())
    }
}

impl CommandLogic for Defer {
    type State = bool;
    type Event = Mail;
    fn apply(&self, _: bool, _: &Mail) -> bool {
        true
    }
    fn handle(&self, deferred: bool) -> Result<NewEvents<Mail>, CommandError> {
        if deferred {
            return Err(CommandError::business_rule_violated(
                Failure::AlreadyDeferred,
            ));
        }
        Ok(vec![Mail::Deferred].into())
    }
}

const MAIL_COMMANDS: &str = r"apiVersion: teml.org/v-beta-001
slices:
  - Send:
      trigger: {system: Mailer}
      command: {Send: {recipient: s, note: 's?'}}
      events: [{Sent: {}}]
      specs:
        - name: send
          given: []
          when: {Send: {recipient: Ada}}
          then: [{Sent: {}}]
        - name: refuse a duplicate
          given: [{Sent: {}}]
          when: {Send: {recipient: Ada}}
          then: [{error: Duplicate}]
  - Defer:
      trigger: {system: Mailer}
      command: {Defer: {}}
      events: [{Deferred: {}}]
      specs:
        - name: defer
          given: []
          when: {Defer: {}}
          then: [{Deferred: {}}]
        - name: refuse a second deferral
          given: [{Deferred: {}}]
          when: {Defer: {}}
          then: [{error: AlreadyDeferred}]
";

fn mail_scope(event: &str) -> Scope {
    Scope {
        history: [event.into()].into(),
        outputs: [event.into()].into(),
        sources: ["system:Mailer".into()].into(),
        no_op: false,
    }
}

fn mail_application(send_rejections: BTreeSet<String>) -> Result<Application, String> {
    let mut app = Application::default();
    app.register(
        "Send",
        Binding::command::<Send, Failure>("Send", mail_scope("Sent"))?
            .with_rejections(send_rejections)?,
    )?;
    app.register(
        "Defer",
        Binding::command_from::<Defer, Defer, Failure>("Defer", mail_scope("Deferred"), Ok)?
            .with_rejections(["AlreadyDeferred".into()].into())?,
    )?;
    Ok(app)
}

#[tokio::test]
async fn commands_sharing_a_refusal_type_need_only_their_own_scenarios() -> Result<(), String> {
    // Given two commands that return distinct variants of the same error type
    let workflow = Workflow::parse(MAIL_COMMANDS)?;
    let app = mail_application(["Duplicate".into()].into())?;
    // When comparing and running the scenarios
    let issues = workflow.compare(&app);
    let report = workflow.run(&app, workflow.revision()).await?;
    // Then each refusal is required and exercised only on its own command
    assert_eq!(issues, []);
    assert_eq!(report.passed, 4, "{:?}", report.findings);
    let mut covered = BTreeSet::new();
    for row in &report.coverage {
        assert!(row.specified && row.passed);
        assert!(covered.insert((row.binding.as_str(), row.variant.as_str())));
    }
    assert_eq!(
        covered,
        BTreeSet::from([
            ("Send", "output:Sent"),
            ("Send", "error:Duplicate"),
            ("Defer", "output:Deferred"),
            ("Defer", "error:AlreadyDeferred"),
        ])
    );
    Ok(())
}

#[tokio::test]
async fn an_excluded_refusal_fails_even_when_the_scenario_expects_it() -> Result<(), String> {
    // Given a binding declaring the wrong variant of the real refusal enum
    let app = mail_application(["AlreadyDeferred".into()].into())?;
    let workflow = Workflow::parse(MAIL_COMMANDS)?;
    // When comparing and running the actual command
    let issues = workflow.compare(&app);
    let report = workflow.run(&app, workflow.revision()).await?;
    // Then neither the expected nor the observed refusal is accepted
    assert_eq!(issues.len(), 2);
    for message in [
        "no typed rejection Duplicate",
        "no scenario for error:AlreadyDeferred",
    ] {
        assert!(
            issues.iter().any(|finding| finding.message == message),
            "{issues:?}"
        );
    }
    assert_eq!(report.passed, 3);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].message, "undeclared domain rejection");
    let mut refusals = report
        .coverage
        .iter()
        .filter(|row| row.binding == "Send" && row.variant.starts_with("error:"));
    let row = refusals.next().ok_or("missing refusal coverage for Send")?;
    assert_eq!(row.variant, "error:AlreadyDeferred");
    assert!(!row.specified && !row.passed);
    assert!(refusals.next().is_none());
    Ok(())
}

#[test]
fn an_empty_selection_declares_no_refusals() -> Result<(), String> {
    // Given a shared refusal type, when Send declares no refusals
    let app = mail_application(BTreeSet::new())?;
    // Then an empty selection is distinct from the default of all variants
    let contract = app.contract("Send").ok_or("missing Send contract")?;
    assert!(contract.rejections.is_empty());
    Ok(())
}

#[test]
fn a_rejection_must_be_a_variant_of_the_bound_refusal_type() -> Result<(), String> {
    // Given a command with a shared refusal type
    let send = Binding::command::<Send, Failure>("Send", mail_scope("Sent"))?;
    // When a declaration includes a misspelled refusal alongside a valid one
    let result = send.with_rejections(["Duplicate".into(), "Typo".into()].into());
    // Then the unknown name fails the binding before registration
    assert_eq!(
        result.err().as_deref(),
        Some("Typo is not a variant of the bound type")
    );
    Ok(())
}

struct Queue;
impl Projector for Queue {
    type Event = Mail;
    type Context = ();
    type Error = std::convert::Infallible;
    fn name(&self) -> &str {
        "Queue"
    }
    fn apply(&mut self, _: Mail, _: StreamPosition, _: &mut ()) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[derive(Serialize, JsonSchema)]
enum Work {
    Send(Send),
    Cancel,
}

#[test]
fn only_commands_can_declare_domain_rejections() -> Result<(), String> {
    // Given a projector that selects commands
    let queue = Binding::automation(Scope::default(), || Queue, |()| Ok(vec![Work::Cancel]))?;
    // When configuring its rejections, even an empty set
    let result = queue.with_rejections(BTreeSet::new());
    // Then the binding reports the wrong kind
    assert!(result.is_err());
    Ok(())
}

#[tokio::test]
async fn an_issued_command_is_not_a_view_even_with_identical_data() -> Result<(), String> {
    // Given a view and an automation that coincidentally issue the same shape.
    let workflow = Workflow::parse(
        r"apiVersion: teml.org/v-beta-001
views: [{Cancel: {}}]
slices:
  - Dispatch:
      view: Cancel
      specs: [{name: empty result, then: [{Cancel: {}}]}]",
    )?;
    let mut app = Application::default();
    app.register(
        "Dispatch",
        Binding::automation(
            Scope {
                outputs: ["Cancel".into()].into(),
                ..Scope::default()
            },
            || Queue,
            |()| Ok(vec![Work::Cancel]),
        )?,
    )?;
    // When executing independently of the static comparison.
    let report = workflow.run(&app, workflow.revision()).await?;
    // Then don't run it or credit the wrong outcome.
    assert_eq!(report.findings[0].message, "binding kind differs");
    assert!(report.traces.is_empty());
    assert_eq!(report.passed, 0);
    assert!(!report.coverage[0].specified);
    Ok(())
}

#[test]
fn a_matching_command_does_not_excuse_an_extra_output() -> Result<(), String> {
    // Given an automation that may also issue an unspecified command
    let mut app = Application::default();
    app.register(
        "Dispatch",
        Binding::automation(
            Scope {
                sources: ["automation:Queue".into()].into(),
                outputs: ["Send".into(), "Cancel".into()].into(),
                ..Scope::default()
            },
            || Queue,
            |()| Ok(vec![Work::Cancel]),
        )?,
    )?;
    // When the expected command matches by name and fields
    let issues = Workflow::parse(MODEL)?.compare(&app);
    // Then both the contract mismatch and uncovered variant are visible
    for message in [
        "output contract differs: Send",
        "no scenario for output:Cancel",
    ] {
        assert!(issues.iter().any(|f| f.message == message), "{issues:?}");
    }
    Ok(())
}

fn application() -> Result<Application, String> {
    let mut app = Application::default();
    let sources = BTreeSet::from(["automation:Queue".into()]);
    app.register(
        "Dispatch",
        Binding::automation(
            Scope {
                sources: sources.clone(),
                outputs: ["Send".into()].into(),
                ..Scope::default()
            },
            || Queue,
            |()| {
                Ok(["Ada", "Ben"]
                    .map(|recipient| {
                        Work::Send(Send {
                            recipient: recipient.into(),
                            note: None,
                        })
                    })
                    .into())
            },
        )?,
    )?;
    app.register(
        "Mailer",
        Binding::command::<Send, Failure>(
            "Send",
            Scope {
                sources,
                history: ["Sent".into()].into(),
                outputs: ["Sent".into(), "Deferred".into()].into(),
                no_op: true,
            },
        )?,
    )?;
    Ok(app)
}

#[tokio::test]
async fn selecting_work_does_not_cover_the_handlers_history_or_decisions() -> Result<(), String> {
    // Given a handler with dependencies and alternatives beyond the automation spec
    let app = application()?;
    let workflow = Workflow::parse(MODEL)?;
    // When only the work selection is exercised
    let issues = workflow.compare(&app);
    let report = workflow.run(&app, workflow.revision()).await?;
    // Then partial assertions pass, but the separate handler remains unobserved
    assert_eq!(report.passed, 1, "{:?}", report.findings);
    assert_eq!(report.traces.len(), 1);
    assert_eq!(report.coverage.len(), 6);
    for row in report.coverage {
        assert_eq!(row.specified, row.binding == "Dispatch");
        assert_eq!(row.passed, row.binding == "Dispatch");
    }
    for message in [
        "uncovered handler history: Sent",
        "undeclared committed event: Deferred",
        "no scenario for error:Duplicate",
        "no scenario for error:AlreadyDeferred",
        "no scenario for no-op",
    ] {
        assert!(issues.iter().any(|f| f.message == message), "{issues:?}");
    }
    assert!(
        !issues.iter().any(|f| f.message.contains("input differs")
            || f.message.contains("output contract differs")),
        "{issues:?}"
    );
    Ok(())
}

#[test]
fn a_second_automation_cannot_hide_an_incompatible_command() -> Result<(), String> {
    // Given a mismatched first declaration and a matching second one
    let source = MODEL.replace("note: 's?'", "memo: s")
        + r"  - Retry:
      trigger: {automation: Queue}
      command: {Send: {recipient: s, note: 's?'}}
      events: [{Retried: {}}]
";
    // When both slices target the same handler
    let issues = Workflow::parse(&source)?.compare(&application()?);
    // Then neither the ambiguity nor the earlier mismatch is lost
    assert!(
        issues.iter().any(|f| f.at.contains("Retry")
            && f.message.contains("ambiguous automated command Send")
            && f.message.contains("Dispatch")),
        "{issues:?}"
    );
    for message in [
        "command input differs: Send",
        "output contract differs: Send",
    ] {
        assert!(
            issues
                .iter()
                .any(|f| f.at.contains("Dispatch") && f.message == message),
            "{issues:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn then_requires_exact_length_order_and_every_asserted_field() -> Result<(), String> {
    // Given the same two commands in every execution
    let app = application()?;
    let original = Workflow::parse(MODEL)?;
    for (expected, diagnostic) in [
        ("[{Send: {recipient: Ada}}]", "expected"),
        ("[{Send: {}}, {Send: {}}, {Send: {}}]", "expected"),
        (
            "[{Send: {recipient: Ben}}, {Send: {recipient: Ada}}]",
            "Then[0]: Send.recipient",
        ),
        (
            "[{Send: {}}, {Send: {missing: null}}]",
            "Then[1]: Send.missing",
        ),
    ] {
        // When the expectation changes, the previous approval cannot authorize it
        let workflow = Workflow::parse(&MODEL.replace(
            "[{Send: {recipient: Ada}}, {Send: {recipient: Ben, note: null}}]",
            expected,
        ))?;
        assert!(workflow.run(&app, original.revision()).await.is_err());
        let report = workflow.run(&app, workflow.revision()).await?;
        // Then the failed example specifies but does not cover Send
        assert_eq!(report.passed, 0);
        assert_eq!(report.findings.len(), 1);
        assert!(
            report.findings[0].message.contains(diagnostic),
            "{:?}",
            report.findings
        );
        let send = report
            .coverage
            .iter()
            .find(|row| row.binding == "Dispatch")
            .unwrap();
        assert!(send.specified && !send.passed);
    }
    Ok(())
}
