#![cfg(feature = "experimental-teml")]

use eventcore_check::{Application, Binding, Scope, teml::Workflow};
use eventcore_types::{
    CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations, StreamId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const SPEC: &str = include_str!("fixtures/admission.teml.yaml");

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
struct Member {
    #[schemars(with = "String")]
    tenant: StreamId,
    person: String,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
enum Admission {
    FirstAdmin(Member),
    MemberJoined(Member),
}

impl Event for Admission {
    fn stream_id(&self) -> &StreamId {
        match self {
            Self::FirstAdmin(member) | Self::MemberJoined(member) => &member.tenant,
        }
    }
    fn event_type_name() -> &'static str {
        "Admission"
    }
}

#[derive(Debug, Serialize, JsonSchema, thiserror::Error)]
enum Infallible {}

struct Admit<const WRONG_TENANT: bool>(Member);

impl<const WRONG_TENANT: bool> CommandStreams for Admit<WRONG_TENANT> {
    fn stream_declarations(&self) -> StreamDeclarations {
        let tenant = if WRONG_TENANT {
            StreamId::try_new("north".to_owned()).unwrap()
        } else {
            self.0.tenant.clone()
        };
        StreamDeclarations::single(tenant)
    }
}

#[derive(Default)]
struct State {
    open: bool,
    joined: bool,
}

impl<const WRONG_TENANT: bool> CommandLogic for Admit<WRONG_TENANT> {
    type State = State;
    type Event = Admission;

    fn apply(&self, mut state: State, event: &Admission) -> State {
        let (Admission::FirstAdmin(member) | Admission::MemberJoined(member)) = event;
        state.open = true;
        state.joined |= member.person == self.0.person;
        state
    }

    fn handle(&self, state: State) -> Result<NewEvents<Admission>, CommandError> {
        Ok(if state.joined {
            vec![]
        } else if state.open {
            vec![Admission::MemberJoined(self.0.clone())]
        } else {
            vec![Admission::FirstAdmin(self.0.clone())]
        }
        .into())
    }
}

fn scope() -> Scope {
    Scope {
        history: ["FirstAdmin".into(), "MemberJoined".into()].into(),
        outputs: ["FirstAdmin".into(), "MemberJoined".into()].into(),
        sources: ["system:Directory".into()].into(),
        no_op: true,
    }
}

fn app<const WRONG_TENANT: bool>() -> Result<Application, String> {
    scoped::<WRONG_TENANT>(scope())
}

fn scoped<const WRONG_TENANT: bool>(scope: Scope) -> Result<Application, String> {
    let mut app = Application::default();
    let binding = Binding::command_from::<Member, Admit<WRONG_TENANT>, Infallible>(
        "Admit",
        scope,
        |member| Ok(Admit(member)),
    )?;
    app.register("SignIn", binding)?;
    Ok(app)
}

#[tokio::test]
async fn a_different_command_with_the_same_outcomes_does_not_count() -> Result<(), String> {
    // Given the same slice key and outcomes under a different logical command.
    let workflow = Workflow::parse(&SPEC.replace("Admit:", "ImportMember:"))?;
    // When executing without requiring a clean comparison first.
    let report = workflow.run(&app::<false>()?, workflow.revision()).await?;
    // Then the examples specify ImportMember, not Admit.
    assert_eq!(report.passed, 0);
    assert_eq!(report.findings.len(), 4);
    assert_eq!(report.findings[0].message, "logical command differs");
    assert!(report.traces.is_empty());
    assert!(report.coverage.iter().all(|row| !row.specified));
    Ok(())
}

#[tokio::test]
async fn do_not_normalize_a_given_tenant_id_before_replay() -> Result<(), String> {
    // Given a StreamId which trims the explicitly supplied spelling.
    let workflow = Workflow::parse(&SPEC.replace(
        "- FirstAdmin: {tenant: north",
        "- FirstAdmin: {tenant: ' north '",
    ))?;
    // When the history is decoded, it must retain the specified identity.
    let report = workflow.run(&app::<false>()?, workflow.revision()).await?;
    // Then all three setup attempts fail before seeding a normalized tenant.
    assert_eq!(report.traces.len(), 1);
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|f| f.message.contains("changed Given"))
            .count(),
        3
    );
    Ok(())
}

#[tokio::test]
async fn failed_scope_checks_keep_replay_evidence_but_do_not_earn_coverage() -> Result<(), String> {
    // Given a duplicate sign-in requiring both history and permission for no action.
    let workflow = Workflow::parse(SPEC)?;
    let mut missing_history = scope();
    assert!(missing_history.history.remove("MemberJoined"));
    for limits in [
        missing_history,
        Scope {
            no_op: false,
            ..scope()
        },
    ] {
        // When either declaration is omitted.
        let report = workflow
            .run(&scoped::<false>(limits)?, workflow.revision())
            .await?;
        // Then only the duplicate case fails, with both actual folds still visible.
        assert_eq!(report.passed, 3);
        assert_eq!(report.traces[&("SignIn".into(), 2)].applied, [0, 1]);
        assert_eq!(report.coverage.iter().filter(|row| row.passed).count(), 2);
    }
    Ok(())
}

#[tokio::test]
async fn given_can_establish_isolation_instead_of_a_required_read() -> Result<(), String> {
    // Given two bindings with indistinguishable shapes and different stream routing.
    let workflow = Workflow::parse(SPEC)?;
    let correct = app::<false>()?;
    let mutant = app::<true>()?;
    assert_eq!(workflow.check(), []);
    assert_eq!(workflow.compare(&correct), []);
    assert_eq!(workflow.compare(&mutant), []);
    // When executing the same four scenarios, including sign-in to a second tenant.
    let passed = workflow.run(&correct, workflow.revision()).await?;
    let failed = workflow.run(&mutant, workflow.revision()).await?;
    // Then the two events in that Given must not prevent first registration here.
    assert_eq!((passed.passed, passed.total), (4, 4));
    assert!(passed.coverage.iter().all(|c| c.passed && c.specified));
    assert_eq!(passed.coverage.len(), 3);
    assert!(passed.unexercised_history.is_empty());
    let key = ("SignIn".into(), 3);
    assert!(passed.traces[&key].applied.is_empty());
    assert_eq!(failed.traces[&key].applied, [0, 1]);
    assert_eq!(failed.passed, 3);
    assert!(failed.findings[0].at.contains("membership elsewhere"));
    Ok(())
}

#[tokio::test]
async fn history_requires_a_passing_fold_not_just_a_matching_given() -> Result<(), String> {
    // Given only an isolation example with both event types.
    let (header, _) = SPEC.split_once("        - name: first").unwrap();
    let (_, last) = SPEC
        .split_once("        - name: membership elsewhere")
        .unwrap();
    let spec = Workflow::parse(&format!(
        "{header}        - name: membership elsewhere{last}"
    ))?;
    // When one binding ignores the unrelated history and the other misuses it.
    for app in [app::<false>()?, app::<true>()?] {
        let report = spec.run(&app, spec.revision()).await?;
        // Then neither a skipped read nor a failed scenario earns fold coverage.
        assert_eq!(
            report.unexercised_history,
            [
                ("SignIn".into(), "FirstAdmin".into()),
                ("SignIn".into(), "MemberJoined".into()),
            ]
            .into()
        );
    }
    Ok(())
}
